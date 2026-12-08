use super::*;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

/// The largest per-channel difference of two pixel buffers: infinite when their lengths differ or
/// any difference is not finite (`f32::max` would skip a NaN), so a tolerance check fails on it.
fn max_px_diff(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return f32::INFINITY;
    }
    let mut max = 0.0f32;
    for (x, y) in a.iter().zip(b) {
        let d = (x - y).abs();
        if !d.is_finite() {
            return f32::INFINITY;
        }
        max = max.max(d);
    }
    max
}

fn setup() -> (Project, ItemId, ItemId, ItemId, SourceMap) {
    let mut p = Project::new("r");
    let mut map = SourceMap::default();
    let mut add = |p: &mut Project, g: GeneratorSource| {
        let info = g.info().clone();
        let generator = g.generator.clone();
        let id = p.add_item(
            &info.name.clone(),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(generator),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                identity: None,
            })),
            None,
        );
        map.0.insert(id, Arc::new(g) as SharedSource);
        id
    };
    let red =
        add(&mut p, GeneratorSource::new(Generator::ColorMatte { color: [1.0, 0.0, 0.0, 1.0] }, 320, 180, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND)));
    let ocean = add(&mut p, GeneratorSource::demo(DemoScene::OceanSunset));
    let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    (p, red, ocean, seq, map)
}

fn place(p: &mut Project, seq: ItemId, track: usize, item: ItemId, start_f: i64, dur_f: i64) -> filmcraft_project::ClipId {
    let r = FrameRate::FPS_24;
    let ti = p.make_track_item(item, TrackKind::Video, r.tick_of(start_f), TimeRange::new(Tick::ZERO, r.tick_of(dur_f)), r).unwrap();
    let id = ti.id;
    let mut ti = ti;
    ti.scale_to_frame = true;
    p.sequence_mut(seq).unwrap().video_tracks[track].items.push(ti);
    p.sequence_mut(seq).unwrap().video_tracks[track].sort();
    id
}

#[test]
fn composites_tracks_and_opacity() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let top = place(&mut p, seq, 1, red, 0, 48);
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert_eq!((img.w, img.h), (320, 180));
    let c = img.get(160, 90);
    assert!((c[0] - 1.0).abs() < 1e-4 && c[1] < 1e-4, "red on top: {c:?}");
    // 50% opacity shows the bottom layer through
    let s = p.sequence_mut(seq).unwrap();
    let (_, it) = s.find_item_mut(top).unwrap();
    it.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0);
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(160, 20);
    assert!(c[0] > 0.5 && c[0] < 1.0 && c[2] > 0.0, "{c:?}");
}

#[test]
fn half_resolution_matches_full_downsampled() {
    let (mut p, _red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let full = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let half = render_sequence(&p, seq, Tick(1000), RenderOptions { scale: 0.5, ..Default::default() }, &map);
    assert_eq!((half.w, half.h), (160, 90));
    let a = full.get(200, 60);
    let b = half.get(100, 30);
    for k in 0..3 {
        assert!((a[k] - b[k]).abs() < 0.06, "{a:?} vs {b:?}");
    }
}

/// The monitor conversion with alpha has the color of the opaque one and the image's alpha.
#[test]
fn over_black_with_alpha_keeps_the_color_and_the_alpha() {
    let img = Image { w: 3, h: 1, px: vec![1.0, 0.5, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.25, 0.0, 0.5] };
    let opaque = img.over_black_rgba8();
    let with_alpha = img.over_black_with_alpha_rgba8();
    for i in 0..3 {
        assert_eq!(with_alpha[i * 4..i * 4 + 3], opaque[i * 4..i * 4 + 3], "pixel {i}");
    }
    assert_eq!([with_alpha[3], with_alpha[7], with_alpha[11]], [255, 0, 128]);
    assert_eq!([opaque[3], opaque[7], opaque[11]], [255, 255, 255]);
}

#[test]
fn motion_scale_and_position() {
    let (mut p, red, _o, seq, map) = setup();
    let id = place(&mut p, seq, 0, red, 0, 48);
    let s = p.sequence_mut(seq).unwrap();
    let (_, it) = s.find_item_mut(id).unwrap();
    let m = it.effect_mut("motion").unwrap();
    m.params.get_mut("scale").unwrap().value = ParamValue::Float(50.0);
    m.params.get_mut("position").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(80.0, 45.0));
    let img = render_sequence(&p, seq, Tick(0), RenderOptions::default(), &map);
    assert!(img.get(80, 45)[3] > 0.99);
    assert!(img.get(10, 10)[3] > 0.99, "top-left quadrant covered");
    assert_eq!(img.get(200, 120)[3], 0.0, "rest transparent");
}

#[test]
fn cross_dissolve_midpoint() {
    let (mut p, red, _o, seq, map) = setup();
    let a = place(&mut p, seq, 0, red, 0, 24);
    let blue_src = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 1.0, 1.0] }, 320, 180, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
    let info = blue_src.info().clone();
    let blue = p.add_item(
        "blue",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(blue_src.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    );
    let mut map = map;
    map.0.insert(blue, Arc::new(blue_src));
    let b = place(&mut p, seq, 0, blue, 24, 24);
    let r = FrameRate::FPS_24;
    let tr = filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(999),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: r.tick_of(18),
        duration: r.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    };
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(tr);
    let img = render_sequence(&p, seq, r.tick_of(24), RenderOptions::default(), &map);
    let c = img.get(10, 10);
    assert!((c[0] - 0.5).abs() < 0.05 && (c[2] - 0.5).abs() < 0.05, "{c:?}");
    // Iris Round at 50 %: B opens in the centre; reversed, A closes into the centre instead.
    for reverse in [false, true] {
        let trs = &mut p.sequence_mut(seq).unwrap().video_tracks[0].transitions;
        trs[0].effect = filmcraft_project::find_effect("iris_round").unwrap().instance();
        trs[0].reverse = reverse;
        let opts = RenderOptions { scale: 0.25, ..RenderOptions::default() };
        let img = render_sequence(&p, seq, r.tick_of(24), opts, &map);
        let (mid, corner) = (img.get(img.w / 2, img.h / 2), img.get(2, 2));
        let (centre_is_b, corner_is_b) = (mid[2] > 0.9 && mid[0] < 0.1, corner[2] > 0.9 && corner[0] < 0.1);
        assert_eq!((centre_is_b, corner_is_b), (!reverse, reverse), "reverse={reverse}: {mid:?} {corner:?}");
    }
}

#[test]
fn audio_mix_bars_tone() {
    let mut p = Project::new("a");
    let g = GeneratorSource::new(Generator::BarsAndTone, 64, 36, FrameRate::FPS_24, Tick(5 * TICKS_PER_SECOND));
    let info = g.info().clone();
    let id = p.add_item(
        "bars",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(Generator::BarsAndTone),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    );
    let mut map = SourceMap::default();
    map.0.insert(id, Arc::new(g));
    let seq = p.new_sequence("s", SequenceSettings::default(), 1, 1, None);
    let r = FrameRate::FPS_23_976;
    let mut ti = p.make_track_item(id, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), r).unwrap();
    ti.effect_mut("volume").unwrap().params.get_mut("level").unwrap().value = ParamValue::Float(-6.0);
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(ti);
    let s = p.sequence(seq).unwrap();
    let buf = audio::mix_sequence(&p, s, 0, 4800, &map);
    let peak = buf.peaks()[0];
    let expect = 10f32.powf(-26.0 / 20.0);
    assert!((peak - expect).abs() < 0.01, "{peak} vs {expect}");
}

#[test]
fn plan_matches_reference_renderer() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let top = place(&mut p, seq, 1, red, 10, 20);
    {
        let s = p.sequence_mut(seq).unwrap();
        let (_, it) = s.find_item_mut(top).unwrap();
        let m = it.effect_mut("motion").unwrap();
        m.params.get_mut("scale").unwrap().value = ParamValue::Float(40.0);
        m.params.get_mut("rotation").unwrap().value = ParamValue::Float(15.0);
        it.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(70.0);
    }
    let r = FrameRate::FPS_24;
    for f in [0, 12, 20, 40] {
        let opts = RenderOptions { scale: 0.5, ..Default::default() };
        let reference = render_sequence(&p, seq, r.tick_of(f), opts, &map);
        let plan = plan::plan_frame(&p, seq, r.tick_of(f), opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Layers { .. }), "simple frame should be GPU-drawable");
        let got = plan::execute_cpu(&plan);
        assert_eq!((got.w, got.h), (reference.w, reference.h));
        let max = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(max < 0.02, "frame {f}: max diff {max}");
    }
}

#[test]
fn push_plan_preserves_reference_track_order_and_reverse() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let s = p.sequence_mut(seq).unwrap();
    for item in &mut s.video_tracks[1].items {
        item.effect_mut("opacity").unwrap().param_mut("opacity").unwrap().value = ParamValue::Float(55.0);
        item.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(75.0);
    }
    s.video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(999),
        effect: filmcraft_project::find_effect("push").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    for reverse in [false, true] {
        for scale in [1.0, 0.5] {
            for missing in [false, true] {
                let tr = &mut p.sequence_mut(seq).unwrap().video_tracks[1].transitions[0];
                tr.reverse = reverse;
                tr.to = if missing { None } else { Some(b) };
                for f in [18, 21, 24, 29] {
                    let opts = RenderOptions { scale, ..Default::default() };
                    let plan = plan::plan_frame(&p, seq, rate.tick_of(f), opts, plan::DeviceCaps::ALL, &map);
                    assert!(matches!(plan, plan::FramePlan::Composite { .. }));
                    let got = plan::execute_cpu(&plan);
                    let reference = render_sequence(&p, seq, rate.tick_of(f), opts, &map);
                    let max = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                    assert!(max < 1e-5, "reverse {reverse}, scale {scale}, missing {missing}, frame {f}: {max}");
                }
            }
        }
    }
}

#[test]
fn cross_zoom_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("cross_zoom").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn lens_blur_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("lens_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn free_edge_lens_blur_plan_keeps_the_clip_blend_mode_over_another_track() {
    let (mut p, red, ocean, seq, map) = setup();
    // a visible lower track the upper clip has to darken, and a Multiply clip fading from nothing
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 48);
    let rate = FrameRate::FPS_24;
    let s = p.sequence_mut(seq).unwrap();
    let (_, it) = s.find_item_mut(a).unwrap();
    it.effect_mut("opacity").unwrap().param_mut("blend").unwrap().value = ParamValue::Choice(Blend::Multiply.index());
    s.video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("lens_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: None,
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        let plan::FramePlan::Composite { steps, .. } = &plan else { panic!("progress {progress}: expected a GPU composite, got a CPU image") };
        let blend = steps
            .iter()
            .find_map(|s| match s {
                plan::PlanStep::Transition { blend, .. } => Some(*blend),
                _ => None,
            })
            .unwrap_or_else(|| panic!("progress {progress}: no transition step"));
        // the single participating clip's mode, not Normal: Normal would draw over the ocean
        // instead of darkening it
        assert_eq!(blend, Blend::Multiply, "progress {progress}");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn nested_free_edge_multiply_transition_does_not_blend_with_the_parent() {
    let (mut p, red, ocean, seq, map) = setup();
    let rate = FrameRate::FPS_24;
    // the nest: a Multiply clip fading to nothing with Lens Blur, alone on its track
    let inner = p.new_sequence("inner", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let a = place(&mut p, inner, 0, red, 0, 48);
    let s = p.sequence_mut(inner).unwrap();
    let (_, it) = s.find_item_mut(a).unwrap();
    it.effect_mut("opacity").unwrap().param_mut("blend").unwrap().value = ParamValue::Choice(Blend::Multiply.index());
    s.video_tracks[0].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(996),
        effect: filmcraft_project::find_effect("lens_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: None,
        align: Default::default(),
        reverse: false,
    });
    // the parent: a visible lower track under the nested clip (Normal)
    place(&mut p, seq, 0, ocean, 0, 48);
    place(&mut p, seq, 1, inner, 0, 48);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(rate.tick_of(18).0 + (rate.tick_of(12).0 as f64 * progress) as i64);
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        // the nest is drawn alone and composited Normal: the ocean under it is covered, not multiplied
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn nested_two_sided_transition_with_a_disabled_clip_keeps_the_other_clips_mode_isolated() {
    let (mut p, red, ocean, seq, map) = setup();
    let rate = FrameRate::FPS_24;
    // the nest: a Multiply clip, then a disabled clip, joined by a two-sided Lens Blur
    let inner = p.new_sequence("inner", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let a = place(&mut p, inner, 0, red, 0, 24);
    let b = place(&mut p, inner, 0, ocean, 24, 24);
    let s = p.sequence_mut(inner).unwrap();
    s.find_item_mut(a).unwrap().1.effect_mut("opacity").unwrap().param_mut("blend").unwrap().value = ParamValue::Choice(Blend::Multiply.index());
    s.find_item_mut(b).unwrap().1.enabled = false;
    s.video_tracks[0].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(995),
        effect: filmcraft_project::find_effect("lens_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    place(&mut p, seq, 0, ocean, 0, 48);
    place(&mut p, seq, 1, inner, 0, 48);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(rate.tick_of(18).0 + (rate.tick_of(12).0 as f64 * progress) as i64);
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn directional_blur_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("directional_blur_transition").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn blur_dissolve_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    // The default 40 px blur (sigma 20) is planned on the GPU: the two sides carry the same
    // Gaussian passes the CPU runs (sa / sb), the shader just lerps.
    let effect = filmcraft_project::find_effect("blur_dissolve").unwrap().instance();
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(998),
        effect,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn blur_dissolve_with_a_real_blur_stays_on_the_cpu_without_an_effect_stage() {
    // The default 40 px blur (sigma 20) plans on the GPU only on a device that runs the effect
    // stage; without one the honest fallback is a CPU frame, which is what the planner says.
    let (mut p, red, ocean, seq, _map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let effect = filmcraft_project::find_effect("blur_dissolve").unwrap().instance();
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let t = rate.tick_of(24);
    let opts = RenderOptions::default();
    assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "an effect-stage device plans blur_dissolve");
    assert!(plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::NONE), "no effect stage: blur_dissolve stays a CPU frame");
    let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::NONE, &SourceMap::default());
    assert!(matches!(plan, plan::FramePlan::Image(_)), "expected a CPU image without an effect stage");
}

/// At the first frame of a Blur Dissolve only one side is blended and its sigma is 0 (or the
/// other side is not blended at all), so no blur runs: a device without the effect stage still
/// plans it on the GPU, forward and reversed. The midpoint stays a CPU frame there.
#[test]
fn blur_dissolve_without_an_active_blur_plans_on_the_gpu_without_an_effect_stage() {
    for reverse in [false, true] {
        let (mut p, red, ocean, seq, _map) = setup();
        place(&mut p, seq, 0, ocean, 0, 48);
        let a = place(&mut p, seq, 1, red, 0, 24);
        let b = place(&mut p, seq, 1, ocean, 24, 24);
        let rate = FrameRate::FPS_24;
        let effect = filmcraft_project::find_effect("blur_dissolve").unwrap().instance();
        p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
            id: filmcraft_project::TransitionId(996),
            effect,
            start: rate.tick_of(18),
            duration: rate.tick_of(12),
            from: Some(a),
            to: Some(b),
            align: Default::default(),
            reverse,
        });
        let opts = RenderOptions::default();
        assert!(!plan::is_cpu_frame(&p, seq, rate.tick_of(18), opts, plan::DeviceCaps::NONE), "reverse={reverse}: no blur at the first frame");
        assert!(plan::is_cpu_frame(&p, seq, rate.tick_of(24), opts, plan::DeviceCaps::NONE), "reverse={reverse}: the midpoint blurs");
    }
}

#[test]
fn blur_dissolve_with_a_non_finite_blur_stays_on_the_cpu() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    // A non-finite blur would be clamped to 0.0 by the CPU as well; the honest fallback stays.
    let mut effect = filmcraft_project::find_effect("blur_dissolve").unwrap().instance();
    effect.param_mut("blur").unwrap().value = filmcraft_project::ParamValue::Float(f64::NAN);
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(999),
        effect,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let t = rate.tick_of(24);
    let opts = RenderOptions::default();
    assert!(plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "non-finite blur: stays a CPU frame");
    let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
    assert!(matches!(plan, plan::FramePlan::Image(_)), "expected a CPU image, got a GPU plan");
}

#[test]
fn flare_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("flare").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn flare_plan_stays_cpu_with_non_finite_amount() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let mut effect = filmcraft_project::find_effect("flare").unwrap().instance();
    if let Some(pm) = effect.param_mut("amount") {
        pm.value = filmcraft_project::ParamValue::Float(f64::NAN);
    }
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(998),
        effect,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let t = rate.tick_of(24);
    let opts = RenderOptions::default();
    assert!(plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "non-finite amount: stays a CPU frame");
    let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
    assert!(matches!(plan, plan::FramePlan::Image(_)), "expected a CPU image, got a GPU plan");
}

#[test]
fn zoom_blur_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: filmcraft_project::find_effect("zoom_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn glow_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let mut fx = filmcraft_project::find_effect("glow").unwrap().instance();
    // radius 1.5 (sigma 0.75 <= 1.0): the small range the GPU shader reproduces exactly.
    fx.params.get_mut("radius").unwrap().value = filmcraft_project::ParamValue::Float(1.5);
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: fx,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn glow_plan_keeps_large_radius_on_the_cpu() {
    let (mut p, red, ocean, seq, _map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let mut fx = filmcraft_project::find_effect("glow").unwrap().instance();
    fx.params.get_mut("radius").unwrap().value = filmcraft_project::ParamValue::Float(40.0);
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(997),
        effect: fx,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let t = rate.tick_of(22);
    let opts = RenderOptions::default();
    assert!(plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "radius too large for the GPU path");
}

#[test]
fn whip_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(998),
        effect: filmcraft_project::find_effect("whip").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn whip_plan_matches_reference_reversed() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(999),
        effect: filmcraft_project::find_effect("whip").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: true,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

// ---------------------------------------------------------------------------------------------
// Whip shader mirror: the transition.wgsl whip() logic transcribed to plain Rust, so the test can
// pin the exact maths the shader runs against the CPU reference. Line for line: sigmoid ease,
// bell envelope, len threshold, tap count rule, tap positions, one composite evaluation per corner
// of the four texels each tap samples, manual bilinear interpolation of the pushed image.

/// Unit direction for a `direction` choice (tx.dir()'s mapping).
fn whip_dir(choice: u32) -> (f32, f32) {
    match choice {
        0 => (0.0, 1.0),
        1 => (-1.0, 0.0),
        2 => (0.0, -1.0),
        _ => (1.0, 0.0),
    }
}

fn sigmoid(u: f32) -> f32 {
    1.0 / (1.0 + (-(u - 0.5) * 14.0).exp())
}

fn bell(p: f32) -> f32 {
    let t = 4.0 * p * (1.0 - p);
    t * t * (3.0 - 2.0 * t)
}

/// One card of the pushed frame (flat card, translate by `offset`); the coverage and bilinear
/// clamp are the CPU's.
fn whip_card(img: &Image, offset: (f32, f32), x: f32, y: f32) -> [f32; 4] {
    let (w, h) = (img.w as f32, img.h as f32);
    let lx = x - offset.0;
    let ly = y - offset.1;
    let edge = lx.min(w - lx).min(ly).min(h - ly);
    let cov = (edge + 0.5).clamp(0.0, 1.0);
    if cov <= 0.0 {
        return [0.0; 4];
    }
    let c = img.sample_bilinear_clamped(lx, ly);
    [c[0] * cov, c[1] * cov, c[2] * cov, c[3] * cov]
}

/// Everything the two card layers of one whip frame share (the pushed image's inputs).
struct WhipFrame<'a> {
    a: &'a Image,
    b: &'a Image,
    direction: (f32, f32),
    travel: f32,
    e: f32,
}

/// The pushed image at a screen point: B over A, exactly as `scene()`/`composite()` fold the two
/// card layers (equal depth, stable order A then B).
fn whip_pushed(frame: &WhipFrame<'_>, x: f32, y: f32) -> [f32; 4] {
    let va = whip_card(frame.a, (frame.direction.0 * frame.travel * frame.e, frame.direction.1 * frame.travel * frame.e), x, y);
    let vb = whip_card(frame.b, (frame.direction.0 * frame.travel * (frame.e - 1.0), frame.direction.1 * frame.travel * (frame.e - 1.0)), x, y);
    let mut out = [0.0; 4];
    for k in 0..4 {
        out[k] = vb[k] + va[k] * (1.0 - vb[3]);
    }
    out
}

/// `sample_bilinear_clamped` on the pushed image at an arbitrary point: the four texel-centre
/// composites bilinearly interpolated, exactly as the CPU stores the pushed image and samples it.
fn whip_pushed_sampled(frame: &WhipFrame<'_>, w: usize, h: usize, sx: f32, sy: f32) -> [f32; 4] {
    let (wf, hf) = (w as f32, h as f32);
    let fx = (sx - 0.5).clamp(0.0, wf - 1.0);
    let fy = (sy - 0.5).clamp(0.0, hf - 1.0);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let v00 = whip_pushed(frame, x0 as f32 + 0.5, y0 as f32 + 0.5);
    let v01 = whip_pushed(frame, x1 as f32 + 0.5, y0 as f32 + 0.5);
    let v10 = whip_pushed(frame, x0 as f32 + 0.5, y1 as f32 + 0.5);
    let v11 = whip_pushed(frame, x1 as f32 + 0.5, y1 as f32 + 0.5);
    let mut out = [0.0; 4];
    for k in 0..4 {
        let top = v00[k] + (v01[k] - v00[k]) * tx;
        let bot = v10[k] + (v11[k] - v10[k]) * tx;
        out[k] = top + (bot - top) * ty;
    }
    out
}

/// The WGSL `whip()` in one line-per-line Rust mirror.
fn whip_shader_mirror_at(a: &Image, b: &Image, direction: (f32, f32), blur_frac: f32, p: f32, x: f32, y: f32) -> [f32; 4] {
    let w = a.w as f32;
    let h = a.h as f32;
    let travel = (direction.0.abs() * w + direction.1.abs() * h).max(1.0);
    let e = (sigmoid(p) - sigmoid(0.0)) / (sigmoid(1.0) - sigmoid(0.0));
    let len = blur_frac * bell(p) * travel * 0.18;
    let frame = WhipFrame { a, b, direction, travel, e };
    if len < 0.75 {
        return whip_pushed(&frame, x, y);
    }
    let n = ((len * 2.0).abs() * 0.5).ceil() as usize;
    let n = n.clamp(1, 40);
    if n <= 1 {
        return whip_pushed(&frame, x, y);
    }
    let dx = direction.0 * len;
    let dy = direction.1 * len;
    if dx.abs() + dy.abs() < 0.5 {
        return whip_pushed(&frame, x, y);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32 * 2.0 - 1.0;
        let s = whip_pushed_sampled(&frame, a.w, a.h, x + dx * t, y + dy * t);
        for k in 0..4 {
            acc[k] += s[k];
        }
    }
    let inv = 1.0 / n as f32;
    [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv]
}

fn whip_shader_mirror(a: &Image, b: &Image, direction: (f32, f32), blur_frac: f32, p: f32) -> Image {
    let mut out = Image::new(a.w, a.h);
    for y in 0..a.h {
        for x in 0..a.w {
            let c = whip_shader_mirror_at(a, b, direction, blur_frac, p, x as f32 + 0.5, y as f32 + 0.5);
            let i = (y * a.w + x) * 4;
            out.px[i..i + 4].copy_from_slice(&c);
        }
    }
    out
}

#[test]
fn whip_shader_mirror_matches_cpu_at_several_progress() {
    // A small textured pair (gradients + blocky noise, so bilinear and the blur path move).
    let (w, h) = (24usize, 16usize);
    let mut a = Image::new(w, h);
    let mut b = Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let u = x as f32 / w as f32;
            let v = y as f32 / h as f32;
            a.px[i..i + 4].copy_from_slice(&[u, v, (u + v) * 0.5, 1.0]);
            b.px[i..i + 4].copy_from_slice(&[(1.0 - u) * (1.0 - v), u * v, ((x * 7 + y * 13) % 5) as f32 / 4.0, 0.9]);
        }
    }
    for &p in &[0.0_f32, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
        for choice in [0u32, 1, 2, 3] {
            let direction = whip_dir(choice);
            let mut e = filmcraft_project::find_effect("whip").unwrap().instance();
            e.params.insert("direction".to_string(), filmcraft_project::Param::new(filmcraft_project::ParamValue::Choice(choice)));
            // The CPU path re-clamps p and reads blur (default 80%); the mirror mirrors the same.
            let cpu = crate::transitions::apply(&e, &a, &b, p);
            let p = p.clamp(0.0, 1.0);
            let blur_frac = 0.8;
            let mine = whip_shader_mirror(&a, &b, direction, blur_frac, p);
            assert_eq!((cpu.w, cpu.h), (mine.w, mine.h), "progress {p} choice {choice}");
            let max = max_px_diff(&cpu.px, &mine.px);
            assert!(max < 1e-4, "progress {p} choice {choice}: max diff {max}");
        }
    }
}

#[test]
fn radial_blur_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(1000),
        effect: filmcraft_project::find_effect("radial_blur").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn radial_blur_with_non_finite_angle_stays_on_the_cpu() {
    let (mut p, red, ocean, seq, _map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    let mut effect = filmcraft_project::find_effect("radial_blur").unwrap().instance();
    effect.params.get_mut("angle").unwrap().value = filmcraft_project::ParamValue::Float(f64::NAN);
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(1001),
        effect,
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let t = rate.tick_of(22);
    let opts = RenderOptions::default();
    assert!(plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "non-finite angle stays on the CPU");
}

#[test]
fn earthquake_plan_matches_reference_at_progress_fractions() {
    let (mut p, red, ocean, seq, map) = setup();
    place(&mut p, seq, 0, ocean, 0, 48);
    let a = place(&mut p, seq, 1, red, 0, 24);
    let b = place(&mut p, seq, 1, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[1].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(998),
        effect: filmcraft_project::find_effect("earthquake").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let start = rate.tick_of(18);
    let duration = rate.tick_of(12);
    let opts = RenderOptions::default();
    for progress in [0.1, 0.5, 0.9] {
        let t = filmcraft_time::Tick(start.0 + (duration.0 as f64 * progress) as i64);
        assert!(!plan::is_cpu_frame(&p, seq, t, opts, plan::DeviceCaps::ALL), "progress {progress}");
        let plan = plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map);
        assert!(matches!(plan, plan::FramePlan::Composite { .. }), "progress {progress}: expected a GPU composite, got a CPU image");
        let got = plan::execute_cpu(&plan);
        let reference = render_sequence(&p, seq, t, opts, &map);
        assert_eq!((got.w, got.h), (reference.w, reference.h), "progress {progress}");
        let max = max_px_diff(&got.px, &reference.px);
        assert!(max < 1e-5, "progress {progress}: max diff {max}");
    }
}

#[test]
fn earthquake_gpu_gate_rejects_seeds_at_or_above_f32_exact_integer_limit() {
    let mut e = filmcraft_project::find_effect("earthquake").unwrap().instance();
    e.params.get_mut("seed").unwrap().value = filmcraft_project::ParamValue::Float(16_777_215.0);
    assert!(plan::gpu_transition(&e, 0.5, 1.0, true), "2^24 - 1 is exact in f32");
    e.params.get_mut("seed").unwrap().value = filmcraft_project::ParamValue::Float(16_777_216.0);
    assert!(!plan::gpu_transition(&e, 0.5, 1.0, true), "2^24 and above fall back to CPU");
    e.params.get_mut("seed").unwrap().value = filmcraft_project::ParamValue::Float(16_777_217.0);
    assert!(!plan::gpu_transition(&e, 0.5, 1.0, true), "2^24 + 1 is not exact in f32");
}

#[test]
fn morph_cut_frames_render_on_the_cpu_with_the_morph() {
    // the GPU compositor can only cross-fade layers: a Morph Cut frame is planned whole on the
    // CPU, so preview and export show the optical-flow morph, not a dissolve
    let (mut p, red, ocean, seq, map) = setup();
    let a = place(&mut p, seq, 0, red, 0, 24);
    let b = place(&mut p, seq, 0, ocean, 24, 24);
    let rate = FrameRate::FPS_24;
    p.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(998),
        effect: filmcraft_project::find_effect("morph_cut").unwrap().instance(),
        start: rate.tick_of(18),
        duration: rate.tick_of(12),
        from: Some(a),
        to: Some(b),
        align: Default::default(),
        reverse: false,
    });
    let opts = RenderOptions { scale: 0.5, ..Default::default() };
    assert!(plan::is_cpu_frame(&p, seq, rate.tick_of(24), opts, plan::DeviceCaps::ALL));
    assert!(!plan::is_cpu_frame(&p, seq, rate.tick_of(10), opts, plan::DeviceCaps::ALL), "outside the transition the frame stays on the GPU");
    let plan = plan::plan_frame(&p, seq, rate.tick_of(24), opts, plan::DeviceCaps::ALL, &map);
    assert!(matches!(plan, plan::FramePlan::Image(_)));
    assert_eq!(plan::execute_cpu(&plan).px, render_sequence(&p, seq, rate.tick_of(24), opts, &map).px);
}

/// A project with a 4 s bars-and-tone clip (1 kHz at −20 dBFS) on A1, with extra audio effects.
fn tone_with(effects: &[(&str, &[(&str, f64)])]) -> (Project, ItemId, SourceMap) {
    let mut p = Project::new("fx");
    let g = GeneratorSource::new(Generator::BarsAndTone, 64, 36, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
    let info = g.info().clone();
    let id = p.add_item(
        "bars",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(Generator::BarsAndTone),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    );
    let mut map = SourceMap::default();
    map.0.insert(id, Arc::new(g));
    let seq = p.new_sequence("s", SequenceSettings::default(), 1, 1, None);
    let r = FrameRate::FPS_23_976;
    let mut ti = p.make_track_item(id, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(4 * TICKS_PER_SECOND)), r).unwrap();
    for (fx, params) in effects {
        let mut e = filmcraft_project::find_effect(fx).expect("effect").instance();
        for (k, v) in *params {
            e.param_mut(k).expect("param").value = ParamValue::Float(*v);
        }
        ti.effects.push(e);
    }
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(ti);
    (p, seq, map)
}

fn mix(p: &Project, seq: ItemId, map: &SourceMap, start: i64, n: usize) -> Vec<f32> {
    audio::mix_sequence(p, p.sequence(seq).unwrap(), start, n, map).channels[0].clone()
}

#[test]
fn audio_fx_limiter_holds_ceiling() {
    // +30 dB boost via Amplify (tone at +10 dBFS), then a −6 dB hard limiter.
    let (p, seq, map) = tone_with(&[("amplify", &[("gain", 30.0)]), ("hard_limiter", &[("max", -6.0)])]);
    let out = mix(&p, seq, &map, 24_000, 48_000);
    let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
    let ceiling = 10f32.powf(-6.0 / 20.0);
    assert!(peak <= ceiling * 1.01 && peak > ceiling * 0.7, "peak {peak} vs ceiling {ceiling}");
}

#[test]
fn audio_fx_chain_is_continuous_and_random_access_matches() {
    let (p, seq, map) = tone_with(&[("delay", &[("delay", 0.05), ("feedback", 50.0), ("mix", 50.0)])]);
    let start = 48_000;
    // one long call (fresh chain with pre-roll)
    let whole = mix(&p, seq, &map, start, 9_600);
    // the same range in consecutive blocks from a different position (continues a cached chain)
    let (p2, seq2, map2) = tone_with(&[("delay", &[("delay", 0.05), ("feedback", 50.0), ("mix", 50.0)])]);
    let mut parts = Vec::new();
    let mut s = start - 4_800;
    let _ = mix(&p2, seq2, &map2, s, 4_800);
    s += 4_800;
    while s < start + 9_600 {
        parts.extend(mix(&p2, seq2, &map2, s, 1_200));
        s += 1_200;
    }
    let max = whole.iter().zip(&parts).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    assert!(max < 1e-4, "sequential blocks differ from one call by {max}");
    // the delay changes the signal (wet echoes mixed in)
    let dry = mix(&tone_with(&[]).0, tone_with(&[]).1, &tone_with(&[]).2, start, 9_600);
    let diff = whole.iter().zip(&dry).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    assert!(diff > 1e-3, "delay had no effect");
}

#[test]
fn audio_effect_history_does_not_cross_sources_with_matching_clip_ids() {
    let effects = &[("delay", &[("delay", 0.05), ("feedback", 50.0), ("mix", 50.0)][..])];
    let (a, seq_a, source_a) = tone_with(effects);
    let (b, seq_b, mut source_b) = tone_with(effects);
    let id = *source_b.0.keys().next().unwrap();
    let silent = GeneratorSource::new(Generator::Tone { hz: 1000.0, db: -96.0 }, 64, 36, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
    source_b.0.insert(id, Arc::new(silent));
    let expected = mix(&a, seq_a, &source_a, 0, 96_000);
    let _ = mix(&b, seq_b, &source_b, 0, 48_000);
    let actual = mix(&a, seq_a, &source_a, 48_000, 48_000);
    let difference = expected[48_000..].iter().zip(actual).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(difference < 1e-4, "another source changed the effect tail by {difference}");
}

#[test]
fn offline_slate_is_deterministic_and_marked() {
    use crate::offline::{FIELD, OfflineReason, slate_rgba8};
    let a = slate_rgba8(640, 360, "A001_C002.mov", OfflineReason::Missing);
    assert_eq!(a, slate_rgba8(640, 360, "A001_C002.mov", OfflineReason::Missing));
    assert_ne!(a, slate_rgba8(640, 360, "A001_C002.mov", OfflineReason::MadeOffline), "the headline names the reason");
    // corners are the red field / stripes, opaque
    let px = |x: usize, y: usize| &a[(y * 640 + x) * 4..(y * 640 + x) * 4 + 4];
    assert_eq!(px(0, 359)[3], 255);
    assert!(px(0, 359)[0] >= FIELD[0] && px(0, 359)[1] <= 0x20, "{:?}", px(0, 359));
    // tiny sizes work (thumbnails)
    assert_eq!(slate_rgba8(8, 4, "x", OfflineReason::Unreadable).len(), 8 * 4 * 4);
    if let Some(p) = std::env::var_os("FILMCRAFT_SLATE_PNG") {
        ::image::save_buffer(p, &a, 640, 360, ::image::ExtendedColorType::Rgba8).unwrap();
    }
}

/// A 320×180 4:2:0 source with smooth gradients (what decoders hand the renderer).
struct YuvSource(GeneratorSource);

impl MediaSource for YuvSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        let (w, h) = (320usize, 180usize);
        let y = (0..w * h).map(|i| (16 + (i % w) * 200 / w + (i / w) * 20 / h) as u8).collect();
        let u = (0..w * h / 4).map(|i| (90 + (i % (w / 2)) * 60 / (w / 2)) as u8).collect();
        let v = (0..w * h / 4).map(|i| (100 + (i / (w / 2)) * 50 / (h / 2)) as u8).collect();
        Ok(Arc::new(filmcraft_frame::VideoFrame {
            width: w as u32,
            height: h as u32,
            data: filmcraft_frame::PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: filmcraft_frame::Chroma::C420, alpha: None },
            color: filmcraft_color::ColorInfo::REC709,
            par: (1, 1),
            pts: Tick::ZERO,
        }))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
}

#[test]
fn draft_reduced_resolution_plans_carry_decimated_yuv() {
    let (mut p, red, _ocean, seq, mut map) = setup();
    let matte = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, 320, 180, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
    map.0.insert(red, Arc::new(YuvSource(matte)) as SharedSource);
    place(&mut p, seq, 0, red, 0, 48);
    let t = FrameRate::FPS_24.tick_of(3);
    for draft in [false, true] {
        for (scale, small_w) in [(1.0f32, 320u32), (0.5, 160), (0.25, 80)] {
            let opts = RenderOptions { scale, ..Default::default() };
            let plan = filmcraft_media::cancel::with_draft(draft, || plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map));
            let plan::FramePlan::Layers { layers, .. } = &plan else { panic!("GPU-drawable") };
            // exact playback hands over the decoded picture; draft playback planes at the drawn size
            assert_eq!(layers[0].frame.width, if draft { small_w } else { 320 }, "scale {scale}, draft {draft}");
            assert!(matches!(layers[0].frame.data, filmcraft_frame::PixelData::Yuv8 { .. }));
            let got = plan::execute_cpu(&plan);
            let reference = render_sequence(&p, seq, t, opts, &map);
            assert_eq!((got.w, got.h), (reference.w, reference.h));
            let max = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            // the Y'CbCr-code mean differs from a linear-light mean by a little on gradients
            assert!(max < if draft { 0.03 } else { 1e-5 }, "scale {scale}, draft {draft}: max diff {max}");
        }
    }
}

/// A damaged project can hold a multi-camera clip whose angle is the clip itself. Planning and
/// rendering its frame must end: the plan's multi-camera shortcut used to recurse until the stack
/// overflowed.
#[test]
fn a_multicam_clip_showing_itself_plans_and_renders_to_an_end() {
    let mut p = Project::new("cycle");
    let a = p.new_sequence("a", SequenceSettings::default(), 1, 0, None);
    let rate = FrameRate::default();
    let mut it = p.make_track_item(a, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), rate).unwrap();
    it.multicam = Some(filmcraft_project::multicam::MulticamSel { enabled: true, angle: 0 });
    p.sequence_mut(a).unwrap().video_tracks[0].items.push(it);
    let opts = RenderOptions { scale: 0.1, ..Default::default() };
    let sources = SourceMap::default();
    let img = plan::execute_cpu(&plan::plan_frame(&p, a, Tick::ZERO, opts, plan::DeviceCaps::ALL, &sources));
    assert!(img.w > 0 && img.h > 0);
    let img = render_sequence(&p, a, Tick::ZERO, opts, &sources);
    assert!(img.w > 0 && img.h > 0);
}

/// A 24 fps source that picks frames like the MP4 reader: the requested time is converted to the
/// track timescale rounding to the nearest unit, then the frame at or before it is shown. It
/// records the frames it was asked for.
struct NearestUnitSource {
    inner: GeneratorSource,
    asked: std::sync::Mutex<Vec<i64>>,
}

impl MediaSource for NearestUnitSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        // 12288 units a second: 512 a frame at 24 fps
        let units = req.time.to_rational_round(1, 12_288);
        self.asked.lock().unwrap().push(units.div_euclid(512));
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
}

/// #318: a trimmed clip (source frames 10–29) played in reverse shows 29 down to 10. Its source
/// time is the instant just before the mirrored position; a reader that rounds to the nearest
/// timescale unit used to land on the next frame, showing frame 30 (outside the clip) and never 10.
#[test]
fn a_reversed_clip_shows_exactly_its_source_range() {
    let r = FrameRate::FPS_24;
    let mut p = Project::new("r");
    let g = GeneratorSource::new(Generator::ColorMatte { color: [0.2, 0.4, 0.6, 1.0] }, 64, 64, r, Tick(4 * TICKS_PER_SECOND));
    let info = g.info().clone();
    let item = p.add_item(
        "ids",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    );
    let src = Arc::new(NearestUnitSource { inner: g, asked: Default::default() });
    let mut map = SourceMap::default();
    map.0.insert(item, src.clone() as SharedSource);
    let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
    let ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(r.tick_of(10), r.tick_of(20)), r).unwrap();
    let id = ti.id;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    let opts = RenderOptions { scale: 1.0, ..Default::default() };
    let shown = |p: &Project, f: i64, planned: bool| -> Vec<i64> {
        src.asked.lock().unwrap().clear();
        if planned {
            plan::execute_cpu(&plan::plan_frame(p, seq, r.tick_of(f), opts, plan::DeviceCaps::ALL, &map));
        } else {
            render_sequence(p, seq, r.tick_of(f), opts, &map);
        }
        let mut asked = src.asked.lock().unwrap().clone();
        asked.dedup();
        asked
    };
    // forward control: 10, 17, 29
    for (f, want) in [(0, 10), (7, 17), (19, 29)] {
        for planned in [false, true] {
            assert_eq!(shown(&p, f, planned), [want], "forward, timeline frame {f}, planned {planned}");
        }
    }
    p.sequence_mut(seq).unwrap().find_item_mut(id).unwrap().1.reverse = true;
    for (f, want) in [(0, 29), (7, 22), (19, 10)] {
        for planned in [false, true] {
            assert_eq!(shown(&p, f, planned), [want], "reversed, timeline frame {f}, planned {planned}");
        }
    }
    // every timeline frame stays inside the clip's source range, each source frame shown once
    let all: Vec<i64> = (0..20).flat_map(|f| shown(&p, f, false)).collect();
    assert_eq!(all, (10..=29).rev().collect::<Vec<_>>());
}

#[test]
fn over_black_rows_match_the_per_value_conversion() {
    let mut v: Vec<f32> = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, 0.0, 1.0, 0.499_999_97, 1e-30, 0.999_999_9, 2.0, -1.0].to_vec();
    // every table boundary and alpha half step, and the floats just around them
    for k in 0..=4095 * 2 {
        let b = (k as f32 * 0.5) / 4095.0;
        v.extend([b, f32::from_bits(b.to_bits() + 1), f32::from_bits(b.to_bits().saturating_sub(1))]);
    }
    for k in 0..=255 * 2 {
        let b = (k as f32 * 0.5) / 255.0;
        v.extend([b, f32::from_bits(b.to_bits() + 1), f32::from_bits(b.to_bits().saturating_sub(1))]);
    }
    // a spread over all finite floats from 0 to 1
    v.extend((0..1u32 << 16).map(|k| f32::from_bits((k * 0x3f80) % 0x3f80_0001)));
    v.truncate(v.len() / 4 * 4);
    let (mut opaque, mut with_alpha) = (vec![0; v.len()], vec![0; v.len()]);
    crate::image::over_black_row(&v, &mut opaque, false);
    crate::image::over_black_row(&v, &mut with_alpha, true);
    for (i, s) in v.iter().enumerate() {
        let want = if i % 4 == 3 { (s.clamp(0.0, 1.0) * 255.0).round() as u8 } else { filmcraft_color::linear_to_srgb_u8(*s) };
        assert_eq!(with_alpha[i], want, "{s:e} at {i}");
        assert_eq!(opaque[i], if i % 4 == 3 { 255 } else { want }, "{s:e} at {i}");
    }
}

#[test]
fn a_still_image_needs_no_in_between_frame() {
    // a still reports 29.97 fps, so in a 23.976 sequence at 100 % it looks like a frame rate
    // conform, but its one picture needs neither Frame Blending nor Optical Flow (#3948)
    let (mut p, red, _, _, _) = setup();
    let rate = FrameRate::FPS_23_976;
    let mut it = p.make_track_item(red, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate).unwrap();
    it.time_interpolation = filmcraft_project::TimeInterpolation::OpticalFlow;
    let t = rate.tick_of(1);
    let still: SharedSource = Arc::new(filmcraft_media::still::StillSource::from_rgba("still.png", 4, 4, vec![128; 64], false, 64));
    assert_eq!(still.info().frame_rate(), FrameRate::FPS_29_97);
    assert!(interpolation_blend(&it, t, FrameRate::FPS_29_97, rate).is_some());
    assert!(media_interpolation(&it, t, &still, rate).is_none());
    // a 29.97 source that is not a still still gets the in-between frame
    let movie: SharedSource =
        Arc::new(GeneratorSource::new(Generator::ColorMatte { color: [1.0; 4] }, 4, 4, FrameRate::FPS_29_97, Tick(10 * TICKS_PER_SECOND)));
    let (_, w) = media_interpolation(&it, t, &movie, rate).unwrap();
    assert!((w - 0.25).abs() < 1e-3, "a quarter into the source frame: {w}");
}

#[test]
fn in_between_frames_stay_inside_the_source_range() {
    // the later frame of a Frame Blending / Optical Flow pair never comes from the clip's source
    // out on: a reversed clip starts just before it, and a forward one can end next to it (#3948)
    let (mut p, red, _, _, _) = setup();
    let src = FrameRate::FPS_23_976;
    let mut it = p.make_track_item(red, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), src).unwrap();
    it.time_interpolation = filmcraft_project::TimeInterpolation::FrameBlending;
    it.source_in = src.tick_of(10);
    // 100 % on 29.97 moves 0.8 of a source frame per frame, so 5 frames end exactly on source frame
    // 14; 50 % at the media's own rate ends half-way into frame 13 (7 frames) or on frame 14 (8)
    for (seq, speed, frames) in [(FrameRate::FPS_29_97, 1.0, 5), (src, 0.5, 7), (src, 0.5, 8)] {
        for reverse in [false, true] {
            it.speed = speed;
            it.reverse = reverse;
            it.start = seq.tick_of(3);
            it.duration = seq.tick_of(frames);
            let (source_in, out) = (it.source_in, it.source_out());
            let mut blended = 0;
            for k in 0..frames {
                let t = seq.tick_of(3 + k);
                if let Some((next, w)) = interpolation_blend(&it, t, src, seq) {
                    assert!(
                        next > source_in && next < out,
                        "{seq:?} at {speed}, reverse {reverse}, frame {k}: next {next:?} outside {source_in:?}..{out:?} (w {w})"
                    );
                    blended += 1;
                }
            }
            assert!(blended > 0, "{seq:?} at {speed}, reverse {reverse}: no frame blended");
        }
    }
}
