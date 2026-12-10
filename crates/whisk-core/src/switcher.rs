//! The UI-thread state machine. Types FROZEN; owner: core.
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
//! | Hidden  | OpenSticky (any delay)            | Sticky  | SetPreview(sel), Show                     |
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
//! `Sticky` behaves like `Visible` for every command (navigation, typing,
//! Hover, Click, CloseSelected, Commit, Cancel); it differs only in how it is
//! entered (Ctrl+Alt+Tab, shown at once whatever the show delay) and in that
//! the keyboard side keeps it open after every key is released.
//!
//! Open selects index 1 (the previous window), or the last window when
//! `reverse`, or index 0 when only one window exists. When the foreground
//! window is not row 0 (the desktop, the taskbar or a tool window is in front,
//! see [`Switcher::set_foreground_first`]) Open selects index 0 instead, so a
//! quick tap returns to the most recently used window, as in Windows.
//!
//! Further rules (all named steps in `handle`, all unit-tested):
//!
//! * **Open while a session is open** (ctl `show` twice, or a reverse Open)
//!   moves the selection like Next (Prev when `reverse`).
//! * **Selection wraps** at both ends for Next/Prev.
//! * **Typing while Pending** (Char, Backspace) applies the filter and reveals
//!   the switcher at once: the user is clearly using it. **CloseSelected while
//!   Pending** only reveals it and closes nothing: never close a window the
//!   user has not seen selected. SameAppNext moves the selection without
//!   revealing.
//! * **Filtering**: a Char re-ranks and selects the best match (row 0),
//!   except that the window that was in the foreground at Open is skipped when
//!   another match has the same score (typing an app name should reach its
//!   other window, not the one you are in). A Backspace re-ranks and keeps the
//!   selected window if it is still listed, else selects row 0; a Backspace
//!   that empties the query restores the default selection of Open. An empty
//!   result gives `selected = None`; Commit then only hides.
//! * **PageUp / PageDown** move by the number of visible rows minus one and
//!   stop at the ends (no wrap).
//! * **WindowsChanged during a session** keeps the session's order stable:
//!   windows still open keep their position (with fresh titles), closed ones
//!   drop out, new ones are appended in MRU order. The selected window stays
//!   selected; if it closed, the row that took its place is selected (the next
//!   one, or the new last one). So closing with Q/Delete moves to the next row.
//! * **Commit** only activates a window that is in the list passed with the
//!   Commit, so a window that closed a moment ago is never activated.
//! * **SetPreview** is emitted only when the previewed window changes;
//!   **Redraw** whenever anything visible changed. Show implies a full paint
//!   (the app paints from `view()` when it shows the window).
//! * **Hover / Click** are ignored unless Visible (the mouse cannot be over a
//!   hidden window). Indices out of range are ignored.
//! * **ShowDelayElapsed** outside Pending is a stale timer and is ignored.
//! * Leaving a session releases the window snapshot.

use crate::command::Command;
use crate::model::{WindowId, WindowInfo};
use crate::layout;
use crate::search::{self, Match};
use crate::view::{Row, ViewModel};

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
    /// Sticky session (Ctrl+Alt+Tab): the window is on screen and stays there
    /// after the keys are released, until Enter, Esc, a click or the UI ends it.
    Sticky,
}

impl Phase {
    /// `true` when the switcher window is on screen (Visible or Sticky).
    pub const fn is_shown(self) -> bool {
        matches!(self, Phase::Visible | Phase::Sticky)
    }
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
    /// Window the DWM thumbnail currently shows (what the last SetPreview said).
    previewed: Option<WindowId>,
    /// Whether the window list's row 0 is the foreground window (set by the
    /// app before each Open; see [`Switcher::set_foreground_first`]).
    foreground_first: bool,
    /// The foreground window at Open, when it is listed (row 0 then).
    origin: Option<WindowId>,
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
            previewed: None,
            foreground_first: true,
            origin: None,
        }
    }

    /// Tell the switcher whether row 0 of the list the next Open receives is
    /// the foreground window. It is not when the desktop, the taskbar or an
    /// unlisted tool window is in front; Open then selects row 0.
    pub fn set_foreground_first(&mut self, yes: bool) {
        self.foreground_first = yes;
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

    /// Tell the switcher how many rows fit (the length of `Layout::rows`) so it can scroll.
    /// Takes effect immediately; does not emit effects (the app is about to lay out and paint).
    pub fn set_visible_rows(&mut self, rows: usize) {
        self.visible_rows = rows;
        self.fix_scroll();
    }

    /// Feeds one command. `windows` is the window cache's current list, MRU order.
    pub fn handle(&mut self, cmd: Command, windows: &[WindowInfo]) -> Vec<Effect> {
        let mut fx = Vec::new();
        match (self.phase, cmd) {
            (Phase::Hidden, Command::Open { reverse }) => self.open(reverse, OpenKind::Held, windows, &mut fx),
            (Phase::Hidden, Command::OpenSticky { reverse }) => self.open(reverse, OpenKind::Sticky, windows, &mut fx),
            (Phase::Hidden, _) => {}
            (_, Command::Open { reverse } | Command::OpenSticky { reverse }) => {
                self.step(if reverse { Step::Prev } else { Step::Next }, &mut fx)
            }
            (Phase::Pending, Command::ShowDelayElapsed) => self.reveal(Phase::Visible, &mut fx),
            (Phase::Visible | Phase::Sticky, Command::ShowDelayElapsed) => {}
            (_, Command::Commit) => self.commit(windows, &mut fx),
            (_, Command::Cancel) => self.close_session(&mut fx),
            (_, Command::Next) => self.step(Step::Next, &mut fx),
            (_, Command::Prev) => self.step(Step::Prev, &mut fx),
            (_, Command::First) => self.step(Step::First, &mut fx),
            (_, Command::Last) => self.step(Step::Last, &mut fx),
            (_, Command::PageUp) => self.step(Step::PageUp, &mut fx),
            (_, Command::PageDown) => self.step(Step::PageDown, &mut fx),
            (_, Command::SameAppNext) => self.same_app_next(&mut fx),
            (_, Command::Char(c)) => self.type_char(c, &mut fx),
            (_, Command::Backspace) => self.backspace(&mut fx),
            (Phase::Pending, Command::CloseSelected) => self.reveal(Phase::Visible, &mut fx),
            (Phase::Visible | Phase::Sticky, Command::CloseSelected) => {
                if let Some(id) = self.selected_id() {
                    fx.push(Effect::Close(id));
                }
            }
            (Phase::Pending, Command::Hover(_) | Command::Click(_)) => {}
            (Phase::Visible | Phase::Sticky, Command::Hover(n)) => {
                if n < self.matches.len() {
                    self.select(Some(n), &mut fx);
                }
            }
            (Phase::Visible | Phase::Sticky, Command::Click(n)) => {
                if n < self.matches.len() {
                    self.select(Some(n), &mut fx);
                    fx.clear(); // the session ends right away; no intermediate preview/redraw
                    self.commit(windows, &mut fx);
                }
            }
            (_, Command::WindowsChanged) => self.refresh(windows, &mut fx),
        }
        fx
    }

    /// What to draw now.
    pub fn view(&self) -> ViewModel {
        let rows = self
            .matches
            .iter()
            .filter_map(|m| {
                let w = self.windows.get(m.index)?;
                Some(Row {
                    id: w.id,
                    title: w.title.clone(),
                    app_name: w.app_name.clone(),
                    app_key: w.app_key.clone(),
                    minimized: w.minimized,
                    title_matches: m.title_ranges.clone(),
                    app_matches: m.app_ranges.clone(),
                })
            })
            .collect();
        ViewModel { rows, selected: self.selected, query: self.query.clone(), scroll: self.scroll, total: self.windows.len() }
    }

    /// Number of rows in the current view (after filtering).
    pub fn row_count(&self) -> usize {
        self.matches.len()
    }

    // ---- named transitions -------------------------------------------------

    /// Hidden -> Pending, Visible or Sticky.
    fn open(&mut self, reverse: bool, kind: OpenKind, windows: &[WindowInfo], fx: &mut Vec<Effect>) {
        self.windows.clear();
        self.windows.extend_from_slice(windows);
        self.query.clear();
        self.matches = search::rank("", &self.windows);
        self.scroll = 0;
        self.previewed = None;
        self.origin = if self.foreground_first { self.windows.first().map(|w| w.id) } else { None };
        self.selected = self.default_selection(reverse);
        self.fix_scroll();
        match kind {
            OpenKind::Sticky => self.reveal(Phase::Sticky, fx),
            OpenKind::Held if self.config.show_delay_ms == 0 => self.reveal(Phase::Visible, fx),
            OpenKind::Held => {
                self.phase = Phase::Pending;
                fx.push(Effect::StartShowTimer { delay_ms: self.config.show_delay_ms });
            }
        }
    }

    /// Selection Open makes over the unfiltered list.
    fn default_selection(&self, reverse: bool) -> Option<usize> {
        let n = self.matches.len();
        match n {
            0 => None,
            1 => Some(0),
            _ if reverse => Some(n - 1),
            _ if self.origin.is_some() => Some(1),
            _ => Some(0),
        }
    }

    /// Pending -> Visible, or Hidden -> Visible/Sticky (the instant opens).
    fn reveal(&mut self, to: Phase, fx: &mut Vec<Effect>) {
        self.phase = to;
        self.previewed = self.selected_id();
        fx.push(Effect::SetPreview(self.previewed));
        fx.push(Effect::Show);
    }

    /// Pending/Visible -> Hidden, activating the selection if it still exists.
    fn commit(&mut self, windows: &[WindowInfo], fx: &mut Vec<Effect>) {
        let target = self.selected_id().filter(|id| windows.iter().any(|w| w.id == *id));
        self.close_session(fx);
        if let Some(id) = target {
            fx.push(Effect::Activate(id));
        }
    }

    /// Pending/Visible -> Hidden without activating anything.
    fn close_session(&mut self, fx: &mut Vec<Effect>) {
        if self.phase.is_shown() {
            fx.push(Effect::Hide);
            fx.push(Effect::SetPreview(None));
        }
        self.phase = Phase::Hidden;
        self.windows.clear();
        self.matches.clear();
        self.selected = None;
        self.query.clear();
        self.scroll = 0;
        self.previewed = None;
        self.origin = None;
    }

    fn step(&mut self, step: Step, fx: &mut Vec<Effect>) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        let cur = self.selected.unwrap_or(0);
        let next = match step {
            Step::Next => (cur + 1) % n,
            Step::Prev => (cur + n - 1) % n,
            Step::First => 0,
            Step::Last => n - 1,
            Step::PageUp => cur.saturating_sub(self.page()),
            Step::PageDown => (cur + self.page()).min(n - 1),
        };
        self.select(Some(next), fx);
    }

    fn same_app_next(&mut self, fx: &mut Vec<Effect>) {
        let n = self.matches.len();
        let Some(cur) = self.selected else { return };
        let Some(key) = self.windows.get(self.matches[cur].index).map(|w| w.app_key.as_str()) else { return };
        let found = (1..n).map(|k| (cur + k) % n).find(|&i| self.windows[self.matches[i].index].app_key == key);
        if let Some(i) = found {
            self.select(Some(i), fx);
        }
    }

    /// Rows one PageUp/PageDown moves: the visible rows minus one, at least 1.
    fn page(&self) -> usize {
        self.visible_rows.min(self.matches.len()).saturating_sub(1).max(1)
    }

    fn type_char(&mut self, c: char, fx: &mut Vec<Effect>) {
        self.query.push(c);
        self.rerank();
        let best = self.best_match();
        self.filter_changed(best, fx);
    }

    /// Row 0 of a filtered list, or row 1 when row 0 is the window the user is
    /// already in and row 1 scores the same.
    fn best_match(&self) -> Option<usize> {
        let first = self.matches.first()?;
        let first_is_origin = self.origin.is_some() && self.windows.get(first.index).map(|w| w.id) == self.origin;
        match self.matches.get(1) {
            Some(second) if first_is_origin && second.score == first.score => Some(1),
            _ => Some(0),
        }
    }

    fn backspace(&mut self, fx: &mut Vec<Effect>) {
        if self.query.pop().is_none() {
            return;
        }
        let keep = self.selected_id();
        self.rerank();
        let sel = if self.query.is_empty() {
            self.default_selection(false)
        } else {
            keep.and_then(|id| self.position_of(id)).or(if self.matches.is_empty() { None } else { Some(0) })
        };
        self.filter_changed(sel, fx);
    }

    /// After the query changed: select, then reveal if still Pending.
    fn filter_changed(&mut self, sel: Option<usize>, fx: &mut Vec<Effect>) {
        self.selected = sel;
        self.scroll = 0;
        self.fix_scroll();
        match self.phase {
            Phase::Pending => self.reveal(Phase::Visible, fx),
            Phase::Visible | Phase::Sticky => self.emit_changed(true, fx),
            Phase::Hidden => {}
        }
    }

    /// Merges a new window list into the session (see module docs).
    fn refresh(&mut self, windows: &[WindowInfo], fx: &mut Vec<Effect>) {
        let old_sel_id = self.selected_id();
        let old_sel_pos = self.selected;
        let mut merged: Vec<WindowInfo> = Vec::with_capacity(windows.len());
        for old in &self.windows {
            if let Some(new) = windows.iter().find(|w| w.id == old.id) {
                merged.push(new.clone());
            }
        }
        for new in windows {
            if !self.windows.iter().any(|w| w.id == new.id) {
                merged.push(new.clone());
            }
        }
        if merged == self.windows {
            return;
        }
        self.windows = merged;
        self.rerank();
        let n = self.matches.len();
        self.selected = match old_sel_id.and_then(|id| self.position_of(id)) {
            Some(i) => Some(i),
            None if n == 0 => None,
            None => Some(old_sel_pos.unwrap_or(0).min(n - 1)),
        };
        self.fix_scroll();
        if self.phase.is_shown() {
            self.emit_changed(true, fx);
        }
    }

    // ---- helpers -----------------------------------------------------------

    fn rerank(&mut self) {
        self.matches = search::rank(&self.query, &self.windows);
    }

    fn position_of(&self, id: WindowId) -> Option<usize> {
        self.matches.iter().position(|m| self.windows.get(m.index).is_some_and(|w| w.id == id))
    }

    fn select(&mut self, sel: Option<usize>, fx: &mut Vec<Effect>) {
        let changed = sel != self.selected;
        self.selected = sel;
        self.fix_scroll();
        if self.phase.is_shown() {
            self.emit_changed(changed, fx);
        }
    }

    /// Shown only: SetPreview if the previewed window changed, Redraw if anything changed.
    fn emit_changed(&mut self, redraw: bool, fx: &mut Vec<Effect>) {
        let id = self.selected_id();
        if id != self.previewed {
            self.previewed = id;
            fx.push(Effect::SetPreview(id));
        }
        if redraw {
            fx.push(Effect::Redraw);
        }
    }

    fn fix_scroll(&mut self) {
        let n = self.matches.len();
        self.scroll = match self.selected {
            Some(sel) => layout::scroll_to_show(sel, self.scroll, self.visible_rows, n),
            None => 0,
        };
    }
}

/// Selection moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Next,
    Prev,
    First,
    Last,
    PageUp,
    PageDown,
}

/// How a session was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenKind {
    /// Alt+Tab: Alt is held; the show delay applies.
    Held,
    /// Ctrl+Alt+Tab: shown at once and kept open.
    Sticky,
}

#[cfg(test)]
mod tests {
    use super::*;
    use Effect::*;

    fn w(id: u64, title: &str, app: &str) -> WindowInfo {
        WindowInfo { id: WindowId(id), title: title.into(), app_name: app.into(), app_key: app.to_lowercase(), pid: 1, minimized: false }
    }
    fn list() -> Vec<WindowInfo> {
        vec![
            w(10, "main.rs", "Code"),
            w(11, "Inbox", "Outlook"),
            w(12, "notes.txt", "Notepad"),
            w(13, "whisk - Code", "Code"),
            w(14, "Calendar", "Outlook"),
        ]
    }
    fn sw(delay: u32) -> Switcher {
        Switcher::new(SwitcherConfig { show_delay_ms: delay })
    }
    fn id(n: u64) -> Option<WindowId> {
        Some(WindowId(n))
    }

    #[test]
    fn instant_open_selects_previous_and_commit_activates() {
        let ws = list();
        let mut s = sw(0);
        assert_eq!(s.handle(Command::Open { reverse: false }, &ws), vec![SetPreview(id(11)), Show]);
        assert_eq!(s.phase(), Phase::Visible);
        assert_eq!(s.view().selected, Some(1));
        assert_eq!(s.handle(Command::Next, &ws), vec![SetPreview(id(12)), Redraw]);
        assert_eq!(s.handle(Command::Commit, &ws), vec![Hide, SetPreview(None), Activate(WindowId(12))]);
        assert_eq!(s.phase(), Phase::Hidden);
        assert_eq!(s.view(), ViewModel::default());
    }

    #[test]
    fn reverse_open_selects_last_and_wraps() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: true }, &ws);
        assert_eq!(s.selected_id(), id(14));
        s.handle(Command::Next, &ws);
        assert_eq!(s.selected_id(), id(10));
        s.handle(Command::Prev, &ws);
        assert_eq!(s.selected_id(), id(14));
        s.handle(Command::First, &ws);
        assert_eq!(s.selected_id(), id(10));
        s.handle(Command::Last, &ws);
        assert_eq!(s.selected_id(), id(14));
    }

    #[test]
    fn single_and_empty_lists() {
        let one = vec![w(1, "a", "A")];
        let mut s = sw(0);
        assert_eq!(s.handle(Command::Open { reverse: false }, &one), vec![SetPreview(id(1)), Show]);
        assert_eq!(s.handle(Command::Next, &one), vec![]); // wraps onto itself: nothing changed
        assert_eq!(s.handle(Command::Commit, &one), vec![Hide, SetPreview(None), Activate(WindowId(1))]);

        let mut s = sw(0);
        assert_eq!(s.handle(Command::Open { reverse: false }, &[]), vec![SetPreview(None), Show]);
        assert_eq!(s.view().selected, None);
        for c in [Command::Next, Command::Prev, Command::First, Command::Last, Command::SameAppNext, Command::CloseSelected, Command::Hover(0), Command::Click(0)] {
            assert_eq!(s.handle(c, &[]), vec![], "{c:?}");
        }
        assert_eq!(s.handle(Command::Commit, &[]), vec![Hide, SetPreview(None)]);
    }

    #[test]
    fn quick_tap_inside_delay_switches_without_showing() {
        let ws = list();
        let mut s = sw(120);
        assert_eq!(s.handle(Command::Open { reverse: false }, &ws), vec![StartShowTimer { delay_ms: 120 }]);
        assert_eq!(s.phase(), Phase::Pending);
        assert_eq!(s.handle(Command::Next, &ws), vec![]);
        assert_eq!(s.handle(Command::Commit, &ws), vec![Activate(WindowId(12))]);
        // The stale timer fires later: ignored.
        assert_eq!(s.handle(Command::ShowDelayElapsed, &ws), vec![]);
        assert_eq!(s.phase(), Phase::Hidden);
    }

    #[test]
    fn delay_elapsed_reveals_current_selection() {
        let ws = list();
        let mut s = sw(120);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::Next, &ws);
        assert_eq!(s.handle(Command::ShowDelayElapsed, &ws), vec![SetPreview(id(12)), Show]);
        assert_eq!(s.handle(Command::ShowDelayElapsed, &ws), vec![]);
        assert_eq!(s.handle(Command::Cancel, &ws), vec![Hide, SetPreview(None)]);
    }

    #[test]
    fn cancel_in_pending_has_no_effects() {
        let ws = list();
        let mut s = sw(50);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Cancel, &ws), vec![]);
        assert_eq!(s.phase(), Phase::Hidden);
    }

    #[test]
    fn typing_in_pending_reveals_and_close_in_pending_only_reveals() {
        let ws = list();
        let mut s = sw(200);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Char('n'), &ws), vec![SetPreview(s.selected_id()), Show]);
        assert_eq!(s.phase(), Phase::Visible);

        let mut s = sw(200);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::CloseSelected, &ws), vec![SetPreview(id(11)), Show]);
        assert_eq!(s.handle(Command::CloseSelected, &ws), vec![Close(WindowId(11))]);
    }

    #[test]
    fn hidden_ignores_everything_but_open() {
        let ws = list();
        let mut s = sw(0);
        for c in [Command::Next, Command::Commit, Command::Cancel, Command::CloseSelected, Command::Char('a'), Command::Backspace, Command::Hover(1), Command::Click(1), Command::WindowsChanged, Command::ShowDelayElapsed, Command::SameAppNext] {
            assert_eq!(s.handle(c, &ws), vec![], "{c:?}");
            assert_eq!(s.phase(), Phase::Hidden);
        }
    }

    #[test]
    fn open_again_moves_like_next_or_prev() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.selected_id(), id(12));
        s.handle(Command::Open { reverse: true }, &ws);
        assert_eq!(s.selected_id(), id(11));
    }

    #[test]
    fn filter_selects_best_match_and_backspace_keeps_selection() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::Char('c'), &ws);
        s.handle(Command::Char('o'), &ws);
        let v = s.view();
        assert_eq!(v.query, "co");
        assert_eq!(v.total, 5);
        // "Code" app windows rank first (prefix of app name), MRU order kept between them.
        assert_eq!(v.rows[0].id, WindowId(10));
        assert_eq!(v.rows[1].id, WindowId(13));
        assert!(!v.rows[0].app_matches.is_empty());
        // Row 0 is the window the user is in and row 1 ties with it: row 1 is selected.
        assert_eq!(v.selected, Some(1));
        s.handle(Command::Prev, &ws);
        assert_eq!(s.selected_id(), id(10));
        s.handle(Command::Next, &ws);
        assert_eq!(s.selected_id(), id(13));
        // Backspace widens the list and keeps window 13 selected.
        s.handle(Command::Backspace, &ws);
        assert_eq!(s.selected_id(), id(13));
        // Emptying the query restores Open's default selection (row 1).
        s.handle(Command::Backspace, &ws);
        assert_eq!(s.query(), "");
        assert_eq!(s.selected_id(), id(11));
        assert_eq!(s.view().rows.len(), 5);
        // Backspace on an empty query: no effects.
        assert_eq!(s.handle(Command::Backspace, &ws), vec![]);
    }

    #[test]
    fn filter_to_empty_and_commit_only_hides() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Char('z'), &ws), vec![SetPreview(None), Redraw]);
        let v = s.view();
        assert!(v.rows.is_empty());
        assert_eq!(v.selected, None);
        assert_eq!(s.handle(Command::Next, &ws), vec![]);
        assert_eq!(s.handle(Command::Commit, &ws), vec![Hide, SetPreview(None)]);
    }

    #[test]
    fn same_app_next_cycles_within_app() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws); // Outlook Inbox (11)
        s.handle(Command::SameAppNext, &ws);
        assert_eq!(s.selected_id(), id(14));
        s.handle(Command::SameAppNext, &ws);
        assert_eq!(s.selected_id(), id(11));
        s.handle(Command::Next, &ws); // Notepad: only window of its app
        assert_eq!(s.handle(Command::SameAppNext, &ws), vec![]);
        assert_eq!(s.selected_id(), id(12));
    }

    #[test]
    fn close_selected_then_window_disappears_selects_next_row() {
        let mut ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::CloseSelected, &ws), vec![Close(WindowId(11))]);
        ws.retain(|w| w.id != WindowId(11));
        assert_eq!(s.handle(Command::WindowsChanged, &ws), vec![SetPreview(id(12)), Redraw]);
        assert_eq!(s.view().selected, Some(1));
        // Close the last row: selection moves to the new last row.
        s.handle(Command::Last, &ws);
        s.handle(Command::CloseSelected, &ws);
        ws.retain(|w| w.id != WindowId(14));
        s.handle(Command::WindowsChanged, &ws);
        assert_eq!(s.selected_id(), id(13));
        // Close everything.
        s.handle(Command::WindowsChanged, &[]);
        assert_eq!(s.view().selected, None);
        assert_eq!(s.view().rows.len(), 0);
    }

    #[test]
    fn refusing_close_keeps_list() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::CloseSelected, &ws);
        // The app showed "save changes?" and stayed open: same list, no effects.
        assert_eq!(s.handle(Command::WindowsChanged, &ws), vec![]);
        assert_eq!(s.selected_id(), id(11));
    }

    #[test]
    fn windows_changed_keeps_session_order_and_appends_new() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        // The OS reorders MRU (our window took focus), retitles one, and a new window appears.
        let mut ws2 = vec![w(99, "New", "New"), ws[4].clone(), ws[3].clone(), ws[2].clone(), ws[1].clone(), ws[0].clone()];
        ws2[3].title = "notes.txt *".into();
        let fx = s.handle(Command::WindowsChanged, &ws2);
        assert_eq!(fx, vec![Redraw]);
        let ids: Vec<u64> = s.view().rows.iter().map(|r| r.id.0).collect();
        assert_eq!(ids, vec![10, 11, 12, 13, 14, 99]);
        assert_eq!(s.view().rows[2].title, "notes.txt *");
        assert_eq!(s.selected_id(), id(11));
    }

    #[test]
    fn commit_skips_window_that_vanished() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        let gone: Vec<_> = ws.iter().filter(|w| w.id != WindowId(11)).cloned().collect();
        assert_eq!(s.handle(Command::Commit, &gone), vec![Hide, SetPreview(None)]);
    }

    #[test]
    fn hover_and_click() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Hover(3), &ws), vec![SetPreview(id(13)), Redraw]);
        assert_eq!(s.handle(Command::Hover(3), &ws), vec![]);
        assert_eq!(s.handle(Command::Hover(42), &ws), vec![]);
        assert_eq!(s.handle(Command::Click(42), &ws), vec![]);
        assert_eq!(s.phase(), Phase::Visible);
        assert_eq!(s.handle(Command::Click(4), &ws), vec![Hide, SetPreview(None), Activate(WindowId(14))]);

        let mut s = sw(100);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Click(0), &ws), vec![]);
        assert_eq!(s.phase(), Phase::Pending);
    }

    #[test]
    fn scroll_follows_selection() {
        let ws: Vec<_> = (0..20).map(|i| w(i, &format!("w{i}"), "A")).collect();
        let mut s = sw(0);
        s.set_visible_rows(5);
        s.handle(Command::Open { reverse: true }, &ws);
        assert_eq!(s.view().scroll, 15);
        s.handle(Command::First, &ws);
        assert_eq!(s.view().scroll, 0);
        for _ in 0..6 {
            s.handle(Command::Next, &ws);
        }
        assert_eq!(s.view().scroll, 2);
        s.set_visible_rows(20);
        assert_eq!(s.view().scroll, 0);
    }

    #[test]
    fn view_rows_carry_highlights() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::Char('i'), &ws);
        s.handle(Command::Char('n'), &ws);
        s.handle(Command::Char('b'), &ws);
        let v = s.view();
        assert_eq!(v.rows.len(), 1);
        assert_eq!(v.rows[0].title_matches, vec![0..3]);
        assert_eq!(v.rows[0].app_key, "outlook");
    }
    #[test]
    fn filter_prefers_the_origin_window_only_when_it_scores_best() {
        let ws = list();
        let mut s = sw(0);
        s.handle(Command::Open { reverse: false }, &ws);
        // "main" matches only window 10 (the foreground one): it is selected.
        for c in "main".chars() {
            s.handle(Command::Char(c), &ws);
        }
        assert_eq!(s.selected_id(), id(10));
        // Without a listed foreground window there is no origin to skip.
        let mut s = sw(0);
        s.set_foreground_first(false);
        s.handle(Command::Open { reverse: false }, &ws);
        s.handle(Command::Char('c'), &ws);
        s.handle(Command::Char('o'), &ws);
        assert_eq!(s.selected_id(), id(10));
    }

    #[test]
    fn foreground_not_listed_selects_row_zero() {
        let ws = list();
        let mut s = sw(0);
        s.set_foreground_first(false);
        assert_eq!(s.handle(Command::Open { reverse: false }, &ws), vec![SetPreview(id(10)), Show]);
        assert_eq!(s.handle(Command::Commit, &ws), vec![Hide, SetPreview(None), Activate(WindowId(10))]);
        // Reverse still starts at the last row.
        s.handle(Command::Open { reverse: true }, &ws);
        assert_eq!(s.selected_id(), id(14));
    }

    #[test]
    fn sticky_opens_at_once_and_behaves_like_visible() {
        let ws = list();
        let mut s = sw(200);
        assert_eq!(s.handle(Command::OpenSticky { reverse: false }, &ws), vec![SetPreview(id(11)), Show]);
        assert_eq!(s.phase(), Phase::Sticky);
        assert!(s.phase().is_shown());
        assert_eq!(s.handle(Command::ShowDelayElapsed, &ws), vec![]);
        assert_eq!(s.handle(Command::Next, &ws), vec![SetPreview(id(12)), Redraw]);
        assert_eq!(s.handle(Command::Char('o'), &ws).last(), Some(&Redraw));
        assert_eq!(s.phase(), Phase::Sticky);
        let other = if s.view().selected == Some(0) { 1 } else { 0 };
        assert_eq!(s.handle(Command::Hover(other), &ws).last(), Some(&Redraw));
        assert_eq!(s.view().selected, Some(other));
        assert_eq!(s.handle(Command::Commit, &ws).first(), Some(&Hide));
        assert_eq!(s.phase(), Phase::Hidden);
        // Click commits, Cancel hides, CloseSelected closes at once.
        s.handle(Command::OpenSticky { reverse: true }, &ws);
        assert_eq!(s.selected_id(), id(14));
        assert_eq!(s.handle(Command::CloseSelected, &ws), vec![Close(WindowId(14))]);
        assert_eq!(s.handle(Command::Click(2), &ws), vec![Hide, SetPreview(None), Activate(WindowId(12))]);
        s.handle(Command::OpenSticky { reverse: false }, &ws);
        assert_eq!(s.handle(Command::Cancel, &ws), vec![Hide, SetPreview(None)]);
        // A second OpenSticky while open moves like Next.
        s.handle(Command::OpenSticky { reverse: false }, &ws);
        s.handle(Command::OpenSticky { reverse: false }, &ws);
        assert_eq!(s.selected_id(), id(12));
    }

    #[test]
    fn page_up_and_down_move_by_a_page_without_wrapping() {
        let ws: Vec<_> = (0..20).map(|i| w(i, &format!("w{i}"), "A")).collect();
        let mut s = sw(0);
        s.set_visible_rows(5);
        s.handle(Command::Open { reverse: false }, &ws);
        assert_eq!(s.view().selected, Some(1));
        s.handle(Command::PageDown, &ws);
        assert_eq!(s.view().selected, Some(5));
        for _ in 0..10 {
            s.handle(Command::PageDown, &ws);
        }
        assert_eq!(s.view().selected, Some(19));
        s.handle(Command::PageUp, &ws);
        assert_eq!(s.view().selected, Some(15));
        for _ in 0..10 {
            s.handle(Command::PageUp, &ws);
        }
        assert_eq!(s.view().selected, Some(0));
    }
}
