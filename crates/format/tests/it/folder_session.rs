//! An editor's open project folder: saving what changed, and one side of a sequence move.
use super::project_folder::{current, fixture, write_doc};
use filmcraft_format::project_folder::{
    BinCopy, Departure, DepartureCut, FolderSnapshot, ROOT, SaveResult, TransferSave, checkout, move_backups, pack, publish, rescue, restore_copy, save, unpack,
};
use filmcraft_format::{Loaded, SCHEMA_VERSION};
use filmcraft_project::{BinEntry, BinId, ItemId, ItemKind, Label, MediaRef, Project, ProjectView, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::{fs, io};
use tempfile::{TempDir, tempdir};

fn open(folder: &Path) -> (FolderSnapshot, Loaded) {
    FolderSnapshot::open(&folder.join(ROOT)).unwrap()
}

pub(super) fn opened(folder: &Path) -> Project {
    open(folder).1.project
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn manifest(folder: &Path) -> Value {
    read_json(&folder.join(ROOT))
}

/// The digest `manifest` has for the bin or item `id`.
fn hash(manifest: &Value, group: &str, id: u64) -> String {
    manifest[group].as_array().unwrap().iter().find(|entry| entry[0] == id).unwrap()[1].as_str().unwrap().to_owned()
}

/// The files in `folder`, but for hidden ones: the writer lock, and what macOS adds on exFAT.
fn members(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.retain(|name| !name.starts_with('.'));
    names.sort();
    names
}

/// A folder packed from the document `doc`.
fn packed(doc: &Value) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let (source, folder) = (tmp.path().join("source.fcproj"), tmp.path().join("folder"));
    write_doc(&source, doc);
    pack(&source, &folder, publish).unwrap();
    (tmp, folder)
}

#[test]
fn a_legacy_project_is_edited_saved_and_reopened() {
    let tmp = tempdir().unwrap();
    let (source, folder) = (tmp.path().join("legacy.fcproj"), tmp.path().join("folder"));
    fs::write(&source, fixture("v1-edit.fcproj")).unwrap();
    pack(&source, &folder, publish).unwrap();
    let first = manifest(&folder);
    let (mut session, Loaded { project, view, .. }) = open(&folder);
    let view = view.unwrap_or_default();

    // Nothing changed: nothing written.
    let before = members(&folder);
    let saved = session.save(&project, &view, &project, &view).unwrap();
    assert_eq!((saved.bytes, saved.revision.as_str(), saved.move_backups.len()), (0, session.revision(), 0));
    assert_eq!(members(&folder), before);
    assert_eq!(manifest(&folder), first);

    let mut edited = project.clone();
    edited.sequence_mut(ItemId(21)).unwrap().start_timecode = 24;
    let trimmed = session.save(&project, &view, &edited, &view).unwrap();
    assert!(trimmed.bytes > 0);
    let second = manifest(&folder);
    assert_eq!((&second["bins"], &second["envelope"]), (&first["bins"], &first["envelope"]), "only the sequence is written");
    assert_eq!(hash(&second, "items", 5), hash(&first, "items", 5));
    assert_ne!(hash(&second, "items", 21), hash(&first, "items", 21));
    assert_eq!(opened(&folder), edited);

    // The media record still has the fields v1 wrote. A rename leaves them be; a change to what
    // they hold replaces them, rather than leaving two values for one field.
    let mut renamed = edited.clone();
    renamed.item_mut(ItemId(5)).unwrap().name = "Sunset".into();
    session.save(&edited, &view, &renamed, &view).unwrap();
    let media = |folder: &Path| read_json(&folder.join(hash(&manifest(folder), "items", 5)))["kind"]["Media"]["info"].clone();
    assert!(media(&folder).get("audio").is_some() && media(&folder).get("audio_streams").is_none());
    let mut relinked = renamed.clone();
    let streams = &mut relinked.item_mut(ItemId(5)).unwrap().as_media_mut().unwrap().info.audio_streams;
    streams[0].channels = 1;
    streams.push(streams[0].clone());
    session.save(&renamed, &view, &relinked, &view).unwrap();
    assert!(media(&folder).get("audio").is_none());
    assert_eq!(opened(&folder), relinked);

    // A standard project made of the folder, unedited, is nothing new to it.
    let checked_out = tmp.path().join("out.fcproj");
    let revision = checkout(&folder, &checked_out).unwrap();
    assert_eq!(revision, session.revision());
    assert_eq!(save(&folder, &revision, &checked_out).unwrap(), revision);
}

#[test]
fn fields_this_build_does_not_know_survive_an_edit_beside_them() {
    let mut doc = current();
    doc["project"]["items"]["73"]["unknown"] = json!({"a": [1]});
    doc["project"]["items"]["73"]["kind"]["Sequence"]["video_tracks"][0]["unknown"] = json!("track");
    let (tmp, folder) = packed(&doc);
    let (mut session, Loaded { project, view, .. }) = open(&folder);
    let view = view.unwrap();
    let mut edited = project.clone();
    edited.notes = "Deliver Friday".into();
    let sequence = edited.sequence_mut(ItemId(73)).unwrap();
    sequence.start_timecode = 24;
    sequence.video_tracks[0].name = "Picture".into();
    session.save(&project, &view, &edited, &view).unwrap();
    assert_eq!(opened(&folder), edited);

    let out = tmp.path().join("out.fcproj");
    unpack(&folder, &out).unwrap();
    doc["project"]["notes"] = json!("Deliver Friday");
    doc["project"]["items"]["73"]["kind"]["Sequence"]["start_timecode"] = json!(24);
    doc["project"]["items"]["73"]["kind"]["Sequence"]["video_tracks"][0]["name"] = json!("Picture");
    let mut saved = read_json(&out);
    saved["view"] = doc["view"].clone(); // what the editor showed, with its defaults
    assert_eq!(saved, doc);
}

#[test]
fn a_save_that_cannot_finish_leaves_the_folder_and_the_session_as_they_were() {
    let (_tmp, folder) = packed(&current());
    let (mut session, Loaded { project, .. }) = open(&folder);
    let view = ProjectView::default();
    let (revision, before) = (session.revision().to_owned(), manifest(&folder));
    let refuse = |session: &mut FolderSnapshot, after: &Project, reason: &str| {
        let error = session.save(&project, &view, after, &view).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        assert_eq!(session.revision(), revision);
        assert_eq!(manifest(&folder), before);
    };
    let mut edited = project.clone();
    edited.sequence_mut(ItemId(73)).unwrap().start_timecode = 24;

    // only a folder's manifest opens
    fs::copy(folder.join(ROOT), folder.join("copy.fcproj")).unwrap();
    assert!(FolderSnapshot::open(&folder.join("copy.fcproj")).is_err());
    fs::remove_file(folder.join("copy.fcproj")).unwrap();
    // a sequence that wouldn't open again
    let mut bad = edited.clone();
    bad.sequence_mut(ItemId(21)).unwrap().settings.width = 0;
    refuse(&mut session, &bad, "sequence `");
    // nor media
    let mut bad = edited.clone();
    bad.item_mut(ItemId(5)).unwrap().as_media_mut().unwrap().info.video.as_mut().unwrap().width = u32::MAX;
    refuse(&mut session, &bad, "media `");
    // a record damaged since it was opened, even one the edit doesn't touch
    let record = folder.join(hash(&before, "items", 5));
    let good = fs::read(&record).unwrap();
    fs::write(&record, b"damaged").unwrap();
    refuse(&mut session, &edited, "damaged project record");
    assert!(session.while_current(|| Ok(())).is_err());
    fs::write(&record, good).unwrap();
    session.while_current(|| Ok(())).unwrap();
    // no place to keep the replaced manifest
    let archive = folder.join(&revision);
    fs::create_dir(&archive).unwrap();
    refuse(&mut session, &edited, "regular file");
    fs::remove_dir(&archive).unwrap();
    // another writer
    let lock = fs::OpenOptions::new().read(true).write(true).open(folder.join(".writer.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(session.save(&project, &view, &edited, &view).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    drop(lock);

    let (mut stale, _) = open(&folder);
    session.save(&project, &view, &edited, &view).unwrap();
    assert_eq!(opened(&folder), edited);
    let live = manifest(&folder);
    assert!(stale.save(&project, &view, &edited, &view).unwrap_err().to_string().contains("stale"));
    assert!(stale.while_current(|| -> io::Result<()> { panic!("not the live revision") }).unwrap_err().to_string().contains("stale"));
    assert_eq!(manifest(&folder), live);
}

#[test]
fn records_in_an_older_schema_are_all_brought_up_by_the_first_edit_saved() {
    let (_tmp, folder) = packed(&current());
    // As an older build packed it.
    let mut old = manifest(&folder);
    let current = folder.join(old["envelope"].as_str().unwrap());
    let mut envelope = read_json(&current);
    fs::remove_file(current).unwrap();
    envelope["schema_version"] = json!(SCHEMA_VERSION - 1);
    let bytes = serde_json::to_vec(&envelope).unwrap();
    let name = format!("{:x}", Sha256::digest(&bytes));
    fs::write(folder.join(&name), bytes).unwrap();
    old["envelope"] = json!(name);
    write_doc(&folder.join(ROOT), &old);

    let (mut session, loaded) = open(&folder);
    assert_eq!(loaded.schema_version, SCHEMA_VERSION - 1);
    let (project, view) = (loaded.project, loaded.view.unwrap());
    let before = members(&folder);
    assert_eq!(session.save(&project, &view, &project, &view).unwrap().bytes, 0);
    assert_eq!((manifest(&folder), members(&folder)), (old.clone(), before), "no edit, no save");
    let mut edited = project.clone();
    edited.sequence_mut(ItemId(73)).unwrap().start_timecode = 24;
    session.save(&project, &view, &edited, &view).unwrap();
    let (_, reopened) = open(&folder);
    assert_eq!((reopened.schema_version, reopened.project), (SCHEMA_VERSION, edited));
    let saved = manifest(&folder);
    assert_eq!(hash(&saved, "items", 5), hash(&old, "items", 5), "the migration leaves this record as it is");
    let edits = saved["revision"]["item_edits"].as_object().unwrap();
    assert_eq!(edits.keys().collect::<Vec<_>>(), ["73"]);
}

/// On exFAT, a crash while a save publishes a member leaves an empty file at its name.
#[test]
fn an_edit_saves_again_after_an_interrupted_save_left_empty_members() {
    let older = |folder: &Path| {
        let mut root = manifest(folder);
        let mut envelope = read_json(&folder.join(root["envelope"].as_str().unwrap()));
        envelope["schema_version"] = json!(SCHEMA_VERSION - 1);
        let bytes = serde_json::to_vec(&envelope).unwrap();
        let name = format!("{:x}", Sha256::digest(&bytes));
        fs::write(folder.join(&name), bytes).unwrap();
        root["envelope"] = json!(name);
        write_doc(&folder.join(ROOT), &root);
    };
    for upgrade in [false, true] {
        let save = |folder: &Path| {
            let (mut session, Loaded { project, view, .. }) = open(folder);
            let view = view.unwrap_or_default();
            let mut edited = project.clone();
            edited.sequence_mut(ItemId(73)).unwrap().start_timecode = 24;
            edited.notes = "Deliver Friday".into();
            session.save(&project, &view, &edited, &view).unwrap();
            assert_eq!(opened(folder), edited);
        };
        let [(_tmp, folder), (_finished, finished)] = [packed(&current()), packed(&current())];
        for folder in [&folder, &finished] {
            if upgrade {
                older(folder);
                // the record this build would write, if nothing else keeps it
                let live = manifest(folder).to_string();
                for name in members(folder) {
                    if name != ROOT && !live.contains(&name) {
                        fs::remove_file(folder.join(name)).unwrap();
                    }
                }
            }
        }
        let before = members(&folder);
        save(&finished);
        let written: Vec<_> = members(&finished).into_iter().filter(|name| !before.contains(name)).collect();
        assert!(written.len() >= 3, "two records and the manifest it replaced: {written:?}");
        for name in &written {
            fs::write(folder.join(name), b"").unwrap();
        }
        save(&folder);
        for name in &written {
            assert!(fs::metadata(folder.join(name)).unwrap().len() > 0, "{name} is whole");
        }
    }
}

fn set_file(reference: &mut MediaRef, path: &Path) {
    *reference = MediaRef::File { path: path.to_str().unwrap().to_owned() };
}

/// A folder whose media 5 and 74, with proxies, are stored by relative paths beside their absolute
/// ones, open in an editor: it holds resolved paths, and took the absolute ones out.
fn with_fallbacks() -> (TempDir, PathBuf, FolderSnapshot, Project) {
    let mut doc = current();
    let file = |folder: &str, id: &str| json!({"File": {"path": format!("{folder}/{id}.mov")}});
    for id in ["5", "74"] {
        let media = &mut doc["project"]["items"][id]["kind"]["Media"];
        (media["media"], media["proxy"]) = (file("media", id), file("proxy", id));
        doc["project"]["saved_media_paths"][id] = json!({"media": format!("/old/media/{id}.mov"), "proxy": format!("/old/proxy/{id}.mov")});
    }
    let (tmp, folder) = packed(&doc);
    let (session, Loaded { mut project, .. }) = open(&folder);
    assert_eq!(std::mem::take(&mut project.saved_media_paths).len(), 2);
    for id in [5, 74] {
        let media = project.item_mut(ItemId(id)).unwrap().as_media_mut().unwrap();
        set_file(&mut media.media, &tmp.path().join(format!("media/{id}.mov")));
        set_file(media.proxy.as_mut().unwrap(), &tmp.path().join(format!("proxy/{id}.mov")));
    }
    (tmp, folder, session, project)
}

/// Each item's fallback paths, as (id, whether its media has one, whether its proxy has).
fn fallbacks(project: &Project) -> Vec<(u64, bool, bool)> {
    project.saved_media_paths.iter().map(|(id, saved)| (id.0, saved.media.is_some(), saved.proxy.is_some())).collect()
}

#[test]
fn media_paths_stay_relative_and_only_a_relinked_file_drops_its_fallback() {
    let (_tmp, folder, mut session, project) = with_fallbacks();
    let view = ProjectView::default();
    let stored = |id: u64| read_json(&folder.join(hash(&manifest(&folder), "items", id)))["kind"]["Media"]["media"]["File"]["path"].clone();
    let before = (stored(5), stored(74));
    let mut edited = project.clone();
    edited.sequence_mut(ItemId(73)).unwrap().start_timecode = 24;
    session.save(&project, &view, &edited, &view).unwrap();
    assert_eq!(fallbacks(&opened(&folder)), [(5, true, true), (74, true, true)]);

    let mut relinked = edited.clone();
    relinked.notes = "Relinked".into();
    let media = |project: &mut Project, id| project.item_mut(ItemId(id)).unwrap().as_media_mut().unwrap().clone();
    let mut five = media(&mut relinked, 5);
    set_file(&mut five.media, Path::new("/new/5.mov"));
    set_file(five.proxy.as_mut().unwrap(), Path::new("/new/5-proxy.mov"));
    *relinked.item_mut(ItemId(5)).unwrap().as_media_mut().unwrap() = five;
    session.save(&edited, &view, &relinked, &view).unwrap();
    assert_eq!((stored(5), stored(74)), (json!("/new/5.mov"), before.1.clone()));
    assert_eq!(fallbacks(&opened(&folder)), [(74, true, true)]);

    // A rename leaves the files where they were, and what the relink dropped stays dropped.
    let mut renamed = relinked.clone();
    for id in [5, 74] {
        renamed.item_mut(ItemId(id)).unwrap().name = "Renamed".into();
    }
    session.save(&relinked, &view, &renamed, &view).unwrap();
    assert_eq!(fallbacks(&opened(&folder)), [(74, true, true)]);
    assert_eq!(stored(74), before.1);

    let mut proxied = renamed.clone();
    set_file(proxied.item_mut(ItemId(74)).unwrap().as_media_mut().unwrap().proxy.as_mut().unwrap(), Path::new("/new/74-proxy.mov"));
    session.save(&renamed, &view, &proxied, &view).unwrap();
    assert_eq!(fallbacks(&opened(&folder)), [(74, true, false)]);

    session.save(&proxied, &view, &without(&proxied, ItemId(74)), &view).unwrap();
    assert!(opened(&folder).saved_media_paths.is_empty(), "nothing is kept for a deleted item");
}

#[test]
fn the_cut_a_move_keeps_has_its_media_fallbacks() {
    let (tmp, folder, mut session, project) = with_fallbacks();
    let view = ProjectView::default();
    let revision = session.revision().to_owned();
    let mut before = project;
    let cut = ItemId(73);
    for (n, relink) in [false, true].into_iter().enumerate() {
        let mut left = before.clone();
        trim(&mut left, cut, 7);
        if relink {
            set_file(&mut left.item_mut(ItemId(5)).unwrap().as_media_mut().unwrap().media, &tmp.path().join("new/5.mov"));
        }
        let mut after = before.clone();
        after.notes = format!("Save {n}");
        let departure = Departure { sequence: cut, source: BinId(0), destination: BinId(1), saved_source: &revision, cut: DepartureCut::Working(&left) };
        let transfers = TransferSave { departures: vec![departure], ..Default::default() };
        let snapshot = session.save_transfers(&before, &view, &after, &view, &transfers).unwrap().move_backups.remove(0).snapshot;
        let out = tmp.path().join(format!("rescued-{n}.fcproj"));
        rescue(&folder, &snapshot, cut.0, &out).unwrap();
        let rescued = filmcraft_format::decode(&fs::read(out).unwrap()).unwrap().project;
        assert_eq!((frame(&rescued, cut), fallbacks(&rescued)), (7, vec![(5, !relink, true)]), "of the media it plays");
        assert_eq!(fallbacks(&opened(&folder)), [(5, true, true), (74, true, true)]);
        before = after;
    }
}

#[test]
fn a_cut_whose_media_was_found_elsewhere_is_kept_with_the_new_fallback() {
    let (tmp, folder, mut session, mut project) = with_fallbacks();
    let view = ProjectView::default();
    let cut = ItemId(73);
    let revision = session.revision().to_owned();
    // A fallback path the editor has, and whether the cut plays that file.
    for (n, (id, plays)) in [(74, false), (5, true)].into_iter().enumerate() {
        let mut left = project.clone();
        let mut paths = opened(&folder).saved_media_paths[&ItemId(id)].clone();
        paths.media = Some(format!("/new/media/{id}.mov"));
        left.saved_media_paths.insert(ItemId(id), paths);
        let mut after = project.clone();
        after.notes = format!("Save {n}");
        let live = session.revision().to_owned();
        let departure = Departure { sequence: cut, source: BinId(0), destination: BinId(1), saved_source: &revision, cut: DepartureCut::Working(&left) };
        let transfers = TransferSave { departures: vec![departure], ..Default::default() };
        let snapshot = session.save_transfers(&project, &view, &after, &view, &transfers).unwrap().move_backups.remove(0).snapshot;
        assert_eq!(snapshot != live, plays);
        let out = tmp.path().join(format!("rescued-{n}.fcproj"));
        rescue(&folder, &snapshot, cut.0, &out).unwrap();
        let rescued = filmcraft_format::decode(&fs::read(out).unwrap()).unwrap().project;
        let saved = &rescued.saved_media_paths[&ItemId(5)];
        let media = if plays { "/new/media/5.mov" } else { "/old/media/5.mov" };
        assert_eq!((saved.media.as_deref(), saved.proxy.as_deref()), (Some(media), Some("/old/proxy/5.mov")));
        project = after;
    }
}

#[test]
fn an_edit_that_replaces_a_legacy_field_keeps_the_media_path_as_stored() {
    let mut doc: Value = serde_json::from_slice(&fixture("v1-edit.fcproj")).unwrap();
    doc["items"]["5"]["kind"]["Media"]["media"] = json!({"File": {"path": "media/5.mov"}});
    let (tmp, folder) = packed(&doc);
    let (mut session, Loaded { mut project, view, .. }) = open(&folder);
    let view = view.unwrap_or_default();
    let media = |project: &mut Project, change: &dyn Fn(&mut filmcraft_project::MediaClip)| {
        change(project.item_mut(ItemId(5)).unwrap().as_media_mut().unwrap());
    };
    media(&mut project, &|m| set_file(&mut m.media, &tmp.path().join("media/5.mov")));
    let stored = || read_json(&folder.join(hash(&manifest(&folder), "items", 5)))["kind"]["Media"].clone();
    let before = stored();
    assert!(before["info"].get("audio").is_some());

    let mut edited = project.clone();
    media(&mut edited, &|m| m.info.audio_streams.push(m.info.audio_streams[0].clone()));
    session.save(&project, &view, &edited, &view).unwrap();
    let after = stored();
    assert!(after["info"].get("audio").is_none(), "the field that replaced it is stored instead");
    assert_eq!(after["info"]["audio_streams"].as_array().unwrap().len(), 2);
    assert_eq!(after["media"], before["media"]);

    let mut relinked = edited.clone();
    media(&mut relinked, &|m| set_file(&mut m.media, Path::new("/new/5.mov")));
    session.save(&edited, &view, &relinked, &view).unwrap();
    assert_eq!(stored()["media"], json!({"File": {"path": "/new/5.mov"}}));
}

/// Cut is in the bin Cuts and Select in Selects; Master, beside the bins, plays Cut.
pub(super) struct Feature {
    _tmp: TempDir,
    pub(super) folder: PathBuf,
    pub(super) session: FolderSnapshot,
    pub(super) saved: Project,
    pub(super) cuts: BinId,
    pub(super) selects: BinId,
    pub(super) cut: ItemId,
    pub(super) master: ItemId,
}

impl Feature {
    pub(super) fn new() -> Self {
        let mut p = Project::new("Feature");
        let cuts = p.add_bin("Cuts", None);
        let selects = p.add_bin("Selects", None);
        let cut = p.new_sequence("Cut", Default::default(), 1, 1, Some(cuts));
        p.new_sequence("Select", Default::default(), 1, 1, Some(selects));
        let master = p.new_sequence("Master", Default::default(), 1, 1, None);
        let rate = FrameRate::FPS_24;
        let clip = p.make_track_item(cut, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(48)), rate).unwrap();
        p.sequence_mut(master).unwrap().video_tracks[0].items = vec![clip];
        let (tmp, folder) = packed(&serde_json::from_slice(&filmcraft_format::encode(&p, false)).unwrap());
        let (session, loaded) = open(&folder);
        assert_eq!(loaded.project, p);
        Self { _tmp: tmp, folder, session, saved: p, cuts, selects, cut, master }
    }

    fn try_save(&mut self, after: &Project, transfers: &TransferSave<'_>) -> io::Result<SaveResult> {
        let view = ProjectView::default();
        let result = self.session.save_transfers(&self.saved, &view, after, &view, transfers)?;
        assert_eq!((result.revision.as_str(), &opened(&self.folder)), (self.session.revision(), after));
        self.saved = after.clone();
        Ok(result)
    }

    pub(super) fn save(&mut self, after: &Project, transfers: &TransferSave<'_>) -> SaveResult {
        self.try_save(after, transfers).unwrap()
    }

    /// `sequence` moved from `source` to `destination` and trimmed to `frame`, as it is when only
    /// the destination is saved.
    fn arrival(&self, sequence: ItemId, source: BinId, destination: BinId, frame: i64) -> (Project, BinCopy) {
        let mut p = self.saved.clone();
        let copy = copied(&mut p, sequence);
        let entries = &mut p.root.find_bin_mut(source).unwrap().children;
        *entries.iter_mut().find(|entry| **entry == BinEntry::Item(sequence)).unwrap() = BinEntry::Item(copy);
        p.root.find_bin_mut(destination).unwrap().children.push(BinEntry::Item(sequence));
        trim(&mut p, sequence, frame);
        (p, BinCopy { bin: source.0, original: sequence.0, copy: copy.0 })
    }
}

/// A copy of `sequence`, in no bin yet.
fn copied(p: &mut Project, sequence: ItemId) -> ItemId {
    let copy = ItemId(p.alloc_id());
    let mut kept = p.item(sequence).unwrap().clone();
    (kept.id, kept.created, kept.name) = (copy, copy.0, format!("{} (Copy)", kept.name));
    kept.kind.reassign_ids(&mut || p.alloc_id());
    p.items.insert(copy, kept);
    copy
}

pub(super) fn trim(p: &mut Project, sequence: ItemId, frame: i64) {
    p.sequence_mut(sequence).unwrap().start_timecode = frame;
}

fn frame(p: &Project, sequence: ItemId) -> i64 {
    p.sequence(sequence).unwrap().start_timecode
}

fn copies(copies: &[BinCopy]) -> TransferSave<'_> {
    TransferSave { copies: copies.to_vec(), ..Default::default() }
}

/// `sequence` deleted from the project, its bin entry with it.
pub(super) fn without(p: &Project, sequence: ItemId) -> Project {
    let mut p = p.clone();
    p.root.remove_item(sequence);
    p.items.remove(&sequence);
    p
}

#[test]
fn saving_a_moves_destination_alone_keeps_the_source_bin_as_stored() {
    let mut f = Feature::new();
    let original = manifest(&f.folder);
    let (moved, copy) = f.arrival(f.cut, f.cuts, f.selects, 3);

    // Interrupted before it publishes, the move isn't there.
    let blocker = f.folder.join(f.session.revision());
    fs::create_dir(&blocker).unwrap();
    assert!(f.try_save(&moved, &copies(&[copy])).is_err());
    assert_eq!(opened(&f.folder), f.saved);
    fs::remove_dir(&blocker).unwrap();

    f.save(&moved, &copies(&[copy]));
    let disk = opened(&f.folder);
    let kept = ItemId(copy.copy);
    assert_eq!((disk.root.parent_of(f.cut), frame(&disk, f.cut)), (Some(f.selects), 3));
    assert_eq!((disk.root.parent_of(kept), frame(&disk, kept)), (Some(f.cuts), 0));
    assert_eq!(disk.item(kept).unwrap().name, "Cut (Copy)");
    assert_eq!(disk.sequence(f.master).unwrap().video_tracks[0].items[0].item, f.cut, "what plays the sequence follows it");
    let saved = manifest(&f.folder);
    assert_eq!(hash(&saved, "bins", f.cuts.0), hash(&original, "bins", f.cuts.0));
    assert!(saved["revision"]["bin_edits"].get(f.cuts.0.to_string()).is_none());

    // A standard project made of the folder has both, and is nothing new to it.
    let out = f.folder.with_file_name("out.fcproj");
    let revision = checkout(&f.folder, &out).unwrap();
    assert_eq!(filmcraft_format::decode(&fs::read(&out).unwrap()).unwrap().project, disk);
    assert_eq!(save(&f.folder, &revision, &out).unwrap(), revision);
    let rescued = f.folder.with_file_name("rescued.fcproj");
    rescue(&f.folder, &revision, kept.0, &rescued).unwrap();
    assert_eq!(frame(&filmcraft_format::decode(&fs::read(rescued).unwrap()).unwrap().project, kept), 0);

    // Another edit leaves it so, one to the copy included.
    let mut edited = f.saved.clone();
    edited.notes = "Moved".into();
    f.save(&edited, &TransferSave::default());
    assert_eq!(manifest(&f.folder)["copies"], saved["copies"]);
    trim(&mut edited, kept, 9);
    f.save(&edited, &TransferSave::default());
    let saved = manifest(&f.folder);
    assert_eq!(hash(&saved, "bins", f.cuts.0), hash(&original, "bins", f.cuts.0));
    // A copy edited past what would open again is refused like any sequence.
    let mut bad = edited.clone();
    bad.sequence_mut(kept).unwrap().settings.width = 0;
    assert!(f.try_save(&bad, &TransferSave::default()).is_err());

    // Saving the source bin's side ends it.
    f.save(&without(&edited, kept), &TransferSave::default());
    let saved = manifest(&f.folder);
    assert!(saved.get("copies").is_none());
    assert_ne!(hash(&saved, "bins", f.cuts.0), hash(&original, "bins", f.cuts.0));
}

#[test]
fn a_kept_copy_can_move_on_and_its_original_come_back() {
    let mut f = Feature::new();
    let mut with_bin = f.saved.clone();
    let third = with_bin.add_bin("Third", None);
    f.save(&with_bin, &TransferSave::default());
    let original = manifest(&f.folder);
    let (moved, first) = f.arrival(f.cut, f.cuts, f.selects, 3);
    f.save(&moved, &copies(&[first]));

    let (moved, second) = f.arrival(ItemId(first.copy), f.cuts, third, 5);
    f.save(&moved, &copies(&[second]));
    let saved = manifest(&f.folder);
    assert_eq!(hash(&saved, "bins", f.cuts.0), hash(&original, "bins", f.cuts.0));
    assert_eq!([f.cut, ItemId(first.copy), ItemId(second.copy)].map(|id| frame(&f.saved, id)), [3, 5, 0]);

    // The entry the copy stands for is taken again: both are in the bin, so it's stored as it reads.
    let mut back = f.saved.clone();
    back.move_to_bin(&[f.cut], Some(f.cuts)).unwrap();
    f.save(&back, &TransferSave::default());
    assert!(manifest(&f.folder).get("copies").is_none());
}

#[test]
fn a_copy_that_shares_ids_with_another_cut_is_refused() {
    let mut f = Feature::new();
    let (moved, copy) = f.arrival(f.cut, f.cuts, f.selects, 3);
    let live = manifest(&f.folder);
    // of the cut it was made from, or of one that isn't moving
    for other in [f.cut, f.master] {
        let mut bad = moved.clone();
        bad.items.get_mut(&ItemId(copy.copy)).unwrap().kind = bad.item(other).unwrap().kind.clone();
        assert_eq!(f.try_save(&bad, &copies(&[copy])).err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert_eq!(manifest(&f.folder), live);
    }
    // of another copy
    let mut both = moved.clone();
    let second = BinCopy { copy: both.alloc_id(), ..copy };
    let mut twin = both.item(ItemId(copy.copy)).unwrap().clone();
    (twin.id, twin.created) = (ItemId(second.copy), second.copy);
    both.items.insert(twin.id, twin);
    both.root.find_bin_mut(f.cuts).unwrap().children.push(BinEntry::Item(ItemId(second.copy)));
    assert!(f.try_save(&both, &copies(&[copy, second])).is_err());
    assert_eq!(manifest(&f.folder), live);

    f.save(&moved, &copies(&[copy]));
}

/// The ids a folder reads up to: an edit that names one past them isn't saved, as it wouldn't open.
#[test]
fn an_edit_that_uses_up_the_ids_is_refused() {
    let mut f = Feature::new();
    let live = manifest(&f.folder);
    let view = ProjectView::default();
    let range = TimeRange::new(Tick::ZERO, Tick(1));
    for (parent, opens) in [(Project::MAX_NEXT_ID, false), (u64::MAX, false), (Project::MAX_NEXT_ID - 1, true)] {
        // a deleted source leaves its id behind like this
        let mut after = f.saved.clone();
        after.add_item("Sub", Label::Iris, ItemKind::Subclip { parent: ItemId(parent), range, restrict_trims: false }, None);
        assert_eq!(f.session.save(&f.saved, &view, &after, &view).is_ok(), opens, "{parent}");
        assert_eq!(manifest(&f.folder) != live, opens);
        opened(&f.folder);
    }
}

#[test]
fn two_copies_for_one_entry_still_reopen() {
    let mut f = Feature::new();
    let (moved, first) = f.arrival(f.cut, f.cuts, f.selects, 3);
    f.save(&moved, &copies(&[first]));
    // Back in its bin and out again before a save: the bin keeps a second cut.
    let mut p = f.saved.clone();
    let second = BinCopy { copy: copied(&mut p, f.cut).0, ..first };
    p.root.find_bin_mut(f.cuts).unwrap().children.push(BinEntry::Item(ItemId(second.copy)));
    trim(&mut p, f.cut, 6);
    f.save(&p, &copies(&[second]));
}

#[test]
fn a_departure_that_could_not_be_rescued_is_refused() {
    let mut f = Feature::new();
    let revision = f.session.revision().to_owned();
    let (before, live) = (f.saved.clone(), manifest(&f.folder));
    let mut removed = before.clone();
    removed.root.remove_item(f.cut);
    let (cut, source, destination) = (f.cut, f.cuts, f.selects);
    let departure = || Departure { sequence: cut, source, destination, saved_source: &revision, cut: DepartureCut::Working(&before) };
    let nowhere = "0".repeat(64);
    let mut unsaved = before.clone();
    let new = unsaved.new_sequence("New", Default::default(), 1, 1, Some(source));
    for bad in [
        Departure { sequence: new, cut: DepartureCut::Working(&unsaved), ..departure() },
        Departure { destination: source, ..departure() },
        Departure { sequence: ItemId(999), ..departure() },
        Departure { saved_source: &nowhere, ..departure() },
        Departure { saved_source: "older", ..departure() },
        Departure { cut: DepartureCut::Archived(&nowhere), ..departure() },
    ] {
        let transfers = TransferSave { departures: vec![bad], ..Default::default() };
        assert!(f.try_save(&removed, &transfers).is_err());
        assert_eq!(manifest(&f.folder), live);
    }
    f.save(&removed, &TransferSave { departures: vec![departure()], ..Default::default() });
}

#[test]
fn bins_nest_as_deep_as_reopens() {
    let mut f = Feature::new();
    let mut p = f.saved.clone();
    let mut parent = None;
    for depth in 0..100 {
        let live = manifest(&f.folder);
        parent = Some(p.add_bin("Deeper", parent));
        p.move_to_bin(&[f.cut], parent).unwrap();
        // what it saves, it reopened
        if f.try_save(&p, &TransferSave::default()).is_err() {
            assert!(depth > 0);
            assert_eq!(manifest(&f.folder), live);
            return;
        }
    }
    panic!("no limit");
}

#[test]
fn saving_a_moves_source_alone_keeps_the_cut_that_left() {
    let mut f = Feature::new();
    let original = f.session.revision().to_owned();
    // Trimmed, dragged out, trimmed again; then the bin it left is saved.
    let mut left = f.saved.clone();
    trim(&mut left, f.cut, 2);
    let mut removed = f.saved.clone();
    removed.root.remove_item(f.cut);
    let departure = |cut| Departure { sequence: f.cut, source: f.cuts, destination: f.selects, saved_source: &original, cut };
    let departed = |cut| TransferSave { departures: vec![departure(cut)], ..Default::default() };
    let (cut, folder) = (f.cut, f.folder.clone());
    let transfers = departed(DepartureCut::Working(&left));
    let view = ProjectView::default();
    let result = f.session.save_transfers(&f.saved, &view, &removed, &view, &transfers).unwrap();
    assert_eq!(opened(&folder), removed);
    assert_eq!(frame(&removed, cut), 0, "unfiled, as last saved");
    let [backup] = result.move_backups.as_slice() else { panic!("{result:?}") };
    assert_eq!((backup.sequence, backup.source, backup.destination, &backup.saved_source), (cut.0, f.cuts.0, f.selects.0, &original));
    let snapshot = backup.snapshot.clone();
    let listed = || {
        let mut listed = Vec::new();
        move_backups(&folder, |number, backup| {
            listed.push((number, backup.snapshot.clone()));
            Ok(())
        })
        .unwrap();
        listed
    };
    assert_eq!(listed(), [(1, snapshot.clone())]);
    // Both the cut as it left and the one saved before that can be rescued.
    for (n, (revision, expected)) in [(&snapshot, 2), (&original, 0)].into_iter().enumerate() {
        let out = folder.with_file_name(format!("rescued-{n}.fcproj"));
        rescue(&folder, revision, cut.0, &out).unwrap();
        assert_eq!(frame(&filmcraft_format::decode(&fs::read(out).unwrap()).unwrap().project, cut), expected);
    }

    // A save of something else keeps nothing more, and one with nothing to save reports nothing.
    let mut noted = removed.clone();
    noted.notes = "Later".into();
    assert!(f.session.save(&removed, &view, &noted, &view).unwrap().move_backups.is_empty());
    assert!(f.session.save(&noted, &view, &noted, &view).unwrap().move_backups.is_empty());
    assert_eq!(listed(), [(1, snapshot.clone())]);

    // The other side, saved later, relies on that cut: it's refused while the cut is damaged.
    let mut arrived = noted.clone();
    arrived.root.find_bin_mut(f.selects).unwrap().children.push(BinEntry::Item(cut));
    let transfers = departed(DepartureCut::Archived(&snapshot));
    let live = manifest(&folder);
    let good = fs::read(folder.join(&snapshot)).unwrap();
    fs::write(folder.join(&snapshot), b"damaged").unwrap();
    assert!(f.session.save_transfers(&noted, &view, &arrived, &view, &transfers).is_err());
    assert_eq!(manifest(&folder), live);
    fs::write(folder.join(&snapshot), good).unwrap();
    let record = folder.join(hash(&read_json(&folder.join(&snapshot)), "items", cut.0));
    let good = fs::read(&record).unwrap();
    fs::write(&record, b"damaged").unwrap();
    assert!(f.session.save_transfers(&noted, &view, &arrived, &view, &transfers).is_err());
    assert_eq!(manifest(&folder), live);
    fs::write(&record, good).unwrap();
    f.session.save_transfers(&noted, &view, &arrived, &view, &transfers).unwrap();

    let (restored, _) = restore_copy(&folder, f.session.revision(), &snapshot, cut.0).unwrap();
    let disk = opened(&folder);
    assert_eq!((frame(&disk, ItemId(restored)), frame(&disk, cut)), (2, 0));
    assert_eq!(listed().len(), 2);
}

#[test]
fn a_cut_that_left_as_it_was_saved_is_the_revision_that_has_it() {
    for dangling in [false, true] {
        let mut f = Feature::new();
        if dangling {
            // The item a clip plays was deleted, and the clip stayed.
            f.save(&without(&f.saved.clone(), f.cut), &TransferSave::default());
        }
        let revision = f.session.revision().to_owned();
        let before = f.saved.clone();
        let mut removed = before.clone();
        removed.root.remove_item(f.master);
        let root = removed.root.id;
        let departures =
            vec![Departure { sequence: f.master, source: root, destination: f.selects, saved_source: &revision, cut: DepartureCut::Working(&before) }];
        let result = f.save(&removed, &TransferSave { departures, ..Default::default() });
        assert_eq!(result.move_backups[0].snapshot, revision);

        // Edited since, it's written out, whether or not all it plays is there.
        let mut left = f.saved.clone();
        trim(&mut left, f.master, 7);
        let mut named = f.saved.clone();
        named.notes = "Again".into();
        let departures =
            vec![Departure { sequence: f.master, source: root, destination: f.selects, saved_source: &revision, cut: DepartureCut::Working(&left) }];
        let snapshot = f.save(&named, &TransferSave { departures, ..Default::default() }).move_backups.remove(0).snapshot;
        assert_ne!(snapshot, revision);
        let out = f.folder.with_file_name("rescued.fcproj");
        rescue(&f.folder, &snapshot, f.master.0, &out).unwrap();
        let rescued = filmcraft_format::decode(&fs::read(out).unwrap()).unwrap().project;
        assert_eq!((frame(&rescued, f.master), rescued.item(f.cut).is_some()), (7, !dangling));
    }
}

#[test]
fn a_cut_whose_deleted_source_came_back_is_not_restored_to_play_it() {
    let mut f = Feature::new();
    let whole = f.saved.clone();
    let deleted = without(&whole, f.cut);
    f.save(&deleted, &TransferSave::default());
    let offline = f.session.revision().to_owned();
    f.save(&whole, &TransferSave::default());
    let live = manifest(&f.folder);
    let error = restore_copy(&f.folder, f.session.revision(), &offline, f.master.0).unwrap_err().to_string();
    assert!(error.contains(&format!("dependency item {}", f.cut.0)), "{error}");
    assert_eq!(manifest(&f.folder), live);
    rescue(&f.folder, &offline, f.master.0, &f.folder.with_file_name("rescued.fcproj")).unwrap();

    // Deleted again, the cut is as it was.
    f.save(&deleted, &TransferSave::default());
    restore_copy(&f.folder, f.session.revision(), &offline, f.master.0).unwrap();
}

#[test]
fn a_manifest_whose_copies_do_not_add_up_is_refused() {
    let mut f = Feature::new();
    let (moved, copy) = f.arrival(f.cut, f.cuts, f.selects, 3);
    f.save(&moved, &copies(&[copy]));
    let good = manifest(&f.folder);
    let refuse = |change: &dyn Fn(&mut Value)| {
        let mut bad = good.clone();
        change(&mut bad);
        write_doc(&f.folder.join(ROOT), &bad);
        assert_eq!(FolderSnapshot::open(&f.folder.join(ROOT)).err().unwrap().kind(), io::ErrorKind::InvalidData);
    };
    refuse(&|m| m["copies"][0]["bin"] = json!(999));
    refuse(&|m| m["copies"][0]["original"] = json!(copy.copy));
    refuse(&|m| m["copies"][0]["original"] = json!(999));
    refuse(&|m| m["copies"][0]["copy"] = json!(999));
    refuse(&|m| m["copies"] = json!([m["copies"][0], m["copies"][0]]));
    // as an older build refuses the fields it doesn't know
    refuse(&|m| m["newer"] = json!([]));
    refuse(&|m| m["revision"]["newer"] = json!([]));
    write_doc(&f.folder.join(ROOT), &good);
    open(&f.folder);
}

#[test]
fn direct_read_matches_normal_repairs_and_retains_unfiled_items_after_edit() {
    let mut doc = current();
    doc["project"]["next_id"] = json!(1);
    doc["view"] = json!({"open_sequences": "bad"});
    let (_tmp, folder) = packed(&doc);
    let (mut session, loaded) = open(&folder);
    let copy = folder.join("standard.fcproj");
    unpack(&folder, &copy).unwrap();
    let expected = filmcraft_format::decode(&fs::read(copy).unwrap()).unwrap();
    assert!(loaded.view.is_none());
    assert_eq!(loaded.generator, expected.generator);
    assert_eq!(loaded.project, expected.project);
    assert!(loaded.project.next_id > 88);
    let mut edited = loaded.project.clone();
    edited.sequence_mut(ItemId(21)).unwrap().start_timecode = 24;
    let view = ProjectView::default();
    session.save(&loaded.project, &view, &edited, &view).unwrap();
    assert_eq!(opened(&folder), edited);
    assert!(edited.item(ItemId(74)).is_some());
}

#[test]
fn unavailable_item_allows_rescue_but_never_gives_a_partial_writer() {
    use filmcraft_format::project_folder::FolderRead;
    for missing in [true, false] {
        let (tmp, folder) = packed(&current());
        let root = folder.join(ROOT);
        let original = fs::read(&root).unwrap();
        let (mut session, loaded) = open(&folder);
        let path = folder.join(hash(&manifest(&folder), "items", 74));
        if missing {
            fs::remove_file(path).unwrap();
        } else {
            fs::write(path, b"damaged").unwrap();
        }
        let FolderRead::Incomplete { available, unavailable, revision, root: tree } = FolderSnapshot::read(&root).unwrap() else {
            panic!("partial project became writable")
        };
        assert_eq!(revision, session.revision());
        assert_eq!(tree, loaded.project.root);
        assert_eq!(available.keys().map(|id| id.0).collect::<Vec<_>>(), [5, 21, 73]);
        assert_eq!(unavailable.keys().map(|id| id.0).collect::<Vec<_>>(), [74]);
        let error = FolderSnapshot::open(&root).err().unwrap().to_string();
        assert!(error.contains("item 74"), "{error}");
        let out = tmp.path().join("rescued.fcproj");
        rescue(&folder, &revision, 73, &out).unwrap();
        let recovered = filmcraft_format::decode(&fs::read(&out).unwrap()).unwrap();
        assert!(recovered.project.item(ItemId(73)).is_some());
        assert!(save(&folder, &revision, &out).is_err());
        let mut edited = loaded.project.clone();
        edited.items.remove(&ItemId(74));
        let view = ProjectView::default();
        assert!(session.save(&loaded.project, &view, &edited, &view).is_err());
        assert_eq!(fs::read(&root).unwrap(), original);
    }
}

#[test]
fn damaged_items_with_matching_hashes_are_isolated_but_directory_errors_are_fatal() {
    use filmcraft_format::project_folder::FolderRead;
    let (_tmp, folder) = packed(&current());
    let root = folder.join(ROOT);
    let mut m = manifest(&folder);
    let mut bad_media = read_json(&folder.join(hash(&m, "items", 5)));
    bad_media["kind"]["Media"]["info"]["video"]["width"] = json!(1_000_000);
    let wrong_id = hash(&m, "items", 21);
    let put = |bytes: &[u8]| {
        let name = format!("{:x}", Sha256::digest(bytes));
        fs::write(folder.join(&name), bytes).unwrap();
        name
    };
    for row in m["items"].as_array_mut().unwrap() {
        match row[0].as_u64().unwrap() {
            5 => row[1] = json!(put(&serde_json::to_vec(&bad_media).unwrap())),
            74 => row[1] = json!(put(b"{")),
            73 => row[1] = json!(wrong_id),
            _ => {}
        }
    }
    write_doc(&root, &m);
    let FolderRead::Incomplete { available, unavailable, .. } = FolderSnapshot::read(&root).unwrap() else { panic!("accepted invalid records") };
    assert_eq!(available.keys().map(|id| id.0).collect::<Vec<_>>(), [21]);
    assert_eq!(unavailable.len(), 3);
    assert!(unavailable[&ItemId(5)].contains("media"), "{unavailable:?}");
    assert!(unavailable[&ItemId(73)].contains("identity"));
    let dup = m["items"][0].clone();
    m["items"].as_array_mut().unwrap().push(dup);
    write_doc(&root, &m);
    assert!(FolderSnapshot::read(&root).is_err());
    m["items"].as_array_mut().unwrap().pop();
    m["items"].as_array_mut().unwrap().pop();
    write_doc(&root, &m);
    assert!(FolderSnapshot::read(&root).is_err());
}
