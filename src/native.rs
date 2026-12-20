//! Работа с родной панелью задач Windows: спрятать и гарантированно вернуть.
//!
//! Перед тем как спрятать, запоминаем её состояние в файл. Если Senua вылетит,
//! при следующем запуске (или выходе) всё вернётся как было.

use crate::config::Config;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ABS_AUTOHIDE_: u32 = 1;
const ABS_ALWAYSONTOP_: u32 = 2;

fn backup_path() -> std::path::PathBuf {
    Config::dir().join("native_taskbar_state.txt")
}

/// Все окна родной панели: основная + на других мониторах.
pub fn tray_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            if !h.is_invalid() {
                out.push(h);
            }
        }
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            let mut buf = [0u16; 64];
            let n = GetClassNameW(h, &mut buf);
            if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == "Shell_SecondaryTrayWnd" {
                let v = &mut *(l.0 as *mut Vec<HWND>);
                v.push(h);
            }
            BOOL(1)
        }
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    }
}

fn get_state(tray: HWND) -> u32 {
    let mut abd = appbar_data(tray);
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

fn set_state(tray: HWND, state: u32) {
    let mut abd = appbar_data(tray);
    abd.lParam = LPARAM(state as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

/// Спрятать родную панель задач. Её место освобождается (режим автоскрытия).
pub fn hide() {
    let wins = tray_windows();
    let Some(&main) = wins.first() else { return };
    if !backup_path().exists() {
        let st = get_state(main);
        let _ = std::fs::create_dir_all(Config::dir());
        let _ = std::fs::write(backup_path(), st.to_string());
    }
    if get_state(main) & ABS_AUTOHIDE_ == 0 {
        set_state(main, ABS_AUTOHIDE_);
    }
    for h in wins {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Если Windows сама показала свою панель (бывает после нажатия Win) — спрятать снова.
pub fn keep_hidden() {
    for h in tray_windows() {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

/// Вернуть родную панель как было. Безопасно вызывать сколько угодно раз.
pub fn restore() {
    let wins = tray_windows();
    let Some(&main) = wins.first() else { return };
    if let Ok(text) = std::fs::read_to_string(backup_path()) {
        let st = text.trim().parse::<u32>().unwrap_or(ABS_ALWAYSONTOP_);
        set_state(main, st);
        let _ = std::fs::remove_file(backup_path());
    }
    for h in wins {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
}

/// Резервирует место у нижнего края экрана, чтобы развёрнутые окна не заходили под нашу панель.
pub struct AppBar {
    hwnd: HWND,
    registered: bool,
}

impl AppBar {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        let mut abd = appbar_data(hwnd);
        abd.uCallbackMessage = callback_msg;
        let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
        Self {
            hwnd,
            registered: ok,
        }
    }

    /// Зарезервировать `height` пикселей снизу монитора `mon` (0 — ничего не резервировать).
    pub fn reserve(&self, mon: RECT, height: i32) {
        if !self.registered {
            return;
        }
        let mut abd = appbar_data(self.hwnd);
        abd.uEdge = ABE_BOTTOM;
        abd.rc = RECT {
            left: mon.left,
            right: mon.right,
            top: mon.bottom - height,
            bottom: mon.bottom,
        };
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.top = abd.rc.bottom - height;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }
    }
}

impl Drop for AppBar {
    fn drop(&mut self) {
        if self.registered {
            let mut abd = appbar_data(self.hwnd);
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut abd);
            }
        }
    }
}
