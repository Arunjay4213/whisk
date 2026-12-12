//! Randomised sequence tests: a simulated keyboard drives the real KeyFilter,
//! whose commands drive the real Switcher over a window list that changes
//! underneath. Invariants are checked after every single event.
//!
//! Deterministic: a fixed set of seeds through a small xorshift generator, so
//! a failure prints its seed and step and reproduces exactly.

use whisk_core::command::Command;
use whisk_core::keyfilter::{
    FilterState, HeldKey, InjectedPolicy, KeyDirection, KeyEvent, KeyFilter, KeyFilterConfig, KeySource, KeyVerdict,
    Modifiers, MENU_MASK_VK, vk,
};
use whisk_core::switcher::{Effect, Phase, Switcher, SwitcherConfig};
use whisk_core::view::ViewModel;
use whisk_core::{WindowId, WindowInfo};

/// xorshift64* - tiny, deterministic, good enough for test sequences.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

const MODIFIERS: [u16; 9] =
    [vk::LMENU, vk::RMENU, vk::LSHIFT, vk::RSHIFT, vk::LCONTROL, vk::RCONTROL, vk::LWIN, vk::RWIN, vk::MENU];

fn is_modifier(k: u16) -> bool {
    MODIFIERS.contains(&k) || k == vk::SHIFT || k == vk::CONTROL
}

/// Keys weighted towards the ones that matter (Alt and Tab).
fn random_key(r: &mut Rng) -> u16 {
    match r.below(100) {
        0..=21 => vk::TAB,
        22..=37 => vk::LMENU,
        38..=43 => vk::RMENU,
        44..=51 => vk::LSHIFT,
        52..=53 => vk::RSHIFT,
        54..=56 => vk::LCONTROL,
        57 => vk::RCONTROL,
        58 => vk::LWIN,
        59 => vk::MENU,
        60..=63 => vk::ESCAPE,
        64..=67 => vk::RETURN,
        68..=71 => vk::BACK,
        72..=73 => vk::DELETE,
        74..=75 => vk::KEY_Q,
        76..=77 => vk::OEM_3,
        78..=89 => r.pick(&[vk::KEY_A, vk::KEY_A + 2, vk::KEY_A + 13, vk::KEY_A + 14, vk::KEY_A + 4, vk::SPACE, vk::OEM_1]),
        90..=95 => r.pick(&[vk::UP, vk::DOWN, vk::LEFT, vk::RIGHT, vk::HOME, vk::END]),
        96..=97 => r.pick(&[vk::PRIOR, vk::NEXT, vk::SNAPSHOT, 0xAD]),
        _ => 0x73, // F4: never a switcher key
    }
}

fn window(id: u64, app: u64) -> WindowInfo {
    let apps = ["Code", "Outlook", "Notepad", "Edge", "Terminal"];
    let app = apps[app as usize % apps.len()];
    WindowInfo {
        id: WindowId(id),
        title: format!("{app} window {id} - doc{}", id % 7),
        app_name: app.into(),
        app_key: app.to_lowercase(),
        pid: id as u32,
        minimized: id.is_multiple_of(5),
    }
}

/// Simulated physical keyboard and what applications have seen.
struct Sim {
    rng: Rng,
    filter: KeyFilter,
    switcher: Switcher,
    windows: Vec<WindowInfo>,
    next_id: u64,
    /// Physically held keys, in press order.
    held: Vec<u16>,
    /// Swallow verdict of the first down of each held key's current press.
    first_verdict: [Option<bool>; 256],
    /// Keys applications believe are down (non-modifiers).
    app_down: [bool; 256],
    /// Opens minus ends seen from the filter.
    open_sessions: i64,
    /// Last preview the app was told to show.
    preview: Option<WindowId>,
    shown: bool,
    trace: Vec<String>,
    seed: u64,
    step: usize,
}

impl Sim {
    fn new(seed: u64, delay: u32, config: KeyFilterConfig) -> Sim {
        let mut rng = Rng::new(seed);
        let n = rng.below(8) as u64;
        let windows: Vec<_> = (0..n).map(|i| window(i + 1, rng.next() % 5)).collect();
        Sim {
            rng,
            filter: KeyFilter::new(config),
            switcher: Switcher::new(SwitcherConfig { show_delay_ms: delay, launch_apps: true }),
            next_id: n + 1,
            windows,
            held: Vec::new(),
            first_verdict: [None; 256],
            app_down: [false; 256],
            open_sessions: 0,
            preview: None,
            shown: false,
            trace: Vec::new(),
            seed,
            step: 0,
        }
    }

    fn fail(&self, msg: &str) -> ! {
        let tail: Vec<_> = self.trace.iter().rev().take(25).rev().cloned().collect();
        panic!("seed {} step {}: {msg}\nlast events:\n  {}", self.seed, self.step, tail.join("\n  "));
    }

    fn check(&self, ok: bool, msg: &str) {
        if !ok {
            self.fail(msg);
        }
    }

    fn source(&mut self) -> KeySource {
        if self.rng.chance(15) { KeySource::Injected } else { KeySource::Physical }
    }

    fn key(&mut self, k: u16, dir: KeyDirection, source: KeySource) {
        let before = self.filter.state();
        let v = self.filter.on_key(KeyEvent { vk: k, direction: dir, source });
        self.trace.push(format!("{k:#04x} {dir:?} {source:?} -> swallow={} cmd={:?} state={:?}", v.swallow, v.command, self.filter.state()));
        let idx = k as usize & 0xFF;

        if is_modifier(k) {
            self.check(!v.swallow, "a modifier was swallowed");
        }
        match dir {
            KeyDirection::Down => match self.first_verdict[idx] {
                None => self.first_verdict[idx] = Some(v.swallow),
                Some(first) => self.check(first == v.swallow, "auto-repeat changed pass/swallow class"),
            },
            KeyDirection::Up => {
                let first = self.first_verdict[idx].take();
                self.check(first == Some(v.swallow), "key-up verdict differs from its key-down verdict");
            }
        }
        if !is_modifier(k) {
            match (dir, v.swallow) {
                (KeyDirection::Down, false) => self.app_down[idx] = true,
                (KeyDirection::Up, false) => {
                    self.check(self.app_down[idx], "application saw a key-up without a key-down");
                    self.app_down[idx] = false;
                }
                (KeyDirection::Up, true) => self.check(!self.app_down[idx], "swallowed the up of a key the application saw go down"),
                (KeyDirection::Down, true) => self.check(!self.app_down[idx], "swallowed a repeat of a key the application holds"),
            }
        }

        // Session accounting.
        match v.command {
            Some(Command::Open { .. } | Command::OpenSticky { .. }) => {
                self.check(before == FilterState::Idle, "Open emitted while a session was open");
                let sticky = matches!(v.command, Some(Command::OpenSticky { .. }));
                self.check(
                    self.filter.state() == if sticky { FilterState::Sticky } else { FilterState::Session },
                    "Open kind disagrees with the filter state",
                );
                self.check(v.needs_menu_mask(), "Open without menu mask");
                self.open_sessions += 1;
                // The hook thread injects the mask after the callback: it must be invisible.
                let st = self.filter.state();
                for d in [KeyDirection::Down, KeyDirection::Up] {
                    let m = self.filter.on_key(KeyEvent { vk: MENU_MASK_VK, direction: d, source: KeySource::OwnInjection });
                    self.check(!m.swallow && m.command.is_none(), "menu mask not passed cleanly");
                }
                self.check(self.filter.state() == st, "menu mask changed state");
            }
            Some(Command::Commit | Command::Cancel) => {
                self.check(before.is_open(), "Commit/Cancel emitted outside a session");
                self.open_sessions -= 1;
            }
            _ => {}
        }
        self.check(self.open_sessions == self.filter.state().is_open() as i64, "session count mismatch");
        if self.filter.state() == FilterState::Session {
            self.check(self.filter.modifiers().alt, "session open without Alt held");
        }
        if let Some(c) = v.command {
            self.ui(c);
        }
    }

    fn real_mods(&self) -> Modifiers {
        let any = |ks: &[u16]| self.held.iter().any(|h| ks.contains(h));
        Modifiers {
            alt: any(&[vk::LMENU, vk::RMENU, vk::MENU]),
            shift: any(&[vk::LSHIFT, vk::RSHIFT]),
            ctrl: any(&[vk::LCONTROL, vk::RCONTROL]),
            win: any(&[vk::LWIN, vk::RWIN]),
        }
    }

    /// Feeds a command to the switcher on the "UI thread" and checks its invariants.
    fn ui(&mut self, c: Command) {
        let before = self.switcher.phase();
        let fx = self.switcher.handle(c, &self.windows);
        self.trace.push(format!("  ui {c:?} {before:?}->{:?} fx={fx:?}", self.switcher.phase()));
        for e in &fx {
            match e.clone() {
                Effect::Show => {
                    self.check(!self.shown, "Show while shown");
                    self.shown = true;
                }
                Effect::Hide => {
                    self.check(self.shown, "Hide while hidden");
                    self.shown = false;
                }
                Effect::SetPreview(p) => {
                    self.check(p != self.preview || p.is_none(), "redundant SetPreview");
                    self.preview = p;
                }
                Effect::Activate(id) => self.check(self.windows.iter().any(|w| w.id == id), "Activate of a window not in the list"),
                Effect::Close(id) => {
                    self.check(self.windows.iter().any(|w| w.id == id), "Close of a window not in the list");
                    self.check(self.shown, "Close while not visible");
                }
                Effect::Redraw => self.check(self.shown, "Redraw while hidden"),
                Effect::StartShowTimer { .. } => self.check(before == Phase::Hidden, "timer armed outside Open"),
                Effect::Launch(_) => self.check(!self.shown, "Launch before Hide"),
            }
        }
        let phase = self.switcher.phase();
        self.check(self.shown == phase.is_shown(), "shown flag disagrees with phase");
        if matches!(c, Command::Commit | Command::Cancel) || (matches!(c, Command::Click(_)) && phase == Phase::Hidden) {
            self.check(phase == Phase::Hidden, "Commit/Cancel left the switcher open");
        }
        let v = self.switcher.view();
        check_view(self, &v);
        if phase.is_shown() {
            self.check(self.preview == self.switcher.selected_id(), "preview is not the selected window");
        } else {
            self.check(self.preview.is_none(), "preview registered while not visible");
        }
        // Wiring rule for the integrator: when the UI ends a session itself
        // (mouse click), it tells the hook thread, which calls end_session().
        if phase == Phase::Hidden && before != Phase::Hidden && self.filter.state().is_open() {
            self.check(matches!(c, Command::Click(_)), "switcher hid on its own while the keyboard session is open");
            self.filter.end_session();
            self.open_sessions -= 1;
        }
        if self.switcher.phase() != Phase::Hidden {
            self.check(self.filter.state().is_open(), "switcher open without a keyboard session");
        }
        self.check(
            (self.switcher.phase() == Phase::Sticky) == (self.filter.state() == FilterState::Sticky),
            "sticky switcher and sticky keyboard session disagree",
        );
    }

    /// One random action.
    fn act(&mut self) {
        self.step += 1;
        let roll = self.rng.below(100);
        match roll {
            // Press a key that is not held.
            0..=44 => {
                let k = random_key(&mut self.rng);
                if !self.held.contains(&k) {
                    let s = self.source();
                    self.held.push(k);
                    self.key(k, KeyDirection::Down, s);
                }
            }
            // Auto-repeat a held key.
            45..=59 => {
                if !self.held.is_empty() {
                    let k = self.held[self.rng.below(self.held.len())];
                    let s = self.source();
                    self.key(k, KeyDirection::Down, s);
                }
            }
            // Release a held key.
            60..=89 => {
                if !self.held.is_empty() {
                    let i = self.rng.below(self.held.len());
                    let k = self.held.remove(i);
                    // The generic Alt up releases the whole Alt group in the filter; mirror it.
                    if k == vk::MENU {
                        self.held.retain(|h| *h != vk::LMENU && *h != vk::RMENU);
                        for side in [vk::LMENU, vk::RMENU] {
                            self.first_verdict[side as usize] = None;
                        }
                    }
                    let s = self.source();
                    self.key(k, KeyDirection::Up, s);
                }
            }
            // A window opens.
            90..=92 => {
                let id = self.next_id;
                self.next_id += 1;
                let app = self.rng.next() % 5;
                let at = self.rng.below(self.windows.len() + 1);
                self.windows.insert(at, window(id, app));
                self.ui(Command::WindowsChanged);
            }
            // A window closes (sometimes the selected one).
            93..=95 => {
                if !self.windows.is_empty() {
                    let i = match self.switcher.selected_id() {
                        Some(id) if self.rng.chance(50) => self.windows.iter().position(|w| w.id == id).unwrap_or(0),
                        _ => self.rng.below(self.windows.len()),
                    };
                    self.windows.remove(i);
                    self.ui(Command::WindowsChanged);
                }
            }
            // Mouse and timer.
            96 => {
                let n = self.switcher.row_count() + 2;
                let i = self.rng.below(n);
                self.ui(Command::Hover(i));
            }
            97 => {
                if self.rng.chance(30) {
                    let n = self.switcher.row_count() + 1;
                    let i = self.rng.below(n);
                    self.ui(Command::Click(i));
                }
            }
            98 => self.ui(Command::ShowDelayElapsed),
            // Hook-thread resync with the true state (no events were lost, so nothing changes).
            _ => {
                let st = self.filter.state();
                let mods = self.real_mods();
                self.check(self.filter.modifiers() == mods, "filter modifiers drifted from the keyboard");
                let held = self.held.clone();
                let c = self.filter.resync_keys(|k| held.contains(&k));
                self.check(c.is_none() && self.filter.state() == st, "resync changed state without lost events");
                self.check(self.filter.modifiers() == mods, "resync changed the modifiers without lost events");
            }
        }
    }

    /// Releases every held key and checks the idle invariants.
    fn release_all(&mut self) {
        while !self.held.is_empty() {
            let i = self.rng.below(self.held.len());
            let k = self.held.remove(i);
            if k == vk::MENU {
                self.held.retain(|h| *h != vk::LMENU && *h != vk::RMENU);
                for side in [vk::LMENU, vk::RMENU] {
                    self.first_verdict[side as usize] = None;
                }
            }
            self.key(k, KeyDirection::Up, KeySource::Physical);
        }
        // A sticky session outlives the keys; Esc ends it.
        if self.filter.state() == FilterState::Sticky {
            self.check(self.switcher.phase() == Phase::Sticky, "sticky keyboard session without a sticky switcher");
            self.first_verdict[vk::ESCAPE as usize] = Some(true);
            let v = self.filter.on_key(KeyEvent { vk: vk::ESCAPE, direction: KeyDirection::Down, source: KeySource::Physical });
            self.check(v == KeyVerdict { swallow: true, command: Some(Command::Cancel) }, "Esc did not cancel a sticky session");
            self.open_sessions -= 1;
            self.ui(Command::Cancel);
            self.key(vk::ESCAPE, KeyDirection::Up, KeySource::Physical);
        }
        self.check(self.filter.state() == FilterState::Idle, "session still open after all keys released");
        self.check(self.filter.modifiers() == Modifiers::default(), "a modifier is logically held after release");
        self.check(self.filter.all_released(), "filter believes a key is still held");
        self.check(self.open_sessions == 0, "an Open without its Commit/Cancel");
        self.check(self.switcher.phase() == Phase::Hidden, "switcher still open after all keys released");
        self.check(!self.app_down.iter().any(|d| *d), "an application believes a key is stuck down");
        for k in 0u16..256 {
            self.check(self.filter.held(k) == HeldKey::Released, "held key left behind");
        }
    }
}

fn check_view(sim: &Sim, v: &ViewModel) {
    match v.selected {
        Some(i) => sim.check(i < v.rows.len(), "selected index out of range"),
        None => sim.check(v.rows.is_empty() || sim.switcher.phase() == Phase::Hidden, "rows but no selection"),
    }
    if sim.switcher.phase() == Phase::Hidden {
        sim.check(v.rows.is_empty() && v.selected.is_none(), "hidden switcher still holds rows");
    } else {
        sim.check(v.total == sim.switcher.view().total, "total");
        sim.check(v.rows.len() <= v.total, "more rows than windows");
        sim.check(v.rows.is_empty() && v.scroll == 0 || v.scroll < v.rows.len(), "scroll past the end");
        if let Some(sel) = v.selected {
            sim.check(sel >= v.scroll, "selection scrolled out of view (above)");
        }
        for r in &v.rows {
            for rg in &r.title_matches {
                sim.check(r.title.is_char_boundary(rg.start) && r.title.is_char_boundary(rg.end) && rg.end <= r.title.len(), "bad highlight");
            }
        }
        if v.query.is_empty() {
            sim.check(v.rows.len() == v.total, "unfiltered view hides windows");
        }
    }
}

fn run(seeds: std::ops::Range<u64>, steps: usize, delay: u32, config: KeyFilterConfig) -> usize {
    let mut events = 0;
    for seed in seeds {
        let mut sim = Sim::new(seed, delay, config);
        sim.switcher.set_visible_rows(1 + (seed as usize % 6));
        for _ in 0..steps {
            sim.act();
            // Every so often, let go of everything and check the idle invariants.
            if sim.rng.chance(2) {
                sim.release_all();
            }
        }
        sim.release_all();
        events += sim.step;
    }
    events
}

#[test]
fn random_sequences_instant_show() {
    let n = run(0..400, 400, 0, KeyFilterConfig::default());
    assert!(n >= 400 * 400);
}

#[test]
fn random_sequences_with_show_delay() {
    run(1000..1300, 400, 150, KeyFilterConfig::default());
}

/// Ctrl+Alt+Tab sticky sessions: random keys with no modifier held, then
/// Enter or Esc. Exactly one Open and one end per session, the switcher stays
/// shown with nothing held, and no key is left stuck for applications.
#[test]
fn random_sticky_sessions() {
    for seed in 0..2000u64 {
        let mut r = Rng::new(seed);
        let mut f = KeyFilter::new(KeyFilterConfig::default());
        let mut sw = Switcher::new(SwitcherConfig { show_delay_ms: 150, launch_apps: true });
        let ws: Vec<_> = (0..(r.below(8) as u64)).map(|i| window(i + 1, i % 5)).collect();
        let k = |f: &mut KeyFilter, vk, d| f.on_key(KeyEvent { vk, direction: d, source: KeySource::Physical });
        let ctrl = r.pick(&[vk::LCONTROL, vk::RCONTROL]);
        let alt = if ctrl == vk::RCONTROL { r.pick(&[vk::LMENU, vk::RMENU]) } else { vk::LMENU };
        k(&mut f, ctrl, KeyDirection::Down);
        k(&mut f, alt, KeyDirection::Down);
        let v = k(&mut f, vk::TAB, KeyDirection::Down);
        assert!(v.swallow && matches!(v.command, Some(Command::OpenSticky { .. })), "seed {seed}");
        sw.handle(v.command.unwrap(), &ws);
        assert_eq!(sw.phase(), Phase::Sticky, "seed {seed}");
        // Release the chord in random order: nothing ends.
        let mut ups = [vk::TAB, alt, ctrl];
        if r.chance(50) {
            ups.swap(0, 2);
        }
        for u in ups {
            let v = k(&mut f, u, KeyDirection::Up);
            assert!(v.command.is_none(), "seed {seed}");
        }
        assert_eq!(f.state(), FilterState::Sticky, "seed {seed}");
        let mut app_down = [false; 256];
        let mut first = [None::<bool>; 256];
        let mut held: Vec<u16> = Vec::new();
        for _ in 0..r.below(40) {
            let key = r.pick(&[vk::TAB, vk::DOWN, vk::UP, vk::KEY_A, vk::KEY_Q, vk::BACK, vk::OEM_3, vk::PRIOR, 0x73, vk::LSHIFT, vk::LCONTROL, vk::KEY_A + 2]);
            let d = if held.contains(&key) && r.chance(60) { KeyDirection::Up } else { KeyDirection::Down };
            let v = k(&mut f, key, d);
            let i = key as usize;
            match d {
                KeyDirection::Down => {
                    if !held.contains(&key) {
                        held.push(key);
                        first[i] = Some(v.swallow);
                    }
                    assert_eq!(first[i], Some(v.swallow), "seed {seed}: repeat changed class");
                    if !v.swallow {
                        app_down[i] = true;
                    }
                }
                KeyDirection::Up => {
                    held.retain(|h| *h != key);
                    assert_eq!(first[i].take(), Some(v.swallow), "seed {seed}: up differs from down");
                    app_down[i] = false;
                }
            }
            assert!(!matches!(v.command, Some(Command::Commit | Command::Cancel | Command::Open { .. } | Command::OpenSticky { .. })), "seed {seed}");
            if let Some(c) = v.command {
                sw.handle(c, &ws);
            }
            assert_eq!(sw.phase(), Phase::Sticky, "seed {seed}");
            assert_eq!(f.state(), FilterState::Sticky, "seed {seed}");
        }
        for key in held.drain(..) {
            let v = k(&mut f, key, KeyDirection::Up);
            assert_eq!(first[key as usize].take(), Some(v.swallow), "seed {seed}");
        }
        let end = r.pick(&[vk::RETURN, vk::ESCAPE]);
        let v = k(&mut f, end, KeyDirection::Down);
        let c = v.command.unwrap();
        assert!(v.swallow && matches!(c, Command::Commit | Command::Cancel), "seed {seed}");
        sw.handle(c, &ws);
        assert!(k(&mut f, end, KeyDirection::Up).swallow);
        assert_eq!(sw.phase(), Phase::Hidden, "seed {seed}");
        assert_eq!(f.state(), FilterState::Idle, "seed {seed}");
        assert!(f.all_released(), "seed {seed}");
        assert_eq!(f.modifiers(), Modifiers::default(), "seed {seed}");
    }
}

#[test]
fn random_sequences_close_key_freed_and_injected_ignored() {
    let cfg = KeyFilterConfig { close_vk: None, injected: InjectedPolicy::Ignore, ..KeyFilterConfig::default() };
    run(2000..2300, 400, 0, cfg);
}

/// Alt+Tab, any amount of Tab/Shift/arrows/typing, then Alt-up: exactly one Commit.
#[test]
fn every_alt_tab_session_ends_with_exactly_one_commit_or_cancel() {
    for seed in 0..2000u64 {
        let mut r = Rng::new(seed);
        let mut f = KeyFilter::new(KeyFilterConfig::default());
        let alt = r.pick(&[vk::LMENU, vk::RMENU]);
        let mut ends = 0;
        let mut opens = 0;
        let mut count = |c: Option<Command>| match c {
            Some(Command::Commit | Command::Cancel) => ends += 1,
            Some(Command::Open { .. }) => opens += 1,
            _ => {}
        };
        count(f.on_key(KeyEvent { vk: alt, direction: KeyDirection::Down, source: KeySource::Physical }).command);
        count(f.on_key(KeyEvent { vk: vk::TAB, direction: KeyDirection::Down, source: KeySource::Physical }).command);
        let mut held: Vec<u16> = vec![vk::TAB];
        for _ in 0..r.below(30) {
            let k = r.pick(&[vk::TAB, vk::LSHIFT, vk::DOWN, vk::UP, vk::KEY_A, vk::BACK, vk::OEM_3, vk::HOME, 0x73]);
            let dir = if held.contains(&k) && r.chance(60) { KeyDirection::Up } else { KeyDirection::Down };
            if dir == KeyDirection::Up {
                held.retain(|h| *h != k);
            } else if !held.contains(&k) {
                held.push(k);
            }
            count(f.on_key(KeyEvent { vk: k, direction: dir, source: KeySource::Physical }).command);
        }
        // Optionally end with Esc or Enter while Alt is still down.
        match r.below(3) {
            0 => count(f.on_key(KeyEvent { vk: vk::ESCAPE, direction: KeyDirection::Down, source: KeySource::Physical }).command),
            1 => count(f.on_key(KeyEvent { vk: vk::RETURN, direction: KeyDirection::Down, source: KeySource::Physical }).command),
            _ => {}
        }
        count(f.on_key(KeyEvent { vk: alt, direction: KeyDirection::Up, source: KeySource::Physical }).command);
        assert_eq!(opens, 1, "seed {seed}");
        assert_eq!(ends, 1, "seed {seed}");
        assert_eq!(f.state(), FilterState::Idle);
    }
}

/// The OS drops hook events (LowLevelHooksTimeout). After a full resync the
/// filter is back in step and no session or modifier is stuck.
#[test]
fn recovers_from_dropped_events() {
    for seed in 0..500u64 {
        let mut r = Rng::new(seed);
        let mut f = KeyFilter::new(KeyFilterConfig::default());
        let mut held: Vec<u16> = Vec::new();
        for _ in 0..200 {
            let k = random_key(&mut r);
            let dir = if held.contains(&k) && r.chance(50) { KeyDirection::Up } else { KeyDirection::Down };
            match dir {
                KeyDirection::Up => held.retain(|h| *h != k && !(k == vk::MENU && (*h == vk::LMENU || *h == vk::RMENU))),
                KeyDirection::Down => {
                    if !held.contains(&k) {
                        held.push(k)
                    }
                }
            }
            if r.chance(10) {
                continue; // dropped: the hook never saw it
            }
            let _ = f.on_key(KeyEvent { vk: k, direction: dir, source: KeySource::Physical });
        }
        // The real keyboard: release everything; some ups are dropped too.
        for k in held.drain(..) {
            if !r.chance(30) {
                let _ = f.on_key(KeyEvent { vk: k, direction: KeyDirection::Up, source: KeySource::Physical });
            }
        }
        let _ = f.resync_keys(|_| false);
        if f.state() == FilterState::Sticky {
            assert_eq!(f.on_key(KeyEvent { vk: vk::ESCAPE, direction: KeyDirection::Down, source: KeySource::Physical }).command, Some(Command::Cancel));
            let _ = f.on_key(KeyEvent { vk: vk::ESCAPE, direction: KeyDirection::Up, source: KeySource::Physical });
        }
        assert_eq!(f.state(), FilterState::Idle, "seed {seed}");
        assert!(f.all_released(), "seed {seed}");
        assert_eq!(f.modifiers(), Modifiers::default(), "seed {seed}");
        // And it still works.
        let open = |f: &mut KeyFilter, k, d| f.on_key(KeyEvent { vk: k, direction: d, source: KeySource::Physical });
        open(&mut f, vk::LMENU, KeyDirection::Down);
        assert_eq!(open(&mut f, vk::TAB, KeyDirection::Down).command, Some(Command::Open { reverse: false }), "seed {seed}");
        assert_eq!(open(&mut f, vk::LMENU, KeyDirection::Up).command, Some(Command::Commit), "seed {seed}");
    }
}
