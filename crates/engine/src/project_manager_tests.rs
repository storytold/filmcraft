//! Project Manager: collect copies used media (excluding unused clips) and the copy opens and
//! plays; consolidate trims to the used range plus handles and every edit stays in place.

use filmcraft_media::DemoScene;
use filmcraft_project::{ItemId, MediaRef};
use serde_json::json;

use crate::Session;
use crate::media_test_util::{frame_rgba, make_movie, psnr, session_with, tmp_dir};

fn project(root: &std::path::Path) -> (Session, Vec<ItemId>, String) {
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let (a, b, unused) = (media.join("a.mov"), media.join("b.mov"), media.join("unused.mov"));
    make_movie(&a, DemoScene::Aurora, 160, 90, 48);
    make_movie(&b, DemoScene::Dunes, 160, 90, 24);
    make_movie(&unused, DemoScene::Plasma, 160, 90, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    s.execute("file.import", json!({"paths": [unused.to_string_lossy()]})).unwrap();
    // use only frames 20..32 of a (V1 + A1)
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    let rate = filmcraft_time::FrameRate::FPS_24;
    let q = p.sequence_mut(seq).unwrap();
    for t in q.all_tracks_mut() {
        let it = t.items.iter_mut().find(|i| i.item == items[0]).unwrap();
        it.source_in = rate.tick_of(20);
        it.duration = rate.tick_of(12);
        for x in t.items.iter_mut().filter(|i| i.item == items[1]) {
            x.start = rate.tick_of(12);
        }
    }
    s.project = std::sync::Arc::new(p);
    let path = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": path})).unwrap();
    (s, items, path)
}

fn opened(path: &str) -> Session {
    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    s
}

#[test]
fn collect_files_copies_used_media_and_opens() {
    let root = tmp_dir("pm-collect");
    let (mut s, _, _) = project(&root);
    let before: Vec<Vec<u8>> = (0..36).step_by(5).map(|f| frame_rgba(&mut s, f, 1.0).2).collect();
    let dest = root.join("Collected");
    let dry = s.execute("file.projectManager", json!({"destination": dest.to_string_lossy(), "dryRun": true})).unwrap();
    assert_eq!(dry["files"].as_array().unwrap().len(), 2, "the unused clip is excluded: {dry}");
    assert_eq!(dry["excluded"], json!(1));
    let size = |n: &str| std::fs::metadata(root.join("Media").join(n)).unwrap().len();
    assert_eq!(dry["originalBytes"].as_u64().unwrap(), size("a.mov") + size("b.mov"));
    assert!(!dest.exists(), "a dry run writes nothing");
    let r = s.execute("file.projectManager", json!({"destination": dest.to_string_lossy(), "wait": true})).unwrap();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
    // the copy opens with its media next to it, and plays the same frames
    drop(s); // Windows does not allow renaming a directory while decoder files are open.
    std::fs::rename(root.join("Media"), root.join("Media-gone")).unwrap();
    let mut t = opened(r["project"].as_str().unwrap());
    for it in t.project.items.values().filter_map(|i| i.as_media()) {
        let MediaRef::File { path } = &it.media else { panic!() };
        assert!(std::path::Path::new(path).starts_with(&dest), "{path}");
        assert!(it.identity.is_some());
    }
    let after: Vec<Vec<u8>> = (0..36).step_by(5).map(|f| frame_rgba(&mut t, f, 1.0).2).collect();
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn project_manager_keeps_media_used_only_by_script_takes() {
    let root = tmp_dir("pm-script-only-media");
    let (mut s, _, _) = project(&root);
    let unused = s.project.items.values().find(|item| item.name == "unused.mov").unwrap().id;
    let script = s.execute("script.importText", json!({"name":"Coverage","text":"Line"})).unwrap()["item"].as_u64().unwrap();
    let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
    s.execute("script.addTake", json!({"item":script,"source":unused.0,"startLine":line,"endLine":line})).unwrap();

    let destination = root.join("Collected");
    let result = s.execute("file.projectManager", json!({"destination":destination.to_string_lossy(),"wait":true})).unwrap();
    assert!(result["files"].as_array().unwrap().iter().any(|file| file["item"] == unused.0));
    let opened = opened(result["project"].as_str().unwrap());
    let source = opened.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].takes[0].source;
    assert_eq!(source, Some(unused));
    assert!(opened.project.item(unused).is_some());
    drop(opened);
    drop(s);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn consolidate_trims_to_used_ranges_with_handles() {
    let root = tmp_dir("pm-consolidate");
    let (mut s, items, _) = project(&root);
    let frames = [0i64, 5, 11, 12, 20, 35];
    let before: Vec<Vec<u8>> = frames.iter().map(|f| frame_rgba(&mut s, *f, 1.0).2).collect();
    let dest = root.join("Consolidated");
    let r = s
        .execute(
            "file.projectManager",
            json!({"destination": dest.to_string_lossy(), "mode": "consolidate", "handles": 4, "preset": "prores_hq", "wait": true}),
        )
        .unwrap();
    let trim = &r["files"].as_array().unwrap().iter().find(|f| f["item"] == json!(items[0].0)).unwrap()["trim"];
    let rate = filmcraft_time::FrameRate::FPS_24;
    assert_eq!(trim["start"], json!(rate.tick_of(16).0), "used from frame 20, 4 handle frames: {r}");
    assert_eq!(trim["end"], json!(rate.tick_of(36).0), "used through frame 31, 4 handles: {r}");
    assert!(r["resultBytes"].as_u64().unwrap() > 0);
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
    let mut t = opened(r["project"].as_str().unwrap());
    let a = t.project.item(items[0]).unwrap().as_media().unwrap().clone();
    assert_eq!(a.info.duration, rate.tick_of(20), "a.mov now holds only the used range");
    for (k, f) in frames.iter().enumerate() {
        let q = psnr(&frame_rgba(&mut t, *f, 1.0).2, &before[k]);
        assert!(q > 38.0, "frame {f}: {q:.1} dB");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A trimmed copy holds every frame that the copied project uses: also those a dissolve plays past the cut, those only a
/// sequence that wasn't chosen plays, those of its subclips, and the ones that marks of a script are on.
#[test]
fn a_consolidated_file_covers_all_that_the_copy_uses() {
    use filmcraft_project::{ItemKind, SequenceSettings, TrackKind};
    use filmcraft_time::{FrameRate, Tick, TimeRange};
    let root = tmp_dir("pm-consolidate-kept");
    let (mut s, items, path) = project(&root);
    let (chosen, rate) = (s.state.active_sequence.unwrap(), FrameRate::FPS_24);
    let subclip = |s: &mut Session, start: i64, end: i64| {
        ItemId(s.execute("clip.makeSubclip", json!({"item": items[0].0, "startFrame": start, "endFrame": end})).unwrap()["item"].as_u64().unwrap())
    };
    let (early, late) = (subclip(&mut s, 8, 12), subclip(&mut s, 36, 47));
    let p = std::sync::Arc::make_mut(&mut s.project);
    let other = p.new_sequence("Other", SequenceSettings { width: 160, height: 90, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let part = p.make_track_item(late, TrackKind::Video, Tick::ZERO, TimeRange::new(rate.tick_of(40), rate.tick_of(6)), rate).unwrap();
    p.sequence_mut(other).unwrap().video_tracks[0].items.push(part);
    let script = s.execute("script.importText", json!({"name": "Script", "text": "One line"})).unwrap()["item"].clone();
    let line = s.project.item(ItemId(script.as_u64().unwrap())).unwrap().as_script().unwrap().lines[0].id.0;
    let take = s.execute("script.addTake", json!({"item": script, "source": items[0].0, "startLine": line, "endLine": line})).unwrap()["take"].clone();
    s.execute("script.addMark", json!({"item": script, "take": take, "line": line, "sourceTime": rate.tick_of(5).0})).unwrap();
    // a dissolve that begins at the cut plays the first clip on for another 4 frames
    s.state.active_sequence = Some(chosen);
    let first = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("sequence.applyVideoTransition", json!({"clip": first, "edge": "out", "frames": 4, "align": "start"})).unwrap();
    s.execute("file.save", json!({"path": path})).unwrap();
    let mut consolidate = |name: &str, whole: bool| {
        let p = json!({"destination": root.join(name).to_string_lossy(), "sequences": [chosen.0], "excludeUnused": !whole, "mode": "consolidate",
            "handles": 0, "preset": "prores_hq", "wait": true});
        s.execute("file.projectManager", p).unwrap()["project"].as_str().unwrap().to_string()
    };
    let (whole, used) = (consolidate("Whole", true), consolidate("Used", false));
    // a frame of the other sequence, and one of a clip made from the subclip that none plays
    let shown = |project: &str| {
        let mut s = opened(project);
        s.state.active_sequence = Some(other);
        let part = frame_rgba(&mut s, 2, 1.0).2;
        s.execute("file.newSequence", json!({"name": "Subclip", "width": 160, "height": 90, "fps": 24})).unwrap();
        s.execute("timeline.place", json!({"item": early.0, "time": 0})).unwrap();
        [part, frame_rgba(&mut s, 1, 1.0).2]
    };
    for (what, (after, before)) in ["the other sequence", "the subclip"].iter().zip(shown(&whole).iter().zip(&shown(&path))) {
        let q = psnr(after, before);
        assert!(q > 38.0, "{what}: {q:.1} dB");
    }
    // the file starts at the script's mark and still loses what nothing uses
    for (project, length) in [(&whole, 42), (&used, 31)] {
        let s = opened(project);
        let end = s.project.item(items[0]).unwrap().duration();
        assert_eq!(rate.frame_at(end), length, "{project}");
        assert_eq!(s.project.items.values().find_map(|i| i.as_script()).unwrap().slates[0].takes[0].marks[0].source_time, Tick::ZERO, "{project}");
        for range in s.project.items.values().filter_map(|i| if let ItemKind::Subclip { range, .. } = i.kind { Some(range) } else { None }) {
            assert!(range.start >= Tick::ZERO && range.end() <= end, "{project}: a subclip with {range:?} of {end:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Without the unused clips, a file is cut to what is played of it, and so are its subclips: the Source monitor of the
/// copy can still edit with what is left of them.
#[test]
fn subclips_of_a_trimmed_file_lie_within_it() {
    use filmcraft_project::{ItemKind, Label};
    use filmcraft_time::{FrameRate, Tick, TimeRange};
    let root = tmp_dir("pm-consolidate-subclips");
    let (mut s, items, _) = project(&root);
    let (seq, rate) = (s.state.active_sequence.unwrap(), FrameRate::FPS_24);
    let p = std::sync::Arc::make_mut(&mut s.project);
    let mut subclip = |name: &str, parent: ItemId, start: i64, end: i64| {
        let range = TimeRange::from_bounds(rate.tick_of(start), rate.tick_of(end));
        p.add_item(name, Label::Iris, ItemKind::Subclip { parent, range, restrict_trims: true }, None)
    };
    let inner = subclip("Inner", items[0], 10, 44);
    let outer = subclip("Outer", inner, 18, 30);
    for x in p.sequence_mut(seq).unwrap().all_tracks_mut().flat_map(|t| &mut t.items).filter(|i| i.item == items[0]) {
        // frames 20 to 32 are played
        x.item = inner;
    }
    // and frames 20 to 28 again, from the subclip of the subclip
    let part =
        p.make_track_item(outer, filmcraft_project::TrackKind::Video, rate.tick_of(60), TimeRange::new(rate.tick_of(20), rate.tick_of(8)), rate).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(part);
    let p = json!({"destination": root.join("Copy").to_string_lossy(), "mode": "consolidate", "handles": 0, "preset": "prores_hq", "wait": true});
    let copy = s.execute("file.projectManager", p).unwrap()["project"].as_str().unwrap().to_string();
    let copy = opened(&copy);
    for (item, frames) in [(items[0], 12), (inner, 12), (outer, 10)] {
        let view = crate::clip_ops::source_view(&copy, item).unwrap();
        assert_eq!(view.selected_range(), TimeRange::new(Tick::ZERO, rate.tick_of(frames)), "{:?}", view.subclip);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A project can describe a file otherwise than it now is: a read anew of a replaced file keeps the
/// description of the one before. A trimmed copy is made of the file as it opens, and is named for
/// what it holds: a movie the project describes as sound gets the preset's movie file, and a sound
/// file it describes as a movie gets a WAV file.
#[test]
fn a_consolidated_copy_is_named_for_what_it_holds() {
    use filmcraft_project::TrackKind;
    use filmcraft_time::{Tick, TimeRange};
    let root = tmp_dir("pm-named-for-what-it-holds");
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let (movie_file, sound_file) = (media.join("a.mov"), media.join("b.wav"));
    make_movie(&movie_file, DemoScene::Aurora, 160, 90, 48);
    crate::media_test_util::write_wav(&sound_file, 2.0);
    let (mut s, items, _) = session_with(&[&movie_file]);
    let movie = items[0];
    let r = s.execute("file.import", json!({"paths": [sound_file.to_string_lossy()]})).unwrap();
    let sound = ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    let (after, length) = (p.item(movie).unwrap().duration(), p.item(sound).unwrap().duration());
    let placed = p.make_track_item(sound, TrackKind::Audio, after, TimeRange::new(Tick::ZERO, length), filmcraft_time::FrameRate::FPS_24).unwrap();
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(placed);
    // each item describes the other's file
    let described = |i: ItemId| p.item(i).unwrap().as_media().unwrap().info.clone();
    let (as_movie, as_sound) = (described(movie), described(sound));
    p.item_mut(movie).unwrap().as_media_mut().unwrap().info = as_sound;
    p.item_mut(sound).unwrap().as_media_mut().unwrap().info = as_movie;
    s.project = std::sync::Arc::new(p);
    let dest = root.join("Consolidated");
    let r =
        s.execute("file.projectManager", json!({"destination": dest.to_string_lossy(), "mode": "consolidate", "preset": "prores_hq", "wait": true})).unwrap();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
    let copies = opened(r["project"].as_str().unwrap_or_else(|| panic!("{r}")));
    for (item, holds_video) in [(movie, true), (sound, false)] {
        let m = copies.project.item(item).unwrap().as_media().unwrap();
        let MediaRef::File { path } = &m.media else { panic!("{item:?} has no file") };
        assert_eq!(m.info.video.is_some(), holds_video, "{path}: the copy holds what the file does");
        let wav = std::path::Path::new(path).extension().is_some_and(|e| e == "wav");
        assert_eq!(wav, !holds_video, "{path} is named for what it holds: {r}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn nested_subclip_keeps_its_whole_parent_chain_used() {
    use filmcraft_project::{ItemKind, Label};
    use filmcraft_time::{Tick, TimeRange};
    let root = tmp_dir("pm-nested-subclip");
    let (s, items, _) = project(&root);
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    let range = TimeRange::new(Tick::ZERO, Tick(1000));
    let inner = p.add_item("Inner", Label::Iris, ItemKind::Subclip { parent: items[0], range, restrict_trims: false }, None);
    let outer = p.add_item("Outer", Label::Iris, ItemKind::Subclip { parent: inner, range, restrict_trims: false }, None);
    for t in p.sequence_mut(seq).unwrap().all_tracks_mut() {
        for x in t.items.iter_mut().filter(|i| i.item == items[0]) {
            x.item = outer;
        }
    }
    let (ranges, used) = super::project_manager::used_ranges(&p, &[seq]);
    assert!(used.contains(&outer) && used.contains(&inner) && used.contains(&items[0]), "{used:?}");
    let played = p.sequence(seq).unwrap().all_tracks().flat_map(|t| &t.items).find(|i| i.item == outer).unwrap();
    assert_eq!(ranges.get(&items[0]), Some(&(played.source_in, played.source_out())), "the frames are the file's: {ranges:?}");
    let _ = std::fs::remove_dir_all(&root);
}
