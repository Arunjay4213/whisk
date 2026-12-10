//! Notification-area icon with a menu: Settings (opens config.toml), Start with
//! Windows (checkbox), Restart, Quit. Callback message: `msg::WM_WHISK_TRAY`.
//! Re-adds itself on `TaskbarCreated`. Owner: shell.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

/// What the user picked in the tray menu.
pub enum TrayAction {
    OpenSettings,
    ToggleAutostart,
    Restart,
    Quit,
}

pub struct Tray {
    owner: HWND,
}

impl Tray {
    pub fn add(owner: HWND) -> windows::core::Result<Tray> {
        unimplemented!("Tray::add (owner: shell)")
    }

    /// Handles `WM_WHISK_TRAY`; shows the menu on right click.
    pub fn on_message(&mut self, wparam: WPARAM, lparam: LPARAM) -> Option<TrayAction> {
        unimplemented!("Tray::on_message (owner: shell)")
    }

    /// Re-adds the icon after Explorer restarts (`TaskbarCreated`).
    pub fn readd(&mut self) {
        unimplemented!("Tray::readd (owner: shell)")
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Owner: shell - Shell_NotifyIconW(NIM_DELETE).
    }
}
