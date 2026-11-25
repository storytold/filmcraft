//! What a drag carries between panels.

use std::path::PathBuf;

use craft_ui::runtime::drag::DragPreview;
use filmcraft_project::{BinId, ItemId};

use crate::FilmcraftApp;
use crate::panels::source_drag::SourceDrag;

/// What a dragged thing carries. A dragged selected item carries the whole selection; `Files` is
/// the Media Browser payload that drop targets import.
#[allow(dead_code)] // P3(shell-w11): sh.A7
#[derive(Clone, Debug)]
pub(crate) enum DragPayload {
    /// Project items.
    Item(Vec<ItemId>),
    /// Bins.
    Bin(Vec<BinId>),
    /// A range dragged out of a Source monitor.
    Source(SourceDrag),
    /// An effect, by id.
    Effect(String),
    /// A graphics template, by id.
    Template(String),
    /// Files of the Media Browser.
    Files(Vec<PathBuf>),
}

#[allow(dead_code)] // P3(shell-w11): sh.A7
impl DragPayload {
    /// The old ghost text as a badge.
    pub(crate) fn preview(&self, app: &FilmcraftApp) -> DragPreview {
        let _ = app;
        todo!("sh.A7")
    }
}
