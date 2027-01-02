#[test]
fn cropping_cuts_every_plane_at_the_same_place() {
    // 6x4 RGBA8, red = index
    let px: Vec<u8> = (0..24u8).flat_map(|i| [i, 0, 0, 255]).collect();
    let f = VideoFrame { par: (4, 3), ..VideoFrame::rgba8(6, 4, px) };
    let c = f.cropped(Region { x: 1, y: 1, w: 3, h: 2 });
    assert_eq!((c.width, c.height, c.par), (3, 2, (4, 3)));
    assert_eq!(c.to_rgba8().chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [7, 8, 9, 13, 14, 15]);
    // a region reaching past the frame is clipped to it; an empty or full one changes nothing
    let c = f.cropped(Region { x: 4, y: 3, w: 100, h: 100 });
    assert_eq!((c.width, c.height), (2, 1));
    assert_eq!(c.to_rgba8().chunks(4).map(|p| p[0]).collect::<Vec<_>>(), [22, 23]);
    for r in [
        Region { x: 0, y: 0, w: 0, h: 2 },
        Region { x: 9, y: 9, w: 2, h: 2 },
        Region { x: 0, y: 0, w: 6, h: 4 },
        Region { x: 0, y: 0, w: usize::MAX, h: usize::MAX },
    ] {
        let c = f.cropped(r);
        assert_eq!((c.width, c.height), (6, 4), "{r:?}");
    }

    // 4:2:0, odd sizes (7x5: chroma 4x3), with alpha: luma = index, chroma = 100 + index
    let luma: Vec<u8> = (0..35u8).collect();
    let cb: Vec<u8> = (100..112u8).collect();
    let yuv = |chroma| VideoFrame {
        width: 7,
        height: 5,
        data: PixelData::Yuv8 { planes: [Arc::new(luma.clone()), Arc::new(cb.clone()), Arc::new(cb.clone())], chroma, alpha: Some(Arc::new(luma.clone())) },
        color: Default::default(),
        par: (1, 1),
        pts: Default::default(),
    };
    // an odd corner moves onto the chroma grid (1,1 -> 0,0), keeping the size
    let c = yuv(Chroma::C420).cropped(Region { x: 1, y: 1, w: 3, h: 3 });
    assert_eq!((c.width, c.height), (3, 3));
    let PixelData::Yuv8 { planes, alpha, .. } = &c.data else { panic!() };
    assert_eq!(*planes[0], [0, 1, 2, 7, 8, 9, 14, 15, 16]);
    assert_eq!(**alpha.as_ref().unwrap(), *planes[0]);
    assert_eq!(*planes[1], [100, 101, 104, 105], "chroma 2x2 from (0,0)");
    // even corner: chroma starts at (1,1); the last chroma column of an odd width is kept
    let c = yuv(Chroma::C420).cropped(Region { x: 2, y: 2, w: 5, h: 3 });
    let PixelData::Yuv8 { planes, .. } = &c.data else { panic!() };
    assert_eq!((c.width, c.height), (5, 3));
    assert_eq!(*planes[1], [105, 106, 107, 109, 110, 111], "chroma 3x2 from (1,1)");
    // 4:4:4 needs no alignment
    let c = yuv(Chroma::C444).cropped(Region { x: 1, y: 1, w: 2, h: 1 });
    let PixelData::Yuv8 { planes, .. } = &c.data else { panic!() };
    assert_eq!(*planes[0], [8, 9]);
    // a plane shorter than its size gives a blank picture, never a panic
    let mut short = yuv(Chroma::C420);
    if let PixelData::Yuv8 { planes, .. } = &mut short.data {
        planes[0] = Arc::new(vec![1; 3]);
    }
    let c = short.cropped(Region { x: 2, y: 2, w: 2, h: 2 });
    let PixelData::Yuv8 { planes, .. } = &c.data else { panic!() };
    assert_eq!(*planes[0], [0, 0, 0, 0]);
}

#[test]
fn rotation_turns_every_plane_clockwise() {
    // 4x2 RGBA8 with distinct pixels 0..8
    let px: Vec<u8> = (0..8u8).flat_map(|i| [i, 0, 0, 255]).collect();
    let f = VideoFrame { par: (4, 3), ..VideoFrame::rgba8(4, 2, px) };
    let r = f.rotated(1);
    assert_eq!((r.width, r.height, r.par), (2, 4, (3, 4)));
    let red: Vec<u8> = r.to_rgba8().chunks(4).map(|p| p[0]).collect();
    // source rows [0 1 2 3] / [4 5 6 7] turned clockwise: the bottom row becomes the left column
    assert_eq!(red, [4, 0, 5, 1, 6, 2, 7, 3]);
    let red180: Vec<u8> = f.rotated(2).to_rgba8().chunks(4).map(|p| p[0]).collect();
    assert_eq!(red180, [7, 6, 5, 4, 3, 2, 1, 0]);
    let red270: Vec<u8> = f.rotated(3).to_rgba8().chunks(4).map(|p| p[0]).collect();
    assert_eq!(red270, [3, 7, 2, 6, 1, 5, 0, 4]);
    assert_eq!(f.rotated(4).width, 4);

    // 4:2:0 4x2: chroma 2x1 -> 1x2; 4:2:2 4x2: chroma 2x2 -> widened 4:4:4 2x4
    let yuv = |chroma: Chroma, c: Vec<u8>| VideoFrame {
        width: 4,
        height: 2,
        data: PixelData::Yuv8 { planes: [Arc::new((0..8).collect()), Arc::new(c.clone()), Arc::new(c)], chroma, alpha: None },
        color: ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    let r = yuv(Chroma::C420, vec![10, 20]).rotated(1);
    let PixelData::Yuv8 { planes, chroma, .. } = &r.data else { panic!() };
    assert_eq!((*chroma, &planes[0][..], &planes[1][..]), (Chroma::C420, &[4, 0, 5, 1, 6, 2, 7, 3][..], &[10, 20][..]));
    let r = yuv(Chroma::C422, vec![10, 20, 30, 40]).rotated(1);
    let PixelData::Yuv8 { planes, chroma, .. } = &r.data else { panic!() };
    assert_eq!((*chroma, &planes[1][..]), (Chroma::C444, &[30, 10, 30, 10, 40, 20, 40, 20][..]));
}

#[test]
fn box_decimation_averages_blocks_per_plane() {
    // 6x4 4:2:0: luma ramp, chroma 3x2
    let y: Vec<u8> = (0..24).map(|i| (i * 10) as u8).collect();
    let u = vec![10, 20, 30, 40, 50, 60];
    let v = vec![200; 6];
    let f = VideoFrame {
        width: 6,
        height: 4,
        data: PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, alpha: None },
        color: ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    let d = f.box_decimated(2).expect("yuv");
    assert_eq!((d.width, d.height), (3, 2));
    let PixelData::Yuv8 { planes, .. } = &d.data else { panic!() };
    // luma block (0,0): 0, 10, 60, 70 -> 35
    assert_eq!(planes[0][0], 35);
    assert_eq!(planes[0].len(), 6);
    // chroma 3x2 -> 2x1: blocks {10,20,40,50} = 30 and the clamped edge block {30,60} = 45
    assert_eq!(&planes[1][..], &[30, 45]);
    assert_eq!(&planes[2][..], &[200, 200]);
    assert!(f.box_decimated(1).is_none());
    assert!(VideoFrame::rgba8(2, 2, vec![0; 16]).box_decimated(2).is_none());
}

/// The box mean written the plain way: one output sample at a time, every source sample of its
/// block (clamped at the right and bottom edges) added and counted.
fn box_plane_reference<T: Copy + Into<u32> + TryFrom<u32> + Default>(src: &[T], w: usize, h: usize, ow: usize, oh: usize, n: usize) -> Vec<T> {
    let mut out = vec![T::default(); ow * oh];
    for oy in 0..oh {
        for ox in 0..ow {
            let (mut sum, mut count) = (0u64, 0u64);
            for y in (oy.saturating_mul(n)..(oy + 1).saturating_mul(n)).take_while(|&y| y < h) {
                for x in (ox.saturating_mul(n)..(ox + 1).saturating_mul(n)).take_while(|&x| x < w) {
                    sum += u64::from(src[y * w + x].into());
                    count += 1;
                }
            }
            if let Some(mean) = (sum + count / 2).checked_div(count) {
                out[oy * ow + ox] = T::try_from(mean as u32).unwrap_or_default();
            }
        }
    }
    out
}

#[test]
fn box_decimation_gives_the_plain_mean_of_every_block() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // sizes with and without a remainder, narrower and shorter than a block, and one whose output
    // has more rows than one rayon band holds
    let sizes = [(1, 1), (2, 2), (3, 1), (7, 5), (16, 16), (33, 17), (64, 48), (101, 67), (203, 151), (600, 1000)];
    for (w, h) in sizes {
        let bytes: Vec<u8> = (0..w * h).map(|_| next() as u8).collect();
        let words: Vec<u16> = (0..w * h).map(|_| next() as u16).collect();
        for n in [2usize, 3, 4, 5, 8, 16, 32, 300] {
            let (ow, oh) = ((w / n).max(1), (h / n).max(1));
            // the plane itself, as luma and alpha are reduced, and the same samples read as a
            // plane whose output is one block wider or taller than whole blocks cover, as
            // subsampled chroma can be
            for (ow, oh) in [(ow, oh), (w.div_ceil(n), h.div_ceil(n)), (ow + 2, oh + 2)] {
                // on the calling thread, as planes up to 4K are filtered, and in rayon bands
                for parallel in [false, true] {
                    let what = format!("{w}x{h} -> {ow}x{oh}, n={n}, parallel={parallel}");
                    assert_eq!(box_plane_on(&bytes, w, h, ow, oh, n, parallel), box_plane_reference(&bytes, w, h, ow, oh, n), "8-bit {what}");
                    assert_eq!(box_plane_on(&words, w, h, ow, oh, n, parallel), box_plane_reference(&words, w, h, ow, oh, n), "16-bit {what}");
                }
            }
        }
    }
    // every sample at the top of its range: the sums must not wrap, whatever the factor
    let white = vec![u16::MAX; 300 * 300];
    for n in [16usize, 256, 300] {
        let (ow, oh) = (300 / n, 300 / n);
        for parallel in [false, true] {
            assert!(box_plane_on(&white, 300, 300, ow, oh, n, parallel).iter().all(|&v| v == u16::MAX), "n={n}, parallel={parallel}");
        }
    }
}

#[test]
fn decimation_caps_hostile_factors_to_the_frame_size() {
    let rgba = VideoFrame::rgba8(1, 1, vec![23, 42, 99, 255]);
    let (w, h, pixels) = rgba.to_linear_f32_decimated(usize::MAX);
    assert_eq!((w, h), (1, 1));
    assert_eq!(pixels, rgba.to_linear_f32());

    let yuv = VideoFrame {
        width: 2,
        height: 2,
        data: PixelData::Yuv8 { planes: [Arc::new(vec![1, 2, 3, 4]), Arc::new(vec![128]), Arc::new(vec![128])], chroma: Chroma::C420, alpha: None },
        color: ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    assert_eq!(yuv.box_decimated(usize::MAX).expect("yuv").luma8(), vec![3]);
}
use super::*;

#[test]
fn rgba8_roundtrip_through_linear() {
    let px: Vec<u8> = (0..=255u8).flat_map(|v| [v, 255 - v, v / 2, 255]).collect();
    let f = VideoFrame::rgba8(256, 1, px.clone());
    let lin = f.to_linear_f32();
    let back = VideoFrame::rgba_f32(256, 1, lin).to_rgba8();
    assert_eq!(back, px);
}

#[test]
fn yuv_grey_is_grey() {
    let (w, h) = (4, 2);
    let y = Arc::new(vec![126u8; w * h]);
    let u = Arc::new(vec![128u8; 2]);
    let v = Arc::new(vec![128u8; 2]);
    let f = VideoFrame {
        width: 4,
        height: 2,
        data: PixelData::Yuv8 { planes: [y, u, v], chroma: Chroma::C420, alpha: None },
        color: ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    };
    let rgb = f.to_rgba8();
    assert_eq!(&rgb[0..4], &[128, 128, 128, 255]);
    // slow path agrees within 1
    let slow = VideoFrame::rgba_f32(4, 2, f.to_linear_f32()).to_rgba8();
    assert!((slow[0] as i32 - 128).abs() <= 1);
}

#[test]
fn audio_mix() {
    let mut a = AudioBuffer::silence(48000, 2, 4);
    let b = AudioBuffer { sample_rate: 48000, channels: vec![vec![0.5; 4]] };
    a.mix_from(&b, &[1.0, 0.5]);
    assert_eq!(a.channels[1][0], 0.25);
    assert_eq!(a.interleaved()[..2], [0.5, 0.25]);
}

/// Frames of every pixel format with partial and zero alpha, at a size that is not a multiple
/// of the decimation factors.
fn sample_frames() -> Vec<(&'static str, VideoFrame)> {
    sample_frames_sized(37, 23)
}

fn sample_frames_sized(w: usize, h: usize) -> Vec<(&'static str, VideoFrame)> {
    let alpha = |x: usize, y: usize| -> u8 {
        if y < 9 || x < 6 {
            0
        } else if y == 9 || x == 6 {
            77
        } else {
            255
        }
    };
    let rgba8: Vec<u8> = (0..w * h).flat_map(|i| [(i * 7 % 251) as u8, (i * 13 % 241) as u8, (i * 29 % 239) as u8, alpha(i % w, i / w)]).collect();
    let f32s: Vec<f32> =
        (0..w * h).flat_map(|i| [(i % 17) as f32 / 17.0, (i % 5) as f32 / 5.0, (i % 11) as f32 / 11.0, alpha(i % w, i / w) as f32 / 255.0]).collect();
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y8: Vec<u8> = (0..w * h).map(|i| (16 + i * 3 % 219) as u8).collect();
    let u8p: Vec<u8> = (0..cw * ch).map(|i| (16 + i * 5 % 224) as u8).collect();
    let v8p: Vec<u8> = (0..cw * ch).map(|i| (16 + i * 11 % 224) as u8).collect();
    let a8: Vec<u8> = (0..w * h).map(|i| alpha(i % w, i / w)).collect();
    let y16: Vec<u16> = (0..w * h).map(|i| (64 + i * 3 % 876) as u16).collect();
    let c16: Vec<u16> = (0..w * h).map(|i| (64 + i * 7 % 896) as u16).collect();
    let a16: Vec<u16> = (0..w * h).map(|i| (alpha(i % w, i / w) as u16) * 4).collect();
    let c422: Vec<u16> = (0..cw * h).map(|i| (64 + i * 7 % 896) as u16).collect();
    let mk = |data| VideoFrame { width: w as u32, height: h as u32, data, color: ColorInfo::REC709, par: (1, 1), pts: Tick::ZERO };
    vec![
        ("rgba8", mk(PixelData::Rgba8(Arc::new(rgba8)))),
        ("rgba f32", mk(PixelData::RgbaF32(Arc::new(f32s)))),
        (
            "yuv8 4:2:0 + alpha",
            mk(PixelData::Yuv8 {
                planes: [Arc::new(y8.clone()), Arc::new(u8p.clone()), Arc::new(v8p.clone())],
                chroma: Chroma::C420,
                alpha: Some(Arc::new(a8)),
            }),
        ),
        ("yuv8 4:2:0", mk(PixelData::Yuv8 { planes: [Arc::new(y8), Arc::new(u8p), Arc::new(v8p)], chroma: Chroma::C420, alpha: None })),
        (
            "yuv16 4:4:4 + alpha",
            mk(PixelData::Yuv16 {
                planes: [Arc::new(y16.clone()), Arc::new(c16.clone()), Arc::new(c16.clone())],
                chroma: Chroma::C444,
                bits: 10,
                alpha: Some(Arc::new(a16.clone())),
            }),
        ),
        (
            "yuv16 4:2:2 + alpha",
            mk(PixelData::Yuv16 {
                planes: [Arc::new(y16.clone()), Arc::new(c422.clone()), Arc::new(c422)],
                chroma: Chroma::C422,
                bits: 10,
                alpha: Some(Arc::new(a16)),
            }),
        ),
        ("yuv16 4:4:4", mk(PixelData::Yuv16 { planes: [Arc::new(y16), Arc::new(c16.clone()), Arc::new(c16)], chroma: Chroma::C444, bits: 12, alpha: None })),
    ]
}

#[test]
fn a_region_is_exactly_the_crop_of_the_full_conversion() {
    for (name, f) in sample_frames() {
        for n in [1usize, 2, 3] {
            let (ow, oh, full) = f.to_linear_f32_decimated_with(n, None);
            for want in [
                Region { x: 0, y: 0, w: ow, h: oh },
                Region { x: 0, y: 0, w: 1, h: 1 },
                Region { x: ow - 1, y: oh - 1, w: 1, h: 1 },
                Region { x: 3, y: 2, w: ow - 5, h: oh - 4 },
                Region { x: 0, y: oh / 2, w: ow, h: 1 },
                Region { x: ow / 2, y: 0, w: 1, h: oh },
                // sticks out of the picture: clipped
                Region { x: ow - 2, y: oh - 2, w: 10, h: 10 },
            ] {
                let (r, px) = f.to_linear_f32_region(n, None, want);
                assert_eq!(px.len(), r.w * r.h * 4, "{name} n={n} {want:?}");
                assert_eq!(r, want.clip(ow, oh));
                for ry in 0..r.h {
                    for rx in 0..r.w {
                        for k in 0..4 {
                            let (a, b) = (px[(ry * r.w + rx) * 4 + k], full[((r.y + ry) * ow + r.x + rx) * 4 + k]);
                            assert_eq!(a.to_bits(), b.to_bits(), "{name} n={n} {r:?} at ({rx},{ry}) channel {k}: {a} vs {b}");
                        }
                    }
                }
            }
            // outside the picture altogether: nothing, and no panic
            let (r, px) = f.to_linear_f32_region(n, None, Region { x: ow + 5, y: 0, w: 4, h: 4 });
            assert!(r.is_empty() && px.is_empty(), "{name}");
        }
    }
}

/// The conversions write every float they hand out: into a buffer that held something else
/// (here NaN, which the pool gives back as it was) the result is the one a fresh buffer gives.
#[test]
fn a_recycled_buffer_never_leaks_its_old_contents() {
    // big enough for the float images to be worth keeping (64 KiB), at sizes no other test of this
    // binary converts, so the poisoned buffer is the one the next conversion takes
    let poison = |len: usize| pool::recycle_f32(vec![f32::NAN; len]);
    let same = |what: &str, fresh: &[f32], reused: &[f32]| {
        assert_eq!(fresh.len(), reused.len(), "{what}");
        if let Some(i) = fresh.iter().zip(reused).position(|(a, b)| a.to_bits() != b.to_bits()) {
            panic!("{what}: element {i} is {} in a fresh buffer and {} in a recycled one", fresh[i], reused[i]);
        }
    };
    for (name, f) in sample_frames_sized(203, 151) {
        for n in [1usize, 2] {
            let (ow, oh) = f.decimated_size(n);
            let (_, _, fresh) = f.to_linear_f32_decimated(n);
            poison(ow * oh * 4);
            let (_, _, reused) = f.to_linear_f32_decimated(n);
            same(&format!("{name} n={n}, whole picture"), &fresh, &reused);

            let want = Region { x: 1, y: 1, w: 70, h: 60 };
            let (r, fresh) = f.to_linear_f32_region(n, None, want);
            assert_eq!(r, want, "{name} n={n}");
            poison(r.w * r.h * 4);
            let (_, reused) = f.to_linear_f32_region(n, None, want);
            same(&format!("{name} n={n}, rectangle"), &fresh, &reused);
        }
    }
    // a frame with less data than its size says (no row of it fits): transparent, never what the buffer held
    let short = VideoFrame { data: PixelData::RgbaF32(Arc::new(vec![0.5; 100])), ..VideoFrame::rgba_f32(203, 151, vec![0.0; 203 * 151 * 4]) };
    poison(203 * 151 * 4);
    let (_, _, px) = short.to_linear_f32_decimated(1);
    assert!(px.iter().all(|v| *v == 0.0), "rows without data are transparent");
}

#[test]
fn alpha_region_is_the_box_around_what_is_not_transparent() {
    for (name, f) in sample_frames() {
        for n in [1usize, 2, 4] {
            let got = f.alpha_region(n);
            let has_alpha = matches!(f.data, PixelData::Rgba8(_) | PixelData::Yuv8 { alpha: Some(_), .. } | PixelData::Yuv16 { alpha: Some(_), .. });
            assert_eq!(got.is_some(), has_alpha, "{name}");
            let Some(got) = got else { continue };
            // the same box measured on the converted picture: pixels whose alpha is not zero
            let (ow, oh, px) = f.to_linear_f32_decimated(n);
            let on: Vec<(usize, usize)> = (0..oh).flat_map(|y| (0..ow).map(move |x| (x, y))).filter(|(x, y)| px[(y * ow + x) * 4 + 3] != 0.0).collect();
            let want = match (on.iter().map(|p| p.0).min(), on.iter().map(|p| p.0).max(), on.iter().map(|p| p.1).min(), on.iter().map(|p| p.1).max()) {
                (Some(x0), Some(x1), Some(y0), Some(y1)) => Region { x: x0, y: y0, w: x1 - x0 + 1, h: y1 - y0 + 1 },
                _ => Region::default(),
            };
            assert_eq!(got, want, "{name} n={n}");
            // and everything outside it is exactly transparent black
            for y in 0..oh {
                for x in 0..ow {
                    if !(x >= got.x && x < got.x + got.w && y >= got.y && y < got.y + got.h) {
                        assert_eq!(&px[(y * ow + x) * 4..(y * ow + x) * 4 + 4], &[0.0; 4], "{name} n={n} at ({x},{y})");
                    }
                }
            }
        }
    }
    // a picture that is transparent everywhere
    let clear = VideoFrame {
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![16; 64]), Arc::new(vec![128; 16]), Arc::new(vec![128; 16])],
            chroma: Chroma::C420,
            alpha: Some(Arc::new(vec![0; 64])),
        },
        ..VideoFrame::rgba8(8, 8, vec![0; 256])
    };
    assert_eq!(clear.alpha_region(1), Some(Region::default()));
    // malformed alpha (too short): nothing can be assumed
    let short = VideoFrame {
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![16; 64]), Arc::new(vec![128; 16]), Arc::new(vec![128; 16])],
            chroma: Chroma::C420,
            alpha: Some(Arc::new(vec![255; 10])),
        },
        ..VideoFrame::rgba8(8, 8, vec![0; 256])
    };
    assert_eq!(short.alpha_region(1), None);
}

#[test]
fn full_size_yuv8_tables_give_the_per_pixel_values_bit_for_bit() {
    // 640x480 takes the per-code-pair tables; single rows (below the size that builds them) take the
    // per-pixel loop: every value must match to the bit, for each subsampling, range, matrix and curve.
    let (w, h) = (640usize, 480usize);
    let mut seed = 0x2545_f491u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 24) as u8
    };
    let curve = filmcraft_color::DecodeTable::new(0.0, 1.0, 4096, |v| v.max(0.0).powf(2.4));
    for chroma in [Chroma::C420, Chroma::C422, Chroma::C444] {
        let (sx, sy) = chroma.shifts();
        let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
        let y: Vec<u8> = (0..w * h).map(|_| next()).collect();
        let u: Vec<u8> = (0..cw * ch).map(|_| next()).collect();
        let v: Vec<u8> = (0..cw * ch).map(|_| next()).collect();
        for range in [Range::Limited, Range::Full] {
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020Ncl] {
                let f = VideoFrame {
                    width: w as u32,
                    height: h as u32,
                    data: PixelData::Yuv8 { planes: [Arc::new(y.clone()), Arc::new(u.clone()), Arc::new(v.clone())], chroma, alpha: None },
                    color: ColorInfo { matrix, range, ..ColorInfo::REC709 },
                    par: (1, 1),
                    pts: Tick::ZERO,
                };
                for decode in [None, Some(&curve)] {
                    let (_, _, full) = f.to_linear_f32_decimated_with(1, decode);
                    for row in [0, 1, 2, 239, 478, 479] {
                        let (_, px) = f.to_linear_f32_region(1, decode, Region { x: 0, y: row, w, h: 1 });
                        let want: Vec<u32> = px.iter().map(|x| x.to_bits()).collect();
                        let got: Vec<u32> = full[row * w * 4..(row + 1) * w * 4].iter().map(|x| x.to_bits()).collect();
                        assert!(want == got, "{chroma:?} {range:?} {matrix:?} decode {} row {row}", decode.is_some());
                    }
                }
            }
        }
    }
}

#[test]
fn opaque_yuv8_to_srgb_bytes_is_the_linear_picture_in_srgb() {
    use filmcraft_color::{Primaries, Transfer};
    let mut seed = 0x9e37_79b9_u32;
    let mut code = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 24) as u8
    };
    // small and odd sizes take the per-pixel loop of the float conversion, 640x480 its pair tables
    for (w, h) in [(1usize, 1usize), (7, 5), (33, 17), (640, 480)] {
        for chroma in [Chroma::C420, Chroma::C422, Chroma::C444] {
            let (sx, sy) = chroma.shifts();
            let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
            let mut plane = |n: usize| Arc::new((0..n).map(|_| code()).collect::<Vec<u8>>());
            let planes = [plane(w * h), plane(cw * ch), plane(cw * ch)];
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020Ncl] {
                for range in [Range::Limited, Range::Full] {
                    for transfer in [Transfer::Bt709, Transfer::Srgb, Transfer::Linear, Transfer::Pq] {
                        let f = VideoFrame {
                            width: w as u32,
                            height: h as u32,
                            data: PixelData::Yuv8 { planes: planes.clone(), chroma, alpha: None },
                            color: ColorInfo { matrix, transfer, primaries: Primaries::Bt709, range },
                            par: (1, 1),
                            pts: Tick::ZERO,
                        };
                        for n in [1, 2, 3, 4] {
                            let (dw, dh, lin) = f.to_linear_f32_decimated(n);
                            let mut want = vec![0u8; dw * dh * 4];
                            linear_premul_to_srgb8(&lin, &mut want);
                            assert!(f.to_opaque_srgb8(n) == Some(want), "{w}x{h} /{n} {chroma:?} {matrix:?} {range:?} {transfer:?}");
                        }
                    }
                }
            }
        }
    }
    // frames it leaves to the float path
    let alpha = VideoFrame {
        width: 2,
        height: 2,
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![16; 4]), Arc::new(vec![128]), Arc::new(vec![128])],
            chroma: Chroma::C420,
            alpha: Some(Arc::new(vec![255; 4])),
        },
        color: Default::default(),
        par: (1, 1),
        pts: Tick::ZERO,
    };
    assert_eq!(alpha.to_opaque_srgb8(1), None);
    assert_eq!(VideoFrame::rgba8(2, 2, vec![255; 16]).to_opaque_srgb8(1), None);
    let short = VideoFrame {
        data: PixelData::Yuv8 { planes: [Arc::new(vec![16; 3]), Arc::new(vec![128]), Arc::new(vec![128])], chroma: Chroma::C420, alpha: None },
        ..alpha
    };
    assert_eq!(short.to_opaque_srgb8(1), None);
}

/// The conversion of an 8-bit Y'CbCr picture written out one pixel at a time, in the general
/// loop's arithmetic: what [`VideoFrame::to_linear_f32_decimated_with`] gives at full size.
fn yuv8_reference(f: &VideoFrame, decode: Option<&DecodeTable>) -> Vec<f32> {
    let PixelData::Yuv8 { planes, chroma, alpha } = &f.data else { panic!("8-bit Y'CbCr only") };
    let (w, h) = (f.width as usize, f.height as usize);
    let (sx, sy) = chroma.shifts();
    let cw = w.div_ceil(1 << sx);
    let info = f.color;
    let q = |v: f32| match decode {
        Some(t) => t.lookup(v),
        None => to_linear(((v.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize) as f32 / 4095.0, info.transfer),
    };
    let (kr, kb) = info.matrix.kr_kb();
    let kg = 1.0 - kr - kb;
    let (cr_r, cb_b) = (2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
    let (cr_g, cb_g) = (cr_r * kr / kg, cb_b * kb / kg);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let c = (y >> sy) * cw + (x >> sx);
            let yy = normalize_y(u32::from(planes[0][y * w + x]), 8, info.range);
            let (u, v) = (normalize_c(u32::from(planes[1][c]), 8, info.range), normalize_c(u32::from(planes[2][c]), 8, info.range));
            let a = alpha.as_ref().map_or(1.0, |al| f32::from(al[y * w + x]) / 255.0);
            out.extend([(0.0 + q(yy + cr_r * v) * a), (0.0 + q(yy - cr_g * v - cb_g * u) * a), (0.0 + q(yy + cb_b * u) * a), (0.0 + a)]);
        }
    }
    out
}

/// The one-to-one path gives every value of the pixel-by-pixel definition, bit for bit, for
/// every chroma format, with and without alpha, in both ranges and with a decode table.
#[test]
fn a_full_size_yuv8_picture_converts_exactly_pixel_by_pixel() {
    let mut s = 0x2545_f491_4f6c_dd1du64;
    let mut byte = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s as u8
    };
    let pq = DecodeTable::new(0.0, 1.0, 4096, |v| f64::from(filmcraft_color::pq_eotf(v as f32)) * 100.0);
    for (w, h) in [(1usize, 1usize), (2, 2), (3, 5), (37, 23), (64, 2)] {
        for chroma in [Chroma::C420, Chroma::C422, Chroma::C444] {
            let (sx, sy) = chroma.shifts();
            let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
            for (alpha, color) in [(false, ColorInfo::REC709), (true, ColorInfo { range: Range::Full, matrix: Matrix::Bt601, ..ColorInfo::SRGB_FULL })] {
                let mut plane = |n: usize| Arc::new((0..n).map(|_| byte()).collect::<Vec<u8>>());
                let planes = [plane(w * h), plane(cw * ch), plane(cw * ch)];
                let f = VideoFrame {
                    width: w as u32,
                    height: h as u32,
                    data: PixelData::Yuv8 { planes, chroma, alpha: alpha.then(|| plane(w * h)) },
                    color,
                    par: (1, 1),
                    pts: Tick::ZERO,
                };
                for decode in [None, Some(&pq)] {
                    let (_, _, got) = f.to_linear_f32_decimated_with(1, decode);
                    let want = yuv8_reference(&f, decode);
                    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
                    assert_eq!(bits(&got), bits(&want), "{w}x{h} {chroma:?} alpha {alpha} {color:?} decode {}", decode.is_some());
                }
            }
        }
    }
}

/// Planes shorter than the picture never make the conversion panic: the pixels whose samples
/// are there come out as usual (also in a row the plane ends in), the others transparent.
#[test]
fn a_yuv8_picture_with_short_planes_converts_without_panicking() {
    // 8x8 4:2:0 whose planes hold three and a half rows of luma, two of chroma and five of
    // alpha: rows 0-2 are whole, row 3 has its first four pixels, the rest is transparent
    let f = VideoFrame {
        data: PixelData::Yuv8 {
            planes: [Arc::new(vec![235; 28]), Arc::new(vec![128; 8]), Arc::new(vec![128; 8])],
            chroma: Chroma::C420,
            alpha: Some(Arc::new(vec![255; 40])),
        },
        color: ColorInfo::REC709,
        ..VideoFrame::rgba8(8, 8, vec![0; 256])
    };
    let (_, _, px) = f.to_linear_f32_decimated(1);
    assert_eq!(px.len(), 8 * 8 * 4);
    let white = |p: &[f32]| p[3] == 1.0 && p[0] > 0.99;
    let row = |y: usize| &px[y * 32..(y + 1) * 32];
    assert!((0..3).all(|y| row(y).chunks(4).all(white)), "whole rows of samples: {:?}", row(0));
    assert!(row(3)[..16].chunks(4).all(white), "the samples the last luma row holds: {:?}", row(3));
    assert!(row(3)[16..].iter().all(|v| *v == 0.0), "the rest of that row is transparent: {:?}", row(3));
    assert!((4..8).all(|y| row(y).iter().all(|v| *v == 0.0)), "rows without luma are transparent");
}

#[test]
fn device_picture_with_a_whole_frame_crop_stays_on_the_device() {
    #[derive(Debug)]
    struct Lost;
    impl Nv12Surface for Lost {
        fn textures(&self) -> &dyn std::any::Any {
            &()
        }
        fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
            Err("device lost".into())
        }
    }
    let f = VideoFrame { data: PixelData::Nv12(Arc::new(Lost)), ..VideoFrame::transparent_f32(6, 4) };
    // an empty or full region needs no pixels, so a failed download cannot blank the picture
    for r in [Region { x: 0, y: 0, w: 0, h: 2 }, Region { x: 0, y: 0, w: 6, h: 4 }] {
        assert!(matches!(f.cropped(r).data, PixelData::Nv12(_)), "{r:?}");
    }
}

#[test]
fn a_box_over_a_narrow_picture_sums_its_samples_once_with_a_weight_for_the_edge() {
    // each output sample covers `n` positions: the picture's own once, the edge for the rest
    for (n, len) in [(1, 1), (4, 10), (4, 3), (7, 1), (100, 5)] {
        for o in 0..(len / n).max(1) {
            let taps: Vec<(usize, f32)> = super::taps(o, n, len).collect();
            assert_eq!(taps.iter().map(|t| t.1).sum::<f32>(), n as f32, "n {n} len {len} o {o}");
            assert!(taps.len() <= len.min(n) + 1, "no more taps than samples there are");
            // the same sums as stepping n times with a clamp to the last position
            let mut naive = vec![0.0f32; len];
            for d in 0..n {
                naive[(o * n + d).min(len - 1)] += 1.0;
            }
            let mut weights = vec![0.0f32; len];
            for (i, w) in taps {
                weights[i] += w;
            }
            assert_eq!(weights, naive, "n {n} len {len} o {o}");
        }
    }
    // a 1 x 60 000 picture boxed by its own height: 60 000 samples, not 3.6 billion
    let (w, h) = (1usize, 60_000usize);
    let f = VideoFrame::rgba8(w as u32, h as u32, vec![200; w * h * 4]);
    let (ow, oh, px) = f.to_linear_f32_decimated(usize::MAX);
    assert_eq!((ow, oh, px.len()), (1, 1, 4));
    let alpha = 200.0 / 255.0;
    let expected = to_linear(alpha, filmcraft_color::Transfer::Srgb) * alpha;
    assert!((px[3] - alpha).abs() < 1e-3, "mean alpha: {px:?}");
    assert!(px[..3].iter().all(|&v| (v - expected).abs() < 1e-3), "premultiplied mean: {px:?}");
}
