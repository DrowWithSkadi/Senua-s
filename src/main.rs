//! Senua — лёгкая кастомизация Windows на Rust.
//! В релизной сборке окно консоли не показывается.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod anim;
#[cfg(windows)]
mod app;
mod config;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod glass;
#[cfg(windows)]
mod native;
#[cfg(windows)]
mod taskbar;
#[cfg(windows)]
mod traffic;
#[cfg(windows)]
mod util;

#[cfg(windows)]
fn main() {
    app::run();
}

#[cfg(not(windows))]
fn main() {
    let _ = config::Config::default();
    eprintln!("Senua работает только на Windows.");
}
