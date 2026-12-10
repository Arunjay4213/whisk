//! What the renderer draws. Types FROZEN; produced by [`crate::switcher::Switcher::view`].

use std::ops::Range;

use crate::model::WindowId;

/// One visible list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: WindowId,
    pub title: String,
    pub app_name: String,
    /// Used as the icon cache key.
    pub app_key: String,
    pub minimized: bool,
    /// Byte ranges of `title` matched by the filter query (for highlighting). Sorted, disjoint.
    pub title_matches: Vec<Range<usize>>,
    /// Byte ranges of `app_name` matched by the filter query. Sorted, disjoint.
    pub app_matches: Vec<Range<usize>>,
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
}
