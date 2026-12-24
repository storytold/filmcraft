//! Copy / Cut / Paste of effects (Effect Controls): an effect cut from a clip
//! and pasted on an adjustment layer moves the effect only, never clips.

use filmcraft_project::{ClipId, ParamValue, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn clip(s: &Session, id: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(id).unwrap().1.clone()
}

fn v1(s: &Session) -> Vec<TrackItem> {
    s.active_sequence().unwrap().video_tracks[0].items.clone()
}

/// Every clip in the sequence, by id: pasting effects must leave this set alone.
fn all_clips(s: &Session) -> Vec<ClipId> {
    let mut ids: Vec<ClipId> = s.active_sequence().unwrap().all_tracks().flat_map(|t| t.items.iter().map(|i| i.id)).collect();
    ids.sort();
    ids
}

fn has(it: &TrackItem, effect: &str) -> bool {
    it.effects.iter().any(|e| e.effect == effect)
}

fn float(it: &TrackItem, effect: &str, param: &str) -> f64 {
    match it.effect(effect).and_then(|e| e.param(param)).map(|p| &p.value) {
        Some(ParamValue::Float(v)) => *v,
        other => panic!("{effect}.{param}: {other:?}"),
    }
}

/// An adjustment layer placed on V3 over the start of the sequence.
fn adjustment_layer(s: &mut Session) -> ClipId {
    let item = s.execute("file.newAdjustmentLayer", json!({"seconds": 5})).unwrap()["item"].as_u64().unwrap();
    let r = s.execute("timeline.place", json!({"item": item, "track": "V3", "seconds": 0.0})).unwrap();
    ClipId(r["clips"][0].as_u64().unwrap())
}

/// A clip with Lumetri Color (Exposure 1.5), the effect selected in Effect Controls.
fn graded(s: &mut Session) -> ClipId {
    let a = v1(s)[0].id;
    s.execute("timeline.select", json!({"clips": [a.0]})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.5})).unwrap();
    s.execute("effects.select", json!({"clip": a.0, "effect": "lumetri"})).unwrap();
    a
}

#[test]
fn a_cut_effect_pastes_on_an_adjustment_layer_without_pasting_clips() {
    let mut s = demo();
    let layer = adjustment_layer(&mut s);
    let a = graded(&mut s);
    let clips = all_clips(&s);
    let r = s.execute("effects.cut", json!({})).unwrap();
    assert_eq!(r["removed"], true);
    assert!(!has(&clip(&s, a), "lumetri"), "Cut takes the effect off its clip");
    assert!(s.state.selected_effect.is_none(), "the cut effect is no longer selected");
    assert_eq!(all_clips(&s), clips, "Cut leaves the clip itself in the Timeline");
    // select the adjustment layer and Paste (Cmd+V)
    s.execute("timeline.select", json!({"clips": [layer.0]})).unwrap();
    assert!(s.is_enabled("edit.paste"));
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(all_clips(&s), clips, "Paste puts the effect on the layer and adds no clips");
    let l = clip(&s, layer);
    assert!(has(&l, "lumetri"));
    assert!((float(&l, "lumetri", "exposure") - 1.5).abs() < 1e-6, "the effect keeps its settings");
    let lumetri = l.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    let first_intrinsic = l.effects.iter().position(|e| e.def().is_some_and(|d| d.intrinsic)).unwrap();
    assert!(lumetri < first_intrinsic, "standard effects go before Motion / Opacity, as Apply Effect puts them");
    // one undo step each
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!has(&clip(&s, layer), "lumetri"));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(has(&clip(&s, a), "lumetri"));
}

#[test]
fn copy_keeps_the_effect_and_pastes_on_every_selected_clip() {
    let mut s = demo();
    let a = graded(&mut s);
    let (b, c) = (v1(&s)[1].id, v1(&s)[2].id);
    s.execute("effects.copy", json!({})).unwrap();
    assert!(has(&clip(&s, a), "lumetri"), "Copy leaves the effect on its clip");
    s.execute("timeline.select", json!({"clips": [b.0, c.0]})).unwrap();
    let r = s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(r["clips"], 2);
    assert!(has(&clip(&s, b), "lumetri") && has(&clip(&s, c), "lumetri"));
    // pasting again adds a second instance, as Premiere does
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(clip(&s, b).effects.iter().filter(|e| e.effect == "lumetri").count(), 2);
}

#[test]
fn the_clipboard_holds_clips_or_effects() {
    let mut s = demo();
    let a = graded(&mut s);
    s.execute("timeline.select", json!({"clips": [a.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.state.attribute_choice = Some(json!({"motion": ["scale"]}));
    let copies = s.state.clipboard_copies;
    assert!(!s.state.clipboard.is_empty());
    s.execute("effects.copy", json!({})).unwrap();
    assert!(s.state.clipboard.is_empty(), "copying an effect replaces the copied clips");
    assert!(s.state.effect_clipboard.is_some());
    assert!(s.state.clipboard_copies > copies, "copying an effect advances clipboard_copies");
    assert_eq!(s.state.attribute_choice, None, "copying an effect forgets saved Paste Attributes choices");
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.effect_clipboard.is_none(), "copying clips replaces the copied effect");
    // and Paste pastes clips again
    let n = all_clips(&s).len();
    s.execute("edit.paste", json!({})).unwrap();
    assert!(all_clips(&s).len() > n);
}

#[test]
fn paste_needs_a_clip_of_the_effects_kind() {
    let mut s = demo();
    let layer = adjustment_layer(&mut s);
    graded(&mut s);
    s.execute("effects.copy", json!({})).unwrap();
    s.execute("timeline.select", json!({"none": true})).ok();
    s.state.selection.clear();
    assert!(!s.is_enabled("edit.paste"), "nothing to paste on");
    let before_empty = (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty());
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert!(s.execute("effects.paste", json!({})).is_err());
    assert_eq!(
        (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty()),
        before_empty,
        "pasting with no selected target leaves the timeline and history untouched"
    );

    // a video effect on an audio clip: refused, nothing changes
    let audio = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.select", json!({"clips": [audio.id.0]})).unwrap();
    let before_audio = (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty());
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert!(s.execute("effects.paste", json!({})).is_err());
    assert_eq!(
        (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty()),
        before_audio,
        "a refused video-on-audio paste leaves the timeline and history untouched"
    );

    // an audio effect on a video-only target (adjustment layer): refused, nothing changes
    let vol_idx = clip(&s, audio.id).effects.iter().position(|e| e.effect == "volume").unwrap();
    s.execute("effects.copy", json!({"clip": audio.id.0, "effect": vol_idx})).unwrap();
    s.execute("timeline.select", json!({"clips": [layer.0]})).unwrap();
    let before_video = (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty());
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert!(s.execute("effects.paste", json!({})).is_err());
    assert_eq!(
        (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len(), s.is_dirty()),
        before_video,
        "a refused audio-on-video paste leaves the timeline and history untouched"
    );
}

#[test]
fn a_paste_that_changes_nothing_leaves_the_history_alone() {
    let mut s = demo();
    let a = v1(&s)[0].id;
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 40.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let motion = clip(&s, a).effects.iter().position(|e| e.effect == "motion").unwrap();
    s.execute("effects.copy", json!({"clip": a.0, "effect": motion})).unwrap();
    let before = (s.project.clone(), s.history.undo.len(), s.history.redo.len(), s.is_dirty());
    let r = s.execute("effects.paste", json!({"clips": [a.0]})).unwrap();
    assert_eq!(r["clips"], 0);
    assert_eq!((s.project.clone(), s.history.undo.len(), s.history.redo.len(), s.is_dirty()), before, "redo is still there");
    // a paste that changes a clip is one undo step
    let b = v1(&s)[1].id;
    s.execute("effects.paste", json!({"clips": [b.0]})).unwrap();
    assert_eq!(s.history.undo.len(), before.1 + 1);
}

#[test]
fn cut_motion_copies_it_and_paste_replaces_the_target_motion() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id, v1(&s)[1].id);
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    s.execute("timeline.select", json!({"clips": [a.0]})).unwrap();
    s.execute("effects.select", json!({"clip": a.0, "effect": "motion"})).unwrap();
    let r = s.execute("effects.cut", json!({})).unwrap();
    assert_eq!(r["removed"], false, "Motion belongs to every clip and stays");
    assert!((float(&clip(&s, a), "motion", "scale") - 50.0).abs() < 1e-6);
    s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clip(&s, b);
    assert!((float(&pasted, "motion", "scale") - 50.0).abs() < 1e-6);
    assert_eq!(pasted.effects.iter().filter(|e| e.effect == "motion").count(), 1, "replaced, not added");
}

#[test]
fn pasted_keyframes_keep_their_offset_from_the_in_point() {
    let mut s = demo();
    let a = graded(&mut s);
    let b = v1(&s)[1].id;
    let one = Tick(TICKS_PER_SECOND);
    let ai = clip(&s, a);
    let at = ai.start + one;
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 2.0, "time": at.0, "keyframe": true})).unwrap();
    let key = clip(&s, a).effect("lumetri").unwrap().param("exposure").unwrap().keyframes[0].time;
    let offset = key - ai.source_in;
    s.execute("effects.copy", json!({"clip": a.0, "effect": clip(&s, a).effects.iter().position(|e| e.effect == "lumetri").unwrap()})).unwrap();
    s.execute("effects.paste", json!({"clips": [b.0]})).unwrap();
    let bi = clip(&s, b);
    let k = bi.effect("lumetri").unwrap().param("exposure").unwrap().keyframes[0].time;
    assert_eq!(k - bi.source_in, offset);
}

#[test]
fn graphic_layers_and_bad_targets_are_refused() {
    let mut s = demo();
    assert!(s.execute("effects.copy", json!({})).is_err(), "nothing selected in Effect Controls");
    assert!(s.execute("effects.copy", json!({"clip": 999_999, "effect": 0})).is_err());
    assert!(s.execute("effects.copy", json!({"clip": v1(&s)[0].id.0})).is_err(), "clip without effect");
    assert!(s.execute("effects.copy", json!({"clip": v1(&s)[0].id.0, "effect": 999})).is_err());
    assert!(s.execute("effects.paste", json!({})).is_err(), "nothing copied");
}

#[test]
fn malformed_explicit_targets_are_refused_and_leave_the_selection_alone() {
    let mut s = demo();
    let a = graded(&mut s);
    let before = clip(&s, a).effects.len();
    for p in [
        json!({"clip": null, "effect": null}),
        json!({"clip": null}),
        json!({"effect": "lumetri"}),
        json!({"clip": "x", "effect": 0}),
        json!({"items": null}),
        json!({"items": []}),
    ] {
        assert!(s.execute("effects.cut", p.clone()).is_err(), "cut with {p}");
        assert_eq!(clip(&s, a).effects.len(), before, "cut with {p} removed the selected effect");
    }
    s.execute("effects.copy", json!({})).unwrap();
    let b = v1(&s)[1].id;
    s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
    let on_b = clip(&s, b).effects.len();
    for p in [json!({"clips": null}), json!({"clips": 7}), json!({"clips": []}), json!({"clip": null})] {
        assert!(s.execute("effects.paste", p.clone()).is_err(), "paste with {p}");
        assert_eq!(clip(&s, b).effects.len(), on_b, "paste with {p} fell back to the selection");
    }
}

#[test]
fn copy_and_paste_multiple_effects_replaces_intrinsic_and_adds_standard_in_order() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id, v1(&s)[1].id);
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 61.6})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.5})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "transform"})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "transform", "param": "scale_height", "value": 125.0})).unwrap();

    // Select Motion, Cmd-click Lumetri and Transform (and verify toggle off/on)
    s.execute("effects.select", json!({"clip": a.0, "effect": "motion"})).unwrap();
    s.execute("effects.select", json!({"clip": a.0, "effect": "lumetri", "toggle": true})).unwrap();
    s.execute("effects.select", json!({"clip": a.0, "effect": "transform", "toggle": true})).unwrap();
    assert_eq!(s.state.effect_selection().len(), 3);
    s.execute("effects.select", json!({"clip": a.0, "effect": "lumetri", "toggle": true})).unwrap();
    assert_eq!(s.state.effect_selection().len(), 2);
    s.execute("effects.select", json!({"clip": a.0, "effect": "lumetri", "toggle": true})).unwrap();
    assert_eq!(s.state.effect_selection().len(), 3);

    let r = s.execute("effects.copy", json!({})).unwrap();
    assert_eq!(r["copied"], 3);
    assert_eq!(r["removed"], false);

    s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();

    let pasted = clip(&s, b);
    assert!((float(&pasted, "motion", "scale") - 61.6).abs() < 1e-6);
    assert_eq!(pasted.effects.iter().filter(|e| e.effect == "motion").count(), 1, "Motion replaced, not duplicated");
    assert!((float(&pasted, "lumetri", "exposure") - 1.5).abs() < 1e-6);
    assert!((float(&pasted, "transform", "scale_height") - 125.0).abs() < 1e-6);
    let transform_pos = pasted.effects.iter().position(|e| e.effect == "transform").unwrap();
    let lumetri_pos = pasted.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    let motion_pos = pasted.effects.iter().position(|e| e.effect == "motion").unwrap();
    // Selected order was Motion, Transform, Lumetri (after toggling Lumetri back on): Transform then Lumetri before Motion
    assert!(transform_pos < lumetri_pos && lumetri_pos < motion_pos);

    // One undo step reverts all three effects on B
    s.execute("edit.undo", json!({})).unwrap();
    let reverted = clip(&s, b);
    assert!(!has(&reverted, "lumetri") && !has(&reverted, "transform"));
    assert!((float(&reverted, "motion", "scale") - 100.0).abs() < 1e-6);
}

#[test]
fn cut_multiple_effects_removes_non_intrinsic_in_one_undo_step_and_keeps_motion() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id, v1(&s)[1].id);
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "motion", "param": "scale", "value": 75.0})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "transform"})).unwrap();

    // Shift-click range shape: items + anchor
    let ai = clip(&s, a);
    let m_idx = ai.effects.iter().position(|e| e.effect == "motion").unwrap();
    let l_idx = ai.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    let t_idx = ai.effects.iter().position(|e| e.effect == "transform").unwrap();
    s.execute(
        "effects.select",
        json!({
            "items": [
                {"clip": a.0, "effect": m_idx},
                {"clip": a.0, "effect": l_idx},
                {"clip": a.0, "effect": t_idx}
            ],
            "anchor": {"clip": a.0, "effect": m_idx}
        }),
    )
    .unwrap();

    let r = s.execute("effects.cut", json!({})).unwrap();
    assert_eq!(r["copied"], 3);
    assert_eq!(r["removed"], true);
    let after_cut = clip(&s, a);
    assert!(!has(&after_cut, "lumetri") && !has(&after_cut, "transform"));
    assert!((float(&after_cut, "motion", "scale") - 75.0).abs() < 1e-6, "Motion stays on clip A");
    assert_eq!(s.state.effect_selection().len(), 1, "Motion remains selected");

    // Paste all three onto B
    s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let pasted = clip(&s, b);
    assert!(has(&pasted, "lumetri") && has(&pasted, "transform"));
    assert!((float(&pasted, "motion", "scale") - 75.0).abs() < 1e-6);

    // Undo paste, then one undo brings back both Lumetri and Transform on A
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let restored = clip(&s, a);
    assert!(has(&restored, "lumetri") && has(&restored, "transform"));
}

#[test]
fn copy_mixed_video_and_audio_effects_pastes_each_onto_linked_clips() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id, v1(&s)[1].id);
    let a_audio = crate::commands::with_links(&s, &[a]).into_iter().find(|&id| id != a).expect("linked audio on A");
    let b_audio = crate::commands::with_links(&s, &[b]).into_iter().find(|&id| id != b).expect("linked audio on B");

    s.execute("effects.apply", json!({"clips": [a.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.0, "effect": "lumetri", "param": "exposure", "value": 1.25})).unwrap();
    s.execute("effects.setParam", json!({"clip": a_audio.0, "effect": "volume", "param": "level", "value": -6.0})).unwrap();

    s.execute("effects.select", json!({"clip": a.0, "effect": "lumetri"})).unwrap();
    s.execute("effects.select", json!({"clip": a_audio.0, "effect": "volume", "toggle": true})).unwrap();

    let r = s.execute("effects.copy", json!({})).unwrap();
    assert_eq!(r["copied"], 2);

    s.execute("timeline.select", json!({"clips": [b.0]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();

    assert!((float(&clip(&s, b), "lumetri", "exposure") - 1.25).abs() < 1e-6);
    assert!((float(&clip(&s, b_audio), "volume", "level") - -6.0).abs() < 1e-6);
}

#[test]
fn remove_multiple_effects_is_one_atomic_undo_step() {
    let mut s = demo();
    let a = v1(&s)[0].id;
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "lumetri"})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.0], "effect": "transform"})).unwrap();

    let ai = clip(&s, a);
    let m_idx = ai.effects.iter().position(|e| e.effect == "motion").unwrap();
    let l_idx = ai.effects.iter().position(|e| e.effect == "lumetri").unwrap();
    let t_idx = ai.effects.iter().position(|e| e.effect == "transform").unwrap();
    s.execute(
        "effects.select",
        json!({
            "items": [
                {"clip": a.0, "effect": m_idx},
                {"clip": a.0, "effect": l_idx},
                {"clip": a.0, "effect": t_idx}
            ],
            "anchor": {"clip": a.0, "effect": m_idx}
        }),
    )
    .unwrap();

    // A batch containing an intrinsic effect or missing clip fails atomically without partial deletion.
    let before_err = (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len());
    assert!(s.execute("effects.remove", json!({"items": [{"clip": a.0, "index": l_idx}, {"clip": a.0, "index": m_idx}]})).is_err());
    assert!(s.execute("effects.remove", json!({"items": [{"clip": a.0, "index": l_idx}, {"clip": 999_999, "index": 0}]})).is_err());
    assert_eq!(
        (s.project.clone(), s.revision, s.history.undo.len(), s.history.redo.len()),
        before_err,
        "failed batch remove leaves project, revision, and history untouched"
    );
    assert!(has(&clip(&s, a), "lumetri") && has(&clip(&s, a), "transform"));

    // Removing both added effects creates one undo step; one undo restores both.
    let undo_before = s.history.undo.len();
    s.execute("effects.remove", json!({"items": [{"clip": a.0, "index": l_idx}, {"clip": a.0, "index": t_idx}]})).unwrap();
    assert_eq!(s.history.undo.len(), undo_before + 1, "multi-effect remove is one undo step");
    assert!(!has(&clip(&s, a), "lumetri") && !has(&clip(&s, a), "transform"));
    assert!(has(&clip(&s, a), "motion"));
    assert_eq!(s.state.effect_selection().len(), 1, "Motion remains selected");

    s.execute("edit.undo", json!({})).unwrap();
    let restored = clip(&s, a);
    assert!(has(&restored, "lumetri") && has(&restored, "transform"), "one undo restores all removed effects");
    assert_eq!(s.history.undo.len(), undo_before);
}
