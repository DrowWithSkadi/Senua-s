//! Системное стекло (размытие под окном) через DWM. Работает на Windows 10 и 11.

use std::ffi::c_void;
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmGetColorizationColor};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::MARGINS;

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    gradient: u32,
    anim: u32,
}

#[repr(C)]
struct CompAttrData {
    attr: u32,
    data: *mut c_void,
    size: usize,
}

type SetWca = unsafe extern "system" fn(HWND, *mut CompAttrData) -> BOOL;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Blur {
    /// Обычное гауссово размытие.
    Plain,
    /// «Акрил» Windows: размытие + шум + подсветка.
    Acrylic,
}

const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const WCA_ACCENT_POLICY: u32 = 19;

/// Включить размытие под окном. `tint` — цвет подкраски в формате 0xAABBGGRR (только для акрила).
pub fn set_blur(hwnd: HWND, blur: Blur, tint: u32) {
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        let Some(proc_) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else {
            return;
        };
        let func: SetWca = std::mem::transmute(proc_);
        let state = match blur {
            Blur::Plain => ACCENT_ENABLE_BLURBEHIND,
            Blur::Acrylic => ACCENT_ENABLE_ACRYLICBLURBEHIND,
        };
        // flags = 2: учитывать цвет gradient
        let mut policy = AccentPolicy {
            state,
            flags: 2,
            gradient: tint,
            anim: 0,
        };
        let mut data = CompAttrData {
            attr: WCA_ACCENT_POLICY,
            data: &mut policy as *mut _ as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = func(hwnd, &mut data);
    }
}

/// Делает фон окна прозрачным для DWM (чёрный = прозрачный), чтобы было видно только размытие.
pub fn extend_frame(hwnd: HWND) {
    unsafe {
        let m = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
    }
}

/// Акцентный цвет системы (r, g, b).
pub fn accent_rgb() -> (u8, u8, u8) {
    unsafe {
        let mut color = 0u32;
        let mut opaque = BOOL(0);
        if DwmGetColorizationColor(&mut color, &mut opaque).is_ok() {
            (
                ((color >> 16) & 0xff) as u8,
                ((color >> 8) & 0xff) as u8,
                (color & 0xff) as u8,
            )
        } else {
            (0, 120, 215)
        }
    }
}
