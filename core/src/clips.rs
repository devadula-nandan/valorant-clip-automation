//! Matches on disk, the clip planner and ffmpeg cutting.
//!
//! Each match is a folder under the clips folder: match.mp4 (the whole match), match.json (what
//! the WinUI app shows), clips\*.mp4, highlights.mp4 and short.mp4.
use crate::{settings::Settings, sys};
use serde::{Deserialize, Serialize};
use std::{
    fs, path::{Path, PathBuf}, process::Command, sync::OnceLock,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark { pub t: f64, pub round: u32 }

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Round { pub n: u32, pub start: f64, pub end: Option<f64> }

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Clip {
    pub file: String,
    pub start: f64,
    pub end: f64,
    pub round: u32,
    /// "Kill", "2K", "3K", "4K", "ACE" or "Quick"
    pub tag: String,
    pub kills: Vec<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Upload { pub state: String, pub progress: f64, pub url: String, pub error: String }

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Match {
    pub id: String,
    pub started: String,
    pub ended: String,
    pub map: String,
    pub result: String,
    /// "recording", "processing", "ready", "failed"
    pub state: String,
    pub duration: f64,
    pub encoder: String,
    pub capture: String,
    pub rounds: Vec<Round>,
    pub kills: Vec<Mark>,
    pub deaths: Vec<Mark>,
    pub bookmarks: Vec<f64>,
    pub quick: Vec<Mark>,
    pub clips: Vec<Clip>,
    pub highlights: String,
    pub short: String,
    pub upload: Upload,
}

impl Match {
    pub fn load(dir: &Path) -> Option<Match> { serde_json::from_slice(&fs::read(dir.join("match.json")).ok()?).ok() }
    /// Never recreates a deleted match folder.
    pub fn save(&self, dir: &Path) {
        if !dir.is_dir() { return; }
        let _ = crate::settings::write_atomic(&dir.join("match.json"), serde_json::to_vec_pretty(self).unwrap_or_default());
    }
    pub fn round_at(&self, t: f64) -> u32 {
        self.rounds.iter().rev().find(|r| r.start <= t).map(|r| r.n + 1).unwrap_or(1)
    }
}

pub fn tag_for(kills: usize) -> &'static str {
    match kills { 0 => "Quick", 1 => "Kill", 2 => "2K", 3 => "3K", 4 => "4K", _ => "ACE" }
}

/// Deletes a whole match. match.json goes first so the match vanishes from the app at once;
/// video files the window's player still holds are retried for a few seconds.
pub fn remove_match(dir: PathBuf) {
    let _ = fs::remove_file(dir.join("match.json"));
    retry_remove(move || fs::remove_dir_all(&dir).is_ok() || !dir.exists());
}

/// Deletes a match's videos but keeps match.json (kills, clips, YouTube link).
/// After upload: everything in the match folder goes except match.json (the record with the
/// YouTube link, so the window can still show the match).
pub fn remove_videos(dir: PathBuf) {
    retry_remove(move || {
        let left = || fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_name() != "match.json").map(|e| e.path()).collect::<Vec<_>>();
        for p in left() { let _ = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) }; }
        left().is_empty()
    });
}

fn retry_remove(done: impl Fn() -> bool + Send + 'static) {
    std::thread::spawn(move || {
        for _ in 0..20 {
            if done() { return; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// Kills closer than `gap` join one clip (at most 60 s); quick clips are the N seconds before the
/// key press. Times are clamped to the recording.
pub fn plan(m: &Match, s: &Settings) -> Vec<Clip> {
    let mut clips: Vec<Clip> = Vec::new();
    let mut kills = m.kills.clone();
    kills.sort_by(|a, b| a.t.total_cmp(&b.t));
    for k in kills {
        if let Some(c) = clips.last_mut() {
            let last = *c.kills.last().unwrap();
            if k.t - last <= s.gap && k.t + s.after - c.start <= 60.0 {
                c.kills.push(k.t);
                c.end = k.t + s.after;
                continue;
            }
        }
        clips.push(Clip { start: k.t - s.before, end: k.t + s.after, round: k.round, kills: vec![k.t], ..Default::default() });
    }
    for q in &m.quick {
        let mut c = Clip { start: q.t - s.quick_secs, end: q.t, round: q.round, ..Default::default() };
        // A kill clip that fits inside the quick clip folds into it (no repeats in the highlights).
        clips.retain(|k| {
            let inside = !k.kills.is_empty() && k.start >= c.start && k.end <= c.end;
            if inside { c.kills.extend(&k.kills); }
            !inside
        });
        clips.push(c);
    }
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    for c in clips.iter_mut() {
        c.start = c.start.max(0.0);
        if m.duration > 0.0 { c.end = c.end.min(m.duration); }
    }
    clips.retain(|c| c.end - c.start >= 1.0);
    for (i, c) in clips.iter_mut().enumerate() {
        c.tag = tag_for(c.kills.len()).into();
        c.file = format!("clips/{:02} R{} {}.mp4", i + 1, c.round, c.tag);
    }
    clips
}

pub fn ffmpeg() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("ffmpeg.exe")))
        .filter(|p| p.exists()).unwrap_or_else(|| PathBuf::from("ffmpeg.exe"))
}

fn run(args: &[String]) -> Result<(), String> {
    let out = sys::spawn(Command::new(ffmpeg()).args(["-hide_banner", "-loglevel", "error", "-y"]).args(args)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()))
        .and_then(|c| c.wait_with_output()).map_err(|e| format!("ffmpeg did not start: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("ffmpeg failed").to_string()) }
}

/// The first hardware H.264 encoder that works here, else x264.
fn encoder() -> &'static [&'static str] {
    static E: OnceLock<&'static [&'static str]> = OnceLock::new();
    E.get_or_init(|| {
        let options: [&'static [&'static str]; 3] = [
            &["-c:v", "h264_nvenc", "-preset", "p5", "-cq", "19"],
            &["-c:v", "h264_qsv", "-preset", "medium", "-global_quality", "21"],
            &["-c:v", "h264_amf", "-quality", "quality", "-qp_i", "19", "-qp_p", "21"],
        ];
        for o in options {
            let mut a: Vec<String> = ["-f", "lavfi", "-i", "color=c=black:s=256x144:d=0.2"].map(String::from).to_vec();
            a.extend(o.iter().map(|s| s.to_string()));
            a.extend(["-f", "null", "-"].map(String::from));
            if run(&a).is_ok() { return o; }
        }
        &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20"]
    })
}

fn enc_args() -> Vec<String> {
    let mut v: Vec<String> = encoder().iter().map(|s| s.to_string()).collect();
    v.extend(["-pix_fmt", "yuv420p", "-r", "60", "-c:a", "aac", "-b:a", "192k", "-ar", "48000", "-movflags", "+faststart"]
        .map(String::from));
    v
}

/// Cuts one clip out of the match recording; with slow motion the last `slow_len` seconds before
/// the first kill play at `slow_speed`.
pub fn cut(dir: &Path, c: &Clip, s: &Settings) -> Result<(), String> {
    let out = dir.join(&c.file);
    let _ = fs::create_dir_all(out.parent().unwrap());
    let len = c.end - c.start;
    let mut a: Vec<String> = vec!["-ss".into(), format!("{:.3}", c.start), "-t".into(), format!("{len:.3}"),
                                  "-i".into(), dir.join("match.mp4").to_string_lossy().into()];
    let slow_at = c.kills.first().map(|k| k - c.start).filter(|k| s.slowmo && *k > s.slow_len + 0.2);
    if let Some(k) = slow_at {
        let (a0, sp) = (k - s.slow_len, s.slow_speed);
        // atempo takes 0.5..2, so 0.25 is two halvings
        let at = if sp < 0.5 { format!("atempo={},atempo=0.5", sp / 0.5) } else { format!("atempo={sp}") };
        a.extend(["-filter_complex".into(), format!(
            "[0:v]trim=0:{a0},setpts=PTS-STARTPTS[v0];[0:v]trim={a0}:{k},setpts=(PTS-STARTPTS)/{sp}[v1];[0:v]trim={k},setpts=PTS-STARTPTS[v2];\
             [0:a]atrim=0:{a0},asetpts=PTS-STARTPTS[a0];[0:a]atrim={a0}:{k},asetpts=PTS-STARTPTS,{at}[a1];[0:a]atrim={k},asetpts=PTS-STARTPTS[a2];\
             [v0][a0][v1][a1][v2][a2]concat=n=3:v=1:a=1[v][a]"), "-map".into(), "[v]".into(), "-map".into(), "[a]".into()]);
    }
    a.extend(enc_args());
    a.push(out.to_string_lossy().into());
    run(&a)
}

/// Joins the clips (same encoder settings, so no re-encode) into highlights.mp4.
pub fn highlights(dir: &Path, clips: &[Clip]) -> Result<String, String> {
    let list = dir.join("clips/list.txt");
    let body: String = clips.iter().map(|c| format!("file '{}'\n", dir.join(&c.file).to_string_lossy().replace('\'', "'\\''"))).collect();
    fs::write(&list, body).map_err(|e| e.to_string())?;
    let r = run(&["-f", "concat", "-safe", "0", "-i", &list.to_string_lossy(), "-c", "copy", "-movflags", "+faststart",
                  &dir.join("highlights.mp4").to_string_lossy()].map(String::from));
    let _ = fs::remove_file(list);
    r.map(|_| "highlights.mp4".into())
}

/// Vertical 1080x1920 version of the highlights with the killfeed pinned on top.
pub fn short(dir: &Path) -> Result<String, String> {
    let (x, y, w, h) = crate::detect::crop_rect(1920, 1080);
    let f = format!("[0:v]crop=608:1080:656:0,scale=1080:1920[bg];[0:v]crop={w}:{h}:{x}:{y},scale=1080:-2[kf];[bg][kf]overlay=0:140[v]");
    let mut a: Vec<String> = vec!["-i".into(), dir.join("highlights.mp4").to_string_lossy().into(), "-filter_complex".into(), f,
                                  "-map".into(), "[v]".into(), "-map".into(), "0:a?".into()];
    a.extend(enc_args());
    a.push(dir.join("short.mp4").to_string_lossy().into());
    run(&a).map(|_| "short.mp4".into())
}

/// Clips (and highlights) for a finished match. Clips already cut with the same times are kept.
pub fn process(dir: &Path, m: &mut Match, s: &Settings, progress: &dyn Fn(f64)) -> Result<(), String> {
    let old = std::mem::take(&mut m.clips);
    let plan = if old.is_empty() { plan(m, s) } else { old.clone() };
    let n = plan.len().max(1) as f64;
    for (i, c) in plan.iter().enumerate() {
        if !dir.join(&c.file).exists() { cut(dir, c, s)?; }
        progress((i + 1) as f64 / n);
    }
    m.clips = plan;
    m.highlights = if m.clips.is_empty() { String::new() } else { highlights(dir, &m.clips)? };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn joins_close_kills_and_tags_them() {
        let s = Settings { before: 5.0, after: 3.0, gap: 8.0, quick_secs: 30.0, ..Default::default() };
        let mark = |t, round| Mark { t, round };
        let m = Match {
            duration: 600.0,
            kills: vec![mark(100.0, 3), mark(104.0, 3), mark(110.0, 3), mark(300.0, 9), mark(2.0, 1)],
            quick: vec![mark(500.0, 12)],
            ..Default::default()
        };
        let c = plan(&m, &s);
        let tags: Vec<_> = c.iter().map(|c| (c.tag.as_str(), c.start, c.end)).collect();
        assert_eq!(tags, vec![("Kill", 0.0, 5.0), ("3K", 95.0, 113.0), ("Kill", 295.0, 303.0), ("Quick", 470.0, 500.0)]);
        assert_eq!(c[1].file, "clips/02 R3 3K.mp4");
    }

    #[test]
    fn quick_clip_absorbs_kills_inside_it() {
        let s = Settings { before: 4.0, after: 2.0, gap: 8.0, quick_secs: 30.0, ..Default::default() };
        let mark = |t, round| Mark { t, round };
        let m = Match { duration: 60.0, kills: vec![mark(10.0, 1), mark(35.0, 2), mark(38.0, 2), mark(42.0, 2)], quick: vec![mark(55.0, 2)], ..Default::default() };
        let c: Vec<_> = plan(&m, &s).into_iter().map(|c| (c.file, c.start, c.end)).collect();
        assert_eq!(c, vec![("clips/01 R1 Kill.mp4".into(), 6.0, 12.0), ("clips/02 R2 3K.mp4".into(), 25.0, 55.0)]);
    }

    #[test]
    fn deleted_match_stays_deleted_and_upload_cleanup_keeps_the_record() {
        let root = std::env::temp_dir().join(format!("vc-del-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        for d in [&a, &b] { fs::create_dir_all(d.join("clips")).unwrap(); fs::write(d.join("match.mp4"), b"x").unwrap(); fs::write(d.join("clips/01.mp4"), b"x").unwrap(); fs::write(d.join("thumb.jpg"), b"x").unwrap(); Match::default().save(d); }
        remove_match(a.clone());
        remove_videos(b.clone());
        std::thread::sleep(std::time::Duration::from_millis(300));
        Match::default().save(&a);                      // a late save must not bring the folder back
        assert!(!a.exists());
        assert_eq!(fs::read_dir(&b).unwrap().count(), 1, "only match.json is left");
        assert!(b.join("match.json").exists());
        let _ = fs::remove_dir_all(root);
    }
}
