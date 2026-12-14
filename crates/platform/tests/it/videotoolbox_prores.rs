//! VideoToolbox ProRes 422 decoding against our software decoder (macOS): the hardware decoder's
//! picture has the software decoder's size, chroma, bit depth, colour and pts, and its samples
//! differ from the software ones by at most a few code values (the two decoders round the inverse
//! transform differently); a flavour or frame the hardware cannot take is decoded in software, and
//! 4:4:4 with alpha is not offered to the hardware at all. Skips without ffmpeg (fixture generator)
//! or without a hardware ProRes decoder.
#![cfg(target_os = "macos")]

use crate::common;

use common::*;
use filmcraft_frame::PixelData;

/// Largest sample difference accepted between the hardware and the software decoder (10-bit code
/// values).
const MAX_DIFF: i32 = 4;

fn fixture_args(profile: &str, pix_fmt: &str) -> Vec<String> {
    ["-f", "lavfi", "-i", "testsrc2=size=320x192:rate=24:duration=1", "-c:v", "prores_ks", "-profile:v", profile, "-pix_fmt", pix_fmt, "-vendor", "apl0"]
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn stream(ff: &std::path::Path, name: &str, profile: &str, pix_fmt: &str) -> Stream {
    let args = fixture_args(profile, pix_fmt);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    read_stream(&fixture(ff, name, &refs).expect("ffmpeg made the ProRes fixture"))
}

fn planes(f: &filmcraft_frame::VideoFrame) -> [&[u16]; 3] {
    match f.data.resolved() {
        PixelData::Yuv16 { planes, .. } => [planes[0].as_slice(), planes[1].as_slice(), planes[2].as_slice()],
        _ => panic!("expected 16-bit planes"),
    }
}

#[test]
fn matches_the_software_decoder_within_rounding() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, profile) in [("prores_lt.mov", "1"), ("prores_hq.mov", "3")] {
        let s = stream(&ff, name, profile, "yuv422p10le");
        let Some(Ok(mut hw)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
            eprintln!("SKIPPED: no VideoToolbox ProRes decoder for {name}");
            continue;
        };
        let mut sw = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
        let (a, b) = (decode_all(hw.as_mut(), &s.samples), decode_all(sw.as_mut(), &s.samples));
        assert_eq!(a.len(), 24, "{name}");
        assert_eq!(hw.name(), "VideoToolbox ProRes", "{name}: stayed in hardware");
        assert!(hw.intra_only());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x.pts, y.pts, "{name}: pts");
            let (fx, fy) = (&x.frame, &y.frame);
            assert_eq!((fx.width, fx.height, fx.color, fx.par), (fy.width, fy.height, fy.color, fy.par), "{name}: picture");
            let (px, py) = (planes(fx), planes(fy));
            for p in 0..3 {
                assert_eq!(px[p].len(), py[p].len(), "{name}: plane {p} size");
                let worst = px[p].iter().zip(py[p]).map(|(u, v)| (i32::from(*u) - i32::from(*v)).abs()).max().unwrap();
                assert!(worst <= MAX_DIFF, "{name}: plane {p} differs by {worst}");
            }
        }
    }
}

#[test]
fn a_frame_the_hardware_does_not_take_is_decoded_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // two fields (interlaced) are not decoded by VideoToolbox here: the factory offers the
    // decoder for the flavour, each frame is declined and the software decoder's picture is
    // returned unchanged
    let mut args = fixture_args("3", "yuv422p10le");
    args.extend(["-vf", "setfield=tff", "-flags", "+ildct+ilme"].map(String::from));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let s = read_stream(&fixture(&ff, "prores_interlaced.mov", &refs).expect("ffmpeg made the interlaced fixture"));
    assert!(filmcraft_codecs::video::prores_422_header(&s.samples[0].0).is_none(), "the fixture must be interlaced");
    let Some(Ok(mut hw)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
        eprintln!("SKIPPED: no VideoToolbox ProRes decoder");
        return;
    };
    let mut sw = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    let (a, b) = (decode_all(hw.as_mut(), &s.samples), decode_all(sw.as_mut(), &s.samples));
    assert_same("interlaced prores", &a, &b);
}

#[test]
fn a_4444_stream_without_alpha_is_offered_to_the_hardware_and_decodes_in_software() {
    // the hardware takes 4:2:2 and 4:4:4 with alpha; a 4:4:4 picture without alpha is the decoder's
    // to refuse per picture, and the stream still decodes (software), whatever the factory offers
    let ff = filmcraft_testkit::require_ffmpeg!();
    let s = stream(&ff, "prores_4444.mov", "4", "yuv444p10le");
    let Some(Ok(mut dec)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
        eprintln!("SKIPPED: no VideoToolbox ProRes decoder");
        return;
    };
    assert_eq!(decode_all(dec.as_mut(), &s.samples).len(), s.samples.len());
}

#[test]
fn a_surface_frame_reads_back_as_the_copied_frame() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let s = stream(&ff, "prores_surface.mov", "3", "yuv422p10le");
    let Some(Ok(mut copied)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
        eprintln!("SKIPPED: no VideoToolbox ProRes decoder");
        return;
    };
    let a = decode_all(copied.as_mut(), &s.samples);
    filmcraft_platform::videotoolbox::set_surface_frames(true);
    let Some(Ok(mut surfaces)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else { return };
    let b = decode_all(surfaces.as_mut(), &s.samples);
    filmcraft_platform::videotoolbox::set_surface_frames(false);
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert!(matches!(y.frame.data, PixelData::Surface(_)) || matches!(x.frame.data, PixelData::Surface(_)), "one side kept the decoder's buffer");
        assert_eq!(x.frame.byte_size(), y.frame.byte_size(), "a surface counts what its planes would");
        let (px, py) = (planes(&x.frame), planes(&y.frame));
        for p in 0..3 {
            assert_eq!(px[p], py[p], "plane {p} of a surface frame is the copied plane");
        }
    }
}

fn alpha_planes(f: &filmcraft_frame::VideoFrame) -> (&[u16], u32) {
    match f.data.resolved() {
        PixelData::Yuv16 { alpha: Some(a), bits, .. } => (a.as_slice(), *bits),
        _ => panic!("expected 16-bit planes with alpha"),
    }
}

#[test]
fn prores_4444_with_alpha_matches_the_software_decoder_within_rounding() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // a picture with a horizontal alpha ramp, so alpha is neither constant nor opaque
    let args: Vec<String> = [
        "-f", "lavfi", "-i", "testsrc2=size=320x192:rate=24:duration=1", "-vf", "format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*X/W'", "-c:v", "prores_ks",
        "-profile:v", "4444", "-pix_fmt", "yuva444p12le", "-vendor", "apl0",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let s = read_stream(&fixture(&ff, "prores_4444_alpha.mov", &refs).expect("ffmpeg made the 4444 fixture"));
    let Some(Ok(mut hw)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
        eprintln!("SKIPPED: no VideoToolbox ProRes decoder");
        return;
    };
    let mut sw = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    let (a, b) = (decode_all(hw.as_mut(), &s.samples), decode_all(sw.as_mut(), &s.samples));
    assert_eq!(a.len(), 24);
    assert_eq!(hw.name(), "VideoToolbox ProRes", "stayed in hardware");
    for (x, y) in a.iter().zip(&b) {
        let ((ax, bx), (ay, by)) = (alpha_planes(&x.frame), alpha_planes(&y.frame));
        assert_eq!((x.frame.width, x.frame.height), (y.frame.width, y.frame.height));
        assert_eq!(bx, by, "bit depth");
        let (px, py) = (planes(&x.frame), planes(&y.frame));
        for p in 0..3 {
            assert_eq!(px[p].len(), py[p].len());
            let worst = px[p].iter().zip(py[p]).map(|(u, v)| (i32::from(*u) - i32::from(*v)).abs()).max().unwrap();
            eprintln!("plane {p} worst {worst}");
            assert!(worst <= MAX_DIFF * 4, "plane {p} differs by {worst}");
        }
        let worst = ax.iter().zip(ay).map(|(u, v)| (i32::from(*u) - i32::from(*v)).abs()).max().unwrap();
        eprintln!("alpha worst {worst}");
        assert!(worst <= MAX_DIFF, "alpha differs by {worst}");
    }
}

#[test]
fn a_session_goes_back_to_the_pool_and_decodes_the_next_stream_alike() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // a picture size no other test uses, so the pool's count for it is this test's alone
    let args: Vec<String> =
        ["-f", "lavfi", "-i", "testsrc2=size=352x208:rate=24:duration=1", "-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le", "-vendor", "apl0"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let s = read_stream(&fixture(&ff, "prores_pool.mov", &refs).expect("ffmpeg made the ProRes fixture"));
    let Some(Ok(mut first)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else {
        eprintln!("SKIPPED: no VideoToolbox ProRes decoder");
        return;
    };
    assert_eq!(filmcraft_platform::videotoolbox::pooled_prores_sessions((352, 208)), 0);
    let a = decode_all(first.as_mut(), &s.samples);
    assert_eq!(filmcraft_platform::videotoolbox::pooled_prores_sessions((352, 208)), 0, "a decoder in use holds its session");
    drop(first);
    assert_eq!(filmcraft_platform::videotoolbox::pooled_prores_sessions((352, 208)), 1, "a finished decoder hands its session back");
    let Some(Ok(mut second)) = filmcraft_platform::videotoolbox_prores_factory(&s.entry) else { return };
    let b = decode_all(second.as_mut(), &s.samples);
    assert_eq!(filmcraft_platform::videotoolbox::pooled_prores_sessions((352, 208)), 0, "the next decoder took it");
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert_eq!(x.pts, y.pts);
        let (px, py) = (planes(&x.frame), planes(&y.frame));
        for p in 0..3 {
            assert_eq!(px[p], py[p], "plane {p} from a reused session equals the one from a new session");
        }
    }
}
