//! Startup, thread creation, message routing and Effect execution. Owner: integrator.
//!
//! The UI thread owns a message-only "router" window. Every other thread posts
//! to it (see `msg.rs`): the keyboard hook thread (commands, hook status), the
//! WinEvent callbacks (window list changes), the icon worker (icons ready), the
//! control pipe thread (ctl requests) and the shell window (tray events). The
//! router's WndProc hands each message to [`App::on_message`], which feeds the
//! `Switcher` and executes the returned `Effect`s in order against the switcher
//! window, the activation code and the timers.
//!
//! Startup order (normal run): logging and the panic hook, the single-instance
//! guard, config, the router, the hidden switcher window, the window cache, the
//! icon cache, the WinEvent hooks, the tray, the control pipe, and last the
//! keyboard hook, so the hook only goes live once everything it posts to exists.
//! Shutdown runs the other way round and unhooks the keyboard first.

use std::cell::RefCell;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use whisk_core::apps::{AppIndex, ScanRequest};
use whisk_core::config::Config;
use whisk_core::switcher::{Effect, Phase, Switcher};
use whisk_core::Command;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GA_ROOTOWNER,
    GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowRect, GetWindowThreadProcessId,
    HWND_MESSAGE, IsWindow, KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_TIMER, WNDCLASSW,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::activate::{self, Activation};
use crate::ctl::{self, CtlRequest, CtlServer};
use crate::icons::IconCache;
use crate::apps::ScanResult;
use crate::msg::{
    WM_WHISK_APPS_READY, WM_WHISK_COMMAND, WM_WHISK_CTL, WM_WHISK_HOOK_COMMAND, WM_WHISK_HOOK_STATUS, WM_WHISK_ICON_READY, WM_WHISK_SHELL,
    WM_WHISK_WINEVENT,
};
use crate::shell::single_instance::{self, Acquire};
use crate::shell::{self, HookHealth, Shell, ShellEvent, logging};
use crate::ui::{self, SwitcherWindow, UiOptions, Visibility};
use crate::winevents::{self, WinEventHooks};
use crate::winlist::WindowCache;
use crate::{Cli, bench, hook};

/// Router timer: the show delay (`Effect::StartShowTimer`). One fixed id, so a
/// new timer replaces the old one.
const TIMER_SHOW: usize = 1;
/// Router timer: `--exit-after`.
const TIMER_EXIT: usize = 2;
/// Router timer: re-read titles while the switcher is on screen (it only
/// exists while shown, so idle CPU stays at zero).
const TIMER_TITLES: usize = 3;
const TITLES_MS: u32 = 250;

/// Opening the switcher starts a background rescan of the installed apps when
/// the last scan is older than this.
const APPS_MAX_AGE_MS: u64 = 5 * 60 * 1000;
/// Launch rows whose icons are requested after each paint: the rows that can
/// be on screen from the scroll position (the layout shows at most 40).
const APP_ICON_ROWS: usize = 40;

/// Default lifetime of `--demo` when no `--exit-after` is given.
const DEMO_DEFAULT_EXIT_MS: u32 = 5000;

fn log(line: &str) {
    logging::log(line);
}

/// Which kind of run this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    /// Keyboard hook, tray, runs until quit.
    Normal,
    /// No keyboard hook and no tray: opens the switcher at once and exits when
    /// the session ends or `--exit-after` expires.
    Demo,
}

/// Where a command came from. Decides whether the hook thread must be told
/// that the UI ended a session on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandSource {
    /// The keyboard hook (its own filter already knows about session ends).
    Keyboard,
    /// The mouse on the switcher window (hover, click, wheel, middle click).
    Mouse,
    /// The control pipe.
    Control,
    /// The show-delay timer, or the window cache reporting a list change.
    Internal,
    /// Another window took the foreground during a session, or a hook command
    /// arrived too late to act on.
    Guard,
}

/// What the UI thread watches about the foreground window during a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForegroundGuard {
    /// No session is open.
    NoSession,
    /// A session is open; this window was in front when it opened. Another
    /// window forcing itself to the foreground ends the session.
    Watching(HWND),
}

/// State of the keyboard hook thread.
enum Keyboard {
    /// The hook thread is running and its hook installed.
    Hooked(hook::HookThread),
    /// The user paused Whisk from the tray: no hook, Alt+Tab goes to Windows.
    Paused,
    /// Installing the hook failed; Whisk runs without keyboard control.
    Failed,
    /// Demo mode never installs the hook.
    NotUsed,
}

/// Whether the app is shutting down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lifecycle {
    Running,
    /// `PostQuitMessage` was called; the loop ends after the current message.
    Quitting,
}

/// Everything the UI thread owns while running.
struct App {
    mode: RunMode,
    router: HWND,
    config: Config,
    switcher: Switcher,
    window: SwitcherWindow,
    cache: WindowCache,
    icons: IconCache,
    keyboard: Keyboard,
    /// The tray and config watcher. `None` in demo mode or if it failed to start.
    shell: Option<Shell>,
    /// The control pipe. `None` if it failed to start.
    ctl: Option<CtlServer>,
    lifecycle: Lifecycle,
    guard: ForegroundGuard,
    /// Installed apps for launch rows (state machine in `whisk_core::apps`).
    apps: AppIndex,
    apps_tx: Sender<ScanResult>,
    apps_rx: Receiver<ScanResult>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

impl App {
    fn on_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        match msg {
            WM_WHISK_COMMAND => {
                if let Some(cmd) = Command::decode(wparam.0, lparam.0) {
                    let source = match cmd {
                        Command::Hover(_) | Command::Click(_) => CommandSource::Mouse,
                        _ => CommandSource::Internal,
                    };
                    self.dispatch(cmd, source);
                }
            }
            WM_WHISK_HOOK_COMMAND => {
                if let Some((cmd, seq, time)) = hook::unpack_hook_command(wparam.0, lparam.0) {
                    self.on_hook_command(cmd, time);
                    // Tells the hook thread the UI is alive (hung-UI fallback).
                    hook::ack_hook_command(seq);
                }
            }
            WM_WHISK_WINEVENT => {
                let (hwnd, event) = (HWND(wparam.0 as *mut _), lparam.0 as u32);
                if event == EVENT_SYSTEM_FOREGROUND {
                    self.on_foreground_changed(hwnd);
                }
                if self.cache.on_event(hwnd, event) {
                    self.windows_changed();
                }
            }
            WM_WHISK_ICON_READY => {
                if self.icons.collect_ready() && self.window.visibility() == Visibility::Shown {
                    self.redraw();
                }
            }
            WM_WHISK_APPS_READY => self.collect_apps(),
            WM_WHISK_CTL => self.drain_ctl(),
            WM_WHISK_HOOK_STATUS => self.on_hook_status(wparam.0 == 1),
            WM_WHISK_SHELL => self.on_shell_event(ShellEvent::from_wparam(wparam)),
            WM_TIMER => match wparam.0 {
                TIMER_SHOW => {
                    // SAFETY: killing our own router timer (one-shot use).
                    let _ = unsafe { KillTimer(Some(self.router), TIMER_SHOW) };
                    self.dispatch(Command::ShowDelayElapsed, CommandSource::Internal);
                }
                TIMER_TITLES => {
                    if self.switcher.phase().is_shown() {
                        if self.cache.revalidate() {
                            self.windows_changed();
                        }
                    } else {
                        // SAFETY: killing our own router timer.
                        let _ = unsafe { KillTimer(Some(self.router), TIMER_TITLES) };
                    }
                }
                TIMER_EXIT => {
                    // SAFETY: killing our own router timer.
                    let _ = unsafe { KillTimer(Some(self.router), TIMER_EXIT) };
                    log("exit-after elapsed");
                    self.begin_quit();
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// A command from the keyboard hook, with the key's event time.
    ///
    /// A command that waited longer than [`hook::STALE_COMMAND_MS`] in the
    /// queue (the UI thread was hung or stalled) is not replayed as if the key
    /// had just been pressed: Open, navigation and close commands are dropped,
    /// and a Commit becomes a Cancel, so nothing switches seconds after the
    /// keys. Cancel and typing still apply. The hook's filter is returned to
    /// Idle when a dropped Open leaves it in a session the UI never showed.
    fn on_hook_command(&mut self, cmd: Command, time: u32) {
        // SAFETY: no preconditions. Same clock as KBDLLHOOKSTRUCT.time.
        let age = unsafe { GetTickCount() }.wrapping_sub(time);
        if age <= hook::STALE_COMMAND_MS {
            self.dispatch(cmd, CommandSource::Keyboard);
            return;
        }
        let late = match cmd {
            Command::Cancel | Command::Char(_) | Command::Backspace => Some(cmd),
            Command::Commit => Some(Command::Cancel),
            _ => None,
        };
        hook::count_stale_drop();
        log(&format!("stale hook command {cmd:?} ({age} ms old): {}", match late {
            Some(c) if c == cmd => "applied".to_owned(),
            Some(c) => format!("applied as {c:?}"),
            None => "dropped".to_owned(),
        }));
        match late {
            Some(c) => self.dispatch(c, CommandSource::Keyboard),
            None if matches!(cmd, Command::Open { .. } | Command::OpenSticky { .. })
                && self.switcher.phase() == Phase::Hidden =>
            {
                if let Keyboard::Hooked(h) = &self.keyboard {
                    h.end_session();
                }
            }
            None => {}
        }
    }

    /// Another window became the foreground window.
    fn on_foreground_changed(&mut self, fg: HWND) {
        hook::set_stand_down(foreground_stands_down(fg));
        let ForegroundGuard::Watching(origin) = self.guard else { return };
        if fg.is_invalid() || fg == origin || fg == self.window.hwnd() || self.switcher.phase() == Phase::Hidden {
            return;
        }
        // SAFETY: plain queries that accept any window handle.
        let (origin_alive, owned_by_origin) =
            unsafe { (IsWindow(Some(origin)).as_bool(), GetAncestor(fg, GA_ROOTOWNER) == origin) };
        if !origin_alive || owned_by_origin {
            // The window in front was closed (Q/Delete) or showed its own dialog:
            // follow it instead of ending the session.
            self.guard = ForegroundGuard::Watching(fg);
            return;
        }
        log(&format!("foreground taken by {:#x} during a session: cancelling", fg.0 as usize));
        self.dispatch(Command::Cancel, CommandSource::Guard);
    }

    /// The single path every command takes (hook, mouse, ctl, timer, list changes).
    fn dispatch(&mut self, cmd: Command, source: CommandSource) {
        let before = self.switcher.phase();
        if before == Phase::Hidden && matches!(cmd, Command::Open { .. } | Command::OpenSticky { .. }) {
            // Titles and minimised state are not event-driven (NAMECHANGE is not
            // subscribed): refresh them for the snapshot Open takes. 26-70 us.
            if self.cache.revalidate() {
                self.prewarm_icons();
            }
            self.switcher.set_foreground_first(self.cache.foreground_is_first());
            // SAFETY: no preconditions.
            self.guard = ForegroundGuard::Watching(unsafe { GetForegroundWindow() });
        }
        bench::probe::command_received(cmd, before);
        let effects = self.switcher.handle(cmd, self.cache.windows());
        for effect in effects {
            self.execute(effect);
        }
        let after = self.switcher.phase();
        if before != after {
            log(&format!("session {before:?} -> {after:?} on {cmd:?} from {source:?}"));
        }
        if before == Phase::Hidden && after != Phase::Hidden && self.config.launch_apps
            && self.apps.needs_refresh(now_ms(), APPS_MAX_AGE_MS)
        {
            // After the show: the scan runs on its own thread; this only spawns it.
            self.begin_app_scan("index older than 5 minutes");
        }
        if after == Phase::Hidden {
            self.guard = ForegroundGuard::NoSession;
        }
        if before != Phase::Hidden && after == Phase::Hidden {
            bench::probe::session_ended();
            if source != CommandSource::Keyboard {
                // The UI ended the session while Alt may still be held (or a sticky
                // session is open): return the key filter to Idle so Tab and letters
                // are not eaten with nothing on screen. (A keyboard Commit/Cancel
                // already did that itself.)
                if let Keyboard::Hooked(h) = &self.keyboard {
                    h.end_session();
                }
            }
            if self.mode == RunMode::Demo {
                self.begin_quit();
            }
        }
    }

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::Show => {
                // The rows that fit depend on the monitor (chosen at show time),
                // so tell the switcher before taking the view it will paint.
                let rows = self.window.layout(&self.switcher.view()).rows.len();
                self.switcher.set_visible_rows(rows);
                self.window.show(&self.switcher.view(), &self.icons);
                bench::probe::frame_presented();
                self.sync_icon_size();
                self.request_app_icons();
                let mut r = RECT::default();
                // SAFETY: our own window; `r` is a valid out-parameter.
                if unsafe { GetWindowRect(self.window.hwnd(), &mut r) }.is_ok() {
                    hook::set_panel_rect(r.left, r.top, r.right, r.bottom);
                }
                // SAFETY: arming a timer on our own router window.
                unsafe { SetTimer(Some(self.router), TIMER_TITLES, TITLES_MS, None) };
            }
            Effect::Redraw => self.redraw(),
            Effect::Hide => {
                self.window.hide();
                // SAFETY: killing our own router timer.
                let _ = unsafe { KillTimer(Some(self.router), TIMER_TITLES) };
            }
            Effect::SetPreview(target) => self.window.set_preview(target),
            Effect::Activate(id) => match activate::activate_window(id) {
                Activation::Activated { .. } => {
                    // The new order counts at once, even for an Alt+Tab already queued.
                    self.cache.promote(id);
                }
                other => log(&format!("activate {:#x}: {other:?}", id.0)),
            },
            Effect::Close(id) => {
                if !activate::close(id) {
                    log(&format!("close {:#x}: window gone or refused", id.0));
                }
            }
            Effect::Launch(parsing_name) => {
                log(&format!("launch requested: {parsing_name}"));
                crate::apps::launch(&parsing_name);
            }
            Effect::StartShowTimer { delay_ms } => {
                // SAFETY: arming a timer on our own router window; a second call
                // with the same id replaces the first.
                unsafe { SetTimer(Some(self.router), TIMER_SHOW, delay_ms.max(1), None) };
            }
        }
    }

    fn redraw(&mut self) {
        self.window.redraw(&self.switcher.view(), &self.icons);
        bench::probe::frame_presented();
        self.request_app_icons();
    }

    /// Queues icons for the launch rows that can be on screen (lazily: an app
    /// icon is only loaded once its row is shown; the icon cache bounds them).
    fn request_app_icons(&mut self) {
        let view = self.switcher.view();
        if view.rows.len() == view.window_rows {
            return;
        }
        for row in view.rows.iter().skip(view.scroll).take(APP_ICON_ROWS).filter(|r| r.is_app()) {
            self.icons.request(&row.app_key, whisk_core::WindowId(0), 0);
        }
    }

    /// Index state transition: Empty/Ready -> Scanning (or queue one rescan).
    fn begin_app_scan(&mut self, why: &str) {
        match self.apps.begin_scan() {
            ScanRequest::Start => {
                log(&format!("apps: scan started ({why})"));
                if !crate::apps::spawn_scan(self.router, self.apps_tx.clone()) {
                    log("apps: the scan thread could not start");
                    let _ = self.apps.scan_finished(Vec::new(), now_ms());
                }
            }
            ScanRequest::Queued => log(&format!("apps: rescan queued ({why})")),
        }
    }

    /// A scan finished: Scanning -> Ready (or Scanning again if one was queued).
    fn collect_apps(&mut self) {
        while let Ok(result) = self.apps_rx.try_recv() {
            let found = result.apps.len();
            let again = self.apps.scan_finished(result.apps, now_ms());
            let apps = self.apps.apps();
            log(&format!(
                "apps: scan finished in {} ms, {found} items, {} offered, index {}, private bytes {}",
                result.ms,
                apps.len(),
                self.apps.state_name(),
                ui::private_bytes()
            ));
            self.switcher.set_apps(apps);
            if again == Some(ScanRequest::Start) && !crate::apps::spawn_scan(self.router, self.apps_tx.clone()) {
                let _ = self.apps.scan_finished(Vec::new(), now_ms());
            }
        }
    }

    /// The window cache changed: keep icons warm and update an open session.
    fn windows_changed(&mut self) {
        self.prewarm_icons();
        if self.switcher.phase() != Phase::Hidden {
            self.dispatch(Command::WindowsChanged, CommandSource::Internal);
        }
    }

    /// Requests icons for every listed app (cheap and idempotent) and drops
    /// icons of apps that have no window left, so showing never waits on icons.
    fn prewarm_icons(&mut self) {
        for w in self.cache.windows() {
            self.icons.request(&w.app_key, w.id, w.pid);
        }
        // Launch-row icons are kept too (bounded by the cache's LRU cap).
        let launch_keys: Vec<String> = self.icons.keys().filter(|k| whisk_core::apps::is_app_key(k)).map(str::to_owned).collect();
        self.icons.retain(&mut self.cache.windows().iter().map(|w| w.app_key.as_str()).chain(launch_keys.iter().map(String::as_str)));
    }

    /// After a show on a monitor with a different DPI, reload icons at the new size.
    fn sync_icon_size(&mut self) {
        let want = ui::icon_px_for_scale(self.window.scale());
        if self.icons.sizes().0 != want {
            self.icons.set_size(want);
            self.prewarm_icons();
        }
    }

    fn drain_ctl(&mut self) {
        while let Some(req) = self.ctl.as_ref().and_then(|c| c.take_request()) {
            let reply = match req {
                CtlRequest::Command(cmd) => {
                    self.dispatch(cmd, CommandSource::Control);
                    ctl::ack_json(self.switcher.phase())
                }
                CtlRequest::State => {
                    let hook_json = hook::stats().to_json();
                    ctl::state_json(&ctl::StateSnapshot {
                        phase: self.switcher.phase(),
                        view: &self.switcher.view(),
                        selected_id: self.switcher.selected_id(),
                        window_count: self.cache.windows().len(),
                        hook_json: &hook_json,
                        apps_state: self.apps.state_name(),
                        apps_count: self.apps.apps().len(),
                    })
                }
                CtlRequest::Quit => {
                    log("quit requested over the control pipe");
                    self.begin_quit();
                    ctl::ack_json(self.switcher.phase())
                }
            };
            if let Some(c) = &self.ctl {
                c.respond(&reply);
            }
        }
    }

    fn on_hook_status(&mut self, installed: bool) {
        // A stop we asked for (pause, quit) also reports "not installed"; only a
        // live hook thread reporting a loss is a problem.
        if !matches!(self.keyboard, Keyboard::Hooked(_)) {
            return;
        }
        log(if installed { "keyboard hook installed" } else { "keyboard hook lost" });
        if let Some(s) = &self.shell {
            s.set_hook_health(if installed { HookHealth::Live } else { HookHealth::Lost });
        }
    }

    fn on_shell_event(&mut self, event: Option<ShellEvent>) {
        match event {
            Some(ShellEvent::Paused) => self.pause(),
            Some(ShellEvent::Resumed) => self.resume(),
            Some(ShellEvent::ConfigChanged) => {
                if let Some(cfg) = self.shell.as_ref().map(Shell::config) {
                    self.apply_config(cfg);
                }
            }
            Some(ShellEvent::ExitRequested) => {
                log("exit chosen from the tray");
                self.begin_quit();
            }
            Some(ShellEvent::SecondInstance) | None => {}
        }
    }

    fn pause(&mut self) {
        if self.switcher.phase() != Phase::Hidden {
            self.dispatch(Command::Cancel, CommandSource::Control);
        }
        if let Keyboard::Hooked(h) = std::mem::replace(&mut self.keyboard, Keyboard::Paused) {
            h.stop();
        }
        self.keyboard = Keyboard::Paused;
        log("paused: keyboard hook removed");
    }

    fn resume(&mut self) {
        if matches!(self.keyboard, Keyboard::Paused | Keyboard::Failed) {
            self.keyboard = start_keyboard(self.router, &self.config);
            log("resumed");
        }
    }

    fn apply_config(&mut self, cfg: Config) {
        if let Keyboard::Hooked(h) = &self.keyboard {
            h.set_config(cfg.key_filter_config());
        }
        self.switcher.set_config(cfg.switcher_config());
        if cfg.launch_apps && matches!(self.apps, AppIndex::Empty) {
            self.begin_app_scan("launch_apps turned on");
        }
        self.window.set_options(UiOptions::from_config(&cfg));
        if cfg.theme != self.config.theme {
            self.window.set_theme(cfg.theme);
        }
        log(&format!("config applied: {cfg:?}"));
        self.config = cfg;
    }

    fn begin_quit(&mut self) {
        if self.lifecycle == Lifecycle::Quitting {
            return;
        }
        self.lifecycle = Lifecycle::Quitting;
        if let Some(s) = &self.shell {
            // An open tray menu or About dialog would swallow WM_QUIT.
            s.close_modal_ui();
        }
        // SAFETY: no preconditions; ends this thread's message loop.
        unsafe { PostQuitMessage(0) };
    }

    /// Tears everything down in reverse startup order. The keyboard goes first.
    fn shutdown(self, winevent_hooks: Option<WinEventHooks>) {
        log(&format!("shutting down; hook {}", hook::stats().to_json()));
        let App { keyboard, ctl, shell, icons, window, cache, .. } = self;
        if let Keyboard::Hooked(h) = keyboard {
            h.stop();
        }
        if let Some(c) = ctl {
            c.stop();
        }
        drop(winevent_hooks);
        drop(shell);
        drop(icons);
        drop(window);
        drop(cache);
    }
}

/// Whether Alt+Tab should be left to `fg` (remote desktop, virtual machine,
/// full-screen Direct3D game); see `whisk_core::standdown`. About 20-50 us.
fn foreground_stands_down(fg: HWND) -> bool {
    // SAFETY: the shell query has no preconditions.
    let d3d = matches!(unsafe { SHQueryUserNotificationState() }, Ok(QUNS_RUNNING_D3D_FULL_SCREEN));
    if fg.is_invalid() {
        return d3d;
    }
    let mut class = [0u16; 64];
    // SAFETY: the buffer is ours; the call accepts any window handle.
    let n = unsafe { GetClassNameW(fg, &mut class) }.max(0) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    let mut pid = 0u32;
    // SAFETY: pid is a valid out-pointer.
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    let mut path = String::new();
    // SAFETY: limited-information access; the handle is closed before returning.
    if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: buffer and length are ours.
        if unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok() {
            path = String::from_utf16_lossy(&buf[..len as usize]);
        }
        // SAFETY: our own handle.
        let _ = unsafe { CloseHandle(h) };
    }
    whisk_core::standdown::stands_down(&path, &class, d3d)
}

/// Milliseconds since boot (the clock of the app index).
fn now_ms() -> u64 {
    // SAFETY: no preconditions.
    unsafe { GetTickCount64() }
}

fn start_keyboard(router: HWND, config: &Config) -> Keyboard {
    match hook::spawn(router, config.key_filter_config()) {
        Ok(h) => Keyboard::Hooked(h),
        Err(e) => {
            log(&format!("keyboard hook could not be installed: {e}"));
            Keyboard::Failed
        }
    }
}

extern "system" fn router_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_WHISK_COMMAND | WM_WHISK_HOOK_COMMAND | WM_WHISK_WINEVENT | WM_WHISK_ICON_READY | WM_WHISK_APPS_READY | WM_WHISK_CTL
        | WM_WHISK_HOOK_STATUS | WM_WHISK_SHELL | WM_TIMER => {
            let handled = APP.with(|a| match a.try_borrow_mut() {
                Ok(mut guard) => {
                    if let Some(app) = guard.as_mut() {
                        app.on_message(msg, wparam, lparam);
                    }
                    true
                }
                Err(_) => false,
            });
            if !handled && msg != WM_TIMER {
                // Re-entered while the app is busy (a nested message loop inside an
                // OS call): handle it after the current message instead of dropping it.
                // SAFETY: posting to our own router window never blocks.
                let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        // SAFETY: default handling with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_router() -> windows::core::Result<HWND> {
    // SAFETY: registering a class and creating a message-only window on this
    // thread; the class name is 'static and the WNDCLASSW lives for the call.
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null())?;
        let class = w!("WhiskRouter");
        let wc = WNDCLASSW { lpfnWndProc: Some(router_proc), hInstance: module.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("WhiskRouter"),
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
    }
}

/// Normal run: single instance, config, logging, window cache, WinEvent hooks,
/// switcher window, icon worker, tray, ctl server, then the keyboard hook last
/// (so the hook only goes live once the UI can respond). Returns on quit.
pub fn run(cli: &Cli) -> ExitCode {
    run_mode(cli, RunMode::Normal)
}

/// `--demo`: the real app without the keyboard hook and without the tray; it
/// opens the switcher at once and exits when the session ends (click, ctl) or
/// after `--exit-after` ms (default 5000). `WHISK_UI_DEMO=1` runs the UI
/// owner's rendering harness instead (see `ui/demo.rs` for its knobs).
pub fn run_demo(cli: &Cli) -> ExitCode {
    if std::env::var_os("WHISK_UI_DEMO").is_some() {
        return ui::demo::run(cli);
    }
    run_mode(cli, RunMode::Demo)
}

fn run_mode(cli: &Cli, mode: RunMode) -> ExitCode {
    if let Some(p) = &cli.config_path {
        shell::config_file::set_path_override(std::path::PathBuf::from(p));
    }
    logging::init(&cli.instance);
    shell::panic::install(&cli.instance);
    let guard = match single_instance::acquire(&cli.instance) {
        Ok(Acquire::Acquired(g)) => g,
        Ok(Acquire::AlreadyRunning) => {
            let signal = single_instance::signal_running(&cli.instance);
            eprintln!("whisk: instance '{}' is already running ({signal:?})", cli.instance);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("whisk: cannot create the instance mutex: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = match start_and_run(cli, mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log(&format!("startup failed: {e}"));
            eprintln!("whisk: startup failed: {e}");
            ExitCode::FAILURE
        }
    };
    log("exited");
    logging::flush(Duration::from_millis(500));
    drop(guard);
    code
}

fn start_and_run(cli: &Cli, mode: RunMode) -> windows::core::Result<()> {
    let (config, warnings) = shell::config_file::load();
    for w in &warnings {
        log(&format!("config: {w:?}"));
    }
    let router = create_router()?;

    let mut window = SwitcherWindow::create(router, config.theme)?;
    window.set_options(UiOptions::from_config(&config));
    let cache = WindowCache::new(window.hwnd());
    let icons = IconCache::new(router, ui::icon_px_for_scale(window.scale()));
    let winevent_hooks = match winevents::install(router) {
        Ok(h) => Some(h),
        Err(e) => {
            log(&format!("WinEvent hooks failed, the window list will not update live: {e}"));
            None
        }
    };
    let shell = match mode {
        RunMode::Normal => match Shell::start(&cli.instance, router, config.clone(), warnings) {
            Ok(s) => Some(s),
            Err(e) => {
                log(&format!("tray could not start: {e}"));
                None
            }
        },
        RunMode::Demo => None,
    };
    let ctl = match CtlServer::start(&cli.instance, router) {
        Ok(c) => Some(c),
        Err(e) => {
            log(&format!("control pipe could not start: {e}"));
            None
        }
    };
    let switcher = Switcher::new(config.switcher_config());
    let (apps_tx, apps_rx) = channel();
    let mut app = App {
        mode,
        router,
        config,
        switcher,
        window,
        cache,
        icons,
        keyboard: Keyboard::NotUsed,
        shell,
        ctl,
        lifecycle: Lifecycle::Running,
        guard: ForegroundGuard::NoSession,
        apps: AppIndex::Empty,
        apps_tx,
        apps_rx,
    };
    // SAFETY: no preconditions.
    hook::set_stand_down(foreground_stands_down(unsafe { GetForegroundWindow() }));
    app.prewarm_icons();
    if app.config.launch_apps {
        app.begin_app_scan("startup");
    }
    if mode == RunMode::Normal {
        app.keyboard = start_keyboard(router, &app.config);
        if let (Some(s), Keyboard::Failed) = (&app.shell, &app.keyboard) {
            s.set_hook_health(HookHealth::Lost);
        }
    }
    log(&format!(
        "ready: {} windows, keyboard {}, private bytes {}",
        app.cache.windows().len(),
        match app.keyboard {
            Keyboard::Hooked(_) => "hooked",
            Keyboard::Paused => "paused",
            Keyboard::Failed => "FAILED",
            Keyboard::NotUsed => "not used",
        },
        ui::private_bytes()
    ));
    APP.with(|a| *a.borrow_mut() = Some(app));

    let exit_after = cli.exit_after_ms.or((mode == RunMode::Demo).then_some(DEMO_DEFAULT_EXIT_MS));
    if let Some(ms) = exit_after {
        // SAFETY: arming a timer on our own router window.
        unsafe { SetTimer(Some(router), TIMER_EXIT, ms.max(1), None) };
    }
    if mode == RunMode::Demo {
        let (w, l) = Command::Open { reverse: false }.encode();
        // SAFETY: posting to our own router window.
        let _ = unsafe { PostMessageW(Some(router), WM_WHISK_COMMAND, WPARAM(w), LPARAM(l)) };
    }

    let mut msg = MSG::default();
    // SAFETY: standard message loop; msg is a valid out-parameter. GetMessageW
    // returns 0 on WM_QUIT and -1 on error; both end the loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
        app.shutdown(winevent_hooks);
    }
    // SAFETY: destroying our own router window on its thread, after every
    // thread that posts to it has stopped (late posts fail harmlessly).
    let _ = unsafe { DestroyWindow(router) };
    Ok(())
}
