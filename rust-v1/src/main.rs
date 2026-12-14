//! Valorant Clipper: records VALORANT, clips only your kills, uploads highlights to YouTube.
//!
//! ValorantClipper.exe              tray app (starts hidden; opens VALORANT if set)
//! ValorantClipper.exe --selftest   checks this PC, writes %LOCALAPPDATA%\ValorantClipper\selftest.txt
//! ValorantClipper.exe --scan <clip.mp4> [from_s dur_s]   runs kill detection over a recording
//! ValorantClipper.exe --preview    shows the window only (UI check; VC_THEME=dark|light)
#![windows_subsystem = "windows"]

mod audio;
mod cutter;
mod detect;
mod engine;
mod http;
mod planner;
mod recorder;
mod settings;
mod ui;
mod winsys;
mod youtube;

use std::{io::Read, process::{Command, Stdio}, sync::Arc, time::Duration};
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Console::{AttachConsole, ATTACH_PARENT_PROCESS},
    UI::WindowsAndMessaging::{FindWindowW, PostMessageW},
};

fn main() {
    std::panic::set_hook(Box::new(|info| engine::debug_log(&format!("panic: {info}"))));
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--selftest") {
        console();
        return selftest();
    }
    if let Some(i) = args.iter().position(|a| a == "--record") {
        console();
        return record(&args[i + 1..]);
    }
    if let Some(i) = args.iter().position(|a| a == "--scan") {
        console();
        return scan(&args[i + 1..]);
    }
    if args.iter().any(|a| a == "--preview") {
        ui::PREVIEW.store(true, std::sync::atomic::Ordering::SeqCst);
        if std::env::var("VC_OVERLAY_DEMO").is_ok() { // UI check: the overlay with sample updates
            for (n, m) in [(1, "Kill #1"), (1, "Saved Clip 001 - 1 kill.mp4 (15s)"), (2, "Kill #2"), (2, "Match over")] {
                ui::post(engine::Ev::Kills(n));
                engine::log(m);
            }
            ui::post(engine::Ev::Clips(2));
            ui::post(engine::Ev::State(engine::State::Uploading, "Uploading to YouTube".into()));
            ui::post(engine::Ev::Progress(0.45));
        }
        return ui::run();
    }
    let s = settings::current();
    if !winsys::single_instance() {
        // already running in the background: opening it again opens VALORANT, or the window if
        // the game is already up
        if !(s.launch_game && !winsys::game_running() && winsys::launch_game().is_ok()) {
            unsafe {
                if let Ok(h) = FindWindowW(ui::CLASS, None) {
                    let _ = PostMessageW(h, ui::WM_APP_SHOW, WPARAM(0), LPARAM(0));
                }
            }
        }
        return;
    }
    let _ = winsys::set_start_with_windows(s.start_with_windows); // keep the Run entry in sync
    if s.launch_game && !winsys::game_running() {
        match winsys::launch_game() {
            Ok(()) => engine::log("Launching VALORANT\u{2026}"),
            Err(e) => engine::log(format!("Could not launch VALORANT: {e}")),
        }
    }
    std::thread::spawn(|| match winsys::ensure_ffmpeg(&settings::cache_dir()) {
        Ok(ff) => engine::start(ff),
        Err(e) => ui::post(engine::Ev::State(engine::State::Error, format!("ffmpeg missing: {e}"))),
    });
    ui::run();
}

fn console() {
    unsafe { let _ = AttachConsole(ATTACH_PARENT_PROCESS); }
}

fn selftest() {
    let mut lines: Vec<String> = vec![];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
        let mut ok = |m: String| { println!("ok   {m}"); lines.push(format!("ok   {m}")); };
        detect::selftest();
        planner::selftest();
        cutter::selftest();
        settings::selftest();
        http::selftest();
        youtube::selftest();
        ok("logic self-checks".into());
        let ff = winsys::ensure_ffmpeg(&settings::cache_dir())?;
        ok(format!("ffmpeg {}", ff.display()));
        let note = |m: String| println!("     {m}");
        let src = recorder::pick_source(&ff, &note)?;
        ok(format!("capture {}", src.split('=').next().unwrap()));
        let enc = recorder::pick_encoder(&ff, src, &note)?;
        ok(format!("encoder {}{}", enc.name, if enc.zero_copy() { " (zero-copy)" } else { "" }));
        let buf = settings::cache_dir().join("selftest");
        winsys::rmtree(&buf);
        audio::com_init();
        let aud = audio::AudioRecorder::start(&buf.join("a"))?;
        ok(format!("audio {}", aud.name));
        let strips = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lags = Arc::new(std::sync::Mutex::new(Vec::<f64>::new())); // arrival - timestamp per strip
        let (st, lg) = (strips.clone(), lags.clone());
        let cap = recorder::Capture::start(&ff, src, enc, 23, &buf.join("v"),
                                           Arc::new(move |t, _| {
                                               st.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                               lg.lock().unwrap().push(winsys::now() - t);
                                           }),
                                           Arc::new(|m| println!("     {m}")))?;
        std::thread::sleep(Duration::from_secs(7));
        let segs = cap.segments();
        cap.stop();
        aud.stop();
        if segs.is_empty() {
            return Err(format!("no video segments recorded: {}", cap.last_errors(3)));
        }
        ok(format!("recording: {} segments, {} detection frames (fewer on a static screen)", segs.len(), strips.load(std::sync::atomic::Ordering::SeqCst)));
        // kill times come from detection timestamps: they must be on the recording's clock
        let mut l = lags.lock().unwrap().clone();
        l.sort_by(f64::total_cmp);
        let med = l.get(l.len() / 2).copied().unwrap_or(f64::NAN);
        if !(-0.05..0.5).contains(&med) {
            return Err(format!("detection timestamps are {med:.2} s off the clock (all: {:?})", l.iter().map(|x| (x * 100.0).round() / 100.0).collect::<Vec<_>>()));
        }
        ok(format!("detection timestamps {:.0} ms behind arrival (median)", med * 1000.0));
        let clip = buf.join("clip.mp4");
        cutter::cut_clip(&ff, &enc, 23, &segs, Some(&aud), segs[0].start, segs[segs.len() - 1].end, &[], &clip, false, 1.0, 0.5)?;
        ok(format!("clip cut ({} KB)", std::fs::metadata(&clip).map(|m| m.len() / 1024).unwrap_or(0)));
        ok(format!("YouTube {}", if youtube::connected() { "connected" } else { "not connected" }));
        winsys::rmtree(&buf);
        Ok(())
    }));
    let verdict = match result {
        Ok(Ok(())) => "PASS".to_string(),
        Ok(Err(e)) => format!("FAIL\n{e}"),
        Err(p) => format!("FAIL\npanic: {:?}", p.downcast_ref::<String>().cloned().or(p.downcast_ref::<&str>().map(|s| s.to_string()))),
    };
    println!("{verdict}");
    let dir = settings::cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("selftest.txt"), format!("{}\n{}\n", verdict, lines.join("\n")));
}

/// Run the kill detector over a recorded clip (compare with the match scoreboard).
fn scan(args: &[String]) {
    let Some(clip) = args.first() else { return println!("usage: --scan <clip> [from_s dur_s]") };
    let trace = args.len() > 2;
    let ss: f64 = if trace { args[1].parse().unwrap_or(0.0) } else { 0.0 };
    let ff = match winsys::ensure_ffmpeg(&settings::cache_dir()) { Ok(f) => f, Err(e) => return println!("{e}") };
    let info = Command::new(&ff).args(["-hide_banner", "-i", clip]).output().map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).unwrap_or_default();
    let dims = info.lines().find(|l| l.contains("Video:")).and_then(|l| {
        l.split([',', ' ']).find_map(|t| {
            let (a, b) = t.split_once('x')?;
            Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))
        })
    });
    let Some((w, h)) = dims else { return println!("no video in {clip}") };
    let (x, y, rw, rh) = detect::region(w, h);
    let vf = format!("[0]fps={},crop={rw}:{rh}:{x}:{y}[r];{}", detect::DET_FPS, detect::strip_filter("r", "o"));
    let mut cmd = Command::new(&ff);
    cmd.args(["-v", "error", "-ss", &ss.to_string()]);
    if trace {
        cmd.args(["-t", &args[2]]);
    }
    let mut p = cmd.args(["-i", clip, "-filter_complex", &vf, "-map", "[o]", "-f", "rawvideo", "-"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = p.stdout.take().unwrap();
    let mut buf = vec![0u8; detect::FRAME_BYTES];
    let (mut d, mut i, mut n) = (detect::KillDetector::default(), 0usize, 0usize);
    let started = std::time::Instant::now();
    let mut busy = Duration::ZERO;
    while out.read_exact(&mut buf).is_ok() {
        let t = ss + i as f64 / detect::DET_FPS;
        if trace {
            print!("{t:7.1} own={:?} ", detect::own_rows(&buf).iter().map(|r| r.0 + detect::KY as i32).collect::<Vec<_>>());
        }
        let t0 = std::time::Instant::now();
        let k = d.feed(&buf);
        busy += t0.elapsed();
        if trace {
            println!("new={k} tracks={:?}", d.tracks.iter().map(|t| (t.y + detect::KY as i32, t.missed, t.hits)).collect::<Vec<_>>());
        }
        for _ in 0..k {
            n += 1;
            let kt = t - (detect::CONFIRM - 1) as f64 / detect::DET_FPS;
            println!("kill {n:2} at {}:{:05.2}", (kt / 60.0) as u32, kt % 60.0);
        }
        i += 1;
    }
    println!("{n} kills ({i} frames, detection {:.1} us/frame, {:.1}s total)",
             busy.as_secs_f64() * 1e6 / i.max(1) as f64, started.elapsed().as_secs_f64());
}

/// --record <seconds> <out.mp4>: record the screen and game sound like a match, then save it all as
/// one clip (diagnostics, A/V sync test). Prints the clip's start on the wall clock.
fn record(args: &[String]) {
    let (Some(secs), Some(out)) = (args.first().and_then(|s| s.parse::<f64>().ok()), args.get(1)) else {
        return println!("usage: --record <seconds> <out.mp4>");
    };
    let r = (|| -> Result<f64, String> {
        let ff = winsys::ensure_ffmpeg(&settings::cache_dir())?;
        let src = recorder::pick_source(&ff, &|m| println!("{m}"))?;
        let enc = recorder::pick_encoder(&ff, src, &|m| println!("{m}"))?;
        let buf = settings::cache_dir().join("record");
        winsys::rmtree(&buf);
        audio::com_init();
        let aud = audio::AudioRecorder::start(&buf.join("a"))?;
        let cap = recorder::Capture::start(&ff, src, enc, 21, &buf.join("v"), Arc::new(|_, _| {}), Arc::new(|m| println!("{m}")))?;
        println!("recording");
        std::thread::sleep(Duration::from_secs_f64(secs));
        std::thread::sleep(Duration::from_secs(3)); // let the last segment finish
        let segs = cap.segments();
        cap.stop();
        aud.stop();
        let (a, b) = (segs.first().ok_or("no footage")?.start, segs.last().unwrap().end);
        cutter::cut_clip(&ff, &enc, 21, &segs, Some(&aud), a, b, &[], std::path::Path::new(out), false, 1.0, 0.5)?;
        winsys::rmtree(&buf);
        Ok(a)
    })();
    match r {
        Ok(a) => println!("saved {out} start_epoch={a:.4}"),
        Err(e) => println!("FAIL {e}"),
    }
}
