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

/// The sliders Ultra Key's presets fill.
const ULTRA_SLIDERS: [&str; 13] =
    ["transparency", "highlight", "shadow", "tolerance", "pedestal", "choke", "soften", "contrast", "mid_point", "desaturate", "range", "spill", "spill_luma"];

/// Ultra Key on the first V1 clip, over a gradient of greens so that every stage of the key has pixels to work on.
/// Gives the clip and the index of the key.
fn keyed_greens() -> (Session, u64, usize) {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "four_color_gradient"})).unwrap();
    for (param, color) in [("c1", "#00cc33"), ("c2", "#8ce673"), ("c3", "#005919"), ("c4", "#809980")] {
        s.execute("effects.setParam", json!({"clip": clip, "effect": "four_color_gradient", "param": param, "value": color})).unwrap();
    }
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "ultra_key"})).unwrap();
    let key = r["applied"][0]["index"].as_u64().unwrap() as usize;
    (s, clip, key)
}

fn rows(setting: u32) -> &'static [(&'static str, f64)] {
    filmcraft_project::effect::ultra_key_setting(setting).unwrap()
}

fn row(setting: u32, id: &str) -> f64 {
    rows(setting).iter().find(|(k, _)| *k == id).unwrap().1
}

/// A value well away from the one the preset has.
fn away(setting: u32, id: &str) -> f64 {
    let v = row(setting, id);
    if v >= 50.0 { v - 40.0 } else { v + 40.0 }
}

/// Puts the instance under `setting` with stored sliders that differ from the preset's, as an imported one can have:
/// the preset is what renders.
fn preset_over_stale_values(s: &mut Session, clip: u64, key: usize, setting: u32) {
    s.edit_sequence("Stale values", |q, _, _| {
        let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
        let e = &mut it.effects[key];
        e.params.get_mut("setting").unwrap().value = ParamValue::Choice(setting);
        for id in ULTRA_SLIDERS {
            e.params.insert(id.to_string(), filmcraft_project::Param::new(ParamValue::Float(1.0)));
        }
        Ok(())
    })
    .unwrap();
}

fn instance(s: &Session, clip: u64, key: usize) -> filmcraft_project::EffectInstance {
    s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects[key].clone()
}

fn setting_of(s: &Session, clip: u64, key: usize) -> ParamValue {
    instance(s, clip, key).params["setting"].value.clone()
}

fn picture(s: &Session) -> Vec<u32> {
    s.render_program(0.25).unwrap().px.iter().map(|v| v.to_bits()).collect()
}

/// Every slider but `but` holds the value of `setting`'s preset and has no keyframes.
fn assert_rows(s: &Session, clip: u64, key: usize, setting: u32, but: &str) {
    let e = instance(s, clip, key);
    for (id, v) in rows(setting).iter().filter(|(id, _)| *id != but) {
        assert_eq!(e.params[*id].value.as_f64(), Some(*v), "{id} under setting {setting}, after {but}");
        assert!(e.params[*id].keyframes.is_empty(), "{id}");
    }
}

fn set_ultra(s: &mut Session, clip: u64, key: usize, param: &str, value: Value) {
    s.execute("effects.setParam", json!({"clip": clip, "effect": key, "param": param, "value": value})).unwrap();
}

#[test]
fn every_ultra_key_slider_works_under_every_preset() {
    let (mut s, clip, key) = keyed_greens();
    assert_eq!(ULTRA_SLIDERS.len(), rows(0).len());
    for setting in 0..3 {
        for id in ULTRA_SLIDERS {
            preset_over_stale_values(&mut s, clip, key, setting);
            let project = s.project.to_json();
            let before = picture(&s);
            set_ultra(&mut s, clip, key, id, json!(away(setting, id)));
            assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3), "{id} under {setting}");
            assert_eq!(instance(&s, clip, key).params[id].value.as_f64(), Some(away(setting, id)));
            assert_rows(&s, clip, key, setting, id);
            // Mid Point is the pivot of Contrast, so it shows only with Contrast above 0
            if id == "mid_point" && row(setting, "contrast") == 0.0 {
                assert_eq!(picture(&s), before, "{id} under {setting} without contrast");
                set_ultra(&mut s, clip, key, "contrast", json!(60.0));
                let with_contrast = picture(&s);
                set_ultra(&mut s, clip, key, id, json!(row(setting, id)));
                assert_ne!(picture(&s), with_contrast, "{id} under {setting} with contrast");
                s.execute("edit.undo", json!({})).unwrap();
                s.execute("edit.undo", json!({})).unwrap();
            } else {
                assert_ne!(picture(&s), before, "{id} under {setting} does nothing");
            }
            let changed = s.project.to_json();
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(s.project.to_json(), project, "one undo, {id} under {setting}");
            assert_eq!(picture(&s), before);
            s.execute("edit.redo", json!({})).unwrap();
            assert_eq!(s.project.to_json(), changed);
            s.execute("edit.undo", json!({})).unwrap();
        }
    }
}

/// Leaving a preset keeps the picture: a slider set to the value it shows changes nothing seen, and the preset chosen
/// again afterwards gives its own values back. Settings other than the sliders leave the preset alone.
#[test]
fn leaving_an_ultra_key_preset_keeps_the_picture() {
    let (mut s, clip, key) = keyed_greens();
    for setting in 0..3 {
        preset_over_stale_values(&mut s, clip, key, setting);
        let before = picture(&s);
        set_ultra(&mut s, clip, key, "cc_saturation", json!(100.0));
        set_ultra(&mut s, clip, key, "output", json!(0));
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(setting));
        assert_eq!(instance(&s, clip, key).params["choke"].value.as_f64(), Some(1.0));
        set_ultra(&mut s, clip, key, "tolerance", json!(row(setting, "tolerance")));
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
        assert_eq!(picture(&s), before, "setting {setting}");
        set_ultra(&mut s, clip, key, "tolerance", json!(away(setting, "tolerance")));
        set_ultra(&mut s, clip, key, "setting", json!(setting));
        assert_rows(&s, clip, key, setting, "");
        assert_eq!(picture(&s), before, "setting {setting} chosen again");
    }
}

#[test]
fn a_dragged_ultra_key_slider_leaves_the_preset_in_one_undo_step() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 2);
    let project = s.project.to_json();
    for (value, begin) in [(60.0, true), (30.0, false)] {
        s.execute("effects.setParam", json!({"clip": clip, "effect": key, "param": "pedestal", "value": value, "merge": true, "begin": begin})).unwrap();
    }
    assert_eq!(instance(&s, clip, key).params["pedestal"].value.as_f64(), Some(30.0));
    assert_rows(&s, clip, key, 2, "pedestal");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), project);
}

/// A request that is refused leaves the preset and the stored values as they are.
#[test]
fn a_refused_value_leaves_the_ultra_key_preset() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 1);
    let project = s.project.to_json();
    assert!(s.execute("effects.setParam", json!({"clip": clip, "effect": key, "param": "choke", "value": 500.0})).is_err());
    assert_eq!(s.project.to_json(), project);
}

#[test]
fn only_the_ultra_key_that_was_changed_leaves_its_preset() {
    let (mut s, clip, key) = keyed_greens();
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "ultra_key"})).unwrap();
    let second = r["applied"][0]["index"].as_u64().unwrap() as usize;
    let other = s.active_sequence().unwrap().video_tracks[0].items[1].id.0;
    let r = s.execute("effects.apply", json!({"clips": [other], "effect": "ultra_key"})).unwrap();
    let on_other = r["applied"][0]["index"].as_u64().unwrap() as usize;
    let (first_before, other_before) = (instance(&s, clip, key), instance(&s, other, on_other));
    set_ultra(&mut s, clip, second, "soften", json!(20.0));
    assert_eq!(setting_of(&s, clip, second), ParamValue::Choice(3));
    assert_eq!(instance(&s, clip, key), first_before);
    assert_eq!(instance(&s, other, on_other), other_before);
}

#[test]
fn resetting_an_ultra_key_slider_under_a_preset_keeps_the_other_values() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 1);
    let project = s.project.to_json();
    s.execute("effects.resetParam", json!({"clip": clip, "effect": key, "param": "tolerance"})).unwrap();
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
    assert_eq!(instance(&s, clip, key).params["tolerance"].value.as_f64(), Some(row(0, "tolerance")));
    assert_rows(&s, clip, key, 1, "tolerance");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), project);
}

/// Keyframes on sliders while a preset is selected, as a file or a keyframe added in Effect Controls can have them.
fn plant_keys(s: &mut Session, clip: u64, key: usize, ids: &[&str]) {
    let at = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.source_in;
    s.edit_sequence("Old keys", |q, _, _| {
        let (_, it) = q.find_item_mut(ClipId(clip)).unwrap();
        for id in ids {
            let param = it.effects[key].params.get_mut(*id).unwrap();
            param.put_keyframe(at, ParamValue::Float(80.0));
            param.put_keyframe(at + filmcraft_time::Tick::from_seconds_f64(1.0), ParamValue::Float(20.0));
        }
        Ok(())
    })
    .unwrap();
}

/// An animated slider renders its keyframes under a preset. A change of another slider leaves the preset with the
/// picture as it was, so it keeps them.
#[test]
fn leaving_an_ultra_key_preset_keeps_the_keyframes_of_the_other_sliders() {
    let (mut s, clip, key) = keyed_greens();
    for setting in 0..3 {
        preset_over_stale_values(&mut s, clip, key, setting);
        let still = picture(&s);
        plant_keys(&mut s, clip, key, &["pedestal"]);
        let before = picture(&s);
        assert_ne!(before, still, "the keyframes do nothing under setting {setting}");
        let animated = instance(&s, clip, key).params["pedestal"].clone();
        set_ultra(&mut s, clip, key, "tolerance", json!(row(setting, "tolerance")));
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
        assert_eq!(instance(&s, clip, key).params["pedestal"], animated);
        assert_rows(&s, clip, key, setting, "pedestal");
        assert_eq!(picture(&s), before, "setting {setting}");
    }
}

/// A keyframe added under a preset starts from the value the preset shows, not from a stale one stored below it, and
/// Setting becomes Custom as with the stopwatch.
#[test]
fn a_keyframe_added_under_an_ultra_key_preset_starts_from_what_is_shown() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 2);
    let project = s.project.to_json();
    let before = picture(&s);
    s.execute("effects.addKeyframe", json!({"clip": clip, "effect": key, "param": "tolerance"})).unwrap();
    let keys = instance(&s, clip, key).params["tolerance"].keyframes.clone();
    assert_eq!(keys.iter().map(|k| k.value.as_f64()).collect::<Vec<_>>(), [Some(row(2, "tolerance"))]);
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
    assert_rows(&s, clip, key, 2, "tolerance");
    assert_eq!(picture(&s), before);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), project);
}

#[test]
fn toggle_animation_under_an_ultra_key_preset_starts_from_what_is_shown() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 2);
    let project = s.project.to_json();
    let before = picture(&s);
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": key, "param": "tolerance"})).unwrap();
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
    let keys = instance(&s, clip, key).params["tolerance"].keyframes.clone();
    assert_eq!(keys.iter().map(|k| k.value.as_f64()).collect::<Vec<_>>(), [Some(row(2, "tolerance"))]);
    assert_rows(&s, clip, key, 2, "tolerance");
    assert_eq!(picture(&s), before);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), project);

    // on a parameter that is animated it is a switch off, at the value its keyframes show, not on again
    plant_keys(&mut s, clip, key, &["tolerance"]);
    let animated = picture(&s);
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": key, "param": "tolerance"})).unwrap();
    assert!(!instance(&s, clip, key).params["tolerance"].is_animated());
    assert_rows(&s, clip, key, 2, "tolerance");
    assert_ne!(animated, before);
}

/// The last keyframe deleted under a preset leaves the slider at its value: the preset does not take over.
#[test]
fn deleting_the_last_keyframe_under_an_ultra_key_preset_keeps_its_value() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 1);
    plant_keys(&mut s, clip, key, &["spill"]);
    let times: Vec<i64> = instance(&s, clip, key).params["spill"].keyframes.iter().map(|k| k.time.0).collect();
    let project = s.project.to_json();
    let delete =
        |s: &mut Session, time: i64| s.execute("effects.deleteKeyframe", json!({"clip": clip, "effect": key, "param": "spill", "mediaTime": time})).unwrap();

    // nothing at that time: nothing changes
    assert_eq!(delete(&mut s, times[0] + 1)["removed"], json!(false));
    assert_eq!(s.project.to_json(), project);

    assert_eq!(delete(&mut s, times[1])["removed"], json!(true));
    let before = picture(&s);
    assert_eq!(delete(&mut s, times[0])["removed"], json!(true));
    let spill = &instance(&s, clip, key).params["spill"];
    assert!(!spill.is_animated());
    assert_ne!(spill.value.as_f64(), Some(row(1, "spill")));
    assert_rows(&s, clip, key, 1, "spill");
    assert_eq!(picture(&s), before);
}

/// Choosing a preset gives its values to the sliders that stand still. An animated one keeps its keyframes, which it
/// follows under every preset, whatever Setting it was animated under.
#[test]
fn choosing_an_ultra_key_preset_keeps_the_keyframes() {
    let (mut s, clip, key) = keyed_greens();
    for setting in 0..3 {
        set_ultra(&mut s, clip, key, "setting", json!(3));
        for id in ULTRA_SLIDERS {
            set_ultra(&mut s, clip, key, id, json!(away(setting, id)));
        }
        plant_keys(&mut s, clip, key, &["pedestal"]);
        let animated = instance(&s, clip, key).params["pedestal"].clone();
        let project = s.project.to_json();
        set_ultra(&mut s, clip, key, "setting", json!(setting));
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(setting));
        assert_eq!(instance(&s, clip, key).params["pedestal"], animated, "setting {setting}");
        assert_rows(&s, clip, key, setting, "pedestal");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), project, "one undo");
        s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": key, "param": "pedestal"})).unwrap();
    }
}

/// All keyframes of a slider deleted at once under a preset leave it at its last one's value, as one by one: the look
/// does not jump to the preset's value. Several sliders go in the same undo step.
#[test]
fn deleting_all_keyframes_at_once_under_an_ultra_key_preset_keeps_the_look() {
    let (mut s, clip, key) = keyed_greens();
    let sliders = ["pedestal", "spill"];
    for setting in 0..3 {
        preset_over_stale_values(&mut s, clip, key, setting);
        plant_keys(&mut s, clip, key, &sliders);
        let e = instance(&s, clip, key);
        let last: Vec<_> = sliders.iter().map(|id| e.params[*id].keyframes.last().unwrap().clone()).collect();
        let keys: Vec<Value> = sliders
            .iter()
            .flat_map(|id| e.params[*id].keyframes.iter().map(|k| json!({"clip": clip, "effect": key, "param": *id, "time": k.time.0})))
            .collect();
        let project = s.project.to_json();
        s.execute("effects.deleteKeyframes", json!({"keyframes": keys})).unwrap();
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3), "setting {setting}");
        let e = instance(&s, clip, key);
        for (id, k) in sliders.iter().zip(&last) {
            assert_eq!((&e.params[*id].value, e.params[*id].is_animated()), (&k.value, false), "{id}");
            assert_ne!(k.value.as_f64(), Some(row(setting, id)));
        }
        for (id, v) in rows(setting).iter().filter(|(id, _)| !sliders.contains(id)) {
            assert_eq!(e.params[*id].value.as_f64(), Some(*v), "{id}");
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), project, "one undo");
    }
}

/// Reset of Setting chooses the Default preset, so the sliders show what renders, as choosing it does.
#[test]
fn resetting_the_ultra_key_setting_fills_the_sliders_with_the_default_values() {
    let (mut s, clip, key) = keyed_greens();
    set_ultra(&mut s, clip, key, "setting", json!(2));
    plant_keys(&mut s, clip, key, &["pedestal"]);
    let animated = instance(&s, clip, key).params["pedestal"].clone();
    let project = s.project.to_json();
    s.execute("effects.resetParam", json!({"clip": clip, "effect": key, "param": "setting"})).unwrap();
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(0));
    assert_eq!(instance(&s, clip, key).params["pedestal"], animated);
    assert_rows(&s, clip, key, 0, "pedestal");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), project, "one undo");
}

/// Sliders moved back to the Default values after a ready Setting stay the user's: that Setting does not come back.
#[test]
fn ultra_key_sliders_back_at_the_default_values_do_not_bring_the_preset_back() {
    let (mut s, clip, key) = keyed_greens();
    let default = picture(&s);
    set_ultra(&mut s, clip, key, "setting", json!(2));
    let aggressive = picture(&s);
    assert_ne!(aggressive, default);
    for (id, v) in rows(0) {
        set_ultra(&mut s, clip, key, id, json!(v));
    }
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
    assert_eq!(picture(&s), default);
}

/// A preset saved without keyframes from an animated slider looks like the frame it was saved at: the slider stands
/// still then, and a ready Setting would render its own value for it. With the keyframes, or with nothing animated, the
/// Setting is kept.
#[test]
fn an_ultra_key_preset_saved_without_keyframes_keeps_its_picture() {
    let (mut s, clip, key) = keyed_greens();
    let save = |s: &mut Session, keyframes: &str| {
        s.execute("presets.save", json!({"clip": clip, "name": "key", "keyframes": keyframes, "effects": [key]})).unwrap();
        s.presets.user.iter().find(|p| p.name == "key").unwrap().effects[0].clone()
    };
    for setting in 0..3 {
        preset_over_stale_values(&mut s, clip, key, setting);
        assert_eq!(save(&mut s, "none").params["setting"].value, ParamValue::Choice(setting), "nothing is animated");
        let still = picture(&s);

        plant_keys(&mut s, clip, key, &["pedestal"]);
        let media = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.source_time_at(s.playhead());
        let shown = instance(&s, clip, key).params["pedestal"].value_at(media);
        let (before, project) = (picture(&s), s.project.to_json());
        assert!(before != still, "the slider shows under setting {setting}");
        let kept = save(&mut s, "scale");
        assert_eq!(kept.params["setting"].value, ParamValue::Choice(setting));
        assert!(kept.params["pedestal"].is_animated());
        save(&mut s, "none");
        assert_eq!(s.project.to_json(), project, "saving leaves the clip alone");

        s.execute("presets.applyEffect", json!({"clip": clip, "index": key, "preset": "key"})).unwrap();
        assert!(picture(&s) == before, "the picture under setting {setting}");
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
        let pedestal = instance(&s, clip, key).params["pedestal"].clone();
        assert_eq!((&pedestal.value, pedestal.is_animated()), (&shown, false));
        assert_ne!(shown.as_f64(), Some(row(setting, "pedestal")));
        assert_rows(&s, clip, key, setting, "pedestal");
    }
}

/// A new value for a keyframe is a change of its slider too, as the value graph makes it. A request that leaves the value
/// as it is (the graph sends it for a key dragged sideways, the handles send no value) keeps the preset.
#[test]
fn a_keyframe_value_edited_under_an_ultra_key_preset_leaves_the_preset() {
    let (mut s, clip, key) = keyed_greens();
    for (command, setting) in [("effects.setKeyframe", 1), ("effects.moveKeyframe", 2)] {
        preset_over_stale_values(&mut s, clip, key, setting);
        plant_keys(&mut s, clip, key, &["pedestal"]);
        let at = instance(&s, clip, key).params["pedestal"].keyframes[0].clone();
        let edit = |s: &mut Session, value: Option<f64>| {
            let mut p = json!({"clip": clip, "effect": key, "param": "pedestal", "mediaTime": at.time.0, "to": at.time.0, "outInfluence": 0.5});
            if let Some(v) = value {
                p["value"] = json!(v);
            }
            s.execute(command, p).unwrap();
        };
        for same in [None, at.value.as_f64()] {
            edit(&mut s, same);
            assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(setting), "{command} {same:?}");
        }
        let project = s.project.to_json();
        let new = away(setting, "pedestal");
        assert_ne!(Some(new), at.value.as_f64());
        edit(&mut s, Some(new));
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3), "{command}");
        assert_eq!(instance(&s, clip, key).params["pedestal"].keyframes[0].value.as_f64(), Some(new));
        assert_rows(&s, clip, key, setting, "pedestal");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), project, "one undo, {command}");
    }
}

/// Setting has no stopwatch, but automation can give it a keyframe. A preset saved without keyframes from an animated
/// slider stores Custom then too: the Setting key must not bring the ready preset back.
#[test]
fn an_ultra_key_preset_saved_without_keyframes_drops_a_setting_keyframe() {
    let (mut s, clip, key) = keyed_greens();
    preset_over_stale_values(&mut s, clip, key, 0);
    plant_keys(&mut s, clip, key, &["pedestal"]);
    s.execute("effects.addKeyframe", json!({"clip": clip, "effect": key, "param": "setting"})).unwrap();
    let before = picture(&s);
    s.execute("presets.save", json!({"clip": clip, "name": "key", "keyframes": "none", "effects": [key]})).unwrap();
    s.execute("presets.applyEffect", json!({"clip": clip, "index": key, "preset": "key"})).unwrap();
    assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3));
    assert!(!instance(&s, clip, key).params["setting"].is_animated());
    assert_rows(&s, clip, key, 0, "pedestal");
    assert!(picture(&s) == before, "the picture it was saved from");
}

/// The stored Setting is what renders, a key on Setting does not. After a slider change under a keyed Setting the two
/// differ, and a preset saved without keyframes keeps the stored one, with and without an animated slider.
#[test]
fn an_ultra_key_preset_saved_without_keyframes_keeps_the_stored_setting_over_its_keyframe() {
    for animate in [true, false] {
        let (mut s, clip, key) = keyed_greens();
        s.execute("effects.addKeyframe", json!({"clip": clip, "effect": key, "param": "setting"})).unwrap();
        set_ultra(&mut s, clip, key, "tolerance", json!(80));
        if animate {
            plant_keys(&mut s, clip, key, &["pedestal"]);
        }
        let setting = instance(&s, clip, key).params["setting"].clone();
        assert_eq!((&setting.value, &setting.keyframes[0].value), (&ParamValue::Choice(3), &ParamValue::Choice(0)));
        let before = picture(&s);
        s.execute("presets.save", json!({"clip": clip, "name": "key", "keyframes": "none", "effects": [key]})).unwrap();
        s.execute("presets.applyEffect", json!({"clip": clip, "index": key, "preset": "key"})).unwrap();
        assert_eq!(setting_of(&s, clip, key), ParamValue::Choice(3), "animated: {animate}");
        assert_eq!(instance(&s, clip, key).params["tolerance"].value.as_f64(), Some(80.0), "animated: {animate}");
        assert!(picture(&s) == before, "the picture it was saved from, animated: {animate}");
    }
}
