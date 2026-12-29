//! Settings ▸ Media ▸ Automatically refresh growing files: media files that change on disk while
//! the project is open are read again, whether they are still being written (a recording, an
//! ingest) or were replaced (a render from EffectCraft or After Effects written over the file a
//! clip uses).
//!
//! Each file media item's file is compared by size and modification time with what it was when
//! last seen. Sequences also compare their ordered frame slots, including gaps and present
//! frames without stamps. Only completely observed sequences can prove a proxy current.
//! The desktop app takes the stamps every *Refresh growing files every* seconds and as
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

use filmcraft_media::{MediaError, MediaInfo, VideoStreamInfo};
use filmcraft_project::{FileRecord, ItemId, ItemKind, MediaClip, MediaRef, Project};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::media_pool::{Identify, ImageSequenceObservation, OfflineChange, image_sequence_frames, observe_image_sequence, read_record, read_sequence_record};
use crate::{MediaPool, Result, Services, Session};

/// A file's size and modification time.
pub type Stamp = filmcraft_project::FileStamp;

/// A media path as the pool opens it. Its first frame can also be a separate still item.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaPath {
    path: String,
    sequence: bool,
}

impl MediaPath {
    pub(crate) fn of(media: &MediaClip) -> Option<Self> {
        let MediaRef::File { path } = &media.media else { return None };
        Some(Self { path: path.clone(), sequence: media.info.kind == filmcraft_media::MediaKind::ImageSequence })
    }

    #[cfg(test)]
    pub(crate) fn file(path: impl Into<String>) -> Self {
        Self { path: path.into(), sequence: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SequenceLook {
    Missing,
    Unavailable(Option<Stamp>),
    Observed(ImageSequenceObservation, Option<Stamp>),
}

impl SequenceLook {
    fn first_stamp(self) -> Option<Stamp> {
        match self {
            Self::Observed(_, first) | Self::Unavailable(first) => first,
            Self::Missing => None,
        }
    }

    fn proves(self, record: &FileRecord) -> bool {
        matches!(self, Self::Observed(sequence, first) if first == record.stamp && sequence.complete_stamp() == record.current_sequence_stamp())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SequenceCheck {
    look: SequenceLook,
    read_requests: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    File(Stamp),
    Sequence(SequenceCheck),
}

impl Observation {
    fn first_stamp(self) -> Option<Stamp> {
        match self {
            Self::File(stamp) => Some(stamp),
            Self::Sequence(check) => check.look.first_stamp(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct InstalledSequence {
    slots: ImageSequenceObservation,
    duration: Tick,
    video: Option<VideoStreamInfo>,
}

impl InstalledSequence {
    fn new(slots: ImageSequenceObservation, info: &MediaInfo) -> Self {
        Self { slots, duration: info.duration, video: info.video.clone() }
    }

    // Duration and stream details come from the source. The item's timecode can be edited
    // without any source change and must not trigger an otherwise unnecessary reopen.
    fn matches(&self, slots: ImageSequenceObservation, info: &MediaInfo) -> bool {
        self.slots == slots && self.duration == info.duration && self.video == info.video
    }
}

/// What FilmCraft last saw of a media file, by the path its items name ([`Session::media_stamps`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// The stamp the watcher last took as seen (a change only made-offline media could read is
    /// not), kept while an item names the path: a change is told from it.
    stamp: Option<Stamp>,
    /// The latest look in this document, including a failed enumeration. No look is None.
    sequence_check: Option<SequenceCheck>,
    /// The observation under which the source last failed to open. Only manual refreshes
    /// try this unchanged observation again.
    failed_sequence: Option<SequenceLook>,
    /// Observations paired with installed per-item source info. A proxy read cannot advance these.
    installed_sequences: HashMap<ItemId, InstalledSequence>,
    /// Records from the saved document, kept until the first successful watcher open.
    /// A proxy verification may replace an item's `last_read` before that open.
    saved_sequence_reads: HashMap<ItemId, FileRecord>,
    /// The latest read of the file at the path, whole: every read of an item's file puts its
    /// record here as well as in the item. Kept while the project is open, whether or not an item
    /// names the path now, as its history can bring back any path.
    pub read: Option<FileRecord>,
}

impl Seen {
    /// Record the sequence look and decide whether to reopen the source.
    fn note_sequence_check(&mut self, check: SequenceCheck, items: &[(ItemId, &MediaClip)], project: &Project, retry_failed_sequences: bool) -> bool {
        let look = check.look;
        self.installed_sequences.retain(|id, _| project.items.contains_key(id));
        self.saved_sequence_reads.retain(|id, _| project.items.contains_key(id));
        if self.failed_sequence == Some(look) {
            // Metadata still describes a failed open and cannot prove a proxy.
            self.sequence_check = Some(SequenceCheck { look: SequenceLook::Unavailable(look.first_stamp()), ..check });
            return retry_failed_sequences;
        }

        self.failed_sequence = None;
        let reopen = items.iter().any(|(id, media)| match look {
            SequenceLook::Observed(slots, _) => {
                !self.installed_sequences.get(id).is_some_and(|installed| installed.matches(slots, &media.info))
                    || media.last_read.as_ref().is_some_and(|read| read.sequence_stamp.is_some() || read.sequence_stamp_v2 != slots.complete_stamp())
            }
            SequenceLook::Unavailable(_) => media.last_read.as_ref().is_some_and(|read| read.current_sequence_stamp().is_some()),
            SequenceLook::Missing => false,
        });
        if matches!(look, SequenceLook::Unavailable(_)) {
            self.installed_sequences.clear();
        }
        self.sequence_check = Some(check);
        reopen
    }

    fn install_sequence(&mut self, item: ItemId, slots: ImageSequenceObservation, record: &FileRecord, previous: &MediaInfo, info: &mut MediaInfo) {
        // The first watcher open reconciles the actual source even if a proxy read already
        // updated its record. Keep the saved start only when the file and its timing agree.
        if let Some(saved) = self.saved_sequence_reads.remove(&item)
            && saved.describes(record)
            && previous.duration == info.duration
            && previous.video == info.video
            && previous.drop_frame_timecode == info.drop_frame_timecode
        {
            info.start_timecode = previous.start_timecode;
        }
        self.installed_sequences.insert(item, InstalledSequence::new(slots, info));
    }
}

type Observations = Vec<(MediaPath, Option<Observation>)>;

/// Stamps of the project's media files taken on a worker thread.
pub struct MediaScan {
    observations: Arc<Mutex<Option<Observations>>>,
    skip_sequences: bool,
    document_epoch: u64,
}

#[cfg(test)]
impl MediaScan {
    pub(crate) fn is_ready(&self) -> bool {
        self.observations.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }
}

/// The stamp of the file at `path`, where it is there and the host keeps times
/// ([`Services::file_stamp`]).
fn stamp(services: &dyn Services, path: &str) -> Option<Stamp> {
    services.file_stamp(path).ok().flatten()
}

/// A file a proxy's record needs read anew ([`due_reads`]): the path its items name, the file the
/// pool opens there, and the record its stat alone gives, with no identity, which the path's items
/// keep until the read lands.
#[derive(Clone, Debug)]
struct Due {
    path: MediaPath,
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
    awaited: HashMap<MediaPath, Awaited>,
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
    pub(crate) fn awaits(&self, path: &MediaPath) -> bool {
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
    fn landing(&self, path: &MediaPath, read: &FileRecord, made: Made) -> Landing {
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
            Made::Since(n) if !path.sequence && n >= self.asked && read.file == self.stat.file && read.stamp == self.stat.stamp => {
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
    let mut due: BTreeMap<MediaPath, Due> = BTreeMap::new();
    for &item in items {
        let Some(m) = p.item(item).and_then(|it| it.as_media()).filter(|m| !m.offline && m.proxy_made_from.is_some()) else { continue };
        let Some(path) = MediaPath::of(m) else { continue };
        if due.contains_key(&path) {
            continue;
        }
        let Ok(file) = pool.follow(&path.path) else { continue };
        let Ok(now) = services.file_stamp(&file) else { continue };
        let spelled = crate::doc_path::spelled_out(&file);
        // A record that matches the file to the look, identity and all, is a settled one and no
        // read is due; an awaited path's record is settled by nothing until the read lands.
        // A matching first frame cannot settle a sequence. Check its other slots on the worker.
        if !path.sequence
            && now.is_some()
            && !pending.awaits(&path)
            && m.last_read.as_ref().is_some_and(|r| r.file == spelled && r.stamp == now && r.identity.is_some())
        {
            continue;
        }
        due.insert(
            path.clone(),
            Due { path, file, stat: FileRecord { file: spelled, stamp: now, identity: None, sequence_stamp: None, sequence_stamp_v2: None } },
        );
    }
    due.into_values().collect()
}

/// Read each of `due`'s files whole, once however many paths reach it, through one open
/// ([`crate::media_pool::read_record`]); one that won't open keeps the record its stat gave. Stops
/// at a cancel, with the reads made until then.
fn read_due(due: Vec<Due>, services: &dyn Services, progress: &filmcraft_export::Progress) -> Vec<(Due, FileRecord)> {
    // A still can reuse a read through another alias. Sequence membership comes from the
    // opener's path, since aliases of the same first frame can have different sibling frames.
    let mut read: HashMap<(String, bool), FileRecord> = HashMap::new();
    let mut reads = Vec::new();
    for d in due {
        if progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        let record = read
            .entry((if d.path.sequence { d.file.clone() } else { d.stat.file.clone() }, d.path.sequence))
            .or_insert_with(|| {
                let result = if d.path.sequence { read_sequence_record(&d.file, services) } else { read_record(&d.file, services, Identify::IfReadable) };
                result.unwrap_or_else(|_| d.stat.clone())
            })
            .clone();
        progress.done.fetch_add(1, Ordering::Relaxed);
        reads.push((d, record));
    }
    reads
}

/// The files of `p`'s file media items (made-offline ones aside): each item's path → the file the
/// media pool opens for it. Paths the pool does not follow ([`MediaPool::follow`]) are left out.
fn media_files(p: &Project, pool: &MediaPool) -> BTreeMap<MediaPath, String> {
    p.items
        .values()
        .filter_map(|item| {
            let media = item.as_media().filter(|media| !media.offline)?;
            let path = MediaPath::of(media)?;
            let file = pool.follow(&path.path).ok()?;
            Some((path, file))
        })
        .collect()
}

fn observe_sequence(services: &dyn Services, file: &str) -> SequenceLook {
    let first = services.file_stamp(file);
    let missing = first.as_ref().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let first = first.ok().flatten();
    match image_sequence_frames(file, services) {
        Ok(frames) => {
            observe_image_sequence(&frames, first, services).map_or(SequenceLook::Unavailable(first), |sequence| SequenceLook::Observed(sequence, first))
        }
        Err(MediaError::Offline(_)) if missing => SequenceLook::Missing,
        Err(_) => SequenceLook::Unavailable(first),
    }
}

/// Take the same observations for synchronous and background scans.
fn observe_media(p: &Project, pool: &MediaPool, services: &dyn Services, requests: &AtomicU64) -> Observations {
    media_files(p, pool)
        .into_iter()
        .map(|(path, file)| {
            let observed = if path.sequence {
                let look = observe_sequence(services, &file);
                Some(Observation::Sequence(SequenceCheck { look, read_requests: requests.load(Ordering::Acquire) }))
            } else {
                stamp(services, &file).map(Observation::File)
            };
            (path, observed)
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
    let now = observe_media(&s.project, &s.media, &*s.services, &s.pending_reads.asked);
    if let Some(scan) = &mut s.media_scan {
        // An older worker can still supply its file observations, but must not replace the
        // sequence baseline taken here. Its partial state cannot be recovered from a FileRecord.
        scan.skip_sequences = true;
    }
    s.apply_media_stamps(now, true)
}

impl Session {
    /// Associate the imported source's observation with this item's installed info.
    pub(crate) fn note_sequence_observation(&mut self, item: ItemId, slots: ImageSequenceObservation) {
        if let Some(m) = self.project.item(item).and_then(|item| item.as_media())
            && let Some(path) = MediaPath::of(m)
        {
            let seen = self.media_stamps.entry(path).or_default();
            seen.saved_sequence_reads.remove(&item);
            seen.installed_sequences.insert(item, InstalledSequence::new(slots, &m.info));
            seen.failed_sequence = None;
        }
    }

    /// Start stamping the project's media files on a worker thread, unless a look is still
    /// running (or the build has no files to look at: the web app).
    pub fn start_media_scan(&mut self) {
        if self.media_scan.is_some() || cfg!(target_arch = "wasm32") || !has_media_files(&self.project) {
            return;
        }
        let (project, pool, services) = (self.project.clone(), self.media.clone(), self.services.clone());
        let observations: Arc<Mutex<Option<Observations>>> = Arc::default();
        let out = observations.clone();
        let requests = self.pending_reads.asked.clone();
        let spawned = std::thread::Builder::new().name("media-watch".into()).spawn(move || {
            let stamps = observe_media(&project, &pool, &*services, &requests);
            *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(stamps);
        });
        if spawned.is_ok() {
            self.media_scan = Some(MediaScan { observations, skip_sequences: false, document_epoch: self.document_epoch });
        }
    }

    /// Apply a finished look (`None` while there is none, or it is still running).
    pub fn poll_media_scan(&mut self) -> Option<Result<Value>> {
        let scan = self.media_scan.as_ref()?;
        let mut stamps = scan.observations.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        if scan.skip_sequences || scan.document_epoch != self.document_epoch {
            stamps.retain(|(path, _)| !path.sequence);
        }
        self.media_scan = None;
        Some(self.apply_media_stamps(stamps, false))
    }

    /// Compare the media files' stamps with the ones last seen and read the changed files
    /// again. Returns `{refreshed: [item ids]}`.
    ///
    /// The stamps are of the files the project used when the look began, and the project may have
    /// changed since: media made offline, or brought back by an undo. A changed file's stamp moves
    /// to the new one only when media not made offline is there to read the change, and every file
    /// an item still uses keeps a stamp: a change no item read is never recorded as seen, or the
    /// media that comes back would keep the old file's details (its length, its picture size).
    fn apply_media_stamps(&mut self, now: Observations, retry_failed_sequences: bool) -> Result<Value> {
        // Only the files the project uses now keep their stamps; every read is kept.
        let mut before: HashMap<MediaPath, Seen> = std::mem::take(&mut self.media_stamps);
        // Each file the project's media uses now, and whether any media on it is not made offline.
        let mut used: HashMap<MediaPath, bool> = HashMap::new();
        // What each item on a path records of its file: a read made for one item (an import, a
        // link) is the latest at the path, but another item on the file still records its own.
        let mut recorded: HashMap<MediaPath, Vec<&FileRecord>> = HashMap::new();
        let mut sequences: HashMap<MediaPath, Vec<(ItemId, &MediaClip)>> = HashMap::new();
        for (id, m) in self.project.items.iter().filter_map(|(&id, it)| Some((id, it.as_media()?))) {
            if let Some(path) = MediaPath::of(m) {
                *used.entry(path.clone()).or_default() |= !m.offline;
                if !m.offline {
                    if path.sequence {
                        sequences.entry(path).or_default().push((id, m));
                    } else if let Some(read) = &m.last_read {
                        recorded.entry(path).or_default().push(read);
                    }
                }
            }
        }
        let mut changed = BTreeMap::new();
        for (path, observation) in now {
            let mut seen = before.remove(&path).unwrap_or_default();
            let stamp = match observation {
                Some(Observation::Sequence(check)) => {
                    if let Some(items) = sequences.get(&path)
                        && seen.note_sequence_check(check, items, &self.project, retry_failed_sequences)
                    {
                        changed.insert(path.clone(), Observation::Sequence(check));
                    }
                    None
                }
                Some(Observation::File(stamp)) => Some(stamp),
                None => None,
            };
            match (seen.stamp, stamp) {
                // Not there right now (an app saving by delete and rename): keep the last stamp.
                (_, None) => {}
                // Changed, but all the media on it was made offline since the look began: nothing
                // reads the change now, so the last stamp stays and the change is owed to the media
                // that comes back. Media still online on the file reads it below and the stamp
                // moves, or that media would read the file again on every look.
                (Some(last), Some(new)) if last != new && used.get(&path) == Some(&false) => {}
                (last, Some(new)) => {
                    // An item that records the file the latest read at the path names, at another
                    // stamp than the file has now, read a file changed since: it is read again,
                    // with no stamp seen before (the first look, or a path no item named while it
                    // was written over), and though a read made for another item came after the
                    // change. The item a read was made for records it, and a history change gives
                    // every item the latest read at its path. A record of another file (a moved
                    // project's) isn't compared, so such a path's first look only remembers it.
                    let behind = seen.read.as_ref().is_some_and(|latest| {
                        recorded.get(&path).is_some_and(|reads| reads.iter().any(|r| r.file == latest.file && r.stamp.is_some_and(|s| s != new)))
                    });
                    if last.is_some_and(|l| l != new) || behind {
                        changed.insert(path.clone(), Observation::File(new));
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
            let seen = if used.contains_key(&path) { seen } else { Seen { read: seen.read, ..Default::default() } };
            if seen != Seen::default() {
                self.media_stamps.insert(path, seen);
            }
        }
        if changed.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let mut fresh = Vec::new();
        let read_requests = self.pending_reads.asked.load(Ordering::Acquire);
        // the read of each changed path: the record of an open that passed as media, or, for a
        // file that won't open, the stamp it was seen with and no identity
        let mut reads: BTreeMap<MediaPath, FileRecord> = BTreeMap::new();
        let mut failed = BTreeSet::new();
        for (id, it) in &self.project.items {
            let Some(m) = it.as_media().filter(|m| !m.offline) else { continue };
            let Some(path) = MediaPath::of(m) else { continue };
            let Some(observed) = changed.get(&path) else { continue };
            if failed.contains(&path) {
                continue;
            }
            let Ok(file) = self.media.follow(&path.path) else { continue };
            // Opened as the pool opens the item (a sequence as a sequence, at its rate), so the
            // info is what a new import would get, and the record is what that open read.
            match self.media.open_recorded_with_observation(m, &file, &it.name, &*self.services, Identify::IfReadable) {
                Ok((src, record, sequence)) => {
                    let mut info = src.info().clone();
                    if info.kind == filmcraft_media::MediaKind::Still
                        && let Some(v) = info.video.as_mut()
                    {
                        v.frame_rate = crate::settings::timebase_rate(&self.prefs.media.indeterminate_timebase);
                    }
                    reads.insert(path.clone(), record.clone());
                    fresh.push((*id, path, info, record, src, sequence));
                }
                Err(_) => {
                    failed.insert(path.clone());
                    let record = FileRecord {
                        file: crate::doc_path::spelled_out(&file),
                        stamp: observed.first_stamp(),
                        identity: None,
                        sequence_stamp: None,
                        sequence_stamp_v2: None,
                    };
                    if let Observation::Sequence(check) = observed {
                        // The source may have changed between the triggering look and its failed
                        // open. Suppress retries only if the failure still matches that look.
                        let after = observe_sequence(&*self.services, &file);
                        let seen = self.media_stamps.entry(path.clone()).or_default();
                        seen.failed_sequence = (after == check.look).then_some(after);
                        seen.sequence_check = Some(SequenceCheck { look: SequenceLook::Unavailable(after.first_stamp()), read_requests });
                        seen.installed_sequences.clear();
                    }
                    reads.insert(path, record);
                }
            }
        }
        if reads.is_empty() {
            return Ok(json!({"refreshed": []}));
        }
        let p = Arc::make_mut(&mut self.project);
        let mut refreshed: Vec<ItemId> = Vec::new();
        for (id, path, mut info, record, src, sequence) in fresh {
            if let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) {
                if let Some(slots) = sequence {
                    let seen = self.media_stamps.entry(path.clone()).or_default();
                    // The actual successful open can be newer than the scan that triggered it.
                    if !failed.contains(&path) {
                        seen.sequence_check = Some(SequenceCheck { look: SequenceLook::Observed(slots, record.stamp), read_requests });
                        seen.failed_sequence = None;
                    }
                    seen.install_sequence(id, slots, &record, &m.info, &mut info);
                }
                m.info = info;
                // from the open above: a file renamed over the path since must not become the one Make Offline may delete (#5863)
                if record.identity.is_some() {
                    m.identity = record.identity;
                }
                m.last_read = Some(record);
                self.media.insert_reopened_file(id, &path.path, src, m.interpret.raw);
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
    pub(crate) fn land_reads(&mut self, reads: Vec<(MediaPath, FileRecord, Made)>) {
        // each path's landed read, with the record of its file it replaces
        let mut landed: HashMap<MediaPath, (FileRecord, FileRecord)> = HashMap::new();
        for (path, mut read, made) in reads {
            // A delayed verification cannot supply complete proof contradicted by a newer
            // look. Until the first look, the normal awaited-read rules still apply.
            if path.sequence
                && read.current_sequence_stamp().is_some()
                && let Made::Asked(asked) = made
                && self.media_stamps.get(&path).is_some_and(|seen| {
                    seen.failed_sequence.is_some_and(|look| look.proves(&read))
                        || seen.sequence_check.is_some_and(|check| check.read_requests >= asked && !check.look.proves(&read))
                })
            {
                read.sequence_stamp_v2 = None;
            }
            let Entry::Occupied(mut awaited) = self.pending_reads.awaited.entry(path) else { continue };
            let record = awaited.get().record.clone();
            let (path, takes) = match awaited.get().landing(awaited.key(), &read, made) {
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
                let path = MediaPath::of(m)?;
                let (record, read) = landed.get(&path)?;
                (m.last_read.as_ref() == Some(record)).then(|| (it.id, read.clone()))
            })
            .collect();
        self.take_records(newer);
        self.bump_view();
    }

    /// Keep the records of `items`' originals as the latest reads at the paths they name
    /// ([`Self::keep_reads`]).
    pub(crate) fn note_reads(&mut self, items: &[ItemId]) {
        let reads: Vec<(MediaPath, FileRecord)> = items
            .iter()
            .filter_map(|id| {
                let m = self.project.item(*id)?.as_media()?;
                Some((MediaPath::of(m)?, m.last_read.clone()?))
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
        for &id in items {
            let Some(m) = self.project.item(id).and_then(|item| item.as_media()) else { continue };
            let (Some(path), Some(read)) = (MediaPath::of(m), &m.last_read) else { continue };
            let Ok(file) = self.media.follow(&path.path) else { continue };
            if stamp(&*self.services, &file).is_some() && crate::doc_path::spelled_out(&file) != read.file {
                continue;
            }
            let sequence = path.sequence;
            let seen = self.media_stamps.entry(path).or_default();
            if sequence && read.current_sequence_stamp().is_some() {
                seen.saved_sequence_reads.insert(id, read.clone());
            }
            seen.read = Some(read.clone());
        }
    }

    /// Keep each of `reads`, a read of the file a path names, as the latest read at that path. An
    /// import's or a link's read is its own item's: another item on the file keeps the source it
    /// opened, and its record, until the watcher reads the file again for it (its record no longer
    /// matches the file, [`Self::apply_media_stamps`]) or a history change gives it the read.
    fn keep_reads(&mut self, reads: impl IntoIterator<Item = (MediaPath, FileRecord)>) {
        for (path, read) in reads {
            self.media_stamps.entry(path).or_default().read = Some(read);
        }
    }

    /// [`Self::keep_reads`], and give each read to every item naming its path, where the read was
    /// made for all of them: a look of the watcher's at the file, or a read of the pool's files
    /// opened anew.
    fn give_reads(&mut self, reads: impl IntoIterator<Item = (MediaPath, FileRecord)>) {
        let reads: Vec<(MediaPath, FileRecord)> = reads.into_iter().collect();
        let paths: BTreeSet<MediaPath> = reads.iter().map(|(path, _)| path.clone()).collect();
        self.keep_reads(reads);
        self.take_reads(|path| paths.contains(path));
    }

    /// Forget the reads kept for the project before: another project's history brings back none
    /// of its records.
    pub(crate) fn forget_reads(&mut self) {
        self.pending_reads.awaited.clear();
        self.media_stamps.retain(|path, seen| {
            if path.sequence {
                return false;
            }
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
    /// Here, and where a read anew lands, an item's record changes without the read that changes it
    /// opening a source for it, so an item whose record changes lets go of the sources opened under
    /// the old one ([`Self::take_records`]).
    pub(crate) fn take_latest_reads(&mut self) {
        self.take_reads(|_| true);
    }

    /// [`Self::take_latest_reads`] for the items whose paths `at` takes.
    fn take_reads(&mut self, at: impl Fn(&MediaPath) -> bool) {
        let newer: Vec<(ItemId, FileRecord)> = self
            .project
            .items
            .values()
            .filter_map(|it| {
                let m = it.as_media()?;
                let path = MediaPath::of(m)?;
                if !at(&path) {
                    return None;
                }
                let read = self.media_stamps.get(&path)?.read.as_ref()?;
                (m.last_read.as_ref() != Some(read)).then(|| (it.id, read.clone()))
            })
            .collect();
        self.take_records(newer);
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
