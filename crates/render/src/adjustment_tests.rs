//! Adjustment layers (M5.6): effects apply to the composite of every track below, opacity and
//! blend mode mix the adjusted picture over the original, Motion and masks restrict the region,
//! and nesting scopes them to their own sequence.

use super::*;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{ClipId, Label, Mask, MaskPath, MediaClip, MediaRef, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const R: FrameRate = FrameRate::FPS_24;

struct Scene {
    p: Project,
    seq: ItemId,
    map: SourceMap,
}

fn media(p: &mut Project, map: &mut SourceMap, g: GeneratorSource) -> ItemId {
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
}

fn matte(p: &mut Project, map: &mut SourceMap, c: [f32; 4]) -> ItemId {
    media(p, map, GeneratorSource::new(Generator::ColorMatte { color: c }, 320, 180, R, Tick(10 * TICKS_PER_SECOND)))
}

fn place(p: &mut Project, seq: ItemId, track: usize, item: ItemId) -> ClipId {
    let ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, R.tick_of(48)), R).unwrap();
    let id = ti.id;
    let mut ti = ti;
    ti.scale_to_frame = true;
    let s = p.sequence_mut(seq).unwrap();
    s.video_tracks[track].items.push(ti);
    s.video_tracks[track].sort();
    id
}

fn adjustment(p: &mut Project, seq: ItemId, track: usize) -> ClipId {
    let a = p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: R, duration: R.tick_of(48) }, None);
    place(p, seq, track, a)
}

fn scene(tracks: usize) -> Scene {
    let mut p = Project::new("adj");
    let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: R, ..Default::default() }, tracks, 0, None);
    Scene { p, seq, map: SourceMap::default() }
}

fn clip(s: &mut Scene, c: ClipId) -> &mut TrackItem {
    s.p.sequence_mut(s.seq).unwrap().find_item_mut(c).unwrap().1
}

fn fx(s: &mut Scene, c: ClipId, id: &str) {
    let e = find_effect(id).unwrap().instance();
    let it = clip(s, c);
    let pos = it.effects.iter().position(|e| e.def().is_some_and(|d| d.intrinsic)).unwrap_or(it.effects.len());
    it.effects.insert(pos, e);
}

fn render(s: &Scene) -> Image {
    render_sequence(&s.p, s.seq, R.tick_of(12), RenderOptions::default(), &s.map)
}

fn near(a: [f32; 4], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() < tol)
}

#[test]
fn applies_to_everything_below_but_not_above() {
    let mut s = scene(3);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    let blue = matte(&mut s.p, &mut s.map, [0.0, 0.0, 1.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    let img = render(&s);
    assert!(near(img.get(160, 90), [0.0, 1.0, 1.0], 1e-4), "red inverted to cyan: {:?}", img.get(160, 90));
    // a small blue layer above the adjustment layer is untouched
    let top = place(&mut s.p, s.seq, 2, blue);
    clip(&mut s, top).effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(25.0);
    let img = render(&s);
    assert!(near(img.get(160, 90), [0.0, 0.0, 1.0], 1e-4), "{:?}", img.get(160, 90));
    assert!(near(img.get(10, 10), [0.0, 1.0, 1.0], 1e-4));
}

#[test]
fn opacity_and_blend_mode_mix_over_the_original() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    clip(&mut s, adj).effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(25.0);
    let c = render(&s).get(100, 100);
    assert!(near(c, [0.75, 0.25, 0.25], 1e-3), "{c:?}");
    // Multiply: red × cyan = black at 100 %
    let op = clip(&mut s, adj).effect_mut("opacity").unwrap();
    op.params.get_mut("opacity").unwrap().value = ParamValue::Float(100.0);
    op.params.get_mut("blend").unwrap().value =
        ParamValue::Choice(filmcraft_project::effect::BLEND_MODES.iter().position(|b| *b == "Multiply").unwrap() as u32);
    let c = render(&s).get(100, 100);
    assert!(near(c, [0.0, 0.0, 0.0], 1e-3), "{c:?}");
}

#[test]
fn motion_and_masks_restrict_the_region() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    // Motion: scaled to 50 % around the centre → only the middle is inverted
    clip(&mut s, adj).effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(50.0);
    let img = render(&s);
    assert!(near(img.get(160, 90), [0.0, 1.0, 1.0], 1e-4), "{:?}", img.get(160, 90));
    assert!(near(img.get(10, 10), [1.0, 0.0, 0.0], 1e-4), "{:?}", img.get(10, 10));
    clip(&mut s, adj).effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(100.0);
    // a mask on the adjustment layer's effect (sequence pixels): left half
    let inv = clip(&mut s, adj).effects.iter_mut().find(|e| e.effect == "invert").unwrap();
    let mut m = Mask::new("m", MaskPath::rect(0.0, 0.0, 160.0, 180.0));
    m.feather.value = ParamValue::Float(0.0);
    inv.masks.push(m);
    let img = render(&s);
    assert!(near(img.get(40, 90), [0.0, 1.0, 1.0], 1e-4));
    assert!(near(img.get(280, 90), [1.0, 0.0, 0.0], 1e-4));
    // the same at half resolution (mask in sequence pixels scales with the output)
    let half = render_sequence(&s.p, s.seq, R.tick_of(12), RenderOptions { scale: 0.5, ..Default::default() }, &s.map);
    assert!(near(half.get(20, 45), [0.0, 1.0, 1.0], 1e-4));
    assert!(near(half.get(140, 45), [1.0, 0.0, 0.0], 1e-4));
    // an opacity mask on the adjustment layer: right half only (with the effect mask → nothing)
    let op = clip(&mut s, adj).effect_mut("opacity").unwrap();
    let mut m = Mask::new("o", MaskPath::rect(160.0, 0.0, 320.0, 180.0));
    m.feather.value = ParamValue::Float(0.0);
    op.masks.push(m);
    let img = render(&s);
    assert!(near(img.get(40, 90), [1.0, 0.0, 0.0], 1e-4), "{:?}", img.get(40, 90));
    assert!(near(img.get(280, 90), [1.0, 0.0, 0.0], 1e-4));
}

#[test]
fn a_transform_replaces_the_picture_below() {
    // Premiere: Transform on an adjustment layer moves the composite below; it is not a copy
    // drawn over the untouched original (#1524).
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "transform");
    let tf = clip(&mut s, adj).effects.iter_mut().find(|e| e.effect == "transform").unwrap();
    tf.params.get_mut("scale_height").unwrap().value = ParamValue::Float(50.0);
    let img = render(&s);
    assert!(near(img.get(160, 90), [1.0, 0.0, 0.0], 1e-4), "{:?}", img.get(160, 90));
    assert_eq!(img.get(10, 10), [0.0; 4], "the original is gone outside the scaled picture");
    // at 50 % opacity: half the original, half the (empty) transformed picture
    clip(&mut s, adj).effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0);
    let c = render(&s).get(10, 10);
    assert!((c[0] - 0.5).abs() < 1e-3 && (c[3] - 0.5).abs() < 1e-3, "{c:?}");
}

#[test]
fn nested_adjustment_layers_stay_in_their_sequence() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
    // inner sequence: red + adjustment (invert) → cyan
    let inner = s.p.new_sequence("inner", SequenceSettings { width: 320, height: 180, frame_rate: R, ..Default::default() }, 2, 0, None);
    place(&mut s.p, inner, 0, red);
    let a = s.p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: R, duration: R.tick_of(48) }, None);
    let ac = place(&mut s.p, inner, 1, a);
    {
        let it = s.p.sequence_mut(inner).unwrap().find_item_mut(ac).unwrap().1;
        it.effects.insert(0, find_effect("invert").unwrap().instance());
    }
    // outer: ocean on V1, the nested sequence (scaled to 50 %) on V2
    place(&mut s.p, s.seq, 0, ocean);
    let nest = place(&mut s.p, s.seq, 1, inner);
    clip(&mut s, nest).effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(50.0);
    let img = render(&s);
    assert!(near(img.get(160, 90), [0.0, 1.0, 1.0], 1e-4), "inner adjusted: {:?}", img.get(160, 90));
    // the outer V1 (outside the nest) is untouched
    let plain = {
        let mut p2 = s.p.clone();
        p2.sequence_mut(s.seq).unwrap().video_tracks[1].items.clear();
        render_sequence(&p2, s.seq, R.tick_of(12), RenderOptions::default(), &s.map)
    };
    assert_eq!(img.get(5, 5), plain.get(5, 5));
}

#[test]
fn transform_shutter_on_an_adjustment_layer_spans_one_sequence_frame() {
    // A 60 fps sequence: at 360° the shutter is one 60 fps frame, so the frames just outside
    // the move stay sharp (they were blurred with a 24 fps shutter, #1088).
    use filmcraft_project::{Interpolation, Keyframe};
    let r60 = FrameRate::FPS_60;
    let mut s = scene(2);
    s.p.sequence_mut(s.seq).unwrap().settings.frame_rate = r60;
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    let below = place(&mut s.p, s.seq, 0, red);
    clip(&mut s, below).effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value = ParamValue::Float(25.0);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "transform");
    let key = |sec: f64, x: f64| {
        let mut k = Keyframe::new(Tick::from_seconds_f64(sec), ParamValue::Vec2(filmcraft_geom::Vec2::new(x, 90.0)));
        k.interp = Interpolation::Linear;
        k
    };
    let e = clip(&mut s, adj).effect_mut("transform").unwrap();
    e.params.get_mut("shutter_angle").unwrap().value = ParamValue::Float(360.0);
    e.params.get_mut("position").unwrap().keyframes = vec![key(0.5, 160.0), key(1.0, 260.0)];
    let mut diff = |frame: i64| {
        let mut at = |shutter: bool| {
            clip(&mut s, adj).effect_mut("transform").unwrap().params.get_mut("shutter_override").unwrap().value = ParamValue::Bool(shutter);
            render_sequence(&s.p, s.seq, r60.tick_of(frame), RenderOptions::default(), &s.map)
        };
        let (sharp, blurred) = (at(false), at(true));
        sharp.px.iter().zip(&blurred.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max)
    };
    assert!(diff(29) < 1e-4, "frame before the move is blurred");
    assert!(diff(61) < 1e-4, "frame after the move is blurred");
    assert!(diff(45) > 1e-2, "moving frame is sharp");
}

fn dissolve(s: &mut Scene, track: usize, from: Option<ClipId>, to: Option<ClipId>, start: i64) {
    let tr = filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(900 + start as u64),
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: R.tick_of(start),
        duration: R.tick_of(12),
        from,
        to,
        align: Default::default(),
        reverse: false,
    };
    s.p.sequence_mut(s.seq).unwrap().video_tracks[track].transitions.push(tr);
}

fn at(s: &Scene, frame: i64) -> [f32; 4] {
    render_sequence(&s.p, s.seq, R.tick_of(frame), RenderOptions::default(), &s.map).get(160, 90)
}

/// A dissolve at the start of an adjustment layer (Cmd+D) fades its effects in, and one at its
/// end fades them out, instead of leaving them off for the transition and cutting in after it.
#[test]
fn a_dissolve_fades_the_adjustment_layers_effects_in_and_out() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    dissolve(&mut s, 1, None, Some(adj), 0);
    dissolve(&mut s, 1, Some(adj), None, 36);
    // fade in over frames 0..12: red → halfway → cyan
    assert!(near(at(&s, 0), [1.0, 0.0, 0.0], 1e-3), "{:?}", at(&s, 0));
    assert!(near(at(&s, 3), [0.75, 0.25, 0.25], 1e-3), "a quarter in: {:?}", at(&s, 3));
    assert!(near(at(&s, 6), [0.5, 0.5, 0.5], 1e-3), "halfway in: {:?}", at(&s, 6));
    assert!(near(at(&s, 24), [0.0, 1.0, 1.0], 1e-3), "{:?}", at(&s, 24));
    // fade out over frames 36..48
    assert!(near(at(&s, 42), [0.5, 0.5, 0.5], 1e-3), "halfway out: {:?}", at(&s, 42));
    assert!(near(at(&s, 45), [0.75, 0.25, 0.25], 1e-3), "three quarters out: {:?}", at(&s, 45));
}

/// The layer's own opacity and blend mode still count during the fade.
#[test]
fn a_dissolve_on_an_adjustment_layer_keeps_its_opacity_and_blend_mode() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    clip(&mut s, adj).effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0);
    dissolve(&mut s, 1, None, Some(adj), 0);
    // halfway through the fade, at 50 % opacity: a quarter of the way to cyan
    assert!(near(at(&s, 6), [0.75, 0.25, 0.25], 1e-3), "{:?}", at(&s, 6));
    // Multiply (red × cyan = black) fades from red to black
    let op = clip(&mut s, adj).effect_mut("opacity").unwrap();
    op.params.get_mut("opacity").unwrap().value = ParamValue::Float(100.0);
    op.params.get_mut("blend").unwrap().value =
        ParamValue::Choice(filmcraft_project::effect::BLEND_MODES.iter().position(|b| *b == "Multiply").unwrap() as u32);
    assert!(near(at(&s, 6), [0.5, 0.0, 0.0], 1e-3), "{:?}", at(&s, 6));
    assert!(near(at(&s, 24), [0.0, 0.0, 0.0], 1e-3), "{:?}", at(&s, 24));
}

/// A frame where a transition touches an adjustment layer is composited on the CPU, which knows
/// how to fade one; the layered (GPU) plan does not.
#[test]
fn a_transition_with_an_adjustment_layer_is_not_planned_as_layers() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    let blue = matte(&mut s.p, &mut s.map, [0.0, 0.0, 1.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    // V2: a blue clip from 0 to 24, then an adjustment layer from 24, a dissolve centred on the cut
    let b = place(&mut s.p, s.seq, 1, blue);
    clip(&mut s, b).duration = R.tick_of(24);
    let a = s.p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: R, duration: R.tick_of(48) }, None);
    let mut ti = s.p.make_track_item(a, TrackKind::Video, R.tick_of(24), TimeRange::new(Tick::ZERO, R.tick_of(24)), R).unwrap();
    ti.effects.insert(0, find_effect("invert").unwrap().instance());
    let ac = ti.id;
    s.p.sequence_mut(s.seq).unwrap().video_tracks[1].items.push(ti);
    dissolve(&mut s, 1, Some(b), Some(ac), 18);
    let q = s.p.sequence(s.seq).unwrap();
    // frame 20 is still on the blue clip, but the dissolve into the adjustment layer shows
    assert!(!crate::plan::layered_at(&s.p, q, R.tick_of(20), 1.0, crate::plan::DeviceCaps::ALL));
    // halfway (frame 24): half blue, half the inverted red (cyan)
    assert!(near(at(&s, 24), [0.0, 0.5, 1.0], 1e-3), "{:?}", at(&s, 24));
}

/// The picture's bounds (in sequence pixels) and the share of the frame it covers.
fn coverage(img: &Image, scale: f32) -> ([f32; 4], f32) {
    let (mut b, mut sum) = ([f32::MAX, f32::MAX, f32::MIN, f32::MIN], 0.0);
    for y in 0..img.h {
        for x in 0..img.w {
            let a = img.get(x, y)[3];
            sum += a;
            if a > 0.5 {
                let (sx, sy) = (x as f32 / scale, y as f32 / scale);
                b = [b[0].min(sx), b[1].min(sy), b[2].max(sx), b[3].max(sy)];
            }
        }
    }
    (b, sum / (img.w * img.h) as f32)
}

/// Basic 3D's Distance to Image is in sequence pixels: zooming the Program monitor out (a lower
/// render scale) shrinks the picture, it does not push the plane further away (#1920).
#[test]
fn basic_3d_keeps_its_perspective_at_every_render_scale() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "basic_3d");
    let b3 = clip(&mut s, adj).effects.iter_mut().find(|e| e.effect == "basic_3d").unwrap();
    for (id, v) in [("swivel", -12.0), ("tilt", -15.0), ("distance", 15.0)] {
        b3.params.get_mut(id).unwrap().value = ParamValue::Float(v);
    }
    let at = |scale: f32| coverage(&render_sequence(&s.p, s.seq, R.tick_of(12), RenderOptions { scale, ..Default::default() }, &s.map), scale);
    let (full, full_cov) = at(1.0);
    assert!(full_cov < 0.9, "the plane is turned and moved away: {full_cov}");
    for scale in [0.5, 0.25] {
        let (b, cov) = at(scale);
        assert!((cov - full_cov).abs() < 0.02, "at {scale}: covers {cov}, {full_cov} at full resolution");
        for k in 0..4 {
            assert!((b[k] - full[k]).abs() < 6.0, "at {scale}: bounds {b:?}, {full:?} at full resolution");
        }
    }
}

#[test]
fn a_burn_in_on_an_adjustment_layer_honours_its_time_format() {
    let render_with = |format: u32| {
        let mut s = scene(2);
        let black = matte(&mut s.p, &mut s.map, [0.0, 0.0, 0.0, 1.0]);
        place(&mut s.p, s.seq, 0, black);
        let adj = adjustment(&mut s.p, s.seq, 1);
        fx(&mut s, adj, "metadata_burnin");
        clip(&mut s, adj).effect_mut("metadata_burnin").unwrap().params.get_mut("time_format").unwrap().value = ParamValue::Choice(format);
        render(&s).px
    };
    let timecode = render_with(0);
    assert!(timecode.iter().any(|v| *v > 0.5), "the burn-in draws text");
    assert_ne!(render_with(3), timecode, "Frames is not the timecode");
    assert_ne!(render_with(1), timecode, "Feet + Frames is not the timecode");
    assert_ne!(render_with(1), render_with(3));
}

#[test]
fn media_time_counts_frames_at_the_source_rate() {
    use crate::vfx::FxEnv;
    // a 30 fps clip in a 24 fps sequence: one second in is source frame 30 (1+14), not 24
    let mut s = scene(1);
    let m =
        media(&mut s.p, &mut s.map, GeneratorSource::new(Generator::ColorMatte { color: [0.0; 4] }, 320, 180, FrameRate::FPS_30, Tick(10 * TICKS_PER_SECOND)));
    let c = place(&mut s.p, s.seq, 0, m);
    let seq = s.p.sequence(s.seq).unwrap();
    let item = seq.find_item(c).unwrap().1;
    let env = crate::vfx::ItemEnv {
        project: &s.p,
        seq,
        item,
        t: Tick(TICKS_PER_SECOND),
        opts: RenderOptions::default(),
        sources: &s.map,
        want: 1.0,
        layer_size: (320, 180),
        layer_to_output: Affine::IDENTITY,
        tc: "",
        sphere: None,
    };
    assert_eq!(env.media_time(TimeDisplay::Frames).as_deref(), Some("30"));
    assert_eq!(env.media_time(TimeDisplay::Feet35).as_deref(), Some("1+14"));
    // the sequence time still counts the sequence's frames
    assert_eq!(env.sequence_time(TimeDisplay::Frames).as_deref(), Some("24"));
}

/// An adjustment layer's "media" is the timeline picture, so a Media-source
/// burn-in with a film format (Frames, Feet + Frames) must still honour that
/// format now that the layer carries an environment: media time is sequence
/// time, formatted as asked, exactly as the layer showed before any
/// environment existed.
#[test]
fn burnin_media_time_on_an_adjustment_layer_honours_the_format() {
    let render_burnin = |source: u32, format: u32| {
        let mut s = scene(2);
        let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
        place(&mut s.p, s.seq, 0, red);
        let adj = adjustment(&mut s.p, s.seq, 1);
        fx(&mut s, adj, "metadata_burnin");
        clip(&mut s, adj).effect_mut("metadata_burnin").unwrap().params.get_mut("source").unwrap().value = ParamValue::Choice(source);
        clip(&mut s, adj).effect_mut("metadata_burnin").unwrap().params.get_mut("time_format").unwrap().value = ParamValue::Choice(format);
        render(&s).px
    };
    let (media_frames, media_tc) = (render_burnin(1, 3), render_burnin(1, 0));
    assert_ne!(media_frames, media_tc, "Frames-formatted media time shows the frame count, not a timecode");
    assert_eq!(media_frames, render_burnin(0, 3), "for the timeline picture the two sources are the same time");
    assert_ne!(render_burnin(1, 1), media_tc, "and Feet + Frames is neither");
}

/// Sphere Reframe's Resolution choices name pixels of the SEQUENCE, so the
/// letterbox an adjustment layer cuts must be the same shape at preview scale as
/// at export: an earlier version measured the frame against the scaled canvas,
/// and the half-size preview silently reframed the shot.
#[test]
fn reframe_on_an_adjustment_layer_frames_in_sequence_pixels() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let a = s.p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 2560, height: 1440, rate: R, duration: R.tick_of(48) }, None);
    let adj = place(&mut s.p, s.seq, 1, a);
    fx(&mut s, adj, "vr_insta360_reframe");
    // The 2538x1080 choice: 11 sequence pixels of pillarbox at each side of a
    // 2560-wide sequence.
    clip(&mut s, adj).effect_mut("vr_insta360_reframe").unwrap().params.get_mut("resolution").unwrap().value = ParamValue::Choice(3);
    s.p.sequence_mut(s.seq).unwrap().settings.width = 2560;
    s.p.sequence_mut(s.seq).unwrap().settings.height = 1440;
    let t = R.tick_of(12);
    let full = render_sequence(&s.p, s.seq, t, RenderOptions { scale: 1.0, ..Default::default() }, &s.map);
    let half = render_sequence(&s.p, s.seq, t, RenderOptions { scale: 0.5, ..Default::default() }, &s.map);
    let is_red = |img: &Image, x: usize, y: usize| img.get(x, y)[0] > 0.5;
    // Inside the view both renders show the red picture; in the pillarbox strip
    // (the first 5 canvas pixels at half size) both show black.
    assert!(
        !is_red(&full, 2, 720) && !is_red(&half, 2, 360),
        "the strip beside the 2538-px view stays letterboxed at every scale: full {:?} half {:?}",
        full.get(2, 720),
        half.get(2, 360)
    );
    assert!(is_red(&full, 1280, 720) && is_red(&half, 640, 360), "the letterbox centre carries the picture at every scale");
}

fn set(s: &mut Scene, c: ClipId, effect: &str, param: &str, v: ParamValue) {
    clip(s, c).effect_mut(effect).unwrap().params.get_mut(param).unwrap().value = v;
}

/// A Sphere Reframe projects the sphere **as the effects before it left it**: the canvas growth
/// happens at the re-cut's own turn in the stack, so an earlier VR Rotate Sphere moves the
/// content the window samples. Measuring the window against a picture captured before the whole
/// stack silently erased every effect that ran first.
#[test]
fn reframe_projects_the_effects_before_it() {
    let build = |rotate_first: bool| {
        let mut s = scene(2);
        let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
        place(&mut s.p, s.seq, 0, red);
        let ocean = media(&mut s.p, &mut s.map, GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 320, 160, R, Tick(10 * TICKS_PER_SECOND)));
        let c = place(&mut s.p, s.seq, 1, ocean);
        clip(&mut s, c).scale_to_frame = false;
        if rotate_first {
            fx(&mut s, c, "vr_rotate_sphere");
            set(&mut s, c, "vr_rotate_sphere", "pan", ParamValue::Float(90.0));
        }
        fx(&mut s, c, "vr_insta360_reframe");
        render(&s)
    };
    let turned = build(true);
    let plain = build(false);
    // a quarter turn moves the view to content a world away: if the re-cut sampled the raw
    // source instead of the rotated sphere, the two renders would be identical.
    assert!(max_diff(&turned, &plain) > 0.05, "panning the sphere before the re-cut did not move what the window shows");
}

/// Switching Sphere Reframe off must move nothing: the canvas growth belongs to the effect, so a
/// disabled re-cut leaves the layer — and the effects around it — exactly as they were.
#[test]
fn a_disabled_reframe_does_not_grow_the_canvas() {
    let build = |with_disabled: bool| {
        let mut s = scene(2);
        let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
        place(&mut s.p, s.seq, 0, red);
        let ocean = media(&mut s.p, &mut s.map, GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 320, 160, R, Tick(10 * TICKS_PER_SECOND)));
        let c = place(&mut s.p, s.seq, 1, ocean);
        clip(&mut s, c).scale_to_frame = false;
        fx(&mut s, c, "vr_rotate_sphere");
        set(&mut s, c, "vr_rotate_sphere", "pan", ParamValue::Float(90.0));
        if with_disabled {
            fx(&mut s, c, "vr_insta360_reframe");
            clip(&mut s, c).effect_mut("vr_insta360_reframe").unwrap().enabled = false;
        }
        render(&s)
    };
    assert_eq!(build(false).px, build(true).px, "a disabled re-cut changed the picture");
}

/// Opacity masks are authored in the clip's layer pixels and travel with its picture — on a
/// grown layer too: the coverage must be computed at the sphere's size and carried to the canvas
/// through the placement the re-cut folded in, where the plain path reaches the same picture by
/// masking the layer and then transforming it with Motion.
#[test]
fn opacity_masks_travel_with_a_reframed_layer() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let green =
        media(&mut s.p, &mut s.map, GeneratorSource::new(Generator::ColorMatte { color: [0.0, 1.0, 0.0, 1.0] }, 320, 160, R, Tick(10 * TICKS_PER_SECOND)));
    let c = place(&mut s.p, s.seq, 1, green);
    clip(&mut s, c).scale_to_frame = false; // centred: the sphere's row r is canvas row r + 10
    fx(&mut s, c, "vr_insta360_reframe");
    let op = clip(&mut s, c).effect_mut("opacity").unwrap();
    let mut m = Mask::new("o", MaskPath::rect(0.0, 0.0, 320.0, 80.0));
    m.feather.value = ParamValue::Float(0.0);
    op.masks.push(m);
    let img = render(&s);
    let green_at = |x: usize, y: usize| {
        let p = img.get(x, y);
        p[3] > 0.99 && p[1] > 0.5
    };
    // canvas row 85 = sphere row 75, inside the mask → the reframed picture; in canvas
    // coordinates (the old bug) the mask stopped at row 80 and the red underneath showed.
    assert!(green_at(160, 85), "row 85 must carry the picture (sphere row 75, masked in): {:?}", img.get(160, 85));
    // past the mask, the picture is transparent either way — anchored for contrast
    assert!(!green_at(160, 120), "row 120 (sphere row 110) is outside the mask: {:?}", img.get(160, 120));
}

/// A Sphere Reframe's Resolution choice names a window measured in **sequence** pixels, so it
/// can be larger than the rectangle the clip's own placement covers: a 320 x 160 equirect at its
/// default centred position in a 320 x 180 sequence leaves output rows 0..10 and 170..180 outside
/// the source layer even though they fall inside the reframed 1080P 16 : 9 window (which
/// aspect-fits to the whole frame). The working image is grown to an output-sized canvas for such
/// effects, so the layer, not a lower track, owns every pixel in the chosen window; before the
/// grow the compositor dropped the extra rows, and the red underneath showed through.
#[test]
fn reframe_on_a_clip_fills_rows_beyond_its_source_layer() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s.p, s.seq, 0, red);
    let green =
        media(&mut s.p, &mut s.map, GeneratorSource::new(Generator::ColorMatte { color: [0.0, 1.0, 0.0, 1.0] }, 320, 160, R, Tick(10 * TICKS_PER_SECOND)));
    let c = place(&mut s.p, s.seq, 1, green);
    // Default centred placement (not fit-to-frame): the 320x160 layer sits at rows 10..170 of the
    // 320x180 sequence, so the top and bottom ten are outside the layer but inside the window.
    clip(&mut s, c).scale_to_frame = false;
    fx(&mut s, c, "vr_insta360_reframe");
    let img = render(&s);
    let green_at = |x: usize, y: usize| {
        let p = img.get(x, y);
        p[3] > 0.99 && p[1] > 0.5 && p[0] < 0.5
    };
    assert!(green_at(160, 100), "the layer's own rows carry the reframed view: {:?}", img.get(160, 100));
    assert!(green_at(160, 2), "the window's top row does too (it lies outside the source layer): {:?}", img.get(160, 2));
    assert!(green_at(160, 178), "so does its bottom row: {:?}", img.get(160, 178));
    // A letterboxed strip - the 4K choice in a 200x200 sequence fits 200x112 centred vertically -
    // still owns the full sequence canvas: nothing above or below its window stays a lower
    // track's colour.
    let mut s2 = scene(2);
    s2.p.sequence_mut(s2.seq).unwrap().settings.width = 200;
    s2.p.sequence_mut(s2.seq).unwrap().settings.height = 200;
    let red = matte(&mut s2.p, &mut s2.map, [1.0, 0.0, 0.0, 1.0]);
    place(&mut s2.p, s2.seq, 0, red);
    // A 2:1 sphere that fits inside the 400x200 sequence canvas so the aspect-fit pillarbox lies
    // above and below, not to the sides.
    let green =
        media(&mut s2.p, &mut s2.map, GeneratorSource::new(Generator::ColorMatte { color: [0.0, 1.0, 0.0, 1.0] }, 400, 200, R, Tick(10 * TICKS_PER_SECOND)));
    let c = place(&mut s2.p, s2.seq, 1, green);
    clip(&mut s2, c).scale_to_frame = false;
    fx(&mut s2, c, "vr_insta360_reframe");
    // 4K 16:9 (3840x2160): fits inside 200x200 → 200x112.5 pillarboxed band at the sequence's
    // centre, so rows 0..43 are outside the window and the effect must paint black, not red.
    set(&mut s2, c, "vr_insta360_reframe", "resolution", ParamValue::Choice(6));
    let img2 = render(&s2);
    assert!(img2.get(100, 5)[3] > 0.99 && img2.get(100, 5)[0] < 0.05, "outside the aspect-fit window: letterboxed, not show-through: {:?}", img2.get(100, 5));
}

/// The largest channel difference between two images of the same size.
fn max_diff(a: &Image, b: &Image) -> f32 {
    assert_eq!((a.w, a.h), (b.w, b.h));
    a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

/// An opaque, Normal, full-frame adjustment layer whose effects all run on the GPU is planned as
/// a `PlanStep::Adjust` between the layers below and above it, and the plan draws what the CPU
/// renderer draws.
#[test]
fn a_gpu_adjustment_layer_plans_as_an_adjust_step() {
    let mut s = scene(3);
    let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
    let blue = matte(&mut s.p, &mut s.map, [0.0, 0.0, 1.0, 1.0]);
    place(&mut s.p, s.seq, 0, ocean);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "proc_amp");
    set(&mut s, adj, "proc_amp", "brightness", ParamValue::Float(20.0));
    fx(&mut s, adj, "gaussian_blur");
    set(&mut s, adj, "gaussian_blur", "blurriness", ParamValue::Float(8.0));
    fx(&mut s, adj, "lumetri");
    set(&mut s, adj, "lumetri", "contrast", ParamValue::Float(20.0));
    set(&mut s, adj, "lumetri", "exposure", ParamValue::Float(-0.25));
    // a small blue layer above the adjustment layer, which must stay untouched
    let top = place(&mut s.p, s.seq, 2, blue);
    set(&mut s, top, "motion", "scale", ParamValue::Float(25.0));
    for scale in [1.0, 0.5] {
        let opts = RenderOptions { scale, ..Default::default() };
        let plan = crate::plan::plan_frame(&s.p, s.seq, R.tick_of(12), opts, crate::plan::DeviceCaps::ALL, &s.map);
        let crate::plan::FramePlan::Composite { steps, .. } = &plan else { panic!("at {scale}: not planned as steps") };
        assert!(
            steps.iter().any(|st| matches!(st, crate::plan::PlanStep::Adjust { ops } if ops.len() == 3)),
            "at {scale}: no Adjust step with the three effects"
        );
        let got = crate::plan::execute_cpu(&plan);
        let want = render_sequence(&s.p, s.seq, R.tick_of(12), opts, &s.map);
        let d = max_diff(&got, &want);
        assert!(d < 1e-4, "at {scale}: plan vs CPU renderer max diff {d}");
        let (cx, cy) = (got.w / 2, got.h / 2);
        assert!(near(got.get(cx, cy), [0.0, 0.0, 1.0], 1e-4), "at {scale}: the layer above is untouched: {:?}", got.get(cx, cy));
    }
}

/// Every adjustment layer the GPU step doesn't cover yet keeps the whole frame on the CPU: an
/// effect without a GPU implementation, one whose parameters the GPU doesn't run (a shrinking
/// Transform, a Transform's shutter motion blur), an opacity below 100 %, a blend mode, a Motion
/// that leaves part of the frame out. `is_cpu_frame` says so before planning, so the export
/// doesn't take a GPU renderer for the frame.
#[test]
fn an_adjustment_layer_the_gpu_cant_run_plans_the_frame_on_the_cpu() {
    let base = || {
        let mut s = scene(2);
        let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
        place(&mut s.p, s.seq, 0, ocean);
        let adj = adjustment(&mut s.p, s.seq, 1);
        fx(&mut s, adj, "invert");
        (s, adj)
    };
    let multiply = filmcraft_project::effect::BLEND_MODES.iter().position(|b| *b == "Multiply").unwrap() as u32;
    let cases: Vec<(&str, Box<dyn Fn(&mut Scene, ClipId)>)> = vec![
        ("an effect without a GPU implementation", Box::new(|s, a| fx(s, a, "emboss"))),
        (
            "a Transform that shrinks the frame (the CPU's mip path)",
            Box::new(|s, a| {
                fx(s, a, "transform");
                set(s, a, "transform", "scale_height", ParamValue::Float(40.0));
            }),
        ),
        (
            "a Transform with a shutter angle (motion blur)",
            Box::new(|s, a| {
                fx(s, a, "transform");
                set(s, a, "transform", "shutter_override", ParamValue::Bool(true));
                set(s, a, "transform", "shutter_angle", ParamValue::Float(180.0));
            }),
        ),
        ("opacity 50 %", Box::new(|s, a| set(s, a, "opacity", "opacity", ParamValue::Float(50.0)))),
        ("Multiply", Box::new(move |s, a| set(s, a, "opacity", "blend", ParamValue::Choice(multiply)))),
        ("Motion at 50 %", Box::new(|s, a| set(s, a, "motion", "scale", ParamValue::Float(50.0)))),
    ];
    for scale in [1.0, 0.5] {
        let opts = RenderOptions { scale, ..Default::default() };
        let (s, _) = base();
        assert!(!matches!(crate::plan::plan_frame(&s.p, s.seq, R.tick_of(12), opts, crate::plan::DeviceCaps::ALL, &s.map), crate::plan::FramePlan::Image(_)));
        assert!(!crate::plan::is_cpu_frame(&s.p, s.seq, R.tick_of(12), opts, crate::plan::DeviceCaps::ALL), "at {scale}: the plain layer goes to the GPU");
        for (what, change) in &cases {
            let (mut s, adj) = base();
            change(&mut s, adj);
            let plan = crate::plan::plan_frame(&s.p, s.seq, R.tick_of(12), opts, crate::plan::DeviceCaps::ALL, &s.map);
            assert!(matches!(plan, crate::plan::FramePlan::Image(_)), "{what} at {scale}: should be rendered on the CPU");
            assert!(
                crate::plan::is_cpu_frame(&s.p, s.seq, R.tick_of(12), opts, crate::plan::DeviceCaps::ALL),
                "{what} at {scale}: the export should not hand it to the GPU"
            );
        }
    }
}

/// An adjustment layer inside a nested sequence adjusts only that sequence: the nested sequence
/// is not flattened into the outer plan, where it would adjust the outer tracks below too.
#[test]
fn a_nested_adjustment_layer_does_not_adjust_the_outer_tracks() {
    let mut s = scene(2);
    let red = matte(&mut s.p, &mut s.map, [1.0, 0.0, 0.0, 1.0]);
    let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
    let inner = s.p.new_sequence("inner", SequenceSettings { width: 320, height: 180, frame_rate: R, ..Default::default() }, 2, 0, None);
    // inner: a small red square and an adjustment layer (invert) over it
    let sq = place(&mut s.p, inner, 0, red);
    s.p.sequence_mut(inner).unwrap().find_item_mut(sq).unwrap().1.effect_mut("motion").unwrap().params.get_mut("scale").unwrap().value =
        ParamValue::Float(25.0);
    let a = s.p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate: R, duration: R.tick_of(48) }, None);
    let ac = place(&mut s.p, inner, 1, a);
    s.p.sequence_mut(inner).unwrap().find_item_mut(ac).unwrap().1.effects.insert(0, find_effect("invert").unwrap().instance());
    // outer: ocean on V1, the nested sequence at 100 % on V2
    place(&mut s.p, s.seq, 0, ocean);
    place(&mut s.p, s.seq, 1, inner);
    let t = R.tick_of(12);
    let want = render_sequence(&s.p, s.seq, t, RenderOptions::default(), &s.map);
    let got = crate::plan::execute_cpu(&crate::plan::plan_frame(&s.p, s.seq, t, RenderOptions::default(), crate::plan::DeviceCaps::ALL, &s.map));
    let d = max_diff(&got, &want);
    assert!(d < 1e-4, "planned vs CPU renderer max diff {d}");
}

/// A Push on the tracks below an adjustment layer plans as the Push step and then the adjustment
/// step, and the plan draws what the CPU renderer draws: forward and reversed, at full and half
/// resolution.
#[test]
fn a_push_under_an_adjustment_layer_plans_the_push_then_the_adjustment() {
    let mut s = scene(2);
    let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
    let blue = matte(&mut s.p, &mut s.map, [0.1, 0.3, 0.9, 1.0]);
    // V1: the ocean for frames 0..24, blue for 24..48
    let a = place(&mut s.p, s.seq, 0, ocean);
    clip(&mut s, a).duration = R.tick_of(24);
    let mut tb = s.p.make_track_item(blue, TrackKind::Video, R.tick_of(24), TimeRange::new(Tick::ZERO, R.tick_of(24)), R).unwrap();
    tb.scale_to_frame = true;
    let b = tb.id;
    s.p.sequence_mut(s.seq).unwrap().video_tracks[0].items.push(tb);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "proc_amp");
    set(&mut s, adj, "proc_amp", "brightness", ParamValue::Float(20.0));
    fx(&mut s, adj, "gaussian_blur");
    set(&mut s, adj, "gaussian_blur", "blurriness", ParamValue::Float(6.0));
    for reverse in [false, true] {
        s.p.sequence_mut(s.seq).unwrap().video_tracks[0].transitions = vec![filmcraft_project::Transition {
            id: filmcraft_project::TransitionId(1),
            effect: find_effect("push").unwrap().instance(),
            start: R.tick_of(18),
            duration: R.tick_of(12),
            from: Some(a),
            to: Some(b),
            align: Default::default(),
            reverse,
        }];
        for scale in [1.0, 0.5] {
            let opts = RenderOptions { scale, ..Default::default() };
            for f in [20, 24, 27] {
                let what = format!("reverse {reverse}, scale {scale}, frame {f}");
                let plan = crate::plan::plan_frame(&s.p, s.seq, R.tick_of(f), opts, crate::plan::DeviceCaps::ALL, &s.map);
                let crate::plan::FramePlan::Composite { steps, .. } = &plan else { panic!("{what}: not planned as steps") };
                assert!(
                    matches!(steps.as_slice(), [crate::plan::PlanStep::Transition { .. }, crate::plan::PlanStep::Adjust { ops }] if ops.len() == 2),
                    "{what}: not the Push and then the adjustment layer"
                );
                let d = max_diff(&crate::plan::execute_cpu(&plan), &render_sequence(&s.p, s.seq, R.tick_of(f), opts, &s.map));
                assert!(d < 1e-4, "{what}: plan vs CPU renderer max diff {d}");
            }
        }
    }
}

/// The device that composites the plan decides whether an adjustment layer is a step of it: one
/// without an effect stage, or whose largest texture is smaller than the frame, gets the frame as
/// one CPU image, and `is_cpu_frame` predicts that for each, so the export doesn't take a renderer
/// for it. The picture is the CPU renderer's either way.
#[test]
fn the_device_caps_decide_whether_an_adjustment_layer_is_a_step() {
    let mut s = scene(2);
    let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
    place(&mut s.p, s.seq, 0, ocean);
    let adj = adjustment(&mut s.p, s.seq, 1);
    fx(&mut s, adj, "invert");
    let t = R.tick_of(12);
    for scale in [1.0, 0.5] {
        let opts = RenderOptions { scale, ..Default::default() };
        let (w, h) = output_size(s.p.sequence(s.seq).unwrap(), scale);
        let side = w.max(h) as u32;
        let cases = [
            ("no effect stage", crate::plan::DeviceCaps::NONE, false),
            ("a texture one pixel too small", crate::plan::DeviceCaps { adjust_side: side - 1, ..crate::plan::DeviceCaps::NONE }, false),
            ("a texture just large enough", crate::plan::DeviceCaps { adjust_side: side, ..crate::plan::DeviceCaps::NONE }, true),
            ("every step", crate::plan::DeviceCaps::ALL, true),
        ];
        for (what, caps, step) in cases {
            let plan = crate::plan::plan_frame(&s.p, s.seq, t, opts, caps, &s.map);
            let planned =
                matches!(&plan, crate::plan::FramePlan::Composite { steps, .. } if steps.iter().any(|st| matches!(st, crate::plan::PlanStep::Adjust { .. })));
            assert_eq!(planned, step, "{what} at {scale}: adjustment step");
            assert_eq!(matches!(plan, crate::plan::FramePlan::Image(_)), !step, "{what} at {scale}: CPU image");
            assert_eq!(crate::plan::is_cpu_frame(&s.p, s.seq, t, opts, caps), !step, "{what} at {scale}: is_cpu_frame agrees with plan_frame");
            let d = max_diff(&crate::plan::execute_cpu(&plan), &render_sequence(&s.p, s.seq, t, opts, &s.map));
            assert!(d < 1e-4, "{what} at {scale}: plan vs CPU renderer max diff {d}");
        }
    }
}

/// An adjustment layer that changes nothing at that time (switched off, or with no effect on it)
/// is not a step of the plan and doesn't send the frame to the CPU; switched off, not even on a
/// device without an effect stage.
#[test]
fn an_adjustment_layer_that_does_nothing_is_not_a_step() {
    let t = R.tick_of(12);
    for (what, enabled, effect, caps) in
        [("switched off", false, true, crate::plan::DeviceCaps::NONE), ("with no effect", true, false, crate::plan::DeviceCaps::ALL)]
    {
        let mut s = scene(2);
        let ocean = media(&mut s.p, &mut s.map, GeneratorSource::demo(DemoScene::OceanSunset));
        place(&mut s.p, s.seq, 0, ocean);
        let adj = adjustment(&mut s.p, s.seq, 1);
        if effect {
            fx(&mut s, adj, "invert");
        }
        clip(&mut s, adj).enabled = enabled;
        let plan = crate::plan::plan_frame(&s.p, s.seq, t, RenderOptions::default(), caps, &s.map);
        assert!(matches!(plan, crate::plan::FramePlan::Layers { .. }), "{what}: planned as layers");
        assert!(!crate::plan::is_cpu_frame(&s.p, s.seq, t, RenderOptions::default(), caps), "{what}: not a CPU frame");
        let d = max_diff(&crate::plan::execute_cpu(&plan), &render(&s));
        assert!(d < 1e-4, "{what}: plan vs CPU renderer max diff {d}");
    }
}
