//! Своя панель задач Senua.
//!
//! Устроена из двух окон:
//! * `backdrop` — подложка с системным размытием (стекло), обрезана по форме панели;
//! * `content`  — прозрачное «слоёное» окно поверх, в нём рисуем иконки через Direct2D.
//!   Над панелью у него есть запас по высоте, чтобы иконки могли увеличиваться и подпрыгивать.
//!
//! Перерисовка идёт только когда что-то изменилось; таймер анимации работает,
//! лишь пока какая-то пружина ещё движется.

pub mod apps;

use crate::anim::Spring;
use crate::config::{Align, Look, Marker, Shape, TaskbarCfg};
use crate::gfx::{rect, rgba, rrect, Gfx};
use crate::glass::{self, Blur};
use crate::native::AppBar;
use crate::util::{mouse_xy, utf16};
use apps::AppGroup;
use std::collections::HashMap;
use std::time::Instant;
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

const TIMER_ANIM: usize = 1;
const TIMER_CLOCK: usize = 2;
const TIMER_HIDE: usize = 3;
pub const WM_APPBAR: u32 = WM_APP + 10;
/// Начальная скорость «прыжка» иконки (точек в секунду).
const HOP: f32 = 260.0;

pub const CONTENT_CLASS: windows::core::PCWSTR = w!("SenuaTaskbar");
pub const BACKDROP_CLASS: windows::core::PCWSTR = w!("SenuaTaskbarBackdrop");

/// Что нужно сделать после события мыши. Выполняется вне блокировки состояния,
/// потому что меню и переключение окон запускают свои циклы сообщений.
pub enum Action {
    None,
    AppMenu(POINT),
    ItemMenu(String, POINT),
    Activate(HWND),
    Minimize(HWND),
    Launch(String),
    Keys(Vec<u16>),
}

#[derive(Clone, PartialEq, Debug)]
enum Kind {
    Start,
    App(String),
    Tray,
    More,
    Clock,
}

struct Item {
    kind: Kind,
    /// Центр по X в координатах окна content.
    cx: f32,
    w: f32,
    /// Участвует ли в увеличении «волной».
    magnify: bool,
    scale: Spring,
    hop: Spring,
}

#[derive(Default, Clone, Copy)]
struct Geo {
    /// Прямоугольник самой панели на экране.
    bar: RECT,
    /// Запас сверху для увеличения иконок.
    headroom: i32,
    radius: f32,
    margin_bottom: i32,
}

pub struct Taskbar {
    pub backdrop: HWND,
    pub content: HWND,
    appbar: Option<AppBar>,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    fmt_clock: IDWriteTextFormat,
    fmt_date: IDWriteTextFormat,
    fmt_glyph: IDWriteTextFormat,
    memdc: HDC,
    dib: HBITMAP,
    dib_size: (i32, i32),
    cfg: TaskbarCfg,
    s: f32,
    mon: RECT,
    geo: Geo,
    groups: Vec<AppGroup>,
    items: Vec<Item>,
    icons: HashMap<String, Option<ID2D1Bitmap>>,
    icon_px: i32,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    hide: Spring,
    last_tick: Instant,
    animating: bool,
    fullscreen: bool,
    foreground: HWND,
    pressed: Option<usize>,
}

pub fn register_classes(content_proc: WNDPROC, backdrop_proc: WNDPROC) {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: content_proc,
            hInstance: inst.into(),
            lpszClassName: CONTENT_CLASS,
            hCursor: cursor,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let wc2 = WNDCLASSW {
            lpfnWndProc: backdrop_proc,
            hInstance: inst.into(),
            lpszClassName: BACKDROP_CLASS,
            hCursor: cursor,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc2);
    }
}

fn primary_monitor() -> (RECT, f32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut info);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (info.rcMonitor, dx as f32 / 96.0)
    }
}

impl Taskbar {
    pub fn new(gfx: &Gfx, cfg: &TaskbarCfg) -> Result<Self> {
        let (mon, s) = primary_monitor();
        unsafe {
            let inst = GetModuleHandleW(None)?;
            let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
            let backdrop = CreateWindowExW(
                ex,
                BACKDROP_CLASS,
                w!("Senua backdrop"),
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
            let content = CreateWindowExW(
                ex | WS_EX_LAYERED,
                CONTENT_CLASS,
                w!("Senua"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                backdrop,
                None,
                inst,
                None,
            )?;

            let props = D2D1_RENDER_TARGET_PROPERTIES {
                // Программный рендер: не держит в памяти устройство видеокарты — для панели этого хватает с запасом.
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
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let fmt_clock = gfx.text_format(
                w!("Segoe UI Variable Text"),
                12.5 * s,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            )?;
            let fmt_date = gfx.text_format(
                w!("Segoe UI Variable Text"),
                11.0 * s,
                DWRITE_FONT_WEIGHT_NORMAL,
            )?;
            let fmt_glyph = gfx.text_format(gfx.icon_font, 15.0 * s, DWRITE_FONT_WEIGHT_NORMAL)?;
            let memdc = CreateCompatibleDC(None);

            let mut tb = Self {
                backdrop,
                content,
                appbar: None,
                rt,
                brush,
                fmt_clock,
                fmt_date,
                fmt_glyph,
                memdc,
                dib: HBITMAP::default(),
                dib_size: (0, 0),
                cfg: cfg.clone(),
                s,
                mon,
                geo: Geo::default(),
                groups: Vec::new(),
                items: Vec::new(),
                icons: HashMap::new(),
                icon_px: 32,
                mouse: None,
                tracking: false,
                hide: Spring::new(0.0, 260.0, 1.0),
                last_tick: Instant::now(),
                animating: false,
                fullscreen: false,
                foreground: GetForegroundWindow(),
                pressed: None,
            };
            tb.icon_px =
                ((cfg.icon_size as f32) * s * (cfg.magnify_percent as f32 / 100.0)).ceil() as i32;
            tb.groups = apps::collect(&cfg.pinned);
            tb.relayout();
            tb.apply_glass();
            tb.appbar = Some(AppBar::new(content, WM_APPBAR));
            tb.reserve_space();

            if cfg.look != Look::Clear {
                let _ = ShowWindow(backdrop, SW_SHOWNOACTIVATE);
            }
            let _ = ShowWindow(content, SW_SHOWNOACTIVATE);
            tb.render();
            tb.arm_clock();
            if cfg.autohide {
                SetTimer(content, TIMER_HIDE, 1500, None);
            }
            Ok(tb)
        }
    }

    // ---------------------------------------------------------------- геометрия

    fn slot(&self) -> f32 {
        let icon = self.cfg.icon_size as f32 * self.s;
        icon + 12.0 * self.s
    }

    fn rebuild_items(&mut self) {
        let mut old: Vec<Item> = std::mem::take(&mut self.items);
        let mut take = |k: &Kind| -> (Spring, Spring) {
            if let Some(pos) = old.iter().position(|i| &i.kind == k) {
                let it = old.remove(pos);
                (it.scale, it.hop)
            } else {
                (Spring::new(1.0, 420.0, 0.82), Spring::new(0.0, 300.0, 0.32))
            }
        };
        let slot = self.slot();
        let s = self.s;
        let mut items = Vec::new();
        let mut push = |kind: Kind, w: f32, magnify: bool, items: &mut Vec<Item>| {
            let (scale, hop) = take(&kind);
            items.push(Item {
                kind,
                cx: 0.0,
                w,
                magnify,
                scale,
                hop,
            });
        };
        if self.cfg.show_start {
            push(Kind::Start, slot, true, &mut items);
        }
        for g in &self.groups {
            push(Kind::App(g.key.clone()), slot, true, &mut items);
        }
        push(Kind::More, 30.0 * s, false, &mut items);
        if self.cfg.show_tray {
            push(Kind::Tray, 62.0 * s, false, &mut items);
        }
        if self.cfg.show_clock {
            push(
                Kind::Clock,
                if self.cfg.show_date { 78.0 } else { 54.0 } * s,
                false,
                &mut items,
            );
        }
        self.items = items;
    }

    /// Пересчитать размеры и положение панели и всех элементов.
    pub fn relayout(&mut self) {
        self.rebuild_items();
        let s = self.s;
        let c = &self.cfg;
        let h = (c.height as f32 * s).round() as i32;
        let icon = c.icon_size as f32 * s;
        let mag = if c.magnify {
            c.magnify_percent as f32 / 100.0
        } else {
            1.0
        };
        let headroom = (icon * (mag - 1.0) + 14.0 * s).ceil() as i32;
        let pad = 10.0 * s;
        let divider = 14.0 * s;

        let left_w: f32 = self.items.iter().filter(|i| i.magnify).map(|i| i.w).sum();
        let right_w: f32 = self.items.iter().filter(|i| !i.magnify).map(|i| i.w).sum();
        let mon_w = (self.mon.right - self.mon.left) as f32;

        let (side, margin_b, radius) = match c.shape {
            Shape::Regular => (0.0, 0, 0.0),
            Shape::Floating => (8.0 * s, (8.0 * s) as i32, 0.32 * h as f32),
            Shape::Island => (0.0, (8.0 * s) as i32, h as f32 / 2.0),
            Shape::Dock => (0.0, (8.0 * s) as i32, (0.40 * h as f32).min(22.0 * s)),
        };
        let compact = matches!(c.shape, Shape::Island | Shape::Dock);
        let bar_w = if compact {
            pad + left_w + divider + right_w + pad
        } else {
            mon_w - 2.0 * side
        };
        let bar_w = bar_w.min(mon_w).round() as i32;
        let bar_left = if compact {
            self.mon.left + ((mon_w as i32 - bar_w) / 2)
        } else {
            self.mon.left + side as i32
        };
        let bar_bottom = self.mon.bottom - margin_b;
        let bar = RECT {
            left: bar_left,
            top: bar_bottom - h,
            right: bar_left + bar_w,
            bottom: bar_bottom,
        };
        self.geo = Geo {
            bar,
            headroom,
            radius,
            margin_bottom: margin_b,
        };

        // Расставить элементы.
        let bw = bar_w as f32;
        let mut x = if compact {
            pad
        } else {
            match c.align {
                Align::Center => ((bw - left_w) / 2.0)
                    .min(bw - right_w - pad - left_w)
                    .max(pad),
                Align::Left => pad,
            }
        };
        for it in self.items.iter_mut().filter(|i| i.magnify) {
            it.cx = x + it.w / 2.0;
            x += it.w;
        }
        let mut x = if compact {
            pad + left_w + divider
        } else {
            bw - pad - right_w
        };
        for it in self.items.iter_mut().filter(|i| !i.magnify) {
            it.cx = x + it.w / 2.0;
            x += it.w;
        }
        self.place_windows();
    }

    fn hidden_offset(&self) -> i32 {
        let h = self.geo.bar.bottom - self.geo.bar.top;
        let keep = (3.0 * self.s).max(2.0) as i32;
        ((h + self.geo.margin_bottom - keep) as f32 * self.hide.value).round() as i32
    }

    fn content_rect(&self) -> RECT {
        let b = self.geo.bar;
        let off = self.hidden_offset();
        RECT {
            left: b.left,
            top: b.top - self.geo.headroom + off,
            right: b.right,
            bottom: b.bottom + off,
        }
    }

    fn place_windows(&mut self) {
        let b = self.geo.bar;
        let off = self.hidden_offset();
        unsafe {
            let _ = SetWindowPos(
                self.backdrop,
                HWND_TOPMOST,
                b.left,
                b.top + off,
                b.right - b.left,
                b.bottom - b.top,
                SWP_NOACTIVATE,
            );
        }
    }

    fn apply_glass(&self) {
        let b = self.geo.bar;
        let (w, h) = (b.right - b.left, b.bottom - b.top);
        unsafe {
            if self.geo.radius > 0.5 {
                let d = (self.geo.radius * 2.0).round() as i32;
                let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
                SetWindowRgn(self.backdrop, rgn, true);
            } else {
                SetWindowRgn(self.backdrop, HRGN::default(), true);
            }
        }
        glass::extend_frame(self.backdrop);
        match self.cfg.look {
            Look::Clear => unsafe {
                let _ = ShowWindow(self.backdrop, SW_HIDE);
            },
            Look::Windows => glass::set_blur(self.backdrop, Blur::Acrylic, 0xB0201F1F),
            _ => glass::set_blur(self.backdrop, Blur::Plain, 0),
        }
    }

    fn reserve_space(&self) {
        if let Some(ab) = &self.appbar {
            let h = if self.cfg.autohide {
                0
            } else {
                self.geo.bar.bottom - self.geo.bar.top + self.geo.margin_bottom
            };
            ab.reserve(self.mon, h);
        }
    }

    // ---------------------------------------------------------------- данные

    /// Обновить список приложений (вызывается по событиям Windows и раз в несколько секунд).
    pub fn refresh_apps(&mut self) {
        let groups = apps::collect(&self.cfg.pinned);
        let changed = groups.len() != self.groups.len()
            || groups
                .iter()
                .zip(&self.groups)
                .any(|(a, b)| a.key != b.key || a.windows != b.windows);
        let fg = unsafe { GetForegroundWindow() };
        let fg_changed = fg != self.foreground;
        self.foreground = fg;
        if changed {
            // Новое приложение — пусть подпрыгнет, как в доке.
            let new_keys: Vec<String> = groups
                .iter()
                .filter(|g| !g.windows.is_empty())
                .filter(|g| {
                    !self
                        .groups
                        .iter()
                        .any(|o| o.key == g.key && !o.windows.is_empty())
                })
                .map(|g| g.key.clone())
                .collect();
            self.groups = groups;
            let was_shape = (self.geo.bar.right - self.geo.bar.left, self.geo.bar.left);
            self.relayout();
            if (self.geo.bar.right - self.geo.bar.left, self.geo.bar.left) != was_shape {
                self.apply_glass();
            }
            for it in &mut self.items {
                if let Kind::App(k) = &it.kind {
                    if new_keys.contains(k) {
                        it.hop.kick(-HOP * self.s);
                    }
                }
            }
            self.start_anim();
        }
        if changed || fg_changed {
            self.render();
        }
    }

    pub fn set_fullscreen(&mut self, on: bool) {
        if on == self.fullscreen {
            return;
        }
        self.fullscreen = on;
        unsafe {
            let cmd = if on { SW_HIDE } else { SW_SHOWNOACTIVATE };
            if self.cfg.look != Look::Clear {
                let _ = ShowWindow(self.backdrop, cmd);
            }
            let _ = ShowWindow(self.content, cmd);
        }
    }

    pub fn on_appbar(&mut self, wparam: WPARAM, lparam: LPARAM) {
        match wparam.0 as u32 {
            // ABN_POSCHANGED не обрабатываем: повторный ABM_SETPOS может зациклиться.
            windows::Win32::UI::Shell::ABN_FULLSCREENAPP => self.set_fullscreen(lparam.0 != 0),
            _ => {}
        }
    }

    // ---------------------------------------------------------------- анимация

    fn start_anim(&mut self) {
        if !self.animating {
            self.animating = true;
            self.last_tick = Instant::now();
            unsafe {
                SetTimer(self.content, TIMER_ANIM, 16, None);
            }
        }
    }

    fn update_targets(&mut self) {
        let mag = if self.cfg.magnify {
            self.cfg.magnify_percent as f32 / 100.0
        } else {
            1.0
        };
        let slot = self.slot();
        let top_limit = self.geo.headroom as f32 - (mag - 1.0) * self.cfg.icon_size as f32 * self.s;
        let mouse = self.mouse.filter(|&(_, y)| y >= top_limit);
        for (i, it) in self.items.iter_mut().enumerate() {
            let mut t = 1.0;
            if it.magnify {
                if let Some((mx, _)) = mouse {
                    let d = (it.cx - mx).abs() / slot;
                    // Плавная «волна»: ближние иконки растут сильнее.
                    t = 1.0 + (mag - 1.0) * (-(d * d) / (2.0 * 0.85 * 0.85)).exp();
                }
                if self.pressed == Some(i) {
                    t *= 0.9;
                }
            }
            it.scale.set(t);
        }
        self.start_anim();
    }

    pub fn on_timer(&mut self, id: usize) {
        unsafe {
            match id {
                TIMER_ANIM => {
                    let now = Instant::now();
                    let dt = (now - self.last_tick).as_secs_f32();
                    self.last_tick = now;
                    let mut busy = false;
                    for it in &mut self.items {
                        it.scale.step(dt);
                        it.hop.step(dt);
                        busy |= !it.scale.settled() || !it.hop.settled();
                    }
                    let was_off = self.hidden_offset();
                    self.hide.step(dt);
                    busy |= !self.hide.settled();
                    if self.hidden_offset() != was_off {
                        self.place_windows();
                    }
                    self.render();
                    if !busy {
                        let _ = KillTimer(self.content, TIMER_ANIM);
                        self.animating = false;
                    }
                }
                TIMER_CLOCK => {
                    self.render();
                    self.arm_clock();
                }
                TIMER_HIDE => {
                    let _ = KillTimer(self.content, TIMER_HIDE);
                    if self.cfg.autohide && self.mouse.is_none() {
                        self.hide.set(1.0);
                        self.start_anim();
                    }
                }
                _ => {}
            }
        }
    }

    fn arm_clock(&self) {
        unsafe {
            let t = GetLocalTime();
            let ms = (60 - t.wSecond as u32) * 1000 - t.wMilliseconds as u32 + 30;
            SetTimer(self.content, TIMER_CLOCK, ms, None);
        }
    }

    // ---------------------------------------------------------------- мышь

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let icon = self.cfg.icon_size as f32 * self.s;
        self.items.iter().position(|it| {
            let grow = if it.magnify {
                icon * (it.scale.value - 1.0)
            } else {
                0.0
            };
            (x - it.cx).abs() <= it.w / 2.0 && y >= self.geo.headroom as f32 - grow
        })
    }

    pub fn on_mouse_move(&mut self, l: LPARAM) {
        let (x, y) = mouse_xy(l);
        self.mouse = Some((x as f32, y as f32));
        if !self.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.content,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking = true;
        }
        if self.cfg.autohide {
            unsafe {
                let _ = KillTimer(self.content, TIMER_HIDE);
            }
            self.hide.set(0.0);
        }
        self.update_targets();
    }

    pub fn on_mouse_leave(&mut self) {
        self.mouse = None;
        self.tracking = false;
        self.pressed = None;
        if self.cfg.autohide {
            unsafe {
                SetTimer(self.content, TIMER_HIDE, 700, None);
            }
        }
        self.update_targets();
    }

    pub fn on_button_down(&mut self, l: LPARAM) {
        let (x, y) = mouse_xy(l);
        self.pressed = self.hit(x as f32, y as f32);
        self.update_targets();
    }

    fn screen_point(&self, l: LPARAM) -> POINT {
        let (x, y) = mouse_xy(l);
        let r = self.content_rect();
        POINT {
            x: r.left + x,
            y: r.top + y,
        }
    }

    pub fn on_click(&mut self, l: LPARAM) -> Action {
        let (x, y) = mouse_xy(l);
        let hit = self.hit(x as f32, y as f32);
        let was_pressed = self.pressed.take();
        self.update_targets();
        let Some(i) = hit.filter(|&i| Some(i) == was_pressed) else {
            return Action::None;
        };
        let pt = self.screen_point(l);
        match self.items[i].kind.clone() {
            Kind::Start => Action::Keys(vec![0x5B]), // Win
            Kind::Tray => Action::Keys(vec![0x5B, b'A' as u16]),
            Kind::Clock => Action::Keys(vec![0x5B, b'N' as u16]),
            Kind::More => Action::AppMenu(pt),
            Kind::App(key) => {
                let Some(g) = self.groups.iter().find(|g| g.key == key) else {
                    return Action::None;
                };
                if g.windows.is_empty() {
                    let exe = g.exe.clone();
                    self.items[i].hop.kick(-HOP * self.s);
                    self.start_anim();
                    return Action::Launch(exe);
                }
                let fg = unsafe { GetForegroundWindow() };
                match g.windows.iter().position(|&h| h == fg) {
                    Some(pos) if g.windows.len() > 1 => {
                        Action::Activate(g.windows[(pos + 1) % g.windows.len()])
                    }
                    Some(_) => Action::Minimize(fg),
                    None => Action::Activate(g.windows[0]),
                }
            }
        }
    }

    pub fn on_right_click(&mut self, l: LPARAM) -> Action {
        let (x, y) = mouse_xy(l);
        let pt = self.screen_point(l);
        match self
            .hit(x as f32, y as f32)
            .map(|i| self.items[i].kind.clone())
        {
            Some(Kind::App(key)) => Action::ItemMenu(key, pt),
            _ => Action::AppMenu(pt),
        }
    }

    pub fn on_middle_click(&mut self, l: LPARAM) -> Action {
        let (x, y) = mouse_xy(l);
        if let Some(i) = self.hit(x as f32, y as f32) {
            if let Kind::App(key) = &self.items[i].kind {
                if let Some(exe) = self
                    .groups
                    .iter()
                    .find(|g| &g.key == key)
                    .map(|g| g.exe.clone())
                {
                    self.items[i].hop.kick(-HOP * self.s);
                    self.start_anim();
                    return Action::Launch(exe);
                }
            }
        }
        Action::None
    }

    pub fn group(&self, key: &str) -> Option<&AppGroup> {
        self.groups.iter().find(|g| g.key == key)
    }

    // ---------------------------------------------------------------- рисование

    fn ensure_dib(&mut self, w: i32, h: i32) {
        if self.dib_size == (w, h) && !self.dib.is_invalid() {
            return;
        }
        unsafe {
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
    }

    pub fn render(&mut self) {
        let r = self.content_rect();
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return;
        }
        self.ensure_dib(w, h);
        unsafe {
            let bind = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            if self.rt.BindDC(self.memdc, &bind).is_err() {
                return;
            }
            self.rt.BeginDraw();
            self.rt.Clear(Some(&rgba(0, 0, 0, 0.0)));
            self.draw_background(w as f32);
            self.draw_items();
            if let Err(e) = self.rt.EndDraw(None, None) {
                if e.code() == D2DERR_RECREATE_TARGET {
                    self.icons.clear();
                }
            }
            let dst = POINT {
                x: r.left,
                y: r.top,
            };
            let size = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.content,
                None,
                Some(&dst),
                Some(&size),
                self.memdc,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn color(&self, c: D2D1_COLOR_F) {
        unsafe { self.brush.SetColor(&c) };
    }

    fn draw_background(&self, w: f32) {
        let s = self.s;
        let top = self.geo.headroom as f32;
        let bh = (self.geo.bar.bottom - self.geo.bar.top) as f32;
        let rad = self.geo.radius;
        let (ar, ag, ab) = glass::accent_rgb();
        let fill = match self.cfg.look {
            Look::Windows => rgba(20, 20, 22, 0.10),
            Look::Clear => rgba(0, 0, 0, 0.04),
            Look::Tinted => rgba(44, 46, 56, 0.28),
            Look::Smoky => rgba(14, 14, 16, 0.58),
            Look::Accent => rgba(ar, ag, ab, 0.42),
        };
        unsafe {
            let body = rrect(0.0, top, w, top + bh, rad);
            self.color(fill);
            self.rt.FillRoundedRectangle(&body, &self.brush);
            // Стеклянный блик по краю.
            let edge = if self.cfg.look == Look::Clear {
                0.10
            } else {
                0.16
            };
            self.color(rgba(255, 255, 255, edge));
            if rad > 0.5 {
                let inner = rrect(
                    0.5,
                    top + 0.5,
                    w - 0.5,
                    top + bh - 0.5,
                    (rad - 0.5).max(0.0),
                );
                self.rt.DrawRoundedRectangle(&inner, &self.brush, 1.0, None);
            } else {
                self.rt.FillRectangle(
                    &rect(0.0, top, w, top + 1.0_f32.max(s.floor())),
                    &self.brush,
                );
            }
            // Разделитель между приложениями и правой частью у компактных форм.
            if matches!(self.cfg.shape, Shape::Island | Shape::Dock) {
                if let Some(first_right) = self.items.iter().find(|i| !i.magnify) {
                    let x = first_right.cx - first_right.w / 2.0 - 7.0 * s;
                    self.color(rgba(255, 255, 255, 0.18));
                    self.rt.FillRectangle(
                        &rect(x, top + bh * 0.28, x + 1.0, top + bh * 0.72),
                        &self.brush,
                    );
                }
            }
        }
    }

    fn draw_items(&mut self) {
        let s = self.s;
        let icon = self.cfg.icon_size as f32 * s;
        let top = self.geo.headroom as f32;
        let bh = (self.geo.bar.bottom - self.geo.bar.top) as f32;
        let cy = top + bh / 2.0;
        let hover = self.mouse.and_then(|(x, y)| self.hit(x, y));

        // Подгрузить недостающие иконки (один раз на приложение).
        let missing: Vec<(String, String, Option<HWND>)> = self
            .groups
            .iter()
            .filter(|g| !self.icons.contains_key(&g.key))
            .map(|g| (g.key.clone(), g.exe.clone(), g.windows.first().copied()))
            .collect();
        for (key, exe, hwnd) in missing {
            let rt: ID2D1RenderTarget = windows::core::Interface::cast(&self.rt).unwrap();
            let bmp = apps::load_icon(crate::gfx::get(), &rt, &exe, hwnd, self.icon_px);
            self.icons.insert(key, bmp);
        }

        for (i, it) in self.items.iter().enumerate() {
            let size = icon * it.scale.value;
            let bottom = cy + icon / 2.0 + it.hop.value.min(0.0);
            let left = it.cx - size / 2.0;
            let tp = bottom - size;
            unsafe {
                if !it.magnify && hover == Some(i) {
                    self.color(rgba(255, 255, 255, 0.10));
                    let hr = rrect(
                        it.cx - it.w / 2.0 + 2.0 * s,
                        cy - bh * 0.36,
                        it.cx + it.w / 2.0 - 2.0 * s,
                        cy + bh * 0.36,
                        7.0 * s,
                    );
                    self.rt.FillRoundedRectangle(&hr, &self.brush);
                }
                match &it.kind {
                    Kind::Start => self.draw_start_logo(it.cx, tp + size / 2.0, size * 0.66),
                    Kind::App(key) => {
                        let dst = rect(left, tp, left + size, bottom);
                        match self.icons.get(key).and_then(|b| b.as_ref()) {
                            Some(bmp) => self.rt.DrawBitmap(
                                bmp,
                                Some(&dst),
                                1.0,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            ),
                            None => {
                                self.color(rgba(255, 255, 255, 0.28));
                                self.rt.FillRoundedRectangle(
                                    &rrect(left, tp, left + size, bottom, size * 0.22),
                                    &self.brush,
                                );
                            }
                        }
                        self.draw_marker(key, it.cx, top + bh - 4.0 * s);
                    }
                    Kind::More => {
                        self.color(rgba(255, 255, 255, 0.85));
                        for k in -1..=1 {
                            let e = D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: it.cx + k as f32 * 5.0 * s,
                                    y: cy,
                                },
                                radiusX: 1.6 * s,
                                radiusY: 1.6 * s,
                            };
                            self.rt.FillEllipse(&e, &self.brush);
                        }
                    }
                    Kind::Tray => {
                        self.color(rgba(255, 255, 255, 0.92));
                        let half = it.w / 2.0;
                        let wifi = utf16("\u{E701}");
                        let vol = utf16("\u{E767}");
                        let l = it.cx - half;
                        self.rt.DrawText(
                            &wifi,
                            &self.fmt_glyph,
                            &rect(l, top, l + half, top + bh),
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                        self.rt.DrawText(
                            &vol,
                            &self.fmt_glyph,
                            &rect(it.cx, top, it.cx + half, top + bh),
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    Kind::Clock => {
                        let t = GetLocalTime();
                        let time = utf16(&format!("{:02}:{:02}", t.wHour, t.wMinute));
                        let l = it.cx - it.w / 2.0;
                        let r = it.cx + it.w / 2.0;
                        self.color(rgba(255, 255, 255, 0.95));
                        if self.cfg.show_date {
                            let date = utf16(&format!("{:02}.{:02}.{}", t.wDay, t.wMonth, t.wYear));
                            self.rt.DrawText(
                                &time,
                                &self.fmt_clock,
                                &rect(l, cy - 17.0 * s, r, cy + 1.0 * s),
                                &self.brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                            self.color(rgba(255, 255, 255, 0.72));
                            self.rt.DrawText(
                                &date,
                                &self.fmt_date,
                                &rect(l, cy - 1.0 * s, r, cy + 16.0 * s),
                                &self.brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        } else {
                            self.rt.DrawText(
                                &time,
                                &self.fmt_clock,
                                &rect(l, top, r, top + bh),
                                &self.brush,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                }
            }
        }
    }

    fn draw_start_logo(&self, cx: f32, cy: f32, size: f32) {
        let gap = size * 0.09;
        let q = (size - gap) / 2.0;
        let l = cx - size / 2.0;
        let t = cy - size / 2.0;
        self.color(rgba(255, 255, 255, 0.95));
        for (dx, dy) in [
            (0.0, 0.0),
            (q + gap, 0.0),
            (0.0, q + gap),
            (q + gap, q + gap),
        ] {
            unsafe {
                self.rt.FillRoundedRectangle(
                    &rrect(l + dx, t + dy, l + dx + q, t + dy + q, q * 0.18),
                    &self.brush,
                );
            }
        }
    }

    /// Метка «приложение открыто» под иконкой; у активного — заметнее.
    fn draw_marker(&self, key: &str, cx: f32, y: f32) {
        let Some(g) = self.group(key) else { return };
        if g.windows.is_empty() || self.cfg.marker == Marker::None {
            return;
        }
        let active = g.windows.contains(&self.foreground);
        let s = self.s;
        self.color(rgba(255, 255, 255, if active { 0.95 } else { 0.55 }));
        let (w, h) = match self.cfg.marker {
            Marker::Dot => (if active { 12.0 } else { 4.0 }, 4.0),
            Marker::Bar => (if active { 20.0 } else { 12.0 }, 3.0),
            Marker::Line => (if active { 26.0 } else { 18.0 }, 2.0),
            Marker::None => return,
        };
        let (w, h) = (w * s, h * s);
        unsafe {
            self.rt.FillRoundedRectangle(
                &rrect(
                    cx - w / 2.0,
                    y - h / 2.0,
                    cx + w / 2.0,
                    y + h / 2.0,
                    h / 2.0,
                ),
                &self.brush,
            );
        }
    }
}

impl Drop for Taskbar {
    fn drop(&mut self) {
        self.appbar = None;
        unsafe {
            let _ = DestroyWindow(self.content);
            let _ = DestroyWindow(self.backdrop);
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib);
            }
            let _ = DeleteDC(self.memdc);
        }
    }
}
