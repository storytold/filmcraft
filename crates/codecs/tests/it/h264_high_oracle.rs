//! H.264 High 4:2:2 and High 10 against ffmpeg: x264 writes each stream once (8-bit 4:2:2, 10-bit
//! 4:2:2 and 10-bit 4:2:0) and ffmpeg copies it into MP4, MOV, Matroska, MPEG-TS, MXF and AVI.
//! Every frame read through the media reader is ffmpeg's decode, sample for sample, in the frame
//! type of its format: 8-bit pictures as `Yuv8`, 10-bit ones as `Yuv16` at 10 bits, with the
//! chroma sampling they were coded in.

use crate::common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use common::*;
use filmcraft_frame::{Chroma, PixelData};
use filmcraft_media::FrameRequest;

/// Not a multiple of the macroblock size, so the SPS crops the bottom rows (and their 4:2:2
/// chroma rows, which are full height).
const SIZE: (usize, usize) = (176, 100);
const FRAMES: usize = 25;

struct Case {
    stem: &'static str,
    /// x264's input and ffmpeg's raw output pixel format.
    pix_fmt: &'static str,
    chroma: Chroma,
    bits: u32,
    label: &'static str,
}

const CASES: &[Case] = &[
    Case { stem: "h264_422_8bit", pix_fmt: "yuv422p", chroma: Chroma::C422, bits: 8, label: "YUV 4:2:2 8-bit" },
    Case { stem: "h264_422_10bit", pix_fmt: "yuv422p10le", chroma: Chroma::C422, bits: 10, label: "YUV 4:2:2 10-bit" },
    Case { stem: "h264_high10_420", pix_fmt: "yuv420p10le", chroma: Chroma::C420, bits: 10, label: "YUV 4:2:0 10-bit" },
];

/// The pixel formats `ffmpeg -h encoder=libx264` lists (a libx264 build may write 8-bit or 10-bit
/// only), or `None` when it lists none.
fn x264_pixel_formats(ff: &Path) -> Option<Vec<String>> {
    let out = Command::new(ff).args(["-hide_banner", "-h", "encoder=libx264"]).stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find_map(|l| l.trim().strip_prefix("Supported pixel formats:"))?;
    Some(line.split_whitespace().map(str::to_string).collect())
}

/// The case's stream in each container: x264 once, then stream copies. The caller has checked
/// that libx264 writes `c.pix_fmt`, so any failure here fails the test.
fn files(ff: &Path, c: &Case) -> Vec<std::path::PathBuf> {
    let source = format!("testsrc2=size={}x{}:rate=25:duration=1,noise=alls=12:allf=t", SIZE.0, SIZE.1);
    let args = ["-f", "lavfi", "-i", &source, "-c:v", "libx264", "-preset", "fast", "-bf", "2", "-g", "12", "-pix_fmt", c.pix_fmt];
    let mp4 = fixture(ff, &format!("{}.mp4", c.stem), &args).unwrap_or_else(|| panic!("{}: libx264 could not write it", c.stem));
    let mut out = vec![mp4.clone()];
    let input = mp4.to_str().unwrap();
    for ext in ["mov", "mkv", "ts", "mxf", "avi"] {
        // AVI holds H.264 as a byte stream, with start codes
        let args: &[&str] = if ext == "avi" { &["-i", input, "-c", "copy", "-bsf:v", "h264_mp4toannexb"] } else { &["-i", input, "-c", "copy"] };
        let copy = fixture(ff, &format!("{}.{ext}", c.stem), args).unwrap_or_else(|| panic!("{}: copy to {ext}", c.stem));
        out.push(copy);
    }
    out
}

/// PSNR of plane sets at `bits` (infinite when equal).
fn psnr(a: &[Vec<u16>], b: &[Vec<u16>], bits: u32) -> f64 {
    let (mut sse, mut n) = (0f64, 0u64);
    for (x, y) in a.iter().zip(b) {
        for (p, q) in x.iter().zip(y) {
            sse += (f64::from(*p) - f64::from(*q)).powi(2);
            n += 1;
        }
    }
    let peak = f64::from((1u32 << bits) - 1);
    if sse == 0.0 { f64::INFINITY } else { 10.0 * (peak * peak * n as f64 / sse).log10() }
}

#[test]
fn high_422_and_high_10_match_ffmpeg_in_every_container() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    if !filmcraft_testkit::ffmpeg_has_encoder(&ff, "libx264") {
        filmcraft_testkit::skip(module_path!(), "ffmpeg without libx264");
        return;
    }
    // when ffmpeg lists no formats, every case is tried
    let formats = x264_pixel_formats(&ff);
    let (w, h) = SIZE;
    for c in CASES {
        if formats.as_ref().is_some_and(|f| !f.iter().any(|p| p == c.pix_fmt)) {
            filmcraft_testkit::skip(c.stem, &format!("this ffmpeg's libx264 does not write {}", c.pix_fmt));
            continue;
        }
        let paths = files(&ff, c);
        let (cw, ch) = (w / 2, if c.chroma == Chroma::C422 { h } else { h / 2 });
        let bps = if c.bits > 8 { 2 } else { 1 };
        let fsize = (w * h + 2 * cw * ch) * bps;
        for path in paths {
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            let raw = ffmpeg_frames(&ff, &path, c.pix_fmt);
            assert_eq!(raw.len(), FRAMES * fsize, "{name}: ffmpeg decodes {FRAMES} {w}x{h} frames");
            let reader: filmcraft_media::SharedReader = Arc::new(filmcraft_media::reader::MemReader(bytes(&path)));
            let src = filmcraft_media::reader::open_reader(&name, reader, &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let v = src.info().video.clone().unwrap_or_else(|| panic!("{name}: no video stream"));
            assert_eq!((v.width as usize, v.height as usize), SIZE, "{name}: size");
            // Matroska and AVI report no pixel format for any codec
            let unlabelled = name.ends_with(".mkv") || name.ends_with(".avi");
            assert!(v.pixel_format.starts_with(c.label) || (v.pixel_format.is_empty() && unlabelled), "{name}: pixel format {:?}", v.pixel_format);
            let (mut worst, mut lowest) = (0u16, f64::INFINITY);
            for (i, want) in raw.chunks(fsize).enumerate() {
                let f = src.video_frame(FrameRequest::full(v.frame_rate.tick_of(i as i64))).unwrap_or_else(|e| panic!("{name}: frame {i}: {e}"));
                assert_eq!((f.width as usize, f.height as usize), SIZE, "{name}: frame {i} size");
                match (&f.data, c.bits) {
                    (PixelData::Yuv8 { chroma, .. }, 8) => assert_eq!(*chroma, c.chroma, "{name}: frame {i} chroma"),
                    (PixelData::Yuv16 { chroma, bits, .. }, 10) => assert_eq!((*chroma, *bits), (c.chroma, 10), "{name}: frame {i} format"),
                    _ => panic!("{name}: frame {i} is {}, not {}", f.format_label(), c.label),
                }
                let (ours, theirs) = (planes(&f), raw_planes(want, w, h, cw, ch, bps));
                worst = worst.max(max_diff(&ours, &theirs));
                lowest = lowest.min(psnr(&ours, &theirs, c.bits));
            }
            println!("{name}: {FRAMES} frames, largest difference {worst}, lowest PSNR {lowest:.1} dB");
            assert_eq!(worst, 0, "{name}: frames differ from ffmpeg's (lowest PSNR {lowest:.1} dB)");
        }
    }
}
