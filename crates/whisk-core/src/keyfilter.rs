//! Keyboard classification for the low-level hook. Types FROZEN; owner: input.
//!
//! [`KeyFilter`] runs inside the `WH_KEYBOARD_LL` callback, so it must stay
//! allocation-free and O(1): it only touches its own fixed-size fields.
//!
//! Guarantees:
//! * Modifier key events (Alt, Shift, Ctrl, Win) are never swallowed, so the
//!   OS-level modifier state can never get stuck because of Whisk.
//! * A key-up is swallowed exactly when its key-down was swallowed, so no
//!   application ever sees an orphaned key-up or misses one.
//! * Events Whisk injected itself ([`KeySource::OwnInjection`]) always pass
//!   and never change state.

use crate::command::Command;

/// Windows virtual-key codes used by the filter (subset of `VIRTUAL_KEY`).
pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const DELETE: u16 = 0x2E;
    pub const KEY_0: u16 = 0x30;
    pub const KEY_9: u16 = 0x39;
    pub const KEY_A: u16 = 0x41;
    pub const KEY_Q: u16 = 0x51;
    pub const KEY_Z: u16 = 0x5A;
    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;
    pub const NUMPAD0: u16 = 0x60;
    pub const NUMPAD9: u16 = 0x69;
    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const LCONTROL: u16 = 0xA2;
    pub const RCONTROL: u16 = 0xA3;
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5;
    pub const OEM_1: u16 = 0xBA;
    pub const OEM_PLUS: u16 = 0xBB;
    pub const OEM_COMMA: u16 = 0xBC;
    pub const OEM_MINUS: u16 = 0xBD;
    pub const OEM_PERIOD: u16 = 0xBE;
    pub const OEM_2: u16 = 0xBF;
    /// Backtick / tilde on US layouts.
    pub const OEM_3: u16 = 0xC0;
    pub const OEM_4: u16 = 0xDB;
    pub const OEM_5: u16 = 0xDC;
    pub const OEM_6: u16 = 0xDD;
    pub const OEM_7: u16 = 0xDE;
    pub const OEM_102: u16 = 0xE2;
}

/// Key transition direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyDirection {
    Down,
    Up,
}

/// Where a key event came from (from `KBDLLHOOKSTRUCT.flags` and `dwExtraInfo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// A real keyboard.
    Physical,
    /// `SendInput` from another program (AutoHotkey, test drivers, remote tools).
    Injected,
    /// `SendInput` from Whisk itself, recognised by [`OWN_INJECTION_TAG`] in `dwExtraInfo`.
    OwnInjection,
}

/// Value Whisk puts in `KEYBDINPUT.dwExtraInfo` for keys it injects (for example the
/// dummy key that stops a lone Alt release from opening an app's menu bar).
pub const OWN_INJECTION_TAG: usize = 0x5748_4953; // "WHIS"

/// One raw event from the low-level keyboard hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk: u16,
    pub direction: KeyDirection,
    pub source: KeySource,
}

/// What the hook must do with an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct KeyVerdict {
    /// `true`: return 1 from the hook (the key never reaches applications).
    /// `false`: call `CallNextHookEx`.
    pub swallow: bool,
    /// Command to post to the UI thread, if any.
    pub command: Option<Command>,
}

impl KeyVerdict {
    const PASS: KeyVerdict = KeyVerdict { swallow: false, command: None };
    const fn swallow(command: Option<Command>) -> KeyVerdict {
        KeyVerdict { swallow: true, command }
    }
}

/// How injected (non-Whisk) key events are treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InjectedPolicy {
    /// Injected events drive Whisk exactly like physical ones (default; needed
    /// for remapping tools and for end-to-end tests that use `SendInput`).
    Accept,
    /// Injected events only update modifier tracking and always pass through.
    Ignore,
}

/// Key bindings and policies for [`KeyFilter`]. Built from [`crate::config::Config`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyFilterConfig {
    /// Extra key (besides Delete) that closes the selected window. `None` frees
    /// it for type-to-filter. Default: Q.
    pub close_vk: Option<u16>,
    /// Key that jumps to the next window of the same app. Default: backtick.
    pub same_app_vk: u16,
    pub injected: InjectedPolicy,
}

impl Default for KeyFilterConfig {
    fn default() -> Self {
        KeyFilterConfig { close_vk: Some(vk::KEY_Q), same_app_vk: vk::OEM_3, injected: InjectedPolicy::Accept }
    }
}

/// Whether a switcher session is open from the keyboard's point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterState {
    /// No session: only Alt+Tab is intercepted.
    Idle,
    /// Alt+Tab was pressed and Alt is still held: navigation keys are intercepted.
    Session,
}

/// Physical state of each modifier group (either side counts).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub win: bool,
}

/// Fixed-size set of virtual-key codes (256 bits, no allocation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct KeySet([u64; 4]);

impl KeySet {
    fn insert(&mut self, vk: u16) {
        let vk = (vk & 0xFF) as usize;
        self.0[vk / 64] |= 1 << (vk % 64);
    }
    /// Removes `vk`, returning whether it was present.
    fn take(&mut self, vk: u16) -> bool {
        let vk = (vk & 0xFF) as usize;
        let bit = 1u64 << (vk % 64);
        let was = self.0[vk / 64] & bit != 0;
        self.0[vk / 64] &= !bit;
        was
    }
}

/// The keyboard state machine. One instance lives on the hook thread.
#[derive(Clone, Debug)]
pub struct KeyFilter {
    config: KeyFilterConfig,
    state: FilterState,
    mods: Modifiers,
    /// Keys whose key-down was swallowed and whose key-up has not arrived yet.
    swallowed_down: KeySet,
}

enum ModifierKey {
    Alt,
    Shift,
    Ctrl,
    Win,
}

fn modifier_of(vkc: u16) -> Option<ModifierKey> {
    match vkc {
        vk::MENU | vk::LMENU | vk::RMENU => Some(ModifierKey::Alt),
        vk::SHIFT | vk::LSHIFT | vk::RSHIFT => Some(ModifierKey::Shift),
        vk::CONTROL | vk::LCONTROL | vk::RCONTROL => Some(ModifierKey::Ctrl),
        vk::LWIN | vk::RWIN => Some(ModifierKey::Win),
        _ => None,
    }
}

/// US-layout character for a key, used for type-to-filter. Keys that produce
/// text but have no mapping here are still swallowed during a session (so text
/// never leaks into the window behind) but produce no command.
pub fn printable_char(vkc: u16, shift: bool) -> Option<char> {
    match vkc {
        vk::KEY_A..=vk::KEY_Z => {
            let c = (b'a' + (vkc - vk::KEY_A) as u8) as char;
            Some(if shift { c.to_ascii_uppercase() } else { c })
        }
        vk::KEY_0..=vk::KEY_9 if !shift => Some((b'0' + (vkc - vk::KEY_0) as u8) as char),
        vk::NUMPAD0..=vk::NUMPAD9 => Some((b'0' + (vkc - vk::NUMPAD0) as u8) as char),
        vk::SPACE => Some(' '),
        vk::OEM_MINUS => Some(if shift { '_' } else { '-' }),
        vk::OEM_PERIOD if !shift => Some('.'),
        _ => None,
    }
}

fn is_text_key(vkc: u16) -> bool {
    matches!(vkc,
        vk::KEY_A..=vk::KEY_Z | vk::KEY_0..=vk::KEY_9 | vk::NUMPAD0..=vk::NUMPAD9 | vk::SPACE
        | vk::OEM_1..=vk::OEM_3 | vk::OEM_4..=vk::OEM_7 | vk::OEM_102)
}

impl KeyFilter {
    pub const fn new(config: KeyFilterConfig) -> Self {
        KeyFilter { config, state: FilterState::Idle, mods: Modifiers { alt: false, shift: false, ctrl: false, win: false }, swallowed_down: KeySet([0; 4]) }
    }

    pub fn state(&self) -> FilterState {
        self.state
    }

    pub fn modifiers(&self) -> Modifiers {
        self.mods
    }

    /// Applies new key bindings (config reload). Keeps the session state and the
    /// swallowed-key bookkeeping, so a reload during a session is harmless.
    pub fn set_config(&mut self, config: KeyFilterConfig) {
        self.config = config;
    }

    pub fn config(&self) -> KeyFilterConfig {
        self.config
    }

    /// Forgets everything: no session, no modifiers, no swallowed keys. Used
    /// when the OS stops delivering events to the hook for a while (session
    /// lock, secure desktop) or when the hook thread hands a session back to
    /// Windows. Returns [`Command::Cancel`] if a session was open, so the UI
    /// closes without switching.
    pub fn reset(&mut self, mods: Modifiers) -> Option<Command> {
        let was = self.state;
        self.state = FilterState::Idle;
        self.mods = mods;
        self.swallowed_down = KeySet::default();
        (was == FilterState::Session).then_some(Command::Cancel)
    }

    /// Re-synchronise with the real modifier state (for example from
    /// `GetAsyncKeyState` after the OS dropped hook events because of
    /// `LowLevelHooksTimeout`). If Alt is no longer down an open session is
    /// committed, exactly as if the release had been seen.
    pub fn resync(&mut self, mods: Modifiers) -> Option<Command> {
        self.mods = mods;
        if self.state == FilterState::Session && !mods.alt {
            self.state = FilterState::Idle;
            return Some(Command::Commit);
        }
        None
    }

    /// Classifies one event. O(1), never allocates, never blocks.
    pub fn on_key(&mut self, ev: KeyEvent) -> KeyVerdict {
        if ev.source == KeySource::OwnInjection {
            return KeyVerdict::PASS;
        }
        let down = ev.direction == KeyDirection::Down;

        if let Some(m) = modifier_of(ev.vk) {
            match m {
                ModifierKey::Alt => self.mods.alt = down,
                ModifierKey::Shift => self.mods.shift = down,
                ModifierKey::Ctrl => self.mods.ctrl = down,
                ModifierKey::Win => self.mods.win = down,
            }
            // Modifiers always pass. Releasing Alt ends the session.
            if !down && matches!(m, ModifierKey::Alt) && self.state == FilterState::Session {
                self.state = FilterState::Idle;
                return KeyVerdict { swallow: false, command: Some(Command::Commit) };
            }
            return KeyVerdict::PASS;
        }

        if ev.source == KeySource::Injected && self.config.injected == InjectedPolicy::Ignore {
            return KeyVerdict::PASS;
        }

        if !down {
            // Swallow an up exactly when its down was swallowed.
            return if self.swallowed_down.take(ev.vk) { KeyVerdict::swallow(None) } else { KeyVerdict::PASS };
        }

        let verdict = match self.state {
            FilterState::Idle => self.on_down_idle(ev.vk),
            FilterState::Session => self.on_down_session(ev.vk),
        };
        if verdict.swallow {
            self.swallowed_down.insert(ev.vk);
        } else {
            // A key-down that reaches applications owns its key-up. Clearing a stale
            // mark (left by a key-up the OS never delivered, e.g. across a session
            // lock) guarantees that up is not swallowed and the key never sticks.
            self.swallowed_down.take(ev.vk);
        }
        verdict
    }

    fn on_down_idle(&mut self, vkc: u16) -> KeyVerdict {
        let m = self.mods;
        if vkc == vk::TAB && m.alt && !m.ctrl && !m.win {
            self.state = FilterState::Session;
            return KeyVerdict::swallow(Some(Command::Open { reverse: m.shift }));
        }
        KeyVerdict::PASS
    }

    fn on_down_session(&mut self, vkc: u16) -> KeyVerdict {
        let shift = self.mods.shift;
        let cmd = match vkc {
            vk::TAB => Some(if shift { Command::Prev } else { Command::Next }),
            vk::UP | vk::LEFT => Some(Command::Prev),
            vk::DOWN | vk::RIGHT => Some(Command::Next),
            vk::HOME => Some(Command::First),
            vk::END => Some(Command::Last),
            vk::RETURN => {
                self.state = FilterState::Idle;
                Some(Command::Commit)
            }
            vk::ESCAPE => {
                self.state = FilterState::Idle;
                Some(Command::Cancel)
            }
            vk::DELETE => Some(Command::CloseSelected),
            vk::BACK => Some(Command::Backspace),
            k if Some(k) == self.config.close_vk => Some(Command::CloseSelected),
            k if k == self.config.same_app_vk => Some(Command::SameAppNext),
            k if is_text_key(k) => printable_char(k, shift).map(Command::Char),
            _ => return KeyVerdict::PASS,
        };
        KeyVerdict::swallow(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(vk: u16, direction: KeyDirection) -> KeyEvent {
        KeyEvent { vk, direction, source: KeySource::Physical }
    }
    fn down(f: &mut KeyFilter, k: u16) -> KeyVerdict {
        f.on_key(ev(k, KeyDirection::Down))
    }
    fn up(f: &mut KeyFilter, k: u16) -> KeyVerdict {
        f.on_key(ev(k, KeyDirection::Up))
    }
    fn filter() -> KeyFilter {
        KeyFilter::new(KeyFilterConfig::default())
    }

    #[test]
    fn alt_tab_opens_and_alt_release_commits() {
        let mut f = filter();
        assert_eq!(down(&mut f, vk::LMENU), KeyVerdict::PASS);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::swallow(Some(Command::Open { reverse: false })));
        assert_eq!(f.state(), FilterState::Session);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::swallow(Some(Command::Next)));
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict { swallow: false, command: Some(Command::Commit) });
        assert_eq!(f.state(), FilterState::Idle);
    }

    #[test]
    fn shift_reverses() {
        let mut f = filter();
        down(&mut f, vk::RMENU);
        down(&mut f, vk::LSHIFT);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: true }));
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Prev));
        up(&mut f, vk::LSHIFT);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Next));
    }

    #[test]
    fn plain_keys_pass_when_idle() {
        let mut f = filter();
        for k in [vk::TAB, vk::KEY_A, vk::ESCAPE, vk::RETURN, vk::DELETE, vk::OEM_3] {
            assert_eq!(down(&mut f, k), KeyVerdict::PASS);
            assert_eq!(up(&mut f, k), KeyVerdict::PASS);
        }
    }

    #[test]
    fn ctrl_alt_tab_and_win_alt_tab_pass() {
        let mut f = filter();
        down(&mut f, vk::LCONTROL);
        down(&mut f, vk::LMENU);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        up(&mut f, vk::LCONTROL);
        up(&mut f, vk::TAB);
        down(&mut f, vk::LWIN);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
    }

    #[test]
    fn modifiers_never_swallowed() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        for k in [vk::LSHIFT, vk::RSHIFT, vk::LCONTROL, vk::RCONTROL, vk::LWIN, vk::RWIN, vk::RMENU] {
            assert!(!down(&mut f, k).swallow);
            assert!(!up(&mut f, k).swallow);
        }
        assert!(!up(&mut f, vk::LMENU).swallow);
    }

    #[test]
    fn session_keys_map_to_commands() {
        let cases = [
            (vk::UP, Command::Prev),
            (vk::LEFT, Command::Prev),
            (vk::DOWN, Command::Next),
            (vk::RIGHT, Command::Next),
            (vk::HOME, Command::First),
            (vk::END, Command::Last),
            (vk::DELETE, Command::CloseSelected),
            (vk::KEY_Q, Command::CloseSelected),
            (vk::OEM_3, Command::SameAppNext),
            (vk::BACK, Command::Backspace),
            (vk::KEY_A + 1, Command::Char('b')),
            (vk::KEY_0 + 7, Command::Char('7')),
            (vk::SPACE, Command::Char(' ')),
        ];
        for (k, want) in cases {
            let mut f = filter();
            down(&mut f, vk::LMENU);
            down(&mut f, vk::TAB);
            assert_eq!(down(&mut f, k), KeyVerdict::swallow(Some(want)), "vk {k:#x}");
            assert_eq!(up(&mut f, k), KeyVerdict::swallow(None));
            assert_eq!(f.state(), FilterState::Session);
        }
    }

    #[test]
    fn enter_commits_and_escape_cancels_while_alt_held() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(down(&mut f, vk::RETURN).command, Some(Command::Commit));
        assert_eq!(f.state(), FilterState::Idle);
        // The up of a key swallowed in the session is still swallowed after it ended.
        assert!(up(&mut f, vk::RETURN).swallow);
        // Alt release after the session ended is a plain pass-through.
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);

        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(down(&mut f, vk::ESCAPE).command, Some(Command::Cancel));
        // Tab again with Alt still held reopens, like Windows.
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
    }

    #[test]
    fn close_key_can_be_freed_for_typing() {
        let mut f = KeyFilter::new(KeyFilterConfig { close_vk: None, ..KeyFilterConfig::default() });
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(down(&mut f, vk::KEY_Q).command, Some(Command::Char('q')));
    }

    #[test]
    fn unrelated_keys_pass_during_session() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        let f4 = 0x73;
        assert_eq!(down(&mut f, f4), KeyVerdict::PASS);
        assert_eq!(up(&mut f, f4), KeyVerdict::PASS);
    }

    #[test]
    fn key_held_before_session_keeps_its_up() {
        let mut f = filter();
        down(&mut f, vk::KEY_A + 22); // 'w' held, e.g. in a game
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(up(&mut f, vk::KEY_A + 22), KeyVerdict::PASS);
    }

    #[test]
    fn own_injection_is_invisible() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        let v = f.on_key(KeyEvent { vk: vk::TAB, direction: KeyDirection::Down, source: KeySource::OwnInjection });
        assert_eq!(v, KeyVerdict::PASS);
        assert_eq!(f.state(), FilterState::Idle);
        let v = f.on_key(KeyEvent { vk: vk::LMENU, direction: KeyDirection::Up, source: KeySource::OwnInjection });
        assert_eq!(v, KeyVerdict::PASS);
        assert!(f.modifiers().alt);
    }

    #[test]
    fn injected_policy() {
        let inj = |vk, direction| KeyEvent { vk, direction, source: KeySource::Injected };
        let mut f = filter();
        f.on_key(inj(vk::LMENU, KeyDirection::Down));
        assert_eq!(f.on_key(inj(vk::TAB, KeyDirection::Down)).command, Some(Command::Open { reverse: false }));

        let mut f = KeyFilter::new(KeyFilterConfig { injected: InjectedPolicy::Ignore, ..KeyFilterConfig::default() });
        f.on_key(inj(vk::LMENU, KeyDirection::Down));
        assert!(f.modifiers().alt);
        assert_eq!(f.on_key(inj(vk::TAB, KeyDirection::Down)), KeyVerdict::PASS);
    }

    #[test]
    fn resync_commits_when_alt_release_was_missed() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(f.resync(Modifiers::default()), Some(Command::Commit));
        assert_eq!(f.state(), FilterState::Idle);
        assert_eq!(f.resync(Modifiers::default()), None);
    }

    #[test]
    fn lost_key_up_never_makes_a_later_key_stick() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB); // swallowed; its up is lost (e.g. Win+L)
        f.resync(Modifiers::default());
        // Later, plain Tab in an editor: the down passes, so its up must pass too.
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::PASS);
    }

    #[test]
    fn reset_cancels_open_session_and_forgets_swallowed_keys() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        down(&mut f, vk::KEY_A);
        assert_eq!(f.reset(Modifiers::default()), Some(Command::Cancel));
        assert_eq!(f.state(), FilterState::Idle);
        assert!(!f.modifiers().alt);
        assert_eq!(up(&mut f, vk::KEY_A), KeyVerdict::PASS);
        assert_eq!(f.reset(Modifiers::default()), None);
    }

    #[test]
    fn set_config_keeps_session() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        f.set_config(KeyFilterConfig { close_vk: None, ..KeyFilterConfig::default() });
        assert_eq!(f.state(), FilterState::Session);
        assert_eq!(down(&mut f, vk::KEY_Q).command, Some(Command::Char('q')));
        assert_eq!(f.config().close_vk, None);
    }

    #[test]
    fn auto_repeat_tab_cycles() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        for _ in 0..5 {
            assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Next));
        }
        assert!(up(&mut f, vk::TAB).swallow);
        assert!(!up(&mut f, vk::TAB).swallow);
    }
}
