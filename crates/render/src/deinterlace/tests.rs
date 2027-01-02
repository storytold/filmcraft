use super::*;
use filmcraft_frame::Chroma;

const ALL: [Method; 4] = [Method::LineDoubling, Method::FieldBlend, Method::EdgeInterpolation, Method::MotionAdaptive];

fn settings(method: Method, keep: Field) -> Settings {
    Settings { method, keep, threshold: 10.0 }
}

fn yuv8(w: usize, h: usize, luma: Vec<u8>) -> VideoFrame {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    VideoFrame {
        width: w as u32,
        height: h as u32,
        data: PixelData::Yuv8 { planes: [Arc::new(luma), Arc::new(vec![128; cw * ch]), Arc::new(vec![128; cw * ch])], chroma: Chroma::C420, alpha: None },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    }
}

fn luma(f: &VideoFrame) -> &[u8] {
    match &f.data {
        PixelData::Yuv8 { planes, .. } => planes[0].as_slice(),
        _ => &[],
    }
}

/// The picture of one instant: a bright bar at `bar` in the top half, a diagonal step edge in the
/// bottom half (the same at every instant).
fn instant(w: usize, h: usize, bar: usize) -> Vec<u8> {
    let mut v = vec![30u8; w * h];
    for y in 0..h {
        for x in 0..w {
            v[y * w + x] = if y < h / 2 {
                if (bar..bar + 3).contains(&x) { 230 } else { 30 }
            } else if x < y - h / 2 + w / 4 {
                200
            } else {
                50
            };
        }
    }
    v
}

/// An interlaced frame: the even rows from the instant with the bar at `x0`, the odd rows from the
/// one `k` columns on.
fn interlaced(w: usize, h: usize, x0: usize, k: usize) -> VideoFrame {
    let (a, b) = (instant(w, h, x0), instant(w, h, x0 + k));
    yuv8(w, h, (0..w * h).map(|i| if (i / w).is_multiple_of(2) { a[i] } else { b[i] }).collect())
}

/// Mean comb (distance from the mean of the neighbouring rows) over rows `rows` of the luma plane.
fn comb(f: &VideoFrame, rows: std::ops::Range<usize>) -> f32 {
    let (w, l) = (f.width as usize, luma(f));
    let mut sum = 0.0;
    for y in rows.clone() {
        for x in 0..w {
            let (a, c, b) = (f32::from(l[(y - 1) * w + x]), f32::from(l[y * w + x]), f32::from(l[(y + 1) * w + x]));
            sum += (c - (a + b) / 2.0).abs();
        }
    }
    sum / (rows.len() * w) as f32
}

const W: usize = 48;
const H: usize = 48;

#[test]
fn every_method_reduces_combing_on_motion() {
    let f = interlaced(W, H, 10, 6);
    let before = comb(&f, 3..H / 2 - 3);
    assert!(before > 20.0, "the synthetic frame combs: {before}");
    for m in ALL {
        let out = deinterlace(&f, None, None, settings(m, Field::Upper));
        assert!(comb(&out, 3..H / 2 - 3) < before * 0.5, "{m:?}");
        assert_eq!((out.width, out.height), (f.width, f.height));
    }
}

#[test]
fn line_doubling_keeps_the_dominant_field_rows() {
    let f = interlaced(W, H, 10, 6);
    for (field, parity) in [(Field::Upper, 0), (Field::Lower, 1)] {
        let out = deinterlace(&f, None, None, settings(Method::LineDoubling, field));
        for y in (parity..H).step_by(2) {
            assert_eq!(luma(&out)[y * W..(y + 1) * W], luma(&f)[y * W..(y + 1) * W], "row {y} kept for {field:?}");
        }
    }
}

#[test]
fn swapping_field_order_changes_the_output() {
    let f = interlaced(W, H, 10, 6);
    for m in [Method::LineDoubling, Method::EdgeInterpolation, Method::MotionAdaptive] {
        let up = deinterlace(&f, None, None, settings(m, Field::Upper));
        let low = deinterlace(&f, None, None, settings(m, Field::Lower));
        let moving = |o: &VideoFrame| luma(o)[2 * W..(H / 2 - 2) * W].to_vec();
        assert_ne!(moving(&up), moving(&low), "{m:?}");
    }
}

#[test]
fn motion_adaptive_keeps_static_areas_intact() {
    // a still scene (both fields show the same instant, neighbours the same): untouched everywhere
    let still = interlaced(W, H, 10, 0);
    let out = deinterlace(&still, Some(&still), Some(&still), settings(Method::MotionAdaptive, Field::Upper));
    assert_eq!(luma(&out)[..(H - 2) * W], luma(&still)[..(H - 2) * W]);

    // a mixed scene: the still half is as it was, the moving half is not
    let mixed = interlaced(W, H, 10, 6);
    let out = deinterlace(&mixed, None, None, settings(Method::MotionAdaptive, Field::Upper));
    let rows = |f: &VideoFrame, a: usize, b: usize| luma(f)[a * W..b * W].to_vec();
    assert_eq!(rows(&out, H / 2 + 2, H - 2), rows(&mixed, H / 2 + 2, H - 2));
    assert_ne!(rows(&out, 2, H / 2 - 2), rows(&mixed, 2, H / 2 - 2));

    // a moving bar with a still one-row line beside it, both neighbours read: the line is kept (its
    // row is the same in all three pictures), the bar is rebuilt
    let line = |mut f: VideoFrame| {
        if let PixelData::Yuv8 { planes, .. } = &mut f.data {
            Arc::make_mut(&mut planes[0])[5 * W + 30..5 * W + 44].fill(220);
        }
        f
    };
    let (p, c, n) = (line(interlaced(W, H, 4, 6)), line(interlaced(W, H, 10, 6)), line(interlaced(W, H, 16, 6)));
    let out = deinterlace(&c, Some(&p), Some(&n), settings(Method::MotionAdaptive, Field::Upper));
    assert_eq!(&luma(&out)[5 * W + 30..5 * W + 44], &[220u8; 14][..], "the still line is kept");
    assert_ne!(luma(&out)[2 * W..(H / 2 - 2) * W], luma(&c)[2 * W..(H / 2 - 2) * W], "the moving bar is rebuilt");
}

/// Motion that only the kept field shows is motion: the missing row is the same in the frames before
/// and after and in this one, but the rows around it are not, so the line is rebuilt, not woven.
#[test]
fn motion_adaptive_rebuilds_a_row_that_only_the_kept_field_shows_moving() {
    let (p, mut c, n) = (interlaced(W, H, 0, 6), interlaced(W, H, 10, 6), interlaced(W, H, 20, 6));
    // Make the spatial score at (11, 7) zero: the kept-field samples above and below read 230 like
    // the neighbouring kept rows, while the missing odd rows read 30 in all three pictures.
    if let PixelData::Yuv8 { planes, .. } = &mut c.data {
        let luma = Arc::make_mut(&mut planes[0]);
        luma[5 * W + 11] = 230;
        luma[9 * W + 11] = 230;
    }
    assert_eq!((luma(&p)[7 * W + 11], luma(&c)[7 * W + 11], luma(&n)[7 * W + 11]), (30, 30, 30));
    assert_eq!((luma(&c)[5 * W + 11], luma(&c)[6 * W + 11], luma(&c)[8 * W + 11], luma(&c)[9 * W + 11]), (230, 230, 230, 230));
    let still = deinterlace(&c, None, None, settings(Method::MotionAdaptive, Field::Upper));
    assert_eq!(luma(&still)[7 * W + 11], 30, "with no references the zero spatial score leaves the row woven");
    let out = deinterlace(&c, Some(&p), Some(&n), settings(Method::MotionAdaptive, Field::Upper));
    assert!(luma(&out)[7 * W + 11] > 100, "rebuilt from the rows around it: {}", luma(&out)[7 * W + 11]);
}

/// A picture that moved before and stopped: the frames before and after are as combed as this one, so
/// nothing changes between them, but the comb is there and is rebuilt, not woven.
#[test]
fn motion_adaptive_rebuilds_a_combed_frame_repeated_around_it() {
    let c = interlaced(W, H, 10, 6);
    let out = deinterlace(&c, Some(&c), Some(&c), settings(Method::MotionAdaptive, Field::Upper));
    let rows = 2..H / 2 - 2;
    assert!(comb(&c, rows.clone()) > 5.0, "setup: the frame is combed: {}", comb(&c, rows.clone()));
    assert!(comb(&out, rows.clone()) < comb(&c, rows) / 4.0, "rebuilt, not woven: {}", comb(&out, 2..H / 2 - 2));
}

#[test]
fn motion_adaptive_threshold_zero_equals_edge_interpolation() {
    let f = interlaced(W, H, 10, 6);
    let (p, n) = (interlaced(W, H, 8, 6), interlaced(W, H, 12, 6));
    let adaptive = deinterlace(&f, Some(&p), Some(&n), Settings { threshold: 0.0, ..settings(Method::MotionAdaptive, Field::Lower) });
    let edge = deinterlace(&f, None, None, settings(Method::EdgeInterpolation, Field::Lower));
    assert_eq!(luma(&adaptive), luma(&edge));
}

/// Total distance of the rebuilt (odd) rows from the picture both fields were cut from.
fn rebuilt_error(out: &VideoFrame, truth: &[u8]) -> u32 {
    (0..H).filter(|y| y % 2 == 1).flat_map(|y| (0..W).map(move |x| (y, x))).map(|(y, x)| u32::from(luma(out)[y * W + x].abs_diff(truth[y * W + x]))).sum()
}

#[test]
fn edge_interpolation_staircases_less_than_line_doubling_on_a_diagonal() {
    let truth = instant(W, H, 10);
    let f = yuv8(W, H, truth.clone());
    let line = rebuilt_error(&deinterlace(&f, None, None, settings(Method::LineDoubling, Field::Upper)), &truth);
    let edge = rebuilt_error(&deinterlace(&f, None, None, settings(Method::EdgeInterpolation, Field::Upper)), &truth);
    assert!(edge < line, "edge {edge} vs line doubling {line}");
}

#[test]
fn edge_interpolation_stays_between_vertical_neighbours() {
    let mut seed = 12345u32;
    let noise: Vec<u8> = (0..W * H)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    let f = yuv8(W, H, noise.clone());
    let out = deinterlace(&f, None, None, settings(Method::EdgeInterpolation, Field::Upper));
    for y in (1..H - 1).step_by(2) {
        for x in 0..W {
            let (a, b) = (noise[(y - 1) * W + x], noise[(y + 1) * W + x]);
            assert!((a.min(b)..=a.max(b)).contains(&luma(&out)[y * W + x]), "({x},{y})");
        }
    }
}

#[test]
fn field_blend_has_no_comb_and_mixes_both_fields() {
    let f = interlaced(W, H, 10, 6);
    let out = deinterlace(&f, None, None, settings(Method::FieldBlend, Field::Upper));
    assert!(comb(&out, 3..H / 2 - 3) < 2.0);
    // the bar of each field shows in every row, dimmer than its own
    for y in 3..H / 2 - 3 {
        for x in [11, 17] {
            let v = luma(&out)[y * W + x];
            assert!(v > 30 && v < 230, "row {y} column {x}: {v}");
        }
    }
}

#[test]
fn hostile_sizes_and_formats() {
    for method in ALL {
        let s = settings(method, Field::Upper);
        for (w, h) in [(1, 1), (2, 1), (1, 2), (2, 2), (1, 3), (2, 3), (1, 5), (2, 5), (3, 5), (5, 3)] {
            let f = yuv8(w, h, (0..w * h).map(|i| (i * 37 % 256) as u8).collect());
            let out = deinterlace(&f, Some(&f), Some(&f), s);
            assert_eq!((out.width, out.height), (w as u32, h as u32));
            assert_eq!(out.byte_size(), f.byte_size());
            let rgba = VideoFrame::rgba8(w as u32, h as u32, (0..w * h * 4).map(|i| (i * 11 % 256) as u8).collect());
            assert_eq!(deinterlace(&rgba, None, None, s).byte_size(), rgba.byte_size());
        }
        for bits in [10u32, 12] {
            let (w, h) = (6usize, 5usize);
            let max = (1u16 << bits) - 1;
            let n = w * h;
            let cn = w.div_ceil(2) * h.div_ceil(2);
            let f = VideoFrame {
                width: w as u32,
                height: h as u32,
                data: PixelData::Yuv16 {
                    planes: [Arc::new((0..n).map(|i| (i as u16 * 997) % (max + 1)).collect()), Arc::new(vec![max / 2; cn]), Arc::new(vec![max; cn])],
                    chroma: Chroma::C420,
                    bits,
                    alpha: Some(Arc::new(vec![max; n])),
                },
                color: filmcraft_color::ColorInfo::REC709,
                par: (1, 1),
                pts: Tick::ZERO,
            };
            let out = deinterlace(&f, Some(&f), None, s);
            let PixelData::Yuv16 { planes, alpha, .. } = &out.data else { panic!("format changed") };
            assert!(planes.iter().chain(alpha.iter()).all(|p| p.iter().all(|v| *v <= max)), "{method:?} {bits}-bit stays in range");
        }
        let mut px = vec![0.5f32; 4 * 4 * 4];
        px[3] = f32::NAN;
        px[10] = f32::INFINITY;
        px[21] = f32::NEG_INFINITY;
        let f = VideoFrame::rgba_f32(4, 4, px);
        let out = deinterlace(&f, Some(&f), Some(&f), s);
        let PixelData::RgbaF32(d) = &out.data else { panic!("format changed") };
        assert!(d.iter().all(|v| v.is_finite()), "{method:?} floats stay finite");
    }
}

#[test]
fn reverse_field_dominance_turns_only_auto_around() {
    use filmcraft_media::FieldOrder::{LowerFirst, Progressive, UpperFirst};
    assert_eq!(dominant_field(None, Some(UpperFirst), false), (Field::Upper, false));
    assert_eq!(dominant_field(None, Some(UpperFirst), true), (Field::Lower, false));
    assert_eq!(dominant_field(None, Some(LowerFirst), true), (Field::Upper, false));
    assert_eq!(dominant_field(Some(Field::Upper), Some(UpperFirst), true), (Field::Upper, false));
    // media that doesn't say: a guess, flagged
    assert!(dominant_field(None, Some(Progressive), false).1);
    assert!(dominant_field(None, None, false).1);
}

#[test]
fn the_order_note_says_why_the_order_is_a_guess() {
    use filmcraft_media::FieldOrder::{Progressive, UpperFirst};
    let mut p = Project::new("n");
    let media = |order| {
        let g = filmcraft_media::generators::GeneratorSource::new(
            filmcraft_media::Generator::ColorMatte { color: [0.0, 0.0, 0.0, 1.0] },
            16,
            16,
            filmcraft_time::FrameRate::FPS_24,
            Tick(filmcraft_time::TICKS_PER_SECOND),
        );
        let mut info = filmcraft_media::MediaSource::info(&g).clone();
        if let Some(v) = info.video.as_mut() {
            v.field_order = order;
        }
        ItemKind::Media(Box::new(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::Generator(g.generator.clone()),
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
        }))
    };
    let r = filmcraft_time::FrameRate::FPS_24;
    let mut notes = |order, reverse| {
        let id = p.add_item("m", filmcraft_project::Label::Iris, media(order), None);
        let mut ti =
            p.make_track_item(id, filmcraft_project::TrackKind::Video, Tick::ZERO, filmcraft_time::TimeRange::new(Tick::ZERO, r.tick_of(4)), r).unwrap();
        ti.field_options = Some(filmcraft_project::FieldOptions { reverse_field_dominance: reverse, processing: FieldProcessing::AlwaysDeinterlace });
        status(&p, &ti, None).notes
    };
    assert_eq!(notes(Some(UpperFirst), false), [Note::OrderFromMedia(Field::Upper)]);
    assert_eq!(notes(Some(Progressive), false), [Note::OrderProgressive(Field::Upper)]);
    assert_eq!(notes(None, false), [Note::OrderAssumed(Field::Upper)]);
    assert!(!Note::OrderProgressive(Field::Upper).text().contains("does not say"));
    // Reverse Field Dominance turns the media's order around, and the note says so instead of "from the media"
    assert_eq!(notes(Some(UpperFirst), true), [Note::OrderFromMediaReversed { media: Field::Upper, used: Field::Lower }]);
    assert_eq!(
        Note::OrderFromMediaReversed { media: Field::Upper, used: Field::Lower }.text(),
        "Field order: Lower First (Reverse Field Dominance; the media says Upper First)."
    );
    // a guess turned around is still a guess
    assert_eq!(notes(None, true), [Note::OrderAssumed(Field::Lower)]);
}

/// A 4:4:4 frame (with alpha) of constant colour whose alpha has a bar at `x0` in the even rows and
/// at `x0 + k` in the odd rows: a matte that moves while the picture under it is still.
fn matte_motion_yuv(x0: usize, k: usize) -> VideoFrame {
    let n = W * H;
    let alpha = (0..n)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            let bar = if y.is_multiple_of(2) { x0 } else { x0 + k };
            if (bar..bar + 3).contains(&x) { 255 } else { 0 }
        })
        .collect();
    VideoFrame {
        width: W as u32,
        height: H as u32,
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![90; n]), Arc::new(vec![100; n]), Arc::new(vec![128; n])],
            chroma: Chroma::C444,
            alpha: Some(Arc::new(alpha)),
        },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    }
}

/// The same matte in a packed RGBA frame (8-bit).
fn matte_motion_rgba(x0: usize, k: usize) -> VideoFrame {
    let yuv = matte_motion_yuv(x0, k);
    let PixelData::Yuv8 { alpha: Some(a), .. } = &yuv.data else { unreachable!() };
    let px = a.iter().flat_map(|&a| [90u8, 100, 128, a]).collect();
    VideoFrame { data: PixelData::Rgba8(Arc::new(px)), ..yuv }
}

fn alpha_of(f: &VideoFrame) -> Vec<f32> {
    match &f.data {
        PixelData::Yuv8 { alpha: Some(a), .. } => a.iter().map(|&v| f32::from(v)).collect(),
        PixelData::Rgba8(d) => d.chunks(4).map(|p| f32::from(p[3])).collect(),
        _ => panic!("no alpha"),
    }
}

/// Mean colour error from the frame's constant synthetic colour at pixels the matte shows.
fn visible_colour_error(f: &VideoFrame) -> f32 {
    let alpha = alpha_of(f);
    let mut sum = 0.0;
    let mut count = 0usize;
    for (i, &a) in alpha.iter().enumerate() {
        if a <= 0.0 {
            continue;
        }
        let colour = match &f.data {
            PixelData::Yuv8 { planes, .. } => [f32::from(planes[0][i]), f32::from(planes[1][i]), f32::from(planes[2][i])],
            PixelData::Rgba8(d) => [f32::from(d[i * 4]), f32::from(d[i * 4 + 1]), f32::from(d[i * 4 + 2])],
            _ => panic!("no colour"),
        };
        sum += (colour[0] - 90.0).abs() + (colour[1] - 100.0).abs() + (colour[2] - 128.0).abs();
        count += 1;
    }
    sum / count.max(1) as f32
}

/// Mean comb of the alpha channel over the middle rows.
fn alpha_comb(f: &VideoFrame) -> f32 {
    let alpha = alpha_of(f);
    let mut sum = 0.0;
    for y in 1..H - 1 {
        for x in 0..W {
            let (a, c, b) = (alpha[(y - 1) * W + x], alpha[y * W + x], alpha[(y + 1) * W + x]);
            sum += (c - (a + b) / 2.0).abs();
        }
    }
    sum / ((H - 2) * W) as f32
}

#[test]
fn motion_adaptive_rebuilds_a_moving_matte_over_still_colour() {
    for (name, make) in [("Y'CbCr with alpha", matte_motion_yuv as fn(usize, usize) -> VideoFrame), ("RGBA", matte_motion_rgba)] {
        let f = make(10, 6);
        let before = alpha_comb(&f);
        assert!(before > 10.0, "{name}: the synthetic matte combs: {before}");
        let out = deinterlace(&f, None, None, settings(Method::MotionAdaptive, Field::Upper));
        assert!(alpha_comb(&out) < before * 0.5, "{name}: {} against {before}", alpha_comb(&out));
        assert!(visible_colour_error(&out) < 1.0, "{name}: colour error {}", visible_colour_error(&out));
        // with the matte still nothing is rebuilt
        let still = make(10, 0);
        let out = deinterlace(&still, None, None, settings(Method::MotionAdaptive, Field::Upper));
        assert_eq!(alpha_of(&out), alpha_of(&still), "{name}: a still frame is kept");
    }
}

/// A 4:4:4 frame with constant luma and Cr whose Cb has a bar at `x0` in the even rows and at
/// `x0 + k` in the odd rows (a coloured edge that moves with no luma change).
fn chroma_only_motion(x0: usize, k: usize) -> VideoFrame {
    let n = W * H;
    let cb: Vec<u8> = (0..n)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            let bar = if y.is_multiple_of(2) { x0 } else { x0 + k };
            if (bar..bar + 3).contains(&x) { 230 } else { 100 }
        })
        .collect();
    VideoFrame {
        width: W as u32,
        height: H as u32,
        data: PixelData::Yuv8 { planes: [Arc::new(vec![90; n]), Arc::new(cb), Arc::new(vec![128; n])], chroma: Chroma::C444, alpha: None },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    }
}

fn cb_plane(f: &VideoFrame) -> &[u8] {
    match &f.data {
        PixelData::Yuv8 { planes, .. } => planes[1].as_slice(),
        _ => &[],
    }
}

fn cb_comb(f: &VideoFrame) -> f32 {
    let l = cb_plane(f);
    let mut sum = 0.0;
    for y in 1..H - 1 {
        for x in 0..W {
            let (a, c, b) = (f32::from(l[(y - 1) * W + x]), f32::from(l[y * W + x]), f32::from(l[(y + 1) * W + x]));
            sum += (c - (a + b) / 2.0).abs();
        }
    }
    sum / ((H - 2) * W) as f32
}

#[test]
fn motion_adaptive_rebuilds_chroma_that_moves_while_luma_is_still() {
    let f = chroma_only_motion(10, 6);
    let before = cb_comb(&f);
    assert!(before > 10.0, "the synthetic frame combs in Cb: {before}");
    let out = deinterlace(&f, None, None, settings(Method::MotionAdaptive, Field::Upper));
    // luma is still everywhere, yet the moving Cb is no longer left woven
    assert!(cb_comb(&out) < before * 0.5, "{} against {before}", cb_comb(&out));
    // with luma and chroma both still nothing is rebuilt
    let still = chroma_only_motion(10, 0);
    let out = deinterlace(&still, None, None, settings(Method::MotionAdaptive, Field::Upper));
    assert_eq!(cb_plane(&out), cb_plane(&still));
}

/// An opaque reference without an alpha plane is used like one with a full-opacity alpha plane.
#[test]
fn an_absent_reference_alpha_counts_as_full_opacity() {
    let c444 = |luma: Vec<u8>, alpha: Option<Vec<u8>>| VideoFrame {
        width: 16,
        height: 16,
        data: PixelData::Yuv8 {
            planes: [Arc::new(luma), Arc::new(vec![128; 256]), Arc::new(vec![128; 256])],
            chroma: Chroma::C444,
            alpha: alpha.map(Arc::new),
        },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    let mut current_luma = vec![100u8; 256];
    let mut reference_luma = vec![100u8; 256];
    for x in 0..16 {
        current_luma[5 * 16 + x] = 200;
        reference_luma[5 * 16 + x] = 0;
    }
    let current = c444(current_luma, Some(vec![255; 256]));
    let absent = c444(reference_luma.clone(), None);
    let present = c444(reference_luma, Some(vec![255; 256]));
    let s = settings(Method::MotionAdaptive, Field::Upper);
    let without = deinterlace(&current, Some(&absent), Some(&absent), s);
    let with = deinterlace(&current, Some(&present), Some(&present), s);
    assert_eq!(luma(&without), luma(&with), "an absent alpha must behave like full opacity");
    assert!(luma(&without)[5 * 16..6 * 16].iter().all(|&v| v == 100), "the moving row is rebuilt from the references");
}

/// Missing reference frames are not turned into opaque references when alpha motion is measured.
#[test]
fn missing_reference_frames_do_not_create_opaque_alpha_references() {
    let c444 = |alpha: Vec<u8>| VideoFrame {
        width: 16,
        height: 16,
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![90; 256]), Arc::new(vec![100; 256]), Arc::new(vec![128; 256])],
            chroma: Chroma::C444,
            alpha: Some(Arc::new(alpha)),
        },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    let mut alpha = vec![255u8; 256];
    alpha[16..32].fill(0);
    let current = c444(alpha);
    let out = deinterlace(&current, None, None, settings(Method::MotionAdaptive, Field::Upper));
    let PixelData::Yuv8 { alpha: Some(got), .. } = &out.data else { panic!("expected alpha") };
    assert!(got[16..32].iter().all(|&v| v == 0), "a missing reference made the transparent row opaque");
}
