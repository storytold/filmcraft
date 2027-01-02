//! The media pool: one shared [`MediaSource`] per project item, created lazily from its
//! [`MediaRef`], plus the registry of container/codec openers.
//!
//! - Sources are cached per item **and per reference** (the file path, the offline flag), so a
//!   relink, Make Offline or their undo picks up the right file on the next frame.
//! - Each item has a generation that every change of its source from outside an open advances,
//!   its clip being made offline or coming back included ([`MediaPool::let_go`]: the watcher stops
//!   looking at the file of media made offline, so it may change unseen meanwhile, and a change of
//!   the flag writes the item's offline record too, which an open kept from the older snapshot
//!   that comes round only later must answer to). The frames the views cache of an item are keyed
//!   on it ([`MediaPool::picture_key`]), so none decoded from a source the pool let go of stands
//!   in for the frames of the one it reads now.
//! - A file is opened outside the pool's lock and cached only if the item's generation is still
//!   the one read before the open, so an open that began before the watcher read a replaced file
//!   ([`crate::media_watch`]) never caches the old file, or why it failed, over the new one.
//! - Media that can't be opened (missing, unreadable) or was made offline renders the offline
//!   slate ([`filmcraft_render::offline`]) instead of failing; the reason is kept for the UI. So
//!   do the frames of a file that opens but whose picture FilmCraft cannot decode (a codec or
//!   profile without a decoder), and every frame of one whose picture it decodes but can't show
//!   right (Dolby Vision profile 5, [`crate::dolby_vision::refusal`]), whose reason is kept as
//!   the file is opened. The sound of both still plays. A frame of a source kept from before the
//!   item changed still shows its slate, but the item's own record is the current source's to
//!   write ([`SourceState::bound`]): a replacement that cleared it stays cleared.
//! - With proxies enabled ([`MediaPool::set_use_proxies`]) items with an attached proxy are read
//!   from it, unless it is missing, unreadable or stale ([`MediaClip::proxy_is_stale`], decided
//!   from the project alone). Proxy frames are smaller; the source still reports the
//!   full-resolution size, and the compositor derives its pixel scale from the frame it gets, so
//!   effects and Motion render the same picture at lower resolution. Export asks for
//!   [`MediaPool::full_res_provider`].
//! - Background jobs (exports, Render Previews, proxies) read their own copy of each file
//!   ([`MediaPool::own_source`], [`PoolProvider::own_sources`], `MediaPool::open_copy`): with the
//!   monitors' source they would take turns on one decoder, seeking it back and forth between
//!   their frames. An export names the media it drew the slate for from what those copies showed
//!   ([`PoolProvider::offline_used`]), which the item's record, a later file's by then, can't say.
//! - Paths that came from a document (the project file, a template, an interchange file) are
//!   opened through [`crate::doc_path`] ([`MediaPool::follow`]); a refused one renders as missing.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::raw::RawSettings;
use filmcraft_media::sequence::ImageSequenceRate;
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, Opener, SharedReader, SharedSource};
use filmcraft_project::{ClipId, FileRecord, FileStamp, ItemId, MediaClip, MediaRef, Project};
use filmcraft_render::offline::OfflineReason;

use crate::Services;

/// Why an item renders the offline slate, as last seen by the pool.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineStatus {
    pub reason: OfflineReason,
    pub path: String,
    pub error: String,
}

/// An offline item an export or a rendered frame drew the slate for (#1054). `status` is the
/// word `media.status` uses: `missing`, `offline` (made offline) or `unreadable`.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct OfflineMedia {
    pub item: u64,
    pub name: String,
    pub path: String,
    pub status: &'static str,
    pub error: String,
}

struct CachedSource {
    key: String,
    /// The [`mxf_layout`] of the item the source was opened for, which the key does not say.
    layout: Vec<u32>,
    source: SharedSource,
    reopened_for: Option<RawSettings>,
}

/// Whether `cached` is the source the media with binding `key` ([`media_key`]) resolves to.
fn bound_to(cached: &CachedSource, key: &str, layout: &[u32]) -> bool {
    cached.key.is_empty() || (cached.layout == layout && cached.key == key)
}

/// A file as the host gives it to read: a random-access reader over the open file, or its bytes
/// read whole (a host without readers). Its path is resolved once, before the open
/// ([`crate::doc_path::spelled_out`]), and the file opened is the file its record names, so a
/// symbolic link on the path retargeted around the open never puts another file's name on what
/// was read. One open gives both the source and the record of what it reads ([`Self::record`]),
/// so the two always describe the same bytes.
#[derive(Clone)]
pub(crate) struct Input {
    file: String,
    bytes: Bytes,
}

#[derive(Clone)]
enum Bytes {
    Reader(SharedReader),
    Whole(Arc<[u8]>),
}

/// Whether a read must take the file's identity ([`Input::record`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Identify {
    /// The read fails without it: what it opens has to be known by it (an import, a relink's
    /// check of its candidate, a job's copy).
    Required,
    /// An identity that can't be read (bytes still on their way) is unknown in the record, and
    /// the read goes on.
    IfReadable,
}

impl Input {
    pub(crate) fn open(path: &str, services: &dyn Services) -> Result<Self, MediaError> {
        let file = crate::doc_path::spelled_out(path);
        let bytes = match services.reader(&file) {
            Some(r) => Bytes::Reader(r.map_err(io_error)?),
            None => Bytes::Whole(services.read_file(&file).map_err(io_error)?.into()),
        };
        Ok(Self { file, bytes })
    }

    /// The record of this read: the file opened, the stamp of the file held open (not a look at
    /// its path, which may name another file by now; bytes handed over whole have none), and the
    /// identity of these bytes, read through this input and nothing else.
    pub(crate) fn record(&self, identify: Identify) -> Result<FileRecord, MediaError> {
        let (stamp, identity) = match &self.bytes {
            Bytes::Reader(r) => (r.modified().map(|t| FileStamp::new(r.len(), t)), crate::relink::identity_of_reader(&**r)),
            Bytes::Whole(b) => (None, Ok(crate::relink::identity_of_bytes(b))),
        };
        let identity = match identify {
            Identify::Required => Some(identity.map_err(io_error)?),
            Identify::IfReadable => identity.ok(),
        };
        Ok(FileRecord { file: self.file.clone(), stamp, identity })
    }

    /// All of these bytes, refusing a file longer than `max` or than memory addresses.
    fn whole(&self, max: u64) -> Result<Vec<u8>, MediaError> {
        match &self.bytes {
            Bytes::Reader(r) => {
                let len = r.len();
                if len > max {
                    return Err(MediaError::Io(format!("{}: {len} bytes is too large to read whole", self.file)));
                }
                let n = usize::try_from(len).map_err(|_| MediaError::Io(format!("{}: {len} bytes is too large to read whole", self.file)))?;
                filmcraft_media::reader::read_range(&**r, 0, n).map_err(io_error)
            }
            Bytes::Whole(b) => Ok(b.to_vec()),
        }
    }
}

/// The error of a read still being fetched (the web build).
pub const STILL_LOADING: &str = "media data is still loading";

/// Runs `f` (an open or a read of media) and says whether one of its own reads was deferred
/// (`filmcraft_media::pending`): the bytes are still being fetched. When one was, the pending flag
/// stays set, so whoever retries sees it. The deferral state set before `f` is put back as it was
/// when `f` deferred nothing.
pub(crate) fn deferring<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let earlier = filmcraft_media::pending::save();
    let r = f();
    let deferred = filmcraft_media::pending::is_set();
    if !deferred {
        filmcraft_media::pending::restore(earlier);
    }
    (r, deferred)
}

/// What the file at `path` is now, from one open of it ([`Input::record`]).
pub(crate) fn read_record(path: &str, services: &dyn Services, identify: Identify) -> Result<FileRecord, MediaError> {
    Input::open(path, services)?.record(identify)
}

/// A file read error as a media error: a missing file is offline, anything else an I/O error.
fn io_error(e: std::io::Error) -> MediaError {
    if e.kind() == std::io::ErrorKind::NotFound { MediaError::Offline(e.to_string()) } else { MediaError::Io(e.to_string()) }
}

/// Code a test runs once at a point of the pool's work, on the thread that reaches it.
#[cfg(test)]
pub(crate) type Seam = std::thread::LocalKey<SeamCode>;

#[cfg(test)]
pub(crate) type SeamCode = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;

#[cfg(test)]
thread_local! {
    /// A change of the file a job's copy is about to open, run between the job following the
    /// item's path and opening what it names ([`MediaPool::open_copy`]).
    pub(crate) static BEFORE_COPY_OPENS: SeamCode = SeamCode::new(None);
    /// A change of an image sequence's first frame, run between [`MediaPool::open_recorded`]
    /// reading it and opening the sequence.
    pub(crate) static AFTER_SEQUENCE_READ: SeamCode = SeamCode::new(None);
}

/// Run what a test set at `seam`, once.
#[cfg(test)]
pub(crate) fn run_seam(seam: &'static Seam) {
    if let Some(run) = seam.with(|hook| hook.borrow_mut().take()) {
        run();
    }
}

/// Set what `seam` runs, once.
#[cfg(test)]
pub(crate) fn set_seam(seam: &'static Seam, run: impl FnOnce() + 'static) {
    seam.with(|hook| *hook.borrow_mut() = Some(Box::new(run)));
}

/// The cached sources, with a generation per item: every change of what the pool holds for an
/// item from outside an open ([`MediaPool::replace`]) advances the item's, and a clear every
/// item's. [`MediaPool::picture_key`] keys the item's pictures on it, so no key from before such a
/// change names the pictures after it: a source opened anew may read other bytes at the same path.
/// [`MediaPool::resolve`] opens a file outside the lock, so the item can change while it does, and
/// caches the open only if the item's generation is still the one read before it
/// ([`MediaPool::commit`]). That is why the generation is per item, not per cache key: the pool
/// holds one source per item whatever its key, so the watcher's source cached under `file:{path}`
/// must also stop an open under `file:{path}|raw:…` from caching over it.
#[derive(Default)]
struct Sources {
    cached: HashMap<ItemId, CachedSource>,
    /// Per item, the generation it last changed at.
    changed: HashMap<ItemId, u64>,
    /// The generation the last [`MediaPool::clear`] took: that of every item not changed since.
    cleared: u64,
    /// The last generation taken. Each is taken once, so a generation read before a change never
    /// equals one read after it, a clear included.
    last: u64,
}

impl Sources {
    fn generation(&self, item: ItemId) -> u64 {
        self.changed.get(&item).copied().unwrap_or(self.cleared)
    }

    fn take(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn advance(&mut self, item: ItemId) {
        let generation = self.take();
        self.changed.insert(item, generation);
    }

    fn clear(&mut self) {
        self.cached.clear();
        self.changed.clear();
        self.cleared = self.take();
    }
}

/// What caching or dropping an item's source does to the item's offline record.
pub(crate) enum OfflineChange {
    Keep,
    /// The item's word on itself is forgotten: what a later open sees is what it writes again.
    Clear,
    /// The media was brought back online: the record says online *as a record*, which a request
    /// kept from the offline side of the change may not overrule.
    Online,
    /// The media was made offline, or opened as missing or unreadable: the record says why.
    Set(OfflineStatus),
}

/// The content hashes [`MediaPool::picture_key`] took of the media of one project snapshot.
#[derive(Default)]
struct PictureContent {
    /// The snapshot. Held weakly, it is neither kept alive nor changed in place: `Arc::make_mut`
    /// copies a project held elsewhere too and moves one held only weakly to a new address, and
    /// no other project takes its address while it is held.
    project: Weak<Project>,
    hashes: HashMap<ItemId, u64>,
}

pub struct MediaPool {
    /// The cached sources and their generations ([`Sources`]). The pool is the only strong owner:
    /// a wrapper cached in this table holds it back through a [`Weak`] handle
    /// ([`UnsupportedAsSlate::sources`]) — a strong one on both sides is a cycle, and a pool that
    /// is dropped (as every project open drops the one it replaces) would never free the file
    /// sources and decoders still in its cache.
    sources: Arc<RwLock<Sources>>,
    proxies: RwLock<HashMap<ItemId, (String, SharedSource, String)>>,
    offline: Arc<RwLock<HashMap<ItemId, Option<OfflineStatus>>>>,
    use_proxies: AtomicBool,
    /// Per item and source: video frames that failed in a row in the monitors (see
    /// [`Self::monitor_source`]).
    failures: Arc<Mutex<HashMap<(ItemId, usize), FailingSource>>>,
    /// Moves when an original source starts or stops being damaged, so frame caches keyed on it
    /// render again once the damage state changes.
    damage_revision: Arc<AtomicU64>,
    /// Per item root: the generation at which a staged monitor frame used its proxy after a read error.
    stage_bypass: Mutex<HashMap<(ClipId, ItemId), u64>>,
    /// Openers tried before the built-in ones (MP4/MOV + codecs register here).
    pub openers: RwLock<Vec<Opener>>,
    /// Media and proxy paths that came from a document, with that document's path (see
    /// [`Self::follow`]).
    stored: RwLock<HashMap<String, Option<PathBuf>>>,
    picture_content: Mutex<PictureContent>,
}

impl Default for MediaPool {
    /// A pool with the built-in container/codec openers registered.
    fn default() -> Self {
        Self {
            sources: Arc::default(),
            proxies: RwLock::new(HashMap::new()),
            offline: Arc::new(RwLock::new(HashMap::new())),
            use_proxies: AtomicBool::new(false),
            failures: Arc::default(),
            damage_revision: Arc::default(),
            stage_bypass: Mutex::default(),
            openers: RwLock::new(filmcraft_codecs::openers()),
            stored: RwLock::default(),
            picture_content: Mutex::default(),
        }
    }
}

/// The largest file read whole for a host with no lasting file access (the bound of the web host's whole reads).
const WHOLE_READ_MAX: u64 = 256 << 20;

/// Largest file [`MediaPool::probe_file`] reads whole when no streaming reader takes it (WAV,
/// MP3 and other byte-opened formats, or an unsupported container).
pub const PROBE_WHOLE_FILE_MAX: u64 = 64 * 1024 * 1024;

/// Apply the item's saved channel numbering before a fresh decoder is cached or wrapped. An item
/// with one audio stream numbers its clips' channels through that stream, whatever it was made
/// from (an older project, an offline placeholder, a WAV): a multi-track MXF whose first track
/// can't hold them all is read as one stream with every track's channels. The saved item decides
/// where they end: at the shortest track for an older project, each at its own end otherwise.
pub(crate) fn with_saved_audio(mut src: SharedSource, saved: &MediaInfo) -> SharedSource {
    let first = src.info().audio_streams.first().map_or(0, |a| a.channels);
    if let [old] = saved.audio_streams.as_slice()
        && first < old.channels
        && let Some(source) = Arc::get_mut(&mut src)
    {
        // the file may hold another number of channels than the item did: ask for all of them
        let mut wanted = saved.clone();
        let channels = combined_audio(source.info()).audio_streams.first().map_or(0, |a| a.channels);
        if let Some(a) = wanted.audio_streams.first_mut() {
            a.channels = channels;
        }
        source.restore_audio_layout(&wanted);
    }
    src
}

/// A multi-track MXF as one audio stream with all its channels, in file order, as timeline
/// documents number them, each track to its own end. Other sources stay as they are. Both MXF
/// openers return a newly allocated source owned by the caller.
pub(crate) fn with_file_channels(mut src: SharedSource) -> SharedSource {
    let saved = combined_audio(src.info());
    if let Some(source) = Arc::get_mut(&mut src) {
        source.restore_audio_layout(&saved);
    }
    src
}

/// `info` with the channels of all its audio streams in one stream; for a multi-track MXF, one
/// that reads each track to its own end.
pub(crate) fn combined_audio(info: &MediaInfo) -> MediaInfo {
    let mut combined = info.clone();
    combined.audio_streams.truncate(1);
    if let Some(a) = combined.audio_streams.first_mut() {
        a.channels = info.audio_streams.iter().fold(0, |sum, a| sum.saturating_add(a.channels));
    }
    if info.audio_streams.len() > 1 {
        filmcraft_codecs::mxf::mark_all_tracks(&mut combined);
    }
    combined
}

/// The channel counts of the tracks of an MXF that has a stream per sound track, in file order.
/// Empty for one stream and for other formats.
pub fn mxf_layout(info: &MediaInfo) -> Vec<u32> {
    if info.container.starts_with("MXF ") && info.audio_streams.len() > 1 { info.audio_streams.iter().map(|a| a.channels).collect() } else { Vec::new() }
}

/// The sound of a whole file: every track of a multi-track MXF, channels in file order; the
/// primary stream of other sources. A track the source lacks (a proxy with fewer streams standing
/// in for a missing original) ends the list. A request whose planar buffer for all the tracks together would
/// exceed the audio buffer limit is refused before anything is read.
pub fn read_file_audio(src: &dyn MediaSource, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
    let layout = mxf_layout(src.info());
    // Each stream passes the buffer limit on its own, so check the whole file's shape before reading any of them.
    if !layout.is_empty() {
        filmcraft_media::validate_audio_buffer_shape(layout.iter().fold(0usize, |sum, &c| sum.saturating_add(c as usize)), frames)?;
    }
    let mut sound = src.audio(start, frames, sample_rate)?;
    for stream in 1..layout.len() {
        match src.audio_stream(stream, start, frames, sample_rate) {
            Ok(next) => sound.channels.extend(next.channels),
            Err(MediaError::NoStream(_)) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(sound)
}

/// Cache key of a media clip's full-resolution reference ("" matches anything: sources inserted
/// without a key). A generator's key holds its parameters, so a Color Matte whose color changes
/// (or comes back with undo) is generated again.
pub fn media_key(m: &MediaClip) -> String {
    match &m.media {
        MediaRef::File { path } if m.offline => format!("offline:{path}"),
        // camera raw settings change the pictures: a change (or its undo) opens the file again
        MediaRef::File { path } => match &m.interpret.raw {
            Some(r) => format!("file:{path}|raw:{r:?}"),
            None => format!("file:{path}"),
        },
        MediaRef::Generator(g) => format!("generator:{g:?}"),
    }
}

/// The proxy file the pool reads a media clip's pictures from while proxies are `on`. None for
/// media made offline, which shows its slate, for camera raw footage, whose proxy has the Source
/// Settings of the day it was made baked in, and for a stale proxy ([`MediaClip::proxy_is_stale`]),
/// made from another file than the one export reads.
fn proxy_in_use(m: &MediaClip, on: bool) -> Option<&str> {
    match &m.proxy {
        Some(MediaRef::File { path }) if on && !m.offline && !filmcraft_media::still::dng::is_camera_raw(&m.info) && !m.proxy_is_stale() => Some(path),
        _ => None,
    }
}

/// Open the image sequence that `first` (a numbered still) starts: its frames from that number to
/// the highest present one, played at the embedded CinemaDNG rate or `rate`. Frames are listed
/// with [`Services::list_dir`], or found by probing consecutive numbers (stopping after 100 missing
/// in a row) when the host cannot list directories.
pub fn open_image_sequence(first: &str, services: &dyn Services, rate: filmcraft_time::FrameRate, name: &str) -> Result<SharedSource, MediaError> {
    open_image_sequence_with_rate(first, services, ImageSequenceRate::MetadataOr(rate), name)
}

pub(crate) fn open_image_sequence_with_rate(first: &str, services: &dyn Services, rate: ImageSequenceRate, name: &str) -> Result<SharedSource, MediaError> {
    image_sequence_source(first, services, rate, name, None)
}

/// [`open_image_sequence_with_rate`], decoding the first frame from `read`, bytes already read of it, when given.
fn image_sequence_source(first: &str, services: &dyn Services, rate: ImageSequenceRate, name: &str, read: Option<Vec<u8>>) -> Result<SharedSource, MediaError> {
    let frames = image_sequence_frames(first, services)?;
    let loader = match services.file_loader() {
        Some(l) => l,
        None => {
            // no lasting file access: read the (encoded) frames now
            let mut files = HashMap::new();
            for p in frames.iter().flatten() {
                if let Ok(b) = services.read_file(p) {
                    files.insert(p.clone(), Arc::<[u8]>::from(b));
                }
            }
            Arc::new(move |p: &str| files.get(p).map(|b| b.to_vec()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, p.to_string())))
        }
    };
    let loader: filmcraft_media::sequence::FrameLoader = match read {
        // the source's first load is the first frame, as it opens; every later one reads the file
        Some(read) => {
            let read = Mutex::new(Some(read));
            let file = first.to_string();
            Arc::new(move |p: &str| {
                // only the file the bytes were read from gets them: `first`, which the frames always start with
                let taken = if p == file { read.lock().unwrap_or_else(PoisonError::into_inner).take() } else { None };
                match taken {
                    Some(bytes) => Ok(bytes),
                    None => loader(p),
                }
            })
        }
        None => loader,
    };
    Ok(Arc::new(filmcraft_media::sequence::ImageSequenceSource::with_rate(name, frames, rate, loader)?))
}

/// The rate media `m`, an image sequence, plays at. The stored native rate is the effective playback
/// rate chosen at import; a sequence reference without a video description still uses embedded timing.
fn sequence_rate(m: &MediaClip) -> ImageSequenceRate {
    m.info.video.as_ref().map_or(ImageSequenceRate::MetadataOr(Default::default()), |video| ImageSequenceRate::Override(video.frame_rate))
}

/// The frames of the image sequence starting at `first` (see [`open_image_sequence`]).
pub fn image_sequence_frames(first: &str, services: &dyn Services) -> Result<Vec<Option<String>>, MediaError> {
    use filmcraft_media::sequence::{Numbered, sequence_frames};
    let n = Numbered::parse(first).ok_or_else(|| MediaError::Unsupported(format!("{first}: not a numbered still image")))?;
    let io = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound { MediaError::Offline(format!("{first}: {e}")) } else { MediaError::Io(format!("{first}: {e}")) }
    };
    services.file_size(first).map_err(io)?;
    match services.list_dir(n.dir.trim_end_matches(['/', '\\'])) {
        Some(list) => Ok(sequence_frames(&n, &list.map_err(io)?)),
        None => {
            let mut names = vec![n.file_name(n.number)];
            let mut misses = 0;
            let mut k = n.number + 1;
            while misses < 100 && names.len() < 1_000_000 {
                if services.file_size(&n.path(k)).is_ok() {
                    names.push(n.file_name(k));
                    misses = 0;
                } else {
                    misses += 1;
                }
                k += 1;
            }
            Ok(sequence_frames(&n, &names))
        }
    }
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

impl MediaPool {
    pub fn register_opener(&self, o: Opener) {
        self.openers.write().unwrap_or_else(PoisonError::into_inner).push(o);
    }

    /// Cache a source for an item, valid whatever the item's reference (generators).
    pub fn insert(&self, item: ItemId, src: SharedSource) {
        self.insert_keyed(item, String::new(), src);
    }

    /// Cache a source for an item under its [`media_key`].
    pub fn insert_keyed(&self, item: ItemId, key: String, src: SharedSource) {
        let layout = mxf_layout(src.info());
        self.replace(item, Some(CachedSource { key, layout, source: src, reopened_for: None }), OfflineChange::Keep, None);
    }

    /// Cache a source opened from `path` for an item.
    pub fn insert_file(&self, item: ItemId, path: &str, src: SharedSource) {
        self.cache_file(item, path, src, None);
    }

    /// Cache a freshly replaced file, so resolving its RAW settings can reuse this open.
    pub(crate) fn insert_reopened_file(&self, item: ItemId, path: &str, src: SharedSource, raw: Option<RawSettings>) {
        // The file at that path may be a replacement with another rate: the proxy cached beside the
        // old one describes the old file, and the stage decisions (Field Rate) read its info.
        self.proxies.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
        self.cache_file(item, path, src, raw);
    }

    fn generation(&self, item: ItemId) -> u64 {
        self.sources.read().unwrap_or_else(PoisonError::into_inner).generation(item)
    }

    /// What a job's copy of `item`'s file ([`Self::own_source`], [`Self::open_copy`]) binds its
    /// frames' record write to ([`SourceState::bound`]), read before it opens: the item's
    /// generation, so what the copy may record lasts only until the item next changes. If the item
    /// already changed since the job took its project (`as_of`), the copy may read a file the item
    /// no longer names, and records nothing.
    fn generation_as_of(&self, item: ItemId, as_of: u64) -> u64 {
        Some(self.generation(item)).filter(|g| *g <= as_of).unwrap_or(u64::MAX)
    }

    /// Cache key of the pictures `item` shows through this pool, a subclip through the media it
    /// ends in, as [`Self::source_for`] reads them; None for an item without media (a sequence).
    /// Equal keys give equal pictures, so frames rendered from the item stay valid across edits
    /// that keep the key. It hashes:
    /// - the media item whose source the pool reads, and its generation ([`Sources`]): another
    ///   item's source, or one opened anew, may read other bytes;
    /// - what the pictures depend on of that item's clip ([`MediaClip::content`]), which the
    ///   renderer reads as it decodes them: the colour space it converts from, the HDR peak it
    ///   tone maps from, the size and rate the views ask for frames by. Some of it doesn't reach
    ///   the pictures (the pixel aspect, which the monitors apply as they draw; the audio
    ///   channels): a change of it decodes them again once, for one definition shared with Render
    ///   Previews, which it does reach;
    /// - the proxy the pool reads instead while proxies are on ([`proxy_in_use`]). A stale proxy
    ///   is not read, so it is left out, and its going stale moves the key even when no source
    ///   changes (an undo that brings back a record of the proxy the file no longer matches).
    pub fn picture_key(&self, p: &Arc<Project>, item: ItemId) -> Option<u64> {
        let (owner, m, _) = p.resolve_media(item)?;
        let mut h = DefaultHasher::new();
        owner.hash(&mut h);
        self.generation(owner).hash(&mut h);
        self.damage_revision().hash(&mut h);
        self.content_hash(p, owner, m).hash(&mut h);
        proxy_in_use(m, self.use_proxies()).hash(&mut h);
        Some(h.finish())
    }

    /// A key of an item's media binding that does not depend on the global Toggle Proxies playback
    /// mode: relinks, proxy replacements, and the item's removal change it, while switching playback
    /// between original and proxy does not. Used by loading retries to reject a changed target.
    pub fn binding_key(&self, p: &Arc<Project>, item: ItemId) -> Option<u64> {
        let (owner, m, _) = p.resolve_media(item)?;
        let mut h = DefaultHasher::new();
        owner.hash(&mut h);
        self.generation(owner).hash(&mut h);
        self.content_hash(p, owner, m).hash(&mut h);
        serde_json::to_vec(&(&m.proxy, &m.proxy_made_from)).unwrap_or_default().hash(&mut h);
        Some(h.finish())
    }

    /// The hash of `m`, `owner`'s clip in `p`, taken once per project snapshot: the views ask for
    /// the picture key of every item they show on every frame they draw, and it reads the whole
    /// clip.
    fn content_hash(&self, p: &Arc<Project>, owner: ItemId, m: &MediaClip) -> u64 {
        let mut memo = self.picture_content.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::ptr::eq(memo.project.as_ptr(), Arc::as_ptr(p)) {
            *memo = PictureContent { project: Arc::downgrade(p), hashes: HashMap::new() };
        }
        *memo.hashes.entry(owner).or_insert_with(|| {
            let mut h = DefaultHasher::new();
            // a clip's serde form, which never fails: it holds no map keyed by anything but text
            serde_json::to_vec(&m.content()).unwrap_or_default().hash(&mut h);
            h.finish()
        })
    }

    fn cache_file(&self, item: ItemId, path: &str, src: SharedSource, reopened_for: Option<RawSettings>) {
        let (source, state, offline) = self.unsupported_as_slate(item, path, src);
        let layout = mxf_layout(source.info());
        self.replace(item, Some(CachedSource { key: format!("file:{path}"), layout, source, reopened_for }), offline, Some(&state.bound));
    }

    /// Change what the pool holds for `item` from outside an open: its cached source (`None`
    /// drops it) and its offline record, as one step that advances the item's generation, so an
    /// open of the item that began before this is not cached over it ([`Self::commit`]). Every
    /// such change goes through here. `bind`, when given, is the source cached here binding to the
    /// new generation: while the pool holds it, its frames write the item's offline record
    /// ([`UnsupportedAsSlate::record_unreadable`]).
    fn replace(&self, item: ItemId, entry: Option<CachedSource>, offline: OfflineChange, bind: Option<&AtomicU64>) {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        sources.advance(item);
        self.stage_bypass.lock().unwrap_or_else(PoisonError::into_inner).retain(|(_, root), _| *root != item);
        if let Some(bound) = bind {
            bound.store(sources.generation(item), Ordering::Relaxed);
        }
        self.store(&mut sources, item, entry, offline);
    }

    /// Cache `entry`, which [`Self::resolve`] opened for `item` outside the lock, and change the
    /// item's offline record, unless the item changed since its generation was `seen`: the open
    /// may then have read a file that is no longer there. Returns whether the caller may serve
    /// `entry` now — from the cache, or uncached because the item's own record says it was made
    /// offline and this request predates that, a fresh look would change nothing; false means the
    /// item moved and `resolve` reads it again. It keeps
    /// the generation, or an item would be decoded twice when first shown: the open reads the file
    /// its clip names, whose content the picture key holds, and replaces at most a source opened
    /// for another state of the clip. A made-offline record, which the flag change itself writes
    /// through [`Self::let_go`], also refuses the cache: a request that kept an older snapshot
    /// reads the new generation too, and only the record can tell it was superseded — and it must
    /// then serve uncached, for nothing new will happen to end a retry.
    fn commit(&self, item: ItemId, seen: u64, entry: CachedSource, offline: OfflineChange) -> bool {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        if sources.generation(item) != seen {
            return false;
        }
        // The transition's own record outlives a generation the late caller can still read fresh.
        if self
            .offline
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&item)
            .and_then(|record| record.as_ref())
            .is_some_and(|st| st.reason == OfflineReason::MadeOffline)
        {
            return true;
        }
        self.store(&mut sources, item, Some(entry), offline);
        true
    }

    /// [`Self::commit`]'s guards plus two more: a slate does not evict a source cached under
    /// another key, and does not write a record over media known online or opened as something
    /// else. A caller that kept a snapshot from one side of a change (an export queued while the
    /// media was made offline, resolving the item only after an undo brought it back) reads the
    /// *current* generation when it comes round at last: the other source's key, or the record
    /// the change itself wrote, is what keeps that stale request out of the pool's way. An absent
    /// record is the loaded project's, which no transition passed through, so the slate may claim
    /// it. The superseded request gets its slate uncached either way.
    fn commit_slate(&self, item: ItemId, seen: u64, entry: CachedSource, offline: OfflineChange) {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        if sources.generation(item) != seen || sources.cached.get(&item).is_some_and(|c| c.key != entry.key) {
            return;
        }
        match self.offline.read().unwrap_or_else(PoisonError::into_inner).get(&item) {
            None | Some(Some(OfflineStatus { reason: OfflineReason::MadeOffline, .. })) => {}
            _ => return,
        }
        self.store(&mut sources, item, Some(entry), offline);
    }

    /// Put `entry` in `item`'s place and change its offline record while the caller holds the
    /// sources write lock, so no open checks the generation between the two.
    fn store(&self, sources: &mut Sources, item: ItemId, entry: Option<CachedSource>, offline: OfflineChange) {
        match offline {
            OfflineChange::Keep => {}
            OfflineChange::Clear => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
            }
            OfflineChange::Online => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).insert(item, None);
            }
            OfflineChange::Set(status) => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).insert(item, Some(status));
            }
        }
        match entry {
            Some(entry) => {
                let new_source = Arc::as_ptr(&entry.source) as *const () as usize;
                let replaced = sources.cached.get(&item).is_some_and(|old| Arc::as_ptr(&old.source) as *const () as usize != new_source);
                sources.cached.insert(item, entry);
                if replaced {
                    let generation = sources.generation(item);
                    let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut damaged = false;
                    failures.retain(|(_, source), failing| {
                        let drop = *source != new_source && failing.root == item && failing.original && failing.generation <= generation;
                        if drop && failing.count >= DAMAGED_AFTER {
                            damaged = true;
                        }
                        !drop
                    });
                    drop(failures);
                    if damaged {
                        self.damage_revision.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            None => {
                sources.cached.remove(&item);
            }
        }
    }

    /// `src` (opened from `path` for `item`) showing the unreadable slate for the frames it
    /// cannot decode or FilmCraft can't show; the item's offline record that caching it writes
    /// ([`UnsupportedAsSlate::record`]); and its state, whose bound generation
    /// ([`SourceState::bound`]) caches bind through [`Self::replace`] and a source that opens
    /// without being taken into the cache binds to the generation its item had before it opened.
    fn unsupported_as_slate(&self, item: ItemId, path: &str, src: SharedSource) -> (SharedSource, Arc<SourceState>, OfflineChange) {
        let state = Arc::<SourceState>::default();
        let source = UnsupportedAsSlate::new(src, item, path, self.offline.clone(), Arc::downgrade(&self.sources), state.clone());
        let offline = source.record();
        (Arc::new(source), state, offline)
    }

    pub fn remove(&self, item: ItemId) {
        self.drop_sources(item, OfflineChange::Clear);
        // A converted subclip has a new media identity: drop its old-root damage record.
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        let mut damaged = false;
        failures.retain(|(id, _), failing| {
            let drop = *id == item;
            if drop && failing.original && failing.count >= DAMAGED_AFTER {
                damaged = true;
            }
            !drop
        });
        drop(failures);
        if damaged {
            self.damage_revision.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Let go of every source held for `item`, its proxy's included (which may read the original's
    /// audio), and change its offline record as `offline` says. A change of the project's record
    /// of the item's file passes [`OfflineChange::Keep`]: it moves no offline flag, so the offline
    /// record the flag's last change wrote ([`Self::let_go`]) still holds against a request that
    /// kept the older snapshot, and the item's next open writes its own.
    pub(crate) fn drop_sources(&self, item: ItemId, offline: OfflineChange) {
        self.replace(item, None, offline, None);
        self.proxies.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
    }

    /// Let go of the source held for `item` whose clip changed its offline flag — media made
    /// offline, or brought back — and write `offline` as its record meanwhile. A view may not have
    /// asked for the slate between, and the watcher stops looking at a made-offline file, so it
    /// may change unseen; an open learns of the flag only when a view asks. Dropping the source
    /// and advancing the generation moves the item's pictures off their old keys, so what the
    /// item opens after the change is never stood in for by a frame decoded before it; the record
    /// written here is the flag's own word, and the one thing a request that kept the older
    /// snapshot cannot overrule ([`Self::commit`], [`Self::commit_slate`]) until a later change
    /// writes a new one. The proxy stays: it follows the media file, not the offline flag. Make
    /// Offline, Offline All and every move of the flag by the undo history come here; deleting
    /// media that is in use, which leaves it offline, lets go of it through [`Self::remove`].
    pub(crate) fn let_go(&self, item: ItemId, offline: OfflineChange) {
        self.replace(item, None, offline, None);
    }

    /// The record `item`'s clip earns the moment it is made offline: the same one `resolve`'s
    /// slate arm writes again when a view next asks. None when `item` is not made-offline file
    /// media.
    pub(crate) fn made_offline_status(p: &Project, item: ItemId) -> Option<OfflineStatus> {
        let m = p.item(item)?.as_media()?;
        let MediaRef::File { path } = &m.media else { return None };
        m.offline.then(|| OfflineStatus { reason: OfflineReason::MadeOffline, path: path.clone(), error: "made offline".to_string() })
    }

    /// Record the media and proxy paths of `p`, loaded from the document at `document` (None: one
    /// without a file), as stored paths: they are opened only as [`crate::doc_path::resolve`]
    /// allows. A path already recorded keeps the document it came from first.
    pub fn add_stored(&self, p: &Project, document: Option<&str>) {
        let paths = p.items.values().filter_map(|i| i.as_media()).flat_map(|m| [Some(&m.media), m.proxy.as_ref()]).filter_map(|r| match r {
            Some(MediaRef::File { path }) => Some(path.clone()),
            _ => None,
        });
        self.add_stored_paths(paths, document);
    }

    /// [`Self::add_stored`] for single paths.
    pub fn add_stored_paths(&self, paths: impl IntoIterator<Item = String>, document: Option<&str>) {
        let document = document.filter(|d| !d.is_empty()).map(PathBuf::from);
        let mut stored = self.stored.write().unwrap_or_else(PoisonError::into_inner);
        for p in paths {
            stored.entry(p).or_insert_with(|| document.clone());
        }
    }

    pub(crate) fn has_stored_path(&self, path: &str) -> bool {
        self.stored.read().unwrap_or_else(PoisonError::into_inner).contains_key(path)
    }

    /// Forget the stored paths (a new project).
    pub fn clear_stored(&self) {
        self.stored.write().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The user picked `path` in this session (import, Link Media): open it as given.
    pub fn allow(&self, path: &str) {
        self.stored.write().unwrap_or_else(PoisonError::into_inner).remove(path);
    }

    /// The file to open for `path`, a media or proxy path of the project: a stored path as
    /// [`crate::doc_path::resolve`] resolves it, any other path as given.
    pub fn follow(&self, path: &str) -> Result<String, crate::doc_path::NotFollowed> {
        // The web host reads only the files the user gave it, under its own virtual paths.
        if cfg!(target_arch = "wasm32") {
            return Ok(path.to_string());
        }
        match self.stored.read().unwrap_or_else(PoisonError::into_inner).get(path) {
            Some(document) => crate::doc_path::resolve(path, document.as_deref()),
            None => Ok(path.to_string()),
        }
    }

    /// [`Self::follow`] for a path of the document being imported, before its paths are registered:
    /// an earlier registration keeps its document, otherwise `document` is used.
    pub fn follow_unregistered(&self, path: &str, document: Option<&str>) -> Result<String, crate::doc_path::NotFollowed> {
        if cfg!(target_arch = "wasm32") {
            return Ok(path.to_string());
        }
        let document = document.filter(|d| !d.is_empty()).map(PathBuf::from);
        match self.stored.read().unwrap_or_else(PoisonError::into_inner).get(path) {
            Some(registered) => crate::doc_path::resolve(path, registered.as_deref()),
            None => crate::doc_path::resolve(path, document.as_deref()),
        }
    }

    /// [`Self::follow`] as a media error (a refused path is a missing file).
    fn follow_media(&self, path: &str) -> Result<String, MediaError> {
        self.follow(path).map_err(|why| MediaError::Offline(format!("{path} is not opened: {why}")))
    }

    /// Forget every opened source (files are re-read on next use).
    pub fn clear(&self) {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        // an open begun before (of the project open until now) neither caches nor records anything
        sources.clear();
        self.offline.write().unwrap_or_else(PoisonError::into_inner).clear();
        drop(sources);
        self.stage_bypass.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.proxies.write().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The original already open for `item`, only if it is the one the item's current media binds to
    /// (a relink, then an undo, can leave the replacement file's source cached). Never opens a file
    /// and never returns a proxy.
    pub fn cached_original(&self, p: &Project, item: ItemId) -> Option<SharedSource> {
        let (item, m, _) = p.resolve_media(item)?;
        let key = media_key(m);
        let layout = mxf_layout(&m.info);
        let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
        sources.cached.get(&item).filter(|cached| bound_to(cached, &key, &layout)).map(|cached| cached.source.clone())
    }

    pub fn cached(&self, item: ItemId) -> Option<SharedSource> {
        self.sources.read().unwrap_or_else(PoisonError::into_inner).cached.get(&item).map(|cached| cached.source.clone())
    }

    /// Sources opened so far (originals and proxies; `perf.stats`).
    pub fn open_sources(&self) -> usize {
        self.sources.read().unwrap_or_else(PoisonError::into_inner).cached.len() + self.proxies.read().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub fn use_proxies(&self) -> bool {
        self.use_proxies.load(Ordering::Relaxed)
    }

    pub fn set_use_proxies(&self, on: bool) {
        self.use_proxies.store(on, Ordering::Relaxed);
    }

    /// The proxy the monitors show in place of `item`'s original when the original can't be read (the
    /// pool recorded it missing or unreadable) and the item has a current proxy with proxies on.
    /// `open`: open the proxy if it isn't open yet; without it only a proxy already open counts
    /// (for notes that never open a file).
    pub fn proxy_standing_in(&self, p: &Project, item: ItemId, services: &dyn Services, open: bool) -> Option<SharedSource> {
        let (root, _, _) = p.resolve_media(item)?;
        self.offline_status(root)?;
        self.proxy_in_use(p, item, services, open)
    }

    /// Whether `item` has a current proxy to show (proxies on, a proxy file): not whether the
    /// monitors show it, which depends on the original.
    pub fn has_current_proxy(&self, p: &Project, item: ItemId) -> bool {
        p.resolve_media(item).is_some_and(|(_, m, _)| proxy_in_use(m, self.use_proxies()).is_some())
    }

    /// The item's current proxy, whether or not the pool recorded the original missing or unreadable:
    /// the monitors show it once the original's damage is confirmed ([`Self::damaged`]).
    pub fn proxy_in_use(&self, p: &Project, item: ItemId, services: &dyn Services, open: bool) -> Option<SharedSource> {
        let (root, m, _) = p.resolve_media(item)?;
        let path = proxy_in_use(m, self.use_proxies())?;
        if open {
            return self.proxy_source(root, path, m, services);
        }
        let proxies = self.proxies.read().unwrap_or_else(PoisonError::into_inner);
        proxies.get(&root).filter(|(key, ..)| *key == format!("proxy:{path}")).map(|(_, src, _)| src.clone())
    }

    /// Whether [`DAMAGED_AFTER`] of `item`'s video frames failed in a row: the monitors draw the
    /// unreadable slate, and a deinterlaced clip whose original is damaged shows its proxy.
    pub fn damaged(&self, item: ItemId) -> bool {
        self.damaged_at(item, item)
    }

    /// Whether damage recorded for `root` marks `item`'s current original as unreadable. A record
    /// from a root that is no longer the item's current media root does not count.
    fn damaged_at(&self, item: ItemId, root: ItemId) -> bool {
        let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
        let generation = sources.generation(root);
        let failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.iter().any(|((id, _), f)| *id == item && f.root == root && f.original && f.generation == generation && f.count >= DAMAGED_AFTER)
    }

    /// A number that changes whenever an original source's damage state changes.
    pub fn damage_revision(&self) -> u64 {
        self.damage_revision.load(Ordering::Relaxed)
    }

    /// Whether `item`'s staged source must be its proxy because the original is unavailable or its
    /// monitor frames are damaged. A transient fallback recorded after a read error is not included:
    /// a later lookup tries the original again.
    fn source_bypass(&self, p: &Project, item: ItemId, services: &dyn Services, open: bool) -> Option<SharedSource> {
        if let Some(proxy) = self.proxy_standing_in(p, item, services, open) {
            return Some(proxy);
        }
        let root = p.resolve_media(item).map(|(root, _, _)| root).unwrap_or(item);
        if self.damaged_at(item, root) {
            return self.proxy_in_use(p, item, services, open);
        }
        None
    }

    /// The proxy the monitors show for `item` in place of its original: the original is recorded
    /// offline, or the monitor confirmed its frames damaged, and a proxy stands in. The renderer and
    /// the status notes ask this one question, so they agree.
    pub fn monitor_bypass(&self, p: &Project, clip: ClipId, item: ItemId, services: &dyn Services, open: bool) -> Option<SharedSource> {
        if let Some(proxy) = self.source_bypass(p, item, services, open) {
            return Some(proxy);
        }
        let root = p.resolve_media(item).map(|(root, _, _)| root).unwrap_or(item);
        let generation = self.generation(root);
        let fallback = self.stage_bypass.lock().unwrap_or_else(PoisonError::into_inner).get(&(clip, root)).is_some_and(|recorded| *recorded == generation);
        if fallback {
            return self.proxy_in_use(p, item, services, open);
        }
        None
    }

    /// Apply a stage fallback notice to the proxy record for `binding`.
    pub fn apply_stage_fallback(&self, _item: ItemId, binding: filmcraft_render::StageBinding, reason: filmcraft_render::StageFallback) {
        if let Some(clip) = binding.clip
            && reason != filmcraft_render::StageFallback::Retry
        {
            self.note_stage_bypass(clip, binding.root, binding.generation);
        }
    }

    /// Apply an original stage notice to the proxy record for `binding`.
    pub fn apply_stage_original(&self, _item: ItemId, binding: filmcraft_render::StageBinding) {
        if let Some(clip) = binding.clip
            && self.generation(binding.root) == binding.generation
        {
            self.clear_stage_bypass(clip, binding.root, binding.generation);
        }
    }

    /// Note a staged monitor frame of timeline clip `clip` that used its proxy after a read error.
    /// The generation is checked under the sources read lock, in the same order `replace` takes it.
    fn note_stage_bypass(&self, clip: ClipId, root: ItemId, generation: u64) {
        let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
        if sources.generation(root) == generation {
            self.stage_bypass.lock().unwrap_or_else(PoisonError::into_inner).insert((clip, root), generation);
        }
    }

    /// Note a staged monitor frame of timeline clip `clip` that used the original again.
    fn clear_stage_bypass(&self, clip: ClipId, root: ItemId, generation: u64) {
        let mut bypass = self.stage_bypass.lock().unwrap_or_else(PoisonError::into_inner);
        if bypass.get(&(clip, root)) == Some(&generation) {
            bypass.remove(&(clip, root));
        }
    }

    /// `src` (item `item`) as the monitors show it: once [`DAMAGED_AFTER`] of its video frames in a
    /// row fail to decode or read (a damaged file), its failing frames show the unreadable slate
    /// instead of nothing, until a frame decodes again (#626, follow-up to #762). Only for preview:
    /// exports and other renders use the pool's sources directly, so they never contain the slate.
    pub fn monitor_source(&self, item: ItemId, src: SharedSource) -> SharedSource {
        self.monitor_source_bound(item, item, self.generation(item), src)
    }

    /// [`Self::monitor_source`] with the media root and generation the source was obtained at.
    pub fn monitor_source_bound(&self, item: ItemId, root: ItemId, generation: u64, src: SharedSource) -> SharedSource {
        self.monitor_source_bound_role(item, root, generation, src, true)
    }

    /// [`Self::monitor_source_bound`], saying whether `src` is the item's original (`true`) or its
    /// proxy (`false`): only an original's failures mark the item damaged.
    pub fn monitor_source_bound_role(&self, item: ItemId, root: ItemId, generation: u64, src: SharedSource, original: bool) -> SharedSource {
        Arc::new(DamagedAsSlate {
            slate: SlateSource::new(src.info().clone(), &src.info().name, OfflineReason::Unreadable),
            inner: src,
            item,
            root,
            generation,
            original,
            failures: self.failures.clone(),
            damage_revision: self.damage_revision.clone(),
            sources: Arc::downgrade(&self.sources),
        })
    }

    /// Why an item last rendered offline (None = online, brought back, or not opened yet).
    pub fn offline_status(&self, item: ItemId) -> Option<OfflineStatus> {
        self.offline.read().unwrap_or_else(PoisonError::into_inner).get(&item).and_then(|record| record.clone())
    }

    /// Open a file through the registered openers.
    pub fn open_bytes(&self, name: &str, bytes: Arc<[u8]>) -> Result<SharedSource, MediaError> {
        let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
        filmcraft_media::open_bytes(name, bytes, &openers)
    }

    /// Read and open a file through `services` (through its random-access reader when the host
    /// has one: containers then read only their index now and samples on demand).
    pub fn open_file(&self, path: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        self.open_input(path, Input::open(path, services)?)
    }

    /// [`Self::open_file`], and what the source reads ([`Input::record`]): the record of a file the
    /// app reads anew (an import, the watcher, a relink, a job's copy) comes from the very open the
    /// source reads, never from another look at its path. The source is opened first, so a file
    /// that opens is never refused for its identity alone where `identify` lets it be unknown.
    pub(crate) fn open_file_recorded(&self, path: &str, services: &dyn Services, identify: Identify) -> Result<(SharedSource, FileRecord), MediaError> {
        let input = Input::open(path, services)?;
        let src = self.open_input(path, input.clone())?;
        Ok((src, input.record(identify)?))
    }

    /// Open `input`, the file `path` as the host gives it.
    pub(crate) fn open_input(&self, path: &str, input: Input) -> Result<SharedSource, MediaError> {
        match input.bytes {
            Bytes::Reader(r) => {
                let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
                filmcraft_media::reader::open_reader(&file_name(path), r, &filmcraft_codecs::reader_openers(), &openers)
            }
            Bytes::Whole(bytes) => self.open_bytes(&file_name(path), bytes),
        }
    }

    /// Open a file to look at it (Media Browser properties and thumbnails), not to import it: a
    /// format without a streaming reader is read whole only up to [`PROBE_WHOLE_FILE_MAX`] bytes
    /// (#157). Hosts without random-access readers open the file as [`Self::open_file`] does.
    pub fn probe_file(&self, path: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        let Some(r) = services.reader(path) else { return self.open_file(path, services) };
        let r = r.map_err(io_error)?;
        let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
        filmcraft_media::reader::open_reader_within(&file_name(path), r, &filmcraft_codecs::reader_openers(), &openers, PROBE_WHOLE_FILE_MAX)
    }

    /// Resolve (and cache) the source for a project item, using proxies when they are enabled.
    pub fn source_for(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
        self.source_with_generation(p, item, services, self.use_proxies()).map(|(src, _, _)| src)
    }

    /// Resolve the source together with the media root and generation it binds to, from one
    /// lookup, so a later change of the item cannot be attributed to the source just returned.
    pub fn source_with_generation(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<(SharedSource, ItemId, u64)> {
        self.resolve(p, item, services, proxies)
    }

    /// [`Self::source_with_generation`], with whether the source is the original (`true`) or its
    /// proxy (`false`).
    pub fn source_with_generation_role(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<(SharedSource, ItemId, u64, bool)> {
        self.resolve_role(p, item, services, proxies)
    }

    /// The path whose bytes supply audio for the resolved source, including proxy audio or the
    /// original audio used when a proxy has fewer streams. This is for stable resume identities.
    pub fn audio_source_path(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<String> {
        let (root, media, _) = p.resolve_media(item)?;
        if let Some(path) = proxy_in_use(media, self.use_proxies())
            && self.proxy_source(root, path, media, services).is_some()
            && let Some((_, _, audio_path)) = self.proxies.read().unwrap_or_else(PoisonError::into_inner).get(&root)
        {
            return self.follow(audio_path).ok();
        }
        match &media.media {
            MediaRef::File { path } if !media.offline => self.follow(path).ok(),
            MediaRef::Generator(generator) => Some(format!("generator:{generator:?}")),
            _ => None,
        }
    }

    /// [`Self::source_for`], with the identity of the file supplying its audio, from that one
    /// lookup: the proxy path cached by the open just made (or the original's, when a proxy's
    /// audio is read instead, or the proxy could not be opened and the source fell back to the
    /// original), never a second open that could succeed where the first fell back.
    pub fn source_and_audio_path(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<(SharedSource, String)> {
        let src = self.source_for(p, item, services)?;
        let (root, media, _) = p.resolve_media(item)?;
        if let Some(path) = proxy_in_use(media, self.use_proxies()) {
            let key = format!("proxy:{path}");
            if let Some((cached, _, audio_path)) = self.proxies.read().unwrap_or_else(PoisonError::into_inner).get(&root)
                && *cached == key
            {
                return Some((src, self.follow(audio_path).unwrap_or_else(|_| audio_path.clone())));
            }
            // No cached proxy for the path just asked for: the open fell back to the original.
        }
        let audio = match &media.media {
            MediaRef::File { path } if !media.offline => self.follow(path).unwrap_or_else(|_| path.clone()),
            MediaRef::Generator(generator) => format!("generator:{generator:?}"),
            _ => media_key(media),
        };
        Some((src, audio))
    }

    /// Resolve the full-resolution source for an item (never a proxy).
    pub fn full_res_source(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
        self.full_res_source_with_generation(p, item, services).map(|(src, _, _)| src)
    }

    /// [`Self::full_res_source`] with the media root and generation it binds to.
    pub fn full_res_source_with_generation(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<(SharedSource, ItemId, u64)> {
        self.resolve(p, item, services, false)
    }

    /// The size the file behind a still item decodes to, and the orientation its
    /// decoder applies, probed from the file's headers alone
    /// ([`filmcraft_media::still::probe_geometry_reader`]): no picture is decoded and the
    /// pool retains no source for the item, so a caller deciding from geometry alone (the
    /// load-time still migration) never pulls a decoded frame into the pool. `None`
    /// when the item is not a still, was made offline, or its file cannot be probed.
    /// Like [`Self::full_res_source`] this reads the original file, never a proxy,
    /// follows the same path policy (`Self::follow_media`), and when random-access
    /// reads are available it reads only bounded header bytes (so files larger than
    /// [`PROBE_WHOLE_FILE_MAX`] still probe cleanly). Hosts without a random-access
    /// reader fall back to [`Services::read_file_bounded`] up to [`PROBE_WHOLE_FILE_MAX`].
    pub fn still_geometry(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<(u32, u32, image::metadata::Orientation)> {
        let (_, m, _) = p.resolve_media(item)?;
        if m.offline || m.info.kind != filmcraft_media::MediaKind::Still {
            return None;
        }
        match &m.media {
            // A generator has no file to probe: its source reports the stored size,
            // which is what resolving it would say.
            MediaRef::Generator(_) => m.info.video.as_ref().map(|v| (v.width, v.height, image::metadata::Orientation::NoTransforms)),
            MediaRef::File { path } => {
                let file = self.follow_media(path).ok()?;
                if let Some(r) = services.reader(&file) {
                    let r = r.ok()?;
                    filmcraft_media::still::probe_geometry_reader(&file_name(&file), &*r)
                } else {
                    let bytes = services.read_file_bounded(&file, PROBE_WHOLE_FILE_MAX).ok()?;
                    filmcraft_media::still::probe_geometry(&file_name(&file), &bytes)
                }
            }
        }
    }

    fn resolve(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<(SharedSource, ItemId, u64)> {
        self.resolve_role(p, item, services, proxies).map(|(src, root, generation, _)| (src, root, generation))
    }

    /// [`Self::resolve`], with whether the source is the original (`true`) or its proxy (`false`).
    fn resolve_role(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<(SharedSource, ItemId, u64, bool)> {
        let (item, m, _) = p.resolve_media(item)?;
        let it = p.item(item)?;
        if let Some(path) = proxy_in_use(m, proxies) {
            let seen = self.generation(item);
            if let Some(s) = self.proxy_source(item, path, m, services) {
                return Some((s, item, seen, false));
            }
        }
        let key = media_key(m);
        // Modify ▸ Audio Channels, or its undo, reads the same file with other streams
        let layout = mxf_layout(&m.info);
        // An open that lost to a change of the item is dropped, and the item resolved again from
        // what is cached now. An open's own commit keeps the generation, so opens of the item that
        // overlap each other are all cached in turn, and this ends once the changes stop.
        loop {
            let (seen, reopened_file) = {
                let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
                let reopened_file = match sources.cached.get(&item) {
                    Some(cached) if bound_to(cached, &key, &layout) => return Some((cached.source.clone(), item, sources.generation(item), true)),
                    Some(cached) if cached.layout != layout => None,
                    Some(cached)
                        if cached.reopened_for.is_some()
                            && cached.reopened_for == m.interpret.raw
                            && let MediaRef::File { path } = &m.media
                            && cached.key.strip_prefix("file:") == Some(path.as_str()) =>
                    {
                        Some(cached.source.clone())
                    }
                    _ => None,
                };
                (sources.generation(item), reopened_file)
            };
            let (src, offline): (SharedSource, OfflineChange) = match &m.media {
                MediaRef::Generator(g) => {
                    let v = m.info.video.as_ref();
                    let (w, h, r) = v.map(|v| (v.width, v.height, v.frame_rate)).unwrap_or((1920, 1080, Default::default()));
                    (Arc::new(GeneratorSource::new(g.clone(), w, h, r, m.info.duration).with_name(&it.name)), OfflineChange::Keep)
                }
                MediaRef::File { path } if m.offline => {
                    let slate: SharedSource = Arc::new(SlateSource::new(m.info.clone(), &file_name(path), OfflineReason::MadeOffline));
                    let made_offline = OfflineStatus { reason: OfflineReason::MadeOffline, path: path.clone(), error: "made offline".to_string() };
                    // The clip going offline is a change no open can see, and making it offline
                    // already let go of the source and moved the generation ([`Self::let_go`]).
                    // The slate reads no file, so no change of the item since can make it stale:
                    // it is cached keeping the generation, and the views' first slate render
                    // keeps the key it was asked under. Like every open here the commit guards
                    // on the generation read above: a request that overlaps the media coming
                    // back (an undo's `let_go` moves the generation, and the file the brought-
                    // back media opens is cached next) caches nothing over that newer source and
                    // simply serves its slate.
                    self.commit_slate(item, seen, CachedSource { key, layout, source: slate.clone(), reopened_for: None }, OfflineChange::Set(made_offline));
                    return Some((slate, item, seen, true));
                }
                // Develop the refreshed or relinked file on first use. A numbered sequence still
                // needs its own opener.
                MediaRef::File { .. }
                    if m.info.kind != filmcraft_media::MediaKind::ImageSequence
                        && let Some(opened) = reopened_file
                        && let Some(raw) = &m.interpret.raw
                        && let Some(developed) = opened.with_raw_settings(raw) =>
                {
                    (developed, OfflineChange::Clear)
                }
                MediaRef::File { path } => match self.follow_media(path).and_then(|file| self.open_media_file(m, &file, &it.name, services)) {
                    Ok(s) => {
                        let (source, state, offline) = self.unsupported_as_slate(item, path, with_item_raw_settings(s, m, path));
                        // The open binds to the generation it read: `commit` below caches its source
                        // only while that generation holds, so while the pool keeps the source, its
                        // frames may write the item's record.
                        state.bound.store(seen, Ordering::Relaxed);
                        (source, offline)
                    }
                    Err(_) if filmcraft_media::pending::is_set() => {
                        // the host is still fetching the file's bytes: show the slate for now, retry later
                        return Some((Arc::new(SlateSource::new(m.info.clone(), &file_name(path), OfflineReason::Missing)), item, seen, true));
                    }
                    Err(e) => {
                        log::warn!("media offline: {path}: {e}");
                        let reason = if matches!(e, MediaError::Offline(_)) { OfflineReason::Missing } else { OfflineReason::Unreadable };
                        (
                            Arc::new(SlateSource::new(m.info.clone(), &file_name(path), reason)),
                            OfflineChange::Set(OfflineStatus { reason, path: path.clone(), error: e.to_string() }),
                        )
                    }
                },
            };
            if self.commit(item, seen, CachedSource { key: key.clone(), layout: layout.clone(), source: src.clone(), reopened_for: None }, offline) {
                return Some((src, item, seen, true));
            }
        }
    }

    /// Open `file`, the file of media `m` (named `name`), as the pool reads it.
    pub(crate) fn open_media_file(&self, m: &MediaClip, file: &str, name: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
            open_image_sequence_with_rate(file, services, sequence_rate(m), name)
        } else {
            self.open_file(file, services).map(|src| with_saved_audio(src, &m.info))
        }
    }

    /// [`Self::open_media_file`], and what the opened source reads ([`Input::record`]): the file
    /// opened by the opener its kind needs, as the pool opens it, so a sequence stays a sequence
    /// at its rate. An image sequence reads each frame's file as it is shown, so what it reads is a
    /// read of its first frame now, the file its item names.
    pub(crate) fn open_recorded(
        &self,
        m: &MediaClip,
        file: &str,
        name: &str,
        services: &dyn Services,
        identify: Identify,
    ) -> Result<(SharedSource, FileRecord), MediaError> {
        if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
            // the first frame is decoded from the read the record is of, so the two describe the same bytes (#5863)
            let input = Input::open(file, services)?;
            // a host without lasting file access (the web) reads its files whole, within its limit
            let max = if services.file_loader().is_none() { WHOLE_READ_MAX } else { u64::MAX };
            let (record, first) = (input.record(identify)?, input.whole(max)?);
            #[cfg(test)]
            run_seam(&AFTER_SEQUENCE_READ);
            return Ok((image_sequence_source(file, services, sequence_rate(m), name, Some(first))?, record));
        }
        self.open_file_recorded(file, services, identify).map(|(src, record)| (with_saved_audio(src, &m.info), record))
    }

    /// The last change any item's source saw. A job takes it with its copy of the project: what the
    /// job opens later is the item's own only while the item hasn't changed since
    /// ([`Self::generation_as_of`]).
    pub(crate) fn last_change(&self) -> u64 {
        self.sources.read().unwrap_or_else(PoisonError::into_inner).last
    }

    /// A copy of `item`'s file for a job that makes a file from it (a proxy, a transcode), and
    /// what the copy reads: the stamp and identity of the very file it opened, read through the
    /// copy's own reader ([`Input::record`]). A file put at the path before or after the open is
    /// not the one recorded, so the job's end tells it apart from the item's record of its file.
    /// Unlike [`Self::own_source`] it never stands in the pool's source: that one may have been
    /// opened before the file was written over, and the pool doesn't keep which bytes it reads. So
    /// a file that won't open as it is now is an error, and a format without a streaming reader is
    /// read whole, as the pool reads it. Nothing the pool keeps changes: a job's copy changes what
    /// the monitors read only through the proxy it attaches. `as_of` is the [`Self::last_change`]
    /// that the job took with `p`.
    pub(crate) fn open_copy(&self, p: &Project, item: ItemId, services: &dyn Services, as_of: u64) -> Result<(SharedSource, FileRecord), MediaError> {
        let not_file = || MediaError::Unsupported(format!("item {} is not file media", item.0));
        let (item, m, _) = p.resolve_media(item).ok_or_else(not_file)?;
        let MediaRef::File { path } = &m.media else { return Err(not_file()) };
        if m.offline {
            return Err(MediaError::Offline(format!("{path}: made offline")));
        }
        // read before the file opens: a replacement cached while it opens then leaves the copy
        // bound to the older generation, so a copy of the replaced file never writes over the
        // record of the file that replaced it
        let seen = self.generation_as_of(item, as_of);
        let file = self.follow_media(path)?;
        #[cfg(test)]
        run_seam(&BEFORE_COPY_OPENS);
        let name = p.item(item).map_or_else(|| file_name(path), |it| it.name.clone());
        let (src, record) = self.open_recorded(m, &file, &name, services, Identify::Required)?;
        let (source, state, _) = self.unsupported_as_slate(item, path, with_item_raw_settings(src, m, path));
        state.bound.store(seen, Ordering::Relaxed);
        Ok((source, record))
    }

    /// A copy of `item`'s file for a background job: the file opened again through the host's
    /// reader, with decoders and decoded frames of its own, closed when the job drops it. None
    /// when the item shares the pool's source instead: not a file (a generator), made offline, an
    /// image sequence, a host without a reader (the browser), a format that would be read whole,
    /// or a file that does not open or that the pool last saw offline (the pool's source renders
    /// the slate and says why, so the job shows what the monitors show). `as_of` is the
    /// [`Self::last_change`] that the job took with `p`.
    fn own_source(&self, p: &Project, item: ItemId, services: &dyn Services, as_of: u64) -> Option<OwnCopy> {
        let (item, m, _) = p.resolve_media(item)?;
        let MediaRef::File { path } = &m.media else { return None };
        if m.offline || m.info.kind == filmcraft_media::MediaKind::ImageSequence || self.offline_status(item).is_some() {
            return None;
        }
        // read before the file opens, as [`Self::open_copy`] does
        let seen = self.generation_as_of(item, as_of);
        let file = self.follow_media(path).ok()?;
        let reader = services.reader(&file)?.ok()?;
        let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
        let src = filmcraft_media::reader::open_reader_within(&file_name(&file), reader, &filmcraft_codecs::reader_openers(), &openers, 0).ok()?;
        let src = with_saved_audio(src, &m.info);
        let (source, state, _) = self.unsupported_as_slate(item, path, with_item_raw_settings(src, m, path));
        state.bound.store(seen, Ordering::Relaxed);
        Some(OwnCopy { source, state })
    }

    fn proxy_source(&self, item: ItemId, path: &str, m: &MediaClip, services: &dyn Services) -> Option<SharedSource> {
        let key = format!("proxy:{path}");
        if let Some((k, s, _)) = self.proxies.read().unwrap_or_else(PoisonError::into_inner).get(&item)
            && *k == key
            && mxf_layout(s.info()) == mxf_layout(&m.info)
        {
            return Some(s.clone());
        }
        match self.follow_media(path).and_then(|file| self.open_file(&file, services)).and_then(crate::dolby_vision::showable) {
            Ok(mut s) => {
                // An MXF proxy used to supply one combined stream even for a MOV original.
                // Keep that layout when possible, including when the original is missing.
                let mxf_proxy = s.info().container.starts_with("MXF ");
                if mxf_proxy && let Some(proxy) = Arc::get_mut(&mut s) {
                    proxy.restore_audio_layout(&m.info);
                }
                // The proxy may have the right stream count but lack a channel the clip maps.
                let streams = &s.info().audio_streams;
                let required = &m.info.audio_streams;
                let audio_from = if streams.len() < required.len()
                    || ((mxf_proxy || m.info.container.starts_with("MXF ")) && streams.iter().zip(required).any(|(a, b)| a.channels != b.channels))
                {
                    log::warn!("proxy audio layout differs: {path}; audio from full-resolution media");
                    match &m.media {
                        MediaRef::File { path: original } if !m.offline => {
                            self.follow_media(original).and_then(|file| self.open_media_file(m, &file, &m.info.name, services)).ok()
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let audio_path = if audio_from.is_some() {
                    match &m.media {
                        MediaRef::File { path } => path.clone(),
                        _ => path.to_string(),
                    }
                } else {
                    path.to_string()
                };
                let src: SharedSource = Arc::new(ProxySource { proxy: s, info: m.info.clone(), audio_from });
                self.proxies.write().unwrap_or_else(PoisonError::into_inner).insert(item, (key, src.clone(), audio_path));
                Some(src)
            }
            Err(e) => {
                // a missing proxy, or one whose picture FilmCraft can't show, falls back to the
                // full-resolution media
                log::warn!("proxy offline: {path}: {e}");
                None
            }
        }
    }

    /// A render-side provider bound to a project snapshot (proxies when enabled).
    pub fn provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), as_of: self.last_change(), project, services, full_res: false, used: None, own: None }
    }

    /// A provider that always reads full-resolution media (export).
    pub fn full_res_provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), as_of: self.last_change(), project, services, full_res: true, used: None, own: None }
    }
}

/// Clip ▸ Source Settings… of camera raw footage: `s` developed with the item's raw settings.
fn with_item_raw_settings(s: SharedSource, m: &MediaClip, path: &str) -> SharedSource {
    match &m.interpret.raw {
        Some(r) => s.with_raw_settings(r).unwrap_or_else(|| {
            log::warn!("{path}: camera raw settings not applied (not camera raw, or it no longer develops)");
            s
        }),
        None => s,
    }
}

/// Implements [`filmcraft_render::SourceProvider`] over the pool for one project snapshot.
pub struct PoolProvider {
    pub pool: Arc<MediaPool>,
    pub project: Arc<Project>,
    /// The pool's [`MediaPool::last_change`] when this provider took the project.
    as_of: u64,
    pub services: Arc<dyn Services>,
    /// Ignore proxies (export always renders full resolution).
    pub full_res: bool,
    /// The media items asked for so far, when recording ([`PoolProvider::recording`]), each with
    /// the offline record it first had as the pool's source was handed out for it: the pool keeps
    /// only the item's latest, which a change of the item while the job runs clears.
    used: Option<Mutex<BTreeMap<ItemId, Option<OfflineStatus>>>>,
    /// Per media item, its own copy or None to share the pool's source ([`PoolProvider::own_sources`]).
    own: Option<Mutex<HashMap<ItemId, Option<OwnCopy>>>>,
}

impl PoolProvider {
    /// This full-resolution provider, reading its own copy of each file ([`MediaPool::own_source`])
    /// instead of the source the monitors read: a background job then never makes them wait for
    /// its frames, or seek their decoder away from the playhead. The copies close with the provider.
    pub fn own_sources(mut self) -> Self {
        self.own = self.full_res.then(Mutex::default);
        self
    }

    /// This provider, remembering the items it is asked for so [`PoolProvider::offline_used`] can
    /// tell which of them rendered offline.
    pub fn recording(mut self) -> Self {
        self.used = Some(Mutex::default());
        self
    }

    /// Whether `id`'s media was made offline on purpose in this provider's own snapshot. This
    /// answers before the pool's record: the provider renders from its snapshot, and a slate it
    /// renders is intentional offline there even while the live item has moved on (an undo brought
    /// it back and its live file now misses, say). A fresh pool record must not relabel the slate
    /// this snapshot rendered; and media flagged online here keeps its pool-record answer.
    fn made_offline_in(&self, id: ItemId) -> Option<OfflineStatus> {
        MediaPool::made_offline_status(&self.project, id)
    }

    /// This provider's own copy of `media`'s file, opened the first time it is asked for; None
    /// when it shares the pool's source.
    fn own_copy(&self, media: ItemId) -> Option<OwnCopy> {
        // opened under the lock: the job's threads open each file once
        let mut own = self.own.as_ref()?.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(copy) = own.get(&media) {
            return copy.clone();
        }
        let copy = self.pool.own_source(&self.project, media, &*self.services, self.as_of);
        // the host is still fetching the file's bytes (the browser): try again next time
        if copy.is_some() || !filmcraft_media::pending::is_set() {
            own.insert(media, copy.clone());
        }
        copy
    }

    /// The offline items among those asked for since [`PoolProvider::recording`], once each, in
    /// item order (subclips count as their media). Empty when not recording. What this provider
    /// read decides, not what the item became since: its own copy of a file says itself whether it
    /// showed the slate ([`SourceState::shown`]), and the pool's source what the item's record said
    /// as it was handed out, or says now.
    pub fn offline_used(&self) -> Vec<OfflineMedia> {
        let Some(used) = &self.used else { return Vec::new() };
        let used = used.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let own = self.own.as_ref().map(|own| own.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_default();
        used.into_iter()
            .filter_map(|(id, seen)| {
                let st = self.made_offline_in(id).or(seen).or_else(|| match own.get(&id) {
                    Some(Some(copy)) => copy.state.shown.get().cloned(),
                    _ => self.pool.offline_status(id),
                })?;
                let status = match st.reason {
                    OfflineReason::Missing => "missing",
                    OfflineReason::MadeOffline => "offline",
                    OfflineReason::Unreadable => "unreadable",
                };
                let name = self.project.item(id).map(|i| i.name.clone()).unwrap_or_default();
                Some(OfflineMedia { item: id.0, name, path: st.path, status, error: st.error })
            })
            .collect()
    }

    /// The source of `item`: the proxy when proxies are on, unless `full` asks for the original
    /// (or this provider is a full-resolution one). Records the item as used, as every reader does.
    /// The source is returned with the media root and generation it was obtained at.
    fn source_binding_at(&self, item: ItemId, full: bool) -> Option<(SharedSource, ItemId, u64)> {
        self.source_binding_at_role(item, full).map(|(src, root, generation, _)| (src, root, generation))
    }

    fn source_binding_at_role(&self, item: ItemId, full: bool) -> Option<(SharedSource, ItemId, u64, bool)> {
        let root = self.project.resolve_media(item).map(|(root, _, _)| root).unwrap_or(item);
        let media = self.project.resolve_media(item).map(|(media, _, _)| media);
        let own = media.and_then(|media| self.own_copy(media));
        let shared = own.is_none();
        let bound = match own {
            Some(copy) => Some((copy.source, root, copy.state.bound.load(Ordering::Relaxed), true)),
            None if self.full_res || full => {
                self.pool.full_res_source_with_generation(&self.project, item, &*self.services).map(|(src, root, generation)| (src, root, generation, true))
            }
            None => self.pool.source_with_generation_role(&self.project, item, &*self.services, self.pool.use_proxies()),
        };
        if let (Some(used), Some(media)) = (&self.used, media) {
            let mut used = used.lock().unwrap_or_else(PoisonError::into_inner);
            let seen = used.entry(media).or_default();
            if shared && seen.is_none() {
                *seen = self.pool.offline_status(media);
            }
        }
        bound.map(|(src, root, generation, original)| {
            // A job's snapshot must not bind a source opened for an old project to the live item's
            // newer generation: qualify it against the change stamp taken with the snapshot.
            let generation = if self.pool.generation_as_of(root, self.as_of) == generation { generation } else { u64::MAX };
            (src, root, generation, original)
        })
    }

    /// The proxy/original source for `item` with its root and generation, for monitor wrappers.
    pub fn source_with_binding(&self, item: ItemId) -> Option<(SharedSource, ItemId, u64)> {
        self.source_binding_at(item, false)
    }

    /// [`Self::source_with_binding`], with whether the source is the original (`true`) or its
    /// proxy (`false`).
    pub fn source_with_binding_role(&self, item: ItemId) -> Option<(SharedSource, ItemId, u64, bool)> {
        self.source_binding_at_role(item, false)
    }

    /// The full-resolution source for `item` with its root and generation.
    pub fn full_res_source_with_binding(&self, item: ItemId) -> Option<(SharedSource, ItemId, u64)> {
        self.source_binding_at(item, true)
    }

    /// The current proxy of `item` alone, with its root and generation, when proxies are enabled
    /// and a proxy is available: the explicit fallback for a failed staged read.
    pub fn proxy_source_with_binding(&self, item: ItemId) -> Option<(SharedSource, ItemId, u64)> {
        if self.full_res {
            return None;
        }
        let root = self.project.resolve_media(item).map(|(root, _, _)| root)?;
        let generation = self.pool.generation_as_of(root, self.as_of);
        let src = self.pool.proxy_in_use(&self.project, item, &*self.services, true)?;
        let generation = if self.pool.generation_as_of(root, self.as_of) == generation { generation } else { u64::MAX };
        Some((src, root, generation))
    }

    /// The full-resolution original behind a bypassed proxy, for a proxy read that cannot supply
    /// the requested frame (the original may itself be the unreadable slate).
    pub fn bypassed_original_with_binding(&self, item: ItemId) -> Option<(SharedSource, ItemId, u64)> {
        if self.full_res {
            return None;
        }
        self.source_binding_at(item, true)
    }

    /// The staged source for `item` with its root and generation.
    pub fn stage_source_with_binding(&self, item: ItemId) -> Option<(filmcraft_render::StageSource, ItemId, u64)> {
        let (original, root, generation) = self.source_binding_at(item, true)?;
        if !self.full_res {
            // The original is missing or unreadable, or the monitor confirmed its frames damaged: its
            // proxy stands in rather than the stage running on frames that can't be read.
            if let Some(proxy) = self.pool.source_bypass(&self.project, item, &*self.services, true) {
                return Some((filmcraft_render::StageSource::Bypassed(proxy), root, generation));
            }
        }
        Some((filmcraft_render::StageSource::Original(original), root, generation))
    }
}

impl filmcraft_render::SourceProvider for PoolProvider {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.source_binding_at(item, false).map(|(src, _, _)| src)
    }
    fn full_res_source(&self, item: ItemId) -> Option<SharedSource> {
        self.source_binding_at(item, true).map(|(src, _, _)| src)
    }
    fn proxy_source(&self, item: ItemId) -> Option<SharedSource> {
        self.proxy_source_with_binding(item).map(|(src, _, _)| src)
    }
    fn bypassed_original(&self, item: ItemId) -> Option<SharedSource> {
        self.bypassed_original_with_binding(item).map(|(src, _, _)| src)
    }
    /// The original first: it is resolved before anything else is asked, which records it missing or
    /// unreadable when it is. Only then, and only for the monitors, its current proxy stands in for it,
    /// as it is: an original that resolves to a slate is a source like any other, so `None` is not
    /// the sign. Exports, previews and jobs read the original only.
    fn stage_source(&self, item: ItemId) -> Option<filmcraft_render::StageSource> {
        self.stage_source_with_binding(item).map(|(src, _, _)| src)
    }
    fn stage_source_bound(&self, item: ItemId) -> Option<(filmcraft_render::StageSource, Option<filmcraft_render::StageBinding>)> {
        self.stage_source_with_binding(item).map(|(src, root, generation)| {
            let binding = (!self.full_res).then_some(filmcraft_render::StageBinding { root, generation, clip: None });
            (src, binding)
        })
    }
    fn stage_fallback(&self, item: ItemId, binding: filmcraft_render::StageBinding, reason: filmcraft_render::StageFallback) {
        self.pool.apply_stage_fallback(item, binding, reason);
    }
    fn stage_original(&self, item: ItemId, binding: filmcraft_render::StageBinding) {
        self.pool.apply_stage_original(item, binding);
    }
}

/// The offline slate as a media source: video frames are the slate at the requested scale of the
/// item's frame size; audio is silence.
pub struct SlateSource {
    info: MediaInfo,
    name: String,
    reason: OfflineReason,
    last: Mutex<Option<Arc<VideoFrame>>>,
}

impl SlateSource {
    pub fn new(info: MediaInfo, name: &str, reason: OfflineReason) -> Self {
        Self { info, name: name.to_string(), reason, last: Mutex::new(None) }
    }
    pub fn reason(&self) -> OfflineReason {
        self.reason
    }
}

impl MediaSource for SlateSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn is_offline_slate(&self) -> bool {
        true
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let v = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let s = req.scale.clamp(1.0 / 64.0, 1.0);
        let (w, h) = (((v.width as f32 * s).round() as u32).max(2), ((v.height as f32 * s).round() as u32).max(2));
        filmcraft_media::slate::mark();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = last.as_ref()
            && f.width == w
            && f.height == h
        {
            return Ok(Arc::new((**f).clone().with_pts(req.time)));
        }
        if u64::from(w) * u64::from(h) > MAX_PROXY_RESAMPLE_PIXELS {
            return Err(MediaError::Decode(format!("offline slate dimensions {w}x{h} exceed the picture limit")));
        }
        let px = filmcraft_render::offline::slate_rgba8(w as usize, h as usize, &self.name, self.reason);
        let f = Arc::new(VideoFrame::rgba8(w, h, px));
        *last = Some(f.clone());
        Ok(Arc::new((*f).clone().with_pts(req.time)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        // the shape comes from the project's stored metadata (the media is offline)
        let channels = self.info.audio().map_or(2, |a| a.channels as usize);
        filmcraft_media::validate_audio_buffer_shape(channels, frames)?;
        Ok(AudioBuffer::silence(sample_rate, channels, frames))
    }
}

/// A file's source whose picture shows the unreadable slate for each frame its decoder reports as
/// unsupported (H.264 4:4:4, a codec without a decoder...), instead of no picture at all, and for
/// every frame of a picture FilmCraft decodes but can't show right ([`crate::dolby_vision::refusal`]),
/// instead of wrong colours. It marks the item unreadable with the reason, so the monitors and the
/// Project panel say why (#626). Its sound plays as before.
///
/// A frame marks the item only while the pool still holds this very source: what a frame finds is
/// true of the file this source reads, and a source kept from before the file was replaced or the
/// pool let go of the item speaks for a file that is no longer the item's ([`SourceState::bound`]).
/// Such a source keeps showing its own slate; it just changes nothing about the item.
struct UnsupportedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    path: String,
    /// Why no frame of the picture shows, when FilmCraft can't show it at all.
    refused: Option<String>,
    offline: Arc<RwLock<HashMap<ItemId, Option<OfflineStatus>>>>,
    /// The pool's cached sources, weak so that this wrapper — which that table owns when the pool
    /// cached it — doesn't keep the table alive with its own entry ([`MediaPool::sources`]).
    /// Read as a frame would write the record: holding it across the check and the write is what
    /// keeps [`MediaPool::replace`] from ending between the two. Gone means the pool is gone:
    /// there is no item left to record, though the frame still gets its slate.
    sources: Weak<RwLock<Sources>>,
    state: Arc<SourceState>,
}

/// What a file's source ([`UnsupportedAsSlate`]) may say of its item, and what it shows itself. The
/// source and whoever opened it share this, as does each rewrap of the source.
struct SourceState {
    /// The generation whose item this source may record against. The pool sets it as it caches the
    /// source ([`MediaPool::replace`]); a source that opens without being cached takes the item's
    /// generation as it read it before opening — or stays unbound if the item changed after its
    /// job took its project ([`MediaPool::generation_as_of`]). Never bound — [`u64::MAX`] —
    /// records nothing.
    bound: AtomicU64,
    /// Why this source showed the slate, once it has, whatever became of its item: a job that
    /// reads a copy of its own reports this ([`PoolProvider::offline_used`]).
    shown: OnceLock<OfflineStatus>,
}

impl Default for SourceState {
    fn default() -> Self {
        Self { bound: AtomicU64::new(u64::MAX), shown: OnceLock::new() }
    }
}

/// A file opened for one background job ([`MediaPool::own_source`]).
#[derive(Clone)]
struct OwnCopy {
    source: SharedSource,
    state: Arc<SourceState>,
}

impl UnsupportedAsSlate {
    fn new(
        inner: SharedSource,
        item: ItemId,
        path: &str,
        offline: Arc<RwLock<HashMap<ItemId, Option<OfflineStatus>>>>,
        sources: Weak<RwLock<Sources>>,
        state: Arc<SourceState>,
    ) -> Self {
        let slate = SlateSource::new(inner.info().clone(), &file_name(path), OfflineReason::Unreadable);
        let refused = crate::dolby_vision::refusal(inner.info());
        Self { inner, slate, item, path: path.to_string(), refused, offline, sources, state }
    }

    /// The item's record for a picture that doesn't show, for the reason `why`.
    fn unreadable(&self, why: String) -> OfflineStatus {
        OfflineStatus { reason: OfflineReason::Unreadable, path: self.path.clone(), error: why }
    }

    /// The item's offline record that caching this source writes: why its picture doesn't show,
    /// when that is known as the file opens, so the item says it before a frame is asked for.
    /// Otherwise it is cleared, and a frame that turns out not to decode writes it.
    fn record(&self) -> OfflineChange {
        self.refused.clone().map_or(OfflineChange::Clear, |why| OfflineChange::Set(self.unreadable(why)))
    }

    /// Mark the item unreadable for the reason `why` a frame's picture didn't show, while this
    /// source still stands for the item: no [`MediaPool::replace`] can move the item's generation
    /// under the read lock, so the record either answers to every change made before this point or
    /// to none, and a kept source can't write over what a replacement wrote. A frame of such a
    /// source keeps its slate either way — and so does one whose pool is gone entirely, which
    /// writes nothing: its item belongs to no live pool. The source's own word on what it showed
    /// ([`SourceState::shown`]) needs neither.
    fn record_unreadable(&self, why: String) {
        self.state.shown.get_or_init(|| self.unreadable(why.clone()));
        let Some(sources) = self.sources.upgrade() else { return };
        let sources = sources.read().unwrap_or_else(PoisonError::into_inner);
        if sources.generation(self.item) != self.state.bound.load(Ordering::Relaxed) {
            return;
        }
        self.offline.write().unwrap_or_else(PoisonError::into_inner).entry(self.item).or_insert_with(|| {
            log::warn!("media unreadable: {}: {why}", self.path);
            Some(self.unreadable(why))
        });
    }

    /// A frame `decode` gives, or for a picture FilmCraft can't show, why: unsupported, as a frame
    /// its decoder can't decode is.
    fn decode<T>(&self, decode: impl FnOnce() -> filmcraft_media::Result<T>) -> filmcraft_media::Result<T> {
        match &self.refused {
            Some(why) => Err(MediaError::Unsupported(why.clone())),
            None => decode(),
        }
    }
}

impl MediaSource for UnsupportedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let r = self.decode(|| self.inner.video_frame(req));
        // an optional read (a deinterlacer's neighbour) handles its failure itself: no record, no slate
        if filmcraft_media::optional::is_active() {
            return r;
        }
        match r {
            Err(MediaError::Unsupported(why)) => {
                self.record_unreadable(why);
                self.slate.video_frame(req)
            }
            r => r,
        }
    }
    /// The inner source's unturned frame; an unsupported one goes through [`Self::video_frame`]
    /// (the slate, upright), except in an optional read, which gets the error.
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        match self.decode(|| self.inner.video_frame_unturned(req)) {
            Err(MediaError::Unsupported(_)) if !filmcraft_media::optional::is_active() => self.video_frame(req).map(|f| (f, 0)),
            r => r,
        }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
    /// The inner source's orientation: the wrapper only changes what a failed frame
    /// shows, never the picture's own geometry.
    fn still_orientation(&self) -> image::metadata::Orientation {
        self.inner.still_orientation()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
    fn raw_info(&self) -> Option<filmcraft_media::raw::RawInfo> {
        self.inner.raw_info()
    }
    fn with_raw_settings(&self, settings: &filmcraft_media::raw::RawSettings) -> Option<SharedSource> {
        let inner = self.inner.with_raw_settings(settings)?;
        // The rewrap speaks for the same file: it shares this source's record, its binding and the
        // pool it checks that binding against.
        Some(Arc::new(Self::new(inner, self.item, &self.path, self.offline.clone(), self.sources.clone(), self.state.clone())))
    }
}

/// Consecutive failed video frames after which a monitor treats a source as damaged. A single
/// failure (one bad slice, a read hiccup) and the decoder's retry of it stay as they were; three
/// in a row (an eighth of a second at 24 fps) mean the file itself is damaged.
pub const DAMAGED_AFTER: u32 = 3;

/// The source whose video frames are failing for an item, and how many in a row. The original and
/// its proxy count apart: a proxy that decodes keeps showing while the original stays damaged.
#[derive(Clone, Copy)]
struct FailingSource {
    root: ItemId,
    generation: u64,
    count: u32,
    original: bool,
}

/// See [`MediaPool::monitor_source`]. Counts `Decode` / `Io` failures per source; a successful frame
/// resets the count of the source that reads the frames, not of another source of the same item (a
/// proxy's success leaves the original's count). Data still on its way (the web build's pending
/// reads, see [`filmcraft_media::pending`]) neither counts nor resets, and cancellation, absent
/// video and unsupported frames (already the slate, #762) pass through. So do optional reads
/// ([`filmcraft_media::optional`]), whose failure the caller handles itself: they neither count,
/// reset nor show the slate.
struct DamagedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    /// The media root whose generation this source binds to.
    root: ItemId,
    /// The root's generation when this source was handed to the monitor: a failure recorded
    /// against another generation belongs to a file the root no longer names.
    generation: u64,
    original: bool,
    failures: Arc<Mutex<HashMap<(ItemId, usize), FailingSource>>>,
    damage_revision: Arc<AtomicU64>,
    /// The pool's cached sources, to reject completions from a retired cached original.
    sources: Weak<RwLock<Sources>>,
}

impl DamagedAsSlate {
    /// What the wrapper counts against: the source it wraps, so the original and a proxy of the
    /// same item keep separate runs of failures.
    fn source_key(&self) -> usize {
        Arc::as_ptr(&self.inner) as *const () as usize
    }

    /// A successful frame of the source that was failing, at its current generation, clears the
    /// count: an older generation's success cannot clear a newer damage record, and a proxy that
    /// decodes says nothing about the original's damaged frames.
    fn clear_failure(&self) {
        let key = (self.item, self.source_key());
        let removed = {
            let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(failing) = failures.get(&key)
                && (failing.generation < self.generation || (failing.generation == self.generation && failing.root == self.root))
            {
                failures.remove(&key)
            } else {
                None
            }
        };
        if removed.is_some_and(|f| f.original && f.count >= DAMAGED_AFTER) {
            self.damage_revision.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Count one failed frame of this source and say whether it reached [`DAMAGED_AFTER`].
    fn note_failure(&self) -> bool {
        let sources = self.sources.upgrade();
        let sources_guard = sources.as_ref().map(|sources| sources.read().unwrap_or_else(PoisonError::into_inner));
        if self.original
            && let Some(sources) = &sources_guard
            && let Some(cached) = sources.cached.get(&self.root)
            && Arc::as_ptr(&cached.source) as *const () as usize != self.source_key()
        {
            return false;
        }
        let key = (self.item, self.source_key());
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(failing) = failures.get(&key)
            && (failing.generation > self.generation || (failing.generation == self.generation && failing.root != self.root))
        {
            return false;
        }
        let failing = failures.entry(key).or_insert(FailingSource { root: self.root, generation: self.generation, count: 0, original: self.original });
        if failing.root != self.root || failing.generation != self.generation || failing.original != self.original {
            let was_damaged = failing.original && failing.count >= DAMAGED_AFTER;
            *failing = FailingSource { root: self.root, generation: self.generation, count: 0, original: self.original };
            if was_damaged {
                self.damage_revision.fetch_add(1, Ordering::Relaxed);
            }
        }
        let before = failing.count;
        failing.count = failing.count.saturating_add(1);
        if failing.original && before < DAMAGED_AFTER && failing.count >= DAMAGED_AFTER {
            self.damage_revision.fetch_add(1, Ordering::Relaxed);
        }
        failing.count >= DAMAGED_AFTER
    }
}

impl MediaSource for DamagedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        if self.generation == u64::MAX {
            return self.inner.video_frame(req);
        }
        let r = self.inner.video_frame(req);
        if filmcraft_media::optional::is_active() {
            return r;
        }
        match r {
            Ok(f) => {
                self.clear_failure();
                Ok(f)
            }
            Err(MediaError::Decode(_) | MediaError::Io(_)) if !filmcraft_media::pending::is_set() => {
                if self.note_failure() {
                    return self.slate.video_frame(req);
                }
                r
            }
            r => r,
        }
    }
    /// The inner source's unturned frame, counted once from its first result: a success resets the
    /// failure count; a qualifying failure is counted and draws the upright slate once the file is
    /// damaged, without asking the original for the frame a second time.
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        if self.generation == u64::MAX {
            return self.inner.video_frame_unturned(req);
        }
        let r = self.inner.video_frame_unturned(req);
        if filmcraft_media::optional::is_active() {
            return r;
        }
        match r {
            Ok(f) => {
                self.clear_failure();
                Ok(f)
            }
            Err(MediaError::Decode(_) | MediaError::Io(_)) if !filmcraft_media::pending::is_set() => {
                if self.note_failure() {
                    return self.slate.video_frame(req).map(|f| (f, 0));
                }
                r
            }
            r => r,
        }
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
    /// The inner source's orientation: the wrapper only changes what a failed frame
    /// shows, never the picture's own geometry.
    fn still_orientation(&self) -> image::metadata::Orientation {
        self.inner.still_orientation()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
}

/// Most pixels of a proxy picture resampled to its original's aspect (the largest still the importer takes, 2^28).
const MAX_PROXY_RESAMPLE_PIXELS: u64 = 1 << 28;

/// A proxy standing in for its full-resolution media: reports the full-resolution info and hands
/// out the proxy's (smaller) frames. A proxy whose aspect ratio differs from the original is
/// resampled to the original's aspect so it lines up exactly.
pub struct ProxySource {
    pub proxy: SharedSource,
    pub info: MediaInfo,
    /// Where audio comes from when the proxy cannot supply the original audio layout.
    pub audio_from: Option<SharedSource>,
}

impl MediaSource for ProxySource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let full = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let pv = self.proxy.info().video.as_ref().map(|v| (v.width, v.height)).unwrap_or((full.width, full.height));
        // ask the proxy for the scale relative to its own size
        let k = (full.width as f32 / pv.0.max(1) as f32).max(1.0);
        let f = self.proxy.video_frame(FrameRequest { time: req.time, scale: (req.scale * k).min(1.0) })?;
        let want_h = (f.width as f64 * full.height as f64 / full.width.max(1) as f64).round() as u32;
        if want_h.abs_diff(f.height) <= 1 {
            return Ok(f);
        }
        // different aspect: resample (nearest) to the original's aspect at the proxy's width
        // The original's size is the project's word: a proxy a few pixels wide beside an original of extreme
        // proportions would ask for a picture of any height.
        let (w, h) = (f.width as usize, want_h.max(1) as usize);
        if (w as u64).saturating_mul(h as u64) > MAX_PROXY_RESAMPLE_PIXELS {
            return Err(MediaError::Decode(format!(
                "a {}x{} proxy cannot stand in for a {}x{} original: the resampled picture would be over {MAX_PROXY_RESAMPLE_PIXELS} pixels",
                f.width, f.height, full.width, full.height
            )));
        }
        let src = f.to_rgba8();
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let sy = ((y as f64 + 0.5) * f.height as f64 / h as f64) as usize;
            let row = &src[sy.min(f.height as usize - 1) * w * 4..][..w * 4];
            out[y * w * 4..(y + 1) * w * 4].copy_from_slice(row);
        }
        Ok(Arc::new(VideoFrame::rgba8(w as u32, h as u32, out).with_pts(f.pts)))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio(start, frames, sample_rate)
    }
    fn audio_info(&self) -> Option<&filmcraft_media::AudioStreamInfo> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio_info()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio_from.as_ref().unwrap_or(&self.proxy).audio_stream(stream, start, frames, sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_test_util::FetchingFirst;
    use filmcraft_project::ItemKind;

    /// A host whose whole-file read fails: opening must go through the reader.
    struct ReaderOnly(Arc<[u8]>);
    impl Services for ReaderOnly {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::other(format!("{path}: read whole")))
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.0.clone()))))
        }
    }

    #[test]
    fn cached_original_only_for_the_current_binding() {
        let pool = MediaPool::default();
        let mut project = Project::new("bound");
        let item = crate::demo::add_generator(
            &mut project,
            &pool,
            filmcraft_media::generators::GeneratorSource::new(
                filmcraft_media::generators::Generator::BarsAndTone,
                64,
                36,
                filmcraft_time::FrameRate::FPS_23_976,
                filmcraft_time::Tick(1000),
            ),
            "A",
            filmcraft_project::Label::Iris,
            None,
        );
        let own = pool.cached(item).expect("cached under its own key");
        assert!(Arc::ptr_eq(&pool.cached_original(&project, item).expect("same binding"), &own));
        // another file's source cached under the item (a relink, then an undo)
        pool.insert_keyed(item, "file:/other.mov".to_string(), own.clone());
        assert!(pool.cached_original(&project, item).is_none());
        let key = media_key(match &project.item(item).unwrap().kind {
            ItemKind::Media(m) => m,
            _ => panic!(),
        });
        pool.insert_keyed(item, key, own.clone());
        assert!(pool.cached_original(&project, item).is_some());
    }

    #[test]
    fn cyclic_subclips_do_not_recurse_in_media_or_rendering() {
        let mut project = Project::new("damaged references");
        let a = project.add_item(
            "A",
            filmcraft_project::Label::Iris,
            ItemKind::Subclip {
                parent: ItemId(999),
                range: filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000)),
                restrict_trims: false,
            },
            None,
        );
        let b = project.add_item(
            "B",
            filmcraft_project::Label::Iris,
            ItemKind::Subclip {
                parent: a,
                range: filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick(1000)),
                restrict_trims: false,
            },
            None,
        );
        let pool = MediaPool::default();
        for parent in [a, b] {
            let ItemKind::Subclip { parent: reference, .. } = &mut project.item_mut(a).unwrap().kind else { panic!() };
            *reference = parent;
            assert!(pool.source_for(&project, a, &crate::FsServices).is_none());
            assert!(pool.full_res_source(&project, a, &crate::FsServices).is_none());
            assert!(crate::media_duration(&project, &pool, a).is_none());
            assert!(filmcraft_render::source_size(&project, a).is_none());
            assert!(project.resolve_media(a).is_none());
            assert!(filmcraft_render::colorman::override_of(&project, a).is_none());
            assert!(filmcraft_render::colorman::source_peak_nits(&project, a).is_none());
            assert!(crate::sync::project_clip(&project, a).is_none());
            let mut session = crate::Session { project: Arc::new(project.clone()), ..Default::default() };
            session.state.project_selection = vec![a];
            assert!(!session.is_enabled("file.mediaProperties"));
            assert!(session.execute("transcript.generate", serde_json::json!({"items":[a.0]})).is_err());
        }
    }

    /// A host that reads files only whole (the browser without a reader).
    struct WholeFiles;
    impl Services for WholeFiles {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            std::fs::read(path)
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A file the host is still fetching gets its own copy once the bytes are there, instead of
    /// the job reading the monitors' source to its end.
    #[test]
    fn own_sources_retry_a_file_still_being_fetched() {
        use filmcraft_render::SourceProvider;
        let movie = crate::media_test_util::tmp_dir("own-sources-pending").join("a.mp4");
        crate::media_test_util::make_movie(&movie, filmcraft_media::DemoScene::Aurora, 64, 36, 12);
        let (s, items, _) = crate::media_test_util::session_with(&[&movie]);
        let monitor = s.media.full_res_source(&s.project, items[0], &*s.services).unwrap();
        let host = Arc::new(FetchingFirst(std::fs::read(&movie).unwrap().into(), Default::default()));
        let job = s.media.full_res_provider(s.project.clone(), host).own_sources();
        assert!(job.source(items[0]).is_some_and(|x| Arc::ptr_eq(&x, &monitor)), "shared while the bytes are fetched");
        assert!(filmcraft_media::pending::take());
        assert!(job.source(items[0]).is_some_and(|x| !Arc::ptr_eq(&x, &monitor)), "its own copy once they are there");
    }

    /// The combined lookup hands back the very source the pool caches for the item, with the
    /// path of the file supplying its audio from that same lookup.
    #[test]
    fn source_and_audio_path_names_the_opened_sources_file() {
        let movie = crate::media_test_util::tmp_dir("source-and-audio-path").join("a.mp4");
        crate::media_test_util::make_movie(&movie, filmcraft_media::DemoScene::Aurora, 64, 36, 12);
        let (s, items, _) = crate::media_test_util::session_with(&[&movie]);
        let (src, audio) = s.source_and_audio_path(items[0]).expect("the imported file opens");
        assert!(Arc::ptr_eq(&src, &s.source(items[0]).unwrap()), "the pool's cached source, opened once");
        assert_eq!(audio, movie.to_string_lossy(), "its own file supplies the audio");
    }

    /// A background job reads its own copy of a file, so the monitors' source keeps its decoder
    /// and frames wherever the job reads. What cannot be copied is shared, as before.
    #[test]
    fn own_sources_read_their_own_copy_of_each_file() {
        use filmcraft_render::SourceProvider;
        let movie = crate::media_test_util::tmp_dir("own-sources").join("a.mp4");
        crate::media_test_util::make_movie(&movie, filmcraft_media::DemoScene::Aurora, 64, 36, 12);
        let (mut s, items, _) = crate::media_test_util::session_with(&[&movie]);
        let item = items[0];
        let monitor = s.media.source_for(&s.project, item, &*s.services).unwrap();
        let job = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources();
        let own = job.source(item).unwrap();
        assert!(!Arc::ptr_eq(&own, &monitor), "the job reads the monitors' source");
        assert!(Arc::ptr_eq(&own, &job.source(item).unwrap()), "one copy per job");
        let req = FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 };
        assert_eq!(own.video_frame(req).unwrap().to_rgba8(), monitor.video_frame(req).unwrap().to_rgba8());
        assert!(s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().source(item).is_some_and(|o| !Arc::ptr_eq(&o, &own)));

        // shared: without own sources, a provider that may read proxies, a host without a reader
        let shared = |p: PoolProvider| p.source(item).is_some_and(|x| Arc::ptr_eq(&x, &monitor));
        assert!(shared(s.media.full_res_provider(s.project.clone(), s.services.clone())));
        assert!(shared(s.media.provider(s.project.clone(), s.services.clone()).own_sources()));
        assert!(shared(s.media.full_res_provider(s.project.clone(), Arc::new(WholeFiles)).own_sources()));
        // a file the pool last saw offline renders as the monitors show it
        let damaged = OfflineStatus { reason: OfflineReason::Unreadable, path: movie.to_string_lossy().into_owned(), error: "damaged".to_string() };
        s.media.offline.write().unwrap().insert(item, Some(damaged));
        assert!(shared(s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources()));
        // and media that is not a file
        let r = s.execute("file.importDemoFootage", serde_json::json!({"scene": "Aurora"})).unwrap();
        let generator = ItemId(r["items"][0].as_u64().unwrap());
        let pooled = s.media.full_res_source(&s.project, generator, &*s.services).unwrap();
        let job = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources();
        assert!(job.source(generator).is_some_and(|x| Arc::ptr_eq(&x, &pooled)));
    }

    #[test]
    fn open_file_prefers_the_hosts_reader() {
        let wav = filmcraft_media::wav::write_wav16(&[0.0, 0.5, -0.5, 0.25], 2, 48_000);
        let s = MediaPool::default().open_file("a.wav", &ReaderOnly(wav.into())).unwrap();
        assert!(s.info().has_audio());
    }

    /// The desktop host reads media in place instead of loading every clip into memory.
    #[cfg(any(unix, windows))]
    #[test]
    fn fs_services_open_media_through_a_file_reader() {
        let dir = std::env::temp_dir().join(format!("filmcraft-pool-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        let wav = filmcraft_media::wav::write_wav16(&[0.0, 0.5, -0.5, 0.25], 2, 48_000);
        std::fs::write(&path, &wav).unwrap();
        let p = path.to_string_lossy().to_string();
        let r = crate::FsServices.reader(&p).expect("a reader").unwrap();
        assert_eq!(r.len(), wav.len() as u64);
        assert!(MediaPool::default().open_file(&p, &crate::FsServices).unwrap().info().has_audio());
        let missing = dir.join("missing.wav").to_string_lossy().to_string();
        assert!(matches!(MediaPool::default().open_file(&missing, &crate::FsServices), Err(MediaError::Offline(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file whose first frame decodes and whose later frames need a decoder FilmCraft lacks.
    struct PartlyDecodable(MediaInfo);
    impl MediaSource for PartlyDecodable {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            match req.time.0 {
                0 => Ok(Arc::new(VideoFrame::rgba8(2, 2, vec![7; 16]))),
                1 => Err(MediaError::Decode("damaged slice".into())),
                _ => Err(MediaError::Unsupported("H.264: field pictures".into())),
            }
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            Ok(AudioBuffer::silence(sample_rate, 3, frames))
        }
    }

    /// #626: frames the decoder does not support show the unreadable slate (not nothing) and the
    /// item says why; decodable frames, damaged ones and the sound are left alone.
    #[test]
    fn undecodable_frames_show_the_unreadable_slate() {
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        let pool = MediaPool::default();
        let item = ItemId(1);
        pool.insert_file(item, "/media/cam/a.mov", Arc::new(PartlyDecodable(info)));
        let src = pool.cached(item).unwrap();
        let at = |t| src.video_frame(FrameRequest { time: filmcraft_time::Tick(t), scale: 1.0 });
        assert_eq!(at(0).unwrap().to_rgba8(), vec![7; 16]);
        assert!(matches!(at(1), Err(MediaError::Decode(_))));
        assert!(pool.offline_status(item).is_none(), "nothing unsupported yet");
        let f = at(2).unwrap();
        assert_eq!((f.width, f.height), (16, 8));
        assert_eq!(f.to_rgba8(), filmcraft_render::offline::slate_rgba8(16, 8, "a.mov", OfflineReason::Unreadable));
        let st = pool.offline_status(item).unwrap();
        assert_eq!((st.reason, st.path.as_str(), st.error.as_str()), (OfflineReason::Unreadable, "/media/cam/a.mov", "H.264: field pictures"));
        assert_eq!(src.audio(0, 4, 48_000).unwrap().channels.len(), 3);
        // linking the item to another file forgets the reason
        pool.insert_file(item, "/media/cam/b.mov", src.clone());
        assert!(pool.offline_status(item).is_none());
    }

    /// An MXF of two 32-channel tracks: each track alone fits the audio buffer limit, both together do not.
    #[test]
    fn whole_file_audio_is_checked_as_one_buffer() {
        let mut info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        info.container = "MXF OP1a".into();
        let stream = filmcraft_media::AudioStreamInfo { sample_rate: 48_000, channels: 32, codec: String::new(), bits_per_sample: None };
        info.audio_streams = vec![stream.clone(), stream];
        struct Tracks(MediaInfo, std::sync::atomic::AtomicUsize);
        impl MediaSource for Tracks {
            fn info(&self) -> &MediaInfo {
                &self.0
            }
            fn video_frame(&self, _req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
                Err(MediaError::NoStream("video"))
            }
            fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
                self.audio_stream(0, start, frames, sample_rate)
            }
            fn audio_stream(&self, _stream: usize, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
                self.1.fetch_add(1, Ordering::Relaxed);
                filmcraft_media::validate_audio_buffer_shape(32, frames)?;
                Ok(AudioBuffer::silence(sample_rate, 32, frames))
            }
        }
        let src = Tracks(info, Default::default());
        let one_track_limit = filmcraft_media::MAX_AUDIO_BUFFER_BYTES / 4 / 32;
        assert!(read_file_audio(&src, 0, 0, 48_000).is_ok_and(|b| b.channels.len() == 64));
        let too_long = one_track_limit / 2 + 1;
        assert!(matches!(read_file_audio(&src, 0, too_long, 48_000), Err(MediaError::Decode(_))));
        assert_eq!(src.1.load(Ordering::Relaxed), 2, "the refused request read nothing");
    }

    /// A proxy of another aspect than its original is resampled to the original's; the original's proportions
    /// are the project's word, so an extreme one is refused, not allocated.
    #[test]
    fn a_proxy_resample_to_an_extreme_original_aspect_is_refused() {
        struct Small(MediaInfo);
        impl MediaSource for Small {
            fn info(&self) -> &MediaInfo {
                &self.0
            }
            fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
                Ok(Arc::new(VideoFrame::rgba8(4, 4, vec![9; 64])))
            }
            fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
                Ok(AudioBuffer::silence(sample_rate, 2, frames))
            }
        }
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        let mut full = info.clone();
        let v = full.video.as_mut().unwrap();
        (v.width, v.height) = (1, u32::MAX / 2);
        let src = ProxySource { proxy: Arc::new(Small(info)), info: full, audio_from: None };
        let err = src.video_frame(FrameRequest { time: filmcraft_time::Tick(0), scale: 1.0 }).unwrap_err();
        assert!(matches!(err, MediaError::Decode(m) if m.contains("proxy")));
    }

    /// A source whose video decodes (`OK`) or fails as its mode says, switchable at run time.
    struct Flaky(MediaInfo, std::sync::atomic::AtomicU8);
    const OK: u8 = 0;
    const DAMAGED: u8 = 1;
    const IO: u8 = 2;
    const LOADING: u8 = 3;
    const CANCELLED: u8 = 4;
    const NO_VIDEO: u8 = 5;
    impl Flaky {
        fn set(&self, mode: u8) {
            self.1.store(mode, Ordering::Relaxed);
        }
    }
    impl MediaSource for Flaky {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            Err(match self.1.load(Ordering::Relaxed) {
                OK => return Ok(Arc::new(VideoFrame::rgba8(2, 2, vec![7; 16]))),
                DAMAGED => MediaError::Decode("damaged slice".into()),
                IO => MediaError::Io("short read".into()),
                LOADING => {
                    // as the web build's WebCodecs / Blob sources do
                    filmcraft_media::pending::mark();
                    MediaError::Decode("still decoding".into())
                }
                CANCELLED => MediaError::Cancelled,
                _ => MediaError::NoStream("video"),
            })
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
            Ok(AudioBuffer::silence(sample_rate, 1, frames))
        }
    }

    fn flaky() -> (MediaPool, ItemId, Arc<Flaky>) {
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        (MediaPool::default(), ItemId(1), Arc::new(Flaky(info, Default::default())))
    }

    fn frame(src: &SharedSource) -> filmcraft_media::Result<Arc<VideoFrame>> {
        src.video_frame(FrameRequest { time: filmcraft_time::Tick(0), scale: 1.0 })
    }

    fn is_slate(r: &filmcraft_media::Result<Arc<VideoFrame>>, name: &str) -> bool {
        r.as_ref().is_ok_and(|f| f.to_rgba8() == filmcraft_render::offline::slate_rgba8(16, 8, name, OfflineReason::Unreadable))
    }

    /// #626 follow-up to #762: a damaged file (frames failing again and again) shows the
    /// unreadable slate in the monitors; one failure does not, and a decoded frame clears it.
    #[test]
    fn monitors_show_the_slate_for_persistently_failing_frames_only() {
        let (pool, item, src) = flaky();
        let name = src.info().name.clone();
        let mon = pool.monitor_source(item, src.clone());
        for mode in [DAMAGED, IO] {
            src.set(mode);
            for _ in 1..DAMAGED_AFTER {
                assert!(frame(&mon).is_err(), "a transient failure stays as it was");
            }
            assert!(is_slate(&frame(&mon), &name), "persistent failure shows the slate");
            assert!(is_slate(&frame(&mon), &name));
            // recovery clears it, and one failure after that is transient again
            src.set(OK);
            assert_eq!(frame(&mon).unwrap().to_rgba8(), vec![7; 16]);
            src.set(DAMAGED);
            assert!(frame(&mon).is_err());
            src.set(OK);
            assert!(frame(&mon).is_ok());
        }
        // cancellation and absent video never become the slate
        for mode in [CANCELLED, NO_VIDEO] {
            src.set(mode);
            for _ in 0..DAMAGED_AFTER * 2 {
                assert!(frame(&mon).is_err());
            }
        }
    }

    /// Replacing the source invalidates damage recorded for the old one: relinking a damaged file
    /// to a readable file must not keep bypassing it to the proxy.
    #[test]
    fn replacing_a_source_invalidates_its_damage_record() {
        let (pool, item, src) = flaky();
        let mon = pool.monitor_source(item, src.clone());
        src.set(DAMAGED);
        for _ in 0..DAMAGED_AFTER {
            let _ = frame(&mon);
        }
        assert!(pool.damaged(item));
        pool.insert(item, src.clone());
        assert!(!pool.damaged(item), "the old generation's failures no longer mark the item damaged");
    }

    /// Optional reads (a deinterlacer's neighbouring frames) handle their failure themselves: they
    /// neither count towards damage, nor reset the count, nor become the slate.
    #[test]
    fn optional_reads_do_not_count_as_damage() {
        let (pool, item, src) = flaky();
        let name = src.info().name.clone();
        let mon = pool.monitor_source(item, src.clone());
        let optional = || {
            filmcraft_media::optional::read(|| {
                let a = frame(&mon);
                let b = mon.video_frame_unturned(FrameRequest { time: filmcraft_time::Tick(0), scale: 1.0 }).map(|(f, _)| f);
                (a, b)
            })
        };
        src.set(DAMAGED);
        // two failures shown, optional ones in between: the third shown failure is still only the third
        assert!(frame(&mon).is_err());
        for _ in 0..DAMAGED_AFTER * 2 {
            let (a, b) = optional();
            assert!(matches!(a, Err(MediaError::Decode(_))) && matches!(b, Err(MediaError::Decode(_))), "an optional read gets the error, not the slate");
        }
        assert!(frame(&mon).is_err());
        assert!(is_slate(&frame(&mon), &name), "only the shown frames counted");
        // and a successful optional read does not clear the count
        src.set(OK);
        let (a, b) = optional();
        assert!(a.is_ok() && b.is_ok());
        src.set(DAMAGED);
        assert!(is_slate(&frame(&mon), &name), "the optional success did not reset the count");
    }

    /// A neighbour the decoder doesn't support is an error for the deinterlacer to go without, not a
    /// slate to use as a reference frame, and it leaves no record on the item.
    #[test]
    fn an_unsupported_optional_read_records_nothing() {
        let info = GeneratorSource::new(filmcraft_media::Generator::ColorMatte { color: [0.0; 4] }, 16, 8, Default::default(), filmcraft_time::Tick(100))
            .info()
            .clone();
        let pool = MediaPool::default();
        let item = ItemId(1);
        pool.insert_file(item, "/media/cam/a.mov", Arc::new(PartlyDecodable(info)));
        let src = pool.cached(item).unwrap();
        let at = |t| FrameRequest { time: filmcraft_time::Tick(t), scale: 1.0 };
        let (a, b) = filmcraft_media::optional::read(|| (src.video_frame(at(2)), src.video_frame_unturned(at(2)).map(|(f, _)| f)));
        assert!(matches!(a, Err(MediaError::Unsupported(_))) && matches!(b, Err(MediaError::Unsupported(_))));
        assert!(pool.offline_status(item).is_none(), "nothing recorded");
        // the same frame, shown, is the slate and does record
        assert!(src.video_frame(at(2)).is_ok());
        assert!(pool.offline_status(item).is_some());
    }

    /// Pictures still on their way (the web build's pending reads) never count as damage.
    #[test]
    fn still_decoding_frames_never_show_the_slate() {
        let (pool, item, src) = flaky();
        let mon = pool.monitor_source(item, src.clone());
        src.set(LOADING);
        for _ in 0..DAMAGED_AFTER * 4 {
            assert!(frame(&mon).is_err());
            assert!(filmcraft_media::pending::take());
        }
        // and they do not interrupt a run of real failures either way: a following damaged frame
        // is still only the first
        src.set(DAMAGED);
        assert!(frame(&mon).is_err());
    }

    /// Exports read the pool's own sources: a damaged file never burns the slate into them,
    /// however often the monitors have shown it.
    #[test]
    fn export_sources_never_show_the_damaged_slate() {
        let (pool, item, src) = flaky();
        let name = src.info().name.clone();
        pool.insert(item, src.clone());
        let mon = pool.monitor_source(item, pool.cached(item).unwrap());
        src.set(DAMAGED);
        for _ in 0..DAMAGED_AFTER {
            let _ = frame(&mon);
        }
        assert!(is_slate(&frame(&mon), &name));
        let export = pool.cached(item).unwrap();
        for _ in 0..DAMAGED_AFTER * 2 {
            assert!(matches!(frame(&export), Err(MediaError::Decode(_))));
        }
    }

    /// #626 end to end: an H.264 profile FilmCraft does not decode yet (4:4:4) imports and shows
    /// the unreadable slate with the decoder's reason, instead of a black picture.
    #[test]
    fn ffmpeg_unsupported_h264_profile_shows_the_unreadable_slate() {
        let Some(ffmpeg) = filmcraft_testkit::oracle::ffmpeg_or_skip("media_pool") else { return };
        let path = filmcraft_testkit::fixtures_dir("engine/media_pool").join("h264_444_64x32.mp4");
        let Some(path) = filmcraft_testkit::fixtures::generate(&path, |tmp| {
            std::process::Command::new(&ffmpeg)
                .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=64x32:rate=24:duration=0.5"])
                .args(["-c:v", "libx264", "-preset", "fast", "-pix_fmt", "yuv444p"])
                .arg(tmp)
                .status()
                .is_ok_and(|s| s.success())
        }) else {
            return;
        };
        let mut s = crate::Session::default();
        let r = s.execute("file.import", serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        let item = ItemId(r["items"][0].as_u64().unwrap());
        let src = s.media.source_for(&s.project, item, &*s.services).unwrap();
        let f = src.video_frame(FrameRequest { time: filmcraft_time::Tick::ZERO, scale: 1.0 }).unwrap();
        assert_eq!(f.to_rgba8(), filmcraft_render::offline::slate_rgba8(64, 32, "h264_444_64x32.mp4", OfflineReason::Unreadable));
        let st = s.media.offline_status(item).unwrap();
        assert_eq!(st.reason, OfflineReason::Unreadable);
        assert!(st.error.contains("H.264") && st.error.contains("chroma_format_idc 3"), "{}", st.error);
    }

    /// `deferring` leaves the deferral state set before it as it found it when its own work deferred
    /// nothing, the bytes available and the chunk requested included; a deferral of its own replaces it.
    #[test]
    fn deferring_puts_back_an_earlier_deferral_whole() {
        use filmcraft_media::pending;
        let _ = pending::take();
        let _ = pending::would_block_with_request(5, 7);
        let (_, deferred) = deferring(|| ());
        assert!(!deferred);
        assert!(pending::is_set());
        assert_eq!((pending::available_bytes(), pending::requested_chunk()), (Some(5), Some(7)), "the earlier deferral, whole");

        let (_, deferred) = deferring(|| pending::would_block_with(9));
        assert!(deferred);
        assert_eq!((pending::available_bytes(), pending::requested_chunk()), (Some(9), None), "its own deferral replaces it");
        let _ = pending::take();
    }
}
