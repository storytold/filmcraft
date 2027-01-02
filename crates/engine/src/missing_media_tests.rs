//! A project saved while its media is away keeps where the media was: once the drive is back, the
//! project finds it again.

use std::path::{Path, PathBuf};

use filmcraft_media::DemoScene;
use filmcraft_project::{ItemId, MediaRef, Project};
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::{make_movie, session_with};

const CLIPS: [&str; 2] = ["a.mov", "b.mov"];

/// A film with two clips in `film/media`, and its project file copied alone to `copy`, open in a
/// session while `film` is away.
struct Away {
    root: tempfile::TempDir,
    s: Session,
    items: Vec<ItemId>,
}

impl Away {
    fn new() -> Self {
        Self::with(|_| ())
    }

    /// `edit` changes the copied document before it is opened.
    fn with(edit: impl Fn(&mut Value)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("film").join("media");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.path().join("copy")).unwrap();
        let clips = CLIPS.map(|n| dir.join(n));
        make_movie(&clips[0], DemoScene::OceanSunset, 64, 36, 8);
        make_movie(&clips[1], DemoScene::CityNight, 64, 36, 8);
        let (mut s, items, _) = session_with(&[clips[0].as_path(), clips[1].as_path()]);
        let film = root.path().join("film").join("cut.fcproj");
        s.execute("file.saveAs", json!({"path": film})).unwrap();
        drop(s); // its open files keep a folder from moving on Windows
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&film).unwrap()).unwrap();
        edit(&mut doc);
        std::fs::write(root.path().join("copy").join("cut.fcproj"), serde_json::to_vec(&doc).unwrap()).unwrap();
        let mut away = Self { root, s: Session::default(), items };
        away.unplug();
        away.s.execute("file.open", json!({"path": away.at("copy/cut.fcproj")})).unwrap();
        away
    }

    fn at(&self, path: &str) -> PathBuf {
        path.split('/').fold(self.root.path().to_path_buf(), |p, n| p.join(n))
    }

    fn unplug(&self) {
        std::fs::rename(self.at("film"), self.at("unplugged")).unwrap();
    }

    fn plug_in(&self) {
        std::fs::rename(self.at("unplugged"), self.at("film")).unwrap();
    }

    fn run(&mut self, command: &str, params: Value) -> Value {
        self.s.execute(command, params).unwrap_or_else(|e| panic!("{command}: {e}"))
    }

    fn change(&mut self) {
        self.run("file.newBin", json!({"name": "x"}));
    }

    /// The last known place `file` keeps for clip `i`.
    fn kept(&self, file: &Path, i: usize) -> Option<String> {
        decoded(file).saved_media_paths.get(&self.items[i]).and_then(|s| s.media.clone())
    }

    /// Plug the drive in for a moment: the clips of `file` that a new session finds.
    fn found(&self, file: &Path) -> Vec<bool> {
        self.plug_in();
        let mut s = Session::default();
        s.execute("file.open", json!({"path": file})).unwrap();
        let found = s.project.items.values().filter_map(|i| i.as_media()).map(|m| Path::new(path_of(&m.media)).is_file()).collect();
        drop(s);
        self.unplug();
        found
    }
}

fn decoded(file: &Path) -> Project {
    filmcraft_format::decode(&std::fs::read(file).unwrap()).unwrap().project
}

fn path_of(m: &MediaRef) -> &str {
    let MediaRef::File { path } = m else { panic!("not a file") };
    path
}

#[test]
fn saving_while_the_media_is_away_keeps_where_it_was() {
    let mut a = Away::new();
    let (copy, third) = (a.at("copy/cut.fcproj"), a.at("third/deep/cut.fcproj"));
    std::fs::create_dir_all(third.parent().unwrap()).unwrap();
    let was = a.at("film/media/a.mov").to_string_lossy().into_owned();
    // saved again and again, in the same session and in others
    for _ in 0..2 {
        a.change();
        a.run("file.save", json!({}));
        a.run("file.save", json!({}));
        assert_eq!(a.kept(&copy, 0).as_deref(), Some(was.as_str()));
        a.s = Session::default();
        a.run("file.open", json!({"path": copy}));
    }
    assert_eq!(a.found(&copy), [true, true]);
    // in a third folder, and from there again
    a.run("file.saveAs", json!({"path": third}));
    a.s = Session::default();
    a.run("file.open", json!({"path": third}));
    a.change();
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&third, 0).as_deref(), Some(was.as_str()));
    assert_eq!(a.found(&third), [true, true]);
}

#[test]
fn every_document_written_while_the_media_is_away_keeps_where_it_was() {
    let mut a = Away::new();
    let data = a.at("data");
    a.s.start_autosave(crate::autosave::AutosaveConfig::new(&data)).unwrap();
    a.change();
    let ids: Vec<u64> = a.items.iter().map(|i| i.0).collect();
    let mut files = vec![PathBuf::from(a.run("file.autoSaveNow", json!({}))["path"].as_str().unwrap())];
    for (command, params) in
        [("file.saveCopy", json!({})), ("file.saveAsTemplate", json!({"name": "T"})), ("file.exportSelectionProject", json!({"items": ids}))]
    {
        let file = a.at("copy").join(format!("{command}.fcproj"));
        let mut params = params;
        params["path"] = json!(file);
        a.run(command, params);
        files.push(file);
    }
    // (Project Manager copies the media itself: it fails, and writes no project, while one is away)
    for f in files {
        assert_eq!(a.found(&f), [true, true], "{}", f.display());
    }
    // the recovery journal, after a crash
    a.s.persistence.take().unwrap().simulate_crash();
    let mut b = Session::default();
    b.start_autosave(crate::autosave::AutosaveConfig::new(&data)).unwrap();
    b.execute("file.recover", json!({})).unwrap();
    b.execute("file.save", json!({})).unwrap();
    b.shutdown();
    assert_eq!(a.found(&a.at("copy/cut.fcproj")), [true, true]);
}

/// Linking one clip writes its new place only; undo brings the old one back.
#[test]
fn a_linked_clip_is_saved_where_it_was_linked_and_undo_goes_back() {
    let mut a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let was = [0, 1].map(|i| a.at("film/media").join(CLIPS[i]).to_string_lossy().into_owned());
    let other = a.at("other/a.mov");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::copy(a.at("unplugged/media/a.mov"), &other).unwrap();
    let id = a.items[0].0;
    a.run("media.relink", json!({"item": id, "path": other, "relinkOthers": false}));
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_deref(), other.to_str());
    assert_eq!(a.kept(&copy, 1).as_ref(), Some(&was[1]));
    // the linked file goes missing in turn: its own place is kept, not the one before it
    std::fs::remove_file(&other).unwrap();
    a.change();
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_deref(), other.to_str());
    a.run("edit.undo", json!({}));
    a.run("edit.undo", json!({}));
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_ref(), Some(&was[0]));
    // deleted and brought back
    let sequence = a.s.state.active_sequence.unwrap().0;
    a.run("project.delete", json!({"items": [sequence, id]}));
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0), None);
    a.run("edit.undo", json!({}));
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_ref(), Some(&was[0]));
    assert_eq!(a.found(&copy), [true, true]);
}

/// The drive comes back while the project is open, or the media is copied beside the project: a
/// save then stores each file where it is.
#[test]
fn a_save_after_the_media_came_back_stores_where_it_is() {
    let mut a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let was = a.at("film/media/b.mov").to_string_lossy().into_owned();
    std::fs::create_dir_all(a.at("copy/media")).unwrap();
    let beside = a.at("copy/media/a.mov");
    std::fs::copy(a.at("unplugged/media/a.mov"), &beside).unwrap();
    a.plug_in();
    a.change();
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_deref(), beside.to_str(), "found beside the project");
    assert_eq!(a.kept(&copy, 1), Some(was));
    a.unplug();
    assert_eq!(a.found(&copy), [true, true]);
}

/// A clip imported from a project whose media is away.
#[test]
fn a_project_imported_while_its_media_is_away_keeps_where_it_was() {
    let mut a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let target = a.at("target.fcproj");
    a.s = Session::default();
    a.run("file.import", json!({"paths": [copy]}));
    a.run("file.saveAs", json!({"path": target}));
    assert_eq!(a.found(&target), [true, true]);
}

/// The imported project may not look on another computer, and its word is not taken for it here.
#[test]
fn an_import_does_not_bring_a_place_its_project_may_not_look_at() {
    let share = r"\\192.0.2.1\share\a.mov";
    let mut a = Away::with(|doc| {
        let saved = doc["project"]["saved_media_paths"].as_object_mut().unwrap();
        saved.values_mut().next().unwrap()["media"] = json!(share);
    });
    let copy = a.at("copy/cut.fcproj");
    let target = a.at("target.fcproj");
    a.s = Session::default();
    a.run("file.import", json!({"paths": [copy]}));
    a.run("file.saveAs", json!({"path": target}));
    let kept: Vec<_> = decoded(&target).saved_media_paths.into_values().filter_map(|s| s.media).collect();
    assert!(!kept.iter().any(|k| k.contains("192.0.2.1")), "{kept:?}");
    assert!(kept.iter().any(|k| Path::new(k) == a.at("film/media/b.mov")), "{kept:?}");
}

/// Two projects copied from a share, one imported into the other: both know the place already.
#[test]
fn an_import_does_not_cost_a_place_on_a_share_both_projects_have() {
    let share = r"\\192.0.2.1\films\media\a.mov";
    let mut a = Away::with(|doc| {
        for saved in doc["project"]["saved_media_paths"].as_object_mut().unwrap().values_mut() {
            saved["media"] = json!(share);
        }
    });
    let (copy, other) = (a.at("copy/cut.fcproj"), a.at("copy/other.fcproj"));
    std::fs::copy(&copy, &other).unwrap();
    a.run("file.import", json!({"paths": [other]}));
    a.run("file.save", json!({}));
    let kept: Vec<_> = decoded(&copy).saved_media_paths.into_values().map(|s| s.media).collect();
    assert_eq!(kept, vec![Some(share.to_string()); 2 * CLIPS.len()]);
}

/// Another system's path is written back letter by letter, whatever it would name here. A document
/// without absolute paths gets the ones it always got.
#[test]
fn paths_of_another_system_and_of_older_projects_survive() {
    let foreign = if cfg!(windows) { "/Volumes/CARD 1/a.mov" } else { r"D:\CARD 1\a.mov" };
    let share = r"\\nas\film\b.mov";
    let entries = |doc: &mut Value, f: &dyn Fn(usize) -> Option<&'static str>| {
        let saved = doc["project"]["saved_media_paths"].as_object_mut().unwrap();
        assert_eq!(saved.len(), 2);
        for (i, entry) in saved.values_mut().enumerate() {
            match f(i) {
                Some(path) => entry["media"] = json!(path),
                None => *entry = json!({}),
            }
        }
    };
    let mut a = Away::with(|doc| entries(doc, &|i| Some([foreign, share][i])));
    let copy = a.at("copy/cut.fcproj");
    for _ in 0..2 {
        a.change();
        a.run("file.save", json!({}));
        assert_eq!([a.kept(&copy, 0).as_deref(), a.kept(&copy, 1).as_deref()], [Some(foreign), Some(share)]);
        a.s = Session::default();
        a.run("file.open", json!({"path": copy}));
    }

    let mut a = Away::with(|doc| entries(doc, &|_| None));
    a.change();
    a.run("file.save", json!({}));
    let copy = a.at("copy/cut.fcproj");
    assert_eq!(a.kept(&copy, 0).as_deref(), a.at("copy/media/a.mov").to_str());
}

/// A project from another system or an older version that stores a plain `/…` path, and no other:
/// on Windows it reads as one on this drive.
#[test]
fn a_rooted_path_survives() {
    let rooted = "/no such folder/CARD 1/a.mov";
    let mut a = Away::with(|doc| {
        doc["project"].as_object_mut().unwrap().remove("saved_media_paths");
        for item in doc["project"]["items"].as_object_mut().unwrap().values_mut() {
            if let Some(path) = item.pointer_mut("/kind/Media/media/File/path").filter(|p| p.as_str().is_some_and(|p| p.ends_with("a.mov"))) {
                *path = json!(rooted);
            }
        }
    });
    let copy = a.at("copy/cut.fcproj");
    for _ in 0..2 {
        a.change();
        a.run("file.save", json!({}));
        assert_eq!(a.kept(&copy, 0).as_deref(), Some(rooted));
        a.s = Session::default();
        a.run("file.open", json!({"path": copy}));
    }
}

/// The same path from an AAF, whose import also writes the sound embedded in it.
#[test]
fn a_rooted_path_of_an_aaf_survives() {
    let rooted = "/no such folder/CARD 1/a.mov";
    let mut a = Away::new();
    let mut p = (*a.s.project).clone();
    p.item_mut(a.items[0]).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: rooted.into() };
    let seq = p.sequences().next().unwrap().id;
    let (aaf, saved) = (a.at("copy/cut.aaf"), a.at("copy/from aaf.fcproj"));
    std::fs::write(&aaf, filmcraft_interchange::aaf::export(&p, seq, &Default::default()).unwrap().0).unwrap();
    a.s = Session::default();
    a.run("file.import", json!({"paths": [aaf]}));
    a.run("file.saveAs", json!({"path": saved}));
    let kept: Vec<_> = decoded(&saved).saved_media_paths.into_values().filter_map(|s| s.media).collect();
    assert!(kept.iter().any(|k| k == rooted), "{kept:?}");
}

/// The file linked, or imported, is at the very path the project looked for it at: its place from
/// then on, also once it is gone.
#[test]
fn a_file_linked_where_the_project_looked_for_it_replaces_the_old_place() {
    // imported in another spelling of the path too
    for (command, given) in [("media.relink", "media/a.mov"), ("file.import", "media/a.mov"), ("file.import", "media/./a.mov")] {
        let mut a = Away::new();
        let copy = a.at("copy/cut.fcproj");
        let beside = a.at("copy/media/a.mov");
        std::fs::create_dir_all(beside.parent().unwrap()).unwrap();
        std::fs::copy(a.at("unplugged/media/a.mov"), &beside).unwrap();
        let named = format!("{}/{given}", a.at("copy").display());
        let params = if command == "file.import" { json!({"paths": [named]}) } else { json!({"item": a.items[0].0, "path": named, "relinkOthers": false}) };
        a.run(command, params);
        a.s.media.clear(); // closes the file
        std::fs::remove_file(&beside).unwrap();
        a.change();
        a.run("file.save", json!({}));
        let kept = a.kept(&copy, 0).unwrap();
        assert_eq!(std::path::absolute(kept).unwrap(), beside, "{command} {given}");
        assert_eq!(a.kept(&copy, 1).as_deref(), a.at("film/media/b.mov").to_str(), "{command} {given}");
    }
}

/// A project folder writes only what changed: also there a file that came back is saved where it is,
/// and one still away where it was.
#[test]
fn a_project_folder_saves_the_place_of_a_file_that_came_back() {
    use filmcraft_format::project_folder::{FolderSnapshot, ROOT, pack};
    let mut a = Away::new();
    let manifest = a.at("copy/folder").join(ROOT);
    pack(&a.at("copy/cut.fcproj"), &a.at("copy/folder"), filmcraft_format::atomic_write_new).unwrap();
    a.s = Session::local_folder_editor();
    a.run("file.open", json!({"path": manifest}));
    let back = PathBuf::from(path_of(&a.s.project.item(a.items[0]).unwrap().as_media().unwrap().media));
    std::fs::create_dir_all(back.parent().unwrap()).unwrap();
    std::fs::copy(a.at("unplugged/media/a.mov"), &back).unwrap();
    a.change();
    a.run("file.save", json!({}));
    let saved = FolderSnapshot::open(&manifest).unwrap().1.project.saved_media_paths;
    let places = [0, 1].map(|i| saved[&a.items[i]].media.clone().unwrap());
    assert_eq!(places.map(PathBuf::from), [back, a.at("film/media/b.mov")]);
    // and a save without a change writes nothing
    assert_eq!(a.run("file.save", json!({}))["bytes"], 0);
}

/// Undoing that link brings the old place back, and redoing it ends it again.
#[test]
fn undo_and_redo_of_a_link_switch_between_the_places() {
    let mut a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let (was, beside) = (a.at("film/media/a.mov"), a.at("copy/media/a.mov"));
    std::fs::create_dir_all(beside.parent().unwrap()).unwrap();
    std::fs::copy(a.at("unplugged/media/a.mov"), &beside).unwrap();
    a.run("media.relink", json!({"item": a.items[0].0, "path": beside, "relinkOthers": false}));
    a.s.media.clear(); // closes the file
    std::fs::remove_file(&beside).unwrap();
    for (command, place) in [("edit.undo", &was), ("edit.redo", &beside), ("edit.undo", &was)] {
        a.run(command, json!({}));
        a.run("file.save", json!({}));
        assert_eq!(a.kept(&copy, 0).as_deref(), place.to_str(), "{command}");
    }
}

/// An imported project looks for its clip at the path of one that was always there: the clip here
/// doesn't get the other project's place.
#[test]
fn an_import_does_not_give_its_place_to_a_clip_with_the_same_path() {
    for with_saved in [true, false] {
        let mut a = Away::new();
        let (copy, own) = (a.at("copy/cut.fcproj"), a.at("copy/own.fcproj"));
        let here = [0, 1].map(|i| a.at("copy/media").join(CLIPS[i]).to_string_lossy().into_owned());
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&copy).unwrap()).unwrap();
        for (i, id) in a.items.iter().enumerate() {
            let saved = &mut doc["project"]["saved_media_paths"][id.0.to_string()];
            assert!(saved["media"].is_string());
            *saved = if with_saved { json!({"media": here[i]}) } else { json!({}) };
        }
        std::fs::write(&own, serde_json::to_vec(&doc).unwrap()).unwrap();
        a.s = Session::default();
        a.run("file.open", json!({"path": own}));
        a.run("file.import", json!({"paths": [copy]}));
        a.run("file.save", json!({}));
        assert_eq!([0, 1].map(|i| a.kept(&own, i)), here.map(Some));
    }
}

/// A deleted clip, or one linked elsewhere, has no say in the place of an imported clip.
#[test]
fn a_clip_that_is_gone_does_not_cost_an_import_its_place() {
    let mut a = Away::new();
    let (copy, other) = (a.at("copy/cut.fcproj"), a.at("copy/other.fcproj"));
    let place = |i: usize| a.at("elsewhere").join(CLIPS[i]).to_string_lossy().into_owned();
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&copy).unwrap()).unwrap();
    for (i, id) in a.items.iter().enumerate() {
        doc["project"]["saved_media_paths"][id.0.to_string()]["media"] = json!(place(i));
    }
    std::fs::write(&other, serde_json::to_vec(&doc).unwrap()).unwrap();
    let places = [0, 1].map(place);
    let ids = [a.items[0].0, a.items[1].0];
    a.run("media.relink", json!({"item": ids[0], "path": a.at("unplugged/media/a.mov"), "force": true, "relinkOthers": false}));
    // with the sequence: a clip still in use is only made offline
    let sequences: Vec<u64> = a.s.project.sequences().map(|i| i.id.0).collect();
    a.run("project.delete", json!({"items": sequences}));
    a.run("project.delete", json!({"items": [ids[1]]}));
    assert!(a.s.project.item(a.items[1]).is_none());
    a.run("file.import", json!({"paths": [other]}));
    a.run("file.save", json!({}));
    let kept: Vec<_> = decoded(&copy).saved_media_paths.into_values().filter_map(|s| s.media).collect();
    assert!(places.iter().all(|p| kept.contains(p)), "{kept:?}");
}

/// The same between two clips of one project: one of them was last known at that very path.
#[test]
fn two_clips_of_one_project_that_disagree_keep_no_place() {
    let a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let here = a.at("copy/media/a.mov").to_string_lossy().into_owned();
    let mut p = decoded(&copy);
    p.item_mut(a.items[1]).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: "media/a.mov".into() };
    p.saved_media_paths.get_mut(&a.items[1]).unwrap().media = Some(here.clone());
    crate::doc_path::absolutize(&mut p, copy.to_str(), crate::doc_path::FindMedia::RelativeFirst);
    assert_eq!(p.missing_media.into_iter().collect::<Vec<_>>(), [(here, None)]);
}

/// The same for a clip whose file was there when its project was opened, and went away since.
#[test]
fn an_import_does_not_give_its_place_to_a_clip_whose_file_left_later() {
    let mut a = Away::new();
    let (copy, own) = (a.at("copy/cut.fcproj"), a.at("copy/own.fcproj"));
    std::fs::copy(&copy, &own).unwrap();
    a.s = Session::default();
    let here = [0, 1].map(|i| a.at("copy/media").join(CLIPS[i]));
    std::fs::create_dir_all(a.at("copy/media")).unwrap();
    for (clip, to) in CLIPS.iter().zip(&here) {
        std::fs::copy(a.at("unplugged/media").join(clip), to).unwrap();
    }
    a.run("file.open", json!({"path": own}));
    a.s.media.clear(); // closes the files
    for file in &here {
        std::fs::remove_file(file).unwrap();
    }
    a.run("file.import", json!({"paths": [copy]}));
    a.run("file.save", json!({}));
    assert_eq!([0, 1].map(|i| a.kept(&own, i)), here.map(|h| h.to_str().map(str::to_string)));
}

/// An imported project finds the file at the path this one missed it at: its place from then on.
#[test]
fn a_file_an_import_finds_replaces_the_old_place() {
    let mut a = Away::new();
    let (copy, other) = (a.at("copy/cut.fcproj"), a.at("copy/other.fcproj"));
    std::fs::copy(&copy, &other).unwrap();
    let beside = a.at("copy/media/a.mov");
    std::fs::create_dir_all(beside.parent().unwrap()).unwrap();
    std::fs::copy(a.at("unplugged/media/a.mov"), &beside).unwrap();
    a.run("file.import", json!({"paths": [other]}));
    a.s.media.clear(); // closes the file
    std::fs::remove_file(&beside).unwrap();
    a.run("file.save", json!({}));
    assert_eq!(a.kept(&copy, 0).as_deref(), beside.to_str());
    assert_eq!(a.kept(&copy, 1).as_deref(), a.at("film/media/b.mov").to_str());
}

/// A proxy attached at the path the project looked for the old one at.
#[test]
fn a_proxy_attached_where_the_project_looked_for_it_replaces_the_old_place() {
    let old = "/no such folder/a.proxy.mov";
    let mut a = Away::with(|doc| {
        for item in doc["project"]["items"].as_object_mut().unwrap().values_mut() {
            if let Some(media) = item.pointer_mut("/kind/Media").filter(|m| m["media"]["File"]["path"].as_str().is_some_and(|p| p.ends_with("a.mov"))) {
                media["proxy"] = json!({"File": {"path": "a.proxy.mov"}});
            }
        }
        for saved in doc["project"]["saved_media_paths"].as_object_mut().unwrap().values_mut() {
            if saved["media"].as_str().is_some_and(|p| p.ends_with("a.mov")) {
                saved["proxy"] = json!(old);
            }
        }
    });
    let (copy, proxy) = (a.at("copy/cut.fcproj"), a.at("copy/a.proxy.mov"));
    let kept = |a: &Away| decoded(&copy).saved_media_paths[&a.items[0]].proxy.clone();
    a.change();
    a.run("file.save", json!({}));
    assert_eq!(kept(&a).as_deref(), Some(old));
    // attached by force while it isn't there: nothing was found
    let attach = json!({"item": a.items[0].0, "path": proxy, "force": true});
    a.run("media.attachProxies", attach.clone());
    a.run("file.save", json!({}));
    assert_eq!(kept(&a).as_deref(), Some(old));
    std::fs::copy(a.at("unplugged/media/a.mov"), &proxy).unwrap();
    a.run("media.attachProxies", attach);
    a.s.media.clear(); // closes the file
    std::fs::remove_file(&proxy).unwrap();
    a.run("file.save", json!({}));
    assert_eq!(kept(&a).as_deref(), proxy.to_str());
}

/// An unsaved project has no document for its paths: its recovery journal keeps the places too.
#[test]
fn an_unsaved_project_recovers_where_its_media_was() {
    let mut a = Away::new();
    let (data, saved) = (a.at("data"), a.at("copy/recovered.fcproj"));
    a.s = Session::default();
    a.s.start_autosave(crate::autosave::AutosaveConfig::new(&data)).unwrap();
    a.run("file.newProjectFromTemplate", json!({"template": a.at("copy/cut.fcproj")}));
    a.change();
    a.s.sync_persistence();
    assert!(a.s.path.is_none());
    a.s.persistence.take().unwrap().simulate_crash();
    a.s = Session::default();
    a.s.start_autosave(crate::autosave::AutosaveConfig::new(&data)).unwrap();
    a.run("file.recover", json!({}));
    a.run("file.saveAs", json!({"path": saved}));
    a.s.shutdown();
    assert_eq!(a.found(&saved), [true, true]);
}

/// A path the document may not name (another computer's share) isn't even looked at, though the
/// place saved beside it is: that would contact the computer.
#[test]
fn a_refused_path_is_not_looked_at() {
    let a = Away::new();
    let copy = a.at("copy/cut.fcproj");
    let mut p = decoded(&copy);
    let share = r"\\192.0.2.1\share\a.mov";
    p.item_mut(a.items[0]).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: share.into() };
    let was = a.kept(&copy, 0).unwrap();
    let asked = std::cell::RefCell::new(Vec::new());
    crate::doc_path::absolutize_with(&mut p, copy.to_str(), crate::doc_path::FindMedia::RelativeFirst, |file| {
        asked.borrow_mut().push(file.to_string());
        false
    });
    let asked = asked.into_inner();
    assert!(asked.contains(&was) && !asked.iter().any(|f| f.contains("192.0.2.1")), "{asked:?}");
    assert_eq!(p.missing_media[share], Some(was));
}

/// A file on a share named in another spelling is not the clip there that the project may not open.
#[test]
fn another_spelling_of_a_refused_path_is_not_found() {
    let mut p = Project::new("t");
    let refused = r"\\192.0.2.1\films\a.mov";
    p.note_missing_media(refused.into(), Some("/one/a.mov".into()));
    crate::doc_path::note_found(&mut p, r"\\192.0.2.1\films\.\a.mov");
    assert!(p.missing_media.contains_key(refused));
    crate::doc_path::note_found(&mut p, refused);
    assert!(p.missing_media.is_empty());
}

/// Two documents that disagree about one path: neither place is given to the other's clip.
#[test]
fn a_path_two_documents_disagree_about_keeps_no_place() {
    let mut p = Project::new("t");
    for last in ["/one/a.mov", "/two/a.mov", "/one/a.mov"] {
        p.note_missing_media("/copy/a.mov".into(), Some(last.into()));
    }
    assert_eq!(p.missing_media["/copy/a.mov"], None);
}
