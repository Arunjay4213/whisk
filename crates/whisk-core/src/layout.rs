//! Pure geometry for the switcher window. Types FROZEN.
//!
//! All rectangles are in physical pixels, in screen coordinates for
//! [`Layout::window`] and in client coordinates (relative to the window's
//! top-left) for everything else. Sizes from config are in DIPs and are
//! multiplied by `scale` (1.25 at 120 DPI). Owner: core.
//!
//! # Geometry (DIPs, before scaling)
//!
//! ```text
//! +-------------------------------------------------------------+
//! | PAD                                                     PAD |
//! |  +-- list (list_width) --+ GAP +--- preview_area ----------+ |
//! |  | search (SEARCH_H)     |     |                           | |
//! |  | SEARCH_GAP            |     |   aspect-fitted preview   | |
//! |  | row 0 (row_height)    |     |                           | |
//! |  | ... up to max_rows    |     |                           | |
//! |  +-----------------------+     +---------------------------+ |
//! +-------------------------------------------------------------+
//! ```
//!
//! * The window size depends only on the monitor and the metrics, never on
//!   the row count, so filtering never resizes or moves the window (no
//!   flicker, and the app can position it once per show).
//! * Height = room for the search field plus `max_rows` rows, capped by the
//!   work area minus [`SCREEN_MARGIN`] on each side.
//! * The preview area is [`PREVIEW_ASPECT`] (16:10) of the inner height,
//!   capped by the remaining width. The list keeps its width first; on a
//!   tiny screen the preview shrinks to nothing before the list does.
//! * The window is centred in the work area.

/// Padding inside the window border, DIPs.
pub const PAD: u32 = 12;
/// Gap between the list column and the preview, DIPs.
pub const GAP: u32 = 12;
/// Height of the type-to-filter field, DIPs.
pub const SEARCH_H: u32 = 40;
/// Gap between the search field and the first row, DIPs.
pub const SEARCH_GAP: u32 = 8;
/// Minimum distance between the window and the work-area edges, DIPs.
pub const SCREEN_MARGIN: u32 = 48;
/// Preview area aspect ratio (width, height).
pub const PREVIEW_ASPECT: (i64, i64) = (16, 10);

use std::ops::Range;

/// Axis-aligned rectangle, physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    pub const fn right(&self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub const fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

/// Size knobs, in DIPs, taken from [`crate::config::Config`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutMetrics {
    pub list_width: u32,
    pub row_height: u32,
    pub max_rows: u32,
}

/// Everything layout depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutInput {
    /// Work area of the target monitor (screen coordinates, physical px).
    pub work_area: Rect,
    /// DPI scale of that monitor (DPI / 96).
    pub scale: f32,
    /// Number of rows after filtering.
    pub row_count: usize,
    /// First visible row (from [`crate::view::ViewModel::scroll`]).
    pub scroll: usize,
    /// Source size of the selected window's DWM thumbnail (`DwmQueryThumbnailSourceSize`), if any.
    pub preview_source: Option<(i32, i32)>,
    pub metrics: LayoutMetrics,
}

/// Result of [`compute`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Layout {
    /// Switcher window rectangle, screen coordinates.
    pub window: Rect,
    /// Left column holding the search field and rows (client coordinates).
    pub list: Rect,
    /// Type-to-filter field at the top of the list column.
    pub search: Rect,
    /// Rectangles of the visible rows, in order; `rows[i]` shows view row `visible.start + i`.
    pub rows: Vec<Rect>,
    /// Which view rows are visible.
    pub visible: Range<usize>,
    /// Right-hand area reserved for the preview.
    pub preview_area: Rect,
    /// Aspect-fitted, centred thumbnail destination inside `preview_area`; `None` without a source.
    pub preview: Option<Rect>,
}

/// Computes the switcher geometry. Never panics, whatever the input (zero rows,
/// tiny work areas, extreme scales).
pub fn compute(input: &LayoutInput) -> Layout {
    let f = Frame::new(input);
    let fit = f.rows_fit;
    let start = if fit == 0 { 0 } else { input.scroll.min(input.row_count.saturating_sub(fit)) };
    let end = if fit == 0 { start } else { start.saturating_add(fit).min(input.row_count) };
    let rows = (start..end)
        .map(|i| {
            let k = (i - start) as i64;
            Rect::new(f.pad_x, clamp_i32(f.rows_top + k * f.row_h), f.list_w, clamp_i32(f.row_h))
        })
        .collect();
    let preview_area = Rect::new(clamp_i32(f.pad_x as i64 + f.list_w as i64 + f.gap), f.pad_y, f.preview_w, f.inner_h);
    let preview = match input.preview_source {
        Some(src) if preview_area.w > 0 && preview_area.h > 0 => Some(aspect_fit(src, preview_area)),
        _ => None,
    };
    Layout {
        window: f.window,
        list: Rect::new(f.pad_x, f.pad_y, f.list_w, f.inner_h),
        search: Rect::new(f.pad_x, f.pad_y, f.list_w, f.search_h.min(f.inner_h as i64) as i32),
        rows,
        visible: start..end,
        preview_area,
        preview,
    }
}

/// How many rows fit in the list (independent of the row count). Feed this to
/// [`crate::switcher::Switcher::set_visible_rows`].
pub fn rows_that_fit(input: &LayoutInput) -> usize {
    Frame::new(input).rows_fit
}

fn clamp_i32(v: i64) -> i32 {
    v.clamp(0, i32::MAX as i64) as i32
}

/// Intermediate geometry shared by [`compute`] and [`rows_that_fit`].
struct Frame {
    window: Rect,
    pad_x: i32,
    pad_y: i32,
    gap: i64,
    search_h: i64,
    list_w: i32,
    inner_h: i32,
    preview_w: i32,
    rows_top: i64,
    row_h: i64,
    rows_fit: usize,
}

impl Frame {
    fn new(input: &LayoutInput) -> Frame {
        let scale = if input.scale.is_finite() && input.scale > 0.0 { input.scale.clamp(0.25, 16.0) } else { 1.0 };
        let px = |dip: u32| -> i64 { (dip as f64 * scale as f64).round() as i64 };
        let wa = input.work_area;
        let (wa_w, wa_h) = (wa.w.max(0) as i64, wa.h.max(0) as i64);
        let m = input.metrics;

        let pad = px(PAD);
        let gap = px(GAP);
        let search_h = px(SEARCH_H);
        let search_gap = px(SEARCH_GAP);
        let margin = px(SCREEN_MARGIN);
        let row_h = px(m.row_height).max(1);
        let max_rows = m.max_rows.max(1) as i64;

        let avail_w = (wa_w - 2 * margin).max(0);
        let avail_h = (wa_h - 2 * margin).max(0);

        let wanted_h = (2 * pad + search_h + search_gap).saturating_add(row_h.saturating_mul(max_rows));
        let win_h = wanted_h.min(avail_h);
        let pad_v = pad.min(win_h / 2);
        let inner_h = (win_h - 2 * pad_v).max(0);

        let pad_h = pad.min(avail_w / 2);
        let list_w = px(m.list_width).min((avail_w - 2 * pad_h).max(0));
        let room_for_preview = (avail_w - 2 * pad_h - list_w - gap).max(0);
        let preview_w = (inner_h.saturating_mul(PREVIEW_ASPECT.0) / PREVIEW_ASPECT.1).min(room_for_preview);
        let gap_used = if preview_w > 0 { gap } else { 0 };
        let win_w = 2 * pad_h + list_w + gap_used + preview_w;

        let rows_top = pad_v + search_h + search_gap;
        let rows_h = (pad_v + inner_h - rows_top).max(0);
        let rows_fit = (rows_h / row_h).min(max_rows) as usize;

        let window = Rect::new(
            clamp_signed(wa.x as i64 + (wa_w - win_w) / 2),
            clamp_signed(wa.y as i64 + (wa_h - win_h) / 2),
            clamp_i32(win_w),
            clamp_i32(win_h),
        );
        Frame {
            window,
            pad_x: clamp_i32(pad_h),
            pad_y: clamp_i32(pad_v),
            gap: gap_used,
            search_h,
            list_w: clamp_i32(list_w),
            inner_h: clamp_i32(inner_h),
            preview_w: clamp_i32(preview_w),
            rows_top,
            row_h,
            rows_fit,
        }
    }
}

fn clamp_signed(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Scroll offset that keeps `selected` visible with minimal movement, given
/// the current offset and how many rows fit.
pub fn scroll_to_show(selected: usize, current: usize, visible_rows: usize, row_count: usize) -> usize {
    if visible_rows == 0 || row_count <= visible_rows {
        return 0;
    }
    let max = row_count - visible_rows;
    let s = if selected < current {
        selected
    } else if selected >= current + visible_rows {
        selected + 1 - visible_rows
    } else {
        current
    };
    s.min(max)
}

/// Largest rectangle with the aspect ratio of `src` that fits centred in `area`.
pub fn aspect_fit(src: (i32, i32), area: Rect) -> Rect {
    let (sw, sh) = src;
    if sw <= 0 || sh <= 0 || area.w <= 0 || area.h <= 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let (sw, sh, aw, ah) = (sw as i64, sh as i64, area.w as i64, area.h as i64);
    let (w, h) = if sw * ah > sh * aw { (aw, (aw * sh / sw).max(1)) } else { ((ah * sw / sh).max(1), ah) };
    Rect::new(area.x + ((aw - w) / 2) as i32, area.y + ((ah - h) / 2) as i32, w as i32, h as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_keeps_selection_visible() {
        assert_eq!(scroll_to_show(0, 0, 5, 3), 0);
        assert_eq!(scroll_to_show(7, 0, 5, 20), 3);
        assert_eq!(scroll_to_show(2, 3, 5, 20), 2);
        assert_eq!(scroll_to_show(19, 0, 5, 20), 15);
        assert_eq!(scroll_to_show(4, 2, 5, 20), 2);
    }

    fn input(work: Rect, scale: f32, rows: usize, scroll: usize) -> LayoutInput {
        LayoutInput {
            work_area: work,
            scale,
            row_count: rows,
            scroll,
            preview_source: Some((1920, 1080)),
            metrics: LayoutMetrics { list_width: 360, row_height: 44, max_rows: 12 },
        }
    }

    fn check_invariants(inp: &LayoutInput, l: &Layout) {
        let client = Rect::new(0, 0, l.window.w, l.window.h);
        let inside = |r: &Rect, outer: &Rect| {
            r.w >= 0 && r.h >= 0 && r.x >= outer.x && r.y >= outer.y && r.right() <= outer.right() && r.bottom() <= outer.bottom()
        };
        assert!(inside(&l.list, &client), "list {:?} in {:?}", l.list, client);
        assert!(inside(&l.search, &l.list));
        assert!(inside(&l.preview_area, &client), "{:?} {:?}", l.preview_area, client);
        if let Some(p) = l.preview {
            assert!(inside(&p, &l.preview_area));
        }
        assert_eq!(l.rows.len(), l.visible.len());
        assert!(l.visible.end <= inp.row_count);
        for r in &l.rows {
            assert!(inside(r, &l.list), "row {r:?} list {:?}", l.list);
        }
        if inp.work_area.w > 0 && inp.work_area.h > 0 {
            assert!(l.window.x >= inp.work_area.x && l.window.right() <= inp.work_area.right());
            assert!(l.window.y >= inp.work_area.y && l.window.bottom() <= inp.work_area.bottom());
        }
    }

    #[test]
    fn user_monitor_at_125_percent() {
        // 2560x1440 at 125% with a 48 px taskbar.
        let inp = input(Rect::new(0, 0, 2560, 1392), 1.25, 30, 0);
        let l = compute(&inp);
        check_invariants(&inp, &l);
        // Height: 2*12 + 40 + 8 + 12*44 = 600 DIP = 750 px.
        assert_eq!(l.window.h, 750);
        assert_eq!(l.list.w, 450);
        assert_eq!(l.rows.len(), 12);
        assert_eq!(l.visible, 0..12);
        assert_eq!(rows_that_fit(&inp), 12);
        // Preview area is 16:10 of the inner height (720 px).
        assert_eq!(l.preview_area.h, 720);
        assert_eq!(l.preview_area.w, 1152);
        assert_eq!(l.window.w, 15 + 450 + 15 + 1152 + 15);
        // Centred.
        assert_eq!(l.window.x, (2560 - l.window.w) / 2);
        assert_eq!(l.window.y, (1392 - 750) / 2);
        // 16:9 source letterboxed inside 16:10.
        let p = l.preview.unwrap();
        assert_eq!(p.w, 1152);
        assert_eq!(p.h, 648);
        // Rows start below the search field and are contiguous.
        assert_eq!(l.rows[0].y, 15 + 50 + 10);
        assert_eq!(l.rows[1].y, l.rows[0].bottom());
    }

    #[test]
    fn window_size_independent_of_row_count() {
        let a = compute(&input(Rect::new(0, 0, 1920, 1040), 1.0, 1, 0));
        let b = compute(&input(Rect::new(0, 0, 1920, 1040), 1.0, 40, 5));
        let c = compute(&input(Rect::new(0, 0, 1920, 1040), 1.0, 0, 0));
        assert_eq!(a.window, b.window);
        assert_eq!(a.window, c.window);
        assert!(c.rows.is_empty());
        assert_eq!(c.visible, 0..0);
        assert_eq!(b.visible, 5..17);
    }

    #[test]
    fn scroll_is_clamped_to_last_page() {
        let l = compute(&input(Rect::new(0, 0, 1920, 1040), 1.0, 20, 100));
        assert_eq!(l.visible, 8..20);
    }

    #[test]
    fn small_screen_shrinks_rows_then_preview() {
        let inp = input(Rect::new(100, 50, 800, 400), 1.0, 30, 0);
        let l = compute(&inp);
        check_invariants(&inp, &l);
        assert!(l.rows.len() < 12);
        assert_eq!(l.rows.len(), rows_that_fit(&inp));
        let inp = input(Rect::new(0, 0, 400, 600), 1.0, 30, 0);
        let l = compute(&inp);
        check_invariants(&inp, &l);
        assert_eq!(l.preview_area.w, 0);
        assert_eq!(l.preview, None);
    }

    #[test]
    fn negative_origin_monitor() {
        let inp = input(Rect::new(-2560, -200, 2560, 1400), 1.5, 3, 0);
        let l = compute(&inp);
        check_invariants(&inp, &l);
        assert!(l.window.x < 0);
    }

    #[test]
    fn never_panics_on_extreme_input() {
        let works = [
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, -5, -5),
            Rect::new(0, 0, 1, 1),
            Rect::new(i32::MAX - 10, i32::MAX - 10, 100, 100),
            Rect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
            Rect::new(0, 0, 100_000, 100_000),
        ];
        let scales = [0.0, -1.0, f32::NAN, f32::INFINITY, 0.001, 1.0, 1.25, 3.5, 1000.0];
        let metrics = [
            LayoutMetrics { list_width: 0, row_height: 0, max_rows: 0 },
            LayoutMetrics { list_width: u32::MAX, row_height: u32::MAX, max_rows: u32::MAX },
            LayoutMetrics { list_width: 360, row_height: 44, max_rows: 12 },
        ];
        for work in works {
            for scale in scales {
                for metrics in metrics {
                    for (rows, scroll) in [(0, 0), (5, 3), (1000, usize::MAX), (usize::MAX, usize::MAX)] {
                        for src in [None, Some((0, 0)), Some((1, 100_000)), Some((-1, 5))] {
                            let inp = LayoutInput { work_area: work, scale, row_count: rows, scroll, preview_source: src, metrics };
                            let l = compute(&inp);
                            assert!(l.window.w >= 0 && l.window.h >= 0);
                            assert_eq!(l.rows.len(), l.visible.len());
                            assert!(l.visible.end <= rows);
                            assert!(l.rows.len() <= 100_000);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn aspect_fit_letterboxes() {
        let a = Rect::new(10, 10, 200, 100);
        assert_eq!(aspect_fit((1920, 1080), a), Rect::new(21, 10, 177, 100));
        assert_eq!(aspect_fit((100, 400), a), Rect::new(97, 10, 25, 100));
        assert_eq!(aspect_fit((0, 0), a).w, 0);
    }
}
