//! Media files changing on disk while the project is open (Settings ▸ Media ▸ Automatically
//! refresh growing files, `media_watch`): a re-rendered movie is read again (new length, new
//! picture, new identity) without an undo step, a file still being written is tried again, and
//! the background look does the same.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use filmcraft_media::{DemoScene, MediaKind, SharedSource};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::media_test_util::{frame_rgba, make_movie, make_movie_at, psnr, session_with, tmp_dir, write_wav};
use crate::{Services, Session};

const W: u32 = 160;
const H: u32 = 90;

/// Write a movie over `path` so its modification time moves even on coarse file systems.
fn rerender(path: &std::path::Path, scene: DemoScene, frames: i64) {
    std::thread::sleep(std::time::Duration::from_millis(30));
    make_movie(path, scene, W, H, frames);
}

fn refresh(s: &mut Session) -> serde_json::Value {
    s.execute("media.refreshChanged", json!({})).unwrap()
}

/// What frame 3 of a fresh import of `scene` looks like.
fn reference(name: &str, scene: DemoScene, frames: i64) -> Vec<u8> {
    let root = tmp_dir(name);
    let f = root.join("ref.mov");
    make_movie(&f, scene, W, H, frames);
    let (mut r, _, _) = session_with(&[&f]);
    frame_rgba(&mut r, 3, 1.0).2
}

#[test]
fn a_rerendered_movie_is_read_again_without_an_undo_step() {
    let root = tmp_dir("watch-rerender");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let before = frame_rgba(&mut s, 3, 1.0).2;
    let length = s.project.item(item).unwrap().duration();
    s.saved_revision = s.revision;
    let undo = s.history.undo.len();
    // First look: remembered, nothing to read.
    assert_eq!(refresh(&mut s), json!({"refreshed": []}));
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}));
    let m = s.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.duration.0, length.0 * 2, "the new length");
    assert_eq!(m.identity, crate::relink::identity_of(&*s.services, &a.to_string_lossy()).ok(), "relinking compares with the new file");
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(psnr(&after, &reference("watch-rerender-ref", DemoScene::CityNight, 24)) > 40.0, "the new picture");
    assert!(psnr(&after, &before) < 30.0, "not the old one");
    assert_eq!(s.history.undo.len(), undo, "the file changed, not the edit");
    assert!(!s.is_dirty());
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "acted on once");
}

/// The file is read again after an edit. The history then brings back a project from before that read, and it has the
/// file as it is now: length and identity come with the record of the read.
#[test]
fn a_project_brought_back_knows_a_changed_file_as_it_was_last_read() {
    let edit = |s: &mut Session| s.execute("markers.add", json!({"time": 0})).map(|_| ());
    type Way = (&'static str, fn(&mut Session));
    let ways: [Way; 4] = [("revert_to", |_| {}), ("undo", |s| drop(s.undo())), ("redo", |s| drop(s.redo())), ("roll_back", |_| {})];
    for (way, bring_back) in ways {
        let root = tmp_dir(&format!("watch-history-{way}"));
        let a = root.join("a.mov");
        make_movie(&a, DemoScene::Aurora, W, H, 12);
        let (mut s, items, _) = session_with(&[&a]);
        refresh(&mut s);
        let (old, mark) = (s.project.item(items[0]).unwrap().as_media().unwrap().clone(), s.undo_mark());
        let look = |s: &mut Session| {
            rerender(&a, DemoScene::CityNight, 24);
            assert_eq!(refresh(s), json!({"refreshed": [items[0].0]}), "{way}");
        };
        if way == "roll_back" {
            let failed: crate::Result<()> = s.edit_group("test", |s| {
                edit(s)?;
                look(s);
                Err(crate::EngineError::NoSequence)
            });
            assert!(failed.is_err());
        } else {
            edit(&mut s).unwrap();
            if way == "redo" {
                s.undo();
            }
            look(&mut s);
        }
        if way == "revert_to" {
            assert_eq!(s.revert_to(mark), 1);
        }
        bring_back(&mut s);
        let m = s.project.item(items[0]).unwrap().as_media().unwrap();
        assert!(m.info.duration > old.info.duration, "{way}: the new length");
        let now = crate::relink::identity_of(&*s.services, &a.to_string_lossy()).ok();
        assert_eq!(m.identity, now, "{way}: relinking compares with the new file");
        assert_ne!(m.identity, old.identity, "{way}");
        assert_eq!(refresh(&mut s), json!({"refreshed": []}), "{way}: nothing is left to read");
    }
}

/// A file read again without its picture is of another kind now, and that comes back with its record too.
#[test]
fn a_project_brought_back_knows_a_file_read_again_as_another_kind() {
    let root = tmp_dir("watch-history-kind");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    refresh(&mut s);
    s.execute("markers.add", json!({"time": 0})).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    // the file is opened by what it holds, not by its name
    write_wav(&a, 0.5);
    assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}));
    s.undo();
    let info = &s.project.item(items[0]).unwrap().as_media().unwrap().info;
    assert_eq!((info.kind, info.video.is_some()), (MediaKind::AudioOnly, false));
}

/// Where the clips of the sequences start in their media.
fn source_ins(s: &Session) -> Vec<Tick> {
    let clips = s.project.sequences().filter_map(|i| i.as_sequence()).flat_map(|q| q.video_tracks.iter().flat_map(|t| t.items.iter()));
    clips.map(|c| c.source_in).collect()
}

fn link_aligned(s: &mut Session, item: ItemId, path: &std::path::Path) {
    s.execute("media.relink", json!({"item": item.0, "path": path.to_string_lossy(), "alignTimecode": true, "force": true})).unwrap();
}

/// An aligned link moves the clips against the file's start timecode. Undone, the item has the start the clips came
/// back with, so the same link moves them to the same place again.
#[test]
fn an_aligned_link_that_was_undone_places_the_clips_the_same_way_again() {
    let root = tmp_dir("watch-history-aligned");
    let a = root.join("a.mxf");
    let write = |start| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        make_movie_at(&a, DemoScene::Aurora, W, H, FrameRate::FPS_24, 48, start);
    };
    write(100);
    let (mut s, items, _) = session_with(&[&a]);
    let placed = source_ins(&s);
    write(90);
    link_aligned(&mut s, items[0], &a);
    let moved = source_ins(&s);
    assert_ne!(moved, placed, "premise");
    s.undo();
    link_aligned(&mut s, items[0], &a);
    assert_eq!(source_ins(&s), moved);
}

/// What an EDL says of its media comes from no file. A history change gives such an item the record of a read and
/// nothing else, so it stays at the list's timecodes and Align Timecode finds its place again.
#[test]
fn media_an_edl_names_keeps_its_own_details_when_a_link_is_undone() {
    let root = tmp_dir("watch-history-edl");
    let (a, doc) = (root.join("A001.mxf"), root.join("cut.edl"));
    let edl = "TITLE: Cut\nFCM: NON-DROP FRAME\n\n001  AX       V     C        01:00:00:00 01:00:01:00 01:00:00:00 01:00:01:00\n* SOURCE FILE: A001.mxf\n";
    std::fs::write(&doc, edl).unwrap();
    let mut s = Session::default();
    s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
    let item = s.project.items.values().find(|i| i.as_media().is_some()).unwrap().id;
    let info = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.clone();
    let (own, placed) = (info(&s), source_ins(&s));
    make_movie_at(&a, DemoScene::Aurora, W, H, FrameRate::FPS_24, 48, 24 * 3600);
    link_aligned(&mut s, item, &a);
    let moved = source_ins(&s);
    assert_ne!(moved, placed, "premise");
    s.undo();
    assert_eq!(info(&s), own);
    link_aligned(&mut s, item, &a);
    assert_eq!(source_ins(&s), moved);
}

/// The start timecode is the one the history brings back, set with Modify Timecode or the file's own of then, while
/// the length is as the file is now.
#[test]
fn a_project_brought_back_after_a_read_keeps_its_start_timecode() {
    let root = tmp_dir("watch-history-timecode");
    let a = root.join("a.mxf");
    let write = |frames, start| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        make_movie_at(&a, DemoScene::Aurora, W, H, filmcraft_time::FrameRate::FPS_24, frames, start);
    };
    // 0: no Modify Timecode; 1: it is undone when the file is read; 2: a later edit is undone after the read
    for case in 0..3 {
        write(12, 100);
        let (mut s, items, _) = session_with(&[&a]);
        refresh(&mut s);
        let now = |s: &Session| {
            let m = s.project.item(items[0]).unwrap().as_media().unwrap();
            (m.info.start_timecode, m.info.duration)
        };
        let (first, length) = now(&s);
        if case != 0 {
            s.execute("clip.modifyTimecode", json!({"item": items[0].0, "timecode": "01:00:00:00"})).unwrap();
        }
        let by_hand = now(&s).0;
        s.execute("markers.add", json!({"time": 0})).unwrap();
        if case == 1 {
            s.undo();
            s.undo();
        }
        write(24, 200);
        assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}), "case {case}");
        match case {
            1 => {
                s.redo();
            }
            _ => {
                s.undo();
            }
        }
        let (start, new_length) = now(&s);
        assert!(new_length > length, "case {case}: the new length");
        if case == 0 {
            assert_eq!(start, first, "case {case}: the start the clips were placed against");
        } else {
            assert_ne!(by_hand, first, "premise");
            assert_eq!(start, by_hand, "case {case}");
        }
    }
}

/// A timecode set with Modify Timecode keeps its label where the file read again counts at another
/// rate, and so does the file's own start that its reset goes back to.
#[test]
fn a_timecode_set_by_hand_keeps_its_label_at_the_rate_of_the_file_read_again() {
    let root = tmp_dir("watch-history-rate");
    let a = root.join("a.mxf");
    let write = |rate, frames| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        make_movie_at(&a, DemoScene::Aurora, W, H, rate, frames, 100);
    };
    write(FrameRate::FPS_24, 12);
    let (mut s, items, _) = session_with(&[&a]);
    refresh(&mut s);
    let label = |s: &Session| {
        let m = s.project.item(items[0]).unwrap().as_media().unwrap();
        filmcraft_time::format_timecode_frames(m.info.start_timecode.unwrap(), m.frame_rate(), m.info.drop_frame_timecode)
    };
    let own = label(&s);
    s.execute("clip.modifyTimecode", json!({"item": items[0].0, "timecode": "01:00:00:00"})).unwrap();
    s.execute("markers.add", json!({"time": 0})).unwrap();
    write(FrameRate::FPS_30, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}));
    s.undo();
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().frame_rate(), FrameRate::FPS_30, "premise");
    assert_eq!(label(&s), "01:00:00:00");
    s.execute("clip.modifyTimecode", json!({"item": items[0].0, "reset": true})).unwrap();
    assert_eq!(label(&s), own, "the reset");
}

/// A file of another picture size takes its place: a project the history brings back shows it
/// centred, as the clips showed the file before, whether a relink or the watcher read it.
#[test]
fn a_project_brought_back_keeps_the_picture_centred_at_the_new_size() {
    let movie = |path: &std::path::Path, w, h| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        make_movie(path, DemoScene::Aurora, w, h, 12);
    };
    let link = |s: &mut Session, item: ItemId, path: &std::path::Path| {
        s.execute("media.relink", json!({"item": item.0, "path": path.to_string_lossy(), "force": true})).unwrap();
    };
    for relink in [true, false] {
        let root = tmp_dir(&format!("watch-history-size-{relink}"));
        let a = root.join("a.mov");
        // what the sequence shows of the larger file where the clip's anchor is its centre
        movie(&a, W, H);
        let (mut r, ids, _) = session_with(&[&a]);
        movie(&a, W * 2, H * 2);
        link(&mut r, ids[0], &a);
        let centred = frame_rgba(&mut r, 3, 1.0).2;

        movie(&a, W, H);
        let (mut s, items, _) = session_with(&[&a]);
        refresh(&mut s);
        if relink {
            movie(&a, W * 2, H * 2);
            link(&mut s, items[0], &a);
        } else {
            s.execute("markers.add", json!({"time": 0})).unwrap();
            movie(&a, W * 2, H * 2);
            assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}));
            assert!(psnr(&frame_rgba(&mut s, 3, 1.0).2, &centred) < 30.0, "premise: the watcher leaves the anchors");
        }
        s.undo();
        assert_eq!(s.project.source_size(items[0]), Some((W * 2, H * 2)), "relink {relink}: the new size");
        assert!(psnr(&frame_rgba(&mut s, 3, 1.0).2, &centred) > 40.0, "relink {relink}: centred");
    }
}

/// What a read found comes back with its record also where the item itself did not hold it before
/// the step: made offline while another item on the file was read, or linked elsewhere.
#[test]
fn a_project_brought_back_takes_what_a_read_found_from_another_item_on_the_file() {
    for offline in [true, false] {
        let root = tmp_dir(&format!("watch-history-other-{offline}"));
        let (a, b) = (root.join("a.mov"), root.join("b.mov"));
        make_movie(&a, DemoScene::Aurora, W, H, 12);
        std::fs::copy(&a, &b).unwrap();
        let (mut s, items, _) = session_with(&[&a]);
        s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
        refresh(&mut s);
        let length = |s: &Session| s.project.item(items[0]).unwrap().duration();
        let old = length(&s);
        if offline {
            s.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
        } else {
            s.execute("media.relink", json!({"item": items[0].0, "path": b.to_string_lossy(), "force": true})).unwrap();
        }
        rerender(&a, DemoScene::CityNight, 24);
        assert_eq!(refresh(&mut s)["refreshed"].as_array().map(Vec::len), Some(1), "offline {offline}: the other item");
        s.undo();
        assert!(length(&s) > old, "offline {offline}: the new length");
    }
}

/// The frame rate of an image sequence, and of a still, is chosen for each item as it is imported. What a read for another
/// item on the file found doesn't change it: a sequence, whose length follows its rate, takes nothing from an item at
/// another rate, and a still takes the rest and keeps its own.
#[test]
fn a_project_brought_back_keeps_the_rate_each_item_was_imported_at() {
    for (sequence, other) in [(true, 24), (true, 30), (false, 30)] {
        let case = format!("sequence {sequence}, other item at {other}");
        let root = tmp_dir(&format!("watch-history-own-rate-{sequence}-{other}"));
        let frames = [root.join("shot_0001.png"), root.join("shot_0002.png")];
        let write = |path: &std::path::Path, w, h| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            image::RgbaImage::new(w, h).save(path).unwrap();
        };
        frames.iter().for_each(|f| write(f, 32, 18));
        let mut s = Session::default();
        let import = |s: &mut Session, rate: u32| {
            s.execute("prefs.set", json!({"key": "media.indeterminateTimebase", "value": rate.to_string()})).unwrap();
            let mut p = json!({"paths": [frames[0].to_string_lossy()]});
            if sequence {
                p["imageSequence"] = json!(true);
                p["fps"] = json!(rate);
            }
            ItemId(s.execute("file.import", p).unwrap()["items"][0].as_u64().unwrap())
        };
        let item = import(&mut s, 24);
        refresh(&mut s);
        let info = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.clone();
        let before = info(&s);
        write(&frames[0], 64, 36);
        import(&mut s, other);
        s.undo();
        let after = info(&s);
        assert_eq!((after.frame_rate(), after.duration), (before.frame_rate(), before.duration), "{case}");
        let takes = !sequence || other == 24;
        assert_eq!(s.project.source_size(item), Some(if takes { (64, 36) } else { (32, 18) }), "{case}");
    }
}

/// A history change that finds no item with what a read found brings only the record. The item still takes it at a later
/// one, once an item on the file holds it, although its record matches the read by then.
#[test]
fn an_item_given_only_the_record_takes_what_was_read_at_a_later_history_change() {
    let root = tmp_dir("watch-history-record-first");
    let frames = [root.join("shot_0001.png"), root.join("shot_0002.png")];
    let write = |path: &std::path::Path, w, h| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        image::RgbaImage::new(w, h).save(path).unwrap();
    };
    frames.iter().for_each(|f| write(f, 32, 18));
    let mut s = Session::default();
    let import = |s: &mut Session, rate: u32| {
        let p = json!({"paths": [frames[0].to_string_lossy()], "imageSequence": true, "fps": rate});
        ItemId(s.execute("file.import", p).unwrap()["items"][0].as_u64().unwrap())
    };
    let item = import(&mut s, 24);
    let identity = |s: &Session, id| s.project.item(id).unwrap().as_media().unwrap().identity;
    let own = identity(&s, item);
    write(&frames[0], 64, 36);
    // an item at another rate: its details are not this one's, so only the record comes
    import(&mut s, 30);
    s.undo();
    assert_eq!(s.project.source_size(item), Some((32, 18)), "premise");
    // an item at this rate holds what the file is now
    import(&mut s, 24);
    s.undo();
    assert_eq!(s.project.source_size(item), Some((64, 36)));
    // the other item's read is not this item's link to the file
    assert_eq!(identity(&s, item), own);
}

/// The same later history change for an item with a proxy in use: the source the pool opened under the old details is
/// let go of, so the proxy stands in at the picture size the item has now.
#[test]
fn a_proxy_of_an_item_that_takes_the_details_later_stands_in_at_the_new_size() {
    let root = tmp_dir("watch-history-record-first-proxy");
    let (frame, proxy) = (root.join("shot_0001.png"), root.join("proxy.mov"));
    let write = |w, h| {
        std::thread::sleep(std::time::Duration::from_millis(30));
        image::RgbaImage::new(w, h).save(&frame).unwrap();
    };
    write(32, 18);
    make_movie(&proxy, DemoScene::Aurora, 32, 18, 2);
    let mut s = Session::default();
    let import = |s: &mut Session, rate: u32| {
        let p = json!({"paths": [frame.to_string_lossy()], "imageSequence": true, "fps": rate});
        ItemId(s.execute("file.import", p).unwrap()["items"][0].as_u64().unwrap())
    };
    let item = import(&mut s, 24);
    write(32, 32);
    // only the record comes, as above
    import(&mut s, 30);
    s.undo();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy(), "force": true})).unwrap();
    s.media.set_use_proxies(true);
    let shown = |s: &Session| {
        let source = s.media.source_for(&s.project, item, &*s.services).unwrap();
        let frame = source.video_frame(filmcraft_media::FrameRequest { time: Tick(0), scale: 1.0 }).unwrap();
        (frame.width, frame.height)
    };
    let (w, h) = shown(&s);
    assert!(w > h, "premise: the proxy at the old size");
    import(&mut s, 24);
    s.undo();
    assert_eq!(s.project.source_size(item), Some((32, 32)), "premise: the details came");
    let (w, h) = shown(&s);
    assert_eq!(w, h);
}

/// Media brought back online takes what another item's read found at its path, but not that item's identity: the read may
/// have opened a replacement this item was never linked to, and Make Offline deletes by the identity.
#[test]
fn media_brought_back_online_never_takes_a_replacement_another_item_read_as_its_own() {
    let a = tmp_dir("watch-history-online-delete").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    let length = |s: &Session| s.project.item(item).unwrap().duration();
    let old = length(&s);
    rerender(&a, DemoScene::CityNight, 24);
    // the replacement imported as an item of its own, then taken back before the item was read again
    s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    assert!(s.undo().is_some(), "the import is taken back");
    assert!(length(&s) > old, "premise: what the file is now came");
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().identity, own);
    let r = s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"], json!([]), "{r}");
    assert!(a.exists(), "the file the item was never linked to is still there");
}

/// What media took from another item's read at a history change comes back again at the next one, though that item is gone
/// by then and the media kept its own identity: the record alone would leave the old length, and no look reads the file
/// again, as the media records it.
#[test]
fn what_media_took_from_another_items_read_comes_back_at_the_next_history_change_too() {
    let a = tmp_dir("watch-history-online-twice").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    let length = |s: &Session| s.project.item(item).unwrap().duration();
    let old = length(&s);
    s.execute("markers.add", json!({"time": 0, "name": "Before"})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    assert!(s.undo().is_some(), "the import is taken back");
    let new = length(&s);
    assert!(new > old, "premise: what the file is now came");
    assert!(s.undo().is_some(), "the marker is taken back");
    assert_eq!(length(&s), new, "the new length again");
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().identity, own);
    assert_eq!(refresh(&mut s)["refreshed"], json!([]), "premise: no look reads the file again");
}

/// Media brought back by a history change takes what was read of its file also where no item on the path held it at the
/// history changes between: deleted, then the file replaced and imported as an item of its own, and both steps taken back,
/// the media gets the new length at the second undo, though at the first nothing on the path took anything. It keeps its
/// own identity, and no look needs to read the file again for it.
#[test]
fn media_deleted_before_a_replacement_was_imported_takes_what_was_read_when_both_are_undone() {
    let a = tmp_dir("watch-history-deleted-first").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let mut s = Session::default();
    let import = |s: &mut Session| ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    // the only item on the file, in no sequence, so the delete takes it
    let item = import(&mut s);
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    let old = s.project.item(item).unwrap().duration();
    s.execute("project.delete", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    import(&mut s);
    assert!(s.undo().is_some(), "the import is taken back");
    assert!(s.project.item(item).is_none(), "premise: the media is still deleted");
    assert!(s.undo().is_some(), "the delete is taken back");
    let m = s.project.item(item).unwrap();
    assert!(m.duration() > old, "the new length");
    assert_eq!(m.as_media().unwrap().identity, own);
    assert_eq!(refresh(&mut s)["refreshed"], json!([]), "premise: no look reads the file again");
}

/// A history change that brings back an item holding what was read of a file gives it to the other items on the path too,
/// though the project before the change had no such item: a replacement imported and deleted, and the delete undone.
#[test]
fn an_item_a_history_change_brings_back_gives_what_it_read_to_the_other_items_on_the_file() {
    let a = tmp_dir("watch-history-donor-restored").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    let old = s.project.item(item).unwrap().duration();
    rerender(&a, DemoScene::CityNight, 24);
    let c = ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    s.execute("project.delete", json!({"items": [c.0]})).unwrap();
    assert!(s.undo().is_some(), "the delete is taken back");
    let m = s.project.item(item).unwrap();
    assert!(m.duration() > old, "the new length");
    assert_eq!(m.duration(), s.project.item(c).unwrap().duration());
    assert_eq!(m.as_media().unwrap().identity, own);
    assert_eq!(refresh(&mut s)["refreshed"], json!([]), "premise: no look reads the file again");
}

/// What an import of a replacement read comes to the other items on the file at any later history change, though the item
/// that held it was deleted by an edit before any history change saw it: imported, deleted, then another step taken back.
#[test]
fn what_a_deleted_import_read_comes_to_the_other_items_on_the_file_at_a_later_history_change() {
    let a = tmp_dir("watch-history-donor-deleted").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    let old = s.project.item(item).unwrap().duration();
    rerender(&a, DemoScene::CityNight, 24);
    let c = ItemId(s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    let new = s.project.item(c).unwrap().duration();
    s.execute("project.delete", json!({"items": [c.0]})).unwrap();
    s.execute("markers.add", json!({"time": 0, "name": "After"})).unwrap();
    assert!(s.undo().is_some(), "the marker is taken back");
    let m = s.project.item(item).unwrap();
    assert!(new > old, "premise");
    assert_eq!(m.duration(), new, "the new length");
    assert_eq!(m.as_media().unwrap().identity, own);
    assert_eq!(refresh(&mut s)["refreshed"], json!([]), "premise: no look reads the file again");
}

/// Two items reading one file differently (an image sequence at 24 fps beside the same sequence at 30 fps, or beside its first
/// frame as a still) each get back what was read their way at every history change: what one took from another item's read
/// doesn't push out what the other took, though both items that held the new read are gone by then. Neither takes the
/// identity of a file it was never linked to, and redoing and undoing again changes nothing.
#[test]
fn items_reading_one_file_two_ways_each_keep_what_was_read_their_way_over_two_history_changes() {
    for other in ["sequence at 30", "still"] {
        let root = tmp_dir(&format!("watch-history-two-ways-{}", other.replace(' ', "-")));
        let frames = [root.join("shot_0001.png"), root.join("shot_0002.png")];
        let write = |path: &std::path::Path, w, h| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            image::RgbaImage::new(w, h).save(path).unwrap();
        };
        frames.iter().for_each(|f| write(f, 32, 18));
        let mut s = Session::default();
        let import = |s: &mut Session, sequence: bool| {
            let mut p = json!({"paths": [frames[0].to_string_lossy()]});
            if sequence {
                p["imageSequence"] = json!(true);
                p["fps"] = json!(24);
            } else if other != "still" {
                p["imageSequence"] = json!(true);
                p["fps"] = json!(30);
            }
            ItemId(s.execute("file.import", p).unwrap()["items"][0].as_u64().unwrap())
        };
        let (a, b) = (import(&mut s, true), import(&mut s, false));
        let identity = |s: &Session, id| s.project.item(id).unwrap().as_media().unwrap().identity;
        let own = (identity(&s, a), identity(&s, b));
        write(&frames[0], 64, 36);
        import(&mut s, true);
        import(&mut s, false);
        let sizes = |s: &Session| (s.project.source_size(a), s.project.source_size(b));
        let new = (Some((64, 36)), Some((64, 36)));
        assert!(s.undo().is_some(), "{other}: the second import is taken back");
        assert_eq!(sizes(&s), new, "{other}: premise: each takes it from the item of its own kind");
        assert!(s.undo().is_some(), "{other}: the first import is taken back");
        assert_eq!(sizes(&s), new, "{other}");
        assert_eq!((identity(&s, a), identity(&s, b)), own, "{other}: the other items' reads are not these items' links");
        assert_eq!(s.project.item(b).unwrap().as_media().unwrap().info.kind == MediaKind::ImageSequence, other != "still", "{other}");
        assert!(s.redo().is_some() && s.redo().is_some(), "{other}: both imports again");
        assert!(s.undo().is_some() && s.undo().is_some(), "{other}: and taken back again");
        assert_eq!(sizes(&s), new, "{other}: after a redo");
        assert_eq!(refresh(&mut s)["refreshed"], json!([]), "{other}: premise: no look reads the file again");
    }
}

/// Media made offline keeps the identity of the file it was linked to, whatever a history change finds another item read at
/// its path: Make Offline deletes by that identity, and a replacement the item was never linked to is not its to delete.
#[test]
fn media_still_offline_after_a_history_change_never_takes_a_replacement_file_as_its_own() {
    let a = tmp_dir("watch-history-offline-delete").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let own = s.project.item(item).unwrap().as_media().unwrap().identity;
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    // the first import brings the record with its undo, the second finds the item with that record already
    for round in 0..2 {
        s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
        assert!(s.undo().is_some(), "the import is taken back");
        let m = s.project.item(item).unwrap().as_media().unwrap();
        assert!(m.offline, "premise, round {round}");
    }
    let r = s.execute("media.makeOffline", json!({"items": [item.0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"], json!([]), "{r}");
    assert!(a.exists(), "the file the item was never linked to is still there");
    assert_eq!(s.project.item(item).unwrap().as_media().unwrap().identity, own);
}

#[test]
fn a_file_still_being_written_is_tried_again() {
    let root = tmp_dir("watch-partial");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    refresh(&mut s);
    // The other app has only written the start of the file so far.
    let full = root.join("full.mov");
    make_movie(&full, DemoScene::CityNight, W, H, 24);
    let bytes = std::fs::read(&full).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&a, &bytes[..64]).unwrap();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}));
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&a, &bytes).unwrap();
    assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}));
}

/// Wait for the look [`Session::start_media_scan`] began and apply it, as the interface does when
/// it polls: to the project as it is by then.
fn finish_look(s: &mut Session) -> serde_json::Value {
    let t0 = std::time::Instant::now();
    loop {
        if let Some(r) = s.poll_media_scan() {
            return r.unwrap();
        }
        assert!(t0.elapsed().as_secs() < 10, "the look never finished");
        std::thread::yield_now();
    }
}

#[test]
fn a_background_look_reads_changed_media_again() {
    let root = tmp_dir("watch-scan");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let look = |s: &mut Session| {
        s.start_media_scan();
        finish_look(s)
    };
    assert_eq!(look(&mut s), json!({"refreshed": []}));
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(look(&mut s), json!({"refreshed": [items[0].0]}));
    assert!(s.media_scan.is_none());
}

/// A host whose first open of a media file stops half way: it says the open has begun, waits to be
/// let go, then reads the file as it was (`None`: the read fails, as one caught by the rewrite
/// would). Later opens read the file as it is now, through `host`.
struct HeldOpen {
    host: Arc<dyn Services>,
    was: Option<Arc<[u8]>>,
    begun: mpsc::Sender<()>,
    go: Mutex<mpsc::Receiver<()>>,
    held: AtomicBool,
}

impl Services for HeldOpen {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.host.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.host.write_file(path, data)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        if self.held.swap(true, Ordering::SeqCst) {
            return self.host.reader(path);
        }
        self.begun.send(()).unwrap();
        self.go.lock().unwrap().recv().unwrap();
        Some(match &self.was {
            Some(bytes) => Ok(Arc::new(filmcraft_media::reader::MemReader(bytes.clone()))),
            None => Err(std::io::Error::other(format!("{path}: changed while read"))),
        })
    }
}

/// A thread (playback, a waveform job) opening the item of `file` through [`HeldOpen`], held half
/// way. It began on first use after the project opened, so nothing was cached for the item.
struct LateOpen {
    s: Session,
    item: ItemId,
    file: PathBuf,
    go: mpsc::Sender<()>,
    open: std::thread::JoinHandle<Option<SharedSource>>,
}

impl LateOpen {
    /// Once let go, the open reads `a.mov` as it was (`reads_old_file`) or fails on the rewrite.
    fn begin(name: &str, reads_old_file: bool) -> Self {
        let file = tmp_dir(name).join("a.mov");
        make_movie(&file, DemoScene::Aurora, W, H, 12);
        let was: Arc<[u8]> = std::fs::read(&file).unwrap().into();
        let (mut s, items, _) = session_with(&[&file]);
        let item = items[0];
        refresh(&mut s);
        s.media.clear();
        let (begun_tx, begun) = mpsc::channel();
        let (go, go_rx) = mpsc::channel();
        let host =
            HeldOpen { host: s.services.clone(), was: reads_old_file.then_some(was), begun: begun_tx, go: Mutex::new(go_rx), held: AtomicBool::new(false) };
        let provider = s.media.provider(s.project.clone(), Arc::new(host));
        let open = std::thread::spawn(move || provider.source(item));
        begun.recv().expect("the open began");
        Self { s, item, file, go, open }
    }

    /// Let the open finish: the session, and the source the open returned.
    fn finish(self) -> (Session, SharedSource) {
        self.go.send(()).unwrap();
        (self.s, self.open.join().unwrap().unwrap())
    }
}

/// While a thread opens `a.mov` (see [`LateOpen`]), the file is replaced and the watcher reads the
/// new one; the open then finishes reading the old file (`reads_old_file`) or fails on the rewrite.
fn open_overtaken_by_the_watcher(name: &str, reads_old_file: bool) {
    let mut open = LateOpen::begin(name, reads_old_file);
    let item = open.item;
    // Longer, so its size alone tells the watcher it changed.
    make_movie(&open.file, DemoScene::CityNight, W, H, 24);
    assert_eq!(refresh(&mut open.s), json!({"refreshed": [item.0]}));
    let watched = open.s.media.cached(item).unwrap();
    let record = open.s.media.offline_status(item);
    let (s, late) = open.finish();
    assert!(Arc::ptr_eq(&s.media.source_for(&s.project, item, &*s.services).unwrap(), &watched), "the pool serves the new file");
    assert_eq!(s.media.offline_status(item), record, "the item keeps the offline record the watcher left");
    assert!(Arc::ptr_eq(&late, &watched), "the late open returns the new file too");
}

/// An open that began before the watcher read a replaced file never caches over the new file's
/// source or its offline record, whether it read the old file or failed on the rewrite.
#[test]
fn an_open_begun_before_the_file_was_replaced_never_caches_over_the_new_one() {
    open_overtaken_by_the_watcher("watch-late-open", true);
    open_overtaken_by_the_watcher("watch-late-failure", false);
}

/// An open that began before the pool let go of the item's source never caches the old file: the
/// item is opened again from the file now on disk, which here no longer opens, so it says why. The
/// pool lets go of a source when the item is removed (deleted, or its replaced file refused) and
/// when a project opens.
#[test]
fn an_open_begun_before_the_pool_let_go_of_the_item_never_caches_the_old_file() {
    let ways: [(&str, fn(&Session, ItemId)); 2] = [("let-go-remove", |s, item| s.media.remove(item)), ("let-go-clear", |s, _| s.media.clear())];
    for (name, let_go) in ways {
        let open = LateOpen::begin(name, true);
        let item = open.item;
        // Replaced by a file that doesn't open, which renders as a refused one does: the unreadable
        // slate, saying why. The old file's open would play instead.
        std::fs::write(&open.file, b"not a movie").unwrap();
        let_go(&open.s, item);
        let (s, late) = open.finish();
        assert!(s.media.offline_status(item).is_some(), "{name}: the item says its file doesn't open, instead of playing the old one");
        assert!(Arc::ptr_eq(&late, &s.media.cached(item).unwrap()), "{name}: the late open returns what the pool holds");
    }
}

/// With no overlap, the pool's open of the file is cached and shared by later uses, and the
/// watcher's read of the replaced file then takes its place.
#[test]
fn an_open_and_a_replacement_that_do_not_overlap_are_cached_in_turn() {
    let a = tmp_dir("watch-in-turn").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    refresh(&mut s);
    s.media.remove(item);
    let open = |s: &Session| s.media.source_for(&s.project, item, &*s.services).unwrap();
    let opened = open(&s);
    assert!(Arc::ptr_eq(&open(&s), &opened), "the open is cached and shared");
    make_movie(&a, DemoScene::CityNight, W, H, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}));
    let watched = s.media.cached(item).unwrap();
    assert!(!Arc::ptr_eq(&watched, &opened), "the watcher's source replaces it");
    assert!(Arc::ptr_eq(&open(&s), &watched), "and is the one shared from then on");
}

/// The interface asks on every frame whether there is anything to watch: file media that is not
/// made offline. Generators are not files.
#[test]
fn only_file_media_is_watched() {
    let mut s = Session::default();
    s.execute("file.importDemoFootage", json!({"scene": "Aurora"})).unwrap();
    assert!(!crate::media_watch::has_media_files(&s.project));
    let a = tmp_dir("watch-has-files").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let item = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
    assert!(crate::media_watch::has_media_files(&s.project));
    s.execute("media.makeOffline", json!({"items": [item]})).unwrap();
    assert!(!crate::media_watch::has_media_files(&s.project));
}

/// The watcher stops looking at the file of media made offline, and a look that runs meanwhile
/// must not forget what the file was when it was last seen: if the file is replaced while the
/// media is offline, that change is still owed, and the first look after an undo brings the media
/// back opens the file again (seen for the first time, it would only be remembered, and the
/// change never read).
#[test]
fn a_file_replaced_while_made_offline_is_read_again_when_the_media_comes_back() {
    let root = tmp_dir("watch-offline-return");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the premise: the file's stamp is remembered");
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the watcher does not read the file of made-offline media");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the media back online gets its changed file opened again");
    let m = s.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.duration.0, length.0 * 2, "the new length");
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(psnr(&after, &reference("watch-offline-return-ref", DemoScene::CityNight, 24)) > 40.0, "the reopened file's picture");
}

/// A look that began while media was made offline does not take its file. When an undo brings the
/// media back before the look is applied, the file must keep the stamp it was last seen with: seen
/// for the first time by the next look, a change made while the media was offline is never read.
#[test]
fn a_look_begun_while_media_was_offline_keeps_its_files_stamp_for_the_media_an_undo_brings_back() {
    let root = tmp_dir("watch-offline-at-look");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    refresh(&mut s);
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    assert!(s.media_scan.is_some(), "the premise: a look of the file still online began");
    assert!(s.undo().is_some(), "Make Offline is taken back before the look is applied");
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "the look did not take the file of media made offline");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the next look reads the file changed while its media was offline");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// A look finds a changed file, and the media on it is made offline before the look is applied:
/// nothing reads the change then, so it must stay owed, and the first look after an undo brings
/// the media back reads the file. Taken as seen, the change would never be read.
#[test]
fn a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_the_media_comes_back() {
    let a = tmp_dir("watch-offline-before-apply").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    refresh(&mut s);
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "media made offline is not read");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the change the look found is read once the media is back");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// Media still online on a file that media made offline also uses reads a change of the file
/// once, like media on a file of its own: the change is read, so the looks after it find nothing
/// to read again.
#[test]
fn a_file_shared_with_media_made_offline_is_read_once_for_the_media_still_online() {
    let a = tmp_dir("watch-offline-shared").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let imported = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    let other = ItemId(imported["items"][0].as_u64().unwrap());
    assert!(other != items[0], "the premise: another item on the same file");
    refresh(&mut s);
    s.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [other.0]}), "the media still online reads the change");
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "once, not on every look");
}

/// A caller that kept the project as it was while the media was online (a job that queues and
/// opens its sources only later) comes round after Make Offline. It reads the *current*
/// generation, so only the record the transition itself wrote can keep its view of the old file
/// out of the shared cache and off the item's word on itself — the word the proxy builder and the
/// export report read, and which would otherwise let a made-offline clip's proxy be transcoded
/// from the slate.
#[test]
fn an_export_that_kept_an_online_snapshot_leaves_made_offline_media_saying_offline() {
    use filmcraft_render::offline::OfflineReason;
    let root = tmp_dir("pool-stale-online");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let online = s.project.clone();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
    let stale = open(&s, &online);
    assert_eq!(
        s.media.offline_status(item).map(|st| st.reason),
        Some(OfflineReason::MadeOffline),
        "Make Offline's own record outlives the stale open, before any view has asked"
    );
    let slate = open(&s, &s.project);
    assert!(!Arc::ptr_eq(&stale, &slate), "the stale snapshot got its own file, uncached");
    assert!(Arc::ptr_eq(&open(&s, &s.project), &slate), "the live slate is the one cached from then on");
    assert_eq!(s.media.offline_status(item).map(|st| st.reason), Some(OfflineReason::MadeOffline), "and the item still says offline");
}

/// Its mirror: a caller that kept the made-offline snapshot comes round after an undo brought the
/// media back. The stale slate claims neither the item's word on the flag nor the cache the
/// brought-back file was opened into, and the live item keeps the source its file now backs.
#[test]
fn an_export_that_kept_an_offline_snapshot_leaves_brought_back_media_on_its_file() {
    let root = tmp_dir("pool-stale-offline");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    let offline_snap = s.project.clone();
    assert!(s.undo().is_some(), "the media is back online");
    let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
    open(&s, &offline_snap);
    assert!(s.media.offline_status(item).is_none(), "the stale slate records nothing over the brought-back media");
    let opened = open(&s, &s.project);
    open(&s, &offline_snap);
    assert!(Arc::ptr_eq(&open(&s, &s.project), &opened), "the live source outlives the stale slate, cached or not");
}

/// A read that changes an item's record of its file lets go of the item's source, but not of the
/// word the last change of its offline flag wrote: a read moves no flag. Here the watcher reads a
/// file written over by bytes that won't open, for media still online on it, and every item on the
/// file takes that read, also one made offline or brought back by an undo. A caller that kept the
/// project from the other side of the flag's change then comes round, as an export does in
/// `an_export_that_kept_an_online_snapshot_leaves_made_offline_media_saying_offline` and its
/// mirror, and must find the item's word where the change left it.
#[test]
fn a_read_that_changes_a_record_leaves_the_offline_flags_word_on_the_item() {
    use filmcraft_render::offline::OfflineReason;
    for brought_back in [false, true] {
        let a = tmp_dir(if brought_back { "watch-read-brought-back" } else { "watch-read-made-offline" }).join("a.mov");
        make_movie(&a, DemoScene::Aurora, W, H, 12);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
        refresh(&mut s);
        let online = s.project.clone();
        s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
        let offline = s.project.clone();
        if brought_back {
            assert!(s.undo().is_some(), "Make Offline is taken back");
        }
        let record = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().last_read.clone();
        let before = record(&s);
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&a, b"not a movie, and not the file the items read").unwrap();
        refresh(&mut s);
        assert_ne!(record(&s), before, "the premise: the item takes the watcher's read of its file");
        let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
        if brought_back {
            open(&s, &offline);
            assert!(s.media.offline_status(item).is_none(), "the stale slate records nothing over the brought-back media");
        } else {
            open(&s, &online);
            assert_eq!(s.media.offline_status(item).map(|st| st.reason), Some(OfflineReason::MadeOffline), "the made-offline item still says so");
        }
    }
}

/// The media's own file, and its path, record nothing: an item as a project saved before the
/// records existed brings it. What the file keeps while only made-offline media uses it is all
/// a later look can tell a change from: nothing on the file compares with the file any more.
/// `a_file_replaced_while_made_offline_is_read_again_when_the_media_comes_back` runs the same
/// sequence for media that record their file, where the comparison covers for the stamp too.
#[test]
fn a_file_replaced_while_made_offline_is_read_again_when_an_item_with_no_record_comes_back() {
    let root = tmp_dir("watch-offline-return-no-record");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    s.media_stamps.clear();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the premise: the file is remembered by its stamp");
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the watcher does not read the file of made-offline media");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(
        refresh(&mut s),
        json!({"refreshed": [item.0]}),
        "the first look after the media comes back finds the change not yet seen: the file kept its last stamp while it was offline"
    );
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// The same as `a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_the_media_comes_back`,
/// for an item that records nothing of its file and nothing is read at its path: the look that
/// finds the change while the media is still online, and is applied only after it went offline,
/// must keep the stamp it saw unspent. The records can tell the change from for no later look.
#[test]
fn a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_an_item_with_no_record_comes_back() {
    let a = tmp_dir("watch-offline-before-apply-no-record").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    s.media_stamps.clear();
    refresh(&mut s);
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "media made offline is not read");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the change the look found is read once the media is back: the look left its stamp unspent");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}
