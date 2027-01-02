//! No save puts a project that can't be opened in the place of one that can, and none of it is
//! lost for that.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_project::{Param, ParamValue};
use serde_json::json;

use crate::{Session, autosave};

const WHERE: &str = "Motion, Scale holds a value that a project file can't hold";

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// A value JSON can't hold, as a command that doesn't check its own would leave it.
fn damage(s: &mut Session) {
    let seq = s.state.active_sequence.unwrap();
    let clip = Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks.iter_mut().flat_map(|t| &mut t.items).next().unwrap();
    let motion = clip.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
    motion.params.insert("scale".into(), Param::new(ParamValue::Float(f64::INFINITY)));
    s.revision += 1;
}

fn repair(s: &mut Session) {
    let seq = s.state.active_sequence.unwrap();
    let clip = Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().video_tracks.iter_mut().flat_map(|t| &mut t.items).next().unwrap();
    let motion = clip.effects.iter_mut().find(|e| e.effect == "motion").unwrap();
    motion.params.insert("scale".into(), Param::new(ParamValue::Float(100.0)));
    s.revision += 1;
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn opens(file: &Path) -> bool {
    filmcraft_format::decode(&std::fs::read(file).unwrap()).is_ok()
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn start(s: &mut Session, data: &Path) {
    let mut cfg = autosave::AutosaveConfig::new(data);
    // only when a test asks
    cfg.journal_debounce = std::time::Duration::from_secs(3600);
    s.start_autosave(cfg).unwrap();
}

#[test]
fn a_save_keeps_the_older_file_and_says_what_is_wrong() {
    let dir = tempfile::tempdir().unwrap();
    let (path, other) = (dir.path().join("Film.fcproj"), dir.path().join("Other.fcproj"));
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": text(&path)})).unwrap();
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&other, &good).unwrap();
    let name = s.project.name.clone();
    damage(&mut s);
    let sequence = s.state.active_sequence.unwrap().0;

    for (command, params) in [
        ("file.save", json!({})),
        ("file.saveAs", json!({"path": text(&other)})),
        ("file.saveCopy", json!({"path": text(&other)})),
        ("file.saveAsTemplate", json!({"path": text(&other)})),
        ("file.exportSelectionProject", json!({"path": text(&other), "items": [sequence]})),
    ] {
        let e = s.execute(command, params).unwrap_err().to_string();
        assert!(e.contains(WHERE), "{command}: {e}");
        assert_eq!((std::fs::read(&path).unwrap() == good, std::fs::read(&other).unwrap() == good), (true, true), "{command}");
        assert!(s.is_dirty(), "{command}: the change still counts as unsaved");
        assert_eq!((s.path.as_deref(), &s.project.name), (Some(text(&path).as_str()), &name), "{command}");
    }
    assert_eq!(files(dir.path()).iter().filter(|f| f.is_file()).count(), 2, "nothing else is written: {:?}", files(dir.path()));

    repair(&mut s);
    s.execute("file.save", json!({})).unwrap();
    assert!(opens(&path) && !s.is_dirty());
}

/// Auto-save and the recovery snapshot keep the copies that open, and the project as it is beside
/// them; the person is told once.
#[test]
fn automatic_copies_keep_the_good_ones_and_the_broken_project_beside_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Film.fcproj");
    let mut s = demo();
    start(&mut s, &dir.path().join("data"));
    s.execute("file.saveAs", json!({"path": text(&path)})).unwrap();
    s.execute("sequence.rename", json!({"name": "Cut 2"})).ok();
    s.revision += 1; // unsaved
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap();
    s.execute("file.autoSaveNow", json!({})).unwrap();
    let snapshot = s.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj");
    let auto = filmcraft_format::autosave::auto_save_dir(&path);
    let (kept, versions) = (std::fs::read(&snapshot).unwrap(), files(&auto));
    assert_eq!(versions.len(), 1);
    s.poll_persistence();
    s.events.clear();

    let beside = auto.join(format!("Film (cannot be opened {}).fcproj", s.persistence.as_ref().unwrap().session_id()));
    for _ in 0..3 {
        damage(&mut s);
        s.sync_persistence();
        assert!(s.persistence.as_ref().unwrap().flush().unwrap_err().contains(WHERE));
        assert!(s.execute("file.autoSaveNow", json!({})).unwrap_err().to_string().contains(WHERE));
        s.poll_persistence();
        assert!(std::fs::read(&snapshot).unwrap() == kept, "the last snapshot that opens stays");
        let mut all = versions.clone();
        all.push(beside.clone());
        all.sort();
        assert_eq!(files(&auto), all);
        assert!(std::fs::read(&beside).unwrap() == filmcraft_format::encode_checked(&stored(&s, &beside), None, false).unwrap_err().bytes);
    }
    let told = s.events.iter().filter(|e| matches!(e, crate::Event::Toast { message, error: true } if message.contains(WHERE))).count();
    assert_eq!(told, 1, "{:?}", s.events);
    let listed = s.execute("file.listAutoSaves", json!({})).unwrap();
    assert!(!listed.to_string().contains("cannot be opened"), "{listed}");

    // put right, copies are made again, and what goes wrong after that is told again
    repair(&mut s);
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap();
    assert!(opens(&snapshot));
    damage(&mut s);
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap_err();
    s.events.clear();
    s.poll_persistence();
    assert_eq!(s.events.iter().filter(|e| matches!(e, crate::Event::Toast { error: true, .. })).count(), 1);
    s.shutdown();
    assert!(opens(&snapshot), "it is offered at the next start");
}

/// The project beside the auto-saves finds its media from there, whether the recovery snapshot or an auto-save was due.
/// Auto Save leaves the project's own file alone too when it saves that as well.
#[test]
fn the_broken_project_is_kept_with_paths_from_its_own_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (path, sound) = (dir.path().join("Film.fcproj"), dir.path().join("take.wav"));
    std::fs::write(&sound, filmcraft_media::wav::write_wav16(&[0.0; 4800], 1, 48_000)).unwrap();
    let mut s = demo();
    start(&mut s, &dir.path().join("data"));
    s.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
    s.execute("file.import", json!({"paths": [text(&sound)]})).unwrap();
    s.execute("file.saveAs", json!({"path": text(&path)})).unwrap();
    let good = std::fs::read(&path).unwrap();
    damage(&mut s);
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap_err();
    let [beside] = files(&filmcraft_format::autosave::auto_save_dir(&path)).try_into().unwrap();
    let kept = std::fs::read(&beside).unwrap();
    assert!(kept.windows(11).any(|w| w == b"../take.wav"), "the premise: the sound is beside the project");
    assert!(kept == filmcraft_format::encode(&stored(&s, &beside), false));

    s.execute("file.autoSaveNow", json!({})).unwrap_err();
    assert!(std::fs::read(&path).unwrap() == good);
    repair(&mut s);
    s.sync_persistence();
    s.execute("file.autoSaveNow", json!({})).unwrap();
    assert!(std::fs::read(&path).unwrap() != good && opens(&path), "the premise: it is saved too");
}

fn stored(s: &Session, to: &Path) -> filmcraft_project::Project {
    crate::doc_path::project_for_document(&s.project, to.to_str(), |p| s.media.follow(p)).into_owned()
}

/// A project no copy of which would open isn't replaced by another without `force`.
#[test]
fn an_unsaved_project_that_would_not_open_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Film.fcproj");
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": text(&path)})).unwrap();
    damage(&mut s);
    let project = s.project.clone();
    let e = s.execute("file.newProject", json!({})).unwrap_err().to_string();
    assert!(e.contains(WHERE) && e.contains("discard") && !e.contains("save the project first"), "{e}");
    assert!(Arc::ptr_eq(&s.project, &project));
    assert!(files(&filmcraft_format::autosave::auto_save_dir(&path)).iter().any(|f| text(f).contains("Film (cannot be opened ")));
    s.execute("file.newProject", json!({"force": true})).unwrap();
}

/// Every project of ours is saved as before, and by the check on other threads too.
#[test]
fn the_demo_project_is_saved_as_before() {
    let s = demo();
    assert!(filmcraft_format::encode_checked(&s.project, None, false).unwrap() == filmcraft_format::encode(&s.project, false));
}

/// Project Manager's copy of the project says so too, instead of a finished job.
#[test]
fn a_collected_project_opens_or_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = demo();
    damage(&mut s);
    let sequence = s.state.active_sequence.unwrap().0;
    let to = dir.path().join("Collected");
    s.execute("file.projectManager", json!({"destination": text(&to), "sequences": [sequence], "wait": true})).unwrap();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    assert!(jobs[0]["result"]["error"].as_str().is_some_and(|e| e.contains(WHERE)), "{jobs}");
    let mut dirs = vec![to];
    while let Some(d) = dirs.pop() {
        for f in files(&d) {
            assert!(f.extension().is_none_or(|e| e != "fcproj"), "{}", f.display());
            dirs.extend(f.is_dir().then_some(f));
        }
    }
}

/// The file with the broken project, repaired on disk while FilmCraft still has the project open,
/// stays as it is: when more is edited, and when it is opened and the unsaved changes discarded.
#[test]
fn a_repair_is_not_written_over_by_the_project_it_repairs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Film.fcproj");
    let mut s = demo();
    start(&mut s, &dir.path().join("data"));
    s.execute("file.saveAs", json!({"path": text(&path)})).unwrap();
    let good = std::fs::read(&path).unwrap();
    damage(&mut s);
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap_err();
    let auto = filmcraft_format::autosave::auto_save_dir(&path);
    let [repaired] = files(&auto).try_into().unwrap();
    std::fs::write(&repaired, &good).unwrap();
    let told = |s: &mut Session| {
        s.poll_persistence();
        let all: Vec<_> = s.events.drain(..).filter_map(|e| if let crate::Event::Toast { message, error: true } = e { Some(message) } else { None }).collect();
        all
    };
    let first = told(&mut s);
    assert!(first.len() == 1 && first[0].contains(&*text(&repaired)), "{first:?}");

    s.execute("project.setNotes", json!({"text": "More"})).unwrap();
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap_err();
    assert!(std::fs::read(&repaired).unwrap() == good, "an edit wrote over it");
    let [second] = files(&auto).into_iter().filter(|f| f.is_file() && *f != repaired).collect::<Vec<_>>().try_into().unwrap();
    let now = told(&mut s);
    assert!(now.len() == 1 && now[0].contains(&*text(&second)), "the notice names the file it is in now: {now:?}");
    s.execute("project.setNotes", json!({"text": "More still"})).unwrap();
    s.sync_persistence();
    s.persistence.as_ref().unwrap().flush().unwrap_err();
    assert_eq!(told(&mut s), [""; 0], "the same file is not named again");
    s.execute("file.open", json!({"path": text(&repaired), "force": true})).unwrap();
    assert!(std::fs::read(&repaired).unwrap() == good, "opening it wrote over it");
    let beside = files(&auto).into_iter().filter(|f| f.is_file() && *f != repaired).collect::<Vec<_>>();
    assert_eq!(beside.len(), 1, "{beside:?}");
    assert!(std::fs::read(&beside[0]).unwrap().windows(4).any(|w| w == b"More"), "the newest state is beside it");
}

/// A project folder, its recovery checkpoints included, is held to the same.
#[test]
fn a_project_folder_keeps_the_revision_that_opens() {
    use filmcraft_format::project_folder::{ROOT, pack};
    let dir = tempfile::tempdir().unwrap();
    let (source, folder) = (dir.path().join("edit.fcproj"), dir.path().join("folder"));
    let fixture = include_bytes!("../../format/tests/fixtures/v1-edit.fcproj");
    std::fs::write(&source, filmcraft_format::encode(&filmcraft_format::decode(fixture).unwrap().project, false)).unwrap();
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let path = folder.join(ROOT);
    let damages: [fn(&mut Session); 2] = [damage, |s| {
        Arc::make_mut(&mut s.project).settings.title_safe.0 = f64::INFINITY;
        s.revision += 1;
    }];
    for (n, damage) in damages.into_iter().enumerate() {
        let mut s = Session::local_folder_editor();
        start(&mut s, &dir.path().join(format!("data {n}")));
        s.execute("file.open", json!({"path": text(&path)})).unwrap();
        s.execute("project.setNotes", json!({"text": "Unsaved"})).unwrap();
        s.sync_persistence();
        s.persistence.as_ref().unwrap().flush().unwrap();
        let session_dir = s.persistence.as_ref().unwrap().session_dir.clone();
        let copies = || files(&session_dir).into_iter().filter(|f| f.is_file()).map(|f| (std::fs::read(&f).ok(), f)).collect::<Vec<_>>();
        let (before, manifest) = (std::fs::read(session_dir.join("session.json")).unwrap(), std::fs::read(&path).unwrap());
        assert!(!copies().is_empty());

        damage(&mut s);
        s.execute("file.save", json!({})).unwrap_err();
        assert!(s.is_dirty());
        assert!(std::fs::read(&path).unwrap() == manifest);
        s.sync_persistence();
        s.persistence.as_ref().unwrap().flush().unwrap_err();
        assert!(std::fs::read(session_dir.join("session.json")).unwrap() == before, "it names the checkpoint that opens");
        let auto = filmcraft_format::autosave::auto_save_dir(&path);
        assert!(files(&auto).iter().any(|f| text(f).contains("(cannot be opened ")), "{:?}", files(&auto));
        s.shutdown();
        Session::local_folder_editor().execute("file.open", json!({"path": text(&path)})).unwrap();

        // what was unsaved before the damage comes back
        let mut t = Session::local_folder_editor();
        start(&mut t, &dir.path().join(format!("data {n}")));
        let id = t.recovery_candidates()[0].id.clone();
        t.execute("file.recover", json!({"id": id})).unwrap();
        assert_eq!(t.project.notes, "Unsaved");
        t.shutdown();
    }
}
