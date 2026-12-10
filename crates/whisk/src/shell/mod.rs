//! Process-level plumbing around the switcher. Owner: shell.
//!
//! Startup order for `Mode::Run` (all on the main/UI thread):
//!
//! ```ignore
//! shell::logging::init(&cli.instance);
//! shell::panic::install(&cli.instance);
//! let _guard = match shell::single_instance::acquire(&cli.instance)? {
//!     Acquire::Acquired(g) => g,
//!     Acquire::AlreadyRunning => { shell::single_instance::signal_running(&cli.instance); return ExitCode::SUCCESS; }
//! };
//! let (config, warnings) = shell::config_file::load();
//! // ... create the router window, switcher window, worker, hook ...
//! let shell = shell::Shell::start(&cli.instance, router_hwnd, config, warnings)?;
//! // router WndProc: shell::WM_WHISK_SHELL => match ShellEvent::from_wparam(wparam) { ... }
//! // quit: shell.close_modal_ui(); PostQuitMessage(0); after the loop: drop(shell).
//! ```

pub mod autostart;
pub mod config_file;
pub mod console;
pub mod logging;
pub mod panic;
pub mod paths;
pub mod single_instance;
pub mod tray;

use std::marker::PhantomData;

use whisk_core::config::{Config, ConfigWarning};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub use tray::{HookHealth, NoticeKind, RunState};

/// Posted by the shell window to the app's router window.
/// wParam = [`ShellEvent`] as usize, lParam = 0.
/// (Requested for msg.rs; lives here until the integrator moves it.)
pub const WM_WHISK_SHELL: u32 = WM_APP + 0x20;

/// Something the app must act on. Shell has already updated its own state
/// (tray icon, tooltip) when it posts these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum ShellEvent {
    /// User chose Pause: stop taking Alt+Tab (unhook or pass everything through).
    Paused = 1,
    /// User chose Resume (or started Whisk again while paused).
    Resumed = 2,
    /// The config file changed and parsed to a different Config: read [`Shell::config`].
    ConfigChanged = 3,
    /// User chose Exit: shut down (drop the Shell, unhook, leave the loop).
    ExitRequested = 4,
    /// Another `whisk.exe` with this instance name was started and exited.
    /// The shell already showed a notification; the app may ignore this.
    SecondInstance = 5,
}

impl ShellEvent {
    pub fn from_wparam(wparam: WPARAM) -> Option<ShellEvent> {
        Some(match wparam.0 {
            1 => ShellEvent::Paused,
            2 => ShellEvent::Resumed,
            3 => ShellEvent::ConfigChanged,
            4 => ShellEvent::ExitRequested,
            5 => ShellEvent::SecondInstance,
            _ => return None,
        })
    }
}

pub(crate) fn post_event(router: HWND, event: ShellEvent) {
    // SAFETY: posting to the router window; if it is gone the post just fails.
    let _ = unsafe { PostMessageW(Some(router), WM_WHISK_SHELL, WPARAM(event as usize), LPARAM(0)) };
}

/// The running shell: tray icon, config watcher, second-instance listener.
/// Lives on the UI thread (not `Send`); dropping it removes the tray icon.
pub struct Shell {
    hwnd: HWND,
    _ui_thread_only: PhantomData<*const ()>,
}

impl Shell {
    /// Creates the hidden shell window, adds the tray icon, starts watching
    /// the config folder, and shows a notification for `startup_warnings`
    /// (or for a crash in the previous run, or a first-run welcome).
    /// `router` receives [`WM_WHISK_SHELL`]. Call once, on the UI thread.
    pub fn start(instance: &str, router: HWND, config: Config, startup_warnings: Vec<ConfigWarning>) -> windows::core::Result<Shell> {
        let hwnd = tray::start(instance, router, config, startup_warnings)?;
        Ok(Shell { hwnd, _ui_thread_only: PhantomData })
    }

    /// The config in force (the last one that parsed; bad values keep their last good value).
    pub fn config(&self) -> Config {
        tray::config().unwrap_or_default()
    }

    pub fn run_state(&self) -> RunState {
        tray::run_state().unwrap_or(RunState::Active)
    }

    /// Sets Paused/Active from the app's side (for example a ctl verb). Posts no event.
    pub fn set_run_state(&self, run: RunState) {
        tray::set_run_state(run);
    }

    /// Reports the keyboard hook's health; `Lost` shows a notification once.
    pub fn set_hook_health(&self, hook: HookHealth) {
        tray::set_hook_health(hook);
    }

    /// Shows a tray notification (also written to the log).
    pub fn notify(&self, kind: NoticeKind, title: &str, text: &str) {
        tray::notify(kind, title, text);
    }

    /// Closes the tray menu or About dialog if open. Call before `PostQuitMessage`
    /// when quitting for a reason other than [`ShellEvent::ExitRequested`]
    /// (for example `ctl quit`): a modal loop would otherwise swallow the quit.
    pub fn close_modal_ui(&self) {
        tray::close_modal_ui();
    }

    /// The hidden shell window (a valid owner for dialogs).
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        tray::stop();
    }
}
