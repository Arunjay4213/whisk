//! The window cache: the current switchable windows in MRU order. Owner: winlist.
//!
//! Filled once at startup by enumeration, then kept current incrementally from
//! WinEvents (`winevents.rs`), so opening the switcher does no enumeration.
//!
//! # Eligibility (what Windows' own Alt+Tab shows)
//!
//! [`classify`] decides, in this order:
//! 1. the handle still exists and is a top-level window not owned by Whisk;
//! 2. it is not a shell surface (desktop, taskbar, a detached UWP `CoreWindow`,
//!    a hung-app `Ghost` window that duplicates the real one);
//! 3. `WS_EX_TOOLWINDOW` or `WS_EX_NOACTIVATE` exclude it unless `WS_EX_APPWINDOW`;
//! 4. an owned window (without `WS_EX_APPWINDOW`) is shown only when its root
//!    owner (`GA_ROOTOWNER`) is hidden: a visible owner already represents the
//!    group (dialogs, palettes), while windows owned by a hidden helper window
//!    (WinForms `ShowInTaskbar = false`, tray apps) are listed, as Windows does.
//!    Activating the owner's group is the activation module's job
//!    (`GetLastActivePopup` of the listed window);
//! 5. then the window must be visible and not DWM-cloaked. Untitled windows
//!    are listed like Windows does (the UI shows the app name).
//!
//! Windows that fail only step 5 are *parked*: they keep their MRU slot but are
//! not listed. This is what makes virtual desktop switches keep the order:
//! windows on another desktop are cloaked by the shell (`DWM_CLOAKED_SHELL`),
//! so they park when you leave a desktop and are listed again, in their old
//! MRU position, when you come back. Cloaking is therefore the current-desktop
//! filter; `IVirtualDesktopManager` is used only as an independent cross-check
//! in `--dump-windows`, because it is a cross-process COM call into Explorer
//! that could block the UI thread if Explorer hangs.
//!
//! UWP apps: the visible window is an `ApplicationFrameWindow` owned by
//! `ApplicationFrameHost.exe`; the app's `Windows.UI.Core.CoreWindow` is its
//! child while the app runs. The frame is listed (it carries the real title)
//! and the app identity comes from the frame's AppUserModelID, or from the
//! child CoreWindow's process. Detached top-level CoreWindows are never listed,
//! so each store app appears once.
//!
//! Titles come from `InternalGetWindowText`, which reads the kernel copy of the
//! title and never sends a message, so a hung app cannot block us.
//!
//! # State per tracked window
//!
//! Each tracked window is an [`Entry`] whose [`Presence`] is `Listed` or
//! `Parked(reason)`. Every WinEvent re-runs [`classify`] for its window and
//! applies one named transition ([`Transition`]). The listed slice handed to the
//! switcher is rebuilt from the entries only when it actually changed.

use std::collections::HashMap;

use whisk_core::{WindowId, WindowInfo};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WIN32_ERROR};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{FOLDERID_AppsFolder, IShellItem, KF_FLAG_DONT_VERIFY, SHCreateItemInKnownFolder, SIGDN_NORMALDISPLAY};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_DESTROY, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, EnumWindows, FindWindowExW, GA_ROOT, GA_ROOTOWNER, GW_OWNER,
    GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, InternalGetWindowText, IsIconic, IsWindow, IsWindowVisible,
    WS_CHILD, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::winevents::{self, EVENT_WHISK_NAMES_READY, EVENT_WHISK_RESYNC};

/// Upper bound on tracked windows (listed + parked). Parked hidden windows of
/// long-running apps could otherwise accumulate; the oldest are dropped first.
const MAX_ENTRIES: usize = 512;
/// `PKEY_AppUserModel_ID` ({9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5). Defined
/// here to avoid pulling in the whole `Win32_Storage_EnhancedStorage` feature.
const PKEY_APP_USER_MODEL_ID: windows::Win32::Foundation::PROPERTYKEY = windows::Win32::Foundation::PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

/// Why an otherwise eligible window is not listed right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkReason {
    /// Not visible (`IsWindowVisible` false); typically hidden to the tray.
    Hidden,
    /// DWM-cloaked: on another virtual desktop, or a suspended UWP frame.
    Cloaked,
}

/// Why a window is never a switcher candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ineligible {
    OwnProcess,
    Child,
    ShellSurface,
    ToolWindow,
    NoActivate,
    Owned,
}

/// The OS's view of one window right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    /// The handle no longer exists.
    Gone,
    Ineligible(Ineligible),
    Parked(ParkReason),
    Switchable,
}

/// Whether a tracked window is in the listed slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Listed,
    Parked(ParkReason),
}

/// The named transitions one classification can cause for one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transition {
    /// Untracked and not worth tracking.
    Ignore,
    /// Start tracking (new window) with this presence.
    Track(Presence),
    /// Tracked: refresh info and set this presence.
    Update(Presence),
    /// Tracked: stop tracking.
    Forget,
}

fn transition(tracked: bool, class: Classification) -> Transition {
    match (tracked, class) {
        (false, Classification::Switchable) => Transition::Track(Presence::Listed),
        // A hidden window we never listed is not worth remembering (every app has
        // dozens of hidden top-level helper windows). Cloaked ones are: they are
        // real windows on another desktop, and keep their MRU slot for when the
        // user comes back.
        (false, Classification::Parked(ParkReason::Hidden)) => Transition::Ignore,
        (false, Classification::Parked(r)) => Transition::Track(Presence::Parked(r)),
        (false, Classification::Gone | Classification::Ineligible(_)) => Transition::Ignore,
        (true, Classification::Switchable) => Transition::Update(Presence::Listed),
        (true, Classification::Parked(r)) => Transition::Update(Presence::Parked(r)),
        (true, Classification::Gone | Classification::Ineligible(_)) => Transition::Forget,
    }
}

struct Entry {
    hwnd: HWND,
    presence: Presence,
    info: WindowInfo,
}

/// Process identity, cached per pid while any window of the pid is tracked.
#[derive(Clone)]
struct ProcessIdentity {
    /// Lower-cased full image path ("" if the process could not be opened).
    image_key: String,
    /// Package AppUserModelID of the process, for packaged apps.
    aumid: Option<String>,
    /// File description or exe stem.
    exe_name: String,
}

/// UI-thread-owned cache.
pub struct WindowCache {
    /// Every tracked window, MRU order (listed and parked interleaved).
    entries: Vec<Entry>,
    /// The listed subset of `entries`, MRU order; index 0 is the foreground window.
    windows: Vec<WindowInfo>,
    /// The switcher's own window, always excluded (all windows of this process are).
    exclude: HWND,
    own_pid: u32,
    processes: HashMap<u32, ProcessIdentity>,
    /// AppUserModelID -> display name, resolved off the UI thread.
    names: NameResolver,
    /// A resync has been posted and not yet run (avoids posting a flood of them).
    resync: ResyncState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResyncState {
    Idle,
    Posted,
}

impl WindowCache {
    /// Builds the cache with a full enumeration (startup only).
    ///
    /// Initialises COM on the calling thread (apartment-threaded; an existing
    /// initialisation of either kind is fine) because the AppUserModelID and app
    /// name lookups use the shell.
    pub fn new(exclude: HWND) -> Self {
        // SAFETY: plain COM initialisation of this thread; never uninitialised
        // because the UI thread lives as long as the process.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let mut cache = WindowCache {
            entries: Vec::with_capacity(64),
            windows: Vec::with_capacity(64),
            exclude,
            // SAFETY: no preconditions.
            own_pid: unsafe { GetCurrentProcessId() },
            processes: HashMap::new(),
            names: NameResolver::new(),
            resync: ResyncState::Idle,
        };
        cache.refresh_all();
        cache.rebuild_listed();
        cache
    }

    /// Whether row 0 of [`WindowCache::windows`] is the foreground window (or
    /// owns it). `false` when the desktop, the taskbar or an unlisted tool
    /// window is in front; the switcher then selects row 0 on Open.
    pub fn foreground_is_first(&self) -> bool {
        let Some(first) = self.windows.first() else { return false };
        let first = HWND(first.id.0 as usize as *mut _);
        // SAFETY: no preconditions.
        let fg = unsafe { GetForegroundWindow() };
        !fg.is_invalid() && (fg == first || root_owner(fg) == first || root(fg) == first)
    }

    /// Moves a window Whisk just activated to the front of the MRU order at
    /// once, so an Alt+Tab queued before the foreground WinEvent arrives
    /// already sees the new order. Returns `true` if the listed slice changed.
    pub fn promote(&mut self, id: WindowId) -> bool {
        self.on_foreground(HWND(id.0 as usize as *mut _));
        self.rebuild_listed()
    }

    /// Current list, MRU order. Cheap: no OS calls.
    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    /// Applies one `WM_WHISK_WINEVENT` (`hwnd` from wParam, `event` from lParam).
    /// Returns `true` if the listed slice changed (the app then feeds
    /// `Command::WindowsChanged`).
    pub fn on_event(&mut self, hwnd: HWND, event: u32) -> bool {
        self.apply_names();
        match event {
            // Names were applied above.
            EVENT_WHISK_NAMES_READY => {}
            EVENT_WHISK_RESYNC => {
                self.resync = ResyncState::Idle;
                self.refresh_all();
            }
            EVENT_OBJECT_DESTROY => {
                if let Some(i) = self.position(hwnd) {
                    self.forget(i);
                }
            }
            EVENT_SYSTEM_FOREGROUND => self.on_foreground(hwnd),
            // Windows sends a minimised window to the bottom of the z-order, and
            // its own Alt+Tab lists it last; follow that.
            EVENT_SYSTEM_MINIMIZESTART => {
                self.apply(hwnd, classify(hwnd, self.exclude, self.own_pid));
                if let Some(i) = self.position(hwnd) {
                    let e = self.entries.remove(i);
                    self.entries.push(e);
                }
            }
            _ => self.apply(hwnd, classify(hwnd, self.exclude, self.own_pid)),
        }
        self.rebuild_listed()
    }

    /// Cheap pass over the tracked windows to run just before the switcher is
    /// shown: re-reads titles (we do not subscribe to the noisy NAMECHANGE
    /// event), minimised state and eligibility of every tracked window. No
    /// enumeration; measured 26-70 us for 8-14 tracked windows.
    /// If the foreground window is switchable but unknown, a resync is posted
    /// (it runs after the current message, so it never delays the show).
    /// Returns `true` if the listed slice changed.
    pub fn revalidate(&mut self) -> bool {
        self.apply_names();
        let mut i = 0;
        while i < self.entries.len() {
            let hwnd = self.entries[i].hwnd;
            let class = classify(hwnd, self.exclude, self.own_pid);
            match transition(true, class) {
                Transition::Forget => self.forget(i),
                Transition::Update(p) => {
                    self.update(i, p);
                    i += 1;
                }
                Transition::Ignore | Transition::Track(_) => i += 1,
            }
        }
        // SAFETY: no preconditions.
        let fg = unsafe { GetForegroundWindow() };
        // The real foreground goes first even if its WinEvent is still queued
        // (two Alt+Tabs with no gap between them).
        self.on_foreground(fg);
        if !fg.is_invalid()
            && self.position(fg).is_none()
            && self.position(root_owner(fg)).is_none()
            && classify(fg, self.exclude, self.own_pid) == Classification::Switchable
        {
            self.request_resync();
        }
        self.rebuild_listed()
    }

    /// Full re-enumeration (startup, recovery after display change, Explorer
    /// restart or a detected inconsistency). Keeps the MRU position of windows
    /// already tracked; new windows are added in z-order (a good MRU proxy)
    /// behind them, and the foreground window is moved to the front.
    pub fn refresh_all(&mut self) {
        let mut found: Vec<HWND> = Vec::with_capacity(256);
        // SAFETY: the callback only pushes into `found`, which outlives the call.
        let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM(&mut found as *mut Vec<HWND> as isize)) };
        // Drop tracked windows that no longer exist or are no longer eligible.
        let mut i = 0;
        while i < self.entries.len() {
            let hwnd = self.entries[i].hwnd;
            let class = if found.contains(&hwnd) { classify(hwnd, self.exclude, self.own_pid) } else { Classification::Gone };
            match transition(true, class) {
                Transition::Forget => self.forget(i),
                Transition::Update(p) => {
                    self.update(i, p);
                    i += 1;
                }
                Transition::Ignore | Transition::Track(_) => i += 1,
            }
        }
        for hwnd in found {
            if self.position(hwnd).is_some() {
                continue;
            }
            if let Transition::Track(p) = transition(false, classify(hwnd, self.exclude, self.own_pid)) {
                self.track_at(self.entries.len(), hwnd, p);
            }
        }
        // SAFETY: no preconditions.
        let fg = unsafe { GetForegroundWindow() };
        self.on_foreground(fg);
        self.prune_processes();
    }

    // ---- transitions -------------------------------------------------------

    fn on_foreground(&mut self, hwnd: HWND) {
        if hwnd.is_invalid() {
            return;
        }
        // The window itself (it may only now have become switchable).
        self.apply(hwnd, classify(hwnd, self.exclude, self.own_pid));
        let target = if self.position(hwnd).is_some() {
            Some(hwnd)
        } else {
            // A dialog or popup: credit its root owner. A UWP CoreWindow child
            // (or any child) reports focus for its top-level frame.
            [root_owner(hwnd), root(hwnd)].into_iter().find(|h| self.position(*h).is_some())
        };
        if let Some(i) = target.and_then(|h| self.position(h)) {
            let e = self.entries.remove(i);
            self.entries.insert(0, e);
        }
    }

    fn apply(&mut self, hwnd: HWND, class: Classification) {
        let pos = self.position(hwnd);
        match transition(pos.is_some(), class) {
            Transition::Ignore => {}
            Transition::Track(p) => {
                // New windows take the slot behind the foreground window, where
                // Windows' z-order puts them, unless they are the foreground.
                // SAFETY: no preconditions.
                let at = if unsafe { GetForegroundWindow() } == hwnd { 0 } else { self.entries.len().min(1) };
                self.track_at(at, hwnd, p);
            }
            Transition::Update(p) => self.update(pos.unwrap_or_default(), p),
            Transition::Forget => self.forget(pos.unwrap_or_default()),
        }
    }

    fn track_at(&mut self, at: usize, hwnd: HWND, presence: Presence) {
        let info = self.build_info(hwnd);
        self.entries.insert(at, Entry { hwnd, presence, info });
        if self.entries.len() > MAX_ENTRIES {
            // Drop the least recently used parked window (or the oldest at all).
            let victim = self.entries.iter().rposition(|e| e.presence != Presence::Listed).unwrap_or(self.entries.len() - 1);
            self.forget(victim);
        }
    }

    fn update(&mut self, i: usize, presence: Presence) {
        let e = &mut self.entries[i];
        e.presence = presence;
        let title = read_title(e.hwnd);
        if title != e.info.title {
            e.info.title = title;
        }
        // SAFETY: IsIconic is a plain state read on any handle.
        e.info.minimized = unsafe { IsIconic(e.hwnd) }.as_bool();
    }

    fn forget(&mut self, i: usize) {
        let e = self.entries.remove(i);
        let pid = e.info.pid;
        if !self.entries.iter().any(|x| x.info.pid == pid) {
            self.processes.remove(&pid);
        }
    }

    fn request_resync(&mut self) {
        if self.resync == ResyncState::Idle {
            self.resync = ResyncState::Posted;
            winevents::post_resync();
        }
    }

    fn position(&self, hwnd: HWND) -> Option<usize> {
        if hwnd.is_invalid() {
            return None;
        }
        self.entries.iter().position(|e| e.hwnd == hwnd)
    }

    fn prune_processes(&mut self) {
        let entries = &self.entries;
        self.processes.retain(|pid, _| entries.iter().any(|e| e.info.pid == *pid));
    }

    /// Rebuilds `windows` from the listed entries; allocates only on change.
    fn rebuild_listed(&mut self) -> bool {
        let listed = self.entries.iter().filter(|e| e.presence == Presence::Listed).map(|e| &e.info);
        let unchanged = listed.clone().count() == self.windows.len() && listed.clone().zip(&self.windows).all(|(a, b)| a == b);
        if unchanged {
            return false;
        }
        self.windows.clear();
        self.windows.extend(listed.cloned());
        true
    }

    // ---- identity ----------------------------------------------------------

    fn build_info(&mut self, hwnd: HWND) -> WindowInfo {
        let title = read_title(hwnd);
        // SAFETY: IsIconic is a plain state read.
        let minimized = unsafe { IsIconic(hwnd) }.as_bool();
        let mut pid = window_pid(hwnd);
        // UWP: the frame belongs to ApplicationFrameHost; the app is the child CoreWindow.
        if class_name(hwnd) == "ApplicationFrameWindow"
            && let Some(core_pid) = uwp_core_pid(hwnd, pid)
        {
            pid = core_pid;
        }
        let window_aumid = window_aumid(hwnd);
        let proc_id = self.process_identity(pid);
        let aumid = window_aumid.or(proc_id.aumid);
        let (app_key, app_name) = match aumid {
            Some(id) => {
                // While the package's display name is being looked up the app
                // line stays empty instead of flashing the exe name first.
                let name = match self.app_display_name(&id) {
                    Some(name) => name,
                    None if self.names.is_pending(&id) => String::new(),
                    None => proc_id.exe_name.clone(),
                };
                (id, name)
            }
            None if !proc_id.image_key.is_empty() => (proc_id.image_key, proc_id.exe_name),
            None => (format!("pid:{pid}"), String::new()),
        };
        WindowInfo { id: WindowId(hwnd.0 as usize as u64), title, app_name, app_key, pid, minimized }
    }

    fn process_identity(&mut self, pid: u32) -> ProcessIdentity {
        if let Some(p) = self.processes.get(&pid) {
            return p.clone();
        }
        let id = read_process_identity(pid);
        self.processes.insert(pid, id.clone());
        id
    }

    fn app_display_name(&mut self, aumid: &str) -> Option<String> {
        self.names.lookup(aumid)
    }

    /// Moves finished app-name lookups into the tracked windows.
    fn apply_names(&mut self) {
        for (aumid, name) in self.names.drain() {
            for e in self.entries.iter_mut().filter(|e| e.info.app_key == aumid) {
                match &name {
                    Some(name) => e.info.app_name.clone_from(name),
                    // The lookup failed: fall back to the exe's friendly name.
                    None if e.info.app_name.is_empty() => {
                        if let Some(p) = self.processes.get(&e.info.pid) {
                            e.info.app_name.clone_from(&p.exe_name);
                        }
                    }
                    None => {}
                }
            }
        }
    }

    /// Waits (bounded) for pending app-name lookups; for one-shot modes only.
    fn settle_names(&mut self, timeout: std::time::Duration) {
        let t = std::time::Instant::now();
        while self.names.any_pending() && t.elapsed() < timeout {
            std::thread::sleep(std::time::Duration::from_millis(2));
            self.apply_names();
        }
        self.apply_names();
        self.rebuild_listed();
    }
}

// ---- app display names, resolved on a worker thread --------------------------

/// Resolving a packaged app's display name through the shell's Apps folder
/// costs about 20 ms and loads the packaging and resource stack the first
/// time, so it never runs on the UI thread: a new window is listed at once
/// with its exe's file description, and the proper name ("Calculator",
/// "File Explorer") replaces it when the worker posts `EVENT_WHISK_NAMES_READY`.
/// Results are cached per AppUserModelID for the life of the process.
struct NameResolver {
    lookups: HashMap<String, NameLookup>,
    worker: NameWorker,
}

enum NameLookup {
    Pending,
    Resolved(Option<String>),
}

type NameInbox = std::sync::Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>;

enum NameWorker {
    NotStarted,
    Running { tx: std::sync::mpsc::Sender<String>, inbox: NameInbox },
    /// The thread could not be created: resolve inline instead.
    Unavailable,
}

impl NameResolver {
    fn new() -> Self {
        NameResolver { lookups: HashMap::new(), worker: NameWorker::NotStarted }
    }

    /// The name if known; otherwise queues a lookup and returns `None`.
    fn lookup(&mut self, aumid: &str) -> Option<String> {
        match self.lookups.get(aumid) {
            Some(NameLookup::Resolved(n)) => return n.clone(),
            Some(NameLookup::Pending) => return None,
            None => {}
        }
        if self.lookups.len() > 256 {
            self.lookups.retain(|_, l| matches!(l, NameLookup::Pending));
        }
        if let NameWorker::NotStarted = self.worker {
            self.worker = start_name_worker();
        }
        match &self.worker {
            NameWorker::Running { tx, .. } if tx.send(aumid.to_owned()).is_ok() => {
                self.lookups.insert(aumid.to_owned(), NameLookup::Pending);
                None
            }
            _ => {
                self.worker = NameWorker::Unavailable;
                let n = apps_folder_name(aumid);
                self.lookups.insert(aumid.to_owned(), NameLookup::Resolved(n.clone()));
                n
            }
        }
    }

    /// Finished lookups since the last call (recorded as resolved).
    fn drain(&mut self) -> Vec<(String, Option<String>)> {
        let NameWorker::Running { inbox, .. } = &self.worker else { return Vec::new() };
        let done = std::mem::take(&mut *inbox.lock().unwrap_or_else(|p| p.into_inner()));
        for (aumid, name) in &done {
            self.lookups.insert(aumid.clone(), NameLookup::Resolved(name.clone()));
        }
        done
    }

    fn is_pending(&self, aumid: &str) -> bool {
        matches!(self.lookups.get(aumid), Some(NameLookup::Pending))
    }

    fn any_pending(&self) -> bool {
        self.lookups.values().any(|l| matches!(l, NameLookup::Pending))
    }
}

fn start_name_worker() -> NameWorker {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let inbox: NameInbox = Default::default();
    let out = inbox.clone();
    let spawned = std::thread::Builder::new().name("whisk-appnames".into()).stack_size(256 * 1024).spawn(move || {
        // SAFETY: COM for this worker thread (multithreaded apartment: it has no
        // message loop). Shell item lookups are free-threaded.
        let _ = unsafe { CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        // Ends when the cache (the sender) is dropped.
        for aumid in rx {
            let name = apps_folder_name(&aumid);
            out.lock().unwrap_or_else(|p| p.into_inner()).push((aumid, name));
            winevents::post_names_ready();
        }
    });
    match spawned {
        Ok(_) => NameWorker::Running { tx, inbox },
        Err(_) => NameWorker::Unavailable,
    }
}

// ---- free functions: OS reads, all non-blocking ------------------------------

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<HWND> passed by refresh_all/dump, alive for the call.
    let found = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    found.push(hwnd);
    BOOL(1)
}

fn root_owner(hwnd: HWND) -> HWND {
    // SAFETY: GetAncestor is a plain read; returns null for invalid handles.
    unsafe { GetAncestor(hwnd, GA_ROOTOWNER) }
}

fn root(hwnd: HWND) -> HWND {
    // SAFETY: as above.
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: writes one u32 we own.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buffer is ours; GetClassNameW never sends messages.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Title without sending a message (safe against hung apps), trimmed.
fn read_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buffer is ours; InternalGetWindowText reads the kernel-side title.
    let n = unsafe { InternalGetWindowText(hwnd, &mut buf) }.max(0) as usize;
    let s = String::from_utf16_lossy(&buf[..n]);
    let t = s.trim();
    if t.len() == s.len() { s } else { t.to_owned() }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes a DWORD into our u32.
    let ok = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4) };
    ok.is_ok() && cloaked != 0
}

/// Shell surfaces that are top-level, visible and unowned but never in Alt+Tab.
fn is_shell_surface(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            // Detached UWP core windows (shell flyouts, Start, suspended apps):
            // the ApplicationFrameWindow represents the app.
            | "Windows.UI.Core.CoreWindow"
            // Hung-app replacement window; the real window stays listed.
            | "Ghost"
    )
}

/// Whether Windows' Alt+Tab would show `hwnd`.
pub fn is_switchable(hwnd: HWND) -> bool {
    // SAFETY: no preconditions.
    let own = unsafe { GetCurrentProcessId() };
    classify(hwnd, HWND::default(), own) == Classification::Switchable
}

/// Full eligibility decision for one window. Only plain user32/DWM reads: no
/// message is sent to the window, so this cannot block on a hung app.
pub fn classify(hwnd: HWND, exclude: HWND, own_pid: u32) -> Classification {
    // SAFETY: IsWindow is a plain handle check.
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Classification::Gone;
    }
    if hwnd == exclude || window_pid(hwnd) == own_pid {
        return Classification::Ineligible(Ineligible::OwnProcess);
    }
    // SAFETY: style reads on a valid handle.
    let (style, ex) = unsafe { (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32) };
    if style & WS_CHILD.0 != 0 || root(hwnd) != hwnd {
        return Classification::Ineligible(Ineligible::Child);
    }
    if is_shell_surface(&class_name(hwnd)) {
        return Classification::Ineligible(Ineligible::ShellSurface);
    }
    let app_window = ex & WS_EX_APPWINDOW.0 != 0;
    if !app_window {
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return Classification::Ineligible(Ineligible::ToolWindow);
        }
        if ex & WS_EX_NOACTIVATE.0 != 0 {
            return Classification::Ineligible(Ineligible::NoActivate);
        }
        // SAFETY: GetWindow(GW_OWNER) is a plain read; Err means unowned.
        if let Some(owner) = top_owner(hwnd) {
            // SAFETY: plain read.
            if unsafe { IsWindowVisible(owner) }.as_bool() {
                return Classification::Ineligible(Ineligible::Owned);
            }
        }
    }
    // SAFETY: plain read.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return Classification::Parked(ParkReason::Hidden);
    }
    if is_cloaked(hwnd) {
        return Classification::Parked(ParkReason::Cloaked);
    }
    Classification::Switchable
}

/// The last window of the `GW_OWNER` chain, if `hwnd` is owned. Walked by hand
/// instead of `GA_ROOTOWNER` because that also follows `GetParent`, which for
/// a window owned by a hidden helper parked under `HWND_MESSAGE` (WinForms
/// `ShowInTaskbar = false`) ends at a window that reports visible.
fn top_owner(hwnd: HWND) -> Option<HWND> {
    let mut owner = None;
    let mut cur = hwnd;
    for _ in 0..32 {
        // SAFETY: plain read; Err means no owner.
        match unsafe { GetWindow(cur, GW_OWNER) } {
            Ok(o) if !o.is_invalid() && o != cur => {
                owner = Some(o);
                cur = o;
            }
            _ => break,
        }
    }
    owner
}

/// pid of the app inside a UWP frame (its child CoreWindow), if attached.
fn uwp_core_pid(frame: HWND, frame_pid: u32) -> Option<u32> {
    let mut after: Option<HWND> = None;
    for _ in 0..8 {
        // SAFETY: FindWindowExW enumerates children by class; no messages are sent.
        let child = unsafe { FindWindowExW(Some(frame), after, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) }.ok()?;
        let pid = window_pid(child);
        if pid != 0 && pid != frame_pid {
            return Some(pid);
        }
        after = Some(child);
    }
    None
}

/// The window's explicit AppUserModelID (set by the app or the UWP frame host).
fn window_aumid(hwnd: HWND) -> Option<String> {
    // SAFETY: COM is initialised on this thread (WindowCache::new / dump). The
    // property store reads window properties; no message is sent to the window.
    // The PROPVARIANT string is freed with CoTaskMemFree.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let mut pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = PropVariantToStringAlloc(&pv).ok();
        let _ = windows::Win32::System::Com::StructuredStorage::PropVariantClear(&mut pv);
        let s = s?;
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        out.filter(|v| !v.is_empty())
    }
}

/// Display name of an app from the shell's Apps folder ("File Explorer", "Calculator").
fn apps_folder_name(aumid: &str) -> Option<String> {
    let wide: Vec<u16> = aumid.encode_utf16().chain(Some(0)).collect();
    // SAFETY: COM is initialised; `wide` is NUL-terminated and outlives the call;
    // the returned string is freed with CoTaskMemFree.
    unsafe {
        let item: IShellItem = SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DONT_VERIFY, PCWSTR(wide.as_ptr())).ok()?;
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let out = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        out.filter(|n| !n.is_empty() && n != aumid)
    }
}

struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: handle came from OpenProcess and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn read_process_identity(pid: u32) -> ProcessIdentity {
    // SAFETY: limited-information access works for most processes (also elevated
    // ones) without privileges; failure is handled.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return ProcessIdentity { image_key: String::new(), aumid: None, exe_name: String::new() };
    };
    let h = ProcessHandle(h);
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buffer and length are ours.
    let path = match unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) } {
        Ok(()) => String::from_utf16_lossy(&buf[..len as usize]),
        Err(_) => String::new(),
    };
    let mut abuf = [0u16; 131];
    let mut alen = abuf.len() as u32;
    // SAFETY: buffer and length are ours.
    let aumid = (unsafe { GetApplicationUserModelId(h.0, &mut alen, Some(PWSTR(abuf.as_mut_ptr()))) } == WIN32_ERROR(0))
        .then(|| String::from_utf16_lossy(&abuf[..(alen as usize).saturating_sub(1)]))
        .filter(|s| !s.is_empty());
    let [description, product] = version_strings(&path, ["FileDescription", "ProductName"]);
    let exe_name = whisk_core::appname::friendly_name(description.as_deref(), product.as_deref(), &path);
    ProcessIdentity { image_key: path.to_lowercase(), aumid, exe_name }
}

/// Strings (`FileDescription`, `ProductName`, ...) from the exe's version
/// resource, each in the first language that has it. Reads the file once.
fn version_strings<const N: usize>(path: &str, names: [&str; N]) -> [Option<String>; N] {
    let mut out = [const { None }; N];
    if path.is_empty() {
        return out;
    }
    let wpath: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated path; reads a file's version resource.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(wpath.as_ptr()), None) };
    if size == 0 {
        return out;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: `data` has `size` bytes.
    if unsafe { GetFileVersionInfoW(PCWSTR(wpath.as_ptr()), None, size, data.as_mut_ptr() as *mut _) }.is_err() {
        return out;
    }
    let mut langs: Vec<(u16, u16)> = Vec::new();
    let mut p: *mut core::ffi::c_void = core::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: VerQueryValueW returns a pointer into `data`, valid while `data` lives.
    if unsafe { VerQueryValueW(data.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut p, &mut n) }.as_bool() && !p.is_null() {
        let count = n as usize / 4;
        // SAFETY: the translation table is `n` bytes of (u16 lang, u16 codepage) pairs inside `data`.
        let table = unsafe { core::slice::from_raw_parts(p as *const u16, count * 2) };
        langs.extend(table.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])));
    }
    langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    for (slot, name) in out.iter_mut().zip(names) {
        for &(lang, cp) in &langs {
            let key: Vec<u16> = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{name}").encode_utf16().chain(Some(0)).collect();
            let mut v: *mut core::ffi::c_void = core::ptr::null_mut();
            let mut vlen = 0u32;
            // SAFETY: as above; `vlen` is in characters including the NUL.
            if unsafe { VerQueryValueW(data.as_ptr() as *const _, PCWSTR(key.as_ptr()), &mut v, &mut vlen) }.as_bool() && !v.is_null() && vlen > 1 {
                // SAFETY: `vlen` UTF-16 units inside `data`.
                let s = unsafe { core::slice::from_raw_parts(v as *const u16, vlen as usize) };
                let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                let d = String::from_utf16_lossy(&s[..end]).trim().to_owned();
                if !d.is_empty() {
                    *slot = Some(d);
                    break;
                }
            }
        }
    }
    out
}

/// Reads title, app name, app key, pid and minimised state for one window
/// (uncached; the cache uses its own per-process cache).
pub fn window_info(id: WindowId) -> Option<WindowInfo> {
    let hwnd = HWND(id.0 as usize as *mut _);
    // SAFETY: plain handle check.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut scratch = WindowCache {
        entries: Vec::new(),
        windows: Vec::new(),
        exclude: HWND::default(),
        own_pid: 0,
        processes: HashMap::new(),
        names: NameResolver::new(),
        resync: ResyncState::Idle,
    };
    Some(scratch.build_info(hwnd))
}

/// `--dump-windows`: enumerate and print the list as a JSON array to stdout.
///
/// Diagnostics go to stderr. Environment knobs (for tests):
/// - `WHISK_DUMP_ALL=1`: also list every visible top-level window that was
///   excluded, with the reason, on stderr.
/// - `WHISK_DUMP_WATCH_MS=N`: after the initial enumeration, install the
///   WinEvent hooks and keep the cache current for N ms, printing one stderr
///   line per change (the first titles in MRU order), then print the final
///   list and the CPU time the process used while watching.
pub fn dump_windows_json() -> std::process::ExitCode {
    dump::run()
}

mod dump {
    use super::*;
    use std::cell::RefCell;
    use std::fmt::Write as _;
    use std::time::Instant;
    use windows::Win32::Foundation::{FILETIME, LRESULT, WPARAM};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
        PostQuitMessage, RegisterClassW, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_TIMER, WNDCLASSW,
    };

    use crate::msg::WM_WHISK_WINEVENT;

    thread_local! {
        static WATCH: RefCell<Option<(WindowCache, Instant)>> = const { RefCell::new(None) };
    }

    fn private_bytes() -> usize {
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        // SAFETY: the EX struct starts with PROCESS_MEMORY_COUNTERS; cb says its size.
        let _ = unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32)
        };
        c.PrivateUsage
    }

    fn cpu_100ns() -> u64 {
        let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: four out-params we own.
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
        let f = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        f(k) + f(u)
    }

    fn json_str(out: &mut String, s: &str) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }

    fn print_list(cache: &WindowCache) {
        // SAFETY: COM is initialised on this thread; the manager is only a cross-check.
        let vdm: Option<IVirtualDesktopManager> = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
        let mut out = String::from("[\n");
        for (i, w) in cache.windows().iter().enumerate() {
            let hwnd = HWND(w.id.0 as usize as *mut _);
            // SAFETY: COM call on a window handle; errors map to null.
            let on_desktop = vdm.as_ref().and_then(|m| unsafe { m.IsWindowOnCurrentVirtualDesktop(hwnd) }.ok()).map(|b| b.as_bool());
            out.push_str("  {\"id\":");
            let _ = write!(out, "{}, \"hwnd\":\"0x{:x}\", \"title\":", w.id.0, w.id.0);
            json_str(&mut out, &w.title);
            out.push_str(", \"app_name\":");
            json_str(&mut out, &w.app_name);
            out.push_str(", \"app_key\":");
            json_str(&mut out, &w.app_key);
            let _ = write!(out, ", \"pid\":{}, \"minimized\":{}, \"class\":", w.pid, w.minimized);
            json_str(&mut out, &class_name(hwnd));
            let _ = write!(
                out,
                ", \"on_current_desktop\":{}}}{}",
                on_desktop.map_or("null".to_owned(), |b| b.to_string()),
                if i + 1 < cache.windows().len() { "," } else { "" }
            );
            out.push('\n');
        }
        out.push(']');
        println!("{out}");
    }

    fn print_excluded(cache: &WindowCache) {
        let mut found: Vec<HWND> = Vec::new();
        // SAFETY: as in refresh_all.
        let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM(&mut found as *mut Vec<HWND> as isize)) };
        for hwnd in found {
            // SAFETY: plain read.
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                continue;
            }
            let c = classify(hwnd, cache.exclude, cache.own_pid);
            if c == Classification::Switchable {
                continue;
            }
            eprintln!("excluded 0x{:x} {:?} class={:?} pid={} title={:?}", hwnd.0 as usize, c, class_name(hwnd), window_pid(hwnd), read_title(hwnd));
        }
    }

    fn top_titles(cache: &WindowCache) -> String {
        cache.windows().iter().take(6).map(|w| format!("{:?}", w.title.chars().take(40).collect::<String>())).collect::<Vec<_>>().join(", ")
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_WHISK_WINEVENT => {
                WATCH.with_borrow_mut(|w| {
                    if let Some((cache, t0)) = w.as_mut()
                        && cache.on_event(HWND(wparam.0 as *mut _), lparam.0 as u32)
                    {
                        eprintln!("t={}ms event=0x{:x} -> [{}]", t0.elapsed().as_millis(), lparam.0, top_titles(cache));
                    }
                });
                LRESULT(0)
            }
            WM_TIMER => {
                // SAFETY: our own window and timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), 1);
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            // SAFETY: default handling for our own window.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// Times one call and the private-memory change it caused.
    fn probe<T>(label: &str, f: impl FnOnce() -> T) -> T {
        let m = private_bytes();
        let t = Instant::now();
        let r = f();
        eprintln!("winlist probe: {label}: {:.2} ms, private {:+} KB", t.elapsed().as_secs_f64() * 1e3, (private_bytes() as isize - m as isize) / 1024);
        r
    }

    pub fn run() -> std::process::ExitCode {
        if std::env::var_os("WHISK_DUMP_PROBE").is_some() {
            // SAFETY: COM init for the probes below, as WindowCache::new does.
            let _ = probe("CoInitializeEx", || unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) });
            // SAFETY: no preconditions.
            let fg = unsafe { GetForegroundWindow() };
            probe("window_aumid cold", || window_aumid(fg));
            probe("window_aumid warm", || window_aumid(fg));
            probe("process identity cold", || read_process_identity(window_pid(fg)).exe_name);
            probe("process identity warm", || read_process_identity(window_pid(fg)).exe_name);
            probe("apps_folder_name cold", || apps_folder_name("Microsoft.Windows.Explorer"));
            probe("apps_folder_name warm", || apps_folder_name("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
            probe("apps_folder_name miss", || apps_folder_name("No.Such.App"));
        }
        let mem0 = private_bytes();
        let t = Instant::now();
        let mut cache = WindowCache::new(HWND::default());
        let build = t.elapsed();
        let t = Instant::now();
        cache.settle_names(std::time::Duration::from_secs(3));
        let names = t.elapsed();
        let mem1 = private_bytes();
        let t = Instant::now();
        const REPS: u32 = 200;
        for _ in 0..REPS {
            cache.revalidate();
        }
        let reval = t.elapsed() / REPS;
        eprintln!(
            "winlist: {} listed, {} tracked, startup build {:.2} ms (+{:.2} ms app names on the worker), revalidate {:.1} us, private bytes {} KB -> {} KB",
            cache.windows().len(),
            cache.entries.len(),
            build.as_secs_f64() * 1e3,
            names.as_secs_f64() * 1e3,
            reval.as_secs_f64() * 1e6,
            mem0 / 1024,
            mem1 / 1024
        );
        if std::env::var_os("WHISK_DUMP_ALL").is_some() {
            for e in cache.entries.iter().filter(|e| e.presence != Presence::Listed) {
                eprintln!("parked 0x{:x} {:?} class={:?} title={:?}", e.hwnd.0 as usize, e.presence, class_name(e.hwnd), e.info.title);
            }
            print_excluded(&cache);
        }
        if let Some(ms) = std::env::var("WHISK_DUMP_WATCH_MS").ok().and_then(|v| v.parse::<u32>().ok()) {
            cache = watch(cache, ms);
        }
        print_list(&cache);
        std::process::ExitCode::SUCCESS
    }

    fn watch(cache: WindowCache, ms: u32) -> WindowCache {
        // SAFETY: registers a class and creates a message-only window owned by this
        // thread; the message loop below runs until the timer posts WM_QUIT.
        unsafe {
            let class = w!("WhiskWinlistWatch");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let Ok(router) = CreateWindowExW(WINDOW_EX_STYLE(0), class, PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
            else {
                eprintln!("winlist: could not create the watch window");
                return cache;
            };
            let hooks = match winevents::install(router) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("winlist: hook install failed: {e}");
                    return cache;
                }
            };
            WATCH.with_borrow_mut(|w| *w = Some((cache, Instant::now())));
            let cpu0 = cpu_100ns();
            let mem0 = private_bytes();
            SetTimer(Some(router), 1, ms, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let cpu = cpu_100ns() - cpu0;
            drop(hooks);
            let (cb, posted) = winevents::stats();
            eprintln!(
                "winlist watch: {} ms, cpu {:.1} ms ({:.4}%), callbacks {}, posted {}, private bytes {} KB -> {} KB",
                ms,
                cpu as f64 / 1e4,
                cpu as f64 / 1e4 / ms as f64 * 100.0,
                cb,
                posted,
                mem0 / 1024,
                private_bytes() / 1024
            );
            let cache = WATCH.with_borrow_mut(|w| w.take()).map(|(c, _)| c);
            let mut cache = cache.expect("watch cache");
            let t = Instant::now();
            cache.revalidate();
            eprintln!("winlist: final revalidate {:.1} us", t.elapsed().as_secs_f64() * 1e6);
            cache
        }
    }
}
