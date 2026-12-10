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

/// Computes the switcher geometry. Never panics, whatever the input (zero rows,
/// tiny work areas, extreme scales).
pub fn compute(input: &LayoutInput) -> Layout {
    let _ = input;
    unimplemented!("layout::compute (owner: ui)")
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

    #[test]
    fn aspect_fit_letterboxes() {
        let a = Rect::new(10, 10, 200, 100);
        assert_eq!(aspect_fit((1920, 1080), a), Rect::new(21, 10, 177, 100));
        assert_eq!(aspect_fit((100, 400), a), Rect::new(97, 10, 25, 100));
        assert_eq!(aspect_fit((0, 0), a).w, 0);
    }
}
