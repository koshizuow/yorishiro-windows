#![cfg(windows)]
//! The virtual camera: a DirectShow video capture source that programs list as "Yorishiro" (and "Yorishiro 2")
//! (OBS's Video Capture Device, Discord, Zoom, browsers). It is loaded into those programs and shows the picture
//! the app leaves in shared memory (proto.rs), over a solid background since cameras have no transparency.
//!
//! Written against the interfaces alone, without Microsoft's C++ base classes: one filter with one output pin,
//! RGB32, ARGB32 (her transparency kept) or RGB24, 1920 x 1080 or 1280 x 720, 30 frames a second, pushed from its own thread while the graph runs.
//!
//! Registered for the current user only (HKCU\Software\Classes), so no administrator is needed: the app calls
//! `vcam_register` at start with the DLL's current place. `regsvr32` works too and registers both cameras.

#![allow(non_snake_case)]

mod proto;

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, AM_MEDIA_TYPE, FORMAT_VideoInfo, MEDIASUBTYPE_ARGB32, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32, CLSID_FilterMapper2, CLSID_MemoryAllocator, CLSID_VideoInputDeviceCategory, MEDIATYPE_Video,
    PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
};

use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, VirtualQuery, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetTickCount64;

use proto::{Header, CAMS};

const PIN_NAME: &str = "Capture";
/// 100 ns units: 30 frames a second
const PERIOD: i64 = 333_333;
const FPS: u32 = 30;

/// The pixel formats offered. OBS asks for XRGB (RGB32) first and, given only RGB24, went through a converter that
/// darkened her and pulled her colours toward the chroma key (user 2026-11-15). ARGB carries her transparency
/// itself: OBS shows it without any key; programs that ignore alpha see the background colour underneath.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Px {
    Rgb32,
    Argb32,
    Rgb24,
}

impl Px {
    fn subtype(self) -> GUID {
        match self {
            Px::Rgb32 => MEDIASUBTYPE_RGB32,
            Px::Argb32 => MEDIASUBTYPE_ARGB32,
            Px::Rgb24 => MEDIASUBTYPE_RGB24,
        }
    }
    fn bytes(self) -> usize {
        if self == Px::Rgb24 { 3 } else { 4 }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Fmt {
    w: i32,
    h: i32,
    px: Px,
}

/// The format IAMStreamConfig::GetFormat reports before anything is set: OBS's "device default" asks it, and with
/// ARGB it shows the model without a background, no key
const DEFAULT: Fmt = Fmt { w: 1920, h: 1080, px: Px::Argb32 };

/// ARGB first, and the format GetFormat reports (DEFAULT): OBS's device default takes it and shows her without a
/// background (user 2026-11-15: OBS is what matters). Edge stopped starting the camera since RGB32 and ARGB came
/// in, whether ARGB was listed or not; not looked into (user: OBS first).
const FMTS: [Fmt; 6] = [
    Fmt { w: 1920, h: 1080, px: Px::Argb32 },
    Fmt { w: 1280, h: 720, px: Px::Argb32 },
    Fmt { w: 1920, h: 1080, px: Px::Rgb32 },
    Fmt { w: 1280, h: 720, px: Px::Rgb32 },
    Fmt { w: 1920, h: 1080, px: Px::Rgb24 },
    Fmt { w: 1280, h: 720, px: Px::Rgb24 },
];

impl Fmt {
    /// rows of w * 3 or w * 4 bytes: both sizes are already multiples of 4, as DIBs need
    fn size(self) -> u32 {
        (self.w as usize * self.px.bytes() * self.h as usize) as u32
    }

    fn vih(self) -> VIDEOINFOHEADER {
        VIDEOINFOHEADER {
            dwBitRate: self.size() * 8 * FPS,
            AvgTimePerFrame: PERIOD,
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.w,
                biHeight: self.h, // positive: bottom up, as RGB DIBs are
                biPlanes: 1,
                biBitCount: (self.px.bytes() * 8) as u16,
                biCompression: 0, // BI_RGB
                biSizeImage: self.size(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// The media type, its format block from CoTaskMemAlloc (the receiver frees it)
    unsafe fn media_type(self) -> AM_MEDIA_TYPE {
        let fmt = CoTaskMemAlloc(std::mem::size_of::<VIDEOINFOHEADER>()) as *mut VIDEOINFOHEADER;
        if !fmt.is_null() {
            fmt.write(self.vih());
        }
        AM_MEDIA_TYPE {
            majortype: MEDIATYPE_Video,
            subtype: self.px.subtype(),
            bFixedSizeSamples: true.into(),
            bTemporalCompression: false.into(),
            lSampleSize: self.size(),
            formattype: FORMAT_VideoInfo,
            pUnk: ManuallyDrop::new(None),
            cbFormat: if fmt.is_null() { 0 } else { std::mem::size_of::<VIDEOINFOHEADER>() as u32 },
            pbFormat: fmt as *mut u8,
        }
    }

    /// The media type itself in CoTaskMem too, for the enumerator and GetFormat
    unsafe fn new_media_type(self) -> *mut AM_MEDIA_TYPE {
        let p = CoTaskMemAlloc(std::mem::size_of::<AM_MEDIA_TYPE>()) as *mut AM_MEDIA_TYPE;
        if !p.is_null() {
            p.write(self.media_type());
        }
        p
    }
}

unsafe fn free_media_type(mt: &mut AM_MEDIA_TYPE) {
    if !mt.pbFormat.is_null() {
        CoTaskMemFree(Some(mt.pbFormat as *const c_void));
        mt.pbFormat = std::ptr::null_mut();
    }
    mt.cbFormat = 0;
    ManuallyDrop::drop(&mut mt.pUnk);
}

/// One of ours, given whole
unsafe fn exact(mt: *const AM_MEDIA_TYPE) -> Option<Fmt> {
    let mt = mt.as_ref()?;
    if mt.majortype != MEDIATYPE_Video
        || mt.formattype != FORMAT_VideoInfo
        || (mt.cbFormat as usize) < std::mem::size_of::<VIDEOINFOHEADER>()
        || mt.pbFormat.is_null()
    {
        return None;
    }
    let v = &*(mt.pbFormat as *const VIDEOINFOHEADER);
    let b = &v.bmiHeader;
    FMTS.iter().copied().find(|f| {
        f.px.subtype() == mt.subtype && f.w == b.biWidth && f.h == b.biHeight && b.biBitCount as usize == f.px.bytes() * 8
    })
}

/// Whether f fits a type Connect was given, which may leave parts open (GUID_NULL, no format)
unsafe fn fits(mt: *const AM_MEDIA_TYPE, f: Fmt) -> bool {
    let Some(mt) = mt.as_ref() else { return true };
    let open = |g: GUID, ours: GUID| g == GUID::zeroed() || g == ours;
    if !open(mt.majortype, MEDIATYPE_Video) || !open(mt.subtype, f.px.subtype()) || !open(mt.formattype, FORMAT_VideoInfo) {
        return false;
    }
    if mt.formattype == FORMAT_VideoInfo && !mt.pbFormat.is_null() && mt.cbFormat as usize >= std::mem::size_of::<VIDEOINFOHEADER>() {
        return exact(mt) == Some(f);
    }
    true
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn name128(s: &str) -> [u16; 128] {
    let mut a = [0u16; 128];
    for (o, c) in a.iter_mut().zip(s.encode_utf16().take(127)) {
        *o = c;
    }
    a
}

unsafe fn co_wstr(s: &str) -> PWSTR {
    let w = wide(s);
    let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
    if !p.is_null() {
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
    }
    PWSTR(p)
}

// ---------------------------------------------------------------------------------------------------------------
// the picture from the app

struct Source {
    cam: usize,
    view: Option<Header>,
    next_try: Instant,
    /// the last whole frame copied out of the map, RGBA, and its size
    rgba: Vec<u8>,
    w: usize,
    h: usize,
    bg: u32,
}

// the view is ours alone (one per streaming thread)
unsafe impl Send for Source {}

impl Source {
    fn new(cam: usize) -> Source {
        Source { cam, view: None, next_try: Instant::now(), rgba: Vec::new(), w: 0, h: 0, bg: CAMS[cam].bg }
    }

    fn open(&mut self) {
        if self.view.is_some() || Instant::now() < self.next_try {
            return;
        }
        self.next_try = Instant::now() + Duration::from_secs(1);
        unsafe {
            let name = wide(CAMS[self.cam].map);
            let Ok(h) = OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, PCWSTR(name.as_ptr())) else { return };
            let v = MapViewOfFile(h, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0);
            // the view keeps the map; the handle can go
            let _ = CloseHandle(h);
            if v.Value.is_null() {
                return;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            VirtualQuery(Some(v.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
            let hd = Header(v.Value as *mut u8);
            if info.RegionSize < proto::MAP_SIZE || hd.magic().load(Ordering::Acquire) != proto::MAGIC {
                let _ = windows::Win32::System::Memory::UnmapViewOfFile(v);
                return;
            }
            self.view = Some(hd);
        }
    }

    /// Copy the newest frame out if the app is writing; false when there is none to show
    fn refresh(&mut self) -> bool {
        self.open();
        let Some(hd) = &self.view else { return false };
        let now = unsafe { GetTickCount64() };
        hd.read_tick().store(now, Ordering::Release);
        self.bg = hd.bg().load(Ordering::Relaxed) & 0xffffff;
        if now.saturating_sub(hd.frame_tick().load(Ordering::Acquire)) > proto::STALE_MS {
            return false;
        }
        for _ in 0..3 {
            let s1 = hd.seq().load(Ordering::Acquire);
            if s1 & 1 == 1 {
                std::thread::yield_now();
                continue;
            }
            let (w, h) = (hd.width().load(Ordering::Relaxed) as usize, hd.height().load(Ordering::Relaxed) as usize);
            if w == 0 || h == 0 || w > proto::MAX_W || h > proto::MAX_H {
                return false;
            }
            self.rgba.resize(w * h * 4, 0);
            unsafe { std::ptr::copy_nonoverlapping(hd.pixels(), self.rgba.as_mut_ptr(), w * h * 4) };
            std::sync::atomic::fence(Ordering::Acquire);
            if hd.seq().load(Ordering::Acquire) == s1 {
                (self.w, self.h) = (w, h);
                return true;
            }
        }
        // written over three times while copying: show the last whole one
        self.w > 0
    }

    /// One frame in f's format, bottom up, f.w x f.h: B G R (and A), over the background except in ARGB, where
    /// the background stays underneath with alpha 0
    fn fill(&mut self, out: &mut [u8], f: Fmt) {
        let live = self.refresh();
        let (ow, oh, n) = (f.w as usize, f.h as usize, f.px.bytes());
        let keep_alpha = f.px == Px::Argb32;
        let bg = [self.bg as u8, (self.bg >> 8) as u8, (self.bg >> 16) as u8]; // B G R
        let bg_px = [bg[0], bg[1], bg[2], if keep_alpha { 0 } else { 255 }];
        if !live || self.w == 0 {
            for px in out[..ow * oh * n].chunks_exact_mut(n) {
                px.copy_from_slice(&bg_px[..n]);
            }
            return;
        }
        let (sw, sh) = (self.w, self.h);
        let xs: Vec<usize> = (0..ow).map(|x| (x * sw / ow) * 4).collect();
        for oy in 0..oh {
            let sy = oy * sh / oh;
            let row = &self.rgba[sy * sw * 4..(sy + 1) * sw * 4];
            let o = &mut out[(oh - 1 - oy) * ow * n..(oh - oy) * ow * n];
            for (px, &sx) in o.chunks_exact_mut(n).zip(&xs) {
                let p = &row[sx..sx + 4];
                let v = match p[3] {
                    255 => [p[2], p[1], p[0], 255],
                    0 => bg_px,
                    a if keep_alpha => [p[2], p[1], p[0], a],
                    a => {
                        let a = a as u32;
                        let mix = |c: u8, b: u8| ((c as u32 * a + b as u32 * (255 - a) + 127) / 255) as u8;
                        [mix(p[2], bg[0]), mix(p[1], bg[1]), mix(p[0], bg[2]), 255]
                    }
                };
                px.copy_from_slice(&v[..n]);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the filter's state, shared by the filter and its pin

struct St {
    state: FILTER_STATE,
    /// the graph we are in; not counted (DirectShow's rule, against a reference cycle)
    graph: *mut c_void,
    name: [u16; 128],
    clock: Option<IReferenceClock>,
    start: i64,
    peer: Option<IPin>,
    mem: Option<IMemInputPin>,
    alloc: Option<IMemAllocator>,
    /// the connected format
    fmt: Fmt,
    /// the one IAMStreamConfig::SetFormat asked for, offered alone from then on
    want: Option<Fmt>,
    run: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
}

// DirectShow filters are free threaded: the graph, the app and our thread all call in
unsafe impl Send for St {}

struct Inner {
    cam: usize,
    st: Mutex<St>,
    /// the filter's IBaseFilter, not counted: the filter owns the pin and clears this when it goes
    filter: AtomicPtr<c_void>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn offered(&self) -> Vec<Fmt> {
        match self.lock().want {
            Some(f) => vec![f],
            None => FMTS.to_vec(),
        }
    }
}

/// Stop the streaming thread, if there is one. The allocator's Decommit wakes it from GetBuffer.
fn stop_stream(run: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>, alloc: Option<&IMemAllocator>) {
    if let Some((flag, th)) = run {
        flag.store(true, Ordering::Release);
        if let Some(a) = alloc {
            unsafe {
                let _ = a.Decommit();
            }
        }
        let _ = th.join();
    }
}

struct Stream {
    cam: usize,
    mem: IMemInputPin,
    alloc: IMemAllocator,
    clock: Option<IReferenceClock>,
    start: i64,
    fmt: Fmt,
}

unsafe impl Send for Stream {}

fn stream(s: Stream, stop: Arc<AtomicBool>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut src = Source::new(s.cam);
    let need = s.fmt.size() as usize;
    let frame = Duration::from_nanos(1_000_000_000 / FPS as u64);
    let mut next = Instant::now();
    let mut n: u64 = 0;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else if now - next > frame * 4 {
            next = now;
        }
        next += frame;
        unsafe {
            let mut sample = None;
            if s.alloc.GetBuffer(&mut sample, None, None, 0).is_err() {
                break;
            }
            let Some(sample) = sample else { break };
            let Ok(p) = sample.GetPointer() else { break };
            if (sample.GetSize() as usize) < need || p.is_null() {
                break;
            }
            src.fill(std::slice::from_raw_parts_mut(p, need), s.fmt);
            let _ = sample.SetActualDataLength(need as i32);
            let _ = sample.SetSyncPoint(true);
            let _ = sample.SetDiscontinuity(n == 0);
            match s.clock.as_ref().and_then(|c| c.GetTime().ok()) {
                Some(t) => {
                    let (a, b) = (t - s.start, t - s.start + PERIOD);
                    let _ = sample.SetTime(Some(&a), Some(&b));
                }
                None => {
                    let _ = sample.SetTime(None, None);
                }
            }
            if s.mem.Receive(&sample).is_err() {
                break;
            }
        }
        n += 1;
    }
    unsafe { CoUninitialize() };
}

// ---------------------------------------------------------------------------------------------------------------
// the filter

#[implement(IBaseFilter, IAMFilterMiscFlags)]
struct Filter {
    inner: Arc<Inner>,
    pin: IPin,
}

impl Drop for Filter {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        let run = st.run.take();
        let alloc = st.alloc.clone();
        drop(st);
        stop_stream(run, alloc.as_ref());
        self.inner.filter.store(std::ptr::null_mut(), Ordering::Release);
    }
}

fn new_filter(cam: usize) -> IBaseFilter {
    let inner = Arc::new(Inner {
        cam,
        st: Mutex::new(St {
            state: State_Stopped,
            graph: std::ptr::null_mut(),
            name: [0; 128],
            clock: None,
            start: 0,
            peer: None,
            mem: None,
            alloc: None,
            fmt: DEFAULT,
            want: None,
            run: None,
        }),
        filter: AtomicPtr::new(std::ptr::null_mut()),
    });
    let pin: IPin = Pin { inner: inner.clone() }.into();
    let f: IBaseFilter = Filter { inner: inner.clone(), pin }.into();
    inner.filter.store(f.as_raw(), Ordering::Release);
    f
}

impl IPersist_Impl for Filter_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(GUID::from_u128(CAMS[self.inner.cam].clsid))
    }
}

impl IMediaFilter_Impl for Filter_Impl {
    fn Stop(&self) -> Result<()> {
        let mut st = self.inner.lock();
        let run = st.run.take();
        let alloc = st.alloc.clone();
        st.state = State_Stopped;
        drop(st);
        stop_stream(run, alloc.as_ref());
        if let Some(a) = alloc {
            unsafe {
                let _ = a.Decommit();
            }
        }
        Ok(())
    }

    fn Pause(&self) -> Result<()> {
        let mut st = self.inner.lock();
        if st.state == State_Stopped {
            if let Some(a) = &st.alloc {
                unsafe { a.Commit()? };
            }
        }
        // a live source sends nothing while paused
        let run = st.run.take();
        st.state = State_Paused;
        drop(st);
        stop_stream(run, None);
        Ok(())
    }

    fn Run(&self, tstart: i64) -> Result<()> {
        if self.inner.lock().state == State_Stopped {
            self.Pause()?;
        }
        let mut st = self.inner.lock();
        st.start = tstart;
        if st.run.is_none() {
            if let (Some(mem), Some(alloc)) = (st.mem.clone(), st.alloc.clone()) {
                let s = Stream { cam: self.inner.cam, mem, alloc, clock: st.clock.clone(), start: tstart, fmt: st.fmt };
                let flag = Arc::new(AtomicBool::new(false));
                let f2 = flag.clone();
                let th = std::thread::Builder::new().name("vcam".into()).spawn(move || stream(s, f2)).map_err(|_| Error::from(E_OUTOFMEMORY))?;
                st.run = Some((flag, th));
            }
        }
        st.state = State_Running;
        Ok(())
    }

    fn GetState(&self, _ms: u32) -> Result<FILTER_STATE> {
        Ok(self.inner.lock().state)
    }

    fn SetSyncSource(&self, pclock: Ref<IReferenceClock>) -> Result<()> {
        self.inner.lock().clock = pclock.cloned();
        Ok(())
    }

    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        self.inner.lock().clock.clone().ok_or_else(|| Error::from_hresult(S_FALSE))
    }
}

impl IBaseFilter_Impl for Filter_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(PinEnum { pin: self.pin.clone(), pos: AtomicUsize::new(0) }.into())
    }

    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        if !id.is_null() && unsafe { id.to_string() }.ok().as_deref() == Some(PIN_NAME) {
            Ok(self.pin.clone())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }

    fn QueryFilterInfo(&self, pinfo: *mut FILTER_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.inner.lock();
        let graph = unsafe { IFilterGraph::from_raw_borrowed(&st.graph) }.cloned();
        unsafe { pinfo.write(FILTER_INFO { achName: st.name, pGraph: ManuallyDrop::new(graph) }) };
        Ok(())
    }

    fn JoinFilterGraph(&self, pgraph: Ref<IFilterGraph>, pname: &PCWSTR) -> Result<()> {
        let mut st = self.inner.lock();
        st.graph = pgraph.as_ref().map_or(std::ptr::null_mut(), |g| g.as_raw());
        st.name = if pname.is_null() { [0; 128] } else { name128(&unsafe { pname.to_string() }.unwrap_or_default()) };
        Ok(())
    }

    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}

impl IAMFilterMiscFlags_Impl for Filter_Impl {
    fn GetMiscFlags(&self) -> u32 {
        AM_FILTER_MISC_FLAGS_IS_SOURCE.0 as u32
    }
}

// ---------------------------------------------------------------------------------------------------------------
// the output pin

#[implement(IPin, IAMStreamConfig, IKsPropertySet)]
struct Pin {
    inner: Arc<Inner>,
}

impl Pin_Impl {
    /// The downstream pin's allocator if it gives one that fits, else the standard memory allocator
    fn decide_allocator(&self, peer: &IPin, f: Fmt) -> Result<(IMemInputPin, IMemAllocator)> {
        let mem: IMemInputPin = peer.cast()?;
        let want = ALLOCATOR_PROPERTIES { cBuffers: 3, cbBuffer: f.size() as i32, cbAlign: 1, cbPrefix: 0 };
        let try_one = |a: IMemAllocator| -> Result<IMemAllocator> {
            unsafe {
                let got = a.SetProperties(&want)?;
                if got.cbBuffer < want.cbBuffer {
                    return Err(E_FAIL.into());
                }
                mem.NotifyAllocator(&a, false)?;
            }
            Ok(a)
        };
        if let Ok(a) = unsafe { mem.GetAllocator() } {
            if let Ok(a) = try_one(a) {
                return Ok((mem, a));
            }
        }
        let a: IMemAllocator = unsafe { CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)? };
        let a = try_one(a)?;
        Ok((mem, a))
    }
}

impl IPin_Impl for Pin_Impl {
    fn Connect(&self, preceivepin: Ref<IPin>, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let peer = preceivepin.ok()?.clone();
        {
            let st = self.inner.lock();
            if st.peer.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            if st.state != State_Stopped {
                return Err(VFW_E_NOT_STOPPED.into());
            }
        }
        let me: IPin = self.to_interface();
        for f in self.inner.offered() {
            if !unsafe { fits(pmt, f) } {
                continue;
            }
            let mut mt = unsafe { f.media_type() };
            let r = unsafe { peer.ReceiveConnection(&me, &mt) };
            unsafe { free_media_type(&mut mt) };
            if r.is_err() {
                continue;
            }
            match self.decide_allocator(&peer, f) {
                Ok((mem, alloc)) => {
                    let mut st = self.inner.lock();
                    st.peer = Some(peer);
                    st.mem = Some(mem);
                    st.alloc = Some(alloc);
                    st.fmt = f;
                    return Ok(());
                }
                Err(_) => unsafe {
                    let _ = peer.Disconnect();
                },
            }
        }
        Err(VFW_E_NO_ACCEPTABLE_TYPES.into())
    }

    fn ReceiveConnection(&self, _pconnector: Ref<IPin>, _pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        Err(E_UNEXPECTED.into()) // an output pin
    }

    fn Disconnect(&self) -> Result<()> {
        let mut st = self.inner.lock();
        if st.state != State_Stopped {
            return Err(VFW_E_NOT_STOPPED.into());
        }
        if st.peer.is_none() {
            return Err(Error::from_hresult(S_FALSE));
        }
        st.peer = None;
        st.mem = None;
        if let Some(a) = st.alloc.take() {
            unsafe {
                let _ = a.Decommit();
            }
        }
        Ok(())
    }

    fn ConnectedTo(&self) -> Result<IPin> {
        self.inner.lock().peer.clone().ok_or_else(|| VFW_E_NOT_CONNECTED.into())
    }

    fn ConnectionMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> Result<()> {
        if pmt.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.inner.lock();
        if st.peer.is_none() {
            unsafe { pmt.write(AM_MEDIA_TYPE::default()) };
            return Err(VFW_E_NOT_CONNECTED.into());
        }
        unsafe { pmt.write(st.fmt.media_type()) };
        Ok(())
    }

    fn QueryPinInfo(&self, pinfo: *mut PIN_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let raw = self.inner.filter.load(Ordering::Acquire);
        let filter = unsafe { IBaseFilter::from_raw_borrowed(&raw) }.cloned();
        unsafe { pinfo.write(PIN_INFO { pFilter: ManuallyDrop::new(filter), dir: PINDIR_OUTPUT, achName: name128(PIN_NAME) }) };
        Ok(())
    }

    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }

    fn QueryId(&self) -> Result<PWSTR> {
        Ok(unsafe { co_wstr(PIN_NAME) })
    }

    fn QueryAccept(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT {
        match unsafe { exact(pmt) } {
            Some(f) if self.inner.lock().want.is_none_or(|w| w == f) => S_OK,
            _ => S_FALSE,
        }
    }

    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum { fmts: self.inner.offered(), pos: AtomicUsize::new(0) }.into())
    }

    fn QueryInternalConnections(&self, _appin: OutRef<IPin>, _npin: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EndOfStream(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn BeginFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn EndFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn NewSegment(&self, _tstart: i64, _tstop: i64, _drate: f64) -> Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for Pin_Impl {
    fn SetFormat(&self, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let f = if pmt.is_null() {
            None
        } else {
            Some(unsafe { exact(pmt) }.ok_or(Error::from(VFW_E_INVALIDMEDIATYPE))?)
        };
        let mut st = self.inner.lock();
        if st.state != State_Stopped {
            return Err(VFW_E_NOT_STOPPED.into());
        }
        st.want = f;
        // already connected in another size: ask the graph to connect again (Connect then offers this one alone)
        if let (Some(f), Some(_)) = (f, &st.peer) {
            if f != st.fmt {
                let graph = unsafe { IFilterGraph::from_raw_borrowed(&st.graph) }.cloned();
                drop(st);
                let me: IPin = self.to_interface();
                if let Some(g) = graph {
                    unsafe { g.Reconnect(&me)? };
                }
            }
        }
        Ok(())
    }

    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        let st = self.inner.lock();
        let f = if st.peer.is_some() { st.fmt } else { st.want.unwrap_or(DEFAULT) };
        let p = unsafe { f.new_media_type() };
        if p.is_null() {
            Err(E_OUTOFMEMORY.into())
        } else {
            Ok(p)
        }
    }

    fn GetNumberOfCapabilities(&self, picount: *mut i32, pisize: *mut i32) -> Result<()> {
        if picount.is_null() || pisize.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            picount.write(FMTS.len() as i32);
            pisize.write(std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32);
        }
        Ok(())
    }

    fn GetStreamCaps(&self, iindex: i32, ppmt: *mut *mut AM_MEDIA_TYPE, pscc: *mut u8) -> Result<()> {
        if ppmt.is_null() || pscc.is_null() {
            return Err(E_POINTER.into());
        }
        let Some(&f) = usize::try_from(iindex).ok().and_then(|i| FMTS.get(i)) else {
            return Err(Error::from_hresult(S_FALSE));
        };
        let size = SIZE { cx: f.w, cy: f.h };
        let bits = (f.size() * 8 * FPS) as i32;
        unsafe {
            ppmt.write(f.new_media_type());
            (pscc as *mut VIDEO_STREAM_CONFIG_CAPS).write_unaligned(VIDEO_STREAM_CONFIG_CAPS {
                guid: FORMAT_VideoInfo,
                InputSize: size,
                MinCroppingSize: size,
                MaxCroppingSize: size,
                CropGranularityX: 1,
                CropGranularityY: 1,
                CropAlignX: 1,
                CropAlignY: 1,
                MinOutputSize: size,
                MaxOutputSize: size,
                OutputGranularityX: 1,
                OutputGranularityY: 1,
                MinFrameInterval: PERIOD,
                MaxFrameInterval: PERIOD,
                MinBitsPerSecond: bits,
                MaxBitsPerSecond: bits,
                ..Default::default()
            });
        }
        Ok(())
    }
}

/// The pin's category, which capture programs ask for (ICaptureGraphBuilder2, ffmpeg) to tell the capture pin
impl IKsPropertySet_Impl for Pin_Impl {
    fn Set(&self, _set: *const GUID, _id: u32, _inst: *const c_void, _cbinst: u32, _data: *const c_void, _cbdata: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Get(&self, set: *const GUID, id: u32, _inst: *const c_void, _cbinst: u32, data: *mut c_void, cbdata: u32, returned: *mut u32) -> Result<()> {
        if set.is_null() || unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        if !returned.is_null() {
            unsafe { returned.write(std::mem::size_of::<GUID>() as u32) };
        }
        if data.is_null() {
            return Ok(());
        }
        if (cbdata as usize) < std::mem::size_of::<GUID>() {
            return Err(E_UNEXPECTED.into());
        }
        unsafe { (data as *mut GUID).write_unaligned(PIN_CATEGORY_CAPTURE) };
        Ok(())
    }

    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        if set.is_null() || unsafe { *set } != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        Ok(1) // KSPROPERTY_SUPPORT_GET
    }
}

// ---------------------------------------------------------------------------------------------------------------
// enumerators

#[implement(IEnumPins)]
struct PinEnum {
    pin: IPin,
    pos: AtomicUsize,
}

impl IEnumPins_Impl for PinEnum_Impl {
    fn Next(&self, cpins: u32, pppins: *mut Option<IPin>, pcfetched: *mut u32) -> HRESULT {
        if pppins.is_null() || (cpins > 1 && pcfetched.is_null()) {
            return E_POINTER;
        }
        let mut n = 0;
        if cpins > 0 && self.pos.load(Ordering::Relaxed) == 0 {
            unsafe { pppins.write(Some(self.pin.clone())) };
            self.pos.store(1, Ordering::Relaxed);
            n = 1;
        }
        if !pcfetched.is_null() {
            unsafe { pcfetched.write(n) };
        }
        if n == cpins { S_OK } else { S_FALSE }
    }

    fn Skip(&self, cpins: u32) -> Result<()> {
        let p = self.pos.load(Ordering::Relaxed) + cpins as usize;
        self.pos.store(p.min(1), Ordering::Relaxed);
        if p <= 1 { Ok(()) } else { Err(Error::from_hresult(S_FALSE)) }
    }

    fn Reset(&self) -> Result<()> {
        self.pos.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumPins> {
        Ok(PinEnum { pin: self.pin.clone(), pos: AtomicUsize::new(self.pos.load(Ordering::Relaxed)) }.into())
    }
}

#[implement(IEnumMediaTypes)]
struct TypeEnum {
    fmts: Vec<Fmt>,
    pos: AtomicUsize,
}

impl IEnumMediaTypes_Impl for TypeEnum_Impl {
    fn Next(&self, cmediatypes: u32, ppmediatypes: *mut *mut AM_MEDIA_TYPE, pcfetched: *mut u32) -> HRESULT {
        if ppmediatypes.is_null() || (cmediatypes > 1 && pcfetched.is_null()) {
            return E_POINTER;
        }
        let mut n = 0u32;
        while n < cmediatypes {
            let i = self.pos.load(Ordering::Relaxed);
            let Some(&f) = self.fmts.get(i) else { break };
            unsafe { ppmediatypes.add(n as usize).write(f.new_media_type()) };
            self.pos.store(i + 1, Ordering::Relaxed);
            n += 1;
        }
        if !pcfetched.is_null() {
            unsafe { pcfetched.write(n) };
        }
        if n == cmediatypes { S_OK } else { S_FALSE }
    }

    fn Skip(&self, c: u32) -> Result<()> {
        let p = self.pos.load(Ordering::Relaxed) + c as usize;
        self.pos.store(p.min(self.fmts.len()), Ordering::Relaxed);
        if p <= self.fmts.len() { Ok(()) } else { Err(Error::from_hresult(S_FALSE)) }
    }

    fn Reset(&self) -> Result<()> {
        self.pos.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumMediaTypes> {
        Ok(TypeEnum { fmts: self.fmts.clone(), pos: AtomicUsize::new(self.pos.load(Ordering::Relaxed)) }.into())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// COM entry points

#[implement(IClassFactory)]
struct Factory(usize);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { ppv.write(std::ptr::null_mut()) };
        if outer.as_ref().is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        unsafe { new_filter(self.0).query(riid, ppv).ok() }
    }

    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

fn cam_of(clsid: &GUID) -> Option<usize> {
    CAMS.iter().position(|c| GUID::from_u128(c.clsid) == *clsid)
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    ppv.write(std::ptr::null_mut());
    let Some(cam) = rclsid.as_ref().and_then(cam_of) else { return CLASS_E_CLASSNOTAVAILABLE };
    let f: IClassFactory = Factory(cam).into();
    f.query(riid, ppv)
}

/// Never unloaded: our streaming threads and objects may outlive what COM counts
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    for i in 0..CAMS.len() {
        let r = vcam_register(i as u32, true.into());
        if r.is_err() {
            return r;
        }
    }
    S_OK
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    for i in 0..CAMS.len() {
        let _ = vcam_register(i as u32, false.into());
    }
    S_OK
}

fn this_dll() -> Option<String> {
    unsafe {
        let mut h = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(this_dll as *const u16),
            &mut h,
        )
        .ok()?;
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(Some(h), &mut buf) as usize;
        (n > 0 && n < buf.len()).then(|| String::from_utf16_lossy(&buf[..n]))
    }
}

fn set_str(key: HKEY, name: Option<&str>, value: &str) -> Result<()> {
    let v = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
    let n = name.map(wide);
    let np = n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    unsafe { RegSetValueExW(key, np, None, REG_SZ, Some(bytes)) }.ok()
}

fn create_key(parent: HKEY, path: &str) -> std::result::Result<HKEY, WIN32_ERROR> {
    let p = wide(path);
    let mut k = HKEY::default();
    let e = unsafe { RegCreateKeyExW(parent, PCWSTR(p.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut k, None) };
    if e == ERROR_SUCCESS { Ok(k) } else { Err(e) }
}

/// Register (on) or remove one camera for the current user. Called by the app with its copy of this DLL.
#[no_mangle]
pub extern "system" fn vcam_register(cam: u32, on: BOOL) -> HRESULT {
    let Some(c) = CAMS.get(cam as usize) else { return E_INVALIDARG };
    match register(c, on.as_bool()) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

fn register(c: &proto::Cam, on: bool) -> Result<()> {
    let clsid = GUID::from_u128(c.clsid);
    let clsid_s = format!("{{{clsid:?}}}");
    let key = format!("Software\\Classes\\CLSID\\{clsid_s}");
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> Result<()> {
            // made before HKCR is pointed elsewhere, while COM can still find it
            let mapper: IFilterMapper2 = CoCreateInstance(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER)?;
            if on {
                let dll = this_dll().ok_or(Error::from(E_FAIL))?;
                let k = create_key(HKEY_CURRENT_USER, &key).map_err(|e| Error::from(e.to_hresult()))?;
                set_str(k, None, c.name)?;
                let _ = RegCloseKey(k);
                let k = create_key(HKEY_CURRENT_USER, &format!("{key}\\InprocServer32")).map_err(|e| Error::from(e.to_hresult()))?;
                set_str(k, None, &dll)?;
                set_str(k, Some("ThreadingModel"), "Both")?;
                let _ = RegCloseKey(k);
            }
            // the camera list is CLSID_VideoInputDeviceCategory's instances under HKCR; with HKCR pointed at the
            // user's classes, the filter mapper writes them there (with the FilterData it builds) instead of HKLM
            let classes = create_key(HKEY_CURRENT_USER, "Software\\Classes").map_err(|e| Error::from(e.to_hresult()))?;
            RegOverridePredefKey(HKEY_CLASSES_ROOT, Some(classes)).ok()?;
            let name = wide(c.name);
            let inst = wide(&clsid_s);
            let r = if on {
                let types = [
                    REGPINTYPES { clsMajorType: &MEDIATYPE_Video, clsMinorType: &MEDIASUBTYPE_RGB32 },
                    REGPINTYPES { clsMajorType: &MEDIATYPE_Video, clsMinorType: &MEDIASUBTYPE_ARGB32 },
                    REGPINTYPES { clsMajorType: &MEDIATYPE_Video, clsMinorType: &MEDIASUBTYPE_RGB24 },
                ];
                let pins = REGFILTERPINS2 {
                    dwFlags: REG_PINFLAG_B_OUTPUT.0 as u32,
                    cInstances: 1,
                    nMediaTypes: types.len() as u32,
                    lpMediaType: types.as_ptr(),
                    nMediums: 0,
                    lpMedium: std::ptr::null(),
                    clsPinCategory: &PIN_CATEGORY_CAPTURE,
                };
                let rf2 = REGFILTER2 {
                    dwVersion: 2,
                    dwMerit: MERIT_DO_NOT_USE.0 as u32,
                    Anonymous: REGFILTER2_0 { Anonymous2: REGFILTER2_0_1 { cPins2: 1, rgPins2: &pins } },
                };
                mapper.RegisterFilter(&clsid, PCWSTR(name.as_ptr()), None, &CLSID_VideoInputDeviceCategory, PCWSTR(inst.as_ptr()), &rf2)
            } else {
                mapper.UnregisterFilter(&CLSID_VideoInputDeviceCategory, PCWSTR(inst.as_ptr()), &clsid)
            };
            let _ = RegOverridePredefKey(HKEY_CLASSES_ROOT, None);
            let _ = RegCloseKey(classes);
            if !on {
                let k = wide(&key);
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
            }
            r
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        r
    }
}
