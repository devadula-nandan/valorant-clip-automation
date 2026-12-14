//! Game sound: WASAPI loopback of the default speakers (no mic), straight from Windows' audio
//! engine, converted by Windows to 48 kHz 16-bit stereo. Written as raw PCM chunk files: sample i of
//! a run always means wall time start_t + i/48000, so clips take audio by sample arithmetic and A/V
//! sync is fixed by construction.
//!
//! WASAPI loopback sends nothing while nothing plays. Every packet carries the performance-counter
//! time of its first frame; it is placed at its true play time (that minus the loopback delay): a
//! real gap is filled with silence, a fast device clock is trimmed.
use crate::winsys;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Media::Audio::*,
    System::{Com::*, Performance::*},
};

pub const RATE: u32 = 48_000;
pub const CH: u16 = 2;
const BPS: usize = 4; // bytes per frame
const CHUNK_S: u64 = 10;
const N: u64 = CHUNK_S * RATE as u64; // samples per chunk file
/// Loopback data reaches us this long after it is heard (on top of the stream latency).
/// Measured 100-113 ms against the DAC clock on this PC (tests/audio_sync.py).
pub const LOOPBACK_EXTRA: f64 = 0.100;
const TOL: f64 = 0.03; // tolerated placement error before padding/trimming (s)

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn perf() -> f64 {
    let (mut c, mut f) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 / f as f64
}

/// Id of the current default speakers (to notice a device switch). Call after com_init().
pub fn default_device_id() -> Option<String> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = dev.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as _));
        s
    }
}

struct Shared {
    chunks: Mutex<BTreeMap<u64, PathBuf>>, // k -> path (complete or being written)
    alive: AtomicBool,
    stop: AtomicBool,
}

pub struct AudioRecorder {
    buf: PathBuf,
    pub name: String,
    pub device_id: String,
    pub start_t: f64,
    sh: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Writer {
    buf: PathBuf,
    sh: Arc<Shared>,
    file: Option<File>,
    k: u64,
    captured: u64,
    // placement
    t0: f64,      // perf time of sample 0
    lat: f64,
    last_pkt: f64,  // perf time of the end of the last packet
    last_seen: f64, // perf time we last got a packet
    window: Vec<f64>,
}

impl Writer {
    fn write(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let k = self.captured / N;
            if self.file.is_none() || k != self.k {
                self.k = k;
                let p = self.buf.join(format!("aud{k:06}.pcm"));
                self.file = File::create(&p).ok();
                self.sh.chunks.lock().unwrap().insert(k, p);
            }
            let take = (((k + 1) * N - self.captured) as usize).min(data.len() / BPS);
            if let Some(f) = &mut self.file {
                let _ = f.write_all(&data[..take * BPS]);
            }
            data = &data[take * BPS..];
            self.captured += take as u64;
        }
    }

    fn silence(&mut self, n: i64) {
        if n > 0 {
            self.write(&vec![0u8; n as usize * BPS]);
        }
    }

    /// A packet whose first frame was captured at perf time `t`.
    fn packet(&mut self, t: f64, mut data: &[u8]) {
        let frames = (data.len() / BPS) as f64;
        let should = (t - self.lat - self.t0) * RATE as f64; // true index of this packet
        let mut err = (should - self.captured as f64) / RATE as f64; // + = we are behind
        if t - self.last_pkt > 0.06 {
            // sound (re)started after silence: place it exactly
            self.window.clear();
            if err > 0.0 {
                self.silence((err * RATE as f64) as i64);
                err = 0.0;
            }
        }
        self.last_pkt = t + frames / RATE as f64;
        self.window.push(err);
        if self.window.len() > 200 {
            self.window.remove(0);
        }
        if self.window.len() == 200 {
            let lo = self.window.iter().cloned().fold(f64::MAX, f64::min);
            let hi = self.window.iter().cloned().fold(f64::MIN, f64::max);
            if lo > TOL {
                // device slower than wall clock
                self.silence((lo * RATE as f64) as i64);
                self.window.clear();
            } else if hi < -TOL {
                // device faster: trim this packet
                let cut = ((-hi * RATE as f64) as usize).min(data.len() / BPS);
                data = &data[cut * BPS..];
                self.window.clear();
            }
        }
        self.write(data);
    }

    /// While nothing plays, keep the stream filled up to (now - delay - margin).
    fn idle(&mut self, now: f64) {
        if now - self.last_seen > 0.1 {
            let upto = ((now - self.lat - 0.05 - self.t0) * RATE as f64) as i64;
            self.silence(upto - self.captured as i64);
        }
    }
}

impl AudioRecorder {
    pub fn start(buf: &Path) -> Result<Arc<AudioRecorder>, String> {
        fs::create_dir_all(buf).map_err(|e| e.to_string())?;
        let sh = Arc::new(Shared { chunks: Mutex::default(), alive: AtomicBool::new(true), stop: AtomicBool::new(false) });
        let (tx, rx) = mpsc::channel();
        let (b, s2) = (buf.to_path_buf(), sh.clone());
        let th = std::thread::Builder::new().name("audio".into()).spawn(move || {
            if let Err(e) = capture(b, s2.clone(), &tx) {
                let _ = tx.send(Err(e.to_string()));
            }
            s2.alive.store(false, Ordering::SeqCst);
        }).map_err(|e| e.to_string())?;
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok((name, device_id, start_t))) => Ok(Arc::new(AudioRecorder {
                buf: buf.into(), name, device_id, start_t, sh, thread: Mutex::new(Some(th)),
            })),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                sh.stop.store(true, Ordering::SeqCst);
                Err("audio device did not start".into())
            }
        }
    }

    pub fn alive(&self) -> bool { self.sh.alive.load(Ordering::SeqCst) }

    /// PCM for [start, end) epoch seconds; silence where nothing was recorded.
    pub fn read(&self, start: f64, end: f64) -> Vec<u8> {
        let n_out = ((end - start) * RATE as f64).round().max(0.0) as i64;
        let mut out = vec![0u8; n_out as usize * BPS];
        let i0 = ((start - self.start_t) * RATE as f64).round() as i64;
        let chunks = self.sh.chunks.lock().unwrap().clone();
        for (k, path) in chunks {
            let (lo, hi) = (i0.max((k * N) as i64), (i0 + n_out).min(((k + 1) * N) as i64));
            if lo >= hi {
                continue;
            }
            let Ok(mut f) = File::open(&path) else { continue };
            if f.seek(SeekFrom::Start((lo as u64 - k * N) * BPS as u64)).is_err() {
                continue;
            }
            let dst = &mut out[(lo - i0) as usize * BPS..(hi - i0) as usize * BPS];
            let mut got = 0;
            while got < dst.len() {
                match f.read(&mut dst[got..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got += n,
                }
            }
        }
        out
    }

    pub fn write_wav(&self, start: f64, end: f64, path: &Path) -> std::io::Result<()> {
        let pcm = self.read(start, end);
        let mut h = Vec::with_capacity(44 + pcm.len());
        h.extend(b"RIFF");
        h.extend(((36 + pcm.len()) as u32).to_le_bytes());
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(1u16.to_le_bytes());
        h.extend(CH.to_le_bytes());
        h.extend(RATE.to_le_bytes());
        h.extend((RATE * BPS as u32).to_le_bytes());
        h.extend((BPS as u16).to_le_bytes());
        h.extend(16u16.to_le_bytes());
        h.extend(b"data");
        h.extend((pcm.len() as u32).to_le_bytes());
        h.extend(pcm);
        fs::write(path, h)
    }

    pub fn prune(&self, keep_from: f64) {
        let cut = (((keep_from - self.start_t) * RATE as f64) as i64).div_euclid(N as i64); // chunks fully before keep_from
        let mut ch = self.sh.chunks.lock().unwrap();
        let old: Vec<u64> = ch.keys().cloned().filter(|&k| (k as i64) < cut - 1).collect();
        for k in old {
            if let Some(p) = ch.remove(&k) {
                let _ = fs::remove_file(p);
            }
        }
    }

    pub fn stop(&self) {
        self.sh.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join(); // closes its file, so the buffer folder can be deleted
        }
        let _ = &self.buf;
    }
}

type Ready = mpsc::Sender<Result<(String, String, f64), String>>;

fn capture(buf: PathBuf, sh: Arc<Shared>, ready: &Ready) -> windows::core::Result<()> {
    com_init();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = dev.GetId()?;
        let device_id = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as _));
        let name = dev.OpenPropertyStore(STGM_READ)
            .and_then(|p| p.GetValue(&PKEY_Device_FriendlyName))
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "speakers".into());
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = windows::Win32::Media::Audio::WAVEFORMATEX {
            wFormatTag: 1, nChannels: CH, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * BPS as u32,
            nBlockAlign: BPS as u16, wBitsPerSample: 16, cbSize: 0,
        };
        client.Initialize(AUDCLNT_SHAREMODE_SHARED,
                          AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                          2_000_000, 0, &fmt, None)?;
        let cap: IAudioCaptureClient = client.GetService()?;
        let lat = client.GetStreamLatency().unwrap_or(0) as f64 / 1e7 + LOOPBACK_EXTRA;
        client.Start()?;
        let now = perf();
        let t0 = now - lat; // sample 0 = what is heard now - delay... i.e. at perf time now - lat
        let start_t = winsys::now() - (now - t0);
        let mut w = Writer { buf, sh: sh.clone(), file: None, k: 0, captured: 0, t0, lat, last_pkt: 0.0, last_seen: now, window: vec![] };
        let _ = ready.send(Ok((name, device_id, start_t)));
        while !sh.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
            loop {
                if cap.GetNextPacketSize()? == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let bytes = frames as usize * BPS;
                let pkt = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0u8; bytes]
                } else {
                    std::slice::from_raw_parts(data, bytes).to_vec()
                };
                cap.ReleaseBuffer(frames)?;
                w.last_seen = perf();
                w.packet(qpc as f64 / 1e7, &pkt);
            }
            w.idle(perf());
        }
        let _ = client.Stop();
    }
    Ok(())
}
