//! User configuration. Types FROZEN; owner: shell.
//!
//! Read from `%APPDATA%\Whisk\config.toml`. The file format is a flat TOML
//! subset (`key = value` lines, `#` comments, strings, integers, booleans).
//! Parsing is tolerant: a bad or unknown entry produces a [`ConfigWarning`]
//! and keeps the default, so a typo never stops Whisk from starting.
//! No external TOML crate: the subset parser lives here to keep the exe small.

use crate::keyfilter::{self, KeyFilterConfig};
use crate::layout::LayoutMetrics;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    /// Follow the Windows app theme (`AppsUseLightTheme`).
    Auto,
    Dark,
    Light,
}

/// Which monitor the switcher appears on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorChoice {
    /// Monitor containing the mouse cursor.
    Cursor,
    /// Monitor of the foreground window.
    Foreground,
    /// Primary monitor.
    Primary,
}

/// Extra close key (Delete always closes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseKey {
    /// `close_key = "q"` (default).
    Q,
    /// `close_key = "delete"`: only Delete closes, Q types into the filter.
    DeleteOnly,
}

/// Key that cycles windows of the selected app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameAppKey {
    /// `same_app_key = "backtick"` (default; VK_OEM_3).
    Backtick,
    /// `same_app_key = "vk:0xNN"` for non-US layouts.
    Vk(u16),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Delay between Alt+Tab and the switcher becoming visible. 0 = instant.
    /// A quick tap inside the delay still switches (see switcher).
    pub show_delay_ms: u32,
    pub theme: Theme,
    pub monitor: MonitorChoice,
    /// Width of the list column, DIPs.
    pub list_width: u32,
    /// Height of one row, DIPs.
    pub row_height: u32,
    /// Rows shown before scrolling.
    pub max_rows: u32,
    /// Fade/slide animations.
    pub animation: bool,
    pub close_key: CloseKey,
    pub same_app_key: SameAppKey,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            show_delay_ms: 0,
            theme: Theme::Auto,
            monitor: MonitorChoice::Cursor,
            list_width: 360,
            row_height: 44,
            max_rows: 12,
            animation: true,
            close_key: CloseKey::Q,
            same_app_key: SameAppKey::Backtick,
        }
    }
}

/// A problem found while parsing; the affected key keeps its default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigWarning {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

/// Parses config text. Never fails; problems become warnings.
pub fn parse(text: &str) -> (Config, Vec<ConfigWarning>) {
    let _ = text;
    unimplemented!("config::parse (owner: shell)")
}

/// The commented default file written on first run.
pub fn default_file_text() -> &'static str {
    unimplemented!("config::default_file_text (owner: shell)")
}

impl Config {
    pub fn key_filter_config(&self) -> KeyFilterConfig {
        KeyFilterConfig {
            close_vk: match self.close_key {
                CloseKey::Q => Some(keyfilter::vk::KEY_Q),
                CloseKey::DeleteOnly => None,
            },
            same_app_vk: match self.same_app_key {
                SameAppKey::Backtick => keyfilter::vk::OEM_3,
                SameAppKey::Vk(v) => v,
            },
            ..KeyFilterConfig::default()
        }
    }

    pub fn layout_metrics(&self) -> LayoutMetrics {
        LayoutMetrics { list_width: self.list_width, row_height: self.row_height, max_rows: self.max_rows }
    }
}
