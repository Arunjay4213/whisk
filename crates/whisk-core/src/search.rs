//! Type-to-filter matching. Signature FROZEN; owner: ui.
//!
//! Case-insensitive match of the query against each window's title and app
//! name. Contiguous substring matches rank above scattered (fuzzy) matches,
//! word-start matches above mid-word ones. Ranking is stable: windows with equal
//! scores keep their MRU order.
//!
//! The query is split on whitespace into terms; every term must match the title
//! or the app name (so "code whisk" finds the VS Code window titled "whisk").
//! A window's score is the sum of its terms' best scores.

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

/// Score bands. Each band is wider than the bonuses inside the band below it,
/// so a substring always beats a fuzzy match and a word start always beats mid-word.
const PREFIX: u32 = 4000;
const WORD_START: u32 = 3000;
const MID_WORD: u32 = 2000;
const FUZZY: u32 = 1000;
/// Small tie-breaker: the title is what users read first.
const TITLE_BONUS: u32 = 10;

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
    let terms: Vec<Vec<char>> = query.split_whitespace().map(|t| t.chars().flat_map(char::to_lowercase).collect()).collect();
    let mut out: Vec<Match> = windows
        .iter()
        .enumerate()
        .filter_map(|(index, w)| {
            let title = Haystack::new(&w.title);
            let app = Haystack::new(&w.app_name);
            let mut m = Match { index, score: 0, title_ranges: Vec::new(), app_ranges: Vec::new() };
            for term in &terms {
                let t = title.best(term).map(|(s, r)| (s + TITLE_BONUS, r));
                let a = app.best(term);
                // The term scores by its better field but is highlighted in both.
                let best = match (&t, &a) {
                    (None, None) => return None,
                    _ => t.as_ref().map_or(0, |x| x.0).max(a.as_ref().map_or(0, |x| x.0)),
                };
                m.score = m.score.saturating_add(best);
                if let Some((_, r)) = t {
                    m.title_ranges.extend(r);
                }
                if let Some((_, r)) = a {
                    m.app_ranges.extend(r);
                }
            }
            normalize(&mut m.title_ranges);
            normalize(&mut m.app_ranges);
            Some(m)
        })
        .collect();
    // `sort_by_key` is stable, so equal scores keep MRU order.
    out.sort_by_key(|m| std::cmp::Reverse(m.score));
    out
}

/// Sorts and merges overlapping or touching ranges.
fn normalize(ranges: &mut Vec<Range<usize>>) {
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges.drain(..) {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    *ranges = merged;
}

/// A string prepared for matching: one lower-cased char per original char,
/// with the original byte range of each.
struct Haystack {
    chars: Vec<char>,
    spans: Vec<Range<usize>>,
    word_start: Vec<bool>,
}

impl Haystack {
    fn new(s: &str) -> Self {
        let mut chars = Vec::with_capacity(s.len());
        let mut spans = Vec::with_capacity(s.len());
        let mut word_start = Vec::with_capacity(s.len());
        let mut prev: Option<char> = None;
        for (i, c) in s.char_indices() {
            // Multi-char lowercase forms (rare) keep only the first char so
            // every haystack position maps to exactly one original char.
            chars.push(c.to_lowercase().next().unwrap_or(c));
            spans.push(i..i + c.len_utf8());
            let start = match prev {
                None => true,
                Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()) || (!p.is_numeric() && c.is_numeric()),
            };
            word_start.push(start && c.is_alphanumeric());
            prev = Some(c);
        }
        Haystack { chars, spans, word_start }
    }

    fn range(&self, from: usize, to: usize) -> Range<usize> {
        self.spans[from].start..self.spans[to - 1].end
    }

    /// Best score of `term` in this haystack and its byte ranges.
    fn best(&self, term: &[char]) -> Option<(u32, Vec<Range<usize>>)> {
        let n = term.len();
        if n == 0 || n > self.chars.len() {
            return None;
        }
        // Contiguous: the best occurrence is the earliest word-start one, else the earliest.
        let mut first_mid: Option<usize> = None;
        for i in 0..=self.chars.len() - n {
            if self.chars[i..i + n] == *term {
                if self.word_start[i] {
                    let score = if i == 0 { PREFIX } else { WORD_START } + position_bonus(i);
                    return Some((score, vec![self.range(i, i + n)]));
                }
                first_mid.get_or_insert(i);
            }
        }
        if let Some(i) = first_mid {
            return Some((MID_WORD + position_bonus(i), vec![self.range(i, i + n)]));
        }
        self.fuzzy(term)
    }

    /// Scattered match: each term char in order, where every matched char either
    /// follows the previous one directly or starts a word (so "vsc" hits Visual
    /// Studio Code's initials and "vscod" its prefix, but random letters spread
    /// over a long title do not match).
    fn fuzzy(&self, term: &[char]) -> Option<(u32, Vec<Range<usize>>)> {
        if term.len() < 2 {
            return None;
        }
        let mut pos = Vec::with_capacity(term.len());
        let mut at = 0usize;
        for (k, &c) in term.iter().enumerate() {
            let remaining = term.len() - k - 1;
            // Search limit keeps room for the remaining chars.
            let limit = self.chars.len().checked_sub(remaining)?;
            let candidates = at..limit;
            let word_hit = candidates.clone().find(|&i| self.chars[i] == c && self.word_start[i]);
            let any_hit = candidates.clone().find(|&i| self.chars[i] == c)?;
            // Take the word start only if the plain next hit is not adjacent to the previous char.
            let adjacent = k > 0 && any_hit == at;
            let i = match word_hit {
                Some(w) if !adjacent => w,
                _ => any_hit,
            };
            if !(self.word_start[i] || adjacent && i == at) {
                return None;
            }
            pos.push(i);
            at = i + 1;
        }
        let span = (pos[pos.len() - 1] - pos[0] + 1) as u32;
        let starts = pos.iter().filter(|&&i| self.word_start[i]).count() as u32;
        let compactness = (100u32).saturating_sub(span.saturating_sub(term.len() as u32).min(100));
        let score = FUZZY + starts * 100 + compactness * 2 + position_bonus(pos[0]);
        let ranges = pos.iter().map(|&i| self.range(i, i + 1)).collect();
        Some((score.min(MID_WORD - 1), ranges))
    }
}

/// Earlier matches score slightly higher (at most 99).
fn position_bonus(i: usize) -> u32 {
    99u32.saturating_sub(i as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WindowId;

    fn win(title: &str, app: &str) -> WindowInfo {
        WindowInfo {
            id: WindowId(0),
            title: title.into(),
            app_name: app.into(),
            app_key: app.to_lowercase(),
            pid: 1,
            minimized: false,
        }
    }

    fn order(q: &str, ws: &[WindowInfo]) -> Vec<usize> {
        rank(q, ws).iter().map(|m| m.index).collect()
    }

    #[test]
    fn empty_query_keeps_everything_in_order() {
        let ws = [win("a", "x"), win("b", "y")];
        assert_eq!(order("", &ws), vec![0, 1]);
        assert_eq!(order("   ", &ws), vec![0, 1]);
        assert!(rank("", &ws)[0].title_ranges.is_empty());
    }

    #[test]
    fn case_insensitive_substring_with_ranges() {
        let ws = [win("Inbox - Outlook", "Outlook"), win("README.md - Notepad", "Notepad")];
        let r = rank("NOTE", &ws);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].index, 1);
        assert_eq!(r[0].title_ranges, vec![12..16]);
        assert_eq!(r[0].app_ranges, vec![0..4]);
    }

    #[test]
    fn substring_beats_fuzzy_and_word_start_beats_mid_word() {
        let ws = [
            win("a terminal session", "x"), // fuzzy "term"? no: substring mid? "terminal" word start
            win("determined", "x"),         // mid-word substring
            win("the error mail", "x"),     // fuzzy t-e-r-m
        ];
        assert_eq!(order("term", &ws), vec![0, 1, 2]);
    }

    #[test]
    fn prefix_beats_other_word_starts() {
        let ws = [win("My Code", "x"), win("Code - main.rs", "x")];
        assert_eq!(order("code", &ws), vec![1, 0]);
    }

    #[test]
    fn ties_keep_mru_order() {
        let ws = [win("alpha one", "x"), win("alpha two", "x"), win("alpha three", "x")];
        assert_eq!(order("alpha", &ws), vec![0, 1, 2]);
    }

    #[test]
    fn app_name_matches_and_multi_term() {
        let ws = [
            win("whisk - main.rs", "Visual Studio Code"),
            win("Whisk docs", "Microsoft Edge"),
            win("Untitled", "Visual Studio Code"),
        ];
        assert_eq!(order("code whisk", &ws), vec![0]);
        let r = rank("edge", &ws);
        assert_eq!(r[0].index, 1);
        assert_eq!(r[0].app_ranges, vec![10..14]);
        assert!(r[0].title_ranges.is_empty());
    }

    #[test]
    fn fuzzy_initials_and_ranges_are_char_aligned() {
        let ws = [win("Visual Studio Code", "Code"), win("Övriga Fönster", "Explorer")];
        let r = rank("vsc", &ws);
        assert_eq!(r[0].index, 0);
        assert_eq!(r[0].title_ranges, vec![0..1, 7..8, 14..15]);
        let r = rank("öf", &ws);
        assert_eq!(r.len(), 1);
        for rg in &r[0].title_ranges {
            assert!(ws[1].title.is_char_boundary(rg.start) && ws[1].title.is_char_boundary(rg.end));
        }
        assert_eq!(rank("FÖN", &ws)[0].title_ranges, vec![8..12]);
        // Letters spread over the middle of words do not match.
        assert!(rank("code", &[win("Whisk docs", "Microsoft Edge")]).is_empty());
    }

    #[test]
    fn non_matches_are_omitted() {
        let ws = [win("abc", "def")];
        assert!(rank("zzz", &ws).is_empty());
        assert!(rank("abcd", &ws).is_empty());
        assert!(rank("cb", &ws).is_empty());
    }

    #[test]
    fn ranges_are_sorted_and_merged() {
        let ws = [win("foo bar foo", "x")];
        let r = rank("foo bar", &ws);
        assert_eq!(r[0].title_ranges, vec![0..3, 4..7]);
        let r = rank("fo oo", &ws);
        assert_eq!(r[0].title_ranges, vec![0..3]);
    }
}
