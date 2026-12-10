//! Cross-thread window messages. FROZEN (foundation); add new ids only via the integrator.
//!
//! Every background thread talks to the UI thread with `PostMessageW` to the
//! UI thread's message-only router window (`app::router_hwnd`), never with
//! `SendMessage` (which would block the sender if the UI thread hangs).

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// From the hook thread (or ctl server): a [`whisk_core::Command`].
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
