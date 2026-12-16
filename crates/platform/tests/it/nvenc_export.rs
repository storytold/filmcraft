//! Export with Hardware encoding (NVENC) against the software encoder, through the real export
//! pipeline: the same frames, a file both decode, counters showing which encoder ran, and what NVENC
//! declines (hardware encoding Off, two-pass, MXF...) going to the software encoder. Its own test
//! binary: the encoder registry is process-wide. Skips without an NVIDIA GPU with NVENC.
#![cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]

use std::sync::Arc;

use filmcraft_export::{BitrateMode, ExportSettings, Format, HardwareEncoding, Progress, export, hw_encode_stats};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, FrameRequest, Generator, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::{FrameRate, Tick, TimeRange};

/// VA-API's H.264 probe, or false where the VA-API encoder is not compiled (non-Linux).
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn vaapi_h264_available() -> bool {
    filmcraft_platform::vaapi::encode::h264_available()
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn vaapi_h264_available() -> bool {
    false
}

fn project(w: u32, h: u32, frames: i64) -> (Arc<Project>, filmcraft_project::ItemId, SourceMap) {
    let rate = FrameRate::FPS_24;
    let mut p = Project::new("x");
    let g = GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), w, h, rate, rate.tick_of(frames));
    let info = g.info().clone();
    let clip = p.add_item(
        &info.name.clone(),
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let v = p.make_track_item(clip, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(frames)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let mut m = SourceMap::default();
    m.0.insert(clip, Arc::new(g));
    (Arc::new(p), seq, m)
}

/// A fresh private folder, never a predictable name another user could have prepared; removed when the test ends.
fn tmp_dir() -> tempfile::TempDir {
    let mut b = tempfile::Builder::new();
    b.prefix("fc-nvenc-");
    // owner-only, so another local user cannot swap an output for a symlink
    #[cfg(unix)]
    b.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    b.tempdir().unwrap()
}

fn tmp(dir: &tempfile::TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().to_string()
}

fn decode(path: &str) -> Vec<Arc<filmcraft_frame::VideoFrame>> {
    let bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
    let src = filmcraft_codecs::open_bytes(path, bytes).unwrap();
    let rate = src.info().frame_rate();
    let n = rate.frame_at(src.info().duration);
    (0..n).map(|i| src.video_frame(FrameRequest::full(rate.tick_of(i))).unwrap()).collect()
}

fn luma_psnr(a: &filmcraft_frame::VideoFrame, b: &filmcraft_frame::VideoFrame) -> f64 {
    let (x, y) = (a.luma8(), b.luma8());
    let mse = x.iter().zip(&y).map(|(p, q)| (f64::from(*p) - f64::from(*q)).powi(2)).sum::<f64>() / x.len() as f64;
    if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
}

fn settings(path: String, hw: HardwareEncoding) -> ExportSettings {
    ExportSettings {
        format: Format::H264,
        path,
        include_audio: false,
        bitrate_kbps: 4000,
        bitrate_mode: BitrateMode::Vbr1Pass,
        hardware_encoding: hw,
        ..Default::default()
    }
}

#[test]
fn hardware_export_matches_the_software_export() {
    let _one = crate::common::NVENC_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    let (p, seq, m) = project(1280, 720, 72);
    let dir = tmp_dir();
    let soft_path = tmp(&dir, "soft.mp4");
    let before_soft = hw_encode_stats();
    let soft_report = export(&p, seq, &settings(soft_path.clone(), HardwareEncoding::Off), &m, &Progress::default()).unwrap();
    assert_eq!(hw_encode_stats(), before_soft, "Off: no hardware encoder attempt");
    assert_eq!(soft_report.encoder.as_deref(), Some("software"), "the software encoder wrote the file");
    assert_eq!(soft_report.encoder_id, "software", "the stable identifier");

    let hw_path = tmp(&dir, "hw.mp4");
    let before = hw_encode_stats();
    let report = export(&p, seq, &settings(hw_path.clone(), HardwareEncoding::Auto), &m, &Progress::default()).unwrap();
    let after = hw_encode_stats();
    // Declines are counted per factory asked: NVENC and (on 64-bit Linux) VA-API behind it.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    let declines_per_ask = 2u64;
    #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
    let declines_per_ask = 1u64;
    if after.sessions == before.sessions {
        assert_eq!(after.declined - before.declined, declines_per_ask, "Auto attempted hardware and reported the fallback");
        assert_eq!(after.frames, before.frames);
        assert_eq!(std::fs::read(&soft_path).unwrap(), std::fs::read(&hw_path).unwrap(), "fallback preserves software determinism");
        assert_eq!(report.encoder.as_deref(), Some("software"), "the software encoder wrote the file");
        eprintln!("no hardware encoder here: byte-identical software fallback verified");
        return;
    }
    assert_eq!(report.frames, 72);
    assert_eq!(after.frames - before.frames, 72, "every picture went through the hardware encoder");
    // The result names the encoder that wrote the file, so a hardware-written file is not
    // mistaken for a software-written one (#4339): NVENC where it exists, behind it VA-API.
    let expected_name = match report.encoder_id.as_str() {
        "nvenc" => "NVENC",
        "vaapi" => "VA-API",
        other => panic!("unexpected hardware encoder id {other}"),
    };
    assert_eq!(report.encoder.as_deref(), Some(expected_name), "the display name matches the stable identifier");
    if expected_name == "NVENC" {
        assert!(!report.warnings.iter().any(|w| w.contains("declined")), "nothing declined the hardware encoder");
    }

    let (soft, hard) = (decode(&soft_path), decode(&hw_path));
    assert_eq!((soft.len(), hard.len()), (72, 72), "frame counts");
    let worst = soft.iter().zip(&hard).map(|(a, b)| luma_psnr(a, b)).fold(99.0, f64::min);
    assert!(worst > 30.0, "hardware export differs from the software one: {worst:.1} dB");
    let size = |p: &str| std::fs::metadata(p).unwrap().len();
    eprintln!("software {} bytes, hardware {} bytes, worst luma PSNR between them {worst:.1} dB", size(&soft_path), size(&hw_path));

    // the file plays: ffmpeg decodes it without errors (external oracle only)
    if let Some(ff) = filmcraft_testkit::ffmpeg() {
        let out = std::process::Command::new(ff).args(["-v", "error", "-i", &hw_path, "-f", "null", "-"]).output().unwrap();
        assert!(out.stderr.is_empty(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn what_nvenc_does_not_take_goes_to_the_software_encoder() {
    let _one = crate::common::NVENC_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    let (p, seq, m) = project(640, 360, 24);
    let dir = tmp_dir();
    let run = |name: &str, f: &dyn Fn(&mut ExportSettings)| {
        let mut s = settings(tmp(&dir, name), HardwareEncoding::Auto);
        f(&mut s);
        let before = hw_encode_stats();
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let after = hw_encode_stats();
        (after.frames - before.frames, after.declined - before.declined)
    };
    // Declines are counted per factory asked: NVENC (and, on 64-bit Linux, VA-API behind it)
    // each decline a request they do not take, so two-pass (asked twice) declines 2 per factory.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    let declines_per_ask = 2u64;
    #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
    let declines_per_ask = 1u64;
    // two-pass VBR is a software feature (both passes ask, every factory declines)
    assert_eq!(run("two_pass.mp4", &|s| s.bitrate_mode = BitrateMode::Vbr2Pass), (0, 2 * declines_per_ask));
    // MXF H.264 is an Annex B stream with in-band parameter sets: the software encoder's
    assert_eq!(
        run("mxf.mxf", &|s| {
            s.format = Format::MxfOp1a;
            s.mxf_video_codec = filmcraft_export::MxfVideoCodec::H264;
        }),
        (0, declines_per_ask)
    );
    // an odd frame size is rounded to even by the pipeline, so the hardware encoder still takes it;
    // with only VA-API behind an absent NVENC, NVENC's factory declines once (counted) first
    let odd = run("odd.mp4", &|s| s.frame_size = Some((641, 359)));
    let odd_expected = if filmcraft_platform::nvenc::available() || amf_available() {
        (24, 0)
    } else if vaapi_h264_available() {
        (24, 1)
    } else {
        (0, declines_per_ask)
    };
    assert_eq!(odd, odd_expected);
    // Off never touches the hardware encoder
    assert_eq!(run("off.mp4", &|s| s.hardware_encoding = HardwareEncoding::Off), (0, 0));
    // the decoded file of a declined export is fine
    assert_eq!(decode(&tmp(&dir, "odd.mp4")).len(), 24);
}

#[test]
fn cqp_multipass_lookahead_and_spatial_aq_encode_for_h264_and_hevc() {
    let _one = crate::common::NVENC_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    if !filmcraft_platform::nvenc::available() {
        eprintln!("no NVENC here: skipping rate-control hardware matrix");
        return;
    }
    // the platform registers NVENC's CQP probes on Windows only; elsewhere export refuses CQP
    if !filmcraft_export::cqp_available(Format::H264) {
        eprintln!("no CQP probe registered here: skipping rate-control hardware matrix");
        return;
    }
    let (p, seq, m) = project(640, 360, 24);
    let dir = tmp_dir();
    let check_ffmpeg = |path: &str| {
        if let Some(ff) = filmcraft_testkit::ffmpeg() {
            let out = std::process::Command::new(ff).args(["-v", "error", "-i", path, "-f", "null", "-"]).output().unwrap();
            assert!(out.stderr.is_empty(), "ffmpeg ({path}): {}", String::from_utf8_lossy(&out.stderr));
        }
    };

    for (codec_label, fmt) in [("h264", Format::H264), ("hevc", Format::Hevc)] {
        if fmt == Format::Hevc && !filmcraft_platform::nvenc::hevc_available() {
            continue;
        }
        // H.265 hides the Hardware Encoding toggle and defaults to Off in the UI panel.
        let hw_mode = if fmt == Format::Hevc { HardwareEncoding::Off } else { HardwareEncoding::Auto };
        // 1. CQP at two QPs (18 vs 36)
        let mut cqp18 = settings(tmp(&dir, &format!("{codec_label}_cqp18.mp4")), hw_mode);
        cqp18.format = fmt;
        cqp18.bitrate_mode = BitrateMode::Cqp;
        cqp18.qp = Some(18);
        let b0 = hw_encode_stats();
        let r18 = export(&p, seq, &cqp18, &m, &Progress::default()).unwrap();
        assert_eq!(hw_encode_stats().frames - b0.frames, 24);
        assert!(r18.warnings.is_empty(), "{codec_label} CQP 18 warnings: {:?}", r18.warnings);

        let mut cqp36 = settings(tmp(&dir, &format!("{codec_label}_cqp36.mp4")), hw_mode);
        cqp36.format = fmt;
        cqp36.bitrate_mode = BitrateMode::Cqp;
        cqp36.qp = Some(36);
        let b1 = hw_encode_stats();
        let r36 = export(&p, seq, &cqp36, &m, &Progress::default()).unwrap();
        assert_eq!(hw_encode_stats().frames - b1.frames, 24);
        assert!(r36.warnings.is_empty(), "{codec_label} CQP 36 warnings: {:?}", r36.warnings);

        let (f18, f36) = (decode(&cqp18.path), decode(&cqp36.path));
        assert_eq!((f18.len(), f36.len()), (24, 24));
        check_ffmpeg(&cqp18.path);
        check_ffmpeg(&cqp36.path);
        let (sz18, sz36) = (std::fs::metadata(&cqp18.path).unwrap().len(), std::fs::metadata(&cqp36.path).unwrap().len());
        eprintln!("{codec_label} CQP: qp=18 -> {sz18} bytes, qp=36 -> {sz36} bytes");
        assert!(sz18 > sz36, "{codec_label} CQP 18 ({sz18} B) should exceed CQP 36 ({sz36} B)");

        // 2. VBR 1-pass with multipass / lookahead / spatial AQ off vs on
        for (tag, mp, aq, la) in [("off", false, false, None), ("on", true, true, Some(8))] {
            let mut vbr = settings(tmp(&dir, &format!("{codec_label}_rc_{tag}.mp4")), hw_mode);
            vbr.format = fmt;
            vbr.multipass = mp;
            vbr.spatial_aq = aq;
            vbr.lookahead = la;
            let b = hw_encode_stats();
            let rep = export(&p, seq, &vbr, &m, &Progress::default()).unwrap();
            assert_eq!(hw_encode_stats().frames - b.frames, 24);
            assert!(rep.warnings.is_empty(), "{codec_label} rc {tag} warnings: {:?}", rep.warnings);
            assert_eq!(decode(&vbr.path).len(), 24);
            check_ffmpeg(&vbr.path);
            let sz = std::fs::metadata(&vbr.path).unwrap().len();
            eprintln!("{codec_label} VBR (multipass={mp}, spatial_aq={aq}, lookahead={la:?}): {sz} bytes");
        }
    }
}

/// AMD AMF encodes what NVENC would where there is no NVIDIA GPU (#880): either is the hardware
/// encoder for these exports.
fn amf_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        filmcraft_platform::amf::is_available()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}
