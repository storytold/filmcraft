//! The media pool: one shared [`MediaSource`] per project item, created lazily from its
//! [`MediaRef`], plus the registry of container/codec openers.
//!
//! - Sources are cached per item **and per reference** (the file path, the offline flag), so a
//!   relink, Make Offline or their undo picks up the right file on the next frame.
//! - Each item has a generation that every change of its source from outside an open advances.
//!   The frames the views cache of an item are keyed on it ([`MediaPool::picture_key`]), so none
//!   decoded from a source the pool let go of stands in for the frames of the one it reads now.
//! - A file is opened outside the pool's lock and cached only if the item's generation is still
//!   the one read before the open, so an open that began before the watcher read a replaced file
//!   ([`crate::media_watch`]) never caches the old file, or why it failed, over the new one.
//! - Media that can't be opened (missing, unreadable) or was made offline renders the offline
//!   slate ([`filmcraft_render::offline`]) instead of failing; the reason is kept for the UI. So
//!   do the frames of a file that opens but whose picture FilmCraft cannot decode (a codec or
//!   profile without a decoder).
//! - With proxies enabled ([`MediaPool::set_use_proxies`]) items with an attached proxy are read
//!   from it, unless it is missing, unreadable or stale ([`MediaPool::proxy_is_stale`]). Proxy
//!   frames are smaller; the source still reports the full-resolution size, and the compositor
//!   derives its pixel scale from the frame it gets, so effects and Motion render the same picture
//!   at lower resolution. Export asks for [`MediaPool::full_res_provider`]. Staleness is decided
//!   on the pool's look at the original, which a command's record replaces only once its edit is
//!   made ([`crate::Session::saw_records`]).
//! - Background jobs (exports, Render Previews, proxies) read their own copy of each file
//!   ([`MediaPool::own_source`], [`PoolProvider::own_sources`], `MediaPool::open_copy`): with the
//!   monitors' source they would take turns on one decoder, seeking it back and forth between
//!   their frames.
//! - Paths that came from a document (the project file, a template, an interchange file) are
//!   opened through [`crate::doc_path`] ([`MediaPool::follow`]); a refused one renders as missing.

use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::raw::RawSettings;
use filmcraft_media::sequence::ImageSequenceRate;
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, Opener, SharedReader, SharedSource};
use filmcraft_project::{FileStamp, ItemId, MediaClip, MediaIdentity, MediaRef, Project, ProxyOrigin};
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
    source: SharedSource,
    reopened_for: Option<RawSettings>,
}

/// An item's original file as the pool looked at it once ([`MediaPool::proxy_is_stale`]). A
/// decision reads one look from start to end, so it never weighs one file's stamp against
/// another's identity.
struct Look {
    /// The path the item names, and the file it follows to.
    path: String,
    file: String,
    /// `file` in the one spelling a record keeps ([`crate::doc_path::spelled_out`]).
    spelled: String,
    stamp: Option<FileStamp>,
    /// The file's identity, read only when its stamp can't tell (reading it costs two MiB of the
    /// file, a stamp only a look at its directory entry), then kept with this look.
    identity: OnceLock<Option<MediaIdentity>>,
}

impl Look {
    /// `file` (what `path` follows to) as it is now.
    fn take(path: &str, file: String) -> Self {
        Self { path: path.to_string(), spelled: crate::doc_path::spelled_out(&file), stamp: crate::media_watch::stamp(&file), file, identity: OnceLock::new() }
    }

    /// The original of the item naming it `path` as a record (`made`) just described it. None
    /// for a record of a file it couldn't read, which says nothing of what the file is.
    fn recorded(path: &str, made: &ProxyOrigin) -> Option<Self> {
        let identity = made.identity?;
        Some(Self { path: path.to_string(), file: made.file.clone(), spelled: made.file.clone(), stamp: made.stamp, identity: OnceLock::from(Some(identity)) })
    }

    /// The file's identity; None when it can't be read. Bytes the host is still fetching (the
    /// browser) aren't known yet rather than unreadable: they are read again on the next check.
    fn identity(&self, services: &dyn Services) -> Option<MediaIdentity> {
        if let Some(known) = self.identity.get() {
            return *known;
        }
        match crate::relink::identity_of(services, &self.file) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
            read => *self.identity.get_or_init(|| read.ok()),
        }
    }

    /// Whether the file looked at is still the original `made` describes. The same stamp (size
    /// and modification time) is the same bytes, as far as anything short of reading them all
    /// can tell, at the same path or another (a moved project, a copy that kept its time), and
    /// nothing is read. The same file with another stamp was written over, even at the same size
    /// with the same first and last MiB, which is all its identity reads; it is the same file
    /// however its path is spelled. Another file with another stamp is compared by identity,
    /// since a copy needn't keep its modification time (`cp` without `-p` gives it a new one, and
    /// FAT and exFAT drives store times far more coarsely); its two MiB are read once per look.
    fn is(&self, made: &ProxyOrigin, services: &dyn Services) -> bool {
        let same_file = || self.spelled == crate::doc_path::spelled_out(&made.file);
        match (self.stamp, made.stamp) {
            (Some(now), Some(then)) if now == then => true,
            (Some(_), Some(_)) if same_file() => false,
            _ => match (self.identity(services), made.identity) {
                (Some(now), Some(then)) => now == then,
                // made while its original couldn't be read: only the file ties the proxy to it
                (Some(_), None) => same_file(),
                // the original can't be read now, or not yet: the proxy stands in for it, as for
                // a missing file
                (None, _) => true,
            },
        }
    }

    /// What a proxy made from the file as this look saw it is made from.
    fn origin(&self, services: &dyn Services) -> ProxyOrigin {
        ProxyOrigin { file: self.spelled.clone(), stamp: self.stamp, identity: self.identity(services) }
    }
}

/// A file as the host gives it to read: a random-access reader over the open file, or its bytes
/// read whole (a host without readers).
enum Input {
    Reader(SharedReader),
    Bytes(Arc<[u8]>),
}

impl Input {
    fn open(file: &str, services: &dyn Services) -> Result<Self, MediaError> {
        match services.reader(file) {
            Some(r) => r.map(Self::Reader).map_err(io_error),
            None => services.read_file(file).map(|b| Self::Bytes(b.into())).map_err(io_error),
        }
    }

    /// What these bytes are, read through this input and nothing else: their stamp from the file
    /// held open (not a look at its path, which may name another file by now) and their identity.
    /// `file` is the file they were opened as.
    fn origin(&self, file: &str) -> Result<ProxyOrigin, MediaError> {
        let (stamp, identity) = match self {
            Self::Reader(r) => (r.modified().map(|t| FileStamp::new(r.len(), t)), crate::relink::identity_of_reader(&**r).map_err(io_error)?),
            Self::Bytes(b) => (None, crate::relink::identity_of_bytes(b)),
        };
        Ok(ProxyOrigin { file: crate::doc_path::spelled_out(file), stamp, identity: Some(identity) })
    }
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
    /// Another request for an item, run between a staleness decision taking its look and reading
    /// it ([`MediaPool::made_from`]).
    pub(crate) static BETWEEN_LOOK_AND_RULE: SeamCode = SeamCode::new(None);
    /// A change of the file a job's copy is about to open, run between the job following the
    /// item's path and opening what it names ([`MediaPool::open_copy`]).
    pub(crate) static BEFORE_COPY_OPENS: SeamCode = SeamCode::new(None);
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
enum OfflineChange {
    Keep,
    Clear,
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
    sources: RwLock<Sources>,
    proxies: RwLock<HashMap<ItemId, (String, SharedSource, String)>>,
    offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>,
    use_proxies: AtomicBool,
    /// Per item: video frames that failed in a row in the monitors (see [`Self::monitor_source`]).
    failures: Arc<Mutex<HashMap<ItemId, u32>>>,
    /// Openers tried before the built-in ones (MP4/MOV + codecs register here).
    pub openers: RwLock<Vec<Opener>>,
    /// Media and proxy paths that came from a document, with that document's path (see
    /// [`Self::follow`]).
    stored: RwLock<HashMap<String, Option<PathBuf>>>,
    /// Per item, its original file as last looked at. Kept here, outside the project, because it
    /// is what the file is, not an edit: an undo can't bring back a file written over since, and a
    /// project opened again gets a new pool, which looks again.
    looks: RwLock<HashMap<ItemId, Arc<Look>>>,
    picture_content: Mutex<PictureContent>,
}

impl Default for MediaPool {
    /// A pool with the built-in container/codec openers registered.
    fn default() -> Self {
        Self {
            sources: RwLock::default(),
            proxies: RwLock::new(HashMap::new()),
            offline: Arc::new(RwLock::new(HashMap::new())),
            use_proxies: AtomicBool::new(false),
            failures: Arc::default(),
            openers: RwLock::new(filmcraft_codecs::openers()),
            stored: RwLock::default(),
            looks: RwLock::default(),
            picture_content: Mutex::default(),
        }
    }
}

/// Largest file [`MediaPool::probe_file`] reads whole when no streaming reader takes it (WAV,
/// MP3 and other byte-opened formats, or an unsupported container).
pub const PROBE_WHOLE_FILE_MAX: u64 = 64 * 1024 * 1024;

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
/// media made offline, which shows its slate, and for camera raw footage, whose proxy has the
/// Source Settings of the day it was made baked in.
fn proxy_in_use(m: &MediaClip, on: bool) -> Option<&str> {
    match &m.proxy {
        Some(MediaRef::File { path }) if on && !m.offline && !filmcraft_media::still::dng::is_camera_raw(&m.info) => Some(path),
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
    Ok(Arc::new(filmcraft_media::sequence::ImageSequenceSource::with_rate(name, frames, rate, loader)?))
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
        self.replace(item, Some(CachedSource { key, source: src, reopened_for: None }), OfflineChange::Keep);
    }

    /// Cache a source opened from `path` for an item.
    pub fn insert_file(&self, item: ItemId, path: &str, src: SharedSource) {
        self.cache_file(item, path, src, None);
    }

    /// Cache a freshly replaced file, so resolving its RAW settings can reuse this open.
    pub(crate) fn insert_reopened_file(&self, item: ItemId, path: &str, src: SharedSource, raw: Option<RawSettings>) {
        self.cache_file(item, path, src, raw);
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
    ///   is not read ([`Self::proxy_is_stale`]), so it is left out, and its going stale moves the
    ///   key even when no source changes (an undo that brings back a record the file no longer
    ///   matches). `services` reads the original when the staleness needs it.
    pub fn picture_key(&self, p: &Arc<Project>, item: ItemId, services: &dyn Services) -> Option<u64> {
        let (owner, m, _) = p.resolve_media(item)?;
        let mut h = DefaultHasher::new();
        owner.hash(&mut h);
        self.sources.read().unwrap_or_else(PoisonError::into_inner).generation(owner).hash(&mut h);
        self.content_hash(p, owner, m).hash(&mut h);
        proxy_in_use(m, self.use_proxies()).filter(|_| !self.proxy_is_stale(owner, m, services)).hash(&mut h);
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
        // a source opened on the file anew (refreshed, relinked): the file is looked at again too
        self.looks.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
        let source = self.unsupported_as_slate(item, path, src);
        self.replace(item, Some(CachedSource { key: format!("file:{path}"), source, reopened_for }), OfflineChange::Clear);
    }

    /// Change what the pool holds for `item` from outside an open: its cached source (`None`
    /// drops it) and its offline record, as one step that advances the item's generation, so an
    /// open of the item that began before this is not cached over it ([`Self::commit`]). Every
    /// such change goes through here.
    fn replace(&self, item: ItemId, entry: Option<CachedSource>, offline: OfflineChange) {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        sources.advance(item);
        self.store(&mut sources, item, entry, offline);
    }

    /// Cache `entry`, which [`Self::resolve`] opened for `item` outside the lock, and change the
    /// item's offline record, unless the item changed since its generation was `seen`: the open
    /// may then have read a file that is no longer there. Returns whether it was cached. It keeps
    /// the generation, or an item would be decoded twice when first shown: the open reads the file
    /// its clip names, whose content the picture key holds, and replaces at most a source opened
    /// for another state of the clip.
    fn commit(&self, item: ItemId, seen: u64, entry: CachedSource, offline: OfflineChange) -> bool {
        let mut sources = self.sources.write().unwrap_or_else(PoisonError::into_inner);
        if sources.generation(item) != seen {
            return false;
        }
        self.store(&mut sources, item, Some(entry), offline);
        true
    }

    /// Put `entry` in `item`'s place and change its offline record while the caller holds the
    /// sources write lock, so no open checks the generation between the two.
    fn store(&self, sources: &mut Sources, item: ItemId, entry: Option<CachedSource>, offline: OfflineChange) {
        match offline {
            OfflineChange::Keep => {}
            OfflineChange::Clear => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
            }
            OfflineChange::Set(status) => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).insert(item, status);
            }
        }
        match entry {
            Some(entry) => sources.cached.insert(item, entry),
            None => sources.cached.remove(&item),
        };
    }

    /// `src` (opened from `path` for `item`) showing the unreadable slate for the frames it
    /// cannot decode.
    fn unsupported_as_slate(&self, item: ItemId, path: &str, src: SharedSource) -> SharedSource {
        Arc::new(UnsupportedAsSlate::new(src, item, path, self.offline.clone()))
    }

    pub fn remove(&self, item: ItemId) {
        self.replace(item, None, OfflineChange::Clear);
        self.proxies.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
        self.looks.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
    }

    /// Whether the proxy `m` (`item`'s media) has attached was made from another file than the one
    /// the item reads now, or from that file before it was written over: its pictures are not the
    /// ones export renders, so the original is read in its place. A proxy attached by an older
    /// build records nothing and is never stale.
    ///
    /// The record ([`MediaClip::proxy_made_from`]) is part of the project, so it follows undo and
    /// is saved; what the file is now is this pool's look at it, which neither does.
    pub fn proxy_is_stale(&self, item: ItemId, m: &MediaClip, services: &dyn Services) -> bool {
        self.stale(item, m, services, false)
    }

    /// [`Self::proxy_is_stale`] against the file as it is now, for a decision that records what
    /// the proxy is made from (Reconnect Full Resolution Media): the pool's last look may be from
    /// before the file was written over.
    pub(crate) fn proxy_is_stale_now(&self, item: ItemId, m: &MediaClip, services: &dyn Services) -> bool {
        self.stale(item, m, services, true)
    }

    fn stale(&self, item: ItemId, m: &MediaClip, services: &dyn Services, afresh: bool) -> bool {
        match (&m.proxy, &m.proxy_made_from) {
            (Some(_), Some(made)) => !self.made_from(item, m, made, services, afresh),
            _ => false,
        }
    }

    /// Whether `item`'s original (`m`'s file) is still the one `made` describes ([`Look::is`]), as
    /// last looked at or, `afresh`, as it is now. The decision reads that one look, whatever
    /// another request for the item looks at meanwhile (a render of the project before a relink).
    /// A look taken afresh stays the decision's own: it becomes the pool's only with the record a
    /// command makes from it, once that command's edit succeeded ([`Self::saw`]).
    pub(crate) fn made_from(&self, item: ItemId, m: &MediaClip, made: &ProxyOrigin, services: &dyn Services, afresh: bool) -> bool {
        let MediaRef::File { path } = &m.media else { return true };
        let look = if afresh { self.look_now(path) } else { self.look(item, path) };
        let Some(look) = look else { return true };
        #[cfg(test)]
        run_seam(&BETWEEN_LOOK_AND_RULE);
        look.is(made, services)
    }

    /// What a proxy attached to an item whose path is `path` is made from: its original as it is
    /// now. A file that can't be read leaves its stamp and identity out; a path the pool doesn't
    /// follow stands for the file. The look is not kept: the attach makes its record the pool's
    /// look once it succeeded ([`Self::saw`]).
    pub fn proxy_origin(&self, path: &str, services: &dyn Services) -> ProxyOrigin {
        match self.look_now(path) {
            Some(look) => look.origin(services),
            None => ProxyOrigin { file: crate::doc_path::spelled_out(path), stamp: None, identity: None },
        }
    }

    /// Take the record of what `item`'s proxy is made from (`made`, its original at `path`), which
    /// an edit just made, as the pool's look at that original: it is the latest look at it. A
    /// record of a file it couldn't read says nothing of what the file is, so the file is looked
    /// at afresh on next use instead. Only [`crate::Session::saw_records`] calls it, right after
    /// the edit that made the record.
    pub(crate) fn saw(&self, item: ItemId, path: &str, made: &ProxyOrigin) {
        let mut looks = self.looks.write().unwrap_or_else(PoisonError::into_inner);
        match Look::recorded(path, made) {
            Some(look) => looks.insert(item, Arc::new(look)),
            None => looks.remove(&item),
        };
    }

    /// Whether the pool looked at the file of an item named `path` and saw another stamp than
    /// `now`: the file changed since, whether or not the media watcher saw it before.
    pub(crate) fn saw_other_than(&self, path: &str, now: FileStamp) -> bool {
        self.looks.read().unwrap_or_else(PoisonError::into_inner).values().any(|l| l.path == path && l.stamp.is_some_and(|then| then != now))
    }

    /// `item`'s original at `path` as last looked at. It is looked at once, then again only once
    /// the pool lets go of the item (the watcher saw the file change, a relink), a command records
    /// what it is made from ([`Self::saw`]), or the item names another path. None for a path the
    /// pool doesn't follow.
    fn look(&self, item: ItemId, path: &str) -> Option<Arc<Look>> {
        if let Some(l) = self.looks.read().unwrap_or_else(PoisonError::into_inner).get(&item)
            && l.path == path
        {
            return Some(l.clone());
        }
        let look = self.look_now(path)?;
        self.looks.write().unwrap_or_else(PoisonError::into_inner).insert(item, look.clone());
        Some(look)
    }

    /// The original at `path` looked at now.
    fn look_now(&self, path: &str) -> Option<Arc<Look>> {
        Some(Arc::new(Look::take(path, self.follow(path).ok()?)))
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
        self.proxies.write().unwrap_or_else(PoisonError::into_inner).clear();
        self.looks.write().unwrap_or_else(PoisonError::into_inner).clear();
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

    /// `src` (item `item`) as the monitors show it: once [`DAMAGED_AFTER`] of its video frames in a
    /// row fail to decode or read (a damaged file), its failing frames show the unreadable slate
    /// instead of nothing, until a frame decodes again (#626, follow-up to #762). Only for preview:
    /// exports and other renders use the pool's sources directly, so they never contain the slate.
    pub fn monitor_source(&self, item: ItemId, src: SharedSource) -> SharedSource {
        Arc::new(DamagedAsSlate {
            slate: SlateSource::new(src.info().clone(), &src.info().name, OfflineReason::Unreadable),
            inner: src,
            item,
            failures: self.failures.clone(),
        })
    }

    /// Why an item last rendered offline (None = online or not opened yet).
    pub fn offline_status(&self, item: ItemId) -> Option<OfflineStatus> {
        self.offline.read().unwrap_or_else(PoisonError::into_inner).get(&item).cloned()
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

    /// Open `input`, the file `path` as the host gives it.
    fn open_input(&self, path: &str, input: Input) -> Result<SharedSource, MediaError> {
        match input {
            Input::Reader(r) => {
                let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
                filmcraft_media::reader::open_reader(&file_name(path), r, &filmcraft_codecs::reader_openers(), &openers)
            }
            Input::Bytes(bytes) => self.open_bytes(&file_name(path), bytes),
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
        self.resolve(p, item, services, self.use_proxies())
    }

    /// The path whose bytes supply audio for the resolved source, including proxy audio or the
    /// original audio used when a proxy has fewer streams. This is for stable resume identities.
    pub fn audio_source_path(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<String> {
        let (root, media, _) = p.resolve_media(item)?;
        if self.use_proxies()
            && !media.offline
            && !filmcraft_media::still::dng::is_camera_raw(&media.info)
            && let Some(MediaRef::File { path }) = &media.proxy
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

    /// Resolve the full-resolution source for an item (never a proxy).
    pub fn full_res_source(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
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

    fn resolve(&self, p: &Project, item: ItemId, services: &dyn Services, proxies: bool) -> Option<SharedSource> {
        let (item, m, _) = p.resolve_media(item)?;
        let it = p.item(item)?;
        if let Some(path) = proxy_in_use(m, proxies)
            && let Some(s) = self.proxy_source(item, path, m, services)
        {
            return Some(s);
        }
        let key = media_key(m);
        // An open that lost to a change of the item is dropped, and the item resolved again from
        // what is cached now. An open's own commit keeps the generation, so opens of the item that
        // overlap each other are all cached in turn, and this ends once the changes stop.
        loop {
            let (seen, reopened_file) = {
                let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);
                let reopened_file = match sources.cached.get(&item) {
                    Some(cached) if cached.key.is_empty() || cached.key == key => return Some(cached.source.clone()),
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
                    // The watcher stops looking at the file of media made offline, so its file may
                    // change unseen. The slate advances the item's generation: what is opened for it
                    // once it is back online is keyed apart from the pictures of before. It reads no
                    // file, so no change of the item since can make it stale.
                    self.replace(item, Some(CachedSource { key, source: slate.clone(), reopened_for: None }), OfflineChange::Set(made_offline));
                    return Some(slate);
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
                    Ok(s) => (self.unsupported_as_slate(item, path, with_item_raw_settings(s, m, path)), OfflineChange::Clear),
                    Err(_) if filmcraft_media::pending::is_set() => {
                        // the host is still fetching the file's bytes: show the slate for now, retry later
                        return Some(Arc::new(SlateSource::new(m.info.clone(), &file_name(path), OfflineReason::Missing)));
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
            if self.commit(item, seen, CachedSource { key: key.clone(), source: src.clone(), reopened_for: None }, offline) {
                return Some(src);
            }
        }
    }

    /// Open `file`, the file of media `m` (named `name`), as the pool reads it.
    fn open_media_file(&self, m: &MediaClip, file: &str, name: &str, services: &dyn Services) -> Result<SharedSource, MediaError> {
        if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
            // The stored native rate is the effective playback rate chosen at import.
            // A sequence reference without a video description still uses embedded timing.
            let rate = m.info.video.as_ref().map_or(ImageSequenceRate::MetadataOr(Default::default()), |video| ImageSequenceRate::Override(video.frame_rate));
            open_image_sequence_with_rate(file, services, rate, name)
        } else {
            self.open_file(file, services)
        }
    }

    /// [`Self::open_media_file`], and what the opened source reads ([`Input::origin`]). An image
    /// sequence reads each frame's file as it is shown, so what it reads is a look at its first
    /// frame now.
    fn open_recorded(&self, m: &MediaClip, file: &str, name: &str, services: &dyn Services) -> Result<(SharedSource, ProxyOrigin), MediaError> {
        if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
            let origin = Look::take(file, file.to_string()).origin(services);
            return Ok((self.open_media_file(m, file, name, services)?, origin));
        }
        let input = Input::open(file, services)?;
        let origin = input.origin(file)?;
        Ok((self.open_input(file, input)?, origin))
    }

    /// A copy of `item`'s file for a job that makes a file from it (a proxy, a transcode), and
    /// what the copy reads: the stamp and identity of the very file it opened, read through the
    /// copy's own reader ([`Input::origin`]). A file put at the path before or after the open is
    /// not the one recorded, so a look when the job ends ([`Self::made_from`]) tells it apart.
    /// Unlike [`Self::own_source`] it never stands in the pool's source: that one may have been
    /// opened before the file was written over, and the pool doesn't keep which bytes it reads. So
    /// a file that won't open as it is now is an error, and a format without a streaming reader is
    /// read whole, as the pool reads it. Nothing the pool keeps changes: a job's copy changes what
    /// the monitors read only through the proxy it attaches.
    pub(crate) fn open_copy(&self, p: &Project, item: ItemId, services: &dyn Services) -> Result<(SharedSource, ProxyOrigin), MediaError> {
        let not_file = || MediaError::Unsupported(format!("item {} is not file media", item.0));
        let (item, m, _) = p.resolve_media(item).ok_or_else(not_file)?;
        let MediaRef::File { path } = &m.media else { return Err(not_file()) };
        if m.offline {
            return Err(MediaError::Offline(format!("{path}: made offline")));
        }
        let file = self.follow_media(path)?;
        #[cfg(test)]
        run_seam(&BEFORE_COPY_OPENS);
        let name = p.item(item).map_or_else(|| file_name(path), |it| it.name.clone());
        let (src, origin) = self.open_recorded(m, &file, &name, services)?;
        Ok((self.unsupported_as_slate(item, path, with_item_raw_settings(src, m, path)), origin))
    }

    /// A copy of `item`'s file for a background job: the file opened again through the host's
    /// reader, with decoders and decoded frames of its own, closed when the job drops it. None
    /// when the item shares the pool's source instead: not a file (a generator), made offline, an
    /// image sequence, a host without a reader (the browser), a format that would be read whole,
    /// or a file that does not open or that the pool last saw offline (the pool's source renders
    /// the slate and says why, so the job shows what the monitors show).
    pub fn own_source(&self, p: &Project, item: ItemId, services: &dyn Services) -> Option<SharedSource> {
        let (item, m, _) = p.resolve_media(item)?;
        let MediaRef::File { path } = &m.media else { return None };
        if m.offline || m.info.kind == filmcraft_media::MediaKind::ImageSequence || self.offline_status(item).is_some() {
            return None;
        }
        let file = self.follow_media(path).ok()?;
        let reader = services.reader(&file)?.ok()?;
        let openers = self.openers.read().unwrap_or_else(PoisonError::into_inner).clone();
        let src = filmcraft_media::reader::open_reader_within(&file_name(&file), reader, &filmcraft_codecs::reader_openers(), &openers, 0).ok()?;
        Some(self.unsupported_as_slate(item, path, with_item_raw_settings(src, m, path)))
    }

    fn proxy_source(&self, item: ItemId, path: &str, m: &MediaClip, services: &dyn Services) -> Option<SharedSource> {
        if self.proxy_is_stale(item, m, services) {
            // made from another file than the item reads now: the original is read, as for a
            // missing proxy, and the stale proxy's decoder is let go
            self.proxies.write().unwrap_or_else(PoisonError::into_inner).remove(&item);
            return None;
        }
        let key = format!("proxy:{path}");
        if let Some((k, s, _)) = self.proxies.read().unwrap_or_else(PoisonError::into_inner).get(&item)
            && *k == key
        {
            return Some(s.clone());
        }
        match self.follow_media(path).and_then(|file| self.open_file(&file, services)) {
            Ok(s) => {
                // a proxy with fewer audio streams than the original (say one track of an OBS
                // recording's seven) still stands in for the picture; the audio comes from the
                // original, so every clip keeps the stream it plays
                let audio_from = if s.info().audio_streams.len() < m.info.audio_streams.len() {
                    log::warn!("proxy has fewer audio streams than the original: {path}; audio from full-resolution media");
                    match &m.media {
                        MediaRef::File { path: original } if !m.offline => self.follow_media(original).and_then(|file| self.open_file(&file, services)).ok(),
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
                // a missing proxy falls back to the full-resolution media
                log::warn!("proxy offline: {path}: {e}");
                None
            }
        }
    }

    /// A render-side provider bound to a project snapshot (proxies when enabled).
    pub fn provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), project, services, full_res: false, used: None, own: None }
    }

    /// A provider that always reads full-resolution media (export).
    pub fn full_res_provider(self: &Arc<Self>, project: Arc<Project>, services: Arc<dyn Services>) -> PoolProvider {
        PoolProvider { pool: self.clone(), project, services, full_res: true, used: None, own: None }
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
    pub services: Arc<dyn Services>,
    /// Ignore proxies (export always renders full resolution).
    pub full_res: bool,
    /// Items asked for so far, when recording ([`PoolProvider::recording`]).
    used: Option<Mutex<BTreeSet<ItemId>>>,
    /// Per media item, its own copy or None to share the pool's source ([`PoolProvider::own_sources`]).
    own: Option<Mutex<HashMap<ItemId, Option<SharedSource>>>>,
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
        self.used = Some(Mutex::new(BTreeSet::new()));
        self
    }

    /// The offline items among those asked for since [`PoolProvider::recording`], once each, in
    /// item order (subclips count as their media). Empty when not recording.
    pub fn offline_used(&self) -> Vec<OfflineMedia> {
        let Some(used) = &self.used else { return Vec::new() };
        let used = used.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let media: BTreeSet<ItemId> = used.into_iter().filter_map(|i| self.project.resolve_media(i).map(|(id, _, _)| id)).collect();
        media
            .into_iter()
            .filter_map(|id| {
                let st = self.pool.offline_status(id)?;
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
}

impl filmcraft_render::SourceProvider for PoolProvider {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        if let Some(used) = &self.used {
            used.lock().unwrap_or_else(PoisonError::into_inner).insert(item);
        }
        if let Some(own) = &self.own
            && let Some((media, _, _)) = self.project.resolve_media(item)
        {
            // opened under the lock: the job's threads open each file once
            let mut own = own.lock().unwrap_or_else(PoisonError::into_inner);
            let src = match own.get(&media) {
                Some(src) => src.clone(),
                None => {
                    let src = self.pool.own_source(&self.project, media, &*self.services);
                    // the host is still fetching the file's bytes (the browser): try again next time
                    if src.is_some() || !filmcraft_media::pending::is_set() {
                        own.insert(media, src.clone());
                    }
                    src
                }
            };
            if let Some(src) = src {
                return Some(src);
            }
        }
        if self.full_res { self.pool.full_res_source(&self.project, item, &*self.services) } else { self.pool.source_for(&self.project, item, &*self.services) }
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
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(f) = last.as_ref()
            && f.width == w
            && f.height == h
        {
            return Ok(Arc::new((**f).clone().with_pts(req.time)));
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
/// unsupported (H.264 4:4:4, a codec without a decoder...), instead of no picture at all,
/// and marks the item unreadable with the reason, so the monitors and the Project panel say why
/// (#626). Its sound plays as before.
struct UnsupportedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    path: String,
    offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>,
}

impl UnsupportedAsSlate {
    fn new(inner: SharedSource, item: ItemId, path: &str, offline: Arc<RwLock<HashMap<ItemId, OfflineStatus>>>) -> Self {
        let slate = SlateSource::new(inner.info().clone(), &file_name(path), OfflineReason::Unreadable);
        Self { inner, slate, item, path: path.to_string(), offline }
    }
}

impl MediaSource for UnsupportedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        match self.inner.video_frame(req) {
            Err(MediaError::Unsupported(why)) => {
                self.offline.write().unwrap_or_else(PoisonError::into_inner).entry(self.item).or_insert_with(|| {
                    log::warn!("media unreadable: {}: {why}", self.path);
                    OfflineStatus { reason: OfflineReason::Unreadable, path: self.path.clone(), error: why }
                });
                self.slate.video_frame(req)
            }
            r => r,
        }
    }
    /// The inner source's unturned frame; an unsupported one goes through [`Self::video_frame`]
    /// (the slate, upright).
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        match self.inner.video_frame_unturned(req) {
            Err(MediaError::Unsupported(_)) => self.video_frame(req).map(|f| (f, 0)),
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
        Some(Arc::new(Self::new(inner, self.item, &self.path, self.offline.clone())))
    }
}

/// Consecutive failed video frames after which a monitor treats a source as damaged. A single
/// failure (one bad slice, a read hiccup) and the decoder's retry of it stay as they were; three
/// in a row (an eighth of a second at 24 fps) mean the file itself is damaged.
pub const DAMAGED_AFTER: u32 = 3;

/// See [`MediaPool::monitor_source`]. Counts `Decode` / `Io` failures per item; a successful frame
/// resets the count. Data still on its way (the web build's pending reads, see
/// [`filmcraft_media::pending`]) neither counts nor resets, and cancellation, absent video and
/// unsupported frames (already the slate, #762) pass through.
struct DamagedAsSlate {
    inner: SharedSource,
    slate: SlateSource,
    item: ItemId,
    failures: Arc<Mutex<HashMap<ItemId, u32>>>,
}

impl MediaSource for DamagedAsSlate {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let r = self.inner.video_frame(req);
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        match r {
            Ok(f) => {
                failures.remove(&self.item);
                Ok(f)
            }
            Err(MediaError::Decode(_) | MediaError::Io(_)) if !filmcraft_media::pending::is_set() => {
                let n = failures.entry(self.item).or_insert(0);
                *n = n.saturating_add(1);
                if *n >= DAMAGED_AFTER {
                    drop(failures);
                    return self.slate.video_frame(req);
                }
                r
            }
            r => r,
        }
    }
    /// The inner source's unturned frame. A success resets the failure count; a failure goes
    /// through [`Self::video_frame`], which counts it and draws the slate once the file is damaged.
    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        match self.inner.video_frame_unturned(req) {
            Ok(f) => {
                self.failures.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.item);
                Ok(f)
            }
            // failures are counted (and the slate drawn) as for any frame
            Err(_) => self.video_frame(req).map(|f| (f, 0)),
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

/// A proxy standing in for its full-resolution media: reports the full-resolution info and hands
/// out the proxy's (smaller) frames. A proxy whose aspect ratio differs from the original is
/// resampled to the original's aspect so it lines up exactly.
pub struct ProxySource {
    pub proxy: SharedSource,
    pub info: MediaInfo,
    /// Where audio comes from when the proxy has fewer audio streams than the original.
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
        let src = f.to_rgba8();
        let (w, h) = (f.width as usize, want_h.max(1) as usize);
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

    /// A host whose first reader is still fetching the file (the browser's `BlobReader`): it marks
    /// the read pending, then reads the file.
    struct FetchingFirst(Arc<[u8]>, std::sync::atomic::AtomicBool);
    impl Services for FetchingFirst {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::other(format!("{path}: read whole")))
        }
        fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            if !self.1.swap(true, Ordering::Relaxed) {
                filmcraft_media::pending::mark();
                return Some(Err(filmcraft_media::pending::would_block()));
            }
            Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.0.clone()))))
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
        s.media.offline.write().unwrap().insert(item, damaged);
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
}
