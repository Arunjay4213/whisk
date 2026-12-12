//! Type-to-filter matching. Signature FROZEN; owner: core.
//!
//! Case-insensitive match of the query against each window's title and app
//! name. Contiguous substring matches rank above scattered (fuzzy) matches,
//! word-start matches above mid-word ones. Ranking is stable: windows with equal
//! scores keep their MRU order.
//!
//! # Rules
//!
//! * The query is split on whitespace into tokens. A window matches when every
//!   token matches its title or its app name (so `"code main"` finds the VS
//!   Code window titled `main.rs`).
//! * Each token is scored against both fields and the better field wins (the
//!   title on a tie). Token scores add up.
//! * Token score tiers, each strictly above the next:
//!   1. prefix of the whole field (`"chr"` in `"Chrome"`): 3000+
//!   2. substring at a word start (`"main"` in `"src/main.rs"`, `"Case"` in `"camelCase"`): 2000+
//!   3. substring in the middle of a word: 1000+
//!   4. fuzzy subsequence (`"vsc"` in `"Visual Studio Code"`): 1..=900, more for
//!      hits on word starts and adjacent hits, less for gaps.
//! * Inside a tier, an exact whole-field match and earlier positions score higher.
//! * Matching folds case per character (`char::to_lowercase` when it yields a
//!   single char), so byte ranges always fall on char boundaries of the
//!   original text, including for non-ASCII titles.
//!
//! [`rank_apps`] (an addition; `rank` is unchanged) applies the same scoring to
//! installed apps by name only, but stricter: every token must be a substring
//! of the name (prefix, word start or mid-word) or a fuzzy match whose every
//! hit is on a word start (`"vsc"` in `"Visual Studio Code"`). Scattered fuzzy
//! matches (`"pai"` in `"Performance Monitor"`) are not offered as launch rows.
//! An empty query lists no apps: launch rows only appear while the user types.

use std::ops::Range;

use crate::apps::AppEntry;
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
    let tokens: Vec<Vec<char>> = query.split_whitespace().map(|t| t.chars().map(fold).collect()).collect();
    let mut out: Vec<Match> = windows
        .iter()
        .enumerate()
        .filter_map(|(index, w)| match_window(&tokens, index, w))
        .collect();
    // Stable sort: equal scores keep MRU order.
    out.sort_by_key(|m| std::cmp::Reverse(m.score));
    out
}

/// Filters and ranks installed apps by `query`, matching the name only.
///
/// An empty (or all-whitespace) query returns nothing. Every token must match
/// the name as a substring or as a word-start-only fuzzy match (see module docs). The result's `app_ranges` are byte ranges in `name`;
/// `title_ranges` is always empty. Stable: equal scores keep input order.
pub fn rank_apps(query: &str, apps: &[AppEntry]) -> Vec<Match> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let tokens: Vec<Vec<char>> = query.split_whitespace().map(|t| t.chars().map(fold).collect()).collect();
    let mut out: Vec<Match> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, a)| {
            let name = Field::new(&a.name);
            let mut score: u32 = 0;
            let mut ranges = Vec::new();
            for t in &tokens {
                let hit = name.strict(t)?;
                score = score.saturating_add(hit.score);
                ranges.extend(hit.ranges);
            }
            Some(Match { index, score, title_ranges: Vec::new(), app_ranges: merge(ranges) })
        })
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.score));
    out
}

fn match_window(tokens: &[Vec<char>], index: usize, w: &WindowInfo) -> Option<Match> {
    let title = Field::new(&w.title);
    let app = Field::new(&w.app_name);
    let mut score: u32 = 0;
    let mut title_ranges = Vec::new();
    let mut app_ranges = Vec::new();
    for t in tokens {
        let in_title = title.best(t);
        let in_app = app.best(t);
        match (in_title, in_app) {
            (None, None) => return None,
            (Some(a), Some(b)) if b.score > a.score => {
                score = score.saturating_add(b.score);
                app_ranges.extend(b.ranges);
            }
            (Some(a), _) => {
                score = score.saturating_add(a.score);
                title_ranges.extend(a.ranges);
            }
            (None, Some(b)) => {
                score = score.saturating_add(b.score);
                app_ranges.extend(b.ranges);
            }
        }
    }
    Some(Match { index, score, title_ranges: merge(title_ranges), app_ranges: merge(app_ranges) })
}

/// Case folding for one char. Multi-char lowercase forms (rare) keep the original.
fn fold(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// Sorts ranges and merges overlapping or touching ones.
fn merge(mut r: Vec<Range<usize>>) -> Vec<Range<usize>> {
    r.sort_by_key(|x| x.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(r.len());
    for x in r {
        match out.last_mut() {
            Some(last) if x.start <= last.end => last.end = last.end.max(x.end),
            _ => out.push(x),
        }
    }
    out
}

struct TokenHit {
    score: u32,
    ranges: Vec<Range<usize>>,
}

/// One searchable string, pre-folded.
struct Field {
    /// Folded char per position.
    chars: Vec<char>,
    /// Byte offset of each char in the original string, plus the total length at the end.
    offsets: Vec<usize>,
    /// Whether each char starts a word.
    word_start: Vec<bool>,
}

impl Field {
    fn new(s: &str) -> Field {
        let mut chars = Vec::with_capacity(s.len());
        let mut offsets = Vec::with_capacity(s.len() + 1);
        let mut word_start = Vec::with_capacity(s.len());
        let mut prev: Option<char> = None;
        for (i, c) in s.char_indices() {
            let ws = match prev {
                None => true,
                Some(p) => {
                    (!p.is_alphanumeric() && c.is_alphanumeric())
                        || (p.is_lowercase() && c.is_uppercase())
                        || (p.is_alphabetic() && c.is_numeric())
                }
            };
            chars.push(fold(c));
            offsets.push(i);
            word_start.push(ws);
            prev = Some(c);
        }
        offsets.push(s.len());
        Field { chars, offsets, word_start }
    }

    fn range(&self, from: usize, to: usize) -> Range<usize> {
        self.offsets[from]..self.offsets[to]
    }

    fn best(&self, q: &[char]) -> Option<TokenHit> {
        if q.is_empty() {
            return Some(TokenHit { score: 0, ranges: Vec::new() });
        }
        self.substring(q).or_else(|| self.fuzzy(q))
    }

    /// Launch-row matching: a substring, or a subsequence that hits word starts only.
    fn strict(&self, q: &[char]) -> Option<TokenHit> {
        if q.is_empty() {
            return Some(TokenHit { score: 0, ranges: Vec::new() });
        }
        self.substring(q).or_else(|| self.word_starts(q))
    }

    /// Every query char on a word start, in order (greedy is exact for this).
    fn word_starts(&self, q: &[char]) -> Option<TokenHit> {
        let mut pos = 0;
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut first = None;
        for &qc in q {
            let at = (pos..self.chars.len()).find(|&i| self.word_start[i] && self.chars[i] == qc)?;
            first.get_or_insert(at);
            ranges.push(self.range(at, at + 1));
            pos = at + 1;
        }
        let score = (300 + 60 * q.len() as i64 - (first.unwrap_or(0) as i64).min(50)).clamp(1, 900) as u32;
        Some(TokenHit { score, ranges: merge(ranges) })
    }

    fn substring(&self, q: &[char]) -> Option<TokenHit> {
        let n = self.chars.len();
        let m = q.len();
        if m > n {
            return None;
        }
        let mut best: Option<(u32, usize)> = None;
        for start in 0..=(n - m) {
            if self.chars[start..start + m] != *q {
                continue;
            }
            let tier = if start == 0 {
                3000
            } else if self.word_start[start] {
                2000
            } else {
                1000
            };
            let exact = if start == 0 && m == n { 500 } else { 0 };
            let early = 100u32.saturating_sub(start as u32);
            let s = tier + exact + early;
            if best.is_none_or(|(b, _)| s > b) {
                best = Some((s, start));
            }
        }
        best.map(|(score, start)| TokenHit { score, ranges: vec![self.range(start, start + m)] })
    }

    /// Greedy subsequence match that prefers word-start hits when the rest of
    /// the query can still match after them.
    fn fuzzy(&self, q: &[char]) -> Option<TokenHit> {
        if !self.matches_from(0, q) {
            return None;
        }
        let mut pos = 0;
        let mut hits = Vec::with_capacity(q.len());
        for (qi, &qc) in q.iter().enumerate() {
            let rest = &q[qi + 1..];
            let earliest = (pos..self.chars.len()).find(|&i| self.chars[i] == qc)?;
            let word = (earliest..self.chars.len())
                .find(|&i| self.chars[i] == qc && self.word_start[i] && self.matches_from(i + 1, rest));
            let at = word.unwrap_or(earliest);
            hits.push(at);
            pos = at + 1;
        }
        let mut score: i64 = 300;
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for (k, &h) in hits.iter().enumerate() {
            if self.word_start[h] {
                score += 60;
            }
            if k > 0 {
                let prev = hits[k - 1];
                if h == prev + 1 {
                    score += 30;
                } else {
                    score -= ((h - prev - 1) as i64).min(20) * 3;
                }
            }
            let r = self.range(h, h + 1);
            match ranges.last_mut() {
                Some(last) if last.end == r.start => last.end = r.end,
                _ => ranges.push(r),
            }
        }
        score -= (hits[0] as i64).min(50);
        Some(TokenHit { score: score.clamp(1, 900) as u32, ranges })
    }

    fn matches_from(&self, mut pos: usize, q: &[char]) -> bool {
        for &qc in q {
            match (pos..self.chars.len()).find(|&i| self.chars[i] == qc) {
                Some(i) => pos = i + 1,
                None => return false,
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WindowId;

    fn w(id: u64, title: &str, app: &str) -> WindowInfo {
        WindowInfo {
            id: WindowId(id),
            title: title.into(),
            app_name: app.into(),
            app_key: app.to_lowercase(),
            pid: id as u32,
            minimized: false,
        }
    }
    fn order(q: &str, ws: &[WindowInfo]) -> Vec<u64> {
        rank(q, ws).iter().map(|m| ws[m.index].id.0).collect()
    }

    #[test]
    fn empty_query_returns_all_in_order() {
        let ws = [w(1, "a", "x"), w(2, "b", "y")];
        let r = rank("  ", &ws);
        assert_eq!(r.iter().map(|m| m.index).collect::<Vec<_>>(), vec![0, 1]);
        assert!(r.iter().all(|m| m.score == 0 && m.title_ranges.is_empty()));
        assert!(rank("x", &[]).is_empty());
    }

    #[test]
    fn case_insensitive_and_non_matches_dropped() {
        let ws = [w(1, "Inbox - Outlook", "Outlook"), w(2, "README.md", "Notepad")];
        assert_eq!(order("OUTL", &ws), vec![1]);
        assert_eq!(order("readme", &ws), vec![2]);
        assert_eq!(order("zzz", &ws), Vec::<u64>::new());
    }

    #[test]
    fn tiers_prefix_wordstart_midword_fuzzy() {
        let ws = [
            w(1, "xx a b c", "Fuzzy"),     // fuzzy only for "abc"
            w(2, "the xabcx", "Mid"),      // mid-word
            w(3, "the abc thing", "Word"), // word start
            w(4, "abc rules", "Prefix"),   // prefix
        ];
        assert_eq!(order("abc", &ws), vec![4, 3, 2, 1]);
    }

    #[test]
    fn stable_on_ties_keeps_mru_order() {
        let ws = [w(5, "notes", "Notepad"), w(6, "notes", "Notepad"), w(7, "notes", "Notepad")];
        assert_eq!(order("not", &ws), vec![5, 6, 7]);
    }

    #[test]
    fn app_name_matches_and_ranges() {
        let ws = [w(1, "Untitled", "Visual Studio Code")];
        let r = rank("code", &ws);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].app_ranges, vec![14..18]);
        assert!(r[0].title_ranges.is_empty());
    }

    #[test]
    fn multi_token_requires_all_and_highlights_both_fields() {
        let ws = [w(1, "main.rs - whisk", "Visual Studio Code"), w(2, "main page", "Edge")];
        assert_eq!(order("code main", &ws), vec![1]);
        let r = rank("code main", &ws);
        assert_eq!(r[0].title_ranges, vec![0..4]);
        assert_eq!(r[0].app_ranges, vec![14..18]);
    }

    #[test]
    fn fuzzy_prefers_word_starts() {
        let ws = [w(1, "Visual Studio Code", "x")];
        let r = rank("vsc", &ws);
        assert_eq!(r[0].title_ranges, vec![0..1, 7..8, 14..15]);
        assert!(r[0].score <= 900);
    }

    #[test]
    fn camel_case_word_start() {
        let ws = [w(1, "myCamelCase", "a"), w(2, "mycamelcase", "a")];
        // "case" starts a word in the camel-case title only.
        assert_eq!(order("case", &ws), vec![1, 2]);
    }

    #[test]
    fn unicode_ranges_on_char_boundaries() {
        let ws = [w(1, "Résumé – Ünïcode", "Wörd")];
        let r = rank("ÜNÏ", &ws);
        assert_eq!(r.len(), 1);
        let title = &ws[0].title;
        for rg in &r[0].title_ranges {
            assert!(title.is_char_boundary(rg.start) && title.is_char_boundary(rg.end));
            assert_eq!(&title[rg.clone()], "Ünï");
        }
        let r = rank("rsm", &ws);
        for rg in &r[0].title_ranges {
            assert!(title.is_char_boundary(rg.start) && title.is_char_boundary(rg.end));
        }
        // Multi-char lowercase (İ) does not panic.
        let ws = [w(2, "İstanbul", "x")];
        let _ = rank("i̇", &ws);
        let _ = rank("stan", &ws);
    }

    #[test]
    fn exact_match_beats_longer_prefix() {
        let ws = [w(1, "Terminal Preview", "a"), w(2, "Terminal", "b")];
        assert_eq!(order("terminal", &ws), vec![2, 1]);
    }

    fn app(name: &str) -> AppEntry {
        AppEntry { name: name.into(), parsing_name: name.to_lowercase(), exe_path: None }
    }

    #[test]
    fn rank_apps_uses_name_tiers_and_empty_query_lists_nothing() {
        let apps = [app("Paint"), app("Character Map"), app("Microsoft Teams"), app("Snipping Tool")];
        assert!(rank_apps("", &apps).is_empty());
        assert!(rank_apps("   ", &apps).is_empty());
        let r = rank_apps("map", &apps);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].index, 1);
        assert_eq!(r[0].app_ranges, vec![10..13]);
        assert!(r[0].title_ranges.is_empty());
        // Prefix above word start above word-start fuzzy.
        let apps = [app("Xx t e a m"), app("Microsoft Teams"), app("Team Viewer")];
        let order: Vec<usize> = rank_apps("team", &apps).iter().map(|m| m.index).collect();
        assert_eq!(order, vec![2, 1, 0]);
        // Every token must match the name.
        assert_eq!(rank_apps("char map", &[app("Character Map")]).len(), 1);
        // Launch rows take no scattered fuzzy matches; word-start fuzzy is fine.
        let apps = [app("Paint"), app("Performance Monitor"), app("oeis_alphabet_transformations"), app("Visual Studio Code")];
        let names = |q: &str| rank_apps(q, &apps).iter().map(|m| apps[m.index].name.clone()).collect::<Vec<_>>();
        assert_eq!(names("pai"), vec!["Paint"]);
        assert_eq!(names("vsc"), vec!["Visual Studio Code"]);
        assert_eq!(rank_apps("vsc", &apps)[0].app_ranges, vec![0..1, 7..8, 14..15]);
        assert!(names("pfm").is_empty());
        // The window search keeps scattered fuzzy matches.
        let ws = [w(1, "Performance Monitor", "mmc")];
        assert_eq!(rank("pai", &ws).len(), 1);
        assert!(rank_apps("char zzz", &[app("Character Map")]).is_empty());
    }

    #[test]
    fn ranges_sorted_disjoint() {
        let ws = [w(1, "aaa aaa", "x")];
        let r = rank("aa aaa a", &ws);
        let tr = &r[0].title_ranges;
        for pair in tr.windows(2) {
            assert!(pair[0].end < pair[1].start);
        }
    }
}
