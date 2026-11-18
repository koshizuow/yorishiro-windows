//! SpoutStageOut: sends the stage to Spout2 receivers (OBS's Spout2 plugin, other VTuber tools) on Windows, with
//! alpha. Written from the Spout2 protocol, without the Spout SDK:
//!
//! - a Direct3D 11 texture shared with a legacy (KMT) share handle, which receivers open;
//! - a file mapping named after the sender: SharedTextureInfo { u32 share handle, width, height, DXGI format,
//!   usage, wchar description[128], u32 partner id } = 280 bytes, read by receivers every frame (so a new size
//!   reaches them when the texture is recreated);
//! - "SpoutSenderNames": MAX_SENDERS slots of 256 bytes, the senders' names sorted, the first empty slot ending the
//!   list, guarded by the mutex "SpoutSenderNames_mutex"; "ActiveSenderName" (256 bytes), the default sender;
//! - "<name>_SpoutAccessMutex", held while the texture is written.
//!
//! Godot's Vulkan device on Windows does not enable VK_KHR_external_memory_win32, so the frame cannot be shared on
//! the graphics card: the GDScript side reads the stage back with RenderingDevice.texture_get_data_async (no stall)
//! and send() uploads the RGBA8 bytes into the shared texture as B8G8R8A8_UNORM, the format Spout receivers
//! expect (OBS's plugin copies into a BGRA texture and showed black for an RGBA sender).
//! Adapted from an earlier avatar app's sender (same author).

use godot::prelude::*;

#[cfg(windows)]
mod gpu;
#[cfg(windows)]
pub mod nvprofile;

struct SpoutExtension;

#[gdextension]
unsafe impl ExtensionLibrary for SpoutExtension {}

#[derive(GodotClass)]
#[class(base=RefCounted, init)]
pub struct SpoutStageOut {
    #[cfg(windows)]
    sender: Option<win::Sender>,
    /// the GPU path (Direct3D 12 renderer), instead of sender
    #[cfg(windows)]
    gpu: Option<gpu::Gpu>,
    name: String,
    frames: u64,
    error: String,
}

#[godot_api]
impl SpoutStageOut {
    /// Registers nothing yet: the sender appears with the first frame, when its size is known. Returns an error text.
    #[func]
    fn start(&mut self, name: GString) -> GString {
        self.stop();
        self.name = name.to_string();
        #[cfg(not(windows))]
        return GString::from("Spout2 exists only on Windows");
        #[cfg(windows)]
        match win::taken(&self.name) {
            true => GString::from(format!("another Spout sender is already called {}", self.name).as_str()),
            false => GString::new(),
        }
    }

    /// One frame: RGBA8, rows packed, width x height. Returns an error text.
    #[func]
    fn send(&mut self, rgba: PackedByteArray, width: i64, height: i64) -> GString {
        let (w, h) = (width as u32, height as u32);
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return GString::from("frame size and data do not match");
        }
        #[cfg(not(windows))]
        return GString::from("Spout2 exists only on Windows");
        #[cfg(windows)]
        {
            if self.name.is_empty() {
                return GString::from("not started");
            }
            let result = match &mut self.sender {
                Some(s) => s.resize(w, h),
                None => win::Sender::new(&self.name, w, h, None).map(|s| {
                    self.sender = Some(s);
                }),
            }
            .and_then(|_| self.sender.as_mut().unwrap().send(rgba.as_slice()));
            match result {
                Ok(()) => {
                    self.frames += 1;
                    GString::new()
                }
                Err(e) => {
                    self.sender = None;
                    GString::from(format!("Direct3D 11: {e}").as_str())
                }
            }
        }
    }

    /// The GPU path (Godot on Direct3D 12): make the shared texture for a stage of width x height on Godot's device and
    /// return its ID3D12Resource pointer for RenderingDevice.texture_create_from_extension; 0 and last_error() if it
    /// cannot. A new size makes a new texture (wrap it again).
    #[func]
    fn gpu_prepare(&mut self, width: i64, height: i64) -> i64 {
        #[cfg(not(windows))]
        {
            let _ = (width, height);
            self.error = "Spout2 exists only on Windows".into();
            return 0;
        }
        #[cfg(windows)]
        {
            use godot::classes::rendering_device::DriverResource;
            use godot::classes::RenderingServer;
            let (w, h) = (width as u32, height as u32);
            if let Some(g) = &mut self.gpu {
                return match g.resize(w, h) {
                    Ok(()) => g.image() as i64,
                    Err(e) => {
                        self.gpu = None;
                        self.error = format!("Direct3D: {e}");
                        0
                    }
                };
            }
            let Some(rd) = RenderingServer::singleton().get_rendering_device() else {
                self.error = "no RenderingDevice".into();
                return 0;
            };
            let dev = rd.get_driver_resource(DriverResource::LOGICAL_DEVICE, Rid::Invalid, 0);
            let queue = rd.get_driver_resource(DriverResource::COMMAND_QUEUE, Rid::Invalid, 0);
            if dev == 0 || queue == 0 {
                self.error = "the renderer gave no device or queue".into();
                return 0;
            }
            self.sender = None;
            match gpu::Gpu::new(&self.name, dev, queue, w, h) {
                Ok(g) => {
                    let image = g.image() as i64;
                    self.gpu = Some(g);
                    image
                }
                Err(e) => {
                    self.error = format!("Direct3D: {e}");
                    0
                }
            }
        }
    }

    /// The GPU path, after Godot submitted a frame that copied the stage into the shared texture. Returns an error
    /// text.
    #[func]
    fn gpu_frame(&mut self) -> GString {
        #[cfg(windows)]
        if let Some(g) = &mut self.gpu {
            return match g.frame() {
                Ok(()) => {
                    self.frames += 1;
                    GString::new()
                }
                Err(e) => {
                    self.gpu = None;
                    GString::from(format!("Direct3D: {e}").as_str())
                }
            };
        }
        GString::from("the GPU path is not prepared")
    }

    #[func]
    fn last_error(&self) -> GString {
        GString::from(self.error.as_str())
    }

    /// "sending WxH, N frames" or "waiting for the first frame"
    #[func]
    fn state(&self) -> GString {
        #[cfg(windows)]
        if let Some(g) = &self.gpu {
            return GString::from(format!("sending {}x{} on the GPU, {} frames", g.width, g.height, self.frames).as_str());
        }
        #[cfg(windows)]
        if let Some(s) = &self.sender {
            return GString::from(format!("sending {}x{}, {} frames", s.width, s.height, self.frames).as_str());
        }
        GString::from("waiting for the first frame")
    }

    #[func]
    fn stop(&mut self) {
        #[cfg(windows)]
        {
            self.sender = None;
            self.gpu = None;
        }
        self.frames = 0;
    }
}

/// VirtualCameraOut: the app's side of the virtual camera (crates/vcam-win, a DirectShow source that OBS, Discord,
/// Zoom and browsers list as "Yorishiro"). install() copies the camera DLL to %LOCALAPPDATA%\Yorishiro and registers
/// it for this user (no administrator); send() writes frames into the shared map it reads, only while a program has
/// the camera open.
#[derive(GodotClass)]
#[class(base=RefCounted, init)]
pub struct VirtualCameraOut {
    #[cfg(windows)]
    cam: Option<cam::Cam>,
}

#[godot_api]
impl VirtualCameraOut {
    /// Install and register the camera DLL at dll_path as camera number index (0: "Yorishiro", 1: "Yorishiro 2"),
    /// open its shared map. Returns an error text.
    #[func]
    fn install(&mut self, dll_path: GString, index: i64) -> GString {
        #[cfg(not(windows))]
        return GString::from(format!("the virtual camera is Windows only ({dll_path} {index})").as_str());
        #[cfg(windows)]
        match cam::install(&dll_path.to_string(), index as u32).and_then(|_| cam::Cam::new(index as usize)) {
            Ok(c) => {
                self.cam = Some(c);
                GString::new()
            }
            Err(e) => GString::from(e.as_str()),
        }
    }

    /// whether a program read the camera in the last seconds (send only then)
    #[func]
    fn wanted(&self) -> bool {
        #[cfg(windows)]
        if let Some(c) = &self.cam {
            return c.wanted();
        }
        false
    }

    /// One frame, RGBA8 premultiplied (as the stage draws), rows packed; shown over bg (0xRRGGBB) where the
    /// receiving program takes no alpha
    #[func]
    fn send(&mut self, rgba: PackedByteArray, width: i64, height: i64, bg: i64) {
        #[cfg(windows)]
        if let Some(c) = &mut self.cam {
            c.send(rgba.as_slice(), width as usize, height as usize, bg as u32);
        }
        #[cfg(not(windows))]
        let _ = (rgba, width, height, bg);
    }

    /// Take this user's registration of camera index away (the DLL stays until the next install cleans it)
    #[func]
    fn uninstall(&mut self, dll_path: GString, index: i64) -> GString {
        #[cfg(windows)]
        {
            self.cam = None;
            if let Err(e) = cam::register(std::path::Path::new(&dll_path.to_string()), index as u32, false) {
                return GString::from(e.as_str());
            }
        }
        #[cfg(not(windows))]
        let _ = (dll_path, index);
        GString::new()
    }
}

/// the camera's shared-map layout, shared with the DLL
#[cfg(windows)]
#[path = "../../vcam-win/src/proto.rs"]
mod vcam_proto;

#[cfg(windows)]
mod cam {
    use super::vcam_proto as proto;

    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use windows::core::{HRESULT, PCSTR, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_ALL_ACCESS, PAGE_READWRITE};
    use windows::Win32::System::SystemInformation::GetTickCount64;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// FNV-1a: the copy's file name carries it, so a new build never overwrites a DLL a program has loaded
    fn hash(b: &[u8]) -> u64 {
        b.iter().fold(0xcbf29ce484222325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x100000001b3))
    }

    /// call the DLL's vcam_register(cam, on)
    pub fn register(path: &Path, cam: u32, on: bool) -> Result<(), String> {
        unsafe {
            let p = wide(&path.to_string_lossy());
            let lib = LoadLibraryW(PCWSTR(p.as_ptr())).map_err(|e| format!("loading {}: {e}", path.display()))?;
            let r = match GetProcAddress(lib, PCSTR(c"vcam_register".as_ptr() as *const u8)) {
                Some(f) => {
                    let f: extern "system" fn(u32, windows::core::BOOL) -> HRESULT = std::mem::transmute(f);
                    f(cam, on.into()).ok().map_err(|e| format!("registering the camera: {e}"))
                }
                None => Err("the camera DLL has no vcam_register".into()),
            };
            let _ = FreeLibrary(lib);
            r
        }
    }

    /// copy the DLL where it stays (if this build's copy is not there yet), register it, delete older copies that
    /// no program holds
    pub fn install(src: &str, cam: u32) -> Result<PathBuf, String> {
        let dll = std::fs::read(src).map_err(|e| format!("{src}: {e}"))?;
        let d = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Yorishiro")).ok_or("no LOCALAPPDATA")?;
        std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        let file = format!("yorishiro-cam-{:016x}.dll", hash(&dll));
        let path = d.join(&file);
        if std::fs::read(&path).ok().as_deref() != Some(&dll[..]) {
            let tmp = d.join(format!("{file}.tmp"));
            std::fs::write(&tmp, &dll).map_err(|e| format!("{}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        register(&path, cam, true)?;
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("yorishiro-cam-") && n != file {
                    let _ = std::fs::remove_file(e.path()); // fails while a program has it loaded; next time then
                }
            }
        }
        Ok(path)
    }

    pub struct Cam {
        _map: HANDLE,
        hd: proto::Header,
        buf: Vec<u8>,
    }

    impl Drop for Cam {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self._map);
            }
        }
    }

    impl Cam {
        pub fn new(cam: usize) -> Result<Cam, String> {
            let c = proto::CAMS.get(cam).ok_or("no such camera")?;
            unsafe {
                let name = wide(c.map);
                let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, proto::MAP_SIZE as u32, PCWSTR(name.as_ptr()))
                    .map_err(|e| e.to_string())?;
                let v = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, proto::MAP_SIZE);
                if v.Value.is_null() {
                    let _ = CloseHandle(map);
                    return Err("mapping the camera's memory failed".into());
                }
                let hd = proto::Header(v.Value as *mut u8);
                // a camera may still hold the map from an earlier run: its seq must stay even
                if hd.seq().load(Ordering::Acquire) & 1 == 1 {
                    hd.seq().fetch_add(1, Ordering::AcqRel);
                }
                hd.magic().store(proto::MAGIC, Ordering::Release);
                Ok(Cam { _map: map, hd, buf: Vec::new() })
            }
        }

        pub fn wanted(&self) -> bool {
            let now = unsafe { GetTickCount64() };
            now.saturating_sub(self.hd.read_tick().load(Ordering::Acquire)) < proto::IDLE_MS
        }

        /// premultiplied RGBA w x h to straight alpha, nearest-sampled down to fit MAX_W x MAX_H
        pub fn send(&mut self, rgba: &[u8], w: usize, h: usize, bg: u32) {
            if w == 0 || h == 0 || rgba.len() < w * h * 4 {
                return;
            }
            let k = (w as f64 / proto::MAX_W as f64).max(h as f64 / proto::MAX_H as f64).max(1.0);
            let (ow, oh) = (((w as f64 / k) as usize).max(1), ((h as f64 / k) as usize).max(1));
            self.buf.resize(ow * oh * 4, 0);
            for oy in 0..oh {
                let sy = oy * h / oh;
                for ox in 0..ow {
                    let sx = ox * w / ow;
                    let p = &rgba[(sy * w + sx) * 4..(sy * w + sx) * 4 + 4];
                    let o = &mut self.buf[(oy * ow + ox) * 4..(oy * ow + ox) * 4 + 4];
                    match p[3] {
                        0 => o.copy_from_slice(&[0, 0, 0, 0]),
                        255 => o.copy_from_slice(p),
                        a => {
                            let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                            o.copy_from_slice(&[un(p[0]), un(p[1]), un(p[2]), a]);
                        }
                    }
                }
            }
            let hd = &self.hd;
            hd.seq().fetch_add(1, Ordering::AcqRel); // odd: being written
            hd.width().store(ow as u32, Ordering::Relaxed);
            hd.height().store(oh as u32, Ordering::Relaxed);
            hd.bg().store(bg & 0xffffff, Ordering::Relaxed);
            unsafe { std::ptr::copy_nonoverlapping(self.buf.as_ptr(), hd.pixels(), ow * oh * 4) };
            hd.seq().fetch_add(1, Ordering::AcqRel);
            hd.frame_tick().store(unsafe { GetTickCount64() }, Ordering::Release);
        }
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use windows::core::{Interface, PCSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, INVALID_HANDLE_VALUE};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIResource};
    use windows::Win32::System::Memory::{
        CreateFileMappingA, MapViewOfFile, OpenFileMappingA, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS,
        PAGE_READWRITE,
    };
    use windows::Win32::System::Threading::{CreateMutexA, ReleaseMutex, WaitForSingleObject};

    const MAX_SENDERS: usize = 64; // Spout's default (it can be changed in the registry)
    const NAME_LEN: usize = 256;
    const INFO_SIZE: usize = 280;
    const FORMAT: u32 = DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32;

    struct Shm {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        size: usize,
    }

    impl Shm {
        fn open(name: &str, size: usize) -> windows::core::Result<Shm> {
            let cname = format!("{name}\0");
            unsafe {
                let handle = CreateFileMappingA(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size as u32, PCSTR(cname.as_ptr()))?;
                let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, size);
                if view.Value.is_null() {
                    let _ = CloseHandle(handle);
                    return Err(windows::core::Error::from_thread());
                }
                Ok(Shm { handle, view, size })
            }
        }
        fn bytes(&mut self) -> &mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.view.Value as *mut u8, self.size) }
        }
    }

    impl Drop for Shm {
        fn drop(&mut self) {
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub struct Mutex(HANDLE);

    impl Mutex {
        fn new(name: &str) -> windows::core::Result<Mutex> {
            let cname = format!("{name}\0");
            unsafe { Ok(Mutex(CreateMutexA(None, false, PCSTR(cname.as_ptr()))?)) }
        }
        /// hold it while f runs (or run f anyway after a short wait: a receiver that died holding it must not stop us)
        pub fn with<R>(&self, f: impl FnOnce() -> R) -> R {
            let got = unsafe { WaitForSingleObject(self.0, 67) }.0 == 0;
            let r = f();
            if got {
                unsafe {
                    let _ = ReleaseMutex(self.0);
                }
            }
            r
        }
    }

    impl Drop for Mutex {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn read_names(buf: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for slot in buf.chunks(NAME_LEN) {
            let end = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
            if end == 0 {
                break;
            }
            out.push(String::from_utf8_lossy(&slot[..end]).into_owned());
        }
        out
    }

    fn write_names(buf: &mut [u8], names: &[String]) {
        buf.fill(0);
        for (slot, n) in buf.chunks_mut(NAME_LEN).zip(names) {
            let b = n.as_bytes();
            let k = b.len().min(NAME_LEN - 1);
            slot[..k].copy_from_slice(&b[..k]);
        }
    }

    /// a live sender of that name (its info map exists; a stale name in the list alone does not count)
    pub fn taken(name: &str) -> bool {
        let cname = format!("{name}\0");
        match unsafe { OpenFileMappingA(FILE_MAP_ALL_ACCESS.0, false, PCSTR(cname.as_ptr())) } {
            Ok(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                true
            }
            Err(_) => false,
        }
    }

    pub struct Sender {
        name: String,
        pub width: u32,
        pub height: u32,
        pub dev: ID3D11Device,
        pub ctx: ID3D11DeviceContext,
        pub tex: ID3D11Texture2D,
        names: Shm,
        names_lock: Mutex,
        info: Shm,
        _active: Shm,
        pub access: Mutex,
        bgra: Vec<u32>,
    }

    unsafe fn shared_texture(dev: &ID3D11Device, width: u32, height: u32) -> windows::core::Result<(ID3D11Texture2D, u32)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.unwrap();
        // legacy share handles are 32-bit values, also in 64-bit processes
        let share = tex.cast::<IDXGIResource>()?.GetSharedHandle()?;
        Ok((tex, share.0 as usize as u32))
    }

    fn write_info(info: &mut Shm, share: u32, width: u32, height: u32) {
        let b = info.bytes();
        b.fill(0);
        b[0..4].copy_from_slice(&share.to_le_bytes());
        b[4..8].copy_from_slice(&width.to_le_bytes());
        b[8..12].copy_from_slice(&height.to_le_bytes());
        b[12..16].copy_from_slice(&FORMAT.to_le_bytes());
        for (i, c) in "Yorishiro".encode_utf16().enumerate() {
            b[20 + 2 * i..22 + 2 * i].copy_from_slice(&c.to_le_bytes());
        }
    }

    impl Sender {
        /// adapter: the graphics card to share on (Godot's, for the D3D12 path); None takes the default one
        pub fn new(name: &str, width: u32, height: u32, adapter: Option<&IDXGIAdapter>) -> windows::core::Result<Sender> {
            unsafe {
                let mut dev: Option<ID3D11Device> = None;
                let mut ctx: Option<ID3D11DeviceContext> = None;
                D3D11CreateDevice(
                    adapter,
                    if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )?;
                let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
                let (tex, share) = shared_texture(&dev, width, height)?;
                let mut info = Shm::open(name, INFO_SIZE)?;
                write_info(&mut info, share, width, height);

                let mut names = Shm::open("SpoutSenderNames", MAX_SENDERS * NAME_LEN)?;
                let names_lock = Mutex::new("SpoutSenderNames_mutex")?;
                names_lock.with(|| {
                    let mut list = read_names(names.bytes());
                    if !list.iter().any(|n| n == name) {
                        list.push(name.to_string());
                        list.sort(); // Spout keeps them in a std::set
                    }
                    write_names(names.bytes(), &list);
                });
                // the default sender for receivers that do not pick one; the map lives as long as the sender
                let mut active = Shm::open("ActiveSenderName", NAME_LEN)?;
                write_names(active.bytes(), &[name.to_string()]);
                let access = Mutex::new(&format!("{name}_SpoutAccessMutex"))?;
                Ok(Sender { name: name.to_string(), width, height, dev, ctx, tex, names, names_lock, info, _active: active, access, bgra: Vec::new() })
            }
        }

        /// a new texture and handle when the stage size changes; receivers see it in the info map
        pub fn resize(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
            if (width, height) == (self.width, self.height) {
                return Ok(());
            }
            let (tex, share) = unsafe { shared_texture(&self.dev, width, height)? };
            let (info, old) = (&mut self.info, &mut self.tex);
            self.access.with(|| {
                write_info(info, share, width, height);
                *old = tex;
            });
            (self.width, self.height) = (width, height);
            Ok(())
        }

        /// one frame, RGBA8 rows packed at width x height
        pub fn send(&mut self, rgba: &[u8]) -> windows::core::Result<()> {
            // red and blue swapped in 32-bit words (little endian: R is the low byte), vectorised by the compiler
            let n = (self.width * self.height) as usize;
            self.bgra.resize(n, 0);
            for (o, p) in self.bgra.iter_mut().zip(rgba.chunks_exact(4)) {
                let x = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                *o = (x & 0xFF00_FF00) | ((x >> 16) & 0xFF) | ((x & 0xFF) << 16);
            }
            let (ctx, tex, data, pitch) = (&self.ctx, &self.tex, &self.bgra, self.width * 4);
            self.access.with(|| unsafe {
                ctx.UpdateSubresource(tex, 0, None, data.as_ptr() as *const _, pitch, 0);
                ctx.Flush();
            });
            unsafe { self.dev.GetDeviceRemovedReason() }
        }
    }

    impl Drop for Sender {
        fn drop(&mut self) {
            let (names, name) = (&mut self.names, &self.name);
            self.names_lock.with(|| {
                let list: Vec<String> = read_names(names.bytes()).into_iter().filter(|n| n != name).collect();
                write_names(names.bytes(), &list);
            });
            // another sender is the default now, if any is left
            let first = read_names(self.names.bytes()).into_iter().next().unwrap_or_default();
            write_names(self._active.bytes(), &[first]);
        }
    }
}

/// NvidiaProfile: the "NVIDIA high performance mode" switch, a driver profile for one exe (src/nvprofile.rs). Off
/// Windows, or without an NVIDIA driver, available() is false.
#[derive(GodotClass)]
#[class(base=RefCounted, init)]
pub struct NvidiaProfile {}

#[godot_api]
impl NvidiaProfile {
    #[func]
    fn available(&self) -> bool {
        #[cfg(windows)]
        return nvprofile::available();
        #[cfg(not(windows))]
        false
    }

    /// whether the exe (a file name such as Yorishiro.exe) has the profile
    #[func]
    fn is_enabled(&self, exe: GString) -> bool {
        #[cfg(windows)]
        return nvprofile::is_enabled(&exe.to_string()).unwrap_or(false);
        #[cfg(not(windows))]
        {
            let _ = exe;
            false
        }
    }

    /// make or delete the profile; "" when it worked, else the reason
    #[func]
    fn set_enabled(&mut self, exe: GString, on: bool) -> GString {
        #[cfg(windows)]
        {
            let exe = exe.to_string();
            let r = if on { nvprofile::enable(&exe) } else { nvprofile::disable(&exe) };
            return match r {
                Ok(_) => GString::new(),
                Err(e) => GString::from(e.as_str()),
            };
        }
        #[cfg(not(windows))]
        {
            let _ = (exe, on);
            GString::from("Windows only")
        }
    }
}
