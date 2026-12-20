//! Настройки программы. Хранятся в %APPDATA%\Senua\config.toml.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Regular,
    Floating,
    Island,
    Dock,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Look {
    Windows,
    Clear,
    Tinted,
    Smoky,
    Accent,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Center,
    Left,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Marker {
    Dot,
    Bar,
    Line,
    None,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct TaskbarCfg {
    /// Заменять родную панель задач Windows (прятать её).
    pub replace_native: bool,
    pub shape: Shape,
    pub look: Look,
    pub align: Align,
    pub marker: Marker,
    /// Высота панели в точках (при 100% масштабе).
    pub height: u32,
    pub icon_size: u32,
    pub autohide: bool,
    pub magnify: bool,
    /// Насколько увеличиваются иконки под мышкой, в процентах (100–200).
    pub magnify_percent: u32,
    pub show_start: bool,
    pub show_tray: bool,
    pub show_clock: bool,
    pub show_date: bool,
    /// Закреплённые приложения (полные пути к .exe).
    pub pinned: Vec<String>,
}

impl Default for TaskbarCfg {
    fn default() -> Self {
        Self {
            replace_native: true,
            shape: Shape::Floating,
            look: Look::Smoky,
            align: Align::Center,
            marker: Marker::Dot,
            height: 48,
            icon_size: 26,
            autohide: false,
            magnify: true,
            magnify_percent: 140,
            show_start: true,
            show_tray: true,
            show_clock: true,
            show_date: true,
            pinned: vec![r"C:\Windows\explorer.exe".into()],
        }
    }
}

/// Оформление окон.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct WindowsCfg {
    /// Кнопки окон как в macOS: три кружочка слева вместо кнопок справа.
    pub mac_buttons: bool,
    /// Рисовать кружки и у программ со своей шапкой (Chrome, Discord, VS Code…).
    /// Их собственные кнопки справа при этом останутся.
    pub on_custom_titlebars: bool,
    /// Программы, которые не трогать (имена exe, например "photoshop.exe").
    pub exclude: Vec<String>,
}

impl Default for WindowsCfg {
    fn default() -> Self {
        Self {
            mac_buttons: true,
            on_custom_titlebars: false,
            exclude: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Config {
    pub taskbar: TaskbarCfg,
    pub windows: WindowsCfg,
}

impl Config {
    pub fn dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("Senua")
    }

    pub fn path() -> PathBuf {
        Self::dir().join("config.toml")
    }

    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => toml::from_str(&text).unwrap_or_default(),
            Err(_) => {
                let cfg = Self::default();
                cfg.save();
                cfg
            }
        }
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(Self::dir());
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = std::fs::write(Self::path(), text);
        }
    }

    /// Привести значения к разумным пределам (если файл правили руками).
    pub fn sanitize(&mut self) {
        let t = &mut self.taskbar;
        t.height = t.height.clamp(32, 96);
        t.icon_size = t.icon_size.clamp(16, t.height.saturating_sub(8).max(16));
        t.magnify_percent = t.magnify_percent.clamp(100, 200);
    }
}
