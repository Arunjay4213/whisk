//! Out-of-context WinEvent hooks that keep the window cache current. Owner: winlist.
//!
//! `SetWinEventHook(.., WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)` on the
//! UI thread. Out-of-context callbacks are delivered on the thread that
//! installed the hook, from inside its `GetMessage`, so no DLL is injected into
//! other processes and nothing here runs on the keyboard hook thread.
//!
//! Subscribed events (each a separate narrow range so no noisy event in between
//! is delivered to us):
//!
//! | Event | Why |
//! |---|---|
//! | `EVENT_SYSTEM_FOREGROUND` | MRU order |
//! | `EVENT_SYSTEM_MINIMIZESTART..MINIMIZEEND` | `minimized` flag |
//! | `EVENT_OBJECT_DESTROY..EVENT_OBJECT_HIDE` | windows appear and disappear |
//! | `EVENT_OBJECT_CLOAKED..EVENT_OBJECT_UNCLOAKED` | virtual desktop switches, UWP suspend |
//!
//! Deliberately not subscribed:
//! - `EVENT_OBJECT_CREATE`: fires before a window is visible (so it can never
//!   make a window switchable) and for every menu and tooltip. A window created
//!   with `WS_VISIBLE` still produces `EVENT_OBJECT_SHOW`.
//! - `EVENT_OBJECT_NAMECHANGE`: by far the noisiest event (browsers and
//!   terminals fire it continuously, for child objects too). Titles are instead
//!   re-read in one cheap pass when the switcher opens
//!   (`WindowCache::revalidate`), which keeps idle CPU at zero.
//! - `EVENT_OBJECT_REORDER` / `LOCATIONCHANGE`: very noisy, not needed.
//!
//! The callback filters to window objects (`idObject == OBJID_WINDOW`,
//! `idChild == CHILDID_SELF`), drops child windows, and posts
//! `WM_WHISK_WINEVENT` to the router. It does no other work.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_UNCLOAKED,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GWL_STYLE, GetWindowLongPtrW,
    OBJID_WINDOW, PostMessageW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CHILD,
};

use crate::msg::WM_WHISK_WINEVENT;

/// Private event id carried in `WM_WHISK_WINEVENT` (with `wParam` = 0) asking
/// the cache to re-enumerate. Posted by the cache itself when it detects an
/// inconsistency, so the heal runs after the current message (for example the
/// switcher being shown) has finished. Outside every range Windows uses
/// for WinEvents (system 0x0001-0x00FF, object 0x8000-0x80FF, OEM, UIA, AIA).
pub const EVENT_WHISK_RESYNC: u32 = 0x7FFF_0001;

/// Private event id: the app-name worker has results (`wParam` = 0).
pub const EVENT_WHISK_NAMES_READY: u32 = 0x7FFF_0002;

/// Event ranges we subscribe to, inclusive.
const RANGES: [(u32, u32); 4] = [
    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
    (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
];

/// Router window the callback posts to (raw HWND value; 0 = not installed).
static ROUTER: AtomicUsize = AtomicUsize::new(0);
/// Diagnostics: callbacks received and messages posted since start.
static CALLBACKS: AtomicU32 = AtomicU32::new(0);
static POSTED: AtomicU32 = AtomicU32::new(0);

/// Installed hooks; unhooked on drop.
pub struct WinEventHooks {
    hooks: Vec<HWINEVENTHOOK>,
}

/// Installs the hooks. Must be called on the UI thread (which pumps messages),
/// and only once per process (the router is process-global).
pub fn install(router: HWND) -> windows::core::Result<WinEventHooks> {
    ROUTER.store(router.0 as usize, Ordering::Release);
    let mut hooks = Vec::with_capacity(RANGES.len());
    for (min, max) in RANGES {
        // SAFETY: out-of-context hook with a 'static callback; no module handle is
        // needed for WINEVENT_OUTOFCONTEXT. The handle is released in Drop.
        let h = unsafe {
            SetWinEventHook(min, max, None, Some(callback), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
        };
        if h.is_invalid() {
            let err = windows::core::Error::from_thread();
            drop(WinEventHooks { hooks });
            return Err(err);
        }
        hooks.push(h);
    }
    Ok(WinEventHooks { hooks })
}

/// Asks the UI thread to re-enumerate (posted, so it runs after the current message).
pub fn post_resync() {
    post(HWND::default(), EVENT_WHISK_RESYNC);
}

/// Tells the UI thread that app-name lookups finished (called from the name worker).
pub fn post_names_ready() {
    post(HWND::default(), EVENT_WHISK_NAMES_READY);
}

/// (callbacks received, messages posted) since process start. Diagnostics only.
pub fn stats() -> (u32, u32) {
    (CALLBACKS.load(Ordering::Relaxed), POSTED.load(Ordering::Relaxed))
}

fn post(hwnd: HWND, event: u32) {
    let router = ROUTER.load(Ordering::Acquire);
    if router == 0 {
        return;
    }
    // SAFETY: PostMessageW never blocks; a stale router handle only makes it fail.
    if unsafe { PostMessageW(Some(HWND(router as *mut _)), WM_WHISK_WINEVENT, WPARAM(hwnd.0 as usize), LPARAM(event as isize)) }
        .is_ok()
    {
        POSTED.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "system" fn callback(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    CALLBACKS.fetch_add(1, Ordering::Relaxed);
    if hwnd.is_invalid() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    // A destroyed window can no longer be inspected, so destroys always pass;
    // the cache ignores handles it does not track.
    if event != EVENT_OBJECT_DESTROY {
        // SAFETY: reading a style of any (possibly stale) HWND is harmless; it
        // returns 0 for an invalid handle and never sends a message.
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        if style & WS_CHILD.0 != 0 {
            return;
        }
    }
    post(hwnd, event);
}

impl Drop for WinEventHooks {
    fn drop(&mut self) {
        for h in self.hooks.drain(..) {
            // SAFETY: each handle came from SetWinEventHook and is unhooked once.
            let _ = unsafe { UnhookWinEvent(h) };
        }
    }
}
