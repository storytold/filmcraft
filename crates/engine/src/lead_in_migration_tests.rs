//! #5004, #5730: an MXF cut inside an open GOP now presents from its first key picture, so its
//! media times start later than a project saved before counted them. Opening such a project must
//! move its edits back by the dropped lead-in once, keep a fresh project as it is, and not let a
//! proxy made from the old reading play beside the original's sound.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_media::{FrameRequest, MediaSource, SharedSource};
use filmcraft_project::{FileRecord, ItemId, ItemKind, MediaIdentity, MediaRef, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::Session;
use crate::media_test_util::tmp_dir;

const RATE: FrameRate = FrameRate::FPS_25;

/// A 25 fps MPEG-2 camera file with open GOPs and PCM sound, and an excerpt cut from it with
/// `ffmpeg -c copy`, which starts on a key picture whose leading B pictures predict from the GOP
/// the cut left behind. `None` without ffmpeg; an ffmpeg that can't make them fails the test.
fn files(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let ff = filmcraft_testkit::ffmpeg_or_skip(concat!(module_path!(), ":", line!()))?;
    let cam = dir.join("camera.mxf");
    #[rustfmt::skip]
    let args = [
        "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=25:duration=4",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=4",
        "-c:v", "mpeg2video", "-g", "12", "-bf", "2", "-flags", "-cgop", "-c:a", "pcm_s16le",
    ];
    filmcraft_testkit::fixtures::generate_with_ffmpeg(&ff, &cam, &args).expect("ffmpeg could not make the MPEG-2 camera file");
    let cut = dir.join("excerpt.mxf");
    let cam_s = cam.to_string_lossy().into_owned();
    filmcraft_testkit::fixtures::generate_with_ffmpeg(&ff, &cut, &["-ss", "1", "-i", &cam_s, "-t", "2", "-c", "copy"])
        .expect("ffmpeg could not cut the excerpt");
    Some((cam, cut))
}

fn import(s: &mut Session, path: &Path) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap())
}

/// The source the lead-in migration opens for `item` now.
fn probe(s: &Session, item: ItemId) -> Option<SharedSource> {
    match s.media.mxf_lead_in(&s.project, item, &*s.services) {
        crate::media_pool::LeadInProbe::Opened { source, .. } => Some(source),
        _ => None,
    }
}

fn lead_in(s: &Session, item: ItemId) -> Tick {
    probe(s, item).map_or(Tick::ZERO, |src| src.dropped_lead_in())
}

/// Every clip that shows `item` matches one of `before` by id, and none is missing.
fn same_clips(before: &[TrackItem], after: &[TrackItem]) {
    let ids = |c: &[TrackItem]| c.iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(ids(after), ids(before), "the reopened project has the same clips");
    assert!(after.len() >= 2, "a video clip and its sound");
}

/// Every clip that shows `item`, video and sound.
fn clips(s: &Session, item: ItemId) -> Vec<TrackItem> {
    let mut out = Vec::new();
    for it in s.project.items.values() {
        if let ItemKind::Sequence(q) = &it.kind {
            out.extend(q.all_tracks().flat_map(|t| t.items.iter()).filter(|ti| ti.item == item).cloned());
        }
    }
    out
}

/// Place `item` in a new sequence, its clips starting at source time `source_in`.
fn place_at(s: &mut Session, item: ItemId, source_in: Tick) {
    s.execute("file.newSequence", json!({"video": 1, "audio": 1})).unwrap();
    s.execute("timeline.place", json!({"item": item.0, "track": "V1", "seconds": 0.0})).unwrap();
    s.edit("trim", |p, _| {
        for it in p.items.values_mut() {
            let ItemKind::Sequence(q) = &mut it.kind else { continue };
            for t in std::sync::Arc::make_mut(q).all_tracks_mut() {
                for ti in t.items.iter_mut().filter(|ti| ti.item == item) {
                    ti.source_in = source_in;
                    ti.duration = RATE.tick_of(10);
                }
            }
        }
        Ok(())
    })
    .unwrap();
}

/// Give `item` the stored info a build from before the floor saved: the lead-in counted in its
/// duration, and its start timecode on the first stored picture.
fn make_legacy(s: &mut Session, item: ItemId, lead: Tick) {
    s.edit("legacy info", |p, _| {
        let m = p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap();
        m.info.duration += lead;
        m.info.start_timecode = m.info.start_timecode.map(|tc| tc - RATE.frame_at(lead));
        Ok(())
    })
    .unwrap();
}

fn save_and_reopen(s: &mut Session, proj: &Path, proxies: bool) -> Session {
    s.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();
    let mut r = Session::default();
    r.media.set_use_proxies(proxies);
    r.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    r
}

#[test]
fn a_saved_trim_past_the_lead_in_keeps_its_pictures_and_sound() {
    let dir = tmp_dir("lead-in-past");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO, "the excerpt starts inside an open GOP");
    make_legacy(&mut s, item, lead);
    // cut three frames past the lead-in, as the older build counted media time
    let old_in = lead + RATE.tick_of(3);
    place_at(&mut s, item, old_in);
    s.edit("mark", |p, _| {
        p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap().mark_in = Some(old_in);
        Ok(())
    })
    .unwrap();
    let before = clips(&s, item);
    let mut r = save_and_reopen(&mut s, &dir.join("old.fcproj"), false);
    let after = clips(&r, item);
    same_clips(&before, &after);
    for (b, a) in before.iter().zip(&after) {
        // the same pictures and the same sound: what the file stores at a saved time now sits
        // the lead-in earlier, and the clip stays where it was cut on the timeline
        assert_eq!(b.source_in - a.source_in, lead, "clip {:?} moved with the source", a.id);
        assert_eq!((a.start, a.duration), (b.start, b.duration));
    }
    let m = r.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.mark_in, Some(old_in - lead));
    assert_eq!(m.info.duration, probe(&r, item).unwrap().info().duration, "the stored info is the file's as it reads now");
    assert!(r.history.undo.is_empty(), "the migration is not an undo step");

    // opened and saved again, nothing moves a second time
    let again = save_and_reopen(&mut r, &dir.join("again.fcproj"), false);
    assert_eq!(clips(&again, item).iter().map(|c| c.source_in).collect::<Vec<_>>(), after.iter().map(|c| c.source_in).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_saved_trim_inside_the_lead_in_keeps_its_place() {
    let dir = tmp_dir("lead-in-inside");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    // cut on the first stored picture, which no decoder can show
    place_at(&mut s, item, Tick::ZERO);
    s.edit("mark", |p, _| {
        p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap().mark_in = Some(Tick::ZERO);
        Ok(())
    })
    .unwrap();
    let before = clips(&s, item);
    let r = save_and_reopen(&mut s, &dir.join("old.fcproj"), false);
    same_clips(&before, &clips(&r, item));
    for (b, a) in before.iter().zip(&clips(&r, item)) {
        assert_eq!((a.start, a.duration), (b.start, b.duration), "the edit keeps its place and length");
        // the source's first picture lands where the key picture was cut, the lead-in before it
        assert_eq!(a.source_time_at(a.start + lead), Tick::ZERO);
        assert!(a.source_in < Tick::ZERO);
    }
    let m = r.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.mark_in, Some(Tick::ZERO), "a mark inside the lead-in moves to the first picture");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn projects_made_now_and_sources_without_a_lead_in_are_untouched() {
    let dir = tmp_dir("lead-in-fresh");
    let Some((cam, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let cut_item = import(&mut s, &cut);
    let cam_item = import(&mut s, &cam);
    assert!(lead_in(&s, cut_item) > Tick::ZERO);
    assert_eq!(lead_in(&s, cam_item), Tick::ZERO, "the camera file starts on its key picture");
    let at = RATE.tick_of(5);
    place_at(&mut s, cut_item, at);
    place_at(&mut s, cam_item, at);
    let r = save_and_reopen(&mut s, &dir.join("new.fcproj"), false);
    for item in [cut_item, cam_item] {
        assert!(clips(&r, item).iter().all(|c| c.source_in == at), "item {item:?} kept its edits");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_proxy_from_before_the_floor_does_not_play_beside_the_originals_sound() {
    let dir = tmp_dir("lead-in-proxy");
    let Some((_, cut)) = files(&dir) else { return };
    let Some(ff) = filmcraft_testkit::ffmpeg_or_skip(concat!(module_path!(), ":", line!())) else { return };
    // a proxy with no sound: preview takes its picture and the original's sound
    let proxy = dir.join("excerpt_Proxy.mov");
    let cut_s = cut.to_string_lossy().into_owned();
    filmcraft_testkit::fixtures::generate_with_ffmpeg(&ff, &proxy, &["-i", &cut_s, "-an", "-s", "80x46", "-c:v", "prores_ks"]).unwrap();
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    s.edit("attach an older build's proxy", |p, _| {
        p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap().attach_proxy(MediaRef::File { path: proxy.to_string_lossy().into_owned() }, None);
        Ok(())
    })
    .unwrap();
    let r = save_and_reopen(&mut s, &dir.join("old.fcproj"), true);
    let m = r.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert!(m.proxy_is_stale(), "the proxy runs at the old origin");
    // picture and sound come from one source, the original, so they play in step
    let src = r.media.source_for(&r.project, item, &*r.services).unwrap();
    let full = r.media.full_res_source(&r.project, item, &*r.services).unwrap();
    let t = RATE.tick_of(4);
    let (shown, original) =
        (src.video_frame(filmcraft_media::FrameRequest::full(t)).unwrap(), full.video_frame(filmcraft_media::FrameRequest::full(t)).unwrap());
    assert_eq!((shown.width, shown.height), (original.width, original.height), "the picture is the original's");
    assert_eq!(r.media.audio_source_path(&r.project, item, &*r.services), r.media.follow(&cut_s).ok(), "the sound is the original's");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hold `item`'s clips on media time `hold`.
fn hold_at(s: &mut Session, item: ItemId, hold: Tick) {
    s.edit("hold", |p, _| {
        for it in p.items.values_mut() {
            let ItemKind::Sequence(q) = &mut it.kind else { continue };
            for t in std::sync::Arc::make_mut(q).all_tracks_mut() {
                for ti in t.items.iter_mut().filter(|ti| ti.item == item) {
                    ti.frame_hold = Some(hold);
                }
            }
        }
        Ok(())
    })
    .unwrap();
}

fn pixels(src: &dyn MediaSource, t: Tick) -> Vec<u8> {
    src.video_frame(FrameRequest::full(t)).unwrap().to_rgba8()
}

/// A held frame shows the picture it showed. The older build showed this excerpt's pictures in
/// stored order (I B B P B B), so a picture's place now is not its old time less the lead-in.
#[test]
fn a_frame_hold_keeps_its_picture() {
    let dir = tmp_dir("lead-in-hold");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let src = probe(&s, item).unwrap();
    let lead = src.dropped_lead_in();
    assert!(lead > Tick::ZERO);
    // an old time whose picture moved by more than the lead-in: a reordered one
    let old = (0..24)
        .map(|f| lead + RATE.tick_of(f))
        .find(|&t| src.picture_time_from_earlier_reading(t).is_some_and(|now| now != t - lead))
        .expect("stored order differs from presentation order");
    let now = src.picture_time_from_earlier_reading(old).unwrap();
    assert_ne!(pixels(&*src, now), pixels(&*src, old - lead), "the two times show different pictures");
    make_legacy(&mut s, item, lead);
    place_at(&mut s, item, Tick::ZERO);
    hold_at(&mut s, item, old);
    let before = clips(&s, item);
    let r = save_and_reopen(&mut s, &dir.join("old.fcproj"), false);
    let after = clips(&r, item);
    same_clips(&before, &after);
    let shown = r.media.source_for(&r.project, item, &*r.services).unwrap();
    for c in after.iter().filter(|c| c.frame_hold.is_some()) {
        let hold = c.frame_hold.unwrap();
        assert_eq!(hold, now, "clip {:?} holds the picture's place now", c.id);
        assert_eq!(pixels(&*shown, hold), pixels(&*src, now), "and shows that picture");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A script take's chosen thumbnail shows the picture it showed, and a script mark inside the
/// dropped lead-in moves to the first picture, where it can be cued.
#[test]
fn script_thumbnails_and_marks_follow_the_source() {
    let dir = tmp_dir("lead-in-script");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let src = probe(&s, item).unwrap();
    let lead = src.dropped_lead_in();
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    let script = s.execute("script.importText", json!({"name": "Scene", "text": "A\nB"})).unwrap()["item"].as_u64().unwrap();
    let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|l| l.id.0).collect();
    let take =
        s.execute("script.addTake", json!({"item": script, "source": item.0, "startLine": lines[0], "endLine": lines[1]})).unwrap()["take"].as_u64().unwrap();
    let thumb = lead + RATE.tick_of(5);
    s.execute("script.setThumbnailTime", json!({"item": script, "take": take, "time": thumb.0})).unwrap();
    s.execute("script.addMark", json!({"item": script, "take": take, "line": lines[0], "sourceTime": 0})).unwrap();
    let later = lead + RATE.tick_of(7);
    s.execute("script.addMark", json!({"item": script, "take": take, "line": lines[1], "sourceTime": later.0})).unwrap();
    let r = save_and_reopen(&mut s, &dir.join("old.fcproj"), false);
    let doc = r.project.item(ItemId(script)).unwrap().as_script().unwrap();
    let t = doc.slates.iter().flat_map(|sl| &sl.takes).find(|t| t.id.0 == take).unwrap();
    assert_eq!(t.thumbnail_time, src.picture_time_from_earlier_reading(thumb), "the thumbnail shows its picture");
    assert!(t.thumbnail_time.is_some());
    let mut marks: Vec<Tick> = t.marks.iter().map(|m| m.source_time).collect();
    marks.sort();
    assert_eq!(marks, [Tick::ZERO, later - lead], "a mark in the lead-in moves to the first picture; a later one keeps its sound");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file at the item's path is not the one the project recorded: its edits stay, even when
/// its duration has the shape of a dropped lead-in.
#[test]
fn another_file_at_the_path_keeps_its_edits() {
    let dir = tmp_dir("lead-in-other-file");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    s.edit("recorded another file", |p, _| {
        let m = p.item_mut(item).and_then(|i| i.as_media_mut()).unwrap();
        let other = MediaIdentity { size: 1, fingerprint: 1 };
        m.identity = Some(other);
        let file = m.original().map(|o| o.file.clone()).unwrap();
        m.last_read = Some(FileRecord { file, stamp: None, identity: Some(other) });
        Ok(())
    })
    .unwrap();
    let at = lead + RATE.tick_of(3);
    place_at(&mut s, item, at);
    let duration = s.project.item(item).and_then(|i| i.as_media()).unwrap().info.duration;
    let r = save_and_reopen(&mut s, &dir.join("old.fcproj"), false);
    assert!(clips(&r, item).iter().all(|c| c.source_in == at), "the edits are not moved for another file");
    assert_eq!(r.project.item(item).and_then(|i| i.as_media()).unwrap().info.duration, duration);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file system, with every MXF read still loading while `loading` is set (the browser fetching
/// the file's bytes).
struct MxfLoading(Arc<AtomicBool>);

impl crate::Services for MxfLoading {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        let opened = crate::FsServices.reader(path)?;
        let loading = path.ends_with(".mxf").then(|| self.0.clone());
        Some(opened.map(|r| Arc::new(Loading(r, loading)) as filmcraft_media::SharedReader))
    }
}

struct Loading(filmcraft_media::SharedReader, Option<Arc<AtomicBool>>);

impl filmcraft_media::ByteReader for Loading {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if self.1.as_ref().is_some_and(|l| l.load(Ordering::SeqCst)) {
            return Err(filmcraft_media::pending::would_block());
        }
        self.0.read_at(offset, buf)
    }
}

/// An MXF whose bytes are still loading when the project opens or is imported (the web) neither
/// keeps its old edits nor installs: the open fails with the session as it was, for the caller to
/// retry, and the retry once the bytes are there moves the edits.
#[test]
fn a_file_still_loading_holds_the_project_until_it_has_loaded() {
    let dir = tmp_dir("lead-in-loading");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    let old_in = lead + RATE.tick_of(3);
    place_at(&mut s, item, old_in);
    let proj = dir.join("old.fcproj");
    s.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();

    let loading = Arc::new(AtomicBool::new(true));
    let mut r = Session::new(Arc::new(MxfLoading(loading.clone())));
    let _ = filmcraft_media::pending::take();
    assert!(r.execute("file.open", json!({"path": proj.to_string_lossy()})).is_err(), "the open waits for the bytes");
    assert!(filmcraft_media::pending::take(), "and says so, for the caller to retry");
    assert!(r.path.is_none() && !r.project.items.contains_key(&item), "nothing was installed");
    let imported = r.execute("file.import", json!({"paths": [proj.to_string_lossy()]}));
    assert!(imported.is_err() || imported.as_ref().is_ok_and(|v| v["errors"].as_array().is_some_and(|e| !e.is_empty())), "{imported:?}");
    assert!(filmcraft_media::pending::take());
    assert!(clips(&r, item).is_empty(), "nothing was merged");

    loading.store(false, Ordering::SeqCst);
    r.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    let after = clips(&r, item);
    assert!(!after.is_empty());
    assert!(after.iter().all(|c| c.source_in == old_in - lead), "the retry moved the edits");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first save over a migrated project keeps the file as it was: a build from before the floor
/// reads the moved times against the old start.
#[test]
fn the_first_save_keeps_the_project_from_before() {
    let dir = tmp_dir("lead-in-backup");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    make_legacy(&mut s, item, lead);
    place_at(&mut s, item, lead + RATE.tick_of(3));
    let proj = dir.join("old.fcproj");
    s.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();
    let original = std::fs::read(&proj).unwrap();
    let mut r = Session::default();
    r.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    let saved = r.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();
    let backup = saved["backup"].as_str().expect("the save kept a backup");
    assert_eq!(std::fs::read(backup).unwrap(), original, "the backup is the project from before");
    assert_ne!(std::fs::read(&proj).unwrap(), original);
    // a project that needed nothing keeps none
    let again = r.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();
    assert!(again["backup"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project opened while its MXF was missing keeps its old times; Link Media onto the file
/// accepts it (its duration counts the lead-in) and moves the edits as the open would have.
#[test]
fn linking_the_file_again_moves_the_edits() {
    let dir = tmp_dir("lead-in-relink");
    let Some((_, cut)) = files(&dir) else { return };
    let mut s = Session::default();
    let item = import(&mut s, &cut);
    let lead = lead_in(&s, item);
    assert!(lead > Tick::ZERO);
    make_legacy(&mut s, item, lead);
    let old_in = lead + RATE.tick_of(3);
    place_at(&mut s, item, old_in);
    let proj = dir.join("old.fcproj");
    s.execute("file.save", json!({"path": proj.to_string_lossy()})).unwrap();
    let moved = dir.join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    let new_path = moved.join("excerpt.mxf");
    std::fs::rename(&cut, &new_path).unwrap();
    let mut r = Session::default();
    r.execute("file.open", json!({"path": proj.to_string_lossy()})).unwrap();
    assert!(clips(&r, item).iter().all(|c| c.source_in == old_in), "missing: the times stay");
    r.execute("media.relink", json!({"item": item.0, "path": new_path.to_string_lossy()})).unwrap();
    let after = clips(&r, item);
    assert!(!after.is_empty());
    assert!(after.iter().all(|c| c.source_in == old_in - lead), "linked: the edits moved past the lead-in");
    let m = r.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.info.duration, probe(&r, item).unwrap().info().duration);
    let _ = std::fs::remove_dir_all(&dir);
}
