//! M6.5 export settings: image sequences, audio-only formats, frame size / rate / scaling,
//! loudness normalization, two-pass and CBR H.264, the video limiter, overlays, metadata and the
//! QuickTime multiplexer. ffprobe / ffmpeg are used only as external test oracles.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{FrameRequest, Generator, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_time::TICKS_PER_SECOND;

use super::*;

/// A scratch directory under the workspace `target/`, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = filmcraft_testkit::fixtures::workspace_root().join("target").join("export-tests").join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A `w`×`h` 24 fps sequence: a colour matte (1 s) and optionally a 440 Hz tone at `tone_db`.
fn matte(color: [f32; 4], w: u32, h: u32, tone_db: Option<f32>) -> (Arc<Project>, ItemId, SourceMap) {
    let mut p = Project::new("m");
    let r = FrameRate::FPS_24;
    let dur = Tick(2 * TICKS_PER_SECOND);
    let mut m = SourceMap::default();
    let mut add = |p: &mut Project, g: GeneratorSource| {
        let info = g.info().clone();
        let id = p.add_item(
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
        m.0.insert(id, Arc::new(g) as Arc<dyn MediaSource>);
        id
    };
    let v = add(&mut p, GeneratorSource::new(Generator::ColorMatte { color }, w, h, r, dur));
    let a = tone_db.map(|db| add(&mut p, GeneratorSource::new(Generator::Tone { hz: 440.0, db }, w, h, r, dur)));
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: r, ..Default::default() }, 1, 1, None);
    let vi = p.make_track_item(v, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(vi);
    if let Some(a) = a {
        let ai = p.make_track_item(a, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(ai);
    }
    (Arc::new(p), seq, m)
}

fn ffprobe_json(args: &[&str], path: &str) -> Option<serde_json::Value> {
    let ffprobe = filmcraft_testkit::ffprobe_or_skip("export settings")?;
    let mut a = vec!["-v", "error", "-of", "json"];
    a.extend_from_slice(args);
    a.push(path);
    let out = std::process::Command::new(ffprobe).args(&a).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

/// Walk top-level boxes, including the extended-size `mdat`; never match codec payload bytes.
fn top_level_boxes(bytes: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut boxes = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let header = &bytes[offset..offset + 8];
        let size = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (size, header_len) = match size {
            0 => (bytes.len() - offset, 8),
            1 => (usize::try_from(u64::from_be_bytes(bytes[offset + 8..offset + 16].try_into().unwrap())).unwrap(), 16),
            n => (n as usize, 8),
        };
        assert!(size >= header_len && size <= bytes.len() - offset);
        boxes.push((header[4..8].try_into().unwrap(), offset, offset + size));
        offset += size;
    }
    boxes
}

/// #3459: MP4 uploads need `moov` before `mdat`, on disk and in browser downloads alike.
#[test]
fn mp4_faststart_preserves_video_and_audio_for_every_output() {
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("mp4-faststart");
    for multiplexer in [Multiplexer::Mp4, Multiplexer::Mov] {
        for mode in ["disk", "reserved", "memory"] {
            let ext = if multiplexer == Multiplexer::Mp4 { "mp4" } else { "mov" };
            let path = dir.path(&format!("{mode}.{ext}"));
            let captured = Arc::new(Mutex::new(Vec::new()));
            let mut settings = ExportSettings {
                format: Format::H264,
                multiplexer,
                path: path.clone(),
                range: Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(6))),
                hardware_encoding: HardwareEncoding::Off,
                gpu_rendering: GpuRendering::Off,
                audio: AudioSettings { codec: AudioCodec::Aac, ..Default::default() },
                ..Default::default()
            };
            if mode == "reserved" {
                settings.output_file = Some(Arc::new(std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap()));
            } else if mode == "memory" {
                let captured = captured.clone();
                settings.sink = Some(OutputSink(Arc::new(move |_, bytes| {
                    *captured.lock().unwrap() = bytes;
                    Ok(())
                })));
            }
            let report = export(&p, seq, &settings, &m, &Progress::default()).unwrap();
            let bytes = if mode == "memory" {
                assert!(!Path::new(&path).exists(), "a download must not create a disk file");
                std::mem::take(&mut *captured.lock().unwrap())
            } else {
                std::fs::read(&path).unwrap()
            };
            assert_eq!(report.frames, 6);
            assert_eq!(report.bytes, bytes.len() as u64);
            let boxes = top_level_boxes(&bytes);
            assert_eq!(boxes[0].0, *b"ftyp");
            let moov = boxes.iter().find(|b| b.0 == *b"moov").unwrap();
            let mdat = boxes.iter().find(|b| b.0 == *b"mdat").unwrap();
            assert_eq!(moov.1 < mdat.1, multiplexer == Multiplexer::Mp4, "{mode}.{ext}");
            let file = filmcraft_isobmff::open(bytes.as_slice()).unwrap();
            assert_eq!(file.tracks.len(), 2);
            let video = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
            assert_eq!(file.tracks[video].samples.len(), 6);
            for (track, t) in file.tracks.iter().enumerate() {
                for (index, sample) in t.samples.iter().enumerate() {
                    assert!(sample.offset >= mdat.1 as u64 + 8);
                    assert!(sample.offset + u64::from(sample.size) <= mdat.2 as u64);
                    assert_eq!(file.read_sample(bytes.as_slice(), track, index).unwrap().len(), sample.size as usize);
                }
            }
            let src = filmcraft_codecs::open_bytes(&path, bytes.into()).unwrap();
            for frame in [0, 3, 5] {
                let rgba = src.video_frame(FrameRequest::full(FrameRate::FPS_24.tick_of(frame))).unwrap().to_rgba8();
                assert!(rgba[0] > 230 && rgba[1] < 30 && rgba[2] < 30, "{mode}.{ext}: frame {frame}");
            }
            let audio = src.audio(0, 12_000, 48_000).unwrap();
            assert_eq!(audio.channels.len(), 2);
            assert!(audio.channels.iter().all(|c| c.len() == 12_000 && c.iter().any(|v| v.abs() > 0.1)), "{mode}.{ext}: audible tone");
            // A -6 dB sine has RMS near 0.35; allow for AAC loss and boundary transients.
            let level = rms(&audio.channels);
            assert!((0.2..0.5).contains(&level), "{mode}.{ext}: decoded tone RMS {level}");
        }
    }
}

#[test]
fn mp4_faststart_reports_unreadable_reserved_output() {
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], 64, 36, None);
    let dir = Scratch::new("mp4-faststart-write-only");
    let path = dir.path("write-only.mp4");
    let settings = ExportSettings {
        format: Format::H264,
        path: path.clone(),
        include_audio: false,
        range: Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(1))),
        output_file: Some(Arc::new(std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap())),
        ..Default::default()
    };
    let progress = Progress::default();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| export(&p, seq, &settings, &m, &progress)));
    assert!(matches!(result.unwrap(), Err(ExportError::Io(_))));
    assert!(!progress.finished.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn image_sequences_are_numbered_like_premiere() {
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], 320, 180, None);
    for (fmt, ext) in [(Format::PngSequence, "png"), (Format::TiffSequence, "tif"), (Format::BmpSequence, "bmp")] {
        let dir = Scratch::new(&format!("seq-{ext}"));
        let mut s = ExportSettings { format: fmt, path: dir.path(&format!("Shot 01.{ext}")), scale: 0.5, ..Default::default() };
        s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(12)));
        let prog = Progress::default();
        let r = export(&p, seq, &s, &m, &prog).unwrap();
        assert_eq!(r.frames, 12);
        assert_eq!(prog.done.load(Ordering::Relaxed), 12);
        let want: Vec<String> = (0..12).map(|i| format!("Shot 01{i:03}.{ext}")).collect();
        assert_eq!(files_in(&dir.0), want, "{fmt:?}");
        let img = image::open(dir.0.join(&want[5])).unwrap().to_rgb8();
        assert_eq!((img.width(), img.height()), (160, 90));
        let px = img.get_pixel(80, 45).0;
        assert!(px[0] > 240 && px[1] < 15, "{fmt:?} {px:?}");
    }
}

/// JPEG, Targa and DPX sequences (#779): numbered like the others, JPEG at the export quality,
/// Targa with alpha when asked; every still decoded by ffmpeg (external test oracle).
#[test]
fn jpeg_targa_and_dpx_sequences() {
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 0.5], 64, 36, None);
    let mut jpeg_sizes = Vec::new();
    for (fmt, ext, alpha, quality) in [
        (Format::JpegSequence, "jpg", false, 95),
        (Format::JpegSequence, "jpg", false, 20),
        (Format::TgaSequence, "tga", false, 90),
        (Format::TgaSequence, "tga", true, 90),
        (Format::DpxSequence, "dpx", false, 90),
    ] {
        let dir = Scratch::new(&format!("seq3-{ext}-{alpha}-{quality}"));
        let mut s = ExportSettings { format: fmt, path: dir.path(&format!("Shot.{ext}")), alpha, quality, ..Default::default() };
        s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(3)));
        assert_eq!(Format::from_name(fmt.id()), Some(fmt));
        assert!(fmt.is_image_sequence() && s.is_image_sequence() && !s.has_audio());
        let r = export(&p, seq, &s, &m, &Progress::default()).unwrap();
        assert_eq!(r.frames, 3);
        let want: Vec<String> = (0..3).map(|i| format!("Shot{i:03}.{ext}")).collect();
        assert_eq!(files_in(&dir.0), want, "{fmt:?}");
        let first = dir.0.join(&want[0]);
        let bytes = std::fs::read(&first).unwrap();
        match fmt {
            Format::JpegSequence => {
                let px = image::load_from_memory(&bytes).unwrap().to_rgb8().get_pixel(32, 18).0;
                assert!(px[2] > 100 && px[0] < 20, "{px:?}");
                jpeg_sizes.push(bytes.len());
            }
            Format::DpxSequence => assert_eq!(bytes.len(), 2048 + 64 * 36 * 4),
            _ => assert_eq!(bytes.len(), 18 + 64 * 36 * if alpha { 4 } else { 3 } + 26),
        }
        let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("jpeg / targa / dpx sequences") else { continue };
        let first = first.to_string_lossy().to_string();
        let out = std::process::Command::new(ffmpeg).args(["-v", "error", "-i", &first, "-f", "rawvideo", "-pix_fmt", "rgba", "-"]).output().unwrap();
        assert!(out.status.success(), "{first}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout.len(), 64 * 36 * 4, "{first}");
        let at = (18 * 64 + 32) * 4;
        let px = &out.stdout[at..at + 4];
        if alpha {
            assert!((100..=160).contains(&px[3]) && px[2] > 200 && px[0] < 15, "{first} straight alpha: {px:?}");
        } else {
            assert!(px[3] == 255 && px[2] > 100 && px[2] < 240 && px[0] < 20, "{first} flattened over black: {px:?}");
        }
        // the top-left pixel is the top row (Targa is stored bottom-up), and all of it is blue
        assert!(out.stdout.as_chunks::<4>().0.iter().all(|p| p[2] > 100 && p[0] < 20), "{first}");
        // FilmCraft's own import (craft-dpx, and the Targa reader) reads the frame as ffmpeg does
        if matches!(fmt, Format::TgaSequence | Format::DpxSequence) {
            let ours = filmcraft_media::still::decode_raster(&first, &bytes).unwrap();
            assert_eq!((ours.width, ours.height), (64, 36), "{first}");
            assert_eq!(ours.rgba.len(), out.stdout.len(), "{first}: import and ffmpeg frame sizes differ");
            let worst = ours.rgba.iter().zip(&out.stdout).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            assert!(worst <= 1, "{first}: import differs from ffmpeg by {worst}");
        }
    }
    assert!(jpeg_sizes[0] > jpeg_sizes[1], "quality 95 must be larger than quality 20: {jpeg_sizes:?}");
}

/// OpenEXR sequences (#806): numbered like the others, half-float linear light, RGBA with
/// premultiplied alpha when asked; ffprobe / ffmpeg (external test oracles) read every still.
#[test]
fn openexr_sequences() {
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 0.5], 64, 36, None);
    for alpha in [false, true] {
        let dir = Scratch::new(&format!("seq-exr-{alpha}"));
        let mut s = ExportSettings { format: Format::ExrSequence, path: dir.path("Shot.exr"), alpha, ..Default::default() };
        s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(3)));
        assert_eq!(Format::from_name("OpenEXR"), Some(Format::ExrSequence));
        assert!(s.is_image_sequence() && s.supports_alpha() && s.keeps_alpha() == alpha && !s.has_audio());
        let r = export(&p, seq, &s, &m, &Progress::default()).unwrap();
        assert_eq!(r.frames, 3);
        let want: Vec<String> = (0..3).map(|i| format!("Shot{i:03}.exr")).collect();
        assert_eq!(files_in(&dir.0), want);
        let first = dir.0.join(&want[0]);
        let bytes = std::fs::read(&first).unwrap();
        assert_eq!(&bytes[..4], &[0x76, 0x2F, 0x31, 0x01]);
        let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("OpenEXR sequences") else { continue };
        let out = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&first)
            .args(["-f", "rawvideo", "-pix_fmt", "gbrapf32le", "-"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let n = 64 * 36;
        assert_eq!(out.stdout.len(), n * 16);
        let plane = |p: usize| -> Vec<f32> { out.stdout[p * n * 4..(p + 1) * n * 4].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect() };
        let (g, b, r, a) = (plane(0), plane(1), plane(2), plane(3));
        for i in 0..n {
            assert!(g[i].abs() < 1e-3 && r[i].abs() < 1e-3, "pixel {i}: no red or green");
            if alpha {
                // pure blue (linear 1.0) at 50 % opacity, premultiplied
                assert!((a[i] - 0.5).abs() < 0.01 && (b[i] - a[i]).abs() < 2e-3, "pixel {i}: {} / {}", b[i], a[i]);
            } else {
                // flattened over black, then linearised: well below the encoded half level
                assert!(a[i] == 1.0 && b[i] > 0.1 && b[i] < 0.5, "pixel {i}: {} / {}", b[i], a[i]);
            }
        }
    }
}

/// Compressed OpenEXR sequences (#874): the export setting reaches every still, which shrinks
/// and (ffmpeg as the external oracle) decodes to the same pixels as the uncompressed file.
#[test]
fn openexr_sequences_compress() {
    let (p, seq, m) = matte([0.2, 0.6, 1.0, 0.5], 64, 36, None);
    let mut files = Vec::new();
    for c in ExrCompression::ALL {
        let dir = Scratch::new(&format!("seq-exr-{c:?}"));
        let mut s = ExportSettings { format: Format::ExrSequence, path: dir.path("c.exr"), alpha: true, exr_compression: c, ..Default::default() };
        s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(1)));
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let path = dir.0.join("c000.exr");
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(24).position(|w| w == b"compression\0compression\0").unwrap() + 28;
        assert_eq!(bytes[at], [0, 1, 2, 3][files.len()], "{c:?}");
        files.push((c, path, bytes.len(), dir));
    }
    let plain = files[0].2;
    for (c, _, len, _) in &files[1..] {
        assert!(*len < plain / 2, "{c:?}: {len} bytes vs {plain} uncompressed");
    }
    let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("compressed OpenEXR sequences") else { return };
    let decode = |path: &Path| {
        let out =
            std::process::Command::new(&ffmpeg).args(["-v", "error", "-i"]).arg(path).args(["-f", "rawvideo", "-pix_fmt", "gbrapf32le", "-"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    };
    let want = decode(&files[0].1);
    assert_eq!(want.len(), 64 * 36 * 16);
    for (c, path, _, _) in &files[1..] {
        assert!(decode(path) == want, "{c:?} decodes differently");
    }
}

/// `alpha` keeps straight alpha in PNG and TIFF sequences; off (the default) flattens over black (#160)
/// and writes RGB files without an alpha channel (#1863).
#[test]
fn image_sequences_keep_alpha_when_asked() {
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 0.5], 64, 36, None);
    for (fmt, ext) in [(Format::PngSequence, "png"), (Format::TiffSequence, "tif")] {
        for alpha in [false, true] {
            let dir = Scratch::new(&format!("alpha-{ext}-{alpha}"));
            let mut s = ExportSettings { format: fmt, path: dir.path(&format!("a.{ext}")), alpha, ..Default::default() };
            s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(2)));
            export(&p, seq, &s, &m, &Progress::default()).unwrap();
            let file = dir.0.join(format!("a000.{ext}"));
            if fmt == Format::PngSequence {
                let colour_type = std::fs::read(&file).unwrap()[25];
                assert_eq!(colour_type, if alpha { 6 } else { 2 }, "PNG colour type, alpha={alpha}");
            }
            let img = image::open(&file).unwrap();
            let px = img.to_rgba8().get_pixel(32, 18).0;
            assert_eq!(img.color().has_alpha(), alpha, "{fmt:?} alpha channel written, alpha={alpha}");
            if alpha {
                assert!((100..=160).contains(&px[3]) && px[2] > 200 && px[0] < 15, "{fmt:?} straight alpha: {px:?}");
            } else {
                assert!(px[3] == 255 && px[2] > 100 && px[2] < 240 && px[0] < 15, "{fmt:?} flattened over black: {px:?}");
            }
        }
    }
    // the PNG size estimate counts the channels actually written, as TIFF's does
    let rate = FrameRate::FPS_24;
    let png = |alpha| ExportSettings { format: Format::PngSequence, alpha, ..Default::default() }.estimate_bytes(320, 180, rate, 48_000, rate.tick_of(1));
    assert_eq!(png(false) * 4, png(true) * 3, "PNG estimate: {} RGB vs {} RGBA", png(false), png(true));
}

/// Four blue stripes with alpha 0, 127, 128 and 255. Reverse them on frame two, then
/// clear the whole picture: a decoder must not retain opaque pixels from earlier frames.
struct GifAlphaSource(filmcraft_media::SharedSource);

impl MediaSource for GifAlphaSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }

    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        let frame = FrameRate::FPS_24.frame_at(req.time);
        let mut rgba = Vec::with_capacity(64 * 36 * 4);
        for _ in 0..36 {
            for x in 0..64 {
                let stripe = if frame == 1 { 3 - x / 16 } else { x / 16 };
                let alpha = if frame >= 2 { 0 } else { [0, 127, 128, 255][stripe] };
                rgba.extend_from_slice(&[0, 0, 255, alpha]);
            }
        }
        Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(64, 36, rgba)))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
}

#[test]
fn gif_alpha_threshold_and_disposal_roundtrip() {
    use image::AnimationDecoder;
    let (p, seq, mut sources) = matte([0.0, 0.0, 1.0, 1.0], 64, 36, None);
    for source in sources.0.values_mut() {
        *source = Arc::new(GifAlphaSource(source.clone()));
    }
    for alpha in [false, true] {
        let dir = Scratch::new(&format!("gif-alpha-{alpha}"));
        let settings = ExportSettings {
            format: Format::Gif,
            path: dir.path("alpha.gif"),
            alpha,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(3))),
            ..Default::default()
        };
        let result = export(&p, seq, &settings, &sources, &Progress::default()).unwrap();
        assert_eq!(result.frames, 3);
        let bytes = std::fs::read(&settings.path).unwrap();
        let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).unwrap();
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), 3);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame.buffer().dimensions(), (64, 36));
            assert_eq!(frame.delay().numer_denom_ms(), (u32::from(gif_delay_cs(FrameRate::FPS_24, i as i64)) * 10, 1));
            for stripe in 0..4 {
                let source_alpha = if i == 2 { 0 } else { [0, 127, 128, 255][if i == 1 { 3 - stripe } else { stripe }] };
                let px = frame.buffer().get_pixel(stripe as u32 * 16 + 8, 18).0;
                let expected_alpha = if alpha && source_alpha < 128 { 0 } else { 255 };
                assert_eq!(px[3], expected_alpha, "alpha={alpha}, frame={i}, stripe={stripe}: {px:?}");
                if expected_alpha != 0 {
                    assert!(px[0] < 15 && px[1] < 15, "blue: {px:?}");
                    if source_alpha == 0 {
                        assert!(px[2] < 15, "flattened transparent pixel: {px:?}");
                    } else if alpha || source_alpha == 255 {
                        assert!(px[2] > 240, "straight blue survives palette quantization: {px:?}");
                    } else {
                        assert!((100..240).contains(&px[2]), "partial alpha flattened over black: {px:?}");
                    }
                }
            }
        }
        if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("GIF transparency") {
            let decoded = std::process::Command::new(ffmpeg)
                .args(["-v", "error", "-i", &settings.path, "-frames:v", "3", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
                .output()
                .unwrap();
            assert!(decoded.status.success(), "{}", String::from_utf8_lossy(&decoded.stderr));
            assert_eq!(decoded.stdout.len(), 3 * 64 * 36 * 4);
            for (actual, expected) in decoded.stdout.as_chunks::<{ 64 * 36 * 4 }>().0.iter().zip(&frames) {
                for (actual, expected) in actual.as_chunks::<4>().0.iter().zip(expected.buffer().pixels()) {
                    assert_eq!(actual[3], expected.0[3], "ffmpeg alpha, alpha={alpha}");
                    if actual[3] == 255 {
                        assert_eq!(*actual, expected.0, "ffmpeg opaque color, alpha={alpha}");
                    }
                }
            }
        }
    }
}

/// A full grayscale ramp, repeated four times, with one transparent pixel surrounded by
/// opaque black / near-black pixels. Moving the hole also exercises animated frame disposal.
struct GifPaletteSource(filmcraft_media::SharedSource);

impl MediaSource for GifPaletteSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }

    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        let second = FrameRate::FPS_24.frame_at(req.time) != 0;
        let hole = if second { (17, 17) } else { (16, 16) };
        let mut rgba = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32 {
            for x in 0..32 {
                let shade = ((y * 32 + x) % 256) as u8;
                let shade = if second { 255 - shade } else { shade };
                let px = if (x, y) == hole {
                    [0, 0, 0, 0]
                } else if (x, y) == (hole.0 - 1, hole.1) || (x, y) == (hole.0 + 1, hole.1) {
                    [0, 0, 0, 255]
                } else if (x, y) == (hole.0, hole.1 - 1) || (x, y) == (hole.0, hole.1 + 1) {
                    [1, 2, 3, 255]
                } else {
                    [shade, shade, shade, 255]
                };
                rgba.extend_from_slice(&px);
            }
        }
        Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(32, 32, rgba)))
    }

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
}

#[test]
fn gif_palette_quantization_preserves_isolated_transparency_and_dark_pixels() {
    use image::AnimationDecoder;
    let (p, seq, mut sources) = matte([0.0, 0.0, 0.0, 1.0], 32, 32, None);
    for source in sources.0.values_mut() {
        *source = Arc::new(GifPaletteSource(source.clone()));
    }
    let dir = Scratch::new("gif-palette-alpha");
    let settings = ExportSettings {
        format: Format::Gif,
        path: dir.path("palette.gif"),
        alpha: true,
        range: Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(2))),
        ..Default::default()
    };
    // Count the actual rendered colors after binary-alpha conversion, not just source colors:
    // exceeding GIF's 256-entry palette must survive the render pipeline on both frames.
    let pipe = pipeline::Pipeline::new(p.clone(), seq, &settings, false).unwrap();
    let expected: Vec<Vec<[u8; 4]>> = (0..2)
        .map(|i| {
            let rgba = pipe.frame(i, &sources).0;
            let pixels: Vec<_> = rgba.as_chunks::<4>().0.iter().map(|&[r, g, b, a]| if a < 128 { [0; 4] } else { [r, g, b, 255] }).collect();
            let colors: std::collections::HashSet<_> = pixels.iter().copied().collect();
            assert!(colors.len() >= 257, "frame {i}: only {} post-conversion colors", colors.len());
            assert_eq!(pixels.iter().filter(|p| p[3] == 0).count(), 1, "frame {i}: an isolated transparent pixel");
            assert!(colors.contains(&[0, 0, 0, 255]), "frame {i}: opaque black");
            assert!(colors.contains(&[1, 2, 3, 255]), "frame {i}: opaque near-black");
            pixels
        })
        .collect();
    assert_eq!(export(&p, seq, &settings, &sources, &Progress::default()).unwrap().frames, 2);
    let bytes = std::fs::read(&settings.path).unwrap();
    let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).unwrap().into_frames().collect_frames().unwrap();
    assert_eq!(frames.len(), 2);
    for (i, (frame, expected)) in frames.iter().zip(&expected).enumerate() {
        assert_eq!(frame.buffer().dimensions(), (32, 32));
        for (at, (actual, expected)) in frame.buffer().pixels().zip(expected).enumerate() {
            assert_eq!(actual[3], expected[3], "frame {i}, pixel {at}: alpha must be exact, including opaque dark pixels");
            if expected[3] == 255 {
                // Palette reduction is lossy. For this grayscale ramp, allow at most 16/255
                // error per RGB channel (about 6% of the range), never any loss of opacity.
                for channel in 0..3 {
                    assert!(actual[channel].abs_diff(expected[channel]) <= 16, "frame {i}, pixel {at}: {:?} vs {expected:?}", actual.0);
                }
            }
        }
    }
}

/// Thumbnails (`encode_png`) and an 8-bit PNG Export Frame keep the alpha they are given: only the
/// sequence's `alpha` switch drops it (#1863).
#[test]
fn png_stills_keep_their_alpha_channel() {
    let half = filmcraft_render::Image::filled(4, 2, [0.0, 0.0, 0.5, 0.5]);
    let thumb = encode_png(half.to_rgba8(), 4, 2).unwrap();
    assert_eq!(thumb[25], 6, "encode_png colour type");
    let frame = still::encode(&half, still::StillFormat::Png, 8).unwrap();
    assert_eq!(frame[25], 6, "Export Frame PNG colour type");
}

/// The shared 8-bit writer must produce the same RGB/RGBA still bytes as the prior encoder.
#[test]
fn png_still_refactor_preserves_legacy_bytes_and_samples() {
    let (w, h) = (127, 91);
    let mut state = 1u32;
    let rgba: Vec<u8> = (0..w * h * 4)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    let rgb: Vec<_> = rgba.as_chunks::<4>().0.iter().flat_map(|pixel| pixel[..3].iter().copied()).collect();
    for (alpha, samples, color) in [(false, &rgb, image::ExtendedColorType::Rgb8), (true, &rgba, image::ExtendedColorType::Rgba8)] {
        let mut previous = Vec::new();
        image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut previous), samples, w, h, color).unwrap();
        let encoded = encode_still(Format::PngSequence, rgba.clone(), w, h, alpha).unwrap();
        assert_eq!(encoded, previous, "byte parity for {color:?}");
        let decoded = image::load_from_memory_with_format(&encoded, image::ImageFormat::Png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (w, h));
        assert_eq!(decoded.as_bytes(), samples.as_slice());
    }
}

#[test]
fn wav_and_aiff_audio_only() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("audio");
    // WAV, 24-bit mono at 44.1 kHz
    let wav = dir.path("a.wav");
    let mut s = ExportSettings { format: Format::Wav, path: wav.clone(), ..Default::default() };
    s.audio = AudioSettings { sample_rate: Some(44_100), channels: 1, bits: 24, ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 2)));
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let b = std::fs::read(&wav).unwrap();
    assert_eq!(u16::from_le_bytes([b[22], b[23]]), 1, "mono");
    assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 44_100);
    assert_eq!(u16::from_le_bytes([b[34], b[35]]), 24);
    assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 22_050 * 3, "0.5 s of 24-bit mono");
    // AIFF, 16-bit stereo at the sequence rate
    let aif = dir.path("a.aif");
    let mut s = ExportSettings { format: Format::Aiff, path: aif.clone(), ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 2)));
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let b = std::fs::read(&aif).unwrap();
    assert_eq!(&b[..4], b"FORM");
    assert_eq!(&b[8..12], b"AIFF");
    assert_eq!(u16::from_be_bytes([b[20], b[21]]), 2);
    assert_eq!(u32::from_be_bytes(b[22..26].try_into().unwrap()), 24_000);
    if let Some(j) = ffprobe_json(&["-show_streams"], &aif) {
        let st = &j["streams"][0];
        assert_eq!(st["codec_name"], "pcm_s16be");
        assert_eq!(st["sample_rate"], "48000");
        assert_eq!(st["channels"], 2);
    }
    if let Some(j) = ffprobe_json(&["-show_streams"], &wav) {
        assert_eq!(j["streams"][0]["codec_name"], "pcm_s24le");
    }
}

/// Root-mean-square level of decoded planar audio.
fn rms(planes: &[Vec<f32>]) -> f32 {
    let n = planes.iter().map(Vec::len).sum::<usize>().max(1);
    (planes.iter().flatten().map(|s| s * s).sum::<f32>() / n as f32).sqrt()
}

#[test]
fn aac_audio_writes_m4a_and_adts() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("aac-audio");
    let range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)));
    let m4a = dir.path("a.m4a");
    write_and_check_m4a_aac(&p, seq, &m, &m4a, range);

    let adts = dir.path("a.aac");
    write_and_check_adts_aac(&p, seq, &m, &adts, range);
    if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("AAC Audio decode") {
        for path in [&m4a, &adts] {
            let out = std::process::Command::new(&ffmpeg).args(["-v", "error", "-xerror", "-i", path, "-f", "null", "-"]).output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{path}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
}

fn write_and_check_m4a_aac(p: &Arc<Project>, seq: ItemId, sources: &SourceMap, path: &str, range: Option<TimeRange>) {
    let settings = ExportSettings { format: Format::Aac, path: path.to_owned(), range, ..Default::default() };
    assert!(!settings.has_video());
    assert_eq!(settings.audio_codec(), AudioCodec::Aac);
    assert_eq!(settings.extension(), "m4a");
    let report = export(p, seq, &settings, sources, &Progress::default()).unwrap();
    assert_eq!(report.frames, 48_000, "one second of samples");
    let bytes = std::fs::read(path).unwrap();
    let file = filmcraft_isobmff::open(bytes.clone()).unwrap();
    assert_eq!(file.tracks.len(), 1, "audio only");
    let t = &file.tracks[0];
    let filmcraft_isobmff::CodecConfig::Aac(cfg) = &t.entries[0].codec else { panic!("not AAC: {:?}", t.entries[0].codec) };
    assert_eq!((cfg.object_type, cfg.sample_rate, cfg.channel_config), (2, 48_000, 2));
    assert!(t.samples.len() >= 48_000 / 1024, "{} access units", t.samples.len());
    let mut dec = craft_audio::aac::Decoder::new(&cfg.asc).unwrap();
    let mut pcm: Vec<Vec<f32>> = Vec::new();
    for i in 0..t.samples.len() {
        let out = dec.decode(&file.read_sample(&bytes, 0, i).unwrap()).unwrap();
        pcm.resize(out.len(), Vec::new());
        pcm.iter_mut().zip(out).for_each(|(a, b)| a.extend(b));
    }
    // the -6 dBFS tone (RMS about 0.35) survives the round trip
    assert!((0.2..0.5).contains(&rms(&pcm)), "rms {}", rms(&pcm));
    if let Some(j) = ffprobe_json(&["-show_streams", "-show_format"], path) {
        assert_eq!(j["streams"].as_array().unwrap().len(), 1);
        let st = &j["streams"][0];
        assert_eq!(st["codec_name"], "aac");
        assert_eq!(st["sample_rate"], "48000");
        assert_eq!(st["channels"], 2);
        let d: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
        assert!((d - 1.0).abs() < 0.03, "duration {d}");
    }
}

fn write_and_check_adts_aac(p: &Arc<Project>, seq: ItemId, sources: &SourceMap, path: &str, range: Option<TimeRange>) {
    let mut settings = ExportSettings { format: Format::Aac, path: path.to_owned(), range, ..Default::default() };
    settings.audio = AudioSettings { sample_rate: Some(44_100), channels: 1, bitrate_kbps: 128, ..Default::default() };
    export(p, seq, &settings, sources, &Progress::default()).unwrap();
    let b = std::fs::read(path).unwrap();
    // AAC-LC 44.1 kHz (index 4) mono: 00010 0100 0001 000
    let mut dec = craft_audio::aac::Decoder::new(&[0x12, 0x08]).unwrap();
    let (mut pos, mut units, mut pcm) = (0usize, 0usize, vec![Vec::new()]);
    while pos < b.len() {
        let h = &b[pos..pos + 7];
        assert_eq!((h[0], h[1] & 0xF6), (0xFF, 0xF0), "ADTS sync at {pos}");
        assert_eq!(h[1] & 0x01, 1, "no CRC");
        assert_eq!(((h[2] >> 2) & 0x0F, ((h[2] & 1) << 2) | (h[3] >> 6)), (4, 1), "44.1 kHz mono");
        let len = ((h[3] as usize & 0x03) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
        assert!(len > 7 && pos + len <= b.len(), "frame length {len} at {pos}");
        pcm[0].extend(dec.decode(&b[pos + 7..pos + len]).unwrap().swap_remove(0));
        pos += len;
        units += 1;
    }
    assert!(units >= 44_100 / 1024, "{units} frames");
    assert!((0.2..0.5).contains(&rms(&pcm)), "rms {}", rms(&pcm));
    if let Some(j) = ffprobe_json(&["-show_streams", "-show_format"], path) {
        assert_eq!(j["format"]["format_name"], "aac");
        let st = &j["streams"][0];
        assert_eq!(st["codec_name"], "aac");
        assert_eq!(st["sample_rate"], "44100");
        assert_eq!(st["channels"], 1);
    }
}

#[test]
fn aac_audio_settings_and_names() {
    assert_eq!(Format::from_name("m4a"), Some(Format::Aac));
    assert_eq!(Format::from_name("AAC Audio"), Some(Format::Aac));
    assert_eq!(Format::from_name(Format::Aac.id()), Some(Format::Aac));
    assert!(Format::ALL.contains(&Format::Aac) && Format::Aac.is_audio_only() && !Format::H264.is_audio_only());
    let s = ExportSettings { format: Format::Aac, include_audio: false, ..Default::default() };
    let sum = s.summary(1920, 1080, FrameRate::FPS_24, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert_eq!(sum.video, "No video");
    assert_eq!(sum.audio, "AAC, 320 kbps, 48000 Hz, Stereo");
    assert_eq!(sum.estimated_bytes, 400_000, "320 kbps for 10 s, no picture");
    let preset = presets::find_builtin("AAC Audio 48 kHz 320 kbps").unwrap();
    assert_eq!(preset.settings.format, Format::Aac);
}

/// Decode the first second of an MP3 export with the media pool's decoder: (sample rate, planar
/// samples).
fn decode_mp3(path: &str) -> (u32, Vec<Vec<f32>>) {
    let bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
    let src = filmcraft_codecs::AudioFileSource::decode(path, bytes).unwrap();
    let info = src.info().audio_streams[0].clone();
    // the exported second, past the encoder delay
    let buf = src.audio(i64::from(craft_audio::mp3::DELAY), info.sample_rate as usize, info.sample_rate).unwrap();
    assert_eq!(buf.channels.len(), info.channels as usize);
    (info.sample_rate, buf.channels)
}

#[test]
fn mp3_export_writes_layer_iii_frames() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("mp3-audio");
    let range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)));
    let path = dir.path("a.mp3");
    let s = ExportSettings { format: Format::Mp3, path: path.clone(), range, ..Default::default() };
    assert!(!s.has_video());
    assert_eq!((s.audio_codec(), s.extension()), (AudioCodec::Mp3, "mp3"));
    let r = export(&p, seq, &s, &m, &Progress::default()).unwrap();
    assert_eq!(r.frames, 48_000, "one second of samples");
    let b = std::fs::read(&path).unwrap();
    // MPEG-1 Layer III, no CRC, 320 kbit/s (index 14), 48 kHz (index 1), joint stereo
    assert_eq!((b[0], b[1], b[2] >> 4, (b[2] >> 2) & 3, b[3] >> 6), (0xFF, 0xFB, 14, 1, 1));
    // whole 960-byte frames covering the second and the encoder delay
    assert_eq!(b.len(), 960 * (48_000 + craft_audio::mp3::DELAY as usize).div_ceil(1152));
    let (rate, pcm) = decode_mp3(&path);
    assert_eq!((rate, pcm.len()), (48_000, 2));
    // the -6 dBFS tone (RMS about 0.35) survives the round trip
    assert!((0.2..0.5).contains(&rms(&pcm)), "rms {}", rms(&pcm));

    // what MP3 cannot carry maps onto what it can: 96 kHz 5.1 at 1000 kbps becomes 48 kHz stereo
    // at 320 kbps; mono 22.05 kHz at 64 kbps is MPEG-2
    let wide = dir.path("wide.mp3");
    let mut s = ExportSettings { format: Format::Mp3, path: wide.clone(), range, ..Default::default() };
    s.audio = AudioSettings { sample_rate: Some(96_000), channels: 6, bitrate_kbps: 1000, ..Default::default() };
    assert_eq!(s.mp3_stream(48_000), (48_000, 2, 320));
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    assert_eq!(decode_mp3(&wide).1.len(), 2);
    let lsf = dir.path("lsf.mp3");
    let mut s = ExportSettings { format: Format::Mp3, path: lsf.clone(), range, ..Default::default() };
    s.audio = AudioSettings { sample_rate: Some(22_050), channels: 1, bitrate_kbps: 64, ..Default::default() };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let b = std::fs::read(&lsf).unwrap();
    assert_eq!((b[1] >> 3) & 3, 2, "MPEG-2");
    let (rate, pcm) = decode_mp3(&lsf);
    assert_eq!((rate, pcm.len()), (22_050, 1));
    assert!((0.2..0.5).contains(&rms(&pcm)), "rms {}", rms(&pcm));
    if let Some(j) = ffprobe_json(&["-show_streams", "-show_format"], &path) {
        assert_eq!(j["format"]["format_name"], "mp3");
        let st = &j["streams"][0];
        assert_eq!((st["codec_name"].as_str(), st["sample_rate"].as_str(), st["channels"].as_u64()), (Some("mp3"), Some("48000"), Some(2)));
    }
    if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("MP3 decode") {
        for f in [&path, &wide, &lsf] {
            let out = std::process::Command::new(&ffmpeg).args(["-v", "error", "-xerror", "-i", f, "-f", "null", "-"]).output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{f}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
}

#[test]
fn mp3_settings_and_names() {
    assert_eq!(Format::from_name("MP3"), Some(Format::Mp3));
    assert_eq!(Format::from_name(Format::Mp3.id()), Some(Format::Mp3));
    assert!(Format::ALL.contains(&Format::Mp3) && Format::Mp3.is_audio_only());
    let s = ExportSettings { format: Format::Mp3, ..Default::default() };
    let sum = s.summary(1920, 1080, FrameRate::FPS_24, 44_100, Tick(10 * TICKS_PER_SECOND));
    assert_eq!(sum.video, "No video");
    assert_eq!(sum.audio, "MP3, 320 kbps, 44100 Hz, Stereo");
    assert_eq!(sum.estimated_bytes, 400_000, "320 kbps for 10 s");
    // the bit rate snaps to a Layer III one, the codec setting cannot leak into other formats
    let mut s = ExportSettings { format: Format::Mp3, ..Default::default() };
    s.audio.bitrate_kbps = 300;
    s.audio.sample_rate = Some(16_000);
    assert_eq!(s.summary(1920, 1080, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).audio, "MP3, 160 kbps, 16000 Hz, Stereo");
    let mut mov = ExportSettings { format: Format::ProRes, ..Default::default() };
    mov.audio.codec = AudioCodec::Mp3;
    assert_eq!(mov.audio_codec(), AudioCodec::Pcm);
    let preset = presets::find_builtin("MP3 48 kHz 320 kbps").unwrap();
    assert_eq!((preset.settings.format, preset.settings.audio.bitrate_kbps), (Format::Mp3, 320));
    assert_eq!(serde_json::to_value(Format::Mp3).unwrap(), "mp3");
}

#[test]
fn wav_export_honours_explicit_sample_rates() {
    let (project, sequence, sources) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("wav-sample-rates");
    for rate in [1, 4000, 7350, 8000, 48_000, 192_000, 192_001, 200_000, 352_800, 384_000] {
        let settings = ExportSettings {
            format: Format::Wav,
            path: dir.path(&format!("{rate}.wav")),
            audio: AudioSettings { sample_rate: Some(rate), ..Default::default() },
            range: Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 4))),
            ..Default::default()
        };
        settings.validate().unwrap();
        let resolved = settings.resolve(64, 36, FrameRate::FPS_24, 48_000);
        assert_eq!(resolved.sample_rate, rate, "requested {rate} Hz");
        export(&project, sequence, &settings, &sources, &Progress::default()).unwrap();
        let bytes = std::fs::read(&settings.path).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), rate);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), rate / 4 * 4, "quarter-second stereo 16-bit PCM");
        if let Some(probe) = ffprobe_json(&["-show_streams"], &settings.path) {
            assert_eq!(probe["streams"][0]["sample_rate"], rate.to_string());
        }
    }
    let settings = ExportSettings { format: Format::Wav, ..Default::default() };
    assert_eq!(settings.resolve(64, 36, FrameRate::FPS_24, 44_100).sample_rate, 44_100);
}

#[test]
fn aac_export_rejects_unsupported_explicit_sample_rates() {
    let (project, sequence, sources) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("aac-sample-rates");
    for rate in [4000, 192_001, 200_000, 384_000] {
        let settings = ExportSettings {
            path: dir.path(&format!("{rate}.mp4")),
            audio: AudioSettings { sample_rate: Some(rate), ..Default::default() },
            range: Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 4))),
            ..Default::default()
        };
        let error = export(&project, sequence, &settings, &sources, &Progress::default()).unwrap_err();
        assert!(error.to_string().contains("sample rate"), "{error}");
        assert!(!Path::new(&settings.path).exists(), "an unsupported rate must not produce a substitute file");
    }
}

#[test]
fn flac_is_lossless_against_wav() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("flac");
    let range = Some(TimeRange::new(Tick::ZERO, Tick(3 * TICKS_PER_SECOND / 2)));
    let audio = AudioSettings { channels: 2, bits: 24, ..Default::default() };
    let (wav, flac) = (dir.path("a.wav"), dir.path("a.flac"));
    let w = ExportSettings { format: Format::Wav, path: wav.clone(), range, audio: audio.clone(), ..Default::default() };
    export(&p, seq, &w, &m, &Progress::default()).unwrap();
    let f = ExportSettings { format: Format::Flac, path: flac.clone(), range, audio, ..Default::default() };
    let prog = Progress::default();
    let r = export(&p, seq, &f, &m, &prog).unwrap();
    assert_eq!(r.frames, 72_000, "1.5 s at 48 kHz");
    // one progress step per second of audio
    assert_eq!((prog.total.load(Ordering::Relaxed), prog.done.load(Ordering::Relaxed)), (2, 2));
    let (wb, fb) = (std::fs::read(&wav).unwrap(), std::fs::read(&flac).unwrap());
    assert_eq!(&fb[..4], b"fLaC");
    assert!(fb.len() * 2 < wb.len(), "a tone compresses: FLAC {} bytes, WAV {}", fb.len(), wb.len());
    // STREAMINFO was filled in at the end: total samples
    let si = &fb[8..42];
    assert_eq!((u64::from(si[13] & 0x0F) << 32) | u64::from(u32::from_be_bytes(si[14..18].try_into().unwrap())), 72_000);

    // the same samples through FilmCraft's own readers
    let decode = |name: &str, bytes: Vec<u8>| filmcraft_codecs::open_bytes(name, bytes.into()).unwrap().audio(0, 72_000, 48_000).unwrap();
    let (a, b) = (decode("a.wav", wb), decode("a.flac", fb));
    assert_eq!(a.channels.len(), 2);
    for (ca, cb) in a.channels.iter().zip(&b.channels) {
        assert_eq!(ca.len(), cb.len());
        let worst = ca.iter().zip(cb).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "differs by {worst}");
        assert!(ca.iter().any(|v| v.abs() > 0.1), "the tone is there");
    }
    // and bit for bit through ffmpeg
    if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("flac export") {
        let raw = |path: &str| {
            let out = std::process::Command::new(&ffmpeg).args(["-v", "error", "-i", path, "-f", "s32le", "-c:a", "pcm_s32le", "-"]).output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
            out.stdout
        };
        let (a, b) = (raw(&wav), raw(&flac));
        assert_eq!(a.len(), 72_000 * 2 * 4);
        assert!(a == b, "FLAC must decode to the WAV's samples exactly");
    }
    if let Some(j) = ffprobe_json(&["-show_streams"], &flac) {
        let st = &j["streams"][0];
        assert_eq!((st["codec_name"].as_str(), st["sample_rate"].as_str(), st["bits_per_raw_sample"].as_str()), (Some("flac"), Some("48000"), Some("24")));
    }
}

#[test]
fn flac_audio_in_mp4_and_mov() {
    let (p, seq, m) = matte([0.2, 0.4, 0.6, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("flac-in");
    // 1.5 s at 48 kHz: 17 full FLAC frames of 4096 samples and a last one of 2368
    let range = Some(TimeRange::new(Tick::ZERO, Tick(3 * TICKS_PER_SECOND / 2)));
    let audio = AudioSettings { codec: AudioCodec::Flac, bits: 24, ..Default::default() };
    let wav = dir.path("ref.wav");
    export(&p, seq, &ExportSettings { format: Format::Wav, path: wav.clone(), range, audio: audio.clone(), ..Default::default() }, &m, &Progress::default())
        .unwrap();
    for (format, mux, name) in
        [(Format::H264, Multiplexer::Mp4, "a.mp4"), (Format::H264, Multiplexer::Mov, "b.mov"), (Format::ProRes, Multiplexer::Mp4, "c.mov")]
    {
        let path = dir.path(name);
        let s = ExportSettings { format, multiplexer: mux, path: path.clone(), range, audio: audio.clone(), ..Default::default() };
        assert_eq!(s.audio_codec(), AudioCodec::Flac, "{name}");
        assert!(s.summary(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).audio.starts_with("FLAC (lossless) 24-bit"), "{name}");
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // `dfLa` was rewritten at the end: STREAMINFO with frame sizes, total samples and the MD5
        let at = bytes.windows(4).position(|w| w == b"dfLa").unwrap() + 4 + 4 + 4;
        let si = &bytes[at..at + 34];
        assert_eq!(bytes[at - 4], 0x80, "{name}: STREAMINFO is the last metadata block");
        assert!(si[4..10].iter().any(|&b| b != 0), "{name}: frame sizes");
        assert_eq!(u32::from_be_bytes(si[14..18].try_into().unwrap()), 72_000, "{name}: total samples");
        assert!(si[18..34].iter().any(|&b| b != 0), "{name}: MD5");
        // FilmCraft's own importer reads the FLAC track back, sample-accurately long
        let src = filmcraft_codecs::open_bytes(name, bytes.into()).unwrap();
        let a = src.audio(0, 72_000, 48_000).unwrap();
        assert!(a.channels.iter().all(|c| c.len() == 72_000) && a.channels[0].iter().any(|v| v.abs() > 0.1), "{name}");
        if let Some(j) = ffprobe_json(&["-show_streams", "-count_packets"], &path) {
            let st = j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "audio").unwrap().clone();
            assert_eq!((st["codec_name"].as_str(), st["sample_rate"].as_str(), st["channels"].as_u64()), (Some("flac"), Some("48000"), Some(2)), "{name}");
            assert_eq!(st["nb_read_packets"].as_str(), Some("18"), "{name}: one FLAC frame per packet");
            assert_eq!(st["duration_ts"].as_u64(), Some(72_000), "{name}: the short last frame is timed exactly");
        }
        // the audio decodes to the WAV export's samples bit for bit
        if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("flac in containers") {
            let raw = |path: &str| {
                let out = std::process::Command::new(&ffmpeg)
                    .args(["-v", "error", "-i", path, "-map", "0:a", "-f", "s32le", "-c:a", "pcm_s32le", "-"])
                    .output()
                    .unwrap();
                assert!(out.status.success() && out.stderr.is_empty(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
                out.stdout
            };
            assert!(raw(&path) == raw(&wav), "{name}: FLAC must decode to the WAV's samples exactly");
        }
    }
    // MXF stays PCM whatever is asked for
    let mxf = ExportSettings { format: Format::MxfOp1a, audio: audio.clone(), ..Default::default() };
    assert_eq!(mxf.audio_codec(), AudioCodec::Pcm);
}

#[test]
fn flac_settings_round_trip_and_summary() {
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "flac"})).unwrap();
    assert_eq!((s.format, s.audio_codec(), s.audio.flac_level, s.has_video()), (Format::Flac, AudioCodec::Flac, 5, false));
    assert_eq!((s.extension(), Format::from_name("FLAC"), Format::Flac.id()), ("flac", Some(Format::Flac), "flac"));
    // settings saved before FLAC read the default level
    let old: AudioSettings = serde_json::from_value(serde_json::json!({"bits": 24})).unwrap();
    assert_eq!(old.flac_level, 5);
    let sum = ExportSettings { format: Format::Flac, ..Default::default() }.summary(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND));
    assert!(sum.audio.starts_with("FLAC (lossless) 16-bit, level 5, 48000 Hz"), "{}", sum.audio);
    assert_eq!(sum.video, "No video");
    // estimated below PCM
    let pcm = ExportSettings { format: Format::Wav, ..Default::default() }.estimate_bytes(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND));
    let flac = ExportSettings { format: Format::Flac, ..Default::default() }.estimate_bytes(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND));
    assert!(flac < pcm, "{flac} < {pcm}");
}

#[test]
fn invalid_export_allocations_are_rejected_before_rendering() {
    let (project, sequence, _) = matte([1.0, 0.0, 0.0, 1.0], 64, 36, None);
    for size in [(0, 36), (64, 0), (u32::MAX, u32::MAX), (32768, 16384), (40000, 16)] {
        let settings = ExportSettings { frame_size: Some(size), ..Default::default() };
        assert!(settings.validate().is_err(), "{size:?}");
        assert!(pipeline::Pipeline::new(project.clone(), sequence, &settings, false).is_err());
    }
    for size in [(15360, 8640), (16384, 8192)] {
        assert!(ExportSettings { frame_size: Some(size), ..Default::default() }.validate().is_ok(), "{size:?} is a real output size");
    }
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY, 1e30] {
        let settings = ExportSettings { scale, ..Default::default() };
        assert!(pipeline::Pipeline::new(project.clone(), sequence, &settings, false).is_err(), "scale {scale}");
    }
    for rate in [0, 384_001, u32::MAX] {
        let settings = ExportSettings { audio: AudioSettings { sample_rate: Some(rate), ..Default::default() }, ..Default::default() };
        assert!(settings.validate().is_err());
    }
}

#[test]
fn hostile_export_ranges_are_rejected_before_time_arithmetic() {
    let (project, seq, sources) = matte([1.0, 0.0, 0.0, 1.0], 64, 36, None);
    for range in [
        TimeRange::new(Tick(i64::MIN), Tick(i64::MAX)),
        TimeRange::new(Tick(i64::MAX), Tick(1)),
        TimeRange::new(Tick::ZERO, Tick(-1)),
        TimeRange::new(Tick::ZERO, Tick::ZERO),
    ] {
        let settings = ExportSettings { range: Some(range), ..Default::default() };
        assert!(settings.validate().is_err());
        assert!(export_range(&project, seq, &settings).is_err());
        assert!(export(&project, seq, &settings, &sources, &Progress::default()).is_err());
    }
}

#[test]
fn frame_size_rate_and_scaling() {
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], 320, 180, Some(-12.0));
    let dir = Scratch::new("size");
    let path = dir.path("square.mp4");
    let s = ExportSettings {
        format: Format::H264,
        path: path.clone(),
        frame_size: Some((256, 256)),
        frame_rate: Some(FrameRate::new(12, 1)),
        scaling: Scaling::ScaleToFit,
        ..Default::default()
    };
    let r = export(&p, seq, &s, &m, &Progress::default()).unwrap();
    assert_eq!(r.frames, 12, "1 s at 12 fps");
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = filmcraft_codecs::open_bytes("square.mp4", bytes).unwrap();
    let v = src.info().video.clone().unwrap();
    assert_eq!((v.width, v.height), (256, 256));
    let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 2))).unwrap().to_rgba8();
    let at = |x: usize, y: usize| &f[(y * 256 + x) * 4..(y * 256 + x) * 4 + 3];
    assert!(at(128, 128)[0] > 200, "picture in the middle: {:?}", at(128, 128));
    assert!(at(128, 10)[0] < 40, "letterbox bar on top: {:?}", at(128, 10));
    assert!(at(128, 245)[0] < 40, "letterbox bar below: {:?}", at(128, 245));
    if let Some(j) = ffprobe_json(&["-count_frames", "-show_streams", "-select_streams", "v:0"], &path) {
        let st = &j["streams"][0];
        assert_eq!(st["r_frame_rate"], "12/1");
        assert_eq!(st["nb_read_frames"], "12");
        assert_eq!(st["width"], 256);
    }
    // fill crops instead of letterboxing
    let path = dir.path("fill.mov");
    let s = ExportSettings {
        format: Format::ProRes,
        path: path.clone(),
        frame_size: Some((200, 200)),
        scaling: Scaling::ScaleToFill,
        include_audio: false,
        ..Default::default()
    };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = filmcraft_codecs::open_bytes("fill.mov", bytes).unwrap();
    let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 2))).unwrap().to_rgba8();
    assert!(f[(5 * 200 + 100) * 4] > 200, "filled to the top edge");
}

/// Integrated loudness of planar audio.
fn lufs(planar: &[Vec<f32>], sr: u32) -> (f64, f64) {
    let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
    let s = filmcraft_audio_dsp::loudness::measure(&refs, sr as f64);
    (s.integrated_lufs, s.true_peak_dbtp)
}

fn read_wav16(path: &str) -> Vec<Vec<f32>> {
    let b = std::fs::read(path).unwrap();
    let ch = u16::from_le_bytes([b[22], b[23]]) as usize;
    let data = &b[44..];
    let mut out = vec![Vec::new(); ch];
    for (i, s) in data.as_chunks::<2>().0.iter().enumerate() {
        out[i % ch].push(i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0);
    }
    out
}

#[test]
fn loudness_normalization_hits_target_and_true_peak() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("loud");
    for target in [-23.0, -16.0, -14.0] {
        let path = dir.path(&format!("n{}.wav", -target as i32));
        let mut s = ExportSettings { format: Format::Wav, path: path.clone(), ..Default::default() };
        s.effects.loudness = LoudnessNormalization { enabled: true, target_lufs: target, true_peak_dbtp: -1.0 };
        let prog = Progress::default();
        export(&p, seq, &s, &m, &prog).unwrap();
        let (i, tp) = lufs(&read_wav16(&path), 48_000);
        assert!((i - target).abs() < 0.5, "target {target}: measured {i:.2} LUFS");
        assert!(tp <= -0.9, "true peak {tp:.2} dBTP");
        let rep = prog.loudness.lock().unwrap().unwrap();
        assert!((rep.measured_lufs + rep.gain_db - target).abs() < 0.1, "unlimited tone needs no correction");
    }
    // a target the peaks cannot reach: the limiter holds the true-peak ceiling
    let path = dir.path("hot.wav");
    let mut s = ExportSettings { format: Format::Wav, path: path.clone(), ..Default::default() };
    s.effects.loudness = LoudnessNormalization { enabled: true, target_lufs: -3.0, true_peak_dbtp: -3.0 };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let (_, tp) = lufs(&read_wav16(&path), 48_000);
    assert!(tp <= -2.8, "limited true peak {tp:.2} dBTP");
    // and through the stepped H.264 + AAC path, decoded by our AAC decoder
    let path = dir.path("loud.mp4");
    let mut s = ExportSettings { format: Format::H264, path: path.clone(), ..Default::default() };
    s.effects.loudness = LoudnessNormalization { enabled: true, target_lufs: -20.0, true_peak_dbtp: -1.0 };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
    let src = filmcraft_codecs::open_bytes("loud.mp4", bytes).unwrap();
    let a = src.audio(4800, 38_400, 48_000).unwrap();
    let (i, _) = lufs(&a.channels, 48_000);
    assert!((i + 20.0).abs() < 0.5, "AAC: {i:.2} LUFS");
}

#[test]
fn two_pass_and_cbr_h264() {
    let (p, seq, m) = matte([0.2, 0.5, 0.8, 1.0], 320, 180, None);
    let dir = Scratch::new("2pass");
    for mode in [BitrateMode::Vbr2Pass, BitrateMode::Cbr] {
        let path = dir.path(&format!("{mode:?}.mp4"));
        let s = ExportSettings { format: Format::H264, path: path.clone(), bitrate_mode: mode, bitrate_kbps: 2000, include_audio: false, ..Default::default() };
        let prog = Progress::default();
        let r = export(&p, seq, &s, &m, &prog).unwrap();
        assert_eq!(r.frames, 24);
        let passes = if mode == BitrateMode::Vbr2Pass { 2 } else { 1 };
        assert_eq!(prog.total.load(Ordering::Relaxed), 24 * passes);
        assert_eq!(prog.done.load(Ordering::Relaxed), 24 * passes);
        let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
        let src = filmcraft_codecs::open_bytes("x.mp4", bytes).unwrap();
        let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 2))).unwrap().to_rgba8();
        assert!((f[2] as i32 - 204).abs() < 12 && (f[1] as i32 - 127).abs() < 12, "{mode:?}: {:?}", &f[..4]);
    }
}

#[test]
fn crf_h264() {
    // settings saved before CRF existed read as the default; the range is checked
    let old: ExportSettings = serde_json::from_value(serde_json::json!({"format": "h264", "bitrateMode": "vbr1Pass"})).unwrap();
    assert_eq!(old.crf, DEFAULT_CRF);
    let c: ExportSettings = serde_json::from_value(serde_json::json!({"bitrateMode": "crf", "crf": 18.0})).unwrap();
    assert_eq!((c.bitrate_mode, c.crf), (BitrateMode::Crf, 18.0));
    for bad in [-1.0, 51.5, f32::NAN, f32::INFINITY] {
        assert!(ExportSettings { bitrate_mode: BitrateMode::Crf, crf: bad, ..Default::default() }.validate().is_err(), "{bad}");
    }
    // the value only matters in CRF mode
    assert!(ExportSettings { crf: f32::NAN, ..Default::default() }.validate().is_ok());
    let summary = c.summary(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!(summary.video.contains("CRF (constant quality) 18"), "{}", summary.video);

    // one pass at constant quality: a lower factor spends more bits, and both decode to the picture
    let (p, seq, m) = matte([0.2, 0.5, 0.8, 1.0], 320, 180, None);
    let dir = Scratch::new("crf");
    let mut sizes = Vec::new();
    for crf in [10.0, 40.0] {
        let path = dir.path(&format!("crf{crf}.mp4"));
        let s = ExportSettings { format: Format::H264, path: path.clone(), bitrate_mode: BitrateMode::Crf, crf, include_audio: false, ..Default::default() };
        let prog = Progress::default();
        let r = export(&p, seq, &s, &m, &prog).unwrap();
        assert_eq!((r.frames, prog.total.load(Ordering::Relaxed)), (24, 24));
        let bytes: Arc<[u8]> = std::fs::read(&path).unwrap().into();
        sizes.push(bytes.len());
        let src = filmcraft_codecs::open_bytes("x.mp4", bytes).unwrap();
        let f = src.video_frame(FrameRequest::full(Tick(TICKS_PER_SECOND / 2))).unwrap().to_rgba8();
        assert!((f[2] as i32 - 204).abs() < 12 && (f[1] as i32 - 127).abs() < 12, "CRF {crf}: {:?}", &f[..4]);
    }
    assert!(sizes[0] > sizes[1], "CRF 10 {} bytes, CRF 40 {} bytes", sizes[0], sizes[1]);
}

#[test]
fn h264_profile_level_and_keyframes() {
    let (p, seq, m) = matte([0.5, 0.5, 0.5, 1.0], 320, 180, None);
    let dir = Scratch::new("profile");
    let path = dir.path("main.mp4");
    let s = ExportSettings {
        format: Format::H264,
        path: path.clone(),
        h264_profile: H264Profile::Main,
        h264_level: Some(51),
        keyframe_distance: Some(6),
        include_audio: false,
        ..Default::default()
    };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    if let Some(j) = ffprobe_json(&["-show_streams"], &path) {
        assert_eq!(j["streams"][0]["profile"], "Main");
        assert_eq!(j["streams"][0]["level"], 51);
    }
    if let Some(j) = ffprobe_json(&["-show_frames", "-select_streams", "v:0", "-show_entries", "frame=key_frame"], &path) {
        let keys = j["frames"].as_array().unwrap().iter().filter(|f| f["key_frame"] == 1).count();
        assert_eq!(keys, 4, "24 frames, a keyframe every 6");
    }
}

/// H.264 High 10 (#1221): MP4 and MOV carry a 10-bit stream ffmpeg decodes without a message;
/// All Intra makes High 10 Intra with every frame a keyframe; the grey matte keeps its 10-bit code.
#[test]
fn h264_high10_and_all_intra_export() {
    let (p, seq, m) = matte([0.5, 0.5, 0.5, 1.0], 320, 180, None);
    let dir = Scratch::new("high10");
    for (ext, intra) in [("mp4", false), ("mov", false), ("mp4", true)] {
        let path = dir.path(&format!("high10_{intra}.{ext}"));
        let mut s = ExportSettings {
            format: Format::H264,
            path: path.clone(),
            h264_profile: H264Profile::High10,
            h264_intra_only: intra,
            bitrate_mode: BitrateMode::Crf,
            crf: 18.0,
            include_audio: false,
            ..Default::default()
        };
        if ext == "mov" {
            s.multiplexer = Multiplexer::Mov;
        }
        s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(12)));
        let summary = s.summary(320, 180, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).video;
        assert_eq!(summary.contains("every frame a keyframe"), intra, "{summary}");
        assert!(summary.contains(if intra { "High 10 Intra (10-bit)" } else { "High 10 (10-bit)" }), "{summary}");
        let high = ExportSettings { h264_profile: H264Profile::High, ..s.clone() }.summary(320, 180, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).video;
        assert!(high.contains("High (8-bit)") || high.contains("High Intra (8-bit)"), "{high}");
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let Some(j) = ffprobe_json(&["-show_streams"], &path) else { return };
        let st = &j["streams"][0];
        assert_eq!(st["profile"], if intra { "High 10 Intra" } else { "High 10" }, "{path}");
        assert_eq!(st["pix_fmt"], "yuv420p10le", "{path}");
        if let Some(j) = ffprobe_json(&["-show_frames", "-select_streams", "v:0", "-show_entries", "frame=key_frame"], &path) {
            let keys = j["frames"].as_array().unwrap().iter().filter(|f| f["key_frame"] == 1).count();
            assert_eq!(keys == 12, intra, "{path}: {keys} keyframes of 12");
        }
        let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("export high10") else { return };
        let out = std::process::Command::new(ffmpeg)
            .args(["-v", "warning", "-i", &path, "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "yuv420p10le", "-"])
            .output()
            .unwrap();
        // ffmpeg 9.1 notes that it drops the MOV vendor_id when it writes raw video; that note is not a decode problem.
        let stderr = String::from_utf8_lossy(&out.stderr);
        let messages = stderr.lines().filter(|l| !l.contains("Discarding stream metadata 'vendor_id'")).count();
        assert!(out.status.success() && messages == 0, "{path}: {stderr}");
        // 50 % grey renders as RGBA 127 or 128: Y = 64 + 876 * 127/255 = 500 .. 64 + 876 * 128/255 = 504
        let y0 = u16::from_le_bytes([out.stdout[2 * (90 * 320 + 160)], out.stdout[2 * (90 * 320 + 160) + 1]]);
        assert!((499..=505).contains(&y0), "{path}: Y {y0}");
    }
}

#[test]
fn video_limiter_clamps_luma() {
    let (p, seq, m) = matte([1.0, 1.0, 1.0, 1.0], 64, 36, None);
    let dir = Scratch::new("limiter");
    let mut s = ExportSettings { format: Format::PngSequence, path: dir.path("w.png"), ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(1)));
    s.effects.video_limiter = VideoLimiter { enabled: true, min_percent: 0.0, max_percent: 80.0 };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let img = image::open(dir.0.join("w000.png")).unwrap().to_rgb8();
    let mx = img.pixels().flat_map(|p| p.0).max().unwrap();
    assert!((200..=204).contains(&mx), "white limited to 80 %: {mx}");
    let mut px = vec![255u8, 255, 255, 255, 0, 0, 0, 255];
    limit_rgba8(&mut px, 10.0, 90.0);
    assert!(px[0] <= 230 && px[4] >= 25, "{px:?}");
}

#[test]
fn overlays_draw_where_placed() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 320, 180, None);
    let dir = Scratch::new("overlay");
    // a 10×10 green PNG as the image overlay
    let logo = dir.path("logo.png");
    image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 255, 0, 255])).save(&logo).unwrap();
    let mut s = ExportSettings { format: Format::PngSequence, path: dir.path("o.png"), ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(1)));
    s.effects.image_overlay = ImageOverlay { enabled: true, path: logo, placement: Placement::TopRight, size_percent: 10.0, ..Default::default() };
    s.effects.name_overlay =
        TextOverlay { enabled: true, text: "CLIENT REVIEW".into(), placement: Placement::BottomCenter, size_percent: 8.0, ..Default::default() };
    s.effects.timecode_overlay = TextOverlay { enabled: true, placement: Placement::TopLeft, size_percent: 8.0, ..Default::default() };
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let img = image::open(dir.0.join("o000.png")).unwrap().to_rgb8();
    let count = |x0: u32, x1: u32, y0: u32, y1: u32, f: &dyn Fn([u8; 3]) -> bool| {
        (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| f(img.get_pixel(x, y).0)).count()
    };
    let green = |p: [u8; 3]| p[1] > 200 && p[0] < 60;
    let white = |p: [u8; 3]| p[0] > 200 && p[1] > 200 && p[2] > 200;
    assert!(count(260, 320, 0, 60, &green) > 200, "logo top right");
    assert_eq!(count(0, 160, 0, 180, &green), 0, "no logo on the left");
    assert!(count(60, 260, 140, 180, &white) > 50, "name bottom centre");
    assert!(count(0, 160, 0, 40, &white) > 50, "timecode top left");
    assert_eq!(count(0, 320, 70, 110, &white), 0, "nothing in the middle");
}

#[test]
fn metadata_and_quicktime_multiplexer() {
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 1.0], 160, 90, Some(-12.0));
    let dir = Scratch::new("meta");
    let path = dir.path("m.mov");
    let mut s = ExportSettings { format: Format::H264, path: path.clone(), multiplexer: Multiplexer::Mov, ..Default::default() };
    s.metadata = ExportMetadata { title: "Test Title".into(), creator: "FilmCraft Tests".into(), copyright: "CC0".into(), ..Default::default() };
    s.audio.codec = AudioCodec::Pcm;
    s.audio.bits = 24;
    assert_eq!(s.extension(), "mov");
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    if let Some(j) = ffprobe_json(&["-show_format", "-show_streams"], &path) {
        assert!(j["format"]["format_name"].as_str().unwrap().contains("mov"));
        let tags = &j["format"]["tags"];
        assert_eq!(tags["title"], "Test Title");
        assert_eq!(tags["copyright"], "CC0");
        let codecs: Vec<&str> = j["streams"].as_array().unwrap().iter().map(|s| s["codec_name"].as_str().unwrap()).collect();
        assert_eq!(codecs, ["h264", "pcm_s24le"]);
    }
}

#[test]
fn interlaced_output_is_rejected_honestly() {
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 1.0], 160, 90, None);
    let s = ExportSettings { format: Format::ProRes, path: "unused.mov".into(), field_order: FieldOrder::UpperFirst, ..Default::default() };
    let e = export(&p, seq, &s, &m, &Progress::default()).unwrap_err();
    assert!(e.to_string().contains("progressive"), "{e}");
}

#[test]
fn settings_serde_and_estimates() {
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "prores", "frameSize": [1280, 720], "proresProfile": "lt"})).unwrap();
    assert_eq!(s.format, Format::ProRes);
    assert_eq!(s.frame_size, Some((1280, 720)));
    assert!(s.include_audio, "defaults fill the rest");
    let back: ExportSettings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(back.prores_profile, "lt");
    // 10 s of 20 Mbps H.264 + 320 kbps AAC ≈ 25.4 MB
    let h = ExportSettings::default();
    let b = h.estimate_bytes(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!((b as f64 - 25.4e6).abs() < 0.2e6, "{b}");
    assert_eq!(format_bytes(b), "25 MB");
    // adaptive bitrate scales with the frame size
    let a = ExportSettings { adaptive_bitrate: Some(0.2), ..Default::default() };
    assert_eq!(a.resolve(1920, 1080, FrameRate::FPS_30, 48_000).target_kbps, 12_442);
    assert_eq!(a.resolve(3840, 2160, FrameRate::FPS_30, 48_000).target_kbps, 49_766);
}

#[test]
fn av1_presets_are_listed_only_when_av1_encoder_is_available() {
    let all = builtin_presets();
    let has_av1 = all.iter().any(|p| p.settings.format == Format::Av1);
    assert_eq!(has_av1, crate::available(Format::Av1));
    if !crate::available(Format::Av1) {
        assert!(all.iter().all(|p| !p.name.starts_with("AV1 ")));
    }
}

#[test]
fn builtin_presets_are_valid_and_unique() {
    let all = builtin_presets();
    assert!(all.len() >= 24);
    let mut keys: Vec<String> = all.iter().map(|p| presets::preset_key(&p.name)).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), all.len(), "unique names");
    for p in &all {
        p.settings.validate().unwrap();
        assert!(p.builtin && !p.category.is_empty() && !p.description.is_empty(), "{}", p.name);
    }
    assert_eq!(presets::find_builtin("match source - adaptive high bitrate").unwrap().name, presets::DEFAULT_PRESET);
    let json = serde_json::to_value(&all[0]).unwrap();
    let back: ExportPreset = serde_json::from_value(json).unwrap();
    assert_eq!(back.settings.adaptive_bitrate, Some(0.2));
}

/// The short-form presets: 9:16 1080×1920 H.264 filling the frame at the sequence's rate, with
/// loudness normalization on at the platforms' level, and the sharing site's own bitrate.
#[test]
fn short_form_presets_are_vertical_and_loudness_normalized() {
    for (name, kbps, max_kbps) in
        [("TikTok 1080×1920", 10_000, 12_000), ("Instagram Reels 1080×1920", 8_000, 10_000), ("YouTube Shorts 1080×1920", 12_000, 16_000)]
    {
        let p = presets::find_builtin(name).unwrap_or_else(|| panic!("{name} is a built-in preset"));
        let s = &p.settings;
        assert_eq!((p.category.as_str(), s.format, s.frame_size, s.frame_rate), ("Web & Social", Format::H264, Some((1080, 1920)), None), "{name}");
        assert_eq!(s.scaling, Scaling::ScaleToFill, "{name}");
        assert_eq!((s.bitrate_kbps, s.max_bitrate_kbps, s.bitrate_mode), (kbps, Some(max_kbps), BitrateMode::Vbr1Pass), "{name}");
        assert_eq!((s.audio.codec, s.audio.sample_rate), (AudioCodec::Aac, Some(48_000)), "{name}");
        let l = &s.effects.loudness;
        assert!(l.enabled, "{name}");
        assert_eq!((l.target_lufs, l.true_peak_dbtp), (presets::SHORT_FORM_LUFS, presets::SHORT_FORM_PEAK_DBTP), "{name}");
        // found whatever the case, as `--preset` and the preset browser look names up
        assert_eq!(presets::find_builtin(&name.to_lowercase()).map(|p| p.name), Some(name.to_string()));
    }
}

/// #108: the default 320 kbps is more than AAC can carry in stereo at 22.05 kHz (6 bits per sample
/// and channel). The export failed with "bitrate out of range"; it is now capped to the limit.
#[test]
fn aac_bitrate_is_capped_for_low_sample_rates() {
    let mut s = ExportSettings::default();
    s.audio.bitrate_kbps = 320;
    for (rate, ch) in [(22_050, 2), (16_000, 2), (8_000, 6), (48_000, 2)] {
        let enc = aac_factory(Format::H264, rate, ch, &s).expect("AAC is always available");
        assert!(enc.is_ok(), "{rate} Hz × {ch}: {:?}", enc.err());
    }
}

#[test]
fn a_time_left_reads_like_a_clock() {
    use std::time::Duration;
    let f = |ms: u64| format_eta(Duration::from_millis(ms));
    assert_eq!(f(0), "0 s");
    assert_eq!(f(1), "1 s", "rounded up: never say 0 s while there is time left");
    assert_eq!(f(45_000), "45 s");
    assert_eq!(f(59_001), "1:00");
    assert_eq!(f(60_000), "1:00");
    assert_eq!(f(125_000), "2:05");
    assert_eq!(f(3_599_000), "59:59");
    assert_eq!(f(3_600_000), "1:00:00");
    assert_eq!(f(3_725_000), "1:02:05");
    assert_eq!(f(100 * 3600 * 1000), "100:00:00");
    assert!(!format_eta(Duration::MAX).is_empty(), "the largest duration cannot overflow");
}

#[test]
fn av1_is_an_mp4_format_with_builtin_encoder() {
    // Reads process-wide AV1 probes (the summary's encoder, CQP's refusal): serialised with the
    // tests that register or drive them (no flags of its own).
    let _probes = crate::registry::ProbeTestGuard::hold(&[]);
    for name in ["av1", "AV1", "av01"] {
        assert_eq!(Format::from_name(name), Some(Format::Av1), "{name}");
    }
    assert_eq!(Format::from_name(Format::Av1.id()), Some(Format::Av1));
    assert_eq!((Format::Av1.extension(), Format::Av1.label()), ("mp4", "AV1"));
    assert!(Format::ALL.contains(&Format::Av1));
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "av1"})).unwrap();
    assert_eq!(s.format, Format::Av1);
    assert_eq!(serde_json::to_value(&s).unwrap()["format"], "av1");
    // MP4 with AAC only: a QuickTime multiplexer setting left over from H.264 does not apply
    let a = ExportSettings { format: Format::Av1, ..Default::default() };
    assert_eq!((a.audio_codec(), a.extension()), (AudioCodec::Aac, "mp4"));
    let mov = ExportSettings { multiplexer: Multiplexer::Mov, ..a.clone() };
    assert_eq!((mov.audio_codec(), mov.extension()), (AudioCodec::Aac, "mp4"));
    let b = a.estimate_bytes(1920, 1088, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!((b as f64 - 25.4e6).abs() < 0.2e6, "{b}");
    let summary = a.summary(1920, 1088, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert_eq!(summary.format, "AV1 (MP4)");
    assert!(summary.video.contains("AV1 Main (software encoder)"), "{}", summary.video);
    assert!(!summary.video.contains("hardware encoder"));
    let e = ExportSettings { bitrate_mode: BitrateMode::Vbr2Pass, ..a.clone() }.validate().unwrap_err();
    assert!(e.to_string().contains("two-pass"), "{e}");
    // CRF is the software encoder's; CQP needs a hardware encoder probe
    assert!(ExportSettings { bitrate_mode: BitrateMode::Crf, ..a.clone() }.validate().is_ok());
    let e = ExportSettings { bitrate_mode: BitrateMode::Cqp, ..a.clone() }.validate().unwrap_err();
    assert!(e.to_string().contains("does not support CQP"), "{e}");
    assert!(Format::Av1.has_builtin_encoder());
    assert!(available(Format::Av1), "AV1 has a built-in software encoder");
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 1.0], 160, 96, None);
    let sc = Scratch::new("av1-export");
    let out_path = sc.path("x.mp4");
    let mut exp_settings = ExportSettings { path: out_path.clone(), include_audio: false, ..a.clone() };
    exp_settings.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(3)));
    let r = export(&p, seq, &exp_settings, &m, &Progress::default()).unwrap();
    assert_eq!(r.frames, 3);
    let mp4_data = std::fs::read(&out_path).unwrap();
    assert!(!mp4_data.is_empty());
    let mp4 = filmcraft_isobmff::open(&mp4_data).unwrap();
    assert_eq!(mp4.tracks.len(), 1);
    assert_eq!(mp4.tracks[0].samples.len(), 3);
    let mut decoder = filmcraft_codecs::software_video_decoder(&mp4.tracks[0].entries[0]).unwrap();
    let mut decoded = Vec::new();
    for i in 0..mp4.tracks[0].samples.len() {
        let sample = mp4.read_sample(&mp4_data, 0, i).unwrap();
        decoded.extend(decoder.decode(&sample, i as i64).unwrap());
    }
    decoded.extend(decoder.flush());
    assert_eq!(decoded.len(), 3);
    assert!(decoded.iter().all(|picture| picture.frame.width == 160 && picture.frame.height == 96));
}

/// On a machine whose hardware AV1 encoder writes HDR, settings that send the export to the
/// software encoder (non-square pixels, constant quality) must not be offered or accepted as
/// HDR: validation rejects them before the export starts, naming the setting to change, and
/// the software factory would say the same thing later. The probes stand in for the machine,
/// so no physical encoder is needed.
#[test]
fn hdr_av1_validation_uses_the_effective_encoder_not_machine_capability() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HARDWARE: AtomicBool = AtomicBool::new(false);
    static HDR: AtomicBool = AtomicBool::new(false);
    fn hardware_probe() -> bool {
        HARDWARE.load(Ordering::SeqCst)
    }
    fn hdr_probe() -> bool {
        HDR.load(Ordering::SeqCst)
    }
    // Serialised with the other probe tests; the guard clears both flags on exit, even a panic's.
    let _probes = crate::registry::ProbeTestGuard::hold(&[&HARDWARE, &HDR]);
    register_format_probe(Format::Av1, hardware_probe);
    register_hdr_probe(Format::Av1, hdr_probe);
    HARDWARE.store(true, Ordering::SeqCst);
    HDR.store(true, Ordering::SeqCst);

    // A PQ sequence with SDR not asked for, on the HDR-capable machine.
    let base = ExportSettings { format: Format::Av1, signal: ColorSignal::PQ, sdr: false, ..Default::default() };
    // 4:3 pixels are the software encoder's (the hardware paths write square pixels only):
    // machine capability alone would offer Main 10, the effective encoder cannot write it.
    let software = ExportSettings { pixel_aspect: Some((4, 3)), ..base.clone() };
    assert!(!software.av1_uses_hardware());
    assert!(!software.av1_writes_hdr());
    // set_up's HDR decision runs first and follows the machine, not the settings: hdr_output
    // with the same capability probe passes the PQ signal, so these settings are what the
    // export starts with instead of a silent SDR downgrade.
    assert!(crate::job::hdr_output(true, false, Format::Av1, crate::hdr_available), "the capability probe passes a PQ signal");
    // The panel and the summary offer the effective encoder's profile, not the machine's:
    // no Main 10 promise behind an export that cannot keep it.
    let offered = software.summary(1440, 1080, FrameRate::FPS_24, 48_000, FrameRate::FPS_24.tick_of(1)).video;
    assert!(offered.contains("AV1 Main (software encoder)") && !offered.contains("Main 10"), "{offered}");
    let e = software.validate().unwrap_err();
    assert!(e.to_string().contains("HDR AV1 export requires the hardware encoder"), "{e}");
    assert!(e.to_string().contains("square pixels"), "{e}");
    assert!(e.to_string().contains("export as SDR"), "{e}");
    // Reported by validation before the export starts: the forced software factory, which the
    // encoder walk would reach later, must say exactly the same thing, never a different one.
    let late = crate::encoders::av1_factory(Format::Av1, 64, 64, FrameRate::FPS_24, &software)
        .and_then(|r| r.err())
        .expect("the software factory rejects the HDR export");
    assert_eq!(late.to_string(), e.to_string(), "the software factory reports the same limitation");
    // Constant quality is the software encoder's too, with its own instruction. Exporting as
    // SDR is not offered here: CRF is rejected on this machine whatever the signal.
    let crf = ExportSettings { bitrate_mode: BitrateMode::Crf, ..base.clone() };
    let e = crf.validate().unwrap_err();
    assert!(e.to_string().contains("HDR AV1 export requires the hardware encoder"), "{e}");
    assert!(e.to_string().contains("no CRF mode"), "{e}");
    assert!(!e.to_string().contains("export as SDR"), "{e}");
    // Both causes together name both settings, and likewise offer no SDR alternative.
    let both = ExportSettings { pixel_aspect: Some((4, 3)), bitrate_mode: BitrateMode::Crf, ..base.clone() };
    let e = both.validate().unwrap_err();
    assert!(e.to_string().contains("square pixels"), "{e}");
    assert!(e.to_string().contains("CRF"), "{e}");
    assert!(!e.to_string().contains("export as SDR"), "{e}");

    // Square pixels with a bitrate mode: the hardware encoder runs and HDR passes this gate.
    let hardware = base.clone();
    assert!(hardware.av1_uses_hardware());
    assert!(hardware.av1_writes_hdr());
    assert!(hardware.validate().is_ok(), "{:?}", hardware.validate().err());
    // SDR asked for keeps the software path: no HDR is promised, so nothing is rejected.
    let sdr = ExportSettings { sdr: true, ..software };
    assert!(sdr.validate().is_ok(), "{:?}", sdr.validate().err());
    // CRF with those same settings (non-square pixels, SDR) is the software encoder's too: the
    // hardware encoder is not the effective one, so CRF must be accepted here, not rejected
    // merely because a hardware encoder exists on this machine.
    let sdr_crf = ExportSettings { bitrate_mode: BitrateMode::Crf, ..sdr };
    assert!(sdr_crf.validate().is_ok(), "{:?}", sdr_crf.validate().err());
    let offered = sdr_crf.summary(1440, 1080, FrameRate::FPS_24, 48_000, FrameRate::FPS_24.tick_of(1)).video;
    assert!(offered.contains("AV1 Main (software encoder)") && offered.contains("CRF"), "{offered}");
}

/// A software AV1 export is a real MP4 stream, not just muxed packets: every sample decodes
/// with the AV1 decoder at the sequence size, and its luma matches the source matte's.
#[test]
fn av1_export_decodes_every_frame_with_the_source_luma() {
    let (w, h) = (160u32, 96u32);
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], w, h, None);
    let sc = Scratch::new("av1-decode");
    let out_path = sc.path("x.mp4");
    let mut s = ExportSettings { format: Format::Av1, path: out_path.clone(), include_audio: false, ..Default::default() };
    s.range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(3)));
    assert_eq!(export(&p, seq, &s, &m, &Progress::default()).unwrap().frames, 3);

    // The luma the encoder was fed: the source frame the export renders, through the export's
    // own RGBA -> limited-range BT.709 4:2:0 conversion.
    let item = p.sequence(seq).unwrap().video_tracks[0].items[0].item;
    let rgba = m.0.get(&item).unwrap().video_frame(FrameRequest::full(Tick::ZERO)).unwrap().to_rgba8();
    let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
    rgba_to_yuv420_8(&rgba, w as usize, h as usize, &mut y, &mut u, &mut v);
    let want = y[0];

    let data = std::fs::read(&out_path).unwrap();
    let mp4 = filmcraft_isobmff::open(&data).unwrap();
    assert_eq!(mp4.tracks.len(), 1);
    assert_eq!(mp4.tracks[0].samples.len(), 3, "one sample per exported frame");
    let mut decoder = craft_video::av1::decode::Decoder::new();
    let mut pictures = Vec::new();
    for i in 0..mp4.tracks[0].samples.len() {
        let sample = mp4.read_sample(&data, 0, i).unwrap();
        pictures.extend(decoder.decode(&sample).unwrap());
    }
    pictures.extend(decoder.flush());
    assert_eq!(pictures.len(), 3, "every muxed sample decoded to one shown frame");
    for (i, pic) in pictures.iter().enumerate() {
        assert_eq!((pic.width, pic.height), (w, h), "frame {i}");
        for (x, row) in [(0, 0), (w / 2, h / 2), (w - 1, h - 1)] {
            let got = pic.planes[0][(row * w + x) as usize];
            assert!(got.abs_diff(want.into()) <= 6, "frame {i} luma at {x},{row}: {got} vs source {want}");
        }
        // The whole decoded luma plane against the source plane the encoder was fed: a PSNR
        // floor over every pixel, not only the sampled points above.
        assert_eq!(pic.planes[0].len(), y.len(), "frame {i} luma plane size");
        let mse = pic.planes[0]
            .iter()
            .zip(&y)
            .map(|(got, want)| {
                let d = f64::from(*got) - f64::from(*want);
                d * d
            })
            .sum::<f64>()
            / y.len() as f64;
        let psnr = if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0 * 255.0 / mse).log10() };
        assert!(psnr >= 30.0, "frame {i} luma PSNR {psnr:.2} dB is below the 30 dB floor (mse {mse:.3})");
    }
}

#[test]
fn h265_is_a_format_that_needs_a_registered_encoder() {
    use std::sync::atomic::{AtomicBool, Ordering};
    // names, ids, files and serialized settings
    for name in ["hevc", "H.265", "h265", "HVC1", "x265"] {
        assert_eq!(Format::from_name(name), Some(Format::Hevc), "{name}");
    }
    assert_eq!(Format::from_name(Format::Hevc.id()), Some(Format::Hevc));
    assert_eq!((Format::Hevc.extension(), Format::Hevc.label()), ("mp4", "H.265 (HEVC)"));
    assert!(Format::ALL.contains(&Format::Hevc) && Format::ALL.len() == 23);
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "hevc"})).unwrap();
    assert_eq!(s.format, Format::Hevc);
    assert_eq!(serde_json::to_value(&s).unwrap()["format"], "hevc");

    // it is H.264's family: MP4 with AAC, or QuickTime; the same size estimate
    let h = ExportSettings { format: Format::Hevc, ..Default::default() };
    assert_eq!((h.audio_codec(), h.extension()), (AudioCodec::Aac, "mp4"));
    assert_eq!(ExportSettings { multiplexer: Multiplexer::Mov, ..h.clone() }.extension(), "mov");
    // 10 s of 20 Mbps video + 320 kbps AAC ≈ 25.4 MB, like H.264
    let b = h.estimate_bytes(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!((b as f64 - 25.4e6).abs() < 0.2e6, "{b}");
    let summary = h.summary(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert_eq!(summary.format, "H.265 (HEVC) (MP4)");
    assert!(summary.video.contains("HEVC Main") && summary.video.contains("Target 20.00 Mbps"), "{}", summary.video);

    // a hardware encoder has one pass
    let e = ExportSettings { bitrate_mode: BitrateMode::Vbr2Pass, ..h.clone() }.validate().unwrap_err();
    assert!(e.to_string().contains("two-pass"), "{e}");
    assert!(ExportSettings { bitrate_mode: BitrateMode::Cbr, ..h.clone() }.validate().is_ok());
    let e = ExportSettings { bitrate_mode: BitrateMode::Crf, ..h.clone() }.validate().unwrap_err();
    assert!(e.to_string().contains("CRF"), "{e}");

    // formats with a built-in encoder are always available; this one only when a registered probe says so
    assert!(Format::ALL.iter().filter(|f| f.has_builtin_encoder()).all(|f| available(*f)));
    assert!(!Format::Hevc.has_builtin_encoder());
    static HERE: AtomicBool = AtomicBool::new(false);
    fn probe() -> bool {
        HERE.load(Ordering::SeqCst)
    }
    // Serialised with the other probe tests; the guard clears HERE on exit, even a panic's.
    let _probes = crate::registry::ProbeTestGuard::hold(&[&HERE]);
    assert!(!available(Format::Hevc), "nothing registered an encoder for it");
    // and an export says so, honestly
    let (p, seq, m) = matte([0.0, 0.0, 1.0, 1.0], 160, 90, None);
    let sc = Scratch::new("h265-missing");
    let err = export(&p, seq, &ExportSettings { path: sc.path("x.mp4"), include_audio: false, ..h.clone() }, &m, &Progress::default()).unwrap_err().to_string();
    assert!(err.contains("H.265") && err.contains("encoder not available"), "{err}");
    register_format_probe(Format::Hevc, probe);
    register_format_probe(Format::Hevc, probe); // the same probe twice is harmless
    assert!(!available(Format::Hevc));
    HERE.store(true, Ordering::SeqCst);
    assert!(available(Format::Hevc));
}

#[test]
fn extreme_bitrates_do_not_overflow_resolution() {
    let s = ExportSettings { bitrate_kbps: u32::MAX, adaptive_bitrate: None, ..Default::default() };
    let resolved = s.resolve(1920, 1080, FrameRate::FPS_30, 48_000);
    assert_eq!(resolved.target_kbps, u32::MAX);
    assert_eq!(resolved.max_kbps, u32::MAX);
}

#[test]
fn extreme_bitrates_do_not_overflow_encoder_setup() {
    for max_bitrate_kbps in [None, Some(u32::MAX)] {
        let settings = ExportSettings { bitrate_kbps: u32::MAX, max_bitrate_kbps, ..Default::default() };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::h264_factory(Format::H264, 64, 36, FrameRate::FPS_24, &settings)));
        assert!(result.is_ok(), "an extreme bitrate must return an encoder result without overflowing its fallback");
        assert!(result.unwrap().unwrap().is_err(), "an unrepresentable encoder buffer rate must be rejected");
    }
}

#[test]
fn tiff_size_estimate_tracks_alpha_and_real_output() {
    let (project, sequence, sources) = matte([0.0, 0.0, 1.0, 0.5], 320, 180, None);
    let rate = FrameRate::FPS_24;
    let duration = rate.tick_of(1);
    for alpha in [false, true] {
        let dir = Scratch::new(&format!("tiff-size-{alpha}"));
        let mut settings = ExportSettings { format: Format::TiffSequence, path: dir.path("frame.tif"), alpha, ..Default::default() };
        settings.range = Some(TimeRange::new(Tick::ZERO, duration));
        settings.validate().unwrap();

        let expected = 320_u64 * 180 * if alpha { 4 } else { 3 };
        let summary = settings.summary(320, 180, rate, 48_000, duration);
        assert_eq!(summary.estimated_bytes, expected, "alpha={alpha}");
        assert_eq!(settings.estimate_bytes(320, 180, rate, 48_000, duration), expected);
        let result = export(&project, sequence, &settings, &sources, &Progress::default()).unwrap();
        assert_eq!(result.frames, 1);
        let paths = files_in(&dir.0);
        assert_eq!(paths.len(), 1, "{paths:?}");
        let actual_bytes = std::fs::metadata(dir.0.join(&paths[0])).unwrap().len();
        assert!(actual_bytes.abs_diff(summary.estimated_bytes) < 1024, "alpha={alpha}: estimate={} actual={actual_bytes}", summary.estimated_bytes);
    }

    // Other uncompressed formats already have the correct channel policy.
    for format in [Format::BmpSequence, Format::TgaSequence] {
        let rgb = ExportSettings { format, alpha: false, ..Default::default() };
        let rgba = ExportSettings { format, alpha: true, ..Default::default() };
        assert_eq!(rgb.estimate_bytes(320, 180, rate, 48_000, duration), 320 * 180 * 3);
        let expected = if format == Format::BmpSequence { 3 } else { 4 };
        assert_eq!(rgba.estimate_bytes(320, 180, rate, 48_000, duration), 320 * 180 * expected);
    }
}

#[test]
fn gpu_rendering_is_off_by_default() {
    assert_eq!(ExportSettings::default().gpu_rendering, crate::GpuRendering::Off);
    // settings saved before the field existed get the default too
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "h264"})).unwrap();
    assert_eq!(s.gpu_rendering, crate::GpuRendering::Off);
    let auto: ExportSettings = serde_json::from_value(serde_json::json!({"format": "h264", "gpuRendering": "auto"})).unwrap();
    assert_eq!(auto.gpu_rendering, crate::GpuRendering::Auto);
}

/// Brief large peaks over a quiet bed exercise loudness lost during limiter release.
struct CrestSource(filmcraft_media::SharedSource, Arc<std::sync::atomic::AtomicUsize>);
impl MediaSource for CrestSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.0.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.1.fetch_add(1, Ordering::Relaxed);
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                let at = start + i as i64;
                let phase = at.rem_euclid(sample_rate as i64 / 4);
                let amplitude = if phase < sample_rate as i64 / 500 { 0.9 } else { 0.08 };
                amplitude * (std::f32::consts::TAU * 1000.0 * at as f32 / sample_rate as f32).sin()
            })
            .collect();
        Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![samples.clone(), samples] })
    }
}

#[test]
fn loudness_normalization_corrects_limiter_loss_and_bounds_impossible_targets() {
    use std::cell::Cell;
    let (p, seq, mut sources) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for source in sources.0.values_mut() {
        *source = Arc::new(CrestSource(source.clone(), reads.clone()));
    }
    let range = TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND));
    let mut settings = ExportSettings::default();
    settings.effects.loudness = LoudnessNormalization { enabled: true, target_lufs: -14.0, true_peak_dbtp: -2.0 };
    for target in [-14.0, 2.0] {
        settings.effects.loudness.target_lufs = target;
        let mut audio = audio_out::AudioOut::new(p.clone(), seq, &settings, range).unwrap();
        let chunks = Cell::new(0);
        audio
            .measure(&settings, &sources, &|| {
                chunks.set(chunks.get() + 1);
                false
            })
            .unwrap();
        let report = audio.loudness.unwrap();
        let result = audio.rest(&sources).unwrap();
        let (integrated, peak) = lufs(&result, 48_000);
        eprintln!("target {target}: output {integrated:.3} LUFS, {peak:.3} dBTP, gain {:.3}, chunks {}", report.gain_db, chunks.get());
        assert!(chunks.get() <= 5, "one raw pass plus at most four limited trials");
        assert_eq!(result[0].len(), 48_000, "measuring must rewind output and limiter latency");
        assert!(peak <= -1.8, "limiting must remain enabled: {peak}");
        if target == -14.0 {
            assert!((integrated - target).abs() < 0.15, "achieved {integrated}");
            assert!(report.gain_db > target - report.measured_lufs + 0.3, "fixture must require limiter correction");
        } else {
            assert!(integrated < target - 1.0, "impossible target sacrifices loudness, not peak ceiling");
        }
    }
    // Cancel after raw measurement and one limited trial, before further refinement.
    // Record source reads at cancellation to prove no further mixing occurs.
    let mut audio = audio_out::AudioOut::new(p, seq, &settings, range).unwrap();
    let chunks = Cell::new(0);
    let reads_at_cancel = Cell::new(None);
    let cancel = || {
        chunks.set(chunks.get() + 1);
        if chunks.get() > 2 {
            reads_at_cancel.set(Some(reads.load(Ordering::Relaxed)));
            true
        } else {
            false
        }
    };
    assert!(matches!(audio.measure(&settings, &sources, &cancel), Err(ExportError::Cancelled)));
    assert_eq!(chunks.get(), 3);
    assert_eq!(reads_at_cancel.get(), Some(reads.load(Ordering::Relaxed)));
}

/// A 4 s sequence whose audio clip (Studio Reverb on it) reads through [`CrestSource`], which
/// counts the source `audio()` reads.
fn store_fixture() -> (Arc<Project>, ItemId, SourceMap, Arc<std::sync::atomic::AtomicUsize>) {
    let mut p = Project::new("store");
    let r = filmcraft_time::FrameRate::FPS_24;
    let dur = Tick(4 * TICKS_PER_SECOND);
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let g = GeneratorSource::new(Generator::Tone { hz: 440.0, db: -6.0 }, 64, 36, r, dur);
    let info = g.info().clone();
    let item = p.add_item(
        "tone",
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
    let mut sources = SourceMap::default();
    sources.0.insert(item, Arc::new(CrestSource(Arc::new(g), reads.clone())) as Arc<dyn MediaSource>);
    let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 36, frame_rate: r, ..Default::default() }, 1, 1, None);
    let mut clip = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(96)), r).unwrap();
    clip.effects.extend(filmcraft_project::find_effect("studio_reverb").map(|d| d.instance()));
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(clip);
    (Arc::new(p), seq, sources, reads)
}

/// The export range of the store tests: 3.5 s, so four measuring chunks (the last one short).
fn store_range() -> TimeRange {
    TimeRange::new(Tick::ZERO, Tick(7 * TICKS_PER_SECOND / 2))
}

/// Loudness Normalization on (-14 LUFS, -2 dBTP) with `channels` output channels.
fn loudness_settings(channels: u32) -> ExportSettings {
    let mut settings = ExportSettings::default();
    settings.audio.channels = channels;
    settings.effects.loudness = LoudnessNormalization { enabled: true, target_lufs: -14.0, true_peak_dbtp: -2.0 };
    settings
}

/// The bit patterns of planar samples, so comparisons are exact (NaN and -0.0 included).
fn planar_bits(planar: &[Vec<f32>]) -> Vec<Vec<u32>> {
    planar.iter().map(|c| c.iter().map(|v| v.to_bits()).collect()).collect()
}

/// `measure`, then the output in one `rest` (or `pull`s of `chunk` samples).
fn export_audio(
    f: &(Arc<Project>, ItemId, SourceMap, Arc<std::sync::atomic::AtomicUsize>),
    settings: &ExportSettings,
    chunk: Option<usize>,
    configure: impl FnOnce(&mut audio_out::AudioOut),
    between: impl FnOnce(),
) -> Vec<Vec<f32>> {
    let (p, seq, sources, _) = f;
    let mut audio = audio_out::AudioOut::new(p.clone(), *seq, settings, store_range()).unwrap();
    configure(&mut audio);
    audio.measure(settings, sources, &|| false).unwrap();
    between();
    let Some(chunk) = chunk else {
        return audio.rest(sources).unwrap();
    };
    let mut out: Vec<Vec<f32>> = Vec::new();
    while audio.remaining() > 0 {
        let until = audio.out + chunk as i64;
        if let Some(buf) = audio.pull(until, sources) {
            out.resize(buf.len(), Vec::new());
            for (o, b) in out.iter_mut().zip(buf) {
                o.extend(b);
            }
        }
    }
    out
}

/// The files in `dir`.
fn files_of(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect()
}

#[test]
fn loudness_normalization_mixes_the_range_once() {
    let f = store_fixture();
    let (p, seq, sources, reads) = &f;
    // the baseline: one plain pass over the range in the same 1 s chunks the measuring pass uses
    let mut plain = audio_out::AudioOut::new(p.clone(), *seq, &ExportSettings::default(), store_range()).unwrap();
    while plain.remaining() > 0 {
        let until = plain.out + plain.sr as i64;
        plain.pull(until, sources);
    }
    let one_pass = reads.swap(0, Ordering::Relaxed);
    assert!(one_pass > 0);

    let settings = loudness_settings(2);
    export_audio(&f, &settings, None, |_| {}, || {});
    let with_store = reads.swap(0, Ordering::Relaxed);
    export_audio(&f, &settings, None, audio_out::AudioOut::disable_store, || {});
    let without_store = reads.swap(0, Ordering::Relaxed);
    assert!(without_store > with_store, "live passes mix repeatedly: {without_store} vs {with_store}");
    assert_eq!(with_store, one_pass, "measure + rest must read the sources like one plain pass");
}

#[test]
fn loudness_mix_store_output_is_bit_identical_to_live_mixing() {
    for channels in [1, 2, 6] {
        let f = store_fixture();
        let settings = loudness_settings(channels);
        for chunk in [None, Some(1000)] {
            let live = export_audio(&f, &settings, chunk, audio_out::AudioOut::disable_store, || {});
            let stored = export_audio(&f, &settings, chunk, |_| {}, || {});
            assert_eq!(live.len(), channels as usize);
            assert_eq!(live[0].len(), 168_000);
            assert_eq!(planar_bits(&live), planar_bits(&stored), "channels={channels} chunk={chunk:?}");
        }
    }
}

#[test]
fn loudness_mix_store_falls_back_when_the_file_cannot_be_made() {
    let f = store_fixture();
    let settings = loudness_settings(2);
    let dir = Scratch::new("mixstore-missing");
    let missing = dir.0.join("not-there");
    let live = export_audio(&f, &settings, None, audio_out::AudioOut::disable_store, || {});
    let stored = export_audio(&f, &settings, None, |a| a.set_store_dir(missing.clone()), || {});
    assert_eq!(planar_bits(&live), planar_bits(&stored));
    assert!(!missing.exists());
}

#[test]
fn loudness_mix_store_falls_back_when_the_file_cannot_be_read() {
    let f = store_fixture();
    let settings = loudness_settings(2);
    let dir = Scratch::new("mixstore-truncated");
    let live = export_audio(&f, &settings, None, audio_out::AudioOut::disable_store, || {});
    let stored = export_audio(
        &f,
        &settings,
        None,
        |a| a.set_store_dir(dir.0.clone()),
        || {
            let files = files_of(&dir.0);
            assert_eq!(files.len(), 1, "{files:?}");
            std::fs::OpenOptions::new().write(true).open(&files[0]).unwrap().set_len(0).unwrap();
        },
    );
    assert_eq!(planar_bits(&live), planar_bits(&stored));
}

/// The store holds the user's programme audio: on Unix it is created readable by its owner only.
#[cfg(unix)]
#[test]
fn loudness_mix_store_file_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let f = store_fixture();
    let (p, seq, sources, _) = &f;
    let settings = loudness_settings(2);
    let dir = Scratch::new("mixstore-private");
    let mut audio = audio_out::AudioOut::new(p.clone(), *seq, &settings, store_range()).unwrap();
    audio.set_store_dir(dir.0.clone());
    audio.measure(&settings, sources, &|| false).unwrap();
    let files = files_of(&dir.0);
    assert_eq!(files.len(), 1, "{files:?}");
    let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "group/other bits set: {mode:o}");
}

#[test]
fn loudness_mix_store_file_is_removed_after_delivery_and_after_cancel() {
    let f = store_fixture();
    let (p, seq, sources, _) = &f;
    let settings = loudness_settings(2);

    // delivered: the file exists after measuring and is gone once the range has been pulled
    let dir = Scratch::new("mixstore-delivered");
    let mut audio = audio_out::AudioOut::new(p.clone(), *seq, &settings, store_range()).unwrap();
    audio.set_store_dir(dir.0.clone());
    audio.measure(&settings, sources, &|| false).unwrap();
    assert_eq!(files_of(&dir.0).len(), 1);
    audio.rest(sources).unwrap();
    assert!(files_of(&dir.0).is_empty(), "{:?}", files_of(&dir.0));

    // cancelled in the first pass, after a chunk was written
    let dir = Scratch::new("mixstore-cancelled");
    let mut audio = audio_out::AudioOut::new(p.clone(), *seq, &settings, store_range()).unwrap();
    audio.set_store_dir(dir.0.clone());
    let polls = std::cell::Cell::new(0);
    let cancel = || {
        polls.set(polls.get() + 1);
        polls.get() > 2
    };
    assert!(matches!(audio.measure(&settings, sources, &cancel), Err(ExportError::Cancelled)));
    assert!(files_of(&dir.0).is_empty(), "{:?}", files_of(&dir.0));

    // cancelled during a refinement pass
    let dir = Scratch::new("mixstore-cancelled-late");
    let mut audio = audio_out::AudioOut::new(p.clone(), *seq, &settings, store_range()).unwrap();
    audio.set_store_dir(dir.0.clone());
    let polls = std::cell::Cell::new(0);
    let cancel = || {
        polls.set(polls.get() + 1);
        polls.get() > 6
    };
    assert!(matches!(audio.measure(&settings, sources, &cancel), Err(ExportError::Cancelled)));
    assert!(files_of(&dir.0).is_empty(), "{:?}", files_of(&dir.0));
}

/// 32-bit integer and float audio in every container that takes them, read back by ffprobe (an
/// external oracle) and, where FilmCraft imports the format, by FilmCraft's own readers.
#[test]
fn thirty_two_bit_audio_in_every_container() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(-6.0));
    let dir = Scratch::new("pcm32");
    let range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 2)));
    let cases: [(Format, SampleFormat, &str, &str, &str); 8] = [
        (Format::Wav, SampleFormat::Float32, "f.wav", "pcm_f32le", "32"),
        (Format::Wav, SampleFormat::Int32, "i.wav", "pcm_s32le", "32"),
        (Format::Aiff, SampleFormat::Float32, "f.aif", "pcm_f32be", "32"),
        (Format::Aiff, SampleFormat::Int32, "i.aif", "pcm_s32be", "32"),
        (Format::ProRes, SampleFormat::Float32, "f.mov", "pcm_f32le", "32"),
        (Format::ProRes, SampleFormat::Int32, "i.mov", "pcm_s32le", "32"),
        (Format::MxfOp1a, SampleFormat::Int32, "i.mxf", "pcm_s32le", "32"),
        (Format::Flac, SampleFormat::Int32, "i.flac", "flac", "32"),
    ];
    for (format, sf, name, codec, bits) in cases {
        let path = dir.path(name);
        let mut s = ExportSettings { format, path: path.clone(), range, ..Default::default() };
        s.audio.set_sample_format(sf);
        assert!(s.supports_sample_format(sf), "{name}");
        export(&p, seq, &s, &m, &Progress::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let bytes = std::fs::read(&path).unwrap();
        // FilmCraft's own importer: the -6 dB tone at a peak of 0.5
        if !matches!(format, Format::MxfOp1a) {
            let src = filmcraft_codecs::open_bytes(name, bytes.into()).unwrap_or_else(|e| panic!("{name}: {e}"));
            let a = src.audio(0, 24_000, 48_000).unwrap();
            let peak = a.channels[0].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!((peak - 0.5).abs() < 0.01, "{name}: peak {peak}");
        }
        if let Some(j) = ffprobe_json(&["-show_streams"], &path) {
            let st = j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "audio").unwrap().clone();
            assert_eq!(st["codec_name"].as_str(), Some(codec), "{name}");
            let depth = if codec == "flac" { &st["bits_per_raw_sample"] } else { &st["bits_per_sample"] };
            assert_eq!(depth.as_str().map(str::to_string).or_else(|| depth.as_u64().map(|v| v.to_string())).as_deref(), Some(bits), "{name}");
        }
    }
    // every 32-bit file holds the same samples (float exactly, integers within one step of 2^-31)
    if let Some(ffmpeg) = filmcraft_testkit::ffmpeg_or_skip("32-bit audio") {
        let raw = |name: &str| {
            let out = std::process::Command::new(&ffmpeg)
                .args(["-v", "error", "-i", &dir.path(name), "-map", "0:a", "-f", "f32le", "-c:a", "pcm_f32le", "-"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
            out.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect::<Vec<f32>>()
        };
        let reference = raw("f.wav");
        assert_eq!(reference.len(), 24_000 * 2);
        for name in ["f.aif", "f.mov"] {
            assert!(raw(name) == reference, "{name}: float samples differ from the WAV's");
        }
        for name in ["i.wav", "i.aif", "i.mov", "i.mxf", "i.flac"] {
            let got = raw(name);
            assert_eq!(got.len(), reference.len(), "{name}");
            let worst = got.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-6, "{name}: differs by {worst}");
        }
    }
}

/// The mix is 32-bit float: 32-bit float export keeps a +6 dB tone's peaks of 2.0, integers clip
/// them at full scale.
#[test]
fn float_export_keeps_peaks_above_full_scale() {
    let (p, seq, m) = matte([0.0, 0.0, 0.0, 1.0], 64, 36, Some(6.0));
    let dir = Scratch::new("pcm-hot");
    let range = Some(TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND / 4)));
    let peak = |sf: SampleFormat, name: &str| {
        let path = dir.path(name);
        let mut s = ExportSettings { format: Format::Wav, path: path.clone(), range, ..Default::default() };
        s.audio.set_sample_format(sf);
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let src = filmcraft_codecs::open_bytes(name, std::fs::read(&path).unwrap().into()).unwrap();
        src.audio(0, 12_000, 48_000).unwrap().channels[0].iter().fold(0.0f32, |m, v| m.max(v.abs()))
    };
    let float = peak(SampleFormat::Float32, "f.wav");
    assert!((float - 2.0).abs() < 0.02, "float keeps +6 dBFS: {float}");
    for (sf, name) in [(SampleFormat::Int32, "i32.wav"), (SampleFormat::Int24, "i24.wav"), (SampleFormat::Int16, "i16.wav")] {
        let p = peak(sf, name);
        assert!(p <= 1.0 && p > 0.99, "{name} clips at full scale: {p}");
    }
}

#[test]
fn sample_formats_each_codec_and_container_stores() {
    use SampleFormat::*;
    let supported = |format: Format, codec: AudioCodec| {
        let s = ExportSettings { format, audio: AudioSettings { codec, ..Default::default() }, ..Default::default() };
        SampleFormat::ALL.iter().filter(|&&f| s.supports_sample_format(f)).copied().collect::<Vec<_>>()
    };
    assert_eq!(supported(Format::Wav, AudioCodec::Auto), [Int16, Int24, Int32, Float32]);
    assert_eq!(supported(Format::Aiff, AudioCodec::Auto), [Int16, Int24, Int32, Float32]);
    assert_eq!(supported(Format::ProRes, AudioCodec::Pcm), [Int16, Int24, Int32, Float32]);
    assert_eq!(supported(Format::MxfOp1a, AudioCodec::Auto), [Int16, Int24, Int32]);
    assert_eq!(supported(Format::MxfOpAtom, AudioCodec::Auto), [Int16, Int24, Int32]);
    assert_eq!(supported(Format::Flac, AudioCodec::Auto), [Int16, Int24, Int32]);
    assert_eq!(supported(Format::ProRes, AudioCodec::Flac), [Int16, Int24, Int32]);
    assert!(supported(Format::H264, AudioCodec::Auto).is_empty(), "MP4 is AAC");
    assert!(supported(Format::Mp3, AudioCodec::Auto).is_empty(), "MP3 has no sample size");
    // `bits` rounds down to a size; `float` only with 32
    let fmt = |bits, float| AudioSettings { bits, float, ..Default::default() }.sample_format();
    assert_eq!(
        [fmt(0, false), fmt(20, false), fmt(24, false), fmt(31, false), fmt(32, false), fmt(64, false), fmt(32, true)],
        [Int16, Int16, Int24, Int24, Int32, Int32, Float32]
    );
}

/// Hostile or contradictory settings (CLI, control channel, MCP, old presets) are errors, never
/// a panic or a silently different file.
#[test]
fn unsupported_sample_formats_are_refused() {
    let refused = |format: Format, codec: AudioCodec, bits: u16, float: bool| {
        let s = ExportSettings { format, path: "x".into(), audio: AudioSettings { codec, bits, float, ..Default::default() }, ..Default::default() };
        s.validate().err().map(|e| e.to_string())
    };
    assert!(refused(Format::Wav, AudioCodec::Auto, 24, true).is_some_and(|e| e.contains("32")));
    assert!(refused(Format::Flac, AudioCodec::Auto, 32, true).is_some_and(|e| e.contains("FLAC")));
    assert!(refused(Format::ProRes, AudioCodec::Flac, 32, true).is_some_and(|e| e.contains("FLAC")));
    assert!(refused(Format::MxfOp1a, AudioCodec::Auto, 32, true).is_some_and(|e| e.contains("MXF")));
    for (format, codec) in [(Format::Wav, AudioCodec::Auto), (Format::Aiff, AudioCodec::Auto), (Format::ProRes, AudioCodec::Pcm)] {
        assert_eq!(refused(format, codec, 32, true), None, "{format:?}");
    }
    assert_eq!(refused(Format::Flac, AudioCodec::Auto, 32, false), None);
    assert_eq!(refused(Format::MxfOp1a, AudioCodec::Auto, 32, false), None);
    // AAC has no sample size: the PCM / FLAC choice is ignored, as before
    assert_eq!(refused(Format::H264, AudioCodec::Auto, 32, true), None);
    // no audio, nothing to refuse
    let s = ExportSettings {
        format: Format::MxfOp1a,
        include_audio: false,
        audio: AudioSettings { bits: 32, float: true, ..Default::default() },
        ..Default::default()
    };
    assert!(s.validate().is_ok());
}

#[test]
fn sample_format_settings_round_trip_summary_and_estimate() {
    let s: ExportSettings = serde_json::from_value(serde_json::json!({"format": "wav", "audio": {"bits": 32, "float": true}})).unwrap();
    assert_eq!(s.audio.sample_format(), SampleFormat::Float32);
    let back: ExportSettings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(back.audio.sample_format(), SampleFormat::Float32);
    // settings saved before 32-bit audio read integers
    let old: AudioSettings = serde_json::from_value(serde_json::json!({"bits": 24})).unwrap();
    assert_eq!((old.float, old.sample_format()), (false, SampleFormat::Int24));
    let sum = |sf: SampleFormat, format: Format| {
        let mut s = ExportSettings { format, ..Default::default() };
        s.audio.set_sample_format(sf);
        (
            s.summary(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).audio,
            s.estimate_bytes(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)),
        )
    };
    let (f, f_bytes) = sum(SampleFormat::Float32, Format::Wav);
    assert!(f.starts_with("Uncompressed 32-bit float PCM, 48000 Hz"), "{f}");
    let (i, _) = sum(SampleFormat::Int32, Format::Wav);
    assert!(i.starts_with("Uncompressed 32-bit PCM"), "{i}");
    let (_, i16_bytes) = sum(SampleFormat::Int16, Format::Wav);
    assert!(f_bytes > i16_bytes * 19 / 10 && f_bytes < i16_bytes * 21 / 10, "{f_bytes} vs {i16_bytes}");
    let (flac, _) = sum(SampleFormat::Int32, Format::Flac);
    assert!(flac.starts_with("FLAC (lossless) 32-bit"), "{flac}");
}

/// FilmCraft imports its own 32-bit FLAC (symphonia rejected the frame header's 32-bit size code
/// as reserved: "unsupported media"), at full scale and with noise, sample for sample.
#[test]
fn own_importer_reads_32_bit_flac_at_full_scale() {
    let n = 20_000usize;
    let mut seed = 7u64;
    let noise: Vec<i32> = (0..n)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u32 as i32
        })
        .collect();
    let extremes: Vec<i32> = (0..n).map(|i| if i % 3 == 0 { i32::MAX } else { i32::MIN + 1 }).collect();
    for level in [0u8, 5, 8] {
        let mut enc =
            craft_audio::flac::Encoder::new(craft_audio::flac::EncoderConfig { level, ..craft_audio::flac::EncoderConfig::new(48_000, 2, 32) }).unwrap();
        let mut file = enc.header(&[]);
        file.extend(enc.encode(&[&extremes, &noise]).unwrap());
        file.extend(enc.finish());
        let at = craft_audio::flac::STREAMINFO_OFFSET as usize;
        file[at..at + 34].copy_from_slice(&enc.streaminfo());
        let src = filmcraft_codecs::open_bytes("x.flac", file.into()).unwrap_or_else(|e| panic!("level {level}: {e}"));
        let a = src.audio(0, n, 48_000).unwrap();
        for (c, want) in [&extremes, &noise].iter().enumerate() {
            let got = &a.channels[c];
            assert_eq!(got.len(), n, "level {level} channel {c}");
            for (i, (&g, &w)) in got.iter().zip(want.iter()).enumerate() {
                let w = (f64::from(w) / 2_147_483_648.0) as f32;
                assert!((g - w).abs() <= 1e-6, "level {level} channel {c} sample {i}: {g} vs {w}");
            }
        }
    }
}

/// What the project's own Matroska reader finds in `bytes`: the segment duration in seconds, the
/// first timestamp (ns) of the video and of the audio track, and the audio track's CodecPrivate.
fn mkv_facts(bytes: &[u8]) -> (f64, i64, i64, Vec<u8>) {
    let mut d = craft_media::matroska::Demuxer::from_slice(bytes).unwrap();
    let duration = d.duration_ns().map_or(0.0, |n| n as f64 / 1e9);
    let kinds: Vec<_> = d.tracks().iter().map(|t| (t.kind, t.codec_private.clone())).collect();
    let (mut v, mut a) = (None, None);
    while let Some(p) = d.next_packet().unwrap() {
        let slot = if kinds[p.track].0 == craft_media::matroska::TrackKind::Video { &mut v } else { &mut a };
        // blocks of a track come in decoding order: the earliest presentation time is not always the first
        *slot = Some(slot.map_or(p.pts_ns, |old: i64| old.min(p.pts_ns)));
    }
    let private = kinds.iter().find(|k| k.0 == craft_media::matroska::TrackKind::Audio).map(|k| k.1.clone()).unwrap_or_default();
    (duration, v.unwrap_or(i64::MIN), a.unwrap_or(i64::MIN), private)
}

/// A one-second export must hold one second of audio: the reader pads what it is asked for, so ask
/// for more and check that what follows the second is silence, and that the tone fills the second.
fn assert_one_second_of_audio(src: &dyn filmcraft_media::MediaSource, label: &str, tolerance: usize) {
    let a = src.audio(0, 96_000, 48_000).unwrap();
    let c = &a.channels[0];
    assert!(c[..48_000 - tolerance].iter().filter(|v| v.abs() > 0.05).count() > 20_000, "{label}: the tone fills the first second");
    assert!(c[48_000 + tolerance..].iter().all(|v| v.abs() < 1e-3), "{label}: nothing but silence after the first second");
}

/// Matroska export with uncompressed PCM audio, read back by FilmCraft's own demuxer and by
/// ffprobe. MKV has no DNxHR/APV.
#[test]
fn matroska_export_muxes_pcm_audio() {
    let (p, seq, m) = matte([0.2, 0.4, 0.8, 1.0], 320, 180, Some(-6.0));
    let dir = Scratch::new("mkv-export");
    let path = dir.path("out.mkv");
    let range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(24)));
    let audio = AudioSettings { codec: AudioCodec::Pcm, ..Default::default() };
    let s = ExportSettings { format: Format::H264, multiplexer: Multiplexer::Mkv, audio, path: path.clone(), range, ..Default::default() };
    assert_eq!((s.extension(), s.audio_codec()), ("mkv", AudioCodec::Pcm));
    let summary = s.summary(320, 180, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND));
    assert!(summary.format.contains("Matroska"), "{}", summary.format);
    assert!(summary.audio.contains("PCM") && !summary.audio.contains("AAC"), "{}", summary.audio);
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], &[0x1A, 0x45, 0xDF, 0xA3], "an EBML header");
    // the project's own reader finds both tracks and exactly one second of samples
    let (duration, video_start, audio_start, _) = mkv_facts(&bytes);
    assert!((duration - 1.0).abs() < 0.05, "one second long, got {duration}");
    assert_eq!((video_start, audio_start), (0, 0), "both tracks start at 0");
    let src = filmcraft_codecs::open_bytes("out.mkv", bytes.into()).unwrap();
    assert_one_second_of_audio(&*src, "pcm", 64);
    if let Some(j) = ffprobe_json(&["-show_format", "-show_streams"], &path) {
        let streams = j["streams"].as_array().unwrap();
        let v = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
        let au = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
        assert_eq!((v["codec_name"].as_str(), v["width"].as_u64(), v["height"].as_u64()), (Some("h264"), Some(320), Some(180)));
        assert_eq!((au["codec_name"].as_str(), au["sample_rate"].as_str(), au["channels"].as_u64()), (Some("pcm_s16le"), Some("48000"), Some(2)));
        assert_eq!(j["format"]["format_name"].as_str(), Some("matroska,webm"));
        let d: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
        assert!((d - 1.0).abs() < 0.05, "ffprobe: one second long, got {d}");
    }
}

/// Matroska's audio is not fixed to PCM: Auto picks AAC (like MP4) and FLAC is selectable, each
/// encoded and read back by the project's demuxer and ffprobe.
#[test]
fn matroska_audio_selects_aac_flac_and_pcm() {
    let (p, seq, m) = matte([0.2, 0.4, 0.8, 1.0], 320, 180, Some(-6.0));
    let range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(24)));
    for (label, codec, want) in [("auto", AudioCodec::Auto, "aac"), ("aac", AudioCodec::Aac, "aac"), ("flac", AudioCodec::Flac, "flac")] {
        let dir = Scratch::new(&format!("mkv-audio-{label}"));
        let path = dir.path("out.mkv");
        let audio = AudioSettings { codec, ..Default::default() };
        let s = ExportSettings { format: Format::H264, multiplexer: Multiplexer::Mkv, audio, path: path.clone(), range, ..Default::default() };
        assert_eq!(s.audio_codec(), if codec == AudioCodec::Flac { AudioCodec::Flac } else { AudioCodec::Aac }, "{label}");
        let summary = s.summary(320, 180, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND));
        assert_eq!(summary.audio.contains("AAC"), want == "aac", "{label}: {}", summary.audio);
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], &[0x1A, 0x45, 0xDF, 0xA3], "{label}: an EBML header");
        let (duration, video_start, audio_start, private) = mkv_facts(&bytes);
        assert!((duration - 1.0).abs() < 0.1, "{label}: one second long, got {duration}");
        assert_eq!(video_start, 0, "{label}: the first picture is at 0");
        assert!(audio_start.abs() < 50_000_000, "{label}: the audio starts with the picture, not {audio_start} ns after it");
        if codec == AudioCodec::Flac {
            // the track header is written before the first sample: its STREAMINFO must be valid as it
            // stands (no frame sizes, no sample count and no MD5 of an empty stream)
            let body = &private[8..42];
            assert!(body[4..10].iter().all(|b| *b == 0) && body[18..34].iter().all(|b| *b == 0), "{label}: STREAMINFO says unknown, {body:?}");
        }
        let src = filmcraft_codecs::open_bytes("out.mkv", bytes.into()).unwrap();
        assert_eq!(src.audio(0, 100, 48_000).unwrap().channels.len(), 2, "{label}");
        assert_one_second_of_audio(&*src, label, 4_096);
        if let Some(j) = ffprobe_json(&["-show_streams", "-show_format"], &path) {
            let au = j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "audio").unwrap();
            assert_eq!(au["codec_name"].as_str(), Some(want), "{label}");
            let d: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
            assert!((d - 1.0).abs() < 0.05, "{label}: ffprobe says {d} s");
        }
    }
}

/// The AAC priming is the track's codec delay, not a delay in the sound: the first audible sample
/// must land where the MP4's does, not 21 ms (about 1,010 samples) later.
#[test]
fn matroska_aac_audio_starts_where_mp4_does() {
    let (p, seq, m) = matte([0.2, 0.4, 0.8, 1.0], 320, 180, Some(-6.0));
    let dir = Scratch::new("mkv-aac-start");
    let range = Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(24)));
    let mut starts = Vec::new();
    for (mux, name) in [(Multiplexer::Mp4, "ref.mp4"), (Multiplexer::Mkv, "out.mkv")] {
        let path = dir.path(name);
        let audio = AudioSettings { codec: AudioCodec::Aac, ..Default::default() };
        let s = ExportSettings { format: Format::H264, multiplexer: mux, audio, path: path.clone(), range, ..Default::default() };
        export(&p, seq, &s, &m, &Progress::default()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let src = filmcraft_codecs::open_bytes(name, bytes.into()).unwrap();
        let a = src.audio(0, 48_000, 48_000).unwrap();
        let first = a.channels[0].iter().position(|v| v.abs() > 0.01).unwrap_or(usize::MAX);
        starts.push(first);
    }
    assert!(starts[0] != usize::MAX && starts[1] != usize::MAX, "both tracks have sound: {starts:?}");
    assert!(
        starts[0].abs_diff(starts[1]) <= 64,
        "the MKV's sound starts at sample {} and the MP4's at {}, a {} sample difference",
        starts[1],
        starts[0],
        starts[0].abs_diff(starts[1])
    );
}

/// What Matroska cannot carry is refused before any frame is rendered; every audio codec it can
/// carry is accepted. MP3 has no Matroska mapping: it is refused by `validate`, before any file is
/// created, not when the muxer is opened.
#[test]
fn matroska_rejects_unsupported_video_and_audio_and_accepts_compatible_audio() {
    let mkv = |format, audio| ExportSettings { format, multiplexer: Multiplexer::Mkv, audio, ..Default::default() };
    let e = mkv(Format::DnxHr, AudioSettings::default()).validate().unwrap_err().to_string();
    assert!(e.contains("Matroska") && e.contains("DNxHR"), "{e}");
    let e = mkv(Format::Apv, AudioSettings::default()).validate().unwrap_err().to_string();
    assert!(e.contains("Matroska"), "{e}");
    assert!(mkv(Format::H264, AudioSettings::default()).validate().is_ok());
    assert!(mkv(Format::H264, AudioSettings { codec: AudioCodec::Aac, ..Default::default() }).validate().is_ok());
    assert!(mkv(Format::H264, AudioSettings { codec: AudioCodec::Flac, ..Default::default() }).validate().is_ok());
    assert!(mkv(Format::ProRes, AudioSettings { codec: AudioCodec::Pcm, ..Default::default() }).validate().is_ok());
    assert!(mkv(Format::Mjpeg, AudioSettings { codec: AudioCodec::Pcm, ..Default::default() }).validate().is_ok());
    let e = mkv(Format::H264, AudioSettings { codec: AudioCodec::Mp3, ..Default::default() }).validate().unwrap_err().to_string();
    assert!(e.contains("MP3") && e.contains("Matroska") && e.contains("AAC, FLAC or PCM"), "{e}");
    // without audio there is nothing to refuse
    let mut silent = mkv(Format::H264, AudioSettings { codec: AudioCodec::Mp3, ..Default::default() });
    silent.include_audio = false;
    assert!(silent.validate().is_ok());
    // and the refusal comes before a file is made, so an existing file survives it
    let dir = Scratch::new("mkv-mp3");
    let path = dir.path("keep.mkv");
    std::fs::write(&path, b"precious").unwrap();
    let (p, seq, m) = matte([0.2, 0.4, 0.8, 1.0], 64, 36, Some(-6.0));
    let mut s = mkv(Format::H264, AudioSettings { codec: AudioCodec::Mp3, ..Default::default() });
    s.path = path.clone();
    assert!(export(&p, seq, &s, &m, &Progress::default()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"precious");
}

/// A Multiplexer left over from another format must not steer an export it is hidden for: Matroska
/// on WAV used to resolve Auto audio to AAC and name the file `.mkv`-like in the summary.
#[test]
fn a_leftover_multiplexer_does_not_steer_other_formats() {
    let with = |format, multiplexer| ExportSettings { format, multiplexer, ..Default::default() };
    for format in [Format::Wav, Format::Flac, Format::Mp3, Format::DnxHr, Format::Apv, Format::MxfOp1a, Format::PngSequence, Format::Gif] {
        let s = with(format, Multiplexer::Mkv);
        let plain = with(format, Multiplexer::Mov);
        assert_ne!(s.effective_multiplexer(), Multiplexer::Mkv, "{format:?}");
        assert_eq!(s.audio_codec(), plain.audio_codec(), "{format:?}: the audio codec");
        assert_eq!(s.extension(), plain.extension(), "{format:?}: the extension");
        let sum = |x: &ExportSettings| x.summary(64, 36, FrameRate::FPS_24, 48_000, Tick(TICKS_PER_SECOND)).format;
        assert!(!sum(&s).contains("Matroska"), "{format:?}: {}", sum(&s));
        // the derived values ignore it; an explicit Matroska request on such a format is still refused
        assert!(s.validate().is_err(), "{format:?}: explicit Matroska is refused");
    }
    // the formats that do write Matroska keep it
    for format in [Format::H264, Format::Hevc, Format::Av1, Format::ProRes, Format::Mjpeg] {
        assert_eq!(with(format, Multiplexer::Mkv).effective_multiplexer(), Multiplexer::Mkv, "{format:?}");
    }
    // a choice the format does not offer reads as the one it does: what the combo shows
    assert_eq!(with(Format::ProRes, Multiplexer::Mp4).effective_multiplexer(), Multiplexer::Mov);
    assert_eq!(with(Format::Mjpeg, Multiplexer::Mp4).effective_multiplexer(), Multiplexer::Mov);
    assert_eq!(with(Format::Av1, Multiplexer::Mov).effective_multiplexer(), Multiplexer::Mp4);
    assert_eq!(with(Format::H264, Multiplexer::Mov).effective_multiplexer(), Multiplexer::Mov);
}

#[test]
fn cqp_validation_rejection_and_summary() {
    // Serialised with the other probe tests (no flags of its own: the probes below always say yes).
    let _probes = crate::registry::ProbeTestGuard::hold(&[]);
    // 1. "cqp" round-trips through serde
    let json_str = r#"{"bitrateMode":"cqp","qp":28,"multipass":true,"spatialAq":true,"lookahead":16}"#;
    let s: ExportSettings = serde_json::from_str(json_str).expect("deserialize cqp settings");
    assert_eq!(s.bitrate_mode, BitrateMode::Cqp);
    assert_eq!(s.qp, Some(28));
    assert!(s.multipass);
    assert!(s.spatial_aq);
    assert_eq!(s.lookahead, Some(16));
    let serialized = serde_json::to_string(&s).expect("serialize");
    assert!(serialized.contains(r#""bitrateMode":"cqp""#));

    // 2. validate() rejects Cqp with hardware encoding off, and with no CQP probe registered
    let mut s_h264 = ExportSettings { bitrate_mode: BitrateMode::Cqp, hardware_encoding: HardwareEncoding::Off, ..Default::default() };
    let err = s_h264.validate().unwrap_err();
    assert!(err.to_string().contains("does not support CQP"), "{err}");

    // Format without registered CQP probe rejects Cqp even with HardwareEncoding::Auto
    let s_wav = ExportSettings { format: Format::Wav, bitrate_mode: BitrateMode::Cqp, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
    let err_wav = s_wav.validate().unwrap_err();
    assert!(err_wav.to_string().contains("does not support CQP"), "{err_wav}");

    // 3. validate() rejects qp > 51
    register_cqp_probe(Format::H264, || true);
    s_h264.hardware_encoding = HardwareEncoding::Auto;
    s_h264.qp = Some(52);
    let err_qp = s_h264.validate().unwrap_err();
    assert!(err_qp.to_string().contains("QP must be between 0 and 51"), "{err_qp}");
    s_h264.qp = Some(51);
    assert!(s_h264.validate().is_ok());

    // 4. Built-in software H.264 factory returns Unsupported for Cqp
    let h264_res = super::h264_factory(Format::H264, 64, 36, FrameRate::FPS_24, &s_h264);
    assert!(matches!(h264_res, Some(Err(ExportError::Unsupported(_)))));

    // 5. summary() shows the QP, and H.265 + CQP + HardwareEncoding::Off validates (matching the panel default)
    s_h264.qp = Some(18);
    let summary = s_h264.summary(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!(summary.video.contains("QP 18"), "{}", summary.video);
    register_cqp_probe(Format::Hevc, || true);
    let s_hevc =
        ExportSettings { format: Format::Hevc, bitrate_mode: BitrateMode::Cqp, hardware_encoding: HardwareEncoding::Off, qp: Some(30), ..Default::default() };
    assert!(s_hevc.validate().is_ok(), "H.265 CQP should validate with HardwareEncoding::Off (panel hides the toggle)");
    let summary_hevc = s_hevc.summary(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert!(summary_hevc.video.contains("QP 30"), "{}", summary_hevc.video);
}

/// CQP is offered only where the hardware AV1 encoder is the one that runs: a probe saying the
/// machine has AV1 hardware and takes CQP is not enough when non-square pixels send the export
/// to the software encoder, which has no CQP.
#[test]
fn cqp_av1_validation_follows_the_effective_encoder() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HARDWARE: AtomicBool = AtomicBool::new(false);
    static CQP: AtomicBool = AtomicBool::new(false);
    fn hardware_probe() -> bool {
        HARDWARE.load(Ordering::SeqCst)
    }
    fn cqp_probe() -> bool {
        CQP.load(Ordering::SeqCst)
    }
    // Serialised with the other probe tests; the guard clears both flags on exit, even a panic's.
    let _probes = crate::registry::ProbeTestGuard::hold(&[&HARDWARE, &CQP]);
    register_format_probe(Format::Av1, hardware_probe);
    register_cqp_probe(Format::Av1, cqp_probe);
    HARDWARE.store(true, Ordering::SeqCst);
    CQP.store(true, Ordering::SeqCst);

    // Square pixels on a machine with AV1 hardware and CQP: the hardware encoder runs.
    let square = ExportSettings { format: Format::Av1, bitrate_mode: BitrateMode::Cqp, ..Default::default() };
    assert!(square.av1_uses_hardware());
    assert!(square.validate().is_ok(), "{:?}", square.validate().err());
    let offered = square.summary(1440, 1080, FrameRate::FPS_24, 48_000, FrameRate::FPS_24.tick_of(1)).video;
    assert!(offered.contains("hardware encoder"), "{offered}");

    // 4:3 pixels are the software encoder's: validation rejects CQP before `make_venc` could,
    // and the summary names the software encoder, never the hardware one.
    let non_square = ExportSettings { pixel_aspect: Some((4, 3)), ..square.clone() };
    assert!(!non_square.av1_uses_hardware());
    let e = non_square.validate().unwrap_err();
    assert!(e.to_string().contains("does not support CQP"), "{e}");
    assert!(e.to_string().contains("non-square"), "{e}");
    let offered = non_square.summary(1440, 1080, FrameRate::FPS_24, 48_000, FrameRate::FPS_24.tick_of(1)).video;
    assert!(offered.contains("software encoder") && !offered.contains("hardware encoder"), "{offered}");
}

#[cfg(unix)]
#[test]
fn gif_output_goes_through_the_reserved_handle_and_a_displaced_path_is_an_error() {
    let (p, seq, m) = matte([1.0, 0.0, 0.0, 1.0], 32, 18, None);
    let dir = Scratch::new("gif-reserved");
    let path = dir.path("out.gif");
    let file = Arc::new(std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap());
    let settings = ExportSettings {
        format: Format::Gif,
        path: path.clone(),
        include_audio: false,
        range: Some(TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(2))),
        output_file: Some(file.clone()),
        ..Default::default()
    };
    // the entry still names the reservation: the GIF lands there
    export(&p, seq, &settings, &m, &Progress::default()).unwrap();
    assert!(std::fs::read(&path).unwrap().starts_with(b"GIF8"), "the reserved file holds the GIF");
    // the directory entry is replaced after the reservation: no success for a file nobody can reach,
    // and the replacement is left alone
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"decoy").unwrap();
    assert!(export(&p, seq, &settings, &m, &Progress::default()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"decoy", "the replaced entry must not be written");
}

#[test]
#[ignore = "1080p AV1 vs H.264 comparison benchmark"]
fn av1_vs_h264_1080p_comparison() {
    let ffmpeg = filmcraft_testkit::require_ffmpeg!();
    let (w, h, n_frames) = (1920u32, 1080u32, 48usize);
    let r = FrameRate::FPS_24;
    let dur = Tick(4 * TICKS_PER_SECOND);
    let g = GeneratorSource::new(Generator::Demo(filmcraft_media::DemoScene::OceanSunset), w, h, r, dur);
    let info = g.info().clone();
    let mut p = Project::new("cmp");
    let id = p.add_item(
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
    let src: Arc<dyn MediaSource> = Arc::new(g);
    let mut m = SourceMap::default();
    m.0.insert(id, src.clone());
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: r, ..Default::default() }, 1, 0, None);
    let vi = p.make_track_item(id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(n_frames as i64)), r).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(vi);
    let p = Arc::new(p);

    let y_len = (w * h) as usize;
    let uv_len = ((w / 2) * (h / 2)) as usize;
    let frame_bytes = y_len + 2 * uv_len;
    let mut ref_yuv = Vec::with_capacity(n_frames);
    for i in 0..n_frames {
        let vf = src.video_frame(FrameRequest::full(r.tick_of(i as i64))).unwrap();
        let rgba = vf.to_rgba8();
        let (mut ry, mut ru, mut rv) = (Vec::new(), Vec::new(), Vec::new());
        crate::convert::rgba_to_yuv420_8(&rgba, w as usize, h as usize, &mut ry, &mut ru, &mut rv);
        ref_yuv.push((ry, ru, rv));
    }

    let dir = Scratch::new("av1-vs-h264-1080p");
    println!("| Codec | Mode | Size (bytes) | Bitrate (kbps) | Y PSNR (dB) | U PSNR (dB) | V PSNR (dB) | Speed (fps) |");
    println!("|---|---|---:|---:|---:|---:|---:|---:|");

    for (codec_name, format) in [("AV1 (software)", Format::Av1), ("H.264 (built-in)", Format::H264)] {
        for (mode_name, bitrate_mode, bitrate_kbps, max_bitrate_kbps, crf) in [
            ("CBR 8000", BitrateMode::Cbr, 8000, None, 23.0),
            ("VBR 8000", BitrateMode::Vbr1Pass, 8000, Some(10_000), 23.0),
            ("CRF 23", BitrateMode::Crf, 8000, None, 23.0),
        ] {
            let out_path = dir.path(&format!("{}_{}.mp4", format.id(), mode_name.replace(' ', "_")));
            let s = ExportSettings {
                format,
                path: out_path.clone(),
                hardware_encoding: HardwareEncoding::Off,
                include_audio: false,
                bitrate_mode,
                bitrate_kbps,
                max_bitrate_kbps,
                crf,
                range: Some(TimeRange::new(Tick::ZERO, r.tick_of(n_frames as i64))),
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let rep = export(&p, seq, &s, &m, &Progress::default()).unwrap();
            let elapsed = t0.elapsed().as_secs_f64();
            assert_eq!(rep.frames as usize, n_frames);
            let fps = (n_frames as f64) / elapsed.max(1e-6);
            let actual_kbps = (rep.bytes as f64 * 8.0) / ((n_frames as f64) / 24.0) / 1000.0;

            let out = std::process::Command::new(&ffmpeg)
                .args(["-v", "error", "-xerror", "-i", &out_path, "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{codec_name} {mode_name}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(out.stdout.len(), n_frames * frame_bytes);

            let (mut sy, mut su, mut sv) = (0.0f64, 0.0f64, 0.0f64);
            for (fi, (ry, ru, rv)) in ref_yuv.iter().enumerate() {
                let base = fi * frame_bytes;
                let dy = &out.stdout[base..base + y_len];
                let du = &out.stdout[base + y_len..base + y_len + uv_len];
                let dv = &out.stdout[base + y_len + uv_len..base + frame_bytes];
                let psnr = |a: &[u8], b: &[u8]| {
                    if a.len() != b.len() || a.is_empty() {
                        return f64::NEG_INFINITY;
                    }
                    let mse = a.iter().zip(b).map(|(&x, &y)| f64::from((x as i16 - y as i16).pow(2))).sum::<f64>() / a.len() as f64;
                    if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0_f64 * 255.0_f64 / mse).log10() }
                };
                sy += psnr(ry, dy);
                su += psnr(ru, du);
                sv += psnr(rv, dv);
            }
            let n = n_frames as f64;
            println!("| {codec_name} | {mode_name} | {} | {:.1} | {:.2} | {:.2} | {:.2} | {:.2} |", rep.bytes, actual_kbps, sy / n, su / n, sv / n, fps);
        }
    }
}

/// Uncompressed QuickTime: names, the pixel layout setting and what the summary and the size say.
#[test]
fn uncompressed_quicktime_settings_and_names() {
    assert_eq!(Format::from_name("uncompressed"), Some(Format::Uncompressed));
    assert_eq!(Format::from_name("Uncompressed"), Some(Format::Uncompressed));
    assert_eq!(Format::from_name(Format::Uncompressed.id()), Some(Format::Uncompressed));
    assert_eq!((Format::Uncompressed.extension(), Format::Uncompressed.label()), ("mov", "QuickTime (Uncompressed)"));
    assert!(Format::Uncompressed.has_builtin_encoder() && !Format::Uncompressed.is_image_sequence() && !Format::Uncompressed.is_audio_only());

    // the three layouts and the fourcc each is stored under
    assert_eq!(UncompressedPixelFormat::ALL.map(|l| l.fourcc()), [*b"2vuy", *b"v210", *b"raw "]);
    assert_eq!(UncompressedPixelFormat::default(), UncompressedPixelFormat::Uyvy8);
    // v210 rows are padded to a multiple of 48 pixels (128 bytes); the others are tight
    assert_eq!(UncompressedPixelFormat::V210.row_bytes(320), 896);
    assert_eq!(UncompressedPixelFormat::V210.row_bytes(384), 1024);
    assert_eq!(UncompressedPixelFormat::Uyvy8.row_bytes(320), 640);
    assert_eq!(UncompressedPixelFormat::Rgb24.row_bytes(320), 960);

    // the layout survives settings JSON, and its absence means the default
    let s = ExportSettings { format: Format::Uncompressed, uncompressed_pixel_format: UncompressedPixelFormat::V210, ..Default::default() };
    assert_eq!(serde_json::to_value(&s).unwrap()["uncompressedPixelFormat"], "v210");
    let back: ExportSettings = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(back.uncompressed_pixel_format, UncompressedPixelFormat::V210);
    let old: ExportSettings = serde_json::from_value(serde_json::json!({"format": "uncompressed"})).unwrap();
    assert_eq!(old.uncompressed_pixel_format, UncompressedPixelFormat::Uyvy8);

    // QuickTime with PCM, and a size that is the picture's own bytes, not a bitrate estimate
    assert_eq!((s.audio_codec(), s.extension()), (AudioCodec::Pcm, "mov"));
    let sum = s.summary(1920, 1080, FrameRate::FPS_25, 48_000, Tick(10 * TICKS_PER_SECOND));
    assert_eq!(sum.format, "QuickTime (Uncompressed) (QuickTime)");
    assert!(sum.video.contains("v210 10-bit 4:2:2"), "{}", sum.video);
    // 10 s of 1920x1080 at 25 fps: 250 pictures of the layout's own bytes (1920 pixels are a
    // multiple of 48, so a v210 row is 5120 bytes) plus stereo PCM
    assert_eq!(UncompressedPixelFormat::V210.row_bytes(1920), 5120);
    let video = UncompressedPixelFormat::V210.frame_bytes(1920, 1080) as u64 * 250;
    let audio = 10 * 48_000 * 2 * u64::from(s.audio.sample_format().bits()) / 8;
    assert_eq!(sum.estimated_bytes, video + audio);

    // every layout has a built-in preset, and every preset that names the format carries its layout
    for layout in UncompressedPixelFormat::ALL {
        let preset = presets::builtin_presets()
            .into_iter()
            .find(|p| p.settings.format == Format::Uncompressed && p.settings.uncompressed_pixel_format == layout)
            .unwrap_or_else(|| panic!("no preset for {layout:?}"));
        assert!(preset.name.starts_with("Uncompressed"), "{}", preset.name);
    }
}
