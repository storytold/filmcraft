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
//! Refreshing opens the file again, as the media pool opens the item (an image sequence through
//! the sequence opener, at its rate): the item gets the file's new [`MediaInfo`] (a longer
//! duration, another frame size), the record of what that open read (the item's record of its
//! original, [`MediaClip::last_read`]: the file, its stamp and its identity, so a proxy made from
//! the file before is stale, [`MediaClip::proxy_is_stale`]) and the file's identity, read by its
//! path just after that open, which relinking compares against; the media pool swaps in the new
//! source (the old one still indexes the file as it was), and the view is refreshed without an
//! undo step or modifying a clean project ([`Session::bump_view`]): the file changed, not the edit.
//!
//! Each look compares a path's file with the stamp the last look saw, and with what each item on
//! the path records of the file the path's latest read names (an import, a link, the record a
//! project was saved with, where the path still reaches that file): a file changed since an item
//! read it is read again, at the first look too, and though a read made for another item came after
//! the change. A path with no read yet is only remembered at its first look. A file that can't be
//! opened (still being written, or not media FilmCraft reads) keeps its new stamp, and is tried
//! again only once its stamp changes again, not on every look: a file that becomes readable
//! without a new size or modification time is read again only by a relink, or, for an item with a
//! proxy, by the project opened again. Meanwhile each item on it records the stamp it was seen with
//! and no identity, so a proxy made from the file before is stale, and the pool lets go of the
//! source opened from the file before, so the item shows the slate rather than the old file.
//!
//! Every read of a file is also kept by the path its items name ([`Seen::read`]), as the latest
//! read there. Every item naming the path takes a read of the watcher's at once, and any read at a
//! history change ([`Session::take_latest_reads`]); an item whose record changes so lets go of the
//! source opened under the old one.
//!
//! [`MediaInfo`]: filmcraft_media::MediaInfo
//! [`MediaClip::last_read`]: filmcraft_project::MediaClip::last_read
//! [`MediaClip::proxy_is_stale`]: filmcraft_project::MediaClip::proxy_is_stale

use std::collections::{BTreeMap, BTreeSet, HashMap};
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

/// The reads anew that `items`' records need where the pool opens their files anew without the
/// watcher: those of items with a proxy made from a recorded file (file media not made offline)
/// whose record may no longer describe the file their path reaches now (another file, another
/// stamp, or no identity). Each such file is read whole once, through one open
/// ([`crate::media_pool::read_record`]), however many items name it, and one that won't open is
/// recorded by its stamp with its identity unknown. Returns each read by the path its item names.
/// Nothing compares the record of an item without such a proxy before the watcher's next look,
/// which compares its file with it, so it is left as recorded, at no read: opening a project of
/// thousands of clips reads only what its proxies need. A file that isn't there, or a host without
/// stamps (the browser), reads nothing.
fn reads_anew(p: &Project, pool: &MediaPool, services: &dyn Services, items: &[ItemId]) -> Vec<(String, FileRecord)> {
    let mut read: HashMap<String, FileRecord> = HashMap::new();
    let mut reads = Vec::new();
    for &item in items {
        let Some(m) = p.item(item).and_then(|it| it.as_media()).filter(|m| !m.offline && m.proxy_made_from.is_some()) else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        let Ok(file) = pool.follow(path) else { continue };
        let Some(now) = stamp(&file) else { continue };
        let spelled = crate::doc_path::spelled_out(&file);
        if m.last_read.as_ref().is_some_and(|r| r.file == spelled && r.stamp == Some(now) && r.identity.is_some()) {
            continue;
        }
        let record = read
            .entry(spelled.clone())
            .or_insert_with(|| {
                crate::media_pool::read_record(&file, services, Identify::IfReadable).unwrap_or(FileRecord { file: spelled, stamp: Some(now), identity: None })
            })
            .clone();
        reads.push((path.clone(), record));
    }
    reads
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
        // What each item on a path records of its file: a read made for one item (an import, a
        // link) is the latest at the path, but another item on the file still records its own.
        let mut recorded: HashMap<&str, Vec<&FileRecord>> = HashMap::new();
        for m in self.project.items.values().filter_map(|it| it.as_media()).filter(|m| !m.offline) {
            if let (MediaRef::File { path }, Some(read)) = (&m.media, &m.last_read) {
                recorded.entry(path.as_str()).or_default().push(read);
            }
        }
        let mut changed = BTreeMap::new();
        for (path, stamp) in now {
            let mut seen = before.remove(&path).unwrap_or_default();
            match (seen.stamp, stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (Some(_), None) => {}
                (old, Some(new)) => {
                    // An item that records the file the latest read at the path names, at another
                    // stamp than the file has now, read a file changed since: it is read again,
                    // with no stamp seen before (the first look, or a path no item named while it
                    // was written over), and though a read made for another item came after the
                    // change. The item a read was made for records it, and a history change gives
                    // every item the latest read at its path. A record of another file (a moved
                    // project's) isn't compared, so such a path's first look only remembers it.
                    let behind = seen.read.as_ref().is_some_and(|latest| {
                        recorded.get(path.as_str()).is_some_and(|reads| reads.iter().any(|r| r.file == latest.file && r.stamp.is_some_and(|s| s != new)))
                    });
                    if old.is_some_and(|o| o != new) || behind {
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
        // the read of each changed path: the record of an open that passed as media, or, for a
        // file that won't open, the stamp it was seen with and no identity
        let mut reads: BTreeMap<String, FileRecord> = BTreeMap::new();
        let mut failed = BTreeSet::new();
        for (id, it) in &self.project.items {
            let Some(m) = it.as_media().filter(|m| !m.offline) else { continue };
            let MediaRef::File { path } = &m.media else { continue };
            let Some(stamp) = changed.get(path) else { continue };
            if failed.contains(path) {
                continue;
            }
            let Ok(file) = self.media.follow(path) else { continue };
            // Opened as the pool opens the item (a sequence as a sequence, at its rate), so the
            // info is what a new import would get, and the record is what that open read.
            match self.media.open_recorded(m, &file, &it.name, &*self.services, Identify::IfReadable) {
                Ok((src, record)) => {
                    let mut info = src.info().clone();
                    if info.kind == filmcraft_media::MediaKind::Still
                        && let Some(v) = info.video.as_mut()
                    {
                        v.frame_rate = crate::settings::timebase_rate(&self.prefs.media.indeterminate_timebase);
                    }
                    let identity = crate::relink::identity_of(&*self.services, &file).ok();
                    reads.insert(path.clone(), record.clone());
                    fresh.push((*id, path.clone(), info, record, identity, src));
                }
                Err(_) => {
                    failed.insert(path.clone());
                    reads.insert(path.clone(), FileRecord { file: crate::doc_path::spelled_out(&file), stamp: Some(*stamp), identity: None });
                }
            }
        }
        if reads.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let p = Arc::make_mut(&mut self.project);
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
        // Every other item at a path read takes its read. One whose file won't open lets go of
        // the source opened from the file before, so it shows the file as it is (the slate, until
        // it opens) rather than the old file through a source still holding it, and a proxy made
        // from that file is stale. Its identity is kept: Make Offline trusts it as the file the
        // project imported or linked.
        self.give_reads(reads);
        self.bump_view();
        Ok(json!({"refreshed": refreshed.iter().map(|i| i.0).collect::<Vec<_>>()}))
    }

    /// Read anew the files of `items` whose records a proxy needs read again, where the pool opens
    /// them anew without the watcher: a project opened, files that came back after they were
    /// missing ([`reads_anew`]). The pool opens each when it is next shown, so a proxy made from a
    /// file written over meanwhile is stale from then on. Not an edit; the items' identities,
    /// which relinking checks against, are left as import or a link recorded them.
    pub(crate) fn read_anew(&mut self, items: &[ItemId]) {
        let reads = reads_anew(&self.project, &self.media, &*self.services, items);
        self.give_reads(reads);
    }

    /// Keep the records of `items`' originals as the latest reads at the paths they name
    /// ([`Self::keep_reads`]).
    pub(crate) fn note_reads(&mut self, items: &[ItemId]) {
        let reads: Vec<(String, FileRecord)> = items
            .iter()
            .filter_map(|id| {
                let m = self.project.item(*id)?.as_media()?;
                let MediaRef::File { path } = &m.media else { return None };
                Some((path.clone(), m.last_read.clone()?))
            })
            .collect();
        self.keep_reads(reads);
    }

    /// Keep what the project saved of `items`' files as the last reads of them
    /// ([`Self::note_reads`]) where an item's path still reaches the file its record names, or no
    /// file (one missing at the open is compared with it once it is back). A path that reaches
    /// another file (a project opened from another folder, its files copied there) has no read of
    /// that file yet, so the watcher's first look at it only remembers it, and a project whose
    /// copies didn't keep their times isn't read whole there. A path the pool doesn't follow (one
    /// stored on another computer) is never looked at, so it keeps no read either.
    pub(crate) fn note_saved_reads(&mut self, items: &[ItemId]) {
        let saved: Vec<ItemId> = items
            .iter()
            .copied()
            .filter(|&id| {
                let Some(m) = self.project.item(id).and_then(|it| it.as_media()) else { return false };
                let (MediaRef::File { path }, Some(read)) = (&m.media, &m.last_read) else { return false };
                let Ok(file) = self.media.follow(path) else { return false };
                stamp(&file).is_none() || crate::doc_path::spelled_out(&file) == read.file
            })
            .collect();
        self.note_reads(&saved);
    }

    /// Keep each of `reads`, a read of the file a path names, as the latest read at that path. An
    /// import's or a link's read is its own item's: another item on the file keeps the source it
    /// opened, and its record, until the watcher reads the file again for it (its record no longer
    /// matches the file, [`Self::apply_media_stamps`]) or a history change gives it the read.
    fn keep_reads(&mut self, reads: impl IntoIterator<Item = (String, FileRecord)>) {
        for (path, read) in reads {
            self.media_stamps.entry(path).or_default().read = Some(read);
        }
    }

    /// [`Self::keep_reads`], and give each read to every item naming its path, where the read was
    /// made for all of them: a look of the watcher's at the file, or a read of the pool's files
    /// opened anew.
    fn give_reads(&mut self, reads: impl IntoIterator<Item = (String, FileRecord)>) {
        let reads: Vec<(String, FileRecord)> = reads.into_iter().collect();
        let paths: BTreeSet<String> = reads.iter().map(|(path, _)| path.clone()).collect();
        self.keep_reads(reads);
        self.take_reads(|path| paths.contains(path));
    }

    /// Forget the reads kept for the project before: another project's history brings back none
    /// of its records.
    pub(crate) fn forget_reads(&mut self) {
        self.media_stamps.retain(|_, seen| {
            seen.read = None;
            seen.stamp.is_some()
        });
    }

    /// Each item takes the latest read of the file at the path it names, whichever item, edit or
    /// look it was made for. What was read of a file is a fact about the file, not an edit: the
    /// watcher and the reads of a project opened or of files that came back give it to every item
    /// on the path without an undo step, and an edit's own read (an import, a link) is no less true
    /// once the edit is undone. So the project a history change
    /// brings back (undo, redo, a revert, a roll-back) takes it too: no history change brings back
    /// a record older than what FilmCraft has read of the file since.
    ///
    /// This is the one place an item's record changes without the read that changes it opening a
    /// source for it: an item whose record changes lets go of the source the pool opened under the
    /// old one, and of its proxy's ([`MediaPool::remove`], which moves its generation), so it reads
    /// the file anew and no picture cached before stands for one read after.
    pub(crate) fn take_latest_reads(&mut self) {
        self.take_reads(|_| true);
    }

    /// [`Self::take_latest_reads`] for the items whose paths `at` takes.
    fn take_reads(&mut self, at: impl Fn(&str) -> bool) {
        let newer: Vec<(ItemId, FileRecord)> = self
            .project
            .items
            .values()
            .filter_map(|it| {
                let m = it.as_media()?;
                let MediaRef::File { path } = &m.media else { return None };
                if !at(path) {
                    return None;
                }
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
                self.media.remove(id);
            }
        }
    }
}
