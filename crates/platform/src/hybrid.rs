//! [`HybridDecoder`]: a hardware decoder that turns into the software decoder for the same stream
//! when it fails mid-stream (decode error, session lost to a GPU change or sleep, an in-band
//! parameter-set change it was not set up for), without the caller noticing.
//!
//! The hybrid keeps the samples fed since the last point decoding can restart from (the run's
//! first sample, then every IDR / IRAP access unit). On a failure it builds the software decoder
//! ([`filmcraft_codecs::software_video_decoder`], skipping registered factories), replays those
//! samples through it and carries on, dropping pictures the hardware already returned and keeping
//! the ones it had decoded but not yet returned, so the output is the software decoder's own
//! sequence. That replay log is bounded; past the bound a failure is reported as an error once
//! and the instance continues in software from the next seek ([`VideoDecoder::reset`]).

use std::collections::{BTreeMap, BTreeSet};

use filmcraft_codecs::hw::StreamInfo;
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_isobmff::SampleEntry;

/// Replay log bounds: samples and bytes since the last restart point.
const LOG_MAX_SAMPLES: usize = 600;
const LOG_MAX_BYTES: usize = 256 << 20;
/// Presentation times remembered as returned (older ones are forgotten first).
const EMITTED_MAX: usize = 4096;
/// Pictures held while software replays a hardware run.  The replay log is bounded by bytes and
/// samples, but an invalid stream can still make one sample produce many decoded pictures.
const REPLAY_OUTPUT_MAX: usize = 4096;

/// A hardware decoder with a transparent software fallback.
/// One entry of the fallback replay log.
enum LogEntry {
    /// A coded sample (possibly zero-length: a distinct type, so an empty sample
    /// is never mistaken for a reload marker).
    Sample(Vec<u8>, i64),
    /// A header-reloading backend restarted at the next sample: replay drains
    /// and resets the software decoder and feeds the configured sets here.
    Reload(i64),
}

impl LogEntry {
    fn pts(&self) -> i64 {
        match self {
            LogEntry::Sample(_, p) | LogEntry::Reload(p) => *p,
        }
    }
    fn len(&self) -> usize {
        match self {
            LogEntry::Sample(s, _) => s.len(),
            LogEntry::Reload(_) => 0,
        }
    }
}

pub struct HybridDecoder {
    hw: Option<Box<dyn VideoDecoder>>,
    sw: Option<Box<dyn VideoDecoder>>,
    entry: SampleEntry,
    info: StreamInfo,
    draft: bool,
    /// Samples since the last restart point; `None` once the bound was passed.
    log: Option<Vec<LogEntry>>,
    log_bytes: usize,
    /// Index in the log of the most recent restart point.
    last_irap: usize,
    /// Pictures returned since the last reset (by pts).
    emitted: BTreeSet<i64>,
    /// Pictures the hardware had decoded but not returned when it failed.
    carry: BTreeMap<i64, DecodedFrame>,
    /// Defer establishing the VP9 format baseline until the first key frame updates `info`
    /// (only for decoders whose session is built from that key frame, see [`HybridDecoder::defer_vp9_baseline`]).
    vp9_baseline_pending: bool,
    /// Whether the baseline was deferred at all, so `reset` can re-arm `vp9_baseline_pending`
    /// for the next run instead of comparing its first key frame against the previous run's.
    vp9_baseline_deferred: bool,
    /// The most recent in-band parameter sets the hardware decoder accepted, retained by
    /// (type, id): a sample carrying only an SPS must not forget the PPS accepted earlier.
    active_sets: Vec<Vec<u8>>,
    /// `active_sets` as of the current replay restart point, snapshotted when the log
    /// resets: a software replay seeds itself with these, so pictures decode with the
    /// parameters hardware used at the restart (e.g. the PPS `init_qp`), and a set that
    /// arrives after the restart cannot reach back into the replayed pictures.
    seed_sets: Vec<Vec<u8>>,
    /// The snapshot taken at the most recent CRA boundary, promoted to `seed_sets` when
    /// a later CRA prunes the log up to that boundary.
    cra_seed_sets: Vec<Vec<u8>>,
    /// A flush on a backend that reloads its headers happened and no sample has been
    /// remembered since: the next remembered sample is where the reload takes
    /// effect, unless it restarts the log itself (see `remember`).
    reload_pending: bool,
    /// Log index of the first sample remembered after a reloading flush, set by
    /// `remember` and consumed by `decode` only when the backend accepts that
    /// sample (a distinct `Reload` entry is inserted there): the marker records
    /// a restart the backend actually entered, never an anticipated one — a
    /// backend that rejects the continuation sample before reloading (Media
    /// Foundation after a drain) must keep continuous replay.
    reload_at: Option<usize>,
    /// The active sets as of the last reloading flush, stashed by the first
    /// `remember` after it. Boundary snapshots taken at that sample anticipate
    /// the backend accepting the reload (they snapshot the configured sets);
    /// `record_reload` rebuilds the active sets from the accepted sample's own
    /// sets on accept, and `fall_back` restores the snapshots from these on
    /// rejection (the backend never reloaded, so the adopted sets are still
    /// the effective ones).
    reload_saved_active: Option<Vec<Vec<u8>>>,
    /// Whether the pending reload's first sample restarted the log at a
    /// non-CRA boundary (its seed snapshot is among those `fall_back` restores).
    reload_restore_seed: bool,
    /// Fall back instead of accepting an in-band SPS whose reorder depth exceeds the
    /// configured one (backends that emit in decoding order and pace release by the
    /// configured depth, such as VideoToolbox).
    guard_reorder: bool,
}

impl HybridDecoder {
    /// Wrap `hw`, a decoder for `entry` (whose stream is described by `info`).
    pub fn new(hw: Box<dyn VideoDecoder>, entry: SampleEntry, info: impl Into<StreamInfo>) -> Self {
        let info = info.into();
        filmcraft_codecs::hw::note_hw_session();
        // The VP9 baseline is the sample entry's by default: a decoder whose session was set up
        // from the entry (Media Foundation) must fall back when the first key frame disagrees
        // with it. Only a decoder that builds its session from the first key frame may defer
        // the baseline to that key frame (`defer_vp9_baseline`, VideoToolbox).
        Self {
            vp9_baseline_pending: false,
            vp9_baseline_deferred: false,
            hw: Some(hw),
            sw: None,
            entry,
            info,
            draft: false,
            log: Some(Vec::new()),
            log_bytes: 0,
            last_irap: 0,
            emitted: BTreeSet::new(),
            carry: BTreeMap::new(),
            active_sets: Vec::new(),
            seed_sets: Vec::new(),
            cra_seed_sets: Vec::new(),
            reload_pending: false,
            reload_at: None,
            reload_saved_active: None,
            reload_restore_seed: false,
            guard_reorder: false,
        }
    }

    /// Establish the VP9 format baseline from the first key frame instead of the sample entry.
    ///
    /// Only for a decoder that builds its session from that key frame (VideoToolbox: a VP9
    /// entry may carry provisional defaults, e.g. a WebM without `CodecPrivate`). A decoder
    /// whose session was set up from the entry (Media Foundation) must not defer: there the
    /// first key frame disagreeing with the entry is a change the session cannot handle, and
    /// the hybrid falls back to software for it. A no-op for other codecs.
    pub fn defer_vp9_baseline(mut self) -> Self {
        self.vp9_baseline_pending = matches!(&self.info, StreamInfo::Frame(i) if i.codec == filmcraft_codecs::hw::FrameCodec::Vp9);
        self.vp9_baseline_deferred = self.vp9_baseline_pending;
        self
    }

    /// Guard the reorder depth (see the field): on for VideoToolbox, whose pictures
    /// arrive in decoding order and are released by the configured depth.
    pub fn guard_reorder(mut self, on: bool) -> Self {
        self.guard_reorder = on;
        self
    }

    /// Whether the hardware decoder is still in use (false after a fallback).
    pub fn is_hardware(&self) -> bool {
        self.hw.is_some()
    }

    fn remember(&mut self, sample: &[u8], pts: i64) {
        // A header reload at the last flush takes effect with the first sample decoded
        // after it (the backend prepends/restores the configured sets for that sample).
        // Note its log index in `reload_at` — unless the sample itself restarts the
        // log, where the boundary snapshot anticipates the reload and already says
        // "configured" (`reload_saved_active` keeps the adopted sets so a rejection
        // can restore the snapshot). `decode` inserts the `Reload` entry there only
        // if the backend accepts the sample, so a replay switches back to the
        // configured sets at exactly the sample hardware restarted at, even when
        // the log retains samples from before the flush (a CRA restart), and a
        // backend rejecting the continuation before reloading keeps continuous
        // replay with the adopted sets effective.
        let reload = std::mem::take(&mut self.reload_pending);
        if reload && self.reload_saved_active.is_none() {
            self.reload_saved_active = Some(self.active_sets.clone());
        }
        let mut restarted = false;
        if self.info.is_irap(sample) {
            // An HEVC CRA keeps the previous restart point: replaying from the CRA itself would
            // treat it as a first picture and drop its RASL pictures, which the hardware decodes.
            let cra = self.info.keeps_previous_restart(sample);
            match self.log.as_mut() {
                Some(log) if cra => {
                    log.drain(..self.last_irap.min(log.len()));
                    self.log_bytes = log.iter().map(LogEntry::len).sum();
                    // The retained CRA becomes the replay start: promote the snapshot
                    // taken at its boundary, then snapshot this CRA's boundary for the
                    // next prune. (Not the latest active sets: those may include updates
                    // that arrived after the retained CRA.)
                    self.seed_sets = std::mem::take(&mut self.cra_seed_sets);
                    self.cra_seed_sets = if reload { Vec::new() } else { self.active_sets.clone() };
                }
                _ => {
                    restarted = true;
                    self.log = Some(Vec::new());
                    self.log_bytes = 0;
                    // Snapshot the sets active at this restart point (this sample's own
                    // sets are in the log and need no seed). A pending reload
                    // anticipates "configured" in the snapshot; `fall_back` restores
                    // it from `reload_saved_active` if the backend rejects instead.
                    self.seed_sets = if reload { Vec::new() } else { self.active_sets.clone() };
                    self.cra_seed_sets = self.seed_sets.clone();
                    if reload {
                        self.reload_restore_seed = true;
                    }
                }
            }
            self.last_irap = self.log.as_ref().map_or(0, Vec::len);
        }
        let Some(log) = self.log.as_mut() else { return };
        self.log_bytes = self.log_bytes.saturating_add(sample.len());
        // Only samples count toward the bound: reload markers are bookkeeping
        // inserted by `record_reload`, and an accepted reload must not be able
        // to push a fallback-sized log over the limit by itself.
        let samples = log.iter().filter(|e| matches!(e, LogEntry::Sample(..))).count();
        if samples >= LOG_MAX_SAMPLES || self.log_bytes > LOG_MAX_BYTES {
            self.log = None;
            return;
        }
        log.push(LogEntry::Sample(sample.to_vec(), pts));
        if reload && !restarted {
            self.reload_at = Some(log.len() - 1);
        }
    }

    /// Record the header reload at the sample `remember` noted, now that the backend
    /// accepted it: insert the `Reload` entry there (shifting the restart index
    /// when the marker lands at or before it), and rebuild the active sets from
    /// the accepted sample's own sets, adopted over the configured ones the
    /// backend restored at the flush. A set the accepted sample repeats (the
    /// same adopted PPS again) stays effective; sets it does not carry revert
    /// to the configured ones hardware now uses.
    fn record_reload(&mut self, accepted_sets: Vec<Vec<u8>>) {
        if let Some(at) = self.reload_at.take()
            && let Some(log) = self.log.as_mut()
            && at <= log.len()
        {
            let pts = log.get(at).map_or(0, LogEntry::pts);
            log.insert(at, LogEntry::Reload(pts));
            if at <= self.last_irap {
                self.last_irap += 1;
            }
        }
        if self.reload_saved_active.take().is_some() {
            self.active_sets.clear();
            Self::adopt(&mut self.active_sets, accepted_sets, &self.info);
        }
        self.reload_restore_seed = false;
    }

    fn note_emitted(&mut self, out: &[DecodedFrame]) {
        for f in out {
            self.emitted.insert(f.pts);
        }
        while self.emitted.len() > EMITTED_MAX {
            self.emitted.pop_first();
        }
    }

    /// Retain software replay output without letting a corrupt access unit turn the bounded
    /// sample replay into an unbounded frame queue.
    fn retain_replay(frames: &mut Vec<DecodedFrame>, mut out: Vec<DecodedFrame>) -> Result<()> {
        if frames.len().saturating_add(out.len()) > REPLAY_OUTPUT_MAX {
            return Err(CodecError::Decode("software fallback replay produced too many frames".into()));
        }
        frames.append(&mut out);
        Ok(())
    }

    /// In-band parameter sets (sequence header, key frame format) that differ from the baseline
    /// the hardware session was set up from: the sample entry's, or, for a VP9 decoder deferred
    /// with [`HybridDecoder::defer_vp9_baseline`], the first key frame's (whose header is
    /// authoritative when the entry carries only provisional defaults).
    ///
    /// VP9 colour counts only for a deferred baseline: that decoder fixes the colour when it
    /// makes its session, while one set up from the entry (Media Foundation) follows colour
    /// changes itself.
    fn parameter_sets_changed(&self, sample: &[u8]) -> bool {
        self.info.parameters_changed(sample) || (self.vp9_baseline_deferred && matches!(&self.info, StreamInfo::Frame(i) if i.vp9_color_changed(sample)))
    }

    /// Whether `sample` is an HEVC leading (RASL) access unit: a backend that
    /// skips leading pictures returns without feeding it.
    fn is_leading_picture(&self, sample: &[u8]) -> bool {
        let StreamInfo::Nal(info) = &self.info else { return false };
        info.codec == filmcraft_codecs::hw::NalCodec::Hevc && info.nal_types(sample).iter().any(|t| matches!(t, 8 | 9))
    }

    /// Whether `sample` is a leading (RASL) picture carrying parameter sets that
    /// differ from the sets currently effective (adopted, else configured).
    /// NVDEC, Media Foundation and VideoToolbox skip such access units without
    /// feeding them to the hardware — their sets never take effect there —
    /// while the tracker would adopt them, desyncing the replay seed from the
    /// hardware tables. Byte-identical repeats are harmless outside a pending
    /// reload (adopting them changes nothing; with a reload pending, `decode`
    /// falls back before the backend can skip it), and VA-API processes sets
    /// even on skipped leading pictures, but falling back only when the sets
    /// differ keeps every backend correct.
    fn leading_sets_may_desync(&self, sample: &[u8]) -> bool {
        if !self.is_leading_picture(sample) {
            return false;
        }
        let StreamInfo::Nal(info) = &self.info else { return false };
        fn trimmed(b: &[u8]) -> &[u8] {
            let end = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
            b.get(..end).unwrap_or_default()
        }
        self.info.parameter_sets_in(sample).iter().any(|set| {
            let key = self.info.parameter_set_key(set);
            let expected = key
                .and_then(|key| self.active_sets.iter().find(|old| self.info.parameter_set_key(old) == Some(key)))
                .or_else(|| key.and_then(|key| info.parameter_sets.iter().find(|old| self.info.parameter_set_key(old) == Some(key))));
            match expected {
                Some(old) => trimmed(old) != trimmed(set),
                None => !self.active_sets.iter().any(|old| trimmed(old) == trimmed(set)),
            }
        })
    }

    /// Retain freshly accepted parameter sets by (type, id): each new set replaces the
    /// retained set with the same key and leaves the others (a PPS accepted earlier
    /// survives a later SPS-only sample).
    fn adopt(active: &mut Vec<Vec<u8>>, fresh: Vec<Vec<u8>>, info: &StreamInfo) {
        for set in fresh {
            match info.parameter_set_key(&set) {
                Some(key) => {
                    active.retain(|old| info.parameter_set_key(old) != Some(key));
                    active.push(set);
                }
                None => {
                    // Unkeyed sets (an HEVC PPS whose RBSP does not parse, H.264 SPS
                    // extensions): skip byte-identical repeats and keep only the latest
                    // unkeyed set per NAL type, so the collection cannot grow without
                    // bound on a long decode. Keyed sets keep their identity: an
                    // unparsable layer-1 PPS must never evict the layer-0 PPS (or any
                    // other keyed set) the slices are decoded with.
                    if active.contains(&set) {
                        continue;
                    }
                    if let Some(kind) = info.nal_kind(&set) {
                        active.retain(|old| !(info.parameter_set_key(old).is_none() && info.nal_kind(old) == Some(kind)));
                    }
                    active.push(set);
                }
            }
        }
    }

    /// A length-prefixed sample carrying only the parameter sets snapshotted at the
    /// replay restart point, when they differ from the configured ones and the stream
    /// is length-prefixed NAL units.
    fn active_seed(&self) -> Option<Vec<u8>> {
        let StreamInfo::Nal(info) = &self.info else { return None };
        if self.seed_sets.is_empty() || !(1..=4).contains(&info.length_size) {
            return None;
        }
        fn trimmed(b: &[u8]) -> &[u8] {
            let end = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
            b.get(..end).unwrap_or_default()
        }
        if !self.seed_sets.iter().any(|s| !info.parameter_sets.iter().any(|c| trimmed(c) == trimmed(s))) {
            return None;
        }
        let mut seed = Vec::new();
        for set in &self.seed_sets {
            seed.extend_from_slice(&(set.len() as u32).to_be_bytes()[4 - info.length_size..]);
            seed.extend_from_slice(set);
        }
        Some(seed)
    }

    /// A length-prefixed sample carrying only the configured (sample-entry) parameter
    /// sets: fed to the software decoder at a header-reload marker in the replay log,
    /// where hardware switched back to the configured sets at a backend flush.
    fn configured_seed(&self) -> Option<Vec<u8>> {
        let StreamInfo::Nal(info) = &self.info else { return None };
        if info.parameter_sets.is_empty() || !(1..=4).contains(&info.length_size) {
            return None;
        }
        let mut seed = Vec::new();
        for set in &info.parameter_sets {
            seed.extend_from_slice(&(set.len() as u32).to_be_bytes()[4 - info.length_size..]);
            seed.extend_from_slice(set);
        }
        Some(seed)
    }

    /// Software output after a fallback: pictures already returned are dropped, carried hardware
    /// pictures are merged in presentation order (a software picture replaces the carried one with
    /// the same pts).
    fn merge(&mut self, frames: Vec<DecodedFrame>) -> Vec<DecodedFrame> {
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            if self.emitted.contains(&f.pts) {
                self.carry.remove(&f.pts);
                continue;
            }
            while let Some(e) = self.carry.first_entry() {
                if *e.key() >= f.pts {
                    break;
                }
                out.push(e.remove());
            }
            self.carry.remove(&f.pts);
            out.push(f);
        }
        self.note_emitted(&out);
        out
    }

    /// Switch to the software decoder after `err`, replaying the log (which ends with the sample
    /// that failed). The replay goes on past samples the software decoder rejects, as decoding in
    /// software from the restart point would: one that the hardware had already decoded is logged
    /// (its call returned long ago), and if the failed sample itself is rejected its error is this
    /// call's, while the pictures replayed before it are kept for the next output.
    fn fall_back(&mut self, err: CodecError) -> Result<Vec<DecodedFrame>> {
        // The backend never entered a noted reload run (the failing sample is
        // replayed continuously, as a pre-restart rejection requires): restore
        // the snapshots `remember` anticipated with "configured" from the sets
        // adopted before the flush, which are still the effective ones.
        self.reload_at = None;
        self.reload_pending = false;
        if let Some(saved) = self.reload_saved_active.take() {
            if self.reload_restore_seed {
                self.seed_sets = saved.clone();
            }
            self.cra_seed_sets = saved;
        }
        self.reload_restore_seed = false;
        let Some(mut hw) = self.hw.take() else { return Err(err) };
        // A decoder still waiting for its first key frame never made its session (a lazily
        // started VP9 session its first key frame declined): the stream is declined at the
        // start, counted with the factory declines, not a mid-stream failure. A decoder
        // that had started and failed is a fallback, even before its first picture.
        if hw.awaits_keyframe() {
            log::warn!("{} declined to start ({err}); continuing with the software decoder", hw.name());
            filmcraft_codecs::hw::note_hw_declined_because(hw.name(), &self.entry, &err.to_string());
        } else {
            log::warn!("{} failed ({err}); continuing with the software decoder", hw.name());
            filmcraft_codecs::hw::note_hw_fallback_because(hw.name(), &self.entry, &err.to_string());
        }
        for f in hw.flush() {
            if !self.emitted.contains(&f.pts) {
                self.carry.insert(f.pts, f);
            }
        }
        drop(hw);
        let mut sw = filmcraft_codecs::software_video_decoder(&self.entry).map_err(|e| CodecError::Decode(format!("{err}; no software decoder: {e}")))?;
        sw.set_draft(self.draft);
        self.sw = Some(sw);
        let Some(log) = self.log.take() else {
            // Too far from a restart point to replay: the next seek restarts in software.
            self.carry.clear();
            return Err(CodecError::Decode(format!("{err} (continuing in software after the next seek)")));
        };
        let mut frames = Vec::new();
        // Seed the software decoder with the parameter sets hardware last accepted, when
        // they differ from the configured ones it was built from: the sample that carried
        // them may have left the replay log at an IDR reset, and pictures after it (the
        // failing IDR included) must decode with the same sets hardware used.
        if let Some(seed) = self.active_seed() {
            let pts = log.first().map_or(0, LogEntry::pts);
            if let Some(sw) = self.sw.as_mut() {
                match sw.decode(&seed, pts) {
                    Ok(out) => Self::retain_replay(&mut frames, out)?,
                    Err(e) => log::warn!("seeding the software fallback with the active parameter sets: {e}"),
                }
            }
        }
        let mut rejected = None;
        let last = log.len().saturating_sub(1);
        for (i, entry) in log.iter().enumerate() {
            match entry {
                LogEntry::Reload(p) => {
                    // Header-reload marker: hardware restarted at the next sample —
                    // configured sets restored, and stream state started over
                    // (a CRA there is the backend's first picture, its RASL pictures
                    // skipped). Reproduce the restart in the software decoder: drain
                    // the pictures decoded before the boundary (kept, in order),
                    // reset its state, then feed the configured sets. Feeding the
                    // sets alone would leave first-picture state from the retained
                    // pre-flush log and emit a leading picture hardware skipped.
                    if let Some(sw) = self.sw.as_mut() {
                        Self::retain_replay(&mut frames, sw.flush())?;
                        sw.reset();
                        // A reset decoder forgets draft mode (it rebuilds its inner
                        // decoder with draft off); restore it, as at fallback start.
                        sw.set_draft(self.draft);
                    }
                    if let Some(seed) = self.configured_seed()
                        && let Some(sw) = self.sw.as_mut()
                    {
                        match sw.decode(&seed, *p) {
                            Ok(out) => Self::retain_replay(&mut frames, out)?,
                            Err(e) => log::warn!("reloading the configured parameter sets during fallback replay: {e}"),
                        }
                    }
                }
                LogEntry::Sample(s, p) => {
                    let Some(sw) = self.sw.as_mut() else { break };
                    match sw.decode(s, *p) {
                        Ok(out) => Self::retain_replay(&mut frames, out)?,
                        Err(e) if i == last => rejected = Some(e),
                        Err(e) => log::warn!("software replay after the hardware decoder failed: {e}"),
                    }
                }
            }
        }
        self.log = Some(log);
        match rejected {
            None => Ok(self.merge(frames)),
            Some(e) => {
                for f in frames {
                    if !self.emitted.contains(&f.pts) {
                        self.carry.insert(f.pts, f);
                    }
                }
                Err(e)
            }
        }
    }
}

impl VideoDecoder for HybridDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if let Some(sw) = self.sw.as_mut() {
            let frames = sw.decode(sample, pts)?;
            return Ok(self.merge(frames));
        }
        let reload_pending = self.reload_pending;
        self.remember(sample, pts);
        if self.vp9_baseline_pending
            && let StreamInfo::Frame(info) = &mut self.info
            && let Some(p) = info.picture_params(sample)
        {
            info.profile = p.profile;
            info.size = p.size;
            info.bit_depth = p.bit_depth;
            info.subsampling = p.subsampling;
            info.color = Some(p.color);
            self.vp9_baseline_pending = false;
        }
        // A WebM may omit `CodecPrivate`: the sample entry then carries Profile 0 / 8-bit defaults
        // for a Profile 2 / 10-bit stream. Only a decoder still waiting for its first key frame
        // (a lazily set-up session) may replace those defaults with the key frame's own header;
        // once it runs, and for sessions made from the entry up front, later key frames must
        // still be compared with what the session was made for.
        if self.hw.as_ref().is_some_and(|hw| hw.awaits_keyframe()) {
            self.info.absorb_keyframe(sample);
        }
        if self.parameter_sets_changed(sample) {
            return self.fall_back(CodecError::Decode("in-band parameter sets differ from the sample entry".into()));
        }
        if self.guard_reorder && self.info.reorder_grew(sample) {
            return self.fall_back(CodecError::Decode("in-band reorder depth exceeds the configured depth".into()));
        }
        if self.leading_sets_may_desync(sample) {
            return self.fall_back(CodecError::Decode("leading picture carries parameter sets a skipping backend would not feed".into()));
        }
        if reload_pending && self.is_leading_picture(sample) {
            // A skipping backend (NVDEC, Media Foundation, VideoToolbox) returns
            // without feeding a leading picture, so a reloading flush did not
            // take effect at it: adopting its sets or recording the reload marker
            // here would rebuild the active sets from sets hardware never took.
            // Fall back rather than guess whether the backend fed the sample.
            return self.fall_back(CodecError::Decode("leading picture after a header-reloading flush".into()));
        }
        let sets = self.info.parameter_sets_in(sample);
        if !sets.is_empty() {
            Self::adopt(&mut self.active_sets, sets.clone(), &self.info);
        }
        let Some(hw) = self.hw.as_mut() else {
            return Err(CodecError::Decode("no decoder".into()));
        };
        match hw.decode(sample, pts) {
            Ok(out) => {
                // The backend accepted the sample: a reload noted by `remember`
                // really happened at it, so record the marker now.
                self.record_reload(sets);
                filmcraft_codecs::hw::note_hw_frames(out.len());
                self.note_emitted(&out);
                Ok(out)
            }
            Err(e) => self.fall_back(e),
        }
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        if let Some(hw) = self.hw.as_mut() {
            // A backend whose flush reloads the configured parameter sets (NVDEC, Media
            // Foundation) forgets the sets it adopted in band at the flush — but only
            // once it accepts the next sample with the reload. Until then the
            // adopted sets stay effective in the tracker (a backend rejecting that
            // sample before reloading never left them), and the next restart point
            // snapshots the configured sets in anticipation (`remember`), restored
            // by `fall_back` on rejection. The seed snapshots stay: the replay log
            // still starts at the last restart point, and a fallback from it must
            // seed with the sets hardware used there. The reload itself is recorded
            // in the log with the accepted sample, so a replay that retains
            // pre-flush samples switches sets at the same boundary hardware did.
            if hw.flush_reloads_headers() {
                self.reload_pending = true;
            }
            let out = hw.flush();
            filmcraft_codecs::hw::note_hw_frames(out.len());
            self.note_emitted(&out);
            return out;
        }
        let frames = self.sw.as_mut().map(|d| d.flush()).unwrap_or_default();
        let mut out = self.merge(frames);
        out.extend(std::mem::take(&mut self.carry).into_values());
        out
    }

    fn reset(&mut self) {
        if let Some(hw) = self.hw.as_mut() {
            hw.reset();
        }
        if let Some(sw) = self.sw.as_mut() {
            sw.reset();
        }
        self.log = Some(Vec::new());
        self.log_bytes = 0;
        self.last_irap = 0;
        self.emitted.clear();
        self.carry.clear();
        // A deferred VP9 baseline must be re-established from the next run's first key
        // frame: `info` still holds the previous run's parameters, and comparing the new
        // run against them would fall back to software for the rest of the run.
        self.vp9_baseline_pending =
            self.vp9_baseline_deferred && matches!(&self.info, StreamInfo::Frame(i) if i.codec == filmcraft_codecs::hw::FrameCodec::Vp9);
        // The tracker follows the backend reset: every backend forgets its in-band sets
        // at a seek and decodes from the configured ones, exactly like a fresh decoder,
        // so the adopted sets go too. (Retaining them here while the backend restored
        // the configured tables would seed a later software replay with sets no decoder
        // used after the seek.)
        self.active_sets.clear();
        self.seed_sets.clear();
        self.cra_seed_sets.clear();
        self.reload_pending = false;
        self.reload_at = None;
        self.reload_saved_active = None;
        self.reload_restore_seed = false;
    }

    fn name(&self) -> &str {
        match (&self.hw, &self.sw) {
            (Some(hw), _) => hw.name(),
            (None, Some(sw)) => sw.name(),
            (None, None) => "hardware decoder",
        }
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }

    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        if let Some(sw) = self.sw.as_mut() {
            sw.set_draft(on);
        }
    }
}

#[cfg(test)]
mod tests {
    use filmcraft_frame::VideoFrame;

    use super::*;

    fn frame(pts: i64) -> DecodedFrame {
        DecodedFrame { pts, frame: VideoFrame::rgba8(1, 1, vec![0, 0, 0, 255]), draft: false }
    }

    #[test]
    fn adopt_retains_sets_by_type_and_id() {
        use filmcraft_codecs::hw::{NalCodec, NalStreamInfo};
        let info = StreamInfo::Nal(NalStreamInfo {
            codec: NalCodec::Hevc,
            length_size: 4,
            highest_tid: None,
            parameter_sets: Vec::new(),
            coded: (16, 16),
            crop: (0, 0, 16, 16),
            chroma_format_idc: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            interlaced: false,
            profile_idc: 1,
            color: filmcraft_color::ColorInfo::REC709,
            color_assumed: filmcraft_color::ColorAssumed::default(),
            hint_color: None,
            par: (1, 1),
            reorder: 0,
        });
        fn unhex(h: &str) -> Vec<u8> {
            (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
        }
        // Real Replay SPS/PPS (both id 0); the cfg SPS is a different encoding of SPS id 0.
        let sps0 = unhex("420101016000000300b000000300000300b7a001402005a1624b924295a26a02020208000003000800000301e620");
        let sps0_new = unhex("420101016000000300b000000300000300b7a001402005a1624b924da26a02020208000003000800000301e6be100820");
        let pps0 = unhex("4401e077c089");
        let mut active = Vec::new();
        HybridDecoder::adopt(&mut active, vec![sps0.clone(), pps0.clone()], &info);
        // An SPS-only sample replaces the SPS but must not forget the PPS.
        HybridDecoder::adopt(&mut active, vec![sps0_new.clone()], &info);
        assert_eq!(active, vec![pps0.clone(), sps0_new]);
        // A layer-1 PPS (header byte 1 = 0x09) has a different key and must not evict
        // the retained layer-0 PPS.
        let pps0_layer1 = unhex("4409e077c089");
        HybridDecoder::adopt(&mut active, vec![pps0_layer1.clone()], &info);
        assert!(active.contains(&pps0) && active.contains(&pps0_layer1), "both layers retained: {active:02x?}");
        // An unparsable PPS (truncated RBSP: no key) replaces only earlier unkeyed PPS
        // sets; the keyed layer-0 and layer-1 PPSs and the SPS stay.
        let broken_pps = unhex("4401");
        HybridDecoder::adopt(&mut active, vec![broken_pps.clone()], &info);
        assert!(
            active.contains(&pps0) && active.contains(&pps0_layer1) && active.contains(&broken_pps),
            "an unkeyed PPS must not evict keyed sets: {active:02x?}"
        );
        let broken_pps2 = unhex("4401ff");
        HybridDecoder::adopt(&mut active, vec![broken_pps2.clone()], &info);
        assert!(
            active.contains(&pps0) && active.contains(&pps0_layer1) && active.contains(&broken_pps2) && !active.contains(&broken_pps),
            "the latest unkeyed PPS replaces the earlier one: {active:02x?}"
        );
    }

    #[test]
    fn replay_output_has_a_hard_limit() {
        let mut retained = Vec::new();
        HybridDecoder::retain_replay(&mut retained, (0..REPLAY_OUTPUT_MAX as i64).map(frame).collect()).unwrap();

        let err = HybridDecoder::retain_replay(&mut retained, vec![frame(REPLAY_OUTPUT_MAX as i64)]).unwrap_err();
        assert!(err.to_string().contains("too many frames"));
        assert_eq!(retained.len(), REPLAY_OUTPUT_MAX);
    }

    struct StubHwDecoder;

    impl VideoDecoder for StubHwDecoder {
        fn decode(&mut self, _sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
            Ok(vec![frame(pts)])
        }
        fn flush(&mut self) -> Vec<DecodedFrame> {
            Vec::new()
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "stub-hw"
        }
    }

    /// The hardware counters are process-wide: tests that drive a `HybridDecoder` hold this, so
    /// one test's fallback does not show up in another's counter comparison.
    static COUNTERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn counters() -> std::sync::MutexGuard<'static, ()> {
        COUNTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A stand-in hardware decoder that fails every decode: while `pending` it has not made
    /// its session yet (still waiting for its first key frame), as the VA-API VP9 decoder is
    /// until a key frame selects its profile.
    struct Failing {
        pending: bool,
    }

    impl VideoDecoder for Failing {
        fn decode(&mut self, _sample: &[u8], _pts: i64) -> Result<Vec<DecodedFrame>> {
            Err(CodecError::Decode("no session (test)".into()))
        }
        fn flush(&mut self) -> Vec<DecodedFrame> {
            Vec::new()
        }
        fn reset(&mut self) {}
        fn name(&self) -> &str {
            "stand-in hardware"
        }
        fn awaits_keyframe(&self) -> bool {
            self.pending
        }
    }

    fn failing_hybrid(pending: bool) -> HybridDecoder {
        use filmcraft_codecs::hw::{FrameCodec, FrameStreamInfo, StreamInfo};
        use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry, VpcConfig};
        let entry = SampleEntry::video(FourCc(*b"vp09"), CodecConfig::Vp9(VpcConfig { profile: 0, bit_depth: 8, ..Default::default() }), 320, 184);
        let info = FrameStreamInfo::for_tests(FrameCodec::Vp9, 0, 8, (1, 1), (320, 184));
        HybridDecoder::new(Box::new(Failing { pending }), entry, StreamInfo::Frame(info))
    }

    #[test]
    fn a_pending_session_failure_is_declined_not_a_fallback() {
        // A minimal VP9 key frame header (Profile 0, 8-bit, 320x184), as the VA-API
        // pending decoder meets it on its first sample.
        const KEYFRAME: [u8; 14] = [0x82, 0x49, 0x83, 0x42, 0x00, 0x13, 0xF0, 0x0B, 0x72, 0x00, 0x00, 0x00, 0x00, 0x01];
        // Counters are process-wide: snapshot around each case, holding the lock the other
        // tests that drive a HybridDecoder take.
        let _counters = counters();
        let before = filmcraft_codecs::hw::hw_stats();
        let mut pending = failing_hybrid(true);
        let _ = pending.decode(&KEYFRAME, 0);
        let after = filmcraft_codecs::hw::hw_stats();
        assert!(!pending.is_hardware(), "a pending failure switches to software");
        assert!(after.declined > before.declined, "declined at the start: {before:?} -> {after:?}");
        assert_eq!(after.fallbacks, before.fallbacks, "not a mid-stream fallback");

        let before = filmcraft_codecs::hw::hw_stats();
        let mut started = failing_hybrid(false);
        let _ = started.decode(&KEYFRAME, 0);
        let after = filmcraft_codecs::hw::hw_stats();
        assert!(!started.is_hardware(), "a started failure switches to software");
        assert!(after.fallbacks > before.fallbacks, "started failure is a fallback: {before:?} -> {after:?}");
        assert_eq!(after.declined, before.declined, "not a decline");
    }

    fn vp9_keyframe_header(w: u16, h: u16) -> Vec<u8> {
        let wm1 = w - 1;
        let hm1 = h - 1;
        let mut out = vec![0u8; 32];
        out[0] = 0x82;
        out[1] = 0x49;
        out[2] = 0x83;
        out[3] = 0x42;
        out[4] = (wm1 >> 12) as u8;
        out[5] = (wm1 >> 4) as u8;
        out[6] = ((wm1 & 0x0f) << 4) as u8 | (hm1 >> 12) as u8;
        out[7] = (hm1 >> 4) as u8;
        out[8] = ((hm1 & 0x0f) << 4) as u8;
        // header_size_in_bytes = 1 (bits 96..112 -> bytes 12..14)
        out[13] = 1;
        out
    }

    #[test]
    fn deferred_vp9_baseline_accepts_first_keyframe_and_catches_later_change() {
        let _counters = counters();
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info).defer_vp9_baseline();

        let kf64 = vp9_keyframe_header(64, 64);
        hybrid.decode(&kf64, 0).unwrap();
        assert!(hybrid.is_hardware(), "first keyframe should establish baseline without software fallback");

        let kf32 = vp9_keyframe_header(32, 32);
        hybrid.decode(&kf32, 1).unwrap();
        assert!(!hybrid.is_hardware(), "later keyframe with different dimensions should trigger software fallback");
    }

    #[test]
    fn deferred_vp9_baseline_is_reestablished_after_reset() {
        let _counters = counters();
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info).defer_vp9_baseline();

        hybrid.decode(&vp9_keyframe_header(64, 64), 0).unwrap();
        assert!(hybrid.is_hardware(), "first run establishes its baseline");
        hybrid.reset();
        hybrid.decode(&vp9_keyframe_header(32, 32), 1).unwrap();
        assert!(hybrid.is_hardware(), "after a reset the next run re-establishes its baseline instead of comparing against the previous run");
    }

    #[test]
    fn vp9_entry_based_decoder_keeps_the_entry_baseline() {
        let _counters = counters();
        // Without deferral (Media Foundation: its session was made from the entry) a first key
        // frame disagreeing with the entry in size is a change it cannot handle: software.
        let entry = filmcraft_isobmff::SampleEntry::video(
            filmcraft_isobmff::FourCc(*b"vp09"),
            filmcraft_isobmff::CodecConfig::Vp9(filmcraft_isobmff::VpcConfig::default()),
            32,
            32,
        );
        let info = filmcraft_codecs::hw::FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        let mut hybrid = HybridDecoder::new(Box::new(StubHwDecoder), entry, info);

        hybrid.decode(&vp9_keyframe_header(64, 64), 0).unwrap();
        assert!(!hybrid.is_hardware(), "first keyframe disagreeing with the entry should trigger software fallback");
    }
}
