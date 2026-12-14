//! Tray icon, hotkeys, Windows notifications and the overlay's model. All windows live on the
//! main thread; other threads change the shared model and post a message to repaint.
use crate::{engine::Cmd, overlay, sys};
use crossbeam_channel::Sender;
use std::{
    path::PathBuf, sync::{atomic::{AtomicBool, AtomicIsize, Ordering}, Arc, Mutex}, time::{Duration, Instant},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_REDRAW: u32 = WM_APP + 2;
pub const WM_NOTIFY_ME: u32 = WM_APP + 3;
const ID_OPEN: usize = 1;
const ID_FOLDER: usize = 2;
const ID_QUICK: usize = 3;
const ID_CANCEL_SHUTDOWN: usize = 4;
const ID_QUIT: usize = 5;

#[derive(Clone, Copy, PartialEq)]
pub enum Accent { Kill, Quick }

#[derive(Clone)]
pub struct Toast { pub title: String, pub sub: String, pub accent: Accent, pub round: u32, pub until: Instant }
impl Toast {
    pub fn quick(title: String, sub: String) -> Toast {
        Toast { title, sub, accent: Accent::Quick, round: 0, until: Instant::now() + Duration::from_millis(2500) }
    }
}

#[derive(Clone)]
pub struct Card { pub title: String, pub sub: String, pub progress: Option<f64>, pub until: Instant }

/// What the overlay shows. Times are deadlines; expired items are dropped when drawn.
#[derive(Default)]
pub struct Model {
    pub mode: String,
    pub pos: String,
    pub recording: bool,
    pub clipped: u32,
    pub toasts: Vec<Toast>,
    pub card: Option<Card>,
    pub notice: Option<(String, Instant)>,
}

struct Note { title: String, body: String, target: Option<PathBuf> }

#[derive(Clone)]
pub struct Ui {
    pub model: Arc<Mutex<Model>>,
    hwnd: Arc<AtomicIsize>,
    awake: Arc<AtomicBool>,
    notes: Arc<Mutex<Vec<Note>>>,
}

impl Ui {
    pub fn new(mode: &str, pos: &str) -> Ui {
        let m = Model { mode: mode.into(), pos: pos.into(), ..Default::default() };
        Ui { model: Arc::new(Mutex::new(m)), hwnd: Arc::default(), awake: Arc::default(), notes: Arc::default() }
    }

    fn post(&self, msg: u32) {
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 { unsafe { let _ = PostMessageW(Some(HWND(h as _)), msg, WPARAM(0), LPARAM(0)); } }
    }

    fn change(&self, f: impl FnOnce(&mut Model)) {
        f(&mut self.model.lock().unwrap());
        self.post(WM_REDRAW);
    }

    pub fn set_overlay(&self, mode: &str, pos: &str) { self.change(|m| { m.mode = mode.into(); m.pos = pos.into(); }); }

    pub fn recording(&self, on: bool, clipped: u32) { self.change(|m| { m.recording = on; m.clipped = clipped; }); }

    /// A kill: the toast for this round becomes "2K · Round 9" and so on, instead of stacking up.
    pub fn kill(&self, round: u32, in_round: usize, total: u32) {
        let title = format!("{} · Round {round}", crate::clips::tag_for(in_round));
        let until = Instant::now() + Duration::from_millis(2500);
        self.change(|m| {
            m.clipped = total;
            if let Some(t) = m.toasts.iter_mut().find(|t| t.accent == Accent::Kill && t.round == round && t.until > Instant::now()) {
                t.title = title;
                t.until = until;
                t.sub = "Clip saved".into();
            } else {
                m.toasts.push(Toast { title, sub: "Clip saved".into(), accent: Accent::Kill, round, until });
            }
            let n = m.toasts.len();
            if n > 2 { m.toasts.drain(..n - 2); }
        });
    }

    pub fn toast(&self, t: Toast) {
        self.change(|m| { m.toasts.push(t); let n = m.toasts.len(); if n > 2 { m.toasts.drain(..n - 2); } });
    }

    pub fn card(&self, title: String, sub: String, progress: Option<f64>) {
        self.change(|m| m.card = Some(Card { title, sub, progress, until: Instant::now() + Duration::from_secs(8) }));
    }

    pub fn card_progress(&self, p: f64) {
        self.change(|m| if let Some(c) = &mut m.card {
            c.progress = (p < 1.0).then_some(p);
            c.until = Instant::now() + Duration::from_secs(8);
        });
    }

    pub fn notice(&self, text: &str) {
        log::warn!("{text}");
        self.change(|m| m.notice = Some((text.into(), Instant::now() + Duration::from_secs(6))));
    }

    /// A Windows notification (balloon from the tray icon); clicking it opens `target`.
    pub fn notify(&self, title: &str, body: &str, target: Option<PathBuf>) {
        if !crate::settings::load().notifications { return; }
        self.notes.lock().unwrap().push(Note { title: title.into(), body: body.into(), target });
        self.post(WM_NOTIFY_ME);
    }

    /// Only call from one long-lived thread (the engine's): the state is per thread.
    pub fn keep_awake(&self, on: bool) {
        if self.awake.swap(on, Ordering::Relaxed) != on { sys::keep_awake(on); }
    }
}

struct App { ui: Ui, cmds: Sender<Cmd>, tray: NOTIFYICONDATAW, last_target: Option<PathBuf>, overlay: overlay::Overlay }

static mut APP: Option<App> = None;

#[allow(static_mut_refs)]
fn app() -> &'static mut App { unsafe { APP.as_mut().unwrap() } }

pub fn open_app_window() {
    let exe = std::env::current_exe().unwrap_or_default();
    let ui = exe.with_file_name("ui").join("ValorantClipper.UI.exe");
    if !sys::open(&ui.to_string_lossy()) { sys::open(&exe.with_file_name("ui").to_string_lossy()); }
}

/// Runs the message loop on the calling (main) thread until Quit.
pub fn run(ui: Ui, cmds: Sender<Cmd>) {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("ValorantClipperCore");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() });
        let hwnd = CreateWindowExW(Default::default(), class, w!("Valorant Clipper"), Default::default(), 0, 0, 0, 0,
                                   Some(HWND_MESSAGE), None, Some(inst.into()), None).unwrap_or_default();
        ui.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);

        let exe = std::env::current_exe().unwrap_or_default();
        let icon = LoadImageW(None, &HSTRING::from(exe.with_file_name("icon.ico").as_os_str()), IMAGE_ICON, 0, 0, LR_LOADFROMFILE | LR_DEFAULTSIZE)
            .map(|h| HICON(h.0)).unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let mut tray = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY, hIcon: icon, ..Default::default()
        };
        copy(&mut tray.szTip, "Valorant Clipper");
        let _ = Shell_NotifyIconW(NIM_ADD, &tray);
        tray.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &tray);

        let _ = RegisterHotKey(Some(hwnd), 1, MOD_NOREPEAT, VK_INSERT.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), 2, MOD_CONTROL | MOD_NOREPEAT, VK_INSERT.0 as u32);
        SetTimer(Some(hwnd), 1, 100, None);

        let overlay = overlay::Overlay::new(inst.into());
        APP = Some(App { ui, cmds, tray, last_target: None, overlay });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &app().tray);
    }
}

fn copy(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(n).chain([0])) { *d = c; }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    #[allow(static_mut_refs)]
    if unsafe { APP.is_none() } { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; }
    let a = app();
    match msg {
        WM_HOTKEY => { let _ = a.cmds.send(if wp.0 == 1 { Cmd::QuickClip } else { Cmd::Bookmark }); }
        WM_TIMER | WM_REDRAW => a.overlay.tick(&a.ui.model),
        WM_NOTIFY_ME => {
            let notes: Vec<Note> = std::mem::take(&mut a.ui.notes.lock().unwrap());
            for n in notes {
                let mut t = a.tray;
                t.uFlags = NIF_INFO;
                copy(&mut t.szInfoTitle, &n.title);
                copy(&mut t.szInfo, &n.body);
                t.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON;
                t.hBalloonIcon = a.tray.hIcon;
                a.last_target = n.target;
                unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &t); }
            }
        }
        WM_TRAY => match (lp.0 as u32) & 0xffff {
            WM_LBUTTONUP => open_app_window(),
            NIN_BALLOONUSERCLICK => if let Some(t) = &a.last_target { sys::open(&t.to_string_lossy()); },
            WM_CONTEXTMENU | WM_RBUTTONUP => unsafe {
                let m = CreatePopupMenu().unwrap_or_default();
                let _ = AppendMenuW(m, MF_STRING, ID_OPEN, w!("Open Valorant Clipper"));
                let _ = AppendMenuW(m, MF_STRING, ID_FOLDER, w!("Open clips folder"));
                let _ = AppendMenuW(m, MF_STRING, ID_QUICK, w!("Quick clip\tInsert"));
                let _ = AppendMenuW(m, MF_STRING, ID_CANCEL_SHUTDOWN, w!("Cancel shutdown"));
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(m, MF_STRING, ID_QUIT, w!("Quit"));
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(hwnd);
                let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None).0 as usize;
                let _ = DestroyMenu(m);
                match id {
                    ID_OPEN => open_app_window(),
                    ID_FOLDER => { sys::open(&crate::settings::load().clips_dir); }
                    ID_QUICK => { let _ = a.cmds.send(Cmd::QuickClip); }
                    ID_CANCEL_SHUTDOWN => { let _ = a.cmds.send(Cmd::CancelShutdown); }
                    ID_QUIT => { let _ = a.cmds.send(Cmd::Quit); }
                    _ => {}
                }
            },
            _ => {}
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

/// Ends the message loop (from any thread).
pub fn quit(ui: &Ui) { ui.post(WM_QUIT); }
