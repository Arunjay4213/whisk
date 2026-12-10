//! Maps client-area mouse positions to rows (pure over whisk_core::layout::Layout)
//! and to Hover/Click commands. Owner: ui.

use whisk_core::Command;
use whisk_core::layout::Layout;

/// View row index (into `ViewModel::rows`) under a client-area point.
pub fn row_at(layout: &Layout, x: i32, y: i32) -> Option<usize> {
    layout.rows.iter().position(|r| r.contains(x, y)).map(|i| layout.visible.start + i)
}

/// One notch of the wheel (`WHEEL_DELTA`).
const NOTCH: i32 = 120;

/// Turns wheel deltas (possibly fractional notches from precision touchpads)
/// into whole selection steps. Positive deltas (away from the user) move up.
pub fn wheel_steps(carry: i32, delta: i32) -> (i32, Vec<Command>) {
    let total = carry.saturating_add(delta);
    let steps = total / NOTCH;
    let rest = total - steps * NOTCH;
    let cmd = if steps > 0 { Command::Prev } else { Command::Next };
    (rest, (0..steps.unsigned_abs().min(32)).map(|_| cmd).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use whisk_core::layout::Rect;

    #[test]
    fn hit_maps_to_view_index() {
        let l = Layout { rows: vec![Rect::new(0, 50, 100, 40), Rect::new(0, 90, 100, 40)], visible: 7..9, ..Default::default() };
        assert_eq!(row_at(&l, 10, 60), Some(7));
        assert_eq!(row_at(&l, 10, 90), Some(8));
        assert_eq!(row_at(&l, 10, 130), None);
        assert_eq!(row_at(&l, 100, 60), None);
    }

    #[test]
    fn wheel_accumulates() {
        assert_eq!(wheel_steps(0, 60), (60, vec![]));
        assert_eq!(wheel_steps(60, 60), (0, vec![Command::Prev]));
        assert_eq!(wheel_steps(0, -240), (0, vec![Command::Next, Command::Next]));
    }
}
