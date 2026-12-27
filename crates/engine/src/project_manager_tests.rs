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

/// A clip in the silence after its file's end is no reason to read there: the trimmed copy is of the file's last frame.
#[test]
fn consolidate_of_a_clip_past_its_files_end_stays_in_the_file() {
    let root = tmp_dir("pm-silence");
    let (mut s, items, _) = project(&root);
    let seq = s.state.active_sequence.unwrap();
    let rate = filmcraft_time::FrameRate::FPS_24;
    let mut p = (*s.project).clone();
    let q = p.sequence_mut(seq).unwrap();
    q.video_tracks.iter_mut().for_each(|t| t.items.retain(|i| i.item != items[0]));
    q.audio_tracks.iter_mut().flat_map(|t| &mut t.items).filter(|i| i.item == items[0]).for_each(|i| i.source_in = rate.tick_of(60));
    s.project = std::sync::Arc::new(p);
    let dest = root.join("Consolidated");
    let options = json!({"destination": dest.to_string_lossy(), "mode": "consolidate", "handles": 4, "preset": "prores_hq", "wait": true});
    let r = s.execute("file.projectManager", options).unwrap();
    let trim = &r["files"].as_array().unwrap().iter().find(|f| f["item"] == json!(items[0].0)).unwrap()["trim"];
    assert_eq!((&trim["start"], &trim["end"]), (&json!(rate.tick_of(47).0), &json!(rate.tick_of(48).0)), "{r}");
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
    opened(r["project"].as_str().unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// A sound can end between two frames, and a clip can use that part of a frame alone: the trimmed copy has it, with
/// handles and without.
#[test]
fn consolidate_keeps_the_part_of_a_frame_a_sound_ends_with() {
    use filmcraft_project::TrackKind;
    use filmcraft_time::{Tick, TimeRange};
    for handles in [0, 4] {
        let root = tmp_dir("pm-part");
        let (mut s, _, _) = project(&root);
        // two seconds of silence, then sound that ends within a frame
        let path = root.join("Media").join("tone.wav");
        let (silent, loud) = (96_000, 500);
        let samples: Vec<f32> = (0..silent + loud).map(|i| if i < silent { 0.0 } else { 0.5 }).collect();
        std::fs::write(&path, crate::voiceover::write_wav_f32(&samples, 48_000)).unwrap();
        let r = s.execute("file.import", json!({"paths": [path.to_string_lossy()]})).unwrap();
        let tone = ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
        let media = s.project.item(tone).unwrap().as_media().unwrap();
        let (length, rate) = (media.info.duration, media.frame_rate());
        let used = rate.tick_of(rate.frame_at(length));
        let part = ((length - used).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64 * 48_000.0) as usize;
        assert!(part > 100 && part <= loud && length - used < Tick(rate.frame_duration().0 / 2), "the premise: a small part of a frame: {part}");
        let mut p = (*s.project).clone();
        let clip = p.make_track_item(tone, TrackKind::Audio, Tick::ZERO, TimeRange::from_bounds(used, length), rate).unwrap();
        p.sequence_mut(s.state.active_sequence.unwrap()).unwrap().audio_tracks[0].items = vec![clip];
        s.project = std::sync::Arc::new(p);
        let dest = root.join("Consolidated");
        let options = json!({"destination": dest.to_string_lossy(), "mode": "consolidate", "handles": handles, "preset": "prores_hq", "wait": true});
        let r = s.execute("file.projectManager", options).unwrap();
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
        let t = opened(r["project"].as_str().unwrap());
        let tracks = t.project.sequences().filter_map(|i| i.as_sequence()).flat_map(|q| &q.audio_tracks);
        let start = tracks.flat_map(|t| &t.items).find(|i| i.item == tone).unwrap().source_in;
        let copy = t.media.full_res_source(&t.project, tone, &*t.services).unwrap();
        let from = (start.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64 * 48_000.0).round() as i64;
        let heard = copy.audio(from + 2, part - 4, 48_000).unwrap();
        assert!(heard.channels[0].iter().all(|v| (v - 0.5).abs() < 0.01), "{handles} handles: the clip plays another part, from {from}: {r}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A file replaced by a longer or a shorter one can keep the length the project had for it: a trimmed copy goes by the
/// file as it opens, up to its last frame.
#[test]
fn consolidate_goes_by_the_length_of_the_file_as_it_opens() {
    let rate = filmcraft_time::FrameRate::FPS_24;
    for (described, used, copied) in [(24, 40, 40), (96, 60, 47)] {
        let root = tmp_dir("pm-replaced");
        let (mut s, items, _) = project(&root);
        let seq = s.state.active_sequence.unwrap();
        let mut p = (*s.project).clone();
        p.item_mut(items[0]).unwrap().as_media_mut().unwrap().info.duration = rate.tick_of(described);
        for i in p.sequence_mut(seq).unwrap().all_tracks_mut().flat_map(|t| &mut t.items).filter(|i| i.item == items[0]) {
            (i.source_in, i.duration) = (rate.tick_of(used), rate.tick_of(4));
        }
        s.project = std::sync::Arc::new(p);
        let dest = root.join("Consolidated");
        let options = json!({"destination": dest.to_string_lossy(), "mode": "consolidate", "handles": 0, "preset": "prores_hq", "wait": true});
        let r = s.execute("file.projectManager", options).unwrap();
        let trim = &r["files"].as_array().unwrap().iter().find(|f| f["item"] == json!(items[0].0)).unwrap()["trim"];
        let end = rate.tick_of((used + 4).min(48));
        assert_eq!((&trim["start"], &trim["end"]), (&json!(rate.tick_of(copied).0), &json!(end.0)), "described as {described} frames: {r}");
        let jobs = s.execute("jobs.list", json!({})).unwrap();
        assert!(jobs[0]["result"].get("error").is_none(), "{jobs}");
        let _ = std::fs::remove_dir_all(&root);
    }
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
