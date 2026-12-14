//! Windows helpers: clock, GPU choice, processes, launching VALORANT, start with Windows, keep awake,
//! shutdown, single instance, disk space and child processes that die with the app.
use std::{
    os::windows::{io::AsRawHandle, process::CommandExt}, path::Path, process::{Child, Command}, sync::OnceLock,
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1},
        Storage::FileSystem::GetDiskFreeSpaceExW,
        System::{
            Diagnostics::ToolHelp::*, JobObjects::*, Performance::*, Power::*, Registry::*,
            SystemInformation::GetLocalTime, Threading::*,
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GAME_EXE: &str = "valorant-win64-shipping.exe";
const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APP: PCWSTR = w!("ValorantClipper");

/// QueryPerformanceCounter in nanoseconds: the same clock as OBS frame timestamps.
pub fn now_ns() -> u64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| { let mut f = 0; unsafe { let _ = QueryPerformanceFrequency(&mut f); } f.max(1) });
    let mut c = 0;
    unsafe { let _ = QueryPerformanceCounter(&mut c); }
    (c as i128 * 1_000_000_000 / freq as i128) as u64
}

/// Index of the DXGI adapter with the most dedicated video memory (the discrete GPU).
pub fn best_gpu_index() -> u32 {
    let Ok(f) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return 0 };
    let mut best = (0, 0usize);
    for i in 0.. {
        let Ok(a) = (unsafe { f.EnumAdapters1(i) }) else { break };
        if let Ok(d) = unsafe { a.GetDesc1() } {
            if d.DedicatedVideoMemory > best.1 { best = (i, d.DedicatedVideoMemory); }
        }
    }
    best.0
}

pub fn game_running() -> bool {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        let mut found = false;
        while ok && !found {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            found = String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(GAME_EXE);
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

pub fn open(target: &str) -> bool {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

pub fn launch_game() -> Result<(), String> {
    // A Riot Client that is already open ignores --launch-product and only shows itself;
    // its local API starts the game instead.
    if riot_api_launch() { return Ok(()); }
    let lnk = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Riot Games\VALORANT.lnk";
    let riot = r"C:\Riot Games\Riot Client\RiotClientServices.exe";
    let started = (Path::new(lnk).exists() && open(lnk))
        || (Path::new(riot).exists() && Command::new(riot).args(["--launch-product=valorant", "--launch-patchline=live"]).spawn().is_ok());
    if !started { return Err("VALORANT is not installed in the usual place".into()); }
    // A freshly started client often stops at its own window too: once its API is up, ask again.
    std::thread::spawn(|| {
        // Until the game runs (up to ~2 min): an early "OK" from a client still signing in can be
        // a no-op, so after one, give the game 10 s to appear before asking again.
        let mut wait = 2;
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_secs(wait));
            if game_running() { return; }
            wait = if riot_api_launch() { 10 } else { 2 };
        }
    });
    Ok(())
}

/// Closes the Riot Client's window (its Electron UI, "Riot Client.exe") once the game has had
/// time to start. The game only needs RiotClientServices, which keeps running.
pub fn close_riot_client_window() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(20));
        if !game_running() { return; }
        let _ = Command::new("taskkill").args(["/IM", "Riot Client.exe", "/F"]).creation_flags(CREATE_NO_WINDOW).status();
        log::info!("closed the Riot Client window");
    });
}

/// Asks a running Riot Client to start VALORANT, via the local API its lockfile describes
/// ("name:pid:port:password:protocol"). False when the client isn't running or refuses.
fn riot_api_launch() -> bool {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return false };
    let Ok(lock) = std::fs::read_to_string(Path::new(&local).join(r"Riot Games\Riot Client\Config\lockfile")) else { return false };
    let [_, _, port, pass, _] = lock.trim().split(':').collect::<Vec<_>>()[..] else { return false };
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("riot:{pass}"));
    // The client serves a self-signed certificate on 127.0.0.1 only.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().disable_verification(true).build())
        .timeout_global(Some(std::time::Duration::from_secs(5))).build().into();
    let r = agent.post(format!("https://127.0.0.1:{port}/product-launcher/v1/products/valorant/patchlines/live"))
        .header("Authorization", format!("Basic {auth}")).send_empty();
    match r {
        Ok(_) => { log::info!("asked the Riot Client to start VALORANT"); true }
        Err(e) => { log::warn!("Riot Client API launch failed: {e}"); false }
    }
}

pub fn set_start_with_windows(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd: Vec<u16> = format!("\"{}\" --background", exe.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, APP, REG_SZ.0, Some(cmd.as_ptr() as _), (cmd.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, APP);
        }
    }
}

/// Call from the long-lived main thread. The display is kept on too: on Modern Standby laptops a
/// screen timeout means standby even with ES_SYSTEM_REQUIRED.
pub fn keep_awake(on: bool) {
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
    }
}

pub fn shutdown_pc() {
    let _ = Command::new("shutdown").args(["/s", "/t", "0"]).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// False when another copy is already running.
pub fn single_instance() -> bool {
    unsafe {
        match CreateMutexW(None, false, w!("Local\\ValorantClipper")) {
            Ok(_held_for_life) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

pub fn free_gb(path: &Path) -> f64 {
    let _ = std::fs::create_dir_all(path);
    let mut free = 0u64;
    unsafe { let _ = GetDiskFreeSpaceExW(&HSTRING::from(path.as_os_str()), Some(&mut free), None, None); }
    free as f64 / 1e9
}

/// A hidden child process that dies with the app, even if the app is killed.
pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    static JOB: OnceLock<isize> = OnceLock::new();
    let child = cmd.creation_flags(CREATE_NO_WINDOW).spawn()?;
    let job = *JOB.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else { return 0 };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size_of_val(&info) as u32);
        job.0 as isize
    });
    if job != 0 {
        unsafe { let _ = AssignProcessToJobObject(HANDLE(job as _), HANDLE(child.as_raw_handle() as _)); }
    }
    Ok(child)
}

#[derive(Clone, Copy, Debug)]
pub struct LocalTime { pub year: u16, pub month: u16, pub day: u16, pub hour: u16, pub minute: u16, pub second: u16 }

impl LocalTime {
    pub fn month_name(&self) -> &'static str {
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(self.month.clamp(1, 12) - 1) as usize]
    }
    /// "2026-12-14T21:40:05" (local time, no zone: only shown to the user)
    pub fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute, self.second)
    }
}

pub fn local_time() -> LocalTime {
    let t = unsafe { GetLocalTime() };
    LocalTime { year: t.wYear, month: t.wMonth, day: t.wDay, hour: t.wHour, minute: t.wMinute, second: t.wSecond }
}
