//! The in-game overlay: a click-through, always-on-top layered window along the left (or right)
//! edge, hidden from screen capture so it never ends up in recordings. Drawn with Direct2D into a
//! 32-bit DIB and pushed with UpdateLayeredWindow (per-pixel alpha). Shown only while VALORANT is
//! the active window and there is something to show.
//!
//! Layout at 1080p (scaled by screen height), top to bottom from y = 450 on the left edge (700 on the
//! right), clear of the minimap, FPS graph and combat report: REC pill, toasts, match card, notice.
use crate::ui::{Accent, Model};
use std::{sync::Mutex, time::Instant};
use windows::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::*,
        },
        System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::WindowsAndMessaging::*,
    },
};

const WIDTH: f32 = 440.0;

unsafe extern "system" fn def_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }

fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: ((hex >> 16) & 255) as f32 / 255.0, g: ((hex >> 8) & 255) as f32 / 255.0, b: (hex & 255) as f32 / 255.0, a }
}

pub struct Overlay {
    hwnd: HWND,
    _d2d: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    dw: IDWriteFactory,
    fonts: [IDWriteTextFormat; 4],
    dc: HDC,
    bmp: HBITMAP,
    size: (i32, i32),
    visible: bool,
    game_hwnd: HWND,
    game_fg: bool,
}

impl Overlay {
    pub fn new(inst: HINSTANCE) -> Overlay {
        unsafe {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(def_proc), hInstance: inst, lpszClassName: w!("VCOverlay"), ..Default::default() });
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(ex, w!("VCOverlay"), w!(""), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst), None).unwrap_or_default();
            if std::env::var_os("VC_OVERLAY_CAPTURABLE").is_none() { let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE); }
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                ..Default::default()
            };
            let rt = d2d.CreateDCRenderTarget(&props).unwrap();
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let font = |size: f32, weight: DWRITE_FONT_WEIGHT| {
                dw.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))
                    .or_else(|_| dw.CreateTextFormat(w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us")))
                    .unwrap()
            };
            let fonts = [font(12.0, DWRITE_FONT_WEIGHT_NORMAL), font(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
                         font(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD), font(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)];
            let dc = CreateCompatibleDC(None);
            Overlay { hwnd, _d2d: d2d, rt, dw, fonts, dc, bmp: HBITMAP::default(), size: (0, 0), visible: false, game_hwnd: HWND::default(), game_fg: false }
        }
    }

    /// Is the foreground window VALORANT's? Cached per window handle.
    fn game_in_front(&mut self) -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg != self.game_hwnd {
            self.game_hwnd = fg;
            self.game_fg = unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(fg, Some(&mut pid));
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map(|h| {
                    let mut buf = [0u16; 520];
                    let mut n = buf.len() as u32;
                    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
                    let _ = CloseHandle(h);
                    ok && String::from_utf16_lossy(&buf[..n as usize]).to_lowercase().ends_with("valorant-win64-shipping.exe")
                }).unwrap_or(false)
            };
        }
        self.game_fg || std::env::var_os("VC_OVERLAY_DEMO").is_some()
    }

    pub fn tick(&mut self, model: &Mutex<Model>) {
        let now = Instant::now();
        let mut m = model.lock().unwrap();
        m.toasts.retain(|t| t.until > now);
        if m.card.as_ref().is_some_and(|c| c.progress.is_none() && c.until <= now) { m.card = None; }
        if m.notice.as_ref().is_some_and(|n| n.1 <= now) { m.notice = None; }
        let full = m.mode == "Full";
        let any = m.recording || !m.toasts.is_empty() || (full && (m.card.is_some() || m.notice.is_some()));
        let show = m.mode != "Off" && any && self.game_in_front();
        if !show {
            if self.visible { unsafe { let _ = ShowWindow(self.hwnd, SW_HIDE); } self.visible = false; }
            return;
        }
        let _ = self.draw(&m, full);
    }

    fn draw(&mut self, m: &Model, full: bool) -> windows::core::Result<()> {
        unsafe {
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let s = sh as f32 / 1080.0;
            let (w, h) = ((WIDTH * s) as i32, sh);
            let right = m.pos == "Right";
            let x = if right { sw - w } else { 0 };
            if self.size != (w, h) {
                let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let bmp = CreateDIBSection(Some(self.dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
                SelectObject(self.dc, bmp.into());
                if !self.bmp.is_invalid() { let _ = DeleteObject(self.bmp.into()); }
                self.bmp = bmp;
                self.size = (w, h);
            }
            self.rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: w, bottom: h })?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&rgba(0, 0.0)));
            self.rt.SetTransform(&windows_numerics::Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: 0.0, M32: 0.0 });
            let lw = WIDTH;
            // x of an item of width iw, from the window's edge
            let at = |iw: f32| if right { lw - 20.0 - iw } else { 20.0 };
            let mut y = if right { 700.0 } else { 450.0 };

            if m.recording {
                let label = format!("{}", m.clipped);
                let tw = self.text_width(&label, 1) + self.text_width("clipped", 0);
                let iw = 12.0 + 8.0 + 10.0 + 30.0 + 10.0 + 1.0 + 10.0 + tw + 6.0 + 12.0;
                let x0 = at(iw);
                self.glass(x0, y, iw, 32.0, 10.0)?;
                self.fill_round(x0 + 12.0, y + 12.0, 8.0, 8.0, 4.0, rgba(0xFF5A5A, 1.0))?;
                self.text("REC", 1, x0 + 30.0, y + 7.0, 40.0, 0xFFFFFF)?;
                self.fill_round(x0 + 70.0, y + 9.0, 1.0, 14.0, 0.0, rgba(0xFFFFFF, 0.2))?;
                let lx = x0 + 81.0;
                self.text(&label, 1, lx, y + 7.0, 60.0, 0xFFD54A)?;
                self.text("clipped", 0, lx + self.text_width(&label, 1) + 6.0, y + 8.0, 80.0, 0xC8C8C8)?;
                y += 44.0;
            }
            for (i, t) in m.toasts.iter().rev().take(2).collect::<Vec<_>>().into_iter().rev().enumerate() {
                let n = m.toasts.len().min(2);
                let fade = if n == 2 && i == 0 { 0.6 } else { 1.0 };
                let iw = 260.0;
                let x0 = at(iw);
                let color = if t.accent == Accent::Kill { 0xFFD54A } else { 0x4CC2FF };
                self.item(x0, y, iw, 57.0, color, &t.title, &t.sub, fade)?;
                y += 63.0;
            }
            if full {
                if let Some(c) = &m.card {
                    y += 14.0;
                    let iw = 340.0;
                    let x0 = at(iw);
                    let hgt = if c.progress.is_some() { 92.0 } else { 62.0 };
                    self.glass(x0, y, iw, hgt, 10.0)?;
                    self.text(&c.title, 3, x0 + 16.0, y + 12.0, iw - 32.0, 0xFFFFFF)?;
                    self.text(&c.sub, 0, x0 + 16.0, y + 36.0, iw - 32.0, 0xC8C8C8)?;
                    if let Some(p) = c.progress {
                        self.text(&format!("{:.0}%", p * 100.0), 0, x0 + iw - 56.0, y + 56.0, 40.0, 0xDADADA)?;
                        self.text("Working", 0, x0 + 16.0, y + 56.0, 120.0, 0xDADADA)?;
                        self.fill_round(x0 + 16.0, y + 76.0, iw - 32.0, 4.0, 2.0, rgba(0xFFFFFF, 0.15))?;
                        self.fill_round(x0 + 16.0, y + 76.0, ((iw - 32.0) * p as f32).max(4.0), 4.0, 2.0, rgba(0x4CC2FF, 1.0))?;
                    }
                    y += hgt;
                }
                if let Some((text, _)) = &m.notice {
                    y += 14.0;
                    let iw = self.text_width(text, 0) + 46.0;
                    let x0 = at(iw);
                    self.glass(x0, y, iw, 32.0, 10.0)?;
                    self.fill_round(x0 + 12.0, y + 12.0, 8.0, 8.0, 4.0, rgba(0xFFB347, 1.0))?;
                    self.text(text, 0, x0 + 28.0, y + 8.0, iw - 30.0, 0xFFFFFF)?;
                }
            }
            self.rt.EndDraw(None, None)?;

            let screen = GetDC(None);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let _ = UpdateLayeredWindow(self.hwnd, Some(screen), Some(&POINT { x, y: 0 }), Some(&SIZE { cx: w, cy: h }), Some(self.dc),
                                        Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
            ReleaseDC(None, screen);
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                self.visible = true;
            }
        }
        Ok(())
    }

    fn glass(&self, x: f32, y: f32, w: f32, h: f32, r: f32) -> windows::core::Result<()> {
        self.fill_round(x, y, w, h, r, rgba(0x101012, 0.86))?;
        unsafe {
            let b = self.rt.CreateSolidColorBrush(&rgba(0xFFFFFF, 0.14), None)?;
            let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x + 0.5, top: y + 0.5, right: x + w - 0.5, bottom: y + h - 0.5 }, radiusX: r, radiusY: r };
            self.rt.DrawRoundedRectangle(&rr, &b, 1.0, None);
        }
        Ok(())
    }

    /// A toast: glass, a rounded accent bar inset on the left, title and subtitle.
    fn item(&self, x: f32, y: f32, w: f32, h: f32, accent: u32, title: &str, sub: &str, alpha: f32) -> windows::core::Result<()> {
        unsafe { self.rt.PushLayer(&D2D1_LAYER_PARAMETERS { contentBounds: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
            opacity: alpha, maskTransform: windows_numerics::Matrix3x2::identity(), ..Default::default() }, None); }
        self.glass(x, y, w, h, 10.0)?;
        self.fill_round(x + 14.0, y + (h - 28.0) / 2.0, 4.0, 28.0, 2.0, rgba(accent, 1.0))?;
        self.text(title, 2, x + 28.0, y + 10.0, w - 40.0, 0xFFFFFF)?;
        self.text(sub, 0, x + 28.0, y + 30.0, w - 40.0, 0xC8C8C8)?;
        unsafe { self.rt.PopLayer(); }
        Ok(())
    }

    fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: D2D1_COLOR_F) -> windows::core::Result<()> {
        unsafe {
            let b = self.rt.CreateSolidColorBrush(&c, None)?;
            let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: r, radiusY: r };
            self.rt.FillRoundedRectangle(&rr, &b);
        }
        Ok(())
    }

    fn text(&self, s: &str, font: usize, x: f32, y: f32, w: f32, color: u32) -> windows::core::Result<()> {
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let b = self.rt.CreateSolidColorBrush(&rgba(color, 1.0), None)?;
            self.rt.DrawText(&t, &self.fonts[font], &D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + 24.0 }, &b,
                             D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
        Ok(())
    }

    fn text_width(&self, s: &str, font: usize) -> f32 {
        let t: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dw.CreateTextLayout(&t, &self.fonts[font], 2000.0, 100.0)
                .and_then(|l| { let mut m = DWRITE_TEXT_METRICS::default(); l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace) })
                .unwrap_or(s.len() as f32 * 7.0)
        }
    }
}
