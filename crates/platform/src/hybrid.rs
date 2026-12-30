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
pub struct HybridDecoder {
    hw: Option<Box<dyn VideoDecoder>>,
    sw: Option<Box<dyn VideoDecoder>>,
    entry: SampleEntry,
    info: StreamInfo,
    /// VP8 skip decisions depend on the headers already accepted by the hardware.
    vp8_headers: Option<Box<craft_video::vp8::HeaderTracker>>,
    draft: bool,
    /// Samples (and pts) since the last restart point; `None` once the bound was passed.
    log: Option<Vec<(Vec<u8>, i64)>>,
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
            vp8_headers: matches!(&info, StreamInfo::Frame(i) if i.codec == filmcraft_codecs::hw::FrameCodec::Vp8).then(Box::default),
            info,
            draft: false,
            log: Some(Vec::new()),
            log_bytes: 0,
            last_irap: 0,
            emitted: BTreeSet::new(),
            carry: BTreeMap::new(),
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

    /// Whether the hardware decoder is still in use (false after a fallback).
    pub fn is_hardware(&self) -> bool {
        self.hw.is_some()
    }

    fn remember(&mut self, sample: &[u8], pts: i64) {
        if self.info.is_irap(sample) {
            // An HEVC CRA keeps the previous restart point: replaying from the CRA itself would
            // treat it as a first picture and drop its RASL pictures, which the hardware decodes.
            let cra = self.info.keeps_previous_restart(sample);
            match self.log.as_mut() {
                Some(log) if cra => {
                    log.drain(..self.last_irap.min(log.len()));
                    self.log_bytes = log.iter().map(|s| s.0.len()).sum();
                }
                _ => {
                    self.log = Some(Vec::new());
                    self.log_bytes = 0;
                }
            }
            self.last_irap = self.log.as_ref().map_or(0, Vec::len);
        }
        let Some(log) = self.log.as_mut() else { return };
        self.log_bytes = self.log_bytes.saturating_add(sample.len());
        if log.len() >= LOG_MAX_SAMPLES || self.log_bytes > LOG_MAX_BYTES {
            self.log = None;
            return;
        }
        log.push((sample.to_vec(), pts));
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
        let mut rejected = None;
        let last = log.len().saturating_sub(1);
        for (i, (s, p)) in log.iter().enumerate() {
            let Some(sw) = self.sw.as_mut() else { break };
            match sw.decode(s, *p) {
                Ok(out) => Self::retain_replay(&mut frames, out)?,
                Err(e) if i == last => rejected = Some(e),
                Err(e) => log::warn!("software replay after the hardware decoder failed: {e}"),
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
        let Some(hw) = self.hw.as_mut() else {
            return Err(CodecError::Decode("no decoder".into()));
        };
        match hw.decode(sample, pts) {
            Ok(out) => {
                if let Some(headers) = &mut self.vp8_headers
                    && headers.observe(sample).is_err()
                {
                    // Hardware accepted a header we could not track. Wait for a new key frame.
                    headers.reset();
                }
                filmcraft_codecs::hw::note_hw_frames(out.len());
                self.note_emitted(&out);
                Ok(out)
            }
            Err(e) => self.fall_back(e),
        }
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        if let Some(hw) = self.hw.as_mut() {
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
        if let Some(headers) = &mut self.vp8_headers {
            headers.reset();
        }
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
        if let Some(headers) = &self.vp8_headers {
            // After replay the software decoder has its own reference and entropy state.
            return self.sw.as_ref().map_or_else(|| headers.is_disposable(sample), |sw| sw.is_disposable(sample));
        }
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

    #[test]
    fn vp8_skips_only_with_current_header_state_in_hardware_and_after_fallback() {
        use filmcraft_codecs::hw::FrameStreamInfo;
        use filmcraft_isobmff::{CodecConfig, FourCc};

        let _counters = counters();
        let fourcc = FourCc(*b"vp08");
        let entry = SampleEntry::video(fourcc, CodecConfig::Unknown { fourcc, raw: Vec::new() }, 16, 16);
        let info = FrameStreamInfo::from_entry(&entry).unwrap().unwrap();
        // RFC 6386 §9: one macroblock, a 64-byte control partition and zero tokens.
        // The inter frame refreshes no reference buffers or probabilities.
        let mut key = vec![0x10, 0x08, 0, 0x9d, 1, 0x2a, 16, 0, 16, 0];
        key.resize(10 + 64 + 32, 0);
        let mut inter = vec![0x11, 0x08, 0];
        inter.resize(3 + 64 + 32, 0);

        let mut decoder = HybridDecoder::new(Box::new(StubHwDecoder), entry, info);
        assert!(!decoder.is_disposable(&inter));
        decoder.decode(&key, 0).unwrap();
        assert!(decoder.is_hardware());
        assert!(decoder.is_disposable(&inter));
        assert!(!decoder.is_disposable(&key));
        // Hardware accepted a sample whose header the tracker cannot read.
        decoder.decode(&inter[..4], 1).unwrap();
        assert!(!decoder.is_disposable(&inter));
        decoder.decode(&key, 2).unwrap();
        assert!(decoder.is_disposable(&inter));
        decoder.reset();
        assert!(!decoder.is_disposable(&inter));

        decoder.hw = Some(Box::new(Failing { pending: false }));
        decoder.decode(&key, 3).unwrap();
        assert!(!decoder.is_hardware());
        assert!(decoder.is_disposable(&inter));
        decoder.reset();
        assert!(!decoder.is_disposable(&inter));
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
