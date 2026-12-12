//! Shared ordering controls for column choosers.

use std::sync::Arc;

use craft::ui::list::{ListRow, TrailingFace, TrailingPart};

const UP: TrailingPart = TrailingPart::new(0);
const DOWN: TrailingPart = TrailingPart::new(1);

/// Whether the entry at `at` can move up and down.
pub(crate) fn move_allowed(at: usize, len: usize) -> (bool, bool) {
    (at > 1 && at < len, at > 0 && at.saturating_add(1) < len)
}

/// Add the ordering buttons appropriate to the entry's position, keyed `up_key` and `down_key` for automation.
pub(crate) fn order_parts<'a>(row: ListRow<'a>, at: usize, len: usize, up_key: impl Into<Arc<str>>, down_key: impl Into<Arc<str>>) -> ListRow<'a> {
    let (up, down) = move_allowed(at, len);
    // The first trailing part added is the outermost: Down at the end, Up before it, so they read up then down as
    // production's did.
    row.trailing_part(DOWN, TrailingFace::Strong("▼".into()), tl!("Move down"))
        .trailing_key(down_key)
        .part_enabled(DOWN, down)
        .trailing_part(UP, TrailingFace::Strong("▲".into()), tl!("Move up"))
        .trailing_key(up_key)
        .part_enabled(UP, up)
}

/// Apply an enabled ordering action to the chosen columns.
pub(crate) fn apply_move(chosen: &mut [String], at: usize, part: TrailingPart) {
    let (up, down) = move_allowed(at, chosen.len());
    if part == UP && up {
        chosen.swap(at, at - 1);
    } else if part == DOWN && down {
        chosen.swap(at, at + 1);
    }
}
