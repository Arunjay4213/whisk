//! Bringing windows to the foreground and closing them. Owner: input.
//!
//! Activation must work under Windows' foreground lock: Whisk is the
//! foreground process while its switcher is shown (it received the last
//! input), so `SetForegroundWindow` is allowed; for the never-shown quick-tap
//! path use the documented fallbacks (a tagged dummy `SendInput`, see
//! `keyfilter::OWN_INJECTION_TAG`). Minimised windows are restored.

use whisk_core::WindowId;

/// Activates `id` (restores if minimised). Returns `false` if the window no
/// longer exists or Windows refused.
pub fn activate(id: WindowId) -> bool {
    unimplemented!("activate::activate (owner: input)")
}

/// Politely asks `id` to close (`PostMessageW(WM_CLOSE)`); never kills.
pub fn close(id: WindowId) -> bool {
    unimplemented!("activate::close (owner: input)")
}

/// Injects a tagged no-op key so the Alt release that ends a session does not
/// open the focused app's menu bar. Called by the UI thread right after Open.
pub fn suppress_alt_menu() {
    unimplemented!("activate::suppress_alt_menu (owner: input)")
}
