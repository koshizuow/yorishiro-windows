//! The core's tracking node (YorishiroCore, crate yorishiro-tracking-gd) built for Windows: that crate without its
//! own entry, this library's entry instead, which gives it the Windows webcam capture (camera-win: Media Foundation,
//! DirectShow for virtual cameras) when the extension loads.
use godot::prelude::*;
use yorishiro_tracking_gd::{set_capture, Capture, FrameSource};

struct WindowsTracking;

#[gdextension]
unsafe impl ExtensionLibrary for WindowsTracking {
    fn on_stage_init(stage: InitStage) {
        if stage == InitStage::Core {
            set_capture(Capture { open, first_free, names: camera_win::names });
        }
    }

    fn on_stage_deinit(stage: InitStage) {
        if stage == InitStage::Scene {
            yorishiro_tracking_gd::release_gpu();
        }
    }
}

struct Cam(camera_win::Camera);

impl FrameSource for Cam {
    fn next(&mut self, after: u64) -> Result<yorishiro_tracking::camera::Frame, String> {
        self.0.next(after)
    }
    fn mode(&self) -> String {
        self.0.mode.clone()
    }
}

fn open(index: usize, w: u32, h: u32, fps: u32) -> std::io::Result<Box<dyn FrameSource>> {
    camera_win::Camera::open(index, w, h, fps).map(|c| Box::new(Cam(c)) as Box<dyn FrameSource>)
}

fn first_free(w: u32, h: u32, fps: u32) -> std::io::Result<(usize, Box<dyn FrameSource>)> {
    camera_win::first_free(w, h, fps).map(|(i, c)| (i, Box::new(Cam(c)) as Box<dyn FrameSource>))
}
