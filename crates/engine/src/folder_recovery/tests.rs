use super::*;
use filmcraft_project::Project;
use std::{fs, path::PathBuf};

fn fixture(dir: &Path) -> (PathBuf, ItemId) {
    let mut p = Project::new("Feature");
    let bin = p.add_bin("Cuts", None);
    let seq = p.new_sequence("Reel", Default::default(), 1, 1, Some(bin));
    let file = dir.join("feature.fcproj");
    fs::write(&file, filmcraft_format::encode(&p, false)).unwrap();
    let folder = dir.join("modular");
    storage::pack(&file, &folder, filmcraft_format::atomic_write_new).unwrap();
    (folder.join(storage::ROOT), seq)
}
fn open(path: &Path) -> Session {
    let mut s = Session::local_folder_editor();
    s.execute("file.open", json!({"path":path})).unwrap();
    s
}
fn trim(s: &mut Session, id: ItemId, n: i64) {
    s.edit("Change timecode", |p, _| {
        p.sequence_mut(id).unwrap().start_timecode = n;
        Ok(())
    })
    .unwrap();
}
fn history(s: &mut Session) -> Value {
    s.execute("project.recoveryVersions", json!({})).unwrap()["versions"].clone()
}

#[test]
fn restore_is_undoable_keeps_unsaved_work_and_reopens_with_new_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id) = fixture(dir.path());
    let mut s = open(&path);
    trim(&mut s, id, 10);
    s.execute("file.save", json!({})).unwrap();
    trim(&mut s, id, 20);
    let saves = history(&mut s);
    assert_eq!(saves.as_array().unwrap().len(), 2);
    let revision = &saves[1]["revision"];
    assert_eq!(s.execute("project.recoverySequences", json!({"revision":revision})).unwrap()["sequences"], json!([[id, "Reel"]]));
    let args = json!({"revision":revision,"sequence":id});
    let restored = s.execute("project.restoreSequenceCopy", args.clone()).unwrap();
    let copy = ItemId(restored["item"].as_u64().unwrap());
    assert_ne!(copy, id);
    assert_eq!(s.project.root.parent_of(copy), s.project.root.parent_of(id));
    assert_eq!(s.project.item(copy).unwrap().name, "Reel (Recovered)");
    assert_eq!(s.project.sequence(id).unwrap().start_timecode, 20);
    assert_eq!(s.project.sequence(copy).unwrap().start_timecode, 0);
    assert!(open(&path).project.item(copy).is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(copy).is_none());
    assert_eq!(s.project.sequence(id).unwrap().start_timecode, 20);
    s.execute("edit.redo", json!({})).unwrap();
    let mut stale = open(&path);
    s.execute("file.save", json!({})).unwrap();
    assert!(stale.execute("project.restoreSequenceCopy", args).is_err());
    assert!(!stale.is_dirty());
    let reopened = open(&path);
    assert_eq!(reopened.project.sequence(copy).unwrap().start_timecode, 0);
    assert_eq!(reopened.project.sequence(id).unwrap().start_timecode, 20);
    assert!(reopened.project.next_id > reopened.project.max_id());
}

#[test]
fn cleanup_requires_current_preview_and_preserves_the_latest_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id) = fixture(dir.path());
    let mut s = open(&path);
    for frame in 1..=4 {
        trim(&mut s, id, frame);
        s.execute("file.save", json!({})).unwrap();
    }
    let before = history(&mut s);
    let old = s.execute("project.recoveryRetention", json!({})).unwrap();
    let limits = json!({"enabled":true,"max_bin_backups":1,"versions_per_bin":1});
    let args = json!({"previous":old,"policy":limits});
    assert_eq!(s.execute("project.configureRetention", args.clone()).unwrap(), limits);
    assert!(s.execute("project.configureRetention", args).is_err());
    assert_eq!(open(&path).execute("project.recoveryRetention", json!({})).unwrap(), limits);
    let preview = s.execute("project.previewCleanup", json!({})).unwrap();
    assert!(preview["versions"].as_u64().unwrap() > 0);
    let cancelled = crate::Job::new(1, "cleanup".into(), crate::JobKind::Other);
    cancelled.progress.cancel.store(true, Ordering::Release);
    run_cleanup(&cancelled, path.parent().unwrap(), preview["confirmation"].as_str().unwrap());
    assert!(cancelled.progress.finished.load(Ordering::Acquire));
    assert!(matches!(&*cancelled.result.lock().unwrap(), Some(Err(e)) if e == "cancelled"));
    assert!(cancelled.progress.error.lock().unwrap().is_none());
    assert_eq!(history(&mut s), before);
    assert!(s.execute("project.cleanUpBackups", json!({})).is_err());
    trim(&mut s, id, 5);
    s.execute("file.save", json!({})).unwrap();
    let updated = history(&mut s);
    let stale = crate::Job::new(2, "cleanup".into(), crate::JobKind::Other);
    stale.progress.cancel.store(true, Ordering::Release);
    run_cleanup(&stale, path.parent().unwrap(), preview["confirmation"].as_str().unwrap());
    assert!(stale.progress.error.lock().unwrap().is_some());
    assert!(matches!(&*stale.result.lock().unwrap(), Some(Err(e)) if e != "cancelled"));
    assert_eq!(history(&mut s), updated);
    let preview = s.execute("project.previewCleanup", json!({})).unwrap();
    s.execute("project.cleanUpBackups", preview).unwrap();
    let job = s.jobs.last().unwrap();
    let start = std::time::Instant::now();
    while !job.progress.finished.load(Ordering::Acquire) {
        assert!(start.elapsed().as_secs() < 30);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(job.result.lock().unwrap().as_ref().unwrap().is_ok());
    let kept = history(&mut s);
    assert_eq!(kept[0], updated[0]);
    assert!(kept.as_array().unwrap().len() < updated.as_array().unwrap().len());
    assert_eq!(open(&path).project.sequence(id).unwrap().start_timecode, 5);
}

#[test]
fn changed_nested_source_refuses_restore_without_touching_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let (path, id) = fixture(dir.path());
    let mut s = open(&path);
    let source = s
        .edit("Add nested source", |p, _| {
            let source = p.new_sequence("Source", Default::default(), 1, 0, None);
            p.sequence_mut(id).unwrap().merged = Some(filmcraft_project::MergedClip { video: Some(source), ..Default::default() });
            Ok(source)
        })
        .unwrap();
    s.execute("file.save", json!({})).unwrap();
    let rev = history(&mut s)[0]["revision"].clone();
    trim(&mut s, source, 77);
    let before = s.project.clone();
    let args = json!({"revision":rev,"sequence":id});
    assert!(s.execute("project.restoreSequenceCopy", args.clone()).unwrap_err().to_string().contains("unsaved changes"));
    assert_eq!(*s.project, before);
    s.execute("file.save", json!({})).unwrap();
    assert!(s.execute("project.restoreSequenceCopy", args).unwrap_err().to_string().contains("changed or is missing"));
    assert_eq!(*s.project, before);
}
