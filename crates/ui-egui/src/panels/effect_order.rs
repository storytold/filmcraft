//! Reordering an effect stack: the drag of an Effect Controls header or a mixer insert slot, and
//! the state keyed by an effect's place (open sections, selected keyframes, open editors), which
//! follows its effect however the order changed (menu, drag, automation or undo).

use std::sync::Arc;

use filmcraft_project::{ClipId, EffectInstance, Project, TrackId, TrackItem};

use super::audio_fx_editor::FxTarget;
use crate::FilmcraftApp;

/// The places a standard effect moves to with Move Up and Move Down; `None` at that end of the stack.
pub(crate) fn neighbours(it: &TrackItem, idx: usize) -> (Option<usize>, Option<usize>) {
    let movable = |i: &usize| !it.effects.get(*i).and_then(|e| e.def()).is_some_and(|d| d.intrinsic);
    ((0..idx).rev().find(movable), (idx + 1..it.effects.len()).find(movable))
}

/// Where the pointer was when a drag of `response` ended, showing the grabbing cursor meanwhile;
/// `None` for a drag cancelled with Escape.
pub(crate) fn dropped_at(ui: &egui::Ui, response: &egui::Response) -> Option<egui::Pos2> {
    let cancelled = response.id.with("cancelled");
    if response.drag_started() {
        ui.data_mut(|d| d.remove::<bool>(cancelled));
    }
    if response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    // the runtime may take an Escape over a press in a dock group, so the raw arrival counts too
    if (crate::framework::escape_pressed(ui.ctx()) || crate::framework::escape_arrived(ui.ctx()))
        && (response.is_pointer_button_down_on() || response.dragged() || response.drag_stopped() || ui.input(|i| i.pointer.primary_down()))
    {
        ui.data_mut(|d| d.insert_temp(cancelled, true));
    }
    let keep = !ui.data(|d| d.get_temp::<bool>(cancelled)).unwrap_or(false);
    if response.drag_stopped() && keep { response.interact_pointer_pos() } else { None }
}

/// The drag handle of a standard effect's header, on a clip that has another to swap with.
pub(crate) fn handle(ui: &mut egui::Ui, it: &TrackItem, idx: usize) -> Option<egui::Pos2> {
    use craft::behavior::IconId;
    use craft::ui::buttons::IconButton;
    use craft::ui::contract::{Props as _, Show as _};

    let effect = it.effects.get(idx)?;
    if effect.def().is_some_and(|d| d.intrinsic) || neighbours(it, idx) == (None, None) {
        return None;
    }
    let shown =
        IconButton::new(IconId::new("list")).label(tl!("Drag to reorder")).automation_key(format!("effectControls.effect.{}.drag", effect.effect)).show(ui);
    let response = ui.interact(shown.response.rect, shown.response.id.with("reorder"), egui::Sense::drag());
    dropped_at(ui, &response)
}

/// The effect of `it` whose section `y` is in, given the headers in view. Above the first of them
/// is the end of the section before it, whose own header is scrolled away.
pub(crate) fn section_at(it: &TrackItem, headers: impl Iterator<Item = (usize, f32)> + Clone, y: f32) -> Option<usize> {
    let first = headers.clone().min_by(|a, b| a.1.total_cmp(&b.1))?;
    if y < first.1 {
        return Some(neighbours(it, first.0).0.unwrap_or(first.0));
    }
    drop_target(headers, y)
}

/// The index, of `(index, top)` entries, whose section `y` is in: the last one starting at or above it.
pub(crate) fn drop_target(entries: impl Iterator<Item = (usize, f32)>, y: f32) -> Option<usize> {
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by(|a, b| a.1.total_cmp(&b.1));
    entries.iter().rev().find(|e| e.1 <= y).or(entries.first()).map(|e| e.0)
}

/// For a reorder of `old` into `new`, the new place of each old index; `None` for any other change.
fn permutation(old: &[EffectInstance], new: &[EffectInstance]) -> Option<Vec<usize>> {
    if old.len() != new.len() {
        return None;
    }
    let map: Vec<usize> = filmcraft_project::effect::places(old, new).into_iter().collect::<Option<_>>()?;
    map.iter().enumerate().any(|(at, &to)| at != to).then_some(map)
}

/// A section key of `collapsed_fx` or `expanded_fx` that names an effect of `clip`, remapped.
fn moved_key(key: &str, clip: ClipId, map: &[usize]) -> Option<String> {
    let mut parts: Vec<String> = key.split(':').map(str::to_owned).collect();
    let at = match parts.first().map(String::as_str) {
        Some("graph" | "group" | "params" | "mask") => 1,
        _ => 0,
    };
    if parts.get(at)?.parse::<u64>().ok()? != clip.0 {
        return None;
    }
    let index: usize = parts.get(at + 1)?.parse().ok()?;
    *parts.get_mut(at + 1)? = map.get(index)?.to_string();
    Some(parts.join(":"))
}

/// The document, revision and project as last seen, to tell a reorder from other edits.
pub(crate) type Seen = (u64, u64, Arc<Project>);

/// Moves the state keyed by effect places after a reorder in the active sequence.
pub(crate) fn follow(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.effect_order.as_ref().is_some_and(|s| s.0 == app.session.document_epoch && s.1 == app.session.revision) {
        return;
    }
    let project = app.session.project.clone();
    let before = app.effect_order.replace((app.session.document_epoch, app.session.revision, project.clone()));
    let Some((_, _, before)) = before.filter(|s| s.0 == app.session.document_epoch) else { return };
    let Some(sequence) = app.session.state.active_sequence else { return };
    let (Some(old), Some(new)) = (before.sequence(sequence), project.sequence(sequence)) else { return };
    let clip_map = |clip: ClipId| permutation(&old.find_item(clip)?.1.effects, &new.find_item(clip)?.1.effects);
    for clip in new.all_tracks().flat_map(|t| t.items.iter()).map(|i| i.id) {
        let Some(map) = clip_map(clip) else { continue };
        for keys in [&mut app.ui.collapsed_fx, &mut app.ui.expanded_fx] {
            for key in keys.iter_mut() {
                if let Some(moved) = moved_key(key, clip, &map) {
                    *key = moved;
                }
            }
        }
        for key in app.ui.keyframe_selection.iter_mut().filter(|k| k.clip == clip.0) {
            key.effect = map.get(key.effect).copied().unwrap_or(key.effect);
        }
        if let Some(eyedropper) = app.ui.eyedropper.as_mut().filter(|e| e.clip == clip.0) {
            eyedropper.effect = map.get(eyedropper.effect).copied().unwrap_or(eyedropper.effect);
        }
    }
    for (track, lane) in &mut app.ui.timeline.track_lanes {
        let Some((slot, param)) = lane.strip_prefix("fx.").and_then(|rest| rest.split_once('.')) else { continue };
        let (Some(was), Some(now)) = (old.strip(TrackId(*track)), new.strip(TrackId(*track))) else { continue };
        let moved = permutation(&was.effects, &now.effects).and_then(|map| map.get(slot.parse::<usize>().ok()?).copied());
        if let Some(slot) = moved {
            *lane = filmcraft_project::mixer::fx_lane(slot, param);
        }
    }
    super::audio_fx_editor::retarget(ctx, |target| match *target {
        FxTarget::Clip { clip, index } => Some(FxTarget::Clip { clip, index: *clip_map(ClipId(clip))?.get(index)? }),
        FxTarget::Insert { strip, slot } => {
            let map = permutation(&old.strip(TrackId(strip))?.effects, &new.strip(TrackId(strip))?.effects)?;
            Some(FxTarget::Insert { strip, slot: *map.get(slot)? })
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_twins_that_traded_places_are_a_reorder() {
        let twin = || filmcraft_project::find_effect("hard_limiter").map(|d| d.instance());
        let a: Vec<EffectInstance> = [twin(), twin()].into_iter().flatten().collect();
        let b: Vec<EffectInstance> = a.iter().rev().cloned().collect();
        assert_eq!(a, b, "equal by their settings");
        assert_eq!(permutation(&a, &b), Some(vec![1, 0]));
        assert_eq!(permutation(&a, &a), None);
    }
}
