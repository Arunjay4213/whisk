//! Low-level keyboard hook thread. Owner: input.
//!
//! Runs `WH_KEYBOARD_LL` on its own thread at `THREAD_PRIORITY_TIME_CRITICAL`
//! with its own message pump. The callback converts `KBDLLHOOKSTRUCT` into a
//! [`whisk_core::keyfilter::KeyEvent`], runs the `KeyFilter` (kept in a
//! thread-local owned only by this thread, so there are no locks), returns 1 to
//! swallow or calls `CallNextHookEx`, and posts any Command with
//! `PostMessageW(router, WM_WHISK_COMMAND, ..)`. It never allocates, locks,
//! logs, or blocks. If the UI thread is hung, posts queue up and the keyboard
//! keeps working; if the UI thread stops answering for longer than
//! [`UI_HUNG_AFTER_MS`], Alt+Tab is handed back to Windows (see [`ack_command`]).
//!
//! Everything slow happens on the same thread but outside the callback, in the
//! message pump, triggered by thread messages the callback posts to itself:
//!
//! * Session opened: inject the menu-mask key (so the Alt release that ends a
//!   cancelled session does not open the menu bar of the window underneath) and
//!   arm the session watchdog.
//! * Session watchdog (every [`SESSION_WATCH_MS`] ms, only while a session is
//!   open): if Alt is no longer down but the hook never saw it released (the OS
//!   dropped the event), resynchronise, which commits the session.
//! * Hook refresh (every [`REFRESH_MS`] ms, but only if there was user input
//!   since the last refresh): install a fresh hook, then remove the old one.
//!   This repairs a hook Windows removed silently (LowLevelHooksTimeout, sleep,
//!   desktop switches) and keeps Whisk first in the hook chain. If removing the
//!   old hook fails, Windows had already dropped it: that is counted as a lost
//!   hook and reported with `WM_WHISK_HOOK_STATUS`.
//! * Session lock / disconnect (`WM_WTSSESSION_CHANGE` on a message-only
//!   window): the filter is reset (an open session is cancelled); on unlock the
//!   modifiers are re-read and the hook is refreshed.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use whisk_core::Command;
use whisk_core::keyfilter::{
    FilterState, InjectedPolicy, KeyDirection, KeyEvent, KeyFilter, KeyFilterConfig, KeySource, Modifiers,
    OWN_INJECTION_TAG,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::msg::{WM_WHISK_COMMAND, WM_WHISK_HOOK_STATUS, WM_WHISK_QUIT};

/// Private thread messages of the hook thread (posted to its own queue, never to a window).
const HM_SESSION_OPENED: u32 = WM_APP + 0x40;
const HM_SET_CONFIG: u32 = WM_APP + 0x41;
/// The UI ended the session on its own (mouse click, control channel): return the filter to Idle.
const HM_END_SESSION: u32 = WM_APP + 0x42;

/// Session watchdog period (only runs while a session is open).
pub const SESSION_WATCH_MS: u32 = 100;
/// Hook refresh period (skipped when there was no input since the last refresh).
pub const REFRESH_MS: u32 = 10_000;
/// The UI thread is considered hung when it has not acknowledged a posted
/// command for this long; Alt+Tab then goes to Windows instead of Whisk.
pub const UI_HUNG_AFTER_MS: u32 = 750;

/// Virtual key used as the menu mask: `0xE8` is unassigned, so no application
/// reacts to it, but it breaks the "Alt pressed and released alone" sequence
/// that would otherwise open the menu bar. Same technique as AutoHotkey's `vkE8`.
pub const MENU_MASK_VK: u16 = 0xE8;

// ---------------------------------------------------------------------------
// Statistics (lock-free; written by the hook thread, read by anyone).

/// Histogram resolution and range for the callback duration.
const BUCKET_NS: u64 = 100;
const BUCKETS: usize = 1024; // 0 .. 102.4 us; slower calls land in the last bucket

struct Stats {
    events: AtomicU64,
    swallowed: AtomicU64,
    commands_posted: AtomicU64,
    posts_failed: AtomicU64,
    ui_hung_bypasses: AtomicU64,
    refreshes: AtomicU64,
    hooks_lost: AtomicU64,
    watchdog_commits: AtomicU64,
    session_resets: AtomicU64,
    mask_keys: AtomicU64,
    max_ns: AtomicU64,
    /// [`HookStatus`] as u32.
    status: AtomicU32,
    hist: [AtomicU32; BUCKETS],
}

static STATS: Stats = Stats {
    events: AtomicU64::new(0),
    swallowed: AtomicU64::new(0),
    commands_posted: AtomicU64::new(0),
    posts_failed: AtomicU64::new(0),
    ui_hung_bypasses: AtomicU64::new(0),
    refreshes: AtomicU64::new(0),
    hooks_lost: AtomicU64::new(0),
    watchdog_commits: AtomicU64::new(0),
    session_resets: AtomicU64::new(0),
    mask_keys: AtomicU64::new(0),
    max_ns: AtomicU64::new(0),
    status: AtomicU32::new(HookStatus::NotStarted as u32),
    hist: [const { AtomicU32::new(0) }; BUCKETS],
};

/// Commands the UI thread has handled (see [`ack_command`]). 0 means "never
/// acknowledged", which disables hung-UI detection (safe default).
static UI_ACKED: AtomicU32 = AtomicU32::new(0);

/// Lifecycle of the keyboard hook, as reported by [`stats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HookStatus {
    NotStarted = 0,
    Installed = 1,
    /// Windows refused to install it (or to reinstall it after it was lost).
    Failed = 2,
    /// Unhooked by [`HookThread::stop`].
    Stopped = 3,
}

impl HookStatus {
    fn from_u32(v: u32) -> HookStatus {
        match v {
            1 => HookStatus::Installed,
            2 => HookStatus::Failed,
            3 => HookStatus::Stopped,
            _ => HookStatus::NotStarted,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            HookStatus::NotStarted => "not_started",
            HookStatus::Installed => "installed",
            HookStatus::Failed => "failed",
            HookStatus::Stopped => "stopped",
        }
    }
}

/// Snapshot of the hook counters. Durations are the callback's own work
/// (classification and posting), measured with the performance counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HookStats {
    pub status: Option<HookStatus>,
    pub events: u64,
    pub swallowed: u64,
    pub commands_posted: u64,
    pub posts_failed: u64,
    pub ui_hung_bypasses: u64,
    pub refreshes: u64,
    pub hooks_lost: u64,
    pub watchdog_commits: u64,
    pub session_resets: u64,
    pub mask_keys: u64,
    pub max_ns: u64,
    /// Upper bound of the bucket holding the median / 99th percentile (100 ns resolution).
    pub p50_ns: u64,
    pub p99_ns: u64,
}

impl HookStats {
    /// One JSON object, for the control channel's `state` response.
    pub fn to_json(self) -> String {
        format!(
            concat!(
                "{{\"status\":\"{}\",\"events\":{},\"swallowed\":{},\"commands_posted\":{},",
                "\"posts_failed\":{},\"ui_hung_bypasses\":{},\"refreshes\":{},\"hooks_lost\":{},",
                "\"watchdog_commits\":{},\"session_resets\":{},\"mask_keys\":{},",
                "\"callback_ns\":{{\"p50\":{},\"p99\":{},\"max\":{}}}}}"
            ),
            self.status.unwrap_or(HookStatus::NotStarted).name(),
            self.events,
            self.swallowed,
            self.commands_posted,
            self.posts_failed,
            self.ui_hung_bypasses,
            self.refreshes,
            self.hooks_lost,
            self.watchdog_commits,
            self.session_resets,
            self.mask_keys,
            self.p50_ns,
            self.p99_ns,
            self.max_ns,
        )
    }
}

/// Reads the hook counters (any thread; lock-free).
pub fn stats() -> HookStats {
    let mut counts = [0u32; BUCKETS];
    let mut total: u64 = 0;
    for (c, h) in counts.iter_mut().zip(STATS.hist.iter()) {
        *c = h.load(Relaxed);
        total += *c as u64;
    }
    let max_ns = STATS.max_ns.load(Relaxed);
    let percentile = |p: u64| -> u64 {
        if total == 0 {
            return 0;
        }
        let rank = (total * p).div_ceil(100);
        let mut seen = 0u64;
        for (i, c) in counts.iter().enumerate() {
            seen += *c as u64;
            if seen >= rank {
                return if i == BUCKETS - 1 { max_ns } else { ((i as u64 + 1) * BUCKET_NS).min(max_ns.max(BUCKET_NS)) };
            }
        }
        max_ns
    };
    HookStats {
        status: Some(HookStatus::from_u32(STATS.status.load(Relaxed))),
        events: STATS.events.load(Relaxed),
        swallowed: STATS.swallowed.load(Relaxed),
        commands_posted: STATS.commands_posted.load(Relaxed),
        posts_failed: STATS.posts_failed.load(Relaxed),
        ui_hung_bypasses: STATS.ui_hung_bypasses.load(Relaxed),
        refreshes: STATS.refreshes.load(Relaxed),
        hooks_lost: STATS.hooks_lost.load(Relaxed),
        watchdog_commits: STATS.watchdog_commits.load(Relaxed),
        session_resets: STATS.session_resets.load(Relaxed),
        mask_keys: STATS.mask_keys.load(Relaxed),
        max_ns,
        p50_ns: percentile(50),
        p99_ns: percentile(99),
    }
}

fn record_duration(ns: u64) {
    let i = ((ns / BUCKET_NS) as usize).min(BUCKETS - 1);
    STATS.hist[i].fetch_add(1, Relaxed);
    STATS.max_ns.fetch_max(ns, Relaxed);
}

/// Call on the UI thread after handling each `WM_WHISK_COMMAND` that came from
/// the hook. Lets the hook thread tell a hung UI thread from a busy one: if
/// commands stay unacknowledged for [`UI_HUNG_AFTER_MS`], the next Alt+Tab is
/// passed to Windows so the user can still switch windows. Never calling it
/// simply disables that fallback.
pub fn ack_command() {
    UI_ACKED.fetch_add(1, Relaxed);
}

// ---------------------------------------------------------------------------
// Hook-thread state.

/// Whether the hook is currently registered with Windows.
#[derive(Clone, Copy, Debug)]
enum Install {
    Installed(HHOOK),
    NotInstalled,
}

/// The session watchdog timer.
#[derive(Clone, Copy, Debug)]
enum SessionWatch {
    Off,
    Armed(usize),
}

/// What the hook thread believes about the UI thread's responsiveness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UiLiveness {
    /// The UI has never acknowledged a command: detection disabled.
    NotTracked,
    Responsive,
    Hung,
}

/// Tracks unacknowledged posts. `mark_*` is the last time the acknowledged
/// count was seen to move (or to be caught up), in `KBDLLHOOKSTRUCT.time` ms.
struct UiWatch {
    posted: u32,
    mark_acked: u32,
    mark_time: u32,
}

impl UiWatch {
    /// Called right before posting a command at event time `now`.
    fn before_post(&mut self, now: u32) {
        let acked = UI_ACKED.load(Relaxed);
        if acked == self.posted || acked != self.mark_acked {
            self.mark_acked = acked;
            self.mark_time = now;
        }
    }

    fn liveness(&mut self, now: u32) -> UiLiveness {
        let acked = UI_ACKED.load(Relaxed);
        if acked == 0 {
            return UiLiveness::NotTracked;
        }
        if acked == self.posted || acked != self.mark_acked {
            self.mark_acked = acked;
            self.mark_time = now;
            return UiLiveness::Responsive;
        }
        if now.wrapping_sub(self.mark_time) > UI_HUNG_AFTER_MS { UiLiveness::Hung } else { UiLiveness::Responsive }
    }
}

struct HookState {
    filter: KeyFilter,
    router: HWND,
    thread_id: u32,
    install: Install,
    watch: SessionWatch,
    ui: UiWatch,
    /// `GetLastInputInfo` tick at the last refresh.
    last_input_tick: u32,
}

thread_local! {
    // Only the hook thread ever touches this. `const` init: no lazy allocation
    // and no destructor registration, so access from the callback is free.
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

fn current_modifiers() -> Modifiers {
    // SAFETY: GetAsyncKeyState has no preconditions.
    let down = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    Modifiers { alt: down(0x12), shift: down(0x10), ctrl: down(0x11), win: down(0x5B) || down(0x5C) }
}

impl HookState {
    fn post(&mut self, cmd: Command, now: u32) -> bool {
        self.ui.before_post(now);
        let (w, l) = cmd.encode();
        // SAFETY: PostMessageW never blocks and does not allocate; `router` may be
        // stale (UI thread gone), in which case the call just fails.
        let ok = unsafe { PostMessageW(Some(self.router), WM_WHISK_COMMAND, WPARAM(w), LPARAM(l)) }.is_ok();
        if ok {
            self.ui.posted = self.ui.posted.wrapping_add(1);
            STATS.commands_posted.fetch_add(1, Relaxed);
        } else {
            STATS.posts_failed.fetch_add(1, Relaxed);
        }
        ok
    }

    /// The callback's whole decision. Returns `true` to swallow.
    fn on_event(&mut self, kb: &KBDLLHOOKSTRUCT) -> bool {
        STATS.events.fetch_add(1, Relaxed);
        let source = if kb.flags.0 & LLKHF_INJECTED.0 == 0 {
            KeySource::Physical
        } else if kb.dwExtraInfo == OWN_INJECTION_TAG {
            KeySource::OwnInjection
        } else {
            KeySource::Injected
        };
        let direction = if kb.flags.0 & LLKHF_UP.0 != 0 { KeyDirection::Up } else { KeyDirection::Down };
        let ev = KeyEvent { vk: (kb.vkCode & 0xFFFF) as u16, direction, source };

        let before = self.filter.state();
        let verdict = self.filter.on_key(ev);
        if let Some(cmd) = verdict.command {
            if let Command::Open { .. } = cmd {
                crate::bench::probe::hook_open_key();
                // Hand Alt+Tab back to Windows if Whisk's UI cannot respond.
                let hung = self.ui.liveness(kb.time) == UiLiveness::Hung;
                if hung || !self.post(cmd, kb.time) {
                    if hung {
                        STATS.ui_hung_bypasses.fetch_add(1, Relaxed);
                    }
                    let mods = self.filter.modifiers();
                    self.filter.reset(mods);
                    return false;
                }
            } else {
                self.post(cmd, kb.time);
            }
        }
        if before == FilterState::Idle && self.filter.state() == FilterState::Session {
            // SAFETY: posting to our own thread queue never blocks.
            let _ = unsafe { PostThreadMessageW(self.thread_id, HM_SESSION_OPENED, WPARAM(0), LPARAM(0)) };
        }
        if verdict.swallow {
            STATS.swallowed.fetch_add(1, Relaxed);
        }
        verdict.swallow
    }
}

/// The `WH_KEYBOARD_LL` callback.
unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let t0 = Instant::now();
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT that is valid
        // for the duration of this call.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // try_borrow_mut: the callback is never re-entered while it runs (it pumps
        // nothing), but if it ever were, passing the key is the safe answer.
        let swallow = STATE.with(|s| match s.try_borrow_mut() {
            Ok(mut guard) => guard.as_mut().is_some_and(|st| st.on_event(kb)),
            Err(_) => false,
        });
        record_duration(t0.elapsed().as_nanos() as u64);
        if swallow {
            return LRESULT(1);
        }
    }
    // SAFETY: forwarding the arguments we were given, as the hook contract requires.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn install_hook() -> Option<HHOOK> {
    // SAFETY: plain Win32 calls; the callback is a 'static function in this module.
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), Some(module.into()), 0).ok()
    }
}

fn post_status(router: HWND, installed: bool) {
    // SAFETY: non-blocking post; failure (UI gone) is irrelevant.
    let _ = unsafe { PostMessageW(Some(router), WM_WHISK_HOOK_STATUS, WPARAM(installed as usize), LPARAM(0)) };
}

/// Installs a new hook, then removes the old one. Both run on this thread
/// without pumping messages in between, so no event can see two hooks.
fn refresh_hook(st: &mut HookState) {
    let Some(new) = install_hook() else {
        // Keep the current hook (still registered as far as we know); with none, report failure.
        if let Install::NotInstalled = st.install {
            STATS.status.store(HookStatus::Failed as u32, Relaxed);
        }
        return;
    };
    STATS.refreshes.fetch_add(1, Relaxed);
    if let Install::Installed(old) = st.install {
        // SAFETY: `old` is a hook handle this thread installed.
        if unsafe { UnhookWindowsHookEx(old) }.is_err() {
            // Windows had already removed it silently: events were being lost.
            STATS.hooks_lost.fetch_add(1, Relaxed);
            post_status(st.router, false);
            post_status(st.router, true);
            // Keys released while unhooked were never seen.
            if let Some(cmd) = st.filter.resync(current_modifiers()) {
                st.post(cmd, tick_now());
            }
        }
    } else {
        post_status(st.router, true);
    }
    st.install = Install::Installed(new);
    crate::shell::panic::register_keyboard_hook(Some(new));
    STATS.status.store(HookStatus::Installed as u32, Relaxed);
}

fn tick_now() -> u32 {
    // SAFETY: no preconditions. Same clock as KBDLLHOOKSTRUCT.time.
    unsafe { GetTickCount() }
}

fn last_input_tick() -> u32 {
    let mut lii = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: lii is a valid, correctly sized out-parameter.
    let _ = unsafe { GetLastInputInfo(&mut lii) };
    lii.dwTime
}

fn with_state<R>(f: impl FnOnce(&mut HookState) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn arm_session_watch(st: &mut HookState) {
    if let SessionWatch::Off = st.watch {
        // SAFETY: thread timer (no window); WM_TIMER arrives in this thread's queue.
        let id = unsafe { SetTimer(None, 0, SESSION_WATCH_MS, None) };
        if id != 0 {
            st.watch = SessionWatch::Armed(id);
        }
    }
}

fn disarm_session_watch(st: &mut HookState) {
    if let SessionWatch::Armed(id) = st.watch {
        // SAFETY: killing our own thread timer.
        let _ = unsafe { KillTimer(None, id) };
        st.watch = SessionWatch::Off;
    }
}

/// One watchdog tick while a session is open.
fn session_watch_tick(st: &mut HookState) {
    if st.filter.state() == FilterState::Idle {
        disarm_session_watch(st);
        return;
    }
    let mods = current_modifiers();
    if !mods.alt {
        // The Alt release never reached the hook (dropped by the OS).
        if let Some(cmd) = st.filter.resync(mods) {
            STATS.watchdog_commits.fetch_add(1, Relaxed);
            st.post(cmd, tick_now());
        }
        disarm_session_watch(st);
    }
}

fn session_interrupted(st: &mut HookState) {
    STATS.session_resets.fetch_add(1, Relaxed);
    disarm_session_watch(st);
    if let Some(cmd) = st.filter.reset(Modifiers::default()) {
        st.post(cmd, tick_now());
    }
}

fn pack_config(c: KeyFilterConfig) -> (usize, isize) {
    let close = c.close_vk.map_or(0usize, |v| 0x1_0000 | v as usize);
    let injected = match c.injected {
        InjectedPolicy::Accept => 0usize,
        InjectedPolicy::Ignore => 1usize,
    };
    (close | (injected << 20), c.same_app_vk as isize)
}

fn unpack_config(w: usize, l: isize) -> KeyFilterConfig {
    KeyFilterConfig {
        close_vk: (w & 0x1_0000 != 0).then_some((w & 0xFFFF) as u16),
        same_app_vk: (l & 0xFFFF) as u16,
        injected: if (w >> 20) & 1 == 1 { InjectedPolicy::Ignore } else { InjectedPolicy::Accept },
    }
}

// ---------------------------------------------------------------------------
// Session-change window (message-only, on the hook thread).

unsafe extern "system" fn session_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_WTSSESSION_CHANGE {
        match wparam.0 as u32 {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                with_state(session_interrupted);
            }
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                with_state(|st| {
                    st.filter.reset(current_modifiers());
                    refresh_hook(st);
                });
            }
            _ => {}
        }
        return LRESULT(0);
    }
    // SAFETY: default handling with the arguments we were given.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_session_window() -> Option<HWND> {
    // SAFETY: registering a class and creating a message-only window on this
    // thread; all pointers are 'static or live for the call.
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        let class = w!("WhiskHookSession");
        let wc = WNDCLASSW { lpfnWndProc: Some(session_wndproc), hInstance: module.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // fails harmlessly if already registered (restart of the thread)
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
        Some(hwnd)
    }
}

// ---------------------------------------------------------------------------
// Thread lifecycle.

/// Running hook thread. Dropping it without [`HookThread::stop`] leaks the thread;
/// the process exit then removes the hook.
pub struct HookThread {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

/// Options beyond the key bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuMask {
    /// Inject [`MENU_MASK_VK`] when a session opens (default).
    On,
    /// Do not (only for tests that prove the mask is needed).
    Off,
}

/// Starts the hook thread. `router` receives `WM_WHISK_COMMAND` and
/// `WM_WHISK_HOOK_STATUS`. Returns once the hook is installed (or failed).
pub fn spawn(router: HWND, config: KeyFilterConfig) -> windows::core::Result<HookThread> {
    spawn_with(router, config, MenuMask::On)
}

/// [`spawn`] with an explicit menu-mask choice.
pub fn spawn_with(router: HWND, config: KeyFilterConfig, mask: MenuMask) -> windows::core::Result<HookThread> {
    let router_raw = router.0 as usize;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<u32, windows::core::Error>>(1);
    let join = std::thread::Builder::new()
        .name("whisk-hook".into())
        .stack_size(64 * 1024)
        .spawn(move || hook_thread_main(HWND(router_raw as *mut _), config, mask, tx))
        .map_err(|_| windows::core::Error::from_thread())?;
    match rx.recv() {
        Ok(Ok(thread_id)) => Ok(HookThread { thread_id, join: Some(join) }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err(windows::core::Error::from_thread()),
    }
}

fn hook_thread_main(
    router: HWND,
    config: KeyFilterConfig,
    mask: MenuMask,
    ready: std::sync::mpsc::SyncSender<Result<u32, windows::core::Error>>,
) {
    // SAFETY: plain Win32 calls on this thread with valid out-pointers.
    let thread_id = unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        // Create the message queue before anyone posts to it.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let Some(hook) = install_hook() else {
        STATS.status.store(HookStatus::Failed as u32, Relaxed);
        let _ = ready.send(Err(windows::core::Error::from_thread()));
        return;
    };
    crate::shell::panic::register_keyboard_hook(Some(hook));
    let mut filter = KeyFilter::new(config);
    // Alt may already be held (e.g. restart during a key press).
    filter.reset(current_modifiers());
    STATE.with(|s| {
        *s.borrow_mut() = Some(HookState {
            filter,
            router,
            thread_id,
            install: Install::Installed(hook),
            watch: SessionWatch::Off,
            ui: UiWatch { posted: 0, mark_acked: 0, mark_time: 0 },
            last_input_tick: last_input_tick(),
        })
    });
    STATS.status.store(HookStatus::Installed as u32, Relaxed);
    post_status(router, true);
    let session_wnd = create_session_window();
    // SAFETY: thread timer, delivered to this thread's queue.
    let refresh_timer = unsafe { SetTimer(None, 0, REFRESH_MS, None) };
    let _ = ready.send(Ok(thread_id));

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-parameter. GetMessageW returns -1 on error, 0 on WM_QUIT.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if r == 0 || r == -1 {
            break;
        }
        if msg.hwnd.0.is_null() {
            match msg.message {
                WM_WHISK_QUIT => break,
                HM_SESSION_OPENED => {
                    let open = with_state(|st| {
                        arm_session_watch(st);
                        st.filter.state() == FilterState::Session
                    });
                    if open == Some(true) && mask == MenuMask::On {
                        // Outside the callback: SendInput is allowed to take its time here.
                        if crate::activate::suppress_alt_menu_now() {
                            STATS.mask_keys.fetch_add(1, Relaxed);
                        }
                    }
                    continue;
                }
                HM_END_SESSION => {
                    with_state(|st| {
                        st.filter.end_session();
                        disarm_session_watch(st);
                    });
                    continue;
                }
                HM_SET_CONFIG => {
                    let cfg = unpack_config(msg.wParam.0, msg.lParam.0);
                    with_state(|st| st.filter.set_config(cfg));
                    continue;
                }
                WM_TIMER if msg.wParam.0 == refresh_timer && refresh_timer != 0 => {
                    with_state(|st| {
                        let input = last_input_tick();
                        if input != st.last_input_tick {
                            st.last_input_tick = input;
                            refresh_hook(st);
                        }
                    });
                    continue;
                }
                WM_TIMER => {
                    with_state(|st| match st.watch {
                        SessionWatch::Armed(id) if id == msg.wParam.0 => session_watch_tick(st),
                        _ => {}
                    });
                    continue;
                }
                _ => {}
            }
        }
        // SAFETY: standard dispatch of a message we just received.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Exit path: unhook first so the keyboard is never left captured.
    let state = STATE.with(|s| s.borrow_mut().take());
    if let Some(mut st) = state {
        disarm_session_watch(&mut st);
        if let Install::Installed(h) = st.install {
            crate::shell::panic::register_keyboard_hook(None);
            // SAFETY: our own hook handle.
            let _ = unsafe { UnhookWindowsHookEx(h) };
        }
    }
    STATS.status.store(HookStatus::Stopped as u32, Relaxed);
    // SAFETY: cleaning up this thread's own timer and window.
    unsafe {
        if refresh_timer != 0 {
            let _ = KillTimer(None, refresh_timer);
        }
        if let Some(h) = session_wnd {
            let _ = WTSUnRegisterSessionNotification(h);
            let _ = DestroyWindow(h);
        }
    }
    post_status(router, false);
}

impl HookThread {
    /// The hook thread's id (for diagnostics).
    pub fn thread_id(&self) -> u32 {
        self.thread_id
    }

    /// Applies new key bindings (config reload) without reinstalling the hook.
    pub fn set_config(&self, config: KeyFilterConfig) {
        let (w, l) = pack_config(config);
        // SAFETY: non-blocking post to the hook thread's queue.
        let _ = unsafe { PostThreadMessageW(self.thread_id, HM_SET_CONFIG, WPARAM(w), LPARAM(l)) };
    }

    /// The UI ended the session by itself (mouse click, control channel). The
    /// filter returns to Idle so Tab and letters are not swallowed with nothing
    /// on screen while Alt is still held. Never blocks.
    pub fn end_session(&self) {
        // SAFETY: non-blocking post to the hook thread's queue.
        let _ = unsafe { PostThreadMessageW(self.thread_id, HM_END_SESSION, WPARAM(0), LPARAM(0)) };
    }

    /// Unhooks and joins the thread.
    pub fn stop(mut self) {
        // SAFETY: non-blocking post; if the thread is already gone it fails harmlessly.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_WHISK_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        for c in [
            KeyFilterConfig::default(),
            KeyFilterConfig { close_vk: None, same_app_vk: 0xDC, injected: InjectedPolicy::Ignore },
            KeyFilterConfig { close_vk: Some(0x2E), same_app_vk: 0xC0, injected: InjectedPolicy::Accept },
        ] {
            let (w, l) = pack_config(c);
            assert_eq!(unpack_config(w, l), c);
        }
    }
}
