//! Low-level keyboard hook thread. Owner: input.
//!
//! Runs `WH_KEYBOARD_LL` on its own thread at `THREAD_PRIORITY_TIME_CRITICAL`
//! with its own message pump. The callback converts `KBDLLHOOKSTRUCT` into a
//! [`whisk_core::keyfilter::KeyEvent`], runs the `KeyFilter` (kept in a
//! thread-local or static owned only by this thread), returns 1 to swallow or
//! calls `CallNextHookEx`, and posts any Command with
//! `PostMessageW(router, WM_WHISK_COMMAND, ..)`. It never allocates, locks,
//! logs, or blocks. If the UI thread is hung, posts queue up and the keyboard
//! keeps working.

use whisk_core::keyfilter::KeyFilterConfig;
use windows::Win32::Foundation::HWND;

/// Running hook thread. Dropping it without [`HookThread::stop`] leaks the thread;
/// the process exit then removes the hook.
pub struct HookThread {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

/// Starts the hook thread. `router` receives `WM_WHISK_COMMAND` and
/// `WM_WHISK_HOOK_STATUS`. Returns once the hook is installed (or failed).
pub fn spawn(router: HWND, config: KeyFilterConfig) -> windows::core::Result<HookThread> {
    unimplemented!("hook::spawn (owner: input)")
}

impl HookThread {
    /// Applies new key bindings (config reload) without reinstalling the hook.
    pub fn set_config(&self, config: KeyFilterConfig) {
        unimplemented!("HookThread::set_config (owner: input)")
    }

    /// Unhooks and joins the thread.
    pub fn stop(self) {
        unimplemented!("HookThread::stop (owner: input)")
    }
}
