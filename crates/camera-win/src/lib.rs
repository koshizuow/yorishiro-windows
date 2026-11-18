//! Webcam capture on Windows for Yorishiro's tracking core: Media Foundation's source reader (mf.rs) for the cameras
//! it lists, DirectShow (ds.rs) for the virtual cameras it does not (OBS's, Yorishiro's own). The same API as the
//! core's Linux capture (yorishiro_tracking::camera): Camera::open, first_free, mode and next(), with the core's
//! Frame and decoders, so the tracker sees the same RGB on both systems. A thread keeps only the newest frame.
#![cfg(windows)]

mod ds;
mod mf;

pub use mf::{first_free, names};
pub use yorishiro_tracking::camera::Frame;

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

struct Shared {
    latest: Mutex<(Option<Frame>, Option<String>)>,
    fresh: Condvar,
    stop: std::sync::atomic::AtomicBool,
}

pub struct Camera {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// what the camera agreed to, e.g. "MJPG 1280x720 30 fps (Integrated Camera)"
    pub mode: String,
}

impl Camera {
    /// The newest frame after `after` (a sequence number), waiting for one; an error when the camera stopped,
    /// with the reason.
    pub fn next(&self, after: u64) -> Result<Frame, String> {
        let mut g = self.shared.latest.lock().unwrap();
        loop {
            if let Some(e) = &g.1 {
                return Err(e.clone());
            }
            if g.0.as_ref().map(|f| f.sequence > after).unwrap_or(false) {
                return Ok(g.0.take().unwrap());
            }
            g = self.shared.fresh.wait(g).unwrap();
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
