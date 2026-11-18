//! How the app hands its picture to the virtual camera: one named shared-memory map per camera, a 64-byte header
//! and then the picture, RGBA with straight alpha, rows top down. The app writes it (crates/spout-gd, the
//! VirtualCameraOut class), the camera DLL reads it inside whatever program shows the camera (src/lib.rs). Both
//! include this file with #[path]. From an earlier avatar app's camera (same author), with Yorishiro's names.
//!
//! The header, little endian:
//! - 0 magic "YRVC", 4 width, 8 height (at most MAX_W x MAX_H)
//! - 12 seq: odd while the app writes a frame, so a reader that saw it change copies again (a seqlock)
//! - 16 the background the camera puts her over, 0xRRGGBB (a camera has no transparency)
//! - 24 frame_tick: GetTickCount64 when the last frame was written. Older than STALE_MS: the app has stopped, and
//!   the camera shows the background alone
//! - 32 read_tick: GetTickCount64 when a camera last read. The app copies frames in only while one is reading
#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, AtomicU64};

pub const MAGIC: u32 = u32::from_le_bytes(*b"YRVC");
pub const HEADER: usize = 64;
pub const MAX_W: usize = 1920;
pub const MAX_H: usize = 1080;
pub const MAP_SIZE: usize = HEADER + MAX_W * MAX_H * 4;
pub const STALE_MS: u64 = 1000;
/// the app stops copying frames when no camera has read for this long
pub const IDLE_MS: u64 = 3000;

pub struct Cam {
    /// what camera lists show
    pub name: &'static str,
    /// the shared map's name
    pub map: &'static str,
    pub clsid: u128,
    /// the background until the app says one (green, for a chroma key in programs without ARGB)
    pub bg: u32,
}

/// one camera per app copy that can send: the first copy and the second (--instance=2)
pub const CAMS: [Cam; 2] = [
    Cam { name: "Yorishiro", map: "YorishiroCam", clsid: 0x4d6dd7bb_380c_4534_a7f4_4f270531b84f, bg: 0x00ff00 },
    Cam { name: "Yorishiro 2", map: "YorishiroCam2", clsid: 0xf01474de_4ca0_41b9_a35b_a169ee9588ad, bg: 0x00ff00 },
];

/// The header's fields over a mapped view (which is page aligned)
pub struct Header(pub *mut u8);

impl Header {
    fn u32_at(&self, at: usize) -> &AtomicU32 {
        unsafe { &*(self.0.add(at) as *const AtomicU32) }
    }
    fn u64_at(&self, at: usize) -> &AtomicU64 {
        unsafe { &*(self.0.add(at) as *const AtomicU64) }
    }
    pub fn magic(&self) -> &AtomicU32 {
        self.u32_at(0)
    }
    pub fn width(&self) -> &AtomicU32 {
        self.u32_at(4)
    }
    pub fn height(&self) -> &AtomicU32 {
        self.u32_at(8)
    }
    pub fn seq(&self) -> &AtomicU32 {
        self.u32_at(12)
    }
    pub fn bg(&self) -> &AtomicU32 {
        self.u32_at(16)
    }
    pub fn frame_tick(&self) -> &AtomicU64 {
        self.u64_at(24)
    }
    pub fn read_tick(&self) -> &AtomicU64 {
        self.u64_at(32)
    }
    pub fn pixels(&self) -> *mut u8 {
        unsafe { self.0.add(HEADER) }
    }
}
