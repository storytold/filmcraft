//! NVDEC decoding against our software decoders (Linux, NVIDIA's driver): every picture of the
//! shared H.264 High, HEVC Main (open GOP) and Main 10 fixtures, of a VP8 fixture and of 1080p
//! streams must be identical (bit-exact planes, colour, pixel aspect, pts and presentation
//! order), also after `reset` + reseek; a forced mid-stream failure and a later VP8 keyframe of
//! another size must continue in software with the software decoder's exact output; what the
//! hardware path does not take is declined; damaged samples give errors or fall back, never
//! crash or hang. Skips without ffmpeg (fixture generator) or without an NVIDIA GPU. Its own
//! test binary: one test turns the process-wide Hardware decoding switch off and on.
#![cfg(all(target_os = "linux", target_pointer_width = "64"))]

#[path = "it/common/mod.rs"]
mod common;

use std::time::Duration;

use common::*;
use filmcraft_codecs::VideoDecoder;
use filmcraft_codecs::hw::{FrameStreamInfo, NalCodec, NalStreamInfo, StreamInfo};
use filmcraft_platform::HybridDecoder;
use filmcraft_platform::nvdec::NvDecoder;

fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::nvdec_factory(&s.entry) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            eprintln!("SKIPPED: no NVDEC hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

fn software(s: &Stream) -> Box<dyn VideoDecoder> {
    filmcraft_codecs::software_video_decoder(&s.entry).unwrap()
}

/// The NVDEC stream description of `entry`: NAL for H.264 / HEVC, frame-coded (VP8) otherwise.
fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
    match NalStreamInfo::from_entry(entry) {
        Some(Ok(info)) => Some(StreamInfo::Nal(info)),
        _ => FrameStreamInfo::from_entry(entry).and_then(|r| r.ok()).map(StreamInfo::Frame),
    }
}

/// A VP8 MP4 made by ffmpeg (`vp08` samples, no hidden alt-reference frames), or `None` (skip)
/// when this ffmpeg cannot make one: the same availability skip as the other generated fixtures.
fn vp8_fixture(ff: &std::path::Path, name: &str, src: &str) -> Option<std::path::PathBuf> {
    fixture(
        ff,
        name,
        &[
            "-f",
            "lavfi",
            "-i",
            src,
            "-c:v",
            "libvpx",
            "-tag:v",
            "vp08",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "24",
            "-auto-alt-ref",
            "0",
            "-b:v",
            "800k",
            "-deadline",
            "realtime",
        ],
    )
}

fn streams(ff: &std::path::Path) -> Vec<(String, Stream)> {
    let mut out: Vec<_> =
        ["h264_high.mp4", "hevc_main.mp4", "hevc_main10.mp4"].iter().filter_map(|n| Some((n.to_string(), read_stream(&named(ff, n)?)))).collect();
    if let Some(path) = vp8_fixture(ff, "nv_vp8.mp4", "testsrc2=s=640x360:r=24:d=3,noise=alls=12:allf=t") {
        out.push(("nv_vp8.mp4".to_string(), read_stream(&path)));
    }
    let src = "testsrc2=s=1920x1080:r=24:d=2,noise=alls=12:allf=t";
    let gop = "bframes=3:b-pyramid=normal:keyint=24:min-keyint=24:scenecut=0:ref=4";
    let x265 = format!("log-level=error:{}", gop.replace("normal", "1"));
    let cases: [(&str, Vec<&str>); 2] = [
        ("nv_h264_1080.mp4", vec!["-c:v", "libx264", "-profile:v", "high", "-preset", "veryfast", "-x264-params", gop, "-pix_fmt", "yuv420p"]),
        ("nv_hevc_main10_1080.mp4", vec!["-c:v", "libx265", "-preset", "ultrafast", "-tag:v", "hvc1", "-x265-params", &x265, "-pix_fmt", "yuv420p10le"]),
    ];
    for (name, enc) in cases {
        let args: Vec<&str> = ["-f", "lavfi", "-i", src].into_iter().chain(enc).collect();
        if let Some(path) = fixture(ff, name, &args) {
            out.push((name.to_string(), read_stream(&path)));
        }
    }
    out
}

#[test]
fn bit_exact_with_the_software_decoder() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, s) in streams(&ff) {
        let Some(mut hw) = hardware(&s) else { continue };
        let mut sw = software(&s);
        let a = decode_all(hw.as_mut(), &s.samples);
        assert!(a.len() >= 40, "{name}: {} pictures", a.len());
        assert_same(&name, &a, &decode_all(sw.as_mut(), &s.samples));
        // reset + reseek to each later sync sample. After a seek to a non-IDR H.264 I picture
        // (open GOP) the pictures shown before it are concealed differently: only those from the
        // seek point on must match. (HEVC drops such pictures, RASL, in both decoders; a VP8
        // keyframe is an exact restart point, so nothing is retained away for it.)
        let nal = match NalStreamInfo::from_entry(&s.entry) {
            Some(Ok(info)) => Some(info),
            _ => None,
        };
        for k in (1..s.samples.len()).filter(|&i| s.sync[i]).rev() {
            let end = (k + 17).min(s.samples.len());
            hw.reset();
            sw.reset();
            let mut a = decode_all(hw.as_mut(), &s.samples[k..end]);
            let mut b = decode_all(sw.as_mut(), &s.samples[k..end]);
            if nal.as_ref().is_some_and(|info| info.codec == NalCodec::H264 && !info.nal_types(&s.samples[k].0).contains(&5)) {
                let start = s.samples[k].1;
                a.retain(|f| f.pts >= start);
                b.retain(|f| f.pts >= start);
            }
            assert!(!a.is_empty(), "{name}: pictures after seeking to {k}");
            assert_same(&format!("{name} from sample {k}"), &a, &b);
        }
        hw.reset();
        sw.reset();
        assert_same(&format!("{name} after resets"), &decode_all(hw.as_mut(), &s.samples), &decode_all(sw.as_mut(), &s.samples));
        assert!(hw.name().starts_with("NVDEC"), "{name}: stayed in hardware ({})", hw.name());
    }
}

#[test]
fn mid_stream_failure_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, s) in streams(&ff) {
        let info = stream_info(&s.entry).unwrap();
        if NvDecoder::new(info.clone()).is_err() {
            eprintln!("SKIPPED: no NVDEC hardware decoder for {name}");
            continue;
        }
        let reference = decode_all(software(&s).as_mut(), &s.samples);
        let k = (1..s.samples.len()).find(|&i| s.sync[i]).unwrap();
        for fail_at in [0, 5, k, k + 1] {
            let mut nv = NvDecoder::new(info.clone()).unwrap();
            nv.fail_after(fail_at as u64);
            let mut d = HybridDecoder::new(Box::new(nv), s.entry.clone(), info.clone());
            let out = decode_all(&mut d, &s.samples);
            assert!(!d.is_hardware(), "{name}: switched to software");
            assert_same(&format!("{name} failing at sample {fail_at}"), &out, &reference);
        }
    }
}

/// A later VP8 keyframe of another size than the sample entry's (the start of a smaller VP8
/// fixture spliced after the first GOP of the normal-size one, the samples a resized encode
/// carries after its size-changing keyframe): raw NVDEC refuses it, and the hybrid hands the
/// stream to the software decoder at that keyframe, producing its exact pictures.
#[test]
fn vp8_later_keyframe_size_change_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(big_path) = vp8_fixture(&ff, "nv_vp8.mp4", "testsrc2=s=640x360:r=24:d=3,noise=alls=12:allf=t") else { return };
    let Some(small_path) = vp8_fixture(&ff, "nv_vp8_small.mp4", "testsrc2=s=320x240:r=24:d=1,noise=alls=12:allf=t") else { return };
    let big = read_stream(&big_path);
    let small = read_stream(&small_path);
    let info = stream_info(&big.entry).unwrap();
    let small_info = stream_info(&small.entry).unwrap();
    let (big_size, small_size) = match (&info, &small_info) {
        (StreamInfo::Frame(b), StreamInfo::Frame(s)) => (b.size, s.size),
        _ => panic!("the nv_vp8 fixtures are not VP8 frame streams"),
    };
    assert_ne!(big_size, small_size, "the second VP8 segment is another size");
    if NvDecoder::new(info.clone()).is_err() {
        eprintln!("SKIPPED: no NVDEC hardware decoder for nv_vp8.mp4");
        return;
    }
    assert!(!big.samples.is_empty() && !small.samples.is_empty(), "the VP8 fixtures have samples");
    let StreamInfo::Frame(small_frame) = &small_info else { panic!("nv_vp8_small.mp4 is not a VP8 frame stream") };
    assert!(small_frame.is_random_access(&small.samples[0].0), "the second segment starts at a keyframe");
    let head = 24.min(big.samples.len());
    let tail = 12.min(small.samples.len());
    assert!(head > 1 && tail > 1, "enough VP8 samples either side of the size change");
    let step = small.samples[1].1 - small.samples[0].1;
    let offset = big.samples[head - 1].1 + step - small.samples[0].1;
    let mut combined: Vec<(Vec<u8>, i64)> = big.samples[..head].to_vec();
    combined.extend(small.samples[..tail].iter().map(|(s, p)| (s.clone(), p + offset)));
    let reference = decode_all(software(&big).as_mut(), &combined);
    assert!(reference.iter().any(|f| (f.frame.width, f.frame.height) == small_size), "the software decoder decoded the resized segment");
    let mut raw = NvDecoder::new(info.clone()).unwrap();
    let mut raw_failed_at_resize = false;
    for (i, (smp, pts)) in combined.iter().enumerate() {
        match raw.decode(smp, *pts) {
            Ok(frames) => {
                assert!(frames.iter().all(|f| (f.frame.width, f.frame.height) != small_size), "raw NVDEC decoded the resized keyframe at the new size")
            }
            Err(_) if i >= head => raw_failed_at_resize = true,
            Err(e) => panic!("raw NVDEC failed before the size change at sample {i}: {e}"),
        }
    }
    assert!(raw_failed_at_resize, "raw NVDEC refuses the resized keyframe");
    let nv = NvDecoder::new(info.clone()).unwrap();
    let mut d = HybridDecoder::new(Box::new(nv), big.entry.clone(), info);
    let out = decode_all(&mut d, &combined);
    assert!(!d.is_hardware(), "the hybrid handed the resized segment to software");
    assert_same("nv_vp8.mp4 with a resized later keyframe", &out, &reference);
}

#[test]
fn declines_what_the_hardware_path_does_not_take() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let src = "testsrc2=s=640x360:r=24:d=1";
    let cases: [(&str, Vec<&str>); 3] = [
        ("va_h264_interlaced.mp4", vec!["-c:v", "libx264", "-x264-params", "interlaced=1:keyint=12", "-pix_fmt", "yuv420p"]),
        ("va_h264_10bit.mp4", vec!["-c:v", "libx264", "-profile:v", "high10", "-pix_fmt", "yuv420p10le"]),
        ("va_hevc_422.mp4", vec!["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "log-level=error:keyint=12", "-pix_fmt", "yuv422p10le"]),
    ];
    for (name, enc) in cases {
        let args: Vec<&str> = ["-f", "lavfi", "-i", src].into_iter().chain(enc).collect();
        let Some(path) = fixture(&ff, name, &args) else { continue };
        assert!(filmcraft_platform::nvdec_factory(&read_stream(&path).entry).is_none(), "{name}: declined");
    }
    let Some(path) = named(&ff, "h264_high.mp4") else { return };
    let s = read_stream(&path);
    filmcraft_codecs::hw::set_hardware_decoding(false);
    let off = filmcraft_platform::nvdec_factory(&s.entry).is_none();
    filmcraft_codecs::hw::set_hardware_decoding(true);
    assert!(off, "declined while hardware decoding is Off");
}

#[test]
fn damaged_samples_never_crash_or_hang() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // the small fixtures only: the shared three and the VP8 one, not the 1080p streams
    for (name, s) in streams(&ff).into_iter().filter(|(name, _)| !name.contains("1080")) {
        if hardware(&s).is_none() {
            continue;
        }
        for seed in 1..=8u64 {
            let (samples, entry) = (s.samples.clone(), s.entry.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(move || {
                    let mut seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                    // through the hybrid, and straight into the hardware decoder (no fallback)
                    let mut d = filmcraft_platform::nvdec_factory(&entry).unwrap().unwrap();
                    let mut raw = NvDecoder::new(stream_info(&entry).unwrap()).unwrap();
                    for (i, (smp, pts)) in samples.iter().enumerate().take(40) {
                        let mut m = smp.clone();
                        match xorshift(&mut seed) % 4 {
                            0 => {
                                for _ in 0..1 + xorshift(&mut seed) % 8 {
                                    let at = (xorshift(&mut seed) as usize) % m.len().max(1);
                                    if let Some(b) = m.get_mut(at) {
                                        *b ^= 1 << (xorshift(&mut seed) % 8);
                                    }
                                }
                            }
                            1 => m.truncate((xorshift(&mut seed) as usize) % m.len().max(1)),
                            2 if m.len() > 4 => m[..4].copy_from_slice(&(xorshift(&mut seed) as u32).to_be_bytes()),
                            _ => {}
                        }
                        let _ = d.decode(&m, *pts);
                        let _ = raw.decode(&m, *pts);
                        if i % 13 == 12 {
                            d.reset();
                            raw.reset();
                        }
                    }
                    let _ = d.flush();
                    let _ = raw.flush();
                });
                let _ = tx.send(r.is_ok());
            });
            match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(true) => {}
                Ok(false) => panic!("{name} seed {seed}: panicked"),
                Err(_) => panic!("{name} seed {seed}: hung"),
            }
        }
    }
}
