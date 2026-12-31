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

/// FilmCraft's own effects in the current folders: not part of Premiere 26's 93.
const FILMCRAFT_OWN: &[&str] = &["deinterlace"];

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
    let n = arr
        .iter()
        .filter(|e| {
            e["kind"] == "Video"
                && e["category"][0] == "Video Effects"
                && e["folder"] != "Obsolete"
                && e["folder"] != Value::Null
                && !FILMCRAFT_OWN.iter().any(|own| e["id"] == *own)
        })
        .count();
    assert_eq!(n, 94, "Premiere 26's 93 current Video Effects plus Fill");
    assert_eq!(find("fill")["folder"], "Generate");
    // FilmCraft's own effect sits in a current folder, counted apart from Premiere's
    for id in FILMCRAFT_OWN {
        assert_eq!(find(id)["category"], json!(["Video Effects", "Video"]), "{id}");
        assert_eq!(find(id)["badges"]["accelerated"], false, "{id} runs on the CPU");
    }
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

/// #4817: Ultra Key's Setting writes its preset rows onto every companion clip too, so the whole
/// selection ends with the matte the setting names, not just the same setting value.
#[test]
fn ultra_key_setting_writes_the_preset_on_the_other_selected_clips() {
    let mut s = demo();
    let (a, b) = (first_v1_clip(&s), s.active_sequence().unwrap().video_tracks[0].items[1].id.0);
    s.execute("effects.apply", json!({"clips": [a, b], "effect": "ultra_key"})).unwrap();
    s.execute("effects.setParam", json!({"clip": a, "effect": "ultra_key", "param": "setting", "value": 2, "with": [b]})).unwrap();
    for clip in [a, b] {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1;
        let e = it.effect("ultra_key").unwrap();
        assert_eq!(e.param("setting").unwrap().value, filmcraft_project::ParamValue::Choice(2), "clip {clip} took the setting");
        assert_eq!(e.param("tolerance").unwrap().value.as_f64(), Some(90.0), "clip {clip} took the preset's Tolerance");
        assert_eq!(e.param("choke").unwrap().value.as_f64(), Some(10.0), "clip {clip} took the preset's Choke");
    }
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

/// A parameter the renderer never reads keyframes of can't get keys from `effects.toggleAnimation` or
/// `effects.addKeyframe` either, as `effects.setParam` refuses them; animatable parameters still can.
#[test]
fn keyframe_commands_refuse_a_parameter_that_cannot_be_animated() {
    use filmcraft_project::ClipId;
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    s.execute("effects.apply", json!({"clips": [clip], "effect": "gaussian_blur"})).unwrap();
    let keys = |s: &Session, effect: &str, param: &str| {
        s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effect(effect).unwrap().params[param].keyframes.len()
    };
    for cmd in ["effects.toggleAnimation", "effects.addKeyframe"] {
        let err = s.execute(cmd, json!({"clip": clip, "effect": "deinterlace", "param": "threshold"})).unwrap_err();
        assert!(err.to_string().contains("cannot be animated"), "{cmd}: {err}");
        assert_eq!(keys(&s, "deinterlace", "threshold"), 0, "{cmd}");
    }
    // a static edit still works
    s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "threshold", "value": 7.0})).unwrap();
    // an animatable parameter of another effect still gets its keys, and loses them again
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "gaussian_blur", "param": "blurriness"})).unwrap();
    assert_eq!(keys(&s, "gaussian_blur", "blurriness"), 1);
    s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "gaussian_blur", "param": "blurriness"})).unwrap();
    assert_eq!(keys(&s, "gaussian_blur", "blurriness"), 0);
    s.execute("effects.addKeyframe", json!({"clip": clip, "effect": "gaussian_blur", "param": "blurriness"})).unwrap();
    assert_eq!(keys(&s, "gaussian_blur", "blurriness"), 1);
}

/// Rule 15: Deinterlace says what it does and doesn't do, in the results of the commands that change it.
#[test]
fn deinterlace_commands_report_what_the_stage_does() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    // the first instance is the one in use: it carries the status's notes, not "not used"
    assert!(!r["applied"][0]["notes"].as_array().unwrap().iter().any(|n| *n == json!(filmcraft_render::deinterlace::Note::NotUsed.text())));
    let status = &r["status"][0];
    assert_eq!(status["active"], true);
    assert_eq!(status["source"], "effect");
    // the demo media is progressive or silent about its scan: the order is a guess, and says so
    assert_eq!(status["fieldOrderAssumed"], true);
    assert!(status["notes"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.contains("assumed"))));

    let notes = |r: &Value| r["notes"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_owned)).collect::<Vec<_>>();
    let no_effect = |r: &Value| notes(r).iter().any(|n| n.contains("Field Rate has no effect"));
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "output", "value": "Field Rate"})).unwrap();
    assert!(no_effect(&r), "{:?}", notes(&r));
    // a sequence running faster than the clip shows both fields
    let seq = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = filmcraft_time::FrameRate::new(240, 1);
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "mode", "value": "Edge Interpolation"})).unwrap();
    assert!(!no_effect(&r), "{:?}", notes(&r));
    // Motion Threshold only counts for Motion Adaptive, and setting it otherwise says so
    let unused = |r: &Value| notes(r).iter().any(|n| n.contains("Motion Threshold applies to Motion Adaptive only"));
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "threshold", "value": 5.0})).unwrap();
    assert!(unused(&r), "{:?}", notes(&r));
    s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "mode", "value": "Motion Adaptive"})).unwrap();
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "threshold", "value": 5.0})).unwrap();
    assert!(!unused(&r), "{:?}", notes(&r));
    // other effects carry no such notes
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "rotation", "value": 5.0})).unwrap();
    assert!(r.get("status").is_none());

    // two instances: the first enabled one is used, and the second says it is not
    s.execute("effects.setParam", json!({"clip": clip, "effect": "deinterlace", "param": "mode", "value": "Edge Interpolation"})).unwrap();
    let r = s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    // the apply answer says it too: the new instance is not the one in use
    assert_eq!(r["applied"][0]["notes"], json!([filmcraft_render::deinterlace::Note::NotUsed.text()]));
    let at: Vec<usize> = s
        .active_sequence()
        .unwrap()
        .find_item(filmcraft_project::ClipId(clip))
        .unwrap()
        .1
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.effect == "deinterlace")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at.len(), 2, "a second instance was added");
    let second = at[1];
    s.execute("effects.setParam", json!({"clip": clip, "effect": second, "param": "mode", "value": "Motion Adaptive"})).unwrap();
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": second, "param": "threshold", "value": 5.0})).unwrap();
    assert_eq!(notes(&r), vec![filmcraft_render::deinterlace::Note::NotUsed.text()], "{:?}", notes(&r));
    assert!(!unused(&r), "the threshold note is about the instance in use");
    // the first, in use at Edge Interpolation, still gets the threshold note
    let r = s.execute("effects.setParam", json!({"clip": clip, "effect": at[0], "param": "threshold", "value": 5.0})).unwrap();
    assert!(unused(&r), "{:?}", notes(&r));

    // Field Options: the same status, and Flicker Removal's honest note
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    let r = s.execute("clip.fieldOptions", json!({"processing": "flickerRemoval"})).unwrap();
    assert!(notes(&json!({"notes": r["status"][0]["notes"]})).iter().any(|n| n.contains("Flicker Removal is not applied")));
}

/// Rule 15: Field Options says what the deinterlacing source stage does for the clip, and that
/// Flicker Removal is stored but not applied.
#[test]
fn field_options_report_what_the_stage_does() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    let notes = |r: &Value| r["status"][0]["notes"].as_array().unwrap().iter().filter_map(|n| n.as_str().map(str::to_owned)).collect::<Vec<_>>();

    let r = s.execute("clip.fieldOptions", json!({"processing": "alwaysDeinterlace"})).unwrap();
    let status = &r["status"][0];
    assert_eq!(status["active"], true);
    assert_eq!(status["source"], "fieldOptions");
    // the demo media is progressive or silent about its scan: the order is a guess, and says so
    assert_eq!(status["fieldOrderAssumed"], true);
    assert!(notes(&r).iter().any(|n| n.contains("assumed")), "{:?}", notes(&r));

    let r = s.execute("clip.fieldOptions", json!({"processing": "flickerRemoval"})).unwrap();
    assert_eq!(r["status"][0]["active"], false);
    assert!(notes(&r).iter().any(|n| n.contains("Flicker Removal is not applied")), "{:?}", notes(&r));

    let r = s.execute("clip.fieldOptions", json!({"processing": "none"})).unwrap();
    assert_eq!(r["status"][0]["active"], false);
    assert!(notes(&r).is_empty(), "{:?}", notes(&r));
}

/// A source that reports `info` in place of its inner source's, which it plays.
struct Reporting(filmcraft_media::MediaInfo, filmcraft_media::SharedSource);

impl filmcraft_media::MediaSource for Reporting {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.0
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<std::sync::Arc<filmcraft_frame::VideoFrame>> {
        self.1.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.1.audio(start, frames, rate)
    }
}

/// A project saved before field orders were recorded has none; the file still says it. The status
/// asks the file (and only for Auto with nothing recorded), so the order isn't guessed.
#[test]
fn field_options_status_asks_the_file_when_the_project_records_no_order() {
    use filmcraft_media::FieldOrder;
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].item;
    let original = s.media.full_res_source(&s.project, item, &*s.services).unwrap();
    let mut info = original.info().clone();
    info.video.as_mut().unwrap().field_order = Some(FieldOrder::LowerFirst);
    s.media.insert(item, std::sync::Arc::new(Reporting(info, original)));
    let order = |r: &Value| (r["status"][0]["fieldOrder"].as_str().unwrap().to_owned(), r["status"][0]["fieldOrderAssumed"].as_bool().unwrap());

    let r = s.execute("clip.fieldOptions", json!({"processing": "alwaysDeinterlace"})).unwrap();
    assert_eq!(order(&r), ("Lower First".to_owned(), false), "the file's order, not a guess: {r}");
    // what the project records wins over the file
    let Some(filmcraft_project::ItemKind::Media(m)) = std::sync::Arc::make_mut(&mut s.project).item_mut(item).map(|i| &mut i.kind) else {
        panic!("a media clip")
    };
    m.info.video.as_mut().unwrap().field_order = Some(FieldOrder::UpperFirst);
    let r = s.execute("clip.fieldOptions", json!({"processing": "alwaysDeinterlace", "reverseFieldDominance": false})).unwrap();
    assert_eq!(order(&r), ("Upper First".to_owned(), false));
}

#[test]
fn a_mask_cannot_be_added_to_deinterlace() {
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    let masks = |s: &Session| {
        s.active_sequence()
            .unwrap()
            .find_item(filmcraft_project::ClipId(clip))
            .unwrap()
            .1
            .effects
            .iter()
            .find(|e| e.effect == "deinterlace")
            .unwrap()
            .masks
            .len()
    };
    let err = s.execute("masks.add", json!({"clip": clip, "effect": "deinterlace", "shape": "ellipse"})).unwrap_err();
    assert!(err.to_string().contains("Deinterlace has no masks"), "{err}");
    assert_eq!(masks(&s), 0, "no mask was added");
}

/// The Effect Controls are drawn on the UI thread: their notes use the original only when it is
/// already open, and never open a file to ask it for its field order.
#[test]
fn deinterlace_notes_for_the_effect_controls_open_nothing() {
    use filmcraft_media::FieldOrder;
    use filmcraft_render::deinterlace::{Field, Note};
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    // a project saved before field orders were recorded: Auto, and the project records none
    assert!(filmcraft_render::deinterlace::needs_opened_info(&s.project, &item));
    let at = item.effects.iter().position(|e| e.effect == "deinterlace").expect("the effect");
    // applying the effect asked the file (the commands do); forget it, as on a project just loaded
    s.media.clear();
    let opened = |s: &Session| s.media.cached(item.item).is_some();
    assert!(!opened(&s));

    let without = crate::clip_ops::deinterlace_instance_notes_cached(&s, &item, at);
    assert!(!without.iter().any(|n| matches!(n, Note::OrderFromMedia(_) | Note::OrderFromMediaReversed { .. })), "{without:?}");
    assert!(!opened(&s), "the notes for the Effect Controls opened the file");

    let original = s.media.full_res_source(&s.project, item.item, &*s.services).unwrap();
    let mut info = original.info().clone();
    info.video.as_mut().unwrap().field_order = Some(FieldOrder::LowerFirst);
    s.media.insert(item.item, std::sync::Arc::new(Reporting(info, original)));
    let cached = crate::clip_ops::deinterlace_instance_notes_cached(&s, &item, at);
    assert_eq!(cached, crate::clip_ops::deinterlace_instance_notes(&s, &item, at));
    assert!(cached.contains(&Note::OrderFromMedia(Field::Lower)), "{cached:?}");
}

/// After a relink and an undo, the original cached for the item can be the replacement file's: its
/// field order is not the restored file's, so the notes must not use it.
#[test]
fn deinterlace_notes_ignore_a_source_cached_for_another_binding() {
    use filmcraft_media::FieldOrder;
    use filmcraft_render::deinterlace::Note;
    let mut s = demo();
    let clip = first_v1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Deinterlace"})).unwrap();
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let at = item.effects.iter().position(|e| e.effect == "deinterlace").expect("the effect");
    let original = s.media.full_res_source(&s.project, item.item, &*s.services).unwrap();
    let mut info = original.info().clone();
    info.video.as_mut().unwrap().field_order = Some(FieldOrder::LowerFirst);
    let lower: filmcraft_media::SharedSource = std::sync::Arc::new(Reporting(info, original));
    let has_order = |s: &Session| crate::clip_ops::deinterlace_instance_notes_cached(s, &item, at).iter().any(|n| matches!(n, Note::OrderFromMedia(_)));
    s.media.insert_keyed(item.item, "file:/another.mov".to_string(), lower.clone());
    assert!(!has_order(&s), "the notes took the field order of a source bound to another file");
    let key = match &s.project.item(item.item).map(|i| &i.kind) {
        Some(filmcraft_project::ItemKind::Media(m)) => crate::media_pool::media_key(m),
        _ => panic!("media item"),
    };
    s.media.insert_keyed(item.item, key, lower);
    assert!(has_order(&s));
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
/// Motion's Uniform Scale takes no new keys either.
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
    let err = s.execute("effects.toggleAnimation", json!({"clip": clip, "effect": "motion", "param": "uniform_scale"})).unwrap_err();
    assert!(err.to_string().contains("cannot be animated"), "{err}");
    let (_, item) = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap();
    let motion = item.effects.iter().find(|e| e.effect == "motion").unwrap();
    assert!(!motion.params["uniform_scale"].is_animated());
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
