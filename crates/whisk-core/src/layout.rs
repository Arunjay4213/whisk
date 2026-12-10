//! Pure geometry for the switcher window. Types FROZEN; owner: ui.
//!
//! All rectangles are in physical pixels, in screen coordinates for
//! [`Layout::window`] and in client coordinates (relative to the window's
//! top-left) for everything else. Sizes from config are in DIPs and are
//! multiplied by `scale` (1.25 at 120 DPI).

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

/// Fixed design metrics, in DIPs. The renderer uses the same values so text and
/// icons line up with the rectangles computed here.
pub mod dip {
    /// Outer padding between the window edge and the content.
    pub const PAD: f32 = 12.0;
    /// Gap between the list column and the preview column.
    pub const GAP: f32 = 12.0;
    /// Height of the search / header line at the top of the list column.
    pub const SEARCH_H: f32 = 40.0;
    /// Space between the search line and the first row.
    pub const SEARCH_GAP: f32 = 4.0;
    /// Caption strip (icon + title of the selected window) above the thumbnail.
    pub const CAPTION_H: f32 = 40.0;
    /// Inset of the thumbnail inside the preview box, leaves room for its frame.
    pub const PREVIEW_INSET: f32 = 4.0;
    /// Preferred preview width and its limits.
    pub const PREVIEW_W_MAX: f32 = 900.0;
    pub const PREVIEW_W_MIN: f32 = 240.0;
    /// Share of the work area the window may use at most.
    pub const MAX_W_FRACTION: f32 = 0.9;
    pub const MAX_H_FRACTION: f32 = 0.85;
}

/// Computes the switcher geometry. Never panics, whatever the input (zero rows,
/// tiny work areas, extreme scales).
///
/// Shape: a list column of `list_width` DIPs on the left (search line on top,
/// then rows), a preview column on the right whose box is 16:10, and the window
/// height is the taller of the two columns. The window is centred in the work area
/// and never larger than [`dip::MAX_W_FRACTION`] x [`dip::MAX_H_FRACTION`] of it.
pub fn compute(input: &LayoutInput) -> Layout {
    let scale = if input.scale.is_finite() { input.scale.clamp(0.5, 8.0) } else { 1.0 };
    let px = |d: f32| -> i32 { (d * scale).round() as i32 };
    let wa = input.work_area;
    let work_w = wa.w.max(0) as f32 / scale;
    let work_h = wa.h.max(0) as f32 / scale;

    let row_h = (input.metrics.row_height.clamp(16, 400)) as f32;
    let max_w = work_w * dip::MAX_W_FRACTION;
    let max_h = work_h * dip::MAX_H_FRACTION;
    let inner_max_h = (max_h - 2.0 * dip::PAD).max(0.0);

    // List column width: as configured, but leave room for a minimal preview.
    let list_w = (input.metrics.list_width.clamp(120, 2000) as f32)
        .min((max_w - 2.0 * dip::PAD - dip::GAP - dip::PREVIEW_W_MIN).max(120.0));

    // Preview box: 16:10 below a caption strip, as wide as fits.
    let mut preview_w = (max_w - 2.0 * dip::PAD - dip::GAP - list_w).clamp(0.0, dip::PREVIEW_W_MAX);
    let mut preview_h = preview_w * 10.0 / 16.0 + dip::CAPTION_H;
    if preview_h > inner_max_h {
        preview_h = inner_max_h;
        preview_w = ((preview_h - dip::CAPTION_H).max(0.0) * 16.0 / 10.0).min(preview_w);
    }

    // Rows that fit: config cap, then height cap (at least one when any exist).
    let rows_top = dip::SEARCH_H + dip::SEARCH_GAP;
    let fit_by_height = (((inner_max_h - rows_top) / row_h).floor().max(1.0)) as usize;
    let cap = (input.metrics.max_rows.max(1) as usize).min(fit_by_height);
    let visible_count = input.row_count.min(cap);
    let list_h = rows_top + visible_count as f32 * row_h;
    // Both columns already respect the height cap (except a degenerate work area
    // where one row is still shown), so the content is simply the taller one.
    let content_h = preview_h.max(list_h);

    let win_w = 2.0 * dip::PAD + list_w + dip::GAP + preview_w;
    let win_h = 2.0 * dip::PAD + content_h;
    let (ww, wh) = (px(win_w), px(win_h));
    let window = Rect::new(wa.x + (wa.w - ww) / 2, wa.y + (wa.h - wh) / 2, ww, wh);

    let pad = px(dip::PAD);
    let list_px_w = px(dip::PAD + list_w) - pad;
    let content_px_h = px(dip::PAD + content_h) - pad;
    let list = Rect::new(pad, pad, list_px_w, content_px_h);
    let search = Rect::new(pad, pad, list_px_w, px(dip::PAD + dip::SEARCH_H) - pad);

    let first = input.scroll.min(input.row_count.saturating_sub(visible_count));
    let visible = first..first + visible_count;
    let rows = (0..visible_count)
        .map(|i| {
            let top = px(dip::PAD + rows_top + i as f32 * row_h);
            let bottom = px(dip::PAD + rows_top + (i + 1) as f32 * row_h);
            Rect::new(pad, top, list_px_w, bottom - top)
        })
        .collect();

    let px_x = px(dip::PAD + list_w + dip::GAP);
    let preview_area = Rect::new(px_x, pad, (ww - pad - px_x).max(0), content_px_h);
    let preview = input.preview_source.map(|src| aspect_fit(src, preview_box(preview_area, scale)));

    Layout { window, list, search, rows, visible, preview_area, preview }
}

/// The part of `preview_area` the thumbnail may use: below the caption strip,
/// inset so the frame drawn around the thumbnail stays inside the area.
pub fn preview_box(preview_area: Rect, scale: f32) -> Rect {
    let scale = if scale.is_finite() { scale.clamp(0.5, 8.0) } else { 1.0 };
    let cap = (dip::CAPTION_H * scale).round() as i32;
    let inset = (dip::PREVIEW_INSET * scale).round() as i32;
    let x = preview_area.x + inset;
    let y = preview_area.y + cap + inset;
    Rect::new(x, y, (preview_area.w - 2 * inset).max(0), (preview_area.h - cap - 2 * inset).max(0))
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

    fn input(rows: usize, scale: f32) -> LayoutInput {
        LayoutInput {
            work_area: Rect::new(0, 0, (2048.0 * scale) as i32, (1104.0 * scale) as i32),
            scale,
            row_count: rows,
            scroll: 0,
            preview_source: Some((1920, 1080)),
            metrics: LayoutMetrics { list_width: 360, row_height: 44, max_rows: 12 },
        }
    }

    fn inside(inner: Rect, outer: Rect) -> bool {
        inner.x >= outer.x && inner.y >= outer.y && inner.right() <= outer.right() && inner.bottom() <= outer.bottom()
    }

    #[test]
    fn compute_is_centred_and_contained_at_all_scales() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            for rows in [0, 1, 5, 12, 30, 500] {
                let i = input(rows, scale);
                let l = compute(&i);
                assert!(inside(l.window, i.work_area), "{scale} {rows} {l:?}");
                let client = Rect::new(0, 0, l.window.w, l.window.h);
                assert!(inside(l.list, client));
                assert!(inside(l.search, l.list));
                assert!(inside(l.preview_area, client));
                assert!(l.list.right() <= l.preview_area.x, "columns overlap");
                assert_eq!(l.rows.len(), l.visible.len());
                assert!(l.rows.len() <= 12);
                for r in &l.rows {
                    assert!(inside(*r, l.list), "row {r:?} outside list {:?}", l.list);
                }
                // Rows tile with no gaps or overlaps.
                for w in l.rows.windows(2) {
                    assert_eq!(w[0].bottom(), w[1].y);
                }
                let p = l.preview.unwrap();
                assert!(inside(p, l.preview_area));
                // Centred (within one pixel of rounding).
                let dx = (i.work_area.w - l.window.w) - 2 * l.window.x;
                assert!(dx.abs() <= 1);
            }
        }
    }

    #[test]
    fn compute_scales_linearly_with_dpi() {
        let a = compute(&input(5, 1.0));
        let b = compute(&input(5, 2.0));
        assert!((b.window.w - 2 * a.window.w).abs() <= 2);
        assert!((b.window.h - 2 * a.window.h).abs() <= 2);
        assert_eq!(a.rows[0].h, 44);
        assert_eq!(b.rows[0].h, 88);
    }

    #[test]
    fn compute_scroll_is_clamped() {
        let mut i = input(30, 1.25);
        i.scroll = 25;
        let l = compute(&i);
        assert_eq!(l.visible, 18..30);
        i.scroll = 3;
        assert_eq!(compute(&i).visible, 3..15);
        i.row_count = 4;
        i.scroll = 9;
        assert_eq!(compute(&i).visible, 0..4);
    }

    #[test]
    fn compute_survives_hostile_input() {
        let metrics = LayoutMetrics { list_width: 0, row_height: 0, max_rows: 0 };
        for wa in [Rect::new(0, 0, 0, 0), Rect::new(-5, -5, -10, 3), Rect::new(100, 100, 50, 40)] {
            for scale in [0.0, f32::NAN, f32::INFINITY, -1.0, 100.0] {
                let l = compute(&LayoutInput {
                    work_area: wa,
                    scale,
                    row_count: usize::MAX,
                    scroll: usize::MAX,
                    preview_source: Some((0, 0)),
                    metrics,
                });
                assert!(l.window.w >= 0 && l.window.h >= 0);
                assert!(l.visible.end >= l.visible.start);
            }
        }
    }

    #[test]
    fn short_screens_cap_rows_by_height() {
        let mut i = input(30, 1.0);
        i.work_area = Rect::new(0, 0, 1280, 600);
        let l = compute(&i);
        assert!(l.window.h <= 600);
        let last = l.rows.last().unwrap();
        assert!(last.bottom() <= l.list.bottom());
        assert!(l.rows.len() < 12 && !l.rows.is_empty());
    }

    #[test]
    fn aspect_fit_letterboxes() {
        let a = Rect::new(10, 10, 200, 100);
        assert_eq!(aspect_fit((1920, 1080), a), Rect::new(21, 10, 177, 100));
        assert_eq!(aspect_fit((100, 400), a), Rect::new(97, 10, 25, 100));
        assert_eq!(aspect_fit((0, 0), a).w, 0);
    }
}
