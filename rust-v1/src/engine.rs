//! The background engine: wait for VALORANT -> record -> detect own kills -> plan + cut clips ->
//! when a match ends (or, with Bulk upload, when the game closes) compile highlights -> upload ->
//! (UI handles shutdown).
//!
//! Runs on its own thread and reports to the UI with events. Never gives up: every step is
//! wrapped, logged and retried, and a panic restarts the loop instead of ending the app.
use crate::{
    audio::{self, AudioRecorder}, cutter, detect::{self, KillDetector}, planner::{Job, Planner},
    recorder::{self, Capture, Encoder}, settings::{self, Settings}, ui, winsys, youtube::{self, YtError},
};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex, Weak},
    thread, time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State { Starting, Waiting, Recording, Processing, Uploading, Error }

pub enum Ev {
    Log(String),
    State(State, String),
    Kills(usize),
    Clips(usize),
    Progress(f64),
    SessionDone { uploaded: bool },
    Notify { title: String, text: String, open: Option<String> },
}

pub fn log(msg: impl Into<String>) {
    let t = winsys::local_time();
    ui::post(Ev::Log(format!("{:02}:{:02}:{:02}  {}", t.hour, t.minute, t.second, msg.into())));
}
fn state(s: State, detail: &str) { ui::post(Ev::State(s, detail.into())); }

pub fn debug_log(text: &str) {
    let dir = settings::cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("errors.log")) {
        let _ = std::io::Write::write_all(&mut f, format!("{text}\n").as_bytes());
    }
}

pub fn start(ff: PathBuf) {
    thread::Builder::new().name("engine".into()).spawn(move || {
        audio::com_init();
        let mut cap: Option<(&'static str, Encoder)> = None;
        loop {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| main_once(&ff, &mut cap)));
            let err = match r {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => e,
                Err(p) => p.downcast_ref::<String>().cloned().or(p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default(),
            };
            log(format!("Error: {err}"));
            debug_log(&err);
            thread::sleep(Duration::from_secs(10));
        }
    }).unwrap();
}

fn main_once(ff: &Path, cap: &mut Option<(&'static str, Encoder)>) -> Result<(), String> {
    state(State::Waiting, "Waiting for VALORANT");
    while !winsys::game_running() {
        thread::sleep(Duration::from_secs(3));
    }
    let s = settings::current();
    let t = winsys::local_time();
    let out_dir = Path::new(&s.clips_dir).join(format!("{:04}-{:02}-{:02} {:02}.{:02}", t.year, t.month, t.day, t.hour, t.minute));
    let buf_parent = settings::cache_dir().join("buffer");
    winsys::rmtree(&buf_parent); // earlier sessions' leftovers
    let buf_root = buf_parent.join(format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second));
    log("VALORANT detected - recording");
    if winsys::free_gb(&settings::cache_dir()) < 5.0 {
        log("Warning: less than 5 GB free disk space for the recording buffer");
    }
    if cap.is_none() {
        let src = recorder::pick_source(ff, &|m| log(m))?;
        let enc = recorder::pick_encoder(ff, src, &|m| log(m))?;
        log(format!("Capture: {}, encoder: {}{}", src.split('=').next().unwrap(), enc.name, if enc.zero_copy() { " (zero-copy)" } else { "" }));
        *cap = Some((src, enc));
    }
    let (src, enc) = cap.unwrap();
    let sess = Arc::new(Session {
        ff: ff.into(), src, enc, s: s.clone(), out_dir: out_dir.clone(), buf_root: buf_root.clone(),
        inner: Mutex::new(Inner { planner: Planner::new(s.before, s.after, s.gap), kills: vec![], pending: vec![], clips: vec![], handed: 0, clip_no: 0 }),
        detector: Mutex::default(), recent: Mutex::default(), det_t: Mutex::new(0.0), runs: Mutex::default(), jobs: Mutex::new(None), matches: Mutex::default(),
    });
    *LIVE.lock().unwrap() = Arc::downgrade(&sess);
    let r = sess.run();
    *LIVE.lock().unwrap() = Weak::new();
    sess.close();
    winsys::rmtree(&buf_root); // clips are cut; the buffer is no longer needed
    // matches already handed off finish first (they may still be uploading)
    let mut results: Vec<bool> = sess.matches.lock().unwrap().drain(..).filter_map(|h| h.join().ok().flatten()).collect();
    let rest = sess.take_match();
    if r.is_ok() {
        results.extend(after_game(ff, &s, &out_dir, rest, "VALORANT closed"));
    }
    ui::post(Ev::SessionDone { uploaded: !results.is_empty() && results.iter().all(|&ok| ok) });
    r
}

static LIVE: Mutex<Weak<Session>> = Mutex::new(Weak::new());

/// Quick clip hotkey: save the last `quick_secs` seconds as a clip of this match (UI thread: only queues).
pub fn quick_clip() {
    let Some(sess) = LIVE.lock().unwrap().upgrade() else {
        return log("Quick clip: not recording (VALORANT isn't running)");
    };
    let secs = settings::current().quick_secs;
    let now = winsys::now();
    log(format!("Quick clip: last {secs:.0} s"));
    sess.queue(Job { start: now - secs, end: now, kills: vec![] });
}

/// Highlights of one match (or a whole session with Bulk upload): compile, upload, notify.
/// None if there was nothing to do, else whether it ended where the settings say (uploaded or saved).
fn after_game(ff: &Path, s: &Settings, out_dir: &Path, (kills, clips): (usize, Vec<PathBuf>), what: &str) -> Option<bool> {
    if clips.is_empty() {
        log(format!("{what} - no kills"));
        return None;
    }
    state(State::Processing, "Compiling highlights");
    let t = winsys::local_time();
    let video = out_dir.join(format!("Highlights {:04}-{:02}-{:02} {:02}.{:02}.{:02}.mp4", t.year, t.month, t.day, t.hour, t.minute, t.second));
    if let Err(e) = cutter::compile_highlights(ff, &clips, &video) {
        log(format!("Could not compile highlights: {e}"));
        return Some(false);
    }
    log(format!("{what} - highlights video: {}", video.display()));
    let summary = format!("{kills} kill{}, {} clip{}", if kills == 1 { "" } else { "s" }, clips.len(), if clips.len() == 1 { "" } else { "s" });
    if !s.upload {
        ui::post(Ev::Notify { title: "Highlights saved".into(), text: summary, open: Some(out_dir.to_string_lossy().into()) });
        return Some(true);
    }
    // one upload at a time (matches can overlap a slow upload); the day's number is taken on success
    static UPLOADING: Mutex<()> = Mutex::new(());
    let _one = UPLOADING.lock().unwrap_or_else(|e| e.into_inner());
    let day = format!("{:04}-{:02}-{:02}", t.year, t.month, t.day);
    let n = upload_number(&day, None);
    let title = format!("Valorant Highlights {:02} {} {:04} ({n})", t.day, t.month_name(), t.year);
    let Some(url) = upload(&video, &title, &format!("{summary}. Recorded with Valorant Clipper."), s) else {
        ui::post(Ev::Notify { title: "Upload failed".into(), text: format!("{summary} saved on this PC"),
                              open: Some(out_dir.to_string_lossy().into()) });
        return Some(false);
    };
    upload_number(&day, Some(n));
    ui::post(Ev::Notify { title: "Highlights uploaded".into(), text: format!("{title}: {summary} - {url}"), open: Some(url) });
    if settings::current().delete_after_upload { // current value, not the one at session start
        // only this upload's files: the folder may hold the next match's clips already
        let left = clips.iter().chain([&video]).filter(|f| std::fs::remove_file(f).is_err() && f.exists()).count();
        let _ = std::fs::remove_dir(out_dir); // only if empty
        log(if left > 0 { format!("Could not delete {left} file(s) in {}", out_dir.display()) }
            else { "Local clips and highlights deleted after upload".into() });
    }
    Some(true)
}

/// Uploads are titled "Valorant Highlights 07 Dec 2026 (1)", (2), ... per day: the next number
/// for `day`, or with `used` record it as taken (%APPDATA%\ValorantClipper\upload_count.txt).
fn upload_number(day: &str, used: Option<u32>) -> u32 {
    let path = settings::data_dir().join("upload_count.txt");
    if let Some(n) = used {
        let _ = std::fs::write(&path, format!("{day} {n}"));
        return n;
    }
    let last = std::fs::read_to_string(&path).ok()
        .and_then(|t| t.trim().strip_prefix(day)?.trim().parse::<u32>().ok())
        .unwrap_or(0);
    last + 1
}

/// Watches VALORANT's own log (read-only) for the end of a match: the game flow leaves InGame
/// ("Transitioning from InGame to ...") when a match is over or you leave it.
pub struct GameLog { path: PathBuf, pos: u64 }

impl GameLog {
    pub fn new(path: PathBuf) -> Self {
        let pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0); // only what comes next
        GameLog { path, pos }
    }
    fn valorant() -> Self {
        GameLog::new(std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
            .join(r"VALORANT\Saved\Logs\ShooterGame.log"))
    }
    /// True if a match ended since the last call.
    pub fn match_ended(&mut self) -> bool {
        use std::{io::{Read, Seek, SeekFrom}, os::windows::fs::OpenOptionsExt};
        let Ok(mut f) = std::fs::OpenOptions::new().read(true).share_mode(7).open(&self.path) else { return false };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.pos {
            self.pos = 0; // a new log (the game restarted)
        }
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(self.pos)).is_err() || f.take(len - self.pos).read_to_end(&mut buf).is_err() {
            return false;
        }
        let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1); // whole lines only
        self.pos += end as u64;
        let pat = b"Transitioning from InGame to";
        buf[..end].windows(pat.len()).any(|w| w == pat)
    }
}

#[cfg(test)]
#[test]
fn game_log() {
    let p = std::env::temp_dir().join(format!("vc-gamelog-{}.log", std::process::id()));
    std::fs::write(&p, "old: Transitioning from InGame to MainMenu\n").unwrap();
    let mut g = GameLog::new(p.clone());
    assert!(!g.match_ended()); // history is ignored
    let add = |t: &str| { use std::io::Write; std::fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(t.as_bytes()).unwrap(); };
    add("x Transitioning from Pregame to TransitionToInGame\ny Transitioning from InG");
    assert!(!g.match_ended());
    add("ame to TransitionToMainMenu\n"); // the line was half written last time
    assert!(g.match_ended());
    assert!(!g.match_ended());
    std::fs::write(&p, "Transitioning from InGame to MainMenu\n").unwrap(); // game restarted: new, shorter log
    assert!(g.match_ended());
    let _ = std::fs::remove_file(&p);
    assert_eq!(upload_number("1999-01-01", None) >= 1, true);
}

fn upload(video: &Path, title: &str, desc: &str, s: &Settings) -> Option<String> {
    state(State::Uploading, "Uploading to YouTube");
    for _ in 0..3 {
        let r = (|| -> Result<String, YtError> {
            let mut up = youtube::Uploader::new(Box::new(log))?;
            let id = up.upload(video, title, desc, &s.privacy, &|f| ui::post(Ev::Progress(f)))?;
            let url = format!("https://youtu.be/{id}");
            log(format!("Uploaded: {url}"));
            let pl = s.playlist.trim();
            if !pl.is_empty() {
                match up.add_to_playlist(&id, pl) {
                    Ok(()) => log(format!("Added to playlist '{pl}'")),
                    Err(e) => log(format!("Could not add to playlist: {e}")),
                }
            }
            Ok(url)
        })();
        match r {
            Ok(url) => return Some(url),
            Err(YtError::Fatal(e)) => {
                log(format!("Upload failed: {e}"));
                return None;
            }
            Err(YtError::Retry(e)) => {
                log(format!("Upload error ({e}); retrying"));
                thread::sleep(Duration::from_secs(15));
            }
        }
    }
    None
}

/// clips: this match's (or with Bulk upload, this session's); handed: kills already handed off
/// with an earlier match; clip_no: clip names keep counting across matches (same folder).
struct Inner { planner: Planner, kills: Vec<f64>, pending: Vec<Job>, clips: Vec<PathBuf>, handed: usize, clip_no: usize }

enum Msg { Cut(Job), MatchEnd }

#[derive(Clone)]
struct Run { cap: Arc<Capture>, aud: Option<Arc<AudioRecorder>> }

/// One VALORANT session: capture runs (restarted if they die), detection, planning, cutting.
struct Session {
    ff: PathBuf, src: &'static str, enc: Encoder, s: Settings, out_dir: PathBuf, buf_root: PathBuf,
    inner: Mutex<Inner>,
    detector: Mutex<KillDetector>,
    recent: Mutex<std::collections::VecDeque<Vec<u8>>>, // the last CONFIRM detection strips
    det_t: Mutex<f64>, // newest moment detection has seen (its own timeline)
    runs: Mutex<Vec<Run>>,
    jobs: Mutex<Option<mpsc::Sender<Msg>>>,
    matches: Mutex<Vec<thread::JoinHandle<Option<bool>>>>, // finished matches being compiled / uploaded
}

impl Session {
    fn start_run(self: &Arc<Self>) -> Result<(), String> {
        let n = self.runs.lock().unwrap().len() + 1;
        let aud = self.start_audio(n);
        let me: Weak<Session> = Arc::downgrade(self);
        let cap = Capture::start(&self.ff, self.src, self.enc, self.s.crf(), &self.buf_root.join(format!("v{n}")),
                                 Arc::new(move |t, b| if let Some(s) = me.upgrade() { s.on_strip(t, b) }), Arc::new(log))?;
        self.runs.lock().unwrap().push(Run { cap, aud });
        Ok(())
    }

    fn start_audio(&self, n: usize) -> Option<Arc<AudioRecorder>> {
        match AudioRecorder::start(&self.buf_root.join(format!("a{n}_{}", winsys::now() as u64))) {
            Ok(a) => Some(a),
            Err(e) => {
                log(format!("No game audio ({e}); clips will be silent until it's back"));
                None
            }
        }
    }

    fn on_strip(&self, t: f64, buf: &[u8]) {
        {
            let mut d = self.det_t.lock().unwrap();
            *d = d.max(t);
        }
        let n = self.detector.lock().unwrap().feed(buf);
        let frames = {
            let mut r = self.recent.lock().unwrap();
            r.push_back(buf.to_vec());
            while r.len() > detect::CONFIRM as usize {
                r.pop_front();
            }
            if n > 0 { r.iter().cloned().collect::<Vec<_>>() } else { vec![] }
        };
        let t = t - (detect::CONFIRM - 1) as f64 / detect::DET_FPS; // a kill counts on its row's CONFIRM-th frame
        for _ in 0..n {
            let (count, this_match, job) = {
                let mut i = self.inner.lock().unwrap();
                i.kills.push(t);
                let job = i.planner.kill(t);
                (i.kills.len(), i.kills.len() - i.handed, job)
            };
            log(format!("Kill #{this_match}"));
            save_kill_frames(count, &frames);
            ui::post(Ev::Kills(this_match));
            if let Some(j) = job {
                self.queue(j);
            }
        }
    }

    fn queue(&self, job: Job) {
        self.inner.lock().unwrap().pending.push(job.clone());
        if let Some(tx) = &*self.jobs.lock().unwrap() {
            let _ = tx.send(Msg::Cut(job));
        }
    }

    fn run(self: &Arc<Self>) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        *self.jobs.lock().unwrap() = Some(tx);
        self.start_run()?;
        state(State::Recording, "Recording - watching for your kills");
        let me = self.clone();
        let cutter = thread::Builder::new().name("cutter".into()).spawn(move || {
            while let Ok(msg) = rx.recv() {
                let job = match msg {
                    Msg::Cut(job) => job,
                    Msg::MatchEnd => { // every clip of the match is cut by now
                        let m = me.take_match();
                        ui::post(Ev::Kills(0));
                        ui::post(Ev::Clips(0));
                        let (ff, s, dir) = (me.ff.clone(), settings::current(), me.out_dir.clone());
                        let h = thread::spawn(move || {
                            let r = after_game(&ff, &s, &dir, m, "Match over");
                            state(State::Recording, "Recording - watching for your kills");
                            r
                        });
                        me.matches.lock().unwrap().push(h);
                        continue;
                    }
                };
                if let Err(e) = me.cut(&job) {
                    log(format!("Could not save clip: {e}"));
                }
                let mut i = me.inner.lock().unwrap();
                if let Some(p) = i.pending.iter().position(|j| *j == job) {
                    i.pending.remove(p);
                }
            }
        }).unwrap();
        let mut last_health = winsys::now();
        let mut game_log = GameLog::valorant();
        let mut match_end: Option<f64> = None; // when the ended match's last clip is fully recorded
        loop {
            thread::sleep(Duration::from_millis(500));
            let now = winsys::now();
            let run = self.runs.lock().unwrap().last().cloned().unwrap();
            run.cap.segments();
            // Decide on the detection timeline, not the wall clock: if detection frames arrive late
            // (static screen), a clip must not be released before later kills have been seen.
            let t = *self.det_t.lock().unwrap();
            let job = if t > 0.0 { self.inner.lock().unwrap().planner.poll(t) } else { None };
            if let Some(j) = job {
                self.queue(j);
            }
            self.prune(now);
            if match_end.is_some_and(|e| now >= e) {
                match_end = None;
                let job = self.inner.lock().unwrap().planner.flush();
                if let Some(j) = job {
                    self.queue(j);
                }
                if let Some(tx) = &*self.jobs.lock().unwrap() {
                    let _ = tx.send(Msg::MatchEnd);
                }
            }
            if now - last_health > 5.0 {
                last_health = now;
                if !winsys::game_running() {
                    break;
                }
                let s = settings::current();
                if game_log.match_ended() && s.upload && !s.bulk_upload && match_end.is_none() {
                    log("Match over");
                    let last = self.inner.lock().unwrap().planner.last_pending_kill();
                    match_end = Some(last.map_or(now, |k| k + self.s.after + recorder::SEG_S + 1.5));
                }
                if !run.cap.alive() {
                    log(format!("Screen capture stopped ({}); restarting", run.cap.last_errors(2)));
                    run.cap.stop();
                    if let Err(e) = self.start_run() {
                        log(format!("Could not restart capture: {e}"));
                    }
                } else if run.aud.as_ref().map_or(true, |a| !a.alive() || audio::default_device_id().is_some_and(|id| id != a.device_id)) {
                    if let Some(a) = &run.aud {
                        a.stop();
                        log("Audio device changed; switching");
                    }
                    let n = self.runs.lock().unwrap().len();
                    let aud = self.start_audio(n);
                    if let Some(a) = &aud {
                        log(format!("Game audio: {}", a.name));
                    }
                    self.runs.lock().unwrap().last_mut().unwrap().aud = aud;
                }
            }
        }
        // game closed: finish the last clip once its end is recorded
        let last = self.inner.lock().unwrap().planner.last_pending_kill();
        if let Some(k) = last {
            let wait_until = k + self.s.after + recorder::SEG_S + 1.5;
            while winsys::now() < wait_until {
                thread::sleep(Duration::from_millis(250));
            }
        }
        let job = self.inner.lock().unwrap().planner.flush();
        if let Some(j) = job {
            self.queue(j);
        }
        if let Some(tx) = self.jobs.lock().unwrap().take() {
            drop(tx); // the cutter finishes the queue, then stops
        }
        state(State::Processing, "Saving the last clips");
        let _ = cutter.join();
        Ok(())
    }

    fn prune(&self, now: f64) {
        let keep = {
            let i = self.inner.lock().unwrap();
            let quick = settings::current();
            let quick = if quick.quick_clip { now - quick.quick_secs } else { now };
            i.pending.iter().map(|j| j.start).fold(i.planner.keep_from(now).min(quick), f64::min) - 2.0
        };
        for r in self.runs.lock().unwrap().iter() {
            r.cap.prune(keep);
            if let Some(a) = &r.aud {
                a.prune(keep);
            }
        }
    }

    fn cut(&self, job: &Job) -> Result<(), String> {
        std::fs::create_dir_all(&self.out_dir).map_err(|e| e.to_string())?;
        // the run holding the clip's end; wait until that footage is on disk (screen capture only
        // sends changed frames, so a static screen, e.g. alt-tabbed, can hold segments back)
        for _ in 0..120 {
            let runs = self.runs.lock().unwrap().clone();
            for r in runs.iter().rev() {
                let segs = r.cap.segments();
                if segs.first().is_some_and(|s| s.start <= job.end) && segs.last().is_some_and(|s| s.end >= job.end - 0.05) {
                    let n = { let mut i = self.inner.lock().unwrap(); i.clip_no += 1; i.clip_no };
                    let k = job.kills.len();
                    let name = match k { 0 => format!("Clip {n:03} - quick clip.mp4"), 1 => format!("Clip {n:03} - 1 kill.mp4"), _ => format!("Clip {n:03} - {k} kills.mp4") };
                    let path = self.out_dir.join(name);
                    cutter::cut_clip(&self.ff, &self.enc, self.s.crf(), &segs, r.aud.as_deref(), job.start, job.end, &job.kills, &path,
                                     self.s.slowmo, self.s.slow_len, self.s.slow_speed)?;
                    let count = {
                        let mut i = self.inner.lock().unwrap();
                        i.clips.push(path.clone());
                        i.clips.len()
                    };
                    log(format!("Saved {} ({:.0}s)", path.file_name().unwrap().to_string_lossy(), job.end - job.start));
                    ui::post(Ev::Clips(count));
                    return Ok(());
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
        Err("footage not found in the buffer".into())
    }

    /// This match's kill count and clips, handed off (the next match starts from zero).
    fn take_match(&self) -> (usize, Vec<PathBuf>) {
        let mut i = self.inner.lock().unwrap();
        let kills = i.kills.len() - i.handed;
        i.handed = i.kills.len();
        (kills, std::mem::take(&mut i.clips))
    }

    fn close(&self) {
        for r in self.runs.lock().unwrap().iter() {
            r.cap.stop();
            if let Some(a) = &r.aud {
                a.stop();
            }
        }
    }
}

/// The detection frames that confirmed a kill, as BMPs in %LOCALAPPDATA%\ValorantClipper\kills
/// (newest 60 kept): proof to check a miscount against.
fn save_kill_frames(n: usize, frames: &[Vec<u8>]) {
    let dir = settings::cache_dir().join("kills");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let t = winsys::local_time();
    for (i, f) in frames.iter().enumerate() {
        let (w, h) = (detect::KW, detect::KH);
        let mut b = Vec::with_capacity(54 + f.len());
        b.extend(b"BM");
        b.extend(((54 + f.len()) as u32).to_le_bytes());
        b.extend([0u8; 4]);
        b.extend(54u32.to_le_bytes());
        b.extend(40u32.to_le_bytes());
        b.extend((w as i32).to_le_bytes());
        b.extend((h as i32).to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(24u16.to_le_bytes());
        b.extend([0u8; 24]);
        for y in (0..h).rev() {   // bottom-up BGR rows (520 * 3 is already a multiple of 4)
            for px in f[y * w * 3..(y + 1) * w * 3].chunks(3) {
                b.extend([px[2], px[1], px[0]]);
            }
        }
        let name = format!("{:04}{:02}{:02}-{:02}{:02}{:02} kill{n:02} frame{}.bmp", t.year, t.month, t.day, t.hour, t.minute, t.second, i + 1);
        let _ = std::fs::write(dir.join(name), b);
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for old in files.iter().rev().skip(60) {
            let _ = std::fs::remove_file(old);
        }
    }
}
