//! Settings ▸ Media ▸ Automatically refresh growing files: media files that change on disk while
//! the project is open are read again, whether they are still being written (a recording, an
//! ingest) or were replaced (a render from EffectCraft or After Effects written over the file a
//! clip uses).
//!
//! Each file media item's file is compared by size and modification time with what it was when
//! last seen. The desktop app takes the stamps every *Refresh growing files every* seconds and as
//! soon as its window comes back to the front, on a worker thread so a file on a slow network share
//! never holds up the interface ([`Session::start_media_scan`], [`Session::poll_media_scan`]); the
//! worker also lists the files, which in a project of thousands of clips is a few milliseconds the
//! interface would otherwise spend on it. `media.refreshChanged` takes them on the spot (CLI,
//! agents).
//!
//! Refreshing opens the file again: the item gets the file's new [`MediaInfo`] (a longer duration,
//! another frame size), the record of what that open read (the item's record of its original,
//! [`MediaClip::last_read`]: the file, its stamp and its identity, so a proxy made from the file
//! before is stale, [`MediaClip::proxy_is_stale`]) and the file's identity, read by its path just
//! after that open, which relinking compares against; the media pool swaps in the new source (the
//! old one still indexes the file as it was), and the view is refreshed without an undo step or
//! modifying a clean project ([`Session::bump_view`]): the file changed, not the edit. A file seen
//! for the first time is only remembered. One that can't be opened (still being written, or not
//! media FilmCraft reads) keeps its new stamp, and is tried again only once its stamp changes
//! again, not on every look: a file that becomes readable without a new size or modification time
//! is read again only by a relink or the project opened again. Meanwhile the item records the stamp
//! it was seen with and no identity, so a proxy made from the file before is stale, and the pool
//! lets go of the source opened from the file before, so the item shows the slate rather than the
//! old file.
//!
//! Every read of an item's file is also kept by the path the item names ([`Seen::read`]), as the
//! latest read there: a history change gives it back to every item at that path
//! ([`Session::take_latest_reads`]).
//!
//! [`MediaInfo`]: filmcraft_media::MediaInfo
//! [`MediaClip::last_read`]: filmcraft_project::MediaClip::last_read
//! [`MediaClip::proxy_is_stale`]: filmcraft_project::MediaClip::proxy_is_stale

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::{FileRecord, ItemId, ItemKind, MediaRef, Project};
use serde_json::{Value, json};

use crate::media_pool::Identify;
use crate::{MediaPool, Result, Services, Session};

/// A file's size and modification time.
pub type Stamp = filmcraft_project::FileStamp;

/// What FilmCraft last saw of a media file, by the path its items name ([`Session::media_stamps`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// Its stamp when the watcher last looked, kept while an item names the path: a change is
    /// told from it.
    pub stamp: Option<Stamp>,
    /// The latest read of the file at the path, whole: every read of an item's file puts its
    /// record here as well as in the item. Kept while the project is open, whether or not an item
    /// names the path now, as its history can bring back any path.
    pub read: Option<FileRecord>,
}

/// Stamps of the project's media files taken on a worker thread.
pub type MediaScan = Arc<Mutex<Option<Vec<(String, Option<Stamp>)>>>>;

#[cfg(not(target_arch = "wasm32"))]
fn stamp(path: &str) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp::new(meta.len(), meta.modified().ok()?))
}

#[cfg(target_arch = "wasm32")]
fn stamp(_: &str) -> Option<Stamp> {
    None
}

/// The records of `items`' files (file media not made offline) that may no longer describe them,
/// read anew: a file still at the path and stamp its item records is left as recorded; any other
/// is read whole, through one open ([`crate::media_pool::read_record`]), and one that won't open is
/// recorded by its stamp with its identity unknown. A file that isn't there, or a host without
/// stamps (the browser), reads nothing.
fn reads_anew(p: &Project, pool: &MediaPool, services: &dyn Services, items: &[ItemId]) -> Vec<(ItemId, FileRecord)> {
    items
        .iter()
        .filter_map(|&item| {
            let m = p.item(item)?.as_media().filter(|m| !m.offline)?;
            let MediaRef::File { path } = &m.media else { return None };
            let file = pool.follow(path).ok()?;
            let now = stamp(&file)?;
            let spelled = crate::doc_path::spelled_out(&file);
            if m.last_read.as_ref().is_some_and(|read| read.file == spelled && read.stamp == Some(now)) {
                return None;
            }
            let record =
                crate::media_pool::read_record(&file, services, Identify::IfReadable).unwrap_or(FileRecord { file: spelled, stamp: Some(now), identity: None });
            Some((item, record))
        })
        .collect()
}

/// The files of `p`'s file media items (made-offline ones aside): each item's path → the file the
/// media pool opens for it. Paths the pool does not follow ([`MediaPool::follow`]) are left out.
pub fn media_files(p: &Project, pool: &MediaPool) -> BTreeMap<String, String> {
    p.items
        .values()
        .filter_map(|i| match &i.kind {
            ItemKind::Media(m) if !m.offline => match &m.media {
                MediaRef::File { path } => Some((path.clone(), pool.follow(path).ok()?)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Whether `p` has a file media item to watch (made-offline ones aside): the interface's check on
/// every frame, which stops at the first one ([`media_files`] lists them all).
pub fn has_media_files(p: &Project) -> bool {
    p.items.values().any(|i| matches!(&i.kind, ItemKind::Media(m) if !m.offline && matches!(m.media, MediaRef::File { .. })))
}

/// `media.refreshChanged`: stamp the project's media files now and read the changed ones again.
pub(crate) fn refresh_changed(s: &mut Session, _: &Value) -> Result<Value> {
    let now = media_files(&s.project, &s.media).into_iter().map(|(p, file)| (p, stamp(&file))).collect();
    s.apply_media_stamps(now)
}

impl Session {
    /// Start stamping the project's media files on a worker thread, unless a look is still
    /// running (or the build has no files to look at: the web app).
    pub fn start_media_scan(&mut self) {
        if self.media_scan.is_some() || cfg!(target_arch = "wasm32") || !has_media_files(&self.project) {
            return;
        }
        let (project, pool) = (self.project.clone(), self.media.clone());
        let slot: MediaScan = Arc::default();
        let out = slot.clone();
        let spawned = std::thread::Builder::new().name("media-watch".into()).spawn(move || {
            let stamps = media_files(&project, &pool).into_iter().map(|(p, file)| (p, stamp(&file))).collect();
            *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(stamps);
        });
        if spawned.is_ok() {
            self.media_scan = Some(slot);
        }
    }

    /// Apply a finished look (`None` while there is none, or it is still running).
    pub fn poll_media_scan(&mut self) -> Option<Result<Value>> {
        let stamps = self.media_scan.as_ref()?.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        self.media_scan = None;
        Some(self.apply_media_stamps(stamps))
    }

    /// Compare the media files' stamps with the ones last seen and read the changed files
    /// again. Returns `{refreshed: [item ids]}`.
    fn apply_media_stamps(&mut self, now: Vec<(String, Option<Stamp>)>) -> Result<Value> {
        // Only the files the project uses now keep their stamps; every read is kept.
        let mut before: HashMap<String, Seen> = std::mem::take(&mut self.media_stamps);
        let mut changed = BTreeMap::new();
        for (path, stamp) in now {
            let mut seen = before.remove(&path).unwrap_or_default();
            match (seen.stamp, stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (Some(_), None) => {}
                (old, Some(new)) => {
                    // A path the project stopped naming keeps its read and loses its stamp: an
                    // item naming it again has this read's stamp as the last thing known of the
                    // file, and a different one was written over while no item named the path.
                    let known = old.or_else(|| seen.read.as_ref().and_then(|read| read.stamp));
                    if known.is_some_and(|o| o != new) {
                        changed.insert(path.clone(), new);
                    }
                    seen.stamp = Some(new);
                }
                (None, None) => {}
            }
            if seen != Seen::default() {
                self.media_stamps.insert(path, seen);
            }
        }
        self.media_stamps.extend(before.into_iter().filter_map(|(path, seen)| seen.read.map(|read| (path, Seen { stamp: None, read: Some(read) }))));
        if changed.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let mut fresh = Vec::new();
        // the changed files that won't open, with what was seen of them
        let mut failed: BTreeMap<String, FileRecord> = BTreeMap::new();
        for (id, it) in &self.project.items {
            let Some(m) = it.as_media().filter(|m| !m.offline) else { continue };
            let MediaRef::File { path } = &m.media else { continue };
            let Some(stamp) = changed.get(path) else { continue };
            if failed.contains_key(path) {
                continue;
            }
            let Ok(file) = self.media.follow(path) else { continue };
            // Opened the way import opens it, so the info is what a new import would get, and the
            // record is what that open read.
            match self.media.open_file_recorded(&file, &*self.services, Identify::IfReadable) {
                Ok((src, record)) => {
                    let mut info = src.info().clone();
                    if info.kind == filmcraft_media::MediaKind::Still
                        && let Some(v) = info.video.as_mut()
                    {
                        v.frame_rate = crate::settings::timebase_rate(&self.prefs.media.indeterminate_timebase);
                    }
                    let identity = crate::relink::identity_of(&*self.services, &file).ok();
                    fresh.push((*id, path.clone(), info, record, identity, src));
                }
                Err(_) => {
                    failed.insert(path.clone(), FileRecord { file: crate::doc_path::spelled_out(&file), stamp: Some(*stamp), identity: None });
                }
            }
        }
        // A changed file that won't open is no longer the one the item's source was opened from:
        // the pool lets go of that source and of the item's proxy's, so the item reads the file as
        // it is (the slate, until it opens) rather than the old one through a source still holding
        // it, and its pictures are keyed apart from those of before. The item records the stamp the
        // file was seen with and no identity, as none was read, so a proxy made from it before is
        // stale; the item's identity is kept: Make Offline trusts it as the file the project
        // imported or linked.
        let mut let_go = Vec::new();
        for it in self.project.items.values() {
            if let Some(m) = it.as_media()
                && !m.offline
                && let MediaRef::File { path } = &m.media
                && let Some(record) = failed.get(path)
            {
                self.media.remove(it.id);
                let_go.push((it.id, record.clone()));
            }
        }
        if fresh.is_empty() && let_go.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let p = Arc::make_mut(&mut self.project);
        let mut read: Vec<ItemId> = Vec::new();
        for (id, record) in let_go {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.last_read = Some(record);
                read.push(id);
            }
        }
        let mut refreshed: Vec<ItemId> = Vec::new();
        for (id, path, info, record, identity, src) in fresh {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.info = info;
                m.last_read = Some(record);
                if identity.is_some() {
                    m.identity = identity;
                }
                self.media.insert_reopened_file(id, &path, src, m.interpret.raw);
                refreshed.push(id);
            }
        }
        read.extend(&refreshed);
        self.note_reads(&read);
        self.bump_view();
        Ok(json!({"refreshed": refreshed.iter().map(|i| i.0).collect::<Vec<_>>()}))
    }

    /// Read anew the files of `items` (file media not made offline) whose records may no longer
    /// describe them, where the pool opens them anew without the watcher: a project opened, files
    /// that came back after they were missing ([`reads_anew`]). The pool opens each when it is next
    /// shown, so a proxy made from a file written over meanwhile is stale from then on. Not an
    /// edit; the items' identities, which relinking checks against, are left as import or a link
    /// recorded them.
    pub(crate) fn read_anew(&mut self, items: &[ItemId]) {
        let reads = reads_anew(&self.project, &self.media, &*self.services, items);
        if reads.is_empty() {
            return;
        }
        let read: Vec<ItemId> = reads.iter().map(|(id, _)| *id).collect();
        let p = Arc::make_mut(&mut self.project);
        for (id, record) in reads {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.last_read = Some(record);
            }
        }
        self.note_reads(&read);
    }

    /// Keep the records of `items`' originals as the latest reads at the paths they name.
    pub(crate) fn note_reads(&mut self, items: &[ItemId]) {
        for id in items {
            let Some(m) = self.project.item(*id).and_then(|it| it.as_media()) else { continue };
            if let (MediaRef::File { path }, Some(read)) = (&m.media, &m.last_read) {
                self.media_stamps.entry(path.clone()).or_default().read = Some(read.clone());
            }
        }
    }

    /// Forget the reads kept for the project before: another project's history brings back none
    /// of its records.
    pub(crate) fn forget_reads(&mut self) {
        self.media_stamps.retain(|_, seen| {
            seen.read = None;
            seen.stamp.is_some()
        });
    }

    /// What FilmCraft read of a file is a fact about the file, not an edit: the watcher and the
    /// reads of a project opened or of files that came back take it without an undo step, and an
    /// edit's own read (an import, a link) is no less true once the edit is undone. So the project
    /// a history change brings back (undo, redo, a revert, a roll-back) takes, for each item, the
    /// latest read of the file at the path it names, whichever item or edit it was made for: no
    /// history change brings back a record older than what FilmCraft has read of the file since.
    pub(crate) fn take_latest_reads(&mut self) {
        let newer: Vec<(ItemId, FileRecord)> = self
            .project
            .items
            .values()
            .filter_map(|it| {
                let m = it.as_media()?;
                let MediaRef::File { path } = &m.media else { return None };
                let read = self.media_stamps.get(path)?.read.as_ref()?;
                (m.last_read.as_ref() != Some(read)).then(|| (it.id, read.clone()))
            })
            .collect();
        if newer.is_empty() {
            return;
        }
        let p = Arc::make_mut(&mut self.project);
        for (id, read) in newer {
            if let Some(m) = p.item_mut(id).and_then(|it| it.as_media_mut()) {
                m.last_read = Some(read);
            }
        }
    }
}
