//! The compositor's shortcuts must give exactly what the general path gives, bit for bit: an opaque
//! bottom layer taken as the canvas, a layer that is only its non-transparent rectangle, and the
//! recycled float buffers. The reference is the plain loop over `item_layer` + `blend::composite`
//! (the path every clip takes when no shortcut applies).

use super::*;
use filmcraft_frame::{AudioBuffer, Chroma};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaInfo, MediaSource};
use filmcraft_project::{Keyframe, Label, Mask, MaskPath, MediaClip, MediaRef, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

const FPS: FrameRate = FrameRate::FPS_24;

struct Still {
    info: MediaInfo,
    frame: Arc<VideoFrame>,
}

impl MediaSource for Still {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        Ok(self.frame.clone())
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        Ok(AudioBuffer::silence(sample_rate, 2, frames))
    }
}

fn frame(w: usize, h: usize, data: PixelData) -> Arc<VideoFrame> {
    Arc::new(VideoFrame { width: w as u32, height: h as u32, data, color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts: Tick::ZERO })
}

/// A camera-like picture: 8-bit 4:2:0, no alpha.
fn camera(w: usize, h: usize) -> Arc<VideoFrame> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y: Vec<u8> = (0..w * h).map(|i| (16 + (i * 7 + i / w * 3) % 219) as u8).collect();
    let u: Vec<u8> = (0..cw * ch).map(|i| (60 + i * 5 % 140) as u8).collect();
    let v: Vec<u8> = (0..cw * ch).map(|i| (50 + i * 11 % 150) as u8).collect();
    frame(w, h, PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, alpha: None })
}

/// Alpha 10-bit: 0 outside `rect` (x0, y0, x1, y1), 1023 inside, with a half-transparent one-pixel rim.
fn alpha_in(w: usize, h: usize, rect: (usize, usize, usize, usize)) -> Vec<u16> {
    let (x0, y0, x1, y1) = rect;
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if x < x0 || x >= x1 || y < y0 || y >= y1 {
                0
            } else if x == x0 || y == y0 {
                512
            } else {
                1023
            }
        })
        .collect()
}

/// A ProRes-4444-like picture: 10-bit 4:4:4 with alpha only inside `rect`.
fn banner(w: usize, h: usize, rect: (usize, usize, usize, usize)) -> Arc<VideoFrame> {
    let n = w * h;
    frame(
        w,
        h,
        PixelData::Yuv16 {
            planes: [
                Arc::new((0..n).map(|i| (200 + i * 3 % 600) as u16).collect()),
                Arc::new((0..n).map(|i| (400 + i % 200) as u16).collect()),
                Arc::new((0..n).map(|i| (300 + i * 7 % 300) as u16).collect()),
            ],
            chroma: Chroma::C444,
            bits: 10,
            alpha: Some(Arc::new(alpha_in(w, h, rect))),
        },
    )
}

/// An 8-bit RGBA still with alpha only inside `rect`.
fn sticker(w: usize, h: usize, rect: (usize, usize, usize, usize)) -> Arc<VideoFrame> {
    let a = alpha_in(w, h, rect);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i * 13 % 251) as u8, (i * 7 % 241) as u8, (i * 29 % 239) as u8, (a[i] / 4) as u8]).collect();
    frame(w, h, PixelData::Rgba8(Arc::new(px)))
}

/// An 8-bit RGBA still with alpha 255 everywhere, as an RGB PNG or a JPEG decodes.
fn card(w: usize, h: usize) -> Arc<VideoFrame> {
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i * 11 % 251) as u8, (i * 5 % 241) as u8, (i * 23 % 239) as u8, 255]).collect();
    frame(w, h, PixelData::Rgba8(Arc::new(px)))
}

struct Spec {
    frame: Arc<VideoFrame>,
    opacity: f64,
    blend: u32,
    motion_scale: Option<f64>,
    effect: Option<&'static str>,
}

impl Spec {
    fn new(frame: Arc<VideoFrame>) -> Self {
        Self { frame, opacity: 100.0, blend: 0, motion_scale: None, effect: None }
    }
}

const W: usize = 96;
const H: usize = 54;

fn scene(specs: &[Spec]) -> (Project, ItemId, SourceMap) {
    let mut p = Project::new("regions");
    let mut map = SourceMap::default();
    let seq = p.new_sequence("s", SequenceSettings { width: W as u32, height: H as u32, frame_rate: FPS, ..Default::default() }, specs.len(), 1, None);
    for (track, spec) in specs.iter().enumerate() {
        let g =
            GeneratorSource::new(Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] }, spec.frame.width, spec.frame.height, FPS, Tick(10 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let item = p.add_item(
            &format!("layer{track}"),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info: info.clone(),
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
        let mut clip = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(48)), FPS).expect("clip");
        clip.scale_to_frame = true;
        {
            let o = clip.effect_mut("opacity").expect("opacity");
            o.params.get_mut("opacity").expect("opacity").value = ParamValue::Float(spec.opacity);
            o.params.get_mut("blend").expect("blend").value = ParamValue::Choice(spec.blend);
        }
        if let Some(s) = spec.motion_scale {
            clip.effect_mut("motion").expect("motion").params.get_mut("scale").expect("scale").value = ParamValue::Float(s);
        }
        if let Some(id) = spec.effect {
            clip.effects.push(find_effect(id).expect("effect").instance());
        }
        if let Some(t) = p.sequence_mut(seq).and_then(|s| s.video_tracks.get_mut(track)) {
            t.items.push(clip);
        }
        map.0.insert(item, Arc::new(Still { info, frame: spec.frame.clone() }));
    }
    (p, seq, map)
}

/// What every clip gets when no shortcut applies: each layer from the general path, mixed into a
/// zeroed canvas.
fn reference(p: &Project, seq: ItemId, t: Tick, opts: RenderOptions, map: &SourceMap) -> Image {
    let s = p.sequence(seq).expect("sequence");
    let (w, h) = output_size(s, opts.scale);
    let mut canvas = Image::new(w, h);
    let tc = format_time(t, s.settings.frame_rate, s.settings.drop_frame, TimeDisplay::Timecode, s.settings.sample_rate as i64);
    for track in &s.video_tracks {
        let Some(item) = track.item_at(t) else { continue };
        if let Some((layer, op, bl)) = item_layer(p, s, item, t, opts, map, &tc) {
            blend::composite(&mut canvas, &layer, op, bl);
        }
    }
    canvas
}

fn same_bits(a: &Image, b: &Image, what: &str) {
    assert_eq!((a.w, a.h, a.px.len()), (b.w, b.h, b.px.len()), "{what}: size");
    if let Some(i) = a.px.iter().zip(&b.px).position(|(x, y)| x.to_bits() != y.to_bits()) {
        panic!("{what}: first difference at pixel {} channel {}: {} vs {}", i / 4, i % 4, a.px[i], b.px[i]);
    }
}

fn check(what: &str, specs: &[Spec], scale: f32) {
    let (p, seq, map) = scene(specs);
    let opts = RenderOptions { scale, ..Default::default() };
    for f in [0, 7, 30] {
        let t = FPS.tick_of(f);
        // twice: the second render starts from recycled buffers
        for round in 0..2 {
            let got = render_sequence(&p, seq, t, opts, &map);
            let want = reference(&p, seq, t, opts, &map);
            same_bits(&got, &want, &format!("{what} (frame {f}, render {round})"));
            pool::recycle_f32(got.px);
            // and as the monitor's bytes, straight from the frame where it is one picture alone
            let bytes = render_sequence_rgba8(&p, seq, t, opts, &map);
            assert!(bytes == (want.w, want.h, want.over_black_with_alpha_rgba8()), "{what} (frame {f}, render {round}): monitor bytes");
        }
    }
}

#[test]
fn shortcuts_give_the_general_paths_bits() {
    let bar = (0, H - 9, W, H);
    let corner = (50, 3, 91, 20);
    let full = (0, 0, W, H);
    let cam = || Spec::new(camera(W, H));
    let ban = |rect| Spec::new(banner(W, H, rect));

    check("camera only", &[cam()], 1.0);
    check("camera + bar banner", &[cam(), ban(bar)], 1.0);
    check("camera + corner banner", &[cam(), ban(corner)], 1.0);
    check("camera + banner covering everything", &[cam(), ban(full)], 1.0);
    check("camera + two banners", &[cam(), ban(bar), ban(corner)], 1.0);
    check("banner alone (first layer)", &[ban(bar)], 1.0);
    check("banner under the camera", &[ban(bar), cam()], 1.0);
    check("camera + sticker", &[cam(), Spec::new(sticker(W, H, corner))], 1.0);
    check("camera + transparent banner", &[cam(), ban((0, 0, 0, 0))], 1.0);
    // an opaque 8-bit still: the canvas itself as the bottom layer, mixed like any layer above it
    let crd = || Spec::new(card(W, H));
    check("card only", &[crd()], 1.0);
    check("card + bar banner", &[crd(), ban(bar)], 1.0);
    check("card over the camera", &[cam(), crd()], 1.0);
    check("card at half opacity", &[Spec { opacity: 50.0, ..crd() }, ban(bar)], 1.0);
    check("card at half scale", &[crd(), ban(corner)], 0.5);
    check("card alone at a third", &[crd()], 1.0 / 3.0);
    // opacity and blend modes (every mode, over the camera and as the first layer)
    for mode in 0..Blend::ALL.len() as u32 {
        check(&format!("banner blend {mode}"), &[cam(), Spec { opacity: 70.0, blend: mode, ..ban(corner) }], 1.0);
        check(&format!("camera blend {mode} first"), &[Spec { opacity: 100.0, blend: mode, ..cam() }, ban(bar)], 1.0);
    }
    check("camera at half opacity", &[Spec { opacity: 50.0, ..cam() }, ban(bar)], 1.0);
    check("camera at zero opacity", &[Spec { opacity: 0.0, ..cam() }, ban(bar)], 1.0);
    check("banner at zero opacity", &[cam(), Spec { opacity: 0.0, ..ban(bar) }], 1.0);
    // not placed as it is, or with effects: the general path
    check("moved camera", &[Spec { motion_scale: Some(50.0), ..cam() }, ban(bar)], 1.0);
    check("scaled banner", &[cam(), Spec { motion_scale: Some(60.0), ..ban(corner) }], 1.0);
    check("camera with an effect", &[Spec { effect: Some("brightness_contrast"), ..cam() }, ban(bar)], 1.0);
    check("banner with an effect", &[cam(), Spec { effect: Some("gaussian_blur"), ..ban(bar) }], 1.0);
    // a source of another size than the sequence's
    check("bigger banner", &[cam(), Spec::new(banner(W * 2, H * 2, (0, H * 2 - 18, W * 2, H * 2)))], 1.0);
    // reduced-resolution rendering decimates every frame
    check("half scale", &[cam(), ban(bar)], 0.5);
    check("camera alone at half scale", &[cam()], 0.5);
    check("camera alone at a third", &[cam()], 1.0 / 3.0);
    check("quarter scale", &[cam(), ban(corner)], 0.25);
}

#[test]
fn which_layers_take_a_shortcut() {
    let (p, seq, map) = scene(&[Spec::new(camera(W, H)), Spec::new(banner(W, H, (0, H - 9, W, H)))]);
    let s = p.sequence(seq).expect("sequence");
    let (opts, t) = (RenderOptions::default(), FPS.tick_of(3));
    let layer = |track: usize, allow: bool| {
        item_layer_ex(&p, s, s.video_tracks[track].item_at(t).expect("clip"), t, opts, &map, LayerWant { tc: "", allow_region: allow })
    };
    // a camera frame has no alpha: opaque, the whole picture, converted when it is needed
    assert!(matches!(layer(0, true), Some(Layer::Frame { .. })));
    // alone, it stays that frame up to the monitor's bytes; under a banner it is converted
    let canvas = |specs: &[Spec]| {
        let (p, seq, map) = scene(specs);
        seq_canvas(&p, p.sequence(seq).expect("sequence"), t, opts, &map, None).frame.is_some()
    };
    assert!(canvas(&[Spec::new(camera(W, H))]));
    assert!(!canvas(&[Spec::new(camera(W, H)), Spec::new(banner(W, H, (0, H - 9, W, H)))]));
    // a banner is only its rectangle (rows H-9.. of a 96-wide picture)
    match layer(1, true) {
        Some(Layer::Region { image, x, y, .. }) => assert_eq!((x, y, image.w, image.h), (0, H - 9, W, 9)),
        _ => panic!("the banner should be a region"),
    }
    // an 8-bit still with alpha 255 everywhere (an RGB PNG, a JPEG) is opaque too: the whole
    // picture, taken as the canvas instead of mixed over a zero-filled one; one pixel that is not
    // opaque keeps it a region
    let first_layer = |spec: Spec| {
        let (p, seq, map) = scene(&[spec]);
        let s = p.sequence(seq).expect("sequence");
        item_layer_ex(&p, s, s.video_tracks[0].item_at(t).expect("clip"), t, opts, &map, LayerWant { tc: "", allow_region: true })
    };
    assert!(matches!(first_layer(Spec::new(card(W, H))), Some(Layer::Full { opaque: true, .. })));
    match first_layer(Spec::new(sticker(W, H, (0, 0, W, H)))) {
        Some(Layer::Region { image, x, y, .. }) => assert_eq!((x, y, image.w, image.h), (0, 0, W, H)),
        _ => panic!("a still with a half-transparent rim should be a region"),
    }
    // without permission every layer is a whole image, and none is known to be opaque
    assert!(matches!(layer(0, false), Some(Layer::Full { opaque: false, .. })));
    assert!(matches!(layer(1, false), Some(Layer::Full { opaque: false, .. })));
    // a transparent banner is an empty region
    let (p, seq, map) = scene(&[Spec::new(banner(W, H, (0, 0, 0, 0)))]);
    let s = p.sequence(seq).expect("sequence");
    match item_layer_ex(&p, s, s.video_tracks[0].item_at(t).expect("clip"), t, opts, &map, LayerWant { tc: "", allow_region: true }) {
        Some(Layer::Region { image, .. }) => assert_eq!((image.w, image.h, image.px.len()), (0, 0, 0)),
        _ => panic!("a transparent banner is an empty region"),
    }
    // an effect or a move keeps the clip on the general path
    for spec in [Spec { effect: Some("brightness_contrast"), ..Spec::new(camera(W, H)) }, Spec { motion_scale: Some(50.0), ..Spec::new(camera(W, H)) }] {
        let (p, seq, map) = scene(&[spec]);
        let s = p.sequence(seq).expect("sequence");
        assert!(matches!(
            item_layer_ex(&p, s, s.video_tracks[0].item_at(t).expect("clip"), t, opts, &map, LayerWant { tc: "", allow_region: true }),
            Some(Layer::Full { opaque: false, .. })
        ));
    }
}

#[test]
fn a_rectangle_mixes_like_the_padded_layer_in_every_blend_mode() {
    let (w, h) = (40usize, 30usize);
    let rect = Image { w: 11, h: 7, px: (0..11 * 7 * 4).map(|i| [0.0, 0.2, 0.9, 0.5, 0.01][i % 5] * ((i / 4 % 3) as f32 + 1.0) * 0.3).collect() };
    let base = Image { w, h, px: (0..w * h * 4).map(|i| if i % 4 == 3 { 0.8 } else { ((i * 37 % 100) as f32) / 130.0 }).collect() };
    for mode in Blend::ALL.iter().copied() {
        for (x0, y0) in [(0usize, 0usize), (13, 9), (29, 23), (35, 28)] {
            // the rectangle placed in a transparent layer of the full size
            let mut padded = Image::new(w, h);
            for ry in 0..rect.h {
                for rx in 0..rect.w {
                    if x0 + rx < w && y0 + ry < h {
                        let (s, d) = ((ry * rect.w + rx) * 4, ((y0 + ry) * w + x0 + rx) * 4);
                        padded.px[d..d + 4].copy_from_slice(&rect.px[s..s + 4]);
                    }
                }
            }
            let (mut a, mut b) = (base.clone(), base.clone());
            blend::composite(&mut a, &padded, 0.8, mode);
            blend::composite_at(&mut b, &rect, x0, y0, 0.8, mode);
            same_bits(&a, &b, &format!("{mode:?} at ({x0}, {y0})"));
        }
    }
    // a rectangle that misses the picture, or an empty one, changes nothing
    let mut c = base.clone();
    blend::composite_at(&mut c, &rect, 40, 0, 1.0, Blend::Normal);
    blend::composite_at(&mut c, &rect, 0, 30, 1.0, Blend::Normal);
    blend::composite_at(&mut c, &Image { w: 0, h: 0, px: vec![] }, 3, 3, 1.0, Blend::Normal);
    same_bits(&c, &base, "outside");
}

#[test]
fn a_region_layer_expands_to_the_whole_layer() {
    let image = Image { w: 3, h: 2, px: (0..24).map(|i| i as f32 + 1.0).collect() };
    let (full, op, bl) = Layer::Region { image, x: 2, y: 1, opacity: 0.5, blend: Blend::Multiply }.into_full(6, 4);
    assert_eq!((full.w, full.h, op, bl), (6, 4, 0.5, Blend::Multiply));
    assert_eq!(&full.px[((6 + 2) * 4)..((6 + 5) * 4)], &(1..=12).map(|i| i as f32).collect::<Vec<_>>()[..]);
    assert_eq!(&full.px[((2 * 6 + 2) * 4)..((2 * 6 + 5) * 4)], &(13..=24).map(|i| i as f32).collect::<Vec<_>>()[..]);
    assert_eq!(full.px.iter().filter(|v| **v != 0.0).count(), 24);
    // a region that sticks out is cut, not a panic
    let sticks = Image { w: 4, h: 3, px: vec![1.0; 48] };
    let (full, ..) = Layer::Region { image: sticks, x: 4, y: 2, opacity: 1.0, blend: Blend::Normal }.into_full(6, 4);
    assert_eq!(full.px.len(), 6 * 4 * 4);
    // only the two columns and two rows inside the output are copied, none wrapped into the next row
    assert_eq!(full.px.iter().filter(|v| **v == 1.0).count(), 2 * 2 * 4);
    assert!(full.px[..(2 * 6 + 4) * 4].iter().all(|v| *v == 0.0));
}

/// HDR and wide-gamut Y'CbCr on a Rec. 709 sequence is planned as a GPU layer carrying its input
/// transform, not converted to a float image on the CPU (#965: 4K HLG / PQ playback fell to a
/// third of real time), and the plan still renders what the reference renderer does.
#[test]
fn hdr_media_is_planned_for_the_gpu_with_its_colour_management() {
    use filmcraft_color::{ColorInfo, Matrix, Primaries, Range, Transfer};
    let hdr = |transfer| ColorInfo { matrix: Matrix::Bt2020Ncl, transfer, primaries: Primaries::Bt2020, range: Range::Limited };
    for (name, color) in
        [("HLG", hdr(Transfer::Hlg)), ("PQ", hdr(Transfer::Pq)), ("BT.2020 SDR", ColorInfo { primaries: Primaries::Bt2020, ..ColorInfo::REC709 })]
    {
        let f = Arc::new(VideoFrame { color, ..(*camera(W, H)).clone() });
        let (p, seq, map) = scene(&[Spec::new(f)]);
        let opts = RenderOptions::default();
        let plan = plan::plan_frame(&p, seq, Tick::ZERO, opts, plan::DeviceCaps::ALL, &map);
        let plan::FramePlan::Layers { layers, .. } = &plan else { panic!("{name}: not a layer plan") };
        assert_eq!(layers.len(), 1, "{name}");
        assert!(matches!(layers[0].frame.data, PixelData::Yuv8 { .. }), "{name}: converted on the CPU");
        assert!(layers[0].input.is_some(), "{name}: no colour management for the GPU");
        let reference = render_sequence(&p, seq, Tick::ZERO, opts, &map);
        let got = plan::execute_cpu(&plan);
        let max = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(max < 1e-4, "{name}: plan differs from the reference by {max}");
    }
}

// ---- tracks under a clip that hides them are not decoded

type Shot = (Project, ItemId, SourceMap);

/// The clip on `track` of the shot's sequence.
fn clip(s: &mut Shot, track: usize) -> &mut TrackItem {
    &mut s.0.sequence_mut(s.1).expect("sequence").video_tracks[track].items[0]
}

fn set(s: &mut Shot, track: usize, effect: &str, param: &str, v: ParamValue) {
    clip(s, track).effect_mut(effect).expect("effect").params.get_mut(param).expect("param").value = v;
}

fn video_info(p: &mut Project, item: ItemId) -> &mut filmcraft_media::VideoStreamInfo {
    p.item_mut(item).expect("item").as_media_mut().expect("media").info.video.as_mut().expect("video")
}

/// Render the shot, a card on V1 under `above`, on the CPU and through the frame plan. Both must give
/// the bits of the same shot with every file said to have alpha, which draws all its tracks. The card
/// is asked for exactly when it is not `hidden`.
fn check_card(what: &str, above: Vec<Spec>, scale: f32, edit: fn(&mut Shot), hidden: bool) {
    let mut specs = vec![Spec::new(card(W, H))];
    specs.extend(above);
    let mut shot = scene(&specs);
    let files: Vec<ItemId> = (0..specs.len()).map(|track| clip(&mut shot, track).item).collect();
    edit(&mut shot);
    let (p, seq, map) = shot;
    let mut all = p.clone();
    files.iter().for_each(|f| video_info(&mut all, *f).has_alpha = true);
    for planned in [false, true] {
        let draw = |p: &Project| {
            let asked = std::sync::Mutex::new(Vec::new());
            let sources = |id: ItemId| {
                asked.lock().expect("lock").push(id);
                map.source(id)
            };
            let (t, opts) = (FPS.tick_of(7), RenderOptions { scale, ..Default::default() });
            let img = if planned {
                plan::execute_cpu(&plan::plan_frame(p, seq, t, opts, plan::DeviceCaps::ALL, &sources))
            } else {
                render_sequence(p, seq, t, opts, &sources)
            };
            (img, asked.into_inner().expect("lock").contains(&files[0]))
        };
        let ((got, asked), (want, drawn)) = (draw(&p), draw(&all));
        assert!(drawn, "{what} (planned: {planned}): the reference draws every track");
        assert_eq!(asked, !hidden, "{what} (planned: {planned}): is the card decoded");
        same_bits(&got, &want, &format!("{what} (planned: {planned})"));
    }
}

#[test]
fn a_track_under_a_clip_that_hides_it_is_not_decoded() {
    let cam = || Spec::new(camera(W, H));
    let ten_bit = || {
        let PixelData::Yuv16 { planes, chroma, bits, .. } = banner(W, H, (0, 0, W, H)).data.clone() else { panic!("10-bit") };
        Spec::new(frame(W, H, PixelData::Yuv16 { planes, chroma, bits, alpha: None }))
    };
    let graded = || Spec { effect: Some("lumetri"), ..cam() };
    let as_is: fn(&mut Shot) = |_| {};
    let cases: Vec<(&str, Vec<Spec>, f32, fn(&mut Shot))> = vec![
        ("camera", vec![cam()], 1.0, as_is),
        ("10-bit camera", vec![ten_bit()], 1.0, as_is),
        ("three cameras", vec![cam(), ten_bit()], 1.0, as_is),
        ("still picture", vec![Spec::new(card(W, H))], 1.0, as_is),
        ("half playback resolution", vec![cam()], 0.5, as_is),
        ("twice the frame's size, fitted", vec![Spec::new(camera(W * 2, H * 2))], 1.0, as_is),
        ("enlarged", vec![Spec { motion_scale: Some(130.0), ..cam() }], 1.0, as_is),
        ("graded", vec![graded()], 1.0, |s| set(s, 1, "lumetri", "exposure", ParamValue::Float(0.7))),
        ("graded on the CPU, in a mask", vec![graded()], 1.0, |s| {
            set(s, 1, "lumetri", "sharpen", ParamValue::Float(40.0));
            clip(s, 1).effect_mut("lumetri").expect("lumetri").masks.push(Mask::new("m", MaskPath::rect(0.0, 0.0, 40.0, 30.0)));
        }),
        ("under a title", vec![cam(), Spec::new(banner(W, H, (0, H - 9, W, H)))], 1.0, |s| {
            let title = clip(s, 2).item;
            video_info(&mut s.0, title).has_alpha = true;
        }),
        ("nested", vec![cam()], 1.0, |s| {
            let settings = s.0.sequence(s.1).expect("sequence").settings.clone();
            let outer = s.0.new_sequence("outer", settings, 1, 0, None);
            let nest = s.0.make_track_item(s.1, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(48)), FPS).expect("nest");
            s.0.sequence_mut(outer).expect("outer").video_tracks[0].items.push(nest);
            s.1 = outer;
        }),
    ];
    for (what, above, scale, edit) in cases {
        check_card(what, above, scale, edit, true);
    }
}

#[test]
fn a_track_that_may_show_is_still_drawn() {
    /// A file that opens but whose frames cannot be decoded.
    struct Broken(MediaInfo);
    impl MediaSource for Broken {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            Err(filmcraft_media::MediaError::Decode("broken".into()))
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            Ok(AudioBuffer::silence(sample_rate, 2, frames))
        }
    }
    /// The file on V2 gives `frame` instead, as its proxy would.
    fn proxy(s: &mut Shot, frame: Arc<VideoFrame>) {
        let item = clip(s, 1).item;
        let info = s.2.0[&item].info().clone();
        s.2.0.insert(item, Arc::new(Still { info, frame }));
    }
    let cam = || Spec::new(camera(W, H));
    let PixelData::Rgba8(mut px) = card(W, H).data.clone() else { panic!("8-bit RGBA") };
    Arc::make_mut(&mut px)[W * H * 4 - 4..].fill(0);
    let holed = frame(W, H, PixelData::Rgba8(px));
    let as_is: fn(&mut Shot) = |_| {};
    let cases: Vec<(&str, Vec<Spec>, f32, fn(&mut Shot))> = vec![
        ("almost full opacity", vec![Spec { opacity: 99.5, ..cam() }], 1.0, as_is),
        ("fading out", vec![cam()], 1.0, |s| {
            let op = clip(s, 1).effect_mut("opacity").expect("opacity").params.get_mut("opacity").expect("opacity");
            op.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(100.0)), Keyframe::new(FPS.tick_of(20), ParamValue::Float(0.0))];
        }),
        ("Multiply", vec![Spec { blend: Blend::Multiply.index(), ..cam() }], 1.0, as_is),
        ("opacity mask", vec![cam()], 1.0, |s| {
            clip(s, 1).effect_mut("opacity").expect("opacity").masks.push(Mask::new("m", MaskPath::rect(0.0, 0.0, 40.0, 30.0)));
        }),
        ("cropped", vec![Spec { effect: Some("crop"), ..cam() }], 1.0, |s| set(s, 1, "crop", "left", ParamValue::Float(10.0))),
        ("rotated", vec![cam()], 1.0, |s| set(s, 1, "motion", "rotation", ParamValue::Float(5.0))),
        ("made smaller", vec![Spec { motion_scale: Some(99.0), ..cam() }], 1.0, as_is),
        ("half a pixel aside", vec![cam()], 1.0, |s| set(s, 1, "motion", "position", ParamValue::Vec2(Vec2::new(W as f64 / 2.0 + 0.5, H as f64 / 2.0)))),
        ("small picture with soft edges", vec![Spec::new(camera(W / 2, H / 2))], 1.0, as_is),
        ("output height rounded up", vec![cam()], 0.125, as_is),
        ("alpha the file did not report", vec![Spec::new(banner(W, H, (0, 0, W, H)))], 1.0, as_is),
        ("still picture with a clear corner", vec![Spec::new(holed)], 1.0, as_is),
        ("small proxy", vec![cam()], 1.0, |s| proxy(s, camera(W / 2, H / 2))),
        ("proxy of another shape", vec![cam()], 1.0, |s| proxy(s, camera(W, H / 2))),
        ("missing file", vec![cam()], 1.0, |s| {
            let item = clip(s, 1).item;
            s.2.0.remove(&item);
        }),
        ("broken file", vec![cam()], 1.0, |s| {
            let item = clip(s, 1).item;
            let info = s.2.0[&item].info().clone();
            s.2.0.insert(item, Arc::new(Broken(info)));
        }),
        ("clip off", vec![cam()], 1.0, |s| clip(s, 1).enabled = false),
        ("track off", vec![cam()], 1.0, |s| s.0.sequence_mut(s.1).expect("sequence").video_tracks[1].enabled = false),
        ("dissolving in", vec![cam()], 1.0, |s| {
            let to = Some(clip(s, 1).id);
            s.0.sequence_mut(s.1).expect("sequence").video_tracks[1].transitions.push(filmcraft_project::Transition {
                id: Default::default(),
                effect: find_effect("cross_dissolve").expect("dissolve").instance(),
                start: Tick::ZERO,
                duration: FPS.tick_of(12),
                from: None,
                to,
                align: Default::default(),
                reverse: false,
            });
        }),
        ("adjustment layer", vec![Spec { effect: Some("invert"), ..cam() }], 1.0, |s| {
            let kind = ItemKind::AdjustmentLayer { width: W as u32, height: H as u32, rate: FPS, duration: FPS.tick_of(48) };
            clip(s, 1).item = s.0.add_item("adjust", Label::Iris, kind, None);
        }),
        // V2 hides the card, but V3 takes its shape from it
        ("track matte", vec![cam(), Spec { effect: Some("track_matte"), ..cam() }], 1.0, |s| {
            set(s, 2, "track_matte", "matte", ParamValue::Choice(1));
        }),
    ];
    for (what, above, scale, edit) in cases {
        check_card(what, above, scale, edit, false);
    }
}

#[test]
fn a_cancelled_frame_decodes_nothing() {
    let (p, seq, _) = scene(&[Spec::new(card(W, H)), Spec::new(camera(W, H))]);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let sources = |_: ItemId| -> Option<SharedSource> { panic!("asked for media") };
    filmcraft_media::cancel::with_cancel(&cancel, || render_sequence(&p, seq, Tick::ZERO, RenderOptions::default(), &sources));
}
