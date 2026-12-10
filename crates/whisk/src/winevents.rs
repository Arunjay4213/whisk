//! Out-of-context WinEvent hooks that keep the window cache current. Owner: winlist.
//!
//! `SetWinEventHook(.., WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)` on the
//! UI thread for create/destroy/show/hide/name-change/cloak/uncloak/minimize
//! start-end/foreground. The callback filters to top-level windows
//! (`idObject == OBJID_WINDOW && idChild == CHILDID_SELF`) and posts
//! `WM_WHISK_WINEVENT` to the router; it does no other work.

use windows::Win32::Foundation::HWND;

/// Installed hooks; unhooked on drop.
pub struct WinEventHooks {
    hooks: Vec<windows::Win32::UI::Accessibility::HWINEVENTHOOK>,
}

/// Installs the hooks. Must be called on the UI thread (which pumps messages).
pub fn install(router: HWND) -> windows::core::Result<WinEventHooks> {
    unimplemented!("winevents::install (owner: winlist)")
}

impl Drop for WinEventHooks {
    fn drop(&mut self) {
        // Owner: winlist - UnhookWinEvent each hook.
    }
}
