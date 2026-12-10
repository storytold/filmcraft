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
//! duration, another frame size) and identity (so relinking compares against the new file), the
//! media pool swaps in the new source (the old one still indexes the file as it was), and the
//! view is refreshed without an undo step or modifying a clean project ([`Session::bump_view`]):
//! the file changed, not the edit. A file seen for the first time is only remembered; one that
//! can't be opened (still being written) is tried again once it changes again, not on every look.
//! The new file's identity is still taken when a change can't be opened and the item has a proxy:
//! the file the proxy was made from is gone, so the proxy reads as stale
//! ([`filmcraft_project::MediaClip::proxy_is_stale`]) and stops standing in. The pool lets go of
//! the old file's source with it, so the item reads as unreadable until the file opens.
//!
//! [`MediaInfo`]: filmcraft_media::MediaInfo

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_project::{ItemId, ItemKind, MediaRef, Project};
use serde_json::{Value, json};

use crate::{MediaPool, Result, Session};

/// A file's size and modification time (nanoseconds since 1970).
pub type Stamp = (u64, u128);

/// Stamps of the project's media files taken on a worker thread.
pub type MediaScan = Arc<Mutex<Option<Vec<(String, Option<Stamp>)>>>>;

#[cfg(not(target_arch = "wasm32"))]
fn stamp(path: &str) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((meta.len(), modified.as_nanos()))
}

#[cfg(target_arch = "wasm32")]
fn stamp(_: &str) -> Option<Stamp> {
    None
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
        let mut changed = BTreeSet::new();
        for (path, stamp) in now {
            match (before.get(&path), stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (Some(old), None) => {
                    self.media_stamps.insert(path, *old);
                }
                (old, Some(new)) => {
                    if old.is_some_and(|o| *o != new) {
                        changed.insert(path.clone());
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
        let mut failed = BTreeSet::new();
        // Changed files that wouldn't open, with the items that have a proxy: whatever becomes of
        // these bytes, the file the proxy was made from is gone.
        let mut unreadable = Vec::<(ItemId, String)>::new();
        for (id, it) in &self.project.items {
            let Some(m) = it.as_media().filter(|m| !m.offline) else { continue };
            let MediaRef::File { path } = &m.media else { continue };
            if !changed.contains(path) {
                continue;
            }
            let Ok(file) = self.media.follow(path) else { continue };
            if failed.contains(path) {
                if m.proxy.is_some() {
                    unreadable.push((*id, file));
                }
                continue;
            }
            // Opened the way import opens it, so the info is what a new import would get.
            match self.media.open_file(&file, &*self.services) {
                Ok(src) => {
                    let mut info = src.info().clone();
                    if info.kind == filmcraft_media::MediaKind::Still
                        && let Some(v) = info.video.as_mut()
                    {
                        v.frame_rate = crate::settings::timebase_rate(&self.prefs.media.indeterminate_timebase);
                    }
                    let identity = crate::relink::identity_of(&*self.services, &file).ok();
                    fresh.push((*id, path.clone(), info, identity, src));
                }
                Err(_) => {
                    failed.insert(path.clone());
                    if m.proxy.is_some() {
                        unreadable.push((*id, file));
                    }
                }
            }
        }
        // A file that can't be opened (still being written, or not media FilmCraft reads) keeps its
        // new stamp: it is tried again once it changes again, not on every look.
        if fresh.is_empty() && unreadable.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let p = Arc::make_mut(&mut self.project);
        let mut refreshed: Vec<ItemId> = Vec::new();
        for (id, path, info, identity, src) in fresh {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.info = info;
                if identity.is_some() {
                    m.identity = identity;
                }
                self.media.insert_reopened_file(id, &path, src, m.interpret.raw);
                refreshed.push(id);
            }
        }
        // The file behind an item with a proxy wouldn't open as media: its identity is read from
        // its bytes, so the proxy made from the old file reads as stale and the monitors and
        // export agree on what the item shows.
        let mut stale_proxies = false;
        for (id, file) in &unreadable {
            if let Some(m) = p.item_mut(*id).and_then(|i| i.as_media_mut())
                && crate::relink::note_replaced_file(m, *id, &self.media, &*self.services, file)
            {
                stale_proxies = true;
            }
        }
        if !refreshed.is_empty() || stale_proxies {
            self.bump_view();
        }
        Ok(json!({"refreshed": refreshed.iter().map(|i| i.0).collect::<Vec<_>>()}))
    }
}
