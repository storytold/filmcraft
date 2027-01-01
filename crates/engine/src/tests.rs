use super::*;

#[test]
fn invalid_preview_scales_are_rejected_without_allocating() {
    let mut s = Session::default();
    s.execute("file.newSequence", serde_json::json!({"width":160,"height":90})).unwrap();
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::MAX] {
        assert!(s.render_program(scale).is_none());
        assert!(s.render_program_working(scale).is_none());
    }
    assert!(s.try_render_program_at(f32::NAN, Tick::ZERO).unwrap_err().to_string().contains("finite"), "the reason is reported");
    assert_eq!(s.render_program(0.5).unwrap().w, 80);
}
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn clip_ids(s: &Session, track: usize) -> Vec<u64> {
    s.active_sequence().unwrap().video_tracks[track].items.iter().map(|i| i.id.0).collect()
}

#[test]
fn demo_project_is_valid_and_renders() {
    let s = demo();
    assert_eq!(s.project.name, "FilmCraft – Demo Project");
    let q = s.active_sequence().unwrap();
    q.check().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 6);
    assert!(q.duration() > Tick::ZERO);
    let img = s.render_program(0.125).unwrap();
    assert_eq!((img.w, img.h), (240, 135));
    assert!(img.px.chunks(4).any(|p| p[3] > 0.9));
}

/// Ordinary and configured multi-frame offsets remain valid.
#[test]
fn frame_steps_in_new_custom_rate_sequences_move_in_the_requested_direction() {
    for fps in [31.0, 23.98, 24.999] {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"fps": fps})).unwrap();
        let rate = s.sequence_rate();
        s.execute("playhead.set", json!({"frame": 10})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 10);
        for frame in 11..=42 {
            s.execute("playhead.stepForward", json!({})).unwrap();
            assert_eq!(rate.frame_at(s.playhead()), frame);
        }
        for frame in (10..42).rev() {
            s.execute("playhead.stepBack", json!({})).unwrap();
            assert_eq!(rate.frame_at(s.playhead()), frame);
        }
        s.execute("prefs.set", json!({"key": "playback.stepManyFrames", "value": 12})).unwrap();
        s.execute("playhead.stepForward5", json!({})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 22);
        s.execute("playhead.stepBack5", json!({})).unwrap();
        assert_eq!(rate.frame_at(s.playhead()), 10);
        s.execute("playhead.step", json!({"frames": -20})).unwrap();
        s.execute("playhead.stepBack", json!({})).unwrap();
        assert_eq!(s.playhead(), Tick::ZERO);
    }
}

#[test]
fn overflowing_frame_steps_are_errors_and_leave_the_playhead_unchanged() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"fps": 31.0})).unwrap();
    for start in [10, 0] {
        s.execute("playhead.set", json!({"frame": start})).unwrap();
        let before = s.playhead();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute("playhead.step", json!({"frames": i64::MAX}))));
        assert!(result.is_ok(), "an extreme frame offset must not panic");
        assert!(matches!(result.unwrap(), Err(EngineError::BadParams { .. })));
        assert_eq!(s.playhead(), before);
    }
    s.execute("playhead.step", json!({"frames": i64::MIN})).unwrap();
    assert_eq!(s.playhead(), Tick::ZERO);
}

#[test]
fn add_edit_undo_redo() {
    let mut s = demo();
    let before = clip_ids(&s, 0).len();
    s.execute("playhead.set", json!({"seconds": 2.0})).unwrap();
    s.execute("sequence.addEditAllTracks", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(clip_ids(&s, 0).len(), before + 1);
    assert!(s.execute("edit.redo", json!({})).is_err(), "disabled when nothing to redo");
}

#[test]
fn source_insert_three_point() {
    let mut s = demo();
    let item = s
        .project
        .root
        .children
        .iter()
        .find_map(|c| {
            if let filmcraft_project::BinEntry::Bin(b) = c {
                b.children.first().and_then(|e| if let filmcraft_project::BinEntry::Item(i) = e { Some(*i) } else { None })
            } else {
                None
            }
        })
        .unwrap();
    s.execute("source.open", json!({"item": item.0})).unwrap();
    let r = s.sequence_rate();
    s.execute("project.setMarks", json!({"item": item.0, "in": r.tick_of(24).0, "out": r.tick_of(47).0})).unwrap();
    s.execute("playhead.set", json!({"frame": 0})).unwrap();
    let dur0 = s.active_sequence().unwrap().duration();
    s.execute("source.insert", json!({})).unwrap();
    let dur1 = s.active_sequence().unwrap().duration();
    assert_eq!(dur1 - dur0, r.tick_of(24), "one second inserted, sequence rippled");
    assert_eq!(s.playhead(), r.tick_of(24), "playhead moves to end of edit");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn trim_linked_and_ripple_delete() {
    let mut s = demo();
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].clone();
    s.execute("timeline.trim", json!({"clip": first.id.0, "edge": "out", "mode": "regular", "deltaFrames": -12})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items[0].duration, first.duration - s.sequence_rate().tick_of(12));
    let a = q.audio_tracks[0].items.iter().find(|i| i.link == first.link).unwrap();
    assert_eq!(a.duration, q.video_tracks[0].items[0].duration, "linked audio trimmed too");
    s.execute("timeline.select", json!({"clips": [first.id.0]})).unwrap();
    assert_eq!(s.state.selection.len(), 2, "linked selection adds audio");
    assert!(s.execute("edit.rippleDelete", json!({})).is_err(), "music on sync-locked A2 blocks the ripple");
    s.execute("timeline.setTrack", json!({"track": "A2", "syncLock": false})).unwrap();
    s.execute("edit.rippleDelete", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items[0].start, s.sequence_rate().tick_of(12), "the trim gap remains");
}

#[test]
fn slide_moves_linked_audio_with_the_video() {
    let mut s = demo();
    let v = s.active_sequence().unwrap().video_tracks[0].items[1].clone();
    s.execute("timeline.slide", json!({"clip": v.id.0, "deltaFrames": 5})).unwrap();
    let q = s.active_sequence().unwrap();
    let (_, nv) = q.find_item(v.id).unwrap();
    let a = q.audio_tracks[0].items.iter().find(|i| i.link == v.link).unwrap();
    assert_eq!(nv.start, v.start + s.sequence_rate().tick_of(5));
    assert_eq!((a.start, a.source_in), (nv.start, nv.source_in), "linked audio slides too and stays in sync");
}

#[test]
fn sequence_parameters_are_bounded_and_failed_changes_are_atomic() {
    let mut s = demo();
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for command in ["file.newSequence", "sequence.settings"] {
        for params in [
            json!({"width":0}),
            json!({"height":0}),
            json!({"sampleRate":0}),
            json!({"width":4_294_967_360_u64}),
            json!({"height":u64::MAX}),
            json!({"sampleRate":u64::MAX}),
            json!({"width":-1}),
            json!({"width":1.5}),
            json!({"width":32768,"height":16384}),
            json!({"width":1920.25}),
            json!({"fps":1001}),
            json!({"sampleRate":384001}),
        ] {
            assert!(s.execute(command, params.clone()).is_err(), "{command} {params}");
            assert_eq!(*s.project, before);
            assert_eq!(s.history.undo.len(), history);
        }
    }
    for params in [json!({"video":u64::MAX}), json!({"audio":u64::MAX}), json!({"video":257}), json!({"audio":-1})] {
        assert!(s.execute("file.newSequence", params.clone()).is_err(), "{params}");
        assert_eq!(*s.project, before);
    }
    s.execute("file.newSequence", json!({"width":7680,"height":4320,"video":0,"audio":0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.width, 7680, "standard 8K remains supported");
    s.execute("file.newSequence", json!({"width":15360.0,"height":8640.0,"sampleRate":48000.0,"video":1.0,"audio":0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.width, 15360, "16K, and integer-valued floats, are accepted");
    s.execute("sequence.settings", json!({"width":16384,"height":8192})).unwrap();
    assert_eq!(s.active_sequence().unwrap().settings.height, 8192, "a 16384x8192 panorama is accepted");
}

/// The first video clip's Motion Position and Scale (static values).
fn first_motion(s: &Session) -> (u64, (f64, f64), f64) {
    let q = s.active_sequence().unwrap();
    let it = q.video_tracks.iter().flat_map(|t| &t.items).find(|i| i.effect("motion").is_some()).unwrap();
    let m = it.effect("motion").unwrap();
    let p = match m.param("position").unwrap().value {
        filmcraft_project::ParamValue::Vec2(v) => (v.x, v.y),
        _ => panic!("position is a point"),
    };
    let sc = match m.param("scale").unwrap().value {
        filmcraft_project::ParamValue::Float(v) => v,
        _ => panic!("scale is a number"),
    };
    (it.id.0, p, sc)
}

#[test]
fn sequence_settings_scales_motion_with_the_frame_size_in_one_undo_step() {
    let mut s = demo();
    let before = (*s.project).clone();
    let (id, p0, s0) = first_motion(&s);
    assert_eq!((s.active_sequence().unwrap().settings.width, s.active_sequence().unwrap().settings.height), (1920, 1080));
    let r = s.execute("sequence.settings", json!({"width":1280,"height":720,"scaleMotion":true})).unwrap();
    assert!(r["scaledClips"].as_u64().unwrap() >= 1, "{r}");
    let (id1, p1, s1) = first_motion(&s);
    assert_eq!(id1, id);
    assert!((p1.0 - p0.0 * 2.0 / 3.0).abs() < 1e-9 && (p1.1 - p0.1 * 2.0 / 3.0).abs() < 1e-9, "{p0:?} -> {p1:?}");
    assert!((s1 - s0 * 2.0 / 3.0).abs() < 1e-9, "{s0} -> {s1}");
    let after = (*s.project).clone();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before, "size and Motion come back in one undo step");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(*s.project, after);
    // without the option the frame size changes alone (the command's default, as before)
    let r = s.execute("sequence.settings", json!({"width":3840,"height":2160})).unwrap();
    assert_eq!(r["scaledClips"], json!(0));
    assert_eq!(first_motion(&s), (id, p1, s1));
    assert_eq!(s.active_sequence().unwrap().settings.width, 3840);
}

#[test]
fn sequence_settings_video_display_format() {
    use filmcraft_time::TimeDisplay;
    let mut s = demo();
    assert_eq!(s.active_sequence().unwrap().settings.display, TimeDisplay::Timecode);
    for (id, want) in [("feet35", TimeDisplay::Feet35), ("feet16", TimeDisplay::Feet16), ("frames", TimeDisplay::Frames), ("timecode", TimeDisplay::Timecode)] {
        s.execute("sequence.settings", json!({"videoDisplay": id})).unwrap();
        assert_eq!(s.active_sequence().unwrap().settings.display, want, "{id}");
    }
    s.execute("sequence.settings", json!({"videoDisplay": "feet35"})).unwrap();
    assert!(s.undo().is_some());
    assert_eq!(s.active_sequence().unwrap().settings.display, TimeDisplay::Timecode, "one undo step");
    // only the video formats; a refused value changes nothing
    let before = (*s.project).clone();
    for bad in ["samples", "seconds", "nope"] {
        assert!(s.execute("sequence.settings", json!({"videoDisplay": bad})).is_err(), "{bad}");
        assert_eq!(*s.project, before);
    }
}

/// The display format is not in any picture, so changing it, and undoing and redoing that, leaves
/// the render revision (what frame caches are keyed on) where it was. A change of the picture
/// moves it, also when the same edit changes the format.
#[test]
fn a_display_format_change_keeps_the_render_revision() {
    let mut s = demo();
    let (render, revision) = (s.render_revision(), s.revision);
    s.execute("sequence.settings", json!({"videoDisplay": "frames"})).unwrap();
    assert_eq!(s.render_revision(), render, "format");
    assert!(s.undo().is_some());
    assert_eq!(s.render_revision(), render, "undo");
    assert!(s.redo().is_some());
    assert_eq!(s.render_revision(), render, "redo");
    assert!(s.revision > revision, "each is still a change of the project");
    s.execute("sequence.settings", json!({"videoDisplay": "feet35", "width": 1280})).unwrap();
    let resized = s.render_revision();
    assert!(resized > render, "format and frame size in one edit");
    assert!(s.undo().is_some());
    assert!(s.render_revision() > resized, "undoing it changes the picture back");
    let before_redo = s.render_revision();
    s.redo().unwrap();
    assert!(s.render_revision() > before_redo, "redoing the resize also changes the picture");

    s.execute("sequence.settings", json!({"videoDisplay": "frames"})).unwrap();
    let id = s.state.active_sequence.unwrap();
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().settings.width = 640;
    let changed = s.render_revision();
    s.undo().unwrap();
    assert!(s.render_revision() > changed, "the live snapshot changed since the format edit");
}

#[test]
fn sequence_settings_timecode_render_quality_and_colour() {
    let mut s = demo();
    s.execute("sequence.settings", json!({"fps":29.97,"dropFrame":true,"maxRenderQuality":true})).unwrap();
    let st = s.active_sequence().unwrap().settings.clone();
    assert_eq!(st.frame_rate, FrameRate::FPS_29_97);
    assert!(st.drop_frame && st.max_render_quality);
    s.execute("sequence.settings", json!({"dropFrame":false})).unwrap();
    assert!(!s.active_sequence().unwrap().settings.drop_frame);
    // drop-frame only exists for the NTSC rates; a refused change leaves everything as it was
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for params in [json!({"fps":25,"dropFrame":true}), json!({"workingSpace":"rec2020-log"}), json!({"fps":25,"dropFrame":true,"width":1280})] {
        assert!(s.execute("sequence.settings", params.clone()).is_err(), "{params}");
        assert_eq!(*s.project, before, "{params}");
        assert_eq!(s.history.undo.len(), history);
    }
    s.execute("sequence.settings", json!({"workingSpace":"rec2100-pq","wideGamut":true,"autoToneMap":true})).unwrap();
    let st = s.active_sequence().unwrap().settings.clone();
    assert_eq!(st.color.working, filmcraft_color::WorkingSpace::Rec2100Pq);
    assert!(st.color.wide_gamut && st.color.auto_tone_map);
    assert_eq!(st.working_space, "Rec. 2100 PQ");
    // disabled without a sequence
    let mut empty = Session::default();
    assert!(empty.execute("sequence.settings", json!({"width":1280})).is_err());
}

/// With no parameters `sequence.settings` reports the current settings, as `sequence.inspect` does,
/// and changes nothing: no edit, no undo step (#1540).
#[test]
fn sequence_settings_without_params_reports_the_settings() {
    let mut s = demo();
    s.execute(
        "sequence.settings",
        json!({"fps":29.97,"dropFrame":true,"width":1280,"height":720,"mix":"Mono","sampleRate":44100,"workingSpace":"rec2100-hlg"}),
    )
    .unwrap();
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    let r = s.execute("sequence.settings", json!({})).unwrap();
    assert_eq!(*s.project, before);
    assert_eq!(s.history.undo.len(), history, "no undo step");
    assert_eq!(r, json!({"settings": s.execute("sequence.inspect", json!({})).unwrap()["settings"]}), "{r}");
    assert_eq!((r["settings"]["width"].clone(), r["settings"]["height"].clone()), (json!(1280), json!(720)), "{r}");
}

/// Reporting the settings is a query: like `sequence.inspect` it is not journaled; an edit is.
#[test]
fn sequence_settings_report_is_not_journaled() {
    let mut s = demo();
    let journal = s.journal.len();
    s.execute("sequence.settings", json!({})).unwrap();
    s.execute("sequence.settings", Value::Null).unwrap();
    assert_eq!(s.journal.len(), journal, "{:?}", &s.journal[journal..]);
    s.execute("sequence.settings", json!({"maxRenderQuality": true})).unwrap();
    assert_eq!(s.journal.len(), journal + 1);
}

/// `null` and `{}` are "nothing to change"; any other non-object params are refused, not taken for
/// a request to report the settings.
#[test]
fn sequence_settings_refuses_params_that_are_not_an_object() {
    let mut s = demo();
    assert!(s.execute("sequence.settings", Value::Null).unwrap()["settings"].is_object());
    for p in [json!([]), json!("bad"), json!(3), json!(true)] {
        let e = s.execute("sequence.settings", p.clone()).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { cmd, .. } if cmd == "sequence.settings"), "{p}: {e:?}");
    }
}

#[test]
fn zero_fps_is_refused() {
    let mut s = demo();
    let rate = s.sequence_rate();
    assert!(s.execute("file.newSequence", json!({"name": "z", "fps": 0})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": 0})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": -24})).is_err());
    assert_eq!(s.sequence_rate(), rate, "the active sequence keeps its rate");
    s.execute("markers.markIn", json!({"time": 0})).unwrap();
}

#[test]
fn vr_point_count_accepts_a_zero_based_index_or_display_name() {
    let mut s = demo();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[1].id;
    s.execute("effects.apply", json!({"clips":[clip.0],"effect":"vr_color_gradients"})).unwrap();
    for (value, index, count) in [(json!(3), 3, 4), (json!("3"), 2, 3), (json!(0), 0, 1), (json!("8"), 7, 8)] {
        let reply = s.execute("effects.setParam", json!({"clip":clip.0,"effect":"vr_color_gradients","param":"point_count","value":value})).unwrap();
        assert_eq!(reply["value"], index);
        let item = s.active_sequence().unwrap().find_item(clip).unwrap().1;
        let effect = item.effects.iter().find(|e| e.effect == "vr_color_gradients").unwrap();
        assert_eq!(effect.vr_gradient_point_count(), count);
    }
}

#[test]
fn effects_and_keyframes() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[1].id.0;
    s.execute("effects.apply", json!({"clips": [c], "effect": "Gaussian Blur"})).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "gaussian_blur", "param": "blurriness", "value": 25.0})).unwrap();
    let q = s.active_sequence().unwrap();
    let it = q.find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let blur = it.effects.last().unwrap();
    assert_eq!(blur.effect, "gaussian_blur", "applied effects go after the intrinsic ones (#1879)");
    assert_eq!(blur.params["blurriness"].value, filmcraft_project::ParamValue::Float(25.0));
    s.execute("effects.toggleAnimation", json!({"clip": c, "effect": "motion", "param": "scale"})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    assert!(it.effect("motion").unwrap().params["scale"].is_animated());
}

fn motion_scale_keys(s: &Session, clip: u64) -> &[filmcraft_project::Keyframe] {
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().1;
    &it.effect("motion").unwrap().params["scale"].keyframes
}

#[test]
fn add_keyframe_accepts_interpolation_and_still_toggles() {
    use filmcraft_project::{Interpolation, ParamValue};

    let mut s = demo();
    let c = clip_ids(&s, 0)[0];
    let later = Tick::from_seconds_f64(1.0).0;
    let first = json!({"clip":c,"param":"scale","time":0,"value":75.0,"interp":"hold"});
    assert_eq!(s.execute("effects.addKeyframe", first.clone()).unwrap()["added"], json!(true));
    s.execute("effects.addKeyframe", json!({"clip":c,"param":"scale","time":later})).unwrap();

    let keys = motion_scale_keys(&s, c);
    assert_eq!(keys[0].interp, Interpolation::Hold);
    assert_eq!(keys[0].value, ParamValue::Float(75.0));
    assert_eq!(keys[1].interp, Interpolation::Linear, "a plain add still uses linear");
    assert_eq!(s.execute("effects.addKeyframe", first).unwrap()["added"], json!(false));
    assert_eq!(motion_scale_keys(&s, c).len(), 1);
}

#[test]
fn set_param_applies_explicit_interpolation_to_new_keys_only() {
    use filmcraft_project::{Interpolation, ParamValue};

    let mut s = demo();
    let c = clip_ids(&s, 0)[0];
    let second = Tick::from_seconds_f64(1.0).0;
    let third = Tick::from_seconds_f64(2.0).0;
    let fourth = Tick::from_seconds_f64(3.0).0;
    let static_edit = s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":80.0,"interp":"bezier"})).unwrap();
    assert_eq!(static_edit["keyframes"], json!(0));

    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":80.0,"keyframe":true,"time":0,"interp":"hold"})).unwrap();
    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":25.0,"time":second,"interp":"easeOut"})).unwrap();
    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":35.0,"time":third})).unwrap();
    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":45.0,"keyframe":true,"time":fourth})).unwrap();
    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":60.0,"keyframe":true,"time":0,"interp":"linear"})).unwrap();
    s.execute("effects.setParam", json!({"clip":c,"param":"scale","value":50.0,"time":second,"interp":"linear"})).unwrap();

    let keys = motion_scale_keys(&s, c);
    assert_eq!(keys.iter().map(|k| k.interp).collect::<Vec<_>>(), [Interpolation::Hold, Interpolation::EaseOut, Interpolation::EaseOut, Interpolation::Linear]);
    assert_eq!(keys[0].value, ParamValue::Float(60.0));
    assert_eq!(keys[1].value, ParamValue::Float(50.0));
}

#[test]
fn toggle_animation_seeds_a_key_with_explicit_interpolation() {
    use filmcraft_project::Interpolation;

    let mut s = demo();
    let c = clip_ids(&s, 0)[0];
    let explicit = json!({"clip":c,"param":"scale","interp":"AutoBezier"});
    s.execute("effects.toggleAnimation", explicit.clone()).unwrap();
    assert_eq!(motion_scale_keys(&s, c)[0].interp, Interpolation::AutoBezier);
    s.execute("effects.toggleAnimation", explicit).unwrap();
    assert!(motion_scale_keys(&s, c).is_empty());
    s.execute("effects.toggleAnimation", json!({"clip":c,"param":"scale"})).unwrap();
    assert_eq!(motion_scale_keys(&s, c)[0].interp, Interpolation::Linear);
}

/// `effects.addKeyframe` is the keyframe diamond of Effect Controls and Properties: it adds a
/// keyframe at the playhead or removes the one there, and the value then follows the keyframes
/// that are left (Premiere's Add/Remove Keyframe), unlike the stopwatch, which drops them all.
#[test]
fn add_keyframe_toggles_the_keyframe_at_the_playhead() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let scale = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("motion").unwrap().params["scale"];
        (p.keyframes.len(), p.f64_at(it.source_time_at(s.playhead())))
    };
    let key = json!({"clip": c, "effect": "motion", "param": "scale"});
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    assert_eq!(scale(&s), (1, 100.0), "the first keyframe turns animation on");
    s.execute("playhead.set", json!({"seconds": 2.5})).unwrap();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_eq!(scale(&s), (2, 50.0));
    // on a keyframe: only that keyframe goes, and Scale is the other keyframe's 100 again
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    assert_eq!(scale(&s), (1, 100.0));
    s.undo();
    assert_eq!(scale(&s), (2, 50.0));
    s.redo();
    assert_eq!(scale(&s), (1, 100.0));
    // A value graph double-click sends the sampled value with the timeline time (#1277).
    let at = filmcraft_time::Tick::from_seconds_f64(1.0);
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": at.0, "value": 40.0})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let p = &it.effect("motion").unwrap().params["scale"];
    let kf = p.keyframes.iter().find(|k| k.time == it.source_time_at(at)).expect("keyframe at 1s");
    assert_eq!(kf.value, filmcraft_project::ParamValue::Float(40.0));
    // The diamond still removes a keyframe that is already there, and ignores a value on that click.
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": at.0, "value": 10.0})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let p = &it.effect("motion").unwrap().params["scale"];
    assert!(p.keyframes.iter().all(|k| k.time != it.source_time_at(at)));
    // Position is a point: the graph sends [x, y]. A single number is the wrong type and adds nothing.
    let at = filmcraft_time::Tick::from_seconds_f64(1.5);
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "position", "time": at.0, "value": [120.0, 80.0]})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let p = &it.effect("motion").unwrap().params["position"];
    let kf = p.keyframes.iter().find(|k| k.time == it.source_time_at(at)).expect("position keyframe");
    assert_eq!(kf.value, filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(120.0, 80.0)));
    // A value outside the parameter's hard range is refused, as `effects.setParam` refuses it.
    let out = filmcraft_time::Tick::from_seconds_f64(0.5);
    assert!(s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": out.0, "value": 10001.0})).is_err());
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    assert!(it.effect("motion").unwrap().params["scale"].keyframes.iter().all(|k| k.time != it.source_time_at(out)));
    let bad = filmcraft_time::Tick::from_seconds_f64(2.0);
    assert!(s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "position", "time": bad.0, "value": 40.0})).is_err());
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    let p = &it.effect("motion").unwrap().params["position"];
    assert!(p.keyframes.iter().all(|k| k.time != it.source_time_at(bad)));
    // parameters that name nothing are errors and change nothing
    for bad in [
        json!({}),
        json!({"clip": c}),
        json!({"clip": u64::MAX, "param": "scale"}),
        json!({"clip": c, "effect": "nope", "param": "scale"}),
        json!({"clip": c, "effect": u64::MAX, "param": "scale"}),
        json!({"clip": c, "effect": "motion", "param": "nope"}),
        json!({"clip": c, "effect": "motion", "param": "scale", "mask": 7}),
    ] {
        assert!(s.execute("effects.addKeyframe", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(scale(&s), (1, 100.0));
    // the stopwatch ends the animation and keeps the value at the playhead
    s.execute("effects.toggleAnimation", key).unwrap();
    assert_eq!(scale(&s), (0, 100.0));
}

/// #3386: `effects.addKeyframe` with a `time` at the clip's out point used to put the keyframe a
/// tick earlier, so a script that then looked for it at the out point found nothing (and
/// `effects.deleteKeyframe` answered `null` either way). An explicit `time` now keeps its place, as
/// in `effects.setParam` (#1055); only the playhead fallback is pinned to the clip. The replies say
/// where the keyframe is (`mediaTime`), whether it was added or toggled off (`added`), and whether a
/// delete removed anything (`removed`).
#[test]
fn add_keyframe_at_the_out_point_stays_there_and_the_replies_say_what_happened() {
    let mut s = demo();
    let (c, start, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.start, it.end())
    };
    let clip = |s: &Session| s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    let media_at = |s: &Session, t: Tick| clip(s).source_time_at(t);
    let keys = |s: &Session| clip(s).effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>();
    let add = |s: &mut Session, time: Tick| s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": time.0})).unwrap();
    let delete = |s: &mut Session, media: Tick| {
        s.execute("effects.deleteKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "mediaTime": media.0})).unwrap()
    };
    let reply = |r: &Value| (r["added"].clone(), r["mediaTime"].clone());

    let r = add(&mut s, start);
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, start).0)), "{r}");

    // at the out point: the keyframe is at the out point, where a script looks for it
    let out = media_at(&s, end);
    let r = add(&mut s, end);
    assert_eq!(reply(&r), (json!(true), json!(out.0)), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start), out]);

    // a delete at a time with no keyframe says so and changes nothing
    let r = delete(&mut s, out - Tick(1));
    assert_eq!(r["removed"], json!(false), "{r}");
    assert_eq!(keys(&s).len(), 2);
    let r = delete(&mut s, out);
    assert_eq!(r["removed"], json!(true), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start)]);

    // adding twice at the same time toggles: the second reply says the keyframe was removed
    assert_eq!(add(&mut s, end)["added"], json!(true));
    let r = add(&mut s, end);
    assert_eq!(reply(&r), (json!(false), json!(out.0)), "{r}");
    assert_eq!(keys(&s), vec![media_at(&s, start)]);

    // past the end it keeps its time too
    let past = end + (end - start);
    let r = add(&mut s, past);
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, past).0)), "{r}");
    let past_media = media_at(&s, past);
    delete(&mut s, past_media);

    // only the playhead fallback is held on the clip: a playhead past the end lands on the start of
    // its last frame, as every other effect edit does
    s.execute("playhead.set", json!({"seconds": past.seconds()})).unwrap();
    let r = s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale"})).unwrap();
    let last = s.sequence_rate().snap(end - Tick(1));
    assert_eq!(reply(&r), (json!(true), json!(media_at(&s, last).0)), "{r}");

    // hostile times neither panic nor leave a half-made keyframe; a delete that names no time is an error
    for t in [i64::MIN, i64::MAX] {
        let _ = s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": t}));
    }
    s.active_sequence().unwrap().check().unwrap();
    assert!(s.execute("effects.deleteKeyframe", json!({"clip": c, "effect": "motion", "param": "scale"})).is_err());
}

/// The keyframe replies are for edits that undo and redo like any other, and the commands refuse to
/// run without an active sequence instead of reporting a keyframe that was never made.
#[test]
fn add_and_delete_keyframe_undo_redo_and_need_a_sequence() {
    let mut s = demo();
    let (c, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.end())
    };
    let keys = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
        it.effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect::<Vec<_>>()
    };
    let out = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.source_time_at(end);
    let key = |extra: Value| {
        let mut p = json!({"clip": c, "effect": "motion", "param": "scale"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        p
    };

    // add at the out point: one undo step that takes the keyframe away and brings it back
    let r = s.execute("effects.addKeyframe", key(json!({"time": end.0}))).unwrap();
    assert_eq!(r["added"], json!(true));
    assert_eq!(keys(&s), vec![out]);
    s.undo();
    assert_eq!(keys(&s), Vec::<Tick>::new(), "undo removes the keyframe");
    s.redo();
    assert_eq!(keys(&s), vec![out], "redo puts it back at the out point");

    // delete it: the same, the other way round
    let r = s.execute("effects.deleteKeyframe", key(json!({"mediaTime": out.0}))).unwrap();
    assert_eq!(r["removed"], json!(true));
    assert_eq!(keys(&s), Vec::<Tick>::new());
    s.undo();
    assert_eq!(keys(&s), vec![out], "undo restores the deleted keyframe");
    s.redo();
    assert_eq!(keys(&s), Vec::<Tick>::new(), "redo deletes it again");

    // no active sequence: both commands are refused, nothing panics, and there is no reply to trust
    let mut empty = Session::default();
    assert!(empty.active_sequence().is_none());
    for (command, extra) in [("effects.addKeyframe", json!({"time": 0})), ("effects.deleteKeyframe", json!({"mediaTime": 0}))] {
        assert!(empty.execute(command, key(extra)).is_err(), "{command} without a sequence");
    }
    assert!(empty.history.undo.is_empty(), "and no undo step was recorded");
}

/// The position half of #3386, read from the project and not from a reply: a keyframe asked for at
/// the clip's out point is at the out point.
#[test]
fn add_keyframe_with_a_time_at_the_out_point_is_not_moved() {
    let mut s = demo();
    let (c, end) = {
        let it = &s.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.end())
    };
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "motion", "param": "scale", "time": end.0})).unwrap();
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.clone();
    let at: Vec<Tick> = it.effect("motion").unwrap().params["scale"].keyframes.iter().map(|k| k.time).collect();
    assert_eq!(at, vec![it.source_time_at(end)], "the keyframe sits at the out point, not a tick before it");
}

/// A clip with a Frame Hold (Hold Filters off) still animates its effects through the hold, so
/// Add/Remove Keyframe at two playhead positions gives two keyframes, and a value set at the second
/// one changes only that one (#1675: they all landed on the held frame, and the second click
/// removed the first keyframe).
#[test]
fn keyframes_on_a_frame_hold_go_where_the_playhead_is() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("clip.frameHoldOptions", json!({"clips": [c], "holdOn": "in", "holdFilters": false})).unwrap();
    let scale = |s: &Session, t: Tick| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        assert!(it.frame_hold.is_some() && !it.hold_filters);
        let p = &it.effect("motion").unwrap().params["scale"];
        (p.keyframes.len(), p.f64_at(it.effect_time_at(t)))
    };
    let key = json!({"clip": c, "effect": "motion", "param": "scale"});
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    let first = s.playhead();
    s.execute("effects.addKeyframe", key.clone()).unwrap();
    s.execute("playhead.set", json!({"seconds": 2.5})).unwrap();
    let second = s.playhead();
    s.execute("effects.addKeyframe", key).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": 50.0})).unwrap();
    assert_eq!(scale(&s, first), (2, 100.0));
    assert_eq!(scale(&s, second), (2, 50.0));
}

/// A mask changed at the playhead on a Frame Hold clip with Hold Filters off is keyed there, where
/// the Program monitor shows it, not on the held frame, where the clip already has a keyframe.
#[test]
fn values_changed_on_a_frame_hold_are_keyed_where_the_playhead_is() {
    use filmcraft_project::{Keyframe, Param, TrackItem};
    #[derive(Debug)]
    enum At {
        MaskFeather,
    }
    fn param<'a>(it: &'a mut TrackItem, at: &At) -> &'a mut Param {
        match at {
            At::MaskFeather => &mut it.effect_mut("opacity").unwrap().masks[0].feather,
        }
    }
    let cases = [(At::MaskFeather, "masks.set", json!({"feather": 30}))];
    for (at, command, params) in cases {
        let mut s = demo();
        let c = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        s.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
        s.execute("masks.add", json!({"clip": c.0, "effect": "opacity", "shape": "ellipse"})).unwrap();
        s.execute("clip.frameHoldOptions", json!({"clips": [c.0], "holdOn": "in", "holdFilters": false})).unwrap();
        let seq = s.state.active_sequence.unwrap();
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1;
        // keyed at both ends, so a value keyed at the held frame (the In) adds no keyframe
        let (a, b) = (it.moving_source_time_at(it.start), it.moving_source_time_at(it.end() - Tick(1)));
        let p = param(it, &at);
        p.keyframes = vec![Keyframe::new(a, p.value.clone()), Keyframe::new(b, p.value.clone())];
        let mid = it.start + Tick(it.duration.0 / 2);
        s.execute("playhead.set", json!({"time": mid.0})).unwrap();
        let ph = s.playhead();
        s.execute(command, params).unwrap();
        let it = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1;
        assert!(it.frame_hold == Some(a) && !it.hold_filters, "{at:?} {command}");
        let now = it.effect_time_at(ph);
        let times: Vec<Tick> = param(it, &at).keyframes.iter().map(|k| k.time).collect();
        assert_eq!(times, vec![a, now, b], "{at:?} {command}: keyed at the playhead");
    }
}

/// `effects.setParam` writes a keyframe only on an animated parameter. An agent that sends a value
/// with a `time` to a parameter that is not animated gets a static value (the result says so:
/// 0 keyframes); `"keyframe": true` is the stopwatch and the value in one step.
#[test]
fn set_param_writes_a_keyframe_when_asked_or_animated() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    // (keyframes, static value, value at 0.5 s, value at 2.5 s)
    let scale = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("motion").unwrap().params["scale"];
        let at = |seconds: f64| p.f64_at(it.source_time_at(Tick::from_seconds_f64(seconds)));
        (p.keyframes.len(), p.value.as_f64().unwrap(), at(0.5), at(2.5))
    };
    let set = |value: f64, seconds: f64| json!({"clip": c, "effect": "motion", "param": "scale", "value": value, "seconds": seconds});
    // not animated: the time is not used and the value is static
    let r = s.execute("effects.setParam", set(80.0, 0.5)).unwrap();
    assert_eq!(r["keyframes"], 0, "{r}");
    assert_eq!(scale(&s), (0, 80.0, 80.0, 80.0));
    // `keyframe`: the parameter becomes animated at that time
    let mut first = set(60.0, 0.5);
    first["keyframe"] = json!(true);
    let r = s.execute("effects.setParam", first).unwrap();
    assert_eq!(r, json!({"keyframes": 1, "param": "scale", "value": 60.0}));
    assert_eq!(scale(&s).0, 1);
    // animated now, so a plain set at another time is a second keyframe
    let r = s.execute("effects.setParam", set(120.0, 2.5)).unwrap();
    assert_eq!(r, json!({"keyframes": 2, "param": "scale", "value": 120.0}));
    let (n, _, a, b) = scale(&s);
    assert_eq!((n, a, b), (2, 60.0, 120.0));
    // a keyframe that is already there is replaced, not doubled
    let mut again = set(70.0, 0.5);
    again["keyframe"] = json!(true);
    assert_eq!(s.execute("effects.setParam", again).unwrap()["keyframes"], 2);
    assert_eq!(scale(&s).2, 70.0);
    s.undo();
    assert_eq!(scale(&s).2, 60.0);
    s.undo();
    assert_eq!(scale(&s).0, 1);
    s.redo();
    s.redo();
    let (n, _, a, b) = scale(&s);
    assert_eq!((n, a, b), (2, 70.0, 120.0));
    // a parameter that cannot be animated refuses the keyframe and keeps its value
    let blend = json!({"clip": c, "effect": "opacity", "param": "blend", "value": 8, "keyframe": true});
    let e = s.execute("effects.setParam", blend).unwrap_err().to_string();
    assert!(e.contains("cannot be animated"), "{e}");
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    assert_eq!(it.effect("opacity").unwrap().params["blend"].value, filmcraft_project::ParamValue::Choice(0));
    // `keyframe` that is not a bool means no keyframe request
    let mut odd = set(70.0, 0.5);
    odd["keyframe"] = json!("yes");
    assert_eq!(s.execute("effects.setParam", odd).unwrap()["keyframes"], 2);
}

/// The response reflects the stored point when extra input coordinates are ignored.
#[test]
fn set_param_reports_the_stored_vector_value() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let result = s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "position", "value": [11.0, 22.0, 33.0]})).unwrap();
    assert_eq!(result, json!({"keyframes": 0, "param": "position", "value": [11.0, 22.0]}));

    let sequence = s.execute("sequence.inspect", json!({})).unwrap();
    let effects = sequence["video"][0]["items"][0]["effects"].as_array().unwrap();
    let motion = effects.iter().find(|e| e["effect"] == "motion").unwrap();
    assert_eq!(motion["params"]["position"]["value"], "Vec2(Vec2 { x: 11.0, y: 22.0 })");
}

/// A static edit succeeds without creating keyframes; its response identifies the accepted value.
#[test]
fn set_param_reports_static_value_and_parameter() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    for (effect, param, value, stored, inspected) in
        [("opacity", "blend", json!("Screen"), json!(8), "Choice(8)"), ("motion", "scale", json!(80.0), json!(80.0), "Float(80.0)")]
    {
        let result = s.execute("effects.setParam", json!({"clip": c, "effect": effect, "param": param, "value": value})).unwrap();
        assert_eq!(result, json!({"keyframes": 0, "param": param, "value": stored}));
        let sequence = s.execute("sequence.inspect", json!({})).unwrap();
        let effects = sequence["video"][0]["items"][0]["effects"].as_array().unwrap();
        let effect = effects.iter().find(|e| e["effect"] == effect).unwrap();
        assert_eq!(effect["params"][param]["value"], inspected);
        assert_eq!(effect["params"][param]["keyframes"], 0);
    }
}

/// A keyframe set with a `time` outside the clip stays at that time (#1055), before the start as
/// after the end: a ramp that spans a cut shows its true slice, and a clip-end keyframe is not
/// overwritten by a later one. Only the playhead fallback is pinned to the clip.
#[test]
fn set_param_keeps_a_keyframe_outside_the_clip_at_its_time() {
    let mut s = demo();
    let it = s.active_sequence().unwrap().video_tracks[0].items[1].clone();
    let (c, start, end) = (it.id.0, it.start, it.end());
    let opacity = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        let p = &it.effect("opacity").unwrap().params["opacity"];
        (p.keyframes.iter().map(|k| (k.time, k.value.as_f64().unwrap())).collect::<Vec<_>>(), it.clone())
    };
    let set = |value: f64, time: Tick| json!({"clip": c, "effect": "opacity", "param": "opacity", "value": value, "time": time.0, "keyframe": true});
    let len = end - start;
    // Case A: a keyframe exactly at the clip end, then one past it, gives three keyframes
    s.execute("effects.setParam", set(100.0, start)).unwrap();
    s.execute("effects.setParam", set(100.0, end)).unwrap();
    let r = s.execute("effects.setParam", set(20.0, end + len)).unwrap();
    assert_eq!(r["keyframes"], 3, "{r}");
    let (keys, it) = opacity(&s);
    assert_eq!(keys, vec![(it.source_time_at(start), 100.0), (it.source_time_at(end), 100.0), (it.source_time_at(end + len), 20.0)]);
    // Case B: a ramp past the end is not compressed; halfway through the clip is a quarter of the way down
    s.undo();
    s.undo();
    let r = s.execute("effects.setParam", set(0.0, end + len)).unwrap();
    assert_eq!(r["keyframes"], 2, "{r}");
    let (_, it) = opacity(&s);
    let p = it.effect("opacity").unwrap().params["opacity"].clone();
    let mid = start + Tick(len.0 / 2);
    assert!((p.f64_at(it.source_time_at(mid)) - 75.0).abs() < 0.5, "{}", p.f64_at(it.source_time_at(mid)));
    // before the start the same holds: the keyframe keeps its time and the ramp its slope
    s.undo();
    s.undo();
    s.execute("effects.setParam", set(0.0, start - len)).unwrap();
    s.execute("effects.setParam", set(100.0, end)).unwrap();
    let (keys, it) = opacity(&s);
    assert_eq!(keys, vec![(it.source_time_at(start - len), 0.0), (it.source_time_at(end), 100.0)]);
    let p = it.effect("opacity").unwrap().params["opacity"].clone();
    assert!((p.f64_at(it.source_time_at(start)) - 50.0).abs() < 0.5, "{}", p.f64_at(it.source_time_at(start)));
    // hostile times saturate instead of overflowing
    for t in [i64::MIN, i64::MAX] {
        s.execute("effects.setParam", json!({"clip": c, "effect": "opacity", "param": "opacity", "value": 50.0, "time": t})).unwrap();
    }
    // with no `time`, a playhead past the clip still lands on its last frame
    s.undo();
    s.undo();
    s.execute("playhead.set", json!({"time": (end + len).0})).unwrap();
    s.execute("effects.setParam", json!({"clip": c, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    let (keys, it) = opacity(&s);
    let last = s.sequence_rate().snap(end - Tick(1));
    assert!(keys.contains(&(it.source_time_at(last), 40.0)), "{keys:?}");
}

/// A choice parameter takes its option name as well as its index, as transition parameters do
/// (`effects.list {"detail": true}` lists the names).
#[test]
fn set_param_takes_a_choice_by_name() {
    use filmcraft_project::ParamValue;
    let mut s = demo();
    let c = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let blend =
        |s: &Session| s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.effect("opacity").unwrap().params["blend"].value.clone();
    let set = |value: serde_json::Value| json!({"clip": c, "effect": "opacity", "param": "blend", "value": value});
    s.execute("effects.setParam", set(json!("Screen"))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(8));
    s.execute("effects.setParam", set(json!("linear dodge (add)"))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(10), "names are matched without case");
    s.execute("effects.setParam", set(json!(12))).unwrap();
    assert_eq!(blend(&s), ParamValue::Choice(12), "an index works as before");
    s.undo();
    assert_eq!(blend(&s), ParamValue::Choice(10));
    s.redo();
    assert_eq!(blend(&s), ParamValue::Choice(12));
    // a name that is not an option is an error that lists the options and changes nothing
    let e = s.execute("effects.setParam", set(json!("Glow"))).unwrap_err().to_string();
    assert!(e.contains("Screen") && e.contains("Overlay"), "{e}");
    for bad in [json!(""), json!(null), json!([8]), json!({"name": "Screen"}), json!(-1), json!(1.5), json!(u64::from(u32::MAX) + 1)] {
        assert!(s.execute("effects.setParam", set(bad.clone())).is_err(), "{bad}");
    }
    assert_eq!(blend(&s), ParamValue::Choice(12));
    // a name is still the wrong type for a parameter that is not a choice
    assert!(s.execute("effects.setParam", json!({"clip": c, "effect": "motion", "param": "scale", "value": "Screen"})).is_err());
}

/// Dragging the Volume line or one of its keyframes in the timeline (#223) sends a keyframe edit
/// every frame; `merge` keeps the whole drag one undo step and `begin` starts the next one.
#[test]
fn keyframe_drags_are_one_undo_step() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let level = |s: &Session| -> Vec<(i64, f64)> {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        it.effect("volume").unwrap().params["level"].keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()
    };
    let key = json!({"clip": c, "effect": "volume", "param": "level"});
    for sec in [0.5, 1.5] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("effects.addKeyframe", key.clone()).unwrap();
    }
    let before = level(&s);
    let [(t0, _), (t1, _)] = before[..] else { panic!("two keyframes: {before:?}") };

    // the line between them: both keyframes move together, frame after frame
    for (i, v) in [-1.0, -2.0, -3.0].into_iter().enumerate() {
        for t in [t0, t1] {
            let p = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": t, "value": v, "merge": true, "begin": i == 0 && t == t0});
            s.execute("effects.setKeyframe", p).unwrap();
        }
    }
    assert_eq!(level(&s), [(t0, -3.0), (t1, -3.0)]);
    s.undo();
    assert_eq!(level(&s), before);

    // one keyframe: time and value in one command
    let mut at = t1;
    for (i, d) in [1000, 2000, 3000].into_iter().enumerate() {
        let p = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": at, "to": t1 + d, "value": -6.0, "merge": true, "begin": i == 0});
        s.execute("effects.moveKeyframe", p).unwrap();
        at = t1 + d;
    }
    assert_eq!(level(&s), [before[0], (t1 + 3000, -6.0)]);
    s.undo();
    assert_eq!(level(&s), before);

    let bad = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": t0, "to": t0 + 1, "value": "loud"});
    assert!(s.execute("effects.moveKeyframe", bad).is_err());
    assert_eq!(level(&s), before);
}

/// `effects.setKeyframe`, and `effects.moveKeyframe` with a value, refuse a number outside the parameter's range as
/// `effects.addKeyframe` does: nothing changes and no undo step is made.
#[test]
fn a_keyframe_is_not_set_outside_the_range() {
    let mut s = demo();
    let c = clip_ids(&s, 0)[0];
    s.execute("effects.addKeyframe", json!({"clip":c,"effect":"opacity","param":"opacity","time":0,"value":40.0})).unwrap();
    let keys = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        it.effect("opacity").unwrap().params["opacity"].keyframes.clone()
    };
    let def = filmcraft_project::find_effect("opacity").unwrap().param("opacity").unwrap();
    let filmcraft_project::ParamKind::Float { min, max, .. } = def.kind else { panic!("a range") };
    let (was, steps) = (keys(&s), s.history.undo.len());
    let at = was[0].time.0;
    let key = |more: serde_json::Value| {
        let mut p = json!({"clip":c,"effect":"opacity","param":"opacity","mediaTime":at});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    for value in [min - 1.0, max + 1.0] {
        for (command, p) in [("effects.setKeyframe", key(json!({"value":value}))), ("effects.moveKeyframe", key(json!({"to":at + 1,"value":value})))] {
            let refused = s.execute(command, p).expect_err(command).to_string();
            assert!(refused.contains("must be between"), "{command} {value}: {refused}");
        }
    }
    assert_eq!((keys(&s), s.history.undo.len()), (was, steps), "none of them changed anything");
    s.execute("effects.setKeyframe", key(json!({"value":max}))).unwrap();
    assert_eq!(keys(&s)[0].value, filmcraft_project::ParamValue::Float(max));
}

/// A stored project can hold a level past Volume's range. Such a keyframe still moves in time and keeps its level;
/// a new level past the range is refused.
#[test]
fn a_keyframe_past_the_range_moves_in_time_and_keeps_its_level() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let level = |more: serde_json::Value| {
        let mut p = json!({"clip":c,"effect":"volume","param":"level"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    let keys = |s: &Session| -> Vec<(i64, f64)> {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        it.effect("volume").unwrap().params["level"].keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()
    };
    let second = Tick::from_seconds_f64(1.0).0;
    for (time, value) in [(0, -6.0), (second, -9.0)] {
        s.execute("effects.addKeyframe", level(json!({"time":time,"value":value}))).unwrap();
    }
    let (first, other) = (keys(&s)[0].0, keys(&s)[1].0);
    let far = 40.0;
    let seq = s.state.active_sequence.unwrap();
    let (_, it) = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().find_item_mut(filmcraft_project::ClipId(c)).unwrap();
    let stored = &mut it.effect_mut("volume").unwrap().param_mut("level").unwrap().keyframes[0];
    stored.value = filmcraft_project::ParamValue::Float(far);
    // held, so the level sampled up to the next keyframe is past the range too
    stored.interp = filmcraft_project::Interpolation::Hold;
    let was = keys(&s);

    s.execute("effects.moveKeyframe", level(json!({"mediaTime":first,"to":first + 1,"value":far}))).unwrap();
    assert_eq!(keys(&s), [(first + 1, far), was[1]]);
    s.undo();
    s.execute("effects.setKeyframe", level(json!({"mediaTime":first,"value":far,"outInfluence":0.5}))).unwrap();
    assert_eq!(keys(&s), was);
    let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
    assert_eq!(it.effect("volume").unwrap().params["level"].keyframes[0].out_influence, 0.5);

    // a new keyframe has no level of its own to keep, even where the sampled one is the number given
    let refused = s.execute("effects.addKeyframe", level(json!({"time":second / 2,"value":far})));
    assert!(refused.expect_err("a new keyframe").to_string().contains("must be between"));
    assert_eq!(keys(&s), was);

    // its own level is no leave for a level still further out, nor for another keyframe
    for (at, value) in [(first, far + 1.0), (other, far)] {
        let refused = s.execute("effects.moveKeyframe", level(json!({"mediaTime":at,"to":at + 1,"value":value})));
        assert!(refused.expect_err("out of range").to_string().contains("must be between"));
    }
    assert_eq!(keys(&s), was);
}

/// A mask's feather, opacity and expansion have a range too, and the commands that set them refuse a number outside it.
#[test]
fn a_masks_numbers_are_not_set_outside_their_range() {
    let mut s = demo();
    let c = clip_ids(&s, 0)[0];
    s.execute("masks.add", json!({"clip":c,"effect":"opacity"})).unwrap();
    let on = |param: &str, more: serde_json::Value| {
        let mut p = json!({"clip":c,"effect":"opacity","mask":0,"param":param});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    let mask = |s: &Session| s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1.effect("opacity").unwrap().masks[0].clone();
    let second = Tick::from_seconds_f64(1.0).0;
    for def in filmcraft_project::mask::mask_param_defs() {
        let filmcraft_project::ParamKind::Float { min, max, .. } = def.kind else { continue };
        let param = def.id;
        let key = s.execute("effects.addKeyframe", on(param, json!({"time":0}))).unwrap()["mediaTime"].as_i64().unwrap();
        let (was, steps) = (mask(&s), s.history.undo.len());
        for value in [min - 1.0, max + 1.0] {
            for (command, more) in [
                ("effects.setParam", json!({"value":value})),
                ("effects.addKeyframe", json!({"time":second,"value":value})),
                ("effects.setKeyframe", json!({"mediaTime":key,"value":value})),
                ("effects.moveKeyframe", json!({"mediaTime":key,"to":key + 1,"value":value})),
            ] {
                let refused = s.execute(command, on(param, more)).expect_err(command).to_string();
                assert!(refused.contains("must be between"), "{command} {param} {value}: {refused}");
            }
        }
        assert_eq!((mask(&s), s.history.undo.len()), (was, steps), "{param}: none of them changed anything");
        s.execute("effects.setKeyframe", on(param, json!({"mediaTime":key,"value":max}))).unwrap();
        assert_eq!(mask(&s).param(param).unwrap().keyframes[0].value, filmcraft_project::ParamValue::Float(max), "{param}");
    }
}

#[test]
fn transitions_and_markers() {
    let mut s = demo();
    let q = s.active_sequence().unwrap();
    let cut = q.video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    s.execute("sequence.applyVideoTransition", json!({"effect": "wipe"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.video_tracks[0].transitions.iter().any(|t| t.effect.effect == "wipe"));
    let n = q.markers.len();
    s.execute("markers.add", json!({"name": "Test"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().markers.len(), n + 1);
}

fn dissolve_pair(tail: i64, head: i64) -> Session {
    let mut s = demo();
    let rate = s.sequence_rate();
    let p = Arc::make_mut(&mut s.project);
    let seq = p.sequence_mut(s.state.active_sequence.unwrap()).unwrap();
    for track in seq.all_tracks_mut() {
        track.transitions.clear();
        track.items.truncate(2);
    }
    seq.video_tracks.truncate(1);
    seq.audio_tracks.truncate(1);
    let items = [seq.video_tracks[0].items[0].item, seq.video_tracks[0].items[1].item];
    for track in seq.all_tracks_mut() {
        track.locked = false;
        for (index, it) in track.items.iter_mut().enumerate() {
            it.item = items[index];
            it.link = Some(100 + index as u64);
            it.duration = rate.tick_of(60);
            it.start = if index == 0 { Tick::ZERO } else { it.duration };
            it.source_in = if index == 0 { Tick::ZERO } else { rate.tick_of(head) };
        }
    }
    for (item, frames) in [(items[0], 60 + tail), (items[1], 60 + head)] {
        let info = &mut p.item_mut(item).unwrap().as_media_mut().unwrap().info;
        info.kind = filmcraft_media::MediaKind::Movie;
        info.duration = rate.tick_of(frames);
    }
    s.set_playhead(rate.tick_of(60));
    s
}

#[test]
fn ripple_dissolve_only_trims_the_missing_handles_and_undo_restores_both_tracks() {
    for (tail, head, trim_out, trim_in) in [(0, 0, 6, 6), (2, 4, 4, 2), (8, 10, 0, 0)] {
        let mut s = dissolve_pair(tail, head);
        let before = s.project.clone();
        let rate = s.sequence_rate();
        let clip = clip_ids(&s, 0)[0];
        s.execute("sequence.rippleDissolve", json!({"clip": clip, "edge": "out", "frames": 12})).unwrap();
        let seq = s.active_sequence().unwrap();
        let cut = rate.tick_of(60 - trim_out);
        for track in seq.all_tracks() {
            assert_eq!(track.items[0].end(), cut);
            assert_eq!(track.items[1].start, cut);
            assert_eq!(track.items[1].source_in, rate.tick_of(head + trim_in));
            assert_eq!(track.items[1].end(), rate.tick_of(120 - trim_in - trim_out));
        }
        let tr = &seq.video_tracks[0].transitions[0];
        assert_eq!(tr.effect.effect, "cross_dissolve");
        assert_eq!((tr.start, tr.end()), (cut - rate.tick_of(6), cut + rate.tick_of(6)));
        let applied = s.project.clone();
        s.undo().unwrap();
        assert_eq!(s.project, before);
        s.redo().unwrap();
        assert_eq!(s.project, applied);
    }
}

#[test]
fn ripple_dissolve_follows_the_marker_setting_at_each_trim() {
    for enabled in [true, false] {
        let mut s = dissolve_pair(0, 0);
        let rate = s.sequence_rate();
        let id = s.state.active_sequence.unwrap();
        Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().markers.clear();
        for frame in [50, 55, 64, 66, 80] {
            s.execute("markers.add", json!({"time":rate.tick_of(frame).0})).unwrap();
        }
        s.state.ripple_sequence_markers = enabled;
        let before = s.project.clone();
        s.execute("sequence.rippleDissolve", json!({"frames":12})).unwrap();
        let positions: Vec<_> = s.active_sequence().unwrap().markers.iter().map(|m| rate.frame_at(m.start)).collect();
        assert_eq!(positions, if enabled { vec![50, 54, 68] } else { vec![50, 55, 64, 66, 80] });
        s.undo().unwrap();
        assert_eq!(s.project, before);
    }
}

#[test]
fn ripple_dissolve_refuses_to_shorten_an_explicit_duration_even_with_spare_media() {
    let mut s = dissolve_pair(60, 60);
    let before = s.project.clone();
    let clip = clip_ids(&s, 0)[0];
    let undo = s.history.undo.len();
    for frames in [140, i64::from(u32::MAX)] {
        assert!(s.execute("sequence.rippleDissolve", json!({"clip":clip, "edge":"out", "frames":frames})).is_err());
        assert!(Arc::ptr_eq(&before, &s.project));
        assert_eq!(s.history.undo.len(), undo);
    }
    s.execute("sequence.rippleDissolve", json!({"clip":clip, "edge":"out", "frames":120})).unwrap();
    assert_eq!(s.active_sequence().unwrap().video_tracks[0].transitions[0].duration, s.sequence_rate().tick_of(120));
}

#[test]
fn ripple_dissolve_rejects_bad_inputs_and_blocked_second_trims_atomically() {
    let mut empty = Session::default();
    let original = empty.project.clone();
    assert!(!empty.is_enabled("sequence.rippleDissolve"));
    assert!(matches!(empty.execute("sequence.rippleDissolve", json!({})), Err(EngineError::Disabled(..))));
    assert!(Arc::ptr_eq(&empty.project, &original));
    assert!(!empty.history.can_undo());

    let mut s = dissolve_pair(0, 0);
    let before = s.project.clone();
    for p in [json!({"clip": -1}), json!({"frames": 0}), json!({"frames": 2.5}), json!({"edge": "near"}), json!({"frames": 90})] {
        assert!(s.execute("sequence.rippleDissolve", p).is_err());
        assert_eq!(s.project, before);
    }
    let id = s.state.active_sequence.unwrap();
    let short = s.sequence_rate().tick_of(3);
    // The outgoing trim can finish, but the incoming linked audio is too short.
    Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().audio_tracks[0].items[1].duration = short;
    let before = s.project.clone();
    assert!(s.execute("sequence.rippleDissolve", json!({"frames": 12})).is_err());
    assert_eq!(s.project, before);
    Arc::make_mut(&mut s.project).sequence_mut(id).unwrap().audio_tracks[0].locked = true;
    let before = s.project.clone();
    assert!(s.execute("sequence.rippleDissolve", json!({"frames": 12})).is_err());
    assert_eq!(s.project, before);
}

#[test]
fn every_video_transition_applies_via_command() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let defs: Vec<_> =
        filmcraft_project::effect_defs().iter().filter(|d| d.kind == filmcraft_project::EffectKind::VideoTransition && d.category[0] != "Obsolete").collect();
    assert_eq!(defs.len(), 85 + 21);
    for (i, d) in defs.iter().enumerate() {
        // alternate id and display-name lookups
        let name = if i % 2 == 0 { d.id } else { d.name };
        let r = s.execute("sequence.applyVideoTransition", json!({"effect": name})).unwrap_or_else(|e| panic!("{}: {e}", d.id));
        let q = s.active_sequence().unwrap();
        let tr = q.video_tracks[0].transitions.iter().find(|t| t.id.0 == r["transition"].as_u64().unwrap()).unwrap();
        assert_eq!(tr.effect.effect, d.id);
        // rendering the middle of the transition works through the engine
        let mid = tr.start + tr.duration.mul_ratio(1, 2);
        s.execute("playhead.set", json!({"time": mid.0})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active_sequence().unwrap().video_tracks[0].transitions.iter().all(|t| t.id.0 != r["transition"].as_u64().unwrap()));
        s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    }
    // names shared with video effects resolve to the transition here
    let r = s.execute("sequence.applyVideoTransition", json!({"effect": "Mosaic"})).unwrap();
    let q = s.active_sequence().unwrap();
    assert!(q.video_tracks[0].transitions.iter().any(|t| t.id.0 == r["transition"].as_u64().unwrap() && t.effect.effect == "mosaic_transition"));
    assert!(s.execute("sequence.applyVideoTransition", json!({"effect": "Constant Power"})).is_err());
}

#[test]
fn flicker_holds_whole_frames_and_blends_independently() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let r = s.execute("sequence.applyVideoTransition", json!({"effect": "Flicker", "params": {"hold_frames": 2.5, "seed": 17}})).unwrap();
    let id = r["transition"].as_u64().unwrap();
    let values = |s: &Session| {
        let tr = s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|tr| tr.id.0 == id).unwrap();
        ["hold_frames", "blend", "seed"].map(|key| tr.effect.f64_at(key, Tick::ZERO))
    };
    assert_eq!(values(&s), [3.0, 60.0, 17.0]);
    for (input, hold) in [(-1.0, 1.0), (5.9, 6.0), (12.0, 10.0)] {
        s.execute("sequence.setTransition", json!({"transition": id, "params": {"hold_frames": input, "blend": 45.5}})).unwrap();
        assert_eq!(values(&s), [hold, 45.5, 17.0]);
    }
    s.execute("sequence.setTransition", json!({"transition": id, "params": {"blend": 110}})).unwrap();
    assert_eq!(values(&s), [10.0, 100.0, 17.0]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(values(&s), [10.0, 45.5, 17.0]);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(values(&s), [10.0, 100.0, 17.0]);
}

#[test]
fn legacy_transition_edges_reset_and_undo_without_changing_the_cut() {
    for (kind, direction) in [("clock_wipe_legacy", "Top Left"), ("push_legacy", "From East")] {
        let mut s = demo();
        let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
        s.execute("playhead.set", json!({"time": cut.0})).unwrap();
        let r = s.execute("sequence.applyVideoTransition", json!({"effect": kind, "frames": 30})).unwrap();
        let id = r["transition"].as_u64().unwrap();
        let read = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id.0 == id).unwrap().clone();
        let original = read(&s);
        let params = json!({"direction": direction, "border_width": 8, "antialias": "Medium"});
        s.execute("sequence.setTransition", json!({"transition": id, "params": params, "reverse": true})).unwrap();
        let edited = read(&s);
        assert_ne!(edited.effect, original.effect);
        assert_eq!(edited.effect.f64_at("border_width", Tick::ZERO), 8.0);
        s.execute("sequence.setTransition", json!({"transition": id, "reset": true})).unwrap();
        let reset = read(&s);
        assert!(reset.reverse);
        assert_eq!(reset.effect, original.effect);
        assert_eq!((reset.start, reset.duration), (original.start, original.duration));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(read(&s).effect, edited.effect);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(read(&s).effect, original.effect);
    }
}

#[test]
fn transition_seed_is_integral_on_apply_and_edit_without_rounding_amount() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let r = s.execute("sequence.applyVideoTransition", json!({"effect": "Chaos", "params": {"seed": 9.9, "amount": 17.25}})).unwrap();
    let id = r["transition"].as_u64().unwrap();
    let values = |s: &Session| {
        let tr = s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|tr| tr.id.0 == id).unwrap();
        (tr.effect.f64_at("seed", Tick::ZERO), tr.effect.f64_at("amount", Tick::ZERO))
    };
    assert_eq!(values(&s), (10.0, 17.25));
    for (input, expected) in [(8.49, 8.0), (9.5, 10.0), (-1.0, 0.0), (12345.0, 9999.0)] {
        s.execute("sequence.setTransition", json!({"transition": id, "params": {"seed": input}})).unwrap();
        assert_eq!(values(&s), (expected, 17.25));
    }
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(values(&s), (0.0, 17.25));
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(values(&s), (9999.0, 17.25));
}

#[test]
fn legacy_radial_direction_survives_reopen_and_reset_undo() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let r = s.execute("sequence.applyVideoTransition", json!({"effect": "radial_wipe_legacy", "frames": 30, "reverse": true})).unwrap();
    let id = r["transition"].as_u64().unwrap();
    let read = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id.0 == id).unwrap().clone();
    let initial = read(&s);
    s.execute("sequence.setTransition", json!({"transition": id, "params": {"direction": "Bottom Right"}})).unwrap();
    let edited = read(&s);
    assert_ne!(edited.effect, initial.effect);
    let reopened: filmcraft_project::Transition = serde_json::from_str(&serde_json::to_string(&edited).unwrap()).unwrap();
    assert_eq!(reopened, edited);
    s.execute("sequence.setTransition", json!({"transition": id, "reset": true})).unwrap();
    assert_eq!(read(&s), initial);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(read(&s), edited);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(read(&s), initial);
}

#[test]
fn transition_params_and_reverse_via_commands() {
    let mut s = demo();
    let cut = s.active_sequence().unwrap().video_tracks[0].items[2].start;
    s.execute("playhead.set", json!({"time": cut.0})).unwrap();
    let r = s
        .execute(
            "sequence.applyVideoTransition",
            json!({"effect": "Iris Round", "params": {"border_width": 12.0, "border_color": "#ff0000", "antialias": "High"}, "reverse": true}),
        )
        .unwrap();
    let id = r["transition"].as_u64().unwrap();
    let find = |s: &Session| s.active_sequence().unwrap().video_tracks[0].transitions.iter().find(|t| t.id.0 == id).cloned().unwrap();
    let tr = find(&s);
    assert!(tr.reverse);
    assert_eq!(tr.effect.params["border_width"].value, filmcraft_project::ParamValue::Float(12.0));
    assert_eq!(tr.effect.params["antialias"].value, filmcraft_project::ParamValue::Choice(3));
    s.execute("sequence.setTransition", json!({"transition": id, "params": {"center": [100.0, 50.0], "border_width": 9999.0}, "reverse": false})).unwrap();
    let tr = find(&s);
    assert!(!tr.reverse);
    assert_eq!(tr.effect.params["border_width"].value, filmcraft_project::ParamValue::Float(200.0), "clamped to the range");
    assert!(s.execute("sequence.setTransition", json!({"transition": id, "params": {"nope": 1}})).is_err());
    assert!(s.execute("sequence.setTransition", json!({"transition": id, "params": {"antialias": "Ultra"}})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(find(&s).reverse, "setTransition is one undo step");
    s.execute("sequence.setTransition", json!({"transition": id, "reset": true})).unwrap();
    assert_eq!(find(&s).effect.params["border_width"].value, filmcraft_project::ParamValue::Float(0.0));
    let seq = s.execute("sequence.inspect", json!({})).unwrap();
    let js = seq["video"][0]["transitions"].as_array().unwrap().iter().find(|t| t["id"] == id).unwrap().clone();
    assert_eq!(js["effect"], "iris_round");
    assert!(js["params"]["border_width"].is_object() || js["params"]["border_width"].is_number(), "{js}");
}

#[test]
fn effects_list_reports_transition_folders() {
    let s = demo();
    let mut s = s;
    let all = s.execute("effects.list", json!({"kind": "VideoTransition"})).unwrap();
    let all = all.as_array().unwrap();
    assert!(all.iter().all(|e| e["kind"] == "VideoTransition" && e["folder"].is_string()));
    let wipes = s.execute("effects.list", json!({"folder": "Video Transitions/Wipe", "detail": true})).unwrap();
    let wipes = wipes.as_array().unwrap();
    assert_eq!(wipes.len(), 10);
    let lw = wipes.iter().find(|e| e["id"] == "linear_wipe").unwrap();
    assert_eq!(lw["folder"], "Wipe");
    assert_eq!(lw["path"], "Video Transitions/Wipe");
    let aa = lw["paramInfo"].as_array().unwrap().iter().find(|p| p["id"] == "antialias").unwrap();
    assert_eq!(aa["type"], "choice");
    assert_eq!(aa["options"].as_array().unwrap().len(), 4);
    let legacy = s.execute("effects.list", json!({"folder": "Legacy/Video Transitions"})).unwrap();
    assert_eq!(legacy.as_array().unwrap().len(), 21);
    // the default transition accepts names shared with video effects
    s.execute("effects.setDefaultTransition", json!({"effect": "Mosaic"})).unwrap();
    assert_eq!(s.state.default_video_transition, "mosaic_transition");
}

#[test]
fn commands_are_unique_and_described() {
    let mut ids = std::collections::HashSet::new();
    for c in command_specs() {
        assert!(ids.insert(c.id), "duplicate {}", c.id);
    }
    assert!(command_specs().len() > 90, "{}", command_specs().len());
    let s = demo();
    let list = commands::inspect_project(&s);
    assert!(list["root"]["children"].as_array().unwrap().len() >= 4);
}

#[test]
fn save_and_open_roundtrip() {
    let dir = std::env::temp_dir().join(format!("fc-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("demo.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(!s.is_dirty());
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(*t.project, *s.project);
    // media re-created from generator refs
    assert!(t.render_program(0.1).is_some());
    std::fs::remove_dir_all(dir).ok();
}

/// Demo project with sync lock off on every track except V1/A1 (the A2 score spans every cut).
fn demo_unlocked() -> Session {
    let mut s = demo();
    for t in ["V2", "V3", "A2", "A3"] {
        let _ = s.execute("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    s
}

fn v1(s: &Session) -> Vec<(u64, Tick, Tick)> {
    s.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| (i.id.0, i.start, i.end())).collect()
}

#[test]
fn trim_mode_roll_ripple_and_toggle() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let clips = v1(&s);
    // park near the first V1 cut and pick it as a roll
    let cut = clips[0].2;
    s.execute("playhead.set", json!({"time": (cut + rate.tick_of(2)).0})).unwrap();
    let r = s.execute("trim.selectNearest", json!({"kind": "roll"})).unwrap();
    assert!(!r["editPoints"].as_array().unwrap().is_empty());
    let dur_before = s.active_sequence().unwrap().duration();
    s.execute("trim.forwardMany", json!({})).unwrap();
    let after = v1(&s);
    let left = after.iter().find(|c| c.0 == clips[0].0).unwrap();
    assert_eq!(left.2, cut + rate.tick_of(5), "roll moved the cut 5 frames later");
    assert_eq!(s.active_sequence().unwrap().duration(), dur_before, "roll keeps the duration");
    // toggle Roll -> Trim -> Ripple; ripple backward shortens the sequence
    s.execute("trim.toggleType", json!({})).unwrap();
    s.execute("trim.toggleType", json!({})).unwrap();
    assert_eq!(s.state.edit_points[0].kind, crate::trim::TrimKind::Ripple);
    let d0 = s.active_sequence().unwrap().duration();
    s.execute("trim.backward", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().duration() <= d0, "ripple trim back must not lengthen");
    s.execute("trim.clear", json!({})).unwrap();
    assert!(s.execute("trim.forward", json!({})).is_err(), "disabled without edit points");
}

#[test]
fn ripple_trim_to_playhead_q_w() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let clips = v1(&s);
    let (id, start, end) = clips[1];
    let d0 = s.active_sequence().unwrap().duration();
    // W: ripple trim the end of the clip under the playhead to the playhead
    let ph = start + rate.tick_of(10);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.rippleNext", json!({})).unwrap();
    let c = v1(&s).into_iter().find(|c| c.0 == id).unwrap();
    assert_eq!(c.2, ph, "clip now ends at the playhead");
    assert_eq!(s.active_sequence().unwrap().duration(), d0 - (end - ph), "later material rippled left");
    // Q: ripple trim the start of the (new) clip under the playhead to the playhead
    let (_, start2, end2) = v1(&s)[2];
    let d1 = s.active_sequence().unwrap().duration();
    let ph2 = start2 + rate.tick_of(6);
    s.execute("playhead.set", json!({"time": ph2.0})).unwrap();
    s.execute("trim.ripplePrevious", json!({})).unwrap();
    let c2 = v1(&s).into_iter().find(|c| c.1 == start2).expect("a clip still starts at the old edit");
    assert_eq!(c2.2, end2 - rate.tick_of(6), "its head (6 frames) was removed");
    assert_eq!(s.active_sequence().unwrap().duration(), d1 - rate.tick_of(6));
    assert_eq!(s.playhead(), start2, "playhead parks on the new edit");
}

/// Just the first and third V1 clips, with the time between them empty on every track. Returns
/// (first clip's end, second clip's start).
fn demo_with_gap() -> (Session, Tick, Tick) {
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
    for t in q.video_tracks.iter_mut().skip(1).chain(q.audio_tracks.iter_mut()) {
        t.items.clear();
        t.transitions.clear();
    }
    q.caption_tracks.clear();
    q.video_tracks[0].transitions.clear();
    q.video_tracks[0].items.remove(1);
    let (a, b) = (q.video_tracks[0].items[0].end(), q.video_tracks[0].items[1].start);
    assert!(a < b, "the demo's clips leave a gap once the middle one is gone");
    (s, a, b)
}

/// Q on empty space closes the gap back to the previous clip and parks on the join.
#[test]
fn ripple_trim_previous_closes_the_gap_left_of_the_playhead() {
    let (mut s, a, b) = demo_with_gap();
    let rate = s.sequence_rate();
    let ph = a + rate.tick_of(5);
    let d0 = s.active_sequence().unwrap().duration();
    let clips = v1(&s).len();
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.ripplePrevious", json!({})).unwrap();
    assert_eq!(v1(&s)[1].1, b - (ph - a), "later material moved left by what was removed");
    assert_eq!(v1(&s).len(), clips, "no clip was cut");
    assert_eq!(s.active_sequence().unwrap().duration(), d0 - (ph - a));
    assert_eq!(s.playhead(), a, "the playhead touches the end of the previous clip");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1(&s)[1].1, b, "one undo step restores it");
}

/// W on empty space pulls the next clip to the playhead, which stays put.
#[test]
fn ripple_trim_next_closes_the_gap_right_of_the_playhead() {
    let (mut s, a, b) = demo_with_gap();
    let ph = a + s.sequence_rate().tick_of(5);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.rippleNext", json!({})).unwrap();
    assert_eq!(v1(&s)[1].1, ph, "the next clip starts at the playhead");
    assert_eq!(v1(&s)[0].2, a, "the previous clip is untouched");
    assert_eq!(s.playhead(), ph, "the playhead stays");
    assert_ne!(ph, b);
}

/// A gap before the first clip reaches back to the start of the sequence.
#[test]
fn ripple_trim_previous_closes_a_gap_at_the_sequence_start() {
    let (mut s, a, _) = demo_with_gap();
    let rate = s.sequence_rate();
    let seq = s.state.active_sequence.unwrap();
    let lead = rate.tick_of(20);
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[0].items.iter_mut().for_each(|i| i.start += lead);
    let ph = rate.tick_of(10);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.ripplePrevious", json!({})).unwrap();
    assert_eq!(v1(&s)[0].1, lead - ph);
    assert_eq!(v1(&s)[0].2, a + lead - ph);
    assert_eq!(s.playhead(), Tick::ZERO);
}

/// On a clip's edge with nothing under the playhead, the "nearest edit" on that side is the far end
/// of the clip: Q and W must refuse, not delete it.
#[test]
fn ripple_trim_on_a_clip_edge_never_deletes_the_clip() {
    let (mut s, a, b) = demo_with_gap();
    let before = v1(&s);
    s.execute("playhead.set", json!({"time": a.0})).unwrap();
    assert!(s.execute("trim.ripplePrevious", json!({})).is_err(), "Q at a clip's end would remove the clip");
    s.execute("playhead.set", json!({"time": b.0})).unwrap();
    assert!(s.execute("trim.rippleNext", json!({})).is_err(), "W at a clip's start would remove the clip");
    assert_eq!(v1(&s), before);
    assert_eq!(s.playhead(), b);
    // the other way each closes the gap beside the clip, as one undo step
    let d0 = s.active_sequence().unwrap().duration();
    for (at, command) in [(b, "trim.ripplePrevious"), (a, "trim.rippleNext")] {
        s.execute("playhead.set", json!({"time": at.0})).unwrap();
        s.execute(command, json!({})).unwrap();
        assert_eq!(v1(&s)[0], before[0], "{command}: the first clip is untouched");
        assert_eq!(v1(&s)[1].1, a, "{command} closes the whole gap");
        assert_eq!(v1(&s)[1].2, before[1].2 - (b - a), "{command}: the next clip keeps its length");
        assert_eq!(v1(&s).len(), before.len(), "{command}");
        assert_eq!(s.active_sequence().unwrap().duration(), d0 - (b - a), "{command}");
        assert_eq!(s.playhead(), a, "{command}: the playhead is on the join");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(v1(&s), before, "{command}: one undo step restores it");
        assert_eq!(s.active_sequence().unwrap().duration(), d0, "{command}");
    }
}

/// A caption on a sync-locked caption track would move with the gap, so one inside it refuses both
/// keys; a locked or unsynced caption track doesn't.
#[test]
fn ripple_trim_in_a_gap_refuses_to_cut_a_sync_locked_caption() {
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    let (mut s, a, b) = demo_with_gap();
    let ph = a + s.sequence_rate().tick_of(5);
    let seq = s.state.active_sequence.unwrap();
    let mut track = CaptionTrack::new(TrackId(9_001), "Captions".into(), CaptionFormat::default());
    let caption: Caption = serde_json::from_value(json!({"id": 9_002, "start": a.0, "duration": (b - a).0, "text": "Over the gap"})).unwrap();
    track.captions.push(caption);
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().caption_tracks.push(track);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    let before = s.active_sequence().unwrap().clone();
    for command in ["trim.ripplePrevious", "trim.rippleNext"] {
        assert!(s.execute(command, json!({})).is_err(), "{command} would cut the caption");
        assert_eq!(s.active_sequence().unwrap(), &before, "{command} changed nothing");
        assert_eq!(s.playhead(), ph, "{command}");
    }
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().caption_tracks[0].sync_lock = false;
    s.execute("trim.rippleNext", json!({})).unwrap();
    assert_eq!(v1(&s)[1].1, ph, "an unsynced caption track stays put and doesn't stand in the way");
}

/// Where there is nothing to close: W after the last clip, Q at the sequence start, and either in an
/// empty sequence.
#[test]
fn ripple_trim_with_no_gap_to_close_changes_nothing() {
    let (mut s, _, _) = demo_with_gap();
    let rate = s.sequence_rate();
    let seq = s.state.active_sequence.unwrap();
    let refuses = |s: &mut Session, ph: Tick, command: &str| {
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        let before = s.active_sequence().unwrap().clone();
        assert!(s.execute(command, json!({})).is_err(), "{command} at {ph:?}");
        assert_eq!(s.active_sequence().unwrap(), &before, "{command} at {ph:?} changed nothing");
        assert_eq!(s.playhead(), ph, "{command} at {ph:?}");
    };
    let end = s.active_sequence().unwrap().duration();
    refuses(&mut s, end + rate.tick_of(10), "trim.rippleNext");
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[0].items.iter_mut().for_each(|i| i.start += rate.tick_of(20));
    refuses(&mut s, Tick::ZERO, "trim.ripplePrevious");
    std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[0].items.clear();
    refuses(&mut s, rate.tick_of(10), "trim.ripplePrevious");
    refuses(&mut s, rate.tick_of(10), "trim.rippleNext");
}

/// Empty on the targeted tracks, but a sync-locked untargeted track has music there: closing the
/// gap would cut it, so Q and W refuse and change nothing.
#[test]
fn ripple_trim_in_a_gap_refuses_to_cut_sync_locked_material() {
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let (a, b) = {
        let q = std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
        q.video_tracks[0].transitions.clear();
        q.video_tracks[0].items.remove(1);
        (q.video_tracks[0].items[0].end(), q.video_tracks[0].items[1].start)
    };
    s.execute("timeline.toggleAllAudioTargets", json!({})).unwrap();
    let ph = a + s.sequence_rate().tick_of(5);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    let before = s.active_sequence().unwrap().clone();
    assert!(
        s.active_sequence().unwrap().audio_tracks.iter().any(|t| t.sync_lock && t.items.iter().any(|i| i.start < b && a < i.end())),
        "the demo has sound across the gap"
    );
    for command in ["trim.ripplePrevious", "trim.rippleNext"] {
        assert!(s.execute(command, json!({})).is_err(), "{command}");
        assert_eq!(s.active_sequence().unwrap(), &before, "{command}: no item on any track moved or was trimmed");
        assert_eq!(s.playhead(), ph, "{command}");
    }
}

/// Alt+Q / Alt+W lift, which leaves a gap: on empty space there is nothing for them to do.
#[test]
fn trim_without_ripple_still_needs_a_clip_under_the_playhead() {
    let (mut s, a, b) = demo_with_gap();
    let ph = a + s.sequence_rate().tick_of(5);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    assert!(s.execute("trim.previous", json!({})).is_err());
    assert!(s.execute("trim.next", json!({})).is_err());
    assert_eq!(v1(&s)[1].1, b);
}

/// The active sequence's markers named in `names`, as (name, start), in time order.
fn marker_times(s: &Session, names: &[&str]) -> Vec<(String, Tick)> {
    s.active_sequence().unwrap().markers.iter().filter(|m| names.contains(&m.name.as_str())).map(|m| (m.name.clone(), m.start)).collect()
}

/// With Ripple Sequence Markers on, Q and W move later markers back with the clips, as Extract
/// does, and the markers in the removed range go with it.
#[test]
fn ripple_trim_to_playhead_ripples_sequence_markers() {
    for next in [true, false] {
        let mut s = demo_unlocked();
        s.state.ripple_sequence_markers = true;
        let rate = s.sequence_rate();
        let (_, start, end) = v1(&s)[1];
        let ph = start + rate.tick_of(6);
        // the removed range touches the playhead: it starts there (W) or ends there (Q), and lies
        // within the clip, so these three are before it, inside it and after it
        let inside = if next { ph } else { ph - rate.tick_of(1) };
        for (name, t) in [("before", start - rate.tick_of(1)), ("inside", inside), ("after", end + rate.tick_of(5))] {
            s.execute("markers.add", json!({"time": t.0, "name": name})).unwrap();
        }
        s.execute("playhead.set", json!({"time": ph.0})).unwrap();
        let r = s.execute(if next { "trim.rippleNext" } else { "trim.ripplePrevious" }, json!({})).unwrap();
        let removed = Tick(r["range"][1].as_i64().unwrap()) - Tick(r["range"][0].as_i64().unwrap());
        assert!(removed > Tick::ZERO, "next = {next}: something was removed");
        assert_eq!(
            marker_times(&s, &["before", "inside", "after"]),
            vec![("before".to_string(), start - rate.tick_of(1)), ("after".to_string(), end + rate.tick_of(5) - removed)],
            "next = {next}: the later marker moves back by the removed length and the one inside it goes"
        );
    }
}

#[test]
fn interchange_roundtrip_through_files() {
    let dir = std::env::temp_dir().join(format!("fc-ix-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = demo();
    let n0 = clip_ids(&s, 0).len();
    for (cmd, ext) in [("file.exportFcp7Xml", "xml"), ("file.exportOtio", "otio"), ("file.exportFcpxml", "fcpxml"), ("file.exportEdl", "edl")] {
        let path = dir.join(format!("demo.{ext}")).to_string_lossy().to_string();
        s.execute(cmd, json!({"path": path})).unwrap();
        let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
        let seq = r["sequences"][0].as_u64().unwrap_or_else(|| panic!("{ext}: no sequence in {r}"));
        assert_eq!(s.state.active_sequence, Some(ItemId(seq)), "{ext}: imported sequence is opened");
        // FCP7 XML and OTIO carry our generator (synthetic) media; FCPXML/EDL only file media.
        if matches!(ext, "xml" | "otio") {
            assert_eq!(clip_ids(&s, 0).len(), n0, "{ext}: V1 clip count survives the round trip");
        }
        s.execute("sequence.open", json!({"item": s.state.open_sequences[0].0})).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `file.exportInterchange {format: "<unknown>"}` used to write FCP7 XML without a word.
#[test]
fn export_interchange_refuses_an_unknown_format() {
    let d = std::env::temp_dir().join(format!("fc-ix-format-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let path = |n: &str| d.join(n).to_string_lossy().to_string();
    let mut s = demo();
    // unknown names, values that are not names, and spellings that are not the documented ones
    for bad in [json!("premiere"), json!("mp4"), json!(""), json!(7), json!(["xml"]), json!(".xml"), json!("fcpxmld"), json!("omfi"), json!("xml ")] {
        let e = s.execute("file.exportInterchange", json!({"format": bad, "path": path("bad.out")})).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { cmd, .. } if cmd == "file.exportInterchange"), "{bad}: {e:?}");
        let e = e.to_string();
        assert!(e.contains("unknown format") && e.ends_with("use one of edl, xml, fcpxml, otio, aaf, omf"), "the error lists exactly the accepted names: {e}");
        assert!(!d.join("bad.out").exists(), "nothing is written for {bad}");
    }
    // the documented formats still export (in either case), and no format still means FCP7 XML
    let text = |n: &str| String::from_utf8_lossy(&std::fs::read(d.join(n)).unwrap()).into_owned();
    s.execute("file.exportInterchange", json!({"path": path("default.xml")})).unwrap();
    s.execute("file.exportInterchange", json!({"format": "xml", "path": path("a.xml")})).unwrap();
    assert!(text("default.xml").contains("<xmeml") && text("a.xml").contains("<xmeml"));
    s.execute("file.exportInterchange", json!({"format": "fcpxml", "path": path("a.fcpxml")})).unwrap();
    assert!(text("a.fcpxml").contains("<fcpxml"));
    s.execute("file.exportInterchange", json!({"format": "otio", "path": path("a.otio")})).unwrap();
    assert!(text("a.otio").contains("OTIO_SCHEMA"));
    s.execute("file.exportInterchange", json!({"format": "EDL", "path": path("a.edl")})).unwrap();
    assert!(text("a.edl").contains("TITLE:"));
    for (format, magic) in [("aaf", "aaf"), ("omf", "omf")] {
        let r = s.execute("file.exportInterchange", json!({"format": format, "path": path(&format!("a.{magic}"))})).unwrap();
        assert!(r["bytes"].as_u64().unwrap() > 0, "{format}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn move_items_to_bin_and_back_with_undo() {
    let mut s = demo();
    let bin = s.execute("file.newBin", json!({"name": "Selects"})).unwrap()["bin"].as_u64().unwrap();
    let mut items = Vec::new();
    s.project.root.all_items(&mut items);
    let item = items[0];
    let home = s.project.root.parent_of(item);
    let r = s.execute("project.moveToBin", json!({"items": [item.0], "bin": bin})).unwrap();
    assert_eq!(r["moved"], 1);
    assert_eq!(s.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)));
    // the item is in the tree exactly once
    let mut all = Vec::new();
    s.project.root.all_items(&mut all);
    assert_eq!(all.iter().filter(|i| **i == item).count(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(item), home);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)));
    // back to the root with `bin: null`
    s.execute("project.moveToBin", json!({"items": [item.0], "bin": null})).unwrap();
    assert_eq!(s.project.root.parent_of(item), Some(s.project.root.id));
    // an unknown bin is an error, and so is no items and no selection
    assert!(s.execute("project.moveToBin", json!({"items": [item.0], "bin": 999_999})).is_err());
    s.state.project_selection.clear();
    assert!(s.execute("project.moveToBin", json!({})).is_err());
}

#[test]
fn fps_validation_keeps_real_rates_and_refuses_degenerate_ones() {
    let mut s = demo();
    // real rates still work, through both commands
    for fps in [23.976, 25.0, 29.97, 59.94, 120.0] {
        s.execute("file.newSequence", json!({"name": format!("r{fps}"), "fps": fps})).unwrap_or_else(|e| panic!("{fps}: {e}"));
        let r = s.sequence_rate();
        assert!((r.as_f64() - fps).abs() < 0.01, "{fps} -> {}", r.as_f64());
        s.execute("sequence.settings", json!({"fps": 24})).unwrap();
        assert!((s.sequence_rate().as_f64() - 24.0).abs() < 1e-9);
    }
    // a rate that rounds to nothing is refused, and nothing changes
    let before = s.sequence_rate();
    let n = s.execute("project.inspect", json!({})).unwrap().to_string().len();
    assert!(s.execute("file.newSequence", json!({"name": "tiny", "fps": 1e-12})).is_err());
    assert!(s.execute("sequence.settings", json!({"fps": -0.0})).is_err());
    assert_eq!(s.sequence_rate(), before);
    assert_eq!(s.execute("project.inspect", json!({})).unwrap().to_string().len(), n, "no sequence was created");
}

/// #164: with a clip selected, Q/W trim only its tracks (and its linked sound), not every
/// targeted track under the playhead (the music on A2 used to be cut too).
#[test]
fn ripple_trim_to_playhead_follows_the_selection() {
    let mut s = demo_unlocked();
    let rate = s.sequence_rate();
    let a2 = |s: &Session| s.active_sequence().unwrap().audio_tracks[1].items.iter().map(|i| (i.start, i.duration)).collect::<Vec<_>>();
    let music = a2(&s);
    assert!(!music.is_empty(), "the demo has music on A2");
    let (id, start, _) = v1(&s)[1];
    s.execute("timeline.select", json!({"clips": [id]})).unwrap();
    let ph = start + rate.tick_of(10);
    s.execute("playhead.set", json!({"time": ph.0})).unwrap();
    s.execute("trim.rippleNext", json!({})).unwrap();
    assert_eq!(v1(&s).into_iter().find(|c| c.0 == id).unwrap().2, ph, "the selected clip ends at the playhead");
    assert_eq!(a2(&s), music, "the music on A2 is untouched");
    let linked = s.active_sequence().unwrap().audio_tracks[0].items.iter().find(|i| i.start == start).map(|i| i.end());
    assert_eq!(linked, Some(ph), "its linked sound on A1 is trimmed with it");
}

#[test]
fn empty_items_do_not_panic_keyframe_commands() {
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let clip = {
        let item = &mut std::sync::Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks[0].items[0];
        item.duration = Tick::ZERO;
        item.id
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.execute("effects.toggleAnimation", json!({"clip":clip.0,"effect":"motion","param":"position"}))
    }));
    assert!(result.is_ok(), "an empty clip must not supply reversed clamp bounds");
    let error = result.unwrap().unwrap_err();
    assert!(error.to_string().contains("non-positive duration"), "expected the ordinary invariant error, got: {error}");
}

/// A gesture's own merge key keeps two drags of the same keyframes apart even without `begin`
/// (the Timeline's Volume line sends no command when a drag starts): each drag is one undo step.
#[test]
fn two_keyframe_drags_with_their_own_keys_are_two_undo_steps() {
    let mut s = demo();
    let c = s.active_sequence().unwrap().audio_tracks[0].items[0].id.0;
    let level = |s: &Session| -> Vec<(i64, f64)> {
        let it = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(c)).unwrap().1;
        it.effect("volume").unwrap().params["level"].keyframes.iter().map(|k| (k.time.0, k.value.as_f64().unwrap())).collect()
    };
    s.execute("playhead.set", json!({"seconds": 0.5})).unwrap();
    s.execute("effects.addKeyframe", json!({"clip": c, "effect": "volume", "param": "level"})).unwrap();
    let [(t0, _)] = level(&s)[..] else { panic!("one keyframe: {:?}", level(&s)) };
    let drag = |s: &mut Session, gesture: &str, values: &[f64]| {
        for v in values {
            let p = json!({"clip": c, "effect": "volume", "param": "level", "mediaTime": t0, "value": v, "merge": gesture});
            s.execute("effects.setKeyframe", p).unwrap();
        }
    };
    let before = s.history.undo.len();
    drag(&mut s, "line:clip:1:GestureId(1)", &[-1.0, -2.0]);
    let after_first = level(&s);
    drag(&mut s, "line:clip:1:GestureId(2)", &[-3.0, -4.0]);
    assert_eq!(s.history.undo.len(), before + 2, "one undo step per drag");
    s.undo();
    assert_eq!(level(&s), after_first, "undo takes back only the second drag");
}

/// #201: a drag of an effect parameter (`merge`, starting with `begin`) is one undo step, and the
/// next drag is another.
#[test]
fn dragging_an_effect_parameter_is_one_undo_step() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let opacity = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let it = q.find_item(ClipId(id)).unwrap().1;
        let e = it.effects.iter().find(|e| e.effect == "opacity").unwrap();
        e.params["opacity"].value.as_f64().unwrap()
    };
    let start = opacity(&s);
    let set = |s: &mut Session, v: f64, begin: bool| {
        s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": v, "merge": true, "begin": begin})).unwrap();
    };
    set(&mut s, 90.0, true);
    set(&mut s, 70.0, false);
    set(&mut s, 30.0, false);
    set(&mut s, 50.0, true); // a second drag
    set(&mut s, 60.0, false);
    assert_eq!(opacity(&s), 60.0);
    s.undo();
    assert_eq!(opacity(&s), 30.0, "undo takes back the whole second drag");
    s.undo();
    assert_eq!(opacity(&s), start, "and then the whole first one");
}

/// #639: a drag that changes several parameters (the anchor point and the position) shares one
/// undo step when its changes carry the same `merge` key.
#[test]
fn a_merge_key_folds_several_parameters_into_one_undo_step() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let motion = |s: &Session| {
        let it = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.clone();
        let e = it.effect("motion").unwrap().clone();
        (e.params["anchor"].value.clone(), e.params["position"].value.clone())
    };
    let start = motion(&s);
    let undo = s.history.undo.len();
    for (i, d) in [10.0, 20.0, 30.0].into_iter().enumerate() {
        for param in ["anchor", "position"] {
            let p = json!({"clip": id, "effect": "motion", "param": param, "value": [500.0 + d, 300.0 + d], "merge": "programTransform", "begin": i == 0 && param == "anchor"});
            s.execute("effects.setParam", p).unwrap();
        }
    }
    assert_eq!(s.history.undo.len(), undo + 1);
    assert_eq!(motion(&s).1, filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(530.0, 330.0)));
    s.undo();
    assert_eq!(motion(&s), start);
}

/// #639: `effects.select` names the effect whose handles the Program monitor shows. It and the
/// mask selection replace each other; undo or removal that takes the effect away clears it.
#[test]
fn selecting_an_effect_replaces_the_mask_selection() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let motion_sel = Some(EffectSel { clip: ClipId(id), effect: "motion".into(), instance: 0 });
    s.execute("effects.select", json!({"clip": id, "effect": "motion"})).unwrap();
    assert_eq!(s.state.selected_effect, motion_sel);
    // applying an effect leaves Motion the selected effect
    s.execute("effects.apply", json!({"clips": [id], "effect": "gaussian_blur"})).unwrap();
    assert_eq!(s.state.selected_effect, motion_sel);
    // and the selection follows its effect when one before it is removed
    s.execute("effects.apply", json!({"clips": [id], "effect": "tint"})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "tint"})).unwrap();
    let tint_sel = s.state.selected_effect.clone();
    let blur = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "gaussian_blur").unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": blur})).unwrap();
    assert_eq!(s.state.selected_effect, tint_sel, "and when one before it is removed");
    let tint = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "tint").unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": tint})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "motion"})).unwrap();
    let motion = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.iter().position(|e| e.effect == "motion").unwrap();
    s.execute("masks.add", json!({"clip": id, "shape": "ellipse"})).unwrap();
    assert!(s.state.selected_effect.is_none(), "a new mask is selected instead");
    s.execute("effects.select", json!({"clip": id, "effect": motion})).unwrap();
    assert!(s.state.selected_mask.is_none());
    s.execute("masks.select", json!({"clip": id, "effect": "opacity", "mask": 0})).unwrap();
    assert!(s.state.selected_effect.is_none());
    s.execute("effects.select", json!({"none": true})).unwrap();
    assert!(s.state.selected_effect.is_none());
    // an applied effect that undo takes away, and one removed
    s.execute("effects.apply", json!({"clips": [id], "effect": "transform"})).unwrap();
    s.execute("effects.select", json!({"clip": id, "effect": "transform"})).unwrap();
    assert!(s.state.selected_effect.is_some());
    s.undo();
    assert!(s.state.selected_effect.is_none(), "selection follows undo");
    s.redo();
    s.execute("effects.select", json!({"clip": id, "effect": "transform"})).unwrap();
    let effects = s.active_sequence().unwrap().find_item(ClipId(id)).unwrap().1.effects.clone();
    let index = s.state.selected_effect.as_ref().unwrap().index(&effects).unwrap();
    s.execute("effects.remove", json!({"clip": id, "index": index})).unwrap();
    assert!(s.state.selected_effect.is_none());
    // hostile parameters are errors, not panics
    for p in [
        json!({}),
        json!({"clip": id}),
        json!({"clip": id, "effect": 9999}),
        json!({"clip": id, "effect": -1}),
        json!({"clip": id, "effect": u64::MAX}),
        json!({"clip": id, "effect": "no_such_effect"}),
        json!({"clip": u64::MAX, "effect": 0}),
        json!({"clip": "x", "effect": 0}),
    ] {
        assert!(s.execute("effects.select", p.clone()).is_err(), "{p}");
    }
}

/// The demo's first video transition between two clips: (id, start, duration, cut).
fn demo_crossing(s: &Session) -> (u64, Tick, Tick, Tick) {
    let q = s.active_sequence().unwrap();
    q.video_tracks
        .iter()
        .find_map(|t| {
            t.transitions.iter().find(|x| x.from.is_some() && x.to.is_some()).map(|x| (x.id.0, x.start, x.duration, t.item(x.to.unwrap()).unwrap().start))
        })
        .expect("the demo has a transition between two clips")
}

fn transition_ids(s: &Session) -> Vec<u64> {
    s.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter().map(|x| x.id.0)).collect()
}

/// #430: a transition can be selected (it replaces the clip selection and back), Delete removes
/// it and leaves its clips, undo brings it back; Ripple Delete is not for a transition alone.
#[test]
fn transitions_select_and_delete() {
    let mut s = demo();
    let (tid, ..) = demo_crossing(&s);
    let clips = s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>();
    let some_clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("timeline.select", json!({"clips": [some_clip]})).unwrap();
    let r = s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
    assert_eq!(r["transitionSelection"], json!([tid]));
    assert!(s.state.selection.is_empty(), "selecting a transition replaces the clip selection");
    assert!(s.execute("timeline.select", json!({"transitions": [987_654]})).is_err(), "unknown ids are refused");
    assert!(s.execute("edit.rippleDelete", json!({})).is_err(), "Ripple Delete needs clips");
    let before = (*s.project).clone();
    s.execute("edit.clear", json!({})).unwrap();
    assert!(!transition_ids(&s).contains(&tid), "Delete removes the selected transition");
    assert_eq!(s.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum::<usize>(), clips, "and leaves the clips");
    assert!(s.state.transition_selection.is_empty());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before, "one undo step");
    // selecting clips clears a transition selection
    s.execute("timeline.select", json!({"transitions": [tid]})).unwrap();
    s.execute("timeline.select", json!({"clips": [some_clip]})).unwrap();
    assert!(s.state.transition_selection.is_empty());
    // by id, without a selection
    s.execute("sequence.removeTransition", json!({"transitions": [tid]})).unwrap();
    assert!(!transition_ids(&s).contains(&tid));
    assert!(s.execute("sequence.removeTransition", json!({"transitions": [tid]})).is_err(), "nothing left to remove");
    assert!(s.execute("sequence.removeTransition", json!({})).is_err(), "nothing given or selected");
}

/// #224 / Effect Controls: Duration follows the alignment, Alignment re-aligns on the cut, Start
/// moves it (Custom Start), all within the clips it joins; a drag is one undo step.
#[test]
fn transition_duration_alignment_and_position() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let f = |n: i64| rate.tick_of(n);
    let (tid, _, _, cut) = demo_crossing(&s);
    let set = |s: &mut Session, p: Value| {
        let mut p = p;
        p["transition"] = json!(tid);
        s.execute("sequence.setTransition", p)
    };
    let r = set(&mut s, json!({"align": "start"})).unwrap();
    assert_eq!((r["start"].as_i64(), r["align"].as_str()), (Some(cut.0), Some("start")));
    // Start at Cut: only the end moves
    let r = set(&mut s, json!({"frames": 10})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some(cut.0), Some(f(10).0)));
    // End at Cut: only the beginning moves
    let r = set(&mut s, json!({"align": "end", "frames": 8})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64(), r["align"].as_str()), (Some((cut - f(8)).0), Some(f(8).0), Some("end")));
    // Center at Cut: both ends
    let r = set(&mut s, json!({"align": "center", "frames": 12})).unwrap();
    assert_eq!((r["start"].as_i64(), r["align"].as_str()), (Some((cut - f(6)).0), Some("center")));
    // dragging it over the cut: Custom Start; then a new duration keeps its middle
    let r = set(&mut s, json!({"start": (cut - f(3)).0})).unwrap();
    assert_eq!(r["align"], json!("custom"));
    let r = set(&mut s, json!({"frames": 6})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some(cut.0), Some(f(6).0)), "centre at cut + 3 frames, 6 frames long");
    // dragging one edge: start and duration together
    let r = set(&mut s, json!({"start": (cut - f(4)).0, "duration": f(10).0})).unwrap();
    assert_eq!((r["start"].as_i64(), r["duration"].as_i64()), (Some((cut - f(4)).0), Some(f(10).0)));
    // refused, and nothing changes
    let before = (*s.project).clone();
    let history = s.history.undo.len();
    for p in [
        json!({"frames": 0}),
        json!({"frames": 100_000_000}),
        json!({"duration": -5}),
        json!({"duration": i64::MAX}),
        json!({"frames": 10, "duration": f(10).0}),
        json!({"align": "middle"}),
        json!({"align": "start", "start": cut.0}),
        json!({"start": i64::MIN}),
        json!({"start": (cut + f(1)).0, "duration": f(1).0}),
    ] {
        assert!(set(&mut s, p.clone()).is_err(), "{p}");
        assert_eq!(*s.project, before, "{p}");
        assert_eq!(s.history.undo.len(), history, "{p}");
    }
    assert!(s.execute("sequence.setTransition", json!({"transition": 987_654, "frames": 5})).is_err());
    // a drag (merge) is one undo step
    let history = s.history.undo.len();
    for (i, n) in [11, 12, 13, 14].into_iter().enumerate() {
        set(&mut s, json!({"frames": n, "merge": true, "begin": i == 0})).unwrap();
    }
    assert_eq!(s.history.undo.len(), history + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, before);
}

/// Applying a transition with `align`: Start at Cut begins on the cut, End at Cut ends on it,
/// Center at Cut (default) centres it; the stored alignment matches where it sits.
#[test]
fn applying_a_transition_respects_the_alignment() {
    let mut s = demo();
    let rate = s.sequence_rate();
    let q = s.active_sequence().unwrap();
    let (clip, cut) = (q.video_tracks[0].items[1].id, q.video_tracks[0].items[1].start);
    let dur = s.prefs.timeline.video_transition_duration(rate);
    let apply = |s: &mut Session, align: &str| {
        let r = s.execute("sequence.applyVideoTransition", json!({"clip": clip.0, "edge": "in", "align": align})).unwrap();
        let id = r["transition"].as_u64().unwrap();
        s.active_sequence().unwrap().all_tracks().flat_map(|t| t.transitions.iter()).find(|x| x.id.0 == id).unwrap().clone()
    };
    for (align, want_start, want_align) in [
        ("start", cut, filmcraft_project::TransitionAlign::StartAtCut),
        ("end", cut - dur, filmcraft_project::TransitionAlign::EndAtCut),
        ("center", rate.snap(cut - dur.mul_ratio(1, 2)), filmcraft_project::TransitionAlign::CenterAtCut),
    ] {
        let t = apply(&mut s, align);
        assert_eq!((t.start, t.duration, t.align), (want_start, dur, want_align), "{align}");
        s.execute("edit.undo", json!({})).unwrap();
    }
    // a bad alignment is refused, and nothing is applied
    let before = (*s.project).clone();
    assert!(s.execute("sequence.applyVideoTransition", json!({"clip": clip.0, "edge": "in", "align": "middle"})).is_err());
    assert_eq!(*s.project, before);
}

/// #484: Enable flips each selected clip on its own, as in Premiere. With one enabled and one
/// disabled clip selected it swaps them, instead of first making both the same.
#[test]
fn enable_flips_each_selected_clip() {
    let mut s = demo();
    let enabled = |s: &Session, c: u64| s.active_sequence().unwrap().find_item(ClipId(c)).unwrap().1.enabled;
    let partner = |s: &Session, c: u64| {
        let q = s.active_sequence().unwrap();
        let link = q.find_item(ClipId(c)).unwrap().1.link?;
        q.all_tracks().flat_map(|t| t.items.iter()).find(|i| i.link == Some(link) && i.id != ClipId(c)).map(|i| i.id.0)
    };
    let (a, b) = (v1(&s)[0].0, v1(&s)[1].0);
    s.execute("clip.enable", json!({"clips": [a]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // mixed selection: each flips
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (true, false));
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // a clip named twice still flips once, and one press is one undo step
    s.execute("clip.enable", json!({"clips": [a, a]})).unwrap();
    assert!(enabled(&s, a));
    s.undo();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (false, true));
    // with linked selection on, a clip's linked audio flips with it
    if let Some(au) = partner(&s, a) {
        assert_eq!(enabled(&s, au), enabled(&s, a));
    }
    // a uniform selection still toggles as before
    s.execute("clip.enable", json!({"clips": [b]})).unwrap();
    s.execute("clip.enable", json!({"clips": [a, b]})).unwrap();
    assert_eq!((enabled(&s, a), enabled(&s, b)), (true, true));
}

/// #3031: with linked selection on, Enable on an Alt-selected audio clip flips only that clip,
/// while a linked selection still flips both sides.
#[test]
fn enable_on_an_individual_selection_leaves_the_linked_partner() {
    let mut s = demo();
    assert!(s.state.linked_selection);
    let enabled = |s: &Session, c: ClipId| s.active_sequence().unwrap().find_item(c).unwrap().1.enabled;
    let video = ClipId(v1(&s)[0].0);
    let audio = {
        let q = s.active_sequence().unwrap();
        let link = q.find_item(video).unwrap().1.link.unwrap();
        q.all_tracks().flat_map(|t| t.items.iter()).find(|i| i.link == Some(link) && i.id != video).unwrap().id
    };
    s.execute("timeline.select", json!({"clips": [audio.0], "linked": false})).unwrap();
    assert_eq!(s.state.selection, vec![audio]);
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (true, false), "only the selected audio is disabled");
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (true, true));
    // a linked selection still flips both sides
    s.execute("timeline.select", json!({"clips": [audio.0], "linked": true})).unwrap();
    s.execute("clip.enable", json!({})).unwrap();
    assert_eq!((enabled(&s, video), enabled(&s, audio)), (false, false));
}

/// #580: Escape takes back what a gesture changed, merged or not: the project returns to the mark,
/// neither undo nor redo keeps the changes, and older steps stay.
#[test]
fn reverting_to_a_mark_takes_back_a_gesture_without_redo() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let opacity = |s: &Session| {
        let q = s.active_sequence().unwrap();
        let it = q.find_item(ClipId(id)).unwrap().1;
        it.effects.iter().find(|e| e.effect == "opacity").unwrap().params["opacity"].value.as_f64().unwrap()
    };
    let set = |s: &mut Session, v: f64, merge: bool, begin: bool| {
        s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": v, "merge": merge, "begin": begin})).unwrap();
    };
    set(&mut s, 80.0, false, false); // an earlier edit, kept
    let (start, undo, mark) = (opacity(&s), s.history.undo.len(), s.undo_mark());
    set(&mut s, 90.0, true, true); // a merged drag…
    set(&mut s, 70.0, true, false);
    set(&mut s, 60.0, false, false); // …and changes made one step each
    set(&mut s, 50.0, false, false);
    assert_eq!(s.revert_to(mark), 3);
    assert_eq!(opacity(&s), start, "the value at the mark");
    assert_eq!(s.history.undo.len(), undo, "the earlier step stays");
    assert!(s.history.redo.is_empty(), "nothing to redo");
    assert_eq!(s.revert_to(mark), 0, "nothing left to take back");
    s.undo();
    assert_eq!(opacity(&s), 100.0, "undo still takes back the earlier edit");
}

/// A mark no longer in the history does nothing; an older mark still takes back what followed it.
#[test]
fn reverting_to_a_lost_mark_does_nothing() {
    let mut s = demo_unlocked();
    let id = v1(&s)[0].0;
    let (base, start) = (s.history.undo.len(), s.undo_mark());
    s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": 40.0})).unwrap();
    let mark = s.undo_mark();
    s.undo();
    s.execute("effects.setParam", json!({"clip": id, "effect": "opacity", "param": "opacity", "value": 30.0})).unwrap();
    assert_eq!(s.revert_to(mark), 0, "the marked step was undone and replaced");
    assert_eq!(s.revert_to(start), 1);
    assert_eq!(s.history.undo.len(), base);
}

/// Times before sequence start are unreachable in the GUI and cut off on export.
#[test]
fn negative_place_and_marker_times_are_refused() {
    let mut s = demo();
    let item = s.active_sequence().unwrap().video_tracks[0].items[0].item;
    let before = s.project.clone();
    let n_markers = s.active_sequence().unwrap().markers.len();
    let n_clips: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
    for (cmd, params) in [
        ("timeline.place", json!({"item": item.0, "frame": -12})),
        ("timeline.place", json!({"item": item.0, "seconds": -1.0})),
        ("timeline.place", json!({"item": item.0, "time": -1})),
        ("markers.add", json!({"frame": -10})),
        ("markers.add", json!({"seconds": -0.5})),
        ("markers.add", json!({"time": i64::MIN})),
        ("markers.addChapter", json!({"frame": -1})),
        ("markers.addRange", json!({"time": -1, "durationFrames": 10})),
        ("markers.addFlashCue", json!({"frame": -3})),
    ] {
        let e = s.execute(cmd, params.clone()).expect_err(&format!("{cmd} {params}"));
        assert!(matches!(&e, EngineError::BadParams { cmd: c, msg } if c == cmd && msg.contains("negative")), "{cmd} {params}: {e:?}");
        assert_eq!(*s.project, *before);
    }
    assert_eq!(s.active_sequence().unwrap().markers.len(), n_markers);
    let n_clips_after: usize = s.active_sequence().unwrap().video_tracks.iter().map(|t| t.items.len()).sum();
    assert_eq!(n_clips_after, n_clips);
    s.execute("timeline.place", json!({"item": item.0, "frame": 0})).unwrap();
    s.execute("markers.add", json!({"frame": 0, "name": "start"})).unwrap();
    assert!(s.active_sequence().unwrap().markers.iter().any(|m| m.start == Tick::ZERO && m.name == "start"));
}
