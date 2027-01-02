//! Image sequences: File ▸ Import with Image Sequence, the Import image sequences setting,
//! missing frames, the indeterminate media timebase, timeline placement and project reopen.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use filmcraft_media::{FrameRequest, MediaKind};
use filmcraft_project::{ClipId, ItemId, MediaRef};
use filmcraft_time::FrameRate;
use serde_json::{Value, json};

use crate::media_test_util::tmp_dir;
use crate::{FsServices, Services, Session};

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
    use filmcraft_dng::tiff::tags;
    use filmcraft_dng::writer::{Compression, Options, Value, write};
    let (w, h) = (24, 16);
    let neutral = [0.6, 1.0, 0.7];
    let px: Vec<u16> =
        (0..w * h).map(|i| (level * [neutral[0], neutral[1], neutral[1], neutral[2]][(i / w % 2) * 2 + i % 2] * 4000.0 + 95.0).round() as u16).collect();
    let o = Options {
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

fn relink_image_sequence(force: bool) {
    let dir = tmp_dir(if force { "imgseq-relink-forced" } else { "imgseq-relink-checked" });
    let before = dir.join("before");
    let after = dir.join("after");
    std::fs::create_dir(&before).unwrap();

    let mut s = Session::default();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "25"})).unwrap();
    let paths = write_frames(&before, "shot_", &[3, 4, 5], "png");
    let id = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let original = s.project.item(id).unwrap().as_media().unwrap().info.clone();
    s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": "30"})).unwrap();

    let (prefix, first) = if force { ("replacement_", 6) } else { ("shot_", 3) };
    std::fs::rename(&before, &after).unwrap();
    if force {
        write_frames(&after, prefix, &[6, 7, 8], "png");
    }
    let path = after.join(format!("{prefix}{first:04}.png"));
    s.execute("media.relink", json!({"item": id.0, "path": path, "force": force})).unwrap();

    let m = s.project.item(id).unwrap().as_media().unwrap();
    assert_eq!(m.info.kind, MediaKind::ImageSequence);
    assert_eq!(m.info.frame_rate(), original.frame_rate(), "a preference change does not reinterpret existing media");
    assert_eq!(m.info.duration, original.duration);
    assert_eq!(red_at(&s, id, 0), 10 * first, "the selected frame, not the first sibling, starts the clip");
    assert_eq!(red_at(&s, id, 2), 10 * (first + 2), "a later source frame must not repeat the first");

    let project = dir.join("relinked.fcproj");
    s.execute("file.saveAs", json!({"path": project})).unwrap();
    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": project})).unwrap();
    assert_eq!(red_at(&reopened, id, 2), 10 * (first + 2), "the relinked sequence persists on reopen");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn checked_relink_keeps_a_moved_image_sequence() {
    relink_image_sequence(false);
}

#[test]
fn forced_relink_keeps_a_replaced_image_sequence() {
    relink_image_sequence(true);
}

fn add_script_mark(s: &mut Session, source: ItemId) {
    let script = s.execute("script.importText", json!({"name": "Script", "text": "a line"})).unwrap()["item"].as_u64().unwrap();
    let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
    let take = s.execute("script.addTake", json!({"item": script, "source": source.0, "startLine": line, "endLine": line})).unwrap()["take"].clone();
    s.execute("script.addMark", json!({"item": script, "take": take, "line": line, "sourceTime": 0})).unwrap();
}

#[test]
fn relink_checks_frames_after_the_first_for_same_footage() {
    let root = tmp_dir("imgseq-relink-changed-frame");
    let before = root.join("before");
    let after = root.join("after");
    std::fs::create_dir(&before).unwrap();
    let paths = write_frames(&before, "shot_", &[1, 2, 3], "png");
    let mut s = Session::default();
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    add_script_mark(&mut s, item);
    std::fs::rename(&before, &after).unwrap();
    image::RgbaImage::from_pixel(32, 18, image::Rgba([91, 99, 7, 255])).save(after.join("shot_0002.png")).unwrap();
    let path = after.join("shot_0001.png");

    let result = s.execute("media.search", json!({"folder": after, "item": item.0})).unwrap();
    let candidate = &result["results"][0]["candidates"][0];
    assert_eq!(candidate["identityMatch"], json!(false), "{result}");
    assert_eq!(candidate["ok"], json!(false), "{result}");
    let err = s.execute("media.relink", json!({"item": item.0, "path": path, "match": {"clipId": false}})).unwrap_err().to_string();
    assert!(err.contains(crate::relink::SCRIPT_MARKS_RELINK_REVIEW), "{err}");
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().media, MediaRef::File { path: paths[0].clone() });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_first_frame_identity_requires_script_review_even_for_a_move() {
    let root = tmp_dir("imgseq-relink-legacy-id");
    let before = root.join("before");
    let after = root.join("after");
    std::fs::create_dir(&before).unwrap();
    let paths = write_frames(&before, "shot_", &[1, 2, 3], "png");
    let mut s = Session::default();
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let legacy = crate::relink::identity_of(&*s.services, &paths[0]).unwrap();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().identity = Some(legacy);
    add_script_mark(&mut s, item);
    std::fs::rename(&before, &after).unwrap();
    let path = after.join("shot_0001.png");

    let err = s.execute("media.relink", json!({"item": item.0, "path": path})).unwrap_err().to_string();
    assert!(err.contains(crate::relink::SCRIPT_MARKS_RELINK_REVIEW), "{err}");
    s.execute("media.relink", json!({"item": item.0, "path": path, "confirmScriptSameFootage": true})).unwrap();
    assert_ne!(s.project.item(item).unwrap().as_media().unwrap().identity, Some(legacy));
    let project = root.join("relinked.fcproj");
    s.execute("file.saveAs", json!({"path": project})).unwrap();
    std::fs::rename(&after, &before).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": project})).unwrap();
    s.execute("media.relink", json!({"item": item.0, "path": paths[0]})).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// A sequence past the fingerprint's limits is known by its first frame only: a changed first
/// frame is other footage, an equal one proves nothing, and its files are never deleted.
#[test]
fn a_sequence_too_long_to_fingerprint_is_still_known_by_its_first_frame() {
    let root = tmp_dir("imgseq-relink-long");
    let (before, after) = (root.join("before"), root.join("after"));
    std::fs::create_dir(&before).unwrap();
    let paths = write_frames(&before, "shot_", &[1], "png");
    for frame in 2..=4097 {
        std::fs::hard_link(&paths[0], before.join(format!("shot_{frame:04}.png"))).unwrap();
    }
    let mut s = Session::default();
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let first = crate::relink::identity_of(&*s.services, &paths[0]).unwrap();
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().identity, Some(first));

    s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
    assert!(std::path::Path::new(&paths[0]).exists(), "the first frame does not confirm the whole sequence");

    std::fs::rename(&before, &after).unwrap();
    let path = after.join("shot_0001.png");
    let candidate = |s: &mut Session| s.execute("media.search", json!({"folder": after, "item": item.0})).unwrap()["results"][0]["candidates"][0].clone();
    assert_eq!(candidate(&mut s)["identityMatch"], json!(null));
    std::fs::remove_file(&path).unwrap();
    image::RgbaImage::from_pixel(32, 18, image::Rgba([91, 99, 7, 255])).save(&path).unwrap();
    let changed = candidate(&mut s);
    assert_eq!((&changed["identityMatch"], &changed["ok"]), (&json!(false), &json!(false)), "{changed}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A take from before sequences had an identity of their own keeps the first frame's. When its
/// source was deleted and the frames imported again, the marks can be kept after a review.
#[test]
fn a_take_with_a_first_frame_identity_keeps_its_marks_once_confirmed() {
    let root = tmp_dir("imgseq-rebind-legacy-id");
    let paths = write_frames(&root, "shot_", &[1, 2, 3], "png");
    let mut s = Session::default();
    let import = |s: &mut Session| item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let old = import(&mut s);
    let legacy = crate::relink::identity_of(&*s.services, &paths[0]).unwrap();
    Arc::make_mut(&mut s.project).item_mut(old).unwrap().as_media_mut().unwrap().identity = Some(legacy);
    add_script_mark(&mut s, old);
    s.execute("project.delete", json!({"items": [old.0]})).unwrap();
    let new = import(&mut s);
    let (script, take) = s.project.items.values().find_map(|i| Some((i.id, i.as_script()?.slates[0].takes[0].clone()))).unwrap();

    let mut params = json!({"item": script.0, "take": take.id.0, "source": new.0});
    let err = s.execute("script.rebindTake", params.clone()).unwrap_err().to_string();
    assert!(err.contains("confirmSameFootage"), "{err}");
    params["confirmSameFootage"] = json!(true);
    s.execute("script.rebindTake", params).unwrap();
    let rebound = s.project.item(script).unwrap().as_script().unwrap().take(take.id).unwrap();
    assert_eq!((rebound.source, &rebound.marks), (Some(new), &take.marks));
    assert_eq!(rebound.source_identity, s.project.item(new).unwrap().as_media().unwrap().identity);
    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Default)]
struct CountingDirectoryReads(AtomicUsize);

impl Services for CountingDirectoryReads {
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }

    fn write_file(&self, path: &str, data: &[u8]) -> io::Result<()> {
        FsServices.write_file(path, data)
    }

    fn file_size(&self, path: &str) -> io::Result<u64> {
        FsServices.file_size(path)
    }

    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        FsServices.file_loader()
    }

    fn list_dir(&self, dir: &str) -> Option<io::Result<Vec<String>>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        FsServices.list_dir(dir)
    }
}

fn check_sibling_relink_directory_reads(mode: &str) {
    let root = tmp_dir("imgseq-relink-siblings");
    let before = root.join("before");
    let after = root.join("after");
    std::fs::create_dir(&before).unwrap();
    let mut s = Session::default();
    let a = write_frames(&before, "a_", &[1, 2], "png");
    let b = write_frames(&before, "b_", &[3, 4], "png");
    let first = item_of(&s.execute("file.importImageSequence", json!({"path": a[0]})).unwrap());
    let second = item_of(&s.execute("file.importImageSequence", json!({"path": b[0]})).unwrap());
    std::fs::rename(&before, &after).unwrap();

    let services = Arc::new(CountingDirectoryReads::default());
    s.services = services.clone();
    let r = match mode {
        "Relink Others" => s.execute("media.relink", json!({"item": first.0, "path": after.join("a_0001.png")})),
        "Auto Relink remap" => s.execute("media.autoRelink", json!({"from": before, "to": after})),
        "Auto Relink folder" => s.execute("media.autoRelink", json!({"folder": after})),
        _ => panic!("unknown relink mode {mode}"),
    }
    .unwrap();
    let ids: Vec<_> = r["relinked"].as_array().unwrap().iter().map(|row| row["item"].as_u64().unwrap()).collect();
    assert_eq!(ids, [first.0, second.0], "{mode}: {r}");
    // Folder search reads the directory through its native index. Checking either sequence
    // must use that listing without calling the host again.
    let expected = usize::from(mode != "Auto Relink folder");
    assert_eq!(services.0.load(Ordering::Relaxed), expected, "{mode}: sibling sequences share one directory read");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn relink_others_lists_a_directory_once_for_sibling_sequences() {
    check_sibling_relink_directory_reads("Relink Others");
}

#[test]
fn auto_relink_remap_lists_a_directory_once_for_sibling_sequences() {
    check_sibling_relink_directory_reads("Auto Relink remap");
}

#[test]
fn auto_relink_folder_lists_a_directory_once_for_sibling_sequences() {
    check_sibling_relink_directory_reads("Auto Relink folder");
}
