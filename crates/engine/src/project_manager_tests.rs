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

/// An image sequence is as many files as it has pictures. Two sequences can have pictures of the same names, as the
/// shots of one camera or render do, and each still plays its own.
#[test]
fn a_copy_has_every_picture_of_an_image_sequence() {
    use filmcraft_project::{SequenceSettings, TrackKind};
    use filmcraft_time::{Tick, TimeRange};
    let root = tmp_dir("pm-image-sequence");
    let shots: Vec<Vec<String>> = (0..2u8)
        .map(|shot| {
            let dir = root.join(format!("Shot {shot}"));
            std::fs::create_dir_all(&dir).unwrap();
            let picture = |n: u8| {
                // (the folder of these would be named f0000.fcproj, as the project of the copy is)
                let path = dir.join(format!("f{n:04}.fcproj.png"));
                image::RgbaImage::from_pixel(32, 18, image::Rgba([100 * shot + 20 * n, 99, 7, 255])).save(&path).unwrap();
                path.to_string_lossy().into_owned()
            };
            (0..4).map(picture).collect()
        })
        .collect();
    let mut s = Session::default();
    let ids: Vec<ItemId> = shots
        .iter()
        .map(|shot| s.execute("file.import", json!({"paths": [shot[0]], "imageSequence": true})).unwrap()["items"][0].as_u64().map(ItemId).unwrap())
        .collect();
    let p = std::sync::Arc::make_mut(&mut s.project);
    let rate = p.item(ids[0]).unwrap().frame_rate();
    let seq = p.new_sequence("S", SequenceSettings { width: 32, height: 18, frame_rate: rate, ..Default::default() }, 1, 1, None);
    for (at, id) in [0, 4].into_iter().zip(&ids) {
        let clip = p.make_track_item(*id, TrackKind::Video, rate.tick_of(at), TimeRange::new(Tick::ZERO, rate.tick_of(4)), rate).unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
    }
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("file.save", json!({"path": root.join("p.fcproj").to_string_lossy()})).unwrap();
    let play = |s: &mut Session| (0..8).map(|f| frame_rgba(s, f, 1.0).2).collect::<Vec<_>>();
    let before = play(&mut s);
    let size: u64 = shots.iter().flatten().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    let copy = |s: &mut Session, mode: &str, to: &str| {
        let p = json!({"destination": root.join(to).to_string_lossy(), "mode": mode, "projectName": "f0000", "wait": true});
        s.execute("file.projectManager", p).unwrap()
    };
    let mut copies = Vec::new();
    for mode in ["collect", "consolidate"] {
        let r = copy(&mut s, mode, mode);
        assert_eq!((r["originalBytes"].as_u64(), r["resultBytes"].as_u64()), (Some(size), Some(size)), "{mode}: {r}");
        let listed: Vec<&str> = r["files"].as_array().unwrap().iter().filter_map(|f| f["to"].as_str()).collect();
        assert!(listed.len() == 8 && listed.iter().all(|f| std::path::Path::new(f).is_file()), "{mode}: every picture is listed: {r}");
        copies.push(r["project"].as_str().unwrap().to_string());
    }
    // with its first picture missing while the files are listed, a sequence is not copied as that one alone
    let (first, away) = (shots[0][0].clone(), root.join("away.png"));
    std::fs::rename(&first, &away).unwrap();
    crate::media_pool::set_seam(&crate::project_manager::BEFORE_COLLECT_COPIES, move || std::fs::rename(away, first).unwrap());
    let r = copy(&mut s, "collect", "late");
    assert!(!std::path::Path::new(r["project"].as_str().unwrap()).exists(), "{r}");
    // the copies play the same pictures without the originals
    drop(s);
    for shot in 0..2 {
        std::fs::remove_dir_all(root.join(format!("Shot {shot}"))).unwrap();
    }
    for project in copies {
        assert!(play(&mut opened(&project)) == before, "{project}");
    }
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

/// A trimmed copy keeps the timecode of the frames it holds, here one set with Modify Timecode. The
/// copy names it itself, so there is nothing left to reset.
#[test]
fn consolidate_trims_to_used_ranges_with_handles() {
    let root = tmp_dir("pm-consolidate");
    let (mut s, items, _) = project(&root);
    s.execute("clip.modifyTimecode", json!({"item": items[0].0, "timecode": "01:00:00:00"})).unwrap();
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
    assert_eq!(a.info.start_timecode, Some(3600 * 24 + 16), "from the copy's first frame");
    assert!(!t.project.item(items[0]).unwrap().metadata.contains_key(crate::clip_ops::FILE_TC), "nothing kept of the file the copy was made of");
    t.execute("clip.modifyTimecode", json!({"item": items[0].0, "reset": true})).unwrap();
    assert_eq!(t.project.item(items[0]).unwrap().as_media().unwrap().info.start_timecode, Some(3600 * 24 + 16), "after a reset");
    for (k, f) in frames.iter().enumerate() {
        let q = psnr(&frame_rgba(&mut t, *f, 1.0).2, &before[k]);
        assert!(q > 38.0, "frame {f}: {q:.1} dB");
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
    let (_, used) = super::project_manager::used_ranges(&p, &[seq]);
    assert!(used.contains(&outer) && used.contains(&inner) && used.contains(&items[0]), "{used:?}");
    let _ = std::fs::remove_dir_all(&root);
}
