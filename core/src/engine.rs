//! The engine: follows the game, records each match, detects kills, and hands finished matches to
//! a worker that cuts clips, builds highlights and uploads them.
//!
//! Talks to the WinUI app through files in %APPDATA%\ValorantClipper:
//! - status.json (written here every second and on every change),
//! - commands\*.json (written by the app, read and deleted here),
//! and to the tray and overlay through `ui::Ui`.
use crate::{
    clips::{self, Clip, Mark, Match, Round}, detect, gamelog::{self, Event, Tail}, recorder::Recorder,
    settings::{self, data_dir, Settings}, sys, ui::{Toast, Ui}, youtube,
};
use crossbeam_channel::{unbounded, Receiver, Sender};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, Instant},
};

/// What the tray, hotkeys and the WinUI app ask for.
#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Cmd {
    QuickClip,
    Bookmark,
    LaunchGame,
    YoutubeConnect,
    YoutubeDisconnect,
    Upload { id: String },
    Highlights { id: String },
    Short { id: String },
    Trim { id: String, clip: usize, start: f64, end: f64 },
    Delete { id: String },
    CancelShutdown,
    Quit,
}

enum Job { Process(PathBuf), Upload(PathBuf), Short(PathBuf), Recut(PathBuf), UploadRest }

#[derive(Default, Clone)]
struct Work {
    label: String,
    progress: f64,
    /// Waiting behind the current job, for the window.
    queued: usize,
    /// Every job not finished yet, the running one included. 0 = nothing left to do.
    jobs: usize,
}

struct Live {
    dir: PathBuf,
    m: Match,
    t0: u64,
    tracker: detect::Tracker,
}

pub struct Engine {
    s: Settings,
    s_time: Option<std::time::SystemTime>,
    ui: Ui,
    tail: Tail,
    state: String,
    map: String,
    game: bool,
    rec: Option<Recorder>,
    live: Option<Live>,
    jobs: Sender<Job>,
    work: Arc<Mutex<Work>>,
    health: String,
    /// VALORANT was closed with "shut down when done" on: shut down once every upload is through.
    shutdown_armed: bool,
    /// Start of the 60 s countdown; only set when no work is left.
    shutdown_at: Option<Instant>,
}

fn now_s(t0: u64) -> f64 { sys::now_ns().saturating_sub(t0) as f64 / 1e9 }
pub fn command_dir() -> PathBuf { data_dir().join("commands") }

impl Engine {
    pub fn run(ui: Ui, cmds: Receiver<Cmd>) {
        let s = settings::load();
        sys::set_start_with_windows(s.start_with_windows);
        let (tail, state) = Tail::open();
        let (jobs, rx) = unbounded();
        let work = Arc::new(Mutex::new(Work::default()));
        {
            let (ui, work) = (ui.clone(), work.clone());
            std::thread::spawn(move || worker(rx, ui, work));
        }
        let mut e = Engine {
            s, s_time: settings::modified(), ui, tail, state: state.unwrap_or_default(), map: String::new(), game: false,
            rec: None, live: None, jobs, work, health: String::new(),
            shutdown_armed: false, shutdown_at: None,
        };
        e.recover();
        if e.s.launch_game && !sys::game_running() && !std::env::args().any(|a| a == "--background") {
            let _ = sys::launch_game();
        }
        let mut last_status = Instant::now() - Duration::from_secs(5);
        let mut last_slow = Instant::now() - Duration::from_secs(5);
        loop {
            while let Ok(c) = cmds.try_recv() { if !e.command(c) { e.end_match("app closed"); return; } }
            for c in read_commands() { if !e.command(c) { e.end_match("app closed"); return; } }
            if last_slow.elapsed() >= Duration::from_secs(2) {
                last_slow = Instant::now();
                e.reload_settings();
                e.watch_game();
                e.shutdown_tick();
            }
            for ev in e.tail.poll() { e.game_event(ev); }
            e.detect();
            if last_status.elapsed() >= Duration::from_secs(1) {
                last_status = Instant::now();
                e.write_status();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn reload_settings(&mut self) {
        let t = settings::modified();
        if t != self.s_time {
            self.s_time = t;
            let old = std::mem::replace(&mut self.s, settings::load());
            if old.start_with_windows != self.s.start_with_windows { sys::set_start_with_windows(self.s.start_with_windows); }
            self.ui.set_overlay(&self.s.overlay, &self.s.overlay_pos);
        }
    }

    /// Starts OBS when VALORANT starts and shuts it down when it closes.
    fn watch_game(&mut self) {
        let running = sys::game_running();
        if running == self.game { return; }
        self.game = running;
        if running {
            self.disarm_shutdown();
            sys::close_riot_client_window();
            match Recorder::new() {
                Ok(r) => { self.health = format!("Capture: {}", r.capture); self.rec = Some(r); }
                Err(e) => { self.health = format!("Recorder failed: {e}"); self.ui.notice(&format!("Can't record: {e}")); }
            }
            if self.state == "InGame" { self.start_match(); }
        } else {
            self.end_match("game closed");
            self.rec = None;
            self.state.clear();
            self.job(Job::UploadRest);
            self.shutdown_armed = self.s.shutdown;
        }
    }

    fn game_event(&mut self, ev: Event) {
        match ev {
            Event::State(s) => {
                let was = std::mem::replace(&mut self.state, s);
                if self.state == "InGame" && was != "InGame" { self.start_match(); }
                if self.state != "InGame" && was == "InGame" { self.end_match("left the match"); }
                if self.state == "MainMenu" { self.map.clear(); }
            }
            Event::Map(m) => {
                self.map = gamelog::map_name(&m);
                if let Some(l) = &mut self.live { l.m.map = self.map.clone(); }
            }
            Event::RoundStart => if let Some(l) = &mut self.live {
                let t = now_s(l.t0);
                if let Some(r) = l.m.rounds.last_mut() { r.end.get_or_insert(t); }
                l.m.rounds.push(Round { n: l.m.rounds.len() as u32, start: t, end: None });
            },
            Event::RoundEnd(_) => if let Some(l) = &mut self.live {
                let t = now_s(l.t0);
                if let Some(r) = l.m.rounds.last_mut() { r.end.get_or_insert(t); }
            },
            Event::MatchEnd(state) => {
                if let Some(l) = &mut self.live { l.m.result = state; }
                self.end_match("match ended");
            }
        }
    }

    fn start_match(&mut self) {
        if self.live.is_some() || self.rec.is_none() { return; }
        self.make_room();
        let Some(rec) = &mut self.rec else { return };
        let t = sys::local_time();
        let name = format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second);
        let dir = Path::new(&self.s.clips_dir).join(&name);
        let _ = fs::create_dir_all(&dir);
        match rec.start(&dir.join("match.mp4"), self.s.bitrate()) {
            Ok((encoder, t0)) => {
                let m = Match {
                    id: name, started: t.iso(), map: self.map.clone(), state: "recording".into(), encoder: encoder.clone(),
                    capture: rec.capture.into(), ..Default::default()
                };
                m.save(&dir);
                self.health = format!("{encoder} · capture: {}", rec.capture);
                self.live = Some(Live { dir, m, t0, tracker: detect::Tracker::default() });
                self.ui.recording(true, 0);
            }
            Err(e) => {
                let _ = fs::remove_dir(&dir);
                self.ui.notice(&format!("Recording didn't start: {e}"));
            }
        }
    }

    fn end_match(&mut self, why: &str) {
        let Some(mut l) = self.live.take() else { return };
        if let Some(r) = &mut self.rec { r.stop(); }
        let t = now_s(l.t0);
        l.m.duration = t;
        if let Some(r) = l.m.rounds.last_mut() { r.end.get_or_insert(t); }
        l.m.ended = sys::local_time().iso();
        l.m.state = "processing".into();
        l.m.save(&l.dir);
        log::info!("match {} ended ({why}): {} kills", l.m.id, l.m.kills.len());
        self.ui.recording(false, 0);
        self.ui.card(format!("Match done · {} kills", l.m.kills.len()), "Cutting clips…".into(), Some(0.0));
        self.job(Job::Process(l.dir));
    }

    fn detect(&mut self) {
        let Some(rec) = &self.rec else { return };
        while let Ok(c) = rec.crops.try_recv() {
            let Some(l) = &mut self.live else { continue };
            // Only while the game is running a round (buy phase included)
            let in_round = l.m.rounds.last().is_some_and(|r| r.end.is_none());
            if !in_round { continue; }
            let t = c.time_ns.saturating_sub(l.t0) as f64 / 1e9;
            let found = l.tracker.feed(&c.bgra, c.width, c.height, crate::recorder::HEIGHT, t);
            for k in found.kills {
                // The entry shows a few frames after the kill and is caught up to one poll later
                let t = (k - 0.3).max(0.0);
                let round = l.m.round_at(t);
                l.m.kills.push(Mark { t, round });
                let in_round = l.m.kills.iter().filter(|k| k.round == round).count();
                self.ui.kill(round, in_round, l.m.kills.len() as u32);
            }
            for d in found.deaths {
                let round = l.m.round_at(d);
                l.m.deaths.push(Mark { t: d, round });
            }
        }
    }

    /// Returns false to quit.
    fn command(&mut self, c: Cmd) -> bool {
        let dir = |id: &str| Path::new(&self.s.clips_dir).join(id);
        match c {
            Cmd::QuickClip => match &mut self.live {
                Some(l) if self.s.quick_clip => {
                    let t = now_s(l.t0);
                    let round = l.m.round_at(t);
                    l.m.quick.push(Mark { t, round });
                    self.ui.toast(Toast::quick(format!("Quick clip saved"), format!("Last {:.0} s · Round {round}", self.s.quick_secs)));
                }
                _ => self.ui.notice("Quick clip works during a match"),
            },
            Cmd::Bookmark => if let Some(l) = &mut self.live {
                l.m.bookmarks.push(now_s(l.t0));
                self.ui.toast(Toast::quick("Bookmarked".into(), "Shown on the match timeline".into()));
            },
            Cmd::LaunchGame => if let Err(e) = sys::launch_game() { self.ui.notice(&e); },
            Cmd::YoutubeConnect => {
                let ui = self.ui.clone();
                std::thread::spawn(move || match youtube::connect() {
                    Ok(()) => ui.notify("YouTube connected", "Highlights will be uploaded to your channel.", None),
                    Err(e) => ui.notify("YouTube not connected", &e, None),
                });
            }
            Cmd::YoutubeDisconnect => youtube::disconnect(),
            Cmd::Upload { id } => { self.job(Job::Upload(dir(&id))); }
            Cmd::Highlights { id } => { self.job(Job::Recut(dir(&id))); }
            Cmd::Short { id } => { self.job(Job::Short(dir(&id))); }
            Cmd::Trim { id, clip, start, end } => {
                let d = dir(&id);
                if let Some(mut m) = Match::load(&d) {
                    if let Some(c) = m.clips.get_mut(clip) {
                        let _ = fs::remove_file(d.join(&c.file));
                        c.start = start.max(0.0);
                        c.end = if m.duration > 0.0 { end.min(m.duration) } else { end };
                        m.save(&d);
                        self.job(Job::Recut(d));
                    }
                }
            }
            Cmd::Delete { id } => if !id.is_empty() && !id.contains(['/', '\\', '.']) { clips::remove_match(dir(&id)); },
            Cmd::CancelShutdown => { self.disarm_shutdown(); self.ui.notice("Shutdown cancelled"); }
            Cmd::Quit => return false,
        }
        true
    }

    /// Unfinished matches from a crash or power cut: the hybrid MP4 is still readable, so cut them.
    fn recover(&mut self) {
        for d in match_dirs(&self.s.clips_dir) {
            if let Some(mut m) = Match::load(&d) {
                if m.state == "recording" || m.state == "processing" {
                    m.state = "processing".into();
                    m.save(&d);
                    self.job(Job::Process(d));
                }
            }
        }
    }

    /// Keeps the free-space floor: drops full recordings older than the setting, then oldest matches.
    fn make_room(&self) {
        let keep = Duration::from_secs(self.s.keep_matches_days as u64 * 86_400);
        let mut dirs = match_dirs(&self.s.clips_dir);
        dirs.sort();
        for d in &dirs {
            let full = d.join("match.mp4");
            let old = fs::metadata(&full).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > keep);
            if old { let _ = fs::remove_file(full); }
        }
        let root = Path::new(&self.s.clips_dir);
        for d in dirs {
            if sys::free_gb(root) >= self.s.min_free_gb as f64 { break; }
            let _ = fs::remove_dir_all(&d);
            self.ui.notice("Disk low: removed the oldest match");
        }
    }

    fn shutdown_tick(&mut self) {
        if !self.shutdown_armed { return; }
        if !self.s.shutdown { return self.disarm_shutdown(); }
        if self.work.lock().unwrap().jobs > 0 { self.shutdown_at = None; return; }
        if self.shutdown_at.is_none() && youtube::connected() && !pending(&self.s.clips_dir).is_empty() {
            self.disarm_shutdown();
            self.ui.notice("Not shutting down: some highlights didn't upload");
            self.ui.notify("Not shutting down", "Some highlights didn't upload. They are still on this PC.", None);
            return;
        }
        let at = *self.shutdown_at.get_or_insert_with(Instant::now);
        let left = 60u64.saturating_sub(at.elapsed().as_secs());
        if left == 60 || left == 30 || left == 10 {
            self.ui.notify("Shutting down", &format!("The PC shuts down in {left} s. Cancel from the tray menu."), None);
        }
        if left == 0 {
            log::info!("everything is done: shutting down");
            sys::shutdown_pc();
            self.disarm_shutdown();
        }
    }

    fn disarm_shutdown(&mut self) { self.shutdown_armed = false; self.shutdown_at = None; }

    fn job(&self, j: Job) {
        self.work.lock().unwrap().jobs += 1;
        let _ = self.jobs.send(j);
    }

    fn write_status(&self) {
        if let Some(l) = &self.live { l.m.save(&l.dir); }
        let w = self.work.lock().unwrap().clone();
        let busy = self.live.is_some() || w.jobs > 0;
        self.ui.keep_awake(self.s.keep_awake && busy);
        let live = self.live.as_ref().map(|l| json!({
            "id": l.m.id, "map": l.m.map, "round": l.m.rounds.len(), "kills": l.m.kills.len(),
            "clock": now_s(l.t0), "encoder": l.m.encoder, "capture": l.m.capture,
        }));
        let st = if self.live.is_some() { "recording" } else if !w.label.is_empty() { "working" }
            else if self.game { "game" } else { "idle" };
        let v = json!({
            "state": st, "game_state": self.state, "live": live, "work": { "label": w.label, "progress": w.progress, "queued": w.queued },
            "health": self.health, "free_gb": sys::free_gb(Path::new(&self.s.clips_dir)).round(),
            "youtube": youtube::connected(), "shutdown_in": self.shutdown_at.map(|a| 60u64.saturating_sub(a.elapsed().as_secs())),
            "pid": std::process::id(),
        });
        let _ = settings::write_atomic(&data_dir().join("status.json"), serde_json::to_vec_pretty(&v).unwrap_or_default());
    }
}

fn match_dirs(root: &str) -> Vec<PathBuf> {
    fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("match.json").exists()).collect()
}

/// Matches from the last 24 hours whose highlights aren't on YouTube yet, oldest first. Read from
/// disk, so an app restart, a crash or a failed upload never loses a match.
fn pending(root: &str) -> Vec<PathBuf> {
    let recent = |p: PathBuf| fs::metadata(p).and_then(|f| f.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(86_400));
    let mut v: Vec<PathBuf> = match_dirs(root).into_iter().filter(|d| Match::load(d).is_some_and(|m|
        m.map != SESSION && m.upload.state != "done" && !m.highlights.is_empty() && recent(d.join(&m.highlights)))).collect();
    v.sort();
    v
}

fn read_commands() -> Vec<Cmd> {
    let mut out = Vec::new();
    for e in fs::read_dir(command_dir()).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "json") {
            if let Ok(c) = fs::read(&p).map_err(|_| ()).and_then(|b| serde_json::from_slice::<Cmd>(&b).map_err(|_| ())) { out.push(c); }
            let _ = fs::remove_file(p);
        }
    }
    out
}

fn worker(rx: Receiver<Job>, ui: Ui, work: Arc<Mutex<Work>>) {
    let set = |label: &str, p: f64| { let mut w = work.lock().unwrap(); w.label = label.into(); w.progress = p; w.queued = rx.len(); };
    while let Ok(job) = rx.recv() {
        let s = settings::load();
        let r = match job {
            Job::Process(d) | Job::Recut(d) => process(&d, &s, &ui, &set),
            Job::Upload(d) => upload(&d, &s, &ui, &set),
            Job::Short(d) => {
                set("Making a Short", 0.0);
                let r = clips::short(&d);
                if let (Ok(f), Some(mut m)) = (&r, Match::load(&d)) { m.short = f.clone(); m.save(&d); }
                if r.is_ok() { ui.notify("Short ready", "Vertical 9:16 video saved.", Some(d.join("short.mp4"))); }
                r.map(|_| ())
            }
            Job::UploadRest if !youtube::connected() => Ok(()),
            Job::UploadRest => {
                let dirs = pending(&s.clips_dir);
                log::info!("VALORANT closed: {} matches to upload{}", dirs.len(), if s.bulk_upload { " as one video" } else { "" });
                if s.bulk_upload { bulk(&dirs, &s, &ui, &set) }
                else { dirs.iter().map(|d| upload(d, &s, &ui, &set)).fold(Ok(()), |a, r| a.and(r)) }
            }
        };
        if let Err(e) = r { ui.notice(&e); ui.notify("Something went wrong", &e, None); }
        set("", 0.0);
        work.lock().unwrap().jobs -= 1;
    }
}

fn process(d: &Path, s: &Settings, ui: &Ui, set: &dyn Fn(&str, f64)) -> Result<(), String> {
    let Some(mut m) = Match::load(d) else { return Ok(()) };
    set("Cutting clips", 0.0);
    let r = clips::process(d, &mut m, s, &|p| { set("Cutting clips", p); ui.card_progress(p * 0.3); });
    m.state = if r.is_ok() { "ready".into() } else { "failed".into() };
    m.save(d);
    r?;
    if m.clips.is_empty() {
        ui.card("Match done".into(), "No kills to clip this time".into(), None);
        return Ok(());
    }
    let best = m.clips.iter().max_by_key(|c| c.kills.len()).map(|c| format!(" · {} in R{}", c.tag, c.round)).unwrap_or_default();
    let summary = format!("{} clips{best}", m.clips.len());
    if !s.bulk_upload && youtube::connected() {
        ui.card("Match done".into(), summary, Some(0.3));
        upload(d, s, ui, set)
    } else {
        ui.card("Match done".into(), summary.clone(), None);
        ui.notify("Highlights ready", &summary, Some(d.join("highlights.mp4")));
        Ok(())
    }
}

fn describe(m: &Match) -> String {
    let mut s = format!("{} · {}\n\n", m.map, m.started.replace('T', " "));
    for c in &m.clips { s += &format!("Round {}: {}\n", c.round, c.tag); }
    s = s.chars().take(4800).collect();       // YouTube refuses descriptions over 5000 bytes
    s + "\nRecorded and clipped by Valorant Clipper."
}

fn upload(d: &Path, s: &Settings, ui: &Ui, set: &dyn Fn(&str, f64)) -> Result<(), String> {
    let Some(mut m) = Match::load(d) else { return Ok(()) };
    if m.highlights.is_empty() { return Ok(()); }
    // Asked twice: the first upload finished and its files are already cleaned up.
    if m.upload.state == "done" && !d.join(&m.highlights).exists() { return Ok(()); }
    m.upload.state = "uploading".into();
    m.save(d);
    let title = youtube::next_title();
    let prog = |p: f64| { set("Uploading highlights", p); ui.card_progress(0.3 + 0.7 * p); };
    let r = youtube::Uploader::new().and_then(|mut u| {
        let id = u.upload(&d.join(&m.highlights), &title, &describe(&m), &s.privacy, &prog)?;
        let _ = u.add_to_playlist(&id, &s.playlist);
        Ok(id)
    });
    match r {
        Ok(id) => {
            let url = format!("https://youtu.be/{id}");
            m.upload = clips::Upload { state: "done".into(), progress: 1.0, url: url.clone(), error: String::new() };
            m.save(d);
            ui.card("Uploaded".into(), title.clone(), None);
            log::info!("uploaded {title}: {}", m.upload.url);
            ui.notify("Highlights uploaded", &title, Some(PathBuf::from(url)));
            if s.delete_after_upload { clips::remove_videos(d.to_path_buf()); }
            Ok(())
        }
        Err(e) => {
            m.upload = clips::Upload { state: "failed".into(), error: e.to_string(), ..Default::default() };
            m.save(d);
            Err(format!("Upload failed: {e}"))
        }
    }
}

/// Map name that marks the combined video's folder.
const SESSION: &str = "Session";

/// The session's match.json: what it was made of (maps, kills, rounds, clips), for the app and
/// the YouTube description.
fn session_summary(id: String, matches: &[(PathBuf, Match)]) -> Match {
    let mut maps: Vec<&str> = matches.iter().map(|(_, m)| m.map.as_str()).filter(|m| !m.is_empty()).collect();
    maps.dedup();
    let n = matches.len();
    let mut m = Match {
        id, map: SESSION.into(), started: matches[0].1.started.clone(), ended: sys::local_time().iso(),
        result: format!("{n} match{} · {}", if n == 1 { "" } else { "es" }, maps.join(", ")),
        highlights: "highlights.mp4".into(), state: "ready".into(), ..Default::default()
    };
    for (d, x) in matches {
        m.kills.extend(x.kills.iter().cloned());
        m.deaths.extend(x.deaths.iter().cloned());
        m.rounds.extend(x.rounds.iter().cloned());
        m.clips.extend(x.clips.iter().map(|c| Clip { file: d.join(&c.file).to_string_lossy().into(), ..c.clone() }));
    }
    m.duration = m.clips.iter().map(|c| c.end - c.start).sum();
    m
}

/// One video for all the matches: their highlights joined in order.
fn bulk(dirs: &[PathBuf], s: &Settings, ui: &Ui, set: &dyn Fn(&str, f64)) -> Result<(), String> {
    let matches: Vec<(PathBuf, Match)> = dirs.iter().filter_map(|d| Some((d.clone(), Match::load(d)?)))
        .collect();
    if matches.is_empty() { return Ok(()); }
    set("Joining the session", 0.0);
    let parts: Vec<Clip> = matches.iter().map(|(d, m)| Clip { file: d.join(&m.highlights).to_string_lossy().into(), ..Default::default() }).collect();
    let root = Path::new(&s.clips_dir);
    let name = format!("Session {}", sys::local_time().iso().replace(':', "-"));
    let session = root.join(&name);
    let _ = fs::create_dir_all(session.join("clips"));
    let r = clips::highlights(&session, &parts).and_then(|_| {
        session_summary(name, &matches).save(&session);
        upload(&session, s, ui, set)
    });
    if r.is_err() {
        // The matches keep their own highlights and are joined again next time.
        clips::remove_match(session);
        return r;
    }
    let done = Match::load(&session).map(|m| m.upload).unwrap_or_default();
    for (d, mut m) in matches {
        if s.delete_after_upload { clips::remove_match(d); } else { m.upload = done.clone(); m.save(&d); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pending_finds_todays_matches_that_are_not_uploaded() {
        let root = std::env::temp_dir().join(format!("vc-pending-{}", std::process::id()));
        let add = |id: &str, map: &str, state: &str, video: bool| {
            let d = root.join(id);
            fs::create_dir_all(&d).unwrap();
            if video { fs::write(d.join("highlights.mp4"), b"x").unwrap(); }
            let upload = clips::Upload { state: state.into(), ..Default::default() };
            Match { map: map.into(), highlights: "highlights.mp4".into(), upload, ..Default::default() }.save(&d);
        };
        add("3 failed before", "Bind", "failed", true);
        add("1 never tried", "Split", "", true);
        add("2 uploaded", "Haven", "done", true);
        add("4 video gone", "Lotus", "", false);
        add("Session x", SESSION, "failed", true);
        add("0 old", "Pearl", "", true);
        fs::File::options().write(true).open(root.join("0 old/highlights.mp4")).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(90_000)).unwrap();
        let got: Vec<_> = pending(root.to_str().unwrap()).iter().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(got, ["1 never tried", "3 failed before"]);
    }

    #[test]
    fn shutdown_countdown_waits_for_every_job() {
        let root = std::env::temp_dir().join(format!("vc-shutdown-{}", std::process::id()));
        let s = Settings { shutdown: true, clips_dir: root.to_string_lossy().into(), ..Default::default() };
        let (jobs, _rx) = unbounded();
        let mut e = Engine {
            s, s_time: None, ui: Ui::new("Off", "Left"), tail: Tail::open().0, state: String::new(), map: String::new(), game: false,
            rec: None, live: None, jobs, work: Arc::default(), health: String::new(), shutdown_armed: false, shutdown_at: None,
        };
        e.shutdown_tick();
        assert!(e.shutdown_at.is_none(), "not armed");
        e.shutdown_armed = true;
        e.job(Job::UploadRest);
        e.shutdown_tick();
        assert!(e.shutdown_armed && e.shutdown_at.is_none(), "an upload is still queued");
        e.work.lock().unwrap().jobs -= 1;
        e.shutdown_tick();
        assert!(e.shutdown_at.is_some(), "all done: counting down");
        e.command(Cmd::CancelShutdown);
        e.shutdown_tick();
        assert!(e.shutdown_at.is_none(), "cancelled");
    }

    #[test]
    #[ignore = "needs ffmpeg on PATH"]
    fn joins_highlights_from_several_match_folders() {
        let root = std::env::temp_dir().join(format!("vc-join it's {}", std::process::id()));
        let ff = |a: &[&str]| std::process::Command::new(clips::ffmpeg()).args(a).output().unwrap();
        let mut matches = Vec::new();
        for i in 0..3 {
            let d = root.join(format!("match {i}"));
            fs::create_dir_all(&d).unwrap();
            let out = d.join("highlights.mp4");
            assert!(ff(&["-y", "-f", "lavfi", "-i", "testsrc=s=320x180:r=60:d=2", "-f", "lavfi", "-i", "sine=d=2", "-c:v", "libx264",
                "-pix_fmt", "yuv420p", "-c:a", "aac", out.to_str().unwrap()]).status.success());
            matches.push((d, Match { map: format!("Map{i}"), highlights: "highlights.mp4".into(), ..Default::default() }));
        }
        let session = root.join("Session x");
        fs::create_dir_all(session.join("clips")).unwrap();
        let parts: Vec<Clip> = matches.iter().map(|(d, m)| Clip { file: d.join(&m.highlights).to_string_lossy().into(), ..Default::default() }).collect();
        let r = clips::highlights(&session, &parts);
        let info = String::from_utf8_lossy(&ff(&["-i", session.join("highlights.mp4").to_str().unwrap()]).stderr).into_owned();
        let _ = fs::remove_dir_all(&root);
        r.unwrap();
        assert!(info.contains("Duration: 00:00:06"), "{info}");
        assert_eq!(session_summary("x".into(), &matches).result, "3 matches · Map0, Map1, Map2");
    }
}
