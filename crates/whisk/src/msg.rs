//! Cross-thread window messages. FROZEN (foundation); add new ids only via the integrator.
//!
//! Every background thread talks to the UI thread with `PostMessageW` to the
//! UI thread's message-only router window (created in `app.rs`), never with
//! `SendMessage` (which would block the sender if the UI thread hangs).

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// From the switcher window's mouse handling, the demo start and tests: a [`whisk_core::Command`].
/// `wParam`/`lParam` = `Command::encode()`.
pub const WM_WHISK_COMMAND: u32 = WM_APP + 1;

/// From the WinEvent hook callback: a window was created, destroyed, shown,
/// hidden, renamed, (un)minimised or activated.
/// `wParam` = HWND, `lParam` = WinEvent id (`EVENT_OBJECT_*` / `EVENT_SYSTEM_*`).
pub const WM_WHISK_WINEVENT: u32 = WM_APP + 2;

/// From the icon worker: an icon for an app key is ready in the icon cache.
/// `wParam` = icon request id, `lParam` = 0.
pub const WM_WHISK_ICON_READY: u32 = WM_APP + 3;

/// From the ctl pipe server: a control request is waiting in the ctl inbox.
pub const WM_WHISK_CTL: u32 = WM_APP + 4;

/// From the tray icon (`NOTIFYICONDATAW.uCallbackMessage`).
pub const WM_WHISK_TRAY: u32 = WM_APP + 5;

/// From the hook thread: it installed (wParam=1) or lost (wParam=0) its hook.
pub const WM_WHISK_HOOK_STATUS: u32 = WM_APP + 6;

/// Posted to a thread's own queue to make it leave its message loop.
pub const WM_WHISK_QUIT: u32 = WM_APP + 7;

/// From the keyboard hook thread: a [`whisk_core::Command`] with its sequence
/// number and the key's event time, packed by `hook::pack_hook_command`. Kept
/// apart from `WM_WHISK_COMMAND` so only hook commands are acknowledged (the
/// hung-UI fallback) and checked for staleness.
pub const WM_WHISK_HOOK_COMMAND: u32 = WM_APP + 8;

/// From the installed-app scan thread (`apps.rs`): a scan finished and its
/// result is waiting in the app channel. `wParam` = `lParam` = 0.
pub const WM_WHISK_APPS_READY: u32 = WM_APP + 9;

/// From the shell window (tray, config watcher, second start): a
/// `shell::ShellEvent`. `wParam` = the event as usize. Defined in `shell`.
pub use crate::shell::WM_WHISK_SHELL;

// `shell::tray::WM_WHISK_CONFIG_DIRTY` (WM_APP + 0x21) goes from the config
// watcher thread to the shell window, not to the router.

// Reserved ranges (do not reuse):
// - WM_APP + 0x20..=0x2F: shell (WM_WHISK_SHELL = +0x20, WM_WHISK_CONFIG_DIRTY = +0x21).
// - WM_APP + 0x40..=0x4F: private thread messages of the keyboard hook thread
//   (session opened +0x40, set config +0x41, end session +0x42, sticky session closed +0x43), posted with a null HWND.
// - WinEvent ids 0x7FFF_0001 (EVENT_WHISK_RESYNC) and 0x7FFF_0002
//   (EVENT_WHISK_NAMES_READY) travel inside WM_WHISK_WINEVENT with wParam = 0.
