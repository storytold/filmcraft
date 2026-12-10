//! Stills with an embedded colour profile (Adobe RGB, Display P3: iPhone JPEGs) render in the
//! profile's colours instead of as sRGB numbers (#5831), whatever the format stores the profile in
//! (JPEG, PNG, Photoshop, Y'CbCr TIFF) and in every frame of an image sequence. A colour space set in
//! Interpret Footage wins over the profile: the stored numbers are read in that space alone.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use craft_cms::{Builtin, Intent, Transform};
use filmcraft_color::ColorSpace;
use filmcraft_frame::PixelData;
use filmcraft_media::sequence::ImageSequenceSource;
use filmcraft_media::still::{StillSource, decode_raster};
use filmcraft_media::{FrameRequest, SharedSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_render::{RenderOptions, SourceMap, render_item, render_sequence};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use image::{ExtendedColorType, ImageEncoder};

/// The stored numbers of sRGB red 220 60 40 in Adobe RGB, and a grey and a green.
const PIXELS: [[u8; 3]; 3] = [[190, 62, 45], [128, 128, 128], [60, 160, 70]];

fn icc(b: Builtin) -> Vec<u8> {
    b.profile().to_bytes().to_vec()
}

/// A one-row RGB PNG of `px`, with `icc` embedded when given.
fn png(px: &[[u8; 3]], icc: Option<Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::png::PngEncoder::new(&mut out);
    if let Some(icc) = icc {
        enc.set_icc_profile(icc).expect("PNG takes a profile");
    }
    enc.write_image(px.as_flattened(), px.len() as u32, 1, ExtendedColorType::Rgb8).unwrap();
    out
}

/// A one-row JPEG of `px` (best quality), with `icc` embedded.
fn jpeg(px: &[[u8; 3]], icc: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 100);
    enc.set_icc_profile(icc).expect("JPEG takes a profile");
    enc.write_image(px.as_flattened(), px.len() as u32, 1, ExtendedColorType::Rgb8).unwrap();
    out
}

/// A one-row 8-bit RGB Photoshop document of `px` (raw composite) with `icc` as its ICC profile
/// resource (1039).
fn psd(px: &[[u8; 3]], icc: Vec<u8>) -> Vec<u8> {
    let mut v = b"8BPS".to_vec();
    v.extend(1u16.to_be_bytes());
    v.extend([0; 6]);
    v.extend(3u16.to_be_bytes());
    v.extend(1u32.to_be_bytes());
    v.extend((px.len() as u32).to_be_bytes());
    v.extend(8u16.to_be_bytes());
    v.extend(3u16.to_be_bytes());
    v.extend(0u32.to_be_bytes());
    let mut res = b"8BIM".to_vec();
    res.extend(1039u16.to_be_bytes());
    res.extend([0, 0]);
    res.extend((icc.len() as u32).to_be_bytes());
    res.extend(&icc);
    if icc.len() % 2 == 1 {
        res.push(0);
    }
    v.extend((res.len() as u32).to_be_bytes());
    v.extend(res);
    v.extend(0u32.to_be_bytes());
    v.extend(0u16.to_be_bytes());
    for c in 0..3 {
        v.extend(px.iter().map(|p| p[c]));
    }
    v
}

/// A one-row, uncompressed, unsubsampled Y'CbCr TIFF (little-endian) of the Y'CbCr triples `ycc`,
/// with `icc` in its ICC profile tag (34675).
fn ycbcr_tiff(ycc: &[[u8; 3]], icc: Vec<u8>) -> Vec<u8> {
    let data = ycc.as_flattened().to_vec();
    let w = ycc.len() as u32;
    // (tag, type, count, value bytes); types 3 SHORT, 4 LONG, 7 UNDEFINED
    let short = |v: &[u16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    let long = |v: u32| v.to_le_bytes().to_vec();
    let entries: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (256, 4, 1, long(w)),
        (257, 4, 1, long(1)),
        (258, 3, 3, short(&[8, 8, 8])),
        (259, 3, 1, short(&[1])),
        (262, 3, 1, short(&[6])),
        (273, 4, 1, Vec::new()), // patched below
        (277, 3, 1, short(&[3])),
        (278, 4, 1, long(1)),
        (279, 4, 1, long(data.len() as u32)),
        (530, 3, 2, short(&[1, 1])),
        (34675, 7, icc.len() as u32, icc),
    ];
    let ifd_len = 2 + 12 * entries.len() as u32 + 4;
    let data_at = 8 + ifd_len;
    let mut values_at = data_at + data.len() as u32;
    let mut ifd = (entries.len() as u16).to_le_bytes().to_vec();
    let mut values = Vec::new();
    for (tag, ty, count, bytes) in entries {
        let mut bytes = if tag == 273 { long(data_at) } else { bytes };
        ifd.extend(tag.to_le_bytes());
        ifd.extend(ty.to_le_bytes());
        ifd.extend(count.to_le_bytes());
        if bytes.len() <= 4 {
            bytes.resize(4, 0);
            ifd.extend(bytes);
        } else {
            ifd.extend(values_at.to_le_bytes());
            values_at += bytes.len() as u32;
            values.extend(bytes);
        }
    }
    ifd.extend(0u32.to_le_bytes());
    let mut out = b"II*\0".to_vec();
    out.extend(8u32.to_le_bytes());
    out.extend(ifd);
    out.extend(data);
    out.extend(values);
    out
}

/// The stored RGB numbers of the still the decoders make of `bytes`.
fn stored(name: &str, bytes: &[u8]) -> Vec<[u8; 3]> {
    decode_raster(name, bytes).unwrap().rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]]).collect()
}

/// `stored` read as sRGB: linear light.
fn as_srgb(stored: &[[u8; 3]]) -> Vec<[f32; 3]> {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    stored.iter().map(|p| p.map(lin)).collect()
}

/// `stored` in the space of profile `b`, converted to linear sRGB by craft-cms (the reference), the
/// colours outside Rec. 709 desaturated into it as for wide-gamut video on a Rec. 709 sequence.
fn converted(b: Builtin, stored: &[[u8; 3]]) -> Vec<[f32; 3]> {
    let l = filmcraft_color::Gamut::Bt709.luma().map(|v| v as f32);
    let t = Transform::new(b.profile(), Builtin::LinearSrgb.profile(), Intent::RelativeColorimetric, false).unwrap();
    stored
        .iter()
        .map(|p| {
            let mut o = [0.0; 3];
            t.eval(&p.map(|v| v as f32 / 255.0), &mut o).unwrap();
            filmcraft_color::transform::desaturate_into_gamut(o, l)
        })
        .collect()
}

/// The first row of `src` as the Source monitor renders it at media time `t` (linear Rec. 709), with
/// `interpret` as its Interpret Footage colour space.
fn rendered_at(src: SharedSource, interpret: Option<ColorSpace>, t: Tick) -> Vec<[f32; 3]> {
    let mut p = Project::new("p");
    let clip = MediaClip {
        media: MediaRef::File { path: "photo".into() },
        info: src.info().clone(),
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
    let id = p.add_item("photo", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    if let ItemKind::Media(m) = &mut p.item_mut(id).unwrap().kind {
        m.interpret.color_space = interpret;
    }
    let mut map = SourceMap::default();
    map.0.insert(id, src);
    let img = render_item(&p, id, t, 1.0, &map).unwrap();
    (0..img.w).map(|x| img.get(x, 0)).map(|c| [c[0], c[1], c[2]]).collect()
}

fn rendered(src: SharedSource, interpret: Option<ColorSpace>) -> Vec<[f32; 3]> {
    rendered_at(src, interpret, Tick::ZERO)
}

fn still(name: &str, bytes: &[u8]) -> SharedSource {
    Arc::new(StillSource::decode(name, bytes).unwrap())
}

fn assert_near(got: &[[f32; 3]], want: &[[f32; 3]], tol: f32, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    let ok = got.iter().flatten().zip(want.iter().flatten()).all(|(g, w)| (g - w).abs() <= tol);
    assert!(ok, "{what}: {got:?}, want {want:?}");
}

/// The pixels of a still's frame are the stored numbers: the decoder converts nothing.
fn assert_frame_is_stored(src: &SharedSource, t: Tick, stored: &[[u8; 3]], what: &str) {
    let f = src.video_frame(FrameRequest { time: t, scale: 1.0 }).unwrap();
    let PixelData::Rgba8(d) = &f.data else { panic!("{what}: not RGBA8") };
    let got: Vec<[u8; 3]> = d.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]]).collect();
    assert_eq!(got, stored, "{what}: the decoded frame keeps the stored numbers");
}

#[test]
fn a_still_with_an_embedded_profile_renders_in_its_colours() {
    for (what, b, name, bytes) in [
        ("Adobe RGB PNG", Builtin::AdobeRgbCompat, "photo.png", png(&PIXELS, Some(icc(Builtin::AdobeRgbCompat)))),
        ("Display P3 JPEG", Builtin::DisplayP3, "IMG_0001.jpg", jpeg(&PIXELS, icc(Builtin::DisplayP3))),
    ] {
        let numbers = stored(name, &bytes);
        let src = still(name, &bytes);
        let got = rendered(src.clone(), None);
        assert_near(&got, &converted(b, &numbers), 0.004, what);
        assert!((got[0][0] - as_srgb(&numbers)[0][0]).abs() > 0.05, "{what}: red is more saturated than its numbers read as sRGB: {got:?}");
        assert_frame_is_stored(&src, Tick::ZERO, &numbers, what);
    }
}

#[test]
fn no_profile_an_srgb_or_a_damaged_profile_renders_the_stored_numbers_as_srgb() {
    let mut damaged = icc(Builtin::AdobeRgbCompat);
    damaged.truncate(60);
    for (what, profile) in [("none", None), ("sRGB", Some(icc(Builtin::Srgb))), ("damaged", Some(damaged))] {
        let got = rendered(still("photo.png", &png(&PIXELS, profile)), None);
        assert_near(&got, &as_srgb(&PIXELS), 0.002, what);
    }
}

#[test]
fn interpret_footage_wins_over_an_embedded_profile() {
    let adobe = png(&PIXELS, Some(icc(Builtin::AdobeRgbCompat)));
    // no override: the profile's colours
    assert_near(&rendered(still("photo.png", &adobe), None), &converted(Builtin::AdobeRgbCompat, &PIXELS), 0.004, "profile");
    // an override reads the stored numbers in its space alone, converted once
    assert_near(&rendered(still("photo.png", &adobe), Some(ColorSpace::Srgb)), &as_srgb(&PIXELS), 0.002, "sRGB override");
    let plain = rendered(still("photo.png", &png(&PIXELS, None)), Some(ColorSpace::P3D65));
    assert_near(&rendered(still("photo.png", &adobe), Some(ColorSpace::P3D65)), &plain, 1e-6, "P3 override");
}

#[test]
fn photoshop_and_ycbcr_tiff_profiles_are_honoured() {
    let ycc = [[100, 110, 180], [128, 128, 128], [130, 90, 100]];
    for (what, name, bytes) in
        [("PSD", "art.psd", psd(&PIXELS, icc(Builtin::AdobeRgbCompat))), ("Y'CbCr TIFF", "scan.tif", ycbcr_tiff(&ycc, icc(Builtin::AdobeRgbCompat)))]
    {
        let numbers = stored(name, &bytes);
        let got = rendered(still(name, &bytes), None);
        assert_near(&got, &converted(Builtin::AdobeRgbCompat, &numbers), 0.004, what);
        assert!(got.iter().zip(as_srgb(&numbers)).any(|(g, s)| (g[0] - s[0]).abs() > 0.02), "{what}: converted: {got:?}");
    }
}

#[test]
fn an_image_sequence_renders_every_frame_with_its_profile() {
    let frames: Vec<Vec<u8>> = (0..3u8).map(|i| png(&[PIXELS[0], [i * 40, 128, 128]], Some(icc(Builtin::AdobeRgbCompat)))).collect();
    static READS: OnceLock<AtomicUsize> = OnceLock::new();
    let reads = READS.get_or_init(|| AtomicUsize::new(0));
    let loader_frames = frames.clone();
    let loader: filmcraft_media::sequence::FrameLoader = Arc::new(move |path: &str| {
        reads.fetch_add(1, Ordering::SeqCst);
        let i: usize = path.trim_start_matches("f").trim_end_matches(".png").parse().unwrap();
        Ok(loader_frames[i].clone())
    });
    let paths = (0..3).map(|i| Some(format!("f{i}.png"))).collect();
    let rate = FrameRate::FPS_24;
    let src: SharedSource = Arc::new(ImageSequenceSource::new("f.png", paths, rate, loader).unwrap());
    for i in [0, 2] {
        let t = rate.tick_of(i);
        let numbers = stored("f.png", &frames[i as usize]);
        assert_near(&rendered_at(src.clone(), None, t), &converted(Builtin::AdobeRgbCompat, &numbers), 0.004, &format!("frame {i}"));
        assert_frame_is_stored(&src, t, &numbers, &format!("frame {i}"));
    }
    // each frame file is read once: the profile is not looked for again per frame
    assert_eq!(reads.load(Ordering::SeqCst), 2, "the first frame at open, then frame 2");
}

/// A project with `src` alone on a sequence of its size with colour pipeline `pipe` and
/// `interpret` as its Interpret Footage colour space.
fn sequence_of(src: SharedSource, pipe: filmcraft_color::ColorPipeline, interpret: Option<ColorSpace>) -> (Project, filmcraft_project::ItemId, SourceMap) {
    let mut p = Project::new("p");
    let info = src.info().clone();
    let (w, h) = info.video.as_ref().map(|v| (v.width, v.height)).unwrap();
    let clip = MediaClip {
        media: MediaRef::File { path: "photo".into() },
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
    };
    let id = p.add_item("photo", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    if let ItemKind::Media(m) = &mut p.item_mut(id).unwrap().kind {
        m.interpret.color_space = interpret;
    }
    let rate = FrameRate::FPS_24;
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, color: pipe, ..Default::default() }, 1, 0, None);
    let mut ti = p.make_track_item(id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(10)), rate).unwrap();
    ti.scale_to_frame = true;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
    let mut map = SourceMap::default();
    map.0.insert(id, src);
    (p, seq, map)
}

/// `src` alone on a sequence of its size with colour pipeline `pipe`: the first row rendered.
fn on_a_sequence(src: SharedSource, pipe: filmcraft_color::ColorPipeline) -> Vec<[f32; 3]> {
    let (p, seq, map) = sequence_of(src, pipe, None);
    let img = render_sequence(&p, seq, Tick::ZERO, RenderOptions::default(), &map);
    (0..img.w).map(|x| img.get(x, 0)).map(|c| [c[0], c[1], c[2]]).collect()
}

/// A still read through its embedded profile, or through a P3 set in Interpret Footage, is planned
/// as a GPU layer of its stored 8-bit numbers carrying the conversion, not converted to a float
/// image on the CPU every frame: the texture stays cached by source, and the plan renders what the
/// reference renderer does.
#[test]
fn a_still_read_through_a_profile_is_planned_for_the_gpu() {
    use filmcraft_render::plan::{self, DeviceCaps, FramePlan};
    let pipe = filmcraft_color::ColorPipeline::REC709;
    for (what, name, bytes, interpret) in [
        ("Adobe RGB PNG", "photo.png", png(&PIXELS, Some(icc(Builtin::AdobeRgbCompat))), None),
        ("Display P3 JPEG", "IMG_0001.jpg", jpeg(&PIXELS, icc(Builtin::DisplayP3)), None),
        ("P3 in Interpret Footage", "photo.png", png(&PIXELS, None), Some(ColorSpace::P3D65)),
    ] {
        let (p, seq, map) = sequence_of(still(name, &bytes), pipe, interpret);
        let opts = RenderOptions::default();
        let plan = plan::plan_frame(&p, seq, Tick::ZERO, opts, DeviceCaps::ALL, &map);
        let FramePlan::Layers { layers, .. } = &plan else { panic!("{what}: not a layer plan") };
        assert_eq!(layers.len(), 1, "{what}");
        assert!(matches!(layers[0].frame.data, PixelData::Rgba8(_)), "{what}: converted on the CPU");
        assert!(layers[0].input.as_ref().is_some_and(|t| t.gpu_params_after_table().is_some()), "{what}: no colour management for the GPU");
        let reference = render_sequence(&p, seq, Tick::ZERO, opts, &map);
        let got = plan::execute_cpu(&plan);
        let max = got.px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(max < 1e-5, "{what}: plan differs from the reference by {max}");
        // and the conversion is not the default decode
        assert!((got.px[0] - as_srgb(&stored(name, &bytes))[0][0]).abs() > 0.02, "{what}: converted: {:?}", &got.px[..4]);
    }
}

#[test]
fn a_still_on_a_sequence_is_converted_in_every_working_space() {
    // the sRGB numbers of the Adobe RGB colours: the same colours with no profile
    let enc = |l: f32| {
        let v = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let srgb: Vec<[u8; 3]> = converted(Builtin::AdobeRgbCompat, &PIXELS).iter().map(|c| c.map(enc)).collect();
    let adobe = png(&PIXELS, Some(icc(Builtin::AdobeRgbCompat)));
    let plain = png(&srgb, None);
    for (what, pipe) in [
        ("Rec. 709", filmcraft_color::ColorPipeline::REC709),
        ("wide gamut", filmcraft_color::ColorPipeline { wide_gamut: true, ..filmcraft_color::ColorPipeline::REC709 }),
        ("Rec. 2100 PQ", filmcraft_color::ColorPipeline { working: filmcraft_color::WorkingSpace::Rec2100Pq, ..filmcraft_color::ColorPipeline::REC709 }),
    ] {
        let got = on_a_sequence(still("photo.png", &adobe), pipe);
        let want = on_a_sequence(still("photo.png", &plain), pipe);
        let ok = got.iter().flatten().zip(want.iter().flatten()).all(|(g, w)| (g - w).abs() <= 0.004 + 0.02 * w.abs());
        assert!(ok, "{what}: {got:?}, want {want:?}");
        assert!((got[0][0] - on_a_sequence(still("photo.png", &png(&PIXELS, None)), pipe)[0][0]).abs() > 0.02, "{what}: converted");
    }
}
