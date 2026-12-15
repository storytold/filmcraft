use super::*;

use filmcraft_project::{BinId, ItemId};
use std::{fs, path::PathBuf};

struct Fixture {
    manifest: PathBuf,
    cuts: BinId,
    selects: BinId,
    cut: ItemId,
    select: ItemId,
}

impl Fixture {
    fn new(dir: &Path) -> Self {
        let mut p = Project::new("Feature");
        let cuts = p.add_bin("Cuts", None);
        let selects = p.add_bin("Selects", Some(cuts));
        let cut = p.new_sequence("Cut", Default::default(), 1, 1, Some(cuts));
        let select = p.new_sequence("Select", Default::default(), 1, 1, Some(selects));
        let standard = dir.join("Feature.fcproj");
        fs::write(&standard, filmcraft_format::encode(&p, false)).unwrap();
        let folder = dir.join("Feature");
        filmcraft_format::project_folder::pack(&standard, &folder, filmcraft_format::atomic_write_new).unwrap();
        Self { manifest: folder.join("project.fcmod"), cuts, selects, cut, select }
    }

    fn open(&self) -> Session {
        let mut s = Session::local_folder_editor();
        s.execute("file.open", json!({"path":self.manifest})).unwrap();
        s
    }

    fn edit_both(&self, s: &mut Session) {
        trim(s, self.cut, 12);
        trim(s, self.select, 24);
        s.edit("Change project setting", |p, _| {
            p.settings.audio_display_samples = !p.settings.audio_display_samples;
            Ok(())
        })
        .unwrap();
    }
}

fn trim(s: &mut Session, id: ItemId, frame: i64) {
    s.edit("Change start timecode", |p, _| {
        p.sequence_mut(id).unwrap().start_timecode = frame;
        Ok(())
    })
    .unwrap();
}

fn frame(p: &Project, id: ItemId) -> i64 {
    p.sequence(id).unwrap().start_timecode
}

fn status(s: &mut Session) -> Value {
    s.execute("project.binStatus", json!({})).unwrap()
}

fn manifest(f: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(&f.manifest).unwrap()).unwrap()
}

fn record(m: &Value, group: &str, id: u64) -> Value {
    m[group].as_array().unwrap().iter().find(|pair| pair[0] == id).unwrap()[1].clone()
}

#[test]
fn saving_selects_publishes_only_its_edits_and_global_save_finishes_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let before = manifest(&f);
    let baseline = s.project.clone();
    f.edit_both(&mut s);
    s.edit("Attach transcript", |p, _| {
        p.transcripts.insert(f.select, Default::default());
        Ok(())
    })
    .unwrap();
    let result = s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    assert!(result["bytes"].as_u64().unwrap() > 0);
    let after = manifest(&f);
    assert_eq!(before["bins"], after["bins"]);
    assert_eq!(record(&before, "items", f.cut.0), record(&after, "items", f.cut.0));
    assert_ne!(record(&before, "items", f.select.0), record(&after, "items", f.select.0));
    let disk = f.open();
    assert_eq!(frame(&disk.project, f.cut), frame(&baseline, f.cut));
    assert_eq!(frame(&disk.project, f.select), frame(&s.project, f.select));
    assert!(disk.project.transcripts.contains_key(&f.select));
    assert_eq!(disk.project.settings, baseline.settings);
    assert_eq!(status(&mut s), json!({"dirtyBins":[f.cuts],"projectSettingsDirty":true,"unfiledItemsDirty":false}));
    assert_eq!(s.execute("project.saveBin", json!({"bin":f.selects})).unwrap()["bytes"], 0);
    assert_eq!(manifest(&f), after);
    s.execute("file.save", json!({})).unwrap();
    assert_eq!(f.open().project, s.project);
    assert!(!s.is_dirty());
}

#[test]
fn parent_save_preserves_nested_edits_and_a_saved_bin_can_be_undone() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    trim(&mut s, f.select, 24);
    trim(&mut s, f.cut, 12);
    s.execute("project.saveBin", json!({"bin":f.cuts})).unwrap();
    assert_eq!(frame(&f.open().project, f.select), 0);
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.selects]));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.cuts, f.selects]));
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.selects]));
}

#[test]
fn discard_strips_a_bin_from_both_history_stacks() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    for (id, frame) in [(f.cut, 1), (f.select, 2), (f.cut, 3), (f.select, 4), (f.cut, 5)] {
        trim(&mut s, id, frame);
    }
    for _ in 0..2 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    let initial = manifest(&f);
    s.execute("project.discardBin", json!({"bin":f.selects})).unwrap();
    assert_eq!(manifest(&f), initial);
    assert_eq!(s.execute("project.discardBin", json!({"bin":f.selects})).unwrap()["discarded"], false);
    for (action, expected) in [("edit.redo", 5), ("edit.undo", 3), ("edit.undo", 1), ("edit.undo", 0), ("edit.redo", 1), ("edit.redo", 3), ("edit.redo", 5)] {
        s.execute(action, json!({})).unwrap();
        assert_eq!(frame(&s.project, f.cut), expected);
        assert_eq!(frame(&s.project, f.select), 0);
        assert_eq!(s.is_dirty(), expected != 0);
    }
}

#[test]
fn unsupported_media_moves_and_stale_writers_leave_both_documents_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let media = s.execute("file.newColorMatte", json!({"color":"#3377bb","width":160,"height":90,"seconds":2.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("project.moveToBin", json!({"items":[media],"bin":f.cuts})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    let first = manifest(&f);
    s.edit("Move between bins", |p, _| {
        p.move_to_bin(&[ItemId(media)], Some(f.selects));
        Ok(())
    })
    .unwrap();
    let moved = s.project.clone();
    for bin in [f.cuts, f.selects] {
        for cmd in ["project.saveBin", "project.discardBin"] {
            assert!(s.execute(cmd, json!({"bin":bin})).unwrap_err().to_string().contains("moved between bins"));
            assert_eq!(s.project, moved);
            assert_eq!(manifest(&f), first);
        }
    }
    s.undo();
    let mut other = f.open();
    trim(&mut other, f.select, 2);
    other.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    trim(&mut s, f.cut, 3);
    let next = manifest(&f);
    for cmd in ["project.saveBin", "project.discardBin"] {
        let error = s.execute(cmd, json!({"bin":f.cuts})).unwrap_err().to_string();
        assert!(error.contains("stale"), "{cmd}: {error}");
        assert_eq!(frame(&s.project, f.cut), 3);
        assert_eq!(manifest(&f), next);
    }
}

#[test]
fn save_and_discard_require_all_referenced_items_to_survive() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    // Selects depends on a new source in Cuts. The merged clip first becomes
    // independently saveable once its source has been published.
    let source = s
        .edit("Make linked source", |p, _| {
            let source = p.new_sequence("Source", Default::default(), 1, 0, Some(f.cuts));
            p.sequence_mut(f.select).unwrap().merged = Some(filmcraft_project::MergedClip { video: Some(source), ..Default::default() });
            Ok(source)
        })
        .unwrap();
    let initial = manifest(&f);
    let working = s.project.clone();
    for (cmd, bin) in [("project.saveBin", f.selects), ("project.discardBin", f.cuts)] {
        assert!(s.execute(cmd, json!({"bin":bin})).unwrap_err().to_string().contains("required project item"));
        assert_eq!(manifest(&f), initial);
        assert_eq!(s.project, working);
    }
    s.execute("project.saveBin", json!({"bin":f.cuts})).unwrap();
    assert!(f.open().project.sequence(f.select).unwrap().merged.is_none());
    s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    assert_eq!(f.open().project.sequence(f.select).unwrap().merged.as_ref().unwrap().video, Some(source));
    assert!(!s.is_dirty());
}

#[test]
fn damaged_record_blocks_bin_decisions_and_standard_projects_disable_them() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    trim(&mut s, f.select, 8);
    let published = manifest(&f);
    let hash = record(&published, "items", f.cut.0);
    fs::write(f.manifest.with_file_name(hash.as_str().unwrap()), b"broken").unwrap();
    for cmd in ["project.saveBin", "project.discardBin"] {
        assert!(s.execute(cmd, json!({"bin":f.selects})).unwrap_err().to_string().contains("damaged"));
        assert_eq!(frame(&s.project, f.select), 8);
        assert_eq!(manifest(&f), published);
    }
    s.execute("file.open", json!({"path":dir.path().join("Feature.fcproj")})).unwrap();
    for cmd in ["project.binStatus", "project.saveBin", "project.discardBin"] {
        assert!(!s.is_enabled(cmd));
    }
}

#[test]
fn bin_discard_failure_keeps_work_then_recovery_keeps_only_the_other_reel() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let profile = dir.path().join("profile");
    let mut cfg = crate::autosave::AutosaveConfig::new(&profile);
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    f.edit_both(&mut s);
    let snapshot = s.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj");
    fs::create_dir(&snapshot).unwrap();
    let undo = s.history.undo.len();
    assert!(s.execute("project.discardBin", json!({"bin":f.selects})).is_err());
    assert_eq!(s.history.undo.len(), undo);
    assert_eq!(frame(&s.project, f.select), 24);
    fs::remove_dir(&snapshot).unwrap();
    s.execute("project.discardBin", json!({"bin":f.selects})).unwrap();
    let per = s.persistence.take().unwrap();
    per.simulate_crash();
    let mut recovered = Session::default();
    recovered.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    recovered.execute("file.recover", json!({})).unwrap();
    assert_eq!(frame(&recovered.project, f.cut), 12);
    assert_eq!(frame(&recovered.project, f.select), 0);
    assert!(recovered.path.is_none());
    recovered.shutdown();
}

#[test]
fn failed_final_discard_preserves_the_recovery_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    s.start_autosave(crate::autosave::AutosaveConfig::new(dir.path().join("profile"))).unwrap();
    trim(&mut s, f.cut, 12);
    s.sync_persistence();
    let worker = s.persistence.as_ref().unwrap();
    assert_eq!(worker.flush().unwrap(), Some(s.revision));
    let pointer = worker.session_dir.join("snapshot.fcproj");
    let before = fs::read(&pointer).unwrap();
    worker.fail_next_pointer_sync();
    let err = s.execute("project.discardBin", json!({"bin":f.cuts})).unwrap_err();
    assert!(err.to_string().contains("injected pointer sync failure"), "{err}");
    assert_eq!(fs::read(&pointer).unwrap(), before);
    assert_eq!(frame(&s.project, f.cut), 12);
    s.execute("project.discardBin", json!({"bin":f.cuts})).unwrap();
    assert!(!pointer.exists());
    s.shutdown();
}

#[test]
fn failed_discard_pointer_sync_republishes_the_original_on_flush() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let profile = dir.path().join("profile");
    let mut s = f.open();
    let mut cfg = crate::autosave::AutosaveConfig::new(&profile);
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    f.edit_both(&mut s);
    s.sync_persistence();
    let worker = s.persistence.as_ref().unwrap();
    assert_eq!(worker.flush().unwrap(), Some(s.revision));
    let pointer = worker.session_dir.join("snapshot.fcproj");
    let before = fs::read(&pointer).unwrap();
    worker.fail_next_pointer_sync();
    let err = s.execute("project.discardBin", json!({"bin":f.selects})).unwrap_err();
    assert!(err.to_string().contains("injected pointer sync failure"), "{err}");
    assert_eq!(fs::read(pointer).unwrap(), before, "crash before the next flush");
    let worker = s.persistence.take().unwrap();
    assert_eq!(worker.flush().unwrap(), Some(s.revision));
    worker.simulate_crash();
    let mut recovered = Session::default();
    recovered.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    recovered.execute("file.recover", json!({})).unwrap();
    assert_eq!(frame(&recovered.project, f.select), 24);
    assert_eq!(frame(&recovered.project, f.cut), 12);
    recovered.shutdown();
}

#[test]
fn discard_preserves_saved_bin_creation_in_history() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    trim(&mut s, f.cut, 12);
    let id = s.edit("Create bin", |p, _| Ok(p.add_bin("Saved", None))).unwrap();
    s.execute("file.save", json!({})).unwrap();
    s.execute("project.renameBin", json!({"bin":id,"name":"Unwanted"})).unwrap();
    s.execute("project.discardBin", json!({"bin":id})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.root.find_bin(id).is_none());
    assert_eq!(frame(&s.project, f.cut), 12);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.project.root.find_bin(id).unwrap().name, "Saved");
    assert!(!s.is_dirty());
}

#[test]
fn discard_nested_bin_preserves_history_before_parent_creation() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    trim(&mut s, f.cut, 12);
    let parent = s.edit("Create parent", |p, _| Ok(p.add_bin("Parent", None))).unwrap();
    let child = s.edit("Create child", |p, _| Ok(p.add_bin("Child", Some(parent)))).unwrap();
    s.execute("file.save", json!({})).unwrap();
    s.execute("project.renameBin", json!({"bin":child,"name":"Unwanted"})).unwrap();
    trim(&mut s, f.cut, 24);
    s.execute("project.discardBin", json!({"bin":child})).unwrap();
    assert_eq!(s.project.root.find_bin(child).unwrap().name, "Child");
    assert_eq!(frame(&s.project, f.cut), 24);
    while !s.history.undo.is_empty() {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(frame(&s.project, f.cut), 0);
    assert!(s.project.root.find_bin(parent).is_none());
    while !s.history.redo.is_empty() {
        s.execute("edit.redo", json!({})).unwrap();
        if let Some(bin) = s.project.root.find_bin(child) {
            assert_eq!(bin.name, "Child");
        }
    }
    assert_eq!(frame(&s.project, f.cut), 24);
    assert_eq!(s.project.root.find_bin(child).unwrap().name, "Child");
}

#[test]
fn discard_rename_after_saved_move_preserves_the_move_in_history() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let root = s.project.root.id;
    s.execute("project.moveToBin", json!({"items":[f.selects],"bin":root})).unwrap();
    assert!(s.execute("project.discardBin", json!({"bin":f.selects})).is_err());
    s.execute("file.save", json!({})).unwrap();
    s.execute("project.renameBin", json!({"bin":f.selects,"name":"Unwanted"})).unwrap();
    s.execute("project.discardBin", json!({"bin":f.selects})).unwrap();
    assert!(!s.is_dirty());
    for (cmd, parent) in [("edit.undo", f.cuts), ("edit.redo", root)] {
        s.execute(cmd, json!({})).unwrap();
        assert_eq!(scope::saved_parent(&s.project, f.selects), Some(parent));
        assert_eq!(s.project.root.find_bin(f.selects).unwrap().name, "Selects");
    }
}

#[test]
fn discard_parent_does_not_remove_a_new_empty_child() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let child = s.edit("Create child", |p, _| Ok(p.add_bin("Child", Some(f.cuts)))).unwrap();
    s.execute("project.renameBin", json!({"bin":child,"name":"Interviews"})).unwrap();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    assert!(s.execute("project.discardBin", json!({"bin":f.cuts})).is_err());
    assert_eq!(s.project, before);
    assert_eq!(s.history.undo.len(), undo);
    s.execute("project.discardBin", json!({"bin":child})).unwrap();
    assert!(s.project.root.find_bin(child).is_none());
    s.execute("project.renameBin", json!({"bin":f.cuts,"name":"Other"})).unwrap();
    s.execute("project.discardBin", json!({"bin":f.cuts})).unwrap();
    assert!(!s.is_dirty());
}

#[test]
fn discard_keeps_refreshed_media_in_the_draft_and_dirty_status() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let wav = dir.path().join("tone.wav");
    fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48000)).unwrap();
    let imported = s.execute("file.import", json!({"paths":[wav]})).unwrap();
    let id = ItemId(imported["items"][0].as_u64().unwrap());
    s.execute("project.moveToBin", json!({"items":[id],"bin":f.cuts})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    drop(s);
    let mut s = f.open();
    let profile = dir.path().join("profile");
    s.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.2; 9600], 2, 48000)).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([id]));
    let record = |p: &Project| p.item(id).unwrap().as_media().unwrap().last_read.clone().unwrap();
    let duration = |p: &Project| p.item(id).unwrap().as_media().unwrap().info.duration;
    let refreshed = duration(&s.project);
    let updated = record(&s.project);
    s.execute("project.renameBin", json!({"bin":f.cuts,"name":"Other"})).unwrap();
    s.execute("project.discardBin", json!({"bin":f.cuts})).unwrap();
    assert_eq!(record(&s.project), updated);
    assert_eq!(duration(&s.project), refreshed);
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.cuts]));
    assert!(s.is_dirty());
    s.persistence.take().unwrap().simulate_crash();
    let mut recovered = Session::default();
    recovered.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    recovered.execute("file.recover", json!({})).unwrap();
    assert_eq!(record(&recovered.project), updated);
    assert_eq!(duration(&recovered.project), refreshed);
    assert_eq!(recovered.project.root.find_bin(f.cuts).unwrap().name, "Cuts");
    recovered.shutdown();
}

#[test]
fn recovery_warning_does_not_claim_a_rejected_bin_save_succeeded() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let mut other = f.open();
    trim(&mut other, f.cut, 7);
    other.execute("file.save", json!({})).unwrap();
    let mut cfg = crate::autosave::AutosaveConfig::new(dir.path().join("profile"));
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    f.edit_both(&mut s);
    let meta = s.persistence.as_ref().unwrap().session_dir.join("session.json");
    if meta.exists() {
        fs::remove_file(&meta).unwrap();
    }
    fs::create_dir(&meta).unwrap();
    assert!(s.save_bin(&json!({"bin":f.cuts})).is_err());
    let events = s.persistence.as_mut().unwrap().drain_events();
    assert!(events.iter().any(|event| matches!(event,crate::autosave::WorkerEvent::Error(e) if e.starts_with("Recovery draft written"))));
    assert_eq!(frame(&f.open().project, f.cut), 7);
    fs::remove_dir(meta).unwrap();
    s.shutdown();
}
