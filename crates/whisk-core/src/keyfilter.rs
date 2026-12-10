//! Keyboard classification for the low-level hook. Types FROZEN; owner: core.
//!
//! [`KeyFilter`] runs inside the `WH_KEYBOARD_LL` callback, so it must stay
//! allocation-free and O(1): it only touches its own fixed-size fields.
//!
//! Guarantees:
//! * Modifier key events (Alt, Shift, Ctrl, Win) are never swallowed, so the
//!   OS-level modifier state can never get stuck because of Whisk.
//! * A key-up is swallowed exactly when the key-down that started that press
//!   was swallowed, so no application ever sees an orphaned key-up or misses one.
//! * Auto-repeat downs keep the class of the first down of the press: a key
//!   that was already held (and passed) when a session opened keeps passing,
//!   and a key swallowed by the session keeps being swallowed after the
//!   session ends until it is released.
//! * Events Whisk injected itself ([`KeySource::OwnInjection`]) always pass
//!   and never change state.
//!
//! # Per-key state
//!
//! Every virtual key is in one of three named states ([`HeldKey`]):
//! `Released`, `DownPassed` or `DownSwallowed`. A fresh down (from
//! `Released`) is classified by the current [`FilterState`]; a repeat down
//! keeps the state; an up returns the key to `Released` and is swallowed
//! exactly when the key was `DownSwallowed`.
//! Modifier state ([`Modifiers`]) is derived from the per-key state, so left
//! and right Alt held together count as one Alt that is released only when
//! both are up.
//!
//! # Session transitions
//!
//! | From    | Event                                        | To      | Command                 |
//! |---------|----------------------------------------------|---------|-------------------------|
//! | Idle    | Tab down, Alt held, no Ctrl, no Win          | Session | `Open { reverse: shift }` |
//! | Session | last Alt up                                  | Idle    | `Commit`                |
//! | Session | Enter down (fresh)                           | Idle    | `Commit`                |
//! | Session | Esc down (fresh)                             | Idle    | `Cancel`                |
//! | Session | [`KeyFilter::resync`] finds Alt not held     | Idle    | `Commit`                |
//! | Session | [`KeyFilter::end_session`] (UI ended it)     | Idle    | none                    |
//!
//! While in `Session`, a fresh Alt+Tab down after Esc/Enter (Alt still held)
//! opens a new session, as in Windows.
//!
//! # Menu-bar activation (read this, input owner)
//!
//! The app under the switcher sees Alt down, then (because Tab is swallowed)
//! nothing, then Alt up. A lone Alt press-release activates the app's menu bar
//! (Notepad, Explorer, Office...). Windows' own switcher avoids that; so must
//! Whisk. Rule: whenever a verdict has [`KeyVerdict::needs_menu_mask`] (it is
//! the `Open` verdict, once per session), the hook thread injects
//! [`MENU_MASK_VK`] down+up with `SendInput`, tagged [`OWN_INJECTION_TAG`],
//! **after the hook callback has returned** (post a message to the hook
//! thread's own queue and call `SendInput` from its message loop; never from
//! inside the callback). The app then sees Alt + an unassigned key, so the
//! later Alt release (after Commit, after Esc, or after Enter) does not open
//! the menu. The mask key passes through the filter untouched because of the
//! tag. This covers "Esc then Alt-up" too: the mask was sent at Open.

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
    /// Unassigned virtual key (0xE8), used as the menu-bar mask.
    pub const UNASSIGNED_E8: u16 = 0xE8;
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

/// Key Whisk injects (down then up, tagged with [`OWN_INJECTION_TAG`]) after a
/// session opens, so the later Alt release does not activate the menu bar of
/// the application underneath. 0xE8 is unassigned, so no application reacts
/// to it. See the module docs.
pub const MENU_MASK_VK: u16 = vk::UNASSIGNED_E8;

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

    /// `true` when the hook thread must inject [`MENU_MASK_VK`] (down+up,
    /// tagged [`OWN_INJECTION_TAG`]) after the callback returns. This is the
    /// session-opening verdict; see the module docs.
    pub const fn needs_menu_mask(&self) -> bool {
        matches!(self.command, Some(Command::Open { .. }))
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

/// What the filter knows about one virtual key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldKey {
    /// Not held.
    Released,
    /// Held; its first down reached applications, so its repeats and up do too.
    DownPassed,
    /// Held; its first down was swallowed, so its repeats and up are swallowed too.
    DownSwallowed,
}

/// Fixed-size set of virtual-key codes (256 bits, no allocation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct KeySet([u64; 4]);

impl KeySet {
    const EMPTY: KeySet = KeySet([0; 4]);
    const fn slot(vk: u16) -> (usize, u64) {
        let vk = (vk & 0xFF) as usize;
        (vk / 64, 1u64 << (vk % 64))
    }
    fn insert(&mut self, vk: u16) {
        let (i, bit) = Self::slot(vk);
        self.0[i] |= bit;
    }
    fn remove(&mut self, vk: u16) {
        let (i, bit) = Self::slot(vk);
        self.0[i] &= !bit;
    }
    const fn contains(&self, vk: u16) -> bool {
        let (i, bit) = Self::slot(vk);
        self.0[i] & bit != 0
    }
    fn is_empty(&self) -> bool {
        self.0 == [0; 4]
    }
}

/// Modifier groups, each with its generic, left and right virtual key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModifierKey {
    Alt,
    Shift,
    Ctrl,
    Win,
}

impl ModifierKey {
    /// All virtual keys of the group (Win has no generic code; LWIN is repeated).
    const fn vks(self) -> [u16; 3] {
        match self {
            ModifierKey::Alt => [vk::MENU, vk::LMENU, vk::RMENU],
            ModifierKey::Shift => [vk::SHIFT, vk::LSHIFT, vk::RSHIFT],
            ModifierKey::Ctrl => [vk::CONTROL, vk::LCONTROL, vk::RCONTROL],
            ModifierKey::Win => [vk::LWIN, vk::LWIN, vk::RWIN],
        }
    }
    /// The generic code (`VK_MENU`, ...), the one releases of which end the whole group.
    const fn generic(self) -> u16 {
        self.vks()[0]
    }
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

/// How a fresh (non-repeat) key-down is handled inside a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionKey {
    /// Not a switcher key: passes to the application.
    Pass,
    /// Swallowed, and posts this command (or nothing for unmapped text keys).
    Swallow(Option<Command>),
}

/// The keyboard state machine. One instance lives on the hook thread.
#[derive(Clone, Debug)]
pub struct KeyFilter {
    config: KeyFilterConfig,
    state: FilterState,
    /// Keys in state [`HeldKey::DownPassed`] (includes held modifiers).
    passed: KeySet,
    /// Keys in state [`HeldKey::DownSwallowed`]. Disjoint from `passed`.
    swallowed: KeySet,
}

impl KeyFilter {
    pub const fn new(config: KeyFilterConfig) -> Self {
        KeyFilter { config, state: FilterState::Idle, passed: KeySet::EMPTY, swallowed: KeySet::EMPTY }
    }

    pub fn state(&self) -> FilterState {
        self.state
    }

    pub fn config(&self) -> KeyFilterConfig {
        self.config
    }

    /// Applies new bindings. Held keys keep their state.
    pub fn set_config(&mut self, config: KeyFilterConfig) {
        self.config = config;
    }

    /// Modifier state as the filter believes it, derived from held keys.
    pub fn modifiers(&self) -> Modifiers {
        Modifiers {
            alt: self.group_held(ModifierKey::Alt),
            shift: self.group_held(ModifierKey::Shift),
            ctrl: self.group_held(ModifierKey::Ctrl),
            win: self.group_held(ModifierKey::Win),
        }
    }

    /// State of one key.
    pub fn held(&self, vkc: u16) -> HeldKey {
        if self.swallowed.contains(vkc) {
            HeldKey::DownSwallowed
        } else if self.passed.contains(vkc) {
            HeldKey::DownPassed
        } else {
            HeldKey::Released
        }
    }

    /// `true` when the filter believes no key at all is held.
    pub fn all_released(&self) -> bool {
        self.passed.is_empty() && self.swallowed.is_empty()
    }

    fn group_held(&self, m: ModifierKey) -> bool {
        m.vks().iter().any(|&k| self.passed.contains(k))
    }

    fn set_held(&mut self, vkc: u16, h: HeldKey) {
        self.passed.remove(vkc);
        self.swallowed.remove(vkc);
        match h {
            HeldKey::Released => {}
            HeldKey::DownPassed => self.passed.insert(vkc),
            HeldKey::DownSwallowed => self.swallowed.insert(vkc),
        }
    }

    /// Re-synchronise with the real modifier state (for example from
    /// `GetAsyncKeyState` after the OS dropped hook events because of
    /// `LowLevelHooksTimeout`). If Alt is no longer down an open session is
    /// committed, exactly as if the release had been seen.
    pub fn resync(&mut self, mods: Modifiers) -> Option<Command> {
        for (m, real) in [
            (ModifierKey::Alt, mods.alt),
            (ModifierKey::Shift, mods.shift),
            (ModifierKey::Ctrl, mods.ctrl),
            (ModifierKey::Win, mods.win),
        ] {
            if !real {
                for k in m.vks() {
                    self.passed.remove(k);
                }
            } else if !self.group_held(m) {
                self.passed.insert(m.generic());
            }
        }
        self.end_if_alt_released()
    }

    /// Full re-synchronisation: every key the filter believes held is asked
    /// about (`is_down(vk)`, typically `GetAsyncKeyState(vk) < 0`) and dropped
    /// if it is no longer down. Allocation-free; calls `is_down` at most once
    /// per held key. Commits an open session if no Alt remains held.
    pub fn resync_keys(&mut self, mut is_down: impl FnMut(u16) -> bool) -> Option<Command> {
        for vkc in 0u16..256 {
            if (self.passed.contains(vkc) || self.swallowed.contains(vkc)) && !is_down(vkc) {
                self.set_held(vkc, HeldKey::Released);
            }
        }
        self.end_if_alt_released()
    }

    /// The UI ended the session on its own (mouse click, control channel,
    /// focus loss). Returns to `Idle` without a command so the next Tab with
    /// Alt still held opens a new session instead of being eaten.
    /// Returns whether a session was open.
    pub fn end_session(&mut self) -> bool {
        let was = self.state == FilterState::Session;
        self.state = FilterState::Idle;
        was
    }

    /// Forgets everything and starts over from the given real modifier state:
    /// no session, no held or swallowed keys. Used when the OS stops delivering
    /// events for a while (session lock, secure desktop) or when the hook thread
    /// hands Alt+Tab back to Windows. Returns `Command::Cancel` if a session
    /// was open, so the UI closes without switching.
    pub fn reset(&mut self, mods: Modifiers) -> Option<Command> {
        let was = self.state;
        *self = KeyFilter::new(self.config);
        for (m, real) in [
            (ModifierKey::Alt, mods.alt),
            (ModifierKey::Shift, mods.shift),
            (ModifierKey::Ctrl, mods.ctrl),
            (ModifierKey::Win, mods.win),
        ] {
            if real {
                self.passed.insert(m.generic());
            }
        }
        (was == FilterState::Session).then_some(Command::Cancel)
    }

    fn end_if_alt_released(&mut self) -> Option<Command> {
        if self.state == FilterState::Session && !self.group_held(ModifierKey::Alt) {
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
        match ev.direction {
            KeyDirection::Up => self.on_up(ev.vk),
            KeyDirection::Down => self.on_down(ev),
        }
    }

    fn on_up(&mut self, vkc: u16) -> KeyVerdict {
        if let Some(m) = modifier_of(vkc) {
            // Releasing the generic code ends the whole group (it is what an
            // injector that pressed the generic code will send); releasing one
            // side keeps the other side held.
            if vkc == m.generic() {
                for k in m.vks() {
                    self.passed.remove(k);
                }
            } else {
                self.passed.remove(vkc);
            }
            self.swallowed.remove(vkc);
            let command = if m == ModifierKey::Alt { self.end_if_alt_released() } else { None };
            return KeyVerdict { swallow: false, command };
        }
        let was = self.held(vkc);
        self.set_held(vkc, HeldKey::Released);
        match was {
            HeldKey::DownSwallowed => KeyVerdict::swallow(None),
            HeldKey::Released | HeldKey::DownPassed => KeyVerdict::PASS,
        }
    }

    fn on_down(&mut self, ev: KeyEvent) -> KeyVerdict {
        let vkc = ev.vk;
        if modifier_of(vkc).is_some() {
            self.set_held(vkc, HeldKey::DownPassed);
            return KeyVerdict::PASS;
        }
        match self.held(vkc) {
            HeldKey::DownPassed => KeyVerdict::PASS,
            HeldKey::DownSwallowed => self.on_repeat_swallowed(vkc),
            HeldKey::Released => {
                if ev.source == KeySource::Injected && self.config.injected == InjectedPolicy::Ignore {
                    self.set_held(vkc, HeldKey::DownPassed);
                    return KeyVerdict::PASS;
                }
                let verdict = match self.state {
                    FilterState::Idle => self.on_fresh_down_idle(vkc),
                    FilterState::Session => self.on_fresh_down_session(vkc),
                };
                self.set_held(vkc, if verdict.swallow { HeldKey::DownSwallowed } else { HeldKey::DownPassed });
                verdict
            }
        }
    }

    /// Auto-repeat of a swallowed key. Navigation repeats (holding Tab or an
    /// arrow cycles, holding Backspace deletes), but keys that end the session
    /// or close a window never repeat: holding Q must not close a series of
    /// windows, and a held Enter must not commit a later session.
    fn on_repeat_swallowed(&mut self, vkc: u16) -> KeyVerdict {
        if self.state != FilterState::Session {
            return KeyVerdict::swallow(None);
        }
        match self.classify_session(vkc) {
            SessionKey::Swallow(Some(Command::Commit | Command::Cancel | Command::CloseSelected)) => {
                KeyVerdict::swallow(None)
            }
            SessionKey::Swallow(cmd) => KeyVerdict::swallow(cmd),
            SessionKey::Pass => KeyVerdict::swallow(None),
        }
    }

    fn on_fresh_down_idle(&mut self, vkc: u16) -> KeyVerdict {
        let m = self.modifiers();
        if vkc == vk::TAB && m.alt && !m.ctrl && !m.win {
            self.state = FilterState::Session;
            return KeyVerdict::swallow(Some(Command::Open { reverse: m.shift }));
        }
        KeyVerdict::PASS
    }

    fn on_fresh_down_session(&mut self, vkc: u16) -> KeyVerdict {
        match self.classify_session(vkc) {
            SessionKey::Pass => KeyVerdict::PASS,
            SessionKey::Swallow(cmd) => {
                if matches!(cmd, Some(Command::Commit | Command::Cancel)) {
                    self.state = FilterState::Idle;
                }
                KeyVerdict::swallow(cmd)
            }
        }
    }

    /// Pure mapping of a non-modifier key inside a session.
    fn classify_session(&self, vkc: u16) -> SessionKey {
        let shift = self.group_held(ModifierKey::Shift);
        let cmd = match vkc {
            vk::TAB => Some(if shift { Command::Prev } else { Command::Next }),
            vk::UP | vk::LEFT => Some(Command::Prev),
            vk::DOWN | vk::RIGHT => Some(Command::Next),
            vk::HOME => Some(Command::First),
            vk::END => Some(Command::Last),
            vk::RETURN => Some(Command::Commit),
            vk::ESCAPE => Some(Command::Cancel),
            vk::DELETE => Some(Command::CloseSelected),
            vk::BACK => Some(Command::Backspace),
            k if Some(k) == self.config.close_vk => Some(Command::CloseSelected),
            k if k == self.config.same_app_vk => Some(Command::SameAppNext),
            k if is_text_key(k) => printable_char(k, shift).map(Command::Char),
            _ => return SessionKey::Pass,
        };
        SessionKey::Swallow(cmd)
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
    fn open(f: &mut KeyFilter) {
        down(f, vk::LMENU);
        assert_eq!(down(f, vk::TAB).command, Some(Command::Open { reverse: false }));
        up(f, vk::TAB);
    }
    const COMMIT_PASS: KeyVerdict = KeyVerdict { swallow: false, command: Some(Command::Commit) };

    #[test]
    fn reset_cancels_open_session_and_forgets_held_keys() {
        let mut f = KeyFilter::new(KeyFilterConfig::default());
        let ev = |vk, direction| KeyEvent { vk, direction, source: KeySource::Physical };
        f.on_key(ev(vk::LMENU, KeyDirection::Down));
        assert_eq!(f.on_key(ev(vk::TAB, KeyDirection::Down)).command, Some(Command::Open { reverse: false }));
        f.on_key(ev(vk::KEY_A, KeyDirection::Down));
        assert_eq!(f.reset(Modifiers::default()), Some(Command::Cancel));
        assert_eq!(f.state(), FilterState::Idle);
        assert!(!f.modifiers().alt);
        assert!(f.all_released());
        assert_eq!(f.on_key(ev(vk::KEY_A, KeyDirection::Up)), KeyVerdict::PASS);
        assert_eq!(f.reset(Modifiers { alt: true, ..Modifiers::default() }), None);
        assert!(f.modifiers().alt);
    }

    #[test]
    fn alt_tab_opens_and_alt_release_commits() {
        let mut f = filter();
        assert_eq!(down(&mut f, vk::LMENU), KeyVerdict::PASS);
        let v = down(&mut f, vk::TAB);
        assert_eq!(v, KeyVerdict::swallow(Some(Command::Open { reverse: false })));
        assert!(v.needs_menu_mask());
        assert_eq!(f.state(), FilterState::Session);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        let v = down(&mut f, vk::TAB);
        assert_eq!(v, KeyVerdict::swallow(Some(Command::Next)));
        assert!(!v.needs_menu_mask());
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert_eq!(up(&mut f, vk::LMENU), COMMIT_PASS);
        assert_eq!(f.state(), FilterState::Idle);
        assert!(f.all_released());
    }

    #[test]
    fn quick_tap() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(up(&mut f, vk::LMENU), COMMIT_PASS);
        // Tab released after Alt: still swallowed (its down was).
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert!(f.all_released());
    }

    #[test]
    fn shift_reverses() {
        let mut f = filter();
        down(&mut f, vk::RMENU);
        down(&mut f, vk::LSHIFT);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: true }));
        up(&mut f, vk::TAB);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Prev));
        up(&mut f, vk::TAB);
        up(&mut f, vk::LSHIFT);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Next));
        up(&mut f, vk::TAB);
        // Shift pressed again mid-session.
        down(&mut f, vk::RSHIFT);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Prev));
    }

    #[test]
    fn shift_held_before_alt_reverses() {
        let mut f = filter();
        down(&mut f, vk::LSHIFT);
        down(&mut f, vk::LMENU);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: true }));
    }

    #[test]
    fn plain_keys_pass_when_idle() {
        let mut f = filter();
        for k in [vk::TAB, vk::KEY_A, vk::ESCAPE, vk::RETURN, vk::DELETE, vk::OEM_3, vk::KEY_Q, vk::BACK] {
            assert_eq!(down(&mut f, k), KeyVerdict::PASS);
            assert_eq!(up(&mut f, k), KeyVerdict::PASS);
        }
        // Alt + other keys pass too (Alt+F4, Alt+Space, Alt+letter menus).
        down(&mut f, vk::LMENU);
        for k in [0x73, vk::SPACE, vk::KEY_A, vk::ESCAPE, vk::RETURN] {
            assert_eq!(down(&mut f, k), KeyVerdict::PASS);
            assert_eq!(up(&mut f, k), KeyVerdict::PASS);
        }
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);
    }

    #[test]
    fn ctrl_alt_tab_and_win_alt_tab_pass() {
        let mut f = filter();
        down(&mut f, vk::LCONTROL);
        down(&mut f, vk::LMENU);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::PASS);
        up(&mut f, vk::LCONTROL);
        down(&mut f, vk::LWIN);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::PASS);
        assert_eq!(f.state(), FilterState::Idle);
    }

    #[test]
    fn altgr_tab_passes() {
        // AltGr on European layouts arrives as a synthetic LCtrl down followed by RAlt down.
        let mut f = filter();
        down(&mut f, vk::LCONTROL);
        down(&mut f, vk::RMENU);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        up(&mut f, vk::TAB);
        up(&mut f, vk::RMENU);
        up(&mut f, vk::LCONTROL);
        assert!(f.all_released());
        // On US layouts right Alt alone is a plain Alt.
        down(&mut f, vk::RMENU);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
    }

    #[test]
    fn left_and_right_alt_mixed() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        up(&mut f, vk::TAB);
        down(&mut f, vk::RMENU);
        // Releasing one side keeps the session: the other Alt is still held.
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);
        assert_eq!(f.state(), FilterState::Session);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Next));
        up(&mut f, vk::TAB);
        assert_eq!(up(&mut f, vk::RMENU), COMMIT_PASS);
        assert!(f.all_released());
        assert_eq!(f.modifiers(), Modifiers::default());
    }

    #[test]
    fn generic_alt_from_injector() {
        let mut f = filter();
        down(&mut f, vk::MENU);
        assert!(f.modifiers().alt);
        down(&mut f, vk::TAB);
        up(&mut f, vk::TAB);
        down(&mut f, vk::LMENU);
        // Generic up releases the whole group.
        assert_eq!(up(&mut f, vk::MENU), COMMIT_PASS);
        assert!(!f.modifiers().alt);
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
            (vk::NUMPAD0 + 3, Command::Char('3')),
            (vk::SPACE, Command::Char(' ')),
            (vk::OEM_MINUS, Command::Char('-')),
            (vk::OEM_PERIOD, Command::Char('.')),
        ];
        for (k, want) in cases {
            let mut f = filter();
            open(&mut f);
            assert_eq!(down(&mut f, k), KeyVerdict::swallow(Some(want)), "vk {k:#x}");
            assert_eq!(up(&mut f, k), KeyVerdict::swallow(None));
            assert_eq!(f.state(), FilterState::Session);
        }
    }

    #[test]
    fn unmapped_text_keys_are_swallowed_without_command() {
        let mut f = filter();
        open(&mut f);
        for k in [vk::OEM_1, vk::OEM_2, vk::OEM_4, vk::OEM_7, vk::OEM_102, vk::OEM_COMMA] {
            assert_eq!(down(&mut f, k), KeyVerdict::swallow(None), "vk {k:#x}");
            assert_eq!(up(&mut f, k), KeyVerdict::swallow(None));
        }
        down(&mut f, vk::LSHIFT);
        assert_eq!(down(&mut f, vk::KEY_0 + 1), KeyVerdict::swallow(None)); // '!' unmapped
        assert_eq!(down(&mut f, vk::KEY_A), KeyVerdict::swallow(Some(Command::Char('A'))));
    }

    #[test]
    fn enter_commits_and_escape_cancels_while_alt_held() {
        let mut f = filter();
        open(&mut f);
        assert_eq!(down(&mut f, vk::RETURN).command, Some(Command::Commit));
        assert_eq!(f.state(), FilterState::Idle);
        // The up of a key swallowed in the session is still swallowed after it ended.
        assert!(up(&mut f, vk::RETURN).swallow);
        // Alt release after the session ended is a plain pass-through.
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);

        open(&mut f);
        assert_eq!(down(&mut f, vk::ESCAPE).command, Some(Command::Cancel));
        assert!(up(&mut f, vk::ESCAPE).swallow);
        // Tab again with Alt still held reopens, like Windows.
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
        up(&mut f, vk::TAB);
        assert_eq!(down(&mut f, vk::ESCAPE).command, Some(Command::Cancel));
        // Esc then Alt-up: no second command, Alt passes (menu was masked at Open).
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);
        assert_eq!(up(&mut f, vk::ESCAPE), KeyVerdict::swallow(None));
        assert!(f.all_released());
    }

    #[test]
    fn held_enter_does_not_repeat_commit() {
        let mut f = filter();
        open(&mut f);
        assert_eq!(down(&mut f, vk::RETURN).command, Some(Command::Commit));
        // Auto-repeat after the session ended: still swallowed, no command.
        assert_eq!(down(&mut f, vk::RETURN), KeyVerdict::swallow(None));
        // A new session opened while Enter is still held: Enter repeats do not commit it.
        down(&mut f, vk::TAB);
        assert_eq!(f.state(), FilterState::Session);
        assert_eq!(down(&mut f, vk::RETURN), KeyVerdict::swallow(None));
        assert_eq!(f.state(), FilterState::Session);
    }

    #[test]
    fn held_close_key_closes_once() {
        let mut f = filter();
        open(&mut f);
        assert_eq!(down(&mut f, vk::KEY_Q).command, Some(Command::CloseSelected));
        for _ in 0..10 {
            assert_eq!(down(&mut f, vk::KEY_Q), KeyVerdict::swallow(None));
        }
        assert_eq!(up(&mut f, vk::KEY_Q), KeyVerdict::swallow(None));
        assert_eq!(down(&mut f, vk::DELETE).command, Some(Command::CloseSelected));
        assert_eq!(down(&mut f, vk::DELETE), KeyVerdict::swallow(None));
    }

    #[test]
    fn held_backspace_and_arrows_repeat() {
        let mut f = filter();
        open(&mut f);
        for _ in 0..3 {
            assert_eq!(down(&mut f, vk::BACK).command, Some(Command::Backspace));
        }
        for _ in 0..3 {
            assert_eq!(down(&mut f, vk::DOWN).command, Some(Command::Next));
        }
    }

    #[test]
    fn close_key_can_be_freed_for_typing() {
        let mut f = KeyFilter::new(KeyFilterConfig { close_vk: None, ..KeyFilterConfig::default() });
        open(&mut f);
        assert_eq!(down(&mut f, vk::KEY_Q).command, Some(Command::Char('q')));
        assert_eq!(down(&mut f, vk::DELETE).command, Some(Command::CloseSelected));
    }

    #[test]
    fn unrelated_keys_pass_during_session() {
        let mut f = filter();
        open(&mut f);
        let f4 = 0x73;
        assert_eq!(down(&mut f, f4), KeyVerdict::PASS);
        assert_eq!(up(&mut f, f4), KeyVerdict::PASS);
    }

    #[test]
    fn key_held_before_session_keeps_passing() {
        let mut f = filter();
        let w = vk::KEY_A + 22; // 'w' held, e.g. in a game
        down(&mut f, w);
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        // Its auto-repeat keeps reaching the game, and so does its up.
        assert_eq!(down(&mut f, w), KeyVerdict::PASS);
        assert_eq!(up(&mut f, w), KeyVerdict::PASS);
        // Pressed again inside the session it is a filter character.
        assert_eq!(down(&mut f, w).command, Some(Command::Char('w')));
    }

    #[test]
    fn own_injection_is_invisible() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        let own = |vk, direction| KeyEvent { vk, direction, source: KeySource::OwnInjection };
        assert_eq!(f.on_key(own(vk::TAB, KeyDirection::Down)), KeyVerdict::PASS);
        assert_eq!(f.state(), FilterState::Idle);
        assert_eq!(f.on_key(own(vk::LMENU, KeyDirection::Up)), KeyVerdict::PASS);
        assert!(f.modifiers().alt);
        // The menu mask key passes in a session and changes nothing.
        down(&mut f, vk::TAB);
        assert_eq!(f.on_key(own(MENU_MASK_VK, KeyDirection::Down)), KeyVerdict::PASS);
        assert_eq!(f.on_key(own(MENU_MASK_VK, KeyDirection::Up)), KeyVerdict::PASS);
        assert_eq!(f.held(MENU_MASK_VK), HeldKey::Released);
        assert_eq!(f.state(), FilterState::Session);
    }

    #[test]
    fn injected_policy() {
        let inj = |vk, direction| KeyEvent { vk, direction, source: KeySource::Injected };
        let mut f = filter();
        f.on_key(inj(vk::LMENU, KeyDirection::Down));
        assert_eq!(f.on_key(inj(vk::TAB, KeyDirection::Down)).command, Some(Command::Open { reverse: false }));
        assert!(f.on_key(inj(vk::TAB, KeyDirection::Up)).swallow);
        assert_eq!(f.on_key(inj(vk::LMENU, KeyDirection::Up)).command, Some(Command::Commit));

        let mut f = KeyFilter::new(KeyFilterConfig { injected: InjectedPolicy::Ignore, ..KeyFilterConfig::default() });
        f.on_key(inj(vk::LMENU, KeyDirection::Down));
        assert!(f.modifiers().alt);
        assert_eq!(f.on_key(inj(vk::TAB, KeyDirection::Down)), KeyVerdict::PASS);
        assert_eq!(f.on_key(inj(vk::TAB, KeyDirection::Up)), KeyVerdict::PASS);
        // Physical Tab still works with an injected Alt.
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
        // Injected keys pass during the session under Ignore.
        assert_eq!(f.on_key(inj(vk::ESCAPE, KeyDirection::Down)), KeyVerdict::PASS);
        assert_eq!(f.state(), FilterState::Session);
    }

    #[test]
    fn resync_commits_when_alt_release_was_missed() {
        let mut f = filter();
        open(&mut f);
        assert_eq!(f.resync(Modifiers::default()), Some(Command::Commit));
        assert_eq!(f.state(), FilterState::Idle);
        assert_eq!(f.resync(Modifiers::default()), None);
        assert_eq!(f.modifiers(), Modifiers::default());
    }

    #[test]
    fn resync_adds_missed_presses() {
        let mut f = filter();
        f.resync(Modifiers { alt: true, ..Modifiers::default() });
        assert!(f.modifiers().alt);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
        // Resync with Alt still down keeps the session.
        assert_eq!(f.resync(Modifiers { alt: true, ..Modifiers::default() }), None);
        assert_eq!(f.state(), FilterState::Session);
    }

    #[test]
    fn resync_keys_drops_lost_releases() {
        let mut f = filter();
        open(&mut f);
        down(&mut f, vk::KEY_A); // swallowed
        // The OS dropped the ups of A and Alt.
        let mut asked = 0;
        let cmd = f.resync_keys(|_| {
            asked += 1;
            false
        });
        assert_eq!(cmd, Some(Command::Commit));
        assert_eq!(asked, 2);
        assert!(f.all_released());
        // A's next press is fresh again (not treated as a repeat).
        assert_eq!(down(&mut f, vk::KEY_A), KeyVerdict::PASS);
    }

    #[test]
    fn end_session_lets_tab_reopen() {
        let mut f = filter();
        open(&mut f);
        assert!(f.end_session());
        assert!(!f.end_session());
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
        up(&mut f, vk::TAB);
        assert!(f.end_session());
        // Alt-up after the UI ended the session: no command.
        assert_eq!(up(&mut f, vk::LMENU), KeyVerdict::PASS);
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

    #[test]
    fn tab_held_through_commit_stays_swallowed() {
        let mut f = filter();
        down(&mut f, vk::LMENU);
        down(&mut f, vk::TAB);
        assert_eq!(up(&mut f, vk::LMENU), COMMIT_PASS);
        // Tab keeps auto-repeating after Alt was released: no stray Tabs reach the app.
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::swallow(None));
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
    }

    #[test]
    fn passed_tab_held_then_alt_does_not_open() {
        let mut f = filter();
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS);
        down(&mut f, vk::LMENU);
        assert_eq!(down(&mut f, vk::TAB), KeyVerdict::PASS); // repeat of a passed press
        assert_eq!(f.state(), FilterState::Idle);
        assert_eq!(up(&mut f, vk::TAB), KeyVerdict::PASS);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Open { reverse: false }));
    }

    #[test]
    fn alt_with_ctrl_pressed_mid_session_still_navigates() {
        let mut f = filter();
        open(&mut f);
        down(&mut f, vk::LCONTROL);
        assert_eq!(down(&mut f, vk::TAB).command, Some(Command::Next));
    }

    #[test]
    fn needs_menu_mask_only_on_open() {
        let all = [
            Command::Next,
            Command::Commit,
            Command::Cancel,
            Command::CloseSelected,
            Command::Char('a'),
        ];
        for c in all {
            assert!(!KeyVerdict::swallow(Some(c)).needs_menu_mask());
        }
        assert!(!KeyVerdict::PASS.needs_menu_mask());
    }
}
