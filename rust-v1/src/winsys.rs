//! Windows bits: game process check, launching, start with Windows, keep awake, shutdown, single
//! instance, child-process job, shared-read files, the bundled ffmpeg.
use std::{
    fs, io, os::windows::{fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::OnceLock, time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Power::*, Registry::*, Threading::*},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GAME_EXES: [&str; 2] = ["valorant-win64-shipping.exe", "valorant.exe"];
const VALORANT_LNK: &str = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Riot Games\VALORANT.lnk";
const RIOT_CLIENT: &str = r"C:\Riot Games\Riot Client\RiotClientServices.exe";
const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APP: PCWSTR = w!("ValorantClipper");

/// Wall clock, epoch seconds (GetSystemTimePreciseAsFileTime: the clock ffmpeg's RTCTIME uses too).
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

pub fn process_names() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push(String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase());
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn game_running() -> bool {
    process_names().iter().any(|n| GAME_EXES.contains(&n.as_str()))
}

pub fn shell_open(target: &str) -> bool {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

pub fn launch_game() -> Result<(), String> {
    if Path::new(VALORANT_LNK).exists() && shell_open(VALORANT_LNK) {
        return Ok(());
    }
    if Path::new(RIOT_CLIENT).exists() {
        return Command::new(RIOT_CLIENT).args(["--launch-product=valorant", "--launch-patchline=live"])
            .spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    Err("VALORANT shortcut not found".into())
}

pub fn set_start_with_windows(on: bool) -> Result<(), String> {
    unsafe {
        let r = if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, APP, REG_SZ.0, Some(cmd.as_ptr() as _), (cmd.len() * 2) as u32)
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, APP) {
                ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                r => r,
            }
        };
        if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("registry error {}", r.0)) }
    }
}

/// Call from the long-lived UI thread. Display kept on too: on Modern Standby PCs a screen timeout
/// means standby even with ES_SYSTEM_REQUIRED (seen on this laptop).
pub fn keep_awake(on: bool) {
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
    }
}

pub fn shutdown_pc() {
    let _ = Command::new("shutdown").args(["/s", "/t", "0"]).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// False if another copy is already running (same mutex name as the old Python build).
pub fn single_instance() -> bool {
    unsafe {
        match CreateMutexW(None, false, w!("Local\\ValorantClipper")) {
            Ok(h) => {
                let first = GetLastError() != ERROR_ALREADY_EXISTS;
                let _ = h;     // never closed: held for the life of the process
                first
            }
            Err(_) => true,
        }
    }
}

pub fn free_gb(path: &Path) -> f64 {
    let _ = fs::create_dir_all(path);
    let mut free = 0u64;
    unsafe {
        let _ = GetDiskFreeSpaceExW(&HSTRING::from(path.as_os_str()), Some(&mut free), None, None);
    }
    free as f64 / 1e9
}

static JOB: OnceLock<isize> = OnceLock::new();

/// Make a child die with this app, even if the app is killed: an orphaned recorder once kept
/// writing into the buffer and corrupted the next session.
pub fn tie_to_app(child: &Child) {
    let job = *JOB.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else { return 0 };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _,
                                        std::mem::size_of_val(&info) as u32);
        job.0 as isize
    });
    if job != 0 {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(job as _), HANDLE(child.as_raw_handle() as _));
        }
    }
}

/// A hidden child process, tied to the app.
pub fn spawn(cmd: &mut Command) -> io::Result<Child> {
    let c = cmd.creation_flags(CREATE_NO_WINDOW).spawn()?;
    tie_to_app(&c);
    Ok(c)
}

/// Run to completion; None on timeout (the process is killed) or if it can't start.
pub fn run(args: &[String], timeout: Duration) -> Option<(bool, String)> {
    let mut c = spawn(Command::new(&args[0]).args(&args[1..]).stdin(Stdio::null()).stdout(Stdio::null())
        .stderr(Stdio::piped())).ok()?;
    let mut err = c.stderr.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = io::Read::read_to_string(&mut err, &mut s);
        s
    });
    let end = Instant::now() + timeout;
    loop {
        if let Ok(Some(st)) = c.try_wait() {
            return Some((st.success(), reader.join().unwrap_or_default()));
        }
        if Instant::now() > end {
            let _ = c.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Read a file another process may replace at any moment. ffmpeg updates its segment list by
/// renaming a temp file over it; on Windows that rename fails (and ffmpeg quits) if we hold the
/// file open without FILE_SHARE_DELETE.
pub fn read_shared(path: &Path) -> Option<Vec<u8>> {
    let mut f = fs::OpenOptions::new().read(true).share_mode(7).open(path).ok()?;
    let mut v = Vec::new();
    io::Read::read_to_end(&mut f, &mut v).ok()?;
    Some(v)
}

pub fn screen_size() -> (u32, u32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN) as u32, GetSystemMetrics(SM_CYSCREEN) as u32) }
}

pub fn rmtree(path: &Path) {
    for _ in 0..10 {   // files may be released a moment after their writers stop
        let _ = fs::remove_dir_all(path);
        if !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

static FFMPEG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ffmpeg.tar.xz"));

/// The exe carries ffmpeg as .tar.xz; unpack it once into %LOCALAPPDATA% with Windows' tar.exe.
pub fn ensure_ffmpeg(cache: &Path) -> Result<PathBuf, String> {
    let dir = cache.join("bin");
    let target = dir.join(format!("ffmpeg-{}.exe", FFMPEG.len()));
    if target.exists() {
        return Ok(target);
    }
    let _ = fs::remove_dir_all(&dir);
    let tmp = dir.join("unpack");
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let mut tar = Command::new(r"C:\Windows\System32\tar.exe").arg("-xf").arg("-").arg("-C").arg(&tmp)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW)
        .spawn().map_err(|e| format!("tar.exe: {e}"))?;
    let fed = io::Write::write_all(&mut tar.stdin.take().unwrap(), FFMPEG);
    let ok = tar.wait().map(|s| s.success()).unwrap_or(false);
    if fed.is_err() || !ok {
        return Err("could not unpack ffmpeg".into());
    }
    fs::rename(tmp.join("ffmpeg.exe"), &target).map_err(|e| e.to_string())?; // complete, or not there at all
    let _ = fs::remove_dir_all(&tmp);
    Ok(target)
}

#[derive(Clone, Copy, Debug)]
pub struct LocalTime { pub year: u16, pub month: u16, pub day: u16, pub hour: u16, pub minute: u16, pub second: u16 }

impl LocalTime {
    pub fn month_name(&self) -> &'static str {
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(self.month.clamp(1, 12) - 1) as usize]
    }
}

pub fn local_time() -> LocalTime {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    LocalTime { year: t.wYear, month: t.wMonth, day: t.wDay, hour: t.wHour, minute: t.wMinute, second: t.wSecond }
}
