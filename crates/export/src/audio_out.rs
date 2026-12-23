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
use std::sync::atomic::Ordering;

use filmcraft_audio_dsp::channels::{Layout, Mixdown};
use filmcraft_audio_dsp::effects::Limiter;
use filmcraft_audio_dsp::{AudioEffect, LoudnessMeter};
use filmcraft_project::{ItemId, Project, Sequence};
use filmcraft_render::SourceProvider;
use filmcraft_render::audio::to_layout;
use filmcraft_render::mix_states::MixStates;
use filmcraft_time::TimeRange;

use crate::mix_store::MixStore;
use crate::{ExportError, ExportSettings, PoisonError, Progress, Result, Step};

/// What loudness normalization measured and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct LoudnessReport {
    pub measured_lufs: f64,
    /// Applied gain before the limiter, including bounded loudness correction.
    pub gain_db: f64,
}

/// A loudness pass under way ([`AudioOut::measure_step`]).
struct Measuring {
    /// The first sample of the range, which every pass over it starts from.
    start: i64,
    /// What the current pass has measured so far.
    meter: LoudnessMeter,
    /// The store the first pass writes the mix to.
    filling: Option<MixStore>,
    /// `None` during the first pass, which measures the mix as it is.
    trial: Option<Trial>,
}

/// The search for the gain that brings the *limited* signal to the target: limiting changes the
/// integrated loudness, so the actual limited signal is measured and its INPUT gain refined; the
/// peak ceiling remains in force on every pass. Four trials and at most 9 dB of extra drive bound
/// both work and compression.
struct Trial {
    /// Integrated loudness of the mix as it is.
    measured: f64,
    /// The gain being tried (dB).
    gain: f64,
    best_gain: f64,
    best_error: f64,
    /// What the trial before this one reached.
    previous: Option<f64>,
    /// Trials left, with this one.
    left: u32,
}

impl Trial {
    fn new(measured: f64, gain: f64) -> Self {
        Self { measured, gain, best_gain: gain, best_error: f64::INFINITY, previous: None, left: 4 }
    }

    /// The gain to try after this one `achieved` its loudness; `None` ends the search.
    fn next(&mut self, achieved: f64, target: f64) -> Option<f64> {
        if !achieved.is_finite() {
            return None;
        }
        let error = target - achieved;
        if error.abs() < self.best_error {
            self.best_error = error.abs();
            self.best_gain = self.gain;
        }
        // Stop on convergence or a ceiling-limited plateau. An impossible target
        // must not cause unbounded passes or ever bypass the limiter.
        if error.abs() <= 0.1 || self.previous.is_some_and(|last| (achieved - last).abs() < 0.02) {
            return None;
        }
        self.previous = Some(achieved);
        self.gain += error.clamp(-3.0, 3.0);
        self.left = self.left.saturating_sub(1);
        (self.left > 0).then_some(self.gain)
    }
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
    pub loudness: Option<LoudnessReport>,
    /// The completed mix of the range, once the first measuring pass has written it.
    store: Option<MixStore>,
    /// The loudness pass, while it runs.
    measuring: Option<Measuring>,
    /// Where the sequence's effects stand after the last block mixed. This output's own, so that what
    /// plays between its blocks changes nothing in it.
    states: MixStates,
    /// See [`Self::set_waits`].
    waits: bool,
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
            loudness: None,
            store: None,
            measuring: None,
            states: MixStates::default(),
            waits: true,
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

    /// Whether a block that is still loading is asked for again (the default). All its sound is then
    /// read before any of it is mixed, so the sequence's effects stay as they were
    /// ([`MixStates::loaded`]); an export that never comes back for a block has no
    /// use for reading everything twice.
    pub fn set_waits(&mut self, on: bool) {
        self.waits = on;
    }

    /// The whole loudness pass at once.
    #[cfg(test)]
    pub fn measure(&mut self, settings: &ExportSettings, sources: &dyn SourceProvider, cancel: &dyn Fn() -> bool) -> Result<()> {
        while !self.measure_block(settings, sources, cancel)? {}
        Ok(())
    }

    /// Advance the loudness pass of an export: `None` once it is over (at once when loudness is not
    /// normalized) and `progress.loudness` says what it found.
    pub fn measure_step(&mut self, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Option<Step>> {
        if !self.measure_block(settings, sources, &|| progress.cancel.load(Ordering::Relaxed))? {
            return Ok(Some(if filmcraft_media::pending::take() { Step::Pending } else { Step::Progress }));
        }
        *progress.loudness.lock().unwrap_or_else(PoisonError::into_inner) = self.loudness;
        Ok(None)
    }

    /// One second of the loudness pass: measure the integrated loudness of the whole range, then
    /// set the gain that brings it to the target. Whether the pass is over. A block that is still
    /// loading ([`Self::pull`]) is measured by the next call. `cancel` is polled once.
    fn measure_block(&mut self, settings: &ExportSettings, sources: &dyn SourceProvider, cancel: &dyn Fn() -> bool) -> Result<bool> {
        let ln = &settings.effects.loudness;
        if !ln.enabled || self.loudness.is_some() {
            return Ok(true);
        }
        let mut pass = match self.measuring.take() {
            Some(pass) => pass,
            None => Measuring { start: self.out, meter: self.meter(), filling: self.new_store(), trial: None },
        };
        if cancel() {
            self.store = None;
            self.rewind(pass.start, 0.0);
            return Err(ExportError::Cancelled);
        }
        let until = self.out.saturating_add(self.sr as i64).min(self.end);
        if until > self.out {
            let block = match pass.trial {
                Some(_) => self.limited(until, sources),
                // live: the store being filled is not readable yet
                None => self.mix_live(self.out, (until - self.out) as usize, sources),
            };
            let Some(block) = block else {
                self.measuring = Some(pass);
                return Ok(false);
            };
            pass.meter.process(&block.iter().map(Vec::as_slice).collect::<Vec<_>>());
            if pass.trial.is_none() && pass.filling.as_mut().is_some_and(|s| s.append(&block).is_err()) {
                pass.filling = None;
            }
            self.out = until;
        }
        if self.out < self.end {
            self.measuring = Some(pass);
            return Ok(false);
        }
        let loudness = pass.meter.integrated();
        let (gain, trial) = match pass.trial.take() {
            Some(mut trial) => (trial.next(loudness, ln.target_lufs), trial),
            None => {
                self.store = pass.filling.take().and_then(|mut s| s.finish().is_ok().then_some(s));
                let trial = Trial::new(loudness, filmcraft_audio_dsp::normalize_gain_db(loudness, ln.target_lufs));
                ((loudness.is_finite() && ln.target_lufs.is_finite()).then_some(trial.gain), trial)
            }
        };
        let Some(gain) = gain else {
            self.rewind(pass.start, trial.best_gain);
            self.loudness = Some(LoudnessReport { measured_lufs: trial.measured, gain_db: trial.best_gain });
            return Ok(true);
        };
        self.rewind(pass.start, gain);
        self.measuring = Some(Measuring { meter: self.meter(), trial: Some(trial), ..pass });
        Ok(false)
    }

    fn meter(&self) -> LoudnessMeter {
        LoudnessMeter::new(self.sr as f64, self.channels)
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
    /// on L and R; 5.1 is in L, R, C, LFE, Ls, Rs order. `None`, with [`filmcraft_media::pending`]
    /// marked, when some of it is still loading.
    fn mix(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        if let Some(store) = &self.store {
            // a failed read falls back to mixing live for just this call (the same samples
            // wherever the sources do not depend on request boundaries: see the module docs)
            if let Ok(buf) = store.read(pos, n) {
                return Some(buf);
            }
        }
        self.mix_live(pos, n, sources)
    }

    /// [`Self::mix`] straight from the sequence.
    fn mix_live(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        let real = (self.end - pos).clamp(0, n as i64) as usize;
        let out_ch = if self.channels == 6 { 6 } else { 2 };
        let mut st = if real > 0 {
            let layout = Layout::from_channels(out_ch);
            let (mix, deferred) = filmcraft_media::pending::watch(|| {
                let ready = !self.waits || self.states.loaded(&self.project, &self.seq, pos, real, sources);
                ready.then(|| to_layout(self.states.mix(&self.project, &self.seq, pos, real, sources), layout, Mixdown::FrontRear))
            });
            let Some(mix) = mix.filter(|_| !deferred) else {
                filmcraft_media::pending::mark();
                return None;
            };
            mix.channels
        } else {
            vec![Vec::new(); out_ch]
        };
        st.resize(out_ch, Vec::new());
        for c in st.iter_mut() {
            c.resize(n, 0.0);
        }
        Some(if self.channels == 1 { vec![st[0].iter().zip(&st[1]).map(|(l, r)| 0.5 * (l + r)).collect()] } else { st })
    }

    /// Output samples up to `until` (exclusive), planar; None when there is nothing new, or when
    /// some of them are still loading. [`filmcraft_media::pending`] is marked then and nothing has
    /// moved: the same call later gives the samples this one would have.
    pub fn pull(&mut self, until: i64, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        let buf = self.limited(until, sources)?;
        if self.out >= self.end {
            // delivery is done: free the temporary file now
            self.store = None;
        }
        Some(buf)
    }

    /// [`Self::pull`] for a pass that goes over the range again.
    fn limited(&mut self, until: i64, sources: &dyn SourceProvider) -> Option<Vec<Vec<f32>>> {
        let until = until.min(self.end);
        if until <= self.out {
            return None;
        }
        let want_in = until + self.latency;
        let n_in = (want_in - self.next_in).max(0) as usize;
        let mut buf = self.mix(self.next_in, n_in, sources)?;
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
        Some(buf)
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
