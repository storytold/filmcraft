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
    match &f.data {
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
fn only_the_422_flavours_are_offered_to_the_hardware() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let s = stream(&ff, "prores_4444.mov", "4", "yuv444p10le");
    assert!(filmcraft_platform::videotoolbox_prores_factory(&s.entry).is_none());
}
