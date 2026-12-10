//! Low-level keyboard hook thread. Owner: input.
//!
//! Runs `WH_KEYBOARD_LL` on its own thread at `THREAD_PRIORITY_TIME_CRITICAL`
//! with its own message pump. The callback converts `KBDLLHOOKSTRUCT` into a
//! [`whisk_core::keyfilter::KeyEvent`], runs the `KeyFilter` (kept in a
//! thread-local owned only by this thread, so there are no locks), returns 1 to
//! swallow or calls `CallNextHookEx`, and posts any Command with
//! `PostMessageW(router, WM_WHISK_HOOK_COMMAND, ..)`. It never allocates, locks,
//! logs, or blocks. If the UI thread is hung, posts queue up and the keyboard
//! keeps working; if the UI thread stops answering for longer than
//! [`UI_HUNG_AFTER_MS`], Alt+Tab is handed back to Windows (see [`ack_hook_command`]).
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
//! * Hook health check (every [`REFRESH_MS`] ms, only while no session is
//!   open): the hook is re-installed only on evidence that it was lost: the
//!   keyboard was used since the last check (`GetAsyncKeyState`'s "pressed
//!   since" bit) but the callback saw no event at all. A blind periodic
//!   re-install would move Whisk to the front of the hook chain every few
//!   seconds and take Alt+Tab away from any other program that installed a
//!   hook later on purpose (a remote desktop client, another switcher), and
//!   two such programs would take the keyboard from each other mid-session.
//!   If removing the old hook fails, Windows had already dropped it: that is
//!   counted as a lost hook and reported with `WM_WHISK_HOOK_STATUS`. The same
//!   tick drops keys the filter believes held that are not down any more (key
//!   releases missed while the secure desktop or an elevated window had the
//!   keyboard).
//! * Session lock / disconnect (`WM_WTSSESSION_CHANGE` on a message-only
//!   window): the filter is reset (an open session is cancelled); on unlock the
//!   key state is re-read and the hook is refreshed.
//! * Sticky session (Ctrl+Alt+Tab): a `WH_MOUSE_LL` hook lives only while it is
//!   open; a button press outside the switcher panel cancels the session (the
//!   click itself passes). The watchdog ends a sticky session when the UI
//!   thread stops answering, so the keyboard is never captured by a hung UI.
//!
//! Before a Tab that would open a session is swallowed, the modifiers are
//! confirmed with `GetAsyncKeyState` (non-blocking), so a modifier release the
//! hook never saw (secure desktop, elevated window, dropped events) cannot make
//! a plain Tab open a session or make Alt+Tab pass to Windows.
//!
//! Commands from the hook travel in `WM_WHISK_HOOK_COMMAND` with a sequence
//! number and the key's event time ([`pack_hook_command`]); the UI thread
//! acknowledges the sequence number ([`ack_hook_command`]) and drops commands
//! that waited too long in its queue (a hung UI must not replay a switch
//! seconds later).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use whisk_core::Command;
use whisk_core::keyfilter::{
    FilterState, InjectedPolicy, KeyDirection, KeyEvent, KeyFilter, KeyFilterConfig, KeySource, OWN_INJECTION_TAG,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::msg::{WM_WHISK_HOOK_COMMAND, WM_WHISK_HOOK_STATUS, WM_WHISK_QUIT};

/// Private thread messages of the hook thread (posted to its own queue, never to a window).
const HM_SESSION_OPENED: u32 = WM_APP + 0x40;
const HM_SET_CONFIG: u32 = WM_APP + 0x41;
/// The UI ended the session on its own (mouse click, control channel): return the filter to Idle.
const HM_END_SESSION: u32 = WM_APP + 0x42;
/// The callback ended a sticky session (Enter, Esc, click outside): remove the mouse hook.
const HM_SESSION_CLOSED: u32 = WM_APP + 0x43;

/// Session watchdog period (only runs while a session is open).
pub const SESSION_WATCH_MS: u32 = 100;
/// Hook health-check period (see the module docs; it re-installs only on evidence of loss).
pub const REFRESH_MS: u32 = 10_000;
/// A hook command older than this when the UI thread gets to it is stale
/// (the UI was hung or very busy). Stale Open and navigation commands are
/// dropped and a stale Commit becomes a Cancel, so nothing switches late.
pub const STALE_COMMAND_MS: u32 = 500;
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
    sticky_sessions: AtomicU64,
    mouse_dismissals: AtomicU64,
    stand_down_passes: AtomicU64,
    stale_dropped: AtomicU64,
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
    sticky_sessions: AtomicU64::new(0),
    mouse_dismissals: AtomicU64::new(0),
    stand_down_passes: AtomicU64::new(0),
    stale_dropped: AtomicU64::new(0),
    max_ns: AtomicU64::new(0),
    status: AtomicU32::new(HookStatus::NotStarted as u32),
    hist: [const { AtomicU32::new(0) }; BUCKETS],
};

/// Sequence number of the last hook command the UI thread handled (see
/// [`ack_hook_command`]). The hook numbers its posts from 1, so 0 means "none
/// yet", which equals "caught up" before the first post.
static UI_ACKED: AtomicU32 = AtomicU32::new(0);

/// Screen rectangle of the switcher panel (physical pixels), written by the UI
/// thread when it shows the window, read by the mouse hook of a sticky session.
static PANEL: [AtomicI32; 4] = [const { AtomicI32::new(0) }; 4];

/// Whether Alt+Tab is left to the foreground application right now (a remote
/// desktop or virtual machine window, or a full-screen Direct3D game). Written
/// by the UI thread on every foreground change, read by the hook callback.
static STAND_DOWN: AtomicBool = AtomicBool::new(false);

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
    pub sticky_sessions: u64,
    pub mouse_dismissals: u64,
    pub stand_down_passes: u64,
    pub stale_dropped: u64,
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
                "\"sticky_sessions\":{},\"mouse_dismissals\":{},\"stand_down_passes\":{},\"stale_dropped\":{},",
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
            self.sticky_sessions,
            self.mouse_dismissals,
            self.stand_down_passes,
            self.stale_dropped,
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
        sticky_sessions: STATS.sticky_sessions.load(Relaxed),
        mouse_dismissals: STATS.mouse_dismissals.load(Relaxed),
        stand_down_passes: STATS.stand_down_passes.load(Relaxed),
        stale_dropped: STATS.stale_dropped.load(Relaxed),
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

/// Call on the UI thread after handling each `WM_WHISK_HOOK_COMMAND`, with the
/// sequence number [`unpack_hook_command`] returned. Lets the hook thread tell
/// a hung UI thread from a busy one: if a posted command stays unacknowledged
/// for [`UI_HUNG_AFTER_MS`], the next Alt+Tab is passed to Windows and an open
/// sticky session is ended, so the keyboard keeps working. Tracking starts
/// with the first post; commands from other sources are never acknowledged
/// here, so they cannot hide a hang.
pub fn ack_hook_command(seq: u32) {
    UI_ACKED.store(seq, Relaxed);
}

/// Counts a stale hook command the UI dropped (for `ctl state`).
pub fn count_stale_drop() {
    STATS.stale_dropped.fetch_add(1, Relaxed);
}

/// Packs a hook command with its sequence number and event time (ms, the
/// `GetTickCount` clock) into `WM_WHISK_HOOK_COMMAND`'s words. Never allocates.
/// Layout: wParam = tag (16 bits) | seq << 16; lParam = arg (32 bits) | time << 32.
pub const fn pack_hook_command(cmd: Command, seq: u32, time: u32) -> (usize, isize) {
    let (tag, arg) = cmd.encode();
    let w = (tag & 0xFFFF) | ((seq as usize) << 16);
    let l = ((arg as u32 as u64) | ((time as u64) << 32)) as isize;
    (w, l)
}

/// Inverse of [`pack_hook_command`]: (command, sequence number, event time).
pub fn unpack_hook_command(w: usize, l: isize) -> Option<(Command, u32, u32)> {
    let l = l as u64;
    let cmd = Command::decode(w & 0xFFFF, (l & 0xFFFF_FFFF) as u32 as isize)?;
    Some((cmd, (w >> 16) as u32, (l >> 32) as u32))
}

/// The UI thread reports the panel's screen rectangle after showing it (for
/// the sticky session's click-outside rule).
pub fn set_panel_rect(left: i32, top: i32, right: i32, bottom: i32) {
    for (a, v) in PANEL.iter().zip([left, top, right, bottom]) {
        a.store(v, Relaxed);
    }
}

fn inside_panel(pt: POINT) -> bool {
    let [l, t, r, b] = [0, 1, 2, 3].map(|i| PANEL[i].load(Relaxed));
    pt.x >= l && pt.x < r && pt.y >= t && pt.y < b
}

/// The UI thread sets this when the foreground window should get Alt+Tab
/// itself (remote desktop, virtual machine, full-screen game).
pub fn set_stand_down(on: bool) {
    STAND_DOWN.store(on, Relaxed);
}

// ---------------------------------------------------------------------------
// Hook-thread state.

/// Whether the hook is currently registered with Windows.
#[derive(Clone, Copy, Debug)]
enum Install {
    Installed(HHOOK),
    NotInstalled,
}

/// The mouse hook of a sticky session.
#[derive(Clone, Copy, Debug)]
enum MouseWatch {
    Off,
    Installed(HHOOK),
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
    Responsive,
    Hung,
}

/// Tracks unacknowledged posts. `posted` is the sequence number of the last
/// post; `mark_*` is the last time the acknowledged number was seen to move
/// (or to be caught up), in `GetTickCount` ms.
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
    mouse: MouseWatch,
    ui: UiWatch,
    /// `GetLastInputInfo` tick at the last health check.
    last_input_tick: u32,
    /// `STATS.events` at the last health check.
    last_events: u64,
}

thread_local! {
    // Only the hook thread ever touches this. `const` init: no lazy allocation
    // and no destructor registration, so access from the callback is free.
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Whether a key is down right now, from the OS's asynchronous key state.
/// Non-blocking and allocation-free, so the hook callback may call it.
fn async_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions.
    (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
}

impl HookState {
    fn post(&mut self, cmd: Command, now: u32) -> bool {
        self.ui.before_post(now);
        let mut seq = self.ui.posted.wrapping_add(1);
        if seq == 0 {
            seq = 1; // 0 is "nothing acknowledged yet"
        }
        let (w, l) = pack_hook_command(cmd, seq, now);
        // SAFETY: PostMessageW never blocks and does not allocate; `router` may be
        // stale (UI thread gone), in which case the call just fails.
        let ok = unsafe { PostMessageW(Some(self.router), WM_WHISK_HOOK_COMMAND, WPARAM(w), LPARAM(l)) }.is_ok();
        if ok {
            self.ui.posted = seq;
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

        if direction == KeyDirection::Down && self.filter.would_open(ev.vk) {
            if STAND_DOWN.load(Relaxed) && source != KeySource::OwnInjection {
                // A remote desktop, VM or full-screen game is in front: it gets Alt+Tab.
                STATS.stand_down_passes.fetch_add(1, Relaxed);
                return false;
            }
            // Confirm the modifiers with the OS before a Tab can open a session:
            // releases the hook never saw (secure desktop, elevated window,
            // dropped events) would otherwise open a session on a plain Tab or
            // pass Alt+Tab to Windows. GetAsyncKeyState reads the state before
            // this event, never blocks and never allocates.
            let _ = self.filter.resync_keys(async_down);
        }

        let before = self.filter.state();
        let verdict = self.filter.on_key(ev);
        if verdict.swallow && self.ui.liveness(kb.time) == UiLiveness::Hung {
            // The UI thread is not answering: never capture keys for it. Alt+Tab
            // goes to Windows and an open session (held or sticky) ends; this
            // key passes, and keys swallowed earlier stay swallowed until released.
            STATS.ui_hung_bypasses.fetch_add(1, Relaxed);
            if let Some(cmd) = self.filter.hand_back(ev.vk, before) {
                self.post(cmd, kb.time);
            }
            return false;
        }
        if let Some(cmd) = verdict.command {
            if let Command::Open { .. } | Command::OpenSticky { .. } = cmd {
                crate::bench::probe::hook_open_key();
            }
            let opening = matches!(cmd, Command::Open { .. } | Command::OpenSticky { .. });
            if !self.post(cmd, kb.time) && opening {
                // The UI cannot be reached: hand Alt+Tab back to Windows.
                let _ = self.filter.hand_back(ev.vk, before);
                return false;
            }
        }
        if before == FilterState::Idle && self.filter.state().is_open() {
            if self.filter.state() == FilterState::Sticky {
                STATS.sticky_sessions.fetch_add(1, Relaxed);
            }
            // SAFETY: posting to our own thread queue never blocks.
            let _ = unsafe { PostThreadMessageW(self.thread_id, HM_SESSION_OPENED, WPARAM(0), LPARAM(0)) };
        }
        if before == FilterState::Sticky && !self.filter.state().is_open() {
            // SAFETY: posting to our own thread queue never blocks.
            let _ = unsafe { PostThreadMessageW(self.thread_id, HM_SESSION_CLOSED, WPARAM(0), LPARAM(0)) };
        }
        if verdict.swallow {
            STATS.swallowed.fetch_add(1, Relaxed);
        }
        verdict.swallow
    }

    /// A mouse button went down while a sticky session is open.
    fn on_mouse_button(&mut self, pt: POINT, time: u32) {
        if self.filter.state() != FilterState::Sticky || inside_panel(pt) {
            return;
        }
        STATS.mouse_dismissals.fetch_add(1, Relaxed);
        self.filter.end_session();
        self.post(Command::Cancel, time);
        // SAFETY: posting to our own thread queue never blocks.
        let _ = unsafe { PostThreadMessageW(self.thread_id, HM_SESSION_CLOSED, WPARAM(0), LPARAM(0)) };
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

/// The `WH_MOUSE_LL` callback, installed only while a sticky session is open.
/// Never swallows: a click outside the panel cancels the session and still
/// reaches whatever the user clicked.
unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
    {
        // SAFETY: for HC_ACTION, lparam points to a MSLLHOOKSTRUCT valid for this call.
        let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        STATE.with(|s| {
            if let Ok(mut guard) = s.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.on_mouse_button(ms.pt, ms.time);
            }
        });
    }
    // SAFETY: forwarding the arguments we were given, as the hook contract requires.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn install_mouse_hook(st: &mut HookState) {
    if let MouseWatch::Off = st.mouse {
        // SAFETY: plain Win32 calls; the callback is a 'static function in this module.
        let hook = unsafe {
            GetModuleHandleW(PCWSTR::null())
                .ok()
                .and_then(|m| SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), Some(m.into()), 0).ok())
        };
        if let Some(h) = hook {
            st.mouse = MouseWatch::Installed(h);
        }
    }
}

fn remove_mouse_hook(st: &mut HookState) {
    if let MouseWatch::Installed(h) = st.mouse {
        // SAFETY: our own hook handle.
        let _ = unsafe { UnhookWindowsHookEx(h) };
        st.mouse = MouseWatch::Off;
    }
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
            if let Some(cmd) = st.filter.resync_keys(async_down) {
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
    match st.filter.state() {
        FilterState::Idle => {
            disarm_session_watch(st);
            remove_mouse_hook(st);
        }
        FilterState::Session => {
            if !async_down(0x12) {
                // The Alt release never reached the hook (dropped by the OS).
                if let Some(cmd) = st.filter.resync_keys(async_down) {
                    STATS.watchdog_commits.fetch_add(1, Relaxed);
                    st.post(cmd, tick_now());
                }
                disarm_session_watch(st);
            }
        }
        FilterState::Sticky => {
            if st.ui.liveness(tick_now()) == UiLiveness::Hung {
                // Never leave the keyboard captured by a UI that does not answer.
                STATS.ui_hung_bypasses.fetch_add(1, Relaxed);
                st.filter.end_session();
                st.post(Command::Cancel, tick_now());
                disarm_session_watch(st);
                remove_mouse_hook(st);
            }
        }
    }
}

fn session_interrupted(st: &mut HookState) {
    STATS.session_resets.fetch_add(1, Relaxed);
    disarm_session_watch(st);
    remove_mouse_hook(st);
    if let Some(cmd) = st.filter.reset(|_| false) {
        st.post(cmd, tick_now());
    }
}

/// The periodic health check (see the module docs). Runs only while no session is open.
fn health_tick(st: &mut HookState) {
    if st.filter.state().is_open() {
        return;
    }
    // Keys the filter believes held but that are up now: their releases were missed.
    if !st.filter.all_released() {
        let _ = st.filter.resync_keys(async_down);
    }
    let input = last_input_tick();
    let events = STATS.events.load(Relaxed);
    let input_moved = input != st.last_input_tick;
    let hook_saw_nothing = events == st.last_events;
    // Read and clear every key's "pressed since the last call" bit. It is shared
    // with other callers, so it can miss a press (then no refresh: harmless)
    // but never invents one.
    let mut key_pressed = false;
    for vk in 0x08..0xFF {
        // SAFETY: GetAsyncKeyState has no preconditions.
        if unsafe { GetAsyncKeyState(vk) } & 1 != 0 {
            key_pressed = true;
        }
    }
    st.last_input_tick = input;
    st.last_events = events;
    if input_moved && hook_saw_nothing && key_pressed {
        refresh_hook(st);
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
                    st.filter.reset(async_down);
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

/// Starts the hook thread. `router` receives `WM_WHISK_HOOK_COMMAND` and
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
    filter.reset(async_down);
    STATE.with(|s| {
        *s.borrow_mut() = Some(HookState {
            filter,
            router,
            thread_id,
            install: Install::Installed(hook),
            watch: SessionWatch::Off,
            mouse: MouseWatch::Off,
            ui: UiWatch { posted: UI_ACKED.load(Relaxed), mark_acked: UI_ACKED.load(Relaxed), mark_time: tick_now() },
            last_input_tick: last_input_tick(),
            last_events: STATS.events.load(Relaxed),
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
                        let state = st.filter.state();
                        if state.is_open() {
                            arm_session_watch(st);
                        }
                        if state == FilterState::Sticky {
                            install_mouse_hook(st);
                        }
                        state.is_open()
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
                        remove_mouse_hook(st);
                    });
                    continue;
                }
                HM_SESSION_CLOSED => {
                    with_state(|st| {
                        if !st.filter.state().is_open() {
                            disarm_session_watch(st);
                            remove_mouse_hook(st);
                        }
                    });
                    continue;
                }
                HM_SET_CONFIG => {
                    let cfg = unpack_config(msg.wParam.0, msg.lParam.0);
                    with_state(|st| st.filter.set_config(cfg));
                    continue;
                }
                WM_TIMER if msg.wParam.0 == refresh_timer && refresh_timer != 0 => {
                    with_state(health_tick);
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
        remove_mouse_hook(&mut st);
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

    #[test]
    fn hook_command_roundtrip() {
        for (c, seq, t) in [
            (Command::Open { reverse: true }, 1u32, 0u32),
            (Command::OpenSticky { reverse: false }, 0xFFFF_FFFF, 0xFFFF_FFFF),
            (Command::Char('\u{10FFFF}'), 77, 123_456),
            (Command::PageDown, 5, 9),
        ] {
            let (w, l) = pack_hook_command(c, seq, t);
            assert_eq!(unpack_hook_command(w, l), Some((c, seq, t)));
        }
    }
}
