//! [`working_set::frame_working_set`]: the estimate follows the decimation the renderer picks, so a
//! 4K clip scaled just over half size on a 1080-wide output costs a full 4K float image (#1443).

use super::*;
use filmcraft_media::{MediaInfo, MediaKind, VideoStreamInfo};
use filmcraft_project::{Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

use crate::working_set::frame_working_set;

const FPS: FrameRate = FrameRate::FPS_60;

fn info(w: u32, h: u32) -> MediaInfo {
    MediaInfo {
        name: "uhd".into(),
        kind: MediaKind::Movie,
        duration: Tick(10 * TICKS_PER_SECOND),
        video: Some(VideoStreamInfo {
            width: w,
            height: h,
            frame_rate: FPS,
            par: (1, 1),
            codec: "test".into(),
            pixel_format: "YUV 4:2:0 10-bit".into(),
            color: filmcraft_color::ColorInfo::SRGB_FULL,
            has_alpha: false,
            bitrate: None,
            hdr: None,
            color_assumed: None,
        }),
        audio_streams: Vec::new(),
        container: "test".into(),
        start_timecode: None,
        file_size: None,
    }
}

/// A `src`-sized clip at Motion `scale` % on V1 of a 1080 x 1920 sequence.
fn project(src: (u32, u32), scale: f64) -> (Project, ItemId) {
    let mut p = Project::new("ws");
    let clip = MediaClip {
        media: MediaRef::File { path: "uhd.mov".into() },
        info: info(src.0, src.1),
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    };
    let item = p.add_item("uhd", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let settings = SequenceSettings { width: 1080, height: 1920, frame_rate: FPS, ..Default::default() };
    let sid = p.new_sequence("s", settings, 1, 0, None);
    let mut ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(60)), FPS).unwrap();
    ti.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(scale);
    p.sequence_mut(sid).unwrap().video_tracks[0].items.push(ti);
    (p, sid)
}

/// One float RGBA image of `w` x `h`.
fn img(w: u64, h: u64) -> u64 {
    w * h * 16
}

#[test]
fn a_4k_clip_over_half_size_costs_full_resolution_float_images() {
    let at = |scale, effect: bool| {
        let (mut p, s) = project((3840, 2160), scale);
        if effect {
            let blur = filmcraft_project::effect::find_effect("gaussian_blur").unwrap().instance();
            p.sequence_mut(s).unwrap().video_tracks[0].items[0].effects.push(blur);
        }
        frame_working_set(&p, s, Tick::ZERO, RenderOptions::default())
    };
    let canvas = img(1080, 1920);
    let decoded = 3840 * 2160 * 8;
    // 50 %: decimated by two to 1920 x 1080, then placed on the output
    assert_eq!(at(50.0, false), canvas + decoded + img(1920, 1080) + canvas);
    // an effect works on a copy of the layer
    assert_eq!(at(50.0, true), canvas + decoded + 2 * img(1920, 1080) + canvas);
    // 55 %: 2112 px wanted, more than half of 3840, so the renderer keeps all of it
    assert_eq!(at(55.0, true), canvas + decoded + 2 * img(3840, 2160) + canvas);
    // five per cent more scale, nearly twice the memory
    assert!(10 * at(55.0, true) > 19 * at(50.0, true));
    // at a quarter the decimation is four
    assert_eq!(at(25.0, false), canvas + decoded + img(960, 540) + canvas);
}

#[test]
fn a_clip_that_is_the_output_as_it_is_needs_no_placed_copy() {
    // a 1080 x 1920 clip at 100 % on a 1080 x 1920 sequence: decoded and converted, nothing else
    let (p, s) = project((1080, 1920), 100.0);
    assert_eq!(frame_working_set(&p, s, Tick::ZERO, RenderOptions::default()), img(1080, 1920) + 1080 * 1920 * 8 + img(1080, 1920));
}

#[test]
fn the_output_scale_shrinks_the_estimate_like_the_render() {
    let (p, s) = project((3840, 2160), 55.0);
    let half = RenderOptions { scale: 0.5, ..Default::default() };
    // a half-size output wants 1056 px of the 3840: decimation two
    assert_eq!(frame_working_set(&p, s, Tick::ZERO, half), img(540, 960) + 3840 * 2160 * 8 + img(1920, 1080) + img(540, 960));
}

#[test]
fn empty_time_disabled_tracks_and_missing_sequences_cost_only_the_canvas_or_nothing() {
    let (mut p, s) = project((3840, 2160), 100.0);
    let canvas = img(1080, 1920);
    // past the clip: the canvas alone
    assert_eq!(frame_working_set(&p, s, FPS.tick_of(120), RenderOptions::default()), canvas);
    p.sequence_mut(s).unwrap().video_tracks[0].enabled = false;
    assert_eq!(frame_working_set(&p, s, Tick::ZERO, RenderOptions::default()), canvas);
    assert_eq!(frame_working_set(&p, ItemId(9999), Tick::ZERO, RenderOptions::default()), 0);
}

#[test]
fn hostile_sizes_saturate_instead_of_overflowing() {
    let (p, s) = project((u32::MAX, u32::MAX), 100.0);
    let ws = frame_working_set(&p, s, Tick::ZERO, RenderOptions::default());
    assert!(ws >= img(3840, 2160), "{ws}");
    let bad = RenderOptions { scale: f32::NAN, ..Default::default() };
    let _ = frame_working_set(&p, s, Tick::ZERO, bad);
}

#[test]
fn an_effect_on_a_nested_sequence_counts_its_working_copy() {
    let at = |effect: bool| {
        let (mut p, _) = project((3840, 2160), 100.0);
        let settings = SequenceSettings { width: 1080, height: 1920, frame_rate: FPS, ..Default::default() };
        // an empty nested sequence: its render is its canvas alone, smaller than canvas plus copy
        let inner = p.new_sequence("inner", settings.clone(), 1, 0, None);
        let outer = p.new_sequence("outer", settings, 1, 0, None);
        let mut ti = p.make_track_item(inner, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(60)), FPS).unwrap();
        if effect {
            ti.effects.push(filmcraft_project::effect::find_effect("gaussian_blur").unwrap().instance());
        }
        p.sequence_mut(outer).unwrap().video_tracks[0].items.push(ti);
        frame_working_set(&p, outer, Tick::ZERO, RenderOptions::default())
    };
    let canvas = img(1080, 1920);
    // the outer canvas, the nested canvas (handed back as the layer) and its placement
    assert_eq!(at(false), canvas + canvas + canvas);
    // the blur works on a copy of the nested canvas, as it does on a media layer
    assert_eq!(at(true), canvas + 2 * canvas + canvas);
}

#[test]
fn a_frame_blend_counts_the_second_picture_and_optical_flow_its_frame() {
    let at = |mode: filmcraft_project::TimeInterpolation| {
        let (mut p, s) = project((3840, 2160), 50.0);
        let ti = &mut p.sequence_mut(s).unwrap().video_tracks[0].items[0];
        // half speed: the second output frame falls halfway between two source frames
        ti.speed = 0.5;
        ti.time_interpolation = mode;
        frame_working_set(&p, s, FPS.tick_of(1), RenderOptions::default())
    };
    use filmcraft_project::TimeInterpolation as Ti;
    let (canvas, decoded, layer) = (img(1080, 1920), 3840 * 2160 * 8, img(1920, 1080));
    assert_eq!(at(Ti::FrameSampling), canvas + decoded + layer + canvas);
    // both decoded pictures and both converted ones
    assert_eq!(at(Ti::FrameBlending), canvas + 2 * decoded + 2 * layer + canvas);
    // and the in-between frame Optical Flow draws while both are alive
    assert_eq!(at(Ti::OpticalFlow), canvas + 2 * decoded + 3 * layer + canvas);
}

#[test]
fn a_multicam_clip_counts_its_angle_even_on_a_disabled_track() {
    let at = |multicam: Option<u32>| {
        let (mut p, first) = project((3840, 2160), 100.0);
        let uhd = p.sequence(first).unwrap().video_tracks[0].items[0].clone();
        let settings = SequenceSettings { width: 1080, height: 1920, frame_rate: FPS, ..Default::default() };
        // angle 1 is a 4K clip on a disabled track
        let inner = p.new_sequence("inner", settings.clone(), 2, 0, None);
        let iseq = p.sequence_mut(inner).unwrap();
        iseq.video_tracks[1].items.push(uhd);
        iseq.video_tracks[1].enabled = false;
        let outer = p.new_sequence("outer", settings, 1, 0, None);
        let mut ti = p.make_track_item(inner, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(60)), FPS).unwrap();
        ti.multicam = multicam.map(|angle| filmcraft_project::multicam::MulticamSel { enabled: true, angle });
        p.sequence_mut(outer).unwrap().video_tracks[0].items.push(ti);
        frame_working_set(&p, outer, Tick::ZERO, RenderOptions::default())
    };
    let canvas = img(1080, 1920);
    let clip = 3840 * 2160 * 8 + img(3840, 2160) + canvas;
    // a plain nest leaves the disabled track out: the outer canvas, the nested one and its placement
    assert_eq!(at(None), canvas + canvas + canvas);
    // the multi-camera clip draws angle 1 whether or not its track is enabled
    assert_eq!(at(Some(1)), canvas + (canvas + clip) + canvas);
    // angle 0 is the empty track, and an angle with no track draws an empty nested canvas
    assert_eq!(at(Some(0)), canvas + canvas + canvas);
    assert_eq!(at(Some(7)), canvas + canvas + canvas);
}

#[test]
fn a_graphic_with_effects_counts_its_working_copy() {
    let at = |effect: bool| {
        let (mut p, s) = project((3840, 2160), 100.0);
        let g = p.add_item("G", Label::Rose, ItemKind::Graphic { width: 1080, height: 1920, rate: FPS }, None);
        let mut ti = p.make_track_item(g, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(60)), FPS).unwrap();
        if effect {
            ti.effects.push(filmcraft_project::effect::find_effect("gaussian_blur").unwrap().instance());
        }
        let seq = p.sequence_mut(s).unwrap();
        seq.video_tracks[0].items.clear();
        seq.video_tracks[0].items.push(ti);
        frame_working_set(&p, s, Tick::ZERO, RenderOptions::default())
    };
    let canvas = img(1080, 1920);
    // the graphic at its layer size and its placement
    assert_eq!(at(false), canvas + canvas + canvas);
    // the blur works on a copy of the rasterised graphic, as it does on a media layer
    assert_eq!(at(true), canvas + 2 * canvas + canvas);
}

#[test]
fn the_decoded_picture_covers_16_bit_4_4_4_with_alpha() {
    // the largest picture a decoder hands back: four full-resolution u16 planes, 8 bytes a pixel
    let (w, h) = (1080usize, 1920usize);
    let plane = || std::sync::Arc::new(vec![0u16; w * h]);
    let largest =
        filmcraft_frame::PixelData::Yuv16 { planes: [plane(), plane(), plane()], chroma: filmcraft_frame::Chroma::C444, bits: 10, alpha: Some(plane()) };
    let held = match largest {
        filmcraft_frame::PixelData::Yuv16 { planes, alpha, .. } => (planes.iter().map(|p| p.len()).sum::<usize>() + alpha.map_or(0, |a| a.len())) * 2,
        _ => 0,
    };
    // a clip that is the output as it is: the canvas, its decoded picture and its float image
    let (p, s) = project((1080, 1920), 100.0);
    let decoded = frame_working_set(&p, s, Tick::ZERO, RenderOptions::default()) - 2 * img(1080, 1920);
    assert!(decoded >= held as u64, "{decoded} < {held}");
}

#[test]
fn a_float_image_sequence_counts_its_float_frames() {
    // OpenEXR, Radiance HDR and DNG sequences decode every frame to f32 RGBA, 16 bytes a pixel
    let (w, h) = (1080u32, 1920u32);
    let held = filmcraft_frame::VideoFrame::transparent_f32(w, h).byte_size() as u64;
    let (mut p, s) = project((w, h), 100.0);
    let id = p.sequence(s).unwrap().video_tracks[0].items[0].item;
    let Some(ItemKind::Media(m)) = p.item_mut(id).map(|i| &mut i.kind) else { panic!("media item") };
    m.info.kind = MediaKind::ImageSequence;
    m.info.video.as_mut().unwrap().pixel_format = "RGBA 16-bit float".into();
    // the output as it is: the canvas, the decoded frame and its float image
    let decoded = frame_working_set(&p, s, Tick::ZERO, RenderOptions::default()) - 2 * img(1080, 1920);
    assert!(decoded >= held, "{decoded} < {held}");
}

#[test]
fn an_adjustment_layer_motion_leaves_uncovered_counts_its_region() {
    let at = |scale: f64| {
        let (mut p, s) = project((1080, 1920), 100.0);
        let a = p.add_item(
            "Adjustment Layer",
            Label::Lavender,
            ItemKind::AdjustmentLayer { width: 1080, height: 1920, rate: FPS, duration: FPS.tick_of(60) },
            None,
        );
        let mut ti = p.make_track_item(a, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FPS.tick_of(60)), FPS).unwrap();
        ti.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(scale);
        let seq = p.sequence_mut(s).unwrap();
        seq.video_tracks[0].items.clear();
        seq.video_tracks[0].items.push(ti);
        frame_working_set(&p, s, Tick::ZERO, RenderOptions::default())
    };
    let canvas = img(1080, 1920);
    // covering the output: the picture below, its adjusted copy and the opacity weight
    assert_eq!(at(100.0), canvas + 3 * canvas);
    // at half size it also holds the output-sized region and, while that is built, the
    // frame-sized image it is transformed from (larger than the f32 coverage read from it)
    assert_eq!(at(50.0), canvas + 3 * canvas + canvas + canvas);
}

#[test]
fn a_subclip_frame_blend_is_estimated_at_its_parent_media_rate() {
    // a 24 fps file on a sequence at the default 23.976: `ProjectItem::frame_rate` gives a subclip
    // the default too, but the renderer blends at the parent's 24 fps (`media_interpolation`)
    let rate = FrameRate::default();
    assert_ne!(rate, FrameRate::FPS_24);
    let at = |mode: filmcraft_project::TimeInterpolation| {
        let (mut p, first) = project((3840, 2160), 50.0);
        let media = p.sequence(first).unwrap().video_tracks[0].items[0].item;
        let Some(ItemKind::Media(m)) = p.item_mut(media).map(|i| &mut i.kind) else { panic!("media item") };
        m.info.video.as_mut().unwrap().frame_rate = FrameRate::FPS_24;
        let span = TimeRange::new(Tick::ZERO, Tick(5 * TICKS_PER_SECOND));
        let sub = p.add_item("sub", Label::Iris, ItemKind::Subclip { parent: media, range: span, restrict_trims: false }, None);
        let settings = SequenceSettings { width: 1080, height: 1920, frame_rate: rate, ..Default::default() };
        let s = p.new_sequence("s24", settings, 1, 0, None);
        let mut ti = p.make_track_item(sub, TrackKind::Video, Tick::ZERO, span, rate).unwrap();
        ti.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(50.0);
        ti.time_interpolation = mode;
        p.sequence_mut(s).unwrap().video_tracks[0].items.push(ti);
        // frame 12 at 23.976 is source frame 12.012 at 24 fps: between two source frames
        frame_working_set(&p, s, rate.tick_of(12), RenderOptions::default())
    };
    use filmcraft_project::TimeInterpolation as Ti;
    let (canvas, decoded, layer) = (img(1080, 1920), 3840 * 2160 * 8, img(1920, 1080));
    assert_eq!(at(Ti::FrameSampling), canvas + decoded + layer + canvas);
    // both decoded pictures and both converted ones, as the renderer holds them
    assert_eq!(at(Ti::FrameBlending), canvas + 2 * decoded + 2 * layer + canvas);
}
