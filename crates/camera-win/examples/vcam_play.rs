//! Plays a recording into Yorishiro's virtual camera (crates/vcam-win) on Windows, so any program that reads
//! DirectShow cameras (VTube Studio, OBS, Yorishiro's tracker) sees the same frames at their recorded times; the
//! Windows counterpart of tools/virtual_cam.sh.
//!   vcam_play <recording dir[;dir...]> <yorishiro-cam.dll> [camera 0|1] [loops, 0 = forever] [--register-only|--unregister]
//! Registers the camera for this user (vcam_register in the DLL) and leaves it registered; --unregister takes it away.
#[cfg(not(windows))]
fn main() {
    eprintln!("vcam_play is Windows only (on Linux use tools/virtual_cam.sh)");
}

#[cfg(windows)]
#[path = "../../vcam-win/src/proto.rs"]
mod proto;

#[cfg(windows)]
fn main() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::core::{HRESULT, PCSTR, PCWSTR};
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_ALL_ACCESS, PAGE_READWRITE};
    use windows::Win32::System::SystemInformation::GetTickCount64;

    let a: Vec<String> = std::env::args().collect();
    // several recordings separated by ';' play one after another in each loop, without a gap in the camera
    let dirs: Vec<std::path::PathBuf> = a[1].split(';').map(std::path::PathBuf::from).collect();
    let cam: u32 = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let loops: u32 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let register = |on: bool| unsafe {
        let p = wide(&a[2]);
        let lib = LoadLibraryW(PCWSTR(p.as_ptr())).expect("loading the camera DLL");
        let f = GetProcAddress(lib, PCSTR(c"vcam_register".as_ptr() as *const u8)).expect("vcam_register");
        let f: extern "system" fn(u32, windows::core::BOOL) -> HRESULT = std::mem::transmute(f);
        f(cam, on.into()).ok().expect("registering the camera");
    };
    if a.iter().any(|x| x == "--unregister") {
        register(false);
        println!("camera {} unregistered", proto::CAMS[cam as usize].name);
        return;
    }
    register(true);
    println!("camera {} registered", proto::CAMS[cam as usize].name);
    if a.iter().any(|x| x == "--register-only") {
        return;
    }

    let mut list: Vec<(std::path::PathBuf, u64, String, usize)> = vec![]; // (frame file, ms from the loop's start, recording, frame)
    let mut offset = 0u64;
    for dir in &dirs {
        let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        let times: Vec<u64> = meta["timestamps_ms"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        for (i, t) in times.iter().enumerate() {
            let rec = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            list.push((dir.join(format!("frames/{i:05}.jpg")), offset + t - times[0], rec, i));
        }
        println!("{}: {} frames, {:.1} s from {:.1} s", dir.display(), times.len(), (times[times.len() - 1] - times[0]) as f64 / 1000.0,
                 offset as f64 / 1000.0);
        offset += times[times.len() - 1] - times[0] + 34;
    }
    // each frame is decoded before its time comes (a 1080p JPEG takes about 10 ms), then shown on time
    let mut late = 0;

    let c = &proto::CAMS[cam as usize];
    let hd = unsafe {
        let name = wide(c.map);
        let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, proto::MAP_SIZE as u32, PCWSTR(name.as_ptr())).unwrap();
        let v = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, proto::MAP_SIZE);
        assert!(!v.Value.is_null());
        proto::Header(v.Value as *mut u8)
    };
    if hd.seq().load(Ordering::Acquire) & 1 == 1 {
        hd.seq().fetch_add(1, Ordering::AcqRel);
    }
    hd.magic().store(proto::MAGIC, Ordering::Release);
    let mut lp = 0;
    // VCAM_PLAY_FRAMES=<file>: every frame as it went out (Unix ms, loop, recording, frame), for exact alignment
    let mut frames_log = std::env::var("VCAM_PLAY_FRAMES").ok().map(|p| {
        let mut f = std::io::BufWriter::new(std::fs::File::create(p).unwrap());
        use std::io::Write;
        let _ = writeln!(f, "unix_ms,loop,recording,frame");
        f
    });
    // VCAM_PLAY_LOG=<file>: each loop's start (Unix ms), to line the recordings up with what readers logged
    let mut log = std::env::var("VCAM_PLAY_LOG").ok().map(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap());
    loop {
        let start = Instant::now();
        if let Some(l) = log.as_mut() {
            use std::io::Write;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
            let _ = writeln!(l, "{now} loop {} {}", lp + 1, a[1]);
            let _ = l.flush();
        }
        for (file, at, rec, index) in &list {
            // the camera stretches what it is given to 16:9: fit each picture into 1920 x 1080 keeping its shape, black
            // around it (tall phone videos and 4:3 ones stay undistorted; track_camera's FIT=1920x1080 does the same)
            let f = letterbox(&image::open(file).unwrap().to_rgba8(), proto::MAX_W as u32, proto::MAX_H as u32);
            let (w, h) = f.dimensions();
            let (ow, oh) = (w, h);
            let due = Duration::from_millis(*at);
            match due.checked_sub(start.elapsed()) {
                Some(wait) => std::thread::sleep(wait),
                None => late += 1,
            }
            hd.seq().fetch_add(1, Ordering::AcqRel);
            hd.width().store(ow, Ordering::Relaxed);
            hd.height().store(oh, Ordering::Relaxed);
            hd.bg().store(0, Ordering::Relaxed);
            unsafe {
                for y in 0..oh as usize {
                    let row = &f.as_raw()[y * w as usize * 4..][..ow as usize * 4];
                    std::ptr::copy_nonoverlapping(row.as_ptr(), hd.pixels().add(y * ow as usize * 4), row.len());
                }
            }
            hd.seq().fetch_add(1, Ordering::AcqRel);
            hd.frame_tick().store(unsafe { GetTickCount64() }, Ordering::Release);
            if let Some(f) = frames_log.as_mut() {
                use std::io::Write;
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
                let _ = writeln!(f, "{now},{},{rec},{index}", lp + 1);
            }
        }
        lp += 1;
        if let Some(f) = frames_log.as_mut() {
            use std::io::Write;
            let _ = f.flush();
        }
        println!("loop {lp} done in {:.1} s ({late} frames late so far)", start.elapsed().as_secs_f64());
        if loops != 0 && lp >= loops {
            break;
        }
    }
}

/// The picture scaled to fit w x h (bilinear), centred on black
#[cfg(windows)]
fn letterbox(img: &image::RgbaImage, w: u32, h: u32) -> image::RgbaImage {
    if img.dimensions() == (w, h) {
        return img.clone();
    }
    let k = (w as f64 / img.width() as f64).min(h as f64 / img.height() as f64);
    let (sw, sh) = (((img.width() as f64 * k).round() as u32).max(1), ((img.height() as f64 * k).round() as u32).max(1));
    let small = image::imageops::resize(img, sw, sh, image::imageops::FilterType::Triangle);
    let mut out = image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 255]));
    image::imageops::overlay(&mut out, &small, ((w - sw) / 2) as i64, ((h - sh) / 2) as i64);
    out
}
