//! VideoToolbox decoding against our software decoders (macOS): every picture of H.264 High,
//! HEVC Main and HEVC Main 10 fixtures with B-frames, and of the VP9 and AV1 fixtures, must be
//! identical (bit-exact planes, colour, pixel aspect, pts and presentation order), also after
//! `reset` + reseek and a mid-stream `flush`; a forced mid-stream failure must continue in
//! software with the software decoder's exact output; damaged samples and parameter sets must
//! give errors or fall back, never crash or hang. Skips without ffmpeg (fixture generator) or
//! without a hardware decoder.
#![cfg(target_os = "macos")]

use crate::common;

use std::time::Duration;

use common::*;
use filmcraft_codecs::VideoDecoder;
use filmcraft_codecs::hw::{FrameStreamInfo, NalStreamInfo, StreamInfo};
use filmcraft_platform::HybridDecoder;
use filmcraft_platform::videotoolbox::VtDecoder;

/// The hardware decoder for a stream, or `None` (skip) when this machine has none for it.
fn hardware(s: &Stream) -> Option<Box<dyn VideoDecoder>> {
    match filmcraft_platform::videotoolbox_factory(&s.entry) {
        Some(Ok(d)) => {
            assert!(d.name().starts_with("VideoToolbox"), "{}", d.name());
            Some(d)
        }
        Some(Err(e)) => panic!("factory error: {e}"),
        None => {
            eprintln!("SKIPPED: no VideoToolbox hardware decoder for {}", s.entry.codec.name());
            None
        }
    }
}

fn software(s: &Stream) -> Box<dyn VideoDecoder> {
    filmcraft_codecs::software_video_decoder(&s.entry).unwrap()
}

/// The stream info the decoder factories would make for `entry`: NAL codecs first, then the
/// frame codecs (`vp09` / `av01`).
fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> StreamInfo {
    if let Some(info) = NalStreamInfo::from_entry(entry).transpose().expect("a NAL sample entry parses") {
        return StreamInfo::Nal(info);
    }
    match FrameStreamInfo::from_entry(entry) {
        Some(Ok(info)) => StreamInfo::Frame(info),
        Some(Err(e)) => panic!("frame stream info: {e}"),
        None => panic!("no stream info for {}", entry.codec.name()),
    }
}

#[test]
fn bit_exact_with_the_software_decoders() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let Some(mut hw) = hardware(&s) else { continue };
        let mut sw = software(&s);
        let a = decode_all(hw.as_mut(), &s.samples);
        let b = decode_all(sw.as_mut(), &s.samples);
        assert!(a.len() >= 60, "{name}: {} pictures", a.len());
        assert_same(name, &a, &b);
        assert!(hw.name().starts_with("VideoToolbox"), "{name}: stayed in hardware ({})", hw.name());

        // reset + reseek to each later sync sample, decode a stretch, flush mid-stream
        let syncs: Vec<usize> = (1..s.samples.len()).filter(|&i| s.sync[i]).collect();
        assert!(!syncs.is_empty(), "{name}: more than one GOP");
        for &k in syncs.iter().rev() {
            let end = (k + 17).min(s.samples.len());
            for d in [&mut hw, &mut sw] {
                d.reset();
            }
            let a = decode_all(hw.as_mut(), &s.samples[k..end]);
            let b = decode_all(sw.as_mut(), &s.samples[k..end]);
            assert!(!a.is_empty(), "{name}: pictures after seeking to {k}");
            assert_same(&format!("{name} from sample {k}"), &a, &b);
        }
        // back to the start after seeking around: the whole stream again
        hw.reset();
        sw.reset();
        assert_same(&format!("{name} after resets"), &decode_all(hw.as_mut(), &s.samples), &decode_all(sw.as_mut(), &s.samples));
        // random-access / disposable answers match the software decoder's
        for (smp, _) in &s.samples {
            assert_eq!(hw.is_random_access(smp), sw.is_random_access(smp), "{name}");
            assert_eq!(hw.is_disposable(smp), sw.is_disposable(smp), "{name}");
        }
    }
}

/// A VP9 / AV1 seek returns its keyframe without waiting for later samples: both codecs output
/// their shown pictures in presentation order, so the reorder buffer adds no depth of its own.
#[test]
fn a_keyframe_seek_returns_its_picture_without_later_samples() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for name in ["av1_main.mp4", "vp9_profile0.mp4"] {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let Some(mut hw) = hardware(&s) else { continue };
        let Some(k) = (1..s.samples.len()).find(|&i| s.sync[i]) else { continue };
        hw.reset();
        let mut fed = 0;
        let mut got = false;
        for (smp, pts) in &s.samples[k..] {
            fed += 1;
            if !hw.decode(smp, *pts).unwrap().is_empty() {
                got = true;
                break;
            }
        }
        assert!(got, "{name}: no picture after seeking to keyframe {k}");
        assert!(fed < 8, "{name}: a seek to keyframe {k} needed {fed} samples");
    }
}

/// The OBUs of an AV1 sample, `(type, bytes with header and size field)`.
fn av1_obus(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(&h) = data.get(pos) {
        let mut p = pos + 1 + usize::from(h & 4 != 0);
        let end = if h & 2 != 0 {
            let (mut size, mut shift) = (0usize, 0u32);
            loop {
                let b = data[p];
                p += 1;
                size |= usize::from(b & 0x7f) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    break;
                }
            }
            p + size
        } else {
            data.len()
        };
        out.push(((h >> 3) & 0xf, &data[pos..end]));
        pos = end;
    }
    out
}

/// A run that starts at a key frame without a sequence header of its own decodes from `av1C`'s:
/// the header is stripped from every sample and put in the sample entry instead. (The test
/// follows the one in #2608 by monomadic.)
#[test]
fn av1_key_frame_without_a_sequence_header_decodes_from_av1c() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "av1_main.mp4") else { return };
    let s = read_stream(&path);
    if hardware(&s).is_none() {
        return;
    }
    // The stream's own header: an encoder's `av1C` may hold a provisional one (SVT-AV1's does).
    let header = av1_obus(&s.samples[0].0).into_iter().find(|o| o.0 == 1).expect("the first sample has a sequence header").1.to_vec();
    let mut entry = s.entry.clone();
    let filmcraft_isobmff::CodecConfig::Av1(c) = &mut entry.codec else { panic!("an av1C entry") };
    c.config_obus = header;
    let stripped: Vec<(Vec<u8>, i64)> =
        s.samples.iter().map(|(smp, pts)| (av1_obus(smp).into_iter().filter(|o| o.0 != 1).flat_map(|o| o.1.iter().copied()).collect(), *pts)).collect();
    // without the hybrid decoder, so a software fallback cannot hide a failure
    let mut hw = VtDecoder::new(stream_info(&entry)).unwrap();
    let mut sw = software(&s);
    assert_same("stripped av1_main.mp4", &decode_all(&mut hw, &stripped), &decode_all(sw.as_mut(), &s.samples));
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("more than one GOP");
    hw.reset();
    sw.reset();
    assert_same(&format!("stripped av1_main.mp4 from sample {k}"), &decode_all(&mut hw, &stripped[k..]), &decode_all(sw.as_mut(), &s.samples[k..]));
}

#[test]
fn mid_stream_failure_continues_in_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let info = stream_info(&s.entry);
        let Ok(_) = VtDecoder::new(info.clone()) else {
            eprintln!("SKIPPED: no VideoToolbox hardware decoder for {name}");
            continue;
        };
        let reference = decode_all(software(&s).as_mut(), &s.samples);
        let vp9 = matches!(&info, StreamInfo::Frame(frame) if frame.codec == filmcraft_codecs::hw::FrameCodec::Vp9);
        let vp9_started = if vp9 {
            let mut vt = VtDecoder::new(info.clone()).unwrap();
            assert!(vt.awaits_keyframe(), "{name}: session starts pending");
            if let Some(inter) = (1..s.samples.len()).find(|&i| !s.sync[i]) {
                assert!(vt.decode(&s.samples[inter].0, s.samples[inter].1).is_err(), "{name}: inter frame cannot start a session");
                assert!(vt.awaits_keyframe(), "{name}: rejected inter frame leaves session pending");
            } else {
                eprintln!("No VP9 inter frame in {name}");
            }
            match vt.decode(&s.samples[0].0, s.samples[0].1) {
                Ok(_) => {
                    assert!(!vt.awaits_keyframe(), "{name}: session started");
                    vt.reset();
                    assert!(vt.awaits_keyframe(), "{name}: reset requires a new session");
                    true
                }
                Err(error) if vt.awaits_keyframe() => {
                    eprintln!("{name} VP9 session unavailable: {error}");
                    false
                }
                Err(error) => panic!("{name}: VP9 decode failed after session startup: {error}"),
            }
        } else {
            false
        };
        // fail at the first sample, inside the first GOP, at a sync sample and just after one
        let k = (1..s.samples.len()).find(|&i| s.sync[i]).unwrap();
        for fail_at in [0, 5, k, k + 1, k + 9] {
            let mut vt = VtDecoder::new(info.clone()).unwrap();
            vt.fail_after(fail_at as u64);
            let mut d = HybridDecoder::new(Box::new(vt), s.entry.clone(), info.clone()).defer_vp9_baseline();
            let before = filmcraft_codecs::hw::hw_stats();
            let out = if vp9_started && fail_at > 0 {
                let mut out = d.decode(&s.samples[0].0, s.samples[0].1).expect("first key frame");
                assert!(d.is_hardware(), "{name}: VP9 session started before injected failure");
                out.extend(decode_all(&mut d, &s.samples[1..]));
                out
            } else {
                decode_all(&mut d, &s.samples)
            };
            assert!(!d.is_hardware(), "{name}: switched to software");
            let after = filmcraft_codecs::hw::hw_stats();
            if vp9 && (fail_at == 0 || !vp9_started) {
                assert!(after.declined > before.declined, "{name}: initial session declined");
            } else {
                assert!(after.fallbacks > before.fallbacks, "{name}: fallback counted");
            }
            assert_same(&format!("{name} failing at sample {fail_at}"), &out, &reference);
            // the instance stays in software across seeks
            d.reset();
            assert_same(&format!("{name} after the fallback and a reset"), &decode_all(&mut d, &s.samples), &reference);
        }
    }
}

/// Run `f` on a thread; fail if it panics or takes longer than `limit`.
/// A stream the factory turns down is reported with why: field-coded H.264, which this decoder
/// leaves to the software decoder on every Mac. With the process's bounded list of causes full
/// (other tests of this binary), the event is counted as omitted.
#[test]
fn a_declined_stream_is_reported_with_its_reason() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    // a picture size no other fixture of this binary has
    let (w, h) = (336, 192);
    let src = format!("testsrc2=s={w}x{h}:r=24:d=1");
    let args = ["-f", "lavfi", "-i", &src, "-c:v", "libx264", "-x264-params", "interlaced=1:keyint=12", "-pix_fmt", "yuv420p"];
    let Some(path) = fixture(&ff, "vt_h264_interlaced.mp4", &args) else { return };
    let s = read_stream(&path);
    let reported = || {
        let d = filmcraft_codecs::hw::hw_declines();
        let mine = d.causes.iter().filter(|c| !c.mid_stream && c.backend == "VideoToolbox" && c.codec == s.entry.codec.name() && (c.width, c.height) == (w, h));
        (mine.map(|c| (c.count, c.reason.clone())).collect::<Vec<_>>(), d.omitted)
    };
    let (listed, omitted) = reported();
    let declined = filmcraft_codecs::hw::hw_stats().declined;
    assert!(filmcraft_platform::videotoolbox_factory(&s.entry).is_none(), "left to the software decoder");
    assert!(filmcraft_codecs::hw::hw_stats().declined > declined, "counted as before");
    let (listed_after, omitted_after) = reported();
    let count = |l: &[(u64, String)]| l.iter().map(|c| c.0).sum::<u64>();
    assert!(count(&listed_after) > count(&listed) || omitted_after > omitted, "reported with its reason, or as omitted: {listed_after:?}");
    assert!(listed_after.iter().all(|c| c.1.contains("field-coded")), "the decoder's own reason: {listed_after:?}");
}

fn bounded(what: &str, limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r.is_ok());
    });
    match rx.recv_timeout(limit) {
        Ok(true) => {}
        Ok(false) => panic!("{what}: panicked"),
        Err(_) => panic!("{what}: hung"),
    }
}

#[test]
fn damaged_samples_and_parameter_sets_never_crash_or_hang() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        if hardware(&s).is_none() {
            continue;
        }
        // damaged samples (bit flips, truncation, corrupt length prefixes) through the hybrid
        for seed in 1..=6u64 {
            let samples = s.samples.clone();
            let entry = s.entry.clone();
            bounded(&format!("{name} seed {seed}"), Duration::from_secs(60), move || {
                let mut seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut d = filmcraft_platform::videotoolbox_factory(&entry).unwrap().unwrap();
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
                    if i % 13 == 12 {
                        d.reset();
                    }
                }
                let _ = d.flush();
            });
        }
        // damaged parameter sets: the factory declines or the decoder errors / falls back
        let (rec, hevc) = match &s.entry.codec {
            filmcraft_isobmff::CodecConfig::Avc(a) => (a.to_bytes(), false),
            filmcraft_isobmff::CodecConfig::Hevc(c) => (c.to_bytes(), true),
            // AV1's configuration OBUs are not an `avcC`: corrupt them in a copy of the entry.
            filmcraft_isobmff::CodecConfig::Av1(c) => (c.config_obus.clone(), false),
            _ => continue,
        };
        let av1 = matches!(s.entry.codec, filmcraft_isobmff::CodecConfig::Av1(_));
        let entry = s.entry.clone();
        let mut seed = 0x1234_5678u64;
        for round in 0..24 {
            let mut r = rec.clone();
            if round % 3 == 2 {
                r.truncate(r.len() * (round + 1) / 30);
            } else {
                for _ in 0..1 + round % 4 {
                    let at = 6 + (xorshift(&mut seed) as usize) % r.len().saturating_sub(6).max(1);
                    if let Some(b) = r.get_mut(at) {
                        *b ^= 1 << (xorshift(&mut seed) % 8);
                    }
                }
            }
            let samples: Vec<_> = s.samples.iter().take(12).cloned().collect();
            let entry = entry.clone();
            bounded(&format!("{name} record round {round}"), Duration::from_secs(60), move || {
                let info = if av1 {
                    let mut entry = entry;
                    let filmcraft_isobmff::CodecConfig::Av1(c) = &mut entry.codec else { return };
                    c.config_obus = r.clone();
                    match filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry) {
                        Some(Ok(i)) => filmcraft_codecs::hw::StreamInfo::Frame(i),
                        _ => return,
                    }
                } else if hevc {
                    let Ok(i) = NalStreamInfo::from_hvcc(&r) else { return };
                    filmcraft_codecs::hw::StreamInfo::Nal(i)
                } else {
                    let Ok(i) = NalStreamInfo::from_avcc(&r) else { return };
                    filmcraft_codecs::hw::StreamInfo::Nal(i)
                };
                let Ok(mut vt) = VtDecoder::new(info) else { return };
                for (smp, pts) in &samples {
                    if vt.decode(smp, *pts).is_err() {
                        break;
                    }
                }
                let _ = vt.flush();
            });
        }
    }
}

/// 4:2:2 (which our HEVC decoder does not decode): when VideoToolbox takes it, its pictures must
/// match ffmpeg's decode exactly; when it does not, the factory declines.
#[test]
fn hevc_422_10bit_matches_ffmpeg_when_the_hardware_takes_it() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=24:d=1,noise=alls=12:allf=t",
        "-c:v",
        "libx265",
        "-preset",
        "fast",
        "-tag:v",
        "hvc1",
        "-x265-params",
        "log-level=error:bframes=3:keyint=12:min-keyint=12:scenecut=0",
        "-pix_fmt",
        "yuv422p10le",
    ];
    let Some(path) = fixture(&ff, "hevc_422_10.mp4", &args) else { return };
    let s = read_stream(&path);
    let Some(mut hw) = hardware(&s) else { return };
    let out = decode_all(hw.as_mut(), &s.samples);
    let o =
        std::process::Command::new(&ff).args(["-v", "error", "-i", path.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "yuv422p10le", "-"]).output().unwrap();
    let (w, h) = (640usize, 360usize);
    let fsize = (w * h + 2 * (w / 2) * h) * 2;
    assert_eq!(out.len(), o.stdout.len() / fsize, "frame count");
    for (i, f) in out.iter().enumerate() {
        let raw: Vec<u16> = o.stdout[i * fsize..(i + 1) * fsize].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        let filmcraft_frame::PixelData::Yuv16 { planes, chroma, bits, .. } = &f.frame.data else { panic!("16-bit planes") };
        assert_eq!((*chroma, *bits), (filmcraft_frame::Chroma::C422, 10));
        let (y, c) = (w * h, (w / 2) * h);
        assert!(planes[0][..] == raw[..y] && planes[1][..] == raw[y..y + c] && planes[2][..] == raw[y + c..], "frame {i} differs from ffmpeg");
    }
}
