//! The switcher window and everything drawn in it. Owner: ui.
//!
//! One layered/DirectComposition popup created at startup and kept hidden;
//! Show only positions it and makes it visible. Mica/acrylic backdrop via
//! `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE)`, rounded corners via
//! `DWMWA_WINDOW_CORNER_PREFERENCE`, Direct2D + DirectWrite for the list, the
//! DWM thumbnail API for the live preview. Per-monitor-v2 DPI aware.

pub mod animation;
pub mod backdrop;
pub mod hittest;
pub mod preview;
pub mod renderer;
pub mod window;

use whisk_core::config::Theme;
use whisk_core::layout::Layout;
use whisk_core::view::ViewModel;
use whisk_core::WindowId;
use windows::Win32::Foundation::HWND;

use crate::icons::IconCache;

/// The switcher window. Lives on the UI thread.
pub struct SwitcherWindow {
    hwnd: HWND,
}

impl SwitcherWindow {
    /// Creates the (hidden) window and all device resources. Called once at startup.
    /// Mouse input on it is reported to `router` as `WM_WHISK_COMMAND` (Hover/Click).
    pub fn create(router: HWND, theme: Theme) -> windows::core::Result<Self> {
        unimplemented!("SwitcherWindow::create (owner: ui)")
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Computes the layout for the target monitor (see `config.monitor`) and the view.
    pub fn layout(&self, view: &ViewModel) -> Layout {
        unimplemented!("SwitcherWindow::layout (owner: ui)")
    }

    /// Positions, paints and shows the window (topmost, foreground). Must be fast:
    /// no enumeration, no icon loading, no allocation-heavy work.
    pub fn show(&mut self, view: &ViewModel, icons: &IconCache) {
        unimplemented!("SwitcherWindow::show (owner: ui)")
    }

    /// Repaints with a new view (selection, filter, list change).
    pub fn redraw(&mut self, view: &ViewModel, icons: &IconCache) {
        unimplemented!("SwitcherWindow::redraw (owner: ui)")
    }

    /// Hides the window (releases nothing; it is reused).
    pub fn hide(&mut self) {
        unimplemented!("SwitcherWindow::hide (owner: ui)")
    }

    /// Points the live DWM thumbnail at `target`, or removes it.
    pub fn set_preview(&mut self, target: Option<WindowId>) {
        unimplemented!("SwitcherWindow::set_preview (owner: ui)")
    }

    /// Theme or system colours changed.
    pub fn set_theme(&mut self, theme: Theme) {
        unimplemented!("SwitcherWindow::set_theme (owner: ui)")
    }
}
