//! Video capture into a rolling buffer of 2 s segments (ffmpeg), plus the 5 fps killfeed strip.
//!
//! Video: Windows Graphics Capture (or Desktop Duplication) -> hardware encoder; frames stay on the
//! GPU. Stamped on the wall clock: anchored with RTCTIME during a 2 s warm-up, then the source's
//! steady timestamps. Kill detection gets its own small 5 fps capture of just the killfeed, in a
//! separate ffmpeg process (a second source in the recording's graph, or downloading full frames,
//! made the recording stutter: measured). Audio is recorded separately (audio.rs) on the same clock.
use crate::{detect, winsys};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::{AtomicBool, Ordering}, Arc, Condvar, Mutex},
    time::Duration,
};

pub const SEG_S: f64 = 2.0;

/// Capture sources, best first. Windows Graphics Capture is event driven (a frame per desktop
/// refresh), so resampling 144 Hz -> 60 picks evenly spaced frames: measured 3% repeated / 6%
/// skipped frames vs 11% / 20% for Desktop Duplication.
const SOURCES: [&str; 2] = [
    "gfxcapture=monitor_idx=0:max_framerate=240:capture_cursor=0",
    "ddagrab=output_idx=0:framerate=240:dup_frames=1:draw_mouse=0",
];

const QSV: &str = "hwmap=derive_device=qsv,format=qsv,vpp_qsv=format=nv12:out_range=1:out_color_matrix=bt709:out_color_primaries=bt709:out_color_transfer=bt709{size}";
const CPU: &str = "hwdownload,format=bgra,scale={size}out_color_matrix=bt709:out_range=tv,format=nv12";
const NV: &str = "-c:v h264_nvenc -preset p4 -tune hq -rc vbr -cq {q} -b:v 0 -maxrate 50M -bufsize 100M -spatial-aq 1 -profile:v high";

/// Encoders, first that works wins. Zero-copy paths first: frames stay on the GPU that owns the
/// desktop. On Optimus laptops that is the Intel iGPU, so NVENC fails there and Quick Sync wins,
/// which also leaves the game's GPU alone. Every path converts to BT.709 limited range.
#[derive(Clone, Copy, Debug)]
pub struct Encoder { pub name: &'static str, chain: &'static str, args: &'static str }
const ENCODERS: [Encoder; 6] = [
    Encoder { name: "h264_nvenc", chain: "scale_d3d11=format=nv12{size}", args: NV },
    Encoder { name: "h264_qsv", chain: QSV, args: "-c:v h264_qsv -preset medium -global_quality {q} -look_ahead 0 -forced_idr 1 -idr_interval 0 -profile:v high" },
    Encoder { name: "h264_amf", chain: "scale_d3d11=format=nv12{size}", args: "-c:v h264_amf -quality balanced -rc cqp -qp_i {q} -qp_p {q}" },
    Encoder { name: "h264_nvenc", chain: CPU, args: NV },
    Encoder { name: "h264_mf", chain: CPU, args: "-c:v h264_mf -hw_encoding 1 -rate_control quality -quality {mfq}" },
    Encoder { name: "libx264", chain: CPU, args: "-c:v libx264 -preset veryfast -crf {q}" },
];
pub const COLOR: [&str; 8] = ["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];

impl Encoder {
    pub fn zero_copy(&self) -> bool { !self.chain.starts_with("hwdownload") }

    pub fn args(&self, q: u32) -> Vec<String> {
        let mfq = (100 - 2 * q as i64).clamp(1, 100);
        self.args.replace("{q}", &q.to_string()).replace("{mfq}", &mfq.to_string())
            .split_whitespace().map(String::from).collect()
    }

    /// The same encoder fed with normal (CPU) frames, for cutting clips.
    pub fn offline_args(&self, q: u32) -> Vec<String> {
        if self.name == "h264_qsv" {
            return format!("-c:v h264_qsv -preset slow -global_quality {q} -look_ahead 0 -profile:v high")
                .split_whitespace().map(String::from).collect();
        }
        self.args(q)
    }

    /// Source D3D11 frames -> encoder input (1080p, BT.709 limited).
    fn chain(&self, height: u32) -> String {
        let size = if height == 1080 {
            ""
        } else if self.chain.starts_with("hwdownload") {
            "1920:1080:"
        } else if self.chain.contains("vpp_qsv") {
            ":w=1920:h=1080"
        } else {
            ":width=1920:height=1080"
        };
        self.chain.replace("{size}", size)
    }
}

fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

pub fn pick_source(ff: &Path, log: &dyn Fn(String)) -> Result<&'static str, String> {
    for src in SOURCES {
        let mut a = s(&[&ff.to_string_lossy(), "-hide_banner", "-loglevel", "error", "-filter_complex", src]);
        a.extend(s(&["-frames:v", "3", "-f", "null", "-"]));
        if matches!(winsys::run(&a, Duration::from_secs(30)), Some((true, _))) {
            return Ok(src);
        }
        log(format!("Capture source {} not usable here", src.split('=').next().unwrap()));
    }
    Err("Screen capture is not available (is the screen locked?)".into())
}

pub fn pick_encoder(ff: &Path, source: &str, log: &dyn Fn(String)) -> Result<Encoder, String> {
    for enc in ENCODERS {
        let graph = format!("{source},fps=60,{}", enc.chain(winsys::screen_size().1));
        let mut a = s(&[&ff.to_string_lossy(), "-hide_banner", "-loglevel", "error", "-filter_complex", &graph, "-frames:v", "5"]);
        a.extend(enc.args(23));
        a.extend(s(&["-f", "null", "-"]));
        if matches!(winsys::run(&a, Duration::from_secs(30)), Some((true, _))) {
            return Ok(enc);
        }
        log(format!("Encoder {} ({}) not usable here", enc.name, if enc.zero_copy() { "zero-copy" } else { "via CPU" }));
    }
    Err("No working video encoder".into())
}

/// Filters that stamp frames on the wall clock (minus C). Anchor = the SMALLEST (RTCTIME - PTS)
/// seen during the first 2 s: that frame reached setpts with no queueing. Anchoring on frame 0 alone
/// was ~150 ms late whenever encoder start-up held the first frames (measured with Quick Sync).
/// Warm-up frames are dropped, so timestamps never jump.
fn anchor(c: f64) -> String {
    format!("settb=AVTB,setpts='if(lt(PTS,2000000),st(0,if(eq(N,0),RTCTIME-PTS,min(ld(0),RTCTIME-PTS))));PTS+ld(0)-{}',select='gte(t,4)'",
            (c * 1_000_000.0) as i64)
}

#[derive(Clone, Debug)]
pub struct Seg { pub path: PathBuf, pub start: f64, pub end: f64 }

pub type OnStrip = Arc<dyn Fn(f64, &[u8]) + Send + Sync>;

/// Recording + detection ffmpeg processes. on_strip(epoch, strip) is called 5x/s from a worker
/// thread. `segments` holds finished segments, oldest first.
pub struct Capture {
    buf: PathBuf,
    c: f64,
    segments: Mutex<Vec<Seg>>,
    gone: Mutex<HashSet<String>>,
    alive: AtomicBool,
    pub err_tail: Mutex<VecDeque<String>>,
    procs: Mutex<Vec<Child>>,
    pts: (Mutex<HashMap<u64, f64>>, Condvar),
}

fn is_seg(name: &str) -> bool {
    name.len() == 12 && name.starts_with("seg") && name.ends_with(".ts") && name[3..9].bytes().all(|b| b.is_ascii_digit())
}

impl Capture {
    pub fn start(ff: &Path, source: &str, enc: Encoder, quality: u32, buf: &Path, on_strip: OnStrip,
                 log: Arc<dyn Fn(String) + Send + Sync>) -> Result<Arc<Capture>, String> {
        std::fs::create_dir_all(buf).map_err(|e| e.to_string())?;
        let c = winsys::now(); // clock origin: stream timestamps = epoch - C, so they start near 0
        let (w, h) = winsys::screen_size();
        let cap = Arc::new(Capture {
            buf: buf.into(), c, segments: Mutex::default(), gone: Mutex::default(), alive: AtomicBool::new(true),
            err_tail: Mutex::default(), procs: Mutex::default(), pts: (Mutex::default(), Condvar::new()),
        });
        // Recording process: full screen -> encoder -> 2 s segments.
        let graph = format!("{source},{},fps=60,{}[rec]", anchor(c), enc.chain(h));
        let mut rec = Command::new(ff);
        rec.args(["-hide_banner", "-loglevel", "error", "-nostats", "-y", "-filter_complex", &graph, "-map", "[rec]",
                  "-fps_mode:v", "cfr", "-r", "60"])
            .args(enc.args(quality)).args(["-g", "60", "-bf", "0"]).args(COLOR)
            .args(["-max_muxing_queue_size", "4096", "-f", "segment", "-segment_time", &SEG_S.to_string(),
                   "-segment_format", "mpegts", "-reset_timestamps", "0", "-segment_list_type", "csv", "-segment_list"])
            .arg(buf.join("segments.csv")).arg(buf.join("seg%06d.ts"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut rec = winsys::spawn(&mut rec).map_err(|e| format!("ffmpeg: {e}"))?;
        // Detection process: only the killfeed area, 5 fps, same clock.
        let (x, y, rw, rh) = detect::region(w, h);
        let reg = if source.starts_with("gfxcapture") {
            format!("gfxcapture=monitor_idx=0:max_framerate=30:capture_cursor=0:crop_left={x}:crop_top={y}:crop_right={}:crop_bottom={}",
                    w - x - rw, h - y - rh)
        } else {
            format!("ddagrab=output_idx=0:framerate=10:draw_mouse=0:video_size={rw}x{rh}:offset_x={x}:offset_y={y}")
        };
        let dgraph = format!("{reg},{},fps={},hwdownload,format=bgra[ds];{};[dt]showinfo=checksum=0[det]",
                             anchor(c), detect::DET_FPS, detect::strip_filter("ds", "dt"));
        let det = winsys::spawn(Command::new(ff)
            .args(["-hide_banner", "-loglevel", "info", "-nostats", "-filter_complex", &dgraph, "-map", "[det]",
                   "-f", "rawvideo", "pipe:1"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()));
        let mut det = match det {
            Ok(d) => d,
            Err(e) => {
                let _ = rec.kill();
                return Err(format!("ffmpeg: {e}"));
            }
        };

        let (k, out, err) = (cap.clone(), det.stdout.take().unwrap(), det.stderr.take().unwrap());
        let rec_err = rec.stderr.take().unwrap();
        let k2 = cap.clone();
        std::thread::Builder::new().name("rec-stderr".into()).spawn(move || {
            for line in BufReader::new(rec_err).lines().map_while(Result::ok) {
                k2.tail(format!("rec: {}", line.trim()));
            }
            k2.alive.store(false, Ordering::SeqCst);
        }).unwrap();
        let k3 = cap.clone();
        std::thread::Builder::new().name("det-stderr".into()).spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let (Some(a), Some(b)) = (line.find(" n:"), line.find("pts_time:")) {
                    let n = line[a + 3..].split_whitespace().next().and_then(|v| v.parse::<u64>().ok());
                    let t = line[b + 9..].split_whitespace().next().and_then(|v| v.parse::<f64>().ok());
                    if let (Some(n), Some(t)) = (n, t) {
                        k3.pts.0.lock().unwrap().insert(n, t + k3.c);
                        k3.pts.1.notify_all();
                    }
                } else if line.contains("rror") {
                    k3.tail(format!("det: {}", line.trim()));
                }
            }
        }).unwrap();
        std::thread::Builder::new().name("det-frames".into()).spawn(move || {
            let mut out = out;
            let mut buf = vec![0u8; detect::FRAME_BYTES];
            let (mut n, mut last) = (0u64, 0.0f64);
            // A frame can't arrive before it was captured: a timestamp later than its arrival means
            // the clock anchor was taken while frames were queued (seen live: detection started
            // during the game's start-up anchored 5.8 s late, so every clip's slow motion came 5.8 s
            // after the kill). Pull timestamps back by the worst such excess.
            let mut fix = 0.0f64;
            while out.read_exact(&mut buf).is_ok() {
                let arrived = winsys::now();
                // its timestamp arrives on stderr
                let map = k.pts.0.lock().unwrap();
                let (mut map, _) = k.pts.1.wait_timeout_while(map, Duration::from_secs(1), |m| !m.contains_key(&n)).unwrap();
                let t = map.remove(&n).unwrap_or(if n > 0 { last + 1.0 / detect::DET_FPS } else { winsys::now() });
                map.retain(|&i, _| i > n);
                drop(map);
                last = t;
                n += 1;
                if arrived - t < fix - 0.25 {
                    fix = arrived - t;
                    log(format!("Detection clock was {:.1} s ahead; corrected", -fix));
                }
                let t = t + fix;
                let f = on_strip.clone();
                if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(t, &buf))) {
                    log(format!("Detection error: {:?}", e.downcast_ref::<String>()));
                }
            }
            k.alive.store(false, Ordering::SeqCst);
        }).unwrap();
        cap.procs.lock().unwrap().extend([rec, det]);
        Ok(cap)
    }

    fn tail(&self, s: String) {
        let mut t = self.err_tail.lock().unwrap();
        t.push_back(s);
        while t.len() > 15 {
            t.pop_front();
        }
    }

    pub fn alive(&self) -> bool { self.alive.load(Ordering::SeqCst) }

    pub fn last_errors(&self, n: usize) -> String {
        let t = self.err_tail.lock().unwrap();
        t.iter().rev().take(n).rev().cloned().collect::<Vec<_>>().join(" | ")
    }

    /// Pick up newly finished segments from ffmpeg's list; returns a copy of all of them.
    pub fn segments(&self) -> Vec<Seg> {
        let mut segs = self.segments.lock().unwrap();
        if let Some(data) = winsys::read_shared(&self.buf.join("segments.csv")) {
            let gone = self.gone.lock().unwrap();
            let known: HashSet<String> = segs.iter().map(|s| s.path.file_name().unwrap().to_string_lossy().into()).collect();
            // a half-written line (read mid-update) must not get in: it once crashed the session
            for line in String::from_utf8_lossy(&data).lines() {
                let r: Vec<&str> = line.split(',').collect();
                if r.len() >= 3 && is_seg(r[0]) && !known.contains(r[0]) && !gone.contains(r[0]) {
                    if let (Ok(a), Ok(b)) = (r[1].parse::<f64>(), r[2].parse::<f64>()) {
                        segs.push(Seg { path: self.buf.join(r[0]), start: a + self.c, end: b + self.c });
                    }
                }
            }
            segs.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        segs.clone()
    }

    pub fn prune(&self, keep_from: f64) {
        let mut segs = self.segments.lock().unwrap();
        while segs.first().is_some_and(|s| s.end < keep_from) {
            let s = segs.remove(0);
            self.gone.lock().unwrap().insert(s.path.file_name().unwrap().to_string_lossy().into());
            let _ = std::fs::remove_file(&s.path);
        }
    }

    pub fn stop(&self) {
        for p in self.procs.lock().unwrap().iter_mut() {
            let _ = p.kill();
            let _ = p.wait();
        }
        self.alive.store(false, Ordering::SeqCst);
    }
}
