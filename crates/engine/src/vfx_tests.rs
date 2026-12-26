//! M5.11: every video effect is listed with its folder and badges, applies by id or name through
//! `effects.apply` (undoable), takes parameters through `effects.setParam`, and renders.

use filmcraft_project::{ClipId, EffectKind, ParamValue, effect_defs};
use serde_json::{Value, json};

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn transition_preview_is_read_only_and_matches_apply_and_undo() {
    use crate::commands::preview_transition;
    use filmcraft_project::TrackKind;
    for (kind, effect) in [(TrackKind::Video, "cross_dissolve"), (TrackKind::Audio, "constant_power")] {
        let mut s = demo();
        let clips: Vec<_> = s.active_sequence().unwrap().tracks(kind)[0].items.iter().map(|c| c.id).collect();
        for clip in clips {
            for edge in ["in", "out"] {
                let params = json!({"effect": effect, "clip": clip.0, "edge": edge, "frames": 7});
                let before = s.project.to_json();
                let revision = s.revision;
                let (track, planned) = preview_transition(&s, &params, kind).unwrap();
                assert_eq!(s.project.to_json(), before);
                assert_eq!(s.revision, revision);
                let result = s.execute("effects.apply", params).unwrap();
                let applied =
                    s.active_sequence().unwrap().track(track).unwrap().transitions.iter().find(|t| Some(t.id.0) == result["transition"].as_u64()).unwrap();
                assert_eq!((applied.start, applied.duration, applied.from, applied.to), (planned.start, planned.duration, planned.from, planned.to));
                s.execute("edit.undo", json!({})).unwrap();
                assert_eq!(s.project.to_json(), before);
                s.execute("edit.redo", json!({})).unwrap();
                s.execute("edit.undo", json!({})).unwrap();
            }
        }
        assert!(preview_transition(&s, &json!({"effect": effect, "clip": u64::MAX}), kind).is_err());
        let track = s.active_sequence().unwrap().tracks(kind)[0].id;
        std::sync::Arc::make_mut(&mut s.project).sequence_mut(s.state.active_sequence.unwrap()).unwrap().track_mut(track).unwrap().locked = true;
        assert!(preview_transition(&s, &json!({"effect": effect, "clip": s.active_sequence().unwrap().track(track).unwrap().items[0].id.0}), kind).is_err());
    }
}

fn first_v1_clip(s: &Session) -> u64 {
    s.active_sequence().unwrap().video_tracks[0].items[0].id.0
}

fn video_effects() -> Vec<&'static filmcraft_project::EffectDef> {
    effect_defs().iter().filter(|d| d.kind == EffectKind::Video && !d.intrinsic && !filmcraft_project::graphic::is_layer_id(d.id)).collect()
}

#[test]
fn effects_list_reports_folders_and_badges() {
    let mut s = demo();
    let list = s.execute("effects.list", json!({})).unwrap();
    let arr = list.as_array().unwrap();
    let find = |id: &str| arr.iter().find(|e| e["id"] == id).cloned().unwrap_or_else(|| panic!("{id} not listed"));
    let wsz = find("warp_stabilizer");
    assert_eq!(wsz["folder"], "Distort");
    assert_eq!(wsz["category"], json!(["Video Effects", "Distort"]));
    assert_eq!(find("vr_rotate_sphere")["folder"], "Immersive Video");
    assert_eq!(find("crop")["category"], json!(["Legacy", "Video Effects"]));
    assert_eq!(find("luma_key")["badges"], json!({"accelerated": true, "float32": true, "yuv": true}));
    assert_eq!(find("lens_flare")["folder"], "Lights & Glows");
    let n =
        arr.iter().filter(|e| e["kind"] == "Video" && e["category"][0] == "Video Effects" && e["folder"] != "Obsolete" && e["folder"] != Value::Null).count();
    assert_eq!(find("fill")["folder"], "Generate");
    assert_eq!(n, 94, "the 93 existing Video Effects plus Fill");
}

#[test]
fn every_video_effect_applies_by_id_and_name_and_renders() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    for d in video_effects() {
        s.execute("effects.apply", json!({"clips": [clip], "effect": d.id})).unwrap_or_else(|e| panic!("{}: {e}", d.id));
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
        let inst = it.effects.iter().find(|e| e.effect == d.id).unwrap_or_else(|| panic!("{} not on the clip", d.id));
        // auto points were resolved against the frame
        for (k, p) in &inst.params {
            if let Some(v) = p.value.as_vec2() {
                assert!(v.x.is_finite() && v.y.is_finite(), "{}.{k} unresolved", d.id);
            }
        }
        if !matches!(d.id, "warp_stabilizer" | "auto_reframe" | "echo") {
            let img = s.render_program(0.125).unwrap();
            assert!(img.px.iter().all(|v| v.is_finite()), "{} rendered non-finite pixels", d.id);
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effects.iter().all(|e| e.effect != d.id), "{} undo", d.id);
        // by display name (MCP / CLI agents use either)
        s.execute("effects.apply", json!({"clips": [clip], "effect": d.name})).unwrap_or_else(|e| panic!("{} by name: {e}", d.name));
        s.execute("edit.undo", json!({})).unwrap();
    }
}

/// #6340: the hidden `reference_sign` flag is not a parameter. `effects.setParam` refuses it on a
/// new VR Projection, and Reset keeps an instance saved before the change without it, so its
/// keyframed Pan turns the old way after the reset as before.
#[test]
fn reset_and_set_param_leave_the_vr_projection_pan_sign_alone() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "vr_projection"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    assert!(s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "reference_sign", "value": false})).is_err());
    let flag = |s: &crate::Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params.get("reference_sign").cloned();
    assert_eq!(flag(&s).map(|p| p.value), Some(ParamValue::Bool(true)));
    // an instance saved before the change: no flag, Pan keyframed
    let keys = s
        .edit_sequence("Old VR Projection", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            let start = it.source_in;
            let e = &mut it.effects[idx];
            e.params.remove("reference_sign");
            let pan = e.params.get_mut("pan").unwrap();
            pan.keyframes = vec![
                filmcraft_project::Keyframe::new(start, ParamValue::Float(0.0)),
                filmcraft_project::Keyframe::new(start + filmcraft_time::Tick::from_seconds_f64(1.0), ParamValue::Float(90.0)),
            ];
            Ok(pan.keyframes.iter().map(|k| k.time).collect::<Vec<_>>())
        })
        .unwrap();
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    assert!(flag(&s).is_none(), "Reset gave the saved instance the new direction");
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    let kept: Vec<_> = it.effects[idx].params["pan"].keyframes.iter().map(|k| k.time).collect();
    assert!(keys.iter().all(|t| kept.contains(t)), "{keys:?} not in {kept:?}");
}

/// #6331: the hidden `reference_sign` flag is not a parameter. `effects.setParam` refuses it on a
/// new 3D Rotate, and Reset keeps an instance saved before the change without it, so its
/// keyframed X and Y Rotation tilt the old way after the reset as before.
#[test]
fn reset_and_set_param_leave_the_rotate_3d_tilt_sign_alone() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "rotate_3d"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    assert!(s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "reference_sign", "value": false})).is_err());
    let flag = |s: &crate::Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params.get("reference_sign").cloned();
    assert_eq!(flag(&s).map(|p| p.value), Some(ParamValue::Bool(true)));
    // an instance saved before the change: no flag, X and Y Rotation keyframed
    let keys = s
        .edit_sequence("Old 3D Rotate", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            let start = it.source_in;
            let e = &mut it.effects[idx];
            e.params.remove("reference_sign");
            for axis in ["rot_x", "rot_y"] {
                e.params.get_mut(axis).unwrap().keyframes = vec![
                    filmcraft_project::Keyframe::new(start, ParamValue::Float(0.0)),
                    filmcraft_project::Keyframe::new(start + filmcraft_time::Tick::from_seconds_f64(1.0), ParamValue::Float(30.0)),
                ];
            }
            Ok(e.params["rot_x"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>())
        })
        .unwrap();
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    assert!(flag(&s).is_none(), "Reset gave the saved instance the new direction");
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    for axis in ["rot_x", "rot_y"] {
        let kept: Vec<_> = it.effects[idx].params[axis].keyframes.iter().map(|k| k.time).collect();
        assert!(keys.iter().all(|t| kept.contains(t)), "{axis}: {keys:?} not in {kept:?}");
    }
}

/// #1545: `effects.apply` reports each instance it added (clip, index, effect id), like
/// `timeline.place` reports its clips, so agents need no `sequence_inspect` round trip.
#[test]
fn effects_apply_reports_where_each_instance_landed() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let applied = r["applied"].as_array().unwrap();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0]["clip"].as_u64(), Some(clip));
    assert_eq!(applied[0]["effect"], "gaussian_blur");
    let idx = applied[0]["index"].as_u64().unwrap() as usize;
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    assert_eq!(it.effects.get(idx).map(|e| e.effect.as_str()), Some("gaussian_blur"), "index addresses the new instance");
    // the index is usable straight away
    s.execute("effects.remove", json!({"clip": clip, "index": idx})).unwrap();
    assert!(s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effects.iter().all(|e| e.effect != "gaussian_blur"));

    // several clips: one entry per instance, each with its own clip id
    let clips: Vec<u64> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id.0).collect();
    assert!(clips.len() >= 2, "demo project has several V1 clips");
    let r = s.execute("effects.apply", json!({"clips": clips, "effect": "invert"})).unwrap();
    let got: Vec<u64> = r["applied"].as_array().unwrap().iter().map(|a| a["clip"].as_u64().unwrap()).collect();
    assert_eq!(got, clips);

    // audio effects report the (retargeted) audio clip, not the video clip that was passed
    let video = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [video], "effect": "parametric_eq"})).unwrap();
    let a = &r["applied"].as_array().unwrap()[0];
    let target = a["clip"].as_u64().unwrap();
    let (track, item) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(target)).unwrap();
    assert_eq!(s.active_sequence().unwrap().track(track).unwrap().kind, filmcraft_project::TrackKind::Audio);
    assert_eq!(item.effects.get(a["index"].as_u64().unwrap() as usize).map(|e| e.effect.as_str()), Some("parametric_eq"));
}

#[test]
fn new_effect_params_are_settable_and_keyframable() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Turbulent Displace"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "turbulent_displace", "param": "amount", "value": 120.0})).unwrap();
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "turbulent_displace", "param": "evolution"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "simple_text"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "simple_text", "param": "text", "value": "Hello"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "corner_pin"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "corner_pin", "param": "upper_left", "value": [100.0, 50.0]})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.clone();
    let td = it.effect("turbulent_displace").unwrap();
    assert_eq!(td.param("amount").unwrap().value.as_f64(), Some(120.0));
    assert!(td.param("evolution").unwrap().is_animated() || !td.param("evolution").unwrap().keyframes.is_empty());
    assert!(matches!(&it.effect("simple_text").unwrap().param("text").unwrap().value, filmcraft_project::ParamValue::Text(t) if t == "Hello"));
    let img = s.render_program(0.125).unwrap();
    assert!(img.px.iter().all(|v| v.is_finite()));
}

#[test]
fn ultra_key_setting_writes_aggressive_parameters() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "ultra_key"})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "ultra_key", "param": "setting", "value": 2})).unwrap();
    let e = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1.effect("ultra_key").unwrap();
    assert_eq!(e.param("tolerance").unwrap().value.as_f64(), Some(90.0));
    assert_eq!(e.param("pedestal").unwrap().value.as_f64(), Some(50.0));
    assert_eq!(e.param("choke").unwrap().value.as_f64(), Some(10.0));
    assert_eq!(e.param("contrast").unwrap().value.as_f64(), Some(10.0));
}

/// #2679: a value outside a parameter's range (the `min`/`max` `effects.list` publishes) is
/// refused with the range, not saved: gamma 1.1 meant as a factor turned the frame black.
#[test]
fn set_param_refuses_values_outside_the_range() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("effects.apply", json!({"clips": [clip], "effect": "levels"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "lumetri"})).unwrap();
    let before = s.project.to_json();
    let undo = s.history.undo.len();
    for (effect, param, value) in
        [("levels", "gamma", 1.1), ("lumetri", "saturation", 500.0), ("lumetri", "vibrance", -300.0), ("opacity", "opacity", 250.0), ("motion", "scale", -50.0)]
    {
        let e = s.execute("effects.setParam", json!({"clip": clip, "effect": effect, "param": param, "value": value})).unwrap_err().to_string();
        assert!(e.contains("must be between"), "{effect}.{param} = {value}: {e}");
    }
    assert_eq!(s.project.to_json(), before, "nothing was saved");
    assert_eq!(s.history.undo.len(), undo);
    // the ends of the range and values inside it still go in
    s.execute("effects.setParam", json!({"clip": clip, "effect": "levels", "param": "gamma", "value": 110})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 100})).unwrap();
    s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 0})).unwrap();
}

/// #3455: a transition's requested duration can be longer than the clips around its cut can
/// hold (a crossfade next to a few-frames clip). The preview clamps it to what the cut
/// supports — the same invariant `edit::transitions::set_span` keeps when a transition is
/// resized: a centered crossfade spends half its length on each side of the cut, a fade to
/// or from nothing spends it all on its one side.
#[test]
fn transition_duration_is_clamped_to_what_the_cut_supports() {
    use crate::commands::preview_transition;
    use filmcraft_project::TrackKind;
    use filmcraft_time::Tick;

    let mut s = demo();
    let sid = s.state.active_sequence.unwrap();
    let frame = s.sequence_rate().tick_of(1);
    let track = s.active_sequence().unwrap().video_tracks[0].id;
    let clips: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| c.id).collect();
    assert!(clips.len() >= 2, "the demo project needs at least two V1 clips for this test");
    let (first_start, second_end) = {
        let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().track_mut(track).unwrap().items;
        items[0].duration = frame.mul_ratio(3, 1);
        let cut = items[0].end();
        items[1].start = cut;
        (items[0].start, items[1].end())
    };

    // Crossfade at the cut between the 3-frame clip and its neighbour: the short side
    // caps a centered transition at 2 x 3 frames.
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 999}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, frame.mul_ratio(6, 1), "clamped to twice the short side of the cut");
    assert!(planned.start >= first_start && planned.start + planned.duration <= second_end, "the clamped transition stays inside the clips");

    // The same cut with a request that fits is untouched.
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 4}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, frame.mul_ratio(4, 1));

    // A fade to nothing on the last clip's out edge can be at most that clip's own length.
    let (last, last_duration) = {
        let items = &s.active_sequence().unwrap().track(track).unwrap().items;
        (items.last().unwrap().id, items.last().unwrap().duration)
    };
    let (_, planned) = preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": last.0, "edge": "out", "frames": 9999}), TrackKind::Video).unwrap();
    assert_eq!(planned.duration, last_duration, "a one-sided fade is clamped to its clip");
    let items = s.active_sequence().unwrap().track(track).unwrap().items.clone();
    let last = items.last().unwrap();
    assert_eq!(planned.start + planned.duration, last.end());

    // A cut whose clips are shorter than a frame is refused instead of creating a
    // zero-length transition.
    let items = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(sid).unwrap().track_mut(track).unwrap().items;
    items[1].duration = Tick(0);
    let err =
        preview_transition(&s, &json!({"effect": "cross_dissolve", "clip": clips[1].0, "edge": "in", "frames": 5}), TrackKind::Video).unwrap_err().to_string();
    assert!(err.contains("no room for a transition"), "{err}");
}

/// Warp Stabilizer is button-driven: applying it analyse nothing, the Stabilize command runs the
/// analysis, and touching any other parameter stops it and clears the flag (the button is needed
/// again). Stop clears the flag in one step.
#[test]
fn warp_stabilizer_is_button_driven_and_parameter_changes_stop_it() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "warp_stabilizer"})).unwrap();
    let idx = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().position(|e| e.effect == "warp_stabilizer").unwrap();
    let flag = |s: &Session| {
        s.active_sequence()
            .and_then(|q| q.find_item(ClipId(clip)))
            .and_then(|(_, it)| it.effects[idx].params.get("stabilize").map(|p| matches!(p.value, ParamValue::Bool(true))))
            .unwrap_or(false)
    };
    let analysis = |s: &Session| s.active_sequence().and_then(|q| q.find_item(ClipId(clip))).and_then(|(_, it)| it.effects[idx].analysis.clone());
    assert!(!flag(&s), "applying the effect does not analyse anything");
    assert!(analysis(&s).is_none());
    // the Stabilize button (wait: the test needs the result now) analyses and keeps the flag on
    let r = s.execute("effects.stabilize", json!({"clip": clip, "effect": idx, "wait": true})).unwrap();
    assert_eq!(r["effect"], idx);
    assert!(r["frames"].as_u64().unwrap() > 0);
    assert!(flag(&s));
    // the finished analysis is saved in the effect, tied to the clip it describes
    let saved = analysis(&s).expect("the analysis is stored in the project");
    assert!(!saved.steps.is_empty());
    assert!(saved.width > 0 && saved.height > 0);
    let item = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    assert_eq!(saved.clip, filmcraft_render::vfx::clip_key(&item));
    // it survives a project round trip (reopening on this or another computer)
    let bytes = filmcraft_format::encode(&s.project, false);
    let back = filmcraft_format::decode(&bytes).unwrap().project;
    let reopened = back.sequence(s.state.active_sequence.unwrap()).unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].analysis.clone();
    assert_eq!(reopened, Some(saved), "the saved analysis is written to the project file");
    // touching any other parameter stops it, clears the flag and drops the analysis
    s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "smoothness", "value": 60.0})).unwrap();
    assert!(!flag(&s));
    assert!(analysis(&s).is_none());
    // the button can start it again; Stop clears the flag and the analysis
    s.execute("effects.stabilize", json!({"clip": clip, "effect": idx, "wait": true})).unwrap();
    assert!(flag(&s));
    assert!(analysis(&s).is_some());
    s.execute("effects.stopStabilize", json!({"clip": clip, "effect": idx})).unwrap();
    assert!(!flag(&s));
    assert!(analysis(&s).is_none());
    // not a Warp Stabilizer effect
    s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    assert!(s.execute("effects.stabilize", json!({"clip": clip, "effect": "gaussian_blur", "wait": true})).is_err());
}

/// #6510: Fill Alpha and Fill Color belong to the reference model. An instance saved before it
/// (no flag, no Fill fields) refuses them in `effects.setParam` with a message saying so, and Reset
/// does not add them; a new instance takes both.
#[test]
fn lens_distortion_fill_controls_are_for_new_instances_only() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "lens_distortion"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "fill_alpha", "value": false})).unwrap();
    let params = |s: &crate::Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params.clone();
    assert_eq!(params(&s)["fill_alpha"].value, ParamValue::Bool(false));
    s.edit_sequence("Old Lens Distortion", |q, _, _| {
        let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
        for k in ["reference_sign", "fill_alpha", "fill_color"] {
            it.effects[idx].params.remove(k);
        }
        Ok(())
    })
    .unwrap();
    for (param, value) in [("fill_alpha", json!(false)), ("fill_color", json!([0.0, 0.0, 1.0, 1.0]))] {
        let err = s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": param, "value": value})).unwrap_err();
        assert!(err.to_string().contains("new Lens Distortion instances only"), "{err}");
    }
    s.execute("effects.reset", json!({"clip": clip, "index": idx})).unwrap();
    let after = params(&s);
    assert!(after.contains_key("curvature") && !after.contains_key("fill_alpha") && !after.contains_key("fill_color"), "{:?}", after.keys());
}

/// #6510: Fill Alpha takes no new keys, and an older file's keys can still be removed.
/// Motion keeps its existing automation behavior.
#[test]
fn lens_distortion_fill_alpha_refuses_new_keys_and_allows_removing_old_ones() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "lens_distortion"})).unwrap();
    let idx = r["applied"][0]["index"].as_u64().unwrap() as usize;
    let keys = |s: &crate::Session| s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx].params["fill_alpha"].keyframes.len();
    for cmd in ["effects.toggleAnimation", "effects.addKeyframe"] {
        for mask in [serde_json::Value::Null, json!("0")] {
            let err = s.execute(cmd, json!({"clip": clip, "effect": idx, "param": "fill_alpha", "mask": mask})).unwrap_err();
            assert!(err.to_string().contains("cannot be animated"), "{cmd}: {err}");
            assert_eq!(keys(&s), 0, "{cmd}");
        }
    }
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "motion", "param": "uniform_scale"})).unwrap();
    let (_, item) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    let motion = item.effects.iter().find(|e| e.effect == "motion").unwrap();
    assert!(motion.params["uniform_scale"].is_animated());
    // a key from an older file: Toggle Animation removes it, and so does Delete Keyframe
    let plant = |s: &mut crate::Session| {
        s.edit_sequence("Old keys", |q, _, _| {
            let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
            it.effects[idx].params.get_mut("fill_alpha").unwrap().put_keyframe(filmcraft_time::Tick(0), ParamValue::Bool(false));
            Ok(())
        })
        .unwrap();
    };
    plant(&mut s);
    assert_eq!(keys(&s), 1);
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": idx, "param": "fill_alpha"})).unwrap();
    assert_eq!(keys(&s), 0);
    plant(&mut s);
    s.execute("effects.deleteKeyframe", json!({"clip": clip, "effect": idx, "param": "fill_alpha", "mediaTime": 0})).unwrap();
    assert_eq!(keys(&s), 0);
}

/// A value set, or the stopwatch clicked, with the playhead on the cut after a clip or later keys
/// the clip's last frame, as Effect Controls shows it, never the tick before the clip's end that is
/// on no frame (a second key two points from the last frame's, which the last frame never shows).
#[test]
fn keys_made_past_the_clip_end_land_on_its_last_frame() {
    use filmcraft_time::Tick;
    let item = |s: &Session, c: u64| s.active_sequence().unwrap().find_item(ClipId(c)).unwrap().1.clone();
    let keys = |it: &filmcraft_project::TrackItem, effect: &str, param: &str| -> Vec<Tick> {
        it.effect(effect).unwrap().param(param).unwrap().keyframes.iter().map(|k| k.time).collect()
    };
    // a video clip: the playhead on its cut, then ten frames past it
    for past in [0, 10] {
        let mut s = demo();
        let clip = first_v1_clip(&s);
        let rate = s.sequence_rate();
        let it = item(&s, clip);
        s.set_playhead(it.end() + Tick(rate.frame_duration().0 * past));
        assert!(s.playhead() >= it.end());
        s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "opacity", "param": "opacity"})).unwrap();
        s.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
        let it = item(&s, clip);
        let last = rate.snap(it.end() - Tick(1));
        assert!(last > it.start && last < it.end());
        assert_eq!(keys(&it, "opacity", "opacity"), vec![it.effect_time_at(last)], "playhead {past} frames past the end");
        let shown = it.effect("opacity").unwrap().param("opacity").unwrap().value_at(it.effect_time_at(last));
        assert_eq!(shown.as_f64(), Some(40.0));
        // Add/Remove Keyframe from the same playhead finds that key and removes it
        let r = s.execute("effects.addKeyframe", json!({"clip": clip, "effect": "opacity", "param": "opacity"})).unwrap();
        assert_eq!(r["added"], json!(false), "{r}");
        assert!(keys(&item(&s, clip), "opacity", "opacity").is_empty());
    }
    // an audio clip whose end stands between two frames (the last one: no transition on its Out edge)
    let mut s = demo();
    let rate = s.sequence_rate();
    let frame = rate.frame_duration();
    let clip = s.active_sequence().unwrap().audio_tracks[0].items.last().unwrap().id.0;
    s.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "regular", "delta": -(frame.0 / 3)})).unwrap();
    let it = item(&s, clip);
    s.set_playhead(it.end() + Tick(frame.0 * 10));
    s.execute("effects.setParam", json!({"clip": clip, "effect": "volume", "param": "level", "value": -6.0, "keyframe": true})).unwrap();
    let it = item(&s, clip);
    let last = rate.snap(it.end() - Tick(1)).max(it.start);
    assert_eq!(keys(&it, "volume", "level"), vec![it.effect_time_at(last)]);
    assert_eq!(rate.snap(last), last);
}

/// The media times of the keys on `param` of effect `idx` of a clip (`mask`: of that mask).
fn key_times(s: &Session, clip: u64, idx: usize, mask: Option<usize>, param: &str) -> Vec<filmcraft_time::Tick> {
    let e = &s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[idx];
    let prm = match mask {
        Some(m) if param == "path" => &e.masks[m].path,
        Some(m) if param == "feather" => &e.masks[m].feather,
        _ => &e.params[param],
    };
    prm.keyframes.iter().map(|k| k.time).collect()
}

fn effect_at(s: &Session, clip: u64, effect: &str) -> usize {
    s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.iter().position(|e| e.effect == effect).unwrap()
}

/// The start of the clip's last frame and the media time a key there has; the playhead goes ten
/// frames past the clip's end.
fn park_past_end(s: &mut Session, clip: u64) -> (filmcraft_time::Tick, filmcraft_time::Tick) {
    let rate = s.sequence_rate();
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    let last = rate.snap(it.end() - filmcraft_time::Tick(1));
    s.set_playhead(it.end() + filmcraft_time::Tick(rate.frame_duration().0 * 10));
    (last, it.source_time_at(last))
}

/// Mask, graphic, template, nudge, Essential Sound and Clip Mixer edits past a clip's end change the
/// key on its last frame; none adds a second one a tick before the clip's end.
#[test]
fn playhead_edits_past_the_clip_end_change_the_last_frames_key() {
    // graphic layers
    for (cmd, param, params) in [
        ("graphics.set", "position", json!({"props": {"position": [10.0, 20.0]}})),
        ("graphics.setText", "text", json!({"text": "longer"})),
        ("graphics.moveLayers", "position", json!({"delta": [5.0, 0.0]})),
        ("graphics.nudgeRight", "position", json!({})),
        ("graphics.fontSizeUp", "size", json!({})),
        ("graphics.leadingUp", "leading", json!({})),
        ("graphics.alignFrame.left", "position", json!({})),
        ("graphics.setTextType", "box_width", json!({"type": "paragraph"})),
    ] {
        let mut s = demo();
        let made = s.execute("graphics.newText", json!({"text": "Hi"})).unwrap();
        let clip = made["clip"].as_u64().unwrap();
        let idx = effect_at(&s, clip, filmcraft_project::graphic::TEXT_LAYER);
        let (last, media) = park_past_end(&mut s, clip);
        let value = match param {
            "position" => json!([1.0, 2.0]),
            "text" => json!("Hi"),
            "box_width" => json!(0),
            _ => json!(1),
        };
        s.execute("graphics.set", json!({"clip": clip, "time": last.0, "keyframe": true, "props": {param: value}})).unwrap();
        assert_eq!(key_times(&s, clip, idx, None, param), vec![media], "{cmd}: the key to start from");
        s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
        s.execute(cmd, params).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        assert_eq!(key_times(&s, clip, idx, None, param), vec![media], "{cmd}");
    }
    // masks
    for (cmd, param, params) in [
        ("masks.set", "feather", json!({"feather": 30.0})),
        ("masks.translate", "path", json!({"delta": [5.0, 0.0]})),
        ("masks.moveVertex", "path", json!({"vertex": 0, "delta": [5.0, 0.0]})),
    ] {
        let mut s = demo();
        let clip = first_v1_clip(&s);
        s.execute("masks.add", json!({"clip": clip, "effect": "opacity"})).unwrap();
        let idx = effect_at(&s, clip, "opacity");
        let (last, media) = park_past_end(&mut s, clip);
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": "opacity", "mask": 0, "param": param, "time": last.0})).unwrap();
        let mut params = params;
        params["clip"] = json!(clip);
        params["mask"] = json!(0);
        s.execute(cmd, params).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        assert_eq!(key_times(&s, clip, idx, Some(0), param), vec![media], "{cmd}");
    }
    // a video clip's Motion position
    for cmd in ["graphics.nudgeRight", "graphics.alignFrame.left"] {
        let mut s = demo();
        let clip = first_v1_clip(&s);
        let idx = effect_at(&s, clip, "motion");
        let (last, media) = park_past_end(&mut s, clip);
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": "motion", "param": "position", "time": last.0})).unwrap();
        s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
        s.execute(cmd, json!({})).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        assert_eq!(key_times(&s, clip, idx, None, "position"), vec![media], "{cmd} on a video clip");
    }
    // audio: Essential Sound's Pan, the Clip Mixer's fader set, and one let go after playback left
    for (cmd, effect, param) in [("essentialSound.set", "panner", "balance"), ("clipMixer.set", "volume", "level"), ("clipMixer.release", "volume", "level")] {
        let mut s = demo();
        let (track, it) = {
            let t = &s.active_sequence().unwrap().audio_tracks[0];
            (t.id.0, t.items[0].clone())
        };
        let clip = it.id.0;
        s.execute("essentialSound.setType", json!({"clips": [clip], "type": "sfx"})).unwrap();
        let idx = effect_at(&s, clip, effect);
        let (last, media) = park_past_end(&mut s, clip);
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": effect, "param": param, "time": last.0})).unwrap();
        match cmd {
            "essentialSound.set" => {
                s.execute(cmd, json!({"clips": [clip], "values": {"pan.enabled": true, "pan.value": 30.0}})).unwrap();
            }
            "clipMixer.set" => {
                s.execute(cmd, json!({"clip": clip, "value": -6.0})).unwrap();
            }
            _ => {
                let past = s.playhead();
                s.execute("clipMixer.setMode", json!({"track": track, "mode": "Touch"})).unwrap();
                s.execute("clipMixer.touch", json!({"track": track, "lane": "volume", "value": -6.0, "time": it.start.0})).unwrap();
                s.execute(cmd, json!({"track": track, "lane": "volume", "time": past.0})).unwrap();
            }
        }
        assert_eq!(key_times(&s, clip, idx, None, param), vec![media], "{cmd}");
    }
}

/// A project made before this can hold a second key a tick before the clip's end. Past the end,
/// everything that reports or saves a value takes the last frame's, not that one's.
#[test]
fn values_read_past_the_clip_end_are_the_last_frames() {
    use filmcraft_time::Tick;
    let mut s = demo();
    let made = s.execute("graphics.newText", json!({"text": "Hi"})).unwrap();
    let clip = made["clip"].as_u64().unwrap();
    let (last, _) = park_past_end(&mut s, clip);
    let end = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.end();
    for (time, x) in [(last, 100.0), (end - Tick(1), 500.0)] {
        s.execute("graphics.set", json!({"clip": clip, "time": time.0, "keyframe": true, "props": {"position": [x, 0.0]}})).unwrap();
    }
    let listed = s.execute("graphics.list", json!({"clip": clip})).unwrap();
    assert_eq!(listed["layers"][0]["position"][0], json!(100.0), "{listed}");
    // a move adds its distance to the position shown, not to the older key's
    s.execute("graphics.moveLayers", json!({"clip": clip, "delta": [5.0, 0.0]})).unwrap();
    let listed = s.execute("graphics.list", json!({"clip": clip})).unwrap();
    assert_eq!(listed["layers"][0]["position"][0], json!(105.0), "{listed}");

    let clip = first_v1_clip(&s);
    s.execute("masks.add", json!({"clip": clip, "effect": "opacity"})).unwrap();
    let (last, _) = park_past_end(&mut s, clip);
    let end = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.end();
    for (time, x) in [(last, 10.0), (end - Tick(1), 50.0)] {
        let at = json!({"clip": clip, "effect": "opacity", "mask": 0, "param": "feather", "time": time.0});
        s.execute("effects.addKeyframe", at).unwrap();
        s.execute("masks.set", json!({"clip": clip, "mask": 0, "time": time.0, "feather": x})).unwrap();
    }
    let listed = s.execute("masks.list", json!({"clip": clip})).unwrap();
    assert_eq!(listed["masks"][0]["feather"], json!(10.0), "{listed}");
}

/// A graphics template's property, the mask tracker, Character Style, the template's and Essential
/// Sound's reports and a saved preset all work from the clip's last frame too.
#[test]
fn templates_tracking_and_reports_past_the_clip_end_use_its_last_frame() {
    use filmcraft_time::Tick;
    let item = |s: &Session, c: u64| s.active_sequence().unwrap().find_item(ClipId(c)).unwrap().1.clone();

    // Change Template Property, and what the template reports
    let mut s = demo();
    let list = s.execute("graphics.template.list", json!({})).unwrap();
    let id = list.as_array().unwrap().iter().find(|t| t["controls"].as_array().unwrap().iter().any(|c| c["param"] == "text")).unwrap()["id"].clone();
    let clip = s.execute("graphics.template.apply", json!({"template": id})).unwrap()["clip"].as_u64().unwrap();
    let controls = s.execute("graphics.template.controls", json!({"clip": clip})).unwrap();
    let control = controls["controls"].as_array().unwrap().iter().find(|c| c["param"] == "text").unwrap().clone();
    let name = control["id"].as_str().unwrap().to_string();
    let (last, media) = park_past_end(&mut s, clip);
    let end = item(&s, clip).end();
    let layer = control["layer"].as_u64().unwrap();
    let is_it = |e: &filmcraft_project::EffectInstance| e.layer.as_ref().is_some_and(|x| x.uid == layer);
    let idx = item(&s, clip).effects.iter().position(is_it).unwrap();
    let layer_i = filmcraft_project::graphic::layer_indices(&item(&s, clip).effects).iter().position(|&i| i == idx).unwrap();
    s.execute("graphics.set", json!({"clip": clip, "layer": layer_i, "time": last.0, "keyframe": true, "props": {"text": "one"}})).unwrap();
    s.execute("graphics.template.set", json!({"clip": clip, "control": name, "value": "two"})).unwrap();
    assert_eq!(key_times(&s, clip, idx, None, "text"), vec![media], "template property");
    s.execute("graphics.set", json!({"clip": clip, "layer": layer_i, "time": (end - Tick(1)).0, "keyframe": true, "props": {"text": "older"}})).unwrap();
    let controls = s.execute("graphics.template.controls", json!({"clip": clip})).unwrap();
    let shown = controls["controls"].as_array().unwrap().iter().find(|c| c["id"] == control["id"]).unwrap()["value"].clone();
    assert_eq!(shown, json!("two"), "{controls}");
    // Character Style counts the characters of the text shown, not of the older key
    let styled = s.execute("graphics.setCharStyle", json!({"clip": clip, "layer": layer_i, "style": {"stroke": true}})).unwrap();
    assert_eq!(styled["styles"][0]["end"], json!(3), "{styled}");

    // mask tracking starts from the last frame, so its keys stand on frames
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("masks.add", json!({"clip": clip, "effect": "opacity"})).unwrap();
    let idx = effect_at(&s, clip, "opacity");
    let (_, media) = park_past_end(&mut s, clip);
    s.execute("masks.track", json!({"clip": clip, "mask": 0, "direction": "backward", "frames": 2, "wait": true})).unwrap();
    let keys = key_times(&s, clip, idx, Some(0), "path");
    assert_eq!(keys.last(), Some(&media), "{keys:?}");
    assert_eq!(keys.len(), 3, "the start and both tracked frames: {keys:?}");

    // Essential Sound's level and a preset saved without keyframes
    let mut s = demo();
    let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    s.execute("essentialSound.setType", json!({"clips": [clip], "type": "dialogue"})).unwrap();
    let (last, _) = park_past_end(&mut s, clip);
    let end = item(&s, clip).end();
    for (time, db) in [(last, -3.0), (end - Tick(1), -9.0)] {
        let at = json!({"clip": clip, "effect": "volume", "param": "level", "time": time.0});
        s.execute("effects.addKeyframe", at).unwrap();
        s.execute("effects.setParam", json!({"clip": clip, "effect": "volume", "param": "level", "value": db, "time": time.0})).unwrap();
    }
    let seen = s.execute("essentialSound.inspect", json!({"clips": [clip]})).unwrap();
    assert_eq!(seen["clips"][0]["volumeDb"], json!(-3.0), "{seen}");

    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let idx = effect_at(&s, clip, "gaussian_blur");
    let (last, _) = park_past_end(&mut s, clip);
    let end = item(&s, clip).end();
    for (time, v) in [(last, 10.0), (end - Tick(1), 50.0)] {
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": idx, "param": "blurriness", "time": time.0})).unwrap();
        s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "blurriness", "value": v, "time": time.0})).unwrap();
    }
    s.execute("presets.save", json!({"clip": clip, "name": "at the end", "effects": [idx], "keyframes": "none"})).unwrap();
    let other = s.active_sequence().unwrap().video_tracks[0].items[1].id.0;
    s.execute("presets.apply", json!({"clips": [other], "preset": "at the end"})).unwrap();
    let saved = &item(&s, other).effects[effect_at(&s, other, "gaussian_blur")].params["blurriness"].value;
    assert_eq!(saved.as_f64(), Some(10.0));
}

/// Reset Effect and Reset Parameter past a clip's end change the last frame's key, and Export LUT
/// samples the grade there.
#[test]
fn resets_and_lut_export_past_the_clip_end_use_its_last_frame() {
    for cmd in ["effects.reset", "effects.resetParam"] {
        let mut s = demo();
        let clip = first_v1_clip(&s);
        let idx = effect_at(&s, clip, "opacity");
        let (last, media) = park_past_end(&mut s, clip);
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": "opacity", "param": "opacity", "time": last.0})).unwrap();
        s.execute(cmd, json!({"clip": clip, "index": idx, "effect": "opacity", "param": "opacity"})).unwrap();
        assert_eq!(key_times(&s, clip, idx, None, "opacity"), vec![media], "{cmd}");
    }

    let dir = std::env::temp_dir().join(format!("filmcraft-held-lut-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "lumetri"})).unwrap();
    let idx = effect_at(&s, clip, "lumetri");
    let (last, _) = park_past_end(&mut s, clip);
    let past = s.playhead();
    let end = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.end();
    for (time, v) in [(last, 1.0), (end - filmcraft_time::Tick(1), -1.0)] {
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": idx, "param": "exposure", "time": time.0})).unwrap();
        s.execute("effects.setParam", json!({"clip": clip, "effect": idx, "param": "exposure", "value": v, "time": time.0})).unwrap();
    }
    let export = |s: &mut Session, at: filmcraft_time::Tick, name: &str| {
        s.set_playhead(at);
        let path = dir.join(name);
        s.execute("lumetri.exportCube", json!({"clip": clip, "path": path.to_string_lossy(), "size": 5})).unwrap();
        std::fs::read_to_string(path).unwrap()
    };
    let on_last = export(&mut s, last, "last.cube");
    let beyond = export(&mut s, past, "past.cube");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(on_last, beyond);
}
