//! Cut clips out of the buffers, optional slow motion before each kill, compile highlights.
//!
//! Video comes from the segment buffer (decoded and trimmed by timestamp), audio from the PCM buffer
//! by sample arithmetic, both starting at exactly the clip start. Every clip is re-encoded once
//! (constant 60 fps, AAC with exactly the video's length) so clips concatenate later without drift.
use crate::{audio::{AudioRecorder, RATE}, recorder::{Encoder, Seg, COLOR}, winsys};
use std::{fs, path::Path, process::{Command, Stdio}};

/// [(a, b, speed)] in clip-relative seconds. Slow motion covers [kill - slow_len, kill + AFTER_KILL].
/// The kill time is when its killfeed row appeared (up to a detection frame late): the margin
/// after it keeps the shot itself inside the slow part.
pub const AFTER_KILL: f64 = 0.5;
pub fn pieces(start: f64, end: f64, kills: &[f64], slowmo: bool, slow_len: f64, speed: f64) -> Vec<(f64, f64, f64)> {
    let len = end - start;
    if !slowmo {
        return vec![(0.0, len, 1.0)];
    }
    let (mut out, mut pos) = (vec![], 0.0f64);
    let mut ks = kills.to_vec();
    ks.sort_by(f64::total_cmp);
    for k in ks {
        let (a, b) = (pos.max(k - start - slow_len), len.min(k - start + AFTER_KILL));
        if b - a < 0.2 {
            continue;
        }
        if a > pos {
            out.push((pos, a, 1.0));
        }
        out.push((a, b, speed));
        pos = b;
    }
    if len > pos {
        out.push((pos, len, 1.0));
    }
    out
}

/// atempo accepts 0.5..2 per instance; chain for slower.
fn atempo(mut speed: f64) -> String {
    let mut f = vec![];
    while speed < 0.5 {
        f.push("atempo=0.5".to_string());
        speed /= 0.5;
    }
    f.push(format!("atempo={speed:.4}"));
    f.join(",")
}

/// parts are clip-relative; the video input starts `voff` seconds before the clip, audio at it.
fn filtergraph(parts: &[(f64, f64, f64)], audio: bool, voff: f64) -> String {
    let (mut g, mut ins) = (vec![], String::new());
    for (i, &(a, b, s)) in parts.iter().enumerate() {
        let dur = (b - a) / s;
        g.push(format!("[0:v]trim=start={:.4}:end={:.4},setpts=(PTS-STARTPTS)/{s}[v{i}]", a + voff, b + voff));
        ins += &format!("[v{i}]");
        if audio {
            let tempo = if s == 1.0 { String::new() } else { format!(",{}", atempo(s)) };
            g.push(format!("[1:a]atrim=start={a:.3}:end={b:.3},asetpts=PTS-STARTPTS{tempo},aresample={RATE},apad,atrim=end_sample={}[a{i}]",
                           (dur * RATE as f64).round() as i64));
            ins += &format!("[a{i}]");
        }
    }
    g.push(format!("{ins}concat=n={}:v=1:a={}[vc]{}", parts.len(), audio as u8, if audio { "[ac]" } else { "" }));
    g.push("[vc]fps=60,format=nv12[vo]".into());
    g.join(";")
}

fn ffmpeg(ff: &Path, args: &[String]) -> Result<(), String> {
    let out = winsys::spawn(Command::new(ff).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()))
        .and_then(|c| c.wait_with_output())
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let e = String::from_utf8_lossy(&out.stderr);
    let e = e.trim();
    Err(e[e.len().saturating_sub(400)..].to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn cut_clip(ff: &Path, enc: &Encoder, quality: u32, segments: &[Seg], audio: Option<&AudioRecorder>, start: f64, end: f64,
                kills: &[f64], out: &Path, slowmo: bool, slow_len: f64, speed: f64) -> Result<(), String> {
    let segs: Vec<&Seg> = segments.iter().filter(|s| s.start < end && s.end > start).collect();
    if segs.is_empty() {
        return Err("footage for this clip is no longer in the buffer".into());
    }
    let start = start.max(segs[0].start);
    let end = end.min(segs[segs.len() - 1].end);
    let wav = out.with_extension("wav");
    if let Some(a) = audio {
        a.write_wav(start, end, &wav).map_err(|e| e.to_string())?;
    }
    // No input seeking (it landed inconsistently on joined segments): decode the few overlapping
    // segments and trim by timestamp. Input time 0 = the first segment's start.
    let graph = filtergraph(&pieces(start, end, kills, slowmo, slow_len, speed), audio.is_some(), start - segs[0].start);
    let src = format!("concat:{}", segs.iter().map(|s| s.path.to_string_lossy()).collect::<Vec<_>>().join("|"));
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-i", &src].map(String::from).to_vec();
    if audio.is_some() {
        a.extend(["-i".into(), wav.to_string_lossy().into()]);
    }
    a.extend(["-filter_complex".into(), graph, "-map".into(), "[vo]".into()]);
    if audio.is_some() {
        a.extend(["-map".into(), "[ac]".into()]);
    }
    a.extend(enc.offline_args(quality));
    a.extend(["-g".into(), "120".into()]);
    a.extend(COLOR.map(String::from));
    if audio.is_some() {
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    }
    a.extend(["-movflags".into(), "+faststart".into(), out.to_string_lossy().into()]);
    let r = ffmpeg(ff, &a);
    let _ = fs::remove_file(&wav);
    r
}

/// Join finished clips (same format) without re-encoding video.
pub fn compile_highlights(ff: &Path, clips: &[std::path::PathBuf], out: &Path) -> Result<(), String> {
    let lst = out.with_extension("txt");
    let body: String = clips.iter()
        .map(|c| format!("file '{}'\n", c.to_string_lossy().replace('\\', "/").replace('\'', r"'\''")))
        .collect();
    fs::write(&lst, body).map_err(|e| e.to_string())?;
    // video copied; audio re-encoded from the decoded clips: stream-copying AAC adds each clip's
    // encoder priming (~21 ms), which drifted the sound later clip after clip (measured).
    let a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", &lst.to_string_lossy(),
                          "-c:v", "copy", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart", &out.to_string_lossy()]
        .map(String::from).to_vec();
    let r = ffmpeg(ff, &a);
    let _ = fs::remove_file(&lst);
    r
}

pub fn selftest() {
    assert_eq!(pieces(100., 110., &[105.], false, 1.0, 0.5), vec![(0.0, 10.0, 1.0)]);
    let p = pieces(100., 110., &[105.], true, 1.0, 0.5);
    assert!((p[0].1 - 4.0).abs() < 1e-9 && (p[1].1 - 5.5).abs() < 1e-9 && p[1].2 == 0.5 && p[2].1 == 10.0, "{p:?}");
    let p = pieces(100., 110., &[100.5, 101.], true, 1.0, 0.5);
    assert!(p[0].0 == 0.0 && p.iter().all(|x| x.1 > x.0) && p.last().unwrap().1 == 10.0);
    assert_eq!(atempo(0.25), "atempo=0.5,atempo=0.5000");
    let g = filtergraph(&[(0., 4., 1.0), (4., 5.15, 0.5)], true, 0.0);
    assert!(g.contains("concat=n=2:v=1:a=1") && g.contains("atempo=0.5000"), "{g}");
}

#[cfg(test)]
#[test]
fn cutter() { selftest() }
