//! The shell window: a hidden top-level window on the UI thread that owns the
//! notification-area icon, its menu, tray notifications, the config watcher
//! and second-instance signals. Owner: shell.
//!
//! Why a separate top-level window and not the app's router: the router is a
//! message-only window, and message-only windows never receive broadcasts such
//! as `TaskbarCreated` (sent when Explorer restarts) or `WM_SETTINGCHANGE`.
//!
//! Everything the app must act on is posted to the router as
//! [`super::WM_WHISK_SHELL`] with a [`super::ShellEvent`] in wParam, so the
//! app never runs inside this window's message handling.
//!
//! State lives in a thread-local `RefCell` (this window and its state belong to
//! the UI thread). It is never borrowed across a modal loop (the menu or the
//! About dialog), so messages that arrive during those loops are handled normally.

use std::cell::RefCell;

use whisk_core::config::{Config, ConfigWarning};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::UI::Controls::{
    LIM_LARGE, LIM_SMALL, LoadIconMetric, TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG,
    TDCBF_CLOSE_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_HICON_MAIN, TDN_CREATED, TDN_DESTROYED,
    TaskDialogIndirect,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIIF_WARNING,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

use super::config_file::{self, Loaded, Watcher};
use super::paths::wide;
use super::{autostart, logging, panic, post_event, ShellEvent};
use crate::msg::WM_WHISK_TRAY;

pub const WINDOW_CLASS: &str = "WhiskShell";
/// Registered message a second start posts to the running instance.
pub const SECOND_INSTANCE_MESSAGE: &str = "Whisk.SecondInstance";
/// Posted by the config watcher thread to the shell window (private to shell).
pub const WM_WHISK_CONFIG_DIRTY: u32 = WM_APP + 0x21;

/// Title of the shell window, which is how a second start finds it.
pub fn window_title(instance: &str) -> String {
    format!("Whisk-{instance}")
}

const TRAY_UID: u32 = 1;
const ICON_APP: u16 = 1;
const ICON_PAUSED: u16 = 2;
const TIMER_RELOAD: usize = 1;
/// Editors save in several steps (truncate, write, rename); wait for quiet.
const RELOAD_DEBOUNCE_MS: u32 = 200;

// Menu command ids.
const CMD_PAUSE: usize = 1;
const CMD_OPEN_CONFIG: usize = 2;
const CMD_RELOAD: usize = 3;
const CMD_AUTOSTART: usize = 4;
const CMD_ABOUT: usize = 5;
const CMD_EXIT: usize = 6;

// NOTIFYICON_VERSION_4 callback events (LOWORD of lParam).
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

/// Whether the switcher is allowed to take Alt+Tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Active,
    Paused,
}

/// What the app reports about its keyboard hook (shown in the tooltip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookHealth {
    Live,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Warning,
    Error,
}

/// Whether the icon is currently registered with Explorer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayPresence {
    /// Not added yet, or Explorer is not running / restarted.
    Absent,
    Shown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReloadState {
    Idle,
    /// A change was seen; the reload timer is running.
    Debouncing,
}

/// Modal UI of the shell window that is open right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modal {
    None,
    Menu,
    About,
}

/// What clicking the last notification does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeAction {
    Nothing,
    OpenConfig,
    OpenLogFolder,
}

/// Whether the config file had problems on the last read. Shown in the
/// tooltip and as the first menu item, because tray notifications can be
/// turned off by the user (they are on the test laptop).
#[derive(Clone, Debug, PartialEq, Eq)]
enum ConfigHealth {
    Clean,
    /// First problem, already formatted for display, and the total count.
    Problems { first: String, count: usize },
}

/// Why a reload happens (an explicit reload always confirms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReloadCause {
    FileChanged,
    MenuReload,
}

struct State {
    instance: String,
    hwnd: HWND,
    router: HWND,
    run: RunState,
    hook: HookHealth,
    presence: TrayPresence,
    icon_app: HICON,
    icon_paused: HICON,
    config: Config,
    /// Raw text of the last successfully read file (skips no-op reloads).
    config_text: Option<String>,
    reload: ReloadState,
    config_health: ConfigHealth,
    modal: Modal,
    notice_action: NoticeAction,
    watcher: Option<Watcher>,
    msg_taskbar_created: u32,
    msg_second_instance: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The About dialog's window while it is open (set by its callback), so
    /// `close_modal_ui` can close it.
    static ABOUT_HWND: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Runs `f` on the state. `None` if the shell is not started or the state is
/// already borrowed (a re-entrant call).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

fn hinstance() -> HINSTANCE {
    // SAFETY: GetModuleHandleW(null) returns this exe's module and has no preconditions.
    unsafe { GetModuleHandleW(PCWSTR::null()).map(Into::into).unwrap_or_default() }
}

fn load_icon(id: u16, metric: windows::Win32::UI::Controls::_LI_METRIC) -> HICON {
    // SAFETY: MAKEINTRESOURCE-style id into our own module's resources (see build.rs).
    unsafe { LoadIconMetric(Some(hinstance()), PCWSTR(id as usize as *const u16), metric).unwrap_or_default() }
}

fn destroy_icon(icon: HICON) {
    if !icon.is_invalid() {
        // SAFETY: icons from LoadIconMetric are owned by us and destroyed once.
        let _ = unsafe { DestroyIcon(icon) };
    }
}

fn copy_wstr(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for (d, c) in dst.iter_mut().zip(s.encode_utf16()) {
        *d = c;
        n += 1;
    }
    let end = n.min(dst.len() - 1);
    dst[end] = 0;
}

/// Lets Win32 popup menus follow the Windows dark mode (uxtheme ordinals 135
/// SetPreferredAppMode and 136 FlushMenuThemes; stable since Windows 10 1903,
/// used by Explorer itself). If they are missing nothing happens.
fn allow_dark_menus() {
    // SAFETY: loading a system DLL from System32 and calling two exported
    // functions whose signatures are fn(i32) -> i32 and fn(); both pointers are
    // checked for null before the transmute.
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        if let Some(set_mode) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            set_mode(1); // AllowDark: follow the system setting
        }
        if let Some(flush) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

fn flush_menu_themes() {
    // SAFETY: see allow_dark_menus; uxtheme is already loaded at this point.
    unsafe {
        if let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            && let Some(flush) = GetProcAddress(ux, PCSTR(136 as *const u8))
        {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

impl State {
    fn base_nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            ..Default::default()
        }
    }

    fn tooltip(&self) -> String {
        let base = match (self.run, self.hook) {
            (_, HookHealth::Lost) => "Whisk - keyboard hook lost",
            (RunState::Active, HookHealth::Live) => "Whisk - Alt+Tab",
            (RunState::Paused, HookHealth::Live) => "Whisk - paused",
        };
        match self.config_health {
            ConfigHealth::Clean => base.into(),
            ConfigHealth::Problems { .. } => format!("{base}\nconfig.toml has a problem (see menu)"),
        }
    }

    fn current_icon(&self) -> HICON {
        match self.run {
            RunState::Active => self.icon_app,
            RunState::Paused => self.icon_paused,
        }
    }

    /// Adds the icon (startup, Explorer restart). Explorer may not be up yet
    /// at logon; then the icon stays Absent until `TaskbarCreated`.
    fn add_icon(&mut self) {
        let mut nid = self.base_nid();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_WHISK_TRAY;
        nid.hIcon = self.current_icon();
        copy_wstr(&mut nid.szTip, &self.tooltip());
        // SAFETY: nid is fully initialised and lives across the calls.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.base_nid()); // stale entry after a crash or restart
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
                self.presence = TrayPresence::Shown;
            } else {
                self.presence = TrayPresence::Absent;
                logging::log("tray: NIM_ADD failed (Explorer not ready?); waiting for TaskbarCreated");
            }
        }
    }

    fn refresh_icon(&mut self) {
        if self.presence != TrayPresence::Shown {
            return;
        }
        let mut nid = self.base_nid();
        nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.hIcon = self.current_icon();
        copy_wstr(&mut nid.szTip, &self.tooltip());
        // SAFETY: nid is fully initialised for the call.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            self.add_icon();
        }
    }

    fn reload_icons(&mut self) {
        let (app, paused) = (load_icon(ICON_APP, LIM_SMALL), load_icon(ICON_PAUSED, LIM_SMALL));
        let (old_app, old_paused) = (self.icon_app, self.icon_paused);
        self.icon_app = app;
        self.icon_paused = paused;
        self.refresh_icon();
        destroy_icon(old_app);
        destroy_icon(old_paused);
    }

    fn remove_icon(&mut self) {
        if self.presence == TrayPresence::Shown {
            // SAFETY: nid identifies our icon.
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.base_nid()) };
            self.presence = TrayPresence::Absent;
        }
    }

    fn notify(&mut self, kind: NoticeKind, title: &str, text: &str, action: NoticeAction) {
        logging::log(&format!("notice ({kind:?}): {title}: {text}"));
        if self.presence != TrayPresence::Shown {
            return;
        }
        let mut nid = self.base_nid();
        nid.uFlags = NIF_INFO;
        copy_wstr(&mut nid.szInfoTitle, title);
        copy_wstr(&mut nid.szInfo, text);
        // Plain information respects quiet time (focus assist, first hour after
        // setup); problems the user must fix are always shown.
        nid.dwInfoFlags = match kind {
            NoticeKind::Info => NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
            NoticeKind::Warning => NIIF_WARNING,
            NoticeKind::Error => NIIF_ERROR,
        };
        self.notice_action = action;
        // SAFETY: nid is fully initialised for the call.
        let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool();
        if !shown {
            logging::log("notice: Shell_NotifyIcon(NIF_INFO) failed");
        }
    }

    fn set_run(&mut self, run: RunState) {
        if self.run != run {
            self.run = run;
            logging::log(&format!("run state -> {run:?}"));
            self.refresh_icon();
        }
    }

    fn set_config_health(&mut self, health: ConfigHealth) {
        if self.config_health != health {
            self.config_health = health;
            self.refresh_icon();
        }
    }

    fn warn_config(&mut self, warnings: &[ConfigWarning]) {
        for w in warnings {
            logging::log(&format!("config line {}: {}", w.line, w.message));
        }
        let Some(first) = warnings.first() else { return };
        let first_text = if first.line == 0 { first.message.clone() } else { format!("Line {}: {}", first.line, first.message) };
        self.set_config_health(ConfigHealth::Problems { first: first_text.clone(), count: warnings.len() });
        let mut text = first_text;
        if warnings.len() > 1 {
            text.push_str(&format!("\n(+{} more; click to open the file)", warnings.len() - 1));
        } else {
            text.push_str("\nClick to open the file.");
        }
        self.notify(NoticeKind::Warning, "Whisk config problem", &text, NoticeAction::OpenConfig);
    }

    fn reload(&mut self, cause: ReloadCause) {
        if cause == ReloadCause::MenuReload
            && let Some(w) = config_file::ensure_exists()
        {
            self.warn_config(&[w]);
            return;
        }
        match config_file::read(&self.config) {
            Loaded::Unreadable(w) => {
                // An editor may hold the file mid-save; the next change event retries.
                if cause == ReloadCause::MenuReload {
                    self.warn_config(&[w]);
                } else {
                    logging::log(&format!("config unreadable, keeping last good: {}", w.message));
                }
            }
            Loaded::Parsed { config, warnings, text } => {
                let same_text = self.config_text.as_deref() == Some(text.as_str());
                if same_text && cause == ReloadCause::FileChanged {
                    return;
                }
                self.config_text = Some(text);
                let changed = config != self.config;
                if changed {
                    self.config = config;
                    logging::log("config reloaded and changed");
                    post_event(self.router, ShellEvent::ConfigChanged);
                }
                if !warnings.is_empty() {
                    self.warn_config(&warnings);
                    return;
                }
                self.set_config_health(ConfigHealth::Clean);
                if cause == ReloadCause::MenuReload {
                    let text = if changed { "New settings are in use." } else { "No settings changed." };
                    self.notify(NoticeKind::Info, "Whisk config reloaded", text, NoticeAction::Nothing);
                }
            }
        }
    }
}

/// What the menu shows, captured before the modal loop.
struct MenuSpec {
    run: RunState,
    config_health: ConfigHealth,
    autostart: autostart::AutostartState,
}

fn show_menu(hwnd: HWND, anchor: POINT) {
    let Some(spec) = with_state(|s| {
        if s.modal != Modal::None {
            return None;
        }
        s.modal = Modal::Menu;
        Some(MenuSpec { run: s.run, config_health: s.config_health.clone(), autostart: autostart::state(&s.instance) })
    })
    .flatten() else {
        return;
    };
    let picked = track_menu(hwnd, anchor, &spec);
    with_state(|s| s.modal = Modal::None);
    match picked {
        0 => {}
        CMD_PAUSE => {
            let next = match spec.run {
                RunState::Active => RunState::Paused,
                RunState::Paused => RunState::Active,
            };
            with_state(|s| {
                s.set_run(next);
                post_event(s.router, if next == RunState::Paused { ShellEvent::Paused } else { ShellEvent::Resumed });
            });
        }
        CMD_OPEN_CONFIG => open_config(),
        CMD_RELOAD => {
            with_state(|s| s.reload(ReloadCause::MenuReload));
        }
        CMD_AUTOSTART => {
            with_state(|s| {
                let enable = spec.autostart != autostart::AutostartState::On;
                match autostart::set_enabled(&s.instance, enable) {
                    Ok(()) => logging::log(&format!("autostart -> {enable}")),
                    Err(e) => s.notify(
                        NoticeKind::Error,
                        "Whisk",
                        &format!("Could not change Start with Windows: {e}"),
                        NoticeAction::Nothing,
                    ),
                }
            });
        }
        CMD_ABOUT => show_about(hwnd),
        CMD_EXIT => {
            with_state(|s| {
                logging::log("exit requested from tray");
                post_event(s.router, ShellEvent::ExitRequested);
            });
        }
        other => logging::log(&format!("tray: unknown menu command {other}")),
    }
}

fn track_menu(hwnd: HWND, anchor: POINT, spec: &MenuSpec) -> usize {
    use autostart::AutostartState;
    let pause_label = match spec.run {
        RunState::Active => w!("&Pause Whisk"),
        RunState::Paused => w!("&Resume Whisk"),
    };
    let (auto_flags, auto_label) = match spec.autostart {
        AutostartState::On => (MF_CHECKED, w!("&Start with Windows")),
        AutostartState::Off | AutostartState::OtherCommand(_) => (MF_UNCHECKED, w!("&Start with Windows")),
        AutostartState::DisabledInTaskManager => {
            (MF_UNCHECKED | MF_GRAYED, w!("Start with Windows (turned off in Task Manager)"))
        }
    };
    // SAFETY: the menu is created, used and destroyed within this function on
    // the window's own thread; every string is a static wide literal.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        if let ConfigHealth::Problems { first, count } = &spec.config_health {
            let more = if *count > 1 { format!(" (+{} more)", count - 1) } else { String::new() };
            let full = format!("Config problem: {first}{more}");
            let mut label: String = full.chars().take(72).collect();
            if label.len() < full.len() {
                label.push_str("...");
            }
            let label = label.replace('&', "&&");
            let label = wide(label);
            let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_CONFIG, PCWSTR(label.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let _ = AppendMenuW(menu, MF_STRING, CMD_PAUSE, pause_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_CONFIG, w!("&Open config file"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_RELOAD, w!("Re&load config"));
        let _ = AppendMenuW(menu, MF_STRING | auto_flags, CMD_AUTOSTART, auto_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_ABOUT, w!("&About Whisk"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("E&xit"));
        if spec.run == RunState::Paused {
            let _ = SetMenuDefaultItem(menu, CMD_PAUSE as u32, 0);
        }
        // Required so the menu closes when the user clicks elsewhere (KB135788).
        let _ = SetForegroundWindow(hwnd);
        let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
        let cmd = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | align).0,
            anchor.x,
            anchor.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    }
}

fn shell_open(target: &std::path::Path) -> bool {
    let file = wide(target);
    // SAFETY: `file` is a live null-terminated path for the call.
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as usize > 32
}

fn open_config() {
    let warn = config_file::ensure_exists();
    if let Some(w) = warn {
        with_state(|s| s.warn_config(&[w]));
        return;
    }
    let path = config_file::path();
    if shell_open(&path) {
        return;
    }
    // No app is registered for .toml: Notepad is always there.
    let args = wide(format!("\"{}\"", path.display()));
    // SAFETY: static verb/exe and a live null-terminated argument string.
    let r = unsafe {
        ShellExecuteW(None, w!("open"), w!("notepad.exe"), PCWSTR(args.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL)
    };
    if r.0 as usize <= 32 {
        with_state(|s| {
            s.notify(NoticeKind::Error, "Whisk", &format!("Could not open {}", path.display()), NoticeAction::Nothing)
        });
    }
}

fn open_log_folder() {
    let dir = super::paths::log_dir();
    let _ = std::fs::create_dir_all(&dir);
    shell_open(&dir);
}

unsafe extern "system" fn about_callback(hwnd: HWND, msg: u32, _: WPARAM, _: LPARAM, _: isize) -> windows::core::HRESULT {
    match TASKDIALOG_NOTIFICATIONS(msg as _) {
        TDN_CREATED => ABOUT_HWND.with(|c| c.set(hwnd.0 as isize)),
        TDN_DESTROYED => ABOUT_HWND.with(|c| c.set(0)),
        _ => {}
    }
    windows::core::HRESULT(0)
}

/// Closes the tray menu or the About dialog if one is open. A modal loop
/// that is still running when the app posts WM_QUIT would otherwise keep the
/// UI thread inside it, so call this before leaving the message loop.
pub(super) fn close_modal_ui() {
    let modal = STATE.with(|c| c.try_borrow().ok().and_then(|s| s.as_ref().map(|s| s.modal)));
    match modal {
        Some(Modal::Menu) => {
            // SAFETY: EndMenu ends the menu tracked by this thread; no-op otherwise.
            let _ = unsafe { EndMenu() };
        }
        Some(Modal::About) => {
            let raw = ABOUT_HWND.with(|c| c.get());
            if raw != 0 {
                // SAFETY: posting to our own dialog window; if it is gone the post fails.
                let _ = unsafe { PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
        Some(Modal::None) | None => {}
    }
}

const BTN_CONFIG_FOLDER: i32 = 100;
const BTN_LOG_FOLDER: i32 = 101;

pub(super) fn show_about(hwnd: HWND) {
    let ok = with_state(|s| {
        if s.modal != Modal::None {
            return false;
        }
        s.modal = Modal::About;
        true
    });
    if ok != Some(true) {
        return;
    }
    let instance = with_state(|s| s.instance.clone()).unwrap_or_default();
    let title = wide("About Whisk");
    let heading = wide(format!("Whisk {}", crate::VERSION));
    let log = logging::current_path().unwrap_or_else(|| logging::path_for(&instance));
    let content = wide(format!(
        "Fast Alt+Tab replacement for Windows 11.\nNative {} build. Instance: {instance}.\n\nConfig: {}\nLog: {}",
        std::env::consts::ARCH,
        config_file::path().display(),
        log.display(),
    ));
    let b_config = wide("Open config folder");
    let b_log = wide("Open log folder");
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: BTN_CONFIG_FOLDER, pszButtonText: PCWSTR(b_config.as_ptr()) },
        TASKDIALOG_BUTTON { nButtonID: BTN_LOG_FOLDER, pszButtonText: PCWSTR(b_log.as_ptr()) },
    ];
    let icon = load_icon(ICON_APP, LIM_LARGE);
    let mut cfg = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: hwnd,
        hInstance: hinstance(),
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_HICON_MAIN,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        pfCallback: Some(about_callback),
        nDefaultButton: IDCLOSE.0,
        ..Default::default()
    };
    cfg.Anonymous1.hMainIcon = icon;
    let mut pressed = 0i32;
    // SAFETY: every pointer in cfg (strings, buttons, icon) outlives this
    // modal call; it runs a nested message loop on this thread.
    let _ = unsafe {
        let _ = SetForegroundWindow(hwnd);
        TaskDialogIndirect(&cfg, Some(&mut pressed), None, None)
    };
    destroy_icon(icon);
    with_state(|s| s.modal = Modal::None);
    match pressed {
        BTN_CONFIG_FOLDER => {
            let _ = config_file::ensure_exists();
            shell_open(&super::paths::roaming_dir());
        }
        BTN_LOG_FOLDER => open_log_folder(),
        _ => {}
    }
}

fn on_second_instance() {
    with_state(|s| {
        logging::log("second start detected");
        let resumed = s.run == RunState::Paused;
        if resumed {
            s.set_run(RunState::Active);
            post_event(s.router, ShellEvent::Resumed);
        }
        post_event(s.router, ShellEvent::SecondInstance);
        let text = if resumed { "Whisk was paused and is now active again." } else { "Press Alt+Tab to switch windows." };
        s.notify(NoticeKind::Info, "Whisk is already running", text, NoticeAction::Nothing);
    });
}

fn on_notice_clicked() {
    let action = with_state(|s| std::mem::replace(&mut s.notice_action, NoticeAction::Nothing));
    match action {
        Some(NoticeAction::OpenConfig) => open_config(),
        Some(NoticeAction::OpenLogFolder) => open_log_folder(),
        Some(NoticeAction::Nothing) | None => {}
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let (taskbar_created, second_instance) =
        with_state(|s| (s.msg_taskbar_created, s.msg_second_instance)).unwrap_or((u32::MAX, u32::MAX));
    match msg {
        WM_WHISK_TRAY => {
            let event = (lparam.0 as u32) & 0xFFFF;
            match event {
                WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT => {
                    let anchor = POINT { x: (wparam.0 & 0xFFFF) as i16 as i32, y: ((wparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                    let busy = with_state(|s| s.modal).unwrap_or(Modal::None);
                    if busy == Modal::None {
                        show_menu(hwnd, anchor);
                    }
                }
                NIN_BALLOONUSERCLICK => on_notice_clicked(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_WHISK_CONFIG_DIRTY => {
            let armed = with_state(|s| {
                s.reload = ReloadState::Debouncing;
                // SAFETY: (re)arming a timer on our own window.
                unsafe { SetTimer(Some(hwnd), TIMER_RELOAD, RELOAD_DEBOUNCE_MS, None) };
            });
            if armed.is_none() {
                // Re-entrant delivery: try again from the queue.
                // SAFETY: posting to our own window.
                let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RELOAD => {
            with_state(|s| {
                // SAFETY: killing our own timer.
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_RELOAD) };
                if s.reload == ReloadState::Debouncing {
                    s.reload = ReloadState::Idle;
                    s.reload(ReloadCause::FileChanged);
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            with_state(State::reload_icons);
            // SAFETY: forwarding with the arguments we were given.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SETTINGCHANGE => {
            flush_menu_themes();
            // SAFETY: forwarding with the arguments we were given.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        m if m == taskbar_created => {
            with_state(|s| {
                logging::log("TaskbarCreated: re-adding the tray icon");
                s.presence = TrayPresence::Absent;
                s.reload_icons();
                s.add_icon();
            });
            LRESULT(0)
        }
        m if m == second_instance => {
            on_second_instance();
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0), // only Shell's Drop destroys this window
        // SAFETY: forwarding unhandled messages with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Creates the window, tray icon and watcher. UI thread only.
pub(super) fn start(instance: &str, router: HWND, config: Config, startup_warnings: Vec<ConfigWarning>) -> windows::core::Result<HWND> {
    if STATE.with(|c| c.borrow().is_some()) {
        return Err(windows::core::Error::new(windows::core::HRESULT(0x8000_FFFFu32 as i32), "shell already started"));
    }
    allow_dark_menus();
    let class = wide(WINDOW_CLASS);
    let title = wide(window_title(instance));
    // SAFETY: the class struct and strings live across the calls; the window is
    // created on this thread and destroyed by `stop` on this thread.
    let (hwnd, taskbar_created, second_instance) = unsafe {
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinstance(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
        let _ = RegisterClassW(&wc); // fails harmlessly if already registered
        // A hidden top-level popup (never shown): receives broadcasts, has no taskbar button.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance()),
            None,
        )?;
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let second = RegisterWindowMessageW(PCWSTR(wide(SECOND_INSTANCE_MESSAGE).as_ptr()));
        // Explorer may run at a different integrity level (rare); let its broadcast through.
        let _ = ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None);
        (hwnd, taskbar_created, second)
    };
    let watcher = match Watcher::start(hwnd, WM_WHISK_CONFIG_DIRTY) {
        Ok(w) => Some(w),
        Err(e) => {
            logging::log(&format!("config watcher failed to start: {e}; use Reload config"));
            None
        }
    };
    let config_text = std::fs::read_to_string(config_file::path()).ok();
    let mut state = State {
        instance: instance.to_owned(),
        hwnd,
        router,
        run: RunState::Active,
        hook: HookHealth::Live,
        presence: TrayPresence::Absent,
        icon_app: load_icon(ICON_APP, LIM_SMALL),
        icon_paused: load_icon(ICON_PAUSED, LIM_SMALL),
        config,
        config_text,
        reload: ReloadState::Idle,
        config_health: ConfigHealth::Clean,
        modal: Modal::None,
        notice_action: NoticeAction::Nothing,
        watcher,
        msg_taskbar_created: taskbar_created,
        msg_second_instance: second_instance,
    };
    state.add_icon();
    if let Some(crash) = panic::take_crash_marker(instance) {
        logging::log(&format!("previous run crashed: {crash}"));
        state.notify(
            NoticeKind::Warning,
            "Whisk recovered from a crash",
            "The last run of Whisk stopped unexpectedly. Click to open the log folder.",
            NoticeAction::OpenLogFolder,
        );
    } else if !startup_warnings.is_empty() {
        state.warn_config(&startup_warnings);
    } else if config_file::created_this_run() {
        state.notify(
            NoticeKind::Info,
            "Whisk is running",
            "Press Alt+Tab to switch windows. Right-click this icon for settings.",
            NoticeAction::Nothing,
        );
    }
    STATE.with(|c| *c.borrow_mut() = Some(state));
    logging::log("shell started");
    Ok(hwnd)
}

/// Removes the tray icon, stops the watcher and destroys the window.
pub(super) fn stop() {
    let state = STATE.with(|c| c.borrow_mut().take());
    if let Some(mut s) = state {
        s.remove_icon();
        drop(s.watcher.take()); // joins the watcher thread
        destroy_icon(s.icon_app);
        destroy_icon(s.icon_paused);
        // SAFETY: destroying our own window on its own thread.
        let _ = unsafe { DestroyWindow(s.hwnd) };
        logging::log("shell stopped");
    }
}

pub(super) fn config() -> Option<Config> {
    STATE.with(|c| c.try_borrow().ok().and_then(|s| s.as_ref().map(|s| s.config.clone())))
}

pub(super) fn run_state() -> Option<RunState> {
    STATE.with(|c| c.try_borrow().ok().and_then(|s| s.as_ref().map(|s| s.run)))
}

pub(super) fn set_run_state(run: RunState) {
    with_state(|s| s.set_run(run));
}

pub(super) fn set_hook_health(hook: HookHealth) {
    with_state(|s| {
        if s.hook != hook {
            s.hook = hook;
            s.refresh_icon();
            if hook == HookHealth::Lost {
                s.notify(
                    NoticeKind::Error,
                    "Whisk lost its keyboard hook",
                    "Alt+Tab is back to the Windows switcher. Click to open the log folder.",
                    NoticeAction::OpenLogFolder,
                );
            }
        }
    });
}

pub(super) fn notify(kind: NoticeKind, title: &str, text: &str) {
    with_state(|s| s.notify(kind, title, text, NoticeAction::Nothing));
}
