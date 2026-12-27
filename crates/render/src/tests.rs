use super::*;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{Interpolation, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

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
                proxy_made_from: None,
                identity: None,
                last_read: None,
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
            proxy_made_from: None,
            identity: None,
            last_read: None,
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
            proxy_made_from: None,
            identity: None,
            last_read: None,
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
            proxy_made_from: None,
            identity: None,
            last_read: None,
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
fn audio_fx_limiter_accepts_full_ceiling_and_negative_boost_ranges() {
    // The project exposes −30 dB for both the minimum ceiling and input attenuation.
    let (p, seq, map) = tone_with(&[("amplify", &[("gain", 30.0)]), ("hard_limiter", &[("max", -30.0), ("boost", -6.0)])]);
    let out = mix(&p, seq, &map, 24_000, 48_000);
    let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
    let ceiling = 10f32.powf(-30.0 / 20.0);
    assert!(peak <= ceiling * 1.01 && peak > ceiling * 0.7, "peak {peak} vs ceiling {ceiling}");
}

#[test]
fn audio_fx_limiter_passes_negative_input_boost_as_attenuation() {
    let (dry_project, dry_seq, dry_map) = tone_with(&[]);
    let dry = mix(&dry_project, dry_seq, &dry_map, 24_000, 48_000);
    let dry_peak = dry.iter().fold(0f32, |m, s| m.max(s.abs()));

    let (p, seq, map) = tone_with(&[("hard_limiter", &[("max", 0.0), ("boost", -6.0)])]);
    let out = mix(&p, seq, &map, 24_000, 48_000);
    let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(peak < dry_peak * 0.6 && peak > dry_peak * 0.4, "peak {peak} vs dry {dry_peak}");
}

#[test]
fn audio_fx_limiter_applies_keyframed_upper_boost_values() {
    let (mut p, seq, map) = tone_with(&[("amplify", &[("gain", -20.0)]), ("hard_limiter", &[("max", 0.0)])]);
    let boost = p.sequence_mut(seq).unwrap().audio_tracks[0].items[0].effect_mut("hard_limiter").unwrap().param_mut("boost").unwrap();
    boost.put_keyframe(Tick::ZERO, ParamValue::Float(24.0));
    boost.put_keyframe(Tick(2 * TICKS_PER_SECOND), ParamValue::Float(30.0));
    boost.keyframes[0].interp = Interpolation::Hold;

    let out = mix(&p, seq, &map, 0, 192_000);
    let peak = |samples: &[f32]| samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    let at_24_db = peak(&out[48_000..96_000]);
    let at_30_db = peak(&out[120_000..168_000]);
    assert!(at_30_db > at_24_db * 1.8 && at_30_db < at_24_db * 2.2, "24 dB peak {at_24_db}, 30 dB peak {at_30_db}");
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

/// A device-resident picture whose planes cannot be downloaded (the device is gone).
#[derive(Debug)]
struct LostPlanes;

impl filmcraft_frame::Nv12Surface for LostPlanes {
    fn textures(&self) -> &dyn std::any::Any {
        &()
    }
    fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
        Err("device lost".into())
    }
}

/// [`YuvSource`] that hands out a lost resident picture when the compositor asks for one
struct ResidentThenLost(YuvSource);

impl MediaSource for ResidentThenLost {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        let cpu = self.0.video_frame(req)?;
        Ok(if filmcraft_frame::wants_resident_nv12() {
            Arc::new(filmcraft_frame::VideoFrame { data: filmcraft_frame::PixelData::Nv12(Arc::new(LostPlanes)), ..(*cpu).clone() })
        } else {
            cpu
        })
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
}

#[test]
fn a_resident_picture_that_cannot_be_downloaded_is_decoded_again_on_the_cpu() {
    let (mut p, red, _ocean, seq, mut map) = setup();
    let matte = GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, 320, 180, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND));
    map.0.insert(red, Arc::new(ResidentThenLost(YuvSource(matte))) as SharedSource);
    place(&mut p, seq, 0, red, 0, 48);
    let t = FrameRate::FPS_24.tick_of(3);
    let opts = RenderOptions::default();

    let caps = plan::DeviceCaps { resident_nv12: true, ..plan::DeviceCaps::ALL };
    let resident = plan::plan_frame(&p, seq, t, opts, caps, &map);
    let plan::FramePlan::Layers { layers, .. } = &resident else { panic!("GPU-drawable") };
    assert!(matches!(layers[0].frame.data, filmcraft_frame::PixelData::Nv12(_)), "the plan keeps the picture on the device");

    // what a CPU pass (effects, a failed GPU draw) reads is the picture decoded on the CPU, not a transparent one
    let got = plan::execute_cpu(&resident);
    let reference = plan::execute_cpu(&plan::plan_frame(&p, seq, t, opts, plan::DeviceCaps::ALL, &map));
    assert!(reference.px.iter().any(|v| *v > 0.1), "the reference picture shows something");
    assert_eq!(got.px, reference.px);
}

/// A source whose CPU picture comes upright (already turned, as a rotated clip's decoder hands it over), where the device picture is as decoded
struct UprightOnCpu(filmcraft_frame::VideoFrame, u8);

impl MediaSource for UprightOnCpu {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        unreachable!("not asked")
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Ok(Arc::new(self.0.rotated(self.1)))
    }
    fn audio(&self, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        unreachable!("not asked")
    }
}

#[test]
fn a_lost_picture_of_a_turned_clip_is_recovered_as_decoded() {
    let as_decoded = YuvSource(GeneratorSource::new(Generator::ColorMatte { color: [0.0; 4] }, 320, 180, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)))
        .video_frame(FrameRequest::full(Tick::ZERO))
        .unwrap();
    let resident = Arc::new(filmcraft_frame::VideoFrame { data: filmcraft_frame::PixelData::Nv12(Arc::new(LostPlanes)), ..(*as_decoded).clone() });
    let source: SharedSource = Arc::new(UprightOnCpu((*as_decoded).clone(), 1));

    let recovered = plan::recoverable(resident, &source, FrameRequest::full(Tick::ZERO), 1).cpu_pixels().unwrap();

    let (filmcraft_frame::PixelData::Yuv8 { planes: got, .. }, filmcraft_frame::PixelData::Yuv8 { planes: want, .. }) = (&recovered.data, &as_decoded.data)
    else {
        panic!("planar pictures")
    };
    assert_eq!((recovered.width, recovered.height), (as_decoded.width, as_decoded.height));
    assert!(got.iter().zip(want).all(|(a, b)| a == b), "the planes are the picture as decoded, not turned");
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
            proxy_made_from: None,
            identity: None,
            last_read: None,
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

// ── Insta360 dual fisheye: the view a recording is reprojected through ────────────────────────

/// A fused dual-fisheye recording as a source: the front lens' half in one colour, the rear
/// lens' half in another — the layout [`insta360::fused_uv`](filmcraft_media::insta360::fused_uv)
/// samples (the front lens first). With `vary`, the front half's red follows the requested time,
/// stepping through eight frames, so a frame can be checked against the time it was asked for.
struct FusedSource {
    info: filmcraft_media::MediaInfo,
    front: [u8; 4],
    rear: [u8; 4],
    vary: bool,
    calls: std::sync::atomic::AtomicU32,
}

impl FusedSource {
    fn new(front: [u8; 4], rear: [u8; 4], vary: bool) -> Self {
        let rate = FrameRate::FPS_24;
        let info = filmcraft_media::MediaInfo {
            name: "VID_20260730_084643_00_001.insv".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: rate.tick_of(48),
            video: Some(filmcraft_media::VideoStreamInfo {
                width: 64,
                height: 32,
                frame_rate: rate,
                par: (1, 1),
                codec: "insv".into(),
                pixel_format: "rgba".into(),
                color: filmcraft_color::ColorInfo::SRGB_FULL,
                has_alpha: false,
                bitrate: None,
                hdr: None,
                color_assumed: None,
                dolby_vision: None,
                dolby_vision_switches: false,
            }),
            audio_streams: Vec::new(),
            container: "INSV".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        Self { info, front, rear, vary, calls: std::sync::atomic::AtomicU32::new(0) }
    }

    /// The front half's red at media time `t`: eight stepping frames, so any frame the warp
    /// lands on names its time.
    fn front_red(&self, t: Tick) -> u8 {
        let idx = self.info.frame_rate().frame_at(t.max(Tick::ZERO));
        ((idx.max(0) % 8) as f32 / 7.0 * 255.0) as u8
    }
}

impl MediaSource for FusedSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let v = self.info.video.as_ref().unwrap();
        let (w, h) = (v.width as usize, v.height as usize);
        let front = if self.vary { [self.front_red(req.time), 0, 0, 255] } else { self.front };
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let half = if x < w / 2 { front } else { self.rear };
                px[(y * w + x) * 4..][..4].copy_from_slice(&half);
            }
        }
        Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(v.width, v.height, px)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

/// A 360 recording's session: one fused 64×32 source as the only item, and a sequence the size
/// of its picture — placement is the identity, so every output pixel is a warp pixel. Also hands
/// out the source itself, to watch it across renders.
fn fused_setup(vary: bool) -> (Project, ItemId, ItemId, SourceMap, Arc<FusedSource>) {
    let mut p = Project::new("r360");
    let fused = Arc::new(FusedSource::new([255, 0, 0, 255], [0, 0, 255, 255], vary));
    let info = fused.info().clone();
    let id = p.add_item(
        "fused360",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::File { path: "VID_20260730_084643_00_001.insv".into() },
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 32, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
    let mut map = SourceMap::default();
    map.0.insert(id, fused.clone());
    (p, id, seq, map, fused)
}

/// The linear light an sRGB code value shows: the canvas holds linear, the source's halves are
/// coded sRGB.
fn lin(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The frame matches the pose: straight ahead the view looks out of the front lens — the fused
/// picture's red half — and yawed 180° out of the rear one (the blue half).
#[test]
fn a_360_recording_reprojects_through_its_pose() {
    let (mut p, id, seq, map, _) = fused_setup(false);
    place(&mut p, seq, 0, id, 0, 48);
    let set_pose = |p: &mut Project, pose: filmcraft_media::insta360::ViewPose| {
        p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View { pose });
    };
    set_pose(&mut p, Default::default());
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert_eq!((img.w, img.h), (64, 32));
    let c = img.get(32, 16);
    assert!(c[0] > 0.9 && c[1] < 0.1 && c[2] < 0.1, "the camera ahead sees the front lens: {c:?}");

    set_pose(&mut p, filmcraft_media::insta360::ViewPose { yaw: 180.0, ..Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "yawed 180° it sees the rear lens: {c:?}");
}

/// A pose change reaches the next frame without rebuilding the source: the pose is read from the
/// item's interpretation at render time, and the one source instance hands out the same fused
/// picture throughout — never opened or fused again.
#[test]
fn a_pose_change_needs_no_rebuilt_source() {
    let (mut p, id, seq, map, fused) = fused_setup(false);
    place(&mut p, seq, 0, id, 0, 48);
    let shared: SharedSource = map.0.get(&id).unwrap().clone();
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View { pose: Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert!(img.get(32, 16)[0] > 0.9, "the default pose sees the front lens");
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 =
        Some(filmcraft_media::insta360::Insta360View { pose: filmcraft_media::insta360::ViewPose { yaw: 180.0, ..Default::default() } });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert!(img.get(32, 16)[2] > 0.9, "the new pose reaches the next frame");
    assert!(Arc::ptr_eq(&shared, map.0.get(&id).unwrap()), "the source was never rebuilt");
    assert_eq!(fused.calls.load(std::sync::atomic::Ordering::Relaxed), 2, "each render asked the one source once");
}

/// Seeking does not deadlock and does not stick: every time asked for, in whatever order, comes
/// back its own frame — the front half's colour names the frame's time.
#[test]
fn seeking_a_360_recording_shows_the_frame_asked_for() {
    let (mut p, id, seq, map, _) = fused_setup(true);
    place(&mut p, seq, 0, id, 0, 48);
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View { pose: Default::default() });
    let rate = FrameRate::FPS_24;
    // out of order: a scrubber jumps about, and every landing shows its own frame
    for f in [5i64, 0, 8, 2, 7, 2] {
        let img = render_sequence(&p, seq, rate.tick_of(f), RenderOptions::default(), &map);
        let want = lin(((f % 8) as f32 / 7.0 * 255.0) as u8);
        let c = img.get(32, 16);
        assert!((c[0] - want).abs() < 0.01 && c[1] < 0.01 && c[2] < 0.01, "frame {f}: got {c:?}, want red {want}");
    }
}

// ── The baked master: a Flat view over an equirect picture ──────────────────────────────────────

/// An equirect master as a source: the baked 64×32 panorama whose longitude quarters are
/// coloured — the front column (u ¼) red, the right (u ½) green, the back (u ¾) blue, the
/// seam's left yellow — the picture the warp samples a baked master through.
struct BandedSource {
    info: filmcraft_media::MediaInfo,
}

impl BandedSource {
    fn new() -> Self {
        // the fused tests' info: the same 64×32, 24 fps, two seconds
        Self { info: FusedSource::new([0; 4], [0; 4], false).info }
    }
}

impl MediaSource for BandedSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        let v = self.info.video.as_ref().unwrap();
        let (w, h) = (v.width as usize, v.height as usize);
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                // the longitude quarters: front red, right green, back blue, the seam's left yellow
                let c = if (w / 8..3 * w / 8).contains(&x) {
                    [255, 0, 0, 255]
                } else if (3 * w / 8..5 * w / 8).contains(&x) {
                    [0, 255, 0, 255]
                } else if (5 * w / 8..7 * w / 8).contains(&x) {
                    [0, 0, 255, 255]
                } else {
                    [255, 255, 0, 255]
                };
                px[(y * w + x) * 4..][..4].copy_from_slice(&c);
            }
        }
        Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(v.width, v.height, px)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

/// The master's session: one banded equirect source as the only item, a sequence the size of
/// its picture, and the media view `import_baked` seeds — an equirect view over an equirect
/// picture.
fn banded_setup() -> (Project, ItemId, ItemId, SourceMap) {
    let mut p = Project::new("b360");
    let src = Arc::new(BandedSource::new());
    let info = src.info().clone();
    let id = p.add_item(
        "bakedMaster",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::File { path: "master_equirect.mp4".into() },
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 32, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 1, None);
    let mut map = SourceMap::default();
    map.0.insert(id, src);
    (p, id, seq, map)
}

/// The master's own view is the picture: an equirect view over an equirect source shows the
/// panorama as it is — the front column (red) at u ¼ of the frame.
#[test]
fn an_equirect_master_shows_its_picture() {
    let (mut p, id, seq, map) = banded_setup();
    place(&mut p, seq, 0, id, 0, 48);
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View {
        pose: filmcraft_media::insta360::ViewPose { mode: filmcraft_media::insta360::ViewMode::Equirect, src_equirect: true, ..Default::default() },
    });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(16, 16);
    assert!(c[0] > 0.9 && c[1] < 0.1 && c[2] < 0.1, "the front column shows at u ¼: {c:?}");
}

/// A clip's Flat view over the master re-frames the baked picture: straight ahead it shows
/// the panorama's front (red), yawed 180° its back (blue) — the clip's view sampling the
/// equirect picture by longitude and latitude, the media's layout inherited onto it.
#[test]
fn a_flat_view_over_a_baked_master_reframes_the_picture() {
    let (mut p, id, seq, map) = banded_setup();
    let cid = place(&mut p, seq, 0, id, 0, 48);
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View {
        pose: filmcraft_media::insta360::ViewPose { mode: filmcraft_media::insta360::ViewMode::Equirect, src_equirect: true, ..Default::default() },
    });
    let clip = p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap();
    clip.insta360 = Some(filmcraft_project::Insta360Interpret::default());
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[0] > 0.9 && c[1] < 0.1 && c[2] < 0.1, "straight ahead the Flat view shows the front: {c:?}");

    let clip = p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap();
    clip.insta360 =
        Some(filmcraft_project::Insta360Interpret { yaw: filmcraft_project::Param::new(filmcraft_project::ParamValue::Float(180.0)), ..Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "yawed 180° it shows the back of the panorama: {c:?}");
}

// ── The clip's own view (phase 3): overrides the media's, keyed at clip time, resized output ────

/// The clip's `insta360` replaces the media interpretation's: the same fused source, the clip
/// reframed 180° behind the media's front-facing pose.
#[test]
fn a_clip_view_overrides_its_media_view() {
    let (mut p, id, seq, map, _) = fused_setup(false);
    let cid = place(&mut p, seq, 0, id, 0, 48);
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.insta360 = Some(filmcraft_media::insta360::Insta360View { pose: Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert!(img.get(32, 16)[0] > 0.9, "without a clip view the media's rules: front lens");

    let clip = p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap();
    clip.insta360 =
        Some(filmcraft_project::Insta360Interpret { yaw: filmcraft_project::Param::new(filmcraft_project::ParamValue::Float(180.0)), ..Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "the clip's 180° view sees the rear lens: {c:?}");
}

/// Keyed clip angles are read at clip-relative time: the clip's first frame shows its t 0
/// pose no matter where on the timeline it sits, and a second keyframe swings the view to the
/// rear lens by its own clip time.
#[test]
fn a_clip_views_keyframes_read_at_clip_time() {
    let (mut p, id, seq, map, _) = fused_setup(false);
    let cid = place(&mut p, seq, 0, id, 12, 48);
    let mut v = filmcraft_project::Insta360Interpret::default();
    v.yaw.keyframes.push(filmcraft_project::Keyframe::new(Tick::ZERO, filmcraft_project::ParamValue::Float(0.0)));
    v.yaw.keyframes.push(filmcraft_project::Keyframe::new(Tick(TICKS_PER_SECOND), filmcraft_project::ParamValue::Float(180.0)));
    let clip = p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap();
    let start = clip.start;
    clip.insta360 = Some(v);

    let img = render_sequence(&p, seq, start, RenderOptions::default(), &map);
    assert!(img.get(32, 16)[0] > 0.9, "the clip's first frame shows its t 0 pose: front lens");
    let img = render_sequence(&p, seq, start + Tick(TICKS_PER_SECOND), RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "one second into the clip the keyed yaw reaches 180°: {c:?}");
}

/// The Flat view's output size becomes the canvas the view is reprojected into (the CPU path):
/// `reproject_to` draws into a canvas of its own, and the end-to-end render still composites at
/// the sequence's size with the resized view's picture.
#[test]
fn an_output_size_resizes_the_flat_view() {
    // a fused picture as pixels: the front (red) half left, the rear (blue) half right
    let (w, h) = (64usize, 32usize);
    let mut px = Vec::with_capacity(w * h * 4);
    for _ in 0..h {
        for x in 0..w {
            px.extend_from_slice(if x < w / 2 { &[1.0, 0.0, 0.0, 1.0][..] } else { &[0.0, 0.0, 1.0, 1.0][..] });
        }
    }
    let src = Image { w, h, px };
    let out = gpufx::reproject_to(&src, &insta360::ViewPose::default(), (128, 64));
    assert_eq!((out.w, out.h), (128, 64), "the canvas is the output size");
    let c = out.get(64, 32);
    assert!(c[0] > 0.9 && c[2] < 0.1, "the resized canvas' centre sees the front lens: {c:?}");
    let yaw180 = insta360::ViewPose { yaw: 180.0, ..Default::default() };
    let out = gpufx::reproject_to(&src, &yaw180, (16, 8));
    let c = out.get(8, 4);
    assert!(c[2] > 0.9 && c[0] < 0.1, "downsized and yawed: the rear lens {c:?}");

    // end to end: the clip asks for a 128×64 Flat output; the sequence still composites 64×32
    let (mut p, id, seq, map, _) = fused_setup(false);
    let cid = place(&mut p, seq, 0, id, 0, 48);
    let clip = p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap();
    clip.insta360 = Some(filmcraft_project::Insta360Interpret { out_w: 128, out_h: 64, ..Default::default() });
    let img = render_sequence(&p, seq, Tick(1000), RenderOptions::default(), &map);
    assert_eq!((img.w, img.h), (64, 32), "the sequence size stands");
    let c = img.get(32, 16);
    assert!(c[0] > 0.9 && c[2] < 0.1, "the resized view's picture composites: {c:?}");
}

// ── Stabilization (phase 5): the clip's flags build a correction from the media's gyro track ──

/// A yaw-ramp track at the storage rate: the camera pans 64°/s about its up, `n` samples
/// long (the world's up is +Y, `t0` is 0 — the conventions [`fused_setup`]'s harness reads).
fn yaw_ramp_track(n: usize, deg_per_s: f64) -> filmcraft_media::gyro::GyroTrack {
    let dt = 0.01_f32;
    filmcraft_media::gyro::GyroTrack {
        up: [0.0, 1.0, 0.0],
        dt,
        t0: 0.0,
        orientations: (0..n)
            .map(|k| {
                let q = filmcraft_media::gyro::quat_axis_angle([0.0, 1.0, 0.0], deg_per_s.to_radians() * f64::from(dt) * k as f64);
                [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]
            })
            .collect(),
    }
}

/// The clip's stabilization flags read the media's gyro track: Direction Lock holds the
/// first frame's heading — at 1.875 s into a 64°/s pan (120° on) the body-relative view is
/// welded to the camera and shows the front lens, while the locked view still shows the
/// recording's first frame's direction, out of the rear lens.
#[test]
fn direction_lock_pins_the_view_to_the_recording_start() {
    let (mut p, id, seq, map, _) = fused_setup(false);
    let cid = place(&mut p, seq, 0, id, 0, 48);
    p.item_mut(id).unwrap().as_media_mut().unwrap().interpret.gyro = Some(yaw_ramp_track(200, 64.0));
    let t = FrameRate::FPS_24.tick_of(45);
    let set = |p: &mut Project, v: filmcraft_project::Insta360Interpret| p.sequence_mut(seq).unwrap().video_tracks[0].item_mut(cid).unwrap().insta360 = Some(v);
    set(&mut p, filmcraft_project::Insta360Interpret::default());
    let img = render_sequence(&p, seq, t, RenderOptions::default(), &map);
    assert!(img.get(32, 16)[0] > 0.9, "the unstabilized view is welded to the camera: front lens");

    set(&mut p, filmcraft_project::Insta360Interpret { direction_lock: true, ..Default::default() });
    let img = render_sequence(&p, seq, t, RenderOptions::default(), &map);
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "locked to the first frame's heading, the rear lens shows: {c:?}");
}

/// A roll correction turns the sample about the lens circle's centre — the stabilized frame
/// differs from the unstabilized one by the shake's own roll: a view pitched 60° up samples
/// 10 px off the front lens circle's centre, and the correction that cancels a +40° camera
/// roll swings the sample across the front half's split into another colour.
#[test]
fn a_roll_correction_turns_the_sample_about_the_lens() {
    // the fused picture: the front half split red (x < 20) and blue (x ≥ 20), the rear green
    let (w, h) = (64usize, 32usize);
    let mut px = Vec::with_capacity(w * h * 4);
    for _ in 0..h {
        for x in 0..w {
            let c = if x < 20 {
                [1.0, 0.0, 0.0, 1.0]
            } else if x < 32 {
                [0.0, 0.0, 1.0, 1.0]
            } else {
                [0.0, 1.0, 0.0, 1.0]
            };
            px.extend_from_slice(&c);
        }
    }
    let src = Image { w, h, px };
    let pose = insta360::ViewPose { pitch: 60.0, ..Default::default() };
    let bare = gpufx::reproject_to(&src, &pose, (w, h));
    let c = bare.get(32, 16);
    assert!(c[0] > 0.9 && c[1] < 0.1 && c[2] < 0.1, "the body-relative view samples at phi 0: red {c:?}");

    // the correction that cancels a +40° camera roll: the sample swings 40° about the
    // circle's centre, across the split into the blue
    let q = filmcraft_media::gyro::quat_axis_angle([0.0, 0.0, 1.0], -40.0_f64.to_radians());
    let rolled = insta360::ViewPose { pitch: 60.0, stab: Some([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]), ..Default::default() };
    let img = gpufx::reproject_to(&src, &rolled, (w, h));
    let c = img.get(32, 16);
    assert!(c[2] > 0.9 && c[0] < 0.1, "the rolled correction swings the sample into the blue: {c:?}");
}
