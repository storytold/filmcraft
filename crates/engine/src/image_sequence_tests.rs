//! Image sequences: File ▸ Import with Image Sequence, the Import image sequences setting,
//! missing frames, the indeterminate media timebase, timeline placement and project reopen.

use std::path::Path;

use filmcraft_media::{FrameRequest, MediaKind};
use filmcraft_project::{ClipId, ItemId};
use filmcraft_time::FrameRate;
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::tmp_dir;

#[test]
fn import_accepts_uppercase_extensions() {
    let dir = tmp_dir("import-uppercase");
    let wav = dir.join("TONE.WAV");
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000)).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [wav.to_string_lossy()]})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert!(s.project.items.values().any(|it| it.name == "TONE.WAV"));
}

#[test]
fn import_replace_starts_from_an_empty_project() {
    let dir = tmp_dir("import-replace");
    let wav = dir.join("tone.wav");
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000)).unwrap();
    let mut s = demo();
    let demo_items = s.project.items.len();
    assert!(demo_items > 1);
    assert!(!s.state.open_sequences.is_empty());
    s.execute("file.import", json!({"paths": [wav.to_string_lossy()], "replace": true})).unwrap();
    assert!(s.state.open_sequences.is_empty());
    assert_eq!(s.project.items.len(), 1);
    assert!(s.project.items.values().any(|it| it.name == "tone.wav"));
    let mut merge = demo();
    merge.execute("file.import", json!({"paths": [wav.to_string_lossy()]})).unwrap();
    assert!(merge.project.items.len() > demo_items);
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// Frame `i` is a flat colour whose red channel is `10 * i`.
fn write_frames(dir: &Path, prefix: &str, numbers: &[u32], ext: &str) -> Vec<String> {
    numbers
        .iter()
        .map(|&n| {
            let p = dir.join(format!("{prefix}{n:04}.{ext}"));
            image::RgbaImage::from_pixel(32, 18, image::Rgba([(10 * n) as u8, 99, 7, 255])).save(&p).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect()
}

fn red_at(s: &Session, item: ItemId, frame: i64) -> u8 {
    let src = s.media.source_for(&s.project, item, &*s.services).unwrap();
    let rate = src.info().frame_rate();
    let f = src.video_frame(FrameRequest::full(rate.tick_of(frame))).unwrap();
    match &f.data {
        filmcraft_frame::PixelData::Rgba8(p) => p[0],
        _ => panic!("rgba frames"),
    }
}

fn item_of(r: &Value) -> ItemId {
    ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")))
}

#[test]
fn import_as_image_sequence_with_missing_frames() {
    check_image_sequence_with_missing_frames("shot_");
}

#[test]
fn import_unicode_image_sequence_with_missing_frames() {
    check_image_sequence_with_missing_frames("é");
}

fn check_image_sequence_with_missing_frames(prefix: &str) {
    let dir = tmp_dir(&format!("imgseq-import-{prefix}"));
    let mut s = demo();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "25"})).unwrap();
    // frames 1..=6 with 4 missing, plus an unrelated file
    let paths = write_frames(&dir, prefix, &[1, 2, 3, 5, 6], "png");
    write_frames(&dir, "other_", &[1], "png");
    let r = s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true})).unwrap();
    let id = item_of(&r);
    assert_eq!(r["imageSequences"][0]["frames"], 6);
    assert_eq!(r["imageSequences"][0]["missing"], json!([3]));
    let m = s.project.item(id).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.kind, MediaKind::ImageSequence);
    assert_eq!(m.info.frame_rate(), FrameRate::FPS_25, "Indeterminate Media Timebase");
    assert_eq!(m.info.duration, FrameRate::FPS_25.tick_of(6));
    assert_eq!((m.info.video.as_ref().unwrap().width, m.info.video.as_ref().unwrap().height), (32, 18));
    assert_eq!(red_at(&s, id, 0), 10);
    assert_eq!(red_at(&s, id, 2), 30);
    assert_eq!(red_at(&s, id, 3), 30, "missing frame 4 holds frame 3");
    assert_eq!(red_at(&s, id, 5), 60);
    // starting mid-sequence: from the chosen number on
    let r = s.execute("file.importImageSequence", json!({"path": paths[2]})).unwrap();
    let mid = item_of(&r);
    assert_eq!(r["imageSequences"][0]["frames"], 4);
    assert_eq!(red_at(&s, mid, 0), 30);
    // onto the timeline: a clip of the sequence's length
    let end = s.active_sequence().unwrap().duration();
    let r = s.execute("timeline.place", json!({"item": id.0, "track": "V1", "time": end.0})).unwrap();
    let clip = ClipId(r["clips"][0].as_u64().unwrap());
    let rate = s.sequence_rate();
    let dur = s.active_sequence().unwrap().find_item(clip).unwrap().1.duration;
    assert_eq!(dur, rate.snap_nearest(FrameRate::FPS_25.tick_of(6)), "{dur:?}");
    // a non-numbered file cannot start a sequence
    let plain = dir.join("plain.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255])).save(&plain).unwrap();
    let e = s.execute("file.import", json!({"paths": [plain.to_string_lossy()], "imageSequence": true})).unwrap_err().to_string();
    assert!(e.contains("numbered"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn image_sequence_import_rate_is_per_clip_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "png");
    let mut s = demo();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "25"})).unwrap();
    let first = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true, "fps": 30})).unwrap());
    let second = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0], "fps": 59.94})).unwrap());
    let third = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());

    let project = dir.path().join("rates.fcproj");
    s.execute("file.saveAs", json!({"path": project})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project})).unwrap();
    for (id, rate) in [(first, FrameRate::FPS_30), (second, FrameRate::from_f64(59.94)), (third, FrameRate::FPS_25)] {
        let media = reopened.project.item(id).unwrap().as_media().unwrap();
        assert_eq!(media.info.frame_rate(), rate);
        assert_eq!(media.info.duration, rate.tick_of(3));
        let source = reopened.media.source_for(&reopened.project, id, &*reopened.services).unwrap();
        let image = source.video_frame(FrameRequest::full(rate.tick_of(1))).unwrap();
        let filmcraft_frame::PixelData::Rgba8(pixels) = &image.data else { panic!("expected RGBA sequence frame") };
        assert_eq!(pixels[0], 20);
    }
}

/// A changed first frame of an imported sequence is read again as a frame of the sequence: the
/// watcher reopens the item as the media pool opens it, through the sequence opener at its rate, so
/// it stays a sequence of its length, and its source shows the new frame.
#[test]
fn a_sequence_whose_first_frame_changes_on_disk_is_read_again_as_a_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "png");
    let mut s = Session::default();
    let item = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true, "fps": 30})).unwrap());
    let info = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.clone();
    let (before, red) = (info(&s), red_at(&s, item, 0));
    assert_eq!(before.kind, MediaKind::ImageSequence, "the premise");
    s.execute("media.refreshChanged", json!({})).unwrap();
    image::RgbaImage::from_pixel(32, 18, image::Rgba([200, 99, 7, 255])).save(&paths[0]).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&paths[0]).unwrap().set_modified(later).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    let after = info(&s);
    assert_eq!((after.kind, after.duration, after.frame_rate()), (before.kind, before.duration, before.frame_rate()), "a sequence of its length still");
    assert_ne!(red_at(&s, item, 0), red, "the source reads the changed frame");
}

#[test]
fn invalid_image_sequence_rate_fails_before_replace() {
    let mut s = demo();
    let before = s.project.items.len();
    let fail = s.execute("file.import", json!({"paths": ["frame0001.png"], "imageSequence": true, "fps": 0, "replace": true}));
    assert!(fail.unwrap_err().to_string().contains("positive frame rate"));
    assert_eq!(s.project.items.len(), before, "invalid import cannot discard the current project");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn large_avif_geometry_does_not_need_the_whole_media_payload() {
    use filmcraft_media::{ByteReader, reader::MemReader, still};
    struct HeaderOnly(MemReader);
    impl ByteReader for HeaderOnly {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            assert!(offset + buf.len() as u64 <= 1 << 20, "read beyond the header budget");
            self.0.read_at(offset, buf)
        }
    }
    // Leave every item offset intact and add padding to the last, explicitly sized mdat.
    let mut bytes = include_bytes!("../tests/fixtures/avif/render_0001.avif").to_vec();
    let start = bytes.windows(4).position(|tag| tag == b"mdat").unwrap() - 4;
    assert_eq!(&bytes[start..start + 4], &((bytes.len() - start) as u32).to_be_bytes());
    bytes.resize(2 << 20, 0);
    let size = u32::try_from(bytes.len() - start).unwrap();
    bytes[start..start + 4].copy_from_slice(&size.to_be_bytes());
    let expected = still::probe_geometry("large.avif", &bytes).unwrap();
    assert_eq!((expected.0, expected.1), (16, 16));
    assert_eq!(still::probe_geometry_reader("large.avif", &HeaderOnly(MemReader(bytes.into()))), Some(expected));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn numbered_avif_stills_and_sequences_keep_colour_and_alpha_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("render_0001.AVIF");
    std::fs::write(&first, include_bytes!("../tests/fixtures/avif/render_0001.avif")).unwrap();
    std::fs::write(dir.path().join("render_0002.AVIF"), include_bytes!("../tests/fixtures/avif/render_0002.avif")).unwrap();
    for (explicit, automatic) in [(false, false), (true, false), (false, true)] {
        let mut s = demo();
        s.execute("prefs.set", json!({"key": "media.importImageSequences", "value": automatic})).unwrap();
        let result =
            if explicit { s.execute("file.importImageSequence", json!({"path": first})) } else { s.execute("file.import", json!({"paths": [first]})) }.unwrap();
        let id = item_of(&result);
        let path = dir.path().join(format!("avif-{explicit}-{automatic}.fcproj"));
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        let mut reopened = Session::default();
        reopened.execute("file.open", json!({"path": path})).unwrap();
        let src = reopened.media.source_for(&reopened.project, id, &*reopened.services).unwrap();
        let sequence = explicit || automatic;
        assert_eq!(src.info().kind, if sequence { MediaKind::ImageSequence } else { MediaKind::Still });
        if sequence {
            assert_eq!(src.info().duration, src.info().frame_rate().tick_of(2));
        }
        for frame in 0..=i64::from(sequence) {
            let image = src.video_frame(FrameRequest::full(src.info().frame_rate().tick_of(frame))).unwrap();
            let filmcraft_frame::PixelData::Rgba8(pixels) = &image.data else { panic!("expected RGBA frames") };
            let (dominant, alpha) = if frame == 0 { (0, 64) } else { (2, 192) };
            assert_eq!(pixels.len(), 16 * 16 * 4);
            assert!(
                pixels.as_chunks::<4>().0.iter().all(|p| p[dominant] > 240 && p[2 - dominant] < 15 && p[1] < 15 && p[3].abs_diff(alpha) <= 1),
                "{:?}",
                &pixels[..4]
            );
        }
    }
}

#[test]
fn import_numbered_webp_sequence_keeps_frames_and_alpha() {
    let dir = tmp_dir("webp-sequence-import");
    let mut paths = Vec::new();
    for (n, rgba) in [(1, [10, 20, 30, 64]), (2, [40, 50, 60, 192])] {
        let path = dir.join(format!("render_{n:04}.webp"));
        let pixels = image::RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        let mut encoded = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut encoded).encode(pixels.as_raw(), 4, 4, image::ExtendedColorType::Rgba8).unwrap();
        std::fs::write(&path, encoded).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }
    for automatic in [false, true] {
        let mut s = demo();
        if automatic {
            s.execute("prefs.set", json!({"key": "media.importImageSequences", "value": true})).unwrap();
        }
        let r = s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": !automatic})).unwrap();
        let id = item_of(&r);
        let src = s.media.source_for(&s.project, id, &*s.services).unwrap();
        assert_eq!(src.info().kind, MediaKind::ImageSequence);
        assert_eq!(r["imageSequences"][0]["frames"], 2);
        for (frame, expected) in [[10, 20, 30, 64], [40, 50, 60, 192]].into_iter().enumerate() {
            let image = src.video_frame(FrameRequest::full(src.info().frame_rate().tick_of(frame as i64))).unwrap();
            let filmcraft_frame::PixelData::Rgba8(pixels) = &image.data else { panic!("expected RGBA frames") };
            assert_eq!(&pixels[..4], &expected);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_image_sequences_setting_detects_a_numbered_still() {
    let dir = tmp_dir("imgseq-auto");
    let mut s = demo();
    let paths = write_frames(&dir, "render.", &[10, 11, 12], "png");
    // off (default): a still
    let r = s.execute("file.import", json!({"paths": [paths[0]]})).unwrap();
    assert_eq!(s.project.item(item_of(&r)).unwrap().as_media().unwrap().info.kind, MediaKind::Still);
    // on: the sequence
    s.execute("prefs.set", json!({"key": "media.importImageSequences", "value": true})).unwrap();
    let r = s.execute("file.import", json!({"paths": [paths[0]]})).unwrap();
    let id = item_of(&r);
    let m = s.project.item(id).unwrap().as_media().unwrap();
    assert_eq!(m.info.kind, MediaKind::ImageSequence);
    assert_eq!(m.info.duration, m.info.frame_rate().tick_of(3));
    // several files at once stay stills
    let r = s.execute("file.import", json!({"paths": [paths[0], paths[1]]})).unwrap();
    assert!(r.get("imageSequences").is_none());
    assert_eq!(s.project.item(item_of(&r)).unwrap().as_media().unwrap().info.kind, MediaKind::Still);
    // the last frame alone is no sequence
    let r = s.execute("file.import", json!({"paths": [paths[2]]})).unwrap();
    assert_eq!(s.project.item(item_of(&r)).unwrap().as_media().unwrap().info.kind, MediaKind::Still);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A CinemaDNG frame: 24 × 16 RGGB, 12-bit lossless JPEG behind a preview, a flat grey at `level`
/// (white balanced by the as-shot neutral), 23.976 fps, time code 01:00:00:00 + `frame`.
fn cinemadng_frame(level: f64, frame: u8) -> Vec<u8> {
    dng_frame(level, frame, true)
}

/// [`cinemadng_frame`], or with `rate` off the same picture as a camera's single raw photo: no frame rate.
fn dng_frame(level: f64, frame: u8, rate: bool) -> Vec<u8> {
    use filmcraft_dng::tiff::tags;
    use filmcraft_dng::writer::{Compression, Options, Value, write};
    let (w, h) = (24, 16);
    let neutral = [0.6, 1.0, 0.7];
    let px: Vec<u16> =
        (0..w * h).map(|i| (level * [neutral[0], neutral[1], neutral[1], neutral[2]][(i / w % 2) * 2 + i % 2] * 4000.0 + 95.0).round() as u16).collect();
    let mut o = Options {
        width: w,
        height: h,
        bits: 12,
        preview: true,
        compression: Compression::LosslessJpeg { predictor: 1, components: 2, restart_lines: 0, pt: 0 },
        raw_tags: vec![(tags::BLACK_LEVEL, Value::Short(vec![95])), (tags::WHITE_LEVEL, Value::Short(vec![4095]))],
        main_tags: vec![
            (tags::AS_SHOT_NEUTRAL, Value::rationals(&neutral)),
            (tags::FRAME_RATE, Value::SRational(vec![(24_000, 1001)])),
            (tags::TIME_CODES, Value::Byte(vec![frame, 0, 0, 0x01, 0, 0, 0, 0])),
        ],
        ..Default::default()
    };
    if !rate {
        o.main_tags.retain(|(tag, _)| *tag != tags::FRAME_RATE);
    }
    write(&px, &o)
}

#[test]
fn import_cinemadng_folder_as_one_clip() {
    let dir = tmp_dir("cinemadng-import");
    let mut s = demo();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "25"})).unwrap();
    let paths: Vec<String> = (0..4u8)
        .map(|i| {
            let p = dir.join(format!("A001_C002_0101AB_{:06}.dng", i));
            std::fs::write(&p, cinemadng_frame(0.1 + 0.2 * f64::from(i), i)).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    let r = s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true})).unwrap();
    let id = item_of(&r);
    assert_eq!(r["imageSequences"][0]["frames"], 4);
    let m = s.project.item(id).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.kind, MediaKind::ImageSequence);
    assert_eq!(m.info.frame_rate(), FrameRate::FPS_23_976, "the CinemaDNG FrameRate tag, not the timebase setting");
    assert_eq!(m.info.duration, FrameRate::FPS_23_976.tick_of(4));
    assert_eq!(m.info.start_timecode, Some(3600 * 24), "01:00:00:00 at 24 nominal");
    let v = m.info.video.as_ref().unwrap();
    assert_eq!((v.width, v.height), (24, 16));
    let src = s.media.source_for(&s.project, id, &*s.services).unwrap();
    for i in 0..4 {
        let f = src.video_frame(FrameRequest::full(FrameRate::FPS_23_976.tick_of(i))).unwrap();
        let filmcraft_frame::PixelData::RgbaF32(px) = &f.data else { panic!("linear float frames") };
        let want = 0.1 + 0.2 * i as f32;
        for k in 0..3 {
            assert!((px[(8 * 24 + 8) * 4 + k] - want).abs() < 2e-3, "frame {i} channel {k}: {}", px[(8 * 24 + 8) * 4 + k]);
        }
    }
    // one frame on its own is a still
    let r = s.execute("file.import", json!({"paths": [paths[3]]})).unwrap();
    let still = s.project.item(item_of(&r)).unwrap().as_media().unwrap();
    assert_eq!(still.info.kind, MediaKind::Still);
    assert_eq!(still.info.video.as_ref().unwrap().codec, "DNG");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cinemadng_import_rate_overrides_the_tag_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("shot_0000.dng");
    std::fs::write(&first, cinemadng_frame(0.1, 0)).unwrap();
    std::fs::write(dir.path().join("shot_0001.dng"), cinemadng_frame(0.4, 1)).unwrap();

    let mut s = demo();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "25"})).unwrap();
    let overridden = item_of(&s.execute("file.importImageSequence", json!({"path": first, "fps": 30})).unwrap());
    let embedded = item_of(&s.execute("file.import", json!({"paths": [first], "imageSequence": true})).unwrap());
    let check = |session: &Session, override_level| {
        for (id, rate, level) in [(overridden, FrameRate::FPS_30, override_level), (embedded, FrameRate::FPS_23_976, 0.4)] {
            let clip = session.project.item(id).unwrap().as_media().unwrap();
            let source = session.media.source_for(&session.project, id, &*session.services).unwrap();
            for info in [&clip.info, source.info()] {
                assert_eq!(info.frame_rate(), rate);
                assert_eq!(info.duration, rate.tick_of(2));
                assert_eq!(info.start_timecode, Some(3600 * rate.timecode_base()));
            }
            let frame = source.video_frame(FrameRequest::full(rate.tick_of(1))).unwrap();
            let filmcraft_frame::PixelData::RgbaF32(pixels) = &frame.data else { panic!("expected a linear CinemaDNG frame") };
            assert!((pixels[(8 * 24 + 8) * 4 + 1] - level).abs() < 2e-3);
        }
    };
    check(&s, 0.4);
    s.execute("clip.sourceSettings", json!({"items": [overridden.0], "exposure": -1.0})).unwrap();
    check(&s, 0.2);

    let project = dir.path().join("timing.fcproj");
    s.execute("file.saveAs", json!({"path": project})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project})).unwrap();
    check(&reopened, 0.2);
}

#[test]
fn image_sequence_survives_save_and_reopen() {
    let dir = tmp_dir("imgseq-reopen");
    let mut s = demo();
    let paths = write_frames(&dir, "f", &[0, 1, 2, 3], "png");
    let id = item_of(&s.execute("file.importFromMediaBrowser", json!({"paths": [paths[0]], "imageSequence": true})).unwrap());
    let proj = dir.join("seq.fcproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    let m = t.project.item(id).unwrap().as_media().unwrap();
    assert_eq!(m.info.kind, MediaKind::ImageSequence);
    assert_eq!(red_at(&t, id, 3), 30, "frames reopen through the media pool");
    assert!(t.media.offline_status(id).is_none());
    // a deleted frame is held over; deleting the first frame makes the item offline
    std::fs::remove_file(&paths[2]).unwrap();
    let mut u = Session::default();
    u.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    assert_eq!(red_at(&u, id, 2), 10);
    std::fs::remove_file(&paths[0]).unwrap();
    let mut v = Session::default();
    v.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    let _ = v.media.source_for(&v.project, id, &*v.services);
    assert!(v.media.offline_status(id).is_some(), "missing first frame: offline");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With Import as Image Sequence on, a timeline document or caption file still goes to its own
/// reader, not the still reader; one chosen with a frame is not dropped.
#[test]
fn documents_import_as_themselves_when_image_sequences_are_asked_for() {
    let dir = tmp_dir("imgseq-documents");
    let mut docs = Vec::new();
    let mut source = demo();
    for format in ["edl", "xml", "fcpxml", "otio"] {
        let path = dir.join(format!("cut.{format}")).to_string_lossy().to_string();
        source.execute("file.exportInterchange", json!({"format": format, "path": path})).unwrap();
        docs.push(path);
    }
    let premiere = dir.join("cut.prproj").to_string_lossy().to_string();
    std::fs::write(&premiere, crate::prproj_import_tests::linked_av_project("/nowhere/example.mov")).unwrap();
    docs.push(premiere.clone());
    let captions = dir.join("cut1.srt").to_string_lossy().to_string();
    std::fs::write(&captions, "1\n00:00:00,000 --> 00:00:01,000\nHello\n").unwrap();
    docs.push(captions);
    for path in &docs {
        let mut s = Session::default();
        s.execute("mediaBrowser.settings", json!({"importAsImageSequence": true})).unwrap();
        let r = s.execute("mediaBrowser.import", json!({"paths": [path]})).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(r["errors"], json!([]), "{path}");
        assert!(s.project.sequences().next().is_some(), "{path}: {r}");
    }
    let frames = write_frames(&dir, "shot_", &[1, 2], "png");
    let mut s = Session::default();
    let r = s.execute("mediaBrowser.import", json!({"paths": [frames[0], premiere, frames[1]], "imageSequence": true})).unwrap();
    assert_eq!(r["errors"], json!([]));
    assert_eq!(r["imageSequences"].as_array().map(Vec::len), Some(1), "one sequence, from the first frame: {r}");
    assert_eq!(r["sequences"].as_array().map(Vec::len), Some(1), "and the project: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder imported as an image sequence gives its frames: an unnumbered image that sorts before
/// them doesn't start the sequence, a document beside them doesn't import, and the Premiere projects
/// left out are reported.
#[test]
fn a_folder_imported_as_an_image_sequence_gives_its_frames() {
    let dir = tmp_dir("imgseq-folder");
    let folder = dir.to_string_lossy().to_string();
    for name in ["a.prproj", "b.PRPROJ", "a.edl", "a.mov"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    image::RgbaImage::new(4, 4).save(dir.join("cover.png")).unwrap();
    let mut s = Session::default();
    let import = |s: &mut Session| s.execute("mediaBrowser.import", json!({"paths": [folder], "imageSequence": true}));
    let e = import(&mut s).unwrap_err().to_string();
    assert!(e.contains("2 Premiere projects") && e.contains("no numbered images"), "{e}");
    write_frames(&dir, "shot_", &[1, 2, 3], "png");
    let r = import(&mut s).unwrap();
    assert_eq!(r["imageSequences"][0]["frames"], 3, "{r}");
    assert!(r.get("sequences").is_none(), "no document imported: {r}");
    let errors = r["errors"].as_array().unwrap();
    assert!(errors.len() == 1 && errors[0].as_str().unwrap().contains("2 Premiere projects"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// File ▸ Import from Media Browser imports the selection as the panel's Import does: with Import
/// as Image Sequence on the selected frames or a folder of them give one sequence, with it off a
/// folder becomes a bin, and one undo takes it all back.
#[test]
fn the_menu_import_matches_the_media_browser_import() {
    let dir = tmp_dir("imgseq-menu");
    let frames = write_frames(&dir, "shot_", &[1, 2, 3, 4], "png");
    let folder = dir.to_string_lossy().to_string();
    let run = |command: &str, selected: &[String], switch: bool, params: Value| {
        let mut s = Session::default();
        s.execute("mediaBrowser.settings", json!({"importAsImageSequence": switch})).unwrap();
        s.execute("mediaBrowser.select", json!({"paths": selected})).unwrap();
        let before = (s.project.root.clone(), s.project.items.len());
        let r = s.execute(command, params).unwrap_or_else(|e| panic!("{command}: {e}"));
        assert_eq!(r["errors"], json!([]), "{command}: {r}");
        let counts = ["items", "bins", "imageSequences"].map(|key| r[key].as_array().map(Vec::len));
        let imported = s.project.items.len();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!((s.project.root.clone(), s.project.items.len()), before, "{command}: one undo step");
        (counts, imported)
    };
    // the switch decides, unless `imageSequence` is given
    for (selected, switch, params) in [
        (frames[..3].to_vec(), true, json!({})),
        (frames[..3].to_vec(), false, json!({})),
        (frames[..3].to_vec(), true, json!({"imageSequence": false})),
        (vec![folder.clone()], false, json!({})),
        (vec![folder], true, json!({})),
    ] {
        let panel = run("mediaBrowser.import", &selected, switch, params.clone());
        let menu = run("file.importFromMediaBrowser", &selected, switch, params.clone());
        assert_eq!(menu, panel, "{selected:?}, switch {switch}, {params}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_frame_replaced_as_the_sequence_opens_matches_the_recorded_identity() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2], "png");
    let mut s = demo();
    let id = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let m = s.project.item(id).unwrap().as_media().unwrap().clone();
    let read = crate::relink::identity_of_bytes(&std::fs::read(&paths[0]).unwrap());
    let (from, to) = (paths[1].clone(), paths[0].clone());
    let renamed_red = match image::open(&paths[1]).unwrap().to_rgba8().get_pixel(0, 0) {
        image::Rgba([red, ..]) => *red,
    };
    let read_red = match image::load_from_memory(&std::fs::read(&paths[0]).unwrap()).unwrap().to_rgba8().get_pixel(0, 0) {
        image::Rgba([red, ..]) => *red,
    };
    crate::media_pool::AFTER_SEQUENCE_READ.with(|hook| *hook.borrow_mut() = Some(Box::new(move || std::fs::rename(from, to).unwrap())));
    let (src, record) = s.media.open_recorded(&m, &paths[0], "shot", &*s.services, crate::media_pool::Identify::Required).unwrap();
    assert_eq!(record.identity, Some(read));
    let frame = src.video_frame(FrameRequest::full(src.info().frame_rate().tick_of(0))).unwrap();
    match &frame.data {
        filmcraft_frame::PixelData::Rgba8(p) => {
            assert_ne!(read_red, renamed_red, "the two frames differ");
            assert_eq!(p[0], read_red, "the frame that was read, not the one renamed over it");
        }
        _ => panic!("rgba frames"),
    }
}

/// Two files can carry the first frame's number where names differ by case (`shot_0001.png` and
/// `shot_0001.PNG`). The sequence starts with the one its item names, at import and when the watcher
/// reads it again, so the identity Make Offline deletes by is always of the file whose picture is
/// shown: the other file is never deleted, nor is a file saved over the named one since.
#[test]
fn a_first_frame_with_a_twin_of_another_case_is_the_file_the_item_names() {
    let [imported, next, saved, twin_red] = [10, 60, 120, 200];
    let png = |red: u8| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(32, 18, image::Rgba([red, 99, 7, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    };
    for (named, twin, replaced) in [("png", "PNG", false), ("png", "PNG", true), ("PNG", "png", false), ("PNG", "png", true)] {
        let case = format!("item on .{named}, saved over before Make Offline: {replaced}");
        let dir = tempfile::tempdir().unwrap();
        let (first, other) = (dir.path().join(format!("shot_0001.{named}")), dir.path().join(format!("shot_0001.{twin}")));
        std::fs::write(&other, png(twin_red)).unwrap();
        std::fs::write(&first, png(imported)).unwrap();
        std::fs::write(dir.path().join(format!("shot_0002.{named}")), png(next)).unwrap();
        // a file system that ignores case holds one file for both names
        let twins = std::fs::read_dir(dir.path()).unwrap().count() == 3;
        assert!(twins || !cfg!(target_os = "linux"), "the premise: two files with the first frame's number");

        let mut s = Session::default();
        let item = item_of(&s.execute("file.importImageSequence", json!({"path": first})).unwrap());
        let identity = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().identity;
        let of = |red: u8| Some(crate::relink::identity_of_bytes(&png(red)));
        assert_eq!((red_at(&s, item, 0), identity(&s)), (imported, of(imported)), "{case}: imported");

        s.execute("media.refreshChanged", json!({})).unwrap();
        std::fs::write(&first, png(saved)).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(&first).unwrap().set_modified(later).unwrap();
        assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]), "{case}");
        assert_eq!((red_at(&s, item, 0), identity(&s)), (saved, of(saved)), "{case}: read again by the watcher");
        assert_eq!(red_at(&s, item, 1), next, "{case}: the frame after it");

        if replaced {
            std::fs::write(&first, png(twin_red)).unwrap();
        }
        let r = s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
        let deleted = if replaced { json!([]) } else { json!([first]) };
        assert_eq!(r["deleted"], deleted, "{case}: only the file the first frame was decoded from");
        if replaced {
            assert_eq!(std::fs::read(&first).unwrap(), png(twin_red), "{case}: the file saved over it is kept");
        }
        if twins {
            assert_eq!(std::fs::read(&other).unwrap(), png(twin_red), "{case}: the twin is kept");
        }
    }
}

/// A CinemaDNG recording's frames `numbers` under `dir`, named `<prefix>_<number>.dng`.
fn recording(dir: &Path, prefix: &str, numbers: &[u8]) {
    std::fs::create_dir_all(dir).unwrap();
    for &n in numbers {
        std::fs::write(dir.join(format!("{prefix}_{n:06}.dng")), cinemadng_frame(0.3, n)).unwrap();
    }
}

fn media_kinds(s: &Session) -> Vec<(MediaKind, String)> {
    let mut kinds: Vec<(MediaKind, String)> = s.project.items.values().filter_map(|i| i.as_media().map(|m| (m.info.kind, i.name.clone()))).collect();
    kinds.sort_by(|a, b| a.1.cmp(&b.1));
    kinds
}

/// The folder a raw recording is written as comes in as one clip at the recording's rate. Photos without that rate and
/// the sound beside it come in as they are, and one undo takes all of it back.
#[test]
fn a_folder_of_a_raw_recording_imports_as_one_clip() {
    let dir = tmp_dir("import-raw-folder");
    let take = dir.join("Take");
    recording(&take, "A001", &[0, 1, 2, 3]);
    for n in 1..=2u8 {
        std::fs::write(take.join(format!("IMG_{n:04}.dng")), dng_frame(0.5, n, false)).unwrap();
    }
    std::fs::write(take.join("A001.wav"), filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000)).unwrap();
    let mut s = Session::default();
    let before = s.project.items.len();
    let r = s.execute("mediaBrowser.import", json!({"paths": [take], "imageSequence": false})).unwrap();
    assert!(r["errors"].as_array().is_none_or(Vec::is_empty), "{r}");
    assert_eq!(r["items"].as_array().map(Vec::len), Some(4), "{r}");
    assert_eq!(r["imageSequences"][0]["frames"], 4, "{r}");
    let kinds: Vec<MediaKind> = media_kinds(&s).into_iter().map(|k| k.0).collect();
    assert_eq!(kinds, [MediaKind::AudioOnly, MediaKind::ImageSequence, MediaKind::Still, MediaKind::Still]);
    let clip = s.project.items.values().filter_map(|i| i.as_media()).find(|m| m.info.kind == MediaKind::ImageSequence).unwrap();
    assert_eq!(clip.info.frame_rate(), FrameRate::FPS_23_976);
    assert_eq!(clip.info.duration, FrameRate::FPS_23_976.tick_of(4));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items.len(), before, "one step");
}

/// Two recordings in one folder are two clips, also in a folder below the one chosen; a missing frame is reported.
/// Frames picked one by one stay photos.
#[test]
fn each_recording_of_a_folder_is_a_clip_and_a_missing_frame_is_reported() {
    let dir = tmp_dir("import-raw-folders");
    let day = dir.join("Day");
    recording(&day.join("Raw"), "A001", &[0, 1, 3]);
    recording(&day.join("Raw"), "A002", &[5, 6]);
    let mut s = Session::default();
    let r = s.execute("mediaBrowser.import", json!({"paths": [day], "imageSequence": false})).unwrap();
    let mut clips: Vec<(u64, String)> =
        r["imageSequences"].as_array().unwrap().iter().map(|q| (q["frames"].as_u64().unwrap(), q["missing"].to_string())).collect();
    clips.sort();
    assert_eq!(clips, [(2, "[]".to_string()), (4, "[2]".to_string())], "{r}");
    assert_eq!(r["items"].as_array().map(Vec::len), Some(2), "{r}");

    let mut s = Session::default();
    let frames = [day.join("Raw/A001_000000.dng"), day.join("Raw/A001_000001.dng")];
    s.execute("mediaBrowser.import", json!({"paths": frames, "imageSequence": false})).unwrap();
    assert_eq!(media_kinds(&s).iter().map(|k| k.0).collect::<Vec<_>>(), [MediaKind::Still, MediaKind::Still]);
}

/// Ingest copies single files only: while it is on, a recording's frames come in one by one and every frame is copied.
#[test]
fn with_ingest_on_every_frame_of_a_recording_is_copied() {
    let dir = tmp_dir("import-raw-ingest");
    let take = dir.join("Take");
    recording(&take, "A001", &[0, 1]);
    let dest = dir.join("Ingest");
    let mut s = Session::default();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dest.to_string_lossy()})).unwrap();
    let r = s.execute("mediaBrowser.import", json!({"paths": [take], "imageSequence": false})).unwrap();
    assert_eq!(media_kinds(&s).iter().map(|k| k.0).collect::<Vec<_>>(), [MediaKind::Still, MediaKind::Still], "{r}");
    assert!(dest.join("A001_000000.dng").is_file() && dest.join("A001_000001.dng").is_file(), "{r}");
}
