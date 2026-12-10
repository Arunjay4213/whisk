//! Type-to-filter matching. Signature FROZEN; owner: ui.
//!
//! Case-insensitive match of the query against each window's title and app
//! name. Contiguous substring matches rank above scattered (fuzzy) matches,
//! word-start matches above mid-word ones. Ranking is stable: windows with equal
//! scores keep their MRU order.

use std::ops::Range;

use crate::model::WindowInfo;

/// One window that matched the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Index into the input slice.
    pub index: usize,
    /// Higher is better. Only meaningful relative to other matches of the same query.
    pub score: u32,
    /// Matched byte ranges in `title`, sorted and disjoint.
    pub title_ranges: Vec<Range<usize>>,
    /// Matched byte ranges in `app_name`, sorted and disjoint.
    pub app_ranges: Vec<Range<usize>>,
}

/// Filters and ranks `windows` by `query`.
///
/// An empty (or all-whitespace) query returns every window in input order
/// with score 0 and no ranges. Windows that do not match are omitted.
pub fn rank(query: &str, windows: &[WindowInfo]) -> Vec<Match> {
    if query.trim().is_empty() {
        return (0..windows.len())
            .map(|index| Match { index, score: 0, title_ranges: Vec::new(), app_ranges: Vec::new() })
            .collect();
    }
    unimplemented!("search::rank (owner: ui)")
}
