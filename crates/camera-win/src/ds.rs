//! Capture through DirectShow, for the cameras Media Foundation does not list: virtual cameras made as
//! DirectShow sources (OBS Virtual Camera, Yorishiro's own, other VTuber apps' cameras). A capture graph from the
//! device to the Sample Grabber (asked for RGB24, so DirectShow puts in whatever converter the device needs) to a
//! null renderer; the grabber hands each frame to a callback on the graph's streaming thread.
//!
//! The Sample Grabber's interfaces are no longer in the SDK headers (qedit.h); qedit.dll still ships with Windows
//! and they are declared here from their documented layout.

#![allow(non_snake_case)]

use crate::{Camera, Frame, Shared};
use yorishiro_tracking::image::Image;
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;
use windows::core::{implement, interface, IUnknown, IUnknown_Vtbl, Interface, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, CLSID_SystemDeviceEnum, CLSID_VideoInputDeviceCategory,
    FORMAT_VideoInfo, MEDIASUBTYPE_RGB24, MEDIATYPE_Video, PIN_CATEGORY_CAPTURE, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IEnumMoniker, IMoniker, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

const CLSID_SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);
const CLSID_NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

#[interface("6B652FFF-11FE-4fce-92AD-0266B5D7C78F")]
unsafe trait ISampleGrabber: IUnknown {
    fn SetOneShot(&self, oneshot: BOOL) -> HRESULT;
    fn SetMediaType(&self, mt: *const AM_MEDIA_TYPE) -> HRESULT;
    fn GetConnectedMediaType(&self, mt: *mut AM_MEDIA_TYPE) -> HRESULT;
    fn SetBufferSamples(&self, buffer: BOOL) -> HRESULT;
    fn GetCurrentBuffer(&self, size: *mut i32, buffer: *mut i32) -> HRESULT;
    fn GetCurrentSample(&self, sample: *mut *mut c_void) -> HRESULT;
    fn SetCallback(&self, callback: *mut c_void, which: i32) -> HRESULT;
}

#[interface("0579154A-2B53-4994-B0D0-E773148EFF85")]
unsafe trait ISampleGrabberCB: IUnknown {
    fn SampleCB(&self, time: f64, sample: *mut c_void) -> HRESULT;
    fn BufferCB(&self, time: f64, buffer: *mut u8, len: i32) -> HRESULT;
}

#[implement(ISampleGrabberCB)]
struct Grab {
    shared: Arc<Shared>,
    width: usize,
    height: usize,
    /// rows bottom up (a positive biHeight), as RGB24 usually comes
    bottom_up: bool,
    sequence: std::sync::atomic::AtomicU64,
}

impl ISampleGrabberCB_Impl for Grab_Impl {
    unsafe fn SampleCB(&self, _time: f64, _sample: *mut c_void) -> HRESULT {
        S_OK
    }

    unsafe fn BufferCB(&self, _time: f64, buffer: *mut u8, len: i32) -> HRESULT {
        let (w, h) = (self.width, self.height);
        let stride = (w * 3 + 3) & !3;
        if buffer.is_null() || (len as usize) < stride * h {
            return S_OK;
        }
        let data = unsafe { std::slice::from_raw_parts(buffer, stride * h) };
        let mut img = Image::new(w, h);
        for y in 0..h {
            let src = &data[(if self.bottom_up { h - 1 - y } else { y }) * stride..][..w * 3];
            let dst = &mut img.rgb[y * w * 3..][..w * 3];
            for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
        }
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        self.shared.latest.lock().unwrap().0 = Some(Frame { image: img, sequence, at: Instant::now() });
        self.shared.fresh.notify_all();
        S_OK
    }
}

fn start() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// The DirectShow video capture devices: (friendly name, moniker), in the system's order
fn devices() -> Vec<(String, IMoniker)> {
    start();
    let mut out = vec![];
    unsafe {
        let Ok(dev_enum) = CoCreateInstance::<_, ICreateDevEnum>(&CLSID_SystemDeviceEnum, None, CLSCTX_INPROC_SERVER) else { return out };
        let mut em: Option<IEnumMoniker> = None;
        if dev_enum.CreateClassEnumerator(&CLSID_VideoInputDeviceCategory, &mut em, 0).is_err() {
            return out;
        }
        let Some(em) = em else { return out }; // S_FALSE: the category is empty
        loop {
            let mut m = [None];
            if em.Next(&mut m, None) != S_OK {
                break;
            }
            let Some(m) = m[0].take() else { break };
            let name = m.BindToStorage::<_, _, IPropertyBag>(None, None).ok().and_then(|bag| {
                let mut v = VARIANT::default();
                let key: Vec<u16> = "FriendlyName".encode_utf16().chain(Some(0)).collect();
                bag.Read(PCWSTR(key.as_ptr()), &mut v, None).ok()?;
                Some(v.to_string())
            });
            out.push((name.unwrap_or_else(|| "camera".into()), m));
        }
    }
    out
}

/// The DirectShow capture devices' names
pub fn names() -> Vec<String> {
    devices().into_iter().map(|(n, _)| n).collect()
}

unsafe fn free_mt(mt: *mut AM_MEDIA_TYPE) {
    unsafe {
        if !(*mt).pbFormat.is_null() {
            CoTaskMemFree(Some((*mt).pbFormat as _));
        }
        if let Some(u) = (*mt).pUnk.take() {
            drop(u);
        }
        CoTaskMemFree(Some(mt as _));
    }
}

/// Ask the source's capture pin for the size nearest width x height (VIDEOINFOHEADER modes), at fps
unsafe fn set_size(cgb: &ICaptureGraphBuilder2, source: &IBaseFilter, width: u32, height: u32, fps: u32) {
    unsafe {
        let mut p = std::ptr::null_mut();
        if cgb.FindInterface(Some(&PIN_CATEGORY_CAPTURE), Some(&MEDIATYPE_Video), source, &IAMStreamConfig::IID, &mut p).is_err() {
            return;
        }
        let cfg = IAMStreamConfig::from_raw(p);
        let (mut n, mut size) = (0, 0);
        if cfg.GetNumberOfCapabilities(&mut n, &mut size).is_err() {
            return;
        }
        let mut caps = vec![0u8; size.max(0) as usize + 64];
        let mut best: Option<(i64, i32)> = None;
        for i in 0..n {
            let mut mt = std::ptr::null_mut();
            if cfg.GetStreamCaps(i, &mut mt, caps.as_mut_ptr()).is_err() || mt.is_null() {
                continue;
            }
            if (*mt).formattype == FORMAT_VideoInfo && !(*mt).pbFormat.is_null() {
                let vih = &*((*mt).pbFormat as *const VIDEOINFOHEADER);
                let d = (vih.bmiHeader.biWidth as i64 * vih.bmiHeader.biHeight.abs() as i64 - width as i64 * height as i64).abs();
                if best.map(|(b, _)| d < b).unwrap_or(true) {
                    best = Some((d, i));
                }
            }
            free_mt(mt);
        }
        if let Some((_, i)) = best {
            let mut mt = std::ptr::null_mut();
            if cfg.GetStreamCaps(i, &mut mt, caps.as_mut_ptr()).is_ok() && !mt.is_null() {
                let vih = &mut *((*mt).pbFormat as *mut VIDEOINFOHEADER);
                vih.AvgTimePerFrame = 10_000_000 / fps.max(1) as i64;
                let _ = cfg.SetFormat(mt);
                free_mt(mt);
            }
        }
    }
}

struct Graph {
    control: IMediaControl,
    // kept alive while the graph runs
    _grabber: ISampleGrabber,
    _callback: ISampleGrabberCB,
}

fn build(moniker: &IMoniker, shared: Arc<Shared>, width: u32, height: u32, fps: u32) -> Result<(Graph, String), String> {
    let e = |w: &'static str| move |x: windows::core::Error| format!("{w}: {x}");
    unsafe {
        let graph: IGraphBuilder = CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER).map_err(e("filter graph"))?;
        let cgb: ICaptureGraphBuilder2 = CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER).map_err(e("capture graph"))?;
        cgb.SetFiltergraph(&graph).map_err(e("capture graph"))?;
        let source: IBaseFilter = moniker.BindToObject(None, None).map_err(e("opening the camera"))?;
        graph.AddFilter(&source, windows::core::w!("camera")).map_err(e("adding the camera"))?;
        let grab_filter: IBaseFilter = CoCreateInstance(&CLSID_SAMPLE_GRABBER, None, CLSCTX_INPROC_SERVER).map_err(e("the Sample Grabber (qedit.dll)"))?;
        let grabber: ISampleGrabber = grab_filter.cast().map_err(e("the Sample Grabber"))?;
        let mut mt = AM_MEDIA_TYPE { majortype: MEDIATYPE_Video, subtype: MEDIASUBTYPE_RGB24, formattype: FORMAT_VideoInfo, ..Default::default() };
        grabber.SetMediaType(&mt).ok().map_err(e("RGB24"))?;
        graph.AddFilter(&grab_filter, windows::core::w!("grabber")).map_err(e("adding the grabber"))?;
        let null: IBaseFilter = CoCreateInstance(&CLSID_NULL_RENDERER, None, CLSCTX_INPROC_SERVER).map_err(e("null renderer"))?;
        graph.AddFilter(&null, windows::core::w!("null")).map_err(e("adding the null renderer"))?;
        set_size(&cgb, &source, width, height, fps);
        cgb.RenderStream(Some(&PIN_CATEGORY_CAPTURE), &MEDIATYPE_Video, &source, &grab_filter, &null).map_err(e("connecting the camera"))?;
        grabber.GetConnectedMediaType(&mut mt).ok().map_err(e("the connected format"))?;
        if mt.formattype != FORMAT_VideoInfo || mt.pbFormat.is_null() {
            return Err("the camera's format has no VIDEOINFOHEADER".into());
        }
        let vih = &*(mt.pbFormat as *const VIDEOINFOHEADER);
        let (w, h) = (vih.bmiHeader.biWidth as usize, vih.bmiHeader.biHeight.unsigned_abs() as usize);
        let bottom_up = vih.bmiHeader.biHeight > 0;
        let got_fps = if vih.AvgTimePerFrame > 0 { 1e7 / vih.AvgTimePerFrame as f64 } else { 0.0 };
        CoTaskMemFree(Some(mt.pbFormat as _));
        let callback: ISampleGrabberCB = Grab { shared, width: w, height: h, bottom_up, sequence: 0.into() }.into();
        grabber.SetBufferSamples(false.into()).ok().map_err(e("grabber"))?;
        grabber.SetOneShot(false.into()).ok().map_err(e("grabber"))?;
        grabber.SetCallback(callback.as_raw(), 1).ok().map_err(e("grabber callback"))?;
        let control: IMediaControl = graph.cast().map_err(e("media control"))?;
        control.Run().map_err(e("starting the camera"))?;
        Ok((Graph { control, _grabber: grabber, _callback: callback }, format!("RGB24 {w}x{h} {got_fps:.0} fps")))
    }
}

impl Camera {
    /// DirectShow capture device <index> (DirectShow's order, names()).
    pub fn open_directshow(index: usize, width: u32, height: u32, fps: u32) -> std::io::Result<Self> {
        let shared = Arc::new(Shared { latest: Mutex::new((None, None)), fresh: Condvar::new(), stop: std::sync::atomic::AtomicBool::new(false) });
        let s = shared.clone();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        // the graph is made, run and stopped on this thread; frames arrive on DirectShow's streaming thread
        let thread = std::thread::Builder::new().name("camera".into()).spawn(move || {
            let Some((name, moniker)) = devices().into_iter().nth(index) else {
                let _ = tx.send(Err(format!("no DirectShow camera {index}")));
                return;
            };
            let graph = match build(&moniker, s.clone(), width, height, fps) {
                Ok((g, mode)) => {
                    let _ = tx.send(Ok(format!("{mode} ({name}, DirectShow)")));
                    g
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("DirectShow camera {index} ({name}): {e}")));
                    return;
                }
            };
            while !s.stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            unsafe {
                let _ = graph.control.Stop();
            }
        })?;
        match rx.recv() {
            Ok(Ok(mode)) => Ok(Self { shared, thread: Some(thread), mode }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(std::io::Error::other(e))
            }
            Err(_) => Err(std::io::Error::other(format!("DirectShow camera {index}: the camera thread ended"))),
        }
    }
}
