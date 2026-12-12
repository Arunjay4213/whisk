//! Bringing windows to the foreground and closing them. Owner: input.
//!
//! Activation has to get past Windows' foreground lock. The strategies, tried
//! in order until the window really is the foreground window:
//!
//! 1. [`Strategy::Direct`]: `SetForegroundWindow`. Works whenever Whisk is the
//!    foreground process (the switcher is shown and active). Tried first only
//!    in that case, because a refused call flashes the target's taskbar button.
//! 2. [`Strategy::InputUnlock`]: inject an empty, tagged mouse input and try
//!    again. The injection makes Whisk the process with the last input event,
//!    which lifts the lock (the technique PowerToys uses). An empty mouse event
//!    moves nothing and cannot open menus.
//! 3. [`Strategy::AttachInput`]: attach to the foreground thread's input
//!    queue, `BringWindowToTop` + `SetForegroundWindow`, detach. Skipped when the
//!    foreground window is hung, so a hung app can never hang Whisk.
//!
//! The listed window is resolved to the window that should get the keyboard
//! first: `GetLastActivePopup` gives the owned popup the user last used (a
//! modal dialog, a Save As box); if it is visible and enabled it is activated
//! instead of its (disabled) owner, as Windows' own Alt+Tab does.
//!
//! The whole sequence runs at most twice (one retry). Minimised windows are
//! restored with `ShowWindowAsync`, which never waits on the target thread.
//! Success is judged by the real foreground window afterwards: it must be the
//! target or a window owned by it (a dialog popping up in front counts). A
//! sibling that merely shares a root owner does not: two listed windows of one
//! owner (WinForms owned forms, several windows of one hidden owner) are
//! different switch targets.
//! Windows of elevated processes are detected and reported as
//! [`Activation::Elevated`] instead of failing silently.

use std::time::{Duration, Instant};

use whisk_core::WindowId;
use whisk_core::keyfilter::OWN_INJECTION_TAG;
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GW_OWNER, GetForegroundWindow, GetLastActivePopup, GetWindow, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SW_RESTORE, SetForegroundWindow,
    ShowWindowAsync, WM_CLOSE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

/// Result of [`activate_window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// The window (or its modal popup) is now the foreground window.
    Activated { strategy: Strategy, attempts: u8 },
    /// The window no longer exists.
    Gone,
    /// The window belongs to an elevated (administrator) process and Windows
    /// would not let a non-elevated Whisk bring it forward.
    Elevated,
    /// Every strategy was refused twice.
    Refused,
}

/// Which technique made the activation stick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    Direct,
    InputUnlock,
    AttachInput,
}

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Direct => "direct",
            Strategy::InputUnlock => "input_unlock",
            Strategy::AttachInput => "attach_input",
        }
    }
}

const STRATEGIES: [Strategy; 3] = [Strategy::Direct, Strategy::InputUnlock, Strategy::AttachInput];
/// How long to wait for the foreground to settle after a strategy before
/// trying the next one (the foreground change of another thread's window can
/// land a moment after `SetForegroundWindow` returns).
const SETTLE: Duration = Duration::from_millis(40);

fn hwnd_of(id: WindowId) -> HWND {
    HWND(id.0 as usize as *mut _)
}

/// Activates `id` (restores if minimised). Returns `false` if the window no
/// longer exists or Windows refused.
pub fn activate(id: WindowId) -> bool {
    matches!(activate_window(id), Activation::Activated { .. })
}

/// Activates `id` and says how it went. Call on the UI thread. Bounded: at
/// worst about 6 x 40 ms when every strategy is refused; never waits on the
/// target window's thread.
pub fn activate_window(id: WindowId) -> Activation {
    let hwnd = hwnd_of(id);
    if !exists(hwnd) {
        return Activation::Gone;
    }
    if !iconic(hwnd) && foreground() == resolve_target(hwnd) {
        return Activation::Activated { strategy: Strategy::Direct, attempts: 1 };
    }
    // A refused SetForegroundWindow makes the target's taskbar button flash, so
    // only try the plain call first when Whisk owns the foreground already.
    let order = if whisk_is_foreground() { STRATEGIES } else { [Strategy::InputUnlock, Strategy::AttachInput, Strategy::Direct] };
    let mut attempts = 0u8;
    for _round in 0..2 {
        for strategy in order {
            if !exists(hwnd) {
                return Activation::Gone;
            }
            attempts += 1;
            if try_strategy(hwnd, strategy) && settled(hwnd) {
                return Activation::Activated { strategy, attempts };
            }
        }
    }
    if is_elevated_window(hwnd) { Activation::Elevated } else { Activation::Refused }
}

fn whisk_is_foreground() -> bool {
    // SAFETY: plain queries; pid is a valid out-pointer.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == std::process::id()
    }
}

fn exists(hwnd: HWND) -> bool {
    // SAFETY: IsWindow accepts any value.
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

fn iconic(hwnd: HWND) -> bool {
    // SAFETY: IsIconic accepts any window handle.
    unsafe { IsIconic(hwnd) }.as_bool()
}

fn foreground() -> HWND {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() }
}

/// The window that should get the keyboard when `listed` is chosen: its last
/// active owned popup when that is visible and enabled (a modal dialog, which
/// leaves its owner disabled), else `listed` itself.
fn resolve_target(listed: HWND) -> HWND {
    // SAFETY: plain queries that accept any window handle.
    unsafe {
        let popup = GetLastActivePopup(listed);
        if !popup.0.is_null() && popup != listed && IsWindowVisible(popup).as_bool() && IsWindowEnabled(popup).as_bool() {
            popup
        } else {
            listed
        }
    }
}

/// `true` when `fg` is `target` or is owned (directly or through other owned
/// windows) by `target`.
fn is_or_owned_by(fg: HWND, target: HWND) -> bool {
    let mut w = fg;
    for _ in 0..32 {
        if w.0.is_null() {
            return false;
        }
        if w == target {
            return true;
        }
        // SAFETY: GetWindow accepts any window handle (null for invalid ones).
        w = unsafe { GetWindow(w, GW_OWNER) }.unwrap_or_default();
    }
    false
}

/// `listed` (or the popup it resolves to) is in the foreground.
fn is_foreground(listed: HWND) -> bool {
    is_or_owned_by(foreground(), resolve_target(listed))
}

/// Waits up to [`SETTLE`] for `hwnd` (or its active popup) to become the foreground window.
fn settled(hwnd: HWND) -> bool {
    let start = Instant::now();
    loop {
        if is_foreground(hwnd) {
            return true;
        }
        if start.elapsed() >= SETTLE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn try_strategy(hwnd: HWND, strategy: Strategy) -> bool {
    // SAFETY: all calls take window handles by value and tolerate stale ones;
    // none of them waits on the target thread (ShowWindowAsync posts).
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let listed = hwnd;
        let hwnd = resolve_target(listed);
        match strategy {
            Strategy::Direct => SetForegroundWindow(hwnd).as_bool(),
            Strategy::InputUnlock => {
                inject_empty_mouse();
                SetForegroundWindow(hwnd).as_bool()
            }
            Strategy::AttachInput => {
                let fg = GetForegroundWindow();
                let me = GetCurrentThreadId();
                let fg_thread = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
                // Never attach to a hung thread: shared input state with it could stall us.
                let attach = fg_thread != 0 && fg_thread != me && !IsHungAppWindow(fg).as_bool();
                let attached = attach && windows::Win32::System::Threading::AttachThreadInput(me, fg_thread, true).as_bool();
                let _ = BringWindowToTop(hwnd);
                let ok = SetForegroundWindow(hwnd).as_bool();
                if attached {
                    let _ = windows::Win32::System::Threading::AttachThreadInput(me, fg_thread, false);
                }
                ok
            }
        }
    }
}

pub(crate) fn inject_empty_mouse() {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dwExtraInfo: OWN_INJECTION_TAG, ..Default::default() } },
    };
    // SAFETY: one fully initialised INPUT with the correct size.
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

/// Best effort: is `hwnd` owned by an elevated process while Whisk is not?
/// A non-elevated process usually cannot even open an elevated process's
/// token, so "access denied" counts as elevated.
fn is_elevated_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: pid is a valid out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || process_elevated_self() == Some(true) {
        return false;
    }
    // SAFETY: the process handle is closed before returning.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return windows::Win32::Foundation::GetLastError() == ERROR_ACCESS_DENIED;
        };
        let r = token_elevated(process);
        let _ = CloseHandle(process);
        r.unwrap_or(true)
    }
}

fn process_elevated_self() -> Option<bool> {
    // SAFETY: pseudo-handle of our own process; no cleanup needed.
    token_elevated(unsafe { GetCurrentProcess() })
}

/// `None` when the token cannot be opened or queried.
fn token_elevated(process: HANDLE) -> Option<bool> {
    // SAFETY: the token handle is closed before returning; the out-buffer is
    // a correctly sized TOKEN_ELEVATION.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let r = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        r.ok()?;
        Some(elevation.TokenIsElevated != 0)
    }
}

/// Politely asks `id` to close (`PostMessageW(WM_CLOSE)`); never kills.
/// Returns `false` if the window is gone or the post was refused (an elevated
/// window refuses messages from a non-elevated Whisk).
pub fn close(id: WindowId) -> bool {
    let hwnd = hwnd_of(id);
    if !exists(hwnd) {
        return false;
    }
    // SAFETY: posting never blocks; a stale handle just fails.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Injects a tagged no-op key so the Alt release that ends a session does not
/// open the focused app's menu bar.
///
/// The hook thread already does this by itself when a session opens (see
/// `hook.rs`), so the UI thread does not need to call it. It is public for
/// callers that start a session another way (for example the control channel).
pub fn suppress_alt_menu() {
    suppress_alt_menu_now();
}

/// Sends [`crate::hook::MENU_MASK_VK`] down and up, tagged with
/// [`OWN_INJECTION_TAG`] so Whisk's own hook ignores it. Returns whether both
/// events were queued.
pub(crate) fn suppress_alt_menu_now() -> bool {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(crate::hook::MENU_MASK_VK),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OWN_INJECTION_TAG,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: two fully initialised INPUTs with the correct size.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == 2 }
}
