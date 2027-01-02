//! Tests of the M3.10 Edit / Clip / File menu commands (`clip_ops`): each one executes, checks the
//! result, undoes / redoes where it edits, and checks its disabled state.

use filmcraft_project::{AudioChannels, ClipId, FieldProcessing, ItemId, ItemKind, Label, TimeInterpolation, TrackItem};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde_json::json;

use crate::Session;
use crate::media_test_util::tmp_dir;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn item_named(s: &Session, name: &str) -> ItemId {
    s.project.items.values().find(|i| i.name == name).map(|i| i.id).unwrap_or_else(|| panic!("no item {name}"))
}

fn v1(s: &Session) -> Vec<TrackItem> {
    s.active_sequence().unwrap().video_tracks[0].items.clone()
}

fn clip(s: &Session, id: u64) -> TrackItem {
    s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(id)).unwrap().1.clone()
}

fn select(s: &mut Session, clips: &[u64]) {
    s.execute("timeline.select", json!({"clips": clips})).unwrap();
}

fn menu_of(id: &str) -> Vec<&'static str> {
    crate::commands::find(id).unwrap_or_else(|| panic!("no command {id}")).menu.to_vec()
}

fn f64_param(it: &TrackItem, effect: &str, param: &str) -> f64 {
    it.effect(effect).unwrap().param(param).unwrap().value.as_f64().unwrap()
}

#[test]
fn menus_and_shortcuts_follow_premiere() {
    let ids: Vec<&str> = crate::commands::command_specs().iter().map(|c| c.id).collect();
    let pos = |id: &str| ids.iter().position(|x| *x == id).unwrap_or_else(|| panic!("{id} missing"));
    // Edit ▸ Label: Select Label Group, then the 16 colours in Premiere's order
    let label: Vec<&str> = crate::commands::command_specs().iter().filter(|c| c.menu == ["Edit", "Label"]).map(|c| c.label).collect();
    assert_eq!(label[0], "Select Label Group");
    assert_eq!(&label[1..], Label::ALL.iter().map(|l| l.name()).collect::<Vec<_>>().as_slice());
    assert!(crate::commands::find("edit.label").unwrap().menu.is_empty(), "the parameterised label command is for agents only");
    assert_eq!(pos("edit.pasteAttributes"), pos("edit.pasteInsert") + 1);
    assert_eq!(pos("edit.removeAttributes"), pos("edit.pasteAttributes") + 1);
    assert_eq!(pos("edit.selectAllMatching"), pos("edit.selectAll") + 1);
    assert!(pos("edit.removeUnused") > pos("edit.label.yellow") && pos("edit.consolidateDuplicates") == pos("edit.removeUnused") + 1);
    assert_eq!(pos("file.newSequenceFromClip"), pos("file.newSequence") + 1);
    assert_eq!(pos("file.newBinFromSelection"), pos("file.newBin") + 1);
    // Close Project, Close All Projects, Close All Other Projects (M3.11), Save
    assert_eq!(pos("file.closeProject") + 3, pos("file.save"));
    assert_eq!(pos("file.saveAll"), pos("file.saveCopy") + 2, "Save a Copy, Save as Template (M3.11), Save All");
    assert_eq!(menu_of("clip.timeInterpolation.opticalFlow"), ["Clip", "Video Options", "Time Interpolation"]);
    assert_eq!(menu_of("clip.audioGain"), ["Clip", "Audio Options"]);
    assert_eq!(menu_of("clip.replaceFromSourceMatchFrame"), ["Clip", "Replace With Clip"]);
    // Video Options in Premiere's order
    let vo: Vec<&str> = crate::commands::command_specs().iter().filter(|c| c.menu.get(1) == Some(&"Video Options")).map(|c| c.label).collect();
    assert_eq!(
        vo,
        [
            "Frame Hold Options…",
            "Add Frame Hold",
            "Insert Frame Hold Segment",
            "Field Options…",
            "Frame Sampling",
            "Frame Blending",
            "Optical Flow",
            "Scale to Frame Size",
            "Fit to frame",
            "Fill frame"
        ]
    );
    let sc = |id: &str| crate::commands::find(id).unwrap().shortcut;
    assert_eq!(sc("edit.pasteAttributes"), Some("Cmd+Alt+V"));
    assert_eq!(sc("clip.makeSubclip"), Some("Cmd+U"));
    assert_eq!(sc("clip.audioChannels"), Some("Shift+G"));
    assert_eq!(sc("file.newBinFromSelection"), Some("Shift+B"));
    assert_eq!(sc("file.closeProject"), Some("Cmd+Shift+W"));
    // every id is unique
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len());
}

#[test]
fn label_commands_and_select_label_group() {
    let mut s = demo();
    assert!(s.execute("edit.label.rose", json!({})).is_err(), "disabled with nothing selected");
    let c = v1(&s)[0].id.0;
    select(&mut s, &[c]);
    s.execute("edit.label.rose", json!({})).unwrap();
    assert_eq!(clip(&s, c).label, Label::Rose);
    assert_eq!(s.history.undo.last().unwrap().0, "Label Rose");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip(&s, c).label, Label::Iris);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(clip(&s, c).label, Label::Rose);
    // project items too
    let item = item_named(&s, "Ocean_Sunset.mp4");
    s.state.selection.clear();
    s.execute("project.select", json!({"items": [item.0]})).unwrap();
    s.execute("edit.label.teal", json!({})).unwrap();
    assert_eq!(s.project.item(item).unwrap().label, Label::Teal);
    // Select Label Group (project): every Iris item comes along with the Teal one? No: only Teal.
    s.execute("edit.selectLabelGroup", json!({})).unwrap();
    assert_eq!(s.state.project_selection, vec![item]);
    s.execute("project.select", json!({"items": [item_named(&s, "Aurora_Timelapse.mp4").0]})).unwrap();
    let r = s.execute("edit.selectLabelGroup", json!({})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 5, "the other five Iris footage items: {r}");
    // Select Label Group (timeline): the Mango overlay alone, the Iris clips together
    s.state.project_selection.clear();
    let ov = s.active_sequence().unwrap().video_tracks[1].items[0].id.0;
    s.state.selection = vec![filmcraft_project::ClipId(ov)];
    s.execute("edit.selectLabelGroup", json!({})).unwrap();
    assert_eq!(s.state.selection.len(), 1);
}

#[test]
fn select_all_matching_selects_every_use_of_the_source() {
    let mut s = demo();
    let c = v1(&s)[4].clone();
    select(&mut s, &[c.id.0]);
    s.execute("edit.selectAllMatching", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(s.state.selection.len(), 3, "V1 clip, its audio and the V2 overlay of the same source");
    assert!(s.state.selection.iter().all(|x| q.find_item(*x).unwrap().1.item == c.item));
    s.state.selection.clear();
    assert!(s.execute("edit.selectAllMatching", json!({})).is_err());
}

/// #4603: `with` gives other clips the same change in the same undo step: numbers and points move
/// by the difference, so clips set apart keep their arrangement, within the parameter's range.
#[test]
fn set_param_with_moves_the_other_clips_by_the_same_amount() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let (a, b, c) = (v1(&s)[0].id.0, v1(&s)[1].id.0, v1(&s)[2].id.0);
    let pos = |s: &Session, id: u64| match clip(s, id).effect("motion").and_then(|e| e.param("position")).map(|p| p.value.clone()) {
        Some(ParamValue::Vec2(v)) => (v.x, v.y),
        other => panic!("Position is a point: {other:?}"),
    };
    let scale = |s: &Session, id: u64| clip(s, id).effect("motion").and_then(|e| e.param("scale")).and_then(|p| p.value.as_f64()).unwrap_or(f64::NAN);
    s.execute("effects.setParam", json!({"clip": b, "effect": "motion", "param": "position", "value": [100.0, 50.0]})).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": 10.0})).unwrap();
    let (pa, pb, pc) = (pos(&s, a), pos(&s, b), pos(&s, c));
    let undo = s.history.undo.len();
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "position", "value": [pa.0 + 30.0, pa.1 - 20.0], "with": [b, c, a, b]}))
        .unwrap();
    assert_eq!(pos(&s, a), (pa.0 + 30.0, pa.1 - 20.0));
    assert_eq!(pos(&s, b), (pb.0 + 30.0, pb.1 - 20.0), "the second clip moved by as much");
    assert_eq!(pos(&s, c), (pc.0 + 30.0, pc.1 - 20.0), "the third clip moved by as much");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!((pos(&s, a), pos(&s, b), pos(&s, c)), (pa, pb, pc), "one undo puts all three back");
    // a scalar too, held inside the parameter's range
    let sa = scale(&s, a);
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": sa - 50.0, "with": [c]})).unwrap();
    assert_eq!(scale(&s, a), sa - 50.0);
    assert_eq!(scale(&s, c), 0.0, "10 % less 50 stops at the range's 0 %");
    // a mask's parameters differ from clip to clip
    assert!(s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 50.0, "mask": 0, "with": [b]})).is_err());
}

/// #4603: a malformed `with`, or an id of no clip in the sequence, is refused and changes nothing.
#[test]
fn set_param_refuses_a_malformed_with_or_an_unknown_clip() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    let before = f64_param(&clip(&s, b), "motion", "scale");
    let undo = s.history.undo.len();
    for with in [json!("oops"), json!(5), json!(["12"]), json!([32.0]), json!([-1]), json!([9_999_999]), json!([b, 9_999_999]), json!({"id": b})] {
        let r = s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 150.0, "with": with}));
        assert!(r.is_err(), "`with` {with} is refused");
    }
    assert_eq!(f64_param(&clip(&s, a), "motion", "scale"), 100.0, "the named clip is untouched");
    assert_eq!(f64_param(&clip(&s, b), "motion", "scale"), before, "so is the other");
    assert_eq!(s.history.undo.len(), undo, "no undo step");
    // an empty or null list is no companions
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 120.0, "with": []})).unwrap();
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 130.0, "with": null})).unwrap();
}

/// #4603: a clip in `with` that can't take the change is left alone and listed in the result.
#[test]
fn set_param_with_lists_the_clips_it_leaves_alone() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let a = v1(&s)[0].id.0;
    let (b, c) = (v1(&s)[1].id.0, v1(&s)[2].id.0);
    let overlay = s.active_sequence().unwrap().video_tracks[1].items[0].id.0;
    let edit_clip = |s: &mut Session, id: u64, f: &dyn Fn(&mut TrackItem)| {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        f(p.sequence_mut(seq).unwrap().find_item_mut(ClipId(id)).unwrap().1);
        s.project = std::sync::Arc::new(p);
    };
    // the overlay's track is locked; B has Motion off and a number where Position holds a point
    {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[1].locked = true;
        s.project = std::sync::Arc::new(p);
    }
    edit_clip(&mut s, b, &|it| {
        let m = it.effect_mut("motion").unwrap();
        m.enabled = false;
        m.param_mut("position").unwrap().value = ParamValue::Float(7.0);
    });
    let point = |s: &Session, id: u64| match clip(s, id).effect("motion").unwrap().param("position").unwrap().value {
        ParamValue::Vec2(v) => (v.x, v.y),
        ref other => panic!("a point: {other:?}"),
    };
    let (pa, po, pc) = (point(&s, a), point(&s, overlay), point(&s, c));
    let r = s
        .execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "position", "value": [pa.0 + 10.0, pa.1 + 20.0], "with": [overlay, b, c]}))
        .unwrap();
    let skipped: Vec<(u64, String)> =
        r["skipped"].as_array().unwrap().iter().map(|e| (e["clip"].as_u64().unwrap(), e["reason"].as_str().unwrap().to_string())).collect();
    let ids: Vec<u64> = skipped.iter().map(|(id, _)| *id).collect();
    assert!(ids.contains(&overlay) && ids.contains(&b) && !ids.contains(&c), "skipped: {skipped:?}");
    assert_eq!(point(&s, overlay), po, "the locked clip keeps its Position");
    assert!(!clip(&s, b).effect("motion").unwrap().enabled, "a clip that can't take the value is not switched on either");
    assert_eq!(clip(&s, b).effect("motion").unwrap().param("position").unwrap().value, ParamValue::Float(7.0));
    assert_eq!(point(&s, c), (pc.0 + 10.0, pc.1 + 20.0), "the clip that can take it moved by as much");
    // every companion took it: an empty list; no `with`: no list
    let r = s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 90.0, "with": [c]})).unwrap();
    assert_eq!(r["skipped"], json!([]));
    let r = s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 95.0})).unwrap();
    assert!(r.get("skipped").is_none());
    // a clip without the effect
    let audio = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let r = s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "scale", "value": 80.0, "with": [audio]})).unwrap();
    assert_eq!(r["skipped"][0]["clip"], json!(audio));
}

/// #4603: a point coordinate whose shift can't be computed ("auto" is NaN) stays as the other clip
/// had it, instead of taking the named clip's coordinate.
#[test]
fn a_point_with_an_auto_coordinate_keeps_its_own_value_when_shifted() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    let set_pos = |s: &mut Session, id: u64, x: f64, y: f64| {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        p.sequence_mut(seq).unwrap().find_item_mut(ClipId(id)).unwrap().1.effect_mut("motion").unwrap().param_mut("position").unwrap().value =
            ParamValue::Vec2(filmcraft_geom::Vec2 { x, y });
        s.project = std::sync::Arc::new(p);
    };
    let pos = |s: &Session, id: u64| match clip(s, id).effect("motion").unwrap().param("position").unwrap().value {
        ParamValue::Vec2(v) => (v.x, v.y),
        ref other => panic!("a point: {other:?}"),
    };
    // the other clip's X is auto: only its Y moves with the named clip's
    set_pos(&mut s, a, 100.0, 100.0);
    set_pos(&mut s, b, f64::NAN, 50.0);
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "position", "value": [110.0, 100.0], "with": [b]})).unwrap();
    let pb = pos(&s, b);
    assert!(pb.0.is_nan() && pb.1 == 50.0, "auto X stays auto, Y unchanged: {pb:?}");
    // the named clip's X is auto: nothing to shift by, so the other clip stays where it was
    set_pos(&mut s, a, f64::NAN, 100.0);
    set_pos(&mut s, b, 100.0, 50.0);
    s.execute("effects.setParam", json!({"clip": a, "effect": "motion", "param": "position", "value": [970.0, 110.0], "with": [b]})).unwrap();
    assert_eq!(pos(&s, b), (100.0, 60.0), "X kept, Y moved by 10");
}

/// #4817: a drag that folds into one undo step moves the companions by the whole drag's change
/// from where they started, not by the last step's, so dragging a value down and back up leaves
/// them where they were even where they clamped on the way.
#[test]
fn a_drag_that_comes_back_leaves_the_other_clips_where_they_started() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    let opacity = |s: &Session, id: u64| f64_param(&clip(s, id), "opacity", "opacity");
    s.execute("effects.setParam", json!({"clip": b, "effect": "opacity", "param": "opacity", "value": 10.0})).unwrap();
    let undo = s.history.undo.len();
    // one drag: 100 % down to 50 % (B clamps at 0 %) and back up to 100 %
    for (i, v) in [80.0, 50.0, 80.0, 100.0].into_iter().enumerate() {
        let mut p = json!({"clip": a, "effect": "opacity", "param": "opacity", "value": v, "with": [b], "merge": true});
        if i == 0 {
            p["begin"] = json!(true);
        }
        s.execute("effects.setParam", p).unwrap();
        assert_eq!(opacity(&s, a), v);
    }
    assert_eq!(opacity(&s, b), 10.0, "back where it started, not at the 50 % it clamped through");
    assert_eq!(s.history.undo.len(), undo + 1, "the drag is one undo step");
}

/// #4817: a clip saved before a parameter existed has none of it, so the value it starts a drag
/// with is the definition's default — what the first update inserts. The undo snapshot still lacks
/// the parameter, and reading that as "no baseline" fell back to the already-edited value, so a
/// second drag step moved the clip twice.
#[test]
fn a_drag_moves_a_clip_that_lacks_the_parameter_by_the_whole_change() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    // B's Motion, as an older project saved it, has no Scale
    {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        p.sequence_mut(seq).unwrap().find_item_mut(ClipId(b)).unwrap().1.effect_mut("motion").unwrap().params.remove("scale");
        s.project = std::sync::Arc::new(p);
    }
    assert!(clip(&s, b).effect("motion").unwrap().param("scale").is_none(), "B has no Scale to begin with");
    let undo = s.history.undo.len();
    // one drag: A's Scale 100 % to 110 % to 120 %
    for (i, v) in [110.0, 120.0].into_iter().enumerate() {
        let mut p = json!({"clip": a, "effect": "motion", "param": "scale", "value": v, "with": [b], "merge": true});
        if i == 0 {
            p["begin"] = json!(true);
        }
        s.execute("effects.setParam", p).unwrap();
        assert_eq!(f64_param(&clip(&s, a), "motion", "scale"), v);
    }
    assert_eq!(f64_param(&clip(&s, b), "motion", "scale"), 120.0, "B moved by the whole drag's change, not twice the first step's");
    assert_eq!(s.history.undo.len(), undo + 1, "the drag is one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(f64_param(&clip(&s, a), "motion", "scale"), 100.0);
    assert!(clip(&s, b).effect("motion").unwrap().param("scale").is_none(), "one undo takes B's new Scale away again");
}

/// #4817: the clip the drag names reads its baseline from the snapshot the same way, so a parameter
/// it lacks must not make the companions fall a step behind.
#[test]
fn a_drag_baseline_reads_the_default_of_a_parameter_the_primary_lacks() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        p.sequence_mut(seq).unwrap().find_item_mut(ClipId(a)).unwrap().1.effect_mut("motion").unwrap().params.remove("scale");
        s.project = std::sync::Arc::new(p);
    }
    // one drag: A's Scale 100 % to 110 % to 120 %
    for (i, v) in [110.0, 120.0].into_iter().enumerate() {
        let mut p = json!({"clip": a, "effect": "motion", "param": "scale", "value": v, "with": [b], "merge": true});
        if i == 0 {
            p["begin"] = json!(true);
        }
        s.execute("effects.setParam", p).unwrap();
    }
    assert_eq!(f64_param(&clip(&s, a), "motion", "scale"), 120.0);
    assert_eq!(f64_param(&clip(&s, b), "motion", "scale"), 120.0, "B moved by the whole drag's change");
}

#[test]
fn a_value_edit_skips_animated_companions_outside_the_playhead() {
    let mut s = demo();
    let clips = v1(&s);
    let (a, b, c) = (&clips[0], &clips[1], &clips[2]);
    let frame = s.sequence_rate().frame_duration();
    let scale = |s: &Session| clip(s, b.id.0).effect("motion").unwrap().param("scale").unwrap().clone();
    for n in [3, 7] {
        let t = b.start + Tick(frame.0 * n);
        s.execute("effects.setParam", json!({"clip": b.id.0, "effect": "motion", "param": "scale", "value": 100.0, "keyframe": true, "time": t.0})).unwrap();
    }
    let original = scale(&s);
    assert_eq!(original.keyframes.len(), 2);
    let mut edit = json!({"clip": a.id.0, "effect": "motion", "param": "scale", "value": 150.0, "with": [b.id.0, c.id.0]});
    for ph in [a.start, b.end()] {
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        let result = s.execute("effects.setParam", edit.clone()).unwrap();
        assert_eq!(scale(&s), original, "no extra ramp at the nearest edge");
        assert_eq!(result["skipped"], json!([{"clip": b.id.0, "reason": "the playhead is outside this animated clip"}]));
        assert_eq!(f64_param(&clip(&s, a.id.0), "motion", "scale"), 150.0);
        assert_eq!(f64_param(&clip(&s, c.id.0), "motion", "scale"), 150.0);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(f64_param(&clip(&s, c.id.0), "motion", "scale"), 100.0);
    }
    // An explicit time still works from outside the clip, as does a playhead on its first frame.
    edit["time"] = json!(b.start.0);
    for explicit in [true, false] {
        if !explicit {
            edit.as_object_mut().unwrap().remove("time");
            s.execute("playhead.set", json!({"time": b.start.0})).unwrap();
        }
        assert_eq!(s.execute("effects.setParam", edit.clone()).unwrap()["skipped"], json!([]));
        assert_eq!(scale(&s).keyframes.len(), 3);
        assert_eq!(scale(&s).keyframes[0].value.as_f64(), Some(150.0));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(scale(&s), original);
    }
}

/// #4817: with an explicit keyframe request past an animated companion's out point, the companion is keyed on the
/// start of its last sequence frame, where the keyframe navigator can stop, not on the tick before
/// its out point (#4840); the drag baseline reads the same time, and one undo removes the key.
#[test]
fn an_explicit_key_on_a_companion_before_the_playhead_lands_on_its_last_frame() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].clone(), v1(&s)[1].clone());
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    let last = rate.snap(a.end() - Tick(1));
    assert!(last < a.end() - Tick(1) && a.end() <= b.start, "the tick before A's out point is between frames, and B follows A");
    s.execute("playhead.set", json!({"time": a.start.0})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": a.id.0, "effect": "motion", "param": "scale"})).unwrap();
    s.execute("playhead.set", json!({"time": (b.start + rate.tick_of(5)).0})).unwrap();
    let undo = s.history.undo.len();
    // one drag on B: Scale 100 % to 110 % to 120 %
    for (i, v) in [110.0, 120.0].into_iter().enumerate() {
        let mut p = json!({"clip": b.id.0, "effect": "motion", "param": "scale", "value": v, "with": [a.id.0], "merge": true, "keyframe": true});
        if i == 0 {
            p["begin"] = json!(true);
        }
        s.execute("effects.setParam", p).unwrap();
    }
    let keys = |s: &Session| clip(s, a.id.0).effect("motion").unwrap().param("scale").unwrap().keyframes.clone();
    let k = keys(&s);
    assert_eq!(k.len(), 2, "the key at A's start and one at its last frame: {k:?}");
    assert_eq!(k[1].time, a.effect_time_at(last), "keyed on A's last frame");
    assert_eq!(k[1].value.as_f64(), Some(120.0), "moved by the whole drag's change from its value there");
    assert_eq!(s.history.undo.len(), undo + 1, "the drag is one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(keys(&s).len(), 1, "one undo removes the new key");
}

/// #4817: with the playhead on a clip's out point, the stopwatch, a value edit and the read the
/// panels make all use the start of the clip's last frame, so a value edited after the stopwatch
/// replaces its key (one key, and the panel's read shows the new value). A key an older version
/// saved on the last tick, inside that frame, is replaced too, not joined by a second key.
#[test]
fn a_value_edited_after_the_stopwatch_on_the_out_point_replaces_its_key() {
    let mut s = demo();
    let a = v1(&s)[0].clone();
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    let last_tick = a.end() - Tick(1);
    let last = rate.snap(last_tick);
    assert!(last < last_tick, "the last tick is inside the last frame, after its start");
    let keys = |s: &Session| clip(s, a.id.0).effect("motion").unwrap().param("scale").unwrap().keyframes.clone();
    let shown = |s: &Session| {
        let it = clip(s, a.id.0);
        it.effect("motion").unwrap().param("scale").unwrap().value_at(it.effect_time_at(it.playhead_edit_time(s.playhead(), rate))).as_f64()
    };
    let scale = |value: f64| json!({"clip": a.id.0, "effect": "motion", "param": "scale", "value": value});
    for ph in [a.end(), a.end() + rate.tick_of(7)] {
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        s.execute("effects.toggleAnimation", json!({"clip": a.id.0, "effect": "motion", "param": "scale"})).unwrap();
        assert_eq!(keys(&s).iter().map(|k| k.time).collect::<Vec<_>>(), vec![a.effect_time_at(last)], "the stopwatch keys the last frame");
        s.execute("effects.setParam", scale(130.0)).unwrap();
        let k = keys(&s);
        assert_eq!(k.len(), 1, "the edit replaces the stopwatch's key: {k:?}");
        assert_eq!(shown(&s), Some(130.0), "the field shows the new value");

        // a key saved on the last tick, between the last frame's start and the out point
        s.execute("effects.toggleAnimation", json!({"clip": a.id.0, "effect": "motion", "param": "scale"})).unwrap();
        let key_at = |s: &mut Session, t: Tick| {
            s.execute("effects.addKeyframe", json!({"clip": a.id.0, "effect": "motion", "param": "scale", "time": t.0})).unwrap();
        };
        key_at(&mut s, last_tick);
        assert_eq!(keys(&s).iter().map(|k| k.time).collect::<Vec<_>>(), vec![a.effect_time_at(last_tick)]);
        s.execute("effects.setParam", scale(140.0)).unwrap();
        let k = keys(&s);
        assert_eq!(k.len(), 1, "the edit replaces the key on the last tick: {k:?}");
        assert_eq!(k[0].time, a.effect_time_at(last), "the key is on the last frame's start, where the panels read");
        assert_eq!(shown(&s), Some(140.0), "the field shows the new value");
        // with a key before it, the field must not show a blend of the two
        s.execute("effects.toggleAnimation", json!({"clip": a.id.0, "effect": "motion", "param": "scale"})).unwrap();
        key_at(&mut s, a.start);
        key_at(&mut s, last_tick);
        s.execute("effects.setParam", scale(150.0)).unwrap();
        let k = keys(&s);
        assert_eq!(k.len(), 2, "the key on the last tick is replaced, not joined: {k:?}");
        assert_eq!(shown(&s), Some(150.0), "the field shows the new value, not a blend with the earlier key");
        s.execute("effects.toggleAnimation", json!({"clip": a.id.0, "effect": "motion", "param": "scale"})).unwrap();
    }
}

/// #4817: with the playhead past the out point, Reset, Add Keyframe and Nudge also replace a key
/// saved on the last tick rather than adding a second one inside the last frame.
#[test]
fn other_edits_past_the_out_point_replace_a_key_saved_on_the_last_tick() {
    let mut s = demo();
    let a = v1(&s)[0].clone();
    let rate = s.active_sequence().unwrap().settings.frame_rate;
    let last_tick = a.end() - Tick(1);
    let (tail, mt) = (a.effect_time_at(last_tick), a.effect_time_at(rate.snap(last_tick)));
    for param in ["scale", "position"] {
        s.execute("effects.addKeyframe", json!({"clip": a.id.0, "effect": "motion", "param": param, "time": last_tick.0})).unwrap();
    }
    s.execute("playhead.set", json!({"time": (a.end() + rate.tick_of(3)).0})).unwrap();
    select(&mut s, &[a.id.0]);
    let index = a.effects.iter().position(|e| e.effect == "motion").unwrap();
    let times = |s: &Session, param: &str| clip(s, a.id.0).effect("motion").unwrap().param(param).unwrap().keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
    assert_eq!(times(&s, "scale"), vec![tail]);
    for (command, params, param) in [
        ("effects.reset", json!({"clip": a.id.0, "index": index}), "scale"),
        ("effects.resetParam", json!({"clip": a.id.0, "effect": "motion", "param": "scale"}), "scale"),
        ("effects.addKeyframe", json!({"clip": a.id.0, "effect": "motion", "param": "scale"}), "scale"),
        ("graphics.nudgeRight", json!({}), "position"),
    ] {
        s.execute(command, params).unwrap_or_else(|e| panic!("{command}: {e}"));
        assert_eq!(times(&s, param), vec![mt], "{command}");
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// #4817: an indexed `effects.setParam` with `with` matches the primary effect's identity and
/// instance occurrence on each companion and reads drag baselines using that same mapping.
#[test]
fn indexed_set_param_with_matches_effect_identity_and_drag_baseline() {
    let mut s = demo();
    let (a, b, c) = (v1(&s)[0].id.0, v1(&s)[1].id.0, v1(&s)[2].id.0);
    let contrast_at = |s: &Session, id: u64, effect_id: &str, nth: usize| {
        clip(s, id).effects.iter().filter(|e| e.effect == effect_id).nth(nth).and_then(|e| e.param("contrast")).and_then(|p| p.value.as_f64()).unwrap()
    };

    // 1. Different effect in the same slot (B holds ProcAmp at slot 2, A holds Brightness & Contrast).
    s.execute("effects.apply", json!({"clips": [a], "effect": "brightness_contrast"})).unwrap();
    s.execute("effects.apply", json!({"clips": [b], "effect": "proc_amp"})).unwrap();
    let bc_slot_a = clip(&s, a).effects.iter().position(|e| e.effect == "brightness_contrast").unwrap();
    assert_eq!(clip(&s, b).effects[bc_slot_a].effect, "proc_amp");
    s.execute("effects.setParam", json!({"clip": a, "effect": bc_slot_a, "param": "contrast", "value": 25.0, "with": [b]})).unwrap();
    assert_eq!(contrast_at(&s, a, "brightness_contrast", 0), 25.0);
    assert_eq!(contrast_at(&s, b, "proc_amp", 0), 100.0, "ProcAmp in the same slot must not be edited");

    // 2. Same effect in a different slot + merged drag baseline read from the matching instance.
    s.execute("effects.setParam", json!({"clip": a, "effect": bc_slot_a, "param": "contrast", "value": 0.0})).unwrap();
    s.execute("effects.apply", json!({"clips": [c], "effect": "proc_amp"})).unwrap();
    s.execute("effects.apply", json!({"clips": [c], "effect": "brightness_contrast"})).unwrap();
    let bc_slot_c = clip(&s, c).effects.iter().position(|e| e.effect == "brightness_contrast").unwrap();
    assert_ne!(bc_slot_c, bc_slot_a);
    s.execute("effects.setParam", json!({"clip": c, "effect": bc_slot_c, "param": "contrast", "value": -90.0})).unwrap();
    for (i, v) in [-30.0, 10.0].into_iter().enumerate() {
        let mut p = json!({"clip": a, "effect": bc_slot_a, "param": "contrast", "value": v, "with": [b, c], "merge": true});
        if i == 0 {
            p["begin"] = json!(true);
        }
        s.execute("effects.setParam", p).unwrap();
    }
    assert_eq!(contrast_at(&s, a, "brightness_contrast", 0), 10.0);
    assert_eq!(contrast_at(&s, b, "proc_amp", 0), 100.0);
    assert_eq!(contrast_at(&s, c, "proc_amp", 0), 100.0, "C's ProcAmp at the primary slot stays untouched");
    assert_eq!(contrast_at(&s, c, "brightness_contrast", 0), -80.0, "C's Brightness & Contrast shifts from its -90 baseline");

    // 3. Second stacked instance (nth = 1) matches only the second instance on companions.
    s.execute("effects.apply", json!({"clips": [a], "effect": "brightness_contrast"})).unwrap();
    s.execute("effects.apply", json!({"clips": [b], "effect": "brightness_contrast"})).unwrap();
    s.execute("effects.apply", json!({"clips": [c], "effect": "brightness_contrast"})).unwrap();
    let second_bc_a = clip(&s, a).effects.iter().rposition(|e| e.effect == "brightness_contrast").unwrap();
    s.execute("effects.setParam", json!({"clip": a, "effect": second_bc_a, "param": "contrast", "value": 15.0, "with": [b, c]})).unwrap();
    assert_eq!(contrast_at(&s, a, "brightness_contrast", 0), 10.0);
    assert_eq!(contrast_at(&s, a, "brightness_contrast", 1), 15.0);
    assert_eq!(contrast_at(&s, c, "brightness_contrast", 0), -80.0);
    assert_eq!(contrast_at(&s, c, "brightness_contrast", 1), 15.0);
    assert_eq!(contrast_at(&s, b, "brightness_contrast", 0), 0.0, "B has only one Brightness & Contrast");
    assert_eq!(contrast_at(&s, b, "proc_amp", 0), 100.0);
}

/// #4817: an indexed `effects.setParam` with `with` checks the resolved effect identity when
/// enabling disabled companion Motion or Opacity effects, matching string-selector behavior.
#[test]
fn indexed_set_param_with_enables_disabled_companion_motion_and_opacity() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[1].id.0);
    let pos = |s: &Session, id: u64| match clip(s, id).effect("motion").and_then(|e| e.param("position")).map(|p| p.value.clone()) {
        Some(ParamValue::Vec2(v)) => (v.x, v.y),
        other => panic!("Position is a point: {other:?}"),
    };
    s.execute("effects.setParam", json!({"clip": b, "effect": "motion", "param": "position", "value": [100.0, 50.0]})).unwrap();
    s.execute("effects.apply", json!({"clips": [a], "effect": "brightness_contrast"})).unwrap();
    s.execute("effects.apply", json!({"clips": [b], "effect": "brightness_contrast"})).unwrap();

    let slot = |id: u64, effect_id: &str| clip(&s, id).effects.iter().position(|e| e.effect == effect_id).unwrap();
    let (motion_slot_a, motion_slot_b) = (slot(a, "motion"), slot(b, "motion"));
    let (opacity_slot_a, opacity_slot_b) = (slot(a, "opacity"), slot(b, "opacity"));
    let (bc_slot_a, bc_slot_b) = (slot(a, "brightness_contrast"), slot(b, "brightness_contrast"));

    for idx in [motion_slot_b, opacity_slot_b, bc_slot_b] {
        s.execute("effects.toggleEnabled", json!({"clip": b, "index": idx})).unwrap();
    }
    assert!(clip(&s, a).effect("motion").unwrap().enabled);
    assert!(clip(&s, a).effect("opacity").unwrap().enabled);
    assert!(!clip(&s, b).effect("motion").unwrap().enabled);
    assert!(!clip(&s, b).effect("opacity").unwrap().enabled);
    assert!(!clip(&s, b).effect("brightness_contrast").unwrap().enabled);

    let pa = pos(&s, a);
    s.execute("effects.setParam", json!({"clip": a, "effect": motion_slot_a, "param": "position", "value": [pa.0 + 30.0, pa.1 - 20.0], "with": [b]})).unwrap();
    assert!(clip(&s, b).effect("motion").unwrap().enabled, "indexed companion edit must enable disabled Motion");
    assert_eq!(pos(&s, b), (130.0, 30.0));

    s.execute("effects.setParam", json!({"clip": a, "effect": opacity_slot_a, "param": "opacity", "value": 75.0, "with": [b]})).unwrap();
    assert!(clip(&s, b).effect("opacity").unwrap().enabled, "indexed companion edit must enable disabled Opacity");
    assert_eq!(f64_param(&clip(&s, b), "opacity", "opacity"), 75.0);

    s.execute("effects.setParam", json!({"clip": a, "effect": bc_slot_a, "param": "contrast", "value": 25.0, "with": [b]})).unwrap();
    assert!(!clip(&s, b).effect("brightness_contrast").unwrap().enabled, "non-intrinsic companion effect stays disabled");
    assert_eq!(f64_param(&clip(&s, b), "brightness_contrast", "contrast"), 25.0);

    // the named clip's own Motion is switched on by its index too, as it is by name
    for (id, idx) in [(a, motion_slot_a), (b, motion_slot_b)] {
        s.execute("effects.toggleEnabled", json!({"clip": id, "index": idx})).unwrap();
        assert!(!clip(&s, id).effect("motion").unwrap().enabled);
    }
    s.execute("effects.setParam", json!({"clip": a, "effect": motion_slot_a, "param": "rotation", "value": 12.0, "with": [b]})).unwrap();
    assert!(clip(&s, a).effect("motion").unwrap().enabled, "the named clip's Motion is on");
    assert!(clip(&s, b).effect("motion").unwrap().enabled, "so is the other's");
}

#[test]
fn paste_attributes_with_scaled_keyframes_and_remove_attributes() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].clone(), v1(&s)[2].clone());
    s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "motion", "param": "rotation", "value": 30.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    s.execute("timeline.select", json!({"clips": [a.id.0]})).unwrap();
    s.execute("effects.apply", json!({"clips": [a.id.0], "effect": "gaussian_blur"})).unwrap();
    // animate scale over the whole of clip A (media time keyframes)
    let a_now = clip(&s, a.id.0);
    {
        let mut p = (*s.project).clone();
        let seq = s.state.active_sequence.unwrap();
        let it = p.sequence_mut(seq).unwrap().find_item_mut(a.id).unwrap().1;
        let sc = it.effect_mut("motion").unwrap().param_mut("scale").unwrap();
        sc.put_keyframe(a_now.source_in, filmcraft_project::ParamValue::Float(100.0));
        sc.put_keyframe(a_now.source_out(), filmcraft_project::ParamValue::Float(200.0));
        s.project = std::sync::Arc::new(p);
    }
    select(&mut s, &[a.id.0]);
    s.execute("edit.copy", json!({})).unwrap();
    s.state.selection.clear();
    assert!(s.execute("edit.pasteAttributes", json!({})).is_err(), "nothing selected");
    select(&mut s, &[b.id.0]);
    let r = s.execute("edit.pasteAttributes", json!({"opacity": false})).unwrap();
    assert_eq!(r["clips"], 1, "video only; the audio partner has nothing different to paste: {r}");
    let got = clip(&s, b.id.0);
    assert_eq!(f64_param(&got, "motion", "rotation"), 30.0);
    assert_eq!(f64_param(&got, "opacity", "opacity"), 100.0, "opacity left alone");
    assert!(got.effect("gaussian_blur").is_some());
    let kf: Vec<Tick> = got.effect("motion").unwrap().param("scale").unwrap().keyframes.iter().map(|k| k.time).collect();
    assert_eq!(kf, vec![got.source_in, got.source_out()], "Scale Attribute Times fits A's keyframes to B");
    // without scaling, keyframes keep their distance from the clip start
    s.execute("edit.undo", json!({})).unwrap();
    assert!(clip(&s, b.id.0).effect("gaussian_blur").is_none(), "one undo step");
    s.execute("edit.pasteAttributes", json!({"scaleTimes": false, "effects": false})).unwrap();
    let got = clip(&s, b.id.0);
    let kf: Vec<Tick> = got.effect("motion").unwrap().param("scale").unwrap().keyframes.iter().map(|k| k.time).collect();
    assert_eq!(kf, vec![got.source_in, got.source_in + (a_now.source_out() - a_now.source_in)]);
    assert!(got.effect("gaussian_blur").is_none(), "effects unticked");
    assert_eq!(f64_param(&got, "opacity", "opacity"), 40.0);
    // Remove Attributes: Motion back to defaults, effects gone, opacity kept when unticked
    s.execute("edit.pasteAttributes", json!({})).unwrap();
    s.execute("edit.removeAttributes", json!({"opacity": false})).unwrap();
    let got = clip(&s, b.id.0);
    assert_eq!(f64_param(&got, "motion", "rotation"), 0.0);
    assert_eq!(f64_param(&got, "motion", "scale"), 100.0);
    assert!(got.effect("motion").unwrap().param("scale").unwrap().keyframes.is_empty());
    assert_eq!(got.effect("motion").unwrap().param("position").unwrap().value.as_vec2().unwrap(), filmcraft_geom::Vec2::new(960.0, 540.0));
    assert!(got.effect("gaussian_blur").is_none());
    assert_eq!(f64_param(&got, "opacity", "opacity"), 40.0);
    // audio: volume pasted onto another audio clip
    let aud = s.active_sequence().unwrap().audio_tracks[0].items.clone();
    s.execute("timeline.select", json!({"clips": [aud[0].id.0]})).unwrap();
    s.execute("effects.setParam", json!({"clip": aud[0].id.0, "effect": "volume", "param": "level", "value": -3.0})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    select(&mut s, &[aud[0].id.0]);
    s.execute("edit.copy", json!({})).unwrap();
    select(&mut s, &[aud[3].id.0]);
    s.execute("edit.pasteAttributes", json!({})).unwrap();
    assert_eq!(f64_param(&clip(&s, aud[3].id.0), "volume", "level"), -3.0);
}

/// Two clips of V1, the first turned, scaled with keyframes and blended, copied; the second selected.
fn copied_look(s: &mut Session) -> (TrackItem, TrackItem) {
    let (a, b) = (v1(s)[0].id.0, v1(s)[2].id.0);
    for (effect, param, value) in [
        ("motion", "position", json!([100.0, 200.0])),
        ("motion", "rotation", json!(30.0)),
        ("opacity", "opacity", json!(40.0)),
        ("opacity", "blend", json!(2)),
    ] {
        s.execute("effects.setParam", json!({"clip": a, "effect": effect, "param": param, "value": value})).unwrap();
    }
    s.execute("masks.add", json!({"clip": a, "effect": "opacity", "shape": "ellipse"})).unwrap();
    let (seq, from) = (s.state.active_sequence.unwrap(), clip(s, a));
    let mut p = (*s.project).clone();
    let scale = p.sequence_mut(seq).unwrap().find_item_mut(ClipId(a)).unwrap().1.effect_mut("motion").unwrap().param_mut("scale").unwrap();
    scale.put_keyframe(from.source_in, filmcraft_project::ParamValue::Float(100.0));
    scale.put_keyframe(from.source_out(), filmcraft_project::ParamValue::Float(200.0));
    s.project = std::sync::Arc::new(p);
    select(s, &[a]);
    s.execute("edit.copy", json!({})).unwrap();
    select(s, &[b]);
    (clip(s, a), clip(s, b))
}

/// Motion and Opacity also take a list of their parameters: only those are pasted or removed.
#[test]
fn paste_and_remove_attributes_take_single_parameters() {
    let mut s = demo();
    let (a, b) = copied_look(&mut s);
    let only = |motion: serde_json::Value, opacity: serde_json::Value| json!({"motion": motion, "opacity": opacity, "effects": false});

    s.execute("edit.pasteAttributes", only(json!(["scale"]), json!(["blend"]))).unwrap();
    let got = clip(&s, b.id.0);
    let param = |it: &TrackItem, effect: &str, id: &str| it.effect(effect).unwrap().param(id).unwrap().clone();
    assert_eq!(param(&got, "motion", "scale").keyframes.len(), 2);
    assert_eq!(param(&got, "motion", "scale").keyframes[1].time, got.source_out(), "fitted to the clip");
    assert_eq!(param(&got, "opacity", "blend"), param(&a, "opacity", "blend"));
    for (effect, id) in [("motion", "position"), ("motion", "rotation"), ("opacity", "opacity")] {
        assert_eq!(param(&got, effect, id), param(&b, effect, id), "{effect} {id} left alone");
    }
    assert!(got.effect("opacity").unwrap().masks.is_empty(), "the masks were not asked for");

    s.execute("edit.pasteAttributes", only(json!(["position"]), json!(["masks"]))).unwrap();
    let got = clip(&s, b.id.0);
    assert_eq!(param(&got, "motion", "position"), param(&a, "motion", "position"));
    assert_eq!(got.effect("opacity").unwrap().masks.len(), 1);
    assert_eq!(f64_param(&got, "opacity", "opacity"), 100.0);

    s.execute("edit.removeAttributes", only(json!(["position"]), json!(["masks"]))).unwrap();
    let got = clip(&s, b.id.0);
    assert_eq!(param(&got, "motion", "position"), param(&b, "motion", "position"));
    assert_eq!(param(&got, "motion", "scale").keyframes.len(), 2, "scale was not asked for");
    assert!(got.effect("opacity").unwrap().masks.is_empty());

    let before = clip(&s, b.id.0);
    for id in ["edit.pasteAttributes", "edit.removeAttributes"] {
        let e = s.execute(id, only(json!(["postion"]), json!(false))).unwrap_err().to_string();
        assert!(e.contains("postion"), "names the parameter it does not know: {e}");
    }
    assert_eq!(clip(&s, b.id.0), before);
}

/// A clip's points and masks are in the pixels of its own picture, so the same spot of a picture of another size is
/// another number. Replace With Clip and Paste Attributes kept the numbers, and the picture, a mask or an effect jumped
/// to some other spot. Motion's Position is a place in the sequence and keeps its number.
#[test]
fn points_and_masks_keep_their_spot_on_a_picture_of_another_size() {
    use filmcraft_geom::Vec2;
    use filmcraft_project::{Mask, MaskPath, ParamValue};
    let mut s = demo();
    let cut = s.state.active_sequence.unwrap();
    s.execute("file.newSequence", json!({"width": 640, "height": 480})).unwrap();
    let small_cut = s.state.active_sequence;
    let small = ItemId(s.execute("file.newBarsAndTone", json!({})).unwrap()["item"].as_u64().unwrap());
    let small_layer = ItemId(s.execute("file.newAdjustmentLayer", json!({})).unwrap()["item"].as_u64().unwrap());
    s.state.active_sequence = Some(cut);
    let end = s.active_sequence().unwrap().duration();
    let [b, layer] = [(small, "V1"), (small_layer, "V2")]
        .map(|(i, t)| s.execute("timeline.place", json!({"item": i.0, "track": t, "time": end.0})).unwrap()["clips"][0].as_u64().unwrap());

    // on the large clip: an anchor that moves away from the centre, an effect's point and a mask
    let a = v1(&s)[0].clone();
    let (w, h) = s.project.source_size(a.item).unwrap();
    let (w, h) = (f64::from(w), f64::from(h));
    assert_ne!((w, h), (640.0, 480.0));
    s.execute("effects.apply", json!({"clips": [a.id.0], "effect": "transform"})).unwrap();
    let mut p = (*s.project).clone();
    let it = p.sequence_mut(cut).unwrap().find_item_mut(a.id).unwrap().1;
    let anchor = it.effect_mut("motion").unwrap().param_mut("anchor").unwrap();
    anchor.put_keyframe(a.source_in, ParamValue::Vec2(Vec2::new(w * 0.5, h * 0.5)));
    anchor.put_keyframe(a.source_out(), ParamValue::Vec2(Vec2::new(w * 0.25, h * 0.75)));
    it.effect_mut("transform").unwrap().param_mut("position").unwrap().value = ParamValue::Vec2(Vec2::new(w * 0.75, h * 0.25));
    it.effect_mut("opacity").unwrap().masks.push(Mask::new("Mask (1)", MaskPath::rect(w * 0.25, h * 0.25, w * 0.75, h)));
    s.project = std::sync::Arc::new(p);
    let position = a.effect("motion").unwrap().param("position").unwrap().clone();

    // where they are in the picture they are measured in, in shares of its width and height; a mask's feather goes with
    // its area. The effects of an adjustment layer work on the sequence's picture, only the anchor is in the layer's own.
    let spots = |s: &Session, id: u64| -> Vec<f64> {
        let it = clip(s, id);
        let own = s.project.source_size(it.item).unwrap();
        let settings = &s.active_sequence().unwrap().settings;
        let worked_on = if it.item == small_layer { (settings.width, settings.height) } else { own };
        let share = |p: Vec2, (w, h): (u32, u32)| [p.x / f64::from(w), p.y / f64::from(h)];
        let anchor = &it.effect("motion").unwrap().param("anchor").unwrap().keyframes;
        let mask = &it.effect("opacity").unwrap().masks[0];
        let mut points = vec![it.effect("transform").unwrap().param("position").unwrap().value.as_vec2().unwrap()];
        points.extend(mask.path_at(Tick::ZERO).vertices.iter().map(|v| v.p));
        let points = anchor.iter().flat_map(|k| share(k.value.as_vec2().unwrap(), own)).chain(points.iter().flat_map(|p| share(*p, worked_on)));
        points.chain([mask.feather.f64_at(Tick::ZERO) / (f64::from(worked_on.0) * f64::from(worked_on.1)).sqrt()]).collect()
    };
    let before = spots(&s, a.id.0);
    let same = |s: &Session, id: u64| spots(s, id).iter().zip(&before).all(|(x, y)| (x - y).abs() < 1e-9);

    select(&mut s, &[a.id.0]);
    s.execute("edit.copy", json!({})).unwrap();
    // before it is pasted, its media is replaced by one of another size: what was copied is in the pixels of the old one
    let resize = |s: &mut Session, by: f64| {
        let media = std::sync::Arc::make_mut(&mut s.project).item_mut(a.item).unwrap().as_media_mut().unwrap();
        let video = media.info.video.as_mut().unwrap();
        (video.width, video.height) = ((w * by) as u32, (h * by) as u32);
    };
    resize(&mut s, 2.0);
    for to in [b, layer] {
        select(&mut s, &[to]);
        s.execute("edit.pasteAttributes", json!({})).unwrap();
        assert!(same(&s, to), "Paste Attributes: {:?}, was {before:?}", spots(&s, to));
        assert_eq!(clip(&s, to).effect("motion").unwrap().param("position").unwrap(), &position);
    }
    resize(&mut s, 1.0);

    // an adjustment layer copied in a sequence of another size
    select(&mut s, &[layer]);
    s.execute("edit.copy", json!({})).unwrap();
    s.state.active_sequence = small_cut;
    let c = s.execute("timeline.place", json!({"item": small.0, "track": "V1", "time": 0})).unwrap()["clips"][0].as_u64().unwrap();
    select(&mut s, &[c]);
    s.execute("edit.pasteAttributes", json!({})).unwrap();
    assert!(same(&s, c), "Paste Attributes from a layer: {:?}, was {before:?}", spots(&s, c));
    s.state.active_sequence = Some(cut);

    s.execute("clip.replaceFromBin", json!({"clips": [a.id.0], "item": small.0})).unwrap();
    assert!(same(&s, a.id.0), "Replace With Clip: {:?}, was {before:?}", spots(&s, a.id.0));
    assert_eq!(clip(&s, a.id.0).effect("motion").unwrap().param("position").unwrap(), &position);
}

/// A paste onto several clips is one undo step, and one redo brings all of it back.
#[test]
fn paste_attributes_onto_several_clips_is_one_undo_step() {
    let mut s = demo();
    copied_look(&mut s);
    let targets = [v1(&s)[1].id.0, v1(&s)[2].id.0];
    select(&mut s, &targets);
    let clips = |s: &Session| targets.map(|c| clip(s, c));
    let before = clips(&s);
    s.execute("edit.pasteAttributes", json!({"motion": ["rotation"], "opacity": ["masks"], "effects": false})).unwrap();
    let pasted = clips(&s);
    for it in &pasted {
        assert_eq!((f64_param(it, "motion", "rotation"), it.effect("opacity").unwrap().masks.len()), (30.0, 1));
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clips(&s), before, "one undo takes it off every clip");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(clips(&s), pasted, "one redo puts it back on every clip");
}

/// The label and the markers of the copied clip are pasted only when asked for.
#[test]
fn paste_attributes_takes_the_label_and_markers_when_asked() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[2].id.0);
    select(&mut s, &[a]);
    s.execute("edit.label.rose", json!({})).unwrap();
    let (seq, from) = (s.state.active_sequence.unwrap(), clip(&s, a));
    let mut p = (*s.project).clone();
    let id = filmcraft_project::MarkerId(p.alloc_id());
    p.sequence_mut(seq).unwrap().find_item_mut(ClipId(a)).unwrap().1.markers.push(filmcraft_project::Marker {
        url: String::new(),
        author: String::new(),
        custom_color: None,
        id,
        start: from.source_in + Tick(TICKS_PER_SECOND),
        duration: Tick(0),
        name: "Beat".into(),
        comment: String::new(),
        kind: Default::default(),
        color: Label::Rose,
    });
    s.project = std::sync::Arc::new(p);
    s.execute("edit.copy", json!({})).unwrap();
    select(&mut s, &[b]);
    let before = clip(&s, b);
    s.execute("edit.pasteAttributes", json!({})).unwrap();
    assert_eq!((clip(&s, b).label, clip(&s, b).markers.len()), (before.label, 0), "off unless asked");
    for _ in 0..2 {
        s.execute("edit.pasteAttributes", json!({"label": true, "markers": true, "effects": false, "scaleTimes": false})).unwrap();
        let got = clip(&s, b);
        assert_eq!(got.label, Label::Rose);
        assert_eq!(got.markers.len(), 1, "pasting again does not double them");
        assert_eq!(got.markers[0].start, got.source_in + Tick(TICKS_PER_SECOND), "at the same distance from the clip's start");
        assert_ne!(got.markers[0].id, id, "a marker of its own");
    }
    s.execute("edit.removeAttributes", json!({})).unwrap();
    assert_eq!(clip(&s, b).markers.len(), 1, "off unless asked");
    s.execute("edit.removeAttributes", json!({"markers": true})).unwrap();
    assert!(clip(&s, b).markers.is_empty());
}

/// Markers at one place that differ in anything are all pasted, and a second paste adds none of them again.
#[test]
fn paste_attributes_keeps_markers_that_share_a_name_and_a_time() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[2].id.0);
    let (seq, from) = (s.state.active_sequence.unwrap(), clip(&s, a));
    let mut p = (*s.project).clone();
    for comment in ["first take", "second take"] {
        let id = filmcraft_project::MarkerId(p.alloc_id());
        p.sequence_mut(seq).unwrap().find_item_mut(ClipId(a)).unwrap().1.markers.push(filmcraft_project::Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id,
            start: from.source_in,
            duration: Tick(0),
            name: String::new(),
            comment: comment.into(),
            kind: Default::default(),
            color: Label::Rose,
        });
    }
    s.project = std::sync::Arc::new(p);
    select(&mut s, &[a]);
    s.execute("edit.copy", json!({})).unwrap();
    select(&mut s, &[b]);
    for _ in 0..2 {
        s.execute("edit.pasteAttributes", json!({"markers": true, "effects": false})).unwrap();
        let comments: Vec<String> = clip(&s, b).markers.iter().map(|m| m.comment.clone()).collect();
        assert_eq!(comments, ["first take", "second take"]);
    }
}

/// The attributes chosen for a copied clip last until the next copy or cut.
#[test]
fn a_copy_forgets_the_attributes_chosen_for_the_last_one() {
    let mut s = demo();
    let (a, b) = (v1(&s)[0].id.0, v1(&s)[2].id.0);
    for id in ["edit.copy", "edit.cut"] {
        select(&mut s, &[a]);
        s.execute("edit.copy", json!({})).unwrap();
        s.state.attribute_choice = Some(json!({"motion": ["scale"]}));
        select(&mut s, &[b]);
        s.execute("edit.pasteAttributes", json!({"motion": ["scale"]})).unwrap();
        assert!(s.state.attribute_choice.is_some(), "a paste keeps it");
        select(&mut s, &[a]);
        s.execute(id, json!({})).unwrap();
        assert_eq!(s.state.attribute_choice, None, "{id}");
    }
}

#[test]
fn remove_unused_and_consolidate_duplicates() {
    let mut s = demo();
    let n = s.project.items.len();
    let bars = item_named(&s, "Bars and Tone");
    let r = s.execute("edit.removeUnused", json!({})).unwrap();
    let removed: Vec<u64> = r["removed"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(removed.contains(&bars.0));
    assert_eq!(removed.len(), 3, "bars, leader and colour matte: {r}");
    assert!(s.project.items.values().filter(|i| matches!(i.kind, ItemKind::Sequence(_))).count() == 2, "sequences are kept");
    assert_eq!(s.project.items.len(), n - 3);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items.len(), n);
    // a subclip of an unused clip keeps its parent; removing an unused subclip too
    // duplicates: Duplicate makes a copy of the same media; use it on the timeline then consolidate
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let dup = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    s.execute("timeline.place", json!({"item": dup.0, "track": "V3", "audioTrack": "A3", "seconds": 1.0})).unwrap();
    let r = s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert_eq!(r["removed"], json!([dup.0]));
    assert!(s.project.item(dup).is_none());
    let q = s.active_sequence().unwrap();
    assert!(q.all_tracks().flat_map(|t| t.items.iter()).all(|i| i.item != dup), "clips now use the kept item");
    assert_eq!(q.video_tracks[2].items[0].item, ocean);
    assert_eq!(s.execute("edit.consolidateDuplicates", json!({})).unwrap()["removed"], json!([]));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(dup).is_some());
}

#[test]
fn consolidate_duplicates_preserves_distinct_start_and_drop_frame_timecodes() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Duplicate timecode"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Edit", "fps": 29.97, "video": 1, "audio": 1})).unwrap();
    let make_offline = |s: &mut Session, timecode: Option<&str>| {
        let r = s.execute("file.newOfflineFile", json!({"fileName": "Timecode.mov", "seconds": 1, "audio": false, "timecode": timecode})).unwrap();
        ItemId(r["item"].as_u64().unwrap())
    };
    let original = make_offline(&mut s, None);
    let duplicate = |s: &mut Session| {
        s.execute("project.select", json!({"items": [original.0]})).unwrap();
        ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap())
    };
    let zero = duplicate(&mut s);
    s.execute("clip.modifyTimecode", json!({"item": zero.0, "frame": 0})).unwrap();
    let drop = make_offline(&mut s, Some("00;00;00;00"));
    let shifted = duplicate(&mut s);
    s.execute("clip.modifyTimecode", json!({"item": shifted.0, "frame": 1800})).unwrap();
    let matching = duplicate(&mut s);
    s.execute("clip.modifyTimecode", json!({"item": matching.0, "frame": 1800, "tapeName": "Another reel"})).unwrap();

    let place = |s: &mut Session, item: ItemId, seconds: f64| {
        s.execute("timeline.place", json!({"item": item.0, "track": "V1", "seconds": seconds})).unwrap()["clips"][0].as_u64().unwrap()
    };
    let shifted_clip = place(&mut s, shifted, 0.0);
    let matching_clip = place(&mut s, matching, 2.0);
    let timing = |s: &Session, item| {
        let info = &s.project.item(item).unwrap().as_media().unwrap().info;
        (info.start_timecode, info.drop_frame_timecode)
    };
    let distinct = [(original, (None, false)), (zero, (Some(0), false)), (drop, (Some(0), true)), (shifted, (Some(1800), false))];
    for (item, expected) in distinct {
        assert_eq!(timing(&s, item), expected);
    }
    assert_eq!(timing(&s, matching), timing(&s, shifted));
    let undo_count = s.history.undo.len();

    let consolidated = s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert_eq!(consolidated["removed"], json!([matching.0]));
    assert_eq!(consolidated["kept"], json!([shifted.0]), "the oldest matching item survives");
    assert!(s.project.item(matching).is_none());
    for (item, expected) in distinct {
        assert_eq!(timing(&s, item), expected);
    }
    assert_eq!(clip(&s, shifted_clip).item, shifted);
    assert_eq!(clip(&s, matching_clip).item, shifted);
    assert_eq!(s.history.undo.len(), undo_count + 1);

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(timing(&s, matching), (Some(1800), false));
    assert_eq!(clip(&s, shifted_clip).item, shifted);
    assert_eq!(clip(&s, matching_clip).item, matching);
}

#[test]
fn script_take_sources_survive_remove_unused_and_duplicate_consolidation() {
    let mut s = demo();
    let bars = item_named(&s, "Bars and Tone");
    let script = ItemId(s.execute("script.importText", json!({"name":"Coverage","text":"Line"})).unwrap()["item"].as_u64().unwrap());
    let line = s.project.item(script).unwrap().as_script().unwrap().lines[0].id.0;
    s.execute("script.addTake", json!({"item":script.0,"source":bars.0,"startLine":line,"endLine":line})).unwrap();

    s.execute("edit.removeUnused", json!({})).unwrap();
    assert!(s.project.item(bars).is_some(), "a clip used only by Script is still in use");

    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("project.select", json!({"items":[ocean.0]})).unwrap();
    let duplicate = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    let added = s.execute("script.addTake", json!({"item":script.0,"source":duplicate.0,"startLine":line,"endLine":line})).unwrap();
    let take_id = filmcraft_project::ScriptTakeId(added["take"].as_u64().unwrap());

    s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert!(s.project.item(duplicate).is_none());
    assert_eq!(s.project.item(script).unwrap().as_script().unwrap().take(take_id).unwrap().source, Some(ocean));
}

#[test]
fn clearing_a_subclip_parent_unbinds_script_takes_that_use_the_subclip() {
    let mut s = demo();
    let parent = item_named(&s, "Bars and Tone");
    let subclip = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Bars excerpt",
        Label::Blue,
        ItemKind::Subclip { parent, range: filmcraft_time::TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), restrict_trims: true },
        None,
    );
    let script = ItemId(s.execute("script.importText", json!({"name":"Coverage","text":"Line"})).unwrap()["item"].as_u64().unwrap());
    let line = s.project.item(script).unwrap().as_script().unwrap().lines[0].id.0;
    let added = s.execute("script.addTake", json!({"item":script.0,"source":subclip.0,"startLine":line,"endLine":line})).unwrap();
    let take = filmcraft_project::ScriptTakeId(added["take"].as_u64().unwrap());
    s.execute("script.addMark", json!({"item":script.0,"take":take.0,"line":line,"sourceTime":0})).unwrap();

    s.execute("project.select", json!({"items":[parent.0]})).unwrap();
    s.execute("project.delete", json!({})).unwrap();
    assert!(s.project.item(parent).is_none());
    let after_delete = s.project.item(script).unwrap().as_script().unwrap().take(take).unwrap();
    assert_eq!(after_delete.source, None);
    assert_eq!(after_delete.source_name, "Bars excerpt");
    assert_eq!(after_delete.marks.len(), 1);
    assert!(s.project.item(subclip).is_some());
    assert!(s.execute("script.addTake", json!({"item":script.0,"source":subclip.0,"startLine":line,"endLine":line})).is_err());
    let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
    let reopened_take = reopened.project.item(script).unwrap().as_script().unwrap().take(take).unwrap();
    assert_eq!(reopened_take.source, None);
    assert_eq!(reopened_take.marks.len(), 1);

    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(parent).is_some());
    assert_eq!(s.project.item(script).unwrap().as_script().unwrap().take(take).unwrap().source, Some(subclip));
}

#[test]
fn duplicate_lands_in_the_bin_of_its_source() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    let sequence = s.state.active_sequence.unwrap();
    let in_root = |s: &Session, id: ItemId| s.project.root.parent_of(id) == Some(s.project.root.id);

    // a root-level item still duplicates into the root
    s.execute("project.moveToBin", json!({"items": [ocean.0], "bin": null})).unwrap();
    assert!(in_root(&s, ocean));
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let copy = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    assert!(in_root(&s, copy), "a root-level item's copy stays in the root");

    // a sequence inside a folder is duplicated into that folder, not the root
    let bin = filmcraft_project::BinId(s.execute("file.newBin", json!({"name": "Cuts"})).unwrap()["bin"].as_u64().unwrap());
    s.execute("project.moveToBin", json!({"items": [sequence.0, ocean.0], "bin": bin.0})).unwrap();
    assert_eq!(s.project.root.parent_of(sequence), Some(bin));
    s.execute("project.select", json!({"items": [sequence.0, ocean.0]})).unwrap();
    let r = s.execute("edit.duplicate", json!({})).unwrap();
    let copies: Vec<ItemId> = r["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect();
    assert_eq!(copies.len(), 2);
    for c in &copies {
        assert_eq!(s.project.root.parent_of(*c), Some(bin), "the copy sits beside its source");
    }

    // one undo step removes the copies; they leave the folder with it
    s.execute("edit.undo", json!({})).unwrap();
    assert!(copies.iter().all(|c| s.project.item(*c).is_none() && s.project.root.parent_of(*c).is_none()));
}

#[test]
fn duplicate_copies_an_items_metadata_and_split_marks_but_not_its_freeform_card() {
    use crate::project_panel::{ARRANGEMENT_PREFIX, FREEFORM_POS, FREEFORM_STACK, is_freeform_key};
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("metadata.set", json!({"item": ocean.0, "fields": {"Tape Name": "A001", "Scene": "12", "Take": "3", "Lens": "35mm"}})).unwrap();
    s.execute("edit.label", json!({"items": [ocean.0], "label": "#12ABCD"})).unwrap();
    let source = std::sync::Arc::make_mut(&mut s.project).item_mut(ocean).unwrap();
    source.metadata.insert(crate::keyboard::POSTER_FRAME_KEY.into(), TICKS_PER_SECOND.to_string());
    source.metadata.insert(FREEFORM_POS.into(), "40,40".into());
    source.metadata.insert(FREEFORM_STACK.into(), ocean.0.to_string());
    source.metadata.insert(format!("{ARRANGEMENT_PREFIX}Selects"), "80,80".into());
    source.split.audio_in = Some(Tick(TICKS_PER_SECOND));
    let before = source.clone();

    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let copy = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    let dup = s.project.item(copy).unwrap().clone();
    assert_eq!(s.project.item(ocean), Some(&before), "the source is untouched");

    let mut logged = before.metadata.clone();
    logged.retain(|k, _| !is_freeform_key(k));
    assert!(logged.len() < before.metadata.len(), "the source has a Freeform card");
    assert_eq!(dup.metadata, logged, "log, custom and poster frame fields go with the copy; its Freeform card is its own");
    assert!(!dup.split.is_empty() && dup.split == before.split, "split marks go with the copy");
    assert_ne!(dup.id, before.id);
    assert!(dup.created > before.created, "the copy is created after its source");
    assert_eq!(dup.name, format!("{} Copy", before.name));
    // whatever else an item carries (label, colour, content, a field added later) goes with the copy too
    let unchanged =
        filmcraft_project::ProjectItem { id: before.id, created: before.created, name: before.name.clone(), metadata: before.metadata.clone(), ..dup };
    assert_eq!(unchanged, before, "the copy differs from its source only in its id, creation order, name and Freeform card");

    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(copy).is_none(), "one undo step removes the copy");
    assert_eq!(s.project.item(ocean), Some(&before));
}

#[test]
fn a_duplicates_edl_events_carry_its_tape_name_as_their_reel() {
    let mut s = demo();
    let r = s.execute("file.newOfflineFile", json!({"fileName": "A001_C003.mov", "tapeName": "A001", "seconds": 4.0, "audio": false})).unwrap();
    let source = ItemId(r["item"].as_u64().unwrap());
    s.execute("project.select", json!({"items": [source.0]})).unwrap();
    let copy = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    // an EDL holds one video track, so the copy gets a sequence of its own
    s.execute("file.newSequenceFromClip", json!({"items": [copy.0]})).unwrap();
    let dir = tmp_dir("duplicate-edl-reel");
    let path = dir.join("cut.edl");
    s.execute("file.exportEdl", json!({"path": path.to_string_lossy()})).unwrap();
    let edl = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    // the reel is the second word of the event line above the copy's clip name comment
    let lines: Vec<&str> = edl.lines().collect();
    let name = &s.project.item(copy).unwrap().name;
    let comment = lines.iter().position(|l| l.ends_with(&format!("FROM CLIP NAME: {name}"))).unwrap_or_else(|| panic!("no event of the copy:\n{edl}"));
    let event = lines[..comment].iter().rev().find(|l| l.split_whitespace().next().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))).unwrap();
    let tape = &s.project.item(source).unwrap().metadata["Tape Name"];
    assert_eq!(event.split_whitespace().nth(1), Some(tape.as_str()), "the copy's reel is its source's Tape Name:\n{edl}");
}

#[test]
fn a_selection_left_from_a_closed_sequence_copy_never_clears_a_clip_from_the_original() {
    // both copy the active sequence into a new item and leave the copy open
    let duplicate = |s: &mut Session| {
        s.execute("project.select", json!({"items": [s.state.active_sequence.unwrap().0]})).unwrap();
        let copy = s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap();
        s.execute("sequence.open", json!({"item": copy})).unwrap();
        ItemId(copy)
    };
    let simplify = |s: &mut Session| ItemId(s.execute("sequence.simplify", json!({})).unwrap()["sequence"].as_u64().unwrap());
    for (name, make_copy) in [("Duplicate", &duplicate as &dyn Fn(&mut Session) -> ItemId), ("Simplify Sequence", &simplify)] {
        let mut s = demo();
        let original = s.state.active_sequence.unwrap();
        let copy = make_copy(&mut s);
        assert_eq!(s.state.active_sequence, Some(copy), "{name}: the copy is open");
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.state.selection = vec![clip];
        s.execute("sequence.close", json!({"item": copy.0})).unwrap();
        assert_eq!(s.state.active_sequence, Some(original), "{name}: closing the copy goes back to the original");

        let before = s.project.sequence(original).unwrap().clone();
        let _ = s.execute("edit.clear", json!({}));
        assert_eq!(s.project.sequence(original), Some(&before), "{name}: Clear acted on the original through a clip of the copy");
    }
}

#[test]
fn consolidate_keeps_counting_leaders_with_distinct_source_rates() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Leader rates"})).unwrap();
    s.execute("file.newSequence", json!({"name": "24 fps", "fps": 24, "video": 1, "audio": 1})).unwrap();
    let leader_24 = ItemId(s.execute("file.newCountingLeader", json!({"seconds": 3})).unwrap()["item"].as_u64().unwrap());
    s.execute("file.newSequence", json!({"name": "60 fps", "fps": 60, "video": 1, "audio": 1})).unwrap();
    let leader_60 = ItemId(s.execute("file.newCountingLeader", json!({"seconds": 3})).unwrap()["item"].as_u64().unwrap());
    assert_ne!(leader_24, leader_60);
    s.execute("timeline.place", json!({"item": leader_60.0, "track": "V1", "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let before = s.media.full_res_source(&s.project, leader_60, &*s.services).unwrap().audio(0, 2_010, 48_000).unwrap();
    assert!(before.channels.iter().all(|channel| channel[800..].iter().all(|sample| *sample == 0.0)));

    let result = s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert_eq!(result["removed"], json!([]), "leaders with different source rates are not duplicates");
    assert!(s.project.item(leader_60).is_some());
    let sequence = s.active_sequence().unwrap();
    assert_eq!(sequence.audio_tracks[0].items[0].item, leader_60);
    let after = s.media.full_res_source(&s.project, leader_60, &*s.services).unwrap().audio(0, 2_010, 48_000).unwrap();
    assert_eq!(after.channels, before.channels);

    s.execute("project.select", json!({"items": [leader_60.0]})).unwrap();
    let duplicate = ItemId(s.execute("edit.duplicate", json!({})).unwrap()["items"][0].as_u64().unwrap());
    let result = s.execute("edit.consolidateDuplicates", json!({})).unwrap();
    assert_eq!(result["removed"], json!([duplicate.0]), "equal-rate copies should still consolidate");
}

#[test]
fn new_sequence_from_clip_bin_from_selection_and_offline_file() {
    let mut s = demo();
    assert!(s.execute("file.newSequenceFromClip", json!({})).is_err(), "nothing selected in the Project panel");
    let a = item_named(&s, "Desert_Dunes.mp4");
    let b = item_named(&s, "Misty_Forest.mp4");
    s.execute("project.select", json!({"items": [a.0, b.0]})).unwrap();
    let undo0 = s.history.undo.len();
    let r = s.execute("file.newSequenceFromClip", json!({})).unwrap();
    let seq = ItemId(r["sequence"].as_u64().unwrap());
    assert_eq!(s.state.active_sequence, Some(seq));
    assert_eq!(s.project.item(seq).unwrap().name, "Desert_Dunes.mp4");
    let q = s.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 2, "both clips, one after the other");
    assert_eq!(q.video_tracks[0].items[1].start, q.video_tracks[0].items[0].end());
    assert_eq!(q.audio_tracks[0].items.len(), 2);
    assert_eq!(s.history.undo.len(), undo0 + 1, "one undo step");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(seq).is_none());
    // Bin From Selection
    s.execute("project.select", json!({"items": [a.0, b.0]})).unwrap();
    let r = s.execute("file.newBinFromSelection", json!({})).unwrap();
    let bin = filmcraft_project::BinId(r["bin"].as_u64().unwrap());
    let found = s.project.root.find_bin(bin).unwrap();
    assert_eq!(found.name, "Bin 01");
    assert_eq!(s.project.root.parent_of(a), Some(bin));
    assert_eq!(s.project.root.parent_of(b), Some(bin));
    // Offline File
    let r = s
        .execute("file.newOfflineFile", json!({"fileName": "A001C003.mov", "tapeName": "A001", "timecode": "01:00:00:00", "seconds": 4.0, "audio": false}))
        .unwrap();
    let it = s.project.item(ItemId(r["item"].as_u64().unwrap())).unwrap();
    let m = it.as_media().unwrap();
    assert!(m.offline && !m.info.has_audio() && m.info.video.is_some());
    assert_eq!(m.info.duration, s.sequence_rate().snap_nearest(Tick(4 * TICKS_PER_SECOND)));
    assert_eq!(m.info.start_timecode, Some(3600 * 24));
    assert_eq!(it.metadata["Tape Name"], "A001");
    assert!(s.execute("file.newOfflineFile", json!({"video": false, "audio": false})).is_err());
}

#[test]
fn close_project_and_save_all() {
    let mut s = demo();
    assert!(s.execute("file.saveAll", json!({})).is_err(), "never saved: use Save As");
    let dir = tmp_dir("close-project");
    let path = dir.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("project.select", json!({"items": [item_named(&s, "Ocean_Sunset.mp4").0]})).unwrap();
    s.execute("edit.label.rose", json!({})).unwrap();
    assert!(s.is_dirty());
    s.execute("file.saveAll", json!({})).unwrap();
    assert!(!s.is_dirty());
    s.execute("edit.label.tan", json!({})).unwrap();
    assert!(s.execute("file.closeProject", json!({})).is_err(), "unsaved changes");
    s.execute("file.closeProject", json!({"force": true})).unwrap();
    assert!(s.project.items.is_empty() && s.path.is_none() && s.state.active_sequence.is_none());
    assert!(!s.history.can_undo());
}

#[test]
fn make_and_edit_subclips() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    let r24 = filmcraft_time::FrameRate::FPS_23_976;
    s.execute("source.open", json!({"item": ocean.0})).unwrap();
    s.execute("project.setMarks", json!({"item": ocean.0, "in": r24.tick_of(24).0, "out": r24.tick_of(71).0})).unwrap();
    let r = s.execute("clip.makeSubclip", json!({})).unwrap();
    let sub = ItemId(r["item"].as_u64().unwrap());
    let it = s.project.item(sub).unwrap();
    assert_eq!(it.name, "Ocean_Sunset.mp4.Subclip");
    let ItemKind::Subclip { parent, range, restrict_trims } = it.kind.clone() else { panic!() };
    assert_eq!((parent, range.start, range.end(), restrict_trims), (ocean, r24.tick_of(24), r24.tick_of(72), true));
    assert_eq!(s.project.root.parent_of(sub), s.project.root.parent_of(ocean), "made in the parent's bin");
    // edit it in: the clip shows the subclip's media
    s.execute("source.open", json!({"item": sub.0})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    let r = s.execute("source.overwrite", json!({})).unwrap();
    let c = clip(&s, r["clips"][0].as_u64().unwrap());
    assert_eq!((c.source_in, c.duration), (r24.tick_of(24), r24.tick_of(48)));
    assert_eq!(crate::media_duration(&s.project, &s.media, sub), Some(r24.tick_of(72)), "trims stop at the subclip's end");
    // Edit Subclip: new range, then no restriction
    s.execute("project.select", json!({"items": [sub.0]})).unwrap();
    s.execute("clip.editSubclip", json!({"startFrame": 10, "endFrame": 20, "restrictTrims": false})).unwrap();
    let ItemKind::Subclip { range, restrict_trims, .. } = s.project.item(sub).unwrap().kind.clone() else { panic!() };
    assert_eq!((range.start, range.end(), restrict_trims), (r24.tick_of(10), r24.tick_of(20), false));
    assert_eq!(crate::media_duration(&s.project, &s.media, sub), crate::media_duration(&s.project, &s.media, ocean));
    assert!(s.execute("clip.editSubclip", json!({"startFrame": 20, "endFrame": 10})).is_err());
    s.execute("clip.editSubclip", json!({"convertToMaster": true})).unwrap();
    assert!(s.project.item(sub).unwrap().as_media().is_some(), "now a master clip of the same media");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(matches!(s.project.item(sub).unwrap().kind, ItemKind::Subclip { .. }));
    // from a timeline clip (nothing in the Source monitor)
    s.state.source_item = None;
    s.state.project_selection.clear();
    let tl = v1(&s)[1].clone();
    select(&mut s, &[tl.id.0]);
    let r = s.execute("clip.makeSubclip", json!({"name": "Shot 2", "restrictTrims": false})).unwrap();
    let ItemKind::Subclip { parent, range, .. } = s.project.item(ItemId(r["item"].as_u64().unwrap())).unwrap().kind.clone() else { panic!() };
    assert_eq!((parent, range.start, range.end()), (tl.item, tl.source_in, tl.source_out()));
}

/// Convert to Master on a subclip of a subclip turns it into a master clip of the media its chain
/// ends in: the same frames, picture and marks as converting where the chain starts.
#[test]
fn converting_a_subclip_of_a_subclip_to_master_gives_a_master_clip_of_its_media() {
    let (mut s, media, _direct, nested) = crate::media_test_util::subclip_chain(10, 90);
    let range = match s.project.item(nested).unwrap().kind.clone() {
        ItemKind::Subclip { range, .. } => range,
        _ => panic!("the fixture makes a subclip"),
    };
    s.execute("clip.editSubclip", json!({"item": nested.0, "convertToMaster": true})).unwrap();
    let it = s.project.item(nested).unwrap();
    let m = it.as_media().expect("now a master clip of the media the chain ends in");
    let fd = s.project.item_rate(media).frame_duration();
    assert_eq!((m.mark_in, m.mark_out), (Some(range.start), Some(range.end() - fd)));
    assert_eq!(m.frame_rate(), s.project.item_rate(media), "the media's own frames");
    assert_eq!(s.project.source_size(nested), s.project.source_size(media), "the media's own picture");
}

#[test]
fn modify_audio_channels_and_breakout_to_mono() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let r = s.execute("clip.audioChannels", json!({"format": "mono"})).unwrap();
    assert_eq!(r["items"][0]["clips"], json!([[0], [1]]));
    let map = s.project.item(ocean).unwrap().as_media().unwrap().interpret.audio_channels.clone().unwrap();
    assert_eq!(map.format, AudioChannels::Mono);
    // editing it in makes one mono clip per channel on A1 and A2
    s.execute("sequence.addTracks", json!({"video": 0, "audio": 1})).unwrap();
    let r = s.execute("timeline.place", json!({"item": ocean.0, "track": "V3", "audioTrack": "A3", "seconds": 40.0})).unwrap();
    let ids: Vec<u64> = r["clips"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let q = s.active_sequence().unwrap();
    let a3 = q.audio_tracks[2].items.iter().find(|i| ids.contains(&i.id.0)).unwrap();
    let a4 = q.audio_tracks[3].items.iter().find(|i| ids.contains(&i.id.0)).unwrap();
    assert_eq!((a3.source_channels.clone(), a4.source_channels.clone()), (vec![0], vec![1]));
    assert_eq!(a3.link, a4.link);
    // bad channel lists are refused; custom map with two channels in one clip
    assert!(s.execute("clip.audioChannels", json!({"format": "stereo", "clips": [[0, 5]]})).is_err());
    s.execute("clip.audioChannels", json!({"format": "stereo", "clips": [[1, 0]]})).unwrap();
    assert_eq!(s.project.item(ocean).unwrap().as_media().unwrap().interpret.audio_channels.as_ref().unwrap().clips, vec![vec![1, 0]]);
    s.execute("clip.audioChannels", json!({"format": "stereo"})).unwrap();
    assert!(s.project.item(ocean).unwrap().as_media().unwrap().interpret.audio_channels.is_none(), "plain stereo is the default");
    // timeline clips: pick the channel a clip plays
    s.state.project_selection.clear();
    let a1 = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    s.state.selection = vec![a1];
    s.execute("clip.audioChannels", json!({"channels": [1]})).unwrap();
    assert_eq!(clip(&s, a1.0).source_channels, vec![1]);
    // Breakout to Mono
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let r = s.execute("clip.breakoutToMono", json!({})).unwrap();
    let made: Vec<ItemId> = r["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect();
    assert_eq!(made.len(), 2);
    let names: Vec<&str> = made.iter().map(|i| s.project.item(*i).unwrap().name.as_str()).collect();
    assert_eq!(names, ["Ocean_Sunset.mp4 Left", "Ocean_Sunset.mp4 Right"]);
    let right = s.project.item(made[1]).unwrap().as_media().unwrap().interpret.audio_channels.clone().unwrap();
    assert_eq!(right.clips, vec![vec![1]]);
    s.state.project_selection = vec![item_named(&s, "Bars and Tone")];
    s.project = std::sync::Arc::new({
        let mut p = (*s.project).clone();
        if let Some(m) = p.item_mut(item_named(&s, "Bars and Tone")).and_then(|i| i.as_media_mut()) {
            m.info.audio_streams.clear();
        }
        p
    });
    assert!(s.execute("clip.breakoutToMono", json!({})).is_err(), "no audio");
}

/// #1845: with no project item selected, a `channels`-less call (a stray `format` included)
/// used to fall into the timeline-clip branch anyway and reset `source_channels` to `[]` via
/// `unwrap_or_default()`, instead of being rejected. The map set by the previous `channels` call
/// must survive a later `format`-only call under the same (empty) project selection.
#[test]
fn audio_channels_rejects_a_channel_less_call_with_no_item_selected() {
    let mut s = demo();
    s.state.project_selection.clear();
    let a1 = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
    s.state.selection = vec![a1];
    s.execute("clip.audioChannels", json!({"channels": [1]})).unwrap();
    assert_eq!(clip(&s, a1.0).source_channels, vec![1]);
    assert!(s.execute("clip.audioChannels", json!({"format": null})).is_err(), "nothing to do: no item selected and no `channels`");
    assert_eq!(clip(&s, a1.0).source_channels, vec![1], "the existing map must survive a rejected call");
    assert!(s.execute("clip.audioChannels", json!({})).is_err(), "same with no params at all");
    assert_eq!(clip(&s, a1.0).source_channels, vec![1]);
}

#[test]
fn modify_timecode_and_reset() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    let r = s.execute("clip.modifyTimecode", json!({"timecode": "01:00:00:00", "tapeName": "Reel 1"})).unwrap();
    let m = s.project.item(ocean).unwrap();
    let rate = m.as_media().unwrap().frame_rate();
    assert_eq!(r["startTimecode"], 3600 * rate.timecode_base());
    assert_eq!(m.metadata["Tape Name"], "Reel 1");
    s.execute("clip.modifyTimecode", json!({"reset": true})).unwrap();
    assert_eq!(s.project.item(ocean).unwrap().as_media().unwrap().info.start_timecode, None);
    assert!(s.execute("clip.modifyTimecode", json!({})).is_err());
}

#[test]
fn frame_hold_options_add_frame_hold_and_hold_segment() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let c = v1(&s)[1].clone();
    select(&mut s, &[c.id.0]);
    // Hold on In point
    s.execute("clip.frameHoldOptions", json!({"holdOn": "in"})).unwrap();
    assert_eq!(clip(&s, c.id.0).frame_hold, Some(c.source_in));
    // Out point / playhead / source timecode / sequence time
    s.execute("clip.frameHoldOptions", json!({"holdOn": "out", "holdFilters": true})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!(got.frame_hold, Some(rate.snap(c.source_out() - Tick(1))));
    assert!(got.hold_filters);
    s.execute("playhead.set", json!({"time": (c.start + rate.tick_of(10)).0})).unwrap();
    s.execute("clip.frameHoldOptions", json!({"holdOn": "playhead"})).unwrap();
    assert_eq!(clip(&s, c.id.0).frame_hold, Some(rate.snap(c.source_in + rate.tick_of(10))));
    s.execute("clip.frameHoldOptions", json!({"holdOn": "sourceTimecode", "timecode": "00:00:03:00"})).unwrap();
    assert_eq!(clip(&s, c.id.0).frame_hold, Some(rate.tick_of(72)));
    s.execute("clip.frameHoldOptions", json!({"holdOn": "sequenceTime", "time": (c.start + rate.tick_of(5)).0})).unwrap();
    assert_eq!(clip(&s, c.id.0).frame_hold, Some(rate.snap(c.source_in + rate.tick_of(5))));
    assert!(s.execute("clip.frameHoldOptions", json!({"holdOn": "nowhere"})).is_err());
    // a repeated clip id is held once, and a huge timecode is refused before it is parsed per clip
    let r = s.execute("clip.frameHoldOptions", json!({"holdOn": "in", "clips": [c.id.0, c.id.0, c.id.0]})).unwrap();
    assert_eq!(r["clips"].as_array().map(Vec::len), Some(1));
    let long = format!("00:00:03:{}", "0".repeat(100_000));
    assert!(s.execute("clip.frameHoldOptions", json!({"holdOn": "sourceTimecode", "timecode": long})).is_err());
    // the limit counts characters, not bytes: 51 characters of multi-byte padding are accepted
    let padded = format!("{pad}00:00:03:00{pad}", pad = "\u{3000}".repeat(20));
    s.execute("clip.frameHoldOptions", json!({"holdOn": "sourceTimecode", "timecode": padded})).unwrap();
    s.execute("clip.frameHoldOptions", json!({"enabled": false})).unwrap();
    assert_eq!(clip(&s, c.id.0).frame_hold, None);
    // Hold Filters: effects animate through a hold unless it is on
    let mut held = clip(&s, c.id.0);
    held.frame_hold = Some(held.source_in);
    let late = held.start + rate.tick_of(20);
    assert_eq!(held.source_time_at(late), held.source_in);
    assert_eq!(held.effect_time_at(late), held.moving_source_time_at(late));
    held.hold_filters = true;
    assert_eq!(held.effect_time_at(late), held.source_in);

    // Add Frame Hold splits at the playhead and holds the rest of the clip
    let n = v1(&s).len();
    let t = c.start + rate.tick_of(12);
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    select(&mut s, &[c.id.0]);
    let r = s.execute("clip.frameHold", json!({})).unwrap();
    assert_eq!(v1(&s).len(), n + 1);
    let right = clip(&s, r["clips"][0].as_u64().unwrap());
    assert_eq!((right.start, right.frame_hold), (t, Some(c.source_in + rate.tick_of(12))));
    assert_eq!(clip(&s, c.id.0).frame_hold, None, "the left part plays normally");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s).len(), n);
    // Insert Frame Hold Segment: a 2 s hold inserted at the playhead, rippling the sequence
    let dur0 = s.active_sequence().unwrap().duration();
    let r = s.execute("clip.insertFrameHoldSegment", json!({})).unwrap();
    let seg = clip(&s, r["clip"].as_u64().unwrap());
    assert_eq!((seg.start, seg.duration, seg.frame_hold), (t, rate.snap_nearest(Tick(2 * TICKS_PER_SECOND)), Some(c.source_in + rate.tick_of(12))));
    assert_eq!(s.active_sequence().unwrap().duration(), dur0 + seg.duration);
    assert_eq!(v1(&s).len(), n + 2, "split + segment");
    s.active_sequence().unwrap().check().unwrap();
    s.execute("playhead.set", json!({"seconds": 999.0})).unwrap();
    s.state.selection.clear();
    assert!(s.execute("clip.insertFrameHoldSegment", json!({})).is_err(), "no clip under the playhead");
}

/// With Ripple Sequence Markers on, Insert Frame Hold Segment moves the markers at and after the
/// playhead by the segment's length, like every other insert; a marker before it stays.
#[test]
fn insert_frame_hold_segment_ripples_sequence_markers() {
    let mut s = demo();
    s.state.ripple_sequence_markers = true;
    let rate = s.sequence_rate();
    let c = v1(&s)[0].clone();
    let t = c.start + rate.tick_of(12);
    let marks = [("before", t - rate.tick_of(1)), ("at", t), ("later", t + rate.tick_of(5))];
    for (name, at) in marks {
        s.execute("markers.add", json!({"time": at.0, "name": name})).unwrap();
    }
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    select(&mut s, &[c.id.0]);
    let r = s.execute("clip.insertFrameHoldSegment", json!({})).unwrap();
    let len = clip(&s, r["clip"].as_u64().unwrap()).duration;
    let q = s.active_sequence().unwrap();
    for (name, was) in marks {
        let now = q.markers.iter().find(|m| m.name == name).map(|m| m.start);
        let want = if was < t { was } else { was + len };
        assert_eq!(now, Some(want), "marker {name} keeps its place on the material");
    }
}

#[test]
fn field_options_and_time_interpolation_are_stored() {
    let mut s = demo();
    let c = v1(&s)[0].id.0;
    select(&mut s, &[c]);
    s.execute("clip.fieldOptions", json!({"reverseFieldDominance": true, "processing": "flickerRemoval"})).unwrap();
    let fo = clip(&s, c).field_options.unwrap();
    assert!(fo.reverse_field_dominance && fo.processing == FieldProcessing::FlickerRemoval);
    assert!(s.execute("clip.fieldOptions", json!({"processing": "wobble"})).is_err());
    s.execute("clip.timeInterpolation.frameBlending", json!({})).unwrap();
    assert_eq!(clip(&s, c).time_interpolation, TimeInterpolation::FrameBlending);
    s.execute("clip.setTimeInterpolation", json!({"mode": "opticalFlow"})).unwrap();
    assert_eq!(clip(&s, c).time_interpolation, TimeInterpolation::OpticalFlow);
    s.execute("clip.speedDuration", json!({"speed": 50.0, "interpolation": "frameSampling"})).unwrap();
    assert_eq!(clip(&s, c).time_interpolation, TimeInterpolation::FrameSampling);
    // survives a save / load
    let bytes = filmcraft_format::encode(&s.project, true);
    let back = filmcraft_format::decode(&bytes).unwrap().project;
    let seq = s.state.active_sequence.unwrap();
    assert_eq!(back.sequence(seq).unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1, &clip(&s, c));
}

fn mean_abs_diff(a: &filmcraft_render::Image, b: &filmcraft_render::Image) -> f32 {
    a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.px.len() as f32
}

#[test]
fn frame_blending_renders_in_between_frames() {
    let mut s = demo();
    let c = v1(&s)[2].clone();
    select(&mut s, &[c.id.0]);
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    select(&mut s, &[c.id.0]);
    s.execute("clip.speedDuration", json!({"speed": 50.0})).unwrap();
    let rate = s.sequence_rate();
    // an odd frame at 50 % lands half-way between two source frames
    let t = c.start + rate.tick_of(31);
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    let it = clip(&s, c.id.0);
    let src_rate = filmcraft_time::FrameRate::FPS_23_976;
    assert!(filmcraft_render::interpolation_blend(&it, t, src_rate, rate).is_none(), "frame sampling");
    let sampled = s.render_program(0.125).unwrap();
    s.execute("clip.timeInterpolation.frameBlending", json!({})).unwrap();
    let it = clip(&s, c.id.0);
    let (next, w) = filmcraft_render::interpolation_blend(&it, t, src_rate, rate).unwrap();
    assert!((w - 0.5).abs() < 0.01, "half-way: {w}");
    assert_eq!(next, src_rate.tick_of(src_rate.frame_at(it.source_time_at(t)) + 1));
    let blended = s.render_program(0.125).unwrap();
    assert!(mean_abs_diff(&sampled, &blended) > 1e-4, "blending changes the frame");
    // the blend is the average of the two source frames: the next timeline frame samples the later one
    s.execute("clip.timeInterpolation.frameSampling", json!({})).unwrap();
    s.execute("playhead.set", json!({"time": (t + rate.frame_duration()).0})).unwrap();
    let later = s.render_program(0.125).unwrap();
    let mut avg = sampled.clone();
    for (a, b) in avg.px.iter_mut().zip(&later.px) {
        *a = (*a + b) * 0.5;
    }
    assert!(mean_abs_diff(&avg, &blended) < mean_abs_diff(&sampled, &blended), "closer to the average than to either frame");
    // optical flow synthesises a motion-compensated frame instead of the cross-fade
    s.execute("clip.timeInterpolation.opticalFlow", json!({})).unwrap();
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    let flowed = s.render_program(0.125).unwrap();
    // the moving traffic is motion compensated, the static city stays as blended
    let d = mean_abs_diff(&flowed, &blended);
    assert!(d > 1e-6, "optical flow should not be the plain cross-fade: {d}");
    assert!(d < mean_abs_diff(&blended, &sampled), "optical flow stays near the blend on mostly static footage: {d}");
    // at 100 % nothing is blended
    s.execute("clip.speedDuration", json!({"speed": 100.0})).unwrap();
    assert!(filmcraft_render::interpolation_blend(&clip(&s, c.id.0), t, src_rate, rate).is_none());
}

#[test]
fn time_interpolation_applies_to_a_frame_rate_conform() {
    // 23.976 fps media on a 29.97 sequence at 100 %: Frame Sampling shows every fourth source frame
    // twice, Optical Flow synthesises the frames in between instead (#3948)
    let mut s = demo();
    let c = v1(&s)[2].clone();
    assert!((c.speed - 1.0).abs() < 1e-9);
    let own = s.sequence_rate();
    let src_rate = filmcraft_time::FrameRate::FPS_23_976;
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    let rate = s.sequence_rate();
    assert_eq!(rate, filmcraft_time::FrameRate::FPS_29_97);
    select(&mut s, &[c.id.0]);
    s.execute("clip.timeInterpolation.opticalFlow", json!({})).unwrap();
    let it = clip(&s, c.id.0);
    // a sequence frame that falls well inside a source frame
    let first = rate.frame_at(it.start) + 1;
    let (t, (next, w)) = (first..first + 5)
        .map(|f| rate.tick_of(f))
        .find_map(|t| filmcraft_render::interpolation_blend(&it, t, src_rate, rate).filter(|(_, w)| (0.1..0.9).contains(w)).map(|b| (t, b)))
        .expect("a 29.97 frame between two 23.976 frames");
    assert_eq!(next, src_rate.tick_of(src_rate.frame_at(it.source_time_at(t)) + 1));
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    let flowed = s.render_program(0.125).unwrap();
    s.execute("clip.timeInterpolation.frameSampling", json!({})).unwrap();
    assert!(filmcraft_render::interpolation_blend(&clip(&s, c.id.0), t, src_rate, rate).is_none());
    let sampled = s.render_program(0.125).unwrap();
    assert!(mean_abs_diff(&flowed, &sampled) > 1e-4, "optical flow changes the conformed frame (weight {w})");
    // back at the media's own rate, 100 % needs no in-between frame
    s.execute("clip.timeInterpolation.opticalFlow", json!({})).unwrap();
    s.execute("sequence.settings", json!({"fps": own.as_f64()})).unwrap();
    assert_eq!(s.sequence_rate(), src_rate);
    assert!(filmcraft_render::interpolation_blend(&clip(&s, c.id.0), t, src_rate, src_rate).is_none());
}

#[test]
fn fit_and_fill_frame() {
    let mut s = demo();
    let r = s.execute("file.newColorMatte", json!({"width": 960, "height": 1080, "color": "#ff0000"})).unwrap();
    let matte = r["item"].as_u64().unwrap();
    let r = s.execute("timeline.place", json!({"item": matte, "track": "V3", "seconds": 0.0})).unwrap();
    let c = r["clips"][0].as_u64().unwrap();
    select(&mut s, &[c]);
    s.execute("clip.fillFrame", json!({})).unwrap();
    assert!((f64_param(&clip(&s, c), "motion", "scale") - 200.0).abs() < 1e-9);
    s.execute("clip.fitToFrame", json!({})).unwrap();
    let got = clip(&s, c);
    assert!((f64_param(&got, "motion", "scale") - 100.0).abs() < 1e-9);
    assert_eq!(got.effect("motion").unwrap().param("anchor").unwrap().value.as_vec2().unwrap(), filmcraft_geom::Vec2::new(480.0, 540.0));
    s.execute("edit.undo", json!({})).unwrap();
    assert!((f64_param(&clip(&s, c), "motion", "scale") - 200.0).abs() < 1e-9);
    s.state.selection.clear();
    assert!(s.execute("clip.fitToFrame", json!({})).is_err());
}

#[test]
fn extract_audio_writes_a_wav_and_imports_it() {
    let mut s = demo();
    let dir = tmp_dir("extract-audio");
    let forest = item_named(&s, "Misty_Forest.mp4");
    s.execute("project.select", json!({"items": [forest.0]})).unwrap();
    // unsaved project, generator media: there is nowhere to put the file
    assert!(s.execute("clip.extractAudio", json!({})).is_err());
    s.execute("file.saveAs", json!({"path": dir.join("x.fcproj").to_string_lossy()})).unwrap();
    let n0 = s.history.undo.len();
    let r = s.execute("clip.extractAudio", json!({})).unwrap();
    let e = &r["extracted"][0];
    let path = e["path"].as_str().unwrap();
    assert!(path.ends_with("Misty_Forest Audio Extracted.wav"), "{path}");
    assert!(std::path::Path::new(path).exists());
    let item = s.project.item(ItemId(e["item"].as_u64().unwrap())).unwrap();
    let m = item.as_media().unwrap();
    assert!(m.info.video.is_none());
    assert_eq!(m.info.audio().unwrap().channels, 2);
    let src_dur = s.project.item(forest).unwrap().duration();
    assert!((m.info.duration - src_dur).0.abs() < TICKS_PER_SECOND / 100, "same length");
    assert_eq!(s.project.root.parent_of(item.id), s.project.root.parent_of(forest));
    assert_eq!(s.history.undo.len(), n0 + 1);
    // again: a new name, not an overwrite
    let r = s.execute("clip.extractAudio", json!({"items": [forest.0]})).unwrap();
    assert!(r["extracted"][0]["path"].as_str().unwrap().ends_with("Audio Extracted 2.wav"));
}

#[test]
fn replace_with_clip_from_source_match_frame_and_bin() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let c = v1(&s)[3].clone();
    let forest = item_named(&s, "Misty_Forest.mp4");
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    select(&mut s, &[c.id.0]);
    assert!(s.execute("clip.replaceFromSource", json!({})).is_err(), "nothing in the Source monitor");
    s.execute("source.open", json!({"item": forest.0})).unwrap();
    s.execute("project.setMarks", json!({"item": forest.0, "in": rate.tick_of(10).0})).unwrap();
    s.execute("clip.replaceFromSource", json!({})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!((got.item, got.name.as_str(), got.source_in, got.duration), (forest, "Misty_Forest.mp4", rate.tick_of(10), c.duration));
    assert_eq!(got.effects, c.effects, "effects stay with the timeline clip");
    s.execute("edit.undo", json!({})).unwrap();
    // Match Frame: the Source monitor frame lands on the sequence playhead
    s.execute("playhead.set", json!({"time": (c.start + rate.tick_of(6)).0})).unwrap();
    s.execute("source.setPlayhead", json!({"frame": 50})).unwrap();
    s.execute("clip.replaceFromSourceMatchFrame", json!({})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!(got.source_in, rate.tick_of(44));
    assert_eq!(got.source_time_at(c.start + rate.tick_of(6)), rate.tick_of(50));
    s.execute("source.setPlayhead", json!({"frame": 2})).unwrap();
    assert!(s.execute("clip.replaceFromSourceMatchFrame", json!({})).is_err(), "not enough media before the frame");
    // From Bin: the Project panel selection
    let dunes = item_named(&s, "Desert_Dunes.mp4");
    s.execute("project.select", json!({"items": [dunes.0]})).unwrap();
    s.execute("clip.replaceFromBin", json!({})).unwrap();
    assert_eq!((clip(&s, c.id.0).item, clip(&s, c.id.0).source_in), (dunes, Tick::ZERO));
    // an audio-only item can't replace a video clip
    let music = item_named(&s, "Ambient_Score.wav");
    assert!(s.execute("clip.replaceFromBin", json!({"item": music.0})).is_err());
}

/// Match Frame on a reversed clip maps the Source monitor frame through reverse playback, not as
/// if the clip still ran forward (source 50 at sequence 20 used to become source 69).
#[test]
fn replace_from_source_match_frame_on_a_reversed_clip() {
    let mut s = demo();
    let rate = s.sequence_rate();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let forest = item_named(&s, "Misty_Forest.mp4");
    s.execute("file.newSequence", json!({"name": "MatchFrameReverse"})).unwrap();
    s.execute("timeline.place", json!({"item": forest.0, "time": 0})).unwrap();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("timeline.trim", json!({"clip": c.id.0, "edge": "out", "mode": "regular", "delta": (rate.tick_of(60) - c.duration).0})).unwrap();
    select(&mut s, &[c.id.0]);
    s.execute("clip.speedDuration", json!({"speed": 100, "reverse": true, "ripple": false})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!(rate.frame_at(got.duration), 60);
    assert!(got.reverse);
    s.execute("source.open", json!({"item": forest.0})).unwrap();
    s.execute("playhead.set", json!({"time": rate.tick_of(20).0})).unwrap();
    s.execute("source.setPlayhead", json!({"frame": 50})).unwrap();
    s.execute("clip.replaceFromSourceMatchFrame", json!({})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!(got.source_time_at(rate.tick_of(20)), rate.tick_of(50));
    assert_ne!(got.source_time_at(rate.tick_of(20)), rate.tick_of(69));
}

/// Replace With Clip ▸ From Bin restarts the clip at the new item's In point (as Premiere does);
/// `keepSourceIn` keeps the clip's place in the media instead.
#[test]
fn replace_from_bin_keeps_the_source_in_on_request() {
    let mut s = demo();
    let rate = s.sequence_rate();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let c = v1(&s)[3].clone();
    let dunes = item_named(&s, "Desert_Dunes.mp4");
    let forest = item_named(&s, "Misty_Forest.mp4");
    // disabled without a clip and a replacement, with or without the new parameter
    s.execute("timeline.select", json!({"clips": []})).unwrap();
    assert!(matches!(s.execute("clip.replaceFromBin", json!({"keepSourceIn": true})), Err(crate::EngineError::Disabled(..))));
    // give the clip a source In that is not the start of its media
    s.execute("timeline.trim", json!({"clip": c.id.0, "edge": "in", "mode": "regular", "deltaFrames": 7})).unwrap();
    let trimmed = clip(&s, c.id.0);
    assert_eq!(trimmed.source_in, c.source_in + rate.tick_of(7));
    select(&mut s, &[c.id.0]);
    s.execute("project.select", json!({"items": [dunes.0]})).unwrap();
    let before = s.project.clone();
    // default: the replacement starts at the item's In point, and the result is what it was
    let r = s.execute("clip.replaceFromBin", json!({})).unwrap();
    assert_eq!((clip(&s, c.id.0).item, clip(&s, c.id.0).source_in), (dunes, Tick::ZERO));
    assert_eq!(r, json!({"clips": [c.id.0], "item": dunes.0, "short": []}));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    // keepSourceIn: the same place in the new media, everything else as before
    let r = s.execute("clip.replaceFromBin", json!({"keepSourceIn": true})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!((got.item, got.source_in, got.start, got.duration), (dunes, trimmed.source_in, trimmed.start, trimmed.duration));
    assert_eq!(r, json!({"clips": [c.id.0], "item": dunes.0, "short": [], "sourceInClamped": []}));
    let after = s.project.clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, *after);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("clip.replaceFromBin", json!({"keepSourceIn": false})).unwrap();
    assert_eq!(clip(&s, c.id.0).source_in, Tick::ZERO);
    s.execute("edit.undo", json!({})).unwrap();

    // a subclip that restricts trims has no media outside its range: a kept In before or after it
    // moves to its first or last frame, and the result names the clip
    let sub = |s: &mut Session, from: Tick, to: Tick, restrict: bool| {
        let r = s.execute("clip.makeSubclip", json!({"item": forest.0, "start": from.0, "end": to.0, "restrictTrims": restrict})).unwrap();
        ItemId(r["item"].as_u64().unwrap())
    };
    let kept = trimmed.source_in;
    let media_frame = s.project.item(forest).unwrap().as_media().unwrap().frame_rate().frame_duration();
    assert!(kept > rate.tick_of(10) && media_frame > Tick::ZERO);
    let later = sub(&mut s, kept + rate.tick_of(3), kept + rate.tick_of(15), true);
    let earlier = sub(&mut s, Tick::ZERO, kept - rate.tick_of(2), true);
    let loose = sub(&mut s, kept + rate.tick_of(3), kept + rate.tick_of(15), false);
    for (item, want, clamped) in [(later, kept + rate.tick_of(3), true), (earlier, kept - rate.tick_of(2) - media_frame, true), (loose, kept, false)] {
        let r = s.execute("clip.replaceFromBin", json!({"item": item.0, "keepSourceIn": true})).unwrap();
        let got = clip(&s, c.id.0);
        assert_eq!((got.item, got.source_in, got.start, got.duration), (item, want, trimmed.start, trimmed.duration));
        assert_eq!(r["sourceInClamped"], if clamped { json!([c.id.0]) } else { json!([]) });
        s.execute("edit.undo", json!({})).unwrap();
    }
    // a kept In that is already inside the subclip stays where it is
    let around = sub(&mut s, kept - rate.tick_of(5), kept + rate.tick_of(23), true);
    let r = s.execute("clip.replaceFromBin", json!({"item": around.0, "keepSourceIn": true})).unwrap();
    assert_eq!((clip(&s, c.id.0).source_in, &r["sourceInClamped"]), (kept, &json!([])));
    // hostile values of the flag fall back to the default
    s.execute("edit.undo", json!({})).unwrap();
    for junk in [json!("yes"), json!(1), json!(null), json!([true])] {
        let r = s.execute("clip.replaceFromBin", json!({"item": dunes.0, "keepSourceIn": junk})).unwrap();
        assert_eq!((clip(&s, c.id.0).source_in, r.get("sourceInClamped")), (Tick::ZERO, None));
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// A replacement shorter than the clip's slot left the clip running past the end of its media
/// without a word. The three Replace With Clip commands now say which clips are short, by how
/// many sequence frames.
#[test]
fn replace_with_clip_reports_clips_that_run_past_the_new_media() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let demo_seq = s.state.active_sequence.unwrap();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    let c = v1(&s)[3].clone();
    let slot = rate.frame_at(c.duration);
    let forest = item_named(&s, "Misty_Forest.mp4");
    let forest_len = s.project.item(forest).unwrap().as_media().unwrap().info.duration;
    assert!(slot > 12 && forest_len > c.duration + rate.tick_of(40), "the clip is longer than 12 frames and shorter than the media");
    let state = |s: &Session| {
        let it = clip(s, c.id.0);
        (it.item, it.source_in, it.start, it.duration)
    };
    select(&mut s, &[c.id.0]);

    // From Bin, with 12 frames of media (a subclip that restricts trims): the edit is what it
    // always was, and the result says the clip is short
    let r = s.execute("clip.makeSubclip", json!({"item": forest.0, "start": rate.tick_of(10).0, "end": rate.tick_of(22).0})).unwrap();
    let short = ItemId(r["item"].as_u64().unwrap());
    let before = s.project.clone();
    let r = s.execute("clip.replaceFromBin", json!({"item": short.0})).unwrap();
    assert_eq!(state(&s), (short, rate.tick_of(10), c.start, c.duration), "the edit itself is not changed");
    assert_eq!(r["short"], json!([{"clip": c.id.0, "shortByFrames": slot - 12}]));
    let after = s.project.clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, *after);
    s.execute("edit.undo", json!({})).unwrap();
    // long enough media: nothing is short
    assert_eq!(s.execute("clip.replaceFromBin", json!({"item": forest.0})).unwrap()["short"], json!([]));
    s.execute("edit.undo", json!({})).unwrap();

    // From Source Monitor, with the Source In 20 frames before the end of the media
    let frames = |t: Tick| (t.0 + rate.frame_duration().0 - 1) / rate.frame_duration().0;
    s.execute("source.open", json!({"item": forest.0})).unwrap();
    let mark = forest_len - rate.tick_of(20);
    s.execute("project.setMarks", json!({"item": forest.0, "in": mark.0})).unwrap();
    let r = s.execute("clip.replaceFromSource", json!({})).unwrap();
    let got = clip(&s, c.id.0);
    assert_eq!(r["short"], json!([{"clip": c.id.0, "shortByFrames": frames(got.source_out() - forest_len)}]));
    assert_eq!(frames(got.source_out() - forest_len), slot - 20);
    s.execute("edit.undo", json!({})).unwrap();
    // Match Frame: the last frame of the media on the clip's first frame
    s.execute("playhead.set", json!({"time": c.start.0})).unwrap();
    s.execute("source.setPlayhead", json!({"time": (forest_len - rate.tick_of(1)).0})).unwrap();
    let r = s.execute("clip.replaceFromSourceMatchFrame", json!({})).unwrap();
    assert_eq!(r["short"], json!([{"clip": c.id.0, "shortByFrames": slot - 1}]));
    s.execute("edit.undo", json!({})).unwrap();
    // with enough media after the frame, nothing is short
    s.execute("source.setPlayhead", json!({"frame": 5})).unwrap();
    assert_eq!(s.execute("clip.replaceFromSourceMatchFrame", json!({})).unwrap()["short"], json!([]));
    s.execute("edit.undo", json!({})).unwrap();

    // never more than the clip itself: an In that lies past the end of the new media altogether
    s.execute("timeline.trim", json!({"clip": c.id.0, "edge": "in", "mode": "regular", "deltaFrames": 7})).unwrap();
    let trimmed = clip(&s, c.id.0);
    s.execute("file.newSequence", json!({"name": "Brief"})).unwrap();
    let brief = s.state.active_sequence.unwrap();
    s.execute("timeline.place", json!({"item": forest.0, "time": 0})).unwrap();
    let placed = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("timeline.trim", json!({"clip": placed.id.0, "edge": "out", "mode": "regular", "delta": (rate.tick_of(3) - placed.duration).0})).unwrap();
    s.execute("sequence.open", json!({"item": demo_seq.0})).unwrap();
    select(&mut s, &[c.id.0]);
    assert!(trimmed.source_in > s.project.sequence(brief).unwrap().duration(), "the kept In is past the end of the nested sequence");
    let r = s.execute("clip.replaceFromBin", json!({"clips": [c.id.0], "item": brief.0, "keepSourceIn": true})).unwrap();
    assert_eq!(clip(&s, c.id.0).source_in, trimmed.source_in);
    assert_eq!(r["short"], json!([{"clip": c.id.0, "shortByFrames": rate.frame_at(trimmed.duration)}]), "all of the clip, not more");
}

#[test]
fn audio_source_channels_pick_what_a_clip_plays() {
    let mut it = v1(&demo())[0].clone();
    assert_eq!(filmcraft_render::audio::source_pair(&it, 2), (0, 1));
    assert_eq!(filmcraft_render::audio::source_pair(&it, 1), (0, 0));
    it.source_channels = vec![1];
    assert_eq!(filmcraft_render::audio::source_pair(&it, 2), (1, 1));
    it.source_channels = vec![1, 0];
    assert_eq!(filmcraft_render::audio::source_pair(&it, 2), (1, 0));
    it.source_channels = vec![5];
    assert_eq!(filmcraft_render::audio::source_pair(&it, 2), (0, 0), "missing channels fall back to the first");
}

#[test]
fn subclip_source_monitor_trims_and_markers() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    let r24 = filmcraft_time::FrameRate::FPS_23_976;
    let f = |n: i64| r24.tick_of(n);
    // clip markers on the master clip at frames 10, 30, 60 and 90
    let mut p = (*s.project).clone();
    if let Some(ItemKind::Media(m)) = p.item_mut(ocean).map(|i| &mut i.kind) {
        for (k, n) in [10, 30, 60, 90].into_iter().enumerate() {
            m.markers.push(filmcraft_project::Marker {
                url: String::new(),
                author: String::new(),
                custom_color: None,
                id: filmcraft_project::MarkerId(9000 + k as u64),
                start: f(n),
                duration: Tick::ZERO,
                name: format!("m{n}"),
                comment: String::new(),
                kind: filmcraft_project::MarkerKind::Comment,
                color: Label::Green,
            });
        }
    }
    s.project = std::sync::Arc::new(p);
    s.execute("project.setMarks", json!({"item": ocean.0, "in": f(24).0, "out": f(71).0})).unwrap();
    s.execute("project.select", json!({"items": [ocean.0]})).unwrap();
    s.state.source_item = None;
    let sub = ItemId(s.execute("clip.makeSubclip", json!({})).unwrap()["item"].as_u64().unwrap());
    // the Source monitor shows the subclip's range, opens at its In and keeps the playhead inside
    s.execute("source.open", json!({"item": sub.0})).unwrap();
    let v = s.execute("source.inspect", json!({})).unwrap();
    assert_eq!((v["start"].as_i64(), v["end"].as_i64(), v["playhead"].as_i64()), (Some(f(24).0), Some(f(72).0), Some(f(24).0)));
    assert_eq!(v["media"], ocean.0);
    // inherited markers: the master clip's markers inside the range
    let names: Vec<&str> = v["markers"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["m30", "m60"]);
    assert_eq!(s.execute("source.setPlayhead", json!({"frame": 0})).unwrap()["time"], f(24).0);
    assert_eq!(s.execute("source.setPlayhead", json!({"frame": 500})).unwrap()["time"], f(71).0);
    // edited in on V3 at 100 s: In 24, 48 frames
    let r = s.execute("timeline.place", json!({"item": sub.0, "track": "V3", "seconds": 100.0})).unwrap();
    let c = r["clips"][0].as_u64().unwrap();
    let start = clip(&s, c).start;
    assert_eq!((clip(&s, c).source_in, clip(&s, c).duration), (f(24), f(48)));
    // restricted trims: no handles beyond the subclip on either side
    let trim = |s: &mut Session, edge: &str, d: i64| {
        s.execute("timeline.trim", json!({"clip": c, "edge": edge, "deltaFrames": d})).unwrap();
        let it = clip(s, c);
        (r24.frame_at(it.start - start), r24.frame_at(it.source_in), r24.frame_at(it.duration))
    };
    assert_eq!(trim(&mut s, "in", -10), (0, 24, 48), "head stops at the subclip's In");
    assert_eq!(trim(&mut s, "out", 10), (0, 24, 48), "tail stops at the subclip's Out");
    assert_eq!(trim(&mut s, "in", 6), (6, 30, 42));
    assert_eq!(trim(&mut s, "in", -10), (0, 24, 48), "only back to the subclip's In");
    // slip stays inside the subclip too
    trim(&mut s, "out", -8);
    s.execute("timeline.slip", json!({"clip": c, "deltaFrames": -20})).unwrap();
    assert_eq!(r24.frame_at(clip(&s, c).source_in), 24);
    s.execute("timeline.slip", json!({"clip": c, "deltaFrames": 20})).unwrap();
    assert_eq!(r24.frame_at(clip(&s, c).source_in), 32, "In + 40 frames used = the subclip's Out");
    // without the restriction the master clip's media is the limit (and the monitor shows it all,
    // with the subclip's range as In / Out)
    s.execute("project.select", json!({"items": [sub.0]})).unwrap();
    s.execute("clip.editSubclip", json!({"restrictTrims": false})).unwrap();
    s.execute("timeline.slip", json!({"clip": c, "deltaFrames": -20})).unwrap();
    assert_eq!(r24.frame_at(clip(&s, c).source_in), 12);
    let v = s.execute("source.inspect", json!({})).unwrap();
    assert_eq!((v["start"].as_i64(), v["markIn"].as_i64(), v["markOut"].as_i64()), (Some(0), Some(f(24).0), Some(f(71).0)));
    assert_eq!(v["subclip"]["restrictTrims"], false);
    // Convert to Master Clip: the whole media, marked with the range, keeping the inherited markers
    s.execute("clip.editSubclip", json!({"convertToMaster": true})).unwrap();
    let m = s.project.item(sub).unwrap().as_media().unwrap().clone();
    assert_eq!((m.mark_in, m.mark_out), (Some(f(24)), Some(f(71))));
    assert_eq!(m.markers.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["m30", "m60"]);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(matches!(s.project.item(sub).unwrap().kind, ItemKind::Subclip { restrict_trims: false, .. }));
}

/// #29: a Color Matte's color can be changed after it is created; the generated frames follow,
/// and undo brings the old color back (the media pool regenerates the matte, it doesn't keep
/// serving the first one).
#[test]
fn color_matte_color_changes_and_undoes() {
    let mut s = demo();
    let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#ff0000"})).unwrap()["item"].as_u64().unwrap();
    let px = |s: &Session| {
        let f = s.source(ItemId(matte)).unwrap().video_frame(filmcraft_media::FrameRequest::full(Tick::ZERO)).unwrap();
        f.to_rgba8()[..3].to_vec()
    };
    assert_eq!(px(&s), [255, 0, 0]);
    let r = s.execute("project.matteColor", json!({"item": matte, "color": "#0000ff"})).unwrap();
    assert_eq!(r["color"], "#0000ff");
    assert_eq!(px(&s), [0, 0, 255]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(px(&s), [255, 0, 0]);
    // the selected matte when no item is named; anything else is refused
    s.state.project_selection = vec![ItemId(matte)];
    s.execute("project.matteColor", json!({"color": "#00ff00"})).unwrap();
    assert_eq!(px(&s), [0, 255, 0]);
    let bars = s.execute("file.newBarsAndTone", json!({})).unwrap()["item"].as_u64().unwrap();
    assert!(s.execute("project.matteColor", json!({"item": bars, "color": "#00ff00"})).is_err());
    assert!(s.execute("project.matteColor", json!({"item": matte, "color": "green"})).is_err());
}

/// #918: non-ripple Speed/Duration 200% halves a 100-frame clip; a 10-frame fade-out must
/// move from frames 90–100 to 40–50 (the new clip end), not stay past the clip.
#[test]
fn speed_duration_moves_fade_out_to_the_new_clip_end() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Speed fade", "video": 1, "audio": 0})).unwrap();
    let rate = s.sequence_rate();
    let seconds = rate.tick_of(100).seconds();
    let matte = s.execute("file.newColorMatte", json!({"color": "#ff0000", "seconds": seconds})).unwrap()["item"].as_u64().unwrap();
    let c = s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    select(&mut s, &[c]);
    s.execute("sequence.applyVideoTransition", json!({"edge": "out", "frames": 10})).unwrap();
    let before = s.active_sequence().unwrap().video_tracks[0].transitions[0].clone();
    assert_eq!((rate.frame_at(before.start), rate.frame_at(before.end())), (90, 100));
    s.execute("clip.speedDuration", json!({"speed": 200})).unwrap();
    let it = clip(&s, c);
    let fade = &s.active_sequence().unwrap().video_tracks[0].transitions[0];
    assert_eq!((rate.frame_at(it.start), rate.frame_at(it.end())), (0, 50));
    assert_eq!((rate.frame_at(fade.start), rate.frame_at(fade.end())), (40, 50));
    assert_eq!(fade.from, Some(filmcraft_project::ClipId(c)));
    assert_eq!(fade.to, None);
}

/// A `speed` that is present but not a number is refused and leaves the clip as it was, instead of
/// counting as "no speed given" (100 %). A number still applies.
#[test]
fn speed_duration_refuses_a_speed_that_is_not_a_number() {
    let mut s = demo();
    let c = v1(&s)[0].id.0;
    select(&mut s, &[c]);
    let before = clip(&s, c);
    for bad in [json!("abc"), json!("200"), json!(true), json!([200])] {
        let r = s.execute("clip.speedDuration", json!({"speed": bad, "reverse": true}));
        assert!(r.is_err(), "{bad} was accepted");
        assert_eq!(clip(&s, c), before, "{bad} changed the clip");
    }
    s.execute("clip.speedDuration", json!({"speed": 200})).unwrap();
    assert_ne!(clip(&s, c), before, "a number speed no longer applies");
}

#[test]
fn add_frame_hold_in_the_first_half_of_a_dissolve_does_not_freeze_the_picture_before_the_playhead() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Hold dissolve", "video": 1, "audio": 0})).unwrap();
    let rate = s.sequence_rate();
    let dur = rate.tick_of(60);
    let mut place = |color: &str, time: Tick| {
        let matte = s.execute("file.newColorMatte", json!({"color": color, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "time": time.0, "insert": true, "duration": dur.0})).unwrap()["clips"][0]
            .as_u64()
            .unwrap()
    };
    let a = place("#00aa00", Tick::ZERO);
    place("#aa0000", dur);
    s.execute("sequence.applyVideoTransition", json!({"clip": a, "edge": "out", "frames": 24})).unwrap();
    s.execute("playhead.set", json!({"time": rate.tick_of(54).0})).unwrap();
    select(&mut s, &[a]);
    s.execute("clip.frameHold", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 3);
    assert!(q.video_tracks[0].transitions.is_empty(), "the outgoing side of the dissolve would play the held frame before the playhead");
}

#[test]
fn add_frame_hold_in_the_second_half_of_a_dissolve_does_not_move_it() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Hold dissolve", "video": 1, "audio": 0})).unwrap();
    let rate = s.sequence_rate();
    let dur = rate.tick_of(60);
    let mut place = |color: &str, time: Tick| {
        let matte = s.execute("file.newColorMatte", json!({"color": color, "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
        s.execute("timeline.place", json!({"item": matte, "track": "V1", "time": time.0, "insert": true, "duration": dur.0})).unwrap()["clips"][0]
            .as_u64()
            .unwrap()
    };
    let a = place("#00aa00", Tick::ZERO);
    let b = place("#aa0000", dur);
    s.execute("sequence.applyVideoTransition", json!({"clip": a, "edge": "out", "frames": 24})).unwrap();
    let spans = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().map(|t| (t.start, t.duration)).collect::<Vec<_>>();
    let before = spans(&s);
    assert_eq!(before.len(), 1);
    s.execute("playhead.set", json!({"time": rate.tick_of(66).0})).unwrap();
    select(&mut s, &[b]);
    s.execute("clip.frameHold", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].items.len(), 3);
    assert_eq!(spans(&s), before);
}

/// An edit that moves a crossfade's clips apart drops the crossfade, whatever the command: a
/// regular trim opening a gap, an insert on the cut. Ripple trims keep the cut, so the crossfade
/// stays on it, and so does a razor through the outgoing clip: it opens no gap and the right piece
/// takes over. `Session::edit` does this for every command.
#[test]
fn a_regular_trim_that_opens_a_gap_drops_the_crossfade() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Trim crossfade", "video": 1, "audio": 0})).unwrap();
    let rate = s.sequence_rate();
    let matte = s.execute("file.newColorMatte", json!({"color": "#00aa00", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    let dur = rate.tick_of(60);
    let a = s.execute("timeline.place", json!({"item": matte, "track": "V1", "time": Tick::ZERO.0, "insert": true, "duration": dur.0})).unwrap()["clips"][0]
        .as_u64()
        .unwrap();
    let second = s.execute("file.newColorMatte", json!({"color": "#aa0000", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    let b = s.execute("timeline.place", json!({"item": second, "track": "V1", "time": dur.0, "insert": true, "duration": dur.0})).unwrap()["clips"][0]
        .as_u64()
        .unwrap();
    s.execute("sequence.applyVideoTransition", json!({"clip": a, "edge": "out", "frames": 24})).unwrap();
    let transitions = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.len();
    assert_eq!(transitions(&s), 1);
    // a's end trimmed back: gap before b, the crossfade goes away
    s.execute("timeline.trim", json!({"clip": a, "edge": "out", "mode": "regular", "deltaFrames": -10})).unwrap();
    assert_eq!(transitions(&s), 0, "a gap before b must drop the crossfade");
    // b's start trimmed later is just as fatal
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(transitions(&s), 1);
    s.execute("timeline.trim", json!({"clip": b, "edge": "in", "mode": "regular", "deltaFrames": 10})).unwrap();
    assert_eq!(transitions(&s), 0, "a gap after a must drop the crossfade");
    // ripples keep the cut, so the crossfade stays centred on it
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("timeline.trim", json!({"clip": a, "edge": "out", "mode": "ripple", "deltaFrames": -10})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].transitions.len(), 1, "a ripple trim keeps the crossfade");
    let tr = &q.video_tracks[0].transitions[0];
    let cut = q.video_tracks[0].items.iter().find(|i| i.id.0 == b).unwrap().start;
    assert_eq!(tr.start + rate.tick_of(12), cut, "still centred on the surviving cut");
    // A razor opens no gap. Either half of the dissolve must look the same after the split.
    s.execute("edit.undo", json!({})).unwrap();
    let frames = |s: &Session| [51, 57, 63, 69].map(|f| s.render_program_at(0.0625, rate.tick_of(f)).unwrap());
    let before = frames(&s);
    assert!(mean_abs_diff(&before[0], &before[3]) > 0.01);
    for frame in [54, 66] {
        let split = s.execute("timeline.razor", json!({"frame": frame})).unwrap();
        assert_eq!(split["cuts"], 1);
        assert_eq!(v1(&s).len(), 3);
        assert_eq!(transitions(&s), 1);
        for (old, new) in before.iter().zip(frames(&s)) {
            assert_eq!(mean_abs_diff(old, &new), 0.0);
        }
        let id = s.active_sequence().unwrap().video_tracks[0].transitions[0].id.0;
        s.execute("sequence.setTransition", json!({"transition": id, "frames": 20})).unwrap();
        let resized = &s.active_sequence().unwrap().video_tracks[0].transitions[0];
        assert_eq!((resized.start, resized.end()), (rate.tick_of(50), rate.tick_of(70)));
        s.execute("sequence.setTransition", json!({"transition": id, "frames": 24})).unwrap();
        let restored = &s.active_sequence().unwrap().video_tracks[0].transitions[0];
        assert_eq!((restored.start, restored.end()), (rate.tick_of(48), rate.tick_of(72)));
        s.execute("edit.undo", json!({})).unwrap(); // regrow
        s.execute("edit.undo", json!({})).unwrap(); // resize
        s.execute("edit.undo", json!({})).unwrap(); // razor
        assert_eq!(v1(&s).len(), 2);
    }
    // a clip inserted on the cut pushes b away from a
    s.execute("timeline.place", json!({"item": matte, "track": "V1", "time": dur.0, "insert": true, "duration": rate.tick_of(5).0})).unwrap();
    assert_eq!(transitions(&s), 0, "an insert on the cut drops the crossfade");
}

/// The sweep runs on the sequences an edit changes only: a project saved with a stale transition
/// still opens and keeps it, in a sequence no command touched.
#[test]
fn edits_leave_untouched_sequences_alone() {
    let mut s = Session::default();
    let old = s.execute("file.newSequence", json!({"name": "Old", "video": 1, "audio": 0})).unwrap()["sequence"].as_u64().unwrap();
    {
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(ItemId(old)).unwrap();
        q.video_tracks[0].transitions.push(filmcraft_project::Transition {
            id: filmcraft_project::TransitionId(9999),
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            start: Tick::ZERO,
            duration: Tick(1),
            from: Some(ClipId(1)),
            to: Some(ClipId(2)),
            align: Default::default(),
            reverse: false,
        });
    }
    s.execute("file.newSequence", json!({"name": "New", "video": 1, "audio": 0})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#00aa00", "seconds": 5.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V1", "time": 0})).unwrap();
    assert_eq!(s.project.sequence(ItemId(old)).unwrap().video_tracks[0].transitions.len(), 1);
}

/// A damaged project whose subclip is its own parent (#66): `media_duration` followed the chain
/// without a bound and overflowed the stack. It gives up after a few hops now.
#[test]
fn a_cyclic_subclip_chain_has_no_media_duration() {
    let mut s = demo();
    let ocean = item_named(&s, "Ocean_Sunset.mp4");
    s.execute("source.open", json!({"item": ocean.0})).unwrap();
    let sub = ItemId(s.execute("clip.makeSubclip", json!({})).unwrap()["item"].as_u64().unwrap());
    s.execute("clip.editSubclip", json!({"item": sub.0, "restrictTrims": false})).unwrap();
    let Some(ItemKind::Subclip { parent, .. }) = std::sync::Arc::make_mut(&mut s.project).item_mut(sub).map(|i| &mut i.kind) else { panic!() };
    *parent = sub;
    assert_eq!(crate::media_duration(&s.project, &s.media, sub), None);
}

/// Add Edit at the playhead cuts on a frame, since the playhead sits on one. Asked for a time
/// between frames, `sequence.addEdit` and `sequence.addEditAllTracks` cut on the nearest frame too:
/// at 23.976 fps 3.5 s is frame 83.916, so the cut lands on frame 84 instead of leaving a clip that
/// ends partway through frame 83.
#[test]
fn add_edit_between_frames_cuts_on_the_nearest_frame() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Add Edit", "width": 640, "height": 360, "fps": 23.976})).unwrap();
    let media = json!({"name": "Ten seconds", "video": true, "audio": false, "width": 640, "height": 360, "fps": 23.976, "seconds": 10});
    let item = s.execute("file.newOfflineFile", media).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "frame": 0})).unwrap();
    let clip = v1(&s)[0].id;
    let frame_84 = s.sequence_rate().tick_of(84);
    // the targeted tracks, a selected clip under the cut, and every track
    for (command, selection) in [("sequence.addEdit", vec![]), ("sequence.addEdit", vec![clip]), ("sequence.addEditAllTracks", vec![])] {
        for params in [json!({"seconds": 3.5}), json!({"time": Tick::from_seconds_f64(3.5).0})] {
            s.state.selection = selection.clone();
            let r = s.execute(command, params.clone()).unwrap();
            assert_eq!(r["cuts"], json!(1), "{command} {params}");
            let parts = v1(&s);
            assert_eq!((parts[0].end(), parts[1].start, parts[1].source_in), (frame_84, frame_84, frame_84), "{command} {params}: the cut is on a frame");
            s.execute("edit.undo", json!({})).unwrap();
        }
    }
}

/// Add Edit on a clip whose own edge is between frames (an earlier cut at frame 83.75 here) leaves
/// the clip whole when the cut would split off less than a frame, before or after it. One frame
/// further in, it cuts.
#[test]
fn add_edit_never_leaves_a_piece_shorter_than_a_frame() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Add Edit", "width": 640, "height": 360, "fps": 23.976})).unwrap();
    let media = json!({"name": "Ten seconds", "video": true, "audio": false, "width": 640, "height": 360, "fps": 23.976, "seconds": 10});
    let item = s.execute("file.newOfflineFile", media).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "frame": 0})).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    let at = |hundredths: i64| frame * hundredths / 100;
    let edge = Tick(at(8375));
    s.edit_sequence("Cut", |q, ctx, _| Ok(filmcraft_edit::razor(q, &[], edge, ctx))).unwrap();
    let (left, right) = (v1(&s)[0].id, v1(&s)[1].id);
    for (command, select) in [("sequence.addEdit", true), ("sequence.addEdit", false), ("sequence.addEditAllTracks", false)] {
        // 83.6 cuts on frame 84, 0.25 of a frame into the right piece; 83.4 on frame 83, 0.75 of a
        // frame before the end of the left one
        for (time, under, cuts) in [(8360, right, 0), (8340, left, 0), (8460, right, 1), (8240, left, 1)] {
            s.state.selection = if select { vec![under] } else { vec![] };
            let r = s.execute(command, json!({"time": at(time)})).unwrap();
            let lengths: Vec<i64> = v1(&s).iter().map(|i| i.duration.0).collect();
            assert!(lengths.iter().all(|d| *d >= frame), "{command}, selected {select}, at {time}: {lengths:?}");
            assert_eq!((r["cuts"].as_i64(), lengths.len()), (Some(cuts), 2 + cuts as usize), "{command}, selected {select}, at {time}");
            s.execute("edit.undo", json!({})).unwrap();
        }
    }
}

/// Audio may be cut finer than a frame, so Add Edit still cuts an audio clip next to an edge that is
/// between frames, where it leaves a video clip whole.
#[test]
fn add_edit_still_cuts_audio_next_to_an_edge_between_frames() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Add Edit", "width": 640, "height": 360, "fps": 23.976})).unwrap();
    let media = json!({"name": "Ten seconds", "video": false, "audio": true, "fps": 23.976, "seconds": 10});
    let item = s.execute("file.newOfflineFile", media).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "A1", "frame": 0})).unwrap();
    let frame = s.sequence_rate().tick_of(1).0;
    let edge = Tick(frame * 8375 / 100);
    s.edit_sequence("Cut", |q, ctx, _| Ok(filmcraft_edit::razor(q, &[], edge, ctx))).unwrap();
    let a1 = |s: &Session| s.active_sequence().unwrap().audio_tracks[0].items.clone();
    let right = a1(&s)[1].id;
    for (command, select) in [("sequence.addEdit", true), ("sequence.addEdit", false), ("sequence.addEditAllTracks", false)] {
        s.state.selection = if select { vec![right] } else { vec![] };
        let r = s.execute(command, json!({"time": frame * 8360 / 100})).unwrap();
        let starts: Vec<Tick> = a1(&s).iter().map(|i| i.start).collect();
        assert_eq!((r["cuts"].as_i64(), starts), (Some(1), vec![Tick(0), edge, s.sequence_rate().tick_of(84)]), "{command}, selected {select}");
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// #164: Add Edit with a clip selected cut every targeted track. Like Premiere it now cuts only
/// the selected clips under the playhead; with nothing selected there, the targeted tracks.
#[test]
fn add_edit_cuts_only_the_selected_clips() {
    let mut s = demo();
    let count = |s: &Session| {
        let q = s.active_sequence().unwrap();
        (q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>(), q.audio_tracks.iter().map(|t| t.items.len()).sum::<usize>())
    };
    // a V1 clip and a time inside it
    let first = v1(&s)[1].clone();
    let t = first.start + filmcraft_time::Tick(first.duration.0 / 2);
    let (v0, a0) = count(&s);
    s.state.selection = vec![first.id];
    s.execute("sequence.addEdit", json!({"time": t.0})).unwrap();
    let (v1n, a1n) = count(&s);
    assert_eq!((v1n, a1n), (v0 + 1, a0), "only the selected V1 clip is cut");
    // nothing selected under the playhead: every targeted track is cut
    s.execute("edit.undo", json!({})).unwrap();
    s.state.selection.clear();
    let r = s.execute("sequence.addEdit", json!({"time": t.0})).unwrap();
    assert!(r["cuts"].as_u64().unwrap() > 1, "{r}");
}

/// The Razor tool cuts on the nearest frame. `timeline.razor` asked for a time between frames cuts
/// there too: at 23.976 fps 3.5 s is frame 83.916, so the cut lands on frame 84 instead of leaving a
/// clip that ends partway through frame 83.
#[test]
fn razor_between_frames_cuts_on_the_nearest_frame() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Razor", "width": 640, "height": 360, "fps": 23.976})).unwrap();
    let media = json!({"name": "Ten seconds", "video": true, "audio": false, "width": 640, "height": 360, "fps": 23.976, "seconds": 10});
    let item = s.execute("file.newOfflineFile", media).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1", "frame": 0})).unwrap();
    assert_eq!(s.sequence_rate(), FrameRate::new(24000, 1001), "3.5 s is frame 83.916");
    let frame_84 = s.sequence_rate().tick_of(84);
    let bounds = |s: &Session| v1(s).iter().map(|c| (c.start, c.end(), c.source_in, c.source_out())).collect::<Vec<_>>();
    let before = bounds(&s);
    for params in [json!({"seconds": 3.5}), json!({"time": Tick::from_seconds_f64(3.5).0, "track": "V1"})] {
        let r = s.execute("timeline.razor", params.clone()).unwrap();
        assert_eq!(r["cuts"], json!(1), "{params}");
        let parts = v1(&s);
        assert_eq!((parts[0].end(), parts[1].start, parts[1].source_in), (frame_84, frame_84, frame_84), "{params}: the cut is on a frame");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(bounds(&s), before, "{params}: Undo puts the clip back whole");
    }
}

#[test]
fn linked_slip_keeps_picture_and_sound_aligned_at_unequal_media_limits() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = s.sequence_rate().tick_of(1);
    let r =
        s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr.0 * 20, "duration": fr.0 * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    // lengthen only the picture so the pair has unequal tail handles
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": v, "edge": "out", "deltaFrames": 20})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    s.execute("timeline.slip", json!({"clip": v, "deltaFrames": 30})).unwrap();
    assert_eq!(clip(&s, v).source_in, Tick(fr.0 * 20));
    assert_eq!(clip(&s, a).source_in, Tick(fr.0 * 20), "sound must not slip alone");
    s.execute("timeline.slip", json!({"clip": v, "deltaFrames": -10})).unwrap();
    assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick(fr.0 * 10), Tick(fr.0 * 10)));
}

#[test]
fn slipping_by_the_most_negative_delta_clamps_instead_of_overflowing() {
    // `slip_together` took `abs()` of the requested delta: i64::MIN (from the control channel, MCP
    // or a script, as ticks or as frames, which saturate to it) overflowed, a panic in debug builds
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = s.sequence_rate().tick_of(1);
    let r =
        s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr.0 * 20, "duration": fr.0 * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    for params in [json!({"clip": v, "delta": i64::MIN}), json!({"clip": a, "deltaFrames": i64::MIN})] {
        s.execute("timeline.slip", params).unwrap();
        // both stop at the start of the media, together
        assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick::ZERO, Tick::ZERO));
        // back off the start, so a case that slipped nothing could not pass on the previous one's result
        s.execute("timeline.slip", json!({"clip": v, "deltaFrames": 20})).unwrap();
        assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick(fr.0 * 20), Tick(fr.0 * 20)));
    }
    s.execute("timeline.slip", json!({"clip": v, "delta": i64::MAX})).unwrap();
    assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick(fr.0 * 40), Tick(fr.0 * 40)), "and at its end the other way");
}

#[test]
fn reset_keeps_keyframes_and_resets_one_parameter() {
    // #284: Reset Effect used to replace the effect with a fresh one, deleting every keyframe
    let mut s = demo();
    let a = v1(&s)[0].clone();
    let sec = Tick(TICKS_PER_SECOND);
    let (t0, t1, mid) = (a.start, a.start + sec, a.start + Tick(TICKS_PER_SECOND / 2));
    for (t, v) in [(t0, 150.0), (t1, 50.0)] {
        s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "motion", "param": "scale", "value": v, "keyframe": true, "time": t.0})).unwrap();
    }
    s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "motion", "param": "rotation", "value": 30.0})).unwrap();
    let idx = clip(&s, a.id.0).effects.iter().position(|e| e.effect == "motion").unwrap();
    s.execute("playhead.set", json!({"time": mid.0})).unwrap();
    s.execute("effects.reset", json!({"clip": a.id.0, "index": idx})).unwrap();
    let it = clip(&s, a.id.0);
    let scale = it.effect("motion").unwrap().param("scale").unwrap();
    // (the playhead snaps to a frame)
    let mid_media = it.source_time_at(s.playhead());
    let kf: Vec<(Tick, f64)> = scale.keyframes.iter().map(|k| (k.time, k.value.as_f64().unwrap())).collect();
    assert_eq!(kf, vec![(it.source_time_at(t0), 150.0), (mid_media, 100.0), (it.source_time_at(t1), 50.0)], "keyframes kept, default at the playhead");
    assert_eq!(f64_param(&it, "motion", "rotation"), 0.0);
    // one parameter: only it goes back to its default
    s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "motion", "param": "rotation", "value": 45.0})).unwrap();
    s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    s.execute("effects.resetParam", json!({"clip": a.id.0, "effect": "motion", "param": "rotation"})).unwrap();
    let it = clip(&s, a.id.0);
    assert_eq!(f64_param(&it, "motion", "rotation"), 0.0);
    assert_eq!(f64_param(&it, "opacity", "opacity"), 40.0);
    assert_eq!(it.effect("motion").unwrap().param("scale").unwrap().keyframes.len(), 3);
    assert!(s.execute("effects.resetParam", json!({"clip": a.id.0, "effect": "motion", "param": "nope"})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(f64_param(&clip(&s, a.id.0), "motion", "rotation"), 45.0);
}

#[test]
fn keyboard_slip_keeps_linked_clips_in_sync_past_the_shorter_handle() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Slip"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "Media", "seconds": 4, "fps": 25, "video": true, "audio": true})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let fr = s.sequence_rate().tick_of(1);
    let r =
        s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "time": 0, "sourceIn": fr.0 * 20, "duration": fr.0 * 60})).unwrap();
    let (v, a) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    // lengthen only the picture: it keeps 10 frames of tail handle, the sound keeps 20
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.trim", json!({"clip": v, "edge": "out", "deltaFrames": 10})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    s.execute("timeline.select", json!({"clips": [v, a]})).unwrap();
    for _ in 0..3 {
        s.execute("timeline.slipLeft5", json!({})).unwrap();
    }
    assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick(fr.0 * 30), Tick(fr.0 * 30)));
    // with linked selection off each selected clip still slips on its own
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.select", json!({"clips": [v, a]})).unwrap();
    s.execute("timeline.slipLeft5", json!({})).unwrap();
    assert_eq!((clip(&s, v).source_in, clip(&s, a).source_in), (Tick(fr.0 * 30), Tick(fr.0 * 35)));
}

#[test]
fn linked_rate_stretch_keeps_one_speed_when_a_neighbour_blocks_the_sound() {
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Stretch"})).unwrap();
    s.execute("file.newSequence", json!({"name": "Sequence", "fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "A", "seconds": 8, "fps": 25, "video": true, "audio": true})).unwrap();
    let a = r["item"].as_u64().unwrap();
    let r = s.execute("file.newOfflineFile", json!({"name": "B", "seconds": 2, "fps": 25, "video": true, "audio": true})).unwrap();
    let b = r["item"].as_u64().unwrap();
    let fr = s.sequence_rate().tick_of(1);
    let r = s.execute("timeline.place", json!({"item": a, "track": "V1", "audioTrack": "A1", "time": 0, "duration": fr.0 * 60})).unwrap();
    let (v, snd) = (r["clips"][0].as_u64().unwrap(), r["clips"][1].as_u64().unwrap());
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.execute("timeline.place", json!({"item": b, "track": "A1", "time": fr.0 * 70, "duration": fr.0 * 10})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
    let r = s.execute("timeline.rateStretch", json!({"clip": v, "edge": "out", "deltaFrames": 20})).unwrap();
    let (pic, sound) = (clip(&s, v), clip(&s, snd));
    assert_eq!((pic.duration, sound.duration), (Tick(fr.0 * 70), Tick(fr.0 * 70)));
    assert!((pic.speed - sound.speed).abs() < 1e-12);
    assert!((r["speed"].as_f64().unwrap() - 60.0 / 70.0).abs() < 1e-9);
}

/// `document_epoch` changes whenever another project replaces the session's (so work that
/// finishes later, like a Save dialog's answer, can tell), and never with an ordinary edit.
#[test]
fn document_epoch_changes_with_the_project_not_with_edits() {
    let mut s = crate::Session::default();
    let g = |s: &crate::Session| s.document_epoch;
    let mut last = g(&s);
    s.execute("file.newBin", serde_json::json!({"name": "B"})).unwrap();
    assert_eq!(g(&s), last, "an edit");
    for (cmd, p) in [
        // the bin above is an unsaved change, with nowhere to keep a copy
        ("file.openDemoProject", serde_json::json!({"force": true})),
        ("file.newProject", serde_json::json!({"name": "N"})),
        ("file.closeProject", serde_json::json!({"force": true})),
    ] {
        s.execute(cmd, p).unwrap();
        assert!(g(&s) > last, "{cmd}");
        last = g(&s);
    }
}

/// #2358: Toggle Animation on a parameter an older effect instance lacks (it was added to the
/// effect later) creates it from its default and animates it, instead of "no such param".
#[test]
fn toggle_animation_creates_a_parameter_missing_from_an_older_instance() {
    let mut s = crate::Session::default();
    s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    // an older project: Motion without its Rotation entry
    {
        let p = std::sync::Arc::make_mut(&mut s.project);
        let q = p.sequence_mut(seq).unwrap();
        let (_, it) = q.find_item_mut(clip).unwrap();
        let m = it.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
        m.params.remove("rotation");
    }
    // `"mask": null` is no mask, as in effects.setParam
    s.execute("effects.toggleAnimation", serde_json::json!({"clip": clip.0, "effect": "motion", "param": "rotation", "mask": null})).unwrap();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let rot = it.effect("motion").unwrap().param("rotation").unwrap();
    assert!(rot.is_animated(), "the stopwatch is on");
}

/// A parameter an older instance lacks starts animating from the value it renders with
/// (`missing_value`), not the newer default: Camera Blur saved before its default became 25 keys 0.
#[test]
fn toggle_animation_starts_a_missing_parameter_from_its_rendered_value() {
    let mut s = crate::Session::default();
    s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("effects.apply", serde_json::json!({"clips": [clip.0], "effect": "camera_blur"})).unwrap();
    {
        let p = std::sync::Arc::make_mut(&mut s.project);
        let q = p.sequence_mut(seq).unwrap();
        let (_, it) = q.find_item_mut(clip).unwrap();
        let e = it.effects.iter_mut().find(|e| e.effect == "camera_blur").unwrap();
        e.params.remove("percent");
    }
    s.execute("effects.toggleAnimation", serde_json::json!({"clip": clip.0, "effect": "camera_blur", "param": "percent"})).unwrap();
    let it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let prm = it.effect("camera_blur").unwrap().param("percent").unwrap().clone();
    assert!(prm.is_animated(), "the stopwatch is on");
    assert!(prm.keyframes.iter().all(|k| k.value.as_f64() == Some(0.0)), "keyed at the rendered 0, not the new default: {:?}", prm.keyframes);
}

/// Transform's Anchor Point and Position are centred in the clip's own picture (on apply and on reset), so Scale grows it
/// from its centre (they used to be centred in the sequence frame, off to the side of a smaller picture).
#[test]
fn applied_transform_centres_its_points_in_the_clip_picture() {
    let mut s = demo();
    let r = s.execute("file.newColorMatte", json!({"width": 960, "height": 1080, "color": "#ff0000"})).unwrap();
    let matte = r["item"].as_u64().unwrap();
    let r = s.execute("timeline.place", json!({"item": matte, "track": "V3", "seconds": 0.0})).unwrap();
    let c = r["clips"][0].as_u64().unwrap();
    s.execute("effects.apply", json!({"clips": [c], "effect": "transform"})).unwrap();
    let centre = filmcraft_geom::Vec2::new(480.0, 540.0);
    let point = |s: &Session, k: &str| clip(s, c).effect("transform").unwrap().param(k).unwrap().value.as_vec2().unwrap();
    assert_eq!(point(&s, "anchor"), centre);
    assert_eq!(point(&s, "position"), centre);
    // Reset Effect and Reset Parameter centre them the same way
    for k in ["anchor", "position"] {
        s.execute("effects.setParam", json!({"clip": c, "effect": "transform", "param": k, "value": [10.0, 20.0]})).unwrap();
    }
    let idx = clip(&s, c).effects.iter().position(|e| e.effect == "transform").unwrap();
    s.execute("effects.reset", json!({"clip": c, "index": idx})).unwrap();
    assert_eq!(point(&s, "anchor"), centre);
    assert_eq!(point(&s, "position"), centre);
    s.execute("effects.setParam", json!({"clip": c, "effect": "transform", "param": "anchor", "value": [10.0, 20.0]})).unwrap();
    s.execute("effects.resetParam", json!({"clip": c, "effect": "transform", "param": "anchor"})).unwrap();
    assert_eq!(point(&s, "anchor"), centre);
    // intrinsic effects stay centred in the sequence frame when applied to a smaller clip
    let q = s.active_sequence().unwrap();
    let frame_centre = filmcraft_geom::Vec2::new(f64::from(q.settings.width) / 2.0, f64::from(q.settings.height) / 2.0);
    s.execute("effects.apply", json!({"clips": [c], "effect": "motion"})).unwrap();
    for m in clip(&s, c).effects.iter().filter(|e| e.effect == "motion") {
        assert_eq!(m.param("position").unwrap().value.as_vec2().unwrap(), frame_centre);
    }
}

#[test]
fn set_param_rejects_colour_component_that_overflows_f32() {
    // 1e300 is a finite JSON number but saturates to an infinite f32, which saved as `null` and could not be reopened
    let mut s = demo();
    let a = v1(&s)[0].clone();
    s.execute("effects.apply", json!({"clips": [a.id.0], "effect": "tint"})).unwrap();
    let r = s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "tint", "param": "black", "value": [1e300, 0, 0, 1]}));
    assert!(r.is_err(), "an overflowing colour component must be refused");
    let bytes = filmcraft_format::encode(&s.project, false);
    filmcraft_format::decode(&bytes).unwrap();
}

#[test]
fn set_param_rejects_curve_coordinate_that_overflows_f32() {
    let mut s = demo();
    let a = v1(&s)[0].clone();
    s.execute("effects.apply", json!({"clips": [a.id.0], "effect": "lumetri"})).unwrap();
    let r = s.execute("effects.setParam", json!({"clip": a.id.0, "effect": "lumetri", "param": "curve_luma", "value": [[1e300, 0.5], [1.0, 1.0]]}));
    assert!(r.is_err(), "an overflowing curve coordinate must be refused");
    let bytes = filmcraft_format::encode(&s.project, false);
    filmcraft_format::decode(&bytes).unwrap();
}

/// #2326 review: a video effect aimed only at an audio clip applies to nothing, so it is refused
/// instead of committing an empty undo step that would clear redo.
#[test]
fn video_effect_on_only_an_audio_clip_is_refused_without_an_undo_step() {
    let mut s = demo();
    let a = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let undo0 = s.history.undo.len();
    let r = s.execute("effects.apply", json!({"clips": [a], "effect": "gaussian_blur"}));
    assert!(r.is_err(), "{r:?}");
    assert_eq!(s.history.undo.len(), undo0, "no undo step");
}

/// `clip.rename` with `clips` renames every one of them (a linked picture and sound) in one step.
#[test]
fn rename_takes_several_clips() {
    let mut s = demo();
    let ids: Vec<u64> = v1(&s).iter().take(2).map(|c| c.id.0).collect();
    let undo = s.history.undo.len();
    s.execute("clip.rename", json!({"clips": ids, "name": "Both"})).unwrap();
    for id in &ids {
        assert_eq!(clip(&s, *id).name, "Both");
    }
    assert_eq!(s.history.undo.len(), undo + 1);
    assert!(s.execute("clip.rename", json!({"clips": [ids[0], 999_999], "name": "x"})).is_err(), "an unknown clip renames nothing");
    assert_eq!(clip(&s, ids[0]).name, "Both");
    // nothing to rename and a blank name are refused without an undo step
    let undo = s.history.undo.len();
    assert!(s.execute("clip.rename", json!({"clips": [], "name": "x"})).is_err());
    assert!(s.execute("clip.rename", json!({"clips": ids, "name": "  "})).is_err());
    // a list with one entry that is not an id renames nothing
    assert!(s.execute("clip.rename", json!({"clips": [ids[0], "x"], "name": "y"})).is_err());
    assert_eq!(clip(&s, ids[0]).name, "Both");
    // the same name again changes nothing and records nothing
    s.execute("clip.rename", json!({"clips": ids, "name": "Both"})).unwrap();
    assert_eq!(s.history.undo.len(), undo);
}

/// Insert Frame Hold Segment's `seconds` sets the segment's length; with no `time` the segment
/// still goes at the playhead. The time parser also reads `seconds` as a time, which put a 1 s
/// segment at 0:00:01 instead.
#[test]
fn insert_frame_hold_segment_seconds_is_a_length_not_a_time() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let c = v1(&s)[0].clone();
    let t = c.start + rate.tick_of(12);
    assert_ne!(t, Tick(TICKS_PER_SECOND), "the playhead is not where `seconds` would put it");
    s.execute("playhead.set", json!({"time": t.0})).unwrap();
    select(&mut s, &[c.id.0]);
    let r = s.execute("clip.insertFrameHoldSegment", json!({"seconds": 1.0})).unwrap();
    let seg = clip(&s, r["clip"].as_u64().unwrap());
    assert_eq!(seg.start, t, "the segment starts at the playhead");
    assert_eq!(seg.duration, rate.snap_nearest(Tick(TICKS_PER_SECOND)), "and lasts the `seconds` asked for");
}

/// `effects.setVolumes` sets the levels of several clips as one undo step, a gesture's updates joined, and changes
/// nothing when one of them cannot be set.
#[test]
fn volumes_of_several_clips_are_one_step() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clips: Vec<u64> = s.active_sequence().unwrap().audio_tracks.iter().flat_map(|t| &t.items).map(|i| i.id.0).take(2).collect();
    s.execute("effects.setParam", json!({"clip": clips[1], "effect": "volume", "param": "level", "value": -1.0, "keyframe": true})).unwrap();
    let level = |s: &Session, c: u64| {
        let p = s.active_sequence().unwrap().find_item(ClipId(c)).unwrap().1.effect("volume").unwrap().param("level").unwrap().clone();
        p.keyframes.first().map_or(p.value.clone(), |k| k.value.clone()).as_f64().unwrap()
    };
    let at = s.active_sequence().unwrap().find_item(ClipId(clips[1])).unwrap().1.effect("volume").unwrap().param("level").unwrap().keyframes[0].time.0;
    let (before, steps) = (level(&s, clips[0]), s.history.undo.len());
    for db in [-3.0, -6.0] {
        let levels = json!([{"clip": clips[0], "value": db}, {"clip": clips[1], "mediaTime": at, "value": db - 1.0}]);
        s.execute("effects.setVolumes", json!({"levels": levels, "merge": "drag"})).unwrap();
    }
    assert_eq!((level(&s, clips[0]), level(&s, clips[1])), (-6.0, -7.0));
    assert_eq!(s.history.undo.len(), steps + 1);
    for wrong in [
        json!({"clip": clips[1], "value": -2.0}),
        json!({"clip": clips[1], "mediaTime": at + 1, "value": -2.0}),
        json!({"clip": clips[1], "mediaTime": at, "value": 900.0}),
        json!({"clip": u32::MAX, "value": -2.0}),
        json!({"clip": clips[1], "mediaTime": at}),
    ] {
        let levels = json!([{"clip": clips[0], "value": -2.0}, wrong]);
        assert!(s.execute("effects.setVolumes", json!({"levels": levels})).is_err(), "{wrong}");
    }
    assert_eq!(level(&s, clips[0]), -6.0, "a refused call changes no clip");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!((level(&s, clips[0]), level(&s, clips[1])), (before, -1.0));
}
