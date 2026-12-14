//! Valorant Clipper core: the tray app that records VALORANT, clips your kills and uploads
//! highlights. The window (settings, matches, clips) is the separate WinUI app in ui\.
//!
//! ValorantClipper.exe                    start (or, if running, open the window)
//! ValorantClipper.exe --background       start without launching VALORANT (start with Windows)
//! ValorantClipper.exe --scan <video>     print the kills the detector finds in a recording
#![windows_subsystem = "windows"]
mod clips;
mod detect;
mod engine;
mod gamelog;
mod overlay;
mod recorder;
mod settings;
mod sys;
mod ui;
mod youtube;

use std::{io::Write, sync::Mutex};

struct FileLog(Mutex<Option<std::fs::File>>);
impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool { m.level() <= log::Level::Info }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) { return; }
        if let Some(f) = self.0.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{} {:5} {}", sys::local_time().iso(), r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

fn init_log() {
    let p = settings::data_dir().join("log.txt");
    let _ = std::fs::create_dir_all(settings::data_dir());
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 2 << 20) { let _ = std::fs::rename(&p, p.with_extension("old.txt")); }
    let f = std::fs::OpenOptions::new().create(true).append(true).open(p).ok();
    let _ = log::set_logger(Box::leak(Box::new(FileLog(Mutex::new(f)))));
    log::set_max_level(log::LevelFilter::Info);
    std::panic::set_hook(Box::new(|p| log::error!("panic: {p}")));
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--scan") {
        unsafe { let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS); }
        return scan(args.get(i + 1).map(String::as_str).unwrap_or(""));
    }
    if let Some(i) = args.iter().position(|a| a == "--test-record") {
        unsafe { let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS); }
        return test_record(args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(10));
    }
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let demo = args.iter().any(|a| a == "--overlay-demo");
    if !demo && !sys::single_instance() {
        // Already running: show its window instead.
        ui::open_app_window();
        return;
    }
    init_log();
    log::info!("Valorant Clipper {} starting", env!("CARGO_PKG_VERSION"));
    let s = settings::load();
    let ui = ui::Ui::new(&s.overlay, &s.overlay_pos);
    if demo {
        // Every overlay element at once, shown without the game (VC_OVERLAY_DEMO) for 20 s.
        unsafe { std::env::set_var("VC_OVERLAY_DEMO", "1") };
        ui.set_overlay("Full", &s.overlay_pos);
        ui.recording(true, 7);
        ui.kill(9, 2, 6);
        ui.kill(9, 3, 7);
        ui.toast(ui::Toast::quick("Quick clip saved".into(), "Last 30 s · Round 9".into()));
        ui.card("Match done".into(), "9 clips · ACE in R4".into(), Some(0.46));
        ui.notice("Switched to Quick Sync · recording continues");
        let u = ui.clone();
        std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_secs(20)); ui::quit(&u); });
        let (tx, _rx) = crossbeam_channel::unbounded();
        return ui::run(ui, tx);
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    {
        let ui = ui.clone();
        std::thread::spawn(move || {
            engine::Engine::run(ui.clone(), rx);
            ui::quit(&ui);
        });
    }
    if !args.iter().any(|a| a == "--background") && !sys::game_running() && !s.launch_game { ui::open_app_window(); }
    ui::run(ui, tx);
    log::info!("quit");
}

/// Records the screen (or the game, if running) for `secs` and reports what it used.
fn test_record(secs: u64) {
    let path = std::env::temp_dir().join("vc-test-record.mp4");
    let mut r = match recorder::Recorder::new() { Ok(r) => r, Err(e) => return println!("recorder failed: {e}") };
    std::thread::sleep(std::time::Duration::from_secs(2));
    println!("private memory, OBS running, not recording: {} MB", private_mb());
    let (enc, _) = match r.start(&path, 22_000) { Ok(x) => x, Err(e) => return println!("start failed: {e}") };
    println!("capture: {}  encoder: {enc}  gpu adapter: {}", r.capture, sys::best_gpu_index());
    let t = std::time::Instant::now();
    let mut crops = 0;
    while t.elapsed().as_secs() < secs {
        while r.crops.try_recv().is_ok() { crops += 1; }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mem = private_mb();
    r.stop();
    drop(r);
    println!("killfeed crops: {crops} in {secs} s ({:.1}/s)  private memory while recording: {mem} MB", crops as f64 / secs as f64);
    println!("file: {}", path.display());
}

fn private_mb() -> usize {
    unsafe {
        use windows::Win32::System::ProcessStatus::*;
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let _ = GetProcessMemoryInfo(windows::Win32::System::Threading::GetCurrentProcess(), &mut c as *mut _ as *mut _, size_of_val(&c) as u32);
        c.PrivateUsage / (1 << 20)
    }
}

/// Runs the detector over a recording (any resolution, 16:9) at 4 frames per second.
fn scan(video: &str) {
    use std::io::Read;
    let (x, y, w, h) = detect::crop_rect(recorder::WIDTH, recorder::HEIGHT);
    let child = sys::spawn(std::process::Command::new(clips::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-i", video, "-vf",
               &format!("fps=4,scale={}:{},crop={w}:{h}:{x}:{y}", recorder::WIDTH, recorder::HEIGHT), "-f", "rawvideo", "-pix_fmt", "bgra", "-"])
        .stdout(std::process::Stdio::piped()));
    let Ok(mut child) = child else { return println!("ffmpeg did not start") };
    let mut out = child.stdout.take().unwrap();
    let mut frame = vec![0u8; (w * h * 4) as usize];
    let mut t = detect::Tracker::default();
    let (mut i, mut kills) = (0u64, 0);
    while out.read_exact(&mut frame).is_ok() {
        let now = i as f64 / 4.0;
        let f = t.feed(&frame, w as usize, h as usize, recorder::HEIGHT, now);
        for k in f.kills { kills += 1; println!("kill  {:>2}:{:05.2}", (k / 60.0) as u32, k % 60.0); }
        for d in f.deaths { println!("death {:>2}:{:05.2}", (d / 60.0) as u32, d % 60.0); }
        i += 1;
    }
    println!("{kills} kills in {:.0} s", i as f64 / 4.0);
}
