//! Recording through OBS's engine (libobs via libobs-rs).
//!
//! The OBS context lives only while VALORANT runs, so the tray app costs a few MB the rest of the
//! time. It renders on the GPU with the most dedicated memory (the game's GPU on Optimus laptops):
//! OBS's game capture only works on the game's own adapter, and NVENC needs the NVIDIA one.
//! Game capture (with the game's own audio only) is tried first; monitor capture is the fallback.
//! Recordings are hybrid MP4: playable even if the app or PC dies mid-match.
//!
//! Every 15th frame (4 per second) the killfeed corner is copied out of the raw NV12 output frame,
//! converted to BGRA and sent to the detector with its capture time.
use crate::{detect, sys};
use anyhow::{anyhow, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use libobs_simple::{
    output::simple::{HardwareCodec, ObsContextSimpleExt, OutputFormat, ManagedSimpleOutput},
    sources::{
        windows::{GameCaptureSourceBuilder, MonitorCaptureSourceBuilder, ObsGameCaptureMode, ObsWindowPriority},
        ObsSourceBuilder,
    },
};
use libobs_wrapper::{
    context::ObsContext,
    data::video::ObsVideoInfoBuilder,
    scenes::{ObsSceneRef, SceneItemTrait},
    utils::{ObsPath, StartupInfo},
};
use std::{ffi::c_void, path::Path};

pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;
pub const FPS: u32 = 60;
const GAME_WINDOW: &str = "VALORANT  :UnrealWindow:VALORANT-Win64-Shipping.exe";

/// One killfeed crop: BGRA pixels and the frame's capture time (QPC nanoseconds).
pub struct Crop { pub bgra: Vec<u8>, pub width: usize, pub height: usize, pub time_ns: u64 }

struct Tap { tx: Sender<Crop>, rect: (u32, u32, u32, u32) }

unsafe extern "C" fn on_frame(param: *mut c_void, frame: *mut libobs::video_data) {
    // SAFETY: param is the Box<Tap> registered below and outlives the callback registration;
    // OBS passes a valid NV12 frame of the canvas size.
    let (tap, f) = unsafe { (&*(param as *const Tap), &*frame) };
    let (x0, y0, w, h) = tap.rect;
    let (ls_y, ls_uv) = (f.linesize[0] as usize, f.linesize[1] as usize);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h as usize {
        let sy = y0 as usize + y;
        // SAFETY: (sy, sx) stays within the WIDTH x HEIGHT frame by construction of rect.
        let row_y = unsafe { std::slice::from_raw_parts(f.data[0].add(sy * ls_y), ls_y) };
        let row_uv = unsafe { std::slice::from_raw_parts(f.data[1].add(sy / 2 * ls_uv), ls_uv) };
        for x in 0..w as usize {
            let sx = x0 as usize + x;
            let c = 298 * (row_y[sx] as i32 - 16);
            let (d, e) = (row_uv[sx & !1] as i32 - 128, row_uv[(sx & !1) + 1] as i32 - 128);
            let i = (y * w as usize + x) * 4;
            // BT.709, limited range (OBS's default output)
            bgra[i] = ((c + 541 * d + 128) >> 8).clamp(0, 255) as u8;
            bgra[i + 1] = ((c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u8;
            bgra[i + 2] = ((c + 459 * e + 128) >> 8).clamp(0, 255) as u8;
            bgra[i + 3] = 255;
        }
    }
    let _ = tap.tx.try_send(Crop { bgra, width: w as usize, height: h as usize, time_ns: f.timestamp });
}

pub struct Recorder {
    ctx: ObsContext,
    _scene: ObsSceneRef,
    tap: *mut Tap,
    pub crops: Receiver<Crop>,
    output: Option<ManagedSimpleOutput>,
    pub capture: &'static str,
}

// The raw pointer is only handed to OBS and freed in Drop.
unsafe impl Send for Recorder {}

impl Recorder {
    /// Starts OBS with the game (or monitor) in the scene. No file is written until `start`.
    pub fn new() -> Result<Recorder> {
        let video = ObsVideoInfoBuilder::new()
            .adapter(sys::best_gpu_index())
            .fps_num(FPS).fps_den(1)
            .base_width(WIDTH).base_height(HEIGHT)
            .output_width(WIDTH).output_height(HEIGHT)
            .build();
        let mut ctx = ObsContext::new(StartupInfo::new().set_video_info(video))?;
        let mut scene = ctx.scene("main", Some(0))?;

        let game = if std::env::var_os("VC_FORCE_MONITOR").is_some() { Err(libobs_wrapper::utils::ObsError::InvocationError("monitor forced".into())) } else { ctx.source_builder::<GameCaptureSourceBuilder, _>("game") }
            .and_then(|b| {
                b.set_capture_mode(ObsGameCaptureMode::CaptureSpecificWindow)
                    .set_window_raw(GAME_WINDOW)
                    .set_priority(ObsWindowPriority::Executable)
                    .set_anti_cheat_hook(true)
                    .set_capture_cursor(false)
                    .set_capture_audio(true)
                    .map_err(|e| libobs_wrapper::utils::ObsError::InvocationError(e.to_string()))?
                    .add_to_scene(&mut scene)
            });
        let capture = match game {
            Ok(item) => { item.fit_source_to_screen()?; "game" }
            Err(e) => {
                log::warn!("game capture unavailable ({e}), using monitor capture");
                let monitors = MonitorCaptureSourceBuilder::get_monitors()?;
                let m = monitors.first().ok_or_else(|| anyhow!("no monitor to capture"))?;
                let item = ctx.source_builder::<MonitorCaptureSourceBuilder, _>("monitor")?
                    .set_monitor(m)
                    .add_to_scene(&mut scene)?;
                item.fit_source_to_screen()?;
                "monitor"
            }
        };

        let (tx, crops) = bounded(8);
        let tap = Box::into_raw(Box::new(Tap { tx, rect: detect::crop_rect(WIDTH, HEIGHT) }));
        let p = tap as usize;
        // SAFETY: tap stays alive until removed in Drop; null conversion keeps OBS's NV12 output.
        scene.runtime().run_with_obs_result(move || unsafe {
            libobs::obs_add_raw_video_callback2(std::ptr::null(), FPS / 4, Some(on_frame), p as *mut c_void)
        })?;
        Ok(Recorder { ctx, _scene: scene, tap, crops, output: None, capture })
    }

    /// Starts writing `path`; returns the encoder in use and the start time (QPC ns).
    pub fn start(&mut self, path: &Path, bitrate_kbps: u32) -> Result<(String, u64)> {
        self.stop();
        let mut b = self.ctx.simple_output_builder("match", ObsPath::new(&path.to_string_lossy()))
            .format(OutputFormat::HybridMP4)
            .prefer_hardware_encoder(HardwareCodec::H264)
            .video_bitrate(bitrate_kbps)
            .audio_bitrate(192);
        if let Ok(id) = std::env::var("VC_ENCODER") { b = b.explicit_video_encoder(libobs_wrapper::encoders::ObsVideoEncoderType::from(id.as_str())); }
        let mut out = b.build_managed()?;
        out.start()?;
        let t0 = sys::now_ns();
        let enc = out.report().video_encoder_plugin_id.clone();
        self.output = Some(out);
        Ok((encoder_name(&enc), t0))
    }

    pub fn stop(&mut self) {
        if let Some(out) = self.output.take() {
            if let Err(e) = out.stop() { log::warn!("stopping recording: {e}"); }
        }
    }

}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
        let p = self.tap as usize;
        // SAFETY: same callback/param pair as registered; after removal OBS never touches tap again.
        let _ = self._scene.runtime().run_with_obs_result(move || unsafe {
            libobs::obs_remove_raw_video_callback(Some(on_frame), p as *mut c_void)
        });
        unsafe { drop(Box::from_raw(self.tap)) };
    }
}

fn encoder_name(id: &str) -> String {
    let n = if id.contains("nvenc") { "NVENC" } else if id.contains("qsv") { "Quick Sync" }
        else if id.contains("amf") { "AMD" } else if id.contains("x264") { "x264 (CPU)" } else { id };
    format!("{n} H.264")
}
