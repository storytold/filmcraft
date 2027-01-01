//! Image sequences: File ▸ Import with Image Sequence, the Import image sequences setting,
//! missing frames, the indeterminate media timebase, timeline placement and project reopen.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use filmcraft_media::{FrameRequest, MediaKind};
use filmcraft_project::{ClipId, ItemId};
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

/// Only the later frame's stamp changes. The first frame, file count, total bytes and most
/// recent timestamp all stay the same, as does the record of a still using the first frame.
#[test]
fn a_later_sequence_frame_change_refreshes_the_original_and_stales_its_saved_proxy() {
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let modified = |path| std::fs::metadata(path).unwrap().modified().unwrap();
    let set_modified = |path, seconds: u64| {
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(mtime).unwrap();
    };
    set_modified(paths[0].as_str(), 40);
    set_modified(paths[1].as_str(), 10);
    set_modified(paths[2].as_str(), 20);
    let before_len = std::fs::metadata(&paths[2]).unwrap().len();
    let before_modified = modified(paths[2].as_str());
    let proxy = dir.path().join("proxy.png");
    image::RgbaImage::from_pixel(32, 18, image::Rgba([70, 99, 7, 255])).save(&proxy).unwrap();

    let mut s = Session::default();
    s.execute("prefs.set", json!({"key": "media.importImageSequences", "value": false})).unwrap();
    s.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    let item = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true, "fps": 30})).unwrap());
    let still = item_of(&s.execute("file.import", json!({"paths": [paths[0]]})).unwrap());
    let media = |s: &Session, id| s.project.item(id).unwrap().as_media().unwrap().clone();
    let initial = media(&s, item);
    let still_record = media(&s, still).last_read.unwrap();
    assert!(still_record.sequence_stamp_v2.is_none());
    assert_eq!(red_at(&s, item, 2), 30, "warm the original's later frame");
    let (_, origin) = s.media.open_copy(&s.project, item, &*s.services, s.media.last_change()).unwrap();
    assert_eq!(initial.last_read.as_ref(), Some(&origin));
    assert!(origin.sequence_stamp_v2.is_some(), "the proxy job records the whole sequence observation");
    let proxy_ref = filmcraft_project::MediaRef::File { path: proxy.to_string_lossy().into_owned() };
    let mut legacy = initial.clone();
    let mut first_only = origin.clone();
    first_only.sequence_stamp_v2 = None;
    legacy.last_read = Some(first_only.clone());
    legacy.attach_proxy(proxy_ref.clone(), Some(first_only));
    assert!(legacy.proxy_is_stale(), "older first-frame records cannot prove a sequence proxy current");
    std::sync::Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().attach_proxy(proxy_ref, Some(origin.clone()));
    assert!(s.media.use_proxies());
    assert!(!media(&s, item).proxy_is_stale());
    assert_eq!(red_at(&s, item, 0), 70, "the proxy supplies a distinct picture");
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]));

    let saved = dir.path().join("before-replacement.fcproj");
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    image::RgbaImage::from_pixel(32, 18, image::Rgba([200, 99, 7, 255])).save(&paths[2]).unwrap();
    set_modified(paths[2].as_str(), 30);
    assert_eq!(std::fs::metadata(&paths[2]).unwrap().len(), before_len);
    assert!(before_modified < modified(paths[2].as_str()));
    assert!(modified(paths[2].as_str()) < modified(paths[0].as_str()));

    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([item.0]));
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]));
    let refreshed = media(&s, item);
    assert_eq!((refreshed.info.frame_rate(), refreshed.info.duration), (initial.info.frame_rate(), initial.info.duration));
    assert_eq!(refreshed.identity, initial.identity, "the first-frame content identity is unchanged");
    let newer = refreshed.last_read.as_ref().unwrap();
    assert_ne!(newer.sequence_stamp_v2, origin.sequence_stamp_v2);
    assert_eq!(media(&s, still).last_read.as_ref(), Some(&still_record));
    assert!(refreshed.proxy_is_stale());
    assert_eq!(red_at(&s, item, 2), 200, "playback with proxies enabled reads the replaced original frame");

    // The saved copy predates the replacement. Reopening checks recorded proxy provenance
    // independently of the watcher and persists the same observation of the current original.
    let mut reopened = Session::default();
    reopened.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    reopened.execute("file.open", json!({"path": saved})).unwrap();
    crate::proxies_tests::reads_landed(&mut reopened);
    let restored = media(&reopened, item);
    assert_eq!((restored.info.frame_rate(), restored.info.duration), (initial.info.frame_rate(), initial.info.duration));
    assert_eq!(restored.last_read.as_ref(), Some(newer));
    assert_eq!(restored.proxy_made_from.as_ref(), Some(&origin));
    assert_eq!(media(&reopened, still).last_read.as_ref(), Some(&still_record));
    assert!(restored.proxy_is_stale());
    assert_eq!(red_at(&reopened, item, 2), 200);
}

/// Reads genuine generated frames but can withhold one listed frame's metadata.
struct UnstampedFrame {
    path: String,
    unstamped: AtomicBool,
    untimed: bool,
    listing_fails: AtomicBool,
    source_opens: AtomicUsize,
}

impl UnstampedFrame {
    fn new(path: &str, unstamped: bool) -> Self {
        Self {
            path: path.to_owned(),
            unstamped: AtomicBool::new(unstamped),
            untimed: false,
            listing_fails: AtomicBool::new(false),
            source_opens: AtomicUsize::new(0),
        }
    }

    fn withholds_stamp(&self, path: &str) -> bool {
        Path::new(path) == Path::new(&self.path) && self.unstamped.load(Ordering::Relaxed)
    }
}

impl Services for UnstampedFrame {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }

    fn write_file(&self, path: &str, bytes: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, bytes)
    }

    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        FsServices.file_size(path)
    }

    fn file_stamp(&self, path: &str) -> std::io::Result<Option<filmcraft_project::FileStamp>> {
        if self.withholds_stamp(path) {
            if self.untimed {
                FsServices.file_size(path)?;
                return Ok(None);
            }
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "synthetic unavailable frame stamp"));
        }
        FsServices.file_stamp(path)
    }

    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        if Path::new(path).file_name() == Path::new(&self.path).file_name() {
            self.source_opens.fetch_add(1, Ordering::Relaxed);
        }
        if self.untimed && self.withholds_stamp(path) {
            return Some(FsServices.read_file(path).map(|bytes| {
                let reader: filmcraft_media::SharedReader = Arc::new(filmcraft_media::reader::MemReader(bytes.into()));
                reader
            }));
        }
        FsServices.reader(path)
    }

    fn list_dir(&self, path: &str) -> Option<std::io::Result<Vec<String>>> {
        if self.listing_fails.load(Ordering::Relaxed) {
            return Some(Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "synthetic unavailable listing")));
        }
        FsServices.list_dir(path)
    }

    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        FsServices.file_loader()
    }
}

fn write_stamped_frame(path: &str, red: u8, seconds: u64) {
    image::RgbaImage::from_pixel(32, 18, image::Rgba([red, 99, 7, 255])).save(path).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_100_000 + seconds);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
}

#[test]
fn a_sequence_with_unreadable_metadata_refreshes_readable_frames() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    write_stamped_frame(&paths[2], 30, 20);
    let saved_origin = crate::media_pool::read_sequence_record(&paths[0], &FsServices).unwrap();
    assert!(saved_origin.sequence_stamp_v2.is_some());

    let services = Arc::new(UnstampedFrame::new(&paths[1], true));
    let mut s = Session::new(services.clone());
    s.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    let item = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true})).unwrap());
    let media = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().clone();
    assert!(media(&s).last_read.unwrap().sequence_stamp_v2.is_none(), "only complete provenance is recorded");
    let (_, partial_copy) = s.media.open_copy(&s.project, item, &*s.services, s.media.last_change()).unwrap();
    assert!(partial_copy.sequence_stamp.is_none() && partial_copy.sequence_stamp_v2.is_none(), "a proxy job cannot prove a partial sequence");
    let proxy_path = dir.path().join("proxy.png");
    write_stamped_frame(proxy_path.to_str().unwrap(), 70, 5);
    let proxy = filmcraft_project::MediaRef::File { path: proxy_path.to_string_lossy().into_owned() };
    let mut partial = media(&s);
    partial.attach_proxy(proxy.clone(), Some(partial_copy));
    assert!(partial.proxy_is_stale(), "two incomplete records cannot prove a proxy current");
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().attach_proxy(proxy.clone(), Some(saved_origin));
    assert!(s.media.use_proxies() && media(&s).proxy_is_stale());
    assert_eq!(red_at(&s, item, 0), 10, "unproven proxy falls back to the original");
    assert_eq!(red_at(&s, item, 2), 30, "load the original before the first watcher scan");

    write_stamped_frame(&paths[2], 200, 30);
    let refresh = |s: &mut Session| s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"].clone();
    assert_eq!(refresh(&mut s), json!([item.0]), "the import baseline includes the readable later frame");
    assert_eq!(red_at(&s, item, 2), 200);
    assert!(media(&s).last_read.unwrap().sequence_stamp_v2.is_none());
    assert_eq!(refresh(&mut s), json!([]), "an unchanged partial observation does not churn");

    std::fs::remove_file(&paths[1]).unwrap();
    assert_eq!(refresh(&mut s), json!([item.0]), "a missing frame differs from a listed frame without a stamp");
    assert!(media(&s).last_read.unwrap().sequence_stamp_v2.is_some(), "a known gap has complete provenance");
    assert!(media(&s).proxy_is_stale());
    assert_eq!(red_at(&s, item, 1), 10, "a gap holds the previous frame");

    write_stamped_frame(&paths[1], 50, 40);
    assert_eq!(refresh(&mut s), json!([item.0]), "a recreated frame is present even before its stamp is readable");
    assert!(media(&s).last_read.unwrap().sequence_stamp_v2.is_none());
    assert_eq!(red_at(&s, item, 1), 50);
    services.unstamped.store(false, Ordering::Relaxed);
    assert_eq!(refresh(&mut s), json!([item.0]), "recovering the stamp changes the observation");
    let complete = media(&s).last_read.unwrap();
    assert!(complete.sequence_stamp_v2.is_some());
    assert_eq!(refresh(&mut s), json!([]));
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().attach_proxy(proxy, Some(complete));
    assert!(!media(&s).proxy_is_stale());
    assert_eq!(red_at(&s, item, 0), 70, "the proxy can play with matching complete provenance");
}

#[test]
fn an_older_background_scan_cannot_replace_the_refreshed_partial_sequence_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    write_stamped_frame(&paths[2], 30, 20);
    let services = Arc::new(UnstampedFrame::new(&paths[1], true));
    let mut s = Session::new(services);
    let item = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true})).unwrap());
    let refresh = |s: &mut Session| s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"].clone();
    assert_eq!(refresh(&mut s), json!([]));

    write_stamped_frame(&paths[2], 120, 30);
    finish_scan_without_installing(&mut s);

    write_stamped_frame(&paths[2], 130, 40);
    assert_eq!(refresh(&mut s), json!([item.0]));
    assert_eq!(s.poll_media_scan().unwrap().unwrap()["refreshed"], json!([]), "older sequence observations were superseded");
    assert_eq!(red_at(&s, item, 2), 130, "keep the synchronously refreshed source");

    write_stamped_frame(&paths[2], 120, 30);
    assert_eq!(refresh(&mut s), json!([item.0]), "a real return to the older sequence state must still be seen");
    assert_eq!(red_at(&s, item, 2), 120);
    assert_eq!(refresh(&mut s), json!([]));
}

#[test]
fn reopening_a_sequence_does_not_accept_older_proxy_proof_after_a_partial_look() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let services = Arc::new(UnstampedFrame::new(&paths[1], false));
    let mut s = Session::new(services.clone());
    s.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    let item = item_of(&s.execute("file.import", json!({"paths": [paths[0]], "imageSequence": true})).unwrap());
    let origin = s.project.item(item).unwrap().as_media().unwrap().last_read.clone().unwrap();
    assert!(origin.sequence_stamp_v2.is_some());
    let proxy_path = dir.path().join("proxy.png");
    write_stamped_frame(proxy_path.to_str().unwrap(), 70, 5);
    let proxy = filmcraft_project::MediaRef::File { path: proxy_path.to_string_lossy().into_owned() };
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().attach_proxy(proxy, Some(origin.clone()));
    assert_eq!(red_at(&s, item, 0), 70);
    let saved = dir.path().join("complete-proxy.fcproj");
    s.execute("file.saveAs", json!({"path": saved})).unwrap();

    let mut reopened = Session::new(services.clone());
    reopened.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    reopened.execute("file.open", json!({"path": saved})).unwrap();
    assert!(!reopened.pending_reads.is_empty(), "reopen has a proxy provenance read to land");
    let asked = reopened.pending_reads.asked.load(Ordering::Acquire);
    let path = crate::media_watch::MediaPath::of(reopened.project.item(item).unwrap().as_media().unwrap()).unwrap();

    services.unstamped.store(true, Ordering::Relaxed);
    // Reconcile installed source info before polling any jobs, then deliver the complete
    // record the background read could have captured before the stamp error appeared.
    assert_eq!(refresh_without_polling_reads(&mut reopened), json!([item.0]));
    reopened.land_reads(vec![(path, origin.clone(), crate::media_watch::Made::Asked(asked))]);
    let media = reopened.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(media.proxy_made_from.as_ref(), Some(&origin), "saved complete provenance is preserved");
    assert!(media.last_read.as_ref().unwrap().sequence_stamp_v2.is_none(), "reopening records no partial sequence stamp");
    assert!(media.proxy_is_stale(), "the older complete read cannot make the proxy current");
    assert_eq!(red_at(&reopened, item, 0), 10);
    crate::proxies_tests::reads_landed(&mut reopened);
    assert_eq!(reopened.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([]));
}

fn finish_scan_without_installing(s: &mut Session) {
    s.start_media_scan();
    let scan = s.media_scan.as_ref().expect("background scan started");
    let start = std::time::Instant::now();
    while !scan.is_ready() {
        assert!(start.elapsed() < Duration::from_secs(10), "background scan did not finish");
        std::thread::yield_now();
    }
}

/// Take a manual look without Session::execute first polling the verification result.
fn refresh_without_polling_reads(s: &mut Session) -> Value {
    crate::media_watch::refresh_changed(s, &json!({})).unwrap()["refreshed"].clone()
}

fn save_proxied_sequence(s: &mut Session, first: &str, document: &Path) -> (ItemId, filmcraft_project::FileRecord) {
    s.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": first, "fps": 25})).unwrap());
    let media = Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
    let origin = media.last_read.clone().unwrap();
    assert!(origin.sequence_stamp_v2.is_some());
    let proxy_path = document.with_file_name("proxy.png");
    write_stamped_frame(proxy_path.to_str().unwrap(), 70, 5);
    let proxy = filmcraft_project::MediaRef::File { path: proxy_path.to_string_lossy().into_owned() };
    media.attach_proxy(proxy, Some(origin.clone()));
    assert_eq!(red_at(s, item, 0), 70);
    s.execute("file.saveAs", json!({"path": document})).unwrap();
    (item, origin)
}

#[test]
fn a_grown_sequence_reopens_at_its_new_duration_in_either_verification_order() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let document = dir.path().join("three-frames.fcproj");
    let mut s = demo();
    let (item, origin) = save_proxied_sequence(&mut s, &paths[0], &document);
    let media = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().clone();
    let rate = FrameRate::FPS_25;
    assert_eq!(media(&s).info.duration, rate.tick_of(3));

    write_frames(dir.path(), "shot_", &[4], "bmp");
    let four_frames = crate::media_pool::read_sequence_record(&paths[0], &FsServices).unwrap();
    assert_ne!(origin.sequence_stamp_v2, four_frames.sequence_stamp_v2);
    // A prior session could save the newer verification record with the old installed info.
    let mixed = dir.path().join("mixed.fcproj");
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = Some(four_frames.clone());
    s.execute("file.saveAs", json!({"path": mixed})).unwrap();

    for (document, verify_first) in [(&document, true), (&document, false), (&mixed, true)] {
        let mut reopened = Session::default();
        reopened.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
        reopened.execute("file.open", json!({"path": document})).unwrap();
        assert_eq!(media(&reopened).info.duration, rate.tick_of(3));
        if verify_first {
            crate::proxies_tests::reads_landed(&mut reopened);
            assert_eq!(media(&reopened).last_read.as_ref(), Some(&four_frames));
            assert_eq!(media(&reopened).info.duration, rate.tick_of(3), "verification installs no source info");
        }
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([item.0]), "{document:?}, verify first: {verify_first}");
        crate::proxies_tests::reads_landed(&mut reopened);
        assert_eq!(media(&reopened).info.duration, rate.tick_of(4));
        assert_eq!(media(&reopened).proxy_made_from.as_ref(), Some(&origin));
        assert!(media(&reopened).proxy_is_stale(), "the proxy still represents only three frames");
        assert_eq!(red_at(&reopened, item, 3), 40, "show the new original frame");
        let end = reopened.active_sequence().unwrap().duration();
        let r = reopened.execute("timeline.place", json!({"item": item.0, "track": "V1", "time": end.0})).unwrap();
        let clip = ClipId(r["clips"][0].as_u64().unwrap());
        let duration = reopened.active_sequence().unwrap().find_item(clip).unwrap().1.duration;
        assert_eq!(duration, reopened.sequence_rate().snap_nearest(rate.tick_of(4)));
        assert_ne!(duration, reopened.sequence_rate().snap_nearest(rate.tick_of(3)));
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([]));
    }
}

#[test]
fn the_first_watch_reconciles_a_cached_partial_sequence_after_verification() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let document = dir.path().join("partial.fcproj");
    let (item, _) = save_proxied_sequence(&mut Session::default(), &paths[0], &document);
    let services = Arc::new(UnstampedFrame::new(&paths[1], true));
    let mut reopened = Session::new(services);
    reopened.execute("file.open", json!({"path": document})).unwrap();
    crate::proxies_tests::reads_landed(&mut reopened);
    let stamp = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().last_read.as_ref().unwrap().sequence_stamp_v2;
    assert!(stamp(&reopened).is_none());
    assert_eq!(red_at(&reopened, item, 2), 30);
    write_stamped_frame(&paths[2], 200, 20);
    assert_eq!(refresh_without_polling_reads(&mut reopened), json!([item.0]));
    assert_eq!(red_at(&reopened, item, 2), 200);
    assert!(stamp(&reopened).is_none());
    assert_eq!(refresh_without_polling_reads(&mut reopened), json!([]));
}

#[test]
fn a_partial_refresh_uses_the_slots_of_the_source_it_actually_opened() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    write_stamped_frame(&paths[2], 30, 20);
    let mut s = Session::new(Arc::new(UnstampedFrame::new(&paths[1], true)));
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    write_stamped_frame(&paths[2], 120, 30);
    finish_scan_without_installing(&mut s); // The scan observes B.
    write_stamped_frame(&paths[2], 130, 40); // The triggered open observes and displays C.
    assert_eq!(s.poll_media_scan().unwrap().unwrap()["refreshed"], json!([item.0]));
    assert_eq!(red_at(&s, item, 2), 130);
    write_stamped_frame(&paths[2], 120, 30);
    assert_eq!(refresh_without_polling_reads(&mut s), json!([item.0]), "returning to B changes the installed C");
    assert_eq!(red_at(&s, item, 2), 120);
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
}

#[test]
fn a_present_untimed_first_frame_does_not_hide_later_edits() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let services = Arc::new(UnstampedFrame { untimed: true, ..UnstampedFrame::new(&paths[0], true) });
    let mut s = Session::new(services.clone());
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let record = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().last_read.clone().unwrap();
    assert!(record(&s).stamp.is_none() && record(&s).sequence_stamp_v2.is_none());
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]), "the import observed an untimed first slot");
    assert_eq!(red_at(&s, item, 2), 30);
    write_stamped_frame(&paths[2], 200, 20);
    assert_eq!(refresh_without_polling_reads(&mut s), json!([item.0]));
    assert_eq!(red_at(&s, item, 2), 200);
    assert!(record(&s).sequence_stamp_v2.is_none());
    std::fs::remove_file(&paths[0]).unwrap();
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]), "an absent first frame cannot open a sequence");
    write_stamped_frame(&paths[0], 10, 30);
    services.unstamped.store(false, Ordering::Relaxed);
    assert_eq!(refresh_without_polling_reads(&mut s), json!([item.0]));
    assert!(record(&s).sequence_stamp_v2.is_some());
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
}

#[test]
fn a_failed_sequence_listing_blocks_delayed_proxy_proof_until_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let document = dir.path().join("listing.fcproj");
    let (item, origin) = save_proxied_sequence(&mut Session::default(), &paths[0], &document);
    let services = Arc::new(UnstampedFrame::new(&paths[1], false));
    for verify_first in [true, false] {
        let mut reopened = Session::new(services.clone());
        reopened.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
        reopened.execute("file.open", json!({"path": document})).unwrap();
        let proxy_is_stale = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().proxy_is_stale();
        let path = crate::media_watch::MediaPath::of(reopened.project.item(item).unwrap().as_media().unwrap()).unwrap();
        let asked = reopened.pending_reads.asked.load(Ordering::Acquire);
        if verify_first {
            crate::proxies_tests::reads_landed(&mut reopened);
            assert!(!proxy_is_stale(&reopened), "normal verification can land before any watcher look");
            assert_eq!(red_at(&reopened, item, 0), 70);
        }
        services.listing_fails.store(true, Ordering::Relaxed);
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([]));
        if !verify_first {
            reopened.land_reads(vec![(path, origin.clone(), crate::media_watch::Made::Asked(asked))]);
        }
        assert!(proxy_is_stale(&reopened));
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([]));
        crate::proxies_tests::reads_landed(&mut reopened);
        assert!(proxy_is_stale(&reopened));
        services.listing_fails.store(false, Ordering::Relaxed);
        if !verify_first {
            reopened.read_anew(&[item]);
            crate::proxies_tests::reads_landed(&mut reopened);
            assert!(!proxy_is_stale(&reopened), "a new verification can succeed after the listing recovers");
        }
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([item.0]));
        assert!(!proxy_is_stale(&reopened));
        assert_eq!(red_at(&reopened, item, 0), 70);
        assert_eq!(refresh_without_polling_reads(&mut reopened), json!([]));
    }
}

#[test]
fn a_second_import_cannot_advance_another_items_installed_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2, 3], "bmp");
    let mut s = Session::default();
    let first = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0], "fps": 25})).unwrap());
    write_frames(dir.path(), "shot_", &[4], "bmp");
    let second = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0], "fps": 30})).unwrap());
    let info = |s: &Session, id| s.project.item(id).unwrap().as_media().unwrap().info.clone();
    assert_eq!(info(&s, first).duration, FrameRate::FPS_25.tick_of(3));
    assert_eq!(info(&s, second).duration, FrameRate::FPS_30.tick_of(4));
    assert_eq!(refresh_without_polling_reads(&mut s), json!([first.0, second.0]));
    assert_eq!(info(&s, first).duration, FrameRate::FPS_25.tick_of(4));
    assert_eq!(info(&s, second).duration, FrameRate::FPS_30.tick_of(4));
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
}

#[test]
fn an_unchanged_sequence_watch_preserves_the_user_start_timecode() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "timecode_", &[1, 2, 3], "bmp");
    let mut s = Session::default();
    let item = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let info = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.clone();
    assert!(info(&s).start_timecode.is_none(), "the source has no timecode");
    s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": 100})).unwrap();
    let revision = s.revision;

    finish_scan_without_installing(&mut s);
    assert_eq!(s.poll_media_scan().unwrap().unwrap()["refreshed"], json!([]));
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
    assert_eq!(s.revision, revision, "no-op looks did not install a source or repaint");
    assert_eq!(info(&s).start_timecode, Some(100));

    write_stamped_frame(&paths[2], 200, 20);
    assert_eq!(refresh_without_polling_reads(&mut s), json!([item.0]));
    assert_eq!(red_at(&s, item, 2), 200, "a real edit still installs a source");
    assert!(info(&s).start_timecode.is_none(), "an actual reread takes the file's timecode as before");
}

#[test]
fn reopening_preserves_the_saved_sequence_timecode_only_for_the_same_source() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "timecode_", &[1, 2, 3], "bmp");
    let document = dir.path().join("timecode.fcproj");
    let mut s = Session::default();
    let (item, saved_read) = save_proxied_sequence(&mut s, &paths[0], &document);
    s.execute("clip.modifyTimecode", json!({"item": item.0, "frame": 100})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    drop(s);

    let media = |session: &Session| session.project.item(item).unwrap().as_media().unwrap().clone();
    let mut unchanged = Session::default();
    unchanged.execute("file.open", json!({"path": document})).unwrap();
    assert_eq!(media(&unchanged).info.start_timecode, Some(100));
    finish_scan_without_installing(&mut unchanged);
    assert_eq!(unchanged.poll_media_scan().unwrap().unwrap()["refreshed"], json!([item.0]));
    assert_eq!(media(&unchanged).info.start_timecode, Some(100));
    drop(unchanged);

    write_stamped_frame(&paths[2], 200, 20);
    let mut changed = Session::default();
    changed.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    changed.execute("file.open", json!({"path": document})).unwrap();
    crate::proxies_tests::reads_landed(&mut changed);
    let before_scan = media(&changed);
    let verified_stamp = before_scan.last_read.as_ref().unwrap().sequence_stamp_v2.expect("verification read proved the changed sequence");
    assert_ne!(Some(verified_stamp), saved_read.sequence_stamp_v2);
    assert_eq!(before_scan.info.start_timecode, Some(100), "proxy verification does not install source info");
    finish_scan_without_installing(&mut changed);
    assert_eq!(changed.poll_media_scan().unwrap().unwrap()["refreshed"], json!([item.0]));
    assert!(media(&changed).info.start_timecode.is_none(), "a real change still takes the file's timecode");
    assert!(media(&changed).proxy_is_stale());
    assert_eq!(red_at(&changed, item, 2), 200);
}

#[test]
fn an_unchanged_failed_sequence_is_retried_only_on_request_or_new_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "corrupt_", &[1, 2], "bmp");
    let services = Arc::new(UnstampedFrame::new(&paths[0], false));
    let mut s = Session::new(services.clone());
    let (item, _) = save_proxied_sequence(&mut s, &paths[0], &dir.path().join("broken.fcproj"));
    let media = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().clone();
    let opens = || services.source_opens.load(Ordering::Relaxed);
    let auto = |s: &mut Session| {
        finish_scan_without_installing(s);
        s.poll_media_scan().unwrap().unwrap()["refreshed"].clone()
    };
    let unproven = |s: &Session| {
        let clip = media(s);
        assert!(clip.proxy_is_stale());
        assert!(clip.last_read.as_ref().unwrap().current_sequence_stamp().is_none());
    };
    assert!(!media(&s).proxy_is_stale());
    let original_opens = opens();
    std::fs::write(&paths[0], b"corrupt BMP bytes").unwrap();
    assert_eq!(auto(&mut s), json!([]));
    assert_eq!(opens(), original_opens + 1, "try a changed sequence once");
    unproven(&s);

    let revision = s.revision;
    for _ in 0..2 {
        assert_eq!(auto(&mut s), json!([]));
        assert_eq!(opens(), original_opens + 1, "unchanged scans did not even open the reader");
        assert_eq!(s.revision, revision, "unchanged failure did not repaint");
        unproven(&s);
    }

    let metadata_only = crate::media_pool::read_sequence_record(&paths[0], &*services).unwrap();
    assert!(metadata_only.current_sequence_stamp().is_some(), "a metadata read alone does not test decoding");
    s.read_anew(&[item]);
    crate::proxies_tests::reads_landed(&mut s);
    unproven(&s);

    let before_retry = opens();
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
    assert_eq!(opens(), before_retry + 1, "an explicit refresh attempts the same failed observation");
    unproven(&s);
    assert_eq!(auto(&mut s), json!([]));
    assert_eq!(opens(), before_retry + 1, "automatic suppression resumes after the manual failure");

    write_stamped_frame(&paths[0], 150, 40);
    assert_eq!(auto(&mut s), json!([item.0]));
    assert_eq!(opens(), before_retry + 2, "changed metadata permits recovery without a manual refresh");
    assert!(media(&s).last_read.unwrap().current_sequence_stamp().is_some());
    assert!(media(&s).proxy_is_stale(), "the recovered original contains different pixels");
    assert_eq!(red_at(&s, item, 0), 150);
    let before_noop = opens();
    assert_eq!(auto(&mut s), json!([]));
    assert_eq!(opens(), before_noop);
}

/// A case-sensitive listing backed by two actual BMPs even on a case-insensitive host.
struct CaseDistinctSequenceNames;

impl CaseDistinctSequenceNames {
    fn backing(path: &str) -> std::path::PathBuf {
        let path = Path::new(path);
        match path.file_name().and_then(|name| name.to_str()) {
            Some("shot_0003.BMP") => path.with_file_name("upper-frame.bmp"),
            Some("shot_0003.bmp") => path.with_file_name("lower-frame.bmp"),
            _ => path.to_owned(),
        }
    }
}

impl Services for CaseDistinctSequenceNames {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(&Self::backing(path).to_string_lossy())
    }

    fn write_file(&self, path: &str, bytes: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, bytes)
    }

    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        FsServices.reader(&Self::backing(path).to_string_lossy())
    }

    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        FsServices.file_size(&Self::backing(path).to_string_lossy())
    }

    fn file_stamp(&self, path: &str) -> std::io::Result<Option<filmcraft_project::FileStamp>> {
        FsServices.file_stamp(&Self::backing(path).to_string_lossy())
    }

    fn list_dir(&self, path: &str) -> Option<std::io::Result<Vec<String>>> {
        FsServices.list_dir(path).map(|listing| {
            listing.map(|names| {
                names
                    .into_iter()
                    .map(|name| match name.as_str() {
                        "upper-frame.bmp" => "shot_0003.BMP".into(),
                        "lower-frame.bmp" => "shot_0003.bmp".into(),
                        _ => name,
                    })
                    .collect()
            })
        })
    }

    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        Some(Arc::new(|path: &str| CaseDistinctSequenceNames.read_file(path)))
    }
}

fn v1_sequence_stamp(first: &str, services: &dyn Services) -> filmcraft_project::ImageSequenceStamp {
    let frames = crate::media_pool::image_sequence_frames(first, services).unwrap();
    let digest = frames.iter().fold(0, |digest, path| match path {
        None => crate::relink::fingerprint(digest, &[], &[]),
        Some(path) => {
            let stamp = services.file_stamp(path).unwrap().unwrap();
            crate::relink::fingerprint(digest, &stamp.size.to_le_bytes(), &stamp.modified.to_le_bytes())
        }
    });
    filmcraft_project::ImageSequenceStamp(digest)
}

#[test]
fn the_chosen_case_distinct_frame_invalidates_proxy_proof_even_with_equal_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let old_root = dir.path().join("source");
    let new_root = dir.path().join("relocated");
    std::fs::create_dir(&old_root).unwrap();
    let paths = write_frames(&old_root, "shot_", &[1, 2], "bmp");
    let upper = old_root.join("upper-frame.bmp");
    let lower = old_root.join("lower-frame.bmp");
    write_stamped_frame(upper.to_str().unwrap(), 120, 20);
    write_stamped_frame(lower.to_str().unwrap(), 200, 20);
    let attributes = |path: &Path| FsServices.file_stamp(path.to_str().unwrap()).unwrap().unwrap();
    assert_eq!(attributes(&upper), attributes(&lower), "same size and modification time");
    assert_ne!(std::fs::read(&upper).unwrap(), std::fs::read(&lower).unwrap(), "different frame pixels");

    let services = Arc::new(CaseDistinctSequenceNames);
    let mut s = Session::new(services.clone());
    let (item, origin) = save_proxied_sequence(&mut s, &paths[0], &old_root.join("original-v2.fcproj"));
    assert!(origin.sequence_stamp.is_none() && origin.current_sequence_stamp().is_some());
    let v1 = v1_sequence_stamp(&paths[0], &*services);
    let legacy_origin = filmcraft_project::FileRecord { sequence_stamp: Some(v1), sequence_stamp_v2: None, ..origin.clone() };
    let current_project = s.project.clone();
    let clip = Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap();
    clip.last_read = Some(legacy_origin.clone());
    clip.proxy_made_from = Some(legacy_origin.clone());
    let v1_document = old_root.join("legacy-v1.fcproj");
    s.execute("file.saveAs", json!({"path": v1_document})).unwrap();
    s.project = current_project;

    let mut legacy = Session::new(services.clone());
    legacy.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    legacy.execute("file.open", json!({"path": v1_document})).unwrap();
    crate::proxies_tests::reads_landed(&mut legacy);
    let media = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().clone();
    let old = media(&legacy);
    assert!(old.proxy.is_some() && old.proxy_is_stale(), "keep the legacy attachment without selecting it");
    assert_eq!(old.proxy_made_from.as_ref(), Some(&legacy_origin));
    assert_eq!(old.last_read.as_ref(), Some(&origin), "a new complete read produces v2 but does not upgrade the old proxy");
    assert_eq!(red_at(&legacy, item, 2), 120, "the uppercase name originally wins");
    drop(legacy);

    assert!(!media(&s).proxy_is_stale());
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));
    std::fs::remove_file(&upper).unwrap();
    assert_eq!(v1_sequence_stamp(&paths[0], &*services), v1, "the old digest cannot detect the alternate");
    assert_eq!(refresh_without_polling_reads(&mut s), json!([item.0]));
    let switched = media(&s);
    assert_ne!(switched.last_read.as_ref().unwrap().current_sequence_stamp(), origin.current_sequence_stamp());
    assert!(switched.proxy_is_stale());
    assert_eq!(red_at(&s, item, 2), 200, "the refreshed original uses the other name");
    assert_eq!(refresh_without_polling_reads(&mut s), json!([]));

    let mut previously_saved = Session::new(services.clone());
    previously_saved.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    previously_saved.execute("file.open", json!({"path": old_root.join("original-v2.fcproj")})).unwrap();
    crate::proxies_tests::reads_landed(&mut previously_saved);
    assert!(media(&previously_saved).proxy_is_stale(), "reopen rejects the proxy for the removed name before any watcher look");
    assert_eq!(red_at(&previously_saved, item, 2), 200);
    drop(previously_saved);

    let new_proxy = old_root.join("replacement-proxy.png");
    write_stamped_frame(new_proxy.to_str().unwrap(), 80, 5);
    let current_origin = switched.last_read.unwrap();
    crate::proxies::attach(&mut s, &[(item, new_proxy.to_string_lossy().into_owned())], true).unwrap();
    assert_eq!(media(&s).proxy_made_from.as_ref(), Some(&current_origin), "manual attachment records the observed v2");
    assert_eq!(red_at(&s, item, 0), 80);
    s.execute("file.saveAs", json!({"path": old_root.join("replacement-v2.fcproj")})).unwrap();
    drop(s);

    // Move the whole folder with its existing file stamps. Neither media path can fall back
    // to the saved location after the move.
    let last_frame_stamp = attributes(&lower);
    std::fs::rename(&old_root, &new_root).unwrap();
    assert!(!old_root.exists());
    assert_eq!(attributes(&new_root.join("lower-frame.bmp")), last_frame_stamp);

    let mut relocated = Session::new(services);
    relocated.execute("prefs.set", json!({"key": "media.enableProxies", "value": true})).unwrap();
    relocated.execute("file.open", json!({"path": new_root.join("replacement-v2.fcproj")})).unwrap();
    crate::proxies_tests::reads_landed(&mut relocated);
    let moved = media(&relocated);
    let original_at_new_root = moved.last_read.as_ref().unwrap();
    assert_ne!(original_at_new_root.file, current_origin.file, "the verification read did move");
    assert_eq!(original_at_new_root.current_sequence_stamp(), current_origin.current_sequence_stamp());
    assert_eq!(moved.proxy_made_from.as_ref(), Some(&current_origin));
    assert!(!moved.proxy_is_stale());
    assert_eq!(red_at(&relocated, item, 0), 80);
    assert_eq!(refresh_without_polling_reads(&mut relocated), json!([item.0]));
    assert_eq!(refresh_without_polling_reads(&mut relocated), json!([]));
}

#[test]
fn manual_sequence_attachment_without_current_proof_stays_stale_and_is_not_collected() {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(dir.path(), "shot_", &[1, 2], "bmp");
    let ordinary = dir.path().join("still.png");
    let proxy = dir.path().join("proxy.png");
    write_stamped_frame(ordinary.to_str().unwrap(), 10, 10);
    write_stamped_frame(proxy.to_str().unwrap(), 60, 20);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Collect Files", "video": 1, "audio": 0})).unwrap();
    let sequence = item_of(&s.execute("file.importImageSequence", json!({"path": paths[0]})).unwrap());
    let still = item_of(&s.execute("file.import", json!({"paths": [ordinary]})).unwrap());
    let proxy_path = proxy.to_string_lossy().into_owned();
    Arc::make_mut(&mut s.project)
        .item_mut(still)
        .unwrap()
        .as_media_mut()
        .unwrap()
        .attach_proxy(filmcraft_project::MediaRef::File { path: proxy_path.clone() }, None);

    for legacy_or_incomplete in [Some(filmcraft_project::ImageSequenceStamp(33)), None] {
        let seq = Arc::make_mut(&mut s.project).item_mut(sequence).unwrap().as_media_mut().unwrap();
        let record = seq.last_read.as_mut().unwrap();
        record.sequence_stamp = legacy_or_incomplete;
        record.sequence_stamp_v2 = None;
        crate::proxies::attach(&mut s, &[(sequence, proxy_path.clone())], true).unwrap();
        let seq = s.project.item(sequence).unwrap().as_media().unwrap();
        assert!(seq.proxy.is_some() && seq.proxy_is_stale());
        assert!(seq.proxy_made_from.is_none(), "manual attach does not emit a legacy or incomplete proof");
        let plan = |s: &mut Session, proxies| {
            s.execute(
                "file.projectManager",
                json!({"destination": dir.path().join("collect"), "dryRun": true, "excludeUnused": false, "includeProxies": proxies}),
            )
            .unwrap()["resultBytes"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(plan(&mut s, true) - plan(&mut s, false), std::fs::metadata(&proxy).unwrap().len(), "only the ordinary no-origin proxy is collected");
    }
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
