//! An editor's open project folder: the revision it last read or saved, and saving what changed
//! since as the next one.
mod direct;

use super::moves::{self, BinCopy, MoveBackup, Side};
use super::{
    FORMAT, MANIFEST_LIMIT, Manifest, ROOT, assemble, check_hash, check_manifest, check_record_count, digest, invalid, load_payload, materialize, overlay,
    read_member, read_records, recovery, retention, revisions,
};
use crate::{FORMAT_ID, Loaded, MAX_PROJECT_BYTES, SCHEMA_VERSION};
use craft_fcproj_format::{EnvelopeOut, records::ProjectRecords};
use filmcraft_project::{Bin, BinEntry, BinId, ItemId, ItemKind, Project, ProjectItem, ProjectView, SavedMediaPaths};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::collections::btree_map::{BTreeMap, Entry};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use std::{fs, io};

/// Deeper bins than this don't read back: each nests three levels in a standard document, and the
/// JSON reader takes 128.
const MAX_BIN_DEPTH: usize = 40;
/// More than the JSON that joins one record to the others in a standard document.
pub(super) const JOIN_BYTES: u64 = 64;

/// The revision of a project folder that an editor last opened or saved.
pub struct FolderSnapshot {
    manifest: PathBuf,
    revision: String,
    /// The revision's records as they were verified, so a save reads again only those that changed
    /// on disk.
    files: BTreeMap<String, FileStamp>,
    /// The schema the records are stored in.
    schema: u32,
    /// The fallback media paths stored in the folder ([`Project::saved_media_paths`]), which
    /// an editor takes out of the project it opens.
    saved_media_paths: BTreeMap<ItemId, SavedMediaPaths>,
    /// The item creation stamps the loader normalized: original stamp by item id, so their stored
    /// records are rewritten on the first save.
    normalized_created: BTreeMap<ItemId, u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileStamp {
    // SMB can deliver the final write timestamps just after a file is copied.
    // Accept a new stamp only after checking the content again under a stable stamp.
    fn confirm_open(&mut self, folder: &Path, hash: &str, remaining: &mut u64) -> io::Result<()> {
        let path = folder.join(hash);
        let current = Self::read(&path)?;
        if *self != current {
            super::read_payload(folder, hash, remaining)?;
            if Self::read(&path)? != current {
                return Err(invalid("project records changed during open"));
            }
            *self = current;
        }
        Ok(())
    }

    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(invalid(format!("expected a regular file at {}", path.display())));
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

/// What a save published.
#[derive(Debug)]
pub struct SaveResult {
    /// The live revision, the same as before when nothing changed.
    pub revision: String,
    /// Bytes written, in records and manifests.
    pub bytes: u64,
    /// The cuts this save kept, one for each [`Departure`].
    pub move_backups: Vec<MoveBackup>,
}

/// A sequence that left a bin, whose cut as it left must stay recoverable.
pub struct Departure<'a> {
    pub sequence: ItemId,
    pub source: BinId,
    pub destination: BinId,
    /// The revision that last saved the sequence in `source`.
    pub saved_source: &'a str,
    pub cut: DepartureCut<'a>,
}

/// The cut of a [`Departure`] as it left its bin.
pub enum DepartureCut<'a> {
    /// The project as it was then. The save keeps the sequence and what it needs.
    Working(&'a Project),
    /// What an earlier save kept ([`MoveBackup::snapshot`]).
    Archived(&'a str),
}

/// What a save publishes of sequences moved between bins.
#[derive(Default)]
pub struct TransferSave<'a> {
    /// For a destination saved alone: the source bin's entry, and the new id of the cut it keeps.
    /// The saved project has the copy already, as an item and in place of the entry. The copy's
    /// tracks, clips and the rest need new ids too ([`ItemKind::reassign_ids`]).
    pub copies: Vec<BinCopy>,
    /// For a source bin saved: the sequences that left it.
    pub departures: Vec<Departure<'a>>,
    /// For each sequence moved out of a bin that isn't saved yet, the revision that last saved it
    /// there ([`Departure::saved_source`]), for [`super::clean_up`] to keep. `None` leaves those
    /// of the last save.
    pub pending_sources: Option<BTreeSet<String>>,
}

/// Only a complete, validated project can acquire a writable snapshot. An incomplete
/// inventory is for inspecting and rescuing individual cuts, never for saving as a project.
pub enum FolderRead {
    Complete(Box<(FolderSnapshot, Loaded)>),
    Incomplete { revision: String, root: Bin, available: BTreeMap<ItemId, ProjectItem>, unavailable: BTreeMap<ItemId, String> },
}

impl FolderSnapshot {
    /// Open the folder whose manifest, named [`ROOT`], is at `path`, checking every record. Media
    /// paths in the project are as stored, relative to `path`.
    pub fn open(path: &Path) -> io::Result<(Self, Loaded)> {
        match Self::read(path)? {
            FolderRead::Complete(pair) => Ok(*pair),
            FolderRead::Incomplete { unavailable, .. } => {
                let examples = unavailable.iter().take(3).map(|(id, why)| format!("item {}: {why}", id.0)).collect::<Vec<_>>().join(", ");
                Err(invalid(format!("Unavailable project items ({} total) — {examples}. Use project_folder inspect for recovery.", unavailable.len())))
            }
        }
    }

    /// Read the same revision as [Self::open], also exposing intact records if individual
    /// current-schema items are unavailable. Older schemas need whole-document migration.
    pub fn read(path: &Path) -> io::Result<FolderRead> {
        let mut path = std::path::absolute(path)?;
        if path.file_name().is_none_or(|name| name != ROOT) {
            // Saving always publishes ROOT. A case variant must name that very
            // directory entry, never a distinct file or a link to the manifest.
            if path.file_name().is_none_or(|name| !name.eq_ignore_ascii_case(ROOT))
                || !path.symlink_metadata()?.is_file()
                || path.canonicalize()? != path.with_file_name(ROOT).canonicalize()?
            {
                return Err(invalid(format!("expected {ROOT}")));
            }
            path.set_file_name(ROOT);
        }
        let folder = folder_of(&path)?;
        let bytes = read_member(&path, MANIFEST_LIMIT)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        check_manifest(&manifest)?;
        let mut files = BTreeMap::new();
        for hash in std::iter::once(&manifest.envelope).chain(manifest.bins.iter().map(|(_, h)| h)) {
            check_hash(hash)?;
            files.insert(hash.clone(), FileStamp::read(&folder.join(hash))?);
        }
        let mut unavailable = BTreeMap::new();
        let loaded = direct::read(folder, &manifest, &mut files, &mut unavailable)?;
        let mut remaining = MAX_PROJECT_BYTES;
        for (hash, stamp) in &mut files {
            stamp.confirm_open(folder, hash, &mut remaining)?;
        }
        if read_member(&path, MANIFEST_LIMIT)? != bytes {
            return Err(invalid("project revision changed during open"));
        }
        let revision = digest(&bytes);
        if !unavailable.is_empty() {
            return Ok(FolderRead::Incomplete { revision, root: loaded.project.root, available: loaded.project.items, unavailable });
        }
        let saved_media_paths = loaded.project.saved_media_paths.clone();
        let normalized_created = loaded.normalized_created.clone();
        let snapshot = Self { revision, files, schema: loaded.schema_version, saved_media_paths, normalized_created, manifest: path };
        Ok(FolderRead::Complete(Box::new((snapshot, loaded))))
    }

    /// Directory of the verified manifest, independent of the caller's current directory.
    pub fn directory(&self) -> io::Result<&Path> {
        folder_of(&self.manifest)
    }

    /// The digest of the revision last opened or saved.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Take the writer lock and check that this is still the live revision and that its records
    /// are whole.
    fn lock(&self) -> io::Result<Locked> {
        let folder = folder_of(&self.manifest)?;
        let guard = revisions::writer(folder)?;
        let (bytes, manifest) = revisions::read_base(folder, &self.revision)?;
        check_manifest(&manifest)?;
        let mut writer = RecordWriter { folder: folder.to_owned(), files: self.files.clone(), bytes: 0 };
        for hash in manifest.hashes() {
            writer.verify(hash)?;
        }
        Ok(Locked { _guard: guard, bytes, manifest, writer })
    }

    /// Run `action`, such as discarding a bin's changes, with other writers locked out and this
    /// still the live revision.
    pub fn while_current<T>(&self, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let _locked = self.lock()?;
        action()
    }

    /// Save the changes from `before`, the project last opened or saved, to `after` as the next
    /// revision. Unchanged records are neither encoded nor written. With an error nothing is
    /// saved, and this stays the revision it was.
    ///
    /// To save some of an editor's changes, such as one bin's, make `after` a copy of `before`
    /// with only those.
    ///
    /// A media path that didn't change stays as stored, so `before` can hold the resolved path of
    /// a relative one. A path that changed is stored as `after` has it.
    pub fn save(&mut self, before: &Project, before_view: &ProjectView, after: &Project, after_view: &ProjectView) -> io::Result<SaveResult> {
        self.save_transfers(before, before_view, after, after_view, &TransferSave::default())
    }

    /// [`Self::save`], publishing one side of the sequence moves `transfers`.
    pub fn save_transfers(
        &mut self,
        before: &Project,
        before_view: &ProjectView,
        after: &Project,
        after_view: &ProjectView,
        transfers: &TransferSave<'_>,
    ) -> io::Result<SaveResult> {
        let Locked { _guard, bytes: prior_bytes, manifest: prior, mut writer } = self.lock()?;
        let stored = self.saved_media_paths.keys().chain(after.saved_media_paths.keys());
        let saved_media_paths = self.media_paths_after(before, after, stored.copied());
        let stored_sources = prior.revision.as_ref().map(|r| &r.pending_sources).cloned().unwrap_or_default();
        let pending_sources = transfers.pending_sources.clone().unwrap_or_else(|| stored_sources.clone());
        // A version that a cleanup could retire before the next save has to be named now.
        let no_new_sources = pending_sources.is_subset(&stored_sources);
        // Upgrading writes records, so look for nothing to save first.
        if self.schema < SCHEMA_VERSION
            && self.normalized_created.is_empty()
            && transfers.copies.is_empty()
            && transfers.departures.is_empty()
            && no_new_sources
            && saved_media_paths == self.saved_media_paths
            && before_view == after_view
            && before == after
        {
            return Ok(SaveResult { revision: self.revision.clone(), bytes: 0, move_backups: Vec::new() });
        }
        moves::check_copies(after, &transfers.copies)?;
        crate::next_id(after).map_err(invalid)?; // or it wouldn't open again
        // Records in two schemas would read as the older one. Bring all of them up first.
        let base = if self.schema < SCHEMA_VERSION { writer.upgrade(&prior)? } else { prior.clone() };
        let mut cuts = BTreeMap::new();
        let backups = transfers.departures.iter().map(|d| writer.backup(&base, self, before, d, &mut cuts)).collect::<io::Result<Vec<_>>>()?;
        let mut next = base.clone();
        writer.save_bins(&base, &mut next, before, after, &transfers.copies)?;
        writer.save_items(&base, &mut next, before, after, &self.normalized_created)?;
        let old = (metadata(before, self.saved_media_paths.clone()), before_view, before);
        let new = (metadata(after, saved_media_paths.clone()), after_view, after);
        next.envelope = writer.save_metadata(&base.envelope, old, new)?;

        if next.same_records(&base) && backups.is_empty() && no_new_sources {
            return Ok(SaveResult { revision: self.revision.clone(), bytes: writer.bytes, move_backups: backups });
        }
        writer.check_size(&next)?;
        let mut bytes = writer.bytes;
        let changes = revisions::Changes { moves: backups.clone(), bins: retention::changed_bins(before, &base, &next), pending_sources };
        let (revision, saved) = revisions::commit(&writer.folder, (&prior_bytes, &prior), next, changes, |path, data| {
            revisions::publish(path, data)?;
            bytes += data.len() as u64;
            Ok(())
        })?;
        writer.files.retain({
            let live: BTreeSet<_> = saved.hashes().collect();
            move |hash, _| live.contains(hash)
        });
        self.files = writer.files;
        self.schema = SCHEMA_VERSION;
        self.normalized_created.clear();
        self.saved_media_paths = saved_media_paths;
        self.revision.clone_from(&revision);
        Ok(SaveResult { revision, bytes, move_backups: backups })
    }

    /// The fallback media paths to store for the items `ids`.
    fn media_paths_after(&self, before: &Project, after: &Project, ids: impl IntoIterator<Item = ItemId>) -> BTreeMap<ItemId, SavedMediaPaths> {
        ids.into_iter().filter_map(|id| Some((id, self.media_path_after(before, after, id)?))).collect()
    }

    /// The fallback media paths to store for the item `id`: those `after` has, or those stored for
    /// a file that is the same one in `before` and `after`. For another, the stored path can be the
    /// file it was relinked from.
    fn media_path_after(&self, before: &Project, after: &Project, id: ItemId) -> Option<SavedMediaPaths> {
        let mut saved = after.saved_media_paths.get(&id).cloned().unwrap_or_default();
        // A relink can replace just one side. Retain the other side's fallback.
        if let Some(previous) = self.saved_media_paths.get(&id)
            && let [Some(old), Some(new)] = [before, after].map(|project| project.item(id).and_then(ProjectItem::as_media))
        {
            if saved.media.is_none() && old.media == new.media {
                saved.media.clone_from(&previous.media);
            }
            if saved.proxy.is_none() && old.proxy == new.proxy {
                saved.proxy.clone_from(&previous.proxy);
            }
        }
        (saved != SavedMediaPaths::default()).then_some(saved)
    }
}

fn folder_of(manifest: &Path) -> io::Result<&Path> {
    manifest.parent().ok_or_else(|| invalid("missing project folder"))
}

/// The live revision under the writer lock.
struct Locked {
    _guard: fs::File,
    bytes: Vec<u8>,
    manifest: Manifest,
    writer: RecordWriter,
}

/// The digest of each item's record.
fn stored_items(manifest: &Manifest) -> BTreeMap<u64, &str> {
    manifest.items.iter().map(|(id, hash)| (*id, hash.as_str())).collect()
}

struct RecordWriter {
    folder: PathBuf,
    files: BTreeMap<String, FileStamp>,
    bytes: u64,
}

impl RecordWriter {
    /// Check that the record `hash` is whole, unless it's the file already checked.
    fn verify(&mut self, hash: &str) -> io::Result<()> {
        check_hash(hash)?;
        let path = self.folder.join(hash);
        let stamp = FileStamp::read(&path)?;
        if self.files.get(hash) != Some(&stamp) {
            if digest(&read_member(&path, MAX_PROJECT_BYTES)?) != hash {
                return Err(invalid(format!("damaged project record {hash}")));
            }
            if FileStamp::read(&path)? != stamp {
                return Err(invalid(format!("project record changed during save {hash}")));
            }
            self.files.insert(hash.to_owned(), stamp);
        }
        Ok(())
    }

    /// Write `value` as a record, unless the folder has it.
    fn put(&mut self, value: &Value) -> io::Result<String> {
        let bytes = serde_json::to_vec(value)?;
        let hash = digest(&bytes);
        let path = self.folder.join(&hash);
        if revisions::has_member(&path)? {
            self.verify(&hash)?;
        } else {
            revisions::publish(&path, &bytes)?;
            self.bytes += bytes.len() as u64;
            self.files.insert(hash.clone(), FileStamp::read(&path)?);
        }
        Ok(hash)
    }

    /// Write the edit of a `stored` record from `old` to `new`, with whatever else the record holds.
    /// `read` is the project reader for it, and `typed` is what `old` and `new` encode.
    fn put_edit<T: PartialEq>(
        &mut self,
        stored: &str,
        (old, new): (&Value, &Value),
        typed: (&T, &T),
        read: impl Fn(&Value) -> Option<T>,
    ) -> io::Result<String> {
        if digest(&serde_json::to_vec(old)?) == stored {
            return self.put(new); // the record holds nothing else
        }
        let mut budget = MAX_PROJECT_BYTES;
        let raw = load_payload(&self.folder, stored, &mut budget)?;
        let merged = overlay::merge(&raw, old, new);
        // A field kept beside the one that replaced it can make the record unreadable (an `audio`
        // beside its newer `audio_streams`), or read as something else. Then the edit counts for
        // more. Where the record didn't read as `old` to begin with (the editor resolved a
        // relative path), the merge isn't expected to read as `new`.
        let faithful = match read(&merged) {
            Some(reread) => reread == *typed.1 || read(&raw).as_ref() != Some(typed.0),
            None => false,
        };
        if faithful { self.put(&merged) } else { self.put(&with_stored_paths(&raw, old, new)) }
    }

    /// Rewrite the records of `prior`, stored in an older schema, in this build's.
    fn upgrade(&mut self, prior: &Manifest) -> io::Result<Manifest> {
        let document = read_records(&self.folder, prior)?.into_document().map_err(invalid)?;
        let records = ProjectRecords::split(&serde_json::to_vec(&document)?).map_err(invalid)?;
        let mut bytes = 0;
        let upgraded = materialize(&self.folder, records, |path, data| {
            if !revisions::has_member(path)? {
                revisions::publish(path, data)?;
                bytes += data.len() as u64;
            }
            Ok(())
        })?;
        self.bytes += bytes;
        for hash in upgraded.hashes() {
            self.verify(hash)?;
        }
        Ok(upgraded)
    }

    fn save_bins(&mut self, base: &Manifest, next: &mut Manifest, before: &Project, after: &Project, copies: &[BinCopy]) -> io::Result<()> {
        let (mut old, mut new) = (bin_records(before)?, bin_records(after)?);
        check_record_count(new.len(), after.items.len())?;
        next.copies = surviving_copies(&base.copies, copies, &new);
        // Compare each bin as stored, so a bin whose only change is a copy's id isn't rewritten.
        moves::rename_entries(&mut old, &base.copies, Side::Stored)?;
        moves::rename_entries(&mut new, &next.copies, Side::Stored)?;
        let stored: BTreeMap<_, _> = base.bins.iter().map(|(id, hash)| (*id, hash.as_str())).collect();
        next.bins = Vec::with_capacity(new.len());
        for (id, bin) in &new {
            let hash = match (stored.get(id), old.get(id)) {
                (Some(hash), Some(old)) if old == bin => (*hash).to_owned(),
                (Some(hash), Some(old)) => self.put_edit(hash, (old, bin), (&(), &()), |_| Some(()))?,
                _ => self.put(bin)?,
            };
            next.bins.push((*id, hash));
        }
        Ok(())
    }

    fn save_items(
        &mut self,
        base: &Manifest,
        next: &mut Manifest,
        before: &Project,
        after: &Project,
        normalized_created: &BTreeMap<ItemId, u64>,
    ) -> io::Result<()> {
        let stored = stored_items(base);
        next.items = Vec::with_capacity(after.items.len());
        for (&id, item) in &after.items {
            let original_created = normalized_created.get(&id).copied();
            next.items.push((id.0, self.save_item(stored.get(&id.0).copied(), before.item(id), id, item, original_created)?));
        }
        Ok(())
    }

    fn save_item(
        &mut self,
        stored: Option<&str>,
        old: Option<&ProjectItem>,
        id: ItemId,
        item: &ProjectItem,
        original_created: Option<u64>,
    ) -> io::Result<String> {
        let edited = stored.zip(old);
        if original_created.is_none()
            && let Some((stored, old)) = edited
            && same_item(old, item)
        {
            return Ok(stored.to_owned());
        }
        if item.id != id {
            return Err(invalid(format!("item {}: mismatched id", id.0)));
        }
        crate::check_item(item).map_err(invalid)?; // or it wouldn't open again
        let new = serde_json::to_value(item)?;
        match (edited, original_created) {
            (Some((stored, old)), Some(original)) => {
                // The record holds the pre-normalization stamp: edit from that stamp so unknown
                // stored fields and relative media paths are preserved.
                let mut before = old.clone();
                before.created = original;
                let old_value = serde_json::to_value(&before)?;
                self.put_edit(stored, (&old_value, &new), (&before, item), |v| ProjectItem::deserialize(v).ok())
            }
            (Some((stored, old)), None) => self.put_edit(stored, (&serde_json::to_value(old)?, &new), (old, item), |v| ProjectItem::deserialize(v).ok()),
            (None, _) => self.put(&new),
        }
    }

    /// Write the envelope record for the change from `old` to `new`: the metadata, view and
    /// inventory of each.
    fn save_metadata(&mut self, stored: &str, old: (Project, &ProjectView, &Project), new: (Project, &ProjectView, &Project)) -> io::Result<String> {
        if old.0 == new.0 && old.1 == new.1 && old.2.items.keys().eq(new.2.items.keys()) {
            return Ok(stored.to_owned());
        }
        let values = (envelope(&old.0, old.1, old.2)?, envelope(&new.0, new.1, new.2)?);
        let root = serde_json::to_value(&new.0.root)?;
        let typed = ((old.0, Some(old.1.clone())), (new.0, Some(new.1.clone())));
        self.put_edit(stored, (&values.0, &values.1), (&typed.0, &typed.1), |envelope| {
            let mut project = envelope.get("project")?.clone();
            let fields = project.as_object_mut()?;
            fields.insert("root".into(), root.clone());
            fields.insert("items".into(), json!({}));
            let view = envelope.get("view").and_then(|view| ProjectView::deserialize(view).ok());
            Some((Project::deserialize(project).ok()?, view))
        })
    }

    /// Keep the cut `departure` describes, if no revision has it as it was, and check that it and
    /// the one last saved can be rescued. `cuts` holds the manifests read for that.
    fn backup(
        &mut self,
        base: &Manifest,
        live: &FolderSnapshot,
        before: &Project,
        departure: &Departure<'_>,
        cuts: &mut BTreeMap<String, Manifest>,
    ) -> io::Result<MoveBackup> {
        let (sequence, revision) = (departure.sequence, live.revision.as_str());
        let snapshot = match departure.cut {
            DepartureCut::Archived(hash) => hash.to_owned(),
            DepartureCut::Working(project) => {
                match changed_sources(live, before, project, sequence)? {
                    // The manifest this save replaces is archived with it.
                    None => revision.to_owned(),
                    Some(sources) => {
                        let media_paths = live.media_paths_after(before, project, sources.iter().copied());
                        self.archive_cut(base, before, project, media_paths, &sources, &live.normalized_created)?
                    }
                }
            }
        };
        let mut check = BTreeSet::from([departure.saved_source]);
        if matches!(departure.cut, DepartureCut::Archived(_)) {
            check.insert(&snapshot);
        }
        // The live revision is whole, or taking the lock would have failed.
        if check.remove(revision) && before.sequence(sequence).is_none() {
            return Err(invalid("the live revision doesn't have the moved sequence"));
        }
        for hash in check {
            let cut = match cuts.entry(hash.to_owned()) {
                Entry::Occupied(cut) => cut.into_mut(),
                Entry::Vacant(cut) => cut.insert(recovery::at(&self.folder, hash)?),
            };
            recovery::verify_cut(&self.folder, cut, sequence.0)?;
        }
        Ok(MoveBackup {
            source: departure.source.0,
            destination: departure.destination.0,
            sequence: sequence.0,
            snapshot,
            saved_source: departure.saved_source.to_owned(),
        })
    }

    /// Write a manifest for the items `ids` of `project` alone, with what belongs to them, such as
    /// the fallback `media_paths` to store for them.
    fn archive_cut(
        &mut self,
        base: &Manifest,
        before: &Project,
        project: &Project,
        media_paths: BTreeMap<ItemId, SavedMediaPaths>,
        ids: &BTreeSet<ItemId>,
        normalized_created: &BTreeMap<ItemId, u64>,
    ) -> io::Result<String> {
        fn only<T: Clone>(map: &BTreeMap<ItemId, T>, ids: &BTreeSet<ItemId>) -> BTreeMap<ItemId, T> {
            ids.iter().filter_map(|id| Some((*id, map.get(id)?.clone()))).collect()
        }
        let cut = Project {
            settings: project.settings.clone(),
            root: Bin { children: ids.iter().copied().map(BinEntry::Item).collect(), ..root_of(project) },
            items: only(&project.items, ids),
            next_id: project.next_id,
            luts: project.luts.clone(),
            transcripts: only(&project.transcripts, ids),
            source_graphics: only(&project.source_graphics, ids),
            narrations: only(&project.narrations, ids),
            ..Project::new(&project.name)
        };
        let mut manifest = Manifest {
            format: FORMAT.to_owned(),
            layout: 1,
            revision: None,
            copies: Vec::new(),
            envelope: self.put(&envelope(&metadata(&cut, media_paths), &ProjectView::default(), &cut)?)?,
            bins: Vec::new(),
            items: Vec::new(),
        };
        for (id, bin) in bin_records(&cut)? {
            manifest.bins.push((id, self.put(&bin)?));
        }
        let stored = stored_items(base);
        for (&id, item) in &cut.items {
            let original_created = normalized_created.get(&id).copied();
            let hash = self.save_item(stored.get(&id.0).copied(), before.item(id), id, item, original_created)?;
            manifest.items.push((id.0, hash));
        }
        assemble(&self.folder, &manifest, &self.folder.join(ROOT))?;
        let archive = serde_json::to_value(&manifest)?;
        if serde_json::to_vec(&archive)?.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid("sequence move backup exceeds the manifest size limit"));
        }
        self.put(&archive)
    }

    /// Refuse a revision too big to open again.
    fn check_size(&self, next: &Manifest) -> io::Result<()> {
        if self.document_size(next)? > MAX_PROJECT_BYTES {
            return Err(invalid("project records exceed the folder size limit"));
        }
        Ok(())
    }

    /// At least the bytes of the standard document that the records of `next` read as.
    fn document_size(&self, next: &Manifest) -> io::Result<u64> {
        let mut size = 0u64;
        for hash in next.hashes() {
            let stamp = self.files.get(hash).ok_or_else(|| invalid("missing prepared record"))?;
            size = size.saturating_add(stamp.len).saturating_add(JOIN_BYTES);
        }
        Ok(size)
    }
}

/// `new`, with the media and proxy references it shares with `old` as the record `raw` stores them:
/// the editor's can be the resolved path of a relative one.
fn with_stored_paths(raw: &Value, old: &Value, new: &Value) -> Value {
    let mut edit = new.clone();
    for reference in ["/kind/Media/media", "/kind/Media/proxy"] {
        if let (Some(stored), Some(old), Some(new)) = (raw.pointer(reference), old.pointer(reference), edit.pointer_mut(reference))
            && old == new
        {
            *new = stored.clone();
        }
    }
    edit
}

/// Which copies still stand for an entry of the bins `new`: those `stored` in the folder, and
/// those `added` as their originals move away.
fn surviving_copies(stored: &[BinCopy], added: &[BinCopy], new: &BTreeMap<u64, Value>) -> Vec<BinCopy> {
    let mut copies = stored.to_vec();
    let mut index: BTreeMap<_, _> = copies.iter().enumerate().map(|(n, copy)| ((copy.bin, copy.copy), n)).collect();
    for add in added {
        // Moving a copy away leaves a copy of it, for the entry it already stood for.
        let n = match index.remove(&(add.bin, add.original)) {
            Some(n) => {
                copies[n].copy = add.copy;
                n
            }
            None => {
                copies.push(*add);
                copies.len() - 1
            }
        };
        index.insert((add.bin, add.copy), n);
    }
    let mut entries: BTreeMap<u64, BTreeMap<u64, usize>> = BTreeMap::new();
    for copy in &copies {
        entries.entry(copy.bin).or_insert_with(|| {
            let mut counts = BTreeMap::new();
            for id in new.get(&copy.bin).and_then(|bin| bin["children"].as_array()).into_iter().flatten().filter_map(|c| c["Item"].as_u64()) {
                *counts.entry(id).or_default() += 1;
            }
            counts
        });
    }
    // A bin that has its original back, or another entry for it or the copy, is stored as it reads.
    let mut taken = BTreeSet::new();
    copies.retain(|copy| {
        let count = |id| entries.get(&copy.bin).and_then(|bin| bin.get(id)).copied().unwrap_or(0);
        count(&copy.copy) == 1 && count(&copy.original) == 0 && taken.insert((copy.bin, copy.original))
    });
    copies
}

/// The items `sequence` needs in `after`, itself included, unless they are all as in `before`, the
/// project that `live` stores, down to the fallback media paths a folder stores for them.
fn changed_sources(live: &FolderSnapshot, before: &Project, after: &Project, sequence: ItemId) -> io::Result<Option<BTreeSet<ItemId>>> {
    let mut same = before.luts == after.luts && before.settings == after.settings;
    let mut seen = BTreeSet::new();
    let mut found = BTreeSet::new();
    let mut pending = vec![sequence];
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        // A clip can outlive its item.
        let Some(item) = after.item(id) else {
            same &= before.item(id).is_none();
            continue;
        };
        same &= before.item(id).is_some_and(|old| same_item(old, item))
            && before.transcripts.get(&id) == after.transcripts.get(&id)
            && before.narrations.get(&id) == after.narrations.get(&id)
            && before.source_graphics.get(&id) == after.source_graphics.get(&id)
            && live.saved_media_paths.get(&id) == live.media_path_after(before, after, id).as_ref();
        found.insert(id);
        item.visit_source_items(|source| pending.push(source));
    }
    if !found.contains(&sequence) {
        return Err(invalid("missing moved sequence"));
    }
    Ok((!same).then_some(found))
}

/// The record of each bin, as [`ProjectRecords::split`] makes them.
fn bin_records(project: &Project) -> io::Result<BTreeMap<u64, Value>> {
    let mut records = BTreeMap::new();
    let mut pending = vec![(&project.root, 0)];
    while let Some((bin, depth)) = pending.pop() {
        if depth > MAX_BIN_DEPTH {
            return Err(invalid("bin nesting exceeds the supported depth"));
        }
        let Bin { id, name, children, .. } = bin;
        let mut entries = Vec::with_capacity(children.len());
        for child in children {
            entries.push(match child {
                BinEntry::Bin(child) => {
                    pending.push((child, depth + 1));
                    json!({"Bin": child.id})
                }
                BinEntry::Item(item) if project.items.contains_key(item) => json!({"Item": item}),
                BinEntry::Item(item) => return Err(invalid(format!("bin references missing item {}", item.0))),
            });
        }
        if records.insert(id.0, json!({"id": id, "name": name, "children": entries})).is_some() {
            return Err(invalid(format!("duplicate bin id {}", id.0)));
        }
    }
    Ok(records)
}

fn root_of(project: &Project) -> Bin {
    Bin::new(project.root.id, String::new(), Vec::new())
}

/// `project` without its items and bins, but for the root's id.
pub(super) fn metadata(project: &Project, saved_media_paths: BTreeMap<ItemId, SavedMediaPaths>) -> Project {
    // Every field is named, so that a new one has to be placed here.
    let Project {
        name,
        custom_colors,
        custom_color_names,
        settings,
        root: _,
        items: _,
        next_id,
        luts,
        transcripts,
        search_bins,
        source_graphics,
        narrations,
        notes,
        saved_media_paths: _,
    } = project;
    Project {
        name: name.clone(),
        custom_colors: custom_colors.clone(),
        custom_color_names: custom_color_names.clone(),
        settings: settings.clone(),
        root: root_of(project),
        items: BTreeMap::new(),
        next_id: *next_id,
        luts: luts.clone(),
        transcripts: transcripts.clone(),
        search_bins: search_bins.clone(),
        source_graphics: source_graphics.clone(),
        narrations: narrations.clone(),
        notes: notes.clone(),
        saved_media_paths,
    }
}

/// The envelope record of `metadata`, with the inventory of `project`.
fn envelope(metadata: &Project, view: &ProjectView, project: &Project) -> io::Result<Value> {
    let out = EnvelopeOut { format: FORMAT_ID, schema_version: SCHEMA_VERSION, generator: crate::generator(), project: metadata, view: Some(view) };
    let mut value = serde_json::to_value(out)?;
    // In the order `ProjectRecords::split` finds the items, by their keys as text.
    let mut inventory: Vec<_> = project.items.keys().map(|id| (id.0.to_string(), id.0)).collect();
    inventory.sort_unstable();
    value["project"]["root"] = json!(metadata.root.id);
    value["project"]["items"] = inventory.into_iter().map(|(_, id)| id).collect();
    Ok(value)
}

pub(super) fn same_item(before: &ProjectItem, after: &ProjectItem) -> bool {
    match (&before.kind, &after.kind) {
        // The timeline is the same one, so don't walk it.
        (ItemKind::Sequence(a), ItemKind::Sequence(b)) if Arc::ptr_eq(a, b) => {
            let ProjectItem { id, name, label, custom_label_color, kind: _, metadata, created, split } = before;
            (id, name, label, custom_label_color, metadata, created, split)
                == (&after.id, &after.name, &after.label, &after.custom_label_color, &after.metadata, &after.created, &after.split)
        }
        _ => before == after,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_is_sized_as_the_document_it_reads_as() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, folder) = (tmp.path().join("source.fcproj"), tmp.path().join("folder"));
        let mut project = Project::new("Feature");
        for n in 0..100 {
            let bin = project.add_bin(&format!("Bin {n}"), None);
            project.new_sequence("Cut", Default::default(), 1, 1, Some(bin));
        }
        fs::write(&source, crate::encode(&project, false)).unwrap();
        super::super::pack(&source, &folder, revisions::publish).unwrap();
        let (session, _) = FolderSnapshot::open(&folder.join(ROOT)).unwrap();

        let Locked { manifest, writer, .. } = session.lock().unwrap();
        let document = assemble(&folder, &manifest, &folder.join(ROOT)).unwrap().len() as u64;
        let size = writer.document_size(&manifest).unwrap();
        assert!((document..document + (1 << 16)).contains(&size), "{size} for {document} bytes");
    }

    #[test]
    fn a_copy_that_moves_on_stands_for_the_entry_it_did() {
        let copy = |bin, original, copy| BinCopy { bin, original, copy };
        let bins = [1, 2].map(|bin| (bin, json!({"children": [{"Item": 12}, {"Item": 22}]})));
        let stored = [copy(1, 5, 10), copy(1, 6, 20)];
        let added = [copy(1, 10, 11), copy(2, 5, 10), copy(1, 20, 21), copy(1, 11, 12), copy(2, 10, 22), copy(1, 21, 22)];
        let expected = [copy(1, 5, 12), copy(1, 6, 22), copy(2, 5, 22)];
        assert_eq!(surviving_copies(&stored, &added, &bins.into()), expected);
    }
}

#[cfg(test)]
mod open_tests {
    use super::*;

    #[test]
    fn recheck_changed_stamp_accepts_identical_bytes_and_refuses_damage() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"record";
        let hash = digest(data);
        let path = dir.path().join(&hash);
        fs::write(&path, data).unwrap();
        let mut stamp = FileStamp::read(&path).unwrap();
        let mut remaining = 2 * data.len() as u64;
        stamp.confirm_open(dir.path(), &hash, &mut remaining).unwrap();
        assert_eq!(remaining, 2 * data.len() as u64);
        stamp.modified = SystemTime::UNIX_EPOCH;
        stamp.confirm_open(dir.path(), &hash, &mut remaining).unwrap();
        assert_eq!(remaining, data.len() as u64);
        assert!(stamp == FileStamp::read(&path).unwrap());
        fs::write(&path, b"broken").unwrap();
        stamp.modified = SystemTime::UNIX_EPOCH;
        assert!(stamp.confirm_open(dir.path(), &hash, &mut remaining).is_err());
        fs::remove_file(&path).unwrap();
        assert!(stamp.confirm_open(dir.path(), &hash, &mut remaining).is_err());
    }
}
