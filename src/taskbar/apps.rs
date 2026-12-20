//! Список открытых приложений и их иконки.

use crate::gfx::Gfx;
use crate::util::{from_wide, wide};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Одно приложение на панели (все его окна сгруппированы, как в macOS).
#[derive(Clone, Debug)]
pub struct AppGroup {
    /// Путь к exe в нижнем регистре — ключ группы.
    pub key: String,
    pub exe: String,
    /// Окна сверху вниз по Z-порядку.
    pub windows: Vec<HWND>,
    pub pinned: bool,
}

/// Собрать группы: сначала закреплённые (в их порядке), потом остальные открытые.
pub fn collect(pinned: &[String]) -> Vec<AppGroup> {
    let mut groups: Vec<AppGroup> = pinned
        .iter()
        .map(|p| AppGroup {
            key: p.to_lowercase(),
            exe: p.clone(),
            windows: Vec::new(),
            pinned: true,
        })
        .collect();

    for (hwnd, exe) in taskbar_windows() {
        let key = exe.to_lowercase();
        if let Some(g) = groups.iter_mut().find(|g| g.key == key) {
            g.windows.push(hwnd);
        } else {
            groups.push(AppGroup {
                key,
                exe,
                windows: vec![hwnd],
                pinned: false,
            });
        }
    }
    groups
}

fn taskbar_windows() -> Vec<(HWND, String)> {
    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        if is_taskbar_window(h) {
            (*(l.0 as *mut Vec<HWND>)).push(h);
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hwnds as *mut _ as isize));
    }
    hwnds
        .into_iter()
        .filter_map(|h| exe_of_window(h).map(|e| (h, e)))
        .collect()
}

/// Те же правила, что у панели Windows: видимое, без владельца, не служебное, не «спрятанное».
fn is_taskbar_window(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
        let app_window = ex.contains(WS_EX_APPWINDOW);
        if ex.contains(WS_EX_TOOLWINDOW) && !app_window {
            return false;
        }
        if ex.contains(WS_EX_NOACTIVATE) && !app_window {
            return false;
        }
        if let Ok(owner) = GetWindow(h, GW_OWNER) {
            if !owner.is_invalid() && !app_window {
                return false;
            }
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 {
            return false;
        }
        if GetWindowTextLengthW(h) == 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        pid != std::process::id()
    }
}

fn exe_of_pid(pid: u32) -> Option<String> {
    unsafe {
        let proc_ = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_);
        ok.then(|| from_wide(&buf[..len as usize]))
    }
}

fn exe_of_window(h: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let exe = exe_of_pid(pid)?;
    // Приложения из Microsoft Store живут внутри ApplicationFrameHost — ищем настоящий процесс.
    if exe.to_lowercase().ends_with("applicationframehost.exe") {
        let mut found: (u32, u32) = (pid, 0);
        unsafe extern "system" fn cb(c: HWND, l: LPARAM) -> BOOL {
            let st = &mut *(l.0 as *mut (u32, u32));
            let mut p = 0u32;
            GetWindowThreadProcessId(c, Some(&mut p));
            if p != st.0 {
                st.1 = p;
                return BOOL(0);
            }
            BOOL(1)
        }
        unsafe {
            let _ = EnumChildWindows(h, Some(cb), LPARAM(&mut found as *mut _ as isize));
        }
        if found.1 != 0 {
            return exe_of_pid(found.1).or(Some(exe));
        }
    }
    Some(exe)
}

/// Загрузить иконку приложения нужного размера (в пикселях) как картинку Direct2D.
pub fn load_icon(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    exe: &str,
    hwnd: Option<HWND>,
    px: i32,
) -> Option<ID2D1Bitmap> {
    unsafe {
        let wic_src: Option<IWICBitmap> =
            icon_from_shell(gfx, exe, px).or_else(|| hwnd.and_then(|h| icon_from_window(gfx, h)));
        let src = wic_src?;
        let conv = gfx.wic.CreateFormatConverter().ok()?;
        conv.Initialize(
            &src,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
        .ok()?;
        rt.CreateBitmapFromWicBitmap(&conv, None).ok()
    }
}

unsafe fn icon_from_shell(gfx: &Gfx, exe: &str, px: i32) -> Option<IWICBitmap> {
    let path = wide(exe);
    let factory: IShellItemImageFactory =
        SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
    let hbmp = factory
        .GetImage(
            SIZE { cx: px, cy: px },
            SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
        )
        .ok()?;
    let bmp = gfx
        .wic
        .CreateBitmapFromHBITMAP(hbmp, None, WICBitmapUsePremultipliedAlpha)
        .ok();
    let _ = DeleteObject(hbmp);
    bmp
}

unsafe fn icon_from_window(gfx: &Gfx, h: HWND) -> Option<IWICBitmap> {
    let mut res = 0usize;
    let _ = SendMessageTimeoutW(
        h,
        WM_GETICON,
        WPARAM(ICON_BIG as usize),
        LPARAM(0),
        SMTO_ABORTIFHUNG,
        100,
        Some(&mut res),
    );
    if res == 0 {
        res = GetClassLongPtrW(h, GCLP_HICON);
    }
    if res == 0 {
        return None;
    }
    gfx.wic.CreateBitmapFromHICON(HICON(res as *mut _)).ok()
}
