//! What the renderer draws. Types FROZEN; produced by [`crate::switcher::Switcher::view`].

use std::ops::Range;

use crate::model::WindowId;

/// What a row stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// An open window: Enter switches to it.
    Window { id: WindowId, minimized: bool },
    /// An installed app with no open window (listed only while typing): Enter
    /// starts it. `parsing_name` is its Apps folder parsing name.
    App { parsing_name: String },
}

/// One visible list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// Window title; empty for an app row (it shows the app name on one line).
    pub title: String,
    pub app_name: String,
    /// Used as the icon cache key (for an app row: `shell:AppsFolder\<parsing name>`).
    pub app_key: String,
    /// Byte ranges of `title` matched by the filter query (for highlighting). Sorted, disjoint.
    pub title_matches: Vec<Range<usize>>,
    /// Byte ranges of `app_name` matched by the filter query. Sorted, disjoint.
    pub app_matches: Vec<Range<usize>>,
}

impl Row {
    /// The window this row stands for, if it is a window row.
    pub fn window_id(&self) -> Option<WindowId> {
        match self.kind {
            RowKind::Window { id, .. } => Some(id),
            RowKind::App { .. } => None,
        }
    }

    /// True for a launch row (an app with no open window).
    pub fn is_app(&self) -> bool {
        matches!(self.kind, RowKind::App { .. })
    }
}

/// Snapshot of everything the switcher window shows.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ViewModel {
    /// All rows that pass the filter, in display order. The renderer draws
    /// `rows[scroll .. scroll + visible]` where `visible` comes from layout.
    pub rows: Vec<Row>,
    /// Index into `rows` of the selected row; `None` when `rows` is empty.
    pub selected: Option<usize>,
    /// Current type-to-filter text (empty when not filtering).
    pub query: String,
    /// Index of the first row shown (scroll offset in rows).
    pub scroll: usize,
    /// Number of windows before filtering (for a "3 of 17" hint).
    pub total: usize,
    /// How many of `rows` are windows; the rest (after them) are app rows.
    pub window_rows: usize,
}

/// How a row's two text lines read, decided from its title and app name.
#[derive(Debug, PartialEq, Eq)]
pub enum RowText<'a> {
    /// Title on top, app name below.
    TwoLines { title: &'a str },
    /// The title says nothing beyond the app name ("WhatsApp" / "WhatsApp"):
    /// one line, vertically centred.
    AppOnly,
}

/// The title as displayed: a trailing " - <app name>" (or " - <first word of
/// the app name>", as in "Notes - Brave" for "Brave Browser") is dropped,
/// because the app line already says it. Search still sees the full title.
pub fn row_text<'a>(title: &'a str, app: &str) -> RowText<'a> {
    let t = title.trim();
    if t.is_empty() || t.eq_ignore_ascii_case(app.trim()) {
        return RowText::AppOnly;
    }
    let first_word = app.split_whitespace().next().unwrap_or("");
    for sep in [" - ", " \u{2013} ", " \u{2014} ", " | "] {
        if let Some(i) = title.rfind(sep) {
            let tail = title[i + sep.len()..].trim();
            let matches = |name: &str| !name.is_empty() && tail.eq_ignore_ascii_case(name);
            if (matches(app.trim()) || matches(first_word)) && !title[..i].trim().is_empty() {
                return RowText::TwoLines { title: &title[..i] };
            }
        }
    }
    RowText::TwoLines { title }
}


#[cfg(test)]
mod tests {
    use super::{RowText, row_text};

    #[test]
    fn row_text_drops_repeated_app_names() {
        assert_eq!(row_text("Claude", "Claude"), RowText::AppOnly);
        assert_eq!(row_text("", "Spotify"), RowText::AppOnly);
        assert_eq!(row_text("Quarterly report - Brave", "Brave Browser"), RowText::TwoLines { title: "Quarterly report" });
        assert_eq!(row_text("notes.txt - Notepad", "Notepad"), RowText::TwoLines { title: "notes.txt" });
        assert_eq!(row_text("Inbox - Outlook - Work", "Outlook"), RowText::TwoLines { title: "Inbox - Outlook - Work" });
        assert_eq!(row_text(" - Brave", "Brave"), RowText::TwoLines { title: " - Brave" });
    }
}
