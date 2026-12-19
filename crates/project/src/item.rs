use std::borrow::Cow;

use super::HexColor;
use super::ScriptDocument;
use super::label::Label;
use super::sequence::{Sequence, SplitMarks, checked_par};
use super::track::{AudioChannels, Marker};
use super::{BTreeMap, BinId, Deserialize, FrameRate, Generator, ItemId, MediaInfo, Serialize, TICKS_PER_SECOND, Tick, TimeRange};

/// Project panel Freeform stack anchor, stored as a decimal item id in item metadata.
pub const FREEFORM_STACK: &str = "Freeform Stack";

/// Where an item's pixels/samples come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MediaRef {
    /// A file on disk (native) or a named blob (web).
    File { path: String },
    /// A synthetic generator (Bars and Tone, Color Matte, demo footage…).
    Generator(Generator),
}

/// Overrides applied when interpreting footage (Modify ▸ Interpret Footage).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Interpretation {
    pub frame_rate: Option<FrameRate>,
    pub par: Option<(u32, u32)>,
    pub ignore_alpha: bool,
    pub invert_alpha: bool,
    /// Color Management ▸ override the colour space detected from the file's metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_space: Option<filmcraft_color::ColorSpace>,
    /// Modify ▸ Audio Channels: how the source channels map to the audio clips made when the item
    /// is edited into a sequence. None = one stereo clip of the first two channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<AudioChannelMap>,
    /// Clip ▸ Source Settings… for camera raw footage (DNG stills, CinemaDNG folders and MXF):
    /// how the raw pictures are developed. None = as the file says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<filmcraft_media::raw::RawSettings>,
}

/// Modify ▸ Audio Channels: the clip channel format and, per audio clip, the source channels it
/// plays (0-based). A mono clip has one channel (played on both sides); a stereo clip two.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioChannelMap {
    pub format: AudioChannels,
    pub clips: Vec<Vec<u16>>,
}

impl AudioChannelMap {
    /// The default mapping of a source with `channels` channels in `format`: mono = one clip per
    /// channel, stereo = channel pairs, 5.1 / adaptive = one clip with every channel.
    pub fn for_format(format: AudioChannels, channels: u16) -> Self {
        let n = channels.max(1);
        let clips = match format {
            AudioChannels::Mono => (0..n).map(|c| vec![c]).collect(),
            AudioChannels::Stereo => (0..n).step_by(2).map(|c| if c + 1 < n { vec![c, c + 1] } else { vec![c] }).collect(),
            AudioChannels::Surround51 | AudioChannels::Adaptive => vec![(0..n).collect()],
        };
        Self { format, clips }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaClip {
    pub media: MediaRef,
    pub info: MediaInfo,
    pub interpret: Interpretation,
    /// Source in/out marks (media time).
    pub mark_in: Option<Tick>,
    pub mark_out: Option<Tick>,
    pub markers: Vec<Marker>,
    /// Made offline on purpose (Make Offline / Offline All): renders the offline slate even if
    /// the file exists. Files that are merely missing are detected at run time instead (the
    /// engine's media pool), so a project whose media comes back needs no change.
    pub offline: bool,
    /// Proxy media, if attached.
    pub proxy: Option<MediaRef>,
    /// The original the proxy was made from ([`Self::attach_proxy`]): the item's record of its
    /// original ([`Self::original`]) when the proxy was attached by hand, what a proxy job's own
    /// copy of the file read when a job made it. None for proxies attached by older builds, which
    /// are never stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_made_from: Option<FileRecord>,
    /// Size and content fingerprint of the file when it was imported (or last linked); relinking
    /// checks a candidate against it. None for generators and projects from older builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<MediaIdentity>,
    /// The item's record of its original: the last read FilmCraft made of its file, whole (at
    /// import, a relink, the media watcher reading a changed file again, and, for an item with a
    /// proxy, opening the project where its record no longer describes the file). None for
    /// generators, and for projects from older builds until a read of this build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read: Option<FileRecord>,
}

/// What a media file looked like when it was linked: its size plus a fast content fingerprint
/// (a 64-bit hash of the size, the first MiB and the last MiB). Cheap to compute on any file and
/// enough to tell a moved original from a different file with the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MediaIdentity {
    pub size: u64,
    /// Hex-encoded in JSON (`"9f3c…"`), so the value survives JavaScript readers.
    #[serde(with = "hex")]
    pub fingerprint: u64,
}

/// A file's size and modification time. Two looks at one file with the same stamp saw the same
/// bytes, as far as anything short of reading all of them can tell: the media watcher reads a file
/// again when its stamp moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    /// Nanoseconds from 1970, negative before it: every time a file system can hold, so no two
    /// times read as one, and none as no time at all. Hex-encoded in JSON, as
    /// [`MediaIdentity::fingerprint`] is.
    #[serde(with = "hex")]
    pub modified: i128,
}

impl FileStamp {
    /// The stamp of a file of `size` bytes last modified at `modified`.
    pub fn new(size: u64, modified: std::time::SystemTime) -> Self {
        // u64 seconds times 10⁹ stays far inside i128, so neither side overflows or rounds
        let nanos = |d: std::time::Duration| i128::from(d.as_secs()) * 1_000_000_000 + i128::from(d.subsec_nanos());
        let modified = match modified.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => nanos(after),
            Err(before) => -nanos(before.duration()),
        };
        Self { size, modified }
    }
}

/// A fingerprint of an image sequence's ordered frame slots. The record field names its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageSequenceStamp(#[serde(with = "hex")] pub u64);

/// What one read of a media file found: which file it was, its stamp and its identity, all three
/// from that read. A part the read couldn't take is unknown, never one kept from another read. An
/// item's record of its original ([`MediaClip::last_read`]) and the original its proxy was made
/// from ([`MediaClip::proxy_made_from`]) are each one, and the proxy is current only when the
/// first proves the second ([`Self::describes`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// The file the read opened: the path to its final file, symbolic links resolved, where the
    /// host has that spelling, else the path as opened. Opening a project reads a file anew when
    /// its item's path no longer reaches this file.
    pub file: String,
    /// Its stamp; None where the host keeps no modification time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<FileStamp>,
    /// Its identity; None where the read couldn't take one (the bytes were still loading, or the
    /// file wouldn't open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<MediaIdentity>,
    /// Legacy sequence fingerprint. Retained when reading and saving old records, but the
    /// digest lacks the selected filenames and cannot establish proxy freshness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_stamp: Option<ImageSequenceStamp>,
    /// Complete ordered slot states, selected relative basenames, sizes and modification times.
    /// Absent for a single file or when a present sequence frame could not be stamped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_stamp_v2: Option<ImageSequenceStamp>,
}

impl FileRecord {
    /// Current sequence proof, if the record carries one version and that version is current.
    pub fn current_sequence_stamp(&self) -> Option<ImageSequenceStamp> {
        self.sequence_stamp_v2.filter(|_| self.sequence_stamp.is_none())
    }

    /// Whether the two records prove that `now` holds the bytes this record describes: both
    /// identities are known and equal, and so are both stamps where both are known, wherever the
    /// two files are. Anything short of that is no proof:
    /// - **another identity**, whatever the stamps say (another file may have the same size and
    ///   time);
    /// - **another stamp**, whatever the identities say: an identity reads only the first and last
    ///   MiB, so a file written over in the middle keeps it, and a copy, a hard link or a moved
    ///   file carries that edit along under another name;
    /// - **an identity unknown** on either side;
    /// - **a differing or legacy sequence observation**, even when its first frame stayed the same.
    ///
    /// So a copy that didn't keep its modification time (`cp` without `-p`) is no proof either. The
    /// absolute path plays no part: a directory move can preserve the original and its slots.
    pub fn describes(&self, now: &FileRecord) -> bool {
        let same_identity = matches!((self.identity, now.identity), (Some(then), Some(now)) if then == now);
        let written_over = matches!((self.stamp, now.stamp), (Some(then), Some(now)) if then != now);
        let same_sequence = self.sequence_stamp.is_none() && now.sequence_stamp.is_none() && self.sequence_stamp_v2 == now.sequence_stamp_v2;
        same_identity && !written_over && same_sequence
    }
}

/// Integers as hex strings in JSON, at least 16 digits, with a `-` before a negative one's
/// magnitude: a value that fits a `u64` reads the same whichever type wrote it.
mod hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub trait Hex: Sized {
        fn to_hex(&self) -> String;
        fn from_hex(s: &str) -> Result<Self, std::num::ParseIntError>;
    }

    impl Hex for u64 {
        fn to_hex(&self) -> String {
            format!("{self:016x}")
        }
        fn from_hex(s: &str) -> Result<Self, std::num::ParseIntError> {
            Self::from_str_radix(s, 16)
        }
    }

    impl Hex for i128 {
        fn to_hex(&self) -> String {
            let sign = if *self < 0 { "-" } else { "" };
            format!("{sign}{:016x}", self.unsigned_abs())
        }
        fn from_hex(s: &str) -> Result<Self, std::num::ParseIntError> {
            Self::from_str_radix(s, 16)
        }
    }

    pub fn serialize<T: Hex, S: Serializer>(v: &T, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.to_hex())
    }
    pub fn deserialize<'de, T: Hex, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
        let s = String::deserialize(d)?;
        T::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

impl MediaClip {
    pub fn frame_rate(&self) -> FrameRate {
        self.interpret.frame_rate.unwrap_or_else(|| self.info.frame_rate())
    }
    /// Pixel aspect ratio of the picture, in lowest terms: Modify ▸ Interpret Footage's override,
    /// else the file's. A ratio that makes no sense ([`checked_par`]) is ignored: an override in
    /// favour of the file's value, the file's in favour of square pixels.
    pub fn pixel_aspect(&self) -> (u32, u32) {
        self.interpret.par.and_then(checked_par).or_else(|| self.info.video.as_ref().and_then(|v| checked_par(v.par))).unwrap_or((1, 1))
    }
    pub fn duration(&self) -> Tick {
        self.info.duration
    }
    /// The item's record of its original: its last read ([`Self::last_read`]). Before any read of
    /// this build reached it (its file missing since an older build saved the project), what the
    /// project saved of the file instead: the path the item names and the identity import or a
    /// link took, its stamp unknown. None for an item that names no file.
    pub fn original(&self) -> Option<Cow<'_, FileRecord>> {
        if let Some(read) = &self.last_read {
            return Some(Cow::Borrowed(read));
        }
        let MediaRef::File { path } = &self.media else { return None };
        Some(Cow::Owned(FileRecord { file: path.clone(), stamp: None, identity: self.identity, sequence_stamp: None, sequence_stamp_v2: None }))
    }
    /// Whether the attached proxy is stale: the records don't prove it was made from the file the
    /// item records now ([`FileRecord::describes`]), so its pictures may not be the ones export
    /// renders. Decided from the project alone; nothing is read. An older proxy without any
    /// provenance stays usable for a single file. A sequence needs current proof of all its
    /// frame slots, including the chosen name in each present slot.
    pub fn proxy_is_stale(&self) -> bool {
        if self.proxy.is_none() {
            return false;
        }
        let is_sequence = self.info.kind == filmcraft_media::MediaKind::ImageSequence;
        let Some(origin) = &self.proxy_made_from else { return is_sequence };
        (is_sequence && origin.current_sequence_stamp().is_none()) || !self.original().is_some_and(|now| origin.describes(&now))
    }
    /// Attach `proxy`, made from `origin` (None: not known).
    pub fn attach_proxy(&mut self, proxy: MediaRef, origin: Option<FileRecord>) {
        self.proxy = Some(proxy);
        self.proxy_made_from = origin;
    }
    /// Detach the proxy (returned), and forget what it was made from.
    pub fn detach_proxy(&mut self) -> Option<MediaRef> {
        self.proxy_made_from = None;
        self.proxy.take()
    }
    /// The file's own timecode at its first frame, as a time at [`MediaClip::frame_rate`]: what a
    /// media time adds to read as the file's timecode. Zero for a file without one.
    pub fn timecode_start(&self) -> Tick {
        self.info.start_timecode.map(|f| self.frame_rate().tick_of(f)).unwrap_or(Tick::ZERO)
    }
    /// What the clip's media shows and plays depends on of the clip ([`MediaContent`]). Every
    /// field is named, so a new one has to be put in or left out here.
    pub fn content(&self) -> MediaContent<'_> {
        let MediaClip { media, info, interpret, mark_in: _, mark_out: _, markers: _, offline, proxy: _, proxy_made_from: _, identity, last_read: _ } = self;
        MediaContent { media, info, interpret, offline: *offline, identity: identity.as_ref() }
    }
}

/// What a media clip's pictures and sound depend on of the clip ([`MediaClip::content`]), for
/// the keys of caches of them (Render Previews, the frames of the clip itself): all of it but
/// the marks and markers, which only place edits in the media, and the proxy, which stands in
/// for the media only while proxies are on, a setting of the session rather than of the clip,
/// and which Render Previews never read.
#[derive(Debug, Serialize)]
pub struct MediaContent<'a> {
    pub media: &'a MediaRef,
    pub info: &'a MediaInfo,
    pub interpret: &'a Interpretation,
    pub offline: bool,
    pub identity: Option<&'a MediaIdentity>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ItemKind {
    Media(Box<MediaClip>),
    /// Shared so project snapshots used by undo and background readers do not deep-copy every
    /// timeline. Mutators detach with `Arc::make_mut`.
    Sequence(std::sync::Arc<Sequence>),
    /// Editable lined script with linked takes and source-frame dialogue marks.
    Script(std::sync::Arc<ScriptDocument>),
    /// A subclip: a media item restricted to a range.
    Subclip {
        parent: ItemId,
        range: TimeRange,
        /// Make Subclip ▸ Restrict Trims To Subclip Boundaries: clips of the subclip can't be
        /// trimmed past its end (otherwise the parent's media is the limit).
        #[serde(default)]
        restrict_trims: bool,
    },
    AdjustmentLayer {
        width: u32,
        height: u32,
        rate: FrameRate,
        duration: Tick,
    },
    /// The source of graphic clips: a transparent canvas of the sequence frame size. The clip's
    /// text and shape layers are effect instances on the track item (see [`crate::graphic`]). Not shown
    /// in the Project panel; unlimited duration.
    Graphic {
        width: u32,
        height: u32,
        rate: FrameRate,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectItem {
    pub id: ItemId,
    pub name: String,
    pub label: Label,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_label_color: Option<HexColor>,
    pub kind: ItemKind,
    /// Free-form metadata (Description, Scene, Shot, Log Note…).
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Import time counter (for "Date Created"/sorting), not wall clock.
    #[serde(default)]
    pub created: u64,
    /// Split In/Out points set in the Source monitor (Markers ▸ Mark Split); they override the
    /// item's In/Out for one channel (J- and L-cuts).
    #[serde(default, skip_serializing_if = "SplitMarks::is_empty")]
    pub split: SplitMarks,
}

impl ItemKind {
    /// Give every id this item owns a fresh one from `alloc` (a sequence's tracks, clips and the
    /// rest, see [`Sequence::reassign_ids`]; a media item's markers). References to other project
    /// items stay. Call it on a copy before the copy joins the project, so it shares no id with
    /// its source.
    pub fn reassign_ids(&mut self, alloc: &mut impl FnMut() -> u64) {
        match self {
            ItemKind::Media(m) => m.markers.iter_mut().for_each(|mk| mk.id = super::MarkerId(alloc())),
            ItemKind::Sequence(seq) => std::sync::Arc::make_mut(seq).reassign_ids(alloc),
            ItemKind::Script(_) | ItemKind::Subclip { .. } | ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } => {}
        }
    }

    /// Visit every id [`Self::reassign_ids`] replaces. A clip link or group number repeats.
    pub fn visit_ids(&self, mut visit: impl FnMut(u64)) {
        match self {
            ItemKind::Media(m) => m.markers.iter().for_each(|mk| visit(mk.id.0)),
            ItemKind::Sequence(seq) => seq.visit_ids(visit),
            ItemKind::Script(_) | ItemKind::Subclip { .. } | ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } => {}
        }
    }
}

impl ProjectItem {
    /// Visit the id of each project item this one needs: a subclip's parent, a sequence's clips,
    /// camera angles and merged clips, a script's linked takes. Not transitive, and an id can repeat
    /// or name an item the project no longer has.
    pub fn visit_source_items(&self, mut visit: impl FnMut(ItemId)) {
        match &self.kind {
            ItemKind::Subclip { parent, .. } => visit(*parent),
            ItemKind::Sequence(seq) => {
                seq.all_tracks().chain(&seq.submix_tracks).flat_map(|track| &track.items).for_each(|clip| visit(clip.item));
                seq.multicam.iter().flat_map(|m| &m.cameras).filter_map(|c| c.source).for_each(&mut visit);
                seq.merged.iter().flat_map(|m| m.video.iter().chain(&m.audio)).copied().for_each(visit);
            }
            ItemKind::Script(script) => script.slates.iter().flat_map(|slate| &slate.takes).filter_map(|take| take.source).for_each(visit),
            ItemKind::Media(_) | ItemKind::Graphic { .. } | ItemKind::AdjustmentLayer { .. } => {}
        }
    }

    pub fn as_media(&self) -> Option<&MediaClip> {
        match &self.kind {
            ItemKind::Media(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_media_mut(&mut self) -> Option<&mut MediaClip> {
        match &mut self.kind {
            ItemKind::Media(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_sequence(&self) -> Option<&Sequence> {
        match &self.kind {
            ItemKind::Sequence(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_sequence_mut(&mut self) -> Option<&mut Sequence> {
        match &mut self.kind {
            ItemKind::Sequence(s) => Some(std::sync::Arc::make_mut(s)),
            _ => None,
        }
    }
    pub fn as_script(&self) -> Option<&ScriptDocument> {
        match &self.kind {
            ItemKind::Script(doc) => Some(doc),
            _ => None,
        }
    }
    pub fn as_script_mut(&mut self) -> Option<&mut ScriptDocument> {
        match &mut self.kind {
            ItemKind::Script(doc) => Some(std::sync::Arc::make_mut(doc)),
            _ => None,
        }
    }
    pub fn has_video(&self) -> bool {
        match &self.kind {
            ItemKind::Media(m) => m.info.has_video(),
            ItemKind::Sequence(_) | ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } => true,
            ItemKind::Subclip { .. } => true,
            ItemKind::Script(_) => false,
        }
    }
    pub fn has_audio(&self) -> bool {
        match &self.kind {
            ItemKind::Media(m) => m.info.has_audio(),
            ItemKind::Sequence(s) => !s.audio_tracks.is_empty(),
            _ => false,
        }
    }
    pub fn duration(&self) -> Tick {
        match &self.kind {
            ItemKind::Media(m) => m.duration(),
            ItemKind::Sequence(s) => s.duration(),
            ItemKind::Subclip { range, .. } => range.duration,
            ItemKind::AdjustmentLayer { duration, .. } => *duration,
            ItemKind::Graphic { .. } => Tick(3600 * TICKS_PER_SECOND),
            ItemKind::Script(_) => Tick::ZERO,
        }
    }
    /// The item's own frame rate. A subclip has none: its frames are its media's, which only the
    /// project can find, so it reads the default here. For an item that may be a subclip, use
    /// [`crate::Project::item_rate`].
    pub fn frame_rate(&self) -> FrameRate {
        match &self.kind {
            ItemKind::Media(m) => m.frame_rate(),
            ItemKind::Sequence(s) => s.settings.frame_rate,
            ItemKind::AdjustmentLayer { rate, .. } | ItemKind::Graphic { rate, .. } => *rate,
            ItemKind::Subclip { .. } => FrameRate::default(),
            ItemKind::Script(_) => FrameRate::default(),
        }
    }
    /// Human-readable media type for the Project panel "Media Type" column.
    pub fn type_label(&self) -> &'static str {
        match &self.kind {
            ItemKind::Media(m) => match m.info.kind {
                filmcraft_media::MediaKind::Movie => "Movie",
                filmcraft_media::MediaKind::AudioOnly => "Audio",
                filmcraft_media::MediaKind::Still => "Still Image",
                filmcraft_media::MediaKind::ImageSequence => "Image Sequence",
                filmcraft_media::MediaKind::Synthetic => "Synthetic",
            },
            ItemKind::Sequence(s) if s.multicam.is_some() => "Multi-Camera Source Sequence",
            ItemKind::Sequence(s) if s.merged.is_some() => "Merged Clip",
            ItemKind::Sequence(_) => "Sequence",
            ItemKind::Subclip { .. } => "Subclip",
            ItemKind::AdjustmentLayer { .. } => "Adjustment Layer",
            ItemKind::Graphic { .. } => "Graphic",
            ItemKind::Script(_) => "Script",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BinEntry {
    Item(ItemId),
    Bin(Bin),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bin {
    pub id: BinId,
    pub name: String,
    pub children: Vec<BinEntry>,
}

impl Bin {
    pub fn find_bin_mut(&mut self, id: BinId) -> Option<&mut Bin> {
        if self.id == id {
            return Some(self);
        }
        for c in &mut self.children {
            if let BinEntry::Bin(b) = c
                && let Some(f) = b.find_bin_mut(id)
            {
                return Some(f);
            }
        }
        None
    }
    pub fn find_bin(&self, id: BinId) -> Option<&Bin> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|c| if let BinEntry::Bin(b) = c { b.find_bin(id) } else { None })
    }
    /// Remove an item anywhere in the tree.
    pub fn remove_item(&mut self, id: ItemId) -> bool {
        let before = self.children.len();
        self.children.retain(|c| !matches!(c, BinEntry::Item(i) if *i == id));
        if self.children.len() != before {
            return true;
        }
        self.children.iter_mut().any(|c| if let BinEntry::Bin(b) = c { b.remove_item(id) } else { false })
    }
    /// Take a sub-bin, and everything in it, out of the tree. The bin itself is never removed from itself.
    pub fn remove_bin(&mut self, id: BinId) -> Option<Bin> {
        if let Some(at) = self.children.iter().position(|c| matches!(c, BinEntry::Bin(b) if b.id == id))
            && let BinEntry::Bin(b) = self.children.remove(at)
        {
            return Some(b);
        }
        self.children.iter_mut().find_map(|c| if let BinEntry::Bin(b) = c { b.remove_bin(id) } else { None })
    }
    /// All items in this bin and sub-bins.
    pub fn all_items(&self, out: &mut Vec<ItemId>) {
        for c in &self.children {
            match c {
                BinEntry::Item(i) => out.push(*i),
                BinEntry::Bin(b) => b.all_items(out),
            }
        }
    }
    /// The bin containing an item.
    pub fn parent_of(&self, id: ItemId) -> Option<BinId> {
        for c in &self.children {
            match c {
                BinEntry::Item(i) if *i == id => return Some(self.id),
                BinEntry::Bin(b) => {
                    if let Some(p) = b.parent_of(id) {
                        return Some(p);
                    }
                }
                _ => {}
            }
        }
        None
    }
}
