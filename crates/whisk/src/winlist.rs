//! The window cache: the current switchable windows in MRU order. Owner: winlist.
//!
//! Filled once at startup by enumeration, then kept current incrementally from
//! WinEvents (`winevents.rs`), so opening the switcher does no enumeration.
//! Alt+Tab eligibility follows Windows' own rules: visible, not cloaked (DWM
//! cloak: other virtual desktops and suspended UWP), not a tool window unless
//! `WS_EX_APPWINDOW`, root owner walk (`GetLastActivePopup`), skip empty titles
//! and the switcher itself.

use whisk_core::{WindowId, WindowInfo};
use windows::Win32::Foundation::HWND;

/// UI-thread-owned cache.
pub struct WindowCache {
    /// MRU order; index 0 is the foreground window.
    windows: Vec<WindowInfo>,
    /// The switcher's own window, always excluded.
    exclude: HWND,
}

impl WindowCache {
    /// Builds the cache with a full enumeration (startup only).
    pub fn new(exclude: HWND) -> Self {
        unimplemented!("WindowCache::new (owner: winlist)")
    }

    /// Current list, MRU order. Cheap: no OS calls.
    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    /// Applies one WinEvent (from `WM_WHISK_WINEVENT`). Returns `true` if the
    /// list changed (the app then feeds `Command::WindowsChanged`).
    pub fn on_event(&mut self, hwnd: HWND, event: u32) -> bool {
        unimplemented!("WindowCache::on_event (owner: winlist)")
    }

    /// Full re-enumeration (recovery path, e.g. after display change or a missed event).
    pub fn refresh_all(&mut self) {
        unimplemented!("WindowCache::refresh_all (owner: winlist)")
    }
}

/// Whether Windows' Alt+Tab would show `hwnd`.
pub fn is_switchable(hwnd: HWND) -> bool {
    unimplemented!("winlist::is_switchable (owner: winlist)")
}

/// Reads title, app name, app key, pid and minimised state for one window.
pub fn window_info(id: WindowId) -> Option<WindowInfo> {
    unimplemented!("winlist::window_info (owner: winlist)")
}

/// `--dump-windows`: enumerate and print the list as a JSON array to stdout.
pub fn dump_windows_json() -> std::process::ExitCode {
    unimplemented!("winlist::dump_windows_json (owner: winlist)")
}
