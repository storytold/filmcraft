use filmcraft_export::{EncodedPacket, rgba_to_yuv420_8};
use filmcraft_frame::PixelData;
use filmcraft_isobmff::SampleEntry;

use crate::hardware_encode::config_for;

use super::{VtEncoder, VtInput, VtPacket, apple_nv12_transfer};

#[path = "../../tests/it/hardware_encode_fixture.rs"]
pub(super) mod fixture;

use fixture::{FPS, H, W, hardware_settings, picture, psnr};

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (f64::from(*x) - f64::from(*y)).abs()).sum::<f64>() / a.len() as f64
}

/// Decode `packets` (decoding order, no reordering) with our software decoder: every picture's
/// Y, Cb and Cr planes in presentation order.
fn decode_planes(entry: &SampleEntry, packets: &[EncodedPacket]) -> Vec<[Vec<u8>; 3]> {
    let mut dec = filmcraft_codecs::software_video_decoder(entry).expect("software decoder");
    let mut out = Vec::new();
    let take = |frames: Vec<filmcraft_codecs::DecodedFrame>, out: &mut Vec<(i64, [Vec<u8>; 3])>| {
        for f in frames {
            let PixelData::Yuv8 { planes, .. } = &f.frame.data else { panic!("expected 8-bit planes") };
            out.push((f.pts, [planes[0].to_vec(), planes[1].to_vec(), planes[2].to_vec()]));
        }
    };
    for (i, p) in packets.iter().enumerate() {
        take(dec.decode(&p.data, i as i64).expect("decode"), &mut out);
    }
    take(dec.flush(), &mut out);
    out.sort_by_key(|(pts, _)| *pts);
    out.into_iter().map(|(_, planes)| planes).collect()
}

/// The sample entry of a session's stream (known once its first frame came out).
fn entry_of(vt: &VtEncoder) -> SampleEntry {
    let p = vt.parameter_sets().expect("parameter sets after the first frame");
    SampleEntry::avc(filmcraft_isobmff::AvcConfig::new(p.sps, p.pps, 4), W as u16, H as u16)
}

/// Quantize non-linear RGB with an independently evaluated Y'CbCr model.
fn swatch_codes([r, g, b, _]: [u8; 4], [kr, kb]: [f64; 2], [offset, y_scale, c_scale]: [f64; 3]) -> [u8; 3] {
    let [r, g, b] = [r, g, b].map(|c| f64::from(c) / 255.0);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    [
        (offset + y_scale * y).round() as u8,
        (128.0 + c_scale * (b - y) / (2.0 * (1.0 - kb))).round() as u8,
        (128.0 + c_scale * (r - y) / (2.0 * (1.0 - kr))).round() as u8,
    ]
}

fn swatch_distance(samples: &[[u8; 3]], reference: &[[u8; 3]]) -> u32 {
    assert_eq!(samples.len(), reference.len());
    samples.iter().zip(reference).map(|(a, b)| (0..3).map(|c| u32::from(a[c].abs_diff(b[c]))).sum::<u32>()).sum()
}

/// Verify the documented video-range anchors and color model before H.264 can obscure errors.
#[test]
fn apple_nv12_transfer_matches_cpu_bt709_codes() {
    let mut transfer = apple_nv12_transfer::Transfer::new();
    let mut swatches = Vec::new();
    let (w, h) = (W as usize, H as usize);
    let colors = [
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [128, 128, 128, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
    ];
    for x in 0..w {
        swatches.extend_from_slice(&colors[x * colors.len() / w]);
    }
    let swatches = swatches.repeat(h);
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    rgba_to_yuv420_8(&swatches, w, h, &mut y, &mut u, &mut v);
    let native = transfer.convert(&swatches);
    let centers = |planes: [&[u8]; 3]| {
        std::array::from_fn::<_, 8, _>(|swatch| {
            std::array::from_fn(|plane| {
                let (width, height) = if plane == 0 { (w, h) } else { (w / 2, h / 2) };
                // Sample the flat interior; this test does not prescribe the filter at a chroma edge.
                planes[plane][height / 2 * width + (2 * swatch + 1) * width / (2 * colors.len())]
            })
        })
    };
    let actual = centers([&native[0], &native[1], &native[2]]);
    // ITU-R BT.709-6 §3.2–3.5. CoreVideo documents the 420v video range, but the pixel
    // transfer API does not promise the same quantizer as our scalar RGB equations.
    let limited = [16.0, 219.0, 224.0];
    let bt709 = [0.2126, 0.0722];
    let expected = colors.map(|color| swatch_codes(color, bt709, limited));
    assert_eq!(centers([&y, &u, &v]), expected, "CPU flat swatches must match scalar BT.709");
    // Nominal black and white are exact for the scalar reference. A native RGB transfer
    // can quantize within that format range without mapping RGB white to its upper endpoint.
    for neutral in &actual[..3] {
        assert_eq!(neutral[1..], [128, 128], "neutral patches have no chroma");
        assert!((16..=235).contains(&neutral[0]), "neutral patch outside video range");
    }
    let (black, white, gray) = (actual[0][0], actual[1][0], actual[2][0]);
    assert!(black < gray && gray < white, "black, gray and white must retain their order");
    assert!(black.abs_diff(16) < black.abs_diff(0), "black should indicate video range, not full range");
    assert!(white.abs_diff(235) < white.abs_diff(255), "white should indicate video range, not full range");
    let controls = [
        ("BT.601", colors.map(|color| swatch_codes(color, [0.299, 0.114], limited))),
        ("BT.2020", colors.map(|color| swatch_codes(color, [0.2627, 0.0593], limited))),
        ("full range", colors.map(|color| swatch_codes(color, bt709, [0.0, 255.0, 255.0]))),
        ("swapped R/B", colors.map(|[r, g, b, a]| swatch_codes([b, g, r, a], bt709, limited))),
        ("swapped Cb/Cr", expected.map(|[luma, cb, cr]| [luma, cr, cb])),
    ];
    let native_error = swatch_distance(&actual, &expected);
    eprintln!("Apple transfer swatches {actual:?}; total code error vs limited BT.709: {native_error}");
    for (name, wrong) in controls {
        assert!(swatch_distance(&wrong, &expected) > 0, "negative control {name} must be distinguishable");
        let wrong_error = swatch_distance(&actual, &wrong);
        eprintln!("Apple transfer swatches: total code error vs {name}: {wrong_error}");
        assert!(native_error < wrong_error, "swatches match {name} at least as well as limited BT.709");
    }
    let mut max_luma_error = 0;
    for i in 0..24 {
        let rgba = picture(i);
        rgba_to_yuv420_8(&rgba, w, h, &mut y, &mut u, &mut v);
        let [native_y, native_cb, native_cr] = transfer.convert(&rgba);
        assert!(native_y.iter().all(|y| (16..=235).contains(y)), "frame {i}: luma outside video range");
        assert!(native_cb.iter().chain(&native_cr).all(|c| (16..=240).contains(c)), "frame {i}: chroma outside video range");
        let mut histogram = [0usize; 511];
        let mut examples = Vec::new();
        for (j, (&apple, &cpu)) in native_y.iter().zip(&y).enumerate() {
            let delta = i16::from(apple) - i16::from(cpu);
            histogram[(delta + 255) as usize] += 1;
            max_luma_error = max_luma_error.max(delta.unsigned_abs());
            if delta.unsigned_abs() > 1 && examples.len() < 5 {
                examples.push((j % w, j / w, &rgba[j * 4..j * 4 + 3], apple, cpu));
            }
        }
        let counts: Vec<_> = histogram.iter().enumerate().filter(|(_, count)| **count != 0).map(|(bin, count)| (bin as i16 - 255, *count)).collect();
        eprintln!("Moving frame {i}: signed Apple minus CPU luma {counts:?}; first >1 (x,y,rgb,Apple,CPU): {examples:?}");
    }
    eprintln!("Apple limited BT.709: eight swatches (all planes), moving luma max error {max_luma_error} code");
}

/// Compare hardware BGRA submission with an independently Apple-preconverted NV12 path.
/// Both share the transfer quantization for the relative luma gate; the CPU-planar roundtrip
/// remains an independent absolute quality and channel/range check on the BGRA result.
#[test]
fn rgba_pictures_encode_like_the_cpu_conversion() {
    let cfg = config_for(W, H, FPS, &hardware_settings()).expect("a hardware configuration");
    let Ok(mut rgb) = VtEncoder::with_rgba_input(cfg.clone()) else {
        eprintln!("SKIPPED: no VideoToolbox hardware H.264 encoder");
        return;
    };
    let mut cpu = VtEncoder::new(cfg.clone()).expect("the CPU-planar session opens where the RGB one does");
    let mut native = VtEncoder::new(cfg).expect("the Apple-planar session opens where the RGB one does");
    assert_eq!((rgb.input(), cpu.input(), native.input()), (VtInput::Bgra, VtInput::Nv12, VtInput::Nv12));
    let mut transfer = apple_nv12_transfer::Transfer::new();
    let n = 24u64;
    let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    let mut native_luma = Vec::new();
    for i in 0..n {
        let px = picture(i);
        match rgb.encode_rgba(i, &px) {
            Ok((packets, _)) => a.extend(packets),
            Err(why) => {
                eprintln!("SKIPPED: this VideoToolbox does not take RGBA pictures ({why})");
                return;
            }
        }
        rgba_to_yuv420_8(&px, W as usize, H as usize, &mut y, &mut u, &mut v);
        b.extend(cpu.encode(i, &y, &u, &v).expect("CPU-planar encode"));
        let [ny, nu, nv] = transfer.convert(&px);
        c.extend(native.encode(i, &ny, &nu, &nv).expect("Apple-planar encode"));
        native_luma.push(ny);
    }
    a.extend(rgb.flush().expect("BGRA flush"));
    b.extend(cpu.flush().expect("CPU-planar flush"));
    c.extend(native.flush().expect("Apple-planar flush"));
    let decode = |vt: &VtEncoder, packets: Vec<VtPacket>| {
        assert_eq!(packets.len() as u64, n);
        let packets: Vec<_> = packets.into_iter().map(|p| EncodedPacket { data: p.data, key: p.key, duration: 1, composition_offset: 0 }).collect();
        let frames = decode_planes(&entry_of(vt), &packets);
        assert_eq!(frames.len() as u64, n);
        frames
    };
    let (da, db, dc) = (decode(&rgb, a), decode(&cpu, b), decode(&native, c));
    let mut worst = [99.0f64; 3];
    let mut gap = 0.0f64;
    let mut apart = [0.0f64; 3];
    for (i, native_y) in native_luma.iter().enumerate() {
        rgba_to_yuv420_8(&picture(i as u64), W as usize, H as usize, &mut y, &mut u, &mut v);
        for (plane, reference) in [&y, &u, &v].into_iter().enumerate() {
            worst[plane] = worst[plane].min(psnr(&da[i][plane], reference));
            apart[plane] = apart[plane].max(mean_abs_diff(&da[i][plane], &db[i][plane]));
        }
        gap = gap.max(psnr(&dc[i][0], native_y) - psnr(&da[i][0], native_y));
    }
    eprintln!(
        "RGBA input: worst PSNR Y/Cb/Cr {worst:.1?} dB against CPU BT.709, mean difference from CPU-planar decode {apart:.2?} codes, luma gap vs Apple-planar {gap:.2} dB"
    );
    for c in 0..3 {
        assert!(worst[c] > 30.0, "plane {c}: worst PSNR {:.1} dB against our conversion", worst[c]);
        assert!(apart[c] < 2.0, "plane {c}: the paths are {:.2} codes apart on average", apart[c]);
    }
    assert!(gap < 3.0, "luma {gap:.1} dB below the Apple-planar path");
}
