//! Мелкие помощники: строки для WinAPI, разбор координат.

use windows::Win32::Foundation::LPARAM;

/// Строка Rust -> UTF-16 с нулём в конце (для PCWSTR).
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 без нуля (для DrawText).
pub fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// X и Y из lParam мышиных сообщений (со знаком — для нескольких мониторов).
pub fn mouse_xy(l: LPARAM) -> (i32, i32) {
    let x = (l.0 & 0xffff) as u16 as i16 as i32;
    let y = ((l.0 >> 16) & 0xffff) as u16 as i16 as i32;
    (x, y)
}
