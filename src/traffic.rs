//! Кнопки окон как в macOS: три кружочка слева сверху у активного окна.
//!
//! Как устроено:
//! * У окон со стандартной шапкой Windows (её рисует DWM) убираем стиль `WS_SYSMENU` —
//!   родные кнопки «свернуть / развернуть / закрыть» справа исчезают.
//! * Поверх левого верхнего угла активного окна держим маленькое прозрачное окно
//!   с тремя кружочками. Оно ездит вместе с окном.
//! * Список окон, у которых мы убрали кнопки, пишем в файл. При выключении функции,
//!   выходе или даже после вылета программы кнопки возвращаются.
//!
//! Окна, которые рисуют шапку сами (Chrome, Discord, VS Code, Telegram), по умолчанию
//! не трогаем — у них кнопки нарисованы внутри самого приложения.

use crate::config::{Config, WindowsCfg};
use crate::gfx::{rgba, Gfx};
use crate::util::{from_wide, mouse_xy};
use std::collections::HashMap;
use windows::core::{w, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("SenuaTrafficLights");
/// Сообщение от системных событий (окно стало активным, сдвинулось и т.п.).
pub const WM_TRAFFIC: u32 = WM_APP + 20;

const D: f32 = 12.0; // диаметр кружка (как в macOS)
const GAP: f32 = 8.0; // расстояние между кружками
const PAD: f32 = 4.0; // запас вокруг, чтобы мышь «цеплялась» чуть шире
const LEFT: f32 = 9.0; // отступ от левого края окна

thread_local! {
    static OVERLAY: std::cell::Cell<HWND> = const { std::cell::Cell::new(HWND(std::ptr::null_mut())) };
}

#[derive(Clone, Copy)]
struct WinInfo {
    /// Центр кнопок по высоте — от верхнего видимого края окна, в пикселях.
    rel_cy: f32,
    /// Шапку рисует Windows (её кнопки мы можем спрятать).
    standard: bool,
    can_min: bool,
    can_max: bool,
    /// Окно нельзя трогать (например, запущено от администратора).
    skip: bool,
}

pub struct Traffic {
    hwnd: HWND,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    memdc: HDC,
    dib: HBITMAP,
    dib_size: (i32, i32),
    cfg: WindowsCfg,
    s: f32,
    target: Option<HWND>,
    info: HashMap<isize, WinInfo>,
    stripped: Vec<isize>,
    fg_hook: HWINEVENTHOOK,
    loc_hook: HWINEVENTHOOK,
    hover: bool,
    pressed: Option<usize>,
    tracking: bool,
}

pub fn register_class(proc_: WNDPROC) {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

fn stripped_file() -> std::path::PathBuf {
    Config::dir().join("mac_buttons_windows.txt")
}

/// Вернуть родные кнопки всем окнам из файла (после вылета или при выключении).
pub fn restore_from_file() {
    if let Ok(text) = std::fs::read_to_string(stripped_file()) {
        for h in text.lines().filter_map(|l| l.trim().parse::<isize>().ok()) {
            let hwnd = HWND(h as *mut _);
            unsafe {
                if IsWindow(hwnd).as_bool() {
                    set_sysmenu(hwnd, true);
                }
            }
        }
    }
    let _ = std::fs::remove_file(stripped_file());
}

/// Включить/выключить системное меню окна (вместе с ним появляются/исчезают кнопки шапки).
fn set_sysmenu(h: HWND, on: bool) -> bool {
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let bit = WS_SYSMENU.0 as isize;
        let new = if on { style | bit } else { style & !bit };
        if new == style {
            return true;
        }
        SetLastError(WIN32_ERROR(0));
        SetWindowLongPtrW(h, GWL_STYLE, new);
        let _ = SetWindowPos(
            h,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_NOOWNERZORDER
                | SWP_FRAMECHANGED,
        );
        GetWindowLongPtrW(h, GWL_STYLE) == new
    }
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn exe_name(h: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(p);
        if !ok {
            return String::new();
        }
        let full = from_wide(&buf[..len as usize]);
        full.rsplit('\\').next().unwrap_or("").to_lowercase()
    }
}

fn visible_rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut r);
        }
    }
    r
}

fn is_cloaked(h: HWND) -> bool {
    let mut c = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut _ as *mut _, 4);
    }
    c != 0
}

/// Окно на весь экран без рамки (игра, видео) — кнопки не нужны.
fn is_fullscreen(h: HWND, r: &RECT) -> bool {
    unsafe {
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let m = mi.rcMonitor;
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        r.left <= m.left
            && r.top <= m.top
            && r.right >= m.right
            && r.bottom >= m.bottom
            && style & WS_CAPTION.0 != WS_CAPTION.0
    }
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Нас интересуют только сами окна, не курсор и не элементы внутри них.
    if id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    let ov = OVERLAY.with(|c| c.get());
    if !ov.is_invalid() {
        let _ = PostMessageW(
            ov,
            WM_TRAFFIC,
            WPARAM(event as usize),
            LPARAM(hwnd.0 as isize),
        );
    }
}

impl Traffic {
    pub fn new(gfx: &Gfx, cfg: &WindowsCfg) -> Result<Self> {
        unsafe {
            let inst = GetModuleHandleW(None)?;
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS,
                w!("Senua buttons"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                inst,
                None,
            )?;
            OVERLAY.with(|c| c.set(hwnd));
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = gfx.d2d.CreateDCRenderTarget(&props)?;
            let brush = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let fg_hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            let mut t = Self {
                hwnd,
                rt,
                brush,
                memdc: CreateCompatibleDC(None),
                dib: HBITMAP::default(),
                dib_size: (0, 0),
                cfg: cfg.clone(),
                s: 1.0,
                target: None,
                info: HashMap::new(),
                stripped: Vec::new(),
                fg_hook,
                loc_hook: HWINEVENTHOOK::default(),
                hover: false,
                pressed: None,
                tracking: false,
            };
            t.set_target(GetForegroundWindow());
            Ok(t)
        }
    }

    // ------------------------------------------------------------ выбор окна

    fn eligible(&self, h: HWND) -> bool {
        unsafe {
            if h.is_invalid() || !IsWindowVisible(h).as_bool() || is_cloaked(h) {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() {
                return false;
            }
            let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
            if style & WS_CHILD.0 != 0 {
                return false;
            }
            const SHELL: [&str; 9] = [
                "Progman",
                "WorkerW",
                "Shell_TrayWnd",
                "Shell_SecondaryTrayWnd",
                "Windows.UI.Core.CoreWindow",
                "ApplicationFrameWindow",
                "XamlExplorerHostIslandWindow",
                "TopLevelWindowForOverflowXamlIsland",
                "#32768",
            ];
            if SHELL.contains(&class_name(h).as_str()) {
                return false;
            }
            if !self.cfg.exclude.is_empty() {
                let exe = exe_name(h);
                if self.cfg.exclude.iter().any(|e| e.to_lowercase() == exe) {
                    return false;
                }
            }
            true
        }
    }

    fn analyze(&self, h: HWND) -> WinInfo {
        unsafe {
            let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
            let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
            let s = GetDpiForWindow(h).max(96) as f32 / 96.0;
            let mut info = WinInfo {
                rel_cy: 15.0 * s,
                standard: false,
                can_min: style & WS_MINIMIZEBOX.0 != 0,
                can_max: style & WS_MAXIMIZEBOX.0 != 0,
                skip: false,
            };
            // Где Windows рисует свои кнопки — значит, шапка стандартная.
            let mut btn = RECT::default();
            let got = DwmGetWindowAttribute(
                h,
                DWMWA_CAPTION_BUTTON_BOUNDS,
                &mut btn as *mut _ as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            if has_caption
                && style & WS_SYSMENU.0 != 0
                && got
                && btn.right > btn.left
                && btn.bottom > btn.top
            {
                let mut wr = RECT::default();
                let _ = GetWindowRect(h, &mut wr);
                let vis = visible_rect(h);
                let center = wr.top as f32 + (btn.top + btn.bottom) as f32 / 2.0;
                info.rel_cy = (center - vis.top as f32).clamp(8.0 * s, 40.0 * s);
                info.standard = true;
            } else if !has_caption {
                // Без шапки вообще (например, своё оформление) — у таких окон тоже часто есть кнопки,
                // но только если пользователь разрешил кружки поверх «своих» шапок.
                info.skip = !self.cfg.on_custom_titlebars;
            }
            info
        }
    }

    fn set_target(&mut self, h: HWND) {
        unsafe {
            if !self.loc_hook.is_invalid() {
                let _ = UnhookWinEvent(self.loc_hook);
                self.loc_hook = HWINEVENTHOOK::default();
            }
        }
        self.target = None;
        if !self.eligible(h) {
            self.hide();
            return;
        }
        let key = h.0 as isize;
        let mut info = match self.info.get(&key) {
            Some(i) => *i,
            None => {
                let i = self.analyze(h);
                self.info.insert(key, i);
                i
            }
        };
        if info.skip || (!info.standard && !self.cfg.on_custom_titlebars) {
            self.hide();
            return;
        }
        if info.standard && !self.stripped.contains(&key) {
            if set_sysmenu(h, false) {
                self.stripped.push(key);
                self.save_stripped();
            } else {
                // Не дали поменять (окно от администратора) — оставляем родные кнопки.
                info.skip = true;
                self.info.insert(key, info);
                self.hide();
                return;
            }
        }
        self.target = Some(h);
        unsafe {
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(h, Some(&mut pid));
            self.loc_hook = SetWinEventHook(
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(win_event),
                pid,
                tid,
                WINEVENT_OUTOFCONTEXT,
            );
        }
        self.reposition();
    }

    fn save_stripped(&mut self) {
        // Заодно забываем окна, которых уже нет.
        self.stripped
            .retain(|&h| unsafe { IsWindow(HWND(h as *mut _)).as_bool() });
        self.info
            .retain(|&h, _| unsafe { IsWindow(HWND(h as *mut _)).as_bool() });
        let text: String = self.stripped.iter().map(|h| format!("{h}\n")).collect();
        let _ = std::fs::create_dir_all(Config::dir());
        let _ = std::fs::write(stripped_file(), text);
    }

    // ------------------------------------------------------------ события

    pub fn on_event(&mut self, wp: WPARAM, lp: LPARAM) {
        let event = wp.0 as u32;
        let h = HWND(lp.0 as *mut _);
        match event {
            EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZEEND => {
                if Some(h) != self.target {
                    self.set_target(h);
                } else {
                    self.reposition();
                }
            }
            _ if Some(h) == self.target => match event {
                EVENT_OBJECT_DESTROY => {
                    self.set_target(HWND::default());
                    self.save_stripped();
                }
                _ => self.reposition(),
            },
            _ => {}
        }
    }

    fn hide(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.hover = false;
        self.pressed = None;
    }

    fn reposition(&mut self) {
        let Some(h) = self.target else {
            return self.hide();
        };
        let info = self.info.get(&(h.0 as isize)).copied();
        unsafe {
            if !IsWindow(h).as_bool()
                || !IsWindowVisible(h).as_bool()
                || IsIconic(h).as_bool()
                || is_cloaked(h)
            {
                return self.hide();
            }
            let Some(info) = info else { return self.hide() };
            let r = visible_rect(h);
            if is_fullscreen(h, &r) {
                return self.hide();
            }
            let s = GetDpiForWindow(h).max(96) as f32 / 96.0;
            let need_render = (s - self.s).abs() > 0.01 || !IsWindowVisible(self.hwnd).as_bool();
            self.s = s;
            let (w, hh) = self.size();
            let x = r.left + ((LEFT - PAD) * s).round() as i32;
            let y = r.top + (info.rel_cy - hh as f32 / 2.0).round() as i32;
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                w,
                hh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if need_render {
                self.render();
            }
        }
    }

    fn size(&self) -> (i32, i32) {
        let s = self.s;
        (
            ((PAD * 2.0 + D * 3.0 + GAP * 2.0) * s).ceil() as i32,
            ((PAD * 2.0 + D) * s).ceil() as i32,
        )
    }

    // ------------------------------------------------------------ мышь

    fn hit(&self, l: LPARAM) -> Option<usize> {
        let (x, y) = mouse_xy(l);
        let s = self.s;
        let cy = (PAD + D / 2.0) * s;
        (0..3).find(|&i| {
            let cx = (PAD + D / 2.0 + i as f32 * (D + GAP)) * s;
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            // Чуть шире самого кружка — чтобы легко попадать.
            dx.abs() <= (D / 2.0 + GAP / 2.0) * s && dy.abs() <= (D / 2.0 + PAD) * s
        })
    }

    pub fn on_mouse_move(&mut self) {
        if !self.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking = true;
        }
        if !self.hover {
            self.hover = true;
            self.render();
        }
    }

    pub fn on_mouse_leave(&mut self) {
        self.tracking = false;
        self.hover = false;
        self.pressed = None;
        self.render();
    }

    pub fn on_button_down(&mut self, l: LPARAM) {
        self.pressed = self.hit(l);
        self.render();
    }

    pub fn on_click(&mut self, l: LPARAM) {
        let hit = self.hit(l);
        let pressed = self.pressed.take();
        self.render();
        let (Some(i), Some(h)) = (hit.filter(|&i| Some(i) == pressed), self.target) else {
            return;
        };
        let info = self.info.get(&(h.0 as isize)).copied();
        unsafe {
            match i {
                0 => {
                    let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                1 if info.is_some_and(|i| i.can_min) => {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                }
                2 if info.is_some_and(|i| i.can_max) => {
                    let cmd = if IsZoomed(h).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    };
                    let _ = ShowWindowAsync(h, cmd);
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ рисование

    fn render(&mut self) {
        let (w, h) = self.size();
        unsafe {
            if self.dib_size != (w, h) || self.dib.is_invalid() {
                if !self.dib.is_invalid() {
                    let _ = DeleteObject(self.dib);
                }
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                self.dib = CreateDIBSection(self.memdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                    .unwrap_or_default();
                SelectObject(self.memdc, self.dib);
                self.dib_size = (w, h);
            }
            if self
                .rt
                .BindDC(
                    self.memdc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    },
                )
                .is_err()
            {
                return;
            }
            self.rt.BeginDraw();
            self.rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
            self.draw();
            let _ = self.rt.EndDraw(None, None);

            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT {
                    x: r.left,
                    y: r.top,
                }),
                Some(&SIZE { cx: w, cy: h }),
                self.memdc,
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn draw(&self) {
        let s = self.s;
        let info = self
            .target
            .and_then(|h| self.info.get(&(h.0 as isize)).copied());
        let can_min = info.is_some_and(|i| i.can_min);
        let can_max = info.is_some_and(|i| i.can_max);
        // Цвета macOS: красный, жёлтый, зелёный.
        let colors = [
            ((255, 95, 87), (226, 70, 63), true),
            ((254, 188, 46), (223, 158, 35), can_min),
            ((40, 200, 64), (29, 168, 48), can_max),
        ];
        let r = D / 2.0 * s;
        let cy = (PAD + D / 2.0) * s;
        unsafe {
            for (i, (fill, edge, enabled)) in colors.iter().enumerate() {
                let cx = (PAD + D / 2.0 + i as f32 * (D + GAP)) * s;
                let ell = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                };
                let (f, e) = if *enabled {
                    (
                        rgba(fill.0, fill.1, fill.2, 1.0),
                        rgba(edge.0, edge.1, edge.2, 1.0),
                    )
                } else {
                    (rgba(128, 128, 128, 0.55), rgba(100, 100, 100, 0.6))
                };
                self.brush.SetColor(&f);
                self.rt.FillEllipse(&ell, &self.brush);
                if self.pressed == Some(i) && *enabled {
                    self.brush.SetColor(&rgba(0, 0, 0, 0.22));
                    self.rt.FillEllipse(&ell, &self.brush);
                }
                self.brush.SetColor(&e);
                let edge_ell = D2D1_ELLIPSE {
                    point: ell.point,
                    radiusX: r - 0.25 * s,
                    radiusY: r - 0.25 * s,
                };
                self.rt.DrawEllipse(&edge_ell, &self.brush, 0.5 * s, None);

                // Значки внутри появляются при наведении — как в macOS.
                if self.hover && *enabled {
                    self.brush.SetColor(&rgba(0, 0, 0, 0.55));
                    let k = 2.6 * s;
                    let pw = 1.15 * s;
                    let p = |x: f32, y: f32| D2D_POINT_2F {
                        x: cx + x,
                        y: cy + y,
                    };
                    match i {
                        0 => {
                            self.rt.DrawLine(p(-k, -k), p(k, k), &self.brush, pw, None);
                            self.rt.DrawLine(p(-k, k), p(k, -k), &self.brush, pw, None);
                        }
                        1 => self.rt.DrawLine(
                            p(-k - 0.6 * s, 0.0),
                            p(k + 0.6 * s, 0.0),
                            &self.brush,
                            pw,
                            None,
                        ),
                        _ => self.draw_fullscreen_glyph(cx, cy, s),
                    }
                }
            }
        }
    }

    /// Две стрелки-треугольника, как у зелёной кнопки в macOS.
    fn draw_fullscreen_glyph(&self, cx: f32, cy: f32, s: f32) {
        let gfx = crate::gfx::get();
        let a = 3.1 * s;
        let tris = [
            [(-a, -a), (a * 0.45, -a), (-a, a * 0.45)],
            [(a, a), (-a * 0.45, a), (a, -a * 0.45)],
        ];
        unsafe {
            for t in tris {
                let Ok(geo) = gfx.d2d.CreatePathGeometry() else {
                    return;
                };
                let Ok(sink) = geo.Open() else { return };
                sink.BeginFigure(
                    D2D_POINT_2F {
                        x: cx + t[0].0,
                        y: cy + t[0].1,
                    },
                    D2D1_FIGURE_BEGIN_FILLED,
                );
                sink.AddLine(D2D_POINT_2F {
                    x: cx + t[1].0,
                    y: cy + t[1].1,
                });
                sink.AddLine(D2D_POINT_2F {
                    x: cx + t[2].0,
                    y: cy + t[2].1,
                });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                self.rt.FillGeometry(&geo, &self.brush, None);
            }
        }
    }
}

impl Drop for Traffic {
    fn drop(&mut self) {
        unsafe {
            if !self.loc_hook.is_invalid() {
                let _ = UnhookWinEvent(self.loc_hook);
            }
            if !self.fg_hook.is_invalid() {
                let _ = UnhookWinEvent(self.fg_hook);
            }
            for &h in &self.stripped {
                let hwnd = HWND(h as *mut _);
                if IsWindow(hwnd).as_bool() {
                    set_sysmenu(hwnd, true);
                }
            }
            let _ = std::fs::remove_file(stripped_file());
            OVERLAY.with(|c| c.set(HWND::default()));
            let _ = DestroyWindow(self.hwnd);
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib);
            }
            let _ = DeleteDC(self.memdc);
        }
    }
}
