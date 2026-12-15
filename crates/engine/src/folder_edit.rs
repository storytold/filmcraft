//! Opt-in native editor backing. A standard session never opens a folder directly.
use crate::{EngineError, Result, Session};
use filmcraft_format::project_folder::FolderSnapshot;
use filmcraft_project::{BinId, Project, ProjectView};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

pub(crate) struct OpenFolder {
    snapshot: FolderSnapshot,
    project: Arc<Project>,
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
        let folder = self.folder.as_mut().ok_or_else(|| EngineError::Other("Open the project folder before saving it".into()))?;
        let doc = std::path::absolute(path).map_err(|e| EngineError::Other(e.to_string()))?;
        let stored = folder.for_save(&self.project, &doc, &self.media);
        let saved = folder.snapshot.save(&folder.project, &folder.view, &stored, &view).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        folder.project = self.project.clone();
        folder.view = view;
        self.saved_revision = self.revision;
        self.loaded_schema = filmcraft_format::SCHEMA_VERSION;
        self.note_recent_project();
        Ok(json!({"path":path,"bytes":saved.bytes,"ms":start.elapsed().as_secs_f64()*1000.0,"backup":null,"folderRevision":saved.revision}))
    }
}

mod scope;
#[cfg(test)]
mod tests;

pub(crate) fn available(s: &Session) -> std::result::Result<(), String> {
    s.folder.as_ref().map(|_| ()).ok_or_else(|| "open a local project folder first".into())
}

fn bin_id(p: &Value, saved: &Project, working: &Project) -> Result<BinId> {
    let id = BinId(p.get("bin").and_then(Value::as_u64).ok_or_else(|| EngineError::Other("expected a numeric bin id".into()))?);
    if saved.root.find_bin(id).is_none() && working.root.find_bin(id).is_none() {
        return Err(EngineError::Other(format!("unknown bin {}", id.0)));
    }
    Ok(id)
}

fn rebased_history(history: &[crate::HistoryStep], saved: &Project, id: BinId, current: &Arc<Project>) -> Result<Vec<crate::HistoryStep>> {
    let mut result = Vec::new();
    let mut newer = current.clone();
    let parent = scope::saved_parent(saved, id);
    for (label, previous, origin, _) in history.iter().rev() {
        // Before this ID was allocated there was no bin to reset, even if
        // its parent already existed. Inserting it would erase creation undo.
        let predates_creation = previous.next_id <= id.0;
        let predates_parent = parent.is_some_and(|p| previous.root.find_bin(p).is_none()) && previous.root.find_bin(id).is_none();
        let rebased = if !predates_creation && !predates_parent && scope::status(previous, saved).bins.contains(&id) {
            Arc::new(scope::project_bin(previous, saved, id, scope::Projection::History)?)
        } else {
            previous.clone()
        };
        if scope::status(&newer, &rebased).dirty() {
            newer = rebased;
            result.push((label.clone(), newer.clone(), origin.clone(), None));
        }
    }
    result.reverse();
    Ok(result)
}

fn io_error(e: std::io::Error) -> EngineError {
    EngineError::Other(e.to_string())
}

impl Session {
    fn open_folder(&self) -> Result<&OpenFolder> {
        self.folder.as_deref().ok_or_else(|| EngineError::Other("Open a project folder first".into()))
    }

    pub(crate) fn bin_status(&mut self, _: &Value) -> Result<Value> {
        let status = scope::status(&self.open_folder()?.project, &self.project);
        Ok(json!({"dirtyBins":status.bins,"projectSettingsDirty":status.settings,"unfiledItemsDirty":status.unfiled}))
    }

    pub(crate) fn refresh_folder_dirty(&mut self) {
        if let Some(folder) = &self.folder {
            if self.project.next_id < folder.project.next_id {
                Arc::make_mut(&mut self.project).next_id = folder.project.next_id;
            }
            if !scope::status(&folder.project, &self.project).dirty() {
                self.saved_revision = self.revision;
            }
        }
    }

    pub(crate) fn save_bin(&mut self, p: &Value) -> Result<Value> {
        let folder = self.folder.as_mut().ok_or_else(|| EngineError::Other("Open a project folder first".into()))?;
        let id = bin_id(p, &folder.project, &self.project)?;
        let partial = Arc::new(scope::project_bin(&folder.project, &self.project, id, scope::Projection::Save)?);
        let remaining = scope::status(&partial, &self.project).dirty();
        let mut view = folder.view.clone();
        view.open_sequences.retain(|id| partial.sequence(*id).is_some());
        view.active_sequence = view.active_sequence.filter(|id| partial.sequence(*id).is_some());
        view.sequences.retain(|id, _| partial.sequence(*id).is_some());
        view.playheads.retain(|id, _| partial.sequence(*id).is_some());
        // Do not publish a partial save while the rest of the edit is unprotected.
        if remaining
            && let Some(worker) = &self.persistence
            && self.prefs.auto_save.recovery_journal
        {
            worker.replace_draft(Some(self.project.clone()), self.media.clone(), self.revision, self.path.clone()).map_err(io_error)?;
        }
        let path = self.path.as_deref().ok_or_else(|| EngineError::Other("Missing project folder path".into()))?;
        let doc = std::path::absolute(path).map_err(io_error)?;
        let stored = folder.for_save(&partial, &doc, &self.media);
        let saved = folder.snapshot.save(&folder.project, &folder.view, &stored, &view).map_err(io_error)?;
        folder.project = partial;
        folder.view = view;
        if !remaining {
            self.saved_revision = self.revision;
        }
        Ok(json!({"bin":id,"bytes":saved.bytes,"folderRevision":saved.revision}))
    }

    pub(crate) fn discard_bin(&mut self, p: &Value) -> Result<Value> {
        let folder = self.open_folder()?;
        let id = bin_id(p, &folder.project, &self.project)?;
        if !scope::status(&folder.project, &self.project).bins.contains(&id) {
            folder.snapshot.while_current(|| Ok(())).map_err(io_error)?;
            return Ok(json!({"bin":id,"discarded":false,"folderRevision":folder.snapshot.revision()}));
        }
        let mut next = scope::project_bin(&self.project, &folder.project, id, scope::Projection::Discard)?;
        // Journal exactly what we install. Only invalidate cached sources after
        // the draft and history have both been accepted.
        let mut refreshed = Vec::new();
        for (item, read) in self.newer_reads(&next, |_| true) {
            if let Some(media) = next.item_mut(item).and_then(|i| i.as_media_mut()) {
                // Keep a refreshed file's metadata with the stamp that describes it.
                // A relink to another file is itself an edit being discarded.
                if let Some(current) = self.project.item(item).and_then(|i| i.as_media())
                    && current.media == media.media
                    && current.last_read.as_ref() == Some(&read)
                {
                    media.info = current.info.clone();
                    media.identity = current.identity;
                }
                media.last_read = Some(read);
                refreshed.push(item);
            }
        }
        let next = Arc::new(next);
        let remaining = scope::status(&folder.project, &next).dirty();
        let rev = folder.snapshot.revision().to_owned();
        // Validate this revision before interpreting an old undo step against it.
        let (undo, redo) = folder
            .snapshot
            .while_current(|| {
                let undo = rebased_history(&self.history.undo, &folder.project, id, &next).map_err(|e| std::io::Error::other(e.to_string()))?;
                let redo = rebased_history(&self.history.redo, &folder.project, id, &next).map_err(|e| std::io::Error::other(e.to_string()))?;
                if let Some(worker) = &self.persistence {
                    worker.replace_draft(remaining.then(|| next.clone()), self.media.clone(), self.revision + 1, self.path.clone())?;
                }
                Ok((undo, redo))
            })
            .map_err(io_error)?;
        let old = std::mem::replace(&mut self.project, next);
        self.history.undo = undo;
        self.history.redo = redo;
        self.history.merge_key = None;
        self.note_transcript_changes(&old);
        for item in refreshed {
            self.media.drop_sources(item, crate::OfflineChange::Keep);
        }
        self.fix_media_after_history_change(None, &old);
        self.fix_state();
        self.bump();
        if !remaining {
            self.saved_revision = self.revision;
        }
        Ok(json!({"bin":id,"discarded":true,"folderRevision":rev}))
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
    relink_after_move(false);
}

#[test]
fn partial_save_relink_keeps_media_and_proxy_portable() {
    relink_after_move(true);
}

#[cfg(test)]
fn relink_after_move(partial: bool) {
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
    let save = |s: &mut Session| {
        if partial {
            let bin = s.project.root.parent_of(id).unwrap();
            s.execute("project.saveBin", json!({"bin":bin})).unwrap();
        } else {
            s.execute("file.save", json!({})).unwrap();
        }
    };
    s.edit("Relink both paths", |p, _| {
        let m = p.item_mut(id).unwrap().as_media_mut().unwrap();
        m.media = file(&folder, "first.mov");
        m.proxy = Some(file(&folder, "proxy.mov"));
        Ok(())
    })
    .unwrap();
    save(&mut s);
    s.edit("Replace only the original", |p, _| {
        p.item_mut(id).unwrap().as_media_mut().unwrap().media = file(&folder, "second.mov");
        Ok(())
    })
    .unwrap();
    save(&mut s);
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
