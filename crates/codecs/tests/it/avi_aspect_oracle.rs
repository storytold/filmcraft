//! An AVI file's pixel aspect is the one its OpenDML video properties header (`vprp`) declares,
//! as ffprobe reads it (#5708). ffmpeg writes the frame aspect there (`-aspect`); before, every AVI
//! opened with square pixels.

use crate::common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::*;

/// ffprobe's sample aspect ratio of the first video stream, as (width, height).
fn ffprobe_sar(fp: &Path, file: &Path) -> (u32, u32) {
    let o = Command::new(fp)
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=sample_aspect_ratio", "-of", "csv=p=0"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .expect("run ffprobe");
    let text = String::from_utf8_lossy(&o.stdout);
    let (w, h) = text.trim().split_once(':').unwrap_or_else(|| panic!("{}: sample aspect ratio {text:?}", file.display()));
    (w.parse().unwrap(), h.parse().unwrap())
}

#[test]
fn avi_pixel_aspect_comes_from_the_video_properties_header() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let fp = filmcraft_testkit::require_ffprobe!();
    let ntsc = "testsrc2=size=720x480:rate=30000/1001";
    let pal = "testsrc2=size=720x576:rate=25";
    let cases: [(&str, &str, &[&str], bool); 5] = [
        ("avi_aspect_raw_4x3.avi", ntsc, &["-c:v", "rawvideo", "-pix_fmt", "yuv420p", "-aspect", "4:3"], false),
        ("avi_aspect_mjpeg_4x3.avi", ntsc, &["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-aspect", "4:3"], false),
        // no DV decoder yet, but the stream is listed with its aspect
        ("avi_aspect_dv_4x3.avi", ntsc, &["-c:v", "dvvideo", "-pix_fmt", "yuv411p", "-aspect", "4:3"], false),
        ("avi_aspect_mjpeg_16x9.avi", pal, &["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-aspect", "16:9"], false),
        // no aspect asked for: ffmpeg declares the picture's own shape, so the pixels stay square
        ("avi_aspect_mjpeg_square.avi", ntsc, &["-c:v", "mjpeg", "-pix_fmt", "yuvj420p"], true),
    ];
    for (name, input, codec, square) in cases {
        let mut args = vec!["-f", "lavfi", "-i", input, "-frames:v", "2"];
        args.extend_from_slice(codec);
        let path = fixture(&ff, name, &args).unwrap_or_else(|| panic!("{name}: ffmpeg could not write it"));
        let want = ffprobe_sar(&fp, &path);
        assert_eq!(want == (1, 1), square, "{name}: ffprobe reads {want:?}");
        let src = filmcraft_codecs::open_bytes(name, bytes(&path)).unwrap();
        let video = src.info().video.as_ref().unwrap();
        println!("{name}: {} {}x{} par {:?}", video.codec, video.width, video.height, video.par);
        assert_eq!(video.par, want, "{name}");
    }
}
