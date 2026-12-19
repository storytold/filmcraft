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
use filmcraft_render::audio::CheckedRead;
use filmcraft_time::TimeRange;

use crate::mix_store::MixStore;
use crate::{ExportError, ExportSettings, Result};

/// A source audio read failure during the export mix: the export refuses the file rather than
/// delivering a silent window where the clip's sound should be. A cancelled read stays a cancel.
fn audio_error(e: filmcraft_media::MediaError) -> ExportError {
    match e {
        filmcraft_media::MediaError::Cancelled => ExportError::Cancelled,
        other => ExportError::Decode(other.to_string()),
    }
}

/// What loudness normalization measured and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct LoudnessReport {
    pub measured_lufs: f64,
    /// Applied gain before the limiter, including bounded loudness correction.
    pub gain_db: f64,
}

/// A measurement interrupted by a deferred read, kept so the retry resumes where it stopped
/// instead of re-reading the whole range (a browser export of a range larger than the web
/// reader's chunk cache could otherwise never finish: every restart misses again).
struct MeasureState {
    /// Next sample the raw pass still has to measure.
    pos: i64,
    meter: filmcraft_audio_dsp::LoudnessMeter,
    /// The mix store written so far by the raw pass (`None` when it could not be created or
    /// failed) — carried across deferrals like the meter.
    store: Option<MixStore>,
    trials: Option<TrialState>,
}

struct TrialState {
    start: i64,
    measured: f64,
    trial_gain: f64,
    best_gain: f64,
    best_error: f64,
    previous: Option<f64>,
    done: u8,
    /// The running limited meter of the trial in progress; a deferred chunk is rolled back
    /// before it is fed to it, so the trial resumes at that chunk.
    limited: Option<filmcraft_audio_dsp::LoudnessMeter>,
}

/// Where delivery had got to before a batch pull, so a batch that hits a deferred (still
/// loading) read can be rewound and re-read on the retry instead of losing that audio.
pub(crate) struct DeliverySnapshot {
    out: i64,
    next_in: i64,
    gain: f32,
    limiter: Option<Limiter>,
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
    /// True while measuring passes re-pull the range: the store must outlive their ends.
    measuring: bool,
    /// An unfinished measurement kept across a deferred read, so the retry resumes at the
    /// deferred chunk instead of re-reading (and re-mixing) the whole range.
    measure_state: Option<MeasureState>,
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
            measuring: false,
            measure_state: None,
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

    /// The loudness pass: measure the integrated loudness of the whole range and set the gain
    /// that brings it to the target. `cancel` is polled between chunks. Returns whether the
    /// measurement is complete: `false` when a read was deferred (the mix covered silence where
    /// media is still loading). The pass is resumable: the meter, cursor and stored mix (and,
    /// for the limited trials, the trial meter and limiter state) are kept in
    /// `measure_state`, so a retry continues at the deferred chunk instead of re-reading the
    /// range — a browser export larger than the web reader's chunk cache could otherwise
    /// never finish, every restart missing the chunks it evicted. The stepped caller retries
    /// via the pending mark; blocking callers must refuse delivery instead of exporting with
    /// the initial gain.
    pub fn measure(&mut self, settings: &ExportSettings, sources: &dyn SourceProvider, cancel: &dyn Fn() -> bool) -> Result<bool> {
        // Consume any mark left by an earlier job on this thread (mirrors the stepped
        // caller's entry take): otherwise a loudness-disabled measure returns with it
        // still set, and delivery refuses a clean first pull as still-loading.
        let _ = filmcraft_media::pending::take();
        let ln = &settings.effects.loudness;
        if !ln.enabled {
            return Ok(true);
        }
        let mut state = self.measure_state.take().unwrap_or_else(|| MeasureState {
            pos: self.out,
            meter: filmcraft_audio_dsp::LoudnessMeter::new(self.sr as f64, self.channels),
            store: if self.out < self.end { self.new_store() } else { None },
            trials: None,
        });
        if state.trials.is_none() {
            // The raw measuring pass, resumed where the last deferred read stopped it.
            self.store = None;
            while state.pos < self.end {
                if cancel() {
                    // A cancelled measurement is abandoned, not resumed: dropping `state`
                    // drops the store file with it.
                    return Err(ExportError::Cancelled);
                }
                let n = (self.end - state.pos).min(self.sr as i64) as usize;
                // live: the store being filled is not readable yet
                let CheckedRead::Ready(buf) = self.mix_live(state.pos, n, sources)? else {
                    // The deferred chunk contributes nothing: the meter, the stored mix and
                    // the cursor stay as they were before it, and the retry reads it again.
                    // `pending` is left marked for the stepped caller's existing retry.
                    self.measure_state = Some(state);
                    return Ok(false);
                };
                if state.store.as_mut().is_some_and(|s| s.append(&buf).is_err()) {
                    state.store = None;
                }
                let refs: Vec<&[f32]> = buf.iter().map(Vec::as_slice).collect();
                state.meter.process(&refs);
                state.pos += n as i64;
            }
            if state.store.as_mut().is_some_and(|s| s.finish().is_err()) {
                state.store = None;
            }
            self.store = state.store.take();
            let measured = state.meter.integrated();
            let gain_db = filmcraft_audio_dsp::normalize_gain_db(measured, ln.target_lufs);
            if !measured.is_finite() || !ln.target_lufs.is_finite() {
                let start = self.out;
                self.measure_state = None;
                self.measuring = false;
                self.rewind(start, gain_db);
                self.loudness = Some(LoudnessReport { measured_lufs: measured, gain_db });
                return Ok(true);
            }
            state.trials = Some(TrialState {
                start: self.out,
                measured,
                trial_gain: gain_db,
                best_gain: gain_db,
                best_error: f64::INFINITY,
                previous: None,
                done: 0,
                limited: None,
            });
        }
        let Some(mut trials) = state.trials.take() else {
            return Err(ExportError::Encode("internal: measurement trial state missing".into()));
        };
        self.measuring = true;
        // Limiting changes integrated loudness. Measure the actual limited signal and
        // refine its INPUT gain; the peak ceiling remains in force on every pass.
        // Four trials and at most 9 dB of extra drive bound both work and compression.
        while trials.done < 4 {
            if trials.limited.is_none() {
                self.rewind(trials.start, trials.trial_gain);
                trials.limited = Some(filmcraft_audio_dsp::LoudnessMeter::new(self.sr as f64, self.channels));
            }
            let mut limited = trials.limited.take().unwrap_or_else(|| filmcraft_audio_dsp::LoudnessMeter::new(self.sr as f64, self.channels));
            let mut deferred = false;
            while self.out < self.end {
                if cancel() {
                    self.measure_state = None;
                    self.measuring = false;
                    self.store = None;
                    self.rewind(trials.start, trials.best_gain);
                    return Err(ExportError::Cancelled);
                }
                let until = self.out.saturating_add(self.sr as i64).min(self.end);
                // Snapshot the pull state: a deferred chunk feeds silence through the limiter
                // and advances the cursors, so resuming re-reads it from exactly here.
                let snapshot = (self.out, self.next_in, self.gain, self.limiter.clone());
                match self.pull(until, sources) {
                    Ok(buf) => {
                        // Peek: the checked mix marks `pending` on a deferral, and the mark is
                        // left for the caller's retry (as before).
                        if filmcraft_media::pending::is_set() {
                            self.out = snapshot.0;
                            self.next_in = snapshot.1;
                            self.gain = snapshot.2;
                            self.limiter = snapshot.3;
                            deferred = true;
                            break;
                        }
                        if let Some(buf) = buf {
                            let refs: Vec<&[f32]> = buf.iter().map(Vec::as_slice).collect();
                            limited.process(&refs);
                        }
                    }
                    Err(e) => {
                        self.measure_state = None;
                        self.measuring = false;
                        self.store = None;
                        self.rewind(trials.start, trials.best_gain);
                        return Err(e);
                    }
                }
            }
            if deferred {
                trials.limited = Some(limited);
                state.trials = Some(trials);
                self.measure_state = Some(state);
                self.measuring = false;
                // `pending` is already marked by the deferred mix: leave it for the caller.
                return Ok(false);
            }
            trials.done += 1;
            let achieved = limited.integrated();
            if !achieved.is_finite() {
                break;
            }
            let error = ln.target_lufs - achieved;
            if error.abs() < trials.best_error {
                trials.best_error = error.abs();
                trials.best_gain = trials.trial_gain;
            }
            // Stop on convergence or a ceiling-limited plateau. An impossible target
            // must not cause unbounded passes or ever bypass the limiter.
            if error.abs() <= 0.1 || trials.previous.is_some_and(|last: f64| (achieved - last).abs() < 0.02) {
                break;
            }
            trials.previous = Some(achieved);
            trials.trial_gain += error.clamp(-3.0, 3.0);
        }
        self.measure_state = None;
        self.measuring = false;
        self.rewind(trials.start, trials.best_gain);
        self.loudness = Some(LoudnessReport { measured_lufs: trials.measured, gain_db: trials.best_gain });
        Ok(true)
    }

    /// Snapshot the delivery cursor and limiter state before pulling a batch.
    pub(crate) fn delivery_snapshot(&self) -> DeliverySnapshot {
        DeliverySnapshot { out: self.out, next_in: self.next_in, gain: self.gain, limiter: self.limiter.clone() }
    }

    /// Undo a pull that turned out to contain deferred audio, so the retry re-reads it.
    pub(crate) fn restore_delivery(&mut self, s: DeliverySnapshot) {
        self.out = s.out;
        self.next_in = s.next_in;
        self.gain = s.gain;
        self.limiter = s.limiter;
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
    fn mix(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Result<CheckedRead<Vec<Vec<f32>>>> {
        if let Some(store) = &self.store {
            // a failed read falls back to mixing live for just this call (the same samples
            // wherever the sources do not depend on request boundaries: see the module docs)
            if let Ok(buf) = store.read(pos, n) {
                return Ok(CheckedRead::Ready(buf));
            }
        }
        self.mix_live(pos, n, sources)
    }

    /// [`Self::mix`] straight from the sequence. A clip audio read that fails to decode is an
    /// error. A read deferred because media is still loading is [`CheckedRead::Deferred`]: the
    /// checked mix has already marked the thread's `pending` flag, so the stepped caller's
    /// existing `filmcraft_media::pending::take()` retry path keeps working unchanged.
    fn mix_live(&self, pos: i64, n: usize, sources: &dyn SourceProvider) -> Result<CheckedRead<Vec<Vec<f32>>>> {
        let real = (self.end - pos).clamp(0, n as i64) as usize;
        let out_ch = if self.channels == 6 { 6 } else { 2 };
        let mut st = if real > 0 {
            let layout = filmcraft_audio_dsp::channels::Layout::from_channels(out_ch);
            match filmcraft_render::audio::mix_sequence_layout_checked(
                &self.project,
                &self.seq,
                pos,
                real,
                sources,
                layout,
                filmcraft_audio_dsp::channels::Mixdown::FrontRear,
            )
            .map_err(audio_error)?
            {
                CheckedRead::Ready(buffer) => buffer.channels,
                // still loading: nothing of this chunk is final, and `pending` is already
                // marked, so the caller's retry re-reads it instead of delivering silence
                CheckedRead::Deferred => return Ok(CheckedRead::Deferred),
            }
        } else {
            vec![Vec::new(); out_ch]
        };
        st.resize(out_ch, Vec::new());
        for c in st.iter_mut() {
            c.resize(n, 0.0);
        }
        Ok(CheckedRead::Ready(if self.channels == 1 { vec![st[0].iter().zip(&st[1]).map(|(l, r)| 0.5 * (l + r)).collect()] } else { st }))
    }

    /// Output samples up to `until` (exclusive), planar; None when there is nothing new.
    pub fn pull(&mut self, until: i64, sources: &dyn SourceProvider) -> Result<Option<Vec<Vec<f32>>>> {
        let until = until.min(self.end);
        if until <= self.out {
            return Ok(None);
        }
        let want_in = until + self.latency;
        let n_in = (want_in - self.next_in).max(0) as usize;
        let mixed = self.mix(self.next_in, n_in, sources)?;
        let deferred = mixed.is_deferred();
        let mut buf = match mixed {
            CheckedRead::Ready(b) => b,
            // The deferred chunk contributes silence in this attempt; `pending` is already
            // marked, and the caller's snapshot/restore re-reads it on the retry.
            CheckedRead::Deferred => vec![vec![0.0; n_in]; self.channels],
        };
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
        // Delivery is done only when this pull was clean: a deferred mix leaves `pending`
        // marked, and the caller's restore would rewind onto a missing store. The flag itself
        // is not consumed here, so the caller's own pending check is untouched.
        if self.out >= self.end && !self.measuring && !deferred {
            self.store = None;
        }
        Ok(Some(buf))
    }

    /// Output samples still to come (per channel).
    pub fn remaining(&self) -> u64 {
        u64::try_from(self.end.saturating_sub(self.out)).unwrap_or(0)
    }

    /// Everything still to come (to the end of the range).
    pub fn rest(&mut self, sources: &dyn SourceProvider) -> Result<Option<Vec<Vec<f32>>>> {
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
