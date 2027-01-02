//! Keyframe identities, selection and commands for Effect Controls.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Weak};

use craft::behavior::{EditEvent, Selection, SelectionChange};
use craft::timeline::ui::{KeyEvents, KeyframeId, KeyframeInterpolation, KeyframeMark};
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use filmcraft_project::{ClipId, EffectInstance, Interpolation, Param, Project, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::{FilmcraftApp, state::KeyframeRef};

/// Marks and their corresponding project references, in lane order.
#[derive(Clone, Debug, Default)]
pub(crate) struct LaneKeys {
    /// Marks drawn on the lane.
    pub marks: Vec<KeyframeMark>,
    /// Project reference for each mark.
    pub refs: Vec<KeyframeRef>,
}

/// A stable identity derived from the complete project reference.
pub(crate) fn key_id(r: &KeyframeRef) -> KeyframeId {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (r.clip, r.effect, r.mask, &r.param, r.time.0).hash(&mut h);
    KeyframeId::new(h.finish())
}

/// Builds the lane marks and their project references.
pub(crate) fn lane_keys(clip: ClipId, it: &TrackItem, effect: usize, mask: Option<usize>, param: &str, p: &Param) -> LaneKeys {
    let mut lane = LaneKeys::default();
    for key in &p.keyframes {
        let r = KeyframeRef { clip: clip.0, effect, mask, param: param.to_owned(), time: key.time };
        let mark = KeyframeMark::new(key_id(&r), super::timeline_time_of(it, key.time), interpolation(key.interp));
        lane.marks.push(mark.key(key.time.0.to_string()));
        lane.refs.push(r);
    }
    lane
}

/// The framework's interpolation of a project keyframe, for its lane mark and its graph key.
pub(crate) fn interpolation(interp: Interpolation) -> KeyframeInterpolation {
    match interp {
        Interpolation::Linear => KeyframeInterpolation::Linear,
        Interpolation::Hold => KeyframeInterpolation::Hold,
        Interpolation::Bezier => KeyframeInterpolation::Bezier,
        Interpolation::AutoBezier => KeyframeInterpolation::AutoBezier,
        Interpolation::ContinuousBezier => KeyframeInterpolation::ContinuousBezier,
        Interpolation::EaseIn => KeyframeInterpolation::EaseIn,
        Interpolation::EaseOut => KeyframeInterpolation::EaseOut,
    }
}

/// Applies a lane's or the graph's selection change to the selected keyframes; `refs` are the keys it was made over.
pub(crate) fn select(app: &mut FilmcraftApp, change: &SelectionChange<KeyframeId>, refs: &[KeyframeRef]) {
    let find = |id: KeyframeId| refs.iter().find(|r| key_id(r) == id).cloned();
    match change {
        SelectionChange::Set(ids) => app.ui.keyframe_selection = ids.iter().filter_map(|id| find(*id)).collect(),
        SelectionChange::Toggle(id) => {
            if let Some(r) = find(*id) {
                if let Some(i) = app.ui.keyframe_selection.iter().position(|k| *k == r) {
                    app.ui.keyframe_selection.remove(i);
                } else {
                    app.ui.keyframe_selection.push(r);
                }
            }
        }
        SelectionChange::Clear => app.ui.keyframe_selection.clear(),
        _ => {}
    }
}

/// The current project selection expressed as lane identities.
pub(crate) fn selection(app: &FilmcraftApp) -> Selection<KeyframeId> {
    let items: Vec<_> = app.ui.keyframe_selection.iter().map(key_id).collect();
    Selection::new(items.clone(), items.last().copied(), items.first().copied())
}

fn keyframe_exists(it: &TrackItem, k: &KeyframeRef) -> bool {
    let Some(e) = it.effects.get(k.effect) else { return false };
    let param = match k.mask {
        Some(m) => e.masks.get(m).and_then(|m| m.param(&k.param)),
        None => e.params.get(&k.param),
    };
    param.is_some_and(|p| p.keyframes.iter().any(|kf| kf.time == k.time))
}

fn keyframe_disabled(it: &TrackItem, k: &KeyframeRef, ph: Tick, rate: FrameRate) -> bool {
    k.mask.is_none() && it.effects.get(k.effect).is_some_and(|e| param_disabled(it, e, &k.param, super::effect_time_now(it, ph, rate)))
}

// A key's time is part of its identity. Keep both sets of references for each move,
// without keeping the project snapshots alive or writing selection into the project.
#[derive(Default)]
pub(crate) struct KeyMoves {
    current: Weak<Project>,
    steps: Vec<KeyMove>,
}

struct KeyMove {
    before: Weak<Project>,
    after: Weak<Project>,
    original: Vec<KeyframeRef>,
    moved: Vec<KeyframeRef>,
}

impl KeyMoves {
    fn discard_expired(&mut self) {
        self.steps.retain(|m| m.before.strong_count() > 0 && m.after.strong_count() > 0);
    }

    fn restore(&mut self, session: &filmcraft_engine::Session, selected: &mut Vec<KeyframeRef>) {
        let current = Arc::as_ptr(&session.project);
        if self.steps.is_empty() || self.current.as_ptr() == current {
            return;
        }
        self.discard_expired();
        let previous = std::mem::take(&mut self.current);
        if self.steps.is_empty() {
            return;
        }
        self.current = Arc::downgrade(&session.project);

        // A History panel jump can cross several moves between frames. Undo pushes the
        // snapshots it leaves onto redo in traversal order, and redo does the reverse.
        // Start at the actual previous snapshot so an unrelated edit can't replay a move.
        for stack in [&session.history.undo, &session.history.redo] {
            let Some(index) = stack.iter().rposition(|s| Arc::as_ptr(&s.1) == previous.as_ptr()) else { continue };
            let mut from = &stack[index].1;
            for to in stack[index + 1..].iter().map(|s| &s.1).chain([&session.project]) {
                self.remap(from, to, selected);
                from = to;
            }
            break;
        }
    }

    fn remap(&self, from: &Arc<Project>, to: &Arc<Project>, selected: &mut Vec<KeyframeRef>) {
        let (from, to) = (Arc::as_ptr(from), Arc::as_ptr(to));
        for m in self.steps.iter().rev() {
            if from == m.after.as_ptr() && to == m.before.as_ptr() && *selected == m.moved {
                selected.clone_from(&m.original);
                break;
            }
            if from == m.before.as_ptr() && to == m.after.as_ptr() && *selected == m.original {
                selected.clone_from(&m.moved);
                break;
            }
        }
    }
}

/// Removes keys that no longer exist or cannot be selected on the displayed clips.
pub(crate) fn prune(app: &mut FilmcraftApp, clips: &[ClipId]) {
    app.key_moves.restore(&app.session, &mut app.ui.keyframe_selection);
    let ph = app.session.playhead();
    let rate = app.session.sequence_rate();
    let Some(seq) = app.session.active_sequence() else {
        app.ui.keyframe_selection.clear();
        return;
    };
    let retained: Vec<_> = app
        .ui
        .keyframe_selection
        .iter()
        .filter(|k| {
            clips.contains(&ClipId(k.clip))
                && seq.find_item(ClipId(k.clip)).is_some_and(|(_, it)| keyframe_exists(it, k) && !keyframe_disabled(it, k, ph, rate))
        })
        .cloned()
        .collect();
    app.ui.keyframe_selection = retained;
}

/// Delete the same editable keys whether the lane or the panel received the shortcut.
pub(crate) fn delete_selection(app: &mut FilmcraftApp) {
    let clips: Vec<_> = super::selected_clips(app).iter().map(|(clip, _, _)| *clip).collect();
    prune(app, &clips);
    if !app.ui.keyframe_selection.is_empty() {
        match app.session.execute("effects.deleteKeyframes", json!({"keyframes": app.ui.keyframe_selection})) {
            Ok(_) => app.ui.keyframe_selection.clear(),
            Err(error) => app.ui.status = error.to_string(),
        }
    }
}

/// Applies only the key events reported by this pass. When `copy` (Alt held for the
/// drag) a commit duplicates the selected keys instead of moving them, as in Premiere's
/// Effect Controls: originals stay, the drop creates copies, one undo step selects the copies.
pub(crate) fn apply(app: &mut FilmcraftApp, keys: &KeyEvents, refs: &[KeyframeRef], copy: bool) {
    let find = |id: KeyframeId| refs.iter().find(|r| key_id(r) == id).cloned();
    if let Some(change) = &keys.select {
        select(app, change, refs);
    }
    if let Some(r) = keys.clicked.and_then(find)
        && let Some((_, it)) = app.session.active_sequence().and_then(|s| s.find_item(ClipId(r.clip)))
    {
        // the frame the arrows and the keyframe button give this key, not the one its time rounds down to
        let rate = app.session.sequence_rate();
        let time = rate.tick_of(super::key_frame(it, rate, r.time));
        if let Err(e) = app.session.execute("playhead.set", json!({"time": time.0})) {
            app.ui.status = e.to_string();
        }
    }
    if keys.delete {
        delete_selection(app);
        return;
    }
    if let Some(event) = &keys.delta {
        // A row may have become disabled during the gesture.
        let clips: Vec<_> = super::selected_clips(app).iter().map(|(clip, _, _)| *clip).collect();
        prune(app, &clips);
        let (is_commit, after) = match event {
            EditEvent::Commit { after, .. } => (true, *after),
            EditEvent::Set { after, .. } => (false, *after),
            _ => return,
        };
        if after == Tick::ZERO || app.ui.keyframe_selection.is_empty() {
            return;
        }
        let mut params = json!({"keyframes": app.ui.keyframe_selection, "delta": after.0});
        // Keyboard nudges (Set) always move: only a drag commit copies, so Alt held for a
        // nudge does not duplicate keys.
        let duplicate = copy && is_commit;
        if duplicate {
            params["copy"] = json!(true);
        }
        match app.session.execute("effects.moveKeyframes", params) {
            Ok(result) => {
                if let Ok(selection) = serde_json::from_value::<Vec<KeyframeRef>>(result["keyframes"].clone()) {
                    if !duplicate
                        && selection != app.ui.keyframe_selection
                        && let Some(step) = app.session.history.undo.last()
                    {
                        // Consecutive nudges can evict history without ever leaving restore's fast path.
                        app.key_moves.discard_expired();
                        app.key_moves.current = Arc::downgrade(&app.session.project);
                        app.key_moves.steps.push(KeyMove {
                            before: Arc::downgrade(&step.1),
                            after: app.key_moves.current.clone(),
                            original: std::mem::take(&mut app.ui.keyframe_selection),
                            moved: selection.clone(),
                        });
                    }
                    app.ui.keyframe_selection = selection;
                }
            }
            Err(e) => app.ui.status = e.to_string(),
        }
    }
}

/// Opens the interpolation and deletion menu for a lane key.
pub(crate) fn key_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, opener: &egui::Response, target: &KeyframeRef, current: Interpolation) {
    let mut params = json!({"clip": target.clip, "effect": target.effect, "param": target.param, "mediaTime": target.time.0});
    if let Some(mask) = target.mask {
        params["mask"] = json!(mask);
    }
    // A selected keyframe stands for the whole selection, as when dragging it (#1916): Clear acts on this key
    // only, the interpolation rows act on all.
    let selected = if app.ui.keyframe_selection.contains(target) { json!({"keyframes": app.ui.keyframe_selection}) } else { params.clone() };
    Menu::context(tl!("Keyframe"), opener).show(ui, |ui, _| {
        if MenuItem::new(tl!("Clear")).automation_key("effectControls.keyframeMenu.clear").show(ui).ran
            && let Err(e) = app.session.execute("effects.deleteKeyframe", params.clone())
        {
            app.ui.status = e.to_string();
        }
        Divider::horizontal().show(ui);
        for (label, name, interpolation) in [
            (tl!("Linear"), "linear", Interpolation::Linear),
            (tl!("Bezier"), "bezier", Interpolation::Bezier),
            (tl!("Auto Bezier"), "autoBezier", Interpolation::AutoBezier),
            (tl!("Continuous Bezier"), "continuousBezier", Interpolation::ContinuousBezier),
            (tl!("Hold"), "hold", Interpolation::Hold),
            (tl!("Ease In"), "easeIn", Interpolation::EaseIn),
            (tl!("Ease Out"), "easeOut", Interpolation::EaseOut),
        ] {
            if name == "easeIn" {
                Divider::horizontal().show(ui);
            }
            if MenuItem::new(label).automation_key(format!("effectControls.keyframeMenu.{name}")).check(current == interpolation).show(ui).ran {
                let mut p = selected.clone();
                p["interpolation"] = json!(name);
                if let Err(e) = app.session.execute("effects.setInterpolation", p) {
                    app.ui.status = e.to_string();
                }
            }
        }
    });
}

/// Keep value editing, key selection and keyframe gestures in sync for inactive parameters.
pub(crate) fn param_disabled(it: &TrackItem, e: &EffectInstance, param: &str, mt: Tick) -> bool {
    if e.effect == "vr_color_gradients" {
        return filmcraft_project::effect::VR_GRADIENT_POINTS[e.vr_gradient_point_count()..].iter().any(|ids| ids.contains(&param));
    }
    if e.effect == "turbulent_displace" && param == "cycle_revs" {
        return !e.param("cycle").and_then(|p| p.value.as_bool()).unwrap_or(false);
    }
    uniform_scale_ignores(it, e, param, mt)
}

/// Whether Scale Width is ignored, using the same Uniform Scale value as the renderer.
/// Motion reads the stored value and defaults to on; Transform reads the stored value and
/// defaults to off. Graphic layers evaluate keyframes at graphic time and use the definition's
/// default when the parameter is missing.
pub(crate) fn uniform_scale_ignores(it: &TrackItem, e: &EffectInstance, param: &str, mt: Tick) -> bool {
    if param != "scale_width" {
        return false;
    }
    let uniform = e.param("uniform_scale");
    if filmcraft_project::graphic::is_layer(e) {
        let t = filmcraft_render::graphic_clip::graphic_time(it, mt).0;
        let value = match uniform {
            Some(p) => Some(p.value_at(t)),
            None => e.def().and_then(|d| d.param("uniform_scale")).map(|d| d.default.clone()),
        };
        return value.and_then(|v| v.as_bool()).unwrap_or(false);
    }
    uniform.and_then(|p| p.value.as_bool()).unwrap_or(e.effect == "motion")
}

#[test]
fn consecutive_nudges_release_selections_evicted_from_history() {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id;
    session.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let frame = session.sequence_rate().frame_duration();
    let key = session.execute("effects.addKeyframe", json!({"clip": clip.0, "effect": "motion", "param": "scale", "time": frame.0})).unwrap();
    let time = Tick(key["mediaTime"].as_i64().unwrap());
    let it = session.active_sequence().unwrap().find_item(clip).unwrap().1;
    let effect = it.effects.iter().position(|e| e.effect == "motion").unwrap();
    session.history.undo.clear();
    session.history.limit = 2;
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    app.ui.keyframe_selection.push(KeyframeRef { clip: clip.0, effect, param: "scale".into(), mask: None, time });
    let mut events = KeyEvents::default();
    for delta in [frame, -frame, frame, -frame] {
        events.delta = Some(EditEvent::set(craft::behavior::Mixed::Same(Tick::ZERO), delta, "Nudge".into(), None));
        apply(&mut app, &events, &[], false);
    }
    assert_eq!(app.session.history.undo.len(), 2);
    assert_eq!(app.key_moves.steps.len(), app.session.history.undo.len());
    app.session.undo().unwrap();
    prune(&mut app, &[clip]);
    assert_eq!(app.ui.keyframe_selection[0].time, time + frame);
}

#[cfg(test)]
mod click_tests {
    use super::*;

    /// At 23.976 fps a key made on a frame of a slowed clip that starts between frames comes back from its media time a
    /// tick early. A click on it goes to that frame all the same, not to the one before.
    #[test]
    fn a_click_on_a_key_goes_to_the_keys_frame_on_a_slowed_clip() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("sequence.settings", json!({"fps": 23.976})).unwrap();
        let rate = s.sequence_rate();
        let q = s.active_sequence().unwrap();
        let (track, it) = q.audio_tracks.iter().find_map(|t| t.items.iter().find(|i| i.name == "Ambient_Score.wav").map(|i| (t.id, i.clone()))).unwrap();
        let start = rate.snap(it.start).0 + rate.frame_duration().0 * 2 / 5;
        s.execute("timeline.move", json!({"moves": [{"clip": it.id.0, "track": track.0, "time": start}], "insert": false, "linked": false})).unwrap();
        s.execute("clip.speedDuration", json!({"clips": [it.id.0], "speed": 33.3, "ripple": false})).unwrap();
        let first = rate.frame_at(Tick(start)) + 1;
        let made: Vec<Tick> = [10, 20, 30].iter().map(|n| rate.tick_of(first + n)).collect();
        for at in &made {
            s.execute("playhead.set", json!({"time": at.0})).unwrap();
            s.execute("effects.addKeyframe", json!({"clip": it.id.0, "effect": "volume", "param": "level"})).unwrap();
        }
        s.execute("playhead.set", json!({"frame": 0})).unwrap();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        let it = app.session.active_sequence().unwrap().find_item(it.id).unwrap().1.clone();
        let effect = it.effects.iter().position(|e| e.effect == "volume").unwrap();
        let lane = lane_keys(it.id, &it, effect, None, "level", it.effects[effect].param("level").unwrap());
        assert_eq!(lane.refs.len(), 3, "premise: three keys");
        for (key, at) in lane.refs.iter().zip(&made) {
            let mut click = KeyEvents::default();
            click.clicked = Some(key_id(key));
            apply(&mut app, &click, &lane.refs, false);
            assert_eq!(app.session.playhead(), *at);
        }
    }
}
