//! Oracle-backed tests (skipped when ffmpeg is unavailable).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_media::FrameRequest;
use filmcraft_media::reader::{ByteReader, MemReader};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

pub(crate) fn ffmpeg() -> Option<&'static str> {
    ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"].into_iter().find(|p| std::path::Path::new(p).exists())
}

/// The crate's fixture folder, which its integration tests share. `None` without ffmpeg: every
/// test that uses it needs ffmpeg to finish, so one that can't run skips before the folder is
/// created.
fn dir() -> Option<PathBuf> {
    ffmpeg()?;
    Some(filmcraft_testkit::fixtures_dir("codecs"))
}

fn fixture(name: &str, args: &[&str]) -> Option<Arc<[u8]>> {
    Some(std::fs::read(fixture_path(name, args)?).ok()?.into())
}

/// Arguments ffmpeg opens its output for and then fails on: H.263 has no 100x100 picture size.
const FAILING_FIXTURE: [&str; 6] = ["-f", "lavfi", "-i", "testsrc=s=100x100:d=1", "-c:v", "h263"];

/// A test that reads a fixture while another test's ffmpeg is still making it finds no file or the
/// whole file, never part of one.
#[test]
fn a_fixture_is_never_seen_half_made() {
    let Some(dir) = dir() else { return };
    let name = format!("half_made_probe_{}.wav", std::process::id());
    let out = dir.join(&name);
    let _ = std::fs::remove_file(&out);
    let making = AtomicBool::new(true);
    let (made, seen) = std::thread::scope(|s| {
        let watcher = s.spawn(|| {
            let mut seen = Vec::new();
            while making.load(Ordering::Acquire) {
                if let Ok(m) = std::fs::metadata(&out) {
                    seen.push(m.len());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            seen
        });
        // `-re` paces the encode at real time, so the file stays half-made long enough to be seen.
        let made = fixture(&name, &["-re", "-f", "lavfi", "-i", "sine=sample_rate=48000:d=1", "-c:a", "pcm_s16le"]);
        making.store(false, Ordering::Release);
        (made, watcher.join().expect("watcher"))
    });
    let _ = std::fs::remove_file(&out);
    let Some(made) = made else { return };
    let mut partial: Vec<u64> = seen.into_iter().filter(|&len| len != made.len() as u64).collect();
    partial.dedup();
    assert!(partial.is_empty(), "the fixture was seen at {partial:?} bytes before it was whole ({} bytes)", made.len());
}

/// When ffmpeg fails the test skips, and nothing is left for a later run to take for the fixture.
#[test]
fn a_failed_fixture_leaves_no_file() {
    let Some(dir) = dir() else { return };
    let stem = format!("failed_probe_{}", std::process::id());
    assert!(fixture(&format!("{stem}.avi"), &FAILING_FIXTURE).is_none());
    let left: Vec<_> =
        std::fs::read_dir(dir).expect("fixture folder").filter_map(|e| Some(e.ok()?.file_name())).filter(|n| n.to_string_lossy().starts_with(&stem)).collect();
    assert!(left.is_empty(), "left {left:?}");
}

/// A whole fixture already in the folder is read as it is, without running ffmpeg again.
#[test]
fn a_whole_fixture_is_read_as_it_is() {
    let Some(dir) = dir() else { return };
    let name = format!("kept_probe_{}.avi", std::process::id());
    let out = dir.join(&name);
    std::fs::write(&out, b"made by an earlier run").expect("write");
    // ffmpeg would fail on these, so only the file in the folder can answer.
    let got = fixture(&name, &FAILING_FIXTURE);
    let _ = std::fs::remove_file(&out);
    assert_eq!(got.as_deref(), Some(&b"made by an earlier run"[..]));
}

#[test]
fn mjpeg_mov_with_pcm() {
    let Some(b) = fixture(
        "red_mjpeg.mov",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x240:r=24:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:sample_rate=48000:d=2",
            "-c:v",
            "mjpeg",
            "-q:v",
            "2",
            "-c:a",
            "pcm_s16le",
            "-shortest",
        ],
    ) else {
        return;
    };
    let src = crate::open_bytes("red_mjpeg.mov", b).unwrap();
    let info = src.info().clone();
    assert_eq!(info.video.as_ref().unwrap().width, 320);
    assert_eq!(info.video.as_ref().unwrap().frame_rate, filmcraft_time::FrameRate::FPS_24);
    let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND))).unwrap();
    let px = f.to_rgba8();
    let c = &px[(120 * 320 + 160) * 4..][..3];
    assert!(c[0] > 230 && c[1] < 30 && c[2] < 30, "{c:?}");
    let a = src.audio(0, 4800, 48_000).unwrap();
    let peak = a.peaks()[0];
    assert!(peak > 0.1, "{peak}");
}

#[test]
fn aac_mp4_decodes() {
    let Some(b) = fixture("tone_aac.mp4", &["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:d=3", "-c:a", "aac", "-b:a", "128k"]) else { return };
    let src = crate::open_bytes("tone_aac.mp4", b).unwrap();
    assert!(src.info().audio().unwrap().codec.contains("AAC"));
    // read in the middle (random access) and sequentially
    let a = src.audio(48_000, 4800, 48_000).unwrap();
    let p = a.peaks()[0];
    assert!(p > 0.05 && p < 1.0, "{p}");
    let b2 = src.audio(48_000 + 4800, 4800, 44_100).unwrap();
    assert!(b2.peaks()[0] > 0.05);
}

#[test]
fn mp3_file_decodes() {
    let Some(b) = fixture("tone.mp3", &["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:d=2", "-c:a", "libmp3lame", "-b:a", "192k"]) else { return };
    let src = crate::open_bytes("tone.mp3", b).unwrap();
    assert!((src.info().duration.seconds() - 2.0).abs() < 0.2, "{}", src.info().duration.seconds());
    let a = src.audio(44_100, 4410, 44_100).unwrap();
    assert!(a.peaks()[0] > 0.1);
}

#[test]
fn aiff_file_decodes() {
    // 0.1 s of 48 kHz 16-bit stereo PCM: left a ramp, right silent (AIFF, big-endian samples)
    let frames = 4800u32;
    let mut b = b"FORM".to_vec();
    b.extend((4 + 26 + 16 + frames * 4).to_be_bytes());
    b.extend(b"AIFFCOMM");
    b.extend(18u32.to_be_bytes());
    b.extend(2u16.to_be_bytes());
    b.extend(frames.to_be_bytes());
    b.extend(16u16.to_be_bytes());
    b.extend([0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]); // 48000 as an 80-bit extended float
    b.extend(b"SSND");
    b.extend((8 + frames * 4).to_be_bytes());
    b.extend([0; 8]);
    for i in 0..frames {
        b.extend(((i as i16) * 4).to_be_bytes());
        b.extend(0i16.to_be_bytes());
    }
    let src = crate::open_bytes("tone.aif", b.into()).unwrap();
    assert!((src.info().duration.seconds() - 0.1).abs() < 1e-3, "{}", src.info().duration.seconds());
    let a = src.audio(0, 4800, 48_000).unwrap();
    assert_eq!(a.channels.len(), 2);
    assert!((a.channels[0][1000] - 4000.0 / 32768.0).abs() < 1e-4, "{}", a.channels[0][1000]);
    assert_eq!(a.channels[1][1000], 0.0);
}

#[test]
fn seek_backwards_and_forwards_mjpeg() {
    let Some(b) = fixture("counter_mjpeg.mov", &["-f", "lavfi", "-i", "testsrc2=s=160x120:r=25:d=3", "-c:v", "mjpeg"]) else { return };
    let src = crate::open_bytes("counter_mjpeg.mov", b).unwrap();
    let rate = src.info().frame_rate();
    let a = src.video_frame(FrameRequest::full(rate.tick_of(60))).unwrap();
    let b = src.video_frame(FrameRequest::full(rate.tick_of(10))).unwrap();
    let c = src.video_frame(FrameRequest::full(rate.tick_of(60))).unwrap();
    assert_eq!(a.to_rgba8(), c.to_rgba8());
    assert_ne!(a.to_rgba8(), b.to_rgba8());
}

#[test]
fn h264_mp4_decodes_and_seeks() {
    let Some(b) = fixture(
        "mandel_h264.mp4",
        &["-f", "lavfi", "-i", "mandelbrot=s=640x360:r=25", "-t", "4", "-c:v", "libx264", "-preset", "fast", "-bf", "3", "-g", "25", "-pix_fmt", "yuv420p"],
    ) else {
        return;
    };
    let src = crate::open_bytes("mandel_h264.mp4", b).unwrap();
    assert!(src.info().video.as_ref().unwrap().codec.contains("H.264"));
    let rate = src.info().frame_rate();
    let late = src.video_frame(FrameRequest::full(rate.tick_of(70))).unwrap();
    assert_eq!((late.width, late.height), (640, 360));
    let early = src.video_frame(FrameRequest::full(rate.tick_of(3))).unwrap();
    let again = src.video_frame(FrameRequest::full(rate.tick_of(70))).unwrap();
    assert_eq!(late.to_rgba8(), again.to_rgba8(), "random access is deterministic");
    assert_ne!(late.to_rgba8(), early.to_rgba8());
    // sequential access after a seek
    for f in 71..90 {
        src.video_frame(FrameRequest::full(rate.tick_of(f))).unwrap();
    }
}

#[test]
fn prores_mov_decodes() {
    let Some(b) = fixture("bars_prores.mov", &["-f", "lavfi", "-i", "smptehdbars=s=640x360:r=24:d=1", "-c:v", "prores_ks", "-profile:v", "3"]) else { return };
    let src = crate::open_bytes("bars_prores.mov", b).unwrap();
    assert!(src.info().video.as_ref().unwrap().codec.contains("ProRes"));
    let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 2))).unwrap();
    assert!(f.format_label().contains("4:2:2"));
    let px = f.to_rgba8();
    // leftmost bars area is 40% grey
    let c = &px[(100 * 640 + 20) * 4..][..3];
    assert!((c[0] as i32 - 104).abs() < 6, "{c:?}");
}

#[test]
fn dnxhd_and_dnxhr_movs_decode() {
    for (name, args, codec, fmt) in [
        ("bars_dnxhr_hq.mov", &["-c:v", "dnxhd", "-profile:v", "dnxhr_hq", "-pix_fmt", "yuv422p"][..], "DNxHR HQ", "4:2:2"),
        ("bars_dnxhr_hqx.mov", &["-c:v", "dnxhd", "-profile:v", "dnxhr_hqx", "-pix_fmt", "yuv422p10le"][..], "DNxHR HQX", "4:2:2"),
        ("bars_dnxhd_1251.mov", &["-c:v", "dnxhd", "-b:v", "90M", "-pix_fmt", "yuv422p"][..], "CID 1251", "4:2:2"),
    ] {
        let mut a = vec!["-f", "lavfi", "-i", if name.contains("1251") { "smptehdbars=s=1280x720:r=50:d=0.2" } else { "smptehdbars=s=640x360:r=24:d=0.5" }];
        a.extend_from_slice(args);
        let Some(b) = fixture(name, &a) else { return };
        let src = crate::open_bytes(name, b).unwrap();
        let info = src.info().video.clone().unwrap();
        assert!(info.codec.contains(codec), "{}", info.codec);
        let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 10))).unwrap();
        assert!(f.format_label().contains(fmt), "{}", f.format_label());
        let w = f.width as usize;
        let px = f.to_rgba8();
        // leftmost bars area is 40% grey
        let c = &px[(100 * w + 20) * 4..][..3];
        assert!((c[0] as i32 - 104).abs() < 6, "{name}: {c:?}");
    }
}

/// Solid-colour Matroska fixtures: decoded frames must match the colour, audio must be a 1 kHz tone.
fn check_mkv(name: &str, vcodec: &[&str], acodec: &[&str]) {
    let mut args: Vec<&str> =
        vec!["-f", "lavfi", "-i", "color=c=0x3060c0:s=320x240:r=25:d=2", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000:d=2"];
    args.extend_from_slice(vcodec);
    args.extend_from_slice(acodec);
    let Some(b) = fixture(name, &args) else { return };
    let src = crate::open_bytes(name, b).expect("open");
    let info = src.info();
    assert_eq!(info.container, "Matroska");
    let v = info.video.as_ref().expect("video");
    assert_eq!((v.width, v.height), (320, 240));
    assert_eq!(v.frame_rate.num as f64 / v.frame_rate.den as f64, 25.0);
    let d = info.duration.0 as f64 / TICKS_PER_SECOND as f64;
    assert!((d - 2.0).abs() < 0.1, "duration {d}");
    for secs in [0.0, 1.24, 0.4] {
        let f = src.video_frame(FrameRequest { time: Tick((secs * TICKS_PER_SECOND as f64) as i64), scale: 1.0 }).expect("frame");
        let rgba = f.to_rgba8();
        let px = &rgba[(120 * 320 + 160) * 4..][..3];
        for (got, want) in px.iter().zip([0x30u8, 0x60, 0xc0]) {
            assert!((*got as i32 - want as i32).abs() <= 6, "{name} at {secs}s: {px:?}");
        }
    }
    let a = src.audio(24_000, 4800, 48_000).expect("audio");
    let peak = a.channels[0].iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05 && peak < 1.0, "{name}: audio peak {peak}");
}

#[test]
fn matroska_h264_aac() {
    check_mkv("blue_h264_aac.mkv", &["-c:v", "libx264", "-bf", "2", "-pix_fmt", "yuv420p"], &["-c:a", "aac"]);
}

#[test]
fn matroska_hevc_flac() {
    check_mkv("blue_hevc_flac.mkv", &["-c:v", "libx265", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p"], &["-c:a", "flac"]);
}

/// FLAC in MP4 (`fLaC` + `dfLa`): the decoder gets the STREAMINFO from `dfLa` (it was given
/// nothing, and every FLAC track in an MP4 failed with "missing extra data").
#[test]
fn mp4_flac_audio() {
    let args = ["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000:d=2", "-c:a", "flac", "-strict", "-2"];
    let Some(b) = fixture("tone_flac.mp4", &args) else { return };
    let src = crate::open_bytes("tone_flac.mp4", b).expect("open");
    let a = src.audio(24_000, 4800, 48_000).expect("audio");
    let peak = a.channels[0].iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05 && peak < 1.0, "audio peak {peak}");
}

/// #2340: uncompressed QuickTime video (`raw ` 24-bit RGB, `2vuy`, `v210`) decodes, with fl32
/// audio, instead of being reported unreadable.
#[test]
fn quicktime_uncompressed_video() {
    let src = ["-f", "lavfi", "-i", "color=c=0x3060C0:s=64x36:r=24:d=0.5", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000:d=0.5"];
    for (name, vcodec) in [
        ("raw_rgb24.mov", ["-c:v", "rawvideo", "-pix_fmt", "rgb24"]),
        ("raw_2vuy.mov", ["-c:v", "rawvideo", "-pix_fmt", "uyvy422"]),
        ("raw_v210.mov", ["-c:v", "v210", "-pix_fmt", "yuv422p10le"]),
    ] {
        let args: Vec<&str> = src.iter().copied().chain(vcodec).chain(["-c:a", "pcm_f32be", "-shortest"]).collect();
        let Some(b) = fixture(name, &args) else { return };
        let src = crate::open_bytes(name, b).unwrap_or_else(|e| panic!("{name}: {e}"));
        let f = src.video_frame(FrameRequest { time: Tick(TICKS_PER_SECOND / 4), scale: 1.0 }).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((f.width, f.height), (64, 36), "{name}");
        assert!(src.info().video.as_ref().is_some_and(|v| v.codec.starts_with("Uncompressed")), "{name}: {:?}", src.info().video);
        let rgba = f.to_rgba8();
        let px = &rgba[(18 * 64 + 32) * 4..][..3];
        for (got, want) in px.iter().zip([0x30u8, 0x60, 0xc0]) {
            assert!((*got as i32 - want as i32).abs() <= 6, "{name}: {px:?}");
        }
        let a = src.audio(12_000, 4800, 48_000).expect("fl32 audio");
        let peak = a.channels[0].iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05 && peak < 1.0, "{name}: audio peak {peak}");
    }
}

/// DTS has no decoder: the stream says so in the media info instead of looking like a normal,
/// silent track (#1422); decodable codecs keep their plain label.
#[test]
fn matroska_undecodable_audio_is_labelled_unsupported() {
    let tone = ["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000:d=1", "-ac", "2"];
    for (name, codec, want) in [("tone_dts.mkv", "dca", "DTS (unsupported)"), ("tone_aac.mkv", "aac", "AAC")] {
        let args: Vec<&str> = tone.iter().copied().chain(["-c:a", codec, "-strict", "-2"]).collect();
        let Some(b) = fixture(name, &args) else { return };
        let src = crate::open_bytes(name, b).expect("open");
        assert_eq!(src.info().audio_streams.first().map(|a| a.codec.as_str()), Some(want), "{name}");
    }
}

#[test]
fn matroska_prores_pcm() {
    check_mkv("blue_prores_pcm.mkv", &["-c:v", "prores_ks", "-profile:v", "2"], &["-c:a", "pcm_s16le"]);
}

/// `bytes` with its first `DefaultDuration` element (0x23E383) overwritten by an EBML Void of the
/// same length, as a muxer that leaves the optional element out would write the track.
fn without_default_duration(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let at = out.windows(3).position(|w| w == [0x23, 0xE3, 0x83]).expect("DefaultDuration");
    // ffmpeg writes a one-byte size (0x80 | n)
    let total = 4 + (out[at + 3] & 0x7F) as usize;
    out[at] = 0xEC;
    out[at + 1] = 0x80 | (total - 2) as u8;
    out[at + 2..at + total].fill(0);
    out
}

#[test]
fn matroska_reordered_video_without_default_duration_keeps_its_rate() {
    // blocks are in decode order, so B-frames put file neighbours 2–3 frames apart (#923)
    for (bf, name) in [(0, "rate25_bf0.mkv"), (1, "rate25_bf1.mkv"), (2, "rate25_bf2.mkv")] {
        let params = format!("bframes={bf}:b-adapt=0:b-pyramid=0:keyint=250:scenecut=0");
        let args =
            ["-f", "lavfi", "-i", "testsrc2=size=64x48:rate=25", "-frames:v", "25", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params", &params, "-an"];
        let Some(control) = fixture(name, &args) else { return };
        let stripped = without_default_duration(&control);
        for (label, bytes) in [("with DefaultDuration", control.to_vec()), ("without", stripped)] {
            let src = crate::open_bytes(name, bytes.into()).expect("open");
            let rate = src.info().video.as_ref().expect("video").frame_rate;
            assert_eq!((rate.num, rate.den), (25, 1), "{bf} B-frames, {label}");
            assert_eq!(src.info().duration, Tick::from_rational(1, 1, 1), "{bf} B-frames, {label}");
        }
    }
}

/// Path of a fixture under `target/fixtures/codecs/`, generated with ffmpeg when missing
/// (`None` when ffmpeg or the encoder is unavailable).
pub(crate) fn fixture_path(name: &str, args: &[&str]) -> Option<PathBuf> {
    let Some(ff) = ffmpeg() else {
        eprintln!("ffmpeg not found; skipping");
        return None;
    };
    // Tests in other processes may want the same fixture at once, so ffmpeg writes a file of its
    // own that is published whole.
    filmcraft_testkit::fixtures::generate_with_ffmpeg(Path::new(ff), &dir()?.join(name), args)
}

/// A reader that fails the first read starting at `at` with `WouldBlock`, marking it pending, and
/// serves it afterwards: the web build's Blob reads while a chunk is being fetched. Or, made with
/// [`FetchingOnce::failing`], with another error.
pub(crate) struct FetchingOnce {
    bytes: Arc<[u8]>,
    at: u64,
    fetched: AtomicBool,
    error: fn() -> std::io::Error,
}

impl FetchingOnce {
    pub(crate) fn new(bytes: Arc<[u8]>, at: u64) -> Self {
        Self::failing(bytes, at, filmcraft_media::pending::would_block)
    }

    /// Fails the first read at `at` with what `error` makes.
    pub(crate) fn failing(bytes: Arc<[u8]>, at: u64, error: fn() -> std::io::Error) -> Self {
        Self { bytes, at, fetched: AtomicBool::new(false), error }
    }
}

impl ByteReader for FetchingOnce {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if offset == self.at && !self.fetched.swap(true, Ordering::Relaxed) {
            return Err((self.error)());
        }
        MemReader(self.bytes.clone()).read_at(offset, buf)
    }
}

/// An MP4 of one `entry` track holding the one sample `data`.
pub(crate) fn one_sample_mp4(entry: filmcraft_isobmff::SampleEntry, data: &[u8]) -> Arc<[u8]> {
    use filmcraft_isobmff::{Brand, Mp4Writer, TrackConfig, WriteSample, WriterOptions};
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let t = mux.add_track(TrackConfig::new(entry, 30)).expect("track");
    mux.write_sample(t, WriteSample { data, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    mux.finish().expect("finish").into_inner().into()
}

/// ffmpeg's decode of `src` as raw planar video (the oracle).
pub(crate) fn reference_yuv(src: &std::path::Path, pix_fmt: &str) -> Option<Vec<u8>> {
    let name = format!("{}.{pix_fmt}.yuv", src.file_name()?.to_str()?);
    let path = src.to_str()?;
    let b = fixture(&name, &["-i", path, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", pix_fmt])?;
    Some(b.to_vec())
}

/// Planes of a decoded YUV frame as little-endian bytes (ffmpeg rawvideo layout).
pub(crate) fn yuv_bytes(f: &filmcraft_frame::VideoFrame) -> Vec<u8> {
    match &f.data {
        filmcraft_frame::PixelData::Yuv8 { planes, .. } => planes.iter().flat_map(|p| p.iter().copied()).collect(),
        filmcraft_frame::PixelData::Yuv16 { planes, .. } => planes.iter().flat_map(|p| p.iter().flat_map(|s| s.to_le_bytes())).collect(),
        _ => panic!("not a YUV frame: {}", f.format_label()),
    }
}

/// Random access into a VP9 file: frames requested out of order (seeks back and forth across key
/// frames, then sequential playback) are sample-exact against ffmpeg's decode.
fn check_vp9_seeks(name: &str, container: &str, pix_fmt: &str, extra: &[&str], frames: usize) {
    let Some(dir) = dir() else { return };
    let log = dir.join(format!("{name}.passlog")).to_string_lossy().into_owned();
    let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=352x288:r=25,noise=alls=8:allf=t", "-frames:v"];
    let n = frames.to_string();
    args.push(&n);
    args.extend_from_slice(&["-c:v", "libvpx-vp9", "-pix_fmt", pix_fmt, "-g", "25", "-b:v", "600k"]);
    args.extend_from_slice(extra);
    if extra.contains(&"-auto-alt-ref") {
        // libvpx only uses alternate reference frames in two-pass mode: run the first pass.
        let Some(ff) = ffmpeg() else { return };
        if !dir.join(name).exists() {
            let _ = std::fs::create_dir_all(&dir);
            let ok = Command::new(ff).args(["-y", "-v", "error"]).args(&args).args(["-pass", "1", "-passlogfile"]).arg(&log).args(["-f", "null", "-"]).status();
            if !ok.is_ok_and(|s| s.success()) {
                eprintln!("first pass for {name} failed; skipping");
                return;
            }
        }
        args.extend_from_slice(&["-pass", "2", "-passlogfile"]);
        args.push(&log);
    }
    let Some(path) = fixture_path(name, &args) else { return };
    let Some(reference) = reference_yuv(&path, pix_fmt) else { return };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = crate::open_bytes(name, bytes).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, container);
    let v = info.video.as_ref().unwrap();
    assert!(v.codec.contains("VP9"), "{}", v.codec);
    assert_eq!((v.width, v.height), (352, 288));
    let frame_len = reference.len() / frames;
    let rate = info.frame_rate();
    let order: Vec<usize> = [frames - 3, 3, 40, 26, 24, frames - 1, 0, 12].into_iter().chain(30..45).filter(|&k| k < frames).collect();
    for k in order {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(k as i64))).unwrap();
        assert_eq!((f.width, f.height), (352, 288));
        let got = yuv_bytes(&f);
        assert!(got == reference[k * frame_len..(k + 1) * frame_len], "{name}: frame {k} differs from ffmpeg");
    }
}

/// AV1 (libsvtav1) in MP4 / WebM: random access is sample-exact against libdav1d. `keyint`
/// "1" is all-intra; larger values give hierarchical inter GOPs (hidden ALTREFs, shown-existing
/// frames), so seeks decode forward from the previous key frame.
fn check_av1_seeks(name: &str, container: &str, pix_fmt: &str, frames: usize, keyint: &str) {
    let params = format!("keyint={keyint}");
    let n = frames.to_string();
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x240:r=25,noise=alls=8:allf=t",
        "-frames:v",
        &n,
        "-c:v",
        "libsvtav1",
        "-pix_fmt",
        pix_fmt,
        "-preset",
        "8",
        "-crf",
        "40",
        "-svtav1-params",
        &params,
    ];
    let Some(path) = fixture_path(name, &args) else { return };
    let ref_name = format!("{name}.{pix_fmt}.yuv");
    let p = path.to_str().unwrap();
    let Some(reference) = fixture(&ref_name, &["-c:v", "libdav1d", "-i", p, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", pix_fmt]) else { return };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = crate::open_bytes(name, bytes).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, container);
    let v = info.video.as_ref().unwrap();
    assert!(v.codec.contains("AV1"), "{}", v.codec);
    assert_eq!((v.width, v.height), (320, 240));
    let frame_len = reference.len() / frames;
    let rate = info.frame_rate();
    for k in [frames - 1, 2, 7, 0, 5, 6, 3, frames / 2 + 1, frames - 2] {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(k as i64))).unwrap();
        assert_eq!((f.width, f.height), (320, 240));
        assert!(yuv_bytes(&f) == reference[k * frame_len..(k + 1) * frame_len], "{name}: frame {k} differs from libdav1d");
    }
}

#[test]
fn mp4_av1_intra_seeks_bit_exact() {
    check_av1_seeks("noise_av1_intra.mp4", "MPEG-4", "yuv420p", 10, "1");
}

#[test]
fn mp4_av1_inter_gop_seeks_bit_exact() {
    check_av1_seeks("noise_av1_gop16.mp4", "MPEG-4", "yuv420p", 40, "16");
}

#[test]
fn webm_av1_inter_gop_10bit_seeks_bit_exact() {
    check_av1_seeks("noise_av1_gop16_10bit.webm", "WebM", "yuv420p10le", 24, "16");
}

#[test]
fn webm_av1_intra_10bit_seeks_bit_exact() {
    check_av1_seeks("noise_av1_intra_10bit.webm", "WebM", "yuv420p10le", 10, "1");
}

#[test]
fn webm_vp9_seeks_bit_exact() {
    check_vp9_seeks("noise_vp9.webm", "WebM", "yuv420p", &["-deadline", "realtime", "-speed", "8"], 60);
}

#[test]
fn webm_vp9_altref_superframes_seek_bit_exact() {
    // Good-quality encode with alternate reference frames: hidden frames packed into superframes.
    check_vp9_seeks("noise_vp9_altref.webm", "WebM", "yuv420p", &["-speed", "4", "-auto-alt-ref", "1", "-lag-in-frames", "16"], 60);
}

#[test]
fn mp4_vp9_10bit_seeks_bit_exact() {
    check_vp9_seeks("noise_vp9_10bit.mp4", "MPEG-4", "yuv420p10le", &["-profile:v", "2", "-deadline", "realtime", "-speed", "8"], 50);
}

#[test]
fn mkv_vp9_444_12bit_seeks_bit_exact() {
    check_vp9_seeks("noise_vp9_444_12bit.mkv", "Matroska", "yuv444p12le", &["-profile:v", "3", "-deadline", "realtime", "-speed", "8"], 30);
}

#[test]
fn mkv_vp9_422_seeks_bit_exact() {
    check_vp9_seeks("noise_vp9_422.mkv", "Matroska", "yuv422p", &["-profile:v", "1", "-deadline", "realtime", "-speed", "8"], 30);
}

/// #402: a WebM whose VP9 track carries an alpha layer (`AlphaMode` 1, a second VP9 stream in
/// each block's `BlockAdditional`) decodes with that alpha. Frames requested out of order (seeks
/// across key frames, then forward) match libvpx's decode exactly, colour and alpha.
#[test]
fn vp9_webm_alpha_layer_matches_libvpx() {
    let (w, h, frames) = (176usize, 144usize, 30usize);
    // the alpha changes every frame, so a picture paired with the wrong alpha frame shows
    let Some(path) = fixture_path(
        "alpha_vp9.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=176x144:r=25,format=yuva420p,geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='mod(X*2+N*7\\,256)'",
            "-frames:v",
            "30",
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            "yuva420p",
            "-g",
            "10",
            "-deadline",
            "realtime",
            "-speed",
            "8",
            "-b:v",
            "600k",
        ],
    ) else {
        return;
    };
    // the reference: ffmpeg's libvpx decoder (its native VP9 decoder ignores the alpha layer)
    let src_path = path.to_string_lossy().into_owned();
    let Some(reference) =
        fixture("alpha_vp9.webm.yuva420p.yuv", &["-c:v", "libvpx-vp9", "-i", &src_path, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuva420p"])
    else {
        return;
    };
    let (luma, chroma) = (w * h, (w / 2) * (h / 2));
    let frame_len = luma * 2 + chroma * 2;
    if reference.len() != frame_len * frames {
        eprintln!("libvpx reference has {} bytes, not {}; skipping", reference.len(), frame_len * frames);
        return;
    }
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = crate::open_bytes("alpha_vp9.webm", bytes).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, "WebM");
    assert!(info.video.as_ref().unwrap().has_alpha);
    let rate = info.frame_rate();
    let order: Vec<usize> = [29, 3, 17, 12, 0, 25, 21, 9].into_iter().chain(10..frames).collect();
    for k in order {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(k as i64))).unwrap();
        let r = &reference[k * frame_len..(k + 1) * frame_len];
        let filmcraft_frame::PixelData::Yuv8 { planes, alpha, .. } = &f.data else { panic!("frame {k}: not 8-bit YUV: {}", f.format_label()) };
        assert_eq!(planes[0].as_slice(), &r[..luma], "frame {k}: luma");
        let alpha = alpha.as_ref().unwrap_or_else(|| panic!("frame {k}: no alpha plane"));
        assert_eq!(alpha.as_slice(), &r[luma + 2 * chroma..], "frame {k}: alpha");
    }
}

/// #432: VP8 in WebM with hidden altref frames (vpxenc, two-pass with ARNR: 11 of its 161
/// frames are not shown). Frames requested out of order (seeks back and forth, then sequential
/// playback across the hidden frames) are sample-exact against libvpx's decode, and the stream's
/// colour is BT.601 (RFC 6386 9.2). Skipped without ffmpeg or vpxenc.
#[test]
fn vp8_webm_random_access_matches_libvpx() {
    let frames = 150usize;
    let Some(dir) = dir() else { return };
    let path = dir.join("vp8_hidden_altref.webm");
    if !path.exists() {
        let Some(y4m) =
            fixture_path("mandelbrot_352x288_150.y4m", &["-f", "lavfi", "-i", "mandelbrot=s=352x288:r=25", "-frames:v", "150", "-pix_fmt", "yuv420p"])
        else {
            return;
        };
        let tmp = dir.join(format!("vp8_hidden_altref.{}.webm", std::process::id()));
        let enc = Command::new("vpxenc")
            .args(["--codec=vp8", "--passes=2", "--auto-alt-ref=1", "--lag-in-frames=25", "--arnr-maxframes=7", "--arnr-strength=5"])
            .args(["--target-bitrate=300", "--kf-max-dist=150", "-q", "-o"])
            .arg(&tmp)
            .arg(&y4m)
            .status();
        if !enc.is_ok_and(|s| s.success()) {
            eprintln!("vpxenc not available; skipping");
            return;
        }
        let _ = std::fs::rename(&tmp, &path);
    }
    let p = path.to_string_lossy().into_owned();
    let Some(reference) =
        fixture("vp8_hidden_altref.webm.yuv", &["-c:v", "libvpx", "-i", &p, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p"])
    else {
        return;
    };
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = crate::open_bytes("vp8_hidden_altref.webm", bytes).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, "WebM");
    let v = info.video.as_ref().unwrap();
    assert_eq!(v.codec, "VP8");
    assert_eq!((v.width, v.height), (352, 288));
    assert_eq!(v.color.matrix, filmcraft_color::Matrix::Bt601);
    assert_eq!(reference.len(), frames * 352 * 288 * 3 / 2);
    let frame_len = reference.len() / frames;
    let rate = info.frame_rate();
    let order: Vec<usize> = [147, 3, 90, 26, 24, 149, 0, 112, 61].into_iter().chain(40..frames).collect();
    for k in order {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(k as i64))).unwrap();
        assert_eq!((f.width, f.height), (352, 288));
        assert_eq!(f.color.matrix, filmcraft_color::Matrix::Bt601);
        assert!(yuv_bytes(&f) == reference[k * frame_len..(k + 1) * frame_len], "frame {k} differs from libvpx");
    }
}

/// #432 / #402: a VP8 WebM with an alpha layer (`AlphaMode` 1, a second VP8 stream in each
/// block's `BlockAdditional`, as browsers and GIF converters write transparent WebM) decodes
/// with that alpha; frames requested out of order match libvpx exactly, colour and alpha.
#[test]
fn vp8_webm_alpha_layer_matches_libvpx() {
    let (w, h, frames) = (176usize, 144usize, 30usize);
    let Some(path) = fixture_path(
        "alpha_vp8.webm",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=176x144:r=25,format=yuva420p,geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='mod(X*2+N*7\\,256)'",
            "-frames:v",
            "30",
            "-c:v",
            "libvpx",
            "-pix_fmt",
            "yuva420p",
            "-g",
            "10",
            "-auto-alt-ref",
            "0",
            "-b:v",
            "600k",
        ],
    ) else {
        return;
    };
    let src_path = path.to_string_lossy().into_owned();
    let Some(reference) =
        fixture("alpha_vp8.webm.yuva420p.yuv", &["-c:v", "libvpx", "-i", &src_path, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuva420p"])
    else {
        return;
    };
    let (luma, chroma) = (w * h, (w / 2) * (h / 2));
    let frame_len = luma * 2 + chroma * 2;
    if reference.len() != frame_len * frames {
        eprintln!("libvpx reference has {} bytes, not {}; skipping", reference.len(), frame_len * frames);
        return;
    }
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = crate::open_bytes("alpha_vp8.webm", bytes).unwrap();
    let info = src.info().clone();
    assert_eq!(info.container, "WebM");
    assert!(info.video.as_ref().unwrap().has_alpha);
    let rate = info.frame_rate();
    let order: Vec<usize> = [29, 3, 17, 12, 0, 25, 21, 9].into_iter().chain(10..frames).collect();
    for k in order {
        let f = src.video_frame(FrameRequest::full(rate.tick_of(k as i64))).unwrap();
        let r = &reference[k * frame_len..(k + 1) * frame_len];
        let filmcraft_frame::PixelData::Yuv8 { planes, alpha, .. } = &f.data else { panic!("frame {k}: not 8-bit YUV: {}", f.format_label()) };
        assert_eq!(planes[0].as_slice(), &r[..luma], "frame {k}: luma");
        assert_eq!(planes[1].as_slice(), &r[luma..luma + chroma], "frame {k}: U");
        let alpha = alpha.as_ref().unwrap_or_else(|| panic!("frame {k}: no alpha plane"));
        assert_eq!(alpha.as_slice(), &r[luma + 2 * chroma..], "frame {k}: alpha");
    }
}

/// Every sample flagged as sync (as in an MP4 without `stss`): the GOP cache must still start
/// decoding at a real VP9 key frame.
#[test]
fn vp9_random_access_ignores_bogus_sync_flags() {
    use crate::gop::{GopCache, VideoSamples};
    let Some(path) = fixture_path(
        "noise_vp9_g20.ivf",
        &["-f", "lavfi", "-i", "testsrc2=s=176x144:r=25", "-frames:v", "50", "-c:v", "libvpx-vp9", "-g", "20", "-deadline", "realtime", "-speed", "8"],
    ) else {
        return;
    };
    let Some(reference) = reference_yuv(&path, "yuv420p") else { return };
    let data = std::fs::read(&path).unwrap();
    let mut chunks = Vec::new();
    let mut p = 32;
    while p + 12 <= data.len() {
        let sz = u32::from_le_bytes(data[p..p + 4].try_into().unwrap()) as usize;
        chunks.push(data[p + 12..p + 12 + sz].to_vec());
        p += 12 + sz;
    }
    struct AllSync(Vec<Vec<u8>>);
    impl VideoSamples for AllSync {
        fn count(&self) -> usize {
            self.0.len()
        }
        fn pts(&self, i: usize) -> i64 {
            i as i64
        }
        fn sync_before(&self, i: usize) -> usize {
            i
        }
        fn sample_at(&self, t: i64) -> Option<usize> {
            (t >= 0 && (t as usize) < self.0.len()).then_some(t as usize)
        }
        fn read(&self, i: usize) -> crate::Result<Vec<u8>> {
            Ok(self.0[i].clone())
        }
        fn make_decoder(&self) -> crate::Result<Box<dyn crate::VideoDecoder>> {
            Ok(Box::new(crate::video::Vp9Decoder::new(None)))
        }
    }
    let s = AllSync(chunks);
    let cache = GopCache::new(None);
    let frame_len = 176 * 144 * 3 / 2;
    for k in [37usize, 5, 49, 21, 20, 19] {
        let f = cache.frame(&s, k as i64).unwrap();
        assert!(yuv_bytes(&f) == reference[k * frame_len..(k + 1) * frame_len], "frame {k} differs from ffmpeg");
    }
}

/// H.264 / HEVC in an MP4 without `stss`: every sample is flagged sync, so a direct seek must
/// step back to a real random-access picture instead of starting at a P-frame (#5015).
#[test]
fn h264_random_access_ignores_bogus_sync_flags() {
    check_no_stss_random_access(
        "h264_longgop.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-bf",
            "2",
            "-x264-params",
            "keyint=infinite:sc_threshold=0",
            "-movflags",
            "+faststart",
        ],
    );
}

#[test]
fn hevc_random_access_ignores_bogus_sync_flags() {
    check_no_stss_random_access(
        "hevc_longgop.mp4",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=6",
            "-c:v",
            "libx265",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "keyint=100000:min-keyint=100000:scenecut=0",
            "-movflags",
            "+faststart",
        ],
    );
}

fn check_no_stss_random_access(name: &str, args: &[&str]) {
    let Some(bytes) = fixture(name, args) else {
        return;
    };
    // Remove the sync sample table: rename the one `stss` box to `free`, nothing else changed.
    // `faststart` puts the moov first, so the first `stss` in the file is the box itself.
    let mut nostss = bytes.to_vec();
    let Some(pos) = nostss.windows(4).position(|w| w == b"stss") else {
        panic!("{name}: no stss box to remove");
    };
    nostss[pos..pos + 4].copy_from_slice(b"free");
    let nostss: Arc<[u8]> = nostss.into();
    let nostss_name = name.replace(".mp4", "_nostss.mp4");

    // Decode frames 0..=132 in order, then jump straight to 4.4 s on a fresh source: the two
    // pictures must match.
    let sequential = crate::open_bytes(&nostss_name, nostss.clone()).unwrap();
    let rate = sequential.info().frame_rate();
    let target = rate.tick_of(132);
    let mut expected = Vec::new();
    for k in 0..=132 {
        let f = sequential.video_frame(FrameRequest::full(rate.tick_of(k))).unwrap();
        if k == 132 {
            expected = yuv_bytes(&f);
        }
    }
    let direct = crate::open_bytes(&nostss_name, nostss).unwrap();
    let f = direct.video_frame(FrameRequest::full(target)).unwrap();
    let got = yuv_bytes(&f);
    assert_eq!(got.len(), expected.len(), "direct seek produced a different-size picture");
    let diff: u64 = got.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b) as u64).sum();
    assert_eq!(diff, 0, "direct seek to 4.4 s differs from decoding up to it (total abs diff {diff})");
}

/// VP9 RGB (profile 1, colour space sRGB; planes G, B, R) decodes to RGBA in the right order.
#[test]
fn mkv_vp9_rgb() {
    let Some(b) = fixture(
        "orange_vp9_gbrp.mkv",
        &["-f", "lavfi", "-i", "color=c=0xe08020:s=128x96:r=25:d=0.4", "-c:v", "libvpx-vp9", "-pix_fmt", "gbrp", "-deadline", "realtime", "-lossless", "1"],
    ) else {
        return;
    };
    let src = crate::open_bytes("orange_vp9_gbrp.mkv", b).unwrap();
    let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 5))).unwrap();
    let px = f.to_rgba8();
    let c = &px[(48 * 128 + 64) * 4..][..3];
    // (the lavfi colour source is converted to RGB by ffmpeg, which rounds by a level)
    for (got, want) in c.iter().zip([0xe0u8, 0x80, 0x20]) {
        assert!((*got as i32 - want as i32).abs() <= 2, "{c:?}");
    }
}

/// ffmpeg + libopus decode of a container fixture (pre-skip / codec delay / edit list applied) as
/// interleaved f32 at 48 kHz: the reference for our Opus path.
fn opus_reference(name: &str) -> Option<Vec<f32>> {
    let ff = ffmpeg()?;
    let dir = dir()?;
    let out = dir.join(format!("{name}.ref.f32"));
    let st = Command::new(ff)
        .args(["-y", "-v", "error", "-c:a", "libopus", "-i"])
        .arg(dir.join(name))
        .args(["-f", "f32le", "-ar", "48000"])
        .arg(&out)
        .status()
        .ok()?;
    if !st.success() {
        return None;
    }
    Some(std::fs::read(out).ok()?.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

fn snr_db(reference: &[f32], test: &[f32]) -> f64 {
    let (mut s, mut e) = (0f64, 0f64);
    for (r, t) in reference.iter().zip(test) {
        s += (*r as f64).powi(2);
        e += (*r as f64 - *t as f64).powi(2);
    }
    if e == 0.0 { 200.0 } else { 10.0 * (s.max(1e-20) / e).log10() }
}

/// Interleaves `frames` of `src.audio` from `start` (48 kHz).
fn read_interleaved(src: &filmcraft_media::SharedSource, start: i64, frames: usize) -> Vec<f32> {
    let a = src.audio(start, frames, 48_000).expect("audio");
    let ch = a.channels.len();
    let mut v = vec![0f32; frames * ch];
    for (c, chan) in a.channels.iter().enumerate() {
        for (i, s) in chan.iter().enumerate() {
            v[i * ch + c] = *s;
        }
    }
    v
}

/// Opus in a container: metadata, sample-exact alignment (pre-skip honoured) against libopus for a
/// sequential read, and the same samples after random access (pre-roll).
fn check_opus(name: &str, channels: usize, expr: &str, extra: &[&str], container: &str) {
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", expr, "-t", "3", "-c:a", "libopus"];
    args.extend_from_slice(extra);
    let Some(b) = fixture(name, &args) else { return };
    let Some(reference) = opus_reference(name) else {
        eprintln!("libopus decoder unavailable; skipping {name}");
        return;
    };
    let src = crate::open_bytes(name, b).expect("open");
    let info = src.info().clone();
    assert_eq!(info.container, container);
    let a = info.audio().expect("audio");
    assert_eq!((a.codec.as_str(), a.sample_rate, a.channels as usize), ("Opus", 48_000, channels));
    let d = info.duration.seconds();
    assert!((d - 3.0).abs() < 0.03, "{name}: duration {d}");
    let total = reference.len() / channels;
    assert!((total as i64 - 144_000).abs() < 960, "{name}: reference length {total}");

    // Sequential read in 100 ms blocks.
    let mut ours = Vec::with_capacity(reference.len());
    let mut pos = 0;
    while pos < total {
        let n = 4800.min(total - pos);
        ours.extend(read_interleaved(&src, pos as i64, n));
        pos += n;
    }
    let snr = snr_db(&reference, &ours);
    eprintln!("{name}: sequential SNR vs libopus {snr:.1} dB");
    assert!(snr > 40.0, "{name}: sequential SNR {snr:.1} dB");

    // Random access on a fresh source (cold decoder): 100 ms at 1.7 s, then back to 0.5 s.
    let src = crate::open_bytes(name, fixture(name, &args).expect("fixture")).expect("open");
    for start in [81_600usize, 24_000] {
        let got = read_interleaved(&src, start as i64, 4800);
        let want = &reference[start * channels..(start + 4800) * channels];
        let snr = snr_db(want, &got);
        eprintln!("{name}: random access at {start}: SNR {snr:.1} dB");
        assert!(snr > 40.0, "{name}: random access at {start}: SNR {snr:.1} dB");
    }
}

#[test]
fn opus_webm_stereo() {
    check_opus(
        "tones_opus.webm",
        2,
        "aevalsrc=0.4*sin(2*PI*440*t)+0.1*sin(2*PI*5000*t)|0.3*sin(2*PI*660*t)+0.1*sin(2*PI*3100*t):s=48000",
        &["-b:a", "128k"],
        "WebM",
    );
}

#[test]
fn opus_mkv_mono_speechlike_16k() {
    // Low bitrate VoIP mode exercises SILK/hybrid; the input rate is 16 kHz but Opus still outputs 48 kHz.
    check_opus("tones_opus_voip.mkv", 1, "aevalsrc=0.4*sin(2*PI*220*t)*(0.6+0.4*sin(2*PI*3*t)):s=16000", &["-b:a", "16k", "-application", "voip"], "Matroska");
}

#[test]
fn opus_mkv_surround_51() {
    check_opus(
        "tones_opus_51.mkv",
        6,
        "aevalsrc=0.3*sin(2*PI*300*t)|0.3*sin(2*PI*400*t)|0.3*sin(2*PI*500*t)|0.3*sin(2*PI*60*t)|0.3*sin(2*PI*700*t)|0.3*sin(2*PI*800*t):s=48000:c=5.1",
        &["-b:a", "256k"],
        "Matroska",
    );
}

#[test]
fn opus_mp4_stereo() {
    check_opus(
        "tones_opus.mp4",
        2,
        "aevalsrc=0.4*sin(2*PI*440*t)+0.1*sin(2*PI*5000*t)|0.3*sin(2*PI*660*t)+0.1*sin(2*PI*3100*t):s=48000",
        &["-b:a", "128k"],
        "MPEG-4",
    );
}

#[test]
fn apv_mp4_and_raw_bitstream_decode() {
    use filmcraft_isobmff::{ApvConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

    let (w, h) = (64u32, 32u32);
    let mut fr = craft_video::apv::Frame::new(w, h, craft_video::apv::ChromaFormat::Yuv422, 10, false);
    for (i, y) in fr.y.iter_mut().enumerate() {
        *y = if (i as u32 % w) < w / 2 { 850 } else { 150 };
    }
    let mut enc = craft_video::apv::Encoder::new(craft_video::apv::Profile::P422_10, w, h).expect("encoder");
    let au = enc.encode_raw_au(&fr).expect("encode_raw_au");
    let apvc = ApvConfig::parse(&enc.decoder_config_record()).expect("parse apvC");

    // 1. Raw .apv elementary stream
    let raw_src = crate::open_bytes("clip.apv", au.clone().into()).expect("open raw .apv");
    let raw_v = raw_src.info().video.as_ref().expect("video info");
    assert_eq!((raw_v.width, raw_v.height), (w, h));
    assert_eq!(raw_v.codec, "APV 422-10");
    assert_eq!(raw_v.pixel_format, "YUV 4:2:2 10-bit");
    let decoded_raw = raw_src.video_frame(FrameRequest::full(Tick::ZERO)).expect("decode raw frame");
    assert_eq!((decoded_raw.width, decoded_raw.height), (w, h));

    // 2. MP4 with apv1 + apvC
    let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let vt = mux.add_track(TrackConfig::new(SampleEntry::apv(apvc, w as u16, h as u16), 24)).expect("track");
    mux.write_sample(vt, WriteSample { data: &au, duration: 1, composition_offset: 0, is_sync: true }).expect("sample");
    let mp4_bytes: Arc<[u8]> = mux.finish().expect("finish").into_inner().into();

    let mp4_src = crate::open_bytes("clip.mp4", mp4_bytes).expect("open mp4");
    let mp4_v = mp4_src.info().video.as_ref().expect("mp4 video info");
    assert_eq!((mp4_v.width, mp4_v.height), (w, h));
    assert_eq!(mp4_v.codec, "APV 422-10");
    assert_eq!(mp4_v.pixel_format, "YUV 4:2:2 10-bit");
    let decoded_mp4 = mp4_src.video_frame(FrameRequest::full(Tick::ZERO)).expect("decode mp4 frame");
    assert_eq!(decoded_mp4.to_rgba8(), decoded_raw.to_rgba8());
}

/// ffmpeg writes MP4 without a `colr` box unless asked: the colour comes from the x265 / x264
/// SPS VUI, and matches the same stream remuxed with `colr`.
#[test]
fn mp4_colour_comes_from_the_sps_without_colr() {
    use filmcraft_color::{ColorSpace, Primaries, Range};
    let src = |name: &str, args: &[&str]| fixture(name, args).map(|b| crate::open_bytes(name, b).expect("open"));
    let color = |s: &filmcraft_media::SharedSource| s.info().video.as_ref().expect("video").color;
    let lavfi = |size: &'static str| ["-f", "lavfi", "-i", size, "-t", "0.2"];
    let x265 = "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:log-level=error";
    let mut pq = lavfi("testsrc2=s=640x360:r=25").to_vec();
    pq.extend(["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p10le", "-x265-params", x265]);
    let Some(plain) = src("hevc_pq_no_colr.mp4", &pq) else { return };
    assert_eq!(ColorSpace::from_info(&color(&plain)), ColorSpace::Rec2100Pq);
    let colr_path = fixture_path("hevc_pq_no_colr.mp4", &pq).expect("fixture");
    if let Some(with_colr) = src("hevc_pq_colr.mp4", &["-i", colr_path.to_str().expect("path"), "-c", "copy", "-movflags", "+write_colr"]) {
        assert_eq!(color(&with_colr), color(&plain));
    }
    let mut full = lavfi("testsrc2=s=640x360:r=25").to_vec();
    full.extend(["-c:v", "libx264", "-pix_fmt", "yuvj420p", "-color_range", "pc"]);
    if let Some(s) = src("h264_full_no_colr.mp4", &full) {
        assert_eq!(color(&s).range, Range::Full);
    }
    let mut sd = lavfi("testsrc2=s=720x480:r=30000/1001").to_vec();
    sd.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params", "colorprim=smpte170m:transfer=smpte170m:colormatrix=smpte170m"]);
    if let Some(s) = src("h264_sd601_no_colr.mp4", &sd) {
        assert_eq!(color(&s).primaries, Primaries::Bt601_525);
    }
}

/// The reel is the name of the timecode track the start timecode comes from, without padding.
/// A file without one, or with an empty name, has none, a name on a later timecode track isn't
/// used, and a damaged name is cut short.
#[test]
fn mov_timecode_track_names_the_reel() {
    use filmcraft_isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TimecodeConfig, TrackConfig, WriteSample, WriterOptions};
    use filmcraft_media::MediaSource;
    // one timecode track per (name, start frame), in file order
    let mov = |tracks: &[(Option<&str>, u32)]| -> Arc<[u8]> {
        let mut w = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
        let entry = SampleEntry::avc(AvcConfig::new(vec![vec![0x67, 0x64, 0, 0x1F]], vec![vec![0x68]], 4), 64, 64);
        let v = w.add_track(TrackConfig::new(entry, 25)).unwrap();
        for (name, start) in tracks {
            let tc = TimecodeConfig { timescale: 25, frame_duration: 1, frames_per_second: 25, name: name.map(str::to_string), ..Default::default() };
            w.add_timecode_track(v, tc, *start).unwrap();
        }
        for i in 0..5u8 {
            w.write_sample(v, WriteSample { data: &[0, 0, 0, 1, 0x65, i], duration: 1, composition_offset: 0, is_sync: i == 0 }).unwrap();
        }
        w.finish().unwrap().into_inner().into()
    };
    let long = "R".repeat(1000);
    let cut = "R".repeat(255);
    let accents = "é".repeat(300);
    let accents_cut = "é".repeat(255);
    let cases: [(&[(Option<&str>, u32)], Option<&str>); 9] = [
        (&[(Some("A001"), 1_306_050)], Some("A001")),
        (&[(Some("  B002\0\0"), 1_306_050)], Some("B002")),
        (&[(Some("A\tB\r\nC"), 1_306_050)], Some("A B C")),
        (&[(Some("  \0\0"), 1_306_050)], None),
        (&[(Some(&accents), 1_306_050)], Some(&accents_cut)),
        (&[(Some(""), 1_306_050)], None),
        (&[(None, 1_306_050)], None),
        (&[(None, 1_306_050), (Some("B002"), 90_000)], None),
        (&[(Some(&long), 1_306_050)], Some(&cut)),
    ];
    for (tracks, want) in cases {
        let src = crate::Mp4Source::open("clip.mov", mov(tracks)).unwrap();
        let first = tracks.first().map(|t| t.0.map(|n| n.chars().take(12).collect::<String>()));
        assert_eq!(src.info().start_timecode, Some(1_306_050), "{first:?}");
        assert_eq!(src.reel().as_deref(), want, "{first:?}");
    }
}

#[test]
fn a_decoder_registered_with_a_tolerance_plays_and_is_skipped_for_exact_pictures() {
    use filmcraft_isobmff::SampleEntry;
    struct StandIn(Box<dyn crate::VideoDecoder>);
    impl crate::VideoDecoder for StandIn {
        fn decode(&mut self, sample: &[u8], pts: i64) -> crate::Result<Vec<crate::DecodedFrame>> {
            self.0.decode(sample, pts)
        }
        fn flush(&mut self) -> Vec<crate::DecodedFrame> {
            self.0.flush()
        }
        fn reset(&mut self) {
            self.0.reset();
        }
        fn name(&self) -> &str {
            "stand-in"
        }
    }
    // The registry is the process's: the stand-in takes only this picture size, which no other
    // test of the crate decodes.
    fn stand_in(e: &SampleEntry) -> Option<crate::Result<Box<dyn crate::VideoDecoder>>> {
        let ours = e.video.as_ref().is_some_and(|v| (v.width, v.height) == (46, 22));
        ours.then(|| crate::software_video_decoder(e).map(|d| Box::new(StandIn(d)) as Box<dyn crate::VideoDecoder>))
    }
    let entry = SampleEntry::jpeg(46, 22);
    let ours = crate::software_video_decoder(&entry).unwrap();
    crate::register_video_decoder_with_tolerance(stand_in);
    assert!(crate::video_decoder_registered(stand_in));
    let played = crate::make_video_decoder(&entry).unwrap();
    assert!(played.tolerance() && played.name() == "stand-in");
    let exact = crate::exact_video_decoder(&entry).unwrap();
    assert!(!exact.tolerance() && exact.name() == ours.name());
    // a decoder registered the ordinary way is exact, and so is every other picture size here
    assert!(!crate::make_video_decoder(&SampleEntry::jpeg(48, 22)).unwrap().tolerance());
}
