//! Bit depth, working space and linear blending.

use std::sync::Arc;

use effectcraft_color::{BlendMode, ColorSpace, Label};
use effectcraft_project::build;
use effectcraft_project::{AlphaMode, BitDepth, Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::{FloatCurve, FootageSource, Image, LayerCache, RenderOpts, Renderer, render_frame};

fn setup(depth: BitDepth) -> (Project, ItemId, Comp) {
    let mut p = Project::default();
    p.settings.bit_depth = depth;
    let comp = Comp::new(40, 20, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (p, cid, comp)
}

fn add_solid(p: &mut Project, cid: ItemId, color: [f32; 3], mode: BlendMode, opacity: f64) {
    let comp = p.comp(cid).unwrap().clone();
    let sid = p.add_item("S", Label::Red, None, ItemKind::Solid(Solid { color, width: 40, height: 20, pixel_aspect: 1.0 }));
    let mut l = build::layer(p, &comp, "S", LayerSource::Solid { item: sid }, (40, 20), None);
    l.blend_mode = mode;
    l.props.prop_mut("transform/opacity").unwrap().value = effectcraft_keyframe::Value::Scalar(opacity);
    // New layers go on top.
    p.comp_mut(cid).unwrap().layers.insert(0, l);
}

fn px(p: &Project, cid: ItemId) -> [f32; 4] {
    render_frame(p, cid, Tick::ZERO, 1.0).get(10, 10)
}

#[test]
fn add_clamps_in_8_bpc_but_not_32() {
    for (depth, want) in [(BitDepth::Bpc8, 1.0), (BitDepth::Bpc32, 1.6)] {
        let (mut p, cid, _) = setup(depth);
        add_solid(&mut p, cid, [0.8, 0.8, 0.8], BlendMode::Normal, 100.0);
        add_solid(&mut p, cid, [0.8, 0.8, 0.8], BlendMode::Add, 100.0);
        let v = px(&p, cid)[0];
        assert!((v - want).abs() < 1e-5, "{depth:?}: {v}");
    }
    // Screen of over-range values survives in 32 bpc only: a 1.6 base screened with 0.5.
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    add_solid(&mut p, cid, [0.8, 0.8, 0.8], BlendMode::Normal, 100.0);
    add_solid(&mut p, cid, [0.8, 0.8, 0.8], BlendMode::Add, 100.0);
    add_solid(&mut p, cid, [0.5, 0.5, 0.5], BlendMode::Screen, 100.0);
    let v = px(&p, cid)[0];
    assert!((v - (1.6 + 0.5 - 0.8)).abs() < 1e-5, "{v}");
}

#[test]
fn quantization_steps_per_depth() {
    let want = |depth| match depth {
        BitDepth::Bpc8 => (0.3f32 * 255.0).round() / 255.0,
        BitDepth::Bpc16 => (0.3f32 * 32768.0).round() / 32768.0,
        BitDepth::Bpc32 => 0.3,
    };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, cid, _) = setup(depth);
        add_solid(&mut p, cid, [0.3, 0.3, 0.3], BlendMode::Normal, 100.0);
        let v = px(&p, cid)[0];
        assert!((v - want(depth)).abs() < 1e-7, "{depth:?}: {v} vs {}", want(depth));
    }
    // A 1% opacity layer of white over black lands on a whole 8-bit step.
    let (mut p, cid, _) = setup(BitDepth::Bpc8);
    add_solid(&mut p, cid, [0.0, 0.0, 0.0], BlendMode::Normal, 100.0);
    add_solid(&mut p, cid, [1.0, 1.0, 1.0], BlendMode::Normal, 1.0);
    let v = px(&p, cid)[0] * 255.0;
    assert!((v - v.round()).abs() < 1e-4 && (v - 2.55).abs() < 1.0, "{v}");
}

#[test]
fn consecutive_controls_match_individually_quantized_effects() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, cid, comp) = setup(depth);
        add_solid(&mut p, cid, [0.0; 3], BlendMode::Normal, 100.0);
        let base = p.comp(cid).unwrap().layers[0].clone();
        let mut stack = base.clone();
        let mut singles = Vec::new();
        for id in ["ec.control.slider", "ec.control.angle", "ec.channel.invert", "ec.control.color", "ec.control.point"] {
            let mut single = base.clone();
            super::add_effect(&mut p, &mut single, id, [40.0, 20.0], &[]);
            super::add_effect(&mut p, &mut stack, id, [40.0, 20.0], &[]);
            singles.push(single);
        }
        let ctx = crate::EvalCtx::new(&p, cid, &comp, Tick::ZERO);
        let r = Renderer::new(&p, &crate::NoFootage, RenderOpts::default());
        for adjustment in [false, true] {
            let input = effectcraft_effects::Buf { img: Image::filled(40, 20, [-0.25, 0.31415, 1.5, 0.723]), scale: 1.0, offset: [0.0; 2] };
            let expected = singles.iter().fold(input.clone(), |buf, layer| r.apply_effects(&ctx, layer, buf, adjustment));
            let got = r.apply_effects(&ctx, &stack, input, adjustment);
            assert_eq!(got.img.data, expected.img.data, "{depth:?}, adjustment={adjustment}");
        }
    }
}

#[test]
fn linear_blending_of_red_over_green() {
    // 50% red over green: gamma blending gives (0.5, 0.5, 0); 1.0-gamma blending mixes linear
    // light, so each channel is the sRGB encoding of 0.5 linear ≈ 0.735.
    let run = |linear: bool| {
        let (mut p, cid, _) = setup(BitDepth::Bpc32);
        p.settings.blend_linear = linear;
        add_solid(&mut p, cid, [0.0, 1.0, 0.0], BlendMode::Normal, 100.0);
        add_solid(&mut p, cid, [1.0, 0.0, 0.0], BlendMode::Normal, 50.0);
        px(&p, cid)
    };
    let g = run(false);
    assert!((g[0] - 0.5).abs() < 1e-5 && (g[1] - 0.5).abs() < 1e-5 && g[2].abs() < 1e-6, "{g:?}");
    let l = run(true);
    let e = effectcraft_color::linear_to_srgb(0.5);
    assert!((l[0] - e).abs() < 1e-4 && (l[1] - e).abs() < 1e-4 && l[2].abs() < 1e-6, "{l:?}");
    assert!((e - 0.7354).abs() < 1e-3);
    // Unblended (opaque) layers are unchanged by linear blending.
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.blend_linear = true;
    add_solid(&mut p, cid, [0.25, 0.5, 0.75], BlendMode::Normal, 100.0);
    let o = px(&p, cid);
    assert!((o[0] - 0.25).abs() < 1e-5 && (o[1] - 0.5).abs() < 1e-5 && (o[2] - 0.75).abs() < 1e-5, "{o:?}");
}

#[test]
fn linearized_working_space_blends_linear_and_round_trips_colours() {
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.working_space = Some(ColorSpace::Srgb);
    p.settings.linearize = true;
    add_solid(&mut p, cid, [0.0, 1.0, 0.0], BlendMode::Normal, 100.0);
    add_solid(&mut p, cid, [1.0, 0.0, 0.0], BlendMode::Normal, 50.0);
    let l = px(&p, cid);
    let e = effectcraft_color::linear_to_srgb(0.5);
    assert!((l[0] - e).abs() < 1e-4 && (l[1] - e).abs() < 1e-4, "{l:?}");
    // An opaque solid shows its own colour (linearised in, encoded out).
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.working_space = Some(ColorSpace::Srgb);
    p.settings.linearize = true;
    add_solid(&mut p, cid, [0.2, 0.5, 0.9], BlendMode::Normal, 100.0);
    let o = px(&p, cid);
    assert!((o[0] - 0.2).abs() < 1e-4 && (o[1] - 0.5).abs() < 1e-4 && (o[2] - 0.9).abs() < 1e-4, "{o:?}");
    // Linearize needs a working space (like AE, where it is disabled without one).
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.linearize = true;
    add_solid(&mut p, cid, [0.0, 1.0, 0.0], BlendMode::Normal, 100.0);
    add_solid(&mut p, cid, [1.0, 0.0, 0.0], BlendMode::Normal, 50.0);
    assert!((px(&p, cid)[0] - 0.5).abs() < 1e-5);
}

#[test]
fn wide_working_space_colours_leave_the_display_gamut() {
    // Pure Rec. 2020 red is outside sRGB: in 32 bpc the display conversion keeps the
    // over-range/negative values; 8 bpc clamps them.
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.working_space = Some(ColorSpace::Rec2020);
    add_solid(&mut p, cid, [1.0, 0.0, 0.0], BlendMode::Normal, 100.0);
    let o = px(&p, cid);
    assert!(o[0] > 1.0 && o[1] < 0.0 && o[2] < 0.0, "{o:?}");
    p.settings.bit_depth = BitDepth::Bpc8;
    let o = px(&p, cid);
    assert!((o[0] - 1.0).abs() < 1e-6 && o[1] == 0.0 && o[2] == 0.0, "{o:?}");
    // sRGB working space: no conversion at all.
    let (mut p, cid, _) = setup(BitDepth::Bpc32);
    p.settings.working_space = Some(ColorSpace::Srgb);
    add_solid(&mut p, cid, [0.3, 0.6, 0.9], BlendMode::Normal, 100.0);
    let o = px(&p, cid);
    assert!((o[0] - 0.3).abs() < 1e-6 && (o[2] - 0.9).abs() < 1e-6);
}

/// One flat-colour footage frame.
struct Flat([f32; 3]);
impl FootageSource for Flat {
    fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
        let c = self.0;
        Some(Arc::new(Image::filled(f.width, f.height, [c[0], c[1], c[2], 1.0])))
    }
}

fn footage(profile: Option<ColorSpace>) -> Footage {
    Footage {
        path: "x.png".into(),
        kind: FootageKind::Still,
        width: 40,
        height: 20,
        pixel_aspect: 1.0,
        frame_rate: FrameRate::FPS_30,
        native_rate: None,
        duration: Tick::ZERO,
        has_video: true,
        has_audio: false,
        alpha: AlphaMode::Ignore,
        premul_color: [0.0; 3],
        loop_count: 1,
        codec: String::new(),
        missing: false,
        sequence: vec![],
        color_profile: profile,
        ..Default::default()
    }
}

#[test]
fn footage_profile_is_converted_into_the_working_space() {
    let render = |ws: Option<ColorSpace>, profile: Option<ColorSpace>| {
        let (mut p, cid, comp) = setup(BitDepth::Bpc32);
        p.settings.working_space = ws;
        let fid = p.add_item("F", Label::Aqua, None, ItemKind::Footage(footage(profile)));
        let l = build::layer(&mut p, &comp, "F", LayerSource::Footage { item: fid }, (40, 20), None);
        p.comp_mut(cid).unwrap().layers.push(l);
        let src = Flat([1.0, 0.0, 0.0]);
        Renderer::new(&p, &src, RenderOpts::default()).comp_frame(cid, Tick::ZERO).get(5, 5)
    };
    // Unmanaged: the file's values pass straight through.
    let o = render(None, Some(ColorSpace::Rec2020));
    assert_eq!(o, [1.0, 0.0, 0.0, 1.0]);
    // Managed: Rec. 2020 red shown on an sRGB display is beyond sRGB red.
    let o = render(Some(ColorSpace::Srgb), Some(ColorSpace::Rec2020));
    assert!(o[0] > 1.0 && o[1] < 0.0, "{o:?}");
    // Untagged footage is sRGB: a round trip through a Rec. 2020 working space.
    let o = render(Some(ColorSpace::Rec2020), None);
    assert!((o[0] - 1.0).abs() < 2e-3 && o[1].abs() < 2e-3 && o[2].abs() < 2e-3, "{o:?}");
}

/// #411: Interpret Footage ▸ Preserve RGB: the footage's values enter the composition as the file
/// stores them, whatever its colour profile, Interpret As Linear Light or the working space.
#[test]
fn preserve_rgb_footage_is_not_converted() {
    let render = |linearize: bool, f: Footage| {
        let (mut p, cid, comp) = setup(BitDepth::Bpc32);
        p.settings.working_space = Some(ColorSpace::Rec2020);
        p.settings.linearize = linearize;
        let fid = p.add_item("F", Label::Aqua, None, ItemKind::Footage(f));
        let l = build::layer(&mut p, &comp, "F", LayerSource::Footage { item: fid }, (40, 20), None);
        p.comp_mut(cid).unwrap().layers.push(l);
        let src = Flat([0.18, 0.5, 0.75]);
        let out = Renderer::new(&p, &src, RenderOpts::default()).comp_frame(cid, Tick::ZERO).get(5, 5);
        // Back from the output conversion (working space → sRGB) to the working space's values.
        let ws = effectcraft_color::Conversion::new(ColorSpace::Srgb, false, ColorSpace::Rec2020, linearize).unwrap();
        let c = ws.apply([out[0], out[1], out[2]]);
        [c[0], c[1], c[2], out[3]]
    };
    let preserve = Footage { preserve_rgb: true, linear_light: true, ..footage(Some(ColorSpace::DisplayP3)) };
    for linearize in [false, true] {
        let o = render(linearize, preserve.clone());
        assert!((o[0] - 0.18).abs() < 1e-3 && (o[1] - 0.5).abs() < 1e-3 && (o[2] - 0.75).abs() < 1e-3, "linearize {linearize}: {o:?}");
        // Without Preserve RGB the profile and linear light convert the values.
        let o = render(linearize, Footage { preserve_rgb: false, ..preserve.clone() });
        assert!((o[0] - 0.18).abs() > 0.05, "linearize {linearize}: {o:?}");
    }
}

#[test]
fn layer_cache_is_keyed_by_colour_settings() {
    let (mut p, cid, _) = setup(BitDepth::Bpc8);
    add_solid(&mut p, cid, [0.3, 0.3, 0.3], BlendMode::Normal, 100.0);
    let cache = LayerCache::default();
    let frame = |p: &Project| {
        let mut r = Renderer::new(p, &crate::NoFootage, RenderOpts::default());
        r.cache = Some(&cache);
        r.comp_frame(cid, Tick::ZERO).get(10, 10)[0]
    };
    let a = frame(&p);
    assert!((a - 77.0 / 255.0).abs() < 1e-7);
    assert_eq!(cache.stats().entries, 1);
    p.settings.bit_depth = BitDepth::Bpc32;
    let b = frame(&p);
    assert!((b - 0.3).abs() < 1e-7, "stale 8 bpc pixels: {b}");
    p.settings.working_space = Some(ColorSpace::Srgb);
    p.settings.linearize = true;
    let _ = frame(&p);
    assert_eq!(cache.stats().entries, 3, "each setting renders its own entry");
    // Back to 8 bpc reuses the first entry.
    p.settings.bit_depth = BitDepth::Bpc8;
    p.settings.working_space = None;
    p.settings.linearize = false;
    let hits = cache.stats().hits;
    assert!((frame(&p) - a).abs() < 1e-9);
    assert_eq!(cache.stats().hits, hits + 1);
}

/// #495: with no working space, Interpret As Linear Light footage is encoded with the project's
/// Working Gamma: the sRGB curve at 2.2, a pure 2.4 power curve at 2.4 (as After Effects does);
/// Blend Colors Using 1.0 Gamma linearizes with the same curve. A working space ignores it.
#[test]
fn working_gamma_24_encodes_linear_footage_with_a_power_curve() {
    let render = |gamma: f64, ws: Option<ColorSpace>| {
        let (mut p, cid, comp) = setup(BitDepth::Bpc32);
        p.settings.working_gamma = gamma;
        p.settings.working_space = ws;
        let fid = p.add_item("F", Label::Aqua, None, ItemKind::Footage(Footage { linear_light: true, ..footage(None) }));
        let l = build::layer(&mut p, &comp, "F", LayerSource::Footage { item: fid }, (40, 20), None);
        p.comp_mut(cid).unwrap().layers.push(l);
        let src = Flat([0.051, 0.18, 0.5]);
        Renderer::new(&p, &src, RenderOpts::default()).comp_frame(cid, Tick::ZERO).get(5, 5)
    };
    let near = |o: [f32; 4], want: [f32; 3]| (0..3).all(|i| (o[i] - want[i]).abs() < 2e-3);
    let o = render(2.4, None);
    assert!(near(o, [0.290, 0.490, 0.749]), "2.4: {o:?}");
    let o = render(2.2, None);
    assert!(near(o, [0.250, 0.461, 0.735]), "2.2: {o:?}");
    // A working space ignores Working Gamma.
    assert_eq!(render(2.4, Some(ColorSpace::Srgb)), render(2.2, Some(ColorSpace::Srgb)));
    // Blending with 1.0 gamma: 50% white over black is 0.5 linear, encoded with the curve.
    let blend = |gamma: f64| {
        let (mut p, cid, _) = setup(BitDepth::Bpc32);
        p.settings.working_gamma = gamma;
        p.settings.blend_linear = true;
        add_solid(&mut p, cid, [0.0, 0.0, 0.0], BlendMode::Normal, 100.0);
        add_solid(&mut p, cid, [1.0, 1.0, 1.0], BlendMode::Normal, 50.0);
        px(&p, cid)[0]
    };
    assert!((blend(2.4) - 0.5f32.powf(1.0 / 2.4)).abs() < 2e-3, "{}", blend(2.4));
    assert!((blend(2.2) - 0.7354).abs() < 2e-3, "{}", blend(2.2));
    assert_ne!(crate::color::Pipe::of(&Project::default().settings).key(), {
        let mut s = Project::default().settings;
        s.working_gamma = 2.4;
        crate::color::Pipe::of(&s).key()
    });
}

/// Float footage (an OpenEXR) the way `effectcraft-media` decodes it: linear values handed over
/// as the renderer asks ([`FloatCurve`]).
struct FloatFile([f32; 3]);
impl FootageSource for FloatFile {
    fn frame(&self, item: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.frame_with(item, f, t, None, FloatCurve::Srgb)
    }
    fn frame_with(&self, _: ItemId, f: &Footage, _: Tick, _: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        let c = self.0.map(|v| match float {
            FloatCurve::Srgb | FloatCurve::Signal { gamma24: false } => ColorSpace::Srgb.encode(v),
            FloatCurve::Gamma24 | FloatCurve::Signal { gamma24: true } => v.powf(1.0 / 2.4),
            FloatCurve::Linear => v,
        });
        Some(Arc::new(Image::filled(f.width, f.height, [c[0], c[1], c[2], 1.0])))
    }
}

/// #750: with no working space, float footage is encoded with the Working Gamma's curve (as
/// After Effects converts a linear EXR), and Interpret As Linear Light encodes it once, not on
/// top of the decode's own encoding. A working space ignores Working Gamma.
#[test]
fn float_footage_is_encoded_once_with_the_working_gamma() {
    let render = |gamma: f64, ws: Option<ColorSpace>, linear_light: bool| {
        let (mut p, cid, comp) = setup(BitDepth::Bpc32);
        p.settings.working_gamma = gamma;
        p.settings.working_space = ws;
        let f = Footage { path: "x.exr".into(), linear_light, ..footage(None) };
        let fid = p.add_item("F", Label::Aqua, None, ItemKind::Footage(f));
        let l = build::layer(&mut p, &comp, "F", LayerSource::Footage { item: fid }, (40, 20), None);
        p.comp_mut(cid).unwrap().layers.push(l);
        let src = FloatFile([0.051, 0.18, 0.5]);
        Renderer::new(&p, &src, RenderOpts::default()).comp_frame(cid, Tick::ZERO).get(5, 5)
    };
    let near = |o: [f32; 4], want: [f32; 3]| (0..3).all(|i| (o[i] - want[i]).abs() < 2e-3);
    for linear_light in [false, true] {
        let o = render(2.4, None, linear_light);
        assert!(near(o, [0.290, 0.490, 0.749]), "2.4, linear light {linear_light}: {o:?}");
        let o = render(2.2, None, linear_light);
        assert!(near(o, [0.250, 0.461, 0.735]), "2.2, linear light {linear_light}: {o:?}");
        let srgb = render(2.2, Some(ColorSpace::Srgb), linear_light);
        assert!(near(srgb, [0.250, 0.461, 0.735]), "sRGB working space, linear light {linear_light}: {srgb:?}");
        assert_eq!(render(2.4, Some(ColorSpace::Srgb), linear_light), srgb);
    }
}

/// `RenderOpts::skip_hdr_step` (float outputs) skips Project Settings ▸ HDR: its top-level frame
/// is the Clip frame in every mode, while other renders keep compand / tone mapping.
#[test]
fn skip_hdr_step_frames_are_the_clip_frames() {
    use effectcraft_project::HdrMode;
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let (mut p, cid, _) = setup(depth);
        p.settings.working_space = Some(ColorSpace::Srgb);
        p.settings.linearize = true;
        add_solid(&mut p, cid, [4.0, 2.0, 0.5], BlendMode::Normal, 100.0);
        let frame = |p: &Project, skip_hdr_step: bool| {
            Renderer::new(p, &crate::NoFootage, RenderOpts { skip_hdr_step, ..Default::default() }).comp_frame(cid, Tick::ZERO)
        };
        let clip = frame(&p, false);
        assert_eq!(clip.data, frame(&p, true).data, "{depth:?} Clip");
        for mode in [HdrMode::Compand, HdrMode::ToneMap] {
            p.settings.hdr = mode;
            assert_eq!(frame(&p, true).data, clip.data, "{depth:?} {mode:?}");
            assert_ne!(frame(&p, false).data, clip.data, "{depth:?} {mode:?} keeps the HDR step");
        }
    }
}

/// `Pipe::output_linear` decodes with the output space's curve (the Working Gamma's when
/// unmanaged) and undoes `Pipe::output` exactly where the primaries match.
#[test]
fn output_linear_decodes_with_the_output_curve() {
    use effectcraft_color::Conversion;
    use effectcraft_project::ProjectSettings;
    let pipe = |ws: Option<ColorSpace>, out: Option<ColorSpace>, gamma: f64| {
        crate::color::Pipe::of(&ProjectSettings { working_space: ws, output_space: out, working_gamma: gamma, ..Default::default() })
    };
    assert_eq!(pipe(None, None, 2.2).output_linear(), Conversion::linearize(ColorSpace::Srgb));
    assert_eq!(pipe(None, Some(ColorSpace::DisplayP3), 2.4).output_linear(), Conversion::linearize(ColorSpace::Rec709), "unmanaged: the Working Gamma");
    assert_eq!(pipe(Some(ColorSpace::Srgb), None, 2.4).output_linear(), Conversion::linearize(ColorSpace::Srgb));
    assert_eq!(pipe(Some(ColorSpace::Srgb), Some(ColorSpace::Rec709), 2.2).output_linear(), Conversion::linearize(ColorSpace::Rec709));
    // Linear light in, linear light out: 4.0 stays 4.0 through output + output_linear.
    let p = pipe(Some(ColorSpace::Rec709), Some(ColorSpace::Srgb), 2.2);
    let p = crate::color::Pipe { linear: true, ..p };
    let enc = p.output().unwrap().apply([4.0, 1.0, 0.25]);
    let lin = p.output_linear().apply(enc);
    for (got, want) in lin.into_iter().zip([4.0, 1.0, 0.25]) {
        assert!((got - want).abs() <= 1e-5 * want, "{lin:?}");
    }
}

/// Interpret Footage ▸ Tone Map HDR to SDR: `Pipe::media_in` converts Rec. 2100 HLG footage as
/// an SDR display shows it when the switch is on and Preserve RGB is off: without a working space
/// whatever the output space, and with one while the working and output spaces are SDR.
/// Otherwise the conversion is what it was before the switch.
#[test]
fn media_in_converts_hlg_for_sdr_outputs_only() {
    use effectcraft_color::Conversion;
    use effectcraft_project::ProjectSettings;
    let pipe = |ws: Option<ColorSpace>, linearize: bool, out: Option<ColorSpace>, gamma: f64| {
        crate::color::Pipe::of(&ProjectSettings { working_space: ws, linearize, output_space: out, working_gamma: gamma, ..Default::default() })
    };
    let hlg = Footage { tone_map_hdr: true, ..footage(Some(ColorSpace::Rec2100Hlg)) };
    let sdr = |ws, linear| Some(Conversion::hlg_to_sdr(ws, linear));
    // Unmanaged projects are SDR: into the Working Gamma's encoding.
    assert_eq!(pipe(None, false, None, 2.2).media_in(&hlg), sdr(ColorSpace::Srgb, false));
    assert_eq!(pipe(None, false, None, 2.4).media_in(&hlg), sdr(ColorSpace::Rec709, false));
    assert_eq!(pipe(None, false, Some(ColorSpace::Rec2100Pq), 2.2).media_in(&hlg), sdr(ColorSpace::Srgb, false), "unmanaged: no output space");
    // Managed with an SDR output: into the working space, linear when it is.
    for out in [None, Some(ColorSpace::Rec709), Some(ColorSpace::DisplayP3), Some(ColorSpace::Rec2020)] {
        assert_eq!(pipe(Some(ColorSpace::Srgb), false, out, 2.2).media_in(&hlg), sdr(ColorSpace::Srgb, false), "{out:?}");
        assert_eq!(pipe(Some(ColorSpace::Rec709), true, out, 2.2).media_in(&hlg), sdr(ColorSpace::Rec709, true), "{out:?}");
        assert_eq!(pipe(Some(ColorSpace::AcesCg), false, out, 2.2).media_in(&hlg), sdr(ColorSpace::AcesCg, true), "{out:?}");
    }
    // HDR outputs keep HLG as scene light (the BT.2408 reference white at 1.0), and so does an HDR
    // working space (which only a hand-edited project has).
    for out in [ColorSpace::Rec2100Hlg, ColorSpace::Rec2100Pq] {
        let p = pipe(Some(ColorSpace::Rec2020), false, Some(out), 2.2);
        assert_eq!(p.media_in(&hlg), Conversion::new(ColorSpace::Rec2100Hlg, false, ColorSpace::Rec2020, false), "{out:?}");
        let p = pipe(Some(out), false, None, 2.2);
        assert_eq!(p.media_in(&hlg), Conversion::new(ColorSpace::Rec2100Hlg, false, out, false), "{out:?} working space");
    }
    // Switch off, Preserve RGB, or a profile other than HLG: as before.
    let off = Footage { tone_map_hdr: false, ..hlg.clone() };
    let preserve = Footage { preserve_rgb: true, ..hlg.clone() };
    let pq = Footage { color_profile: Some(ColorSpace::Rec2100Pq), ..hlg.clone() };
    let untagged = Footage { color_profile: None, ..hlg.clone() };
    for gamma in [2.2, 2.4] {
        let p = pipe(None, false, None, gamma);
        for f in [&off, &preserve, &pq, &untagged] {
            assert_eq!(p.media_in(f), None, "{gamma} {:?} {} {}", f.color_profile, f.tone_map_hdr, f.preserve_rgb);
        }
    }
    let p = pipe(Some(ColorSpace::Srgb), false, None, 2.2);
    assert_eq!(p.media_in(&off), Conversion::new(ColorSpace::Rec2100Hlg, false, ColorSpace::Srgb, false));
    assert_eq!(p.media_in(&pq), Conversion::new(ColorSpace::Rec2100Pq, false, ColorSpace::Srgb, false));
    assert_eq!(p.media_in(&untagged), None);
    assert_eq!(p.media_in(&preserve), None);
}

/// HLG footage made into an SDR picture: a frame of HLG R'G'B' signals with 8-bit levels
/// ([`FootageSource::frame8`]) the 8 bpc fast path would otherwise take as they are.
struct HlgSignals {
    asked8: std::sync::atomic::AtomicUsize,
}

impl HlgSignals {
    const SIGNALS: [[f32; 3]; 4] = [[0.25; 3], [0.75; 3], [0.68, 0.55, 0.47], [0.40, 0.52, 0.30]];
}

impl FootageSource for HlgSignals {
    fn frame(&self, _: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
        let mut img = Image::new(f.width, f.height);
        for (i, p) in img.data.iter_mut().enumerate() {
            let c = Self::SIGNALS[(i % f.width as usize) * Self::SIGNALS.len() / f.width as usize];
            *p = [c[0], c[1], c[2], 1.0];
        }
        Some(Arc::new(img))
    }
    fn frame8(&self, item: ItemId, f: &Footage, t: Tick, _: Option<(u32, u32)>, _: FloatCurve) -> Option<Arc<crate::disk_cache::Frame8>> {
        self.asked8.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let img = self.frame(item, f, t)?;
        let rgba = img.data.iter().flat_map(|p| effectcraft_raster::quantize_px_u8(*p)).collect();
        Some(Arc::new(crate::disk_cache::Frame8 { width: img.width, height: img.height, rgba }))
    }
}

/// Every footage path converts tone-mapped HLG footage: the 8 bpc 8-bit-levels path steps aside
/// for it, the shared decoded picture takes it with the conversion in its key, and the frame is
/// the conversion of the signals at every depth. With the switch off, unmanaged footage takes
/// both paths as before.
#[test]
fn hlg_footage_converts_on_every_footage_path() {
    use effectcraft_color::Conversion;
    use std::sync::atomic::Ordering;
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for (ws, tone_map) in [(None, true), (Some(ColorSpace::Srgb), true), (None, false)] {
            let (mut p, cid, comp) = setup(depth);
            p.settings.working_space = ws;
            let f = Footage { tone_map_hdr: tone_map, ..footage(Some(ColorSpace::Rec2100Hlg)) };
            let fid = p.add_item("F", Label::Aqua, None, ItemKind::Footage(f));
            let l = build::layer(&mut p, &comp, "F", LayerSource::Footage { item: fid }, (40, 20), None);
            p.comp_mut(cid).unwrap().layers.push(l);
            let src = HlgSignals { asked8: Default::default() };
            let r = Renderer::new(&p, &src, RenderOpts::default());
            let frame = r.comp_frame(cid, Tick::ZERO);
            let label = format!("{depth:?} {ws:?} tone map {tone_map}");
            let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
            let picture = r.footage_picture(&ctx, &ctx.comp.layers[0]);
            assert_eq!(picture.is_some(), depth == BitDepth::Bpc32, "{label}: shared picture");
            assert_eq!(src.asked8.load(Ordering::Relaxed) > 0, depth == BitDepth::Bpc8 && !tone_map, "{label}: 8-bit levels");
            let c = Conversion::hlg_to_sdr(ColorSpace::Srgb, false);
            for (k, signal) in HlgSignals::SIGNALS.into_iter().enumerate() {
                let want = if tone_map { c.apply(signal) } else { signal };
                let want = crate::color::Pipe::of(&p.settings).quantize_px([want[0], want[1], want[2], 1.0]);
                let got = frame.get(5 + 10 * k as i64, 10);
                assert!((0..3).all(|i| (got[i] - want[i]).abs() < 1e-5), "{label}, signal {signal:?}: {got:?}, want {want:?}");
            }
        }
    }
}

#[test]
fn empty_adjustments_elide_only_integer_normal_solid_passes() {
    use crate::pipeline::ADJUSTMENT_PASSES;
    let draw = |depth, color, linear, mode| {
        let (mut p, cid, _) = setup(depth);
        p.settings.blend_linear = linear;
        add_solid(&mut p, cid, [color; 3], BlendMode::Normal, 38.0);
        let before = px(&p, cid);
        add_solid(&mut p, cid, [1.0; 3], mode, 100.0);
        p.comp_mut(cid).unwrap().layers[0].switches.adjustment = true;
        ADJUSTMENT_PASSES.set(0);
        let after = px(&p, cid);
        (before, after, ADJUSTMENT_PASSES.get())
    };
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
        let (before, after, passes) = draw(depth, 0.3, false, BlendMode::Normal);
        assert_eq!(before.map(f32::to_bits), after.map(f32::to_bits));
        assert_eq!(passes, 0);
        let (before, after, passes) = draw(depth, 0.3, false, BlendMode::Screen);
        assert!(passes > 0 && after[0] > before[0]);
        for color in [-0.0, 1.5, f32::NAN] {
            assert!(draw(depth, color, false, BlendMode::Normal).2 > 0);
        }
        assert!(draw(depth, 0.3, true, BlendMode::Normal).2 > 0);
    }
    assert!(draw(BitDepth::Bpc32, 0.3, false, BlendMode::Normal).2 > 0);
}
