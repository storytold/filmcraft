//! Regression and contrast tests for open-GOP leading pictures in H.264.
//!
//! When a seek starts a decoder run at a non-IDR I picture, the decoder emits that picture's
//! leading pictures without the previous GOP's references. Those broken leading pictures must not
//! be cached, or a later seek to one returns the wrong pixels. Closed-GOP (including B-frame
//! reordering) and IDR-only streams have no leading pictures before the run's start and keep the
//! exact same pixels and cache behaviour.

use crate::common;

use std::path::Path;
use std::sync::Arc;

use common::*;
use filmcraft_media::FrameRequest;

fn check_stream(ff: &Path, name: &str, x264_args: &[&str], extra_seeks: &[usize]) {
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=320x240:r=30:d=3,noise=alls=10:allf=t"];
    args.extend_from_slice(x264_args);
    let Some(file) = fixture(ff, name, &args) else {
        filmcraft_testkit::skip(name, "ffmpeg without libx264");
        return;
    };

    let (w, h) = (320usize, 240usize);
    let fsize = w * h + 2 * (w / 2) * (h / 2);
    let raw = ffmpeg_frames(ff, &file, "yuv420p");
    let n = raw.len() / fsize;
    assert_eq!(n, 90, "{name}: expected 90 frames, got {n}");
    let ref_planes = |j: usize| raw_planes(&raw[j * fsize..(j + 1) * fsize], w, h, w / 2, h / 2, 1);

    // Seek sequence on a shared source: reproduces leading-picture cache poisoning when
    // `store_output` caches pictures before the run's floor.
    let src = filmcraft_codecs::open_bytes(name, bytes(&file)).expect("open");
    let rate = src.info().frame_rate();
    let mut order = vec![0, n - 1, n / 2, 3, n / 2, n - 2, 1, n / 3, n - 1, 0];
    order.extend_from_slice(extra_seeks);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    order.extend((0..24).map(|_| rng.below(n as u64) as usize));

    for (step, &j) in order.iter().enumerate() {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(j as i64))).expect("frame");
        assert_eq!((f.width as usize, f.height as usize), (w, h), "{name}: step {step} frame {j}: size");
        let diff = max_diff(&planes(&f), &ref_planes(j));
        assert_eq!(diff, 0, "{name}: step {step}: seek to frame {j} differs from ffmpeg by {diff}");
    }

    // Sequential decode on a fresh source also matches ffmpeg bit for bit.
    let seq = filmcraft_codecs::open_bytes(name, bytes(&file)).expect("open sequential");
    for j in 0..n {
        let f = seq.video_frame(FrameRequest::full(rate.tick_of(j as i64))).expect("seq frame");
        let diff = max_diff(&planes(&f), &ref_planes(j));
        assert_eq!(diff, 0, "{name}: sequential frame {j} differs from ffmpeg by {diff}");
    }
}

#[test]
fn open_gop_seeks_do_not_cache_broken_leading_pictures() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    check_stream(
        &ff,
        "opengop_seek_90.mp4",
        &["-c:v", "libx264", "-preset", "veryfast", "-x264-params", "open-gop=1:bframes=2:keyint=20:min-keyint=20:scenecut=0", "-pix_fmt", "yuv420p"],
        &[39, 38, 19, 18, 59, 58, 79, 78],
    );
    check_stream(
        &ff,
        "opengop_keyint30_90.mp4",
        &["-c:v", "libx264", "-preset", "veryfast", "-x264-params", "open-gop=1:bframes=2:keyint=30:min-keyint=30:scenecut=0", "-pix_fmt", "yuv420p"],
        &[35, 29, 28, 65, 59, 58],
    );
}

#[test]
fn closed_gop_and_idr_only_seeks_remain_bit_exact() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    check_stream(&ff, "opengop_contrast_idr_only_90.mp4", &["-c:v", "libx264", "-preset", "veryfast", "-g", "1", "-bf", "0", "-pix_fmt", "yuv420p"], &[39, 38]);
    check_stream(
        &ff,
        "opengop_contrast_closed_bframes_90.mp4",
        &["-c:v", "libx264", "-preset", "veryfast", "-x264-params", "bframes=3:b-pyramid=normal:keyint=30:scenecut=0", "-pix_fmt", "yuv420p"],
        &[39, 38, 29, 28, 59, 58],
    );
}

/// #6583: in this stream frame 30 is a non-IDR I picture and frame 29 its leading picture (stored
/// after it, shown before it, predicted from the GOP before). A request for frame 30 or 35 starts
/// the decoder at that I picture, which also gives frame 29 without its reference. Frame 29,
/// asked for next, is still ffmpeg's, in MPEG-TS, MP4 and Matroska opened through a reader as the
/// app opens files: it came back wrong (by up to 228) in all three.
#[test]
fn a_leading_picture_asked_for_after_its_i_picture_is_ffmpegs_in_every_container() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    if !filmcraft_testkit::ffmpeg_has_encoder(&ff, "libx264") {
        filmcraft_testkit::skip(module_path!(), "ffmpeg without libx264");
        return;
    }
    let (w, h, frames) = (176usize, 144usize, 60usize);
    let fsize = w * h * 3 / 2;
    // x264 writes each container itself, as in the issue: the transport stream then carries its
    // parameter sets again at the I picture
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=176x144:rate=25",
        "-frames:v",
        "60",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-x264-params",
        "open-gop=1:keyint=30:bframes=3:b-adapt=0",
    ];
    for ext in ["ts", "mp4", "mkv"] {
        let name = format!("h264_opengop_leading.{ext}");
        let path = fixture(&ff, &name, &args).unwrap_or_else(|| panic!("{name}: libx264 could not write it"));
        let raw = ffmpeg_frames(&ff, &path, "yuv420p");
        assert_eq!(raw.len(), frames * fsize, "{name}: ffmpeg decodes {frames} {w}x{h} frames");
        let want = |j: usize| raw_planes(&raw[j * fsize..(j + 1) * fsize], w, h, w / 2, h / 2, 1);
        let open = || {
            let reader: filmcraft_media::SharedReader = Arc::new(filmcraft_media::reader::MemReader(bytes(&path)));
            filmcraft_media::reader::open_reader(&name, reader, &filmcraft_codecs::reader_openers(), &filmcraft_codecs::openers())
                .unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        let rate = open().info().frame_rate();
        for first in [30, 35] {
            let src = open();
            for j in [first, 29] {
                let f = src.video_frame(FrameRequest::full(rate.tick_of(j as i64))).unwrap_or_else(|e| panic!("{name}: frame {j}: {e}"));
                let diff = max_diff(&planes(&f), &want(j));
                assert_eq!(diff, 0, "{name}: frame {j}, asked for after frame {first}, differs from ffmpeg's by {diff}");
            }
        }
    }
}
