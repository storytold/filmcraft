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
//! Refreshing opens the file again: the item gets the file's new [`MediaInfo`] (a longer
//! duration, another frame size), the stamp that open saw and the file's identity (the item's
//! record of its original, [`MediaClip::last_read`]; relinking compares against the new file, and
//! a proxy made from the file before is stale, [`MediaClip::proxy_is_stale`]); the media
//! pool swaps in the new source (the old one still indexes the file as it was), and the view is
//! refreshed without an undo step or modifying a clean project ([`Session::bump_view`]): the file
//! changed, not the edit. A file seen for the first time is only remembered. One that can't be
//! opened (still being written, or not media FilmCraft reads) keeps its new stamp, and is tried
//! again only once its stamp changes again, not on every look: a file that becomes readable without
//! a new size or modification time is read again only by a relink or the project opened again.
//! Meanwhile the item records the stamp it was seen with, so a proxy made from the file before is
//! stale, and the pool lets go of the source opened from the file before, so the item shows the
//! slate rather than the old file.
//!
//! [`MediaInfo`]: filmcraft_media::MediaInfo
//! [`MediaClip::last_read`]: filmcraft_project::MediaClip::last_read
//! [`MediaClip::proxy_is_stale`]: filmcraft_project::MediaClip::proxy_is_stale

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::{FileRead, FileRecord, ItemId, ItemKind, MediaRef, Project};
use serde_json::{Value, json};

use crate::{MediaPool, Result, Session};

/// A file's size and modification time.
pub type Stamp = filmcraft_project::FileStamp;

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

/// The file a media item's `path` leads to as it is now, with its stamp, as a record of a read
/// ([`filmcraft_project::FileRead`]); None when the pool doesn't follow the path, the file isn't
/// there, or the host keeps no stamps (the browser).
fn read_now(pool: &MediaPool, path: &str) -> Option<FileRead> {
    let file = pool.follow(path).ok()?;
    let stamp = stamp(&file)?;
    Some(FileRead { file: crate::doc_path::spelled_out(&file), stamp: Some(stamp) })
}

/// Take the files of `items` (file media not made offline) as they are now as what FilmCraft last
/// read of them, where the pool opens them anew without the watcher: a project opened, files that
/// came back after they were missing. The pool opens each when it is next shown, so a proxy made
/// from a file written over meanwhile is stale from then on, as the source then reads the new
/// file. Their identities are left as import or a relink recorded them. Not an edit.
pub(crate) fn note_reads(p: &mut Project, pool: &MediaPool, items: &[ItemId]) {
    for item in items {
        let Some(m) = p.item(*item).and_then(|it| it.as_media()).filter(|m| !m.offline) else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        let Some(read) = read_now(pool, path).filter(|read| m.last_read.as_ref() != Some(read)) else { continue };
        if let Some(m) = p.item_mut(*item).and_then(|it| it.as_media_mut()) {
            m.last_read = Some(read);
        }
    }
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
        // Only the files the project uses now are remembered.
        let before: HashMap<String, Stamp> = std::mem::take(&mut self.media_stamps);
        let mut changed = BTreeMap::new();
        for (path, stamp) in now {
            match (before.get(&path), stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (Some(old), None) => {
                    self.media_stamps.insert(path, *old);
                }
                (old, Some(new)) => {
                    if old.is_some_and(|o| *o != new) {
                        changed.insert(path.clone(), new);
                    }
                    self.media_stamps.insert(path, new);
                }
                (None, None) => {}
            }
        }
        if changed.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let mut fresh = Vec::new();
        // the changed files that won't open, with what was seen of them
        let mut failed: BTreeMap<String, FileRead> = BTreeMap::new();
        for (id, it) in &self.project.items {
            let Some(m) = it.as_media().filter(|m| !m.offline) else { continue };
            let MediaRef::File { path } = &m.media else { continue };
            let Some(stamp) = changed.get(path) else { continue };
            if failed.contains_key(path) {
                continue;
            }
            let Ok(file) = self.media.follow(path) else { continue };
            // Opened the way import opens it, so the info is what a new import would get, and the
            // stamp is the one that open saw.
            match self.media.open_file_read(&file, &*self.services) {
                Ok((src, read)) => {
                    let mut info = src.info().clone();
                    if info.kind == filmcraft_media::MediaKind::Still
                        && let Some(v) = info.video.as_mut()
                    {
                        v.frame_rate = crate::settings::timebase_rate(&self.prefs.media.indeterminate_timebase);
                    }
                    let identity = crate::relink::identity_of(&*self.services, &file).ok();
                    fresh.push((*id, path.clone(), info, FileRecord { read, identity }, src));
                }
                Err(_) => {
                    failed.insert(path.clone(), FileRead { file: crate::doc_path::spelled_out(&file), stamp: Some(*stamp) });
                }
            }
        }
        // A changed file that won't open is no longer the one the item's source was opened from:
        // the pool lets go of that source and of the item's proxy's, so the item reads the file as
        // it is (the slate, until it opens) rather than the old one through a source still holding
        // it, and its pictures are keyed apart from those of before. The item records the stamp the
        // file was seen with, so a proxy made from it before is stale, but not an identity: Make
        // Offline trusts the identity as the file the project imported or linked.
        let mut let_go = Vec::new();
        for it in self.project.items.values() {
            if let Some(m) = it.as_media()
                && !m.offline
                && let MediaRef::File { path } = &m.media
                && let Some(read) = failed.get(path)
            {
                self.media.remove(it.id);
                let_go.push((it.id, read.clone()));
            }
        }
        if fresh.is_empty() && let_go.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let p = Arc::make_mut(&mut self.project);
        for (id, read) in let_go {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.last_read = Some(read);
            }
        }
        let mut refreshed: Vec<ItemId> = Vec::new();
        for (id, path, info, record, src) in fresh {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.info = info;
                m.record_read(record);
                self.media.insert_reopened_file(id, &path, src, m.interpret.raw);
                refreshed.push(id);
            }
        }
        self.bump_view();
        Ok(json!({"refreshed": refreshed.iter().map(|i| i.0).collect::<Vec<_>>()}))
    }
}
