//! Intel oneVPL decoding of HEVC 4:2:2 10-bit (Windows): every picture of a 4:2:2 10-bit fixture
//! must match ffmpeg's own `yuv422p10le` decode bit for bit, also after `reset` and a decode of
//! the whole stream again. Skips without ffmpeg (the fixture generator) or without a oneVPL
//! hardware HEVC decoder on this machine.
#![cfg(target_os = "windows")]

use crate::common;

use common::*;
use filmcraft_codecs::{DecodedFrame, VideoDecoder};

/// The hardware decoder for a stream, or `None` (skip) when this machine has none for it.
fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::onevpl_factory(&s.entry) {
        Some(Ok(d)) => {
            assert!(d.name().starts_with("oneVPL"), "{}", d.name());
            Some(d)
        }
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            eprintln!("SKIPPED: no oneVPL hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

/// ffmpeg's own decode of the file, frame by frame, as planar 4:2:2 10-bit samples (10-bit values
/// in the low bits of the 16-bit words, luma then Cb then Cr).
fn ffmpeg_frames(ff: &std::path::Path, path: &std::path::Path, w: usize, h: usize) -> Vec<Vec<u16>> {
    let o =
        std::process::Command::new(ff).args(["-v", "error", "-i", path.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "yuv422p10le", "-"]).output().unwrap();
    let frame = (w * h + 2 * (w / 2) * h) * 2;
    assert_eq!(o.stdout.len() % frame, 0, "ffmpeg's output holds whole frames");
    o.stdout.chunks_exact(frame).map(|f| f.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])).collect()).collect()
}

/// Every picture of `out` is `reference`, sample for sample.
fn assert_matches(what: &str, out: &[DecodedFrame], reference: &[Vec<u16>], w: usize, h: usize) {
    assert_eq!(out.len(), reference.len(), "{what}: frame count");
    for (i, (f, raw)) in out.iter().zip(reference).enumerate() {
        let filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } = &f.frame.data else { panic!("{what}: 16-bit planes") };
        assert_eq!((*chroma, *bits), (filmcraft_frame::Chroma::C422, 10), "{what}: frame {i} format");
        assert_eq!((f.frame.width, f.frame.height), (w as u32, h as u32), "{what}: frame {i} size");
        let (luma, chroma_size) = (w * h, (w / 2) * h);
        assert!(planes[0][..] == raw[..luma], "{what}: frame {i} luma differs from ffmpeg");
        assert!(planes[1][..] == raw[luma..luma + chroma_size], "{what}: frame {i} Cb differs from ffmpeg");
        assert!(planes[2][..] == raw[luma + chroma_size..], "{what}: frame {i} Cr differs from ffmpeg");
    }
}

/// Encode `name` from the test pattern at `size` (plus `extra` x265 parameters), decode it in
/// hardware and compare every picture with ffmpeg's, then again after a `reset`.
fn check(name: &str, size: &str, extra: &str, w: usize, h: usize) {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let src = format!("testsrc2=s={size}:r=24:d=1,noise=alls=12:allf=t");
    let params = format!("log-level=error:bframes=3:keyint=12:min-keyint=12:scenecut=0{extra}");
    let args = ["-f", "lavfi", "-i", &src, "-c:v", "libx265", "-preset", "fast", "-tag:v", "hvc1", "-x265-params", &params, "-pix_fmt", "yuv422p10le"];
    let Some(path) = fixture(&ff, name, &args) else { return };
    let s = read_stream(&path);
    let Some(mut hw) = hardware(&s) else { return };
    let reference = ffmpeg_frames(&ff, &path, w, h);
    assert!(reference.len() >= 20, "{} frames in {name}", reference.len());

    assert_matches("oneVPL", &decode_all(hw.as_mut(), &s.samples), &reference, w, h);
    assert!(hw.name().starts_with("oneVPL"), "decoded in hardware ({})", hw.name());

    // a seek: after `reset` the decoder starts over from the stream's parameter sets
    hw.reset();
    assert_matches("oneVPL after a reset", &decode_all(hw.as_mut(), &s.samples), &reference, w, h);
}

#[test]
fn hevc_422_10bit_matches_ffmpeg() {
    check("hevc_422_10.mp4", "640x360", "", 640, 360);
}

/// Two slices per picture: the access unit goes to the decoder whole (`MFX_BITSTREAM_COMPLETE_FRAME`),
/// and a decoder that took only the first slice would show half a picture.
#[test]
fn hevc_422_10bit_two_slices_matches_ffmpeg() {
    check("hevc_422_10_slices2.mp4", "1280x720", ":slices=2", 1280, 720);
}
