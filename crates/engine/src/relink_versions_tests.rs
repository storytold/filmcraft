//! Replace From Folder (`media.replaceFromFolder`): each clip takes the newest re-render of its
//! file from a folder, paired by name; what does not fit the clips is refused with its reason.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_media::DemoScene;
use filmcraft_project::{ItemId, MediaRef};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::{make_movie, make_movie_at, make_silent_movie, session_with, tmp_dir};

const W: u32 = 160;
const H: u32 = 90;
const FRAMES: i64 = 12;

fn movie(path: &Path, scene: DemoScene, frames: i64) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    make_movie(path, scene, W, H, frames);
    path.to_path_buf()
}

fn path_of(s: &Session, item: ItemId) -> String {
    match &s.project.item(item).unwrap().as_media().unwrap().media {
        MediaRef::File { path } => path.clone(),
        MediaRef::Generator(_) => panic!("file media"),
    }
}

fn ids(items: &[ItemId]) -> Vec<u64> {
    items.iter().map(|i| i.0).collect()
}

/// The row of `item` in a result's `pairs`.
fn pair(result: &Value, item: ItemId) -> Option<&Value> {
    result["pairs"].as_array().unwrap().iter().find(|p| p["item"] == json!(item.0))
}

fn same_file(a: &str, b: &Path) -> bool {
    std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
}

/// The names of the clips of `item` in the session's sequences.
fn clip_names(s: &Session, item: ItemId) -> Vec<String> {
    s.project
        .sequences()
        .filter_map(|q| s.project.sequence(q.id))
        .flat_map(|q| q.all_tracks())
        .flat_map(|t| &t.items)
        .filter(|c| c.item == item)
        .map(|c| c.name.clone())
        .collect()
}

/// Every clip of the session's sequences shows only its first `frames` frames.
fn trim_clips(s: &mut Session, frames: i64) {
    let mut p = (*s.project).clone();
    let d = FrameRate::FPS_24.tick_of(frames);
    let seqs: Vec<ItemId> = p.sequences().map(|q| q.id).collect();
    for id in seqs {
        let q = p.sequence_mut(id).unwrap();
        for track in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
            for item in &mut track.items {
                item.duration = d;
            }
        }
    }
    s.project = Arc::new(p);
}

#[test]
fn a_folder_of_re_renders_replaces_each_clip_with_its_newest_version_in_one_undo_step() {
    let root = tmp_dir("versions-newest");
    let old = [
        movie(&root.join("Media/G08_vo2_r2.mov"), DemoScene::Aurora, FRAMES),
        movie(&root.join("Media/title.mov"), DemoScene::CityNight, FRAMES),
        movie(&root.join("Media/plain.mov"), DemoScene::Dunes, FRAMES),
    ];
    let new = root.join("New");
    movie(&new.join("G08_vo2_r3.mov"), DemoScene::Dunes, FRAMES);
    let newest = movie(&new.join("G08_vo2_r4.mov"), DemoScene::OceanSunset, FRAMES);
    // the same name in another folder is a re-render written over the old name
    let title = movie(&new.join("sub/title.mov"), DemoScene::Aurora, FRAMES);
    let (mut s, items, _) = session_with(&[&old[0], &old[1], &old[2]]);
    let before: Vec<String> = items.iter().map(|i| path_of(&s, *i)).collect();
    let name_before = s.project.item(items[0]).unwrap().name.clone();
    let folder = new.to_string_lossy().into_owned();

    // a dry run lists the pairs and changes nothing
    let listed = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": folder, "dryRun": true})).unwrap();
    assert!(same_file(pair(&listed, items[0]).unwrap()["to"].as_str().unwrap(), &newest), "the highest version is offered: {listed}");
    assert!(same_file(pair(&listed, items[1]).unwrap()["to"].as_str().unwrap(), &title), "{listed}");
    assert!(pair(&listed, items[2]).is_none(), "a clip with no newer file has no pair: {listed}");
    assert_eq!(listed["unmatched"], json!([items[2].0]), "{listed}");
    assert_eq!(listed["replaced"], json!([]), "{listed}");
    assert_eq!(items.iter().map(|i| path_of(&s, *i)).collect::<Vec<_>>(), before, "a dry run leaves the project as it was");

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": folder})).unwrap();
    assert_eq!(done["replaced"].as_array().unwrap().len(), 2, "{done}");
    assert!(same_file(&path_of(&s, items[0]), &newest));
    assert!(same_file(&path_of(&s, items[1]), &title));
    assert_eq!(path_of(&s, items[2]), before[2], "the clip with no newer file keeps its file");
    let name_after = s.project.item(items[0]).unwrap().name.clone();
    assert!(
        name_before.contains("_r2") && name_after.contains("_r4") && !name_after.contains("_r2"),
        "the item is named for its file: {name_before} -> {name_after}"
    );
    assert_eq!(clip_names(&s, items[0]), vec![name_after.clone(); 2], "the clips named for the old file are named for the new one");

    // one undo step brings every file back, and the name with it
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(items.iter().map(|i| path_of(&s, *i)).collect::<Vec<_>>(), before);
    assert_eq!(s.project.item(items[0]).unwrap().name, name_before);
    assert_eq!(clip_names(&s, items[0]), vec![name_before.clone(); 2]);

    // listed pairs replace exactly what they list, not what the folder would offer now
    let older = new.join("G08_vo2_r3.mov");
    let done = s.execute("media.replaceFromFolder", json!({"pairs": [{"item": items[0].0, "path": older.to_string_lossy()}]})).unwrap();
    assert_eq!(done["replaced"].as_array().unwrap().len(), 1, "{done}");
    assert!(same_file(&path_of(&s, items[0]), &older));
    assert_eq!(path_of(&s, items[1]), before[1]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_a_version_ending_makes_a_file_a_newer_version() {
    let root = tmp_dir("versions-names");
    let old = [
        // a bare number is another shot, not a version
        movie(&root.join("Media/IMG_0012.mov"), DemoScene::Aurora, FRAMES),
        // r and v count separately
        movie(&root.join("Media/logo_v2.mov"), DemoScene::CityNight, FRAMES),
        // a file with no ending is older than any version of it
        movie(&root.join("Media/G08_vo2.mov"), DemoScene::Dunes, FRAMES),
        // an older version in the folder is not a replacement
        movie(&root.join("Media/map_r3.mov"), DemoScene::OceanSunset, FRAMES),
    ];
    let new = root.join("New");
    movie(&new.join("IMG_0013.mov"), DemoScene::Dunes, FRAMES);
    movie(&new.join("logo_r3.mov"), DemoScene::Dunes, FRAMES);
    let first_version = movie(&new.join("G08_vo2_r2.mov"), DemoScene::Aurora, FRAMES);
    movie(&new.join("map_r2.mov"), DemoScene::Aurora, FRAMES);
    movie(&new.join("map.mov"), DemoScene::Aurora, FRAMES);
    let (mut s, items, _) = session_with(&[&old[0], &old[1], &old[2], &old[3]]);
    let before: Vec<String> = items.iter().map(|i| path_of(&s, *i)).collect();

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy()})).unwrap();
    assert_eq!(done["replaced"].as_array().unwrap().len(), 1, "{done}");
    assert!(same_file(&path_of(&s, items[2]), &first_version), "{done}");
    for i in [0, 1, 3] {
        assert_eq!(path_of(&s, items[i]), before[i], "{done}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_new_version_shorter_than_the_part_in_use_is_refused_with_its_reason() {
    let root = tmp_dir("versions-short");
    let old = movie(&root.join("Media/a_r1.mov"), DemoScene::Aurora, FRAMES);
    let short = movie(&root.join("New/a_r2.mov"), DemoScene::Dunes, FRAMES / 2);
    let (mut s, items, _) = session_with(&[&old]);
    let before = path_of(&s, items[0]);
    let params = json!({"items": ids(&items), "folder": root.join("New").to_string_lossy()});

    let done = s.execute("media.replaceFromFolder", params.clone()).unwrap();
    let row = pair(&done, items[0]).unwrap();
    assert_eq!(row["ok"], json!(false), "{done}");
    assert!(row["problems"].as_array().is_some_and(|p| !p.is_empty()), "the refusal says why: {done}");
    assert_eq!(done["replaced"], json!([]), "{done}");
    assert_eq!(path_of(&s, items[0]), before, "a refused file replaces nothing");

    // control: the same file fits once the clips use less than it holds
    trim_clips(&mut s, FRAMES / 4);
    let done = s.execute("media.replaceFromFolder", params).unwrap();
    assert_eq!(pair(&done, items[0]).unwrap()["ok"], json!(true), "{done}");
    assert!(same_file(&path_of(&s, items[0]), &short));
    let _ = std::fs::remove_dir_all(&root);
}

/// A new version one frame shorter than the part in use lacks that frame: refused. One of the same length fits.
#[test]
fn a_new_version_one_frame_short_is_refused() {
    let root = tmp_dir("versions-one-frame-short");
    let old = movie(&root.join("Media/a_r1.mov"), DemoScene::Aurora, FRAMES);
    movie(&root.join("Short/a_r2.mov"), DemoScene::Dunes, FRAMES - 1);
    movie(&root.join("Same/a_r2.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, _) = session_with(&[&old]);
    for (folder, ok) in [("Short", false), ("Same", true)] {
        let params = json!({"items": ids(&items), "folder": root.join(folder).to_string_lossy(), "dryRun": true});
        let done = s.execute("media.replaceFromFolder", params).unwrap();
        assert_eq!(pair(&done, items[0]).unwrap()["ok"], json!(ok), "{folder}: {done}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Every clip of the session's sequences lasts `duration` and plays at `speed` times its rate.
fn retime_clips(s: &mut Session, duration: Tick, speed: f64) {
    let mut p = (*s.project).clone();
    let seqs: Vec<ItemId> = p.sequences().map(|q| q.id).collect();
    for id in seqs {
        let q = p.sequence_mut(id).unwrap();
        for track in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
            for item in &mut track.items {
                item.duration = duration;
                item.speed = speed;
            }
        }
    }
    s.project = Arc::new(p);
}

/// A clip's length is rounded to its sequence's frames, so it can reach a little past its file: a
/// re-render of the same length still fits, one that lacks a frame the clip shows does not.
#[test]
fn a_clip_rounded_past_the_end_of_its_file_still_takes_a_re_render_of_the_same_length() {
    // 64 frames at 60 fps are 25.6 frames of a 24 fps sequence, so 26; 14 frames at 300 % are 4.67, so 5
    for (name, rate, frames, clip_frames, speed) in [("rate", FrameRate::FPS_60, 64, 26, 1.0), ("speed", FrameRate::FPS_24, 14, 5, 3.0)] {
        let root = tmp_dir(&format!("versions-rounded-{name}"));
        let file = |path: PathBuf, frames: i64| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            make_movie_at(&path, DemoScene::Aurora, W, H, rate, frames, 0);
            path
        };
        let old = file(root.join("Media/a_r1.mov"), frames);
        file(root.join("Same/a_r2.mov"), frames);
        file(root.join("Short/a_r2.mov"), frames - 1);
        let (mut s, items, _) = session_with(&[&old]);
        retime_clips(&mut s, FrameRate::FPS_24.tick_of(clip_frames), speed);
        for (folder, ok) in [("Same", true), ("Short", false)] {
            let params = json!({"items": ids(&items), "folder": root.join(folder).to_string_lossy(), "dryRun": true});
            let done = s.execute("media.replaceFromFolder", params).unwrap();
            assert_eq!(pair(&done, items[0]).unwrap()["ok"], json!(ok), "{name}, {folder}: {done}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A transition shows the outgoing clip past its end, so the re-render has to reach that far.
#[test]
fn what_a_transition_shows_past_a_clips_end_is_part_of_what_is_in_use() {
    let root = tmp_dir("versions-transition");
    let old = movie(&root.join("Media/a_r1.mov"), DemoScene::Aurora, FRAMES);
    movie(&root.join("Short/a_r2.mov"), DemoScene::Dunes, FRAMES * 7 / 12);
    movie(&root.join("Enough/a_r2.mov"), DemoScene::Dunes, FRAMES * 8 / 12);
    let (mut s, items, seq) = session_with(&[&old]);
    trim_clips(&mut s, FRAMES / 2);
    // centred on the cut at frame 6: the clip is drawn up to frame 8
    let q = Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap();
    let from = q.video_tracks[0].items[0].id;
    q.video_tracks[0].transitions.push(filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(9999),
        effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
        start: FrameRate::FPS_24.tick_of(4),
        duration: FrameRate::FPS_24.tick_of(4),
        from: Some(from),
        to: None,
        align: Default::default(),
        reverse: false,
    });
    for (folder, ok) in [("Short", false), ("Enough", true)] {
        let params = json!({"items": ids(&items), "folder": root.join(folder).to_string_lossy(), "dryRun": true});
        let done = s.execute("media.replaceFromFolder", params).unwrap();
        assert_eq!(pair(&done, items[0]).unwrap()["ok"], json!(ok), "{folder}: {done}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_new_version_in_another_picture_format_is_refused() {
    let root = tmp_dir("versions-format");
    let old = [movie(&root.join("Media/big_r1.mov"), DemoScene::Aurora, FRAMES), movie(&root.join("Media/fast_r1.mov"), DemoScene::CityNight, FRAMES)];
    let new = root.join("New");
    std::fs::create_dir_all(&new).unwrap();
    make_movie(&new.join("big_r2.mov"), DemoScene::Dunes, W * 2, H * 2, FRAMES);
    make_movie_at(&new.join("fast_r2.mov"), DemoScene::Dunes, W, H, FrameRate::FPS_25, FRAMES + 1, 0);
    let (mut s, items, _) = session_with(&[&old[0], &old[1]]);
    let before: Vec<String> = items.iter().map(|i| path_of(&s, *i)).collect();
    let mark = s.undo_mark();

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy()})).unwrap();
    for (i, item) in items.iter().enumerate() {
        let row = pair(&done, *item).unwrap();
        assert_eq!(row["ok"], json!(false), "{done}");
        assert!(row["problems"].as_array().is_some_and(|p| !p.is_empty()), "{done}");
        assert_eq!(path_of(&s, *item), before[i]);
    }
    assert_eq!(s.undo_mark(), mark, "a run that replaces nothing adds no undo step");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn with_no_clips_named_the_selected_ones_are_replaced_and_with_none_selected_every_clip() {
    let root = tmp_dir("versions-selection");
    let old = [movie(&root.join("Media/a_r1.mov"), DemoScene::Aurora, FRAMES), movie(&root.join("Media/b_r1.mov"), DemoScene::CityNight, FRAMES)];
    let new = root.join("New");
    movie(&new.join("a_r2.mov"), DemoScene::Dunes, FRAMES);
    movie(&new.join("b_r2.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, _) = session_with(&[&old[0], &old[1]]);
    let before: Vec<String> = items.iter().map(|i| path_of(&s, *i)).collect();
    let params = json!({"folder": new.to_string_lossy()});

    s.state.project_selection = vec![items[1]];
    s.execute("media.replaceFromFolder", params.clone()).unwrap();
    assert_eq!(path_of(&s, items[0]), before[0], "a clip outside the selection keeps its file");
    assert_ne!(path_of(&s, items[1]), before[1]);

    s.state.project_selection.clear();
    s.execute("media.replaceFromFolder", params).unwrap();
    assert_ne!(path_of(&s, items[0]), before[0], "with nothing selected every clip is looked up");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn two_files_with_the_newest_name_are_not_guessed_between() {
    let root = tmp_dir("versions-twice");
    let old = movie(&root.join("Media/a_r1.mov"), DemoScene::Aurora, FRAMES);
    let new = root.join("New");
    movie(&new.join("x/a_r2.mov"), DemoScene::Dunes, FRAMES);
    movie(&new.join("y/a_r2.mov"), DemoScene::CityNight, FRAMES);
    let (mut s, items, _) = session_with(&[&old]);
    let before = path_of(&s, items[0]);

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy()})).unwrap();
    let row = pair(&done, items[0]).unwrap();
    assert_eq!(row["ok"], json!(false), "{done}");
    assert!(row["problems"].as_array().is_some_and(|p| !p.is_empty()), "{done}");
    assert_eq!(path_of(&s, items[0]), before);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_folder_that_holds_the_clips_own_files_offers_only_the_newer_ones() {
    // re-renders written next to the old ones: the file a clip already reads is no replacement of itself
    let root = tmp_dir("versions-same-folder");
    let media = root.join("Media");
    let old = [movie(&media.join("a_r1.mov"), DemoScene::Aurora, FRAMES), movie(&media.join("b_r2.mov"), DemoScene::CityNight, FRAMES)];
    let newer = movie(&media.join("a_r2.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, _) = session_with(&[&old[0], &old[1]]);
    let before = path_of(&s, items[1]);

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": media.to_string_lossy()})).unwrap();
    assert_eq!(done["replaced"].as_array().unwrap().len(), 1, "{done}");
    assert!(same_file(&path_of(&s, items[0]), &newer));
    assert_eq!(done["unmatched"], json!([items[1].0]), "{done}");
    assert_eq!(path_of(&s, items[1]), before);
    let _ = std::fs::remove_dir_all(&root);
}

/// Camera cards reuse names: two clips of the project with one file name are two shots, and
/// neither is the re-render of the other.
#[test]
fn a_file_another_clip_of_the_project_reads_is_no_re_render() {
    let root = tmp_dir("versions-in-use");
    let day1 = movie(&root.join("Day1/C0001.mov"), DemoScene::Aurora, FRAMES);
    let day2 = movie(&root.join("Day2/C0001.mov"), DemoScene::CityNight, FRAMES);
    let (mut s, items, _) = session_with(&[&day1, &day2]);
    let before: Vec<String> = items.iter().map(|i| path_of(&s, *i)).collect();

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": root.to_string_lossy()})).unwrap();
    assert_eq!(done["pairs"], json!([]), "{done}");
    assert_eq!(done["replaced"], json!([]), "{done}");
    assert_eq!(items.iter().map(|i| path_of(&s, *i)).collect::<Vec<_>>(), before, "each clip keeps its own shot");
    let _ = std::fs::remove_dir_all(&root);
}

/// A re-render without sound would leave the clip's audio clips silent.
#[test]
fn a_new_version_without_the_sound_the_old_file_has_is_refused() {
    let root = tmp_dir("versions-no-sound");
    let old = movie(&root.join("Media/G08_r1.mov"), DemoScene::Aurora, FRAMES);
    let new = root.join("New");
    std::fs::create_dir_all(&new).unwrap();
    make_silent_movie(&new.join("G08_r2.mov"), DemoScene::Dunes, W, H, FRAMES);
    let (mut s, items, _) = session_with(&[&old]);
    let before = path_of(&s, items[0]);

    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy()})).unwrap();
    let row = pair(&done, items[0]).unwrap();
    assert_eq!(row["ok"], json!(false), "{done}");
    assert!(row["problems"].as_array().unwrap().iter().any(|p| p.as_str().unwrap().contains("sound")), "the reason names the sound: {done}");
    assert_eq!(path_of(&s, items[0]), before);
    let _ = std::fs::remove_dir_all(&root);
}

/// A dry run lists and changes nothing, so it is no edit: it is not written to the command journal, and with that it
/// does not end a running trim or a held switching pass as an edit does.
#[test]
fn a_dry_run_is_no_edit() {
    let root = tmp_dir("versions-dry");
    let old = movie(&root.join("Media/G08_r2.mov"), DemoScene::Aurora, FRAMES);
    let new = root.join("New");
    movie(&new.join("G08_r3.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, _) = session_with(&[&old]);
    let folder = new.to_string_lossy().into_owned();
    let journal = s.journal.len();
    let listed = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": folder, "dryRun": true})).unwrap();
    assert!(pair(&listed, items[0]).is_some(), "premise: the dry run found the pair: {listed}");
    assert_eq!(s.journal.len(), journal, "the dry run is not journaled");
    s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": folder})).unwrap();
    assert_eq!(s.journal.len(), journal + 1, "the run that replaces is");
    let _ = std::fs::remove_dir_all(&root);
}

/// A proxy attached to a clip may carry the name of the clip's file: it is the clip's own proxy, not a re-render.
#[test]
fn a_clips_own_proxy_under_its_name_is_no_re_render() {
    let root = tmp_dir("versions-proxy");
    let original = movie(&root.join("Media/clip.mov"), DemoScene::Aurora, FRAMES);
    let proxy = movie(&root.join("Media/Proxies/clip.mov"), DemoScene::Aurora, FRAMES);
    let (mut s, items, _) = session_with(&[&original]);
    s.execute("media.attachProxies", json!({"item": items[0].0, "path": proxy.to_string_lossy()})).unwrap();
    let folder = root.join("Media").to_string_lossy().into_owned();
    let listed = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": folder, "dryRun": true})).unwrap();
    assert_eq!(listed["pairs"], json!([]), "the proxy is not offered: {listed}");
    assert_eq!(listed["unmatched"], json!([items[0].0]), "{listed}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Only so many files of a folder are read. A folder with more says so: what was not read may hold the newest
/// version, and the list is then not the whole truth.
#[test]
fn a_folder_with_more_files_than_are_read_says_so() {
    let root = tmp_dir("versions-many");
    let old = movie(&root.join("Media/G08_r2.mov"), DemoScene::Aurora, FRAMES);
    let new = root.join("New");
    // an image sequence, first in the walk, uses up the files that are read
    let frames = new.join("A_frames");
    std::fs::create_dir_all(&frames).unwrap();
    for k in 0..=crate::relink::MAX_VERSION_FILES {
        std::fs::File::create(frames.join(format!("frame{k:06}.dpx"))).unwrap();
    }
    let movies = new.join("Movies");
    movie(&movies.join("G08_r3.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, _) = session_with(&[&old]);
    let listed = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy(), "dryRun": true})).unwrap();
    assert_eq!(listed["truncated"], true, "the cut is said: {listed}");
    // a folder that is read whole
    let listed = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": movies.to_string_lossy(), "dryRun": true})).unwrap();
    assert_eq!(listed["truncated"], false, "{listed}");
    assert!(pair(&listed, items[0]).is_some(), "{listed}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Replacing a file changes the sequences that show it and no other: a sequence without the clip is not copied for
/// the undo step.
#[test]
fn a_sequence_without_the_replaced_clip_is_left_as_it_is() {
    let root = tmp_dir("versions-untouched");
    let old = movie(&root.join("Media/G08_r2.mov"), DemoScene::Aurora, FRAMES);
    let new = root.join("New");
    movie(&new.join("G08_r3.mov"), DemoScene::Dunes, FRAMES);
    let (mut s, items, shows) = session_with(&[&old]);
    s.execute("file.newSequence", json!({"name": "other", "audio": 1, "video": 1})).unwrap();
    let other = s.project.sequences().map(|q| q.id).find(|id| *id != shows).expect("the second sequence");
    let shared = |s: &Session, id: ItemId| match &s.project.item(id).unwrap().kind {
        filmcraft_project::ItemKind::Sequence(q) => Arc::clone(q),
        _ => panic!("item {} is not a sequence", id.0),
    };
    let (shows_before, other_before) = (shared(&s, shows), shared(&s, other));
    let done = s.execute("media.replaceFromFolder", json!({"items": ids(&items), "folder": new.to_string_lossy()})).unwrap();
    assert_eq!(done["replaced"].as_array().unwrap().len(), 1, "{done}");
    assert!(!Arc::ptr_eq(&shared(&s, shows), &shows_before), "premise: the sequence with the clip changed (its clips are renamed)");
    assert!(Arc::ptr_eq(&shared(&s, other), &other_before), "the sequence without the clip is the one it was");
    let _ = std::fs::remove_dir_all(&root);
}

/// A still has no rate of its own: its re-render is taken at the Indeterminate Media Timebase, also after the setting
/// has changed.
#[test]
fn a_re_rendered_still_is_replaced_whatever_the_indeterminate_timebase() {
    let root = tmp_dir("versions-still");
    let png = |path: &Path, shade: u8| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(W, H, image::Rgba([shade, 0, 0, 255])).save(path).unwrap();
    };
    let old = root.join("Media/card_r1.png");
    png(&old, 10);
    let new = root.join("New");
    png(&new.join("card_r2.png"), 20);
    let mut s = Session::default();
    s.prefs.media.indeterminate_timebase = "25".into();
    let item = ItemId(s.execute("file.import", json!({"paths": [old.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap());
    let rate = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().info.frame_rate();
    let params = json!({"items": [item.0], "folder": new.to_string_lossy()});
    for (version, setting, expected) in [(2, "25", FrameRate::FPS_25), (3, "24", FrameRate::FPS_24)] {
        png(&new.join(format!("card_r{version}.png")), 10 * version);
        s.prefs.media.indeterminate_timebase = setting.into();
        let done = s.execute("media.replaceFromFolder", params.clone()).unwrap();
        assert_eq!(done["replaced"].as_array().map(Vec::len), Some(1), "{setting}: {done}");
        assert_eq!(rate(&s), expected, "{setting}");
    }
    // Replace Footage links past the failed Clip ID check, and a still takes the setting there too: under another file
    // name, and under the same name from another folder.
    s.prefs.media.indeterminate_timebase = "25".into();
    for (path, shade) in [(new.join("card_r4.png"), 40), (root.join("Again/card_r4.png"), 50)] {
        png(&path, shade);
        s.execute("media.replaceFootage", json!({"item": item.0, "path": path.to_string_lossy()})).unwrap();
        assert!(same_file(&path_of(&s, item), &path));
        assert_eq!(rate(&s), FrameRate::FPS_25, "{}", path.display());
    }
    let _ = std::fs::remove_dir_all(&root);
}
