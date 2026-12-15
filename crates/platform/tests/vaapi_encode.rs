//! VA-API hardware encoding (Linux) through the real export pipeline: H.265 exports an
//! NVENC-less machine could not make at all, and H.264 with hardware encoding asked for,
//! land as MP4s ffprobe describes as `hvc1` / `avc1` at the export's size; ffmpeg decodes
//! them without errors; our own importer reads the frames back. The report names the
//! encoder, so "VA-API" here means the VA-API encoder ran, not a fallback. Its own test
//! binary: the encoder registry and the counters are process-wide. Skips (SKIPPED) where
//! no VA-API driver encodes, and where NVENC encodes HEVC (it is registered first and its
//! own tests cover that path; VA-API is exercised on machines without it, this one included).
#![cfg(all(target_os = "linux", target_pointer_width = "64"))]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use filmcraft_color::{ColorPipeline, WorkingSpace};
use filmcraft_export::{BitrateMode, ExportSettings, Format, HardwareEncoding, Progress, export, hw_encode_stats};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, FrameRequest, Generator, MediaSource};
use filmcraft_platform::nvenc::{available as nvenc_available, hevc_available as nvenc_hevc_available};
use filmcraft_platform::vaapi::encode::{Profile, h264_available, hevc_available, hevc_hdr_available};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::{FrameRate, Tick, TimeRange};

/// The encoder counters are process-wide: one test at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

const W: u32 = 1280;
const H: u32 = 720;
const FRAMES: i64 = 24;

fn project(working: WorkingSpace) -> (Arc<Project>, filmcraft_project::ItemId, SourceMap) {
    let rate = FrameRate::FPS_24;
    let mut p = Project::new("x");
    let g = GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), W, H, rate, rate.tick_of(FRAMES));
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
    let color = ColorPipeline { working, ..ColorPipeline::REC709 };
    let seq = p.new_sequence("s", SequenceSettings { width: W, height: H, frame_rate: rate, color, ..Default::default() }, 1, 1, None);
    let v = p.make_track_item(clip, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(FRAMES)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let mut m = SourceMap::default();
    m.0.insert(clip, Arc::new(g));
    (Arc::new(p), seq, m)
}

/// A path inside a private (owner-only) temporary directory. The caller keeps the
/// `TempDir` binding alive until the file has been encoded, decoded and read back:
/// a predictable shared directory could be pre-created by another user with planted
/// symlinks, which the writes below would then follow.
fn tmp(name: &str) -> (tempfile::TempDir, String) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join(name);
    (d, p.to_string_lossy().to_string())
}

/// Rate-control mode for the export tests: Intel-only setups refuse CBR/VBR
/// with `intel-cqp-required` (the export path passes that through), so those
/// run explicit CQP; machines that honour VBR keep testing VBR. Probe the
/// profile the export uses: a mixed-GPU system can honour VBR on one node for
/// H.264 while only an Intel node encodes HEVC.
fn export_bitrate_mode(profile: Profile) -> BitrateMode {
    use filmcraft_platform::vaapi::encode::{Config, RcMode, VaEncoder};
    let cfg = Config { width: 320, height: 240, rc: RcMode::Vbr, profile, ..Default::default() };
    match VaEncoder::new(cfg) {
        Err(why) if why.contains("intel-cqp-required") => BitrateMode::Cqp,
        _ => BitrateMode::Vbr1Pass,
    }
}

fn decode(path: &str) -> Vec<Arc<filmcraft_frame::VideoFrame>> {
    // Software decode on purpose: this test verifies the encoder's output, and reading it back
    // through the VA-API hardware decoder would put a second hardware run (decode) in the same
    // test. Hardware decoding itself is covered by the vaapi tests. The switch stays off for the
    // whole read-back: the source makes its decoder lazily, on the first frame fetch.
    let hw = filmcraft_codecs::hw::hardware_decoding();
    filmcraft_codecs::hw::set_hardware_decoding(false);
    let run = || {
        let bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
        let src = filmcraft_codecs::open_bytes(path, bytes).unwrap();
        let rate = src.info().frame_rate();
        let n = rate.frame_at(src.info().duration);
        (0..n).map(|i| src.video_frame(FrameRequest::full(rate.tick_of(i))).unwrap()).collect::<Vec<_>>()
    };
    let pictures = run();
    filmcraft_codecs::hw::set_hardware_decoding(hw);
    pictures
}

fn probe(ffprobe: &Path, path: &str) -> std::collections::HashMap<String, String> {
    let entries = "stream=codec_name,profile,codec_tag_string,pix_fmt,width,height,nb_frames";
    let out = Command::new(ffprobe).args(["-v", "error", "-select_streams", "v:0", "-show_entries", entries, "-of", "default=nw=1", path]).output().unwrap();
    assert!(out.status.success(), "ffprobe: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn assert_ffmpeg_decodes(ffmpeg: &Path, path: &str) {
    let out = Command::new(ffmpeg).args(["-v", "error", "-xerror", "-i", path, "-f", "null", "-"]).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
}

fn delta(before: filmcraft_export::HwEncodeStats) -> (u64, u64, u64) {
    let after = hw_encode_stats();
    (after.frames - before.frames, after.sessions - before.sessions, after.declined - before.declined)
}

/// Distinct luma codes of a decoded picture: a working encoder of the demo scene leaves
/// hundreds; a black or frozen picture leaves a handful.
fn luma_levels(frame: &filmcraft_frame::VideoFrame) -> usize {
    let mut seen = [false; 1024];
    let mut count = 0;
    match &frame.data {
        filmcraft_frame::PixelData::Yuv8 { planes, .. } => {
            for &v in planes[0].iter() {
                let i = (usize::from(v) << 2).min(1023);
                if !seen[i] {
                    seen[i] = true;
                    count += 1;
                }
            }
        }
        filmcraft_frame::PixelData::Yuv16 { planes, bits, .. } => {
            let shift = 10 - *bits;
            for &v in planes[0].iter() {
                let i = ((v >> shift) as usize).min(1023);
                if !seen[i] {
                    seen[i] = true;
                    count += 1;
                }
            }
        }
        _ => panic!("decoded YUV expected, got {}", frame.format_label()),
    }
    count
}

#[test]
fn hevc_exports_through_vaapi() {
    let _one = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    assert_eq!(
        filmcraft_export::available(Format::Hevc),
        nvenc_hevc_available() || hevc_available(),
        "the H.265 format exists where NVENC or VA-API encodes HEVC"
    );
    if nvenc_hevc_available() {
        eprintln!("SKIPPED: NVENC encodes HEVC here and is registered first (see nvenc_hevc_hdr_export)");
        return;
    }
    if !hevc_available() {
        eprintln!("SKIPPED: no VA-API HEVC encoder here");
        return;
    }
    let ffprobe = filmcraft_testkit::ffprobe_or_skip("vaapi hevc export");
    let ffmpeg = filmcraft_testkit::ffmpeg_or_skip("vaapi hevc export");
    let (p, seq, m) = project(ColorPipeline::REC709.working);
    let (_dir, path) = tmp("out-hevc.mp4");
    let s = ExportSettings {
        format: Format::Hevc,
        path: path.clone(),
        include_audio: false,
        bitrate_kbps: 10_000,
        bitrate_mode: export_bitrate_mode(Profile::HevcMain),
        ..Default::default()
    };
    let before = hw_encode_stats();
    let report = export(&p, seq, &s, &m, &Progress::default()).unwrap_or_else(|e| panic!("hevc export: {e}"));
    assert_eq!(report.frames, FRAMES as u64);
    assert_eq!(report.encoder.as_deref(), Some("VA-API"), "the VA-API encoder ran: {report:?}");
    assert_eq!(delta(before), (FRAMES as u64, 1, 0), "every picture through one VA-API session, nothing declined");
    let pictures = decode(&path);
    assert_eq!(pictures.len(), FRAMES as usize);
    assert!(pictures.iter().all(|f| luma_levels(f) > 64), "the demo scene encoded, not a blank picture");
    if let (Some(ffprobe), Some(ffmpeg)) = (&ffprobe, &ffmpeg) {
        let f = probe(ffprobe, &path);
        let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("?");
        assert_eq!((get("codec_name"), get("profile"), get("codec_tag_string"), get("pix_fmt")), ("hevc", "Main", "hvc1", "yuv420p"), "{f:?}");
        assert_eq!((get("width"), get("height"), get("nb_frames")), ("1280", "720", "24"), "{f:?}");
        assert_ffmpeg_decodes(ffmpeg, &path);
    }
}

#[test]
fn h264_exports_through_vaapi_when_hardware_is_asked() {
    let _one = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    if nvenc_available() {
        eprintln!("SKIPPED: NVENC encodes H.264 here and is registered first");
        return;
    }
    if !h264_available() {
        eprintln!("SKIPPED: no VA-API H.264 encoder here");
        return;
    }
    let ffprobe = filmcraft_testkit::ffprobe_or_skip("vaapi h264 export");
    let ffmpeg = filmcraft_testkit::ffmpeg_or_skip("vaapi h264 export");
    let (p, seq, m) = project(ColorPipeline::REC709.working);
    let (_dir, path) = tmp("out-h264.mp4");
    let s = ExportSettings {
        format: Format::H264,
        path: path.clone(),
        include_audio: false,
        bitrate_kbps: 10_000,
        bitrate_mode: export_bitrate_mode(Profile::H264High),
        hardware_encoding: HardwareEncoding::Auto,
        ..Default::default()
    };
    let before = hw_encode_stats();
    let report = export(&p, seq, &s, &m, &Progress::default()).unwrap_or_else(|e| panic!("h264 export: {e}"));
    assert_eq!(report.frames, FRAMES as u64);
    assert_eq!(report.encoder.as_deref(), Some("VA-API"), "the VA-API encoder ran: {report:?}");
    assert!(report.warnings.is_empty(), "no fallback warning: {:?}", report.warnings);
    assert_eq!(delta(before).0, FRAMES as u64, "every picture through the hardware encoder");
    let pictures = decode(&path);
    assert_eq!(pictures.len(), FRAMES as usize);
    assert!(pictures.iter().all(|f| luma_levels(f) > 64), "the demo scene encoded, not a blank picture");
    if let (Some(ffprobe), Some(ffmpeg)) = (&ffprobe, &ffmpeg) {
        let f = probe(ffprobe, &path);
        let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("?");
        assert_eq!((get("codec_name"), get("codec_tag_string"), get("pix_fmt")), ("h264", "avc1", "yuv420p"), "{f:?}");
        assert_eq!((get("width"), get("height"), get("nb_frames")), ("1280", "720", "24"), "{f:?}");
        assert_ffmpeg_decodes(ffmpeg, &path);
    }
}

#[test]
fn hdr_sequences_export_as_main_10_through_vaapi() {
    let _one = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    filmcraft_platform::register();
    assert_eq!(
        filmcraft_export::hdr_available(Format::Hevc),
        filmcraft_platform::nvenc::hevc_hdr_available() || hevc_hdr_available(),
        "HDR H.265 exists where NVENC or VA-API has a Main 10 encoder"
    );
    if nvenc_hevc_available() {
        eprintln!("SKIPPED: NVENC encodes HEVC here and is registered first (see nvenc_hevc_hdr_export)");
        return;
    }
    if !hevc_hdr_available() {
        eprintln!("SKIPPED: no VA-API HEVC Main 10 encoder here (hevc: {})", hevc_available());
        return;
    }
    let ffprobe = filmcraft_testkit::ffprobe_or_skip("vaapi hevc hdr export");
    let ffmpeg = filmcraft_testkit::ffmpeg_or_skip("vaapi hevc hdr export");
    let (p, seq, m) = project(WorkingSpace::Rec2100Pq);
    let (_dir, path) = tmp("out-hevc10.mp4");
    let s = ExportSettings {
        format: Format::Hevc,
        path: path.clone(),
        include_audio: false,
        bitrate_kbps: 10_000,
        bitrate_mode: export_bitrate_mode(Profile::HevcMain10),
        ..Default::default()
    };
    let before = hw_encode_stats();
    let report = export(&p, seq, &s, &m, &Progress::default()).unwrap_or_else(|e| panic!("hevc10 export: {e}"));
    assert_eq!(report.frames, FRAMES as u64);
    assert_eq!(report.encoder.as_deref(), Some("VA-API"), "the VA-API encoder ran: {report:?}");
    assert_eq!(delta(before), (FRAMES as u64, 1, 0));
    let pictures = decode(&path);
    assert_eq!(pictures.len(), FRAMES as usize);
    assert!(pictures.iter().all(|f| luma_levels(f) > 64), "the demo scene encoded, not a blank picture");
    if let (Some(ffprobe), Some(ffmpeg)) = (&ffprobe, &ffmpeg) {
        let f = probe(ffprobe, &path);
        let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("?");
        assert_eq!((get("codec_name"), get("profile"), get("codec_tag_string"), get("pix_fmt")), ("hevc", "Main 10", "hvc1", "yuv420p10le"), "{f:?}");
        assert_eq!((get("width"), get("height"), get("nb_frames")), ("1280", "720", "24"), "{f:?}");
        assert_ffmpeg_decodes(ffmpeg, &path);
    }
}

/// Colours, not just luma: solid red/green/blue/gray quadrants encoded straight through
/// `VaEncoder` as NV12 must decode (software) as those colours. This isolates the picture
/// write/encode path from the export pipeline's RGB conversion and chroma interleaving.
#[test]
fn colours_survive_vaapi_hevc_encoding() {
    let _one = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !hevc_available() {
        eprintln!("SKIPPED: no VA-API HEVC encoder here");
        return;
    }
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("vaapi hevc colours") else { return };
    use filmcraft_platform::vaapi::encode::{Config, Profile, RcMode, VaEncoder};
    fn quadrants(ffmpeg: &std::path::Path, w: u32, h: u32, rc: RcMode, qp: u32, bitrate_kbps: u32) -> [(u8, u8, u8); 4] {
        let yuv = |r: u8, g: u8, b: u8| -> (u8, u8, u8) {
            let (r, g, b) = (f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let code = |x: f32| x.round().clamp(0.0, 255.0) as u8;
            (code(16.0 + 219.0 * y), code(128.0 + 224.0 * (b - y) / 1.8556), code(128.0 + 224.0 * (r - y) / 1.5748))
        };
        let quads = [(255u8, 0u8, 0u8), (0, 255, 0), (0, 0, 255), (128, 128, 128)];
        let quad = |x: u32, y: u32| quads[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize];
        let mut luma = vec![0u8; (w * h) as usize];
        let mut chroma = vec![0u8; (w * (h / 2)) as usize];
        for y in 0..h {
            for x in 0..w {
                let (qr, qg, qb) = quad(x, y);
                let (yy, _, _) = yuv(qr, qg, qb);
                luma[(y * w + x) as usize] = yy;
            }
        }
        for cy in 0..h / 2 {
            for cx in 0..w / 2 {
                let (qr, qg, qb) = quad(2 * cx, 2 * cy);
                let (_, cb, cr) = yuv(qr, qg, qb);
                chroma[(cy * w + 2 * cx) as usize] = cb;
                chroma[(cy * w + 2 * cx + 1) as usize] = cr;
            }
        }
        let cfg = Config {
            width: w,
            height: h,
            fps_num: 24,
            fps_den: 1,
            bitrate_kbps,
            max_bitrate_kbps: bitrate_kbps * 3 / 2,
            rc,
            qp,
            profile: Profile::HevcMain,
            keyint: 48,
            pixel_aspect: None,
            level: None,
        };
        // No silent CQP substitution in VaEncoder::new: an Intel-only setup
        // refuses CBR/VBR with intel-cqp-required, so this colours check opts
        // into CQP explicitly.
        let mut enc = match VaEncoder::new(cfg.clone()) {
            Ok(enc) => enc,
            Err(why) if cfg.rc != RcMode::Cqp && why.contains("intel-cqp-required") => VaEncoder::new(Config { rc: RcMode::Cqp, ..cfg }).unwrap(),
            Err(why) => panic!("{why}"),
        };
        eprintln!("vendor: {}", enc.vendor());
        let (packet, key) = enc.encode_biplanar(&luma, w as usize, &chroma, w as usize, 1).unwrap();
        assert!(key && !packet.is_empty(), "an IDR packet");
        // The repaired parameter sets (Intel's SPS needs its extension-flag bit restored before
        // strict decoders accept it; see nvenc::hevc).
        let config = enc.hevc_config().expect("hevc config after an IDR");
        let mut annexb = Vec::new();
        for nal in config.vps().iter().copied().chain(config.sps()).chain(config.pps()) {
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(nal);
        }
        let mut rest = &packet[..];
        while rest.len() >= 4 {
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(&rest[4..4 + n]);
            rest = &rest[4 + n..];
        }
        let (_h265_dir, h265) = tmp(&format!("colours-{w}x{h}-{rc:?}.h265"));
        std::fs::write(&h265, &annexb).unwrap();
        let (_raw_dir, raw) = tmp(&format!("colours-{w}x{h}-{rc:?}.rgb"));
        let out = Command::new(ffmpeg).args(["-v", "error", "-i", &h265, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", &raw]).output().unwrap();
        assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
        let rgb = std::fs::read(&raw).unwrap();
        assert_eq!(rgb.len(), (w * h * 3) as usize);
        let px = |x: u32, y: u32| {
            let i = ((y * w + x) * 3) as usize;
            (rgb[i], rgb[i + 1], rgb[i + 2])
        };
        [px(w / 4, h / 4), px(3 * w / 4, h / 4), px(w / 4, 3 * h / 4), px(3 * w / 4, 3 * h / 4)]
    }
    for (w, h, rc, qp, kbps) in [
        (640, 360, RcMode::Cqp, 18, 8000),
        (640, 360, RcMode::Vbr, 23, 8000),
        (1920, 1080, RcMode::Cqp, 18, 40000),
        (1920, 1080, RcMode::Vbr, 23, 40000),
        (1920, 1080, RcMode::Cbr, 23, 40000),
    ] {
        let [r, g, b, gray] = quadrants(&ffmpeg, w, h, rc, qp, kbps);
        eprintln!("{w}x{h} {rc:?} qp{qp}: red={r:?} green={g:?} blue={b:?} gray={gray:?}");
        assert!(r.0 > 120 && u16::from(r.0) > u16::from(r.1) + 40 && u16::from(r.0) > u16::from(r.2) + 40, "red quadrant decoded as {r:?}");
        assert!(g.1 > 120 && u16::from(g.1) > u16::from(g.0) + 40 && u16::from(g.1) > u16::from(g.2) + 40, "green quadrant decoded as {g:?}");
        assert!(b.2 > 120 && u16::from(b.2) > u16::from(b.0) + 40 && u16::from(b.2) > u16::from(b.1) + 40, "blue quadrant decoded as {b:?}");
        assert!(gray.0.abs_diff(gray.1) < 25 && gray.1.abs_diff(gray.2) < 25, "gray quadrant decoded as {gray:?}");
    }
}

// Same quadrant pictures fed as packed RGBA (the driver converts to NV12 in `vaPutImage`,
// as the export does): the colours must survive the hardware conversion just as exactly.
#[test]
fn colours_survive_vaapi_rgba_pictures() {
    let _one = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !hevc_available() {
        eprintln!("SKIPPED: no VA-API HEVC encoder here");
        return;
    }
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("vaapi rgba colours") else { return };
    use filmcraft_platform::vaapi::encode::{Config, Profile, RcMode, VaEncoder};
    fn rgba_quadrants(ffmpeg: &std::path::Path, w: u32, h: u32, rc: RcMode, qp: u32, bitrate_kbps: u32) -> [(u8, u8, u8); 4] {
        let quads = [(255u8, 0u8, 0u8), (0, 255, 0), (0, 0, 255), (128, 128, 128)];
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = quads[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize];
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        let cfg = Config {
            width: w,
            height: h,
            fps_num: 24,
            fps_den: 1,
            bitrate_kbps,
            max_bitrate_kbps: bitrate_kbps * 3 / 2,
            rc,
            qp,
            profile: Profile::HevcMain,
            keyint: 48,
            pixel_aspect: None,
            level: None,
        };
        // No silent CQP substitution in VaEncoder::new: an Intel-only setup
        // refuses CBR/VBR with intel-cqp-required, so this colours check opts
        // into CQP explicitly.
        let mut enc = match VaEncoder::new(cfg.clone()) {
            Ok(enc) => enc,
            Err(why) if cfg.rc != RcMode::Cqp && why.contains("intel-cqp-required") => VaEncoder::new(Config { rc: RcMode::Cqp, ..cfg }).unwrap(),
            Err(why) => panic!("{why}"),
        };
        eprintln!("vendor: {}", enc.vendor());
        let (packet, key) = enc.encode_rgba(&rgba, (w * 4) as usize).unwrap();
        assert!(key && !packet.is_empty(), "an IDR packet");
        let config = enc.hevc_config().expect("hevc config after an IDR");
        let mut annexb = Vec::new();
        for nal in config.vps().iter().copied().chain(config.sps()).chain(config.pps()) {
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(nal);
        }
        let mut rest = &packet[..];
        while rest.len() >= 4 {
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(&rest[4..4 + n]);
            rest = &rest[4 + n..];
        }
        let (_h265_dir, h265) = tmp(&format!("rgba-colours-{w}x{h}-{rc:?}.h265"));
        std::fs::write(&h265, &annexb).unwrap();
        let (_raw_dir, raw) = tmp(&format!("rgba-colours-{w}x{h}-{rc:?}.rgb"));
        let out = Command::new(ffmpeg).args(["-v", "error", "-i", &h265, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", &raw]).output().unwrap();
        assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
        let rgb = std::fs::read(&raw).unwrap();
        assert_eq!(rgb.len(), (w * h * 3) as usize);
        let px = |x: u32, y: u32| {
            let i = ((y * w + x) * 3) as usize;
            (rgb[i], rgb[i + 1], rgb[i + 2])
        };
        [px(w / 4, h / 4), px(3 * w / 4, h / 4), px(w / 4, 3 * h / 4), px(3 * w / 4, 3 * h / 4)]
    }
    for (w, h, rc, qp, kbps) in [(640, 360, RcMode::Cqp, 18, 8000), (640, 360, RcMode::Vbr, 23, 8000), (1920, 1080, RcMode::Cqp, 18, 40000)] {
        let [r, g, b, gray] = rgba_quadrants(&ffmpeg, w, h, rc, qp, kbps);
        eprintln!("rgba {w}x{h} {rc:?} qp{qp}: red={r:?} green={g:?} blue={b:?} gray={gray:?}");
        assert!(r.0 > 120 && u16::from(r.0) > u16::from(r.1) + 40 && u16::from(r.0) > u16::from(r.2) + 40, "red quadrant decoded as {r:?}");
        assert!(g.1 > 120 && u16::from(g.1) > u16::from(g.0) + 40 && u16::from(g.1) > u16::from(g.2) + 40, "green quadrant decoded as {g:?}");
        assert!(b.2 > 120 && u16::from(b.2) > u16::from(b.0) + 40 && u16::from(b.2) > u16::from(b.1) + 40, "blue quadrant decoded as {b:?}");
        assert!(gray.0.abs_diff(gray.1) < 25 && gray.1.abs_diff(gray.2) < 25, "gray quadrant decoded as {gray:?}");
    }
}
