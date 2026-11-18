//! Media Foundation's source reader, synchronous, on the camera thread. Like the
//! V4L2 path: MJPG at the asked size and rate when the camera offers it, else YUY2, else NV12 (what many laptop
//! cameras give), decoded here so the tracker sees the same RGB as on Linux. The index is the place in Media
//! Foundation's list of video capture devices, then the DirectShow ones it does not list (camera_ds.rs: virtual
//! cameras such as OBS's).

use crate::{Camera, Frame, Shared};
use yorishiro_tracking::camera::{decode_mjpg, yuyv_to_rgb};
use yorishiro_tracking::image::Image;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;
use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// MF and COM for the calling thread (both count, so calling again is harmless)
fn start() -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)
    }
}

fn devices() -> windows::core::Result<Vec<(String, IMFActivate)>> {
    start()?;
    unsafe {
        let mut attr = None;
        MFCreateAttributes(&mut attr, 1)?;
        let attr = attr.unwrap();
        attr.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attr, &mut list, &mut count)?;
        let mut out = vec![];
        for i in 0..count as usize {
            if let Some(a) = (*list.add(i)).take() {
                let mut name = PWSTR::null();
                let mut len = 0u32;
                let n = if a.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len).is_ok() {
                    let s = name.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(name.0 as _));
                    s
                } else {
                    format!("camera {i}")
                };
                out.push((n, a));
            }
        }
        CoTaskMemFree(Some(list as _));
        Ok(out)
    }
}

#[derive(Clone, Copy)]
enum Source {
    Mf(usize),
    Ds(usize),
}

/// Every camera: Media Foundation's, then DirectShow's that Media Foundation does not have
fn all() -> Vec<(String, Source)> {
    let mf: Vec<String> = devices().map(|d| d.into_iter().map(|(n, _)| n).collect()).unwrap_or_default();
    let mut out: Vec<(String, Source)> = mf.iter().enumerate().map(|(i, n)| (n.clone(), Source::Mf(i))).collect();
    for (j, n) in crate::ds::names().into_iter().enumerate() {
        if !mf.contains(&n) {
            out.push((n, Source::Ds(j)));
        }
    }
    out
}

/// The capture devices' names, in index order
pub fn names() -> Vec<String> {
    all().into_iter().map(|(n, _)| n).collect()
}

/// The first camera that opens, skipping Yorishiro's own virtual cameras and infrared ones (Windows Hello). With
/// its index.
pub fn first_free(width: u32, height: u32, fps: u32) -> std::io::Result<(usize, Camera)> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "no camera found");
    for (i, name) in names().into_iter().enumerate() {
        let n = name.to_lowercase();
        if n.starts_with("yorishiro") || n.contains(" ir ") || n.ends_with(" ir camera") {
            continue;
        }
        match Camera::open(i, width, height, fps) {
            Ok(c) => return Ok((i, c)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Mjpg,
    Yuy2,
    Nv12,
}

struct Mode {
    kind: Kind,
    width: u32,
    height: u32,
    fps: f64,
    index: u32,
}

/// Every native mode the reader offers that we can decode
fn modes(reader: &IMFSourceReader) -> Vec<Mode> {
    let mut out = vec![];
    for index in 0.. {
        let Ok(t) = (unsafe { reader.GetNativeMediaType(STREAM, index) }) else { break };
        let Ok(sub) = (unsafe { t.GetGUID(&MF_MT_SUBTYPE) }) else { continue };
        let kind = match sub {
            s if s == MFVideoFormat_MJPG => Kind::Mjpg,
            s if s == MFVideoFormat_YUY2 => Kind::Yuy2,
            s if s == MFVideoFormat_NV12 => Kind::Nv12,
            _ => continue,
        };
        let size = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
        let rate = unsafe { t.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0);
        let (num, den) = ((rate >> 32) as f64, (rate & 0xffff_ffff).max(1) as f64);
        out.push(Mode { kind, width: (size >> 32) as u32, height: size as u32, fps: num / den, index });
    }
    out
}

/// The asked size if offered (else the nearest in pixels), at the rate nearest the asked one, MJPG before YUY2
/// before NV12
fn pick(modes: &[Mode], width: u32, height: u32, fps: u32) -> Option<&Mode> {
    let px = |m: &Mode| (m.width as i64 * m.height as i64 - width as i64 * height as i64).abs();
    let pref = |k: Kind| match k {
        Kind::Mjpg => 0,
        Kind::Yuy2 => 1,
        Kind::Nv12 => 2,
    };
    modes.iter().min_by(|a, b| {
        (px(a), ((a.fps - fps as f64).abs() * 100.0) as i64, pref(a.kind))
            .cmp(&(px(b), ((b.fps - fps as f64).abs() * 100.0) as i64, pref(b.kind)))
    })
}

/// NV12 (a Y plane, then U and V interleaved at half size; limited range, BT.601) to RGB, with the same fixed
/// point coefficients as yuyv_to_rgb
pub fn nv12_to_rgb(data: &[u8], width: usize, height: usize) -> Image {
    const SHIFT: i32 = 20;
    const CY: i32 = 1220542;
    const CUB: i32 = 2116026;
    const CUG: i32 = -409993;
    const CVG: i32 = -852492;
    const CVR: i32 = 1673527;
    let mut img = Image::new(width, height);
    let sat = |v: i32| (v >> SHIFT).clamp(0, 255) as u8;
    let (y_plane, uv) = data.split_at(width * height);
    let half = 1 << (SHIFT - 1);
    for row in 0..height {
        for col in 0..width {
            let c = (row / 2) * width + (col & !1);
            let (u, v) = (uv[c] as i32 - 128, uv[c + 1] as i32 - 128);
            let y = (y_plane[row * width + col] as i32 - 16).max(0) * CY;
            let o = (row * width + col) * 3;
            img.rgb[o] = sat(y + half + CVR * v);
            img.rgb[o + 1] = sat(y + half + CVG * v + CUG * u);
            img.rgb[o + 2] = sat(y + half + CUB * u);
        }
    }
    img
}

fn open_reader(index: usize, width: u32, height: u32, fps: u32) -> Result<(IMFSourceReader, Mode, String), String> {
    let e = |w: &'static str| move |x: windows::core::Error| format!("camera {index}: {w}: {x}");
    let devs = devices().map_err(e("listing cameras"))?;
    let (name, act) = devs.into_iter().nth(index).ok_or(format!("no camera {index}"))?;
    unsafe {
        let source: IMFMediaSource = act.ActivateObject().map_err(e("opening"))?;
        let mut attr = None;
        MFCreateAttributes(&mut attr, 1).map_err(e("attributes"))?;
        let attr = attr.unwrap();
        // no frames queued inside Media Foundation either: the newest one is what the tracker wants
        let _ = attr.SetUINT32(&MF_LOW_LATENCY, 1);
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attr).map_err(e("source reader"))?;
        let all = modes(&reader);
        if std::env::var_os("YORISHIRO_CAMERA_MODES").is_some() {
            for m in &all {
                let k = match m.kind {
                    Kind::Mjpg => "MJPG",
                    Kind::Yuy2 => "YUY2",
                    Kind::Nv12 => "NV12",
                };
                eprintln!("  {name} mode {}: {k} {}x{} {:.2} fps", m.index, m.width, m.height, m.fps);
            }
        }
        let m = pick(&all, width, height, fps).ok_or(format!("camera {index} ({name}) offers no MJPG, YUY2 or NV12"))?;
        let t = reader.GetNativeMediaType(STREAM, m.index).map_err(e("mode"))?;
        reader.SetCurrentMediaType(STREAM, None, &t).map_err(e("setting the mode"))?;
        let m = Mode { kind: m.kind, width: m.width, height: m.height, fps: m.fps, index: m.index };
        Ok((reader, m, name))
    }
}

impl Camera {
    /// Camera <index> (names()' order), asking for width x height at fps.
    pub fn open(index: usize, width: u32, height: u32, fps: u32) -> std::io::Result<Self> {
        match all().get(index).map(|x| x.1) {
            Some(Source::Mf(i)) => Self::open_mf(i, width, height, fps),
            Some(Source::Ds(j)) => Self::open_directshow(j, width, height, fps),
            None => Err(std::io::Error::other(format!("no camera {index}"))),
        }
    }

    /// Media Foundation's capture device <index>
    fn open_mf(index: usize, width: u32, height: u32, fps: u32) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            latest: Mutex::new((None, None)),
            fresh: Condvar::new(),
            stop: std::sync::atomic::AtomicBool::new(false),
        });
        let s = shared.clone();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        // the reader lives on the camera thread: opened there, read there, released there
        let thread = std::thread::Builder::new().name("camera".into()).spawn(move || {
            let (reader, m, name) = match open_reader(index, width, height, fps) {
                Ok(x) => x,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let kind = match m.kind {
                Kind::Mjpg => "MJPG",
                Kind::Yuy2 => "YUY2",
                Kind::Nv12 => "NV12",
            };
            let _ = tx.send(Ok(format!("{kind} {}x{} {:.0} fps ({name})", m.width, m.height, m.fps)));
            let (w, h) = (m.width as usize, m.height as usize);
            let mut sequence = 0;
            while !s.stop.load(std::sync::atomic::Ordering::Relaxed) {
                let mut flags = 0u32;
                let mut sample = None;
                if let Err(e) = unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample)) } {
                    s.latest.lock().unwrap().1 = Some(format!("camera stopped delivering frames: {e}"));
                    s.fresh.notify_all();
                    return;
                }
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                    s.latest.lock().unwrap().1 = Some("camera stopped delivering frames".into());
                    s.fresh.notify_all();
                    return;
                }
                let Some(sample) = sample else { continue };
                let Ok(buf) = (unsafe { sample.ConvertToContiguousBuffer() }) else { continue };
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                if unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.is_err() {
                    continue;
                }
                let data = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
                let image = match m.kind {
                    Kind::Mjpg => decode_mjpg(data),
                    Kind::Yuy2 if data.len() >= w * h * 2 => Some(yuyv_to_rgb(data, w, h)),
                    Kind::Nv12 if data.len() >= w * h * 3 / 2 => Some(nv12_to_rgb(data, w, h)),
                    _ => None,
                };
                let _ = unsafe { buf.Unlock() };
                sequence += 1;
                if let Some(image) = image {
                    s.latest.lock().unwrap().0 = Some(Frame { image, sequence, at: Instant::now() });
                    s.fresh.notify_all();
                }
            }
        })?;
        match rx.recv() {
            Ok(Ok(mode)) => Ok(Self { shared, thread: Some(thread), mode }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(std::io::Error::other(e))
            }
            Err(_) => Err(std::io::Error::other(format!("camera {index}: the camera thread ended"))),
        }
    }
}
