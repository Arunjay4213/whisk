//! Commands fed into the [`crate::switcher::Switcher`]. FROZEN.
//!
//! Commands come from the keyboard hook (via [`crate::keyfilter::KeyFilter`]),
//! from mouse input on the switcher window, from the control channel, and
//! from the window cache. They cross threads inside a single `PostMessageW`,
//! so [`Command::encode`] packs each one into two machine words without
//! allocating.

/// Everything that can drive the switcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Alt+Tab (or Alt+Shift+Tab when `reverse`) pressed with no session open.
    Open { reverse: bool },
    /// Ctrl+Alt+Tab: open a sticky session that stays open after the keys
    /// are released (Enter switches, Esc or a click outside closes).
    OpenSticky { reverse: bool },
    /// Select the next row (Tab, Down).
    Next,
    /// Select the previous row (Shift+Tab, Up).
    Prev,
    /// Select the first row (Home).
    First,
    /// Select the last row (End).
    Last,
    /// Move the selection one page up (Page Up), stopping at the first row.
    PageUp,
    /// Move the selection one page down (Page Down), stopping at the last row.
    PageDown,
    /// Activate the selected window and end the session (Alt released, Enter).
    Commit,
    /// End the session without switching (Esc).
    Cancel,
    /// Close the selected window (Delete, or the configured close key).
    CloseSelected,
    /// Jump to the next window of the same app as the selection (backtick).
    SameAppNext,
    /// A printable character typed while the session is open: appended to the filter.
    Char(char),
    /// Remove the last filter character.
    Backspace,
    /// Mouse is over visible row `n` (index into the view's rows).
    Hover(usize),
    /// Mouse clicked visible row `n`: select and commit.
    Click(usize),
    /// The window cache changed; the switcher should re-read the list.
    WindowsChanged,
    /// The show-delay timer armed by [`crate::switcher::Effect::StartShowTimer`] fired.
    ShowDelayElapsed,
}

const TAG_OPEN: usize = 1;
const TAG_NEXT: usize = 2;
const TAG_PREV: usize = 3;
const TAG_FIRST: usize = 4;
const TAG_LAST: usize = 5;
const TAG_COMMIT: usize = 6;
const TAG_CANCEL: usize = 7;
const TAG_CLOSE: usize = 8;
const TAG_SAME_APP: usize = 9;
const TAG_CHAR: usize = 10;
const TAG_BACKSPACE: usize = 11;
const TAG_HOVER: usize = 12;
const TAG_CLICK: usize = 13;
const TAG_WINDOWS_CHANGED: usize = 14;
const TAG_SHOW_DELAY: usize = 15;
const TAG_OPEN_STICKY: usize = 16;
const TAG_PAGE_UP: usize = 17;
const TAG_PAGE_DOWN: usize = 18;

impl Command {
    /// Packs the command into (WPARAM, LPARAM)-sized words. Never allocates;
    /// safe to call from the keyboard hook callback.
    pub const fn encode(self) -> (usize, isize) {
        match self {
            Command::Open { reverse } => (TAG_OPEN, reverse as isize),
            Command::OpenSticky { reverse } => (TAG_OPEN_STICKY, reverse as isize),
            Command::PageUp => (TAG_PAGE_UP, 0),
            Command::PageDown => (TAG_PAGE_DOWN, 0),
            Command::Next => (TAG_NEXT, 0),
            Command::Prev => (TAG_PREV, 0),
            Command::First => (TAG_FIRST, 0),
            Command::Last => (TAG_LAST, 0),
            Command::Commit => (TAG_COMMIT, 0),
            Command::Cancel => (TAG_CANCEL, 0),
            Command::CloseSelected => (TAG_CLOSE, 0),
            Command::SameAppNext => (TAG_SAME_APP, 0),
            Command::Char(c) => (TAG_CHAR, c as u32 as isize),
            Command::Backspace => (TAG_BACKSPACE, 0),
            Command::Hover(i) => (TAG_HOVER, i as isize),
            Command::Click(i) => (TAG_CLICK, i as isize),
            Command::WindowsChanged => (TAG_WINDOWS_CHANGED, 0),
            Command::ShowDelayElapsed => (TAG_SHOW_DELAY, 0),
        }
    }

    /// Inverse of [`Command::encode`]. Returns `None` for words that are not a valid command.
    pub fn decode(tag: usize, arg: isize) -> Option<Command> {
        Some(match tag {
            TAG_OPEN => Command::Open { reverse: arg != 0 },
            TAG_OPEN_STICKY => Command::OpenSticky { reverse: arg != 0 },
            TAG_PAGE_UP => Command::PageUp,
            TAG_PAGE_DOWN => Command::PageDown,
            TAG_NEXT => Command::Next,
            TAG_PREV => Command::Prev,
            TAG_FIRST => Command::First,
            TAG_LAST => Command::Last,
            TAG_COMMIT => Command::Commit,
            TAG_CANCEL => Command::Cancel,
            TAG_CLOSE => Command::CloseSelected,
            TAG_SAME_APP => Command::SameAppNext,
            TAG_CHAR => Command::Char(char::from_u32(u32::try_from(arg).ok()?)?),
            TAG_BACKSPACE => Command::Backspace,
            TAG_HOVER => Command::Hover(usize::try_from(arg).ok()?),
            TAG_CLICK => Command::Click(usize::try_from(arg).ok()?),
            TAG_WINDOWS_CHANGED => Command::WindowsChanged,
            TAG_SHOW_DELAY => Command::ShowDelayElapsed,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let all = [
            Command::Open { reverse: false },
            Command::Open { reverse: true },
            Command::OpenSticky { reverse: false },
            Command::OpenSticky { reverse: true },
            Command::PageUp,
            Command::PageDown,
            Command::Next,
            Command::Prev,
            Command::First,
            Command::Last,
            Command::Commit,
            Command::Cancel,
            Command::CloseSelected,
            Command::SameAppNext,
            Command::Char('q'),
            Command::Char('é'),
            Command::Char('😀'),
            Command::Backspace,
            Command::Hover(0),
            Command::Hover(41),
            Command::Click(7),
            Command::WindowsChanged,
            Command::ShowDelayElapsed,
        ];
        for c in all {
            let (w, l) = c.encode();
            assert_eq!(Command::decode(w, l), Some(c), "{c:?}");
        }
    }

    #[test]
    fn decode_rejects_garbage() {
        assert_eq!(Command::decode(0, 0), None);
        assert_eq!(Command::decode(999, 0), None);
        assert_eq!(Command::decode(TAG_CHAR, 0xD800), None); // lone surrogate
        assert_eq!(Command::decode(TAG_HOVER, -1), None);
    }
}
