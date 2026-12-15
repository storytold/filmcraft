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
        assert!(s.execute("project.saveBin", json!({"bin":bin})).unwrap_err().to_string().contains("moved between bins"));
        assert_eq!(s.project, moved);
        assert_eq!(manifest(&f), first);
    }
    s.undo();
    let mut other = f.open();
    trim(&mut other, f.select, 2);
    other.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    trim(&mut s, f.cut, 3);
    let next = manifest(&f);
    let error = s.execute("project.saveBin", json!({"bin":f.cuts})).unwrap_err().to_string();
    assert!(error.contains("stale"), "{error}");
    assert_eq!(frame(&s.project, f.cut), 3);
    assert_eq!(manifest(&f), next);
}

#[test]
fn saving_a_bin_requires_its_sources_to_be_saved_first() {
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
    assert!(s.execute("project.saveBin", json!({"bin":f.selects})).unwrap_err().to_string().contains("required project item"));
    assert_eq!(manifest(&f), initial);
    assert_eq!(s.project, working);
    s.execute("project.saveBin", json!({"bin":f.cuts})).unwrap();
    assert!(f.open().project.sequence(f.select).unwrap().merged.is_none());
    s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    assert_eq!(f.open().project.sequence(f.select).unwrap().merged.as_ref().unwrap().video, Some(source));
    assert!(!s.is_dirty());
}

#[test]
fn damaged_record_blocks_save_bin_and_standard_projects_disable_it() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    trim(&mut s, f.select, 8);
    let published = manifest(&f);
    let hash = record(&published, "items", f.cut.0);
    fs::write(f.manifest.with_file_name(hash.as_str().unwrap()), b"broken").unwrap();
    assert!(s.execute("project.saveBin", json!({"bin":f.selects})).unwrap_err().to_string().contains("damaged"));
    assert_eq!(frame(&s.project, f.select), 8);
    assert_eq!(manifest(&f), published);
    s.execute("file.open", json!({"path":dir.path().join("Feature.fcproj")})).unwrap();
    for cmd in ["project.binStatus", "project.saveBin"] {
        assert!(!s.is_enabled(cmd));
    }
}

#[test]
fn saving_a_bin_first_confirms_a_recovery_copy_of_the_other_edits() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let profile = dir.path().join("profile");
    // Only an explicit flush writes the journal in time.
    let mut cfg = crate::autosave::AutosaveConfig::new(&profile);
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    f.edit_both(&mut s);
    let published = manifest(&f);
    let snapshot = s.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj");
    fs::create_dir(&snapshot).unwrap();
    let error = s.execute("project.saveBin", json!({"bin":f.selects})).unwrap_err().to_string();
    assert!(error.contains("no recovery copy"), "{error}");
    assert_eq!(manifest(&f), published);
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.cuts, f.selects]));
    fs::remove_dir(&snapshot).unwrap();
    s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    s.persistence.take().unwrap().simulate_crash();

    let saved = f.open();
    assert_eq!((frame(&saved.project, f.cut), frame(&saved.project, f.select)), (0, 24));
    let mut recovered = Session::default();
    recovered.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    recovered.execute("file.recover", json!({})).unwrap();
    assert_eq!((frame(&recovered.project, f.cut), frame(&recovered.project, f.select)), (12, 24));
    assert!(recovered.path.is_none());
    recovered.shutdown();
}

#[test]
fn saving_the_last_changed_bin_leaves_nothing_to_recover() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    s.start_autosave(crate::autosave::AutosaveConfig::new(dir.path().join("profile"))).unwrap();
    trim(&mut s, f.cut, 12);
    s.sync_persistence();
    let worker = s.persistence.as_ref().unwrap();
    assert_eq!(worker.flush().unwrap(), Some(s.revision));
    s.execute("project.saveBin", json!({"bin":f.cuts})).unwrap();
    assert!(!s.is_dirty());
    s.sync_persistence();
    assert_eq!(s.persistence.as_ref().unwrap().flush().unwrap(), None);
    s.shutdown();
}

#[test]
fn a_restored_cut_saves_with_its_bin_and_leaves_other_edits_unsaved() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::new(dir.path());
    let mut s = f.open();
    let first = s.folder.as_ref().unwrap().snapshot.revision().to_owned();
    trim(&mut s, f.select, 24);
    s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    trim(&mut s, f.cut, 12);
    let copy = s.execute("project.restoreSequenceCopy", json!({"revision":first,"sequence":f.select})).unwrap();
    assert_eq!(copy["bin"], json!(f.selects));
    let copy = ItemId(copy["item"].as_u64().unwrap());
    s.execute("project.saveBin", json!({"bin":f.selects})).unwrap();
    let saved = f.open().project;
    assert_eq!((frame(&saved, f.select), frame(&saved, copy), frame(&saved, f.cut)), (24, 0, 0));
    assert_eq!(status(&mut s)["dirtyBins"], json!([f.cuts]));
}
