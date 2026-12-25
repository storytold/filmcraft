//! Opt-in native editor backing. A standard session never opens a folder directly.
use crate::{EngineError, Result, Session};
use filmcraft_format::project_folder::FolderSnapshot;
use filmcraft_project::{Project, ProjectView};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

pub(crate) struct OpenFolder {
    pub(super) snapshot: FolderSnapshot,
    pub(super) project: Arc<Project>,
    view: ProjectView,
}

pub(crate) fn is_manifest(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fcmod"))
}

impl OpenFolder {
    // Keep the resolved spelling on both sides for unchanged files. The writer will
    // retain their original on-disk paths. Only convert paths we actually publish.
    fn for_save<'a>(&self, current: &'a Project, manifest: &Path, pool: &crate::MediaPool) -> std::borrow::Cow<'a, Project> {
        use filmcraft_project::MediaRef;
        let mut out = std::borrow::Cow::Borrowed(current);
        for (id, item) in &current.items {
            let Some(media) = item.as_media() else { continue };
            let old = self.project.item(*id).and_then(|i| i.as_media());
            let mut store = |file: &MediaRef, proxy: bool| {
                let MediaRef::File { path } = file else { return };
                let (stored, absolute) = crate::doc_path::store_with_absolute(path, manifest, |p| pool.follow(p));
                if stored == *path && absolute.is_none() {
                    return;
                }
                let p = out.to_mut();
                if let Some(m) = p.item_mut(*id).and_then(|i| i.as_media_mut()) {
                    let value = MediaRef::File { path: stored };
                    if proxy {
                        m.proxy = Some(value);
                    } else {
                        m.media = value;
                    }
                }
                if absolute.is_some() {
                    let entry = p.saved_media_paths.entry(*id).or_default();
                    if proxy {
                        entry.proxy = absolute;
                    } else {
                        entry.media = absolute;
                    }
                }
            };
            if old.is_none_or(|m| m.media != media.media) {
                store(&media.media, false);
            }
            if let Some(proxy) = &media.proxy
                && old.and_then(|m| m.proxy.as_ref()) != Some(proxy)
            {
                store(proxy, true);
            }
        }
        out
    }
}

impl Session {
    /// A desktop editor explicitly allowed to read and publish local project folders.
    pub fn local_folder_editor() -> Self {
        Self { project_folders: true, ..Self::default() }
    }

    pub(crate) fn attach_folder(&mut self, snapshot: FolderSnapshot, baseline: Option<Project>) {
        self.folder =
            Some(Box::new(OpenFolder { snapshot, project: baseline.map(Arc::new).unwrap_or_else(|| self.project.clone()), view: self.project_view() }));
    }

    pub(crate) fn save_folder(&mut self, path: &str) -> Result<Value> {
        let start = web_time::Instant::now();
        let view = self.project_view();
        // As in `write_project`: a save during a voice-over take carries the pre-take mute (#6502).
        let prior = crate::voiceover::record_mute_prior(self);
        let folder = self.folder.as_mut().ok_or_else(|| EngineError::Other("Open the project folder before saving it".into()))?;
        let doc = std::path::absolute(path).map_err(|e| EngineError::Other(e.to_string()))?;
        let mut stored = folder.for_save(&self.project, &doc, &self.media);
        if let Some((seq_id, track, prev)) = prior {
            crate::voiceover::restore_prior_mute(stored.to_mut(), seq_id, track, prev);
        }
        let saved = folder.snapshot.save(&folder.project, &folder.view, &stored, &view).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        // The retained baseline must describe what was actually published: after a save
        // during a take it carries the pre-take mute (as `stored` did), not the live
        // temporary mute, or a later deliberate mute edit would compare equal to the
        // baseline and be omitted from the next save. Clone the live project (keeping its
        // resolved media paths) and restore the prior mute on the clone.
        let mut baseline = self.project.clone();
        if let Some((seq_id, track, prev)) = prior {
            crate::voiceover::restore_prior_mute(std::sync::Arc::make_mut(&mut baseline), seq_id, track, prev);
        }
        folder.project = baseline;
        folder.view = view;
        self.saved_revision = self.revision;
        self.loaded_schema = filmcraft_format::SCHEMA_VERSION;
        self.note_recent_project();
        Ok(json!({"path":path,"bytes":saved.bytes,"ms":start.elapsed().as_secs_f64()*1000.0,"backup":null,"folderRevision":saved.revision}))
    }
}

#[test]
fn editor_save_publishes_only_changed_records_and_rejects_stale_or_damaged_projects() {
    use filmcraft_format::project_folder::{ROOT, pack, unpack};
    use filmcraft_project::BinEntry;
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("edit.fcproj");
    let fixture = include_bytes!("../../format/tests/fixtures/v1-edit.fcproj");
    let project = filmcraft_format::decode(fixture).unwrap().project;
    fs::write(&source, filmcraft_format::encode(&project, false)).unwrap();
    let folder = temp.path().join("folder");
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let path = folder.join(ROOT);
    let manifest = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();

    let mut first = Session::local_folder_editor();
    let open = first.execute("file.open", json!({"path": path})).unwrap();
    assert!(Session::default().execute("file.open", json!({"path": path})).is_err());
    let mut stale = Session::local_folder_editor();
    stale.execute("file.open", json!({"path": path})).unwrap();
    let noop = first.execute("file.save", json!({})).unwrap();
    assert_eq!(noop["folderRevision"], open["folderRevision"]);
    assert_eq!(noop["bytes"], 0);
    let before = manifest();

    let bin = first
        .project
        .root
        .children
        .iter()
        .find_map(|entry| match entry {
            BinEntry::Bin(bin) => Some(bin.id),
            _ => None,
        })
        .unwrap();
    first.execute("project.renameBin", json!({"bin":bin, "name":"Camera originals"})).unwrap();
    first.execute("file.projectSettings.general", json!({"titleSafe":[15,12]})).unwrap();
    first.execute("file.save", json!({})).unwrap();
    let saved = manifest();
    assert_eq!(saved["items"], before["items"]);
    let changes = saved["bins"].as_array().unwrap().iter().zip(before["bins"].as_array().unwrap()).filter(|(a, b)| a != b).count();
    assert_eq!(changes, 1);
    assert_ne!(saved["envelope"], before["envelope"]);

    stale.execute("project.setNotes", json!({"text":"Unsaved edits in the stale editor"})).unwrap();
    assert!(stale.execute("file.save", json!({})).unwrap_err().to_string().contains("stale project revision"));
    assert!(stale.is_dirty());
    assert_eq!(manifest(), saved);

    first.execute("project.setNotes", json!({"text":"Settings-only save"})).unwrap();
    first.execute("file.save", json!({})).unwrap();
    let settings_only = manifest();
    assert_ne!(settings_only["envelope"], saved["envelope"]);
    assert_eq!(settings_only["bins"], saved["bins"]);
    assert_eq!(settings_only["items"], saved["items"]);

    let copy = temp.path().join("reopened.fcproj");
    unpack(&folder, &copy).unwrap();
    let loaded = filmcraft_format::decode(&fs::read(copy).unwrap()).unwrap();
    assert_eq!(loaded.project.settings.title_safe, (15.0, 12.0));
    assert_eq!(loaded.project.notes, "Settings-only save");
    assert_eq!(loaded.project.root.find_bin(bin).unwrap().name, "Camera originals");

    let mut reopened = Session::local_folder_editor();
    reopened.execute("file.open", json!({"path":path})).unwrap();
    assert_eq!(reopened.project.notes, "Settings-only save");
    assert_eq!(reopened.project.root.find_bin(bin).unwrap().name, "Camera originals");
    assert!(reopened.execute("file.saveCopy", json!({"path":path})).is_err());
    let standard = temp.path().join("standard.fcproj");
    reopened.execute("file.saveAs", json!({"path":standard})).unwrap();
    reopened.execute("project.setNotes", json!({"text":"Independent copy"})).unwrap();
    reopened.execute("file.save", json!({})).unwrap();
    let mut normal = Session::default();
    normal.execute("file.open", json!({"path":standard})).unwrap();
    assert_eq!(normal.project.notes, "Independent copy");
    assert_eq!(manifest(), settings_only);

    let payload = folder.join(settings_only["items"][0][1].as_str().unwrap());
    fs::write(payload, b"corrupt record").unwrap();
    first.execute("project.setNotes", json!({"text":"This save must fail"})).unwrap();
    assert!(first.execute("file.save", json!({})).is_err());
    assert!(first.is_dirty());
    assert_eq!(manifest(), settings_only);
}

#[test]
fn folder_manifest_case_alias_must_identify_the_published_file() {
    use filmcraft_format::project_folder::{ROOT, pack};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("edit.fcproj");
    fs::write(&source, include_bytes!("../../format/tests/fixtures/v1-edit.fcproj")).unwrap();
    let folder = temp.path().join("folder");
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let manifest = folder.join(ROOT);
    let alias = folder.join("PROJECT.FCMOD");
    let mut editor = Session::local_folder_editor();
    let before = fs::read(&manifest).unwrap();
    if alias.try_exists().unwrap() {
        editor.execute("file.open", json!({"path": alias})).unwrap();
        editor.execute("project.setNotes", json!({"text": "Case alias"})).unwrap();
        editor.execute("file.save", json!({})).unwrap();
        let mut reopened = Session::local_folder_editor();
        reopened.execute("file.open", json!({"path": manifest})).unwrap();
        assert_eq!(reopened.project.notes, "Case alias");
    } else {
        assert!(editor.execute("file.open", json!({"path": alias})).is_err());
        fs::write(&alias, &before).unwrap();
        assert!(editor.execute("file.open", json!({"path": alias})).is_err());
        assert_eq!(fs::read(&manifest).unwrap(), before);
    }
}

#[test]
fn folder_autosave_keeps_the_manifest_and_recovers_a_detached_draft() {
    use filmcraft_format::project_folder::{ROOT, pack};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("edit.fcproj");
    fs::write(&source, include_bytes!("../../format/tests/fixtures/v1-edit.fcproj")).unwrap();
    let folder = temp.path().join("folder");
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let path = folder.join(ROOT);
    let previous = fs::read(&path).unwrap();
    let profile = temp.path().join("profile");
    let mut editor = Session::local_folder_editor();
    editor.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    editor.execute("file.open", json!({"path":path})).unwrap();
    editor.execute("prefs.set", json!({"key":"autoSave.saveCurrentProject","value":true})).unwrap();
    editor
        .edit("Set offline originals and proxies", |p, _| {
            let media = p.item_mut(filmcraft_project::ItemId(5)).unwrap().as_media_mut().unwrap();
            media.media = filmcraft_project::MediaRef::File { path: folder.join("camera").join("original.mov").to_str().unwrap().into() };
            media.proxy = Some(filmcraft_project::MediaRef::File { path: folder.join("proxy").join("offline.mov").to_str().unwrap().into() });
            media.interpret.raw = Some(filmcraft_media::raw::RawSettings { exposure: 0.5, ..Default::default() });
            Ok(())
        })
        .unwrap();
    editor.sync_persistence();
    let worker = editor.persistence.as_ref().unwrap();
    worker.flush().unwrap();
    let first = fs::metadata(worker.session_dir.join("checkpoint-1.bin")).unwrap().len();
    editor.execute("project.setNotes", json!({"text":"Draft survives a restart"})).unwrap();
    assert!(editor.execute("file.autoSaveNow", json!({})).unwrap()["path"].is_string());
    assert_eq!(fs::read(&path).unwrap(), previous);
    assert!(editor.is_dirty());
    editor.shutdown();

    let mut recovered = Session::local_folder_editor();
    recovered.start_autosave(crate::autosave::AutosaveConfig::new(&profile)).unwrap();
    let candidate = recovered.recovery_candidates()[0].clone();
    assert!(candidate.meta.clean_exit);
    let total = fs::metadata(candidate.dir.join("checkpoint-1.bin")).unwrap().len();
    assert!(total > first && total - first < first, "a notes edit reuses unchanged items");
    let correction = recovered.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj");
    fs::create_dir(&correction).unwrap();
    assert!(recovered.execute("file.recover", json!({})).is_err());
    assert!(candidate.dir.join("session.json").is_file());
    fs::remove_dir(correction).unwrap();
    #[cfg(unix)]
    {
        // The worker has its own path. Let it write both files, then fail the
        // foreground directory confirmation before the old copy can be retired.
        let dir = &mut recovered.persistence.as_mut().unwrap().session_dir;
        let real = std::mem::replace(dir, temp.path().join("missing-session"));
        let result = recovered.execute("file.recover", json!({}));
        recovered.persistence.as_mut().unwrap().session_dir = real.clone();
        assert!(real.join("snapshot.fcproj").is_file() && real.join("session.json").is_file());
        assert!(result.unwrap_err().to_string().contains("original recovery copy is retained"));
        assert_eq!(recovered.recovery_candidates().len(), 1);
        assert_eq!(crate::autosave::load_candidate(&candidate).unwrap().project.notes, "Draft survives a restart");
        assert!(recovered.is_dirty() && recovered.path.is_none());
        let rescue = temp.path().join("rescue.fcproj");
        recovered.execute("file.saveAs", json!({"path": rescue})).unwrap();
        let mut reopened = Session::default();
        reopened.execute("file.open", json!({"path": rescue})).unwrap();
        assert_eq!(reopened.project.notes, "Draft survives a restart");
    }
    recovered.execute("file.recover", json!({})).unwrap();
    let media = recovered.project.item(filmcraft_project::ItemId(5)).unwrap().as_media().unwrap();
    assert_eq!(media.media, filmcraft_project::MediaRef::File { path: folder.join("camera").join("original.mov").to_str().unwrap().into() });
    assert_eq!(media.proxy, Some(filmcraft_project::MediaRef::File { path: folder.join("proxy").join("offline.mov").to_str().unwrap().into() }));
    assert_eq!(media.interpret.raw, Some(filmcraft_media::raw::RawSettings { exposure: 0.5, ..Default::default() }));
    assert!(!candidate.dir.exists());
    assert_eq!(recovered.project.notes, "Draft survives a restart");
    assert!(recovered.is_dirty());
    assert!(recovered.path.is_none());
    assert_eq!(fs::read(&path).unwrap(), previous);
    recovered.shutdown();
}

#[test]
fn folder_relink_keeps_relative_paths_and_independent_fallbacks_after_a_move() {
    use filmcraft_format::project_folder::{ROOT, pack};
    use filmcraft_project::{ItemId, MediaRef};
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("edit.fcproj");
    fs::write(&source, include_bytes!("../../format/tests/fixtures/v1-edit.fcproj")).unwrap();
    let folder = temp.path().join("original");
    pack(&source, &folder, filmcraft_format::atomic_write_new).unwrap();
    let path = folder.join(ROOT);
    let id = ItemId(5);
    let file = |dir: &Path, name: &str| MediaRef::File { path: dir.join(name).to_str().unwrap().into() };
    let mut s = Session::local_folder_editor();
    s.execute("file.open", json!({"path":path})).unwrap();
    s.edit("Relink both paths", |p, _| {
        let m = p.item_mut(id).unwrap().as_media_mut().unwrap();
        m.media = file(&folder, "first.mov");
        m.proxy = Some(file(&folder, "proxy.mov"));
        Ok(())
    })
    .unwrap();
    s.execute("file.save", json!({})).unwrap();
    s.edit("Replace only the original", |p, _| {
        p.item_mut(id).unwrap().as_media_mut().unwrap().media = file(&folder, "second.mov");
        Ok(())
    })
    .unwrap();
    s.execute("file.save", json!({})).unwrap();
    assert_eq!(s.execute("file.save", json!({})).unwrap()["bytes"], 0);
    let (_, saved) = FolderSnapshot::open(&path).unwrap();
    let m = saved.project.item(id).unwrap().as_media().unwrap();
    assert_eq!(m.media, MediaRef::File { path: "second.mov".into() });
    assert_eq!(m.proxy, Some(MediaRef::File { path: "proxy.mov".into() }));
    let paths = &saved.project.saved_media_paths[&id];
    assert_eq!(paths.media.as_deref(), folder.join("second.mov").to_str());
    assert_eq!(paths.proxy.as_deref(), folder.join("proxy.mov").to_str());
    drop(s);
    let moved = temp.path().join("moved");
    fs::rename(folder, &moved).unwrap();
    let mut reopened = Session::local_folder_editor();
    reopened.execute("file.open", json!({"path":moved.join(ROOT)})).unwrap();
    let m = reopened.project.item(id).unwrap().as_media().unwrap();
    assert_eq!(m.media, file(&moved, "second.mov"));
    assert_eq!(m.proxy, Some(file(&moved, "proxy.mov")));
    assert_eq!(reopened.execute("file.save", json!({})).unwrap()["bytes"], 0);
}
