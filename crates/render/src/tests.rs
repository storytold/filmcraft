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

struct SolidColorSource {
    info: filmcraft_media::MediaInfo,
    frame: Arc<filmcraft_frame::VideoFrame>,
}

impl SolidColorSource {
    fn new(rgb: [u8; 3], color: filmcraft_color::ColorInfo) -> Self {
        let mut f = filmcraft_frame::VideoFrame::rgba8(16, 16, [rgb[0], rgb[1], rgb[2], 255].repeat(16 * 16));
        f.color = color;
        let mut info = GeneratorSource::new(Generator::BlackVideo, 16, 16, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND)).info().clone();
        if let Some(v) = info.video.as_mut() {
            v.color = color;
        }
        Self { info, frame: Arc::new(f) }
    }
}

impl filmcraft_media::MediaSource for SolidColorSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Ok(Arc::clone(&self.frame))
    }
    fn audio(&self, _start_sample: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

fn add_solid_clip(p: &mut Project, map: &mut SourceMap, name: &str, rgb: [u8; 3], color: filmcraft_color::ColorInfo) -> ItemId {
    let src = SolidColorSource::new(rgb, color);
    let info = src.info.clone();
    let id = p.add_item(
        name,
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(Generator::BlackVideo),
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
    map.0.insert(id, Arc::new(src) as SharedSource);
    id
}

#[test]
fn hdr_sequence_display_target_preserves_highlights_while_sdr_and_working_stay_unchanged() {
    use filmcraft_color::{ColorInfo, ColorPipeline, DisplayTarget, Primaries, Transfer, WorkingSpace, pq_inverse_eotf};

    let pq = ColorInfo { transfer: Transfer::Pq, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    let code = |nits: f32| (pq_inverse_eotf(nits / 10_000.0) * 255.0).round() as u8;
    let mut p = Project::new("hdr");
    let mut map = SourceMap::default();
    let ref_white = add_solid_clip(&mut p, &mut map, "pq203", [code(203.0); 3], pq);
    let highlight = add_solid_clip(&mut p, &mut map, "pq812", [code(812.0); 3], pq);

    let hdr_settings = SequenceSettings {
        width: 16,
        height: 16,
        frame_rate: FrameRate::FPS_24,
        color: ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 },
        ..Default::default()
    };
    let seq_rw = p.new_sequence("hdr-rw", hdr_settings.clone(), 1, 0, None);
    place(&mut p, seq_rw, 0, ref_white, 0, 24);
    let seq_hi = p.new_sequence("hdr-hi", hdr_settings, 1, 0, None);
    place(&mut p, seq_hi, 0, highlight, 0, 24);

    let hdr_opts = RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: None }, ..Default::default() };
    let rw_hdr = render_sequence(&p, seq_rw, Tick::ZERO, hdr_opts, &map).get(8, 8);
    assert!((rw_hdr[0] - 1.0).abs() < 0.04, "reference white stays ~1.0: {rw_hdr:?}");

    let hi_hdr = render_sequence(&p, seq_hi, Tick::ZERO, hdr_opts, &map).get(8, 8);
    let hi_rolled = render_sequence(
        &p,
        seq_hi,
        Tick::ZERO,
        RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: Some(1.4286) }, ..Default::default() },
        &map,
    )
    .get(8, 8);
    let hi_sdr = render_sequence(&p, seq_hi, Tick::ZERO, RenderOptions::default(), &map).get(8, 8);
    let hi_work = render_sequence(&p, seq_hi, Tick::ZERO, RenderOptions { working_output: true, ..hdr_opts }, &map).get(8, 8);
    assert!((hi_hdr[0] - 4.0).abs() < 0.15, "HDR display with headroom: None keeps raw ~4.0 without CPU roll-off: {hi_hdr:?}");
    assert!(hi_rolled[0] > 1.35 && hi_rolled[0] <= 1.43, "HDR display with headroom: Some(1.4286) rolls off once: {hi_rolled:?}");
    assert!(hi_sdr[0] <= 1.01, "SDR display tone-maps <= 1.0: {hi_sdr:?}");
    assert!((hi_work[0] - 4.0).abs() < 0.15, "working_output ignores display_target: {hi_work:?}");

    // plan_frame: HDR sequence yields FramePlan::Image with linear scRGB float > 1.0,
    // while plain Rec. 709 sequence stays on FramePlan::Layers (GPU fast path).
    let plan_hdr = plan::plan_frame(&p, seq_hi, Tick::ZERO, hdr_opts, plan::DeviceCaps::ALL, &map);
    match plan_hdr {
        plan::FramePlan::Image(img) => assert!(img.get(8, 8)[0] > 3.5, "plan_frame HDR image preserves highlights: {:?}", img.get(8, 8)),
        _ => panic!("expected FramePlan::Image for non-plain HDR sequence"),
    }
    let sdr_seq = p.new_sequence("sdr", SequenceSettings { width: 16, height: 16, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 0, None);
    let sdr_clip = add_solid_clip(&mut p, &mut map, "sdr-white", [255, 255, 255], ColorInfo::SRGB_FULL);
    place(&mut p, sdr_seq, 0, sdr_clip, 0, 24);
    let plan_sdr = plan::plan_frame(&p, sdr_seq, Tick::ZERO, hdr_opts, plan::DeviceCaps::ALL, &map);
    assert!(matches!(plan_sdr, plan::FramePlan::Layers { .. }), "plain Rec. 709 stays on GPU Layers fast path");
}

#[test]
fn render_item_for_display_preserves_hdr_and_wide_gamut_in_source_monitor() {
    use filmcraft_color::{ColorInfo, DisplayTarget, Primaries, Transfer, pq_inverse_eotf};

    let pq = ColorInfo { transfer: Transfer::Pq, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    let hlg = ColorInfo { transfer: Transfer::Hlg, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    let bt2020 = ColorInfo { transfer: Transfer::Bt709, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    let p3 = ColorInfo { transfer: Transfer::Srgb, primaries: Primaries::P3D65, ..ColorInfo::SRGB_FULL };
    let code = |nits: f32| (pq_inverse_eotf(nits / 10_000.0) * 255.0).round() as u8;

    let mut p = Project::new("src");
    let mut map = SourceMap::default();
    let pq_item = add_solid_clip(&mut p, &mut map, "pq812", [code(812.0); 3], pq);
    let hlg_item = add_solid_clip(&mut p, &mut map, "hlg75", [191, 191, 191], hlg);
    let wide_item = add_solid_clip(&mut p, &mut map, "green2020", [0, 255, 0], bt2020);
    let p3_item = add_solid_clip(&mut p, &mut map, "redp3", [255, 0, 0], p3);
    let target = DisplayTarget::HdrScRgb { headroom: None };
    let ref_white = filmcraft_color::REFERENCE_WHITE_NITS as f32;

    let pq_hdr = render_item_for_display(&p, pq_item, Tick::ZERO, 1.0, target, ref_white, &map).unwrap().get(8, 8);
    let pq_sdr = render_item(&p, pq_item, Tick::ZERO, 1.0, &map).unwrap().get(8, 8);
    let pq_sdr2 = render_item_for_display(&p, pq_item, Tick::ZERO, 1.0, DisplayTarget::Sdr, ref_white, &map).unwrap().get(8, 8);
    assert!((pq_hdr[0] - 4.0).abs() < 0.15, "Source Monitor HDR PQ keeps raw ~4.0 without CPU roll-off: {pq_hdr:?}");
    assert!(pq_sdr[0] <= 1.01, "render_item stays SDR: {pq_sdr:?}");
    assert_eq!(pq_sdr, pq_sdr2, "DisplayTarget::Sdr delegates identically to render_item");

    let hlg_hdr = render_item_for_display(&p, hlg_item, Tick::ZERO, 1.0, target, ref_white, &map).unwrap().get(8, 8);
    let hlg_sdr = render_item(&p, hlg_item, Tick::ZERO, 1.0, &map).unwrap().get(8, 8);
    assert!((hlg_hdr[0] - 1.0).abs() < 0.05 && hlg_hdr[0] > hlg_sdr[0] * 2.5, "HLG 75% HDR {hlg_hdr:?} vs SDR {hlg_sdr:?}");

    let (wide_img, wide_content) = render_item_for_display_classified(&p, wide_item, Tick::ZERO, 1.0, target, ref_white, &map).unwrap();
    let wide_hdr = wide_img.get(8, 8);
    assert_eq!(wide_content, filmcraft_color::DisplayContent::WideGamutSdr, "BT.2020 SDR must classify as WideGamutSdr");
    assert!(wide_hdr[0] < -0.1 && wide_hdr[1] > 1.0, "BT.2020 wide gamut negative scRGB preserved: {wide_hdr:?}");
    let (p3_img, p3_content) = render_item_for_display_classified(&p, p3_item, Tick::ZERO, 1.0, target, ref_white, &map).unwrap();
    let p3_hdr = p3_img.get(8, 8);
    assert_eq!(p3_content, filmcraft_color::DisplayContent::WideGamutSdr, "P3 D65 SDR must classify as WideGamutSdr");
    assert!(p3_hdr[0] > 1.1 && p3_hdr[1] < 0.0, "P3 D65 wide gamut negative scRGB preserved: {p3_hdr:?}");
}

#[test]
fn hdr_graphics_white_scales_graphics_and_color_mattes_only_in_hdr_sequences() {
    use filmcraft_color::{ColorPipeline, DisplayTarget, REFERENCE_WHITE_NITS, WorkingSpace};
    use filmcraft_project::graphic::new_shape_layer;

    let mut p = Project::new("gfx");
    let mut map = SourceMap::default();
    let rate = FrameRate::FPS_24;
    let white_matte_src = GeneratorSource::new(Generator::ColorMatte { color: [1.0, 1.0, 1.0, 1.0] }, 32, 32, rate, Tick(10 * TICKS_PER_SECOND));
    let matte_info = white_matte_src.info().clone();
    let matte_item = p.add_item(
        "white-matte",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(white_matte_src.generator.clone()),
            info: matte_info,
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
    map.0.insert(matte_item, Arc::new(white_matte_src) as SharedSource);

    let gfx_item = p.add_item("white-gfx", Label::Rose, ItemKind::Graphic { width: 32, height: 32, rate }, None);
    let make_seq = |p: &mut Project, working: WorkingSpace, item: ItemId, with_shape: bool, with_fx: bool| {
        let seq = p.new_sequence(
            "s",
            SequenceSettings { width: 32, height: 32, frame_rate: rate, color: ColorPipeline { working, ..ColorPipeline::REC709 }, ..Default::default() },
            1,
            0,
            None,
        );
        let clip_id = place(p, seq, 0, item, 0, 24);
        if with_shape {
            let mut shape = new_shape_layer(0, Vec2::new(16.0, 16.0), Vec2::new(32.0, 32.0), vec![]);
            shape.params.get_mut("fill_color").unwrap().value = ParamValue::Color([1.0, 1.0, 1.0, 1.0]);
            let (_, ti) = p.sequence_mut(seq).unwrap().find_item_mut(clip_id).unwrap();
            ti.effects.push(shape);
            if with_fx {
                ti.effects.push(filmcraft_project::find_effect("gaussian_blur").unwrap().instance());
            }
        }
        seq
    };

    let hdr_gfx = make_seq(&mut p, WorkingSpace::Rec2100Pq, gfx_item, true, false);
    let hdr_gfx_fx = make_seq(&mut p, WorkingSpace::Rec2100Pq, gfx_item, true, true);
    let sdr_gfx = make_seq(&mut p, WorkingSpace::Rec709, gfx_item, true, false);
    let hdr_matte = make_seq(&mut p, WorkingSpace::Rec2100Pq, matte_item, false, false);
    let sdr_matte = make_seq(&mut p, WorkingSpace::Rec709, matte_item, false, false);

    let want_scale = 300.0 / REFERENCE_WHITE_NITS as f32;
    let opts_300 = RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: None }, hdr_graphics_white_nits: 300.0, ..Default::default() };
    let opts_203 = RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: None }, ..Default::default() };

    // Graphic clip (both fast vector path and base_layer with standard effect) in HDR sequence
    // scales to 300/203, stays 1.0 at default 203, and stays 1.0 in SDR.
    let gfx_hdr_300 = render_sequence(&p, hdr_gfx, Tick::ZERO, opts_300, &map).get(16, 16);
    let gfx_hdr_fx_300 = render_sequence(&p, hdr_gfx_fx, Tick::ZERO, opts_300, &map).get(16, 16);
    let gfx_hdr_203 = render_sequence(&p, hdr_gfx, Tick::ZERO, opts_203, &map).get(16, 16);
    let gfx_sdr_300 = render_sequence(&p, sdr_gfx, Tick::ZERO, opts_300, &map).get(16, 16);
    assert!((gfx_hdr_300[0] - want_scale).abs() < 1e-3 && (gfx_hdr_300[3] - 1.0).abs() < 1e-6, "HDR graphic 300 nits: {gfx_hdr_300:?}");
    assert!((gfx_hdr_fx_300[0] - want_scale).abs() < 1e-3 && (gfx_hdr_fx_300[3] - 1.0).abs() < 1e-6, "HDR graphic+fx 300 nits: {gfx_hdr_fx_300:?}");
    assert!((gfx_hdr_203[0] - 1.0).abs() < 1e-3, "HDR graphic 203 nits: {gfx_hdr_203:?}");
    assert!((gfx_sdr_300[0] - 1.0).abs() < 1e-3, "SDR graphic ignores hdr_graphics_white_nits: {gfx_sdr_300:?}");

    // Color Matte in HDR sequence also scales to 300/203, and stays 1.0 in SDR.
    let matte_hdr_300 = render_sequence(&p, hdr_matte, Tick::ZERO, opts_300, &map).get(16, 16);
    let matte_hdr_203 = render_sequence(&p, hdr_matte, Tick::ZERO, opts_203, &map).get(16, 16);
    let matte_sdr_300 = render_sequence(&p, sdr_matte, Tick::ZERO, opts_300, &map).get(16, 16);
    assert!((matte_hdr_300[0] - want_scale).abs() < 1e-3 && (matte_hdr_300[3] - 1.0).abs() < 1e-6, "HDR matte 300 nits: {matte_hdr_300:?}");
    assert!((matte_hdr_203[0] - 1.0).abs() < 1e-3, "HDR matte 203 nits: {matte_hdr_203:?}");
    assert!((matte_sdr_300[0] - 1.0).abs() < 1e-3, "SDR matte ignores hdr_graphics_white_nits: {matte_sdr_300:?}");

    // Burned-in captions in an HDR sequence also scale with hdr_graphics_white_nits, and stay 1.0 in SDR.
    let add_caption_seq = |p: &mut Project, working: WorkingSpace| {
        let seq = p.new_sequence(
            "cap",
            SequenceSettings { width: 160, height: 90, frame_rate: rate, color: ColorPipeline { working, ..ColorPipeline::REC709 }, ..Default::default() },
            0,
            0,
            None,
        );
        let mut ct = filmcraft_project::CaptionTrack::new(filmcraft_project::TrackId(1), "Subtitle".into(), filmcraft_project::CaptionFormat::Subtitle);
        ct.style.background = true;
        ct.style.background_color = [255, 255, 255, 255];
        ct.style.color = [255, 255, 255, 255];
        ct.captions.push(filmcraft_project::Caption {
            id: filmcraft_project::ClipId(1),
            start: Tick::ZERO,
            duration: Tick(TICKS_PER_SECOND),
            text: "HDR".into(),
            speaker: None,
            cue_id: None,
            settings: String::new(),
        });
        p.sequence_mut(seq).unwrap().caption_tracks.push(ct);
        seq
    };
    let hdr_cap = add_caption_seq(&mut p, WorkingSpace::Rec2100Pq);
    let sdr_cap = add_caption_seq(&mut p, WorkingSpace::Rec709);
    let peak_r = |img: &Image| img.px.as_chunks::<4>().0.iter().map(|px| px[0]).fold(0.0f32, f32::max);
    let cap_hdr_300 = peak_r(&render_sequence(&p, hdr_cap, Tick::ZERO, RenderOptions { captions: true, ..opts_300 }, &map));
    let cap_hdr_203 = peak_r(&render_sequence(&p, hdr_cap, Tick::ZERO, RenderOptions { captions: true, ..opts_203 }, &map));
    let cap_sdr_300 = peak_r(&render_sequence(&p, sdr_cap, Tick::ZERO, RenderOptions { captions: true, ..opts_300 }, &map));
    assert!((cap_hdr_300 - want_scale).abs() < 1e-2, "HDR caption 300 nits should scale to {want_scale}, got {cap_hdr_300}");
    assert!((cap_hdr_203 - 1.0).abs() < 1e-2, "HDR caption 203 nits should stay 1.0, got {cap_hdr_203}");
    assert!((cap_sdr_300 - 1.0).abs() < 1e-2, "SDR caption ignores hdr_graphics_white_nits, got {cap_sdr_300}");
}

#[test]
fn hdr_captions_are_tone_mapped_for_sdr_display_and_rolled_off_for_hdr_display() {
    use filmcraft_color::{ColorPipeline, DisplayTarget, OutputTransform, REFERENCE_WHITE_NITS, WorkingSpace};

    let mut p = Project::new("cap-tm");
    let map = SourceMap::default();
    let rate = FrameRate::FPS_24;
    let make_cap_seq = |p: &mut Project, working: WorkingSpace, color: [u8; 4]| {
        let seq = p.new_sequence(
            "cap",
            SequenceSettings { width: 160, height: 90, frame_rate: rate, color: ColorPipeline { working, ..ColorPipeline::REC709 }, ..Default::default() },
            0,
            0,
            None,
        );
        let mut ct = filmcraft_project::CaptionTrack::new(filmcraft_project::TrackId(1), "Subtitle".into(), filmcraft_project::CaptionFormat::Subtitle);
        ct.style.background = true;
        ct.style.background_color = color;
        ct.style.color = color;
        ct.captions.push(filmcraft_project::Caption {
            id: filmcraft_project::ClipId(1),
            start: Tick::ZERO,
            duration: Tick(TICKS_PER_SECOND),
            text: "CAP".into(),
            speaker: None,
            cue_id: None,
            settings: String::new(),
        });
        p.sequence_mut(seq).unwrap().caption_tracks.push(ct);
        seq
    };

    let pq_white = make_cap_seq(&mut p, WorkingSpace::Rec2100Pq, [255, 255, 255, 255]);
    let hlg_white = make_cap_seq(&mut p, WorkingSpace::Rec2100Hlg, [255, 255, 255, 255]);
    let sdr_white = make_cap_seq(&mut p, WorkingSpace::Rec709, [255, 255, 255, 255]);
    let peak_pixel = |img: &Image| img.px.as_chunks::<4>().0.iter().copied().filter(|px| px[3] > 0.99).max_by(|a, b| a[0].total_cmp(&b[0])).unwrap();

    let scale_300 = 300.0 / REFERENCE_WHITE_NITS as f32;
    let pq_pipe = ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 };
    let hlg_pipe = ColorPipeline { working: WorkingSpace::Rec2100Hlg, ..ColorPipeline::REC709 };
    let expected_pq_sdr = OutputTransform::display(&pq_pipe).apply([scale_300; 3]);
    let expected_hlg_sdr = OutputTransform::display(&hlg_pipe).apply([scale_300; 3]);

    // DisplayTarget::Sdr must run captions through the sequence's SDR display tone map (<= 1.0),
    // NOT composite unmapped 300/203 ≈ 1.478 values after SDR tone mapping.
    let sdr_opts_300 = RenderOptions { captions: true, display_target: DisplayTarget::Sdr, hdr_graphics_white_nits: 300.0, ..Default::default() };
    let pq_sdr_px = peak_pixel(&render_sequence(&p, pq_white, Tick::ZERO, sdr_opts_300, &map));
    assert!(pq_sdr_px[0] <= 1.0 && (pq_sdr_px[0] - expected_pq_sdr[0]).abs() < 1e-2, "PQ SDR caption {pq_sdr_px:?} vs expected {expected_pq_sdr:?}");
    let hlg_sdr_px = peak_pixel(&render_sequence(&p, hlg_white, Tick::ZERO, sdr_opts_300, &map));
    assert!(hlg_sdr_px[0] <= 1.0 && (hlg_sdr_px[0] - expected_hlg_sdr[0]).abs() < 1e-2, "HLG SDR caption {hlg_sdr_px:?} vs expected {expected_hlg_sdr:?}");

    // Plain SDR sequence stays untouched at 1.0.
    let sdr_px = peak_pixel(&render_sequence(&p, sdr_white, Tick::ZERO, sdr_opts_300, &map));
    assert!((sdr_px[0] - 1.0).abs() < 1e-3, "SDR sequence caption must stay 1.0: {sdr_px:?}");

    // HDR display with explicit headroom still rolls off captions after compositing.
    let rolled_opts =
        RenderOptions { captions: true, display_target: DisplayTarget::HdrScRgb { headroom: Some(1.2) }, hdr_graphics_white_nits: 300.0, ..Default::default() };
    let rolled_px = peak_pixel(&render_sequence(&p, pq_white, Tick::ZERO, rolled_opts, &map));
    let expected_rolled = filmcraft_color::roll_off_hdr([scale_300; 3], 1.2);
    assert!(
        rolled_px[0] > 1.0 && rolled_px[0] <= 1.2 && (rolled_px[0] - expected_rolled[0]).abs() < 1e-2,
        "HDR rolled caption {rolled_px:?} vs expected {expected_rolled:?}"
    );
}

#[test]
fn hdr_graphic_converts_srgb_primaries_to_working_space_matching_color_matte() {
    use filmcraft_color::{ColorPipeline, DisplayTarget, REFERENCE_WHITE_NITS, WorkingSpace};
    use filmcraft_project::graphic::new_shape_layer;

    let rate = FrameRate::FPS_24;
    for working in [WorkingSpace::Rec2100Pq, WorkingSpace::Rec2100Hlg] {
        for color in [[1.0f32, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]] {
            let mut p = Project::new("primaries");
            let mut map = SourceMap::default();
            let matte_src = GeneratorSource::new(Generator::ColorMatte { color }, 32, 32, rate, Tick(10 * TICKS_PER_SECOND));
            let matte_info = matte_src.info().clone();
            let matte_item = p.add_item(
                "matte",
                Label::Iris,
                ItemKind::Media(Box::new(MediaClip {
                    media: MediaRef::Generator(matte_src.generator.clone()),
                    info: matte_info,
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
            map.0.insert(matte_item, Arc::new(matte_src) as SharedSource);

            let gfx_item = p.add_item("gfx", Label::Rose, ItemKind::Graphic { width: 32, height: 32, rate }, None);
            let make_seq = |p: &mut Project, item: ItemId, with_shape: bool, with_fx: bool| {
                let seq = p.new_sequence(
                    "s",
                    SequenceSettings {
                        width: 32,
                        height: 32,
                        frame_rate: rate,
                        color: ColorPipeline { working, ..ColorPipeline::REC709 },
                        ..Default::default()
                    },
                    1,
                    0,
                    None,
                );
                let clip_id = place(p, seq, 0, item, 0, 24);
                if with_shape {
                    let mut shape = new_shape_layer(0, Vec2::new(16.0, 16.0), Vec2::new(32.0, 32.0), vec![]);
                    shape.params.get_mut("fill_color").unwrap().value = ParamValue::Color(color);
                    let (_, ti) = p.sequence_mut(seq).unwrap().find_item_mut(clip_id).unwrap();
                    ti.effects.push(shape);
                    if with_fx {
                        ti.effects.push(filmcraft_project::find_effect("gaussian_blur").unwrap().instance());
                    }
                }
                seq
            };

            let seq_matte = make_seq(&mut p, matte_item, false, false);
            let seq_gfx = make_seq(&mut p, gfx_item, true, false);
            let seq_gfx_fx = make_seq(&mut p, gfx_item, true, true);

            let scale = 300.0 / REFERENCE_WHITE_NITS as f32;
            let modes = [
                ("working", RenderOptions { working_output: true, hdr_graphics_white_nits: 300.0, ..Default::default() }),
                (
                    "hdr_scrgb",
                    RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: None }, hdr_graphics_white_nits: 300.0, ..Default::default() },
                ),
                ("sdr", RenderOptions { display_target: DisplayTarget::Sdr, hdr_graphics_white_nits: 300.0, ..Default::default() }),
            ];

            for (label, opts) in modes {
                let matte_px = render_sequence(&p, seq_matte, Tick::ZERO, opts, &map).get(16, 16);
                let gfx_px = render_sequence(&p, seq_gfx, Tick::ZERO, opts, &map).get(16, 16);
                let gfx_fx_px = render_sequence(&p, seq_gfx_fx, Tick::ZERO, opts, &map).get(16, 16);
                for ch in 0..4 {
                    assert!((gfx_px[ch] - matte_px[ch]).abs() < 2e-3, "{working:?} {color:?} {label} fast-path ch{ch}: gfx={gfx_px:?} != matte={matte_px:?}");
                    assert!(
                        (gfx_fx_px[ch] - matte_px[ch]).abs() < 2e-3,
                        "{working:?} {color:?} {label} base_layer ch{ch}: gfx_fx={gfx_fx_px:?} != matte={matte_px:?}"
                    );
                }
                if label == "hdr_scrgb" {
                    // In linear scRGB (BT.709 primaries), sRGB pure red/green roundtrips back to exact
                    // BT.709 primary scaled by 300/203, with zero negative wide-gamut overshoot.
                    for ch in 0..3 {
                        let expected = color[ch] * scale;
                        assert!((gfx_px[ch] - expected).abs() < 2e-3, "{working:?} {color:?} hdr_scrgb ch{ch}: got {gfx_px:?}, expected {expected}");
                    }
                }
            }
        }
    }
}

#[test]
fn render_item_for_display_classified_follows_decoded_proxy_color_space() {
    use filmcraft_color::{ColorInfo, DisplayContent, DisplayTarget, Primaries, REFERENCE_WHITE_NITS, Transfer, pq_inverse_eotf};

    let pq = ColorInfo { transfer: Transfer::Pq, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    let p3 = ColorInfo { transfer: Transfer::Srgb, primaries: Primaries::P3D65, ..ColorInfo::SRGB_FULL };
    let code = |nits: f32| (pq_inverse_eotf(nits / 10_000.0) * 255.0).round() as u8;

    let mut p = Project::new("proxy-color-classify");
    let mut sdr_map = SourceMap::default();
    let master = add_solid_clip(&mut p, &mut sdr_map, "rec709-master", [255, 255, 255], ColorInfo::SRGB_FULL);

    // Simulate a PQ proxy frame served for a Rec. 709 master with no Interpret Footage override.
    let mut pq_tmp = SourceMap::default();
    let pq_proxy = add_solid_clip(&mut p, &mut pq_tmp, "pq-proxy", [code(812.0); 3], pq);
    let mut pq_map = SourceMap::default();
    pq_map.0.insert(master, pq_tmp.0.remove(&pq_proxy).unwrap());

    // Simulate a Display P3 wide-gamut SDR proxy frame served for a Rec. 709 master.
    let mut p3_tmp = SourceMap::default();
    let p3_proxy = add_solid_clip(&mut p, &mut p3_tmp, "p3-proxy", [255, 0, 0], p3);
    let mut p3_map = SourceMap::default();
    p3_map.0.insert(master, p3_tmp.0.remove(&p3_proxy).unwrap());

    let target = DisplayTarget::HdrScRgb { headroom: None };
    let ref_white = REFERENCE_WHITE_NITS as f32;
    let (pq_img, pq_content) = render_item_for_display_classified(&p, master, Tick::ZERO, 1.0, target, ref_white, &pq_map).unwrap();
    assert_eq!(pq_content, DisplayContent::Hdr, "decoded PQ proxy frame must classify as Hdr even when master metadata is Rec. 709");
    assert!(pq_img.get(8, 8)[0] > 3.5, "PQ 812-nit proxy highlights must survive decode: {:?}", pq_img.get(8, 8));

    let (p3_img, p3_content) = render_item_for_display_classified(&p, master, Tick::ZERO, 1.0, target, ref_white, &p3_map).unwrap();
    assert_eq!(p3_content, DisplayContent::WideGamutSdr, "decoded P3 proxy frame must classify as WideGamutSdr");
    assert!(p3_img.get(8, 8)[0] > 1.1 && p3_img.get(8, 8)[1] < 0.0, "P3 proxy wide primaries must survive decode: {:?}", p3_img.get(8, 8));

    // Genuine Rec. 709 frame classifies as ordinary SDR (`DisplayContent::Sdr`).
    let (_, sdr_content) = render_item_for_display_classified(&p, master, Tick::ZERO, 1.0, target, ref_white, &sdr_map).unwrap();
    assert_eq!(sdr_content, DisplayContent::Sdr, "decoded Rec. 709 frame must classify as Sdr");
}
