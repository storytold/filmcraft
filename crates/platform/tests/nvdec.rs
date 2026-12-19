//! NVDEC decoding against our software decoders (Linux, NVIDIA's driver): every picture of the
//! shared H.264 High, HEVC Main (open GOP) and Main 10 fixtures, of 1080p streams, of a VP8
//! fixture and of VP9 / AV1 files (8- and 10-bit) must be identical (bit-exact planes, colour,
//! pixel aspect, pts and presentation order), also after `reset` + reseek; a forced mid-stream
//! failure and a later VP8 keyframe of another size must continue in software with the software
//! decoder's exact output; what the hardware path does not take is declined; damaged samples give
//! errors or fall back, never crash or hang. Skips without ffmpeg (fixture generator) or without
//! an NVIDIA GPU; with `FILMCRAFT_REQUIRE_NVDEC=1` (and `FILMCRAFT_REQUIRE_ORACLES=1`, so a
//! missing ffmpeg fails too) a missing NVDEC decoder fails instead of skipping, so a named
//! hardware run cannot pass without exercising the hardware path. Its own test binary: one test
//! turns the process-wide Hardware decoding switch off and on.
#![cfg(all(target_os = "linux", target_pointer_width = "64"))]

#[path = "it/common/mod.rs"]
mod common;

use std::time::Duration;

use common::*;
use filmcraft_codecs::VideoDecoder;
use filmcraft_codecs::hw::{FrameStreamInfo, NalCodec, NalStreamInfo, StreamInfo};
use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};
use filmcraft_platform::HybridDecoder;
use filmcraft_platform::nvdec::NvDecoder;

/// A named hardware run (`FILMCRAFT_REQUIRE_NVDEC=1`) must not skip: a missing NVDEC decoder
/// fails the test instead of letting it pass without exercising the hardware path.
fn require_hardware() -> bool {
    std::env::var_os("FILMCRAFT_REQUIRE_NVDEC").is_some_and(|v| v == "1")
}

fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::nvdec_factory(&s.entry) {
        Some(Ok(d)) => Some(d),
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            if require_hardware() {
                panic!("FILMCRAFT_REQUIRE_NVDEC is set but no NVDEC hardware decoder for {}", s.entry.codec.name());
            }
            // A stream the NVDEC decoder itself takes must not be lost by the factory's routing:
            // that is a regression, not a machine without hardware. (The Hardware decoding
            // switch is process-wide and another test may be turning it off.)
            if filmcraft_codecs::hw::hardware_decoding() && stream_info(&s.entry).is_some_and(|info| NvDecoder::new(info).is_ok()) {
                panic!("routing regression: NvDecoder takes {} but nvdec_factory returned None", s.entry.codec.name());
            }
            eprintln!("SKIPPED: no NVDEC hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

fn software(s: &Stream) -> Box<dyn VideoDecoder> {
    filmcraft_codecs::software_video_decoder(&s.entry).unwrap()
}

/// VP9 and AV1 fixtures at 640x360: 8-bit and 10-bit (the P016 readback) for each codec. An ffmpeg
/// without the encoder reports a skip (`FILMCRAFT_REQUIRE_ORACLES=1` makes it a failure); an
/// encoder that is there but fails is an error, never a silently missing stream.
fn frame_fixtures(ff: &std::path::Path) -> Vec<(String, Stream)> {
    let src = "testsrc2=s=640x360:r=24:d=2,noise=alls=12:allf=t";
    let cases: [(&str, &str, &[&str]); 4] = [
        ("nv_vp9_420p.mp4", "libvpx-vp9", &["-row-mt", "1", "-b:v", "0", "-crf", "32", "-g", "24", "-pix_fmt", "yuv420p"]),
        ("nv_vp9_p2_10bit.mp4", "libvpx-vp9", &["-row-mt", "1", "-b:v", "0", "-crf", "32", "-g", "24", "-profile:v", "2", "-pix_fmt", "yuv420p10le"]),
        ("nv_av1_main.mp4", "libaom-av1", &["-cpu-used", "8", "-row-mt", "1", "-b:v", "0", "-crf", "35", "-g", "24", "-pix_fmt", "yuv420p"]),
        ("nv_av1_main10.mp4", "libaom-av1", &["-cpu-used", "8", "-row-mt", "1", "-b:v", "0", "-crf", "35", "-g", "24", "-pix_fmt", "yuv420p10le"]),
    ];
    let mut out = Vec::new();
    for (name, encoder, enc) in cases {
        if !filmcraft_testkit::ffmpeg_has_encoder(ff, encoder) {
            filmcraft_testkit::skip("NVDEC VP9/AV1 fixtures", &format!("ffmpeg has no {encoder} encoder"));
            continue;
        }
        let args: Vec<&str> = ["-f", "lavfi", "-i", src, "-c:v", encoder].into_iter().chain(enc.iter().copied()).collect();
        let Some(path) = fixture(ff, name, &args) else { panic!("{name}: ffmpeg failed to encode the fixture") };
        out.push((name.to_string(), read_stream(&path)));
    }
    // A frame-coded stream that could have been made must be in the list: the VP9 / AV1 paths are
    // the point of this test, and it must not pass with none of them.
    for (encoder, prefix) in [("libvpx-vp9", "nv_vp9"), ("libaom-av1", "nv_av1")] {
        assert!(
            !filmcraft_testkit::ffmpeg_has_encoder(ff, encoder) || out.iter().any(|(name, _)| name.starts_with(prefix)),
            "{prefix}: {encoder} is available but no fixture was produced"
        );
    }
    out
}

/// The 640x360 fixtures (the 1080p ones are slower to fuzz).
const SMALL_FIXTURES: &[&str] =
    &["h264_high.mp4", "hevc_main.mp4", "hevc_main10.mp4", "nv_vp8.ivf", "nv_vp9_420p.mp4", "nv_vp9_p2_10bit.mp4", "nv_av1_main.mp4", "nv_av1_main10.mp4"];

/// The NVDEC stream description of `entry`: NAL for H.264 / HEVC, frame-coded (VP8 / VP9 / AV1)
/// otherwise.
fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> Option<StreamInfo> {
    match NalStreamInfo::from_entry(entry) {
        Some(Ok(info)) => Some(StreamInfo::Nal(info)),
        _ => FrameStreamInfo::from_entry(entry).and_then(|r| r.ok()).map(StreamInfo::Frame),
    }
}

/// VP8 packets from an IVF file made by ffmpeg's libvpx encoder, in the `vp08` sample entry an
/// MP4 carries: the MP4 muxer has no VP8 entry, so it cannot mux this fixture itself. A fixture
/// error fails the test: with ffmpeg present only the GPU check may skip.
fn vp8_fixture(ff: &std::path::Path, name: &str, src: &str) -> Stream {
    let args = [
        "-f",
        "lavfi",
        "-i",
        src,
        "-c:v",
        "libvpx",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "24",
        "-auto-alt-ref",
        "0",
        "-lag-in-frames",
        "0",
        "-b:v",
        "800k",
        "-deadline",
        "realtime",
        "-f",
        "ivf",
    ];
    let path = fixture(ff, name, &args).unwrap_or_else(|| panic!("{name}: ffmpeg could not encode VP8 (libvpx) from {src}"));
    let ivf = std::fs::read(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    vp8_stream(name, &ivf)
}

/// The VP8 frames of an IVF file as the `vp08` stream an MP4 would carry: the IVF header's size
/// for the sample entry, each frame's IVF timestamp as its pts, and key frames from the VP8 frame
/// tag (RFC 6386 9.1). Hidden (altref) frames are not samples of their own, so the fixture
/// encoder must not make any.
fn vp8_stream(name: &str, ivf: &[u8]) -> Stream {
    assert!(ivf.len() >= 32 && &ivf[..4] == b"DKIF", "{name}: not an IVF file");
    assert_eq!(&ivf[8..12], b"VP80", "{name}: the IVF codec is not VP8");
    let width = u16::from_le_bytes([ivf[12], ivf[13]]);
    let height = u16::from_le_bytes([ivf[14], ivf[15]]);
    let entry = SampleEntry::video(FourCc(*b"vp08"), CodecConfig::Unknown { fourcc: FourCc(*b"vp08"), raw: Vec::new() }, width, height);
    let info = FrameStreamInfo::from_entry(&entry).expect("a vp08 entry is a VP8 stream").expect("VP8 has no configuration record to reject");
    let mut samples = Vec::new();
    let mut sync = Vec::new();
    let mut at = 32;
    while at < ivf.len() {
        assert!(at + 12 <= ivf.len(), "{name}: truncated IVF frame header");
        let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap()) as usize;
        let pts = i64::from_le_bytes(ivf[at + 4..at + 12].try_into().unwrap());
        let end = at + 12 + size;
        assert!(end <= ivf.len(), "{name}: truncated IVF frame");
        let frame = &ivf[at + 12..end];
        assert!(!frame.is_empty(), "{name}: empty IVF frame");
        assert!(frame[0] & 0x10 != 0, "{name}: hidden VP8 frame (altref); the fixture must have none");
        assert!(pts >= 0, "{name}: IVF timestamp {pts} of frame {}", samples.len());
        assert!(samples.last().is_none_or(|(_, last)| pts > *last), "{name}: IVF timestamps do not increase");
        sync.push(info.is_random_access(frame));
        samples.push((frame.to_vec(), pts));
        at = end;
    }
    assert!(!samples.is_empty(), "{name}: no IVF frames");
    Stream { entry, samples, sync }
}

fn streams(ff: &std::path::Path) -> Vec<(String, Stream)> {
    let mut out: Vec<_> =
        ["h264_high.mp4", "hevc_main.mp4", "hevc_main10.mp4"].iter().filter_map(|n| Some((n.to_string(), read_stream(&named(ff, n)?)))).collect();
    // VP9 and AV1: real MP4 files that go through the frame model (`vpcC` / `av1C`).
    out.extend(frame_fixtures(ff));
    out.push(("nv_vp8.ivf".to_string(), vp8_fixture(ff, "nv_vp8.ivf", "testsrc2=s=640x360:r=24:d=3,noise=alls=12:allf=t")));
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
    let mut vp8_selected = false;
    for (name, s) in streams(&ff) {
        let Some(mut hw) = hardware(&s) else { continue };
        if name == "nv_vp8.ivf" {
            vp8_selected = true;
            eprintln!("NVDEC selected for VP8 ({}): {}", hw.name(), s.entry.codec.name());
        }
        let mut sw = software(&s);
        let a = decode_all(hw.as_mut(), &s.samples);
        assert!(a.len() >= 40, "{name}: {} pictures", a.len());
        assert_same(&name, &a, &decode_all(sw.as_mut(), &s.samples));
        // reset + reseek to each later sync sample. After a seek to a non-IDR H.264 I picture
        // (open GOP) the pictures shown before it are concealed differently: only those from the
        // seek point on must match. (HEVC drops such pictures, RASL, in both decoders; a VP8
        // keyframe is an exact restart point, so nothing is retained away for it.)
        let info = stream_info(&s.entry).unwrap();
        for k in (1..s.samples.len()).filter(|&i| s.sync[i]).rev() {
            let end = (k + 17).min(s.samples.len());
            hw.reset();
            sw.reset();
            let mut a = decode_all(hw.as_mut(), &s.samples[k..end]);
            let mut b = decode_all(sw.as_mut(), &s.samples[k..end]);
            if let StreamInfo::Nal(nal) = &info
                && nal.codec == NalCodec::H264
                && !nal.nal_types(&s.samples[k].0).contains(&5)
            {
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
    assert!(!require_hardware() || vp8_selected, "FILMCRAFT_REQUIRE_NVDEC is set but the VP8 stream never selected NVDEC");
}

#[test]
fn mid_stream_failure_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let mut vp8_ran = false;
    for (name, s) in streams(&ff) {
        let info = stream_info(&s.entry).unwrap();
        match NvDecoder::new(info.clone()) {
            Ok(_) => {}
            Err(e) => {
                if require_hardware() {
                    panic!("FILMCRAFT_REQUIRE_NVDEC is set but no NVDEC hardware decoder for {name}: {e}");
                }
                eprintln!("SKIPPED: no NVDEC hardware decoder for {name}");
                continue;
            }
        }
        if name == "nv_vp8.ivf" {
            vp8_ran = true;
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
    assert!(!require_hardware() || vp8_ran, "FILMCRAFT_REQUIRE_NVDEC is set but the VP8 stream never ran on NVDEC");
}

/// A later VP8 keyframe of another size than the sample entry's (the start of a smaller VP8
/// fixture spliced after the first GOP of the normal-size one, the samples a resized encode
/// carries after its size-changing keyframe): raw NVDEC refuses it, and the hybrid hands the
/// stream to the software decoder at that keyframe, producing its exact pictures.
#[test]
fn vp8_later_keyframe_size_change_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let big = vp8_fixture(&ff, "nv_vp8.ivf", "testsrc2=s=640x360:r=24:d=3,noise=alls=12:allf=t");
    let small = vp8_fixture(&ff, "nv_vp8_small.ivf", "testsrc2=s=320x240:r=24:d=1,noise=alls=12:allf=t");
    let info = stream_info(&big.entry).unwrap();
    let small_info = stream_info(&small.entry).unwrap();
    let (big_size, small_size) = match (&info, &small_info) {
        (StreamInfo::Frame(b), StreamInfo::Frame(s)) => (b.size, s.size),
        _ => panic!("the nv_vp8 fixtures are not VP8 frame streams"),
    };
    assert_ne!(big_size, small_size, "the second VP8 segment is another size");
    match NvDecoder::new(info.clone()) {
        Ok(_) => {}
        Err(e) => {
            if require_hardware() {
                panic!("FILMCRAFT_REQUIRE_NVDEC is set but no NVDEC hardware decoder for nv_vp8.ivf: {e}");
            }
            eprintln!("SKIPPED: no NVDEC hardware decoder for nv_vp8.ivf");
            return;
        }
    }
    assert!(!big.samples.is_empty() && !small.samples.is_empty(), "the VP8 fixtures have samples");
    let StreamInfo::Frame(small_frame) = &small_info else { panic!("nv_vp8_small.ivf is not a VP8 frame stream") };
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
    assert_same("nv_vp8.ivf with a resized later keyframe", &out, &reference);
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
    for (name, s) in streams(&ff).into_iter().filter(|(name, _)| SMALL_FIXTURES.contains(&name.as_str())) {
        if hardware(&s).is_none() {
            continue;
        }
        let info = stream_info(&s.entry).unwrap();
        for seed in 1..=8u64 {
            let (samples, entry, info) = (s.samples.clone(), s.entry.clone(), info.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(move || {
                    let mut seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                    // through the hybrid, and straight into the hardware decoder (no fallback)
                    let mut d = filmcraft_platform::nvdec_factory(&entry).unwrap().unwrap();
                    let mut raw = NvDecoder::new(info).unwrap();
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

/// The IVF parsing of the VP8 fixture on made-up frames (no ffmpeg, no GPU): a key frame's tag,
/// start code and size make it a sync sample of the `vp08` entry, an inter frame does not.
#[test]
fn vp8_ivf_frames_become_the_vp08_stream() {
    let key = {
        let mut f = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a];
        f.extend_from_slice(&640u16.to_le_bytes());
        f.extend_from_slice(&360u16.to_le_bytes());
        f
    };
    let inter = vec![0x11, 0, 0];
    let mut ivf = b"DKIF".to_vec();
    ivf.extend_from_slice(&[0, 0, 32, 0]);
    ivf.extend_from_slice(b"VP80");
    ivf.extend_from_slice(&640u16.to_le_bytes());
    ivf.extend_from_slice(&360u16.to_le_bytes());
    ivf.extend_from_slice(&1u32.to_le_bytes()); // frame-rate denominator
    ivf.extend_from_slice(&24u32.to_le_bytes()); // frame-rate numerator
    ivf.extend_from_slice(&2u32.to_le_bytes()); // frame count
    ivf.extend_from_slice(&[0; 4]);
    for (i, f) in [&key, &inter].iter().enumerate() {
        ivf.extend_from_slice(&(f.len() as u32).to_le_bytes());
        ivf.extend_from_slice(&(i as u64).to_le_bytes());
        ivf.extend_from_slice(f);
    }
    let s = vp8_stream("synthetic.ivf", &ivf);
    let v = s.entry.video.as_ref().unwrap();
    assert_eq!((v.width, v.height), (640, 360));
    assert_eq!(s.samples.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>(), [key, inter]);
    assert_eq!(s.samples.iter().map(|(_, p)| *p).collect::<Vec<_>>(), [0, 1]);
    assert_eq!(s.sync, [true, false]);
}
