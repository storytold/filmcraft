//! The reorderable list a chooser dialog shows (Project panel arrangements and column lists).

#![allow(dead_code)] // P3(project-w6): pj.A4, no reader yet

use craft_ui::list::{ListRow, TrailingPart};

/// Whether the entry at `at` of `len` can move up and can move down.
pub(crate) fn move_allowed(at: usize, len: usize) -> (bool, bool) {
    let _ = (at, len);
    todo!("pj.A4")
}

/// `row` with the move parts its place in the list allows.
pub(crate) fn order_parts<'a>(row: ListRow<'a>, at: usize, len: usize) -> ListRow<'a> {
    let _ = (at, len);
    let _ = &row;
    todo!("pj.A4")
}

/// Move the entry at `at` of `chosen` by the clicked `part`.
pub(crate) fn apply_move(chosen: &mut Vec<String>, at: usize, part: TrailingPart) {
    let _ = (chosen, at, part);
    todo!("pj.A4")
}
