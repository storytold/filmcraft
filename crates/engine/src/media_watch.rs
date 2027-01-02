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
//! the file before is stale, [`MediaClip::proxy_is_stale`]), whose identity, taken from the file
//! that open held and not from a second look at its path, relinking compares against; the media pool swaps in the new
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
//! read there. Every item naming the path takes a read of the watcher's at once, a read anew of a
//! project opened or of files that came back once it lands ([`Session::read_anew`],
//! [`Session::land_reads`]: the newest read asked for there, or a proxy job's own copy of the same
//! file made since), and any read at a history change ([`Session::take_latest_reads`]); an item
//! whose record changes so lets go of the source opened under the old one.
//!
//! The file of media made offline is not looked at, but it keeps the stamp it was last seen with
//! for as long as an item uses it, and a change found while only made-offline media uses the file
//! is not taken as seen: nothing could read it, so it is still owed when the media comes back (an
//! undo of Make Offline), also when the media went offline or came back while a look ran.
//!
//! [`MediaInfo`]: filmcraft_media::MediaInfo
//! [`MediaClip::last_read`]: filmcraft_project::MediaClip::last_read
//! [`MediaClip::proxy_is_stale`]: filmcraft_project::MediaClip::proxy_is_stale

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_media::{MediaInfo, MediaKind};
use filmcraft_project::{FileRecord, ItemId, ItemKind, MediaClip, MediaRef, Project, ProjectItem};
use filmcraft_time::{FrameRate, format_timecode_frames, parse_timecode};
use serde_json::{Value, json};

use crate::clip_ops::FILE_TC;
use crate::media_pool::{Identify, OfflineChange};
use crate::{MediaPool, Result, Services, Session};

/// A file's size and modification time.
pub type Stamp = filmcraft_project::FileStamp;

/// What FilmCraft last saw of a media file, by the path its items name ([`Session::media_stamps`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// The stamp the watcher last took as seen (a change only made-offline media could read is
    /// not), kept while an item names the path: a change is told from it.
    pub stamp: Option<Stamp>,
    /// The latest read of the file at the path, whole: every read of an item's file puts its
    /// record here as well as in the item. Kept while the project is open, whether or not an item
    /// names the path now, as its history can bring back any path.
    pub read: Option<FileRecord>,
    /// The media info the latest read found, as an item that records the read and has its identity
    /// held it ([`Session::keep_found`]: an import, a link, the watcher's look, and the items of
    /// both projects at each history change), with that read: one for each way of reading the file
    /// that gives other details ([`reads_alike`]: a sequence at each rate, and the file not as a
    /// sequence), so two items on the path that read it differently each keep their own. Only the
    /// latest read's are kept. A history change gives one to an item on the path that doesn't hold
    /// it itself ([`Session::carry_details`]), though the items that did are gone: an item given it
    /// keeps its own identity, which proves nothing of the read.
    pub found: Vec<(FileRecord, MediaInfo)>,
}

/// Whether media info `a` and `b`, two reads of one path, read the file the same way, so one item's
/// can be another's. The rate of an image sequence is chosen for each item as it is imported, and
/// its length follows from it: a sequence at another rate is not this item's, nor is the file read
/// as a still rather than a sequence (a sequence and its first frame alone differ). A file can lose
/// its picture or gain one, and a still's rate, also chosen as it is imported, is put back after
/// ([`Session::carry_details`]), so neither tells reads apart.
fn reads_alike(a: &MediaInfo, b: &MediaInfo) -> bool {
    let sequence = |i: &MediaInfo| i.kind == MediaKind::ImageSequence;
    sequence(a) == sequence(b) && (!sequence(a) || a.frame_rate() == b.frame_rate())
}

/// Stamps of the project's media files taken on a worker thread.
pub type MediaScan = Arc<Mutex<Option<Vec<(String, Option<Stamp>)>>>>;

/// The stamp of the file at `path`, where it is there and the host keeps times
/// ([`Services::file_stamp`]).
fn stamp(services: &dyn Services, path: &str) -> Option<Stamp> {
    services.file_stamp(path).ok().flatten()
}

/// Timecode frame `frame`, counted at `from`'s rate and drop-frame flag, as the frame `to` gives
/// the same label (the same time where `to` can't read that label).
fn recount(frame: i64, from: (FrameRate, bool), to: (FrameRate, bool)) -> i64 {
    if from == to {
        return frame;
    }
    let label = format_timecode_frames(frame, from.0, from.1);
    parse_timecode(&label, to.0, to.1, 0).unwrap_or_else(|_| to.0.frame_at(from.0.tick_of(frame)))
}

/// A file a proxy's record needs read anew ([`due_reads`]): the path its items name, the file the
/// pool opens there, and the record its stat alone gives, with no identity, which the path's items
/// keep until the read lands.
#[derive(Clone, Debug)]
pub(crate) struct Due {
    path: String,
    file: String,
    stat: FileRecord,
}

/// The reads anew asked for ([`Session::read_anew`]) and not landed yet.
#[derive(Default)]
pub(crate) struct PendingReads {
    /// How many reads anew have been asked for: one asked for later has a higher number, and is
    /// the newer read. A media job's thread reads this count as its copy opens, so a proxy job's
    /// copy counts as a read made then ([`crate::proxies::JobOutput::reads_opened`]).
    pub(crate) asked: Arc<AtomicU64>,
    /// Each path whose items hold a record no whole read has replaced yet: the stat it was asked
    /// with, and what the items record meanwhile ([`Session::land_reads`]).
    awaited: HashMap<String, Awaited>,
    /// The jobs making the reads, whose reads land once they finish ([`Session::poll_reads`]).
    jobs: Vec<ReadJob>,
}

impl PendingReads {
    /// Whether no job's reads are still to land.
    pub(crate) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Whether the read asked for last at `path` is still on its way: its job is still queued.
    /// Until it lands, what the path's items record is provisional: a proxy job's copy may stand
    /// in for that read, which can still tell of a newer file at the very size and time the copy
    /// found. Once its job is gone (the read landed, told nothing, or was the project before's,
    /// whose job [`Session::poll_reads`] drops), no read can replace what the path's items hold,
    /// so it is settled.
    pub(crate) fn awaits(&self, path: &str) -> bool {
        self.awaited.get(path).is_some_and(|a| self.jobs.iter().any(|job| job.asked == a.asked))
    }
}

/// What a path awaits: the read asked for last there, by its number, the record the stat it was
/// asked with gave, and what the path's items record while it awaits, that stat's record or a
/// proxy job's own copy of the file that landed first ([`Session::land_reads`]).
/// A new request takes the path over: its stat is the awaited one, whatever landed under the old.
struct Awaited {
    asked: u64,
    stat: FileRecord,
    record: FileRecord,
}

/// How a whole read of a file came to be made, which decides whether it lands
/// ([`Session::land_reads`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Made {
    /// By the job reading anew with this number.
    Asked(u64),
    /// By a proxy job's own copy of the file, opened once this many reads anew had been asked
    /// for.
    Since(u64),
}

/// What a whole read coming in does at a path that awaits one ([`Session::land_reads`]).
enum Landing {
    /// Lands nowhere and the path awaits on: an older read, one that tells no more than the
    /// stat, or a copy of what the path records already.
    Nowhere,
    /// A proxy job's copy standing in for the awaited read until it comes: the items record it,
    /// and the path goes on awaiting the read asked for last there, which may tell of a newer
    /// file than any the copy opened.
    Copy,
    /// The read asked for last at the path, and not what the items record yet: they take it, and
    /// the path awaits no read after it. Taken also where its order against a copy that landed
    /// first can't be known, the copy's stamp and its own being the stat's: of two outcomes
    /// whose order is unknown, the one that leaves a proxy stale mends itself on the next look,
    /// the one that leaves it wrongly current doesn't.
    Read,
    /// The read asked for last at the path, which the items record already: the wait ends, and
    /// nothing changes.
    Recorded,
}

impl Awaited {
    /// How `read`, a whole read of the file made as `made` says, bears on what this path awaits:
    /// it tells more than the stat, and is the read asked for last ([`Made::Asked`]), or a read
    /// of the stat's file at its stamp made since that was asked for ([`Made::Since`]: a proxy
    /// job's copy opened after the stat). A read asked for before, or made before, is older than
    /// the stat and never lands, whatever it read. One that couldn't read the file tells no more
    /// than the stat, so the path still awaits a read, which a proxy job's copy made once the
    /// file opens can be.
    fn landing(&self, read: &FileRecord, made: Made) -> Landing {
        if *read == self.stat {
            return Landing::Nowhere;
        }
        match made {
            Made::Asked(n) if n != self.asked => Landing::Nowhere,
            Made::Asked(..) => {
                if *read == self.record {
                    Landing::Recorded
                } else {
                    Landing::Read
                }
            }
            Made::Since(n) if n >= self.asked && read.file == self.stat.file && read.stamp == self.stat.stamp => {
                if *read == self.record {
                    Landing::Nowhere
                } else {
                    Landing::Copy
                }
            }
            Made::Since(..) => Landing::Nowhere,
        }
    }
}

/// A job reading anew the files of a project opened, or of files that came back after they were
/// missing ([`Session::read_anew`]), and its reads once it finishes ([`Session::poll_reads`]).
struct ReadJob {
    job: u64,
    /// `Session::document_epoch` when the job started: another project's paths are not these.
    epoch: u64,
    /// The number its reads were asked for by ([`PendingReads::asked`]).
    asked: u64,
    reads: Arc<Mutex<Vec<(Due, FileRecord)>>>,
}

/// The reads anew that `items`' records need where the pool opens their files anew without the
/// watcher: those of items with a proxy made from a recorded file (file media not made offline)
/// whose record may no longer describe the file their path reaches now (another file, another
/// stamp, or no identity), and those whose path still awaits a read ([`PendingReads::awaits`]:
/// what its items record may be a proxy job's copy standing in for the awaited read, and another
/// file may have come to the path since that copy opened), each path once, from a stat of each
/// file and nothing read. Nothing compares the record of an item without such a proxy before the
/// watcher's next look, which compares its file with it, so it is left as recorded, at no read:
/// opening a project of thousands of clips reads only what its proxies need. A file that isn't
/// there is due no read. On a host without stamps (the browser) a stat can't show a file
/// unchanged, so every such item's file is due one.
fn due_reads(p: &Project, pool: &MediaPool, services: &dyn Services, items: &[ItemId], pending: &PendingReads) -> Vec<Due> {
    let mut due: BTreeMap<String, Due> = BTreeMap::new();
    for &item in items {
        let Some(m) = p.item(item).and_then(|it| it.as_media()).filter(|m| !m.offline && m.proxy_made_from.is_some()) else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        if due.contains_key(path) {
            continue;
        }
        let Ok(file) = pool.follow(path) else { continue };
        let Ok(now) = services.file_stamp(&file) else { continue };
        let spelled = crate::doc_path::spelled_out(&file);
        // A record that matches the file to the look, identity and all, is a settled one and no
        // read is due; an awaited path's record is settled by nothing until the read lands.
        if now.is_some() && !pending.awaits(path) && m.last_read.as_ref().is_some_and(|r| r.file == spelled && r.stamp == now && r.identity.is_some()) {
            continue;
        }
        due.insert(path.clone(), Due { path: path.clone(), file, stat: FileRecord { file: spelled, stamp: now, identity: None } });
    }
    due.into_values().collect()
}

/// Read each of `due`'s files whole, once however many paths reach it, through one open
/// ([`crate::media_pool::read_record`]); one that won't open keeps the record its stat gave. Stops
/// at a cancel, with the reads made until then.
fn read_due(due: Vec<Due>, services: &dyn Services, progress: &filmcraft_export::Progress) -> Vec<(Due, FileRecord)> {
    let mut read: HashMap<String, FileRecord> = HashMap::new();
    let mut reads = Vec::new();
    for d in due {
        if progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        let record = read
            .entry(d.stat.file.clone())
            .or_insert_with(|| crate::media_pool::read_record(&d.file, services, Identify::IfReadable).unwrap_or_else(|_| d.stat.clone()))
            .clone();
        progress.done.fetch_add(1, Ordering::Relaxed);
        reads.push((d, record));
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
    let now = media_files(&s.project, &s.media).into_iter().map(|(p, file)| (p, stamp(&*s.services, &file))).collect();
    s.apply_media_stamps(now)
}

impl Session {
    /// Start stamping the project's media files on a worker thread, unless a look is still
    /// running (or the build has no files to look at: the web app).
    pub fn start_media_scan(&mut self) {
        if self.media_scan.is_some() || cfg!(target_arch = "wasm32") || !has_media_files(&self.project) {
            return;
        }
        let (project, pool, services) = (self.project.clone(), self.media.clone(), self.services.clone());
        let slot: MediaScan = Arc::default();
        let out = slot.clone();
        let spawned = std::thread::Builder::new().name("media-watch".into()).spawn(move || {
            let stamps = media_files(&project, &pool).into_iter().map(|(p, file)| (p, stamp(&*services, &file))).collect();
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
    ///
    /// The stamps are of the files the project used when the look began, and the project may have
    /// changed since: media made offline, or brought back by an undo. A changed file's stamp moves
    /// to the new one only when media not made offline is there to read the change, and every file
    /// an item still uses keeps a stamp: a change no item read is never recorded as seen, or the
    /// media that comes back would keep the old file's details (its length, its picture size).
    fn apply_media_stamps(&mut self, now: Vec<(String, Option<Stamp>)>) -> Result<Value> {
        // Only the files the project uses now keep their stamps; every read is kept.
        let mut before: HashMap<String, Seen> = std::mem::take(&mut self.media_stamps);
        // Each file the project's media uses now, and whether any media on it is not made offline.
        let mut used: HashMap<&str, bool> = HashMap::new();
        // What each item on a path records of its file: a read made for one item (an import, a
        // link) is the latest at the path, but another item on the file still records its own.
        let mut recorded: HashMap<&str, Vec<&FileRecord>> = HashMap::new();
        for m in self.project.items.values().filter_map(|it| it.as_media()) {
            if let MediaRef::File { path } = &m.media {
                *used.entry(path.as_str()).or_default() |= !m.offline;
                if !m.offline
                    && let Some(read) = &m.last_read
                {
                    recorded.entry(path.as_str()).or_default().push(read);
                }
            }
        }
        let mut changed = BTreeMap::new();
        for (path, stamp) in now {
            let mut seen = before.remove(&path).unwrap_or_default();
            match (seen.stamp, stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (_, None) => {}
                // Changed, but all the media on it was made offline since the look began: nothing
                // reads the change now, so the last stamp stays and the change is owed to the media
                // that comes back. Media still online on the file reads it below and the stamp
                // moves, or that media would read the file again on every look.
                (Some(last), Some(new)) if last != new && used.get(path.as_str()) == Some(&false) => {}
                (last, Some(new)) => {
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
                    if last.is_some_and(|l| l != new) || behind {
                        changed.insert(path.clone(), new);
                    }
                    seen.stamp = Some(new);
                }
            }
            if seen != Seen::default() {
                self.media_stamps.insert(path, seen);
            }
        }
        // A file the look did not take keeps its last stamp while an item uses it: its media was
        // offline when the look began, and may still be, or be back by an undo. Seen for the first
        // time by the next look, a change made meanwhile would only be remembered, and never read.
        // A path no item uses keeps only its read.
        for (path, seen) in before {
            let seen = if used.contains_key(path.as_str()) { seen } else { Seen { stamp: None, ..seen } };
            if seen != Seen::default() {
                self.media_stamps.insert(path, seen);
            }
        }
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
                    reads.insert(path.clone(), record.clone());
                    fresh.push((*id, path.clone(), info, record, src));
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
        for (id, path, info, record, src) in fresh {
            let Some(it) = p.item_mut(id) else { continue };
            crate::clip_ops::take_file_info(it, info);
            if let Some(m) = it.as_media_mut() {
                // from the open above: a file renamed over the path since must not become the one Make Offline may delete (#5863)
                if record.identity.is_some() {
                    m.identity = record.identity;
                }
                m.last_read = Some(record);
                self.media.insert_reopened_file(id, &path, src, m.interpret.raw);
                *self.media_revisions.entry(id).or_default() += 1;
                refreshed.push(id);
            }
        }
        // Every other item at a path read takes its read. One whose file won't open lets go of
        // the source opened from the file before, so it shows the file as it is (the slate, until
        // it opens) rather than the old file through a source still holding it, and a proxy made
        // from that file is stale. Its identity is kept: Make Offline trusts it as the file the
        // project imported or linked.
        self.give_reads(reads);
        let project = self.project.clone();
        self.keep_found(refreshed.iter().filter_map(|id| project.item(*id)));
        self.bump_view();
        Ok(json!({"refreshed": refreshed.iter().map(|i| i.0).collect::<Vec<_>>()}))
    }

    /// Read anew, on a background job, the files of `items` whose records a proxy needs read
    /// again, where the pool opens them anew without the watcher: a project opened, files that
    /// came back after they were missing ([`due_reads`]). Nothing is read here. Until a whole read
    /// of a file lands ([`Self::land_reads`]), every item on its path records what a stat of it
    /// tells, with no identity, so a proxy made from the file proves nothing yet and the original
    /// plays. A path read anew again awaits only the newer read. Not an edit; the items'
    /// identities, which relinking checks against, are left as import or a link recorded them.
    pub(crate) fn read_anew(&mut self, items: &[ItemId]) {
        let due = due_reads(&self.project, &self.media, &*self.services, items, &self.pending_reads);
        if due.is_empty() {
            return;
        }
        self.give_reads(due.iter().map(|d| (d.path.clone(), d.stat.clone())).collect::<Vec<_>>());
        // released after the stats above: a job's copy that sees this number (acquired before it
        // opens) opens after them
        let asked = self.pending_reads.asked.fetch_add(1, Ordering::Release) + 1;
        for d in &due {
            self.pending_reads.awaited.insert(d.path.clone(), Awaited { asked, stat: d.stat.clone(), record: d.stat.clone() });
        }
        let id = self.next_job_id();
        let job = crate::Job::new(id, "Checking proxies are up to date".into(), crate::JobKind::Other);
        job.progress.total.store(due.len() as u64, Ordering::Relaxed);
        let (prog, res, services) = (job.progress.clone(), job.result.clone(), self.services.clone());
        let reads: Arc<Mutex<Vec<(Due, FileRecord)>>> = Arc::default();
        let out = reads.clone();
        let run = move || {
            let t0 = web_time::Instant::now();
            let read = read_due(due, &*services, &prog);
            *out.lock().unwrap_or_else(PoisonError::into_inner) = read;
            let secs = t0.elapsed().as_secs_f64();
            let report = if prog.cancel.load(Ordering::Relaxed) {
                Err("cancelled".to_string())
            } else {
                *prog.status.lock().unwrap_or_else(PoisonError::into_inner) = format!("Done in {secs:.1}s");
                Ok(filmcraft_export::Report { frames: prog.done.load(Ordering::Relaxed), seconds: secs, ..Default::default() })
            };
            prog.finished.store(true, Ordering::Relaxed);
            *res.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
        };
        let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
        self.jobs.push(job);
        self.pending_reads.jobs.push(ReadJob { job: id, epoch: self.document_epoch, asked, reads });
        if cfg!(target_arch = "wasm32") {
            run();
        } else {
            // a thread that can't start fails the job, saying why; the items keep the records
            // their stats gave, so their proxies prove nothing and the originals play
            let _ = crate::export_tools::spawn_job(self, id, "filmcraft-read-anew", run);
        }
    }

    /// Land the reads of finished [`Self::read_anew`] jobs ([`Self::land_reads`]). The reads of a
    /// project opened before land nowhere. Called with the other jobs' results
    /// ([`Session::poll_persistence`]) and before each command (headless sessions).
    pub(crate) fn poll_reads(&mut self) {
        for pending in std::mem::take(&mut self.pending_reads.jobs) {
            let job = self.jobs.iter().find(|j| j.id == pending.job);
            if pending.epoch != self.document_epoch {
                if let Some(j) = job {
                    j.progress.cancel.store(true, Ordering::Relaxed);
                }
            } else if job.is_none_or(|j| j.progress.finished.load(Ordering::Relaxed)) {
                let reads = std::mem::take(&mut *pending.reads.lock().unwrap_or_else(PoisonError::into_inner));
                self.land_reads(reads.into_iter().map(|(due, read)| (due.path, read, Made::Asked(pending.asked))).collect());
            } else {
                self.pending_reads.jobs.push(pending);
            }
        }
    }

    /// Land `reads`, whole reads of the files at their paths, each made as it says, at the paths
    /// that await one ([`Awaited::landing`]). A read asked for last at its path lands as the
    /// latest read at the path, where the record awaited is still that, and as the record of each
    /// item on the path still recording what was awaited there — the stat's, or a proxy job's own
    /// copy of the file the stat names, at its stamp, opened since, which lands in its place and
    /// keeps the path awaiting until the read asked for last comes. That read lands too where it
    /// differs, even when a copy landed first and its order against the copy can't be known: a
    /// proxy left stale by mistake is read again, one left current for a file FilmCraft hasn't
    /// read is not. Each landed read lets go of the source opened under the record it replaces, as
    /// the watcher's reads do ([`Self::give_reads`]). An older read lands nowhere, and so does any
    /// read where a read made since (the watcher's, an import's, a link's) took the record
    /// awaited.
    pub(crate) fn land_reads(&mut self, reads: Vec<(String, FileRecord, Made)>) {
        // each path's landed read, with the record of its file it replaces
        let mut landed: HashMap<String, (FileRecord, FileRecord)> = HashMap::new();
        for (path, read, made) in reads {
            let Entry::Occupied(mut awaited) = self.pending_reads.awaited.entry(path) else { continue };
            let record = awaited.get().record.clone();
            let (path, takes) = match awaited.get().landing(&read, made) {
                Landing::Nowhere => continue,
                // the items hold the copy now; the read asked for last there may tell of a file
                // the copy's open didn't reach, and still has to come
                Landing::Copy => {
                    awaited.get_mut().record = read.clone();
                    (awaited.key().clone(), true)
                }
                Landing::Read => (awaited.remove_entry().0, true),
                Landing::Recorded => (awaited.remove_entry().0, false),
            };
            if !takes {
                continue;
            }
            if let Some(seen) = self.media_stamps.get_mut(&path)
                && seen.read.as_ref() == Some(&record)
            {
                seen.read = Some(read.clone());
            }
            // the items match against the record they held before this batch: where a path lands
            // twice in it (one job's copies of two items on the path), the later read replaces that
            match landed.entry(path) {
                Entry::Occupied(mut l) => l.get_mut().1 = read,
                Entry::Vacant(v) => {
                    v.insert((record, read));
                }
            }
        }
        if landed.is_empty() {
            return;
        }
        let newer: Vec<(ItemId, FileRecord)> = self
            .project
            .items
            .values()
            .filter_map(|it| {
                let m = it.as_media()?;
                let MediaRef::File { path } = &m.media else { return None };
                let (record, read) = landed.get(path)?;
                (m.last_read.as_ref() == Some(record)).then(|| (it.id, read.clone()))
            })
            .collect();
        let ids: Vec<ItemId> = newer.iter().map(|(id, _)| *id).collect();
        self.take_records(newer);
        // a revert or roll-back can skip every step that holds these, so keep what they read now
        let items: Vec<ProjectItem> = ids.iter().filter_map(|id| self.project.item(*id).cloned()).collect();
        self.keep_found(&items);
        self.bump_view();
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
        let project = self.project.clone();
        self.keep_found(items.iter().filter_map(|id| project.item(*id)));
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
                stamp(&*self.services, &file).is_none() || crate::doc_path::spelled_out(&file) == read.file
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
        self.pending_reads.awaited.clear();
        self.media_stamps.retain(|_, seen| {
            seen.read = None;
            seen.found.clear();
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
    /// The record alone would leave the item with the details of the file before the read, and the
    /// watcher would not read it again. So the item brought back takes the media info an item that
    /// records that read of the same path and has its identity held, but keeps its own start
    /// timecode ([`Self::carry_details`]): its own in `previous`, the project before the history
    /// change, else what the session kept of any such item ([`Seen::found`], kept as an import, a
    /// link or the watcher gave an item the read, and here for the items of `previous` and of the
    /// project brought back, before any item changes; one for each way of reading the file, so
    /// items on the path at two sequence rates each find their own). So the info comes though the
    /// item that held it was deleted by an edit since, or is only in the project brought back, and
    /// again at every later history change, though the item's own identity proves nothing of the
    /// read. It takes the identity too only from itself: Make Offline deletes by the identity,
    /// and another item's read may have opened a replacement this one was never linked to. An image
    /// sequence only takes them from a sequence at the same rate. Where no item was ever given what
    /// the read found (a read anew, a file that won't open), only the record comes. A later history
    /// change brings the rest once an item holds it: where both have an identity, a record that
    /// matches the read beside another one marks an item still behind. An item whose own details never came from a file (no identity:
    /// media an EDL names, say) takes only the record at every history change. So does an item that
    /// is made offline in the project brought back: nothing read a file for it, and Make Offline
    /// deletes by its identity, which must stay that of the file it was linked to. Once a history
    /// change brings it back online, it takes the rest like any other.
    ///
    /// Here, and where a read anew lands, an item's record or details change without the read that
    /// changes them opening a source for it, so such an item lets go of the sources opened under
    /// the old ones ([`Self::take_records`], [`MediaPool::drop_sources`]).
    pub(crate) fn take_latest_reads(&mut self, previous: &Project) {
        // what the items of both projects hold of the latest reads, before any item here changes
        let restored = self.project.clone();
        self.keep_found(previous.items.values().chain(restored.items.values()));
        let newer = self.newer_reads(|_| true);
        // and the items an earlier history change gave only the record, or another item's details
        let behind =
            self.reads_where(|_| true, |m, read| m.last_read.as_ref() == Some(read) && m.identity.zip(read.identity).is_some_and(|(own, found)| own != found));
        for (id, read) in &newer {
            self.carry_details(*id, read, previous);
        }
        for (id, read) in behind {
            // its record stays, but what the pool opened for it may answer with the old details: its
            // proxy's source does
            if self.carry_details(id, &read, previous) {
                self.media.drop_sources(id, OfflineChange::Keep);
            }
        }
        self.take_records(newer);
    }

    /// Give item `id` what `read`, the read it is about to record, found: from itself in
    /// `previous`, where it holds it, else what an item that held it read the same way was kept
    /// with ([`Seen::found`], [`Self::keep_found`]). The item's info name stays, and
    /// so does the rate chosen for a sequence or a still. Each clip's Motion anchor keeps its spot
    /// in a picture of another size, as at a relink.
    ///
    /// The start timecode stays too, as do the clips that were placed against it: Align Timecode
    /// moves them by the difference between it and a linked file's, so after an undone link the
    /// file's own start here would make the same link move nothing. It keeps its label, recounted
    /// where the file counts its timecode another way now.
    ///
    /// The identity comes only from the item itself: Make Offline deletes by it and relinking
    /// checks against it, so it is that of a file the item was imported from, linked to or read
    /// again at by the watcher. Another item's read at the path may have opened a replacement this
    /// item was never linked to; from it the item takes only what the file is now.
    ///
    /// Whether the item took any.
    fn carry_details(&mut self, id: ItemId, read: &FileRecord, previous: &Project) -> bool {
        let Some(m) = self.project.item(id).and_then(|it| it.as_media()) else { return false };
        // without an identity of its own, the item's details are what a document says, not a file;
        // made offline, it keeps them and the identity Make Offline may delete by
        if read.identity.is_none() || m.identity.is_none() || m.offline {
            return false;
        }
        let MediaRef::File { path } = &m.media else { return false };
        // details an item holds having read the file another way (a sequence at another rate) are
        // not this item's
        let fits = |info: &MediaInfo| reads_alike(info, &m.info);
        let holds = |it: &&ProjectItem| {
            it.as_media().is_some_and(|k| k.media == m.media && fits(&k.info) && k.identity == read.identity && k.last_read.as_ref() == Some(read))
        };
        let own = previous.item(id).filter(holds);
        let known = match own.and_then(|it| it.as_media()) {
            Some(k) => k.info.clone(),
            None => match self.media_stamps.get(path).and_then(|seen| seen.found.iter().find(|(at, info)| at == read && fits(info))) {
                Some((_, info)) => info.clone(),
                None => return false,
            },
        };
        let mut next = m.clone();
        let (start, count) = (m.info.start_timecode, (m.frame_rate(), m.info.drop_frame_timecode));
        // a sequence's info name is its item's name
        next.info = MediaInfo { name: m.info.name.clone(), ..known };
        // a still's rate too is chosen as it is imported, and only its rate
        let stills = m.info.kind == MediaKind::Still && next.info.kind == MediaKind::Still;
        if let (Some(rate), Some(v)) = (m.info.video.as_ref().filter(|_| stills).map(|v| v.frame_rate), next.info.video.as_mut()) {
            v.frame_rate = rate;
        }
        if own.is_some() {
            next.identity = read.identity;
        }
        let now = (next.frame_rate(), next.info.drop_frame_timecode);
        next.info.start_timecode = start.map(|f| recount(f, count, now));
        // already given what the file is now by another item's read, at an earlier history change
        if next.info == m.info && next.identity == m.identity {
            return false;
        }
        let p = Arc::make_mut(&mut self.project);
        let size = p.source_size(id);
        if let Some(it) = p.item_mut(id) {
            let Some(m) = it.as_media_mut() else { return false };
            *m = next;
            // the file's own start, which Modify Timecode's reset goes back to
            if let Some(own) = it.metadata.get_mut(FILE_TC)
                && let Ok(f) = own.parse::<i64>()
            {
                *own = recount(f, count, now).to_string();
            }
        }
        if let (Some(from), Some(to)) = (size, p.source_size(id)) {
            crate::relink::rescale_anchors(p, id, from, to);
        }
        true
    }

    /// Keep, in [`Seen::found`], the media info of each of `items` that holds the latest read at
    /// its path: it records that read and has its identity, so its info is what the read found,
    /// read its way. One entry is kept for each way of reading the file ([`reads_alike`]), in place
    /// of the entries of older reads. Called wherever an item may come to hold a read (an import,
    /// a link, the watcher's look) and, at a history change, for the items of both projects, so a
    /// history change later finds what the read found though every item that held it is gone by
    /// then: deleted by an edit, or left in a step the history went past.
    fn keep_found<'a>(&mut self, items: impl IntoIterator<Item = &'a ProjectItem>) {
        for m in items.into_iter().filter_map(|it| it.as_media()) {
            let MediaRef::File { path } = &m.media else { continue };
            let Some(seen) = self.media_stamps.get_mut(path) else { continue };
            let Some(read) = seen.read.as_ref().filter(|r| r.identity.is_some() && m.identity == r.identity && m.last_read.as_ref() == Some(*r)).cloned()
            else {
                continue;
            };
            seen.found.retain(|(at, info)| *at == read && !reads_alike(info, &m.info));
            seen.found.push((read, m.info.clone()));
        }
    }

    /// Each item whose path `at` takes gets the latest read there as its record.
    fn take_reads(&mut self, at: impl Fn(&str) -> bool) {
        let newer = self.newer_reads(at);
        self.take_records(newer);
    }

    /// The items whose paths `at` takes and whose record is not the latest read there, each with
    /// that read.
    fn newer_reads(&self, at: impl Fn(&str) -> bool) -> Vec<(ItemId, FileRecord)> {
        self.reads_where(at, |m, read| m.last_read.as_ref() != Some(read))
    }

    /// The items whose paths `at` takes and which `takes` beside the latest read there, each with
    /// that read.
    fn reads_where(&self, at: impl Fn(&str) -> bool, takes: impl Fn(&MediaClip, &FileRecord) -> bool) -> Vec<(ItemId, FileRecord)> {
        self.project
            .items
            .values()
            .filter_map(|it| {
                let m = it.as_media()?;
                let MediaRef::File { path } = &m.media else { return None };
                if !at(path) {
                    return None;
                }
                let read = self.media_stamps.get(path)?.read.as_ref()?;
                takes(m, read).then(|| (it.id, read.clone()))
            })
            .collect()
    }

    /// Each of `newer`'s items records its read, and lets go of the source the pool opened under
    /// its record before, and of its proxy's ([`MediaPool::drop_sources`], which moves its
    /// generation), so it reads the file anew and no picture cached before stands for one read
    /// after. A read moves no offline flag, so the item keeps its offline record: media made
    /// offline still says so to a request that kept it online, and media brought back keeps a
    /// stale slate off it.
    fn take_records(&mut self, newer: Vec<(ItemId, FileRecord)>) {
        if newer.is_empty() {
            return;
        }
        let p = Arc::make_mut(&mut self.project);
        for (id, read) in newer {
            if let Some(m) = p.item_mut(id).and_then(|it| it.as_media_mut()) {
                m.last_read = Some(read);
                self.media.drop_sources(id, OfflineChange::Keep);
            }
        }
    }
}
