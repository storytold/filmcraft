//! The export audio path: the sequence mix at the output sample rate, folded to the output
//! channel count, with Export ▸ Effects ▸ Loudness Normalization (a BS.1770-4 measuring pass over
//! the export range, then bounded gain refinement through a look-ahead true-peak limiter).
//!
//! The limiter's look-ahead delays its output; [`AudioOut`] mixes that many samples ahead (silence
//! past the end of the range) and drops the first ones, so the exported audio stays aligned with
//! the picture and exactly as long as the range.
//!
//! The measuring passes differ only in gain and limiter, so the range is mixed once: the first
//! pass streams the folded mix to a temporary [`MixStore`] file and every later mix reads it back.
//! If the file cannot be created, written or read, that mix is done live. Live and stored samples
//! are identical where the sources do not depend on where a request starts; speed-changed clips,
//! media resampled by some readers, nested sequences at another rate and lossy decoders primed
//! after a seek can differ by a rounding step or a fraction of a sample.

use std::sync::Arc;

use filmcraft_audio_dsp::AudioEffect;
use filmcraft_audio_dsp::effects::Limiter;
use filmcraft_project::{ItemId, Project, Sequence};
use filmcraft_render::SourceProvider;
use filmcraft_time::TimeRange;

use crate::mix_store::MixStore;
use crate::{ExportError, ExportSettings, Result};

/// What loudness normalization measured and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct LoudnessReport {
    pub measured_lufs: f64,
    /// Applied gain before the limiter, including bounded loudness correction.
    pub gain_db: f64,
}

pub(crate) struct AudioOut {
    project: Arc<Project>,
    /// The sequence with the output sample rate.
    seq: Sequence,
    pub sr: u32,
    pub channels: usize,
    gain: f32,
    limiter: Option<Limiter>,
    latency: i64,
    /// Next sample to mix (runs `latency` ahead of `out`).
    next_in: i64,
    /// Next sample handed out.
    pub out: i64,
    /// End of the range (samples); input past it is silence.
    end: i64,
    total: u64,
    layout_checked: bool,
    pub loudness: Option<LoudnessReport>,
    /// The completed mix of the range, once the first measuring pass has written it.
    store: Option<MixStore>,
    /// True while measuring passes re-pull the range: the store must outlive their ends.
    measuring: bool,
    #[cfg(test)]
    store_enabled: bool,
    #[cfg(test)]
    store_dir: Option<std::path::PathBuf>,
}

impl AudioOut {
    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Result<Self> {
        let q = project.sequence(seq).ok_or(ExportError::NoSequence)?;
        let r = settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
        let mut seq = q.clone();
        seq.settings.sample_rate = r.sample_rate;
        let sr = r.sample_rate;
        let start = range.start.to_units_floor(sr as i64);
        let end = range.end().to_units_floor(sr as i64);
        let ln = &settings.effects.loudness;
        let limiter = ln.enabled.then(|| {
            let mut l = Limiter::new(sr as f32, r.channels as usize);
            l.set_param("ceiling", ln.true_peak_dbtp.clamp(-24.0, 0.0) as f32);
            l.set_param("true_peak", 1.0);
            l.set_param("release", 80.0);
            l.reset();
            l
        });
        let latency = limiter.as_ref().map(|l| l.latency() as i64).unwrap_or(0);
        Ok(AudioOut {
            project,
            seq,
            sr,
            channels: r.channels as usize,
            gain: 1.0,
            limiter,
            latency,
            next_in: start,
            out: start,
            end,
            total: u64::try_from(end.saturating_sub(start)).unwrap_or(0),
            layout_checked: false,
            loudness: None,
            store: None,
            measuring: false,
            #[cfg(test)]
            store_enabled: true,
            #[cfg(test)]
            store_dir: None,
        })
    }

    /// Test switch: mix live in every pass, as before the store existed.
    #[cfg(test)]
    pub fn disable_store(&mut self) {
        self.store_enabled = false;
    }

    /// Test switch: where the store file goes instead of the system temporary directory.
    #[cfg(test)]
    pub fn set_store_dir(&mut self, dir: std::path::PathBuf) {
        self.store_dir = Some(dir);
    }

    fn new_store(&self) -> Option<MixStore> {
        #[cfg(test)]
        {
            if !self.store_enabled {
                return None;
            }
            MixStore::create(self.out, self.channels, self.store_dir.as_deref())
        }
        #[cfg(not(test))]
        MixStore::create(self.out, self.channels, None)
    }

    /// Refuse unknown eight-channel speaker assignments before writing a 7.1 export.
    /// Mono/stereo picks and an explicit Modify Audio Channels → 7.1 interpretation are valid.
    pub fn validate_source_layouts(&mut self, sources: &dyn SourceProvider) -> Result<()> {
        if self.layout_checked || self.channels != 8 {
            return Ok(());
        }
        fn check(project: &Project, sequence: &Sequence, sources: &dyn SourceProvider, depth: u32, range: filmcraft_time::TimeRange) -> Result<()> {
            if depth > filmcraft_render::MAX_NEST_DEPTH {
                return Ok(());
            }
            for (item, overlap) in filmcraft_render::mixer::audio_source_items(sequence, range) {
                if let Some(nested) = project.sequence(item.item) {
                    if depth >= filmcraft_render::MAX_NEST_DEPTH {
                        continue;
                    }
                    {
                        let nested = if nested.multicam.is_some() {
                            std::borrow::Cow::Owned(nested.with_angle_audio(item.multicam_angle(nested)))
                        } else {
                            std::borrow::Cow::Borrowed(nested)
                        };
                        let source_range = filmcraft_render::audio::nested_audio_source_range(item, overlap, &nested);
                        check(project, &nested, sources, depth + 1, source_range)?;
                    }
                    continue;
                }
                let Some(source) = sources.source(item.item) else { continue };
                let Some(info) = source.info().audio_streams.get(item.audio_stream) else { continue };
                if info.channels != 8 || matches!(item.source_channels.len(), 1 | 2) {
                    continue;
                }
                let explicit = project
                    .resolve_media(item.item)
                    .and_then(|(_, media, _)| media.interpret.audio_channels.as_ref())
                    .is_some_and(|mapping| mapping.format == filmcraft_project::AudioChannels::Surround71);
                // A decoder mask labels the original order. Only an explicit 7.1 assignment
                // gives speaker meaning to a reordered Adaptive selection.
                let reordered_eight = item.source_channels.len() == 8 && !item.source_channels.iter().copied().eq(0..8);
                if !explicit && (reordered_eight || source.audio_channel_mask(item.audio_stream) != Some(filmcraft_media::SPEAKER_MASK_7_1)) {
                    return Err(ExportError::Unsupported(format!(
                        "{} has eight channels with an unknown speaker layout; choose a 7.1 mapping in Modify Audio Channels before exporting 7.1",
                        source.info().name
                    )));
                }
            }
            Ok(())
        }
        let range = filmcraft_time::TimeRange::from_bounds(
            filmcraft_time::Tick::from_units(self.out, i64::from(self.sr)),
            filmcraft_time::Tick::from_units(self.end, i64::from(self.sr)),
        );
        check(&self.project, &self.seq, sources, 0, range)?;
        // A deferred source has not supplied its topology yet. Cache only a complete pass;
        // the stepped job observes the pending flag and retries before rendering or writing.
        self.layout_checked = !filmcraft_media::pending::is_set();
        Ok(())
    }

    /// The loudness pass: measure the integrated loudness of the whole range and set the gain
    /// that brings it to the target. `cancel` is polled between chunks.
    pub fn measure(&mut self, settings: &ExportSettings, sources: &dyn SourceProvider, cancel: &dyn Fn() -> bool) -> Result<()> {
        self.validate_source_layouts(sources)?;
        if filmcraft_media::pending::is_set() {
            return Ok(());
        }
        let ln = &settings.effects.loudness;
        if !ln.enabled {
            return Ok(());
        }
        let mut meter = filmcraft_audio_dsp::LoudnessMeter::new(self.sr as f64, self.channels);
        let mut pos = self.out;
        self.store = None;
        let mut store = if pos < self.end { self.new_store() } else { None };
        while pos < self.end {
            if cancel() {
                return Err(ExportError::Cancelled);
            }
            let n = (self.end - pos).min(self.sr as i64) as usize;
            // live: the store being filled is not readable yet
            let buf = self.mix_live(pos, n, sources);
            if store.as_mut().is_some_and(|s| s.append(&buf).is_err()) {
                store = None;
            }
            let refs: Vec<&[f32]> = buf.iter().map(Vec::as_slice).collect();
            meter.process(&refs);
            pos += n as i64;
        }
        if store.as_mut().is_some_and(|s| s.finish().is_err()) {
            store = None;
        }
        self.store = store;
        self.measuring = true;
        let measured = meter.integrated();
        let gain_db = filmcraft_audio_dsp::normalize_gain_db(measured, ln.target_lufs);
        // Limiting changes integrated loudness. Measure the actual limited signal and
        // refine its INPUT gain; the peak ceiling remains in force on every pass.
        // Four trials and at most 9 dB of extra drive bound both work and compression.
        let start = self.out;
        let mut trial_gain = gain_db;
        let mut best_gain = gain_db;
        let mut best_error = f64::INFINITY;
        let mut previous = None;
        if measured.is_finite() && ln.target_lufs.is_finite() {
            for _ in 0..4 {
                self.rewind(start, trial_gain);
                let mut limited = filmcraft_audio_dsp::LoudnessMeter::new(self.sr as f64, self.channels);
                while self.out < self.end {
                    if cancel() {
                        self.measuring = false;
                        self.store = None;
                        self.rewind(start, best_gain);
                        return Err(ExportError::Cancelled);
                    }
                    let until = self.out.saturating_add(self.sr as i64).min(self.end);
                    if let Some(buf) = self.pull(until, sources) {
                        let refs: Vec<&[f32]> = buf.iter().map(Vec::as_slice).collect();
                        limited.process(&refs);
                    }
                }
                let achieved = limited.integrated();
                if !achieved.is_finite() {
                    break;
                }
                let error = ln.target_lufs - achieved;
                if error.abs() < best_error {
                    best_error = error.abs();
                    best_gain = trial_gain;
                }
                // Stop on convergence or a ceiling-limited plateau. An impossible target
                // must not cause unbounded passes or ever bypass the limiter.
                if error.abs() <= 0.1 || previous.is_some_and(|last: f64| (achieved - last).abs() < 0.02) {
                    break;
                }
                previous = Some(achieved);
                trial_gain += error.clamp(-3.0, 3.0);
            }
        }
        self.measuring = false;
        self.rewind(start, best_gain);
        self.loudness = Some(LoudnessReport { measured_lufs: measured, gain_db: best_gain });
        Ok(())
    }

    /// Restore the output cursor and limiter history between measuring passes and delivery.
    fn rewind(&mut self, start: i64, gain_db: f64) {
        self.out = start;
        self.next_in = start;
        self.gain = 10f64.powf(gain_db / 20.0) as f32;
        if let Some(limiter) = self.limiter.as_mut() {
            limiter.reset();
        }
    }

    /// Mix `n` samples from `pos`, folded to the output channels (silence past the range end).
    /// Stereo output of a 5.1 Mix is the ITU-R BS.775 downmix; 5.1 output of a stereo Mix places it
    /// on L and R; 5.1 is in L, R, C, LFE, Ls, Rs order.
    fn mix(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Vec<Vec<f32>> {
        if let Some(store) = &self.store {
            // a failed read falls back to mixing live for just this call (the same samples
            // wherever the sources do not depend on request boundaries: see the module docs)
            if let Ok(buf) = store.read(pos, n) {
                return buf;
            }
        }
        self.mix_live(pos, n, sources)
    }

    /// [`Self::mix`] straight from the sequence.
    fn mix_live(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Vec<Vec<f32>> {
        let real = (self.end - pos).clamp(0, n as i64) as usize;
        let out_ch = if matches!(self.channels, 6 | 8) { self.channels } else { 2 };
        let mut st = if real > 0 {
            let layout = filmcraft_audio_dsp::channels::Layout::from_channels(out_ch);
            filmcraft_render::audio::mix_sequence_layout(
                &self.project,
                &self.seq,
                pos,
                real,
                sources,
                layout,
                filmcraft_audio_dsp::channels::Mixdown::FrontRear,
            )
            .channels
        } else {
            vec![Vec::new(); out_ch]
        };
        st.resize(out_ch, Vec::new());
        for c in st.iter_mut() {
            c.resize(n, 0.0);
        }
        if self.channels == 1 { vec![st[0].iter().zip(&st[1]).map(|(l, r)| 0.5 * (l + r)).collect()] } else { st }
    }

    /// Output samples up to `until` (exclusive), planar; None when there is nothing new.
    pub fn pull(&mut self, until: i64, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        let until = until.min(self.end);
        if until <= self.out {
            return None;
        }
        let want_in = until + self.latency;
        let n_in = (want_in - self.next_in).max(0) as usize;
        let mut buf = self.mix(self.next_in, n_in, sources);
        // the first call also fills the limiter's look-ahead
        let drop = (self.latency - (self.next_in - self.out)).clamp(0, n_in as i64) as usize;
        self.next_in = want_in;
        if self.gain != 1.0 {
            buf.iter_mut().for_each(|c| c.iter_mut().for_each(|s| *s *= self.gain));
        }
        if let Some(l) = self.limiter.as_mut() {
            let mut refs: Vec<&mut [f32]> = buf.iter_mut().map(Vec::as_mut_slice).collect();
            l.process(&mut refs);
        }
        let n_out = (until - self.out) as usize;
        for c in buf.iter_mut() {
            c.drain(..drop.min(c.len()));
            c.resize(n_out, 0.0);
        }
        self.out = until;
        if self.out >= self.end && !self.measuring {
            // delivery is done: free the temporary file now
            self.store = None;
        }
        Some(buf)
    }

    /// Total presentation samples, unchanged after mixing has advanced the cursor.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Output samples still to come (per channel).
    pub fn remaining(&self) -> u64 {
        u64::try_from(self.end.saturating_sub(self.out)).unwrap_or(0)
    }

    /// Everything still to come (to the end of the range).
    pub fn rest(&mut self, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        self.pull(self.end, sources)
    }
}

/// Interleave planar samples.
pub(crate) fn interleave(planar: &[Vec<f32>]) -> Vec<f32> {
    let n = planar.first().map_or(0, Vec::len);
    let mut out = Vec::with_capacity(n * planar.len());
    for i in 0..n {
        for c in planar {
            out.push(c.get(i).copied().unwrap_or(0.0));
        }
    }
    out
}

#[cfg(test)]
mod bounds_tests {
    #[test]
    fn ragged_audio_planes_keep_channel_positions_without_panicking() {
        assert_eq!(super::interleave(&[vec![1.0, 2.0], vec![3.0]]), vec![1.0, 3.0, 2.0, 0.0]);
        assert!(super::interleave(&[]).is_empty());
    }
}
