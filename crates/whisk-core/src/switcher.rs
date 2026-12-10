//! The UI-thread state machine. Types FROZEN; owner: integrator.
//!
//! The app feeds every [`Command`] plus the current window list (MRU order,
//! from the window cache) into [`Switcher::handle`] and executes the returned
//! [`Effect`]s in order. The switcher never calls the OS.
//!
//! Transitions (each is a named step in `handle`):
//!
//! | From    | Command                           | To      | Effects                                   |
//! |---------|-----------------------------------|---------|-------------------------------------------|
//! | Hidden  | Open, delay = 0                   | Visible | SetPreview(sel), Show                     |
//! | Hidden  | Open, delay > 0                   | Pending | StartShowTimer(delay)                     |
//! | Pending | ShowDelayElapsed                  | Visible | SetPreview(sel), Show                     |
//! | Pending | Next/Prev/...                     | Pending | (selection moves, nothing drawn)          |
//! | Pending | Commit                            | Hidden  | Activate(sel)  (quick tap, never shown)   |
//! | Visible | Next/Prev/First/Last/Hover/Char…  | Visible | SetPreview(sel), Redraw                   |
//! | Visible | Commit / Click                    | Hidden  | Hide, SetPreview(None), Activate(sel)     |
//! | any     | Cancel                            | Hidden  | Hide (if shown), SetPreview(None)         |
//! | Visible | CloseSelected                     | Visible | Close(sel)  (list updates via WindowsChanged) |
//! | Hidden  | anything else                     | Hidden  | none                                      |
//!
//! Open selects index 1 (the previous window), or the last window when
//! `reverse`, or index 0 when only one window exists.

use crate::command::Command;
use crate::model::{WindowId, WindowInfo};
use crate::search::Match;
use crate::view::ViewModel;

/// Side effects for the app to execute, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Position (layout) and show the switcher window, topmost, with focus.
    Show,
    /// Hide the switcher window.
    Hide,
    /// Repaint from [`Switcher::view`].
    Redraw,
    /// Point the DWM thumbnail at this window, or unregister it with `None`.
    SetPreview(Option<WindowId>),
    /// Bring this window to the foreground (restore if minimised).
    Activate(WindowId),
    /// Ask this window to close (`WM_CLOSE`), never force-kill.
    Close(WindowId),
    /// Arm a one-shot timer; when it fires feed [`Command::ShowDelayElapsed`].
    StartShowTimer { delay_ms: u32 },
}

/// Named states of the switcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No session.
    Hidden,
    /// Session open, waiting out the show delay; nothing on screen yet.
    Pending,
    /// Session open and the window is on screen.
    Visible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitcherConfig {
    pub show_delay_ms: u32,
}

/// UI-thread switcher state.
#[derive(Clone, Debug)]
pub struct Switcher {
    config: SwitcherConfig,
    phase: Phase,
    /// Windows captured at Open and refreshed on WindowsChanged (MRU order).
    windows: Vec<WindowInfo>,
    /// Filter result over `windows`, in display order.
    matches: Vec<Match>,
    /// Index into `matches`; `None` when `matches` is empty.
    selected: Option<usize>,
    query: String,
    scroll: usize,
    /// Rows that fit on screen, reported by the UI after layout.
    visible_rows: usize,
}

impl Switcher {
    pub fn new(config: SwitcherConfig) -> Self {
        Switcher {
            config,
            phase: Phase::Hidden,
            windows: Vec::new(),
            matches: Vec::new(),
            selected: None,
            query: String::new(),
            scroll: 0,
            visible_rows: usize::MAX,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn config(&self) -> SwitcherConfig {
        self.config
    }

    /// Apply a config reload. Takes effect at the next Open.
    pub fn set_config(&mut self, config: SwitcherConfig) {
        self.config = config;
    }

    /// Currently selected window.
    pub fn selected_id(&self) -> Option<WindowId> {
        let m = self.matches.get(self.selected?)?;
        Some(self.windows.get(m.index)?.id)
    }

    /// Current filter text.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// First visible row.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Tell the switcher how many rows fit (from layout) so it can scroll.
    pub fn set_visible_rows(&mut self, rows: usize) {
        self.visible_rows = rows;
    }

    /// Feeds one command. `windows` is the window cache's current list, MRU order.
    pub fn handle(&mut self, cmd: Command, windows: &[WindowInfo]) -> Vec<Effect> {
        let _ = (cmd, windows);
        unimplemented!("Switcher::handle (owner: integrator)")
    }

    /// What to draw now.
    pub fn view(&self) -> ViewModel {
        unimplemented!("Switcher::view (owner: integrator)")
    }
}
