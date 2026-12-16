//! #5004, #5730: an MXF cut inside an open GOP now presents from its first key picture, so its
//! media times start later than a project saved before counted them. Opening such a project must
//! move its edits back by the dropped lead-in once, keep a fresh project as it is, and not let a
//! proxy made from the old reading play beside the original's sound.

use std::path::{Path, PathBuf};

use filmcraft_project::{ItemId, ItemKind, MediaRef, TrackItem};
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::Session;
use crate::media_test_util::tmp_dir;

const RATE: FrameRate = FrameRate::FPS_25;

/// A 25 fps MPEG-2 camera file with open GOPs and PCM sound, and an excerpt cut from it with
/// `ffmpeg -c copy`, which starts on a key picture whose leading B pictures predict from the GOP
/// the cut left behind. `None` without ffmpeg.
fn files(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let ff = filmcraft_testkit::ffmpeg_or_skip(concat!(module_path!(), ":", line!()))?;
    let cam = dir.join("camera.mxf");
    #[rustfmt::skip]
    let args = [
        "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=25:duration=4",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=4",
        "-c:v", "mpeg2video", "-g", "12", "-bf", "2", "-flags", "-cgop", "-c:a", "pcm_s16le",
    ];
    filmcraft_testkit::fixtures::generate_with_ffmpeg(&ff, &cam, &args)?;
    let cut = dir.join("excerpt.mxf");
    let cam_s = cam.to_string_lossy().into_owned();
    filmcraft_testkit::fixtures::generate_with_ffmpeg(&ff, &cut, &["-ss", "1", "-i", &cam_s, "-t", "2", "-c", "copy"])?;
    Some((cam, cut))
}

fn import(s: &mut Session, path: &Path) -> ItemId {
    let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
    ItemId(r["items"][0].as_u64().unwrap())
}

fn lead_in(s: &Session, item: ItemId) -> Tick {
    s.media.mxf_lead_in(&s.project, item, &*s.services).map_or(Tick::ZERO, |(l, _)| l)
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
    assert_eq!(after.len(), before.len());
    assert!(after.len() >= 2, "a video clip and its sound");
    for (b, a) in before.iter().zip(&after) {
        // the same pictures and the same sound: what the file stores at a saved time now sits
        // the lead-in earlier, and the clip stays where it was cut on the timeline
        assert_eq!(b.source_in - a.source_in, lead, "clip {:?} moved with the source", a.id);
        assert_eq!((a.start, a.duration), (b.start, b.duration));
    }
    let m = r.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.mark_in, Some(old_in - lead));
    assert_eq!(m.info.duration, r.media.mxf_lead_in(&r.project, item, &*r.services).unwrap().1.duration, "the stored info is the file's as it reads now");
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
