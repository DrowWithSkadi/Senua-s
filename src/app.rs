//! Главный цикл программы: скрытое окно, значок в трее, меню, связь с панелью задач.

use crate::config::{Align, Config, Look, Marker, Shape};
use crate::taskbar::{self, Action, Taskbar};
use crate::traffic::{self, Traffic};
use crate::util::wide;
use crate::{gfx, native};
use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const MAIN_CLASS: PCWSTR = w!("SenuaMain");
const WM_TRAY: u32 = WM_APP + 1;
const TIMER_HOUSEKEEPING: usize = 10;
const WM_MOUSELEAVE: u32 = 0x02A3;

// Пункты меню
const ID_SHAPE: usize = 100;
const ID_LOOK: usize = 200;
const ID_ALIGN: usize = 300;
const ID_MARKER: usize = 350;
const ID_MAGNIFY: usize = 401;
const ID_AUTOHIDE: usize = 402;
const ID_REPLACE: usize = 403;
const ID_DATE: usize = 404;
const ID_MAC_BUTTONS: usize = 405;
const ID_CUSTOM_TB: usize = 406;
const ID_OPEN_CFG: usize = 501;
const ID_RELOAD: usize = 502;
const ID_EXIT: usize = 900;
const ID_NEW_WINDOW: usize = 1001;
const ID_PIN: usize = 1002;
const ID_CLOSE_ALL: usize = 1003;

const SHAPES: [(Shape, &str); 4] = [
    (Shape::Regular, "Обычная"),
    (Shape::Floating, "Парящая"),
    (Shape::Island, "Остров"),
    (Shape::Dock, "Док (как в macOS)"),
];
const LOOKS: [(Look, &str); 5] = [
    (Look::Windows, "Как в Windows (акрил)"),
    (Look::Clear, "Прозрачная"),
    (Look::Tinted, "Тонированная"),
    (Look::Smoky, "Дымчатая"),
    (Look::Accent, "Акцентный цвет"),
];
const MARKERS: [(Marker, &str); 4] = [
    (Marker::Dot, "Точка"),
    (Marker::Bar, "Полоска"),
    (Marker::Line, "Линия"),
    (Marker::None, "Нет"),
];

pub struct App {
    main: HWND,
    cfg: Config,
    taskbar: Option<Taskbar>,
    traffic: Option<Traffic>,
    tick: u32,
    msg_taskbar_created: u32,
    msg_shellhook: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Доступ к состоянию. Если оно уже занято (вложенный вызов из модального цикла) — пропускаем.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

pub fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let _mutex = CreateMutexW(None, true, w!("Local\\SenuaSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            MessageBoxW(
                None,
                w!("Senua уже запущена — значок в трее или «•••» на панели."),
                w!("Senua"),
                MB_OK | MB_ICONINFORMATION,
            );
            return;
        }

        // Если прошлый запуск вылетел — сначала вернуть родную панель.
        native::restore();
        traffic::restore_from_file();
        std::panic::set_hook(Box::new(|_| {
            native::restore();
            traffic::restore_from_file();
        }));

        if let Err(e) = gfx::init() {
            let text = wide(&format!("Не удалось запустить графику: {e}"));
            MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                w!("Senua"),
                MB_OK | MB_ICONERROR,
            );
            return;
        }

        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: inst.into(),
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        taskbar::register_classes(Some(content_proc), Some(backdrop_proc));
        traffic::register_class(Some(traffic_proc));

        let Ok(main) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            MAIN_CLASS,
            w!("Senua"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            inst,
            None,
        ) else {
            return;
        };

        let mut cfg = Config::load();
        cfg.sanitize();
        let app = App {
            main,
            cfg,
            taskbar: None,
            traffic: None,
            tick: 0,
            msg_taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            msg_shellhook: RegisterWindowMessageW(w!("SHELLHOOK")),
        };
        APP.with(|a| *a.borrow_mut() = Some(app));

        add_tray_icon(main);
        let _ = RegisterShellHookWindow(main);
        SetTimer(main, TIMER_HOUSEKEEPING, 1000, None);
        with_app(|a| {
            a.start_taskbar();
            a.start_traffic();
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Выход: убрать всё и вернуть Windows как было.
        APP.with(|a| {
            if let Some(app) = a.borrow_mut().take() {
                drop(app.traffic);
                drop(app.taskbar);
            }
        });
        remove_tray_icon(main);
        native::restore();
        traffic::restore_from_file();
    }
}

impl App {
    fn start_taskbar(&mut self) {
        self.taskbar = None;
        if self.cfg.taskbar.replace_native {
            native::hide();
        } else {
            native::restore();
        }
        match Taskbar::new(gfx::get(), &self.cfg.taskbar) {
            Ok(tb) => self.taskbar = Some(tb),
            Err(e) => {
                native::restore();
                let text = wide(&format!("Не удалось создать панель задач: {e}"));
                unsafe {
                    MessageBoxW(
                        None,
                        PCWSTR(text.as_ptr()),
                        w!("Senua"),
                        MB_OK | MB_ICONERROR,
                    );
                }
            }
        }
    }

    /// Включить/выключить мак-кнопки окон по настройкам. При выключении родные кнопки возвращаются.
    fn start_traffic(&mut self) {
        self.traffic = None;
        if self.cfg.windows.mac_buttons {
            match Traffic::new(gfx::get(), &self.cfg.windows) {
                Ok(t) => self.traffic = Some(t),
                Err(e) => {
                    let text = wide(&format!("Не удалось включить кнопки как в macOS: {e}"));
                    unsafe {
                        MessageBoxW(
                            None,
                            PCWSTR(text.as_ptr()),
                            w!("Senua"),
                            MB_OK | MB_ICONERROR,
                        );
                    }
                }
            }
        }
    }

    fn apply_and_save(&mut self) {
        self.cfg.sanitize();
        self.cfg.save();
        self.start_taskbar();
    }

    fn handle_command(&mut self, id: usize) {
        if id == ID_MAC_BUTTONS || id == ID_CUSTOM_TB {
            let w = &mut self.cfg.windows;
            if id == ID_MAC_BUTTONS {
                w.mac_buttons = !w.mac_buttons;
            } else {
                w.on_custom_titlebars = !w.on_custom_titlebars;
            }
            self.cfg.save();
            self.start_traffic();
            return;
        }
        let t = &mut self.cfg.taskbar;
        match id {
            i if (ID_SHAPE..ID_SHAPE + SHAPES.len()).contains(&i) => {
                t.shape = SHAPES[i - ID_SHAPE].0
            }
            i if (ID_LOOK..ID_LOOK + LOOKS.len()).contains(&i) => t.look = LOOKS[i - ID_LOOK].0,
            i if (ID_MARKER..ID_MARKER + MARKERS.len()).contains(&i) => {
                t.marker = MARKERS[i - ID_MARKER].0
            }
            ID_ALIGN => t.align = Align::Center,
            i if i == ID_ALIGN + 1 => t.align = Align::Left,
            ID_MAGNIFY => t.magnify = !t.magnify,
            ID_AUTOHIDE => t.autohide = !t.autohide,
            ID_REPLACE => t.replace_native = !t.replace_native,
            ID_DATE => t.show_date = !t.show_date,
            ID_OPEN_CFG => {
                let path = wide(&Config::path().to_string_lossy());
                unsafe {
                    ShellExecuteW(
                        None,
                        w!("open"),
                        w!("notepad.exe"),
                        PCWSTR(path.as_ptr()),
                        None,
                        SW_SHOWNORMAL,
                    );
                }
                return;
            }
            ID_RELOAD => {
                self.cfg = Config::load();
                self.cfg.sanitize();
                self.start_taskbar();
                self.start_traffic();
                return;
            }
            ID_EXIT => {
                unsafe {
                    let _ = DestroyWindow(self.main);
                }
                return;
            }
            _ => return,
        }
        self.apply_and_save();
    }

    fn handle_item_command(&mut self, key: &str, id: usize) {
        let Some(group) = self.taskbar.as_ref().and_then(|t| t.group(key)).cloned() else {
            return;
        };
        match id {
            ID_NEW_WINDOW => launch(&group.exe),
            ID_CLOSE_ALL => {
                for h in group.windows {
                    unsafe {
                        let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            ID_PIN => {
                let pins = &mut self.cfg.taskbar.pinned;
                if let Some(pos) = pins.iter().position(|p| p.to_lowercase() == group.key) {
                    pins.remove(pos);
                } else {
                    pins.push(group.exe.clone());
                }
                self.cfg.save();
                self.start_taskbar();
            }
            _ => {}
        }
    }
}

// -------------------------------------------------------------------- меню

unsafe fn append(menu: HMENU, id: usize, text: &str, checked: bool) {
    let t = wide(text);
    let flags = if checked {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
}

unsafe fn append_sub(menu: HMENU, sub: HMENU, text: &str) {
    let t = wide(text);
    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(t.as_ptr()));
}

/// Показать меню и вернуть выбранный пункт (0 — ничего не выбрано).
unsafe fn track(main: HWND, menu: HMENU, pt: POINT) -> usize {
    let _ = SetForegroundWindow(main);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        main,
        None,
    );
    let _ = PostMessageW(main, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    cmd.0 as usize
}

fn show_app_menu(pt: POINT) {
    let Some((main, cfg, wcfg)) =
        with_app(|a| (a.main, a.cfg.taskbar.clone(), a.cfg.windows.clone()))
    else {
        return;
    };
    let cmd = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        let shapes = CreatePopupMenu().unwrap_or_default();
        for (i, (sh, name)) in SHAPES.iter().enumerate() {
            append(shapes, ID_SHAPE + i, name, cfg.shape == *sh);
        }
        let looks = CreatePopupMenu().unwrap_or_default();
        for (i, (lk, name)) in LOOKS.iter().enumerate() {
            append(looks, ID_LOOK + i, name, cfg.look == *lk);
        }
        let markers = CreatePopupMenu().unwrap_or_default();
        for (i, (mk, name)) in MARKERS.iter().enumerate() {
            append(markers, ID_MARKER + i, name, cfg.marker == *mk);
        }
        let align = CreatePopupMenu().unwrap_or_default();
        append(align, ID_ALIGN, "По центру", cfg.align == Align::Center);
        append(align, ID_ALIGN + 1, "Слева", cfg.align == Align::Left);

        append_sub(menu, shapes, "Форма панели");
        append_sub(menu, looks, "Стекло");
        append_sub(menu, align, "Иконки приложений");
        append_sub(menu, markers, "Метка открытого приложения");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        append(
            menu,
            ID_MAGNIFY,
            "Увеличивать иконки под мышкой",
            cfg.magnify,
        );
        append(menu, ID_AUTOHIDE, "Автоскрытие", cfg.autohide);
        append(menu, ID_DATE, "Показывать дату", cfg.show_date);
        append(
            menu,
            ID_REPLACE,
            "Прятать панель Windows",
            cfg.replace_native,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let wins = CreatePopupMenu().unwrap_or_default();
        append(
            wins,
            ID_MAC_BUTTONS,
            "Кнопки слева, как в macOS",
            wcfg.mac_buttons,
        );
        append(
            wins,
            ID_CUSTOM_TB,
            "Кружки и в Chrome, Discord, VS Code…",
            wcfg.on_custom_titlebars,
        );
        append_sub(menu, wins, "Окна");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        append(menu, ID_OPEN_CFG, "Открыть файл настроек", false);
        append(menu, ID_RELOAD, "Перечитать настройки", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        append(menu, ID_EXIT, "Выйти из Senua", false);
        track(main, menu, pt)
    };
    if cmd != 0 {
        with_app(|a| a.handle_command(cmd));
    }
}

fn show_item_menu(key: String, pt: POINT) {
    let Some((main, group)) = with_app(|a| {
        (
            a.main,
            a.taskbar.as_ref().and_then(|t| t.group(&key)).cloned(),
        )
    }) else {
        return;
    };
    let Some(group) = group else { return };
    let cmd = unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        append(menu, ID_NEW_WINDOW, "Новое окно", false);
        append(
            menu,
            ID_PIN,
            if group.pinned {
                "Открепить от панели"
            } else {
                "Закрепить на панели"
            },
            false,
        );
        if !group.windows.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let label = if group.windows.len() > 1 {
                "Закрыть все окна"
            } else {
                "Закрыть окно"
            };
            append(menu, ID_CLOSE_ALL, label, false);
        }
        track(main, menu, pt)
    };
    if cmd != 0 {
        with_app(|a| a.handle_item_command(&key, cmd));
    }
}

// -------------------------------------------------------------------- действия

fn launch(exe: &str) {
    let path = wide(exe);
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn activate(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// Нажать сочетание клавиш (например Win+A). Клавиши отпускаются в обратном порядке.
fn send_keys(keys: &[u16]) {
    let mut inputs = Vec::new();
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    };
    for &k in keys {
        inputs.push(key(k, false));
    }
    for &k in keys.iter().rev() {
        inputs.push(key(k, true));
    }
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn run_action(action: Action) {
    match action {
        Action::None => {}
        Action::AppMenu(pt) => show_app_menu(pt),
        Action::ItemMenu(key, pt) => show_item_menu(key, pt),
        Action::Activate(h) => activate(h),
        Action::Minimize(h) => unsafe {
            let _ = ShowWindow(h, SW_MINIMIZE);
        },
        Action::Launch(exe) => launch(&exe),
        Action::Keys(k) => send_keys(&k),
    }
}

// -------------------------------------------------------------------- трей

fn tray_data(main: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };
    for (i, c) in "Senua".encode_utf16().enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

fn add_tray_icon(main: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(main));
    }
}

fn remove_tray_icon(main: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(main));
    }
}

fn cursor_pos() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

// -------------------------------------------------------------------- оконные процедуры

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ids = with_app(|a| (a.msg_taskbar_created, a.msg_shellhook));
    if let Some((created, shellhook)) = ids {
        if msg == created && created != 0 {
            // Проводник перезапустился: вернуть значок и снова спрятать его панель.
            add_tray_icon(hwnd);
            with_app(|a| a.start_taskbar());
            return LRESULT(0);
        }
        if msg == shellhook && shellhook != 0 {
            // Окно создано/закрыто/активировано/заменено — остальное (смена заголовка и т.п.) пропускаем.
            if !matches!(wp.0, 1 | 2 | 4 | 13 | 14 | 0x8004) {
                return LRESULT(0);
            }
            with_app(|a| {
                if let Some(t) = a.taskbar.as_mut() {
                    t.refresh_apps();
                }
            });
            return LRESULT(0);
        }
    }
    match msg {
        WM_TRAY => {
            let ev = (lp.0 & 0xffff) as u32;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                show_app_menu(cursor_pos());
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HOUSEKEEPING => {
            with_app(|a| {
                if a.cfg.taskbar.replace_native {
                    native::keep_hidden();
                }
                a.tick = a.tick.wrapping_add(1);
                if a.tick % 3 == 0 {
                    if let Some(t) = a.taskbar.as_mut() {
                        t.refresh_apps();
                    }
                }
            });
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            with_app(|a| a.start_taskbar());
            LRESULT(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            with_app(|a| {
                if let Some(t) = a.taskbar.as_mut() {
                    t.render();
                }
            });
            LRESULT(0)
        }
        WM_ENDSESSION => {
            native::restore();
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn content_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tb = |f: &mut dyn FnMut(&mut Taskbar) -> Action| -> Action {
        with_app(|a| a.taskbar.as_mut().map(|t| f(t)))
            .flatten()
            .unwrap_or(Action::None)
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            tb(&mut |t| {
                t.on_mouse_move(lp);
                Action::None
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            tb(&mut |t| {
                t.on_mouse_leave();
                Action::None
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            tb(&mut |t| {
                t.on_button_down(lp);
                Action::None
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            run_action(tb(&mut |t| t.on_click(lp)));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            run_action(tb(&mut |t| t.on_right_click(lp)));
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            run_action(tb(&mut |t| t.on_middle_click(lp)));
            LRESULT(0)
        }
        WM_TIMER => {
            tb(&mut |t| {
                t.on_timer(wp.0);
                Action::None
            });
            LRESULT(0)
        }
        m if m == taskbar::WM_APPBAR => {
            tb(&mut |t| {
                t.on_appbar(wp, lp);
                Action::None
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn backdrop_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn traffic_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let with_t = |f: &mut dyn FnMut(&mut Traffic)| {
        with_app(|a| {
            if let Some(t) = a.traffic.as_mut() {
                f(t);
            }
        });
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        m if m == traffic::WM_TRAFFIC => {
            with_t(&mut |t| t.on_event(wp, lp));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with_t(&mut |t| t.on_mouse_move());
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_t(&mut |t| t.on_mouse_leave());
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with_t(&mut |t| t.on_button_down(lp));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_t(&mut |t| t.on_click(lp));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
