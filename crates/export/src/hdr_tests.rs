//! HDR plumbing shared by hardware encoders: the 10-bit 4:2:0 converter, the HDR probe registry, the
//! decision whether an export is HDR, and the one definition of the HDR10 static metadata.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const BT2020: (f32, f32) = (0.2627, 0.0593);

fn convert(rgb: &[f32], w: usize, h: usize) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    rgbf_to_yuv420_10(rgb, w, h, Matrix::new(BT2020.0, BT2020.1), &mut y, &mut u, &mut v).unwrap();
    (y, u, v)
}

fn flat(w: usize, h: usize, px: [f32; 3]) -> Vec<f32> {
    px.iter().copied().cycle().take(w * h * 3).collect()
}

#[test]
fn black_white_and_grey_have_the_limited_range_codes() {
    for (px, code) in [([0.0; 3], 64u16), ([1.0; 3], 940), ([0.5; 3], 502)] {
        let (y, u, v) = convert(&flat(4, 4, px), 4, 4);
        assert!(y.iter().all(|c| *c == code), "{px:?}: {y:?}");
        assert!(u.iter().chain(&v).all(|c| *c == 512), "{px:?}: neutral chroma");
        assert_eq!((y.len(), u.len(), v.len()), (16, 4, 4));
    }
}

#[test]
fn bt2020_primaries_have_exact_codes() {
    // (R', G', B') -> (Y, Cb, Cr) with the BT.2020 non-constant-luminance matrix, 10-bit limited range
    for (px, want) in [
        ([1.0, 0.0, 0.0], (294u16, 387u16, 960u16)),
        ([0.0, 1.0, 0.0], (658, 189, 100)),
        ([0.0, 0.0, 1.0], (116, 960, 476)),
        ([1.0, 0.5, 0.0], (591, 225, 754)),
    ] {
        let (y, u, v) = convert(&flat(2, 2, px), 2, 2);
        assert_eq!((y[0], u[0], v[0]), want, "{px:?}");
    }
}

#[test]
fn out_of_range_and_non_finite_values_clamp_instead_of_wrapping() {
    // above 1, below 0 and infinities clamp to the legal range; NaN counts as 0 (black, not code 0)
    let mut px = vec![0.0f32; 4 * 3];
    px[..3].copy_from_slice(&[2.0, 2.0, 2.0]);
    px[3..6].copy_from_slice(&[-1.0, -5.0, -0.5]);
    px[6..9].copy_from_slice(&[f32::INFINITY, f32::INFINITY, f32::INFINITY]);
    px[9..].copy_from_slice(&[f32::NAN, f32::NEG_INFINITY, f32::NAN]);
    let (y, u, v) = convert(&px, 4, 1);
    assert_eq!(y, vec![940, 64, 940, 64]);
    assert!(u.iter().chain(&v).all(|c| (64..=960).contains(c)), "{u:?} {v:?}");
    // all NaN: black
    let (y, u, v) = convert(&[f32::NAN; 2 * 2 * 3], 2, 2);
    assert_eq!((y, u, v), (vec![64; 4], vec![512], vec![512]));
}

#[test]
fn odd_sizes_average_the_pixels_they_have() {
    // 3x3: the chroma planes are 2x2; the right column and bottom row average one or two pixels
    let (y, u, v) = convert(&flat(3, 3, [1.0, 0.0, 0.0]), 3, 3);
    assert_eq!((y.len(), u.len(), v.len()), (9, 4, 4));
    assert!(y.iter().all(|c| *c == 294) && u.iter().all(|c| *c == 387) && v.iter().all(|c| *c == 960));
    // 1x1
    let (y, u, v) = convert(&[0.0, 0.0, 1.0], 1, 1);
    assert_eq!((y, u, v), (vec![116], vec![960], vec![476]));
    // chroma is the mean over the 2x2 block: red and blue pixels give the mean of their Cb and Cr
    let rgb = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    let (y, u, v) = convert(&rgb, 2, 2);
    assert_eq!(y, vec![294, 116, 294, 116]);
    assert_eq!((u[0], v[0]), ((387u16 + 960) / 2, (960u16 + 476) / 2));
}

#[test]
fn a_ramp_has_every_code_a_10_bit_picture_can_have() {
    // a smooth horizontal ramp: 877 distinct luma codes in 64..=940, far more than 8 bits hold
    let w = 1024usize;
    let rgb: Vec<f32> = (0..w).flat_map(|x| [x as f32 / (w - 1) as f32; 3]).collect();
    let (y, _, _) = convert(&rgb, w, 1);
    let mut codes: Vec<u16> = y.clone();
    codes.dedup();
    assert_eq!((y[0], y[w - 1]), (64, 940));
    assert_eq!(codes.len(), 877, "{} distinct codes", codes.len());
    assert!(y.windows(2).all(|p| p[0] <= p[1]));
}

#[test]
fn hostile_input_is_an_error_not_a_panic() {
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    let mut run = |rgb: &[f32], w: usize, h: usize| rgbf_to_yuv420_10(rgb, w, h, Matrix::new(0.2627, 0.0593), &mut y, &mut u, &mut v);
    assert!(run(&[], 0, 0).is_err());
    assert!(run(&[0.0; 3], 0, 1).is_err());
    assert!(run(&[0.0; 3], 1, 0).is_err());
    assert!(run(&[0.0; 11], 2, 2).is_err(), "short");
    assert!(run(&[0.0; 13], 2, 2).is_err(), "long");
    assert!(run(&[0.0; 6], 2, 2).is_err());
    assert!(run(&[0.0; 3], usize::MAX, 2).is_err(), "w*h overflows");
    assert!(run(&[0.0; 3], usize::MAX / 2, 3).is_err(), "w*h*3 overflows");
    assert!(run(&[0.0; 3], 1 << 40, 1 << 40).is_err());
}

#[test]
fn the_hdr_probe_registry_follows_its_probes() {
    static HERE: AtomicBool = AtomicBool::new(false);
    fn probe() -> bool {
        HERE.load(Ordering::SeqCst)
    }
    // a format nothing registered a probe for is never HDR; registering twice is harmless
    assert!(!hdr_available(Format::ProRes));
    register_hdr_probe(Format::ProRes, probe);
    register_hdr_probe(Format::ProRes, probe);
    assert!(!hdr_available(Format::ProRes));
    HERE.store(true, Ordering::SeqCst);
    assert!(hdr_available(Format::ProRes));
    assert!(!hdr_available(Format::DnxHr), "probes are per format");
    HERE.store(false, Ordering::SeqCst);
    assert!(!hdr_available(Format::ProRes));
}

#[test]
fn which_exports_are_hdr() {
    use crate::job::hdr_output;
    let never = |_: Format| false;
    let hevc_only = |f: Format| f == Format::Hevc;
    // H.264, ProRes, DNxHR and APV follow the working space, whatever the probes say
    for f in [Format::H264, Format::ProRes, Format::DnxHr, Format::Apv] {
        assert!(hdr_output(true, false, f, never), "{f:?}");
        assert!(!hdr_output(false, false, f, hevc_only), "{f:?}: SDR working space");
        assert!(!hdr_output(true, true, f, hevc_only), "{f:?}: SDR asked for");
    }
    // H.265 plans HDR with the built-in software Main 10 encoder even without a registered probe
    assert!(hdr_output(true, false, Format::Hevc, never), "built-in software encoder writes Main 10 HDR");
    assert!(hdr_output(true, false, Format::Hevc, hevc_only));
    assert!(!hdr_output(true, true, Format::Hevc, never), "settings.sdr forces SDR");
    assert!(!hdr_output(true, true, Format::Hevc, hevc_only), "settings.sdr forces SDR");
    assert!(!hdr_output(false, false, Format::Hevc, never), "SDR working space");
    assert!(!hdr_output(false, false, Format::Hevc, hevc_only));
    // AV1 only where a registered encoder writes HDR
    let av1_only = |f: Format| f == Format::Av1;
    assert!(!hdr_output(true, false, Format::Av1, never), "no probe: tone-mapped SDR");
    assert!(hdr_output(true, false, Format::Av1, av1_only));
    assert!(!hdr_output(true, true, Format::Av1, av1_only), "settings.sdr forces SDR");
    assert!(!hdr_output(false, false, Format::Av1, av1_only));
    // formats without HDR output
    assert!(!hdr_output(true, false, Format::Mjpeg, |_| true));
}

#[test]
fn hevc_plans_hdr_for_pq_or_hlg_without_probe_and_honours_sdr_override() {
    use crate::job::hdr_output;
    use filmcraft_color::WorkingSpace;

    let no_probe = |_: Format| false;

    // Both Rec2100 PQ and HLG are HDR working spaces
    for ws in [WorkingSpace::Rec2100Pq, WorkingSpace::Rec2100Hlg] {
        assert!(ws.is_hdr(), "{ws:?} is an HDR working space");
        // No-probe case: HEVC plans HDR via the built-in Main 10 software encoder
        assert!(hdr_output(ws.is_hdr(), false, Format::Hevc, no_probe), "{ws:?}: plans HDR without registered probe");
        // SDR override: setting sdr = true preserves SDR output even for PQ/HLG
        assert!(!hdr_output(ws.is_hdr(), true, Format::Hevc, no_probe), "{ws:?}: sdr override forces SDR");
    }

    // SDR working space is never HDR
    assert!(!hdr_output(WorkingSpace::Rec709.is_hdr(), false, Format::Hevc, no_probe));
    assert!(!hdr_output(WorkingSpace::Rec709.is_hdr(), true, Format::Hevc, no_probe));

    // Verify software HEVC encoder configures Main 10 for PQ/HLG HDR signals and Main for SDR
    for signal in [ColorSignal::PQ, ColorSignal::HLG] {
        let s = ExportSettings { format: Format::Hevc, signal, ..Default::default() };
        let enc = encoders::hevc_factory(Format::Hevc, 64, 48, FrameRate::FPS_24, &s).unwrap().unwrap();
        let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &enc.sample_entry().codec else { panic!() };
        assert_eq!(cfg.general_profile_idc, 2, "Main 10 profile (profile_idc 2) for {signal:?}");
    }
    let s_sdr = ExportSettings { format: Format::Hevc, signal: ColorSignal::default(), sdr: true, ..Default::default() };
    let enc_sdr = encoders::hevc_factory(Format::Hevc, 64, 48, FrameRate::FPS_24, &s_sdr).unwrap().unwrap();
    let filmcraft_isobmff::CodecConfig::Hevc(cfg_sdr) = &enc_sdr.sample_entry().codec else { panic!() };
    assert_eq!(cfg_sdr.general_profile_idc, 1, "Main profile (profile_idc 1) for SDR");
}

#[test]
fn only_pq_has_static_metadata_and_it_is_what_h264_writes() {
    assert!(ColorSignal::HLG.static_metadata().is_none());
    assert!(ColorSignal::default().static_metadata().is_none());
    let (md, cll) = ColorSignal::PQ.static_metadata().unwrap();
    assert_eq!(cll, (0, 0));
    assert_eq!(md, filmcraft_isobmff::MasteringDisplay::bt2020(1000.0, 0.0001));
    assert_eq!(md.to_bytes().len(), 24);
    // the box on the sample entry is the same value
    let mut e = filmcraft_isobmff::SampleEntry::hevc(Default::default(), 64, 64);
    ColorSignal::PQ.apply_to(&mut e, false);
    let v = e.video.as_ref().unwrap();
    assert_eq!((v.mastering_display, v.content_light), (Some(md), Some((0, 0))));
    let mut e = filmcraft_isobmff::SampleEntry::hevc(Default::default(), 64, 64);
    ColorSignal::HLG.apply_to(&mut e, false);
    let v = e.video.as_ref().unwrap();
    assert!(v.color.is_some() && v.mastering_display.is_none() && v.content_light.is_none());
}

/// Remove emulation-prevention bytes (`00 00 03` -> `00 00`).
fn unescape(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &x in b {
        if zeros >= 2 && x == 3 {
            zeros = 0;
            continue;
        }
        zeros = if x == 0 { zeros + 1 } else { 0 };
        out.push(x);
    }
    out
}

#[test]
fn the_software_h264_sei_is_the_static_metadata_laid_out_as_messages() {
    let s = ExportSettings { format: Format::H264, signal: ColorSignal::PQ, ..Default::default() };
    let mut enc = h264_factory(Format::H264, 64, 64, FrameRate::FPS_24, &s).unwrap().unwrap();
    let rgb = vec![0.5f32; 64 * 64 * 3];
    let mut packets = enc.encode(&EncoderFrame { width: 64, height: 64, rgba: &[], hdr: Some(&rgb), index: 0 }).unwrap();
    packets.extend(enc.flush().unwrap());
    // find the SEI NAL unit (type 6) of the length-prefixed first access unit
    let data = &packets[0].data;
    let (mut pos, mut sei) = (0usize, None);
    while let Some(len) = data.get(pos..pos + 4) {
        let n = u32::from_be_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let nal = &data[pos + 4..pos + 4 + n];
        if nal[0] & 0x1f == 6 {
            sei = Some(unescape(&nal[1..]));
        }
        pos += 4 + n;
    }
    let sei = sei.expect("an SEI NAL unit in the first access unit");
    let (md, (cll, fall)) = ColorSignal::PQ.static_metadata().unwrap();
    let mut want = vec![137u8, 24];
    want.extend(md.to_bytes());
    want.extend([144u8, 4]);
    want.extend(cll.to_be_bytes());
    want.extend(fall.to_be_bytes());
    want.push(0x80);
    assert_eq!(sei, want);
}

#[test]
fn software_h264_keeps_the_filmcraft_encoder_identification() {
    let s = ExportSettings { format: Format::H264, include_audio: false, ..Default::default() };
    let mut enc = h264_factory(Format::H264, 64, 64, FrameRate::FPS_24, &s).unwrap().unwrap();
    let rgba = vec![128u8; 64 * 64 * 4];
    let mut packets = enc.encode(&EncoderFrame { width: 64, height: 64, rgba: &rgba, hdr: None, index: 0 }).unwrap();
    packets.extend(enc.flush().unwrap());
    let first = String::from_utf8_lossy(&packets[0].data);
    let expected = format!("filmcraft-h264enc {}", env!("CARGO_PKG_VERSION"));
    assert!(first.contains(&format!("{expected} - clean-room H.264 encoder")), "FilmCraft identification missing from first access unit: {first:?}");
    assert!(!first.contains("craft-h264enc 0.1.0 - clean-room H.264 encoder"), "shared crate default writer leaked into the FilmCraft bitstream");
}

/// #2142: SDR gets its `colr` box as well (nclc in MOV, nclx in MP4), and no HDR metadata.
#[test]
fn sdr_gets_a_colr_box_and_no_hdr_metadata() {
    let mut e = filmcraft_isobmff::SampleEntry::prores(filmcraft_isobmff::FourCc(*b"apch"), 64, 64);
    ColorSignal::default().apply_to(&mut e, true);
    let v = e.video.as_ref().unwrap();
    assert_eq!(v.color, Some(filmcraft_isobmff::ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 }));
    assert!(v.mastering_display.is_none() && v.content_light.is_none());
    let mut e = filmcraft_isobmff::SampleEntry::hevc(Default::default(), 64, 64);
    ColorSignal::default().apply_to(&mut e, false);
    let v = e.video.as_ref().unwrap();
    assert_eq!(v.color, Some(filmcraft_isobmff::ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false }));
}

/// RGBA8 to 10-bit 4:2:0 for High 10 keeps the matrix precision: the limited-range codes, the
/// 8-bit converter's values times four (within the 8-bit rounding), and errors for hostile sizes.
#[test]
fn rgba8_to_10_bit_has_the_limited_range_codes() {
    let px = |w: usize, h: usize, c: [u8; 4]| c.repeat(w * h);
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    for (c, yc) in [([0, 0, 0, 255], 64), ([255, 255, 255, 255], 940)] {
        rgba_to_yuv420_10(&px(4, 2, c), 4, 2, &mut y, &mut u, &mut v).unwrap();
        assert!(y.iter().all(|&s| s == yc) && u.iter().chain(&v).all(|&s| s == 512), "{c:?}: {y:?} {u:?} {v:?}");
    }
    // a colour ramp: within one 8-bit step (four 10-bit codes) of the 8-bit conversion scaled up
    let (w, h) = (64, 4);
    let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i * 4) as u8, (255 - i * 3 % 256) as u8, (i * 7 % 256) as u8, 255]).collect();
    rgba_to_yuv420_10(&rgba, w, h, &mut y, &mut u, &mut v).unwrap();
    let (mut y8, mut u8_, mut v8) = (Vec::new(), Vec::new(), Vec::new());
    rgba_to_yuv420_8(&rgba, w, h, &mut y8, &mut u8_, &mut v8);
    for (a, b) in y.iter().zip(&y8).chain(u.iter().zip(&u8_)).chain(v.iter().zip(&v8)) {
        assert!((i32::from(*a) - 4 * i32::from(*b)).abs() <= 2, "{a} vs 4 x {b}");
    }
    // odd sizes round the chroma planes up
    rgba_to_yuv420_10(&px(3, 3, [10, 20, 30, 255]), 3, 3, &mut y, &mut u, &mut v).unwrap();
    assert_eq!((y.len(), u.len(), v.len()), (9, 4, 4));
    // wrong lengths, zero and overflowing sizes are errors
    assert!(rgba_to_yuv420_10(&[0; 15], 2, 2, &mut y, &mut u, &mut v).is_err());
    assert!(rgba_to_yuv420_10(&[], 0, 0, &mut y, &mut u, &mut v).is_err());
    assert!(rgba_to_yuv420_10(&[0; 16], usize::MAX, 2, &mut y, &mut u, &mut v).is_err());
}

/// High 10 encodes SDR and HDR frames at 10 bits: profile 110 and 10-bit depths in the avcC, every
/// picture coded (#1221).
#[test]
fn high10_export_encodes_sdr_and_hdr_frames_at_10_bits() {
    for signal in [ColorSignal::default(), ColorSignal::PQ, ColorSignal::HLG] {
        for intra in [false, true] {
            let s = ExportSettings { format: Format::H264, signal, h264_profile: H264Profile::High10, h264_intra_only: intra, ..Default::default() };
            let mut enc = h264_factory(Format::H264, 64, 48, FrameRate::FPS_24, &s).unwrap().unwrap();
            let rgb = vec![0.5f32; 64 * 48 * 3];
            let rgba = vec![128u8; 64 * 48 * 4];
            let mut packets = Vec::new();
            for index in 0..4 {
                let hdr = signal.is_hdr().then_some(&rgb[..]);
                packets.extend(enc.encode(&EncoderFrame { width: 64, height: 48, rgba: &rgba, hdr, index }).unwrap());
            }
            packets.extend(enc.flush().unwrap());
            assert_eq!(packets.len(), 4, "{signal:?}");
            assert_eq!(packets.iter().all(|p| p.key), intra, "{signal:?} intra {intra}");
            let e = enc.sample_entry();
            let filmcraft_isobmff::CodecConfig::Avc(c) = &e.codec else { panic!("{:?}", e.codec) };
            assert_eq!(c.profile, 110);
            assert_eq!(c.compatibility & 0x10 != 0, intra, "constraint_set3 marks High 10 Intra");
            assert_eq!(c.ext, [0xFD, 0xFA, 0xFA, 0x00]);
        }
    }
}
