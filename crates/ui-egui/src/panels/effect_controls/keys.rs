//! Keyframe keys of the Effect Controls lanes: ids, lane marks, selection and the key menu.

#![allow(dead_code)] // P3(effects-w9): ef.A2, no reader yet

use craft::timeline::ui::{KeyEvents, KeyframeId, KeyframeMark};
use craft_behavior::Selection;
use filmcraft_project::{ClipId, EffectInstance, Interpolation, Param, TrackItem};
use filmcraft_time::Tick;

use crate::FilmcraftApp;
use crate::state::KeyframeRef;

/// The keys of one parameter's lane: the marks the lane draws and the references they stand for.
#[derive(Clone, Debug, Default)]
pub(crate) struct LaneKeys {
    /// The marks the lane draws, in time order.
    pub marks: Vec<KeyframeMark>,
    /// The keyframe each mark stands for, in the same order.
    pub refs: Vec<KeyframeRef>,
}

/// The stable id of a keyframe: a hash of its reference, so no table lives between passes.
pub(crate) fn key_id(r: &KeyframeRef) -> KeyframeId {
    let _ = r;
    todo!("ef.A2")
}

/// The marks and references of parameter `param` of effect `effect` (or of its mask `mask`) on `clip`.
pub(crate) fn lane_keys(clip: ClipId, it: &TrackItem, effect: usize, mask: Option<usize>, param: &str, p: &Param) -> LaneKeys {
    let _ = (clip, it, effect, mask, param, p);
    todo!("ef.A2")
}

/// The selected keyframes as the framework's selection of ids.
pub(crate) fn selection(app: &FilmcraftApp) -> Selection<KeyframeId> {
    let _ = app;
    todo!("ef.A2")
}

/// Drops the selected references that no longer match a keyframe of `clips`.
pub(crate) fn prune(app: &mut FilmcraftApp, clips: &[ClipId]) {
    let _ = (app, clips);
    todo!("ef.A2")
}

/// Applies the lanes' key events: `clicked` moves the playhead, a committed `delta` runs `effects.moveKeyframes`.
pub(crate) fn apply(app: &mut FilmcraftApp, keys: &KeyEvents, refs: &[KeyframeRef]) {
    let _ = (app, keys, refs);
    todo!("ef.A2")
}

/// The context menu of a keyframe, opened from `opener`, showing `current` as the segment's interpolation.
pub(crate) fn key_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, opener: &egui::Response, target: &KeyframeRef, current: Interpolation) {
    let _ = (app, ui, opener, target, current);
    todo!("ef.A2")
}

/// Whether `param` of `e` is greyed out because Uniform Scale is on (Scale Width does nothing then).
pub(crate) fn uniform_scale_ignores(it: &TrackItem, e: &EffectInstance, param: &str, mt: Tick) -> bool {
    let _ = (it, e, param, mt);
    todo!("ef.A2")
}
