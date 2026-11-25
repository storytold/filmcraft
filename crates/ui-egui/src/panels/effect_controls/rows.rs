//! The `PropertyRows` rows of the Effect Controls panel.

#![allow(dead_code)] // P3(effects-w10): ef.A4, no reader yet

use craft::timeline::ui::{PropertyRowInfo, PropertyRowsOutput};
use filmcraft_project::{ClipId, EffectInstance, ParamDef, TrackItem, TrackKind};
use filmcraft_time::Tick;

use super::keys::LaneKeys;
use crate::FilmcraftApp;

/// What a row's cells show.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowContent {
    /// An effect's group row.
    Group,
    /// A parameter's value row.
    Param,
    /// A parameter's detail row with its list and lane.
    Detail,
}

/// The rows of one pass: the row infos, what each row shows, and each row's lane keys, in row order.
#[derive(Default)]
pub(crate) struct RowsBuild {
    /// The rows, without keys: the keys live in `lanes` and are attached when the rows are shown.
    pub infos: Vec<PropertyRowInfo<'static>>,
    /// What each row shows.
    pub content: Vec<RowContent>,
    /// The keys of each row's lane.
    pub lanes: Vec<LaneKeys>,
}

/// Adds the group row of every effect of `it` and the rows of its parameters to `b`.
pub(crate) fn effect_rows(app: &mut FilmcraftApp, b: &mut RowsBuild, clip: ClipId, it: &TrackItem, kind: TrackKind, mt: Tick) {
    let _ = (app, b, clip, it, kind, mt);
    todo!("ef.A4")
}

/// Adds the row of parameter `pd` of effect `idx` (`e`, or its mask `mask`) to `b`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn param_row(
    app: &mut FilmcraftApp,
    b: &mut RowsBuild,
    clip: ClipId,
    it: &TrackItem,
    idx: usize,
    e: &EffectInstance,
    mask: Option<usize>,
    pd: &ParamDef,
    mt: Tick,
) {
    let _ = (app, b, clip, it, idx, e, mask, pd, mt);
    todo!("ef.A4")
}

/// Runs the row events of `out` (twirl, gate, stopwatch, navigator, reset) on `clip`.
pub(crate) fn handle_events(app: &mut FilmcraftApp, clip: ClipId, it: &TrackItem, out: &PropertyRowsOutput, build: &RowsBuild) {
    let _ = (app, clip, it, out, build);
    todo!("ef.A4")
}
