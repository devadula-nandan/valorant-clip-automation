//! Native Win32 window: standard controls with visual styles (manifest), per-monitor DPI, the
//! system message font, keyboard navigation, a tray icon with Windows notifications, the shell's
//! folder picker and task dialogs. Lives in the tray: starts hidden, X / minimize hide it, Quit is in
//! the tray menu and the window. Settings save as you change them.
use crate::{
    engine::{self, Ev, State},
    settings::{self, Settings, CORNERS, PRIVACY, QUALITY, SLOW_SPEEDS},
    winsys, youtube,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    sync::{atomic::{AtomicIsize, AtomicU32, Ordering}, Mutex},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{Com::*, LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW}, Registry::*},
        UI::{Accessibility::*, Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

const WM_APP_EVENTS: u32 = WM_APP + 1;
pub const WM_APP_SHOW: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_APP_YT: u32 = WM_APP + 4;
/// --preview: show the window at once, no tray icon or hotkey (UI checks next to a running app)
pub static PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub const CLASS: PCWSTR = w!("ValorantClipperWindow");

static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);
static QUEUE: Mutex<Vec<Ev>> = Mutex::new(Vec::new());
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Send an event to the UI thread (from any thread).
pub fn post(e: Ev) {
    QUEUE.lock().unwrap().push(e);
    let h = HWND_MAIN.load(Ordering::SeqCst);
    if h != 0 {
        unsafe { let _ = PostMessageW(HWND(h as _), WM_APP_EVENTS, WPARAM(0), LPARAM(0)); }
    }
}

// ---------------------------------------------------------------- controls
const ID_DOT: i32 = 101;
const ID_STATUS: i32 = 102;
const ID_STATS: i32 = 103;
const ID_TITLE: i32 = 104;
const ID_PROGRESS: i32 = 105;
const ID_BEFORE: i32 = 110;
const ID_AFTER: i32 = 111;
const ID_GAP: i32 = 112;
const ID_SLOWMO: i32 = 113;
const ID_SPEED: i32 = 114;
const ID_SLOWLEN: i32 = 115;
const ID_QUALITY: i32 = 116;
const ID_DIR: i32 = 117;
const ID_BROWSE: i32 = 118;
const ID_OPEN: i32 = 119;
const ID_UPLOAD: i32 = 120;
const ID_YT: i32 = 121;
const ID_PRIVACY: i32 = 122;
const ID_PLAYLIST: i32 = 123;
const ID_DELETE: i32 = 124;
const ID_AWAKE: i32 = 125;
const ID_SHUTDOWN: i32 = 126;
const ID_STARTUP: i32 = 127;
const ID_LAUNCH: i32 = 128;
const ID_NOTIFY: i32 = 129;
const ID_LOG: i32 = 130;
const ID_BULK: i32 = 131;
const ID_QUICK: i32 = 132;
const ID_QUICKSECS: i32 = 133;
const HOTKEY_QUICK: i32 = 1;
const ID_OVERLAY: i32 = 134;
const ID_TAB_SET: i32 = 136; // tab bar: Settings | Activity
const ID_TAB_ACT: i32 = 137;
const ID_OVERLAYPOS: i32 = 135;
const TIMER_OVERLAY: usize = 1;
const OVERLAY_CLASS: PCWSTR = w!("ValorantClipperOverlay");
const ID_GROUP: i32 = 150; // + index
const ID_LABEL: i32 = 300; // + index
const MENU_OPEN: usize = 200;
const MENU_FOLDER: usize = 201;
const MENU_QUIT: usize = 202;

// control messages / notifications / styles
const CB_ADDSTRING: u32 = 0x143;
const CB_GETCURSEL: u32 = 0x147;
const CB_SETCURSEL: u32 = 0x14E;
const EM_SETSEL: u32 = 0xB1;
const EM_REPLACESEL: u32 = 0xC2;
const EM_GETLINECOUNT: u32 = 0xBA;
const EM_LINEINDEX: u32 = 0xBB;
const EM_SCROLLCARET: u32 = 0xB7;
const PBM_SETRANGE32: u32 = WM_USER + 6;
const PBM_SETPOS: u32 = WM_USER + 2;
const EN_CHANGE: u32 = 0x300;
const EN_KILLFOCUS: u32 = 0x200;
const BN_CLICKED: u32 = 0;
const CBN_SELCHANGE: u32 = 1;

#[derive(Clone, Copy)]
enum K { Label, Muted, Check, Button, Edit, Num, Combo(&'static [&'static str]), Spacer }

#[derive(Clone, Copy)]
struct It { id: i32, k: K, text: &'static str, w: i32 } // w: DIPs; 0 = fit text; -1 = stretch

const fn it(id: i32, k: K, text: &'static str, w: i32) -> It { It { id, k, text, w } }
const fn lab(text: &'static str) -> It { it(0, K::Label, text, 0) }
const fn chk(id: i32, text: &'static str) -> It { it(id, K::Check, text, 0) }

const QUALITY_NAMES: [&str; 3] = [QUALITY[0].0, QUALITY[1].0, QUALITY[2].0];

fn groups() -> Vec<(&'static str, Vec<Vec<It>>)> {
    vec![
        ("Clips", vec![
            vec![lab("Seconds before kill"), it(ID_BEFORE, K::Num, "", 48), lab("after"), it(ID_AFTER, K::Num, "", 48),
                 lab("join within"), it(ID_GAP, K::Num, "", 48)],
            vec![chk(ID_SLOWMO, "Slow motion before each kill"), lab("at"), it(ID_SPEED, K::Combo(&SLOW_SPEEDS), "", 66),
                 lab("for"), it(ID_SLOWLEN, K::Edit, "", 44), lab("s")],
            vec![chk(ID_QUICK, "Quick clip: Insert saves the last"), it(ID_QUICKSECS, K::Num, "", 48), lab("seconds")],
        ]),
        ("Recording", vec![
            vec![lab("Quality"), it(ID_QUALITY, K::Combo(&QUALITY_NAMES), "", 120), it(0, K::Muted, "1080p \u{b7} 60 fps \u{b7} game audio", 0)],
            vec![lab("Clips folder"), it(ID_DIR, K::Edit, "", -1), it(ID_BROWSE, K::Button, "Browse\u{2026}", 0), it(ID_OPEN, K::Button, "Open", 0)],
            vec![chk(ID_OVERLAY, "Overlay with live status"), it(ID_OVERLAYPOS, K::Combo(&CORNERS), "", 130)],
        ]),
        ("After the game", vec![
            vec![chk(ID_UPLOAD, "Upload highlights to YouTube"), it(0, K::Spacer, "", -1), it(ID_YT, K::Button, "Disconnect YouTube", 0)],
            vec![lab("Privacy"), it(ID_PRIVACY, K::Combo(&PRIVACY), "", 100), lab("Playlist"), it(ID_PLAYLIST, K::Edit, "", 170)],
            vec![chk(ID_BULK, "Bulk upload: one video per session, not per match")],
            vec![chk(ID_DELETE, "Delete local clips after a successful upload")],
            vec![chk(ID_AWAKE, "Keep the PC awake while recording and uploading")],
            vec![chk(ID_SHUTDOWN, "Shut down when everything is done (60 s to cancel)")],
        ]),
        ("Startup", vec![
            vec![chk(ID_STARTUP, "Start with Windows (runs in the background)")],
            vec![chk(ID_LAUNCH, "Launch VALORANT when Valorant Clipper starts")],
            vec![chk(ID_NOTIFY, "Show notifications when highlights are saved or uploaded")],
        ]),
    ]
}

#[derive(Clone, Copy, Default)]
struct Fonts { normal: HFONT, title: HFONT, bold: HFONT, mono: HFONT }

struct Ui {
    hwnd: HWND,
    ctl: HashMap<i32, HWND>,
    muted: Vec<HWND>,
    fonts: Cell<Fonts>,
    dpi: Cell<u32>,
    state: Cell<State>,
    kills: Cell<usize>,
    clips: Cell<usize>,
    status: RefCell<String>,
    open_target: RefCell<Option<String>>,
    icon_small: Cell<HICON>,
    icon_large: Cell<HICON>,
    toggles: RefCell<HashMap<i32, bool>>, // owner-drawn toggle switches: id -> on
    cards: RefCell<Vec<RECT>>,             // card backgrounds, painted by the window
    on_bg: Vec<HWND>,                      // controls on the window background (not on a card)
    theme: Cell<Theme>,
    overlay: HWND,
    events: RefCell<std::collections::VecDeque<(std::time::Instant, String)>>, // recent updates for the overlay
    progress: Cell<Option<f64>>,                                              // upload progress 0..1
    tick: Cell<u32>,                                                          // animation frame (busy bar)
    scroll: Cell<i32>,    // settings scroll position, pixels
    content_h: Cell<i32>, // height of everything in the window
    settings_page: Vec<HWND>, // controls of the Settings tab
    page: Cell<u8>,           // 0 Settings, 1 Activity
    shown_page: Cell<u8>,
}

/// Windows 11 colours (Settings app), light or dark as Windows is set.
#[derive(Clone, Copy, Default)]
struct Theme { dark: bool, bg: u32, card: u32, border: u32, field: u32, text: u32, sub: u32, accent: u32,
               bg_brush: HBRUSH, card_brush: HBRUSH, field_brush: HBRUSH }

const fn bgr(rgb: u32) -> u32 { (rgb & 0xff) << 16 | (rgb & 0xff00) | (rgb >> 16) }

fn system_dark() -> bool {
    if let Ok(t) = std::env::var("VC_THEME") { // testing: VC_THEME=dark|light
        return t == "dark";
    }
    let mut v = 1u32;
    let mut n = 4u32;
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                             w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n));
    }
    v == 0
}

/// The system accent colour as Windows 11 controls use it: from the accent palette (8 RGBA colours,
/// light to dark), "light 2" on dark and "dark 1" on light.
fn accent(dark: bool) -> u32 {
    let mut pal = [0u8; 32];
    let mut n = 32u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"), w!("AccentPalette"),
                     RRF_RT_REG_BINARY, None, Some(pal.as_mut_ptr() as _), Some(&mut n)).is_ok()
    };
    if !ok || n < 32 {
        return bgr(if dark { 0x60cdff } else { 0x005fb8 });
    }
    let i = if dark { 4 } else { 16 };
    pal[i] as u32 | (pal[i + 1] as u32) << 8 | (pal[i + 2] as u32) << 16
}

fn make_theme(old: Theme) -> Theme {
    let dark = system_dark();
    let (bg, card, border, field, text, sub) = if dark {
        (0x202020, 0x2b2b2b, 0x1d1d1d, 0x383838, 0xffffff, 0xc5c5c5)
    } else {
        (0xf3f3f3, 0xfbfbfb, 0xe5e5e5, 0xffffff, 0x1a1a1a, 0x5f5f5f)
    };
    unsafe {
        for b in [old.bg_brush, old.card_brush, old.field_brush] {
            if !b.is_invalid() {
                let _ = DeleteObject(b);
            }
        }
        Theme { dark, bg: bgr(bg), card: bgr(card), border: bgr(border), field: bgr(field), text: bgr(text), sub: bgr(sub),
                accent: accent(dark), bg_brush: CreateSolidBrush(COLORREF(bgr(bg))), card_brush: CreateSolidBrush(COLORREF(bgr(card))),
                field_brush: CreateSolidBrush(COLORREF(bgr(field))) }
    }
}

/// uxtheme's dark mode switches (undocumented, stable since Windows 10 1903; used by Explorer and
/// Notepad): popup menus, scroll bars and combo lists follow the app's theme.
fn allow_dark_mode(dark: bool) {
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(ux, windows::core::PCSTR(135 as _)) {
            let set_preferred_app_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_preferred_app_mode(if dark { 2 } else { 3 }); // ForceDark / ForceLight
        }
        if let Some(f) = GetProcAddress(ux, windows::core::PCSTR(136 as _)) {
            let flush_menu_themes: extern "system" fn() = std::mem::transmute(f);
            flush_menu_themes();
        }
    }
}

fn allow_dark_for_window() -> Option<extern "system" fn(HWND, bool) -> bool> {
    unsafe {
        let ux = LoadLibraryW(w!("uxtheme.dll")).ok()?;
        GetProcAddress(ux, windows::core::PCSTR(133 as _)).map(|f| std::mem::transmute(f)) // AllowDarkModeForWindow
    }
}

/// Apply the current Windows theme to the window and every control.
fn apply_theme() {
    with(|u| unsafe {
        let t = make_theme(u.theme.get());
        u.theme.set(t);
        allow_dark_mode(t.dark);
        let dark: i32 = t.dark as i32;
        let _ = DwmSetWindowAttribute(u.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let caption = t.bg; // title bar blends into the window, as in Windows 11 apps
        let _ = DwmSetWindowAttribute(u.hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as _, 4);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(u.hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        if let Some(f) = allow_dark_for_window() {
            f(u.hwnd, t.dark);
        }
        let _ = SetWindowTheme(u.hwnd, if t.dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, None);
        let mut class = [0u16; 32];
        for &h in u.ctl.values() {
            let n = GetClassNameW(h, &mut class) as usize;
            let cls = String::from_utf16_lossy(&class[..n]);
            let theme = match (cls.as_str(), t.dark) {
                ("Edit", true) if h == u.ctl[&ID_LOG] => w!("DarkMode_Explorer"), // dark scroll bar
                ("Edit" | "ComboBox", true) => w!("DarkMode_CFD"),
                (_, true) => w!("DarkMode_Explorer"),
                (_, false) => w!("Explorer"),
            };
            if let Some(f) = allow_dark_for_window() {
                f(h, t.dark); // scroll bars of the activity log follow the theme
            }
            let _ = SetWindowTheme(h, theme, None);
            send(h, WM_THEMECHANGED, 0, 0);
            if cls == "Edit" {
                let m = scale(6, u.dpi.get()) as isize;
                send(h, 0xD3, 3, m | m << 16); // EM_SETMARGINS left + right
            }
            let _ = InvalidateRect(h, None, true);
        }
        let _ = RedrawWindow(u.hwnd, None, None, RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
    });
}

thread_local!(static UI: OnceCell<Ui> = const { OnceCell::new() });

fn with<R>(f: impl FnOnce(&Ui) -> R) -> Option<R> { UI.with(|u| u.get().map(f)) }

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
fn copy_into(dst: &mut [u16], s: &str) {
    let v: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..v.len()].copy_from_slice(&v);
    dst[v.len()] = 0;
}

unsafe fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize { SendMessageW(h, msg, WPARAM(w), LPARAM(l)).0 }

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut b = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, &mut b);
        String::from_utf16_lossy(&b[..got as usize])
    }
}
fn set_text(h: HWND, s: &str) { unsafe { let _ = SetWindowTextW(h, &HSTRING::from(s)); } }
fn toggled(id: i32) -> bool { with(|u| u.toggles.borrow().get(&id).copied().unwrap_or(false)).unwrap_or(false) }
fn set_toggle(id: i32, on: bool) {
    with(|u| unsafe {
        u.toggles.borrow_mut().insert(id, on);
        let _ = InvalidateRect(u.ctl[&id], None, false);
    });
}
fn fmt_num(x: f64) -> String { if x.fract() == 0.0 { format!("{x:.0}") } else { format!("{x}") } }

fn scale(v: i32, dpi: u32) -> i32 { (v as i64 * dpi as i64 / 96) as i32 }

fn make_fonts(dpi: u32) -> Fonts {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as _), 0, dpi);
        let mut base = ncm.lfMessageFont;
        // Windows 11 type ramp: Segoe UI Variable, body 14 px, title 28 px semibold (where installed)
        let variable = has_font("Segoe UI Variable Text");
        if variable {
            copy_into(&mut base.lfFaceName, "Segoe UI Variable Text");
        }
        base.lfHeight = -scale(14, dpi);
        base.lfQuality = CLEARTYPE_QUALITY;
        let mut title = base;
        title.lfHeight = -scale(28, dpi);
        title.lfWeight = 600;
        if variable {
            copy_into(&mut title.lfFaceName, "Segoe UI Variable Display");
        }
        let mut bold = base;
        bold.lfWeight = 600;
        let mut mono = base;
        mono.lfHeight = -scale(13, dpi);
        copy_into(&mut mono.lfFaceName, if has_font("Cascadia Mono") { "Cascadia Mono" } else { "Consolas" });
        Fonts { normal: CreateFontIndirectW(&base), title: CreateFontIndirectW(&title), bold: CreateFontIndirectW(&bold), mono: CreateFontIndirectW(&mono) }
    }
}

fn has_font(face: &str) -> bool {
    unsafe extern "system" fn found(_: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, l: LPARAM) -> i32 {
        *(l.0 as *mut bool) = true;
        0
    }
    let mut lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
    copy_into(&mut lf.lfFaceName, face);
    let mut yes = false;
    unsafe {
        let dc = GetDC(None);
        EnumFontFamiliesExW(dc, &lf, Some(found), LPARAM(&mut yes as *mut _ as isize), 0);
        ReleaseDC(None, dc);
    }
    yes
}

fn text_size(font: HFONT, s: &str) -> (i32, i32) {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font);
        let mut sz = SIZE::default();
        let v: Vec<u16> = s.encode_utf16().collect();
        let _ = GetTextExtentPoint32W(dc, &v, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        (sz.cx, sz.cy)
    }
}

// ---------------------------------------------------------------- window
pub fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_UPDOWN_CLASS | ICC_PROGRESS_CLASS | ICC_WIN95_CLASSES,
        });
        allow_dark_mode(system_dark()); // before any window exists, so scroll bars pick it up
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let icon_large = LoadIconMetric(hinst, PCWSTR(1 as _), LIM_LARGE).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default();
        let icon_small = LoadIconMetric(hinst, PCWSTR(1 as _), LIM_SMALL).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: icon_large,
            hIconSm: icon_small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
        let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, CLASS, w!("Valorant Clipper"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VSCROLL,
                                   CW_USEDEFAULT, CW_USEDEFAULT, 600, 760, None, None, hinst, None).expect("main window");
        let dpi = GetDpiForWindow(hwnd).max(96);
        let fonts = make_fonts(dpi);
        let (ctl, muted, on_bg, settings_page) = create_controls(hwnd, hinst, fonts);
        let toggles = groups().iter().flat_map(|g| g.1.iter().flatten()).filter(|i| matches!(i.k, K::Check)).map(|i| (i.id, false)).collect();
        let _ = UI.with(|u| u.set(Ui {
            hwnd, ctl, muted, fonts: Cell::new(fonts), dpi: Cell::new(dpi), state: Cell::new(State::Starting),
            kills: Cell::new(0), clips: Cell::new(0), status: RefCell::new("Starting\u{2026}".into()),
            open_target: RefCell::new(None), icon_small: Cell::new(icon_small), icon_large: Cell::new(icon_large),
            toggles: RefCell::new(toggles), cards: RefCell::default(), on_bg, theme: Cell::default(),
            overlay: create_overlay(hinst), events: RefCell::default(), progress: Cell::new(None), tick: Cell::new(0), scroll: Cell::new(0), content_h: Cell::new(0),
            settings_page, page: Cell::new(0), shown_page: Cell::new(u8::MAX),
        }));
        apply_theme();
        load_settings_into_controls();
        refresh_youtube();
        set_status(State::Starting, "Starting\u{2026}");
        // size for this monitor's DPI, within the work area
        let mut rc = RECT { left: 0, top: 0, right: scale(600, dpi), bottom: scale(820, dpi) };
        let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW | WS_VSCROLL, false, WS_EX_CONTROLPARENT, dpi);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (w, h) = (rc.right - rc.left, (rc.bottom - rc.top).min(work.bottom - work.top));
        let _ = SetWindowPos(hwnd, None, work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2, w, h,
                             SWP_NOZORDER | SWP_NOACTIVATE);
        layout();
        if PREVIEW.load(Ordering::SeqCst) {
            show(); // --preview: the window only, nothing else starts
        } else {
            tray_add();
            sync_hotkey();
        }
        HWND_MAIN.store(hwnd.0 as isize, Ordering::SeqCst);
        let _ = PostMessageW(hwnd, WM_APP_EVENTS, WPARAM(0), LPARAM(0)); // events queued before the window existed
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

unsafe fn create_controls(hwnd: HWND, hinst: HINSTANCE, f: Fonts) -> (HashMap<i32, HWND>, Vec<HWND>, Vec<HWND>, Vec<HWND>) {
    let mut ctl = HashMap::new();
    let order: RefCell<Vec<HWND>> = RefCell::default(); // creation order, to know the settings page's controls
    let mut muted = vec![];
    let mut make = |id: i32, class: PCWSTR, text: &str, style: u32, ex: u32, font: HFONT| -> HWND {
        let h = CreateWindowExW(WINDOW_EX_STYLE(ex), class, &HSTRING::from(text), WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                                0, 0, 10, 10, hwnd, HMENU(id as _), hinst, None).unwrap_or_default();
        send(h, WM_SETFONT, font.0 as usize, 0);
        ctl.insert(id, h);
        order.borrow_mut().push(h);
        h
    };
    let tab = WS_TABSTOP.0;
    let title = make(ID_TITLE, w!("STATIC"), "Valorant Clipper", 0x80, 0, f.title);
    make(ID_DOT, w!("STATIC"), "\u{25cf}", 0x80, 0, f.bold);
    make(ID_STATUS, w!("STATIC"), "", 0x80 | 0x4000, 0, f.bold);
    make(ID_STATS, w!("STATIC"), "Kills 0   Clips 0", 0x80 | 0x2, 0, f.normal);
    let p = make(ID_PROGRESS, w!("msctls_progress32"), "", 0, 0, f.normal);
    let mut on_bg = vec![title];
    on_bg.push(make(ID_TAB_SET, w!("BUTTON"), "Settings", tab | 0xB, 0, f.normal)); // owner-drawn tabs
    on_bg.push(make(ID_TAB_ACT, w!("BUTTON"), "Activity", tab | 0xB, 0, f.normal));
    send(p, PBM_SETRANGE32, 0, 1000);
    let _ = ShowWindow(p, SW_HIDE);
    let mut label = ID_LABEL;
    let first = order.borrow().len();
    for (gi, (title, rows)) in groups().into_iter().enumerate() {
        on_bg.push(make(ID_GROUP + gi as i32, w!("STATIC"), title, 0x80, 0, f.bold)); // section heading
        for row in rows {
            for i in row {
                match i.k {
                    K::Label | K::Muted => {
                        let h = make(label, w!("STATIC"), i.text, 0x80 | 0x200, 0, f.normal); // SS_NOPREFIX | SS_CENTERIMAGE
                        if matches!(i.k, K::Muted) {
                            muted.push(h);
                        }
                        label += 1;
                    }
                    K::Check => { make(i.id, w!("BUTTON"), i.text, tab | 0xB, 0, f.normal); } // BS_OWNERDRAW: toggle switch
                    K::Button => { make(i.id, w!("BUTTON"), i.text, tab, 0, f.normal); }
                    K::Edit => { make(i.id, w!("EDIT"), "", tab | 0x80, WS_EX_CLIENTEDGE.0, f.normal); }
                    // a number box without spin buttons (the Windows 11 default); settings clamp the range
                    K::Num => { make(i.id, w!("EDIT"), "", tab | 0x80 | 0x2000, WS_EX_CLIENTEDGE.0, f.normal); } // ES_NUMBER
                    K::Combo(items) => {
                        let c = make(i.id, w!("COMBOBOX"), "", tab | 0x3 | WS_VSCROLL.0, 0, f.normal); // CBS_DROPDOWNLIST
                        for s in items {
                            let v = wide(s);
                            send(c, CB_ADDSTRING, 0, v.as_ptr() as isize);
                        }
                    }
                    K::Spacer => {}
                }
            }
        }
    }
    let page = order.borrow()[first..].to_vec();
    make(ID_LOG, w!("EDIT"), "", tab | 0x4 | 0x800 | 0x40 | WS_VSCROLL.0, 0, f.mono); // multiline read-only, on its card
    (ctl, muted, on_bg, page)
}

/// Lay out with drawing frozen, then repaint once: moving ~40 controls one by one (each
/// repainting itself) is what made scrolling tear and flicker.
fn layout() {
    let Some(h) = with(|u| u.hwnd) else { return };
    unsafe {
        SendMessageW(h, WM_SETREDRAW, WPARAM(0), LPARAM(0));
        if with(|u| layout_once(u)).unwrap_or(false) {
            with(|u| layout_once(u));
        }
        SendMessageW(h, WM_SETREDRAW, WPARAM(1), LPARAM(0));
        let _ = RedrawWindow(h, None, None, RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
    }
}

/// Scroll the settings by `dy` pixels (clamped).
fn scroll_by(dy: i32) {
    let changed = with(|u| unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(u.hwnd, &mut rc);
        let max = (u.content_h.get() - rc.bottom).max(0);
        let new = (u.scroll.get() + dy).clamp(0, max);
        let changed = new != u.scroll.get();
        u.scroll.set(new);
        changed
    }).unwrap_or(false);
    if changed {
        layout();
    }
}

unsafe fn layout_once(u: &Ui) -> bool {
    {
        let dpi = u.dpi.get();
        let s = |v: i32| scale(v, dpi);
        let f = u.fonts.get();
        let mut rc = RECT::default();
        let _ = GetClientRect(u.hwnd, &mut rc);
        let (cw, ch) = (rc.right, rc.bottom);
        let c = |id: i32| u.ctl[&id];
        let mv = |h: HWND, x: i32, y: i32, w: i32, hh: i32| { let _ = MoveWindow(h, x, y, w.max(0), hh.max(0), false); };
        let m = s(20);
        let pad = s(16); // inside a card
        let mut cards = vec![];
        // one column that scrolls: content positions are offset by the scroll position
        let scroll = u.scroll.get();
        let mut y = s(12) - scroll;
        mv(c(ID_TITLE), m, y, cw - 2 * m, s(40));
        y += s(46);
        let page = u.page.get();
        let mut tx = m;
        for (id, t) in [(ID_TAB_SET, "Settings"), (ID_TAB_ACT, "Activity")] {
            let tw = text_size(f.bold, t).0 + s(24);
            mv(c(id), tx, y, tw, s(36));
            tx += tw + s(4);
        }
        y += s(48);
        if u.shown_page.get() != page { // switch tabs: show one page's controls
            u.shown_page.set(page);
            for &h in &u.settings_page {
                let _ = ShowWindow(h, if page == 0 { SW_SHOW } else { SW_HIDE });
            }
            let _ = ShowWindow(c(ID_LOG), if page == 1 { SW_SHOW } else { SW_HIDE });
            for id in [ID_TAB_SET, ID_TAB_ACT] {
                let _ = InvalidateRect(c(id), None, false);
            }
        }
        // status card
        let stats = get_text(c(ID_STATS));
        let sw = text_size(f.normal, &stats).0 + s(8);
        let dw = text_size(f.bold, "\u{25cf}").0 + s(8);
        cards.push(RECT { left: m, top: y, right: cw - m, bottom: y + s(52) });
        mv(c(ID_DOT), m + pad, y + s(16), dw, s(20));
        mv(c(ID_STATUS), m + pad + dw, y + s(16), cw - 2 * m - 2 * pad - dw - sw - s(8), s(20));
        mv(c(ID_STATS), cw - m - pad - sw, y + s(16), sw, s(20));
        mv(c(ID_PROGRESS), m + pad, y + s(42), cw - 2 * m - 2 * pad, s(4));
        y += s(52) + s(20);
        let (x0, x1) = (m, cw - m);
        let mut label = ID_LABEL;
        for (gi, (_, rows)) in groups().into_iter().enumerate().filter(|_| page == 0) {
            let heights: Vec<i32> = rows.iter().map(|_| s(40)).collect();
            mv(c(ID_GROUP + gi as i32), x0 + s(2), y, x1 - x0, s(22));
            y += s(28);
            let gh = s(8) + heights.iter().sum::<i32>() + s(8);
            cards.push(RECT { left: x0, top: y, right: x1, bottom: y + gh });
            let mut ry = y + s(8);
            let (left, right) = (x0 + pad, x1 - pad);
            for (row, rh) in rows.iter().zip(heights) {
                let gap = s(8);
                let width = |i: &It| -> i32 {
                    match (i.k, i.w) {
                        (_, -1) => -1,
                        (K::Label | K::Muted, _) => text_size(f.normal, i.text).0 + s(2),
                        (K::Check, _) => text_size(f.normal, i.text).0 + s(TOGGLE_W + 14),
                        (K::Button, 0) => text_size(f.normal, i.text).0 + s(28),
                        (_, w) => s(w),
                    }
                };
                let ws: Vec<i32> = row.iter().map(width).collect();
                let fixed: i32 = ws.iter().filter(|&&w| w >= 0).sum::<i32>() + gap * (row.len() as i32 - 1);
                let stretch = (right - left - fixed).max(0);
                let mut x = left;
                for (i, w) in row.iter().zip(ws) {
                    let w = if w < 0 { stretch } else { w };
                    let (h, ctl_h) = match i.k {
                        K::Label | K::Muted => {
                            let h = c(label);
                            label += 1;
                            (Some(h), rh)
                        }
                        K::Spacer => (None, 0),
                        K::Check => (Some(c(i.id)), s(28)),
                        K::Button => (Some(c(i.id)), s(32)),
                        K::Combo(_) => (Some(c(i.id)), s(30)),
                        _ => (Some(c(i.id)), text_size(f.normal, "Ag").1 + s(10)),
                    };
                    if let Some(h) = h {
                        let cy = ry + (rh - ctl_h) / 2;
                        match i.k {
                            K::Combo(_) => mv(h, x, cy, w, s(240)),
                            K::Label | K::Muted => mv(h, x, ry, w, rh),
                            _ => mv(h, x, cy, w, ctl_h),
                        }
                    }
                    x += w + gap;
                }
                ry += rh;
            }
            y += gh + s(20);
        }
        if page == 1 { // Activity: the log fills the window
            let lh = (ch - y - s(20)).max(s(120));
            cards.push(RECT { left: x0, top: y, right: x1, bottom: y + lh });
            mv(c(ID_LOG), x0 + s(12), y + s(10), x1 - x0 - s(16), lh - s(20));
            y += lh + s(20);
        }
        *u.cards.borrow_mut() = cards;
        // scroll bar: content height vs window; keep the position in range after a resize
        let content = y + scroll;
        u.content_h.set(content);
        let max = (content - ch).max(0);
        if scroll > max {
            u.scroll.set(max);
            return true; // lay out again at the clamped position
        }
        let si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                              nMin: 0, nMax: content - 1, nPage: ch.max(0) as u32, nPos: scroll, nTrackPos: 0 };
        SetScrollInfo(u.hwnd, SB_VERT, &si, true);
        false
    }
}

const TOGGLE_W: i32 = 40; // Windows 11 toggle switch: 40 x 20 DIPs
const TOGGLE_H: i32 = 20;

/// Window background: the page colour with rounded cards (Windows 11 Settings style).
unsafe fn paint_background(dc: HDC) {
    with(|u| {
        let t = u.theme.get();
        let mut rc = RECT::default();
        let _ = GetClientRect(u.hwnd, &mut rc);
        FillRect(dc, &rc, t.bg_brush);
        let r = scale(8, u.dpi.get());
        let pen = CreatePen(PS_SOLID, 1, COLORREF(t.border));
        let (op, ob) = (SelectObject(dc, pen), SelectObject(dc, t.card_brush));
        for c in u.cards.borrow().iter() {
            let _ = RoundRect(dc, c.left, c.top, c.right, c.bottom, r, r);
        }
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(pen);
    });
}

/// A tab of the Settings | Activity bar: the selected one bold with an accent underline.
unsafe fn draw_tab(d: &DRAWITEMSTRUCT) {
    let Some((t, dpi, page, f)) = with(|u| (u.theme.get(), u.dpi.get(), u.page.get(), u.fonts.get())) else { return };
    let selected = (d.CtlID as i32 == ID_TAB_ACT) == (page == 1);
    let rc = d.rcItem;
    FillRect(d.hDC, &rc, t.bg_brush);
    let mut buf = [0u16; 32];
    let n = GetWindowTextW(d.hwndItem, &mut buf) as usize;
    let font = if selected { f.bold } else { f.normal };
    let of = SelectObject(d.hDC, font);
    SetBkMode(d.hDC, TRANSPARENT);
    SetTextColor(d.hDC, COLORREF(if selected { t.text } else { t.sub }));
    let mut tr = RECT { bottom: rc.bottom - scale(6, dpi), ..rc };
    DrawTextW(d.hDC, &mut buf[..n], &mut tr, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
    SelectObject(d.hDC, of);
    if selected {
        let w = text_size(font, &String::from_utf16_lossy(&buf[..n])).0 / 2;
        let cx = (rc.left + rc.right) / 2;
        let b = CreateSolidBrush(COLORREF(t.accent));
        FillRect(d.hDC, &RECT { left: cx - w / 2, top: rc.bottom - scale(4, dpi), right: cx + w / 2, bottom: rc.bottom - scale(1, dpi) }, b);
        let _ = DeleteObject(b);
    }
    if d.itemState.0 & ODS_FOCUS.0 != 0 && d.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
        let _ = DrawFocusRect(d.hDC, &rc);
    }
}

/// A Windows 11 toggle switch with its label, drawn 4x and scaled down for smooth edges.
unsafe fn draw_toggle(d: &DRAWITEMSTRUCT) {
    let Some((t, dpi, on, font)) = with(|u| (u.theme.get(), u.dpi.get(), u.toggles.borrow().get(&(d.CtlID as i32)).copied().unwrap_or(false), u.fonts.get().normal)) else { return };
    let rc = d.rcItem;
    let (w, h) = (scale(TOGGLE_W, dpi), scale(TOGGLE_H, dpi));
    let y0 = rc.top + (rc.bottom - rc.top - h) / 2;
    FillRect(d.hDC, &rc, t.card_brush);
    // switch, supersampled
    const SS: i32 = 4;
    let mem = CreateCompatibleDC(d.hDC);
    let bmp = CreateCompatibleBitmap(d.hDC, w * SS, h * SS);
    let old_bmp = SelectObject(mem, bmp);
    let card = CreateSolidBrush(COLORREF(t.card));
    FillRect(mem, &RECT { left: 0, top: 0, right: w * SS, bottom: h * SS }, card);
    let _ = DeleteObject(card);
    let (fill, stroke, knob) = if on { (t.accent, t.accent, if t.dark { 0x000000 } else { 0xffffff }) } else { (t.card, t.sub, t.sub) };
    let pen = CreatePen(PS_SOLID, SS, COLORREF(stroke));
    let br = CreateSolidBrush(COLORREF(fill));
    let (op, ob) = (SelectObject(mem, pen), SelectObject(mem, br));
    let _ = RoundRect(mem, SS / 2, SS / 2, w * SS - SS / 2, h * SS - SS / 2, h * SS, h * SS);
    let _ = DeleteObject(SelectObject(mem, GetStockObject(NULL_PEN)));
    let kb = CreateSolidBrush(COLORREF(knob));
    let _ = DeleteObject(SelectObject(mem, kb));
    let kd = scale(if on { 14 } else { 12 }, dpi) * SS; // knob diameter
    let kx = if on { w * SS - h * SS / 2 } else { h * SS / 2 };
    let ky = h * SS / 2;
    let _ = Ellipse(mem, kx - kd / 2, ky - kd / 2, kx + kd / 2, ky + kd / 2);
    SelectObject(mem, op);
    let _ = DeleteObject(SelectObject(mem, ob));
    let _ = SetStretchBltMode(d.hDC, HALFTONE);
    let _ = StretchBlt(d.hDC, rc.left, y0, w, h, mem, 0, 0, w * SS, h * SS, SRCCOPY);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(mem);
    // keyboard focus: rounded outline around the switch
    if d.itemState.0 & ODS_FOCUS.0 != 0 && d.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
        let fp = CreatePen(PS_SOLID, scale(2, dpi), COLORREF(t.text));
        let (op, ob) = (SelectObject(d.hDC, fp), SelectObject(d.hDC, GetStockObject(NULL_BRUSH)));
        let g = scale(3, dpi);
        let _ = RoundRect(d.hDC, rc.left - g + 1, y0 - g, rc.left + w + g, y0 + h + g, h + 2 * g, h + 2 * g);
        SelectObject(d.hDC, ob);
        let _ = DeleteObject(SelectObject(d.hDC, op));
    }
    // label
    let mut buf = [0u16; 160];
    let n = GetWindowTextW(d.hwndItem, &mut buf) as usize;
    let of = SelectObject(d.hDC, font);
    SetBkMode(d.hDC, TRANSPARENT);
    SetTextColor(d.hDC, COLORREF(t.text));
    let mut tr = RECT { left: rc.left + w + scale(12, dpi), ..rc };
    DrawTextW(d.hDC, &mut buf[..n], &mut tr, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
    SelectObject(d.hDC, of);
}

fn load_settings_into_controls() {
    let st = settings::current();
    with(|u| unsafe {
        let c = |id: i32| u.ctl[&id];
        for (id, v) in [(ID_BEFORE, st.before), (ID_AFTER, st.after), (ID_GAP, st.gap), (ID_QUICKSECS, st.quick_secs)] {
            set_text(c(id), &fmt_num(v.round()));
        }
        set_text(c(ID_SLOWLEN), &fmt_num(st.slow_len));
        set_text(c(ID_DIR), &st.clips_dir);
        set_text(c(ID_PLAYLIST), &st.playlist);
        for (id, v) in [(ID_SLOWMO, st.slowmo), (ID_UPLOAD, st.upload), (ID_BULK, st.bulk_upload), (ID_DELETE, st.delete_after_upload), (ID_AWAKE, st.keep_awake),
                        (ID_SHUTDOWN, st.shutdown), (ID_STARTUP, st.start_with_windows), (ID_LAUNCH, st.launch_game), (ID_NOTIFY, st.notifications), (ID_QUICK, st.quick_clip), (ID_OVERLAY, st.overlay)] {
            u.toggles.borrow_mut().insert(id, v);
            let _ = InvalidateRect(c(id), None, false);
        }
        let sel = |id: i32, items: &[&str], v: &str| { send(c(id), CB_SETCURSEL, items.iter().position(|x| *x == v).unwrap_or(0), 0); };
        let speed = SLOW_SPEEDS.iter().position(|x| (x.parse::<f64>().unwrap() - st.slow_speed).abs() < 1e-6).unwrap_or(1);
        send(c(ID_SPEED), CB_SETCURSEL, speed, 0);
        sel(ID_QUALITY, &QUALITY_NAMES, &st.quality);
        sel(ID_PRIVACY, &PRIVACY, &st.privacy);
        sel(ID_OVERLAYPOS, &CORNERS, &st.overlay_pos);
    });
}

fn update(f: impl FnOnce(&mut Settings)) {
    let mut s = settings::current();
    let before = s.clone();
    f(&mut s);
    if s == before {
        return;
    }
    let s = settings::set(s);
    if s.start_with_windows != before.start_with_windows {
        if let Err(e) = winsys::set_start_with_windows(s.start_with_windows) {
            log_line(&format!("Could not change startup setting: {e}"));
        }
    }
    if s.quick_clip != before.quick_clip {
        sync_hotkey();
    }
    if s.overlay != before.overlay || s.overlay_pos != before.overlay_pos {
        overlay_refresh();
    }
    apply_awake();
}

/// Insert = quick clip, system-wide (works over the game) while the setting is on.
fn sync_hotkey() {
    let Some(h) = with(|u| u.hwnd) else { return };
    unsafe {
        let _ = UnregisterHotKey(h, HOTKEY_QUICK);
        if settings::current().quick_clip && RegisterHotKey(h, HOTKEY_QUICK, MOD_NOREPEAT, VK_INSERT.0 as u32).is_err() {
            log_line("Quick clip: the Insert key is taken by another app");
        }
    }
}

fn on_command(id: i32, code: u32, h: HWND) {
    let c = |id: i32| with(|u| u.ctl[&id]).unwrap_or_default();
    let combo = |id: i32| unsafe { send(c(id), CB_GETCURSEL, 0, 0).max(0) as usize };
    match (id, code) {
        (ID_BEFORE | ID_AFTER | ID_GAP | ID_QUICKSECS, EN_CHANGE) => {
            if let Ok(v) = get_text(h).trim().parse::<f64>() {
                update(|s| *match id { ID_BEFORE => &mut s.before, ID_AFTER => &mut s.after, ID_GAP => &mut s.gap, _ => &mut s.quick_secs } = v);
            }
        }
        (ID_SLOWLEN, EN_CHANGE) => {
            if let Ok(v) = get_text(h).trim().replace(',', ".").parse::<f64>() {
                update(|s| s.slow_len = v);
            }
        }
        (ID_BEFORE | ID_AFTER | ID_GAP | ID_QUICKSECS | ID_SLOWLEN, EN_KILLFOCUS) => load_settings_into_controls(), // show the clamped value
        (ID_PLAYLIST, EN_CHANGE) => update(|s| s.playlist = get_text(h)),
        (ID_DIR, EN_KILLFOCUS) => {
            let t = get_text(h);
            if t.trim().is_empty() {
                load_settings_into_controls();
            } else {
                update(|s| s.clips_dir = t.trim().to_string());
            }
        }
        (ID_SPEED, CBN_SELCHANGE) => update(|s| s.slow_speed = SLOW_SPEEDS[combo(id).min(2)].parse().unwrap()),
        (ID_QUALITY, CBN_SELCHANGE) => update(|s| s.quality = QUALITY_NAMES[combo(id).min(2)].into()),
        (ID_PRIVACY, CBN_SELCHANGE) => update(|s| s.privacy = PRIVACY[combo(id).min(2)].into()),
        (ID_OVERLAYPOS, CBN_SELCHANGE) => update(|s| s.overlay_pos = CORNERS[combo(id).min(CORNERS.len() - 1)].into()),
        (ID_SLOWMO | ID_UPLOAD | ID_BULK | ID_DELETE | ID_AWAKE | ID_SHUTDOWN | ID_STARTUP | ID_LAUNCH | ID_NOTIFY | ID_QUICK | ID_OVERLAY, BN_CLICKED) => {
            let v = !toggled(id);
            set_toggle(id, v);
            let _ = h;
            update(|s| *match id {
                ID_SLOWMO => &mut s.slowmo, ID_UPLOAD => &mut s.upload, ID_BULK => &mut s.bulk_upload, ID_DELETE => &mut s.delete_after_upload,
                ID_AWAKE => &mut s.keep_awake, ID_SHUTDOWN => &mut s.shutdown, ID_STARTUP => &mut s.start_with_windows,
                ID_LAUNCH => &mut s.launch_game, ID_QUICK => &mut s.quick_clip, ID_OVERLAY => &mut s.overlay, _ => &mut s.notifications,
            } = v);
        }
        (ID_BROWSE, BN_CLICKED) => {
            if let Some(d) = pick_folder(&settings::current().clips_dir) {
                set_text(c(ID_DIR), &d);
                update(|s| s.clips_dir = d);
            }
        }
        (ID_OPEN, BN_CLICKED) => open_clips(),
        (ID_TAB_SET | ID_TAB_ACT, BN_CLICKED) => {
            with(|u| {
                u.page.set((id == ID_TAB_ACT) as u8);
                u.scroll.set(0);
            });
            layout();
            if id == ID_TAB_ACT { // newest lines in view
                with(|u| unsafe { send(u.ctl[&ID_LOG], EM_SCROLLCARET, 0, 0) });
            }
        }
        (ID_YT, BN_CLICKED) => youtube_button(),
        _ => {}
    }
}

fn open_clips() {
    let d = settings::current().clips_dir;
    let _ = std::fs::create_dir_all(&d);
    winsys::shell_open(&d);
}

fn pick_folder(start: &str) -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dlg.SetOptions(dlg.GetOptions().unwrap_or_default() | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let _ = dlg.SetTitle(w!("Clips folder"));
        let _ = std::fs::create_dir_all(start);
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start), None) {
            let _ = dlg.SetFolder(&item);
        }
        dlg.Show(with(|u| u.hwnd).unwrap_or_default()).ok()?;
        let p = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn refresh_youtube() {
    with(|u| set_text(u.ctl[&ID_YT], if youtube::connected() { "Disconnect YouTube" } else { "Connect YouTube" }));
}

fn youtube_button() {
    if youtube::connected() {
        youtube::disconnect();
        refresh_youtube();
        engine::log("YouTube disconnected");
        return;
    }
    engine::log("Opening the browser for YouTube sign-in\u{2026}");
    std::thread::spawn(|| {
        match youtube::connect() {
            Ok(()) => engine::log("YouTube connected"),
            Err(e) => engine::log(format!("YouTube sign-in failed: {e}")),
        }
        let h = HWND_MAIN.load(Ordering::SeqCst);
        unsafe { let _ = PostMessageW(HWND(h as _), WM_APP_YT, WPARAM(0), LPARAM(0)); }
    });
}

fn log_line(text: &str) {
    with(|u| unsafe {
        let h = u.ctl[&ID_LOG];
        let lines = send(h, EM_GETLINECOUNT, 0, 0);
        if lines > 400 {
            let cut = send(h, EM_LINEINDEX, (lines - 400) as usize, 0);
            send(h, EM_SETSEL, 0, cut);
            let empty = wide("");
            send(h, EM_REPLACESEL, 0, empty.as_ptr() as isize);
        }
        let n = GetWindowTextLengthW(h) as usize;
        send(h, EM_SETSEL, n, n as isize);
        let t = wide(&format!("{}{text}", if n > 0 { "\r\n" } else { "" }));
        send(h, EM_REPLACESEL, 0, t.as_ptr() as isize);
        send(h, EM_SCROLLCARET, 0, 0);
    });
}

fn state_color(s: State) -> u32 {
    let rgb = match s {
        State::Recording => 0xff4655,
        State::Processing => 0xf59e0b,
        State::Uploading => 0x3b82f6,
        State::Error => 0xb91c1c,
        State::Starting | State::Waiting => 0x9ca3af,
    };
    (rgb & 0xff) << 16 | (rgb & 0xff00) | (rgb >> 16)
}

fn set_status(s: State, detail: &str) {
    with(|u| unsafe {
        u.state.set(s);
        *u.status.borrow_mut() = detail.to_string();
        set_text(u.ctl[&ID_STATUS], detail);
        let _ = InvalidateRect(u.ctl[&ID_DOT], None, true);
        let _ = ShowWindow(u.ctl[&ID_PROGRESS], if s == State::Uploading { SW_SHOW } else { SW_HIDE });
        if s != State::Uploading {
            u.progress.set(None);
        }
    });
    overlay_refresh();
    tray_modify_tip();
    apply_awake();
}

fn set_stats() {
    with(|u| {
        set_text(u.ctl[&ID_STATS], &format!("Kills {}   Clips {}", u.kills.get(), u.clips.get()));
    });
    layout();
    overlay_refresh();
}

fn apply_awake() {
    let busy = with(|u| matches!(u.state.get(), State::Recording | State::Processing | State::Uploading)).unwrap_or(false);
    winsys::keep_awake(settings::current().keep_awake && busy);
}

fn handle_events() {
    let evs: Vec<Ev> = std::mem::take(&mut *QUEUE.lock().unwrap());
    for e in evs {
        match e {
            Ev::Log(t) => {
                log_line(&t);
                overlay_event(&t);
            }
            Ev::State(s, d) => set_status(s, &d),
            Ev::Kills(n) => { with(|u| u.kills.set(n)); set_stats(); }
            Ev::Clips(n) => { with(|u| u.clips.set(n)); set_stats(); }
            Ev::Progress(f) => {
                with(|u| unsafe {
                    send(u.ctl[&ID_PROGRESS], PBM_SETPOS, (f * 1000.0) as usize, 0);
                    u.progress.set(Some(f));
                });
                overlay_refresh();
            }
            Ev::Notify { title, text, open } => {
                if settings::current().notifications {
                    with(|u| *u.open_target.borrow_mut() = open);
                    tray_balloon(&title, &text);
                }
            }
            Ev::SessionDone { uploaded } => {
                with(|u| { u.kills.set(0); u.clips.set(0); });
                set_stats();
                let s = settings::current();
                if s.shutdown && (uploaded || !s.upload) {
                    shutdown_countdown();
                } else if s.shutdown {
                    log_line("Not shutting down: the upload did not finish");
                }
            }
        }
    }
}

fn show() {
    with(|u| unsafe {
        if IsIconic(u.hwnd).as_bool() {
            let _ = ShowWindow(u.hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(u.hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(u.hwnd);
    });
}

fn hide() { with(|u| unsafe { let _ = ShowWindow(u.hwnd, SW_HIDE); }); }

fn quit() {
    let busy = with(|u| matches!(u.state.get(), State::Recording | State::Processing | State::Uploading)).unwrap_or(false);
    if busy {
        show();
        let mut r = 0i32;
        let ok = unsafe {
            TaskDialog(with(|u| u.hwnd).unwrap_or_default(), None, w!("Valorant Clipper"), w!("Quit while recording?"),
                       w!("Valorant Clipper is still recording, saving or uploading. Clips that are not saved yet will be lost."),
                       TDCBF_YES_BUTTON | TDCBF_NO_BUTTON, TD_WARNING_ICON, Some(&mut r))
        };
        if ok.is_ok() && r != IDYES.0 {
            return;
        }
    }
    winsys::keep_awake(false);
    tray_remove();
    std::process::exit(0); // recorders are tied to the app (job object) and stop with it
}

// ---------------------------------------------------------------- overlay
// A slim text strip over the game, styled like VALORANT's own performance stats ("Label: value",
// cyan values, no panel): status, kills / clips, upload %, the latest update, and a thin progress line
// while highlights are compiled and uploaded. Flush to the screen edge, click-through, never takes
// focus, and excluded from screen capture: it is not in the clips and never covers what kill
// detection reads.

const OV_EVENTS: usize = 1;
const OV_EVENT_S: u64 = 12;

unsafe fn create_overlay(hinst: HINSTANCE) -> HWND {
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(overlay_proc),
        hInstance: hinst,
        lpszClassName: OVERLAY_CLASS,
        ..Default::default()
    };
    RegisterClassExW(&wc);
    let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let h = CreateWindowExW(ex, OVERLAY_CLASS, w!("Valorant Clipper overlay"), WS_POPUP, 0, 0, 10, 10, None, None, hinst, None)
        .unwrap_or_default();
    if std::env::var("VC_OVERLAY_DEMO").is_err() { // the demo (UI check) stays capturable to look at it
        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
    }
    let corner = DWMWCP_DONOTROUND;
    let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
    SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
    h
}

/// A log line becomes an overlay update (time stamp dropped).
fn overlay_event(line: &str) {
    let text = line.get(10..).filter(|_| line.as_bytes().get(2) == Some(&b':')).unwrap_or(line).trim().to_string();
    with(|u| {
        let mut e = u.events.borrow_mut();
        e.push_back((std::time::Instant::now(), text));
        while e.len() > OV_EVENTS {
            e.pop_front();
        }
    });
    overlay_refresh();
}

/// The overlay is for the game: only while VALORANT's window is the active one (not alt-tabbed).
fn game_in_front() -> bool {
    if std::env::var("VC_OVERLAY_DEMO").is_ok() {
        return true;
    }
    let mut class = [0u16; 64];
    unsafe {
        let n = GetClassNameW(GetForegroundWindow(), &mut class) as usize;
        String::from_utf16_lossy(&class[..n]) == "VALORANTUnrealWindow"
    }
}

/// Foreground window changes (alt-tab, game focused again): show or hide the overlay at once.
unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) { overlay_refresh(); }

fn overlay_busy(s: State) -> bool { matches!(s, State::Recording | State::Processing | State::Uploading) }

/// Strip size follows the game's resolution, like VALORANT's HUD: 20 px tall at 1080p (measured
/// from its stats line: 11 px letters starting 4 px below the edge).
fn strip_scale() -> (RECT, f64) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY); // the game's screen
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let r = mi.rcMonitor;
        (r, (r.bottom - r.top) as f64 / 1080.0)
    }
}

fn strip_font(k: f64) -> HFONT {
    let mut lf = LOGFONTW { lfHeight: -(14.0 * k).round() as i32, lfWeight: 600, lfQuality: ANTIALIASED_QUALITY, ..Default::default() };
    copy_into(&mut lf.lfFaceName, if has_font("Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" });
    unsafe { CreateFontIndirectW(&lf) }
}

/// The strip's pieces after the status dot: (label, value). No label = the status (accent) when
/// first, else a muted note (the latest update). Recording is just the red dot.
fn strip_parts(u: &Ui) -> Vec<(String, String)> {
    let mut v = vec![];
    match u.state.get() {
        State::Recording => {}
        State::Uploading => v.push((String::new(), match u.progress.get() { Some(p) => format!("Uploading {:.0}%", p * 100.0), None => "Uploading".into() })),
        _ => v.push((String::new(), u.status.borrow().clone())),
    }
    v.push(("Kills/Clips".into(), format!("{}/{}", u.kills.get(), u.clips.get())));
    if let Some((_, e)) = u.events.borrow().back() {
        v.push((String::new(), e.clone()));
    }
    v
}

/// Show / hide / resize / redraw the overlay for the current state.
fn overlay_refresh() {
    with(|u| unsafe {
        let st = settings::current();
        u.events.borrow_mut().retain(|e| e.0.elapsed().as_secs() < OV_EVENT_S);
        let show = st.overlay && !u.overlay.is_invalid() && game_in_front()
            && (overlay_busy(u.state.get()) || !u.events.borrow().is_empty());
        if !show {
            let _ = KillTimer(u.overlay, TIMER_OVERLAY);
            let _ = ShowWindow(u.overlay, SW_HIDE);
            return;
        }
        draw_overlay(u, &st.overlay_pos);
        // 1 s: expire updates; 50 ms: animate the busy line while compiling
        SetTimer(u.overlay, TIMER_OVERLAY, if u.state.get() == State::Processing { 50 } else { 1000 }, None);
    });
}

/// The strip, like VALORANT's stats line: a translucent grey band flush with the screen edge,
/// solid text on it (no shadow), centred. Drawn per-pixel-alpha with UpdateLayeredWindow.
unsafe fn draw_overlay(u: &Ui, pos: &str) {
    let (r, k) = strip_scale();
    let px = |v: i32| (v as f64 * k).round() as i32;
    let font = strip_font(k);
    let state = u.state.get();
    // pieces: (text, colour); gaps between items
    // the app window's theme: labels and notes muted, values in text colour, the status in accent
    let t = u.theme.get();
    let mut runs: Vec<(String, u32, i32)> = vec![("\u{25cf}".into(), state_color(state), px(5))];
    for (i, (l, v)) in strip_parts(u).into_iter().enumerate() {
        if l.is_empty() {
            runs.push((v, if i == 0 { t.accent } else { t.sub }, px(18)));
        } else {
            runs.push((format!("{l}: "), t.sub, 0));
            runs.push((v, t.text, px(18)));
        }
    }
    let gap_last = runs.last().map_or(0, |r| r.2);
    let content: i32 = runs.iter().map(|(t, _, g)| text_size(font, t).0 + g).sum::<i32>() - gap_last;
    let pad = px(14);
    let (w, h) = (content + 2 * pad, px(20));
    let edge = px(8);
    let (x, y) = match pos {
        "Top left" => (r.left + edge, r.top),
        "Top right" => (r.right - edge - w, r.top),
        "Bottom left" => (r.left + edge, r.bottom - h),
        "Bottom right" => (r.right - edge - w, r.bottom - h),
        _ => ((r.left + r.right - w) / 2, r.top), // flush to the top, centred
    };
    // 32-bit top-down DIB: band + text drawn opaque by GDI, then alpha set per pixel
    let band = t.bg;
    const BAND_A: f64 = 0.88; // the theme background, slightly see-through
    let screen = GetDC(None);
    let mem = CreateCompatibleDC(screen);
    let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                                                         biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(screen, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { let _ = DeleteDC(mem); ReleaseDC(None, screen); let _ = DeleteObject(font); return; };
    let old = SelectObject(mem, bmp);
    let fill = |rc: RECT, c: u32| { let b = CreateSolidBrush(COLORREF(c)); FillRect(mem, &rc, b); let _ = DeleteObject(b); };
    fill(RECT { left: 0, top: 0, right: w, bottom: h }, band);
    let of = SelectObject(mem, font);
    SetBkMode(mem, TRANSPARENT);
    let cell = text_size(font, "Ag").1;
    let ty = (h - cell) / 2;
    let mut tx = pad;
    for (t, c, g) in &runs {
        let v: Vec<u16> = t.encode_utf16().collect();
        SetTextColor(mem, COLORREF(*c));
        let _ = TextOutW(mem, tx, ty, &v);
        tx += text_size(font, t).0 + g;
    }
    // thin progress line along the bottom: real while uploading, moving while compiling
    if matches!(state, State::Processing | State::Uploading) {
        let bh = px(2).max(1);
        let (a, b) = match (state, u.progress.get()) {
            (State::Uploading, Some(p)) => (0, (w as f64 * p.clamp(0.0, 1.0)) as i32),
            _ => {
                let seg = w * 3 / 10;
                let p = (u.tick.get() as i32 * px(8)) % (w + seg) - seg;
                (p.max(0), (p + seg).min(w))
            }
        };
        if b > a {
            fill(RECT { left: a, top: h - bh, right: b, bottom: h }, t.accent);
        }
    }
    let _ = GdiFlush();
    // alpha per pixel, premultiplied: band translucent, what GDI drew on it opaque, the two
    // bottom corners rounded (anti-aliased) like a Windows 11 flyout hanging from the edge
    let px_buf = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
    let band_px = bgr(band); // DIB pixels are 0xRRGGBB, COLORREF is 0xBBGGRR
    let rad = px(8) as f64;
    for (i, p) in px_buf.iter_mut().enumerate() {
        let (x, y) = ((i as i32 % w) as f64 + 0.5, (i as i32 / w) as f64 + 0.5);
        let mut a = if *p & 0xffffff == band_px { BAND_A } else { 1.0 };
        let cy = h as f64 - rad;
        if y > cy {
            let cx = if x < rad { Some(rad) } else if x > w as f64 - rad { Some(w as f64 - rad) } else { None };
            if let Some(cx) = cx {
                a *= (rad - ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() + 0.5).clamp(0.0, 1.0);
            }
        }
        let ch = |sh: u32| (((*p >> sh) & 0xff) as f64 * a).round() as u32;
        *p = ((a * 255.0).round() as u32) << 24 | ch(16) << 16 | ch(8) << 8 | ch(0);
    }
    let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 }; // AC_SRC_ALPHA
    let (dst, size, src) = (POINT { x, y }, SIZE { cx: w, cy: h }, POINT::default());
    let _ = UpdateLayeredWindow(u.overlay, screen, Some(&dst), Some(&size), mem, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
    let _ = SetWindowPos(u.overlay, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    SelectObject(mem, of);
    SelectObject(mem, old);
    let _ = DeleteObject(bmp);
    let _ = DeleteObject(font);
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: clicks go to the game
        WM_TIMER => {
            with(|u| u.tick.set(u.tick.get().wrapping_add(1)));
            overlay_refresh();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------------------------------------------------------- tray
fn nid(u: &Ui) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: u.hwnd,
        uID: 1,
        uCallbackMessage: WM_TRAY,
        hIcon: u.icon_small.get(),
        ..Default::default()
    }
}

fn tip(u: &Ui) -> String {
    let mut t = format!("Valorant Clipper \u{2013} {}", u.status.borrow());
    if u.kills.get() > 0 {
        t += &format!(" ({} kills)", u.kills.get());
    }
    t
}

fn tray_add() {
    with(|u| unsafe {
        let mut n = nid(u);
        n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        copy_into(&mut n.szTip, &tip(u));
        n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_ADD, &n);
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &n);
    });
}

fn tray_modify_tip() {
    with(|u| unsafe {
        let mut n = nid(u);
        n.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_into(&mut n.szTip, &tip(u));
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    });
}

fn tray_balloon(title: &str, text: &str) {
    with(|u| unsafe {
        let mut n = nid(u);
        n.uFlags = NIF_INFO;
        copy_into(&mut n.szInfoTitle, title);
        copy_into(&mut n.szInfo, text);
        n.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
        n.hBalloonIcon = u.icon_large.get();
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    });
}

fn tray_remove() {
    with(|u| unsafe { let _ = Shell_NotifyIconW(NIM_DELETE, &nid(u)); });
}

fn tray_menu(x: i32, y: i32) {
    let Some((hwnd, status)) = with(|u| (u.hwnd, u.status.borrow().clone())) else { return };
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open Valorant Clipper"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_FOLDER, w!("Open clips folder"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(status));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));
        let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
        let _ = SetForegroundWindow(hwnd); // so the menu closes when clicking away
        let cmd = TrackPopupMenuEx(menu, (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN).0, x, y, hwnd, None).0 as usize;
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd {
            MENU_OPEN => show(),
            MENU_FOLDER => open_clips(),
            MENU_QUIT => quit(),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- shutdown countdown
const SHUTDOWN_S: i32 = 60;
const BTN_SHUTDOWN: i32 = 100;

unsafe extern "system" fn countdown_cb(hwnd: HWND, msg: TASKDIALOG_NOTIFICATIONS, wp: WPARAM, _lp: LPARAM, _data: isize) -> windows::core::HRESULT {
    if msg == TDN_TIMER {
        let left = SHUTDOWN_S - (wp.0 as i32) / 1000;
        if left <= 0 {
            send(hwnd, TDM_CLICK_BUTTON.0 as u32, BTN_SHUTDOWN as usize, 0);
        } else {
            let t = wide(&format!("The PC shuts down in {left} s."));
            send(hwnd, TDM_SET_ELEMENT_TEXT.0 as u32, TDE_CONTENT.0 as usize, t.as_ptr() as isize);
            send(hwnd, TDM_SET_PROGRESS_BAR_POS.0 as u32, ((SHUTDOWN_S - left) * 100 / SHUTDOWN_S) as usize, 0);
        }
    }
    windows::core::HRESULT(0)
}

fn shutdown_countdown() {
    unsafe {
        let btn = [TASKDIALOG_BUTTON { nButtonID: BTN_SHUTDOWN, pszButtonText: w!("Shut down now") }];
        let content = wide(&format!("The PC shuts down in {SHUTDOWN_S} s."));
        let mut cfg = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: TDF_CALLBACK_TIMER | TDF_SHOW_PROGRESS_BAR | TDF_ALLOW_DIALOG_CANCELLATION,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: w!("Valorant Clipper"),
            pszMainInstruction: w!("Everything is done"),
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: 1,
            pButtons: btn.as_ptr(),
            nDefaultButton: IDCANCEL.0,
            pfCallback: Some(countdown_cb),
            ..Default::default()
        };
        cfg.Anonymous1.pszMainIcon = TD_WARNING_ICON;
        let mut pressed = 0i32;
        let _ = TaskDialogIndirect(&cfg, Some(&mut pressed), None, None);
        if pressed == BTN_SHUTDOWN {
            winsys::shutdown_pc();
        } else {
            log_line("Shutdown cancelled");
        }
    }
}

// ---------------------------------------------------------------- window procedure
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_EVENTS => { handle_events(); LRESULT(0) }
        WM_APP_SHOW => { show(); LRESULT(0) }
        WM_HOTKEY if wp.0 == HOTKEY_QUICK as usize => { engine::quick_clip(); LRESULT(0) }
        WM_APP_YT => { refresh_youtube(); LRESULT(0) }
        WM_TRAY => {
            match (lp.0 & 0xffff) as u32 {
                0x400 | 0x401 => show(),                                                       // NIN_SELECT, NIN_KEYSELECT
                WM_CONTEXTMENU => tray_menu((wp.0 & 0xffff) as i16 as i32, ((wp.0 >> 16) & 0xffff) as i16 as i32),
                0x405 => {                                                                     // NIN_BALLOONUSERCLICK
                    match with(|u| u.open_target.borrow().clone()).flatten() {
                        Some(t) => { winsys::shell_open(&t); }
                        None => show(),
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let (id, code) = ((wp.0 & 0xffff) as i32, ((wp.0 >> 16) & 0xffff) as u32);
            on_command(id, code, HWND(lp.0 as _));
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let (dc, ctl) = (HDC(wp.0 as _), HWND(lp.0 as _));
            let r = with(|u| {
                let t = u.theme.get();
                let (bg, brush) = if u.on_bg.contains(&ctl) { (t.bg, t.bg_brush) } else { (t.card, t.card_brush) };
                let fg = if ctl == u.ctl[&ID_DOT] { state_color(u.state.get()) }
                         else if u.muted.contains(&ctl) || ctl == u.ctl[&ID_STATS] { t.sub }
                         else { t.text };
                SetBkColor(dc, COLORREF(bg));
                SetTextColor(dc, COLORREF(fg));
                brush.0 as isize
            });
            LRESULT(r.unwrap_or(0))
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wp.0 as _);
            let r = with(|u| {
                let t = u.theme.get();
                SetBkColor(dc, COLORREF(t.field));
                SetTextColor(dc, COLORREF(t.text));
                t.field_brush.0 as isize
            });
            LRESULT(r.unwrap_or(0))
        }
        WM_ERASEBKGND => { paint_background(HDC(wp.0 as _)); LRESULT(1) }
        WM_DRAWITEM => {
            let d = &*(lp.0 as *const DRAWITEMSTRUCT);
            if matches!(d.CtlID as i32, ID_TAB_SET | ID_TAB_ACT) { draw_tab(d) } else { draw_toggle(d) }
            LRESULT(1)
        }
        WM_SETTINGCHANGE if lp.0 != 0 && windows::core::PCWSTR(lp.0 as _).to_string().is_ok_and(|s| s == "ImmersiveColorSet") => {
            apply_theme();
            LRESULT(0)
        }
        WM_SIZE => {
            if wp.0 as u32 == SIZE_MINIMIZED {
                hide();
            } else {
                layout();
            }
            LRESULT(0)
        }
        WM_VSCROLL => {
            let (dpi, pos, page) = with(|u| {
                let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
                let _ = GetScrollInfo(u.hwnd, SB_VERT, &mut si);
                (u.dpi.get(), si.nTrackPos, si.nPage as i32)
            }).unwrap_or((96, 0, 0));
            let cur = with(|u| u.scroll.get()).unwrap_or(0);
            let line = scale(40, dpi);
            match SCROLLBAR_COMMAND((wp.0 & 0xffff) as i32) {
                SB_LINEUP => scroll_by(-line),
                SB_LINEDOWN => scroll_by(line),
                SB_PAGEUP => scroll_by(-page),
                SB_PAGEDOWN => scroll_by(page),
                SB_TOP => scroll_by(-cur),
                SB_BOTTOM => scroll_by(i32::MAX / 2),
                SB_THUMBTRACK | SB_THUMBPOSITION => scroll_by(pos - cur),
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
            let dpi = with(|u| u.dpi.get()).unwrap_or(96);
            scroll_by(-delta * scale(48, dpi) / 120);
            LRESULT(0)
        }
        WM_SYSCOMMAND if (wp.0 & 0xfff0) as u32 == SC_MINIMIZE => { hide(); LRESULT(0) }
        WM_CLOSE => { hide(); LRESULT(0) }
        WM_GETMINMAXINFO => {
            let dpi = with(|u| u.dpi.get()).unwrap_or(96);
            let mm = &mut *(lp.0 as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: scale(520, dpi), y: scale(360, dpi) };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = ((wp.0 >> 16) & 0xffff) as u32;
            with(|u| {
                let old = u.fonts.get();
                let f = make_fonts(dpi);
                u.dpi.set(dpi);
                u.fonts.set(f);
                for (&id, &h) in &u.ctl {
                    let font = match id { ID_TITLE => f.title, ID_DOT | ID_STATUS => f.bold, ID_LOG => f.mono,
                                          _ if (ID_GROUP..ID_GROUP + 11).contains(&id) => f.bold, _ => f.normal };
                    send(h, WM_SETFONT, font.0 as usize, 1);
                }
                for g in [old.normal, old.title, old.bold, old.mono] {
                    let _ = DeleteObject(g);
                }
            });
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            layout();
            LRESULT(0)
        }
        WM_ENDSESSION if wp.0 != 0 => { tray_remove(); LRESULT(0) }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::SeqCst) => { tray_add(); LRESULT(0) } // Explorer restarted
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
