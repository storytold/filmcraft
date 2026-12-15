//! Dynamics: compressor, expander/gate, look-ahead true-peak limiter.
//!
//! Detection is stereo-linked (the loudest channel drives one common gain) so the image does
//! not shift. Gain computers work in dB; attack/release are one-pole smoothers on the gain.

use super::util::{coef, lin_db};
use crate::oversample::{Interpolator, PolyphaseBank, true_peak_factor};
use crate::{AudioEffect, ParamSpec, ParamValues, Smoothed, Unit, block_len, db_to_gain, param_plumbing};
use std::collections::VecDeque;

/// Static compressor curve with a quadratic soft knee (output level in dB for input level `x`).
pub fn compressor_curve(x: f32, threshold: f32, ratio: f32, knee: f32) -> f32 {
    let d = x - threshold;
    if knee > 0.0 && 2.0 * d.abs() <= knee {
        x + (1.0 / ratio - 1.0) * (d + knee / 2.0).powi(2) / (2.0 * knee)
    } else if d > 0.0 {
        threshold + d / ratio
    } else {
        x
    }
}

/// Static downward-expander curve (output level in dB), attenuation limited to `range` dB.
pub fn expander_curve(x: f32, threshold: f32, ratio: f32, range: f32) -> f32 {
    if x >= threshold { x } else { x + ((x - threshold) * (ratio - 1.0)).max(-range) }
}

// ---------------------------------------------------------------------------------------------

/// Reference timing (#6491), fitted to the reference compressor's output on a 1 kHz burst at
/// three attack/release settings (2/300, 10/100 and 50/30 ms): its level is the stereo-linked
/// peak, taken at once and falling with a [`REF_DETECTOR_RELEASE_MS`] time constant; its gain
/// moves as a one-pole in linear gain, down with `attack` × [`REF_ATTACK_SCALE`] and up with
/// `release` × [`REF_RELEASE_SCALE`]. The time constants are taken to scale with the settings, as
/// the three measured points do (the release's tail is exactly `release` / 2 at all three). Fit
/// error, gain in dB over the bursts: 0.12 (10/100), 0.20 (2/300) and 0.65 (50/30: the reference
/// starts a short release more slowly than one pole does).
pub(crate) const REF_ATTACK_SCALE: f32 = 0.6;
/// See [`REF_ATTACK_SCALE`].
pub(crate) const REF_RELEASE_SCALE: f32 = 0.5;
/// See [`REF_ATTACK_SCALE`].
pub(crate) const REF_DETECTOR_RELEASE_MS: f32 = 2.3;
/// Reference limiter timing (#6491): the reference's limiters recover as a one-pole in dB, the
/// Dynamics limiter with 0.64 × its Release (fitted at 10, 50 and 300 ms; error 0.05 dB) and the
/// Hard Limiter with 0.6 × (fitted at 100 ms, the one setting measured; error 0.04 dB). The time
/// constants are taken to scale with the setting.
pub(crate) const REF_RACK_LIMITER_RELEASE_SCALE: f32 = 0.64;
/// See [`REF_RACK_LIMITER_RELEASE_SCALE`].
const REF_HARD_LIMITER_RELEASE_SCALE: f32 = 0.6;

/// Level detector and gain of a compressor with the reference timing (see [`REF_ATTACK_SCALE`]).
/// Real-time safe: two numbers of state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RefCompressor {
    /// Detected level (linear peak).
    level: f32,
    /// Smoothed gain (linear, ≤ 1 for a compressor).
    pub(crate) gain: f32,
}

impl Default for RefCompressor {
    fn default() -> Self {
        RefCompressor { level: 0.0, gain: 1.0 }
    }
}

impl RefCompressor {
    /// The level (dB) for this sample's stereo-linked peak; `det_rel` is the coefficient of
    /// [`REF_DETECTOR_RELEASE_MS`]. A non-finite sample is left out.
    pub(crate) fn detect(&mut self, peak: f32, det_rel: f32) -> f32 {
        if peak.is_finite() {
            self.level = if peak >= self.level { peak } else { det_rel * self.level + (1.0 - det_rel) * peak };
        }
        if self.level < 1e-10 {
            self.level = 0.0;
        }
        lin_db(self.level)
    }

    /// Move the gain toward `target_db` (attack when it falls, release when it rises) and return
    /// it (linear).
    pub(crate) fn smooth(&mut self, target_db: f32, att: f32, rel: f32) -> f32 {
        let t = db_to_gain(target_db);
        let c = if t < self.gain { att } else { rel };
        self.gain = c * self.gain + (1.0 - c) * t;
        if !self.gain.is_finite() || self.gain < 0.0 {
            self.gain = 1.0;
        }
        self.gain
    }
}

/// Feed-forward compressor (peak or RMS detector, soft knee, attack/release, make-up gain).
pub struct Compressor {
    pv: ParamValues,
    sr: f32,
    threshold: f32,
    ratio: f32,
    knee: f32,
    rms: bool,
    att: f32,
    rel: f32,
    rms_coef: f32,
    makeup: Smoothed,
    /// Detector mean square (RMS mode).
    ms: f32,
    /// Smoothed gain reduction (dB, ≤ 0).
    env: f32,
    gr_meter: f32,
    /// Reference timing (#6491): on, its state and its attack, release and detector coefficients.
    reference: bool,
    rc: RefCompressor,
    ref_c: [f32; 3],
}

impl Compressor {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("threshold", "Threshold", -60.0, 0.0, -20.0, Unit::Decibels),
        ParamSpec::new("ratio", "Ratio", 1.0, 30.0, 4.0, Unit::Ratio),
        ParamSpec::new("knee", "Knee", 0.0, 24.0, 6.0, Unit::Decibels),
        // linear, from 0: they cover the Single-band's and the Tube-modeled Compressor's ranges
        // (0–500 and 0–5000 ms; a new Tube instance renders through this DSP, #6491)
        ParamSpec::new("attack", "Attack", 0.0, 500.0, 10.0, Unit::Milliseconds),
        ParamSpec::new("release", "Release", 0.0, 5000.0, 100.0, Unit::Milliseconds),
        ParamSpec::new("makeup", "Make-up Gain", -40.0, 40.0, 0.0, Unit::Decibels),
        ParamSpec::choice("detector", "Detector", &["Peak", "RMS"], 0),
        // hidden: set by the project's `reference_dynamics` flag (#6491), never shown
        ParamSpec::toggle("reference_mode", "Reference Timing", false),
    ];

    pub fn new(sample_rate: f32, _channels: usize) -> Self {
        let mut s = Compressor {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            threshold: 0.0,
            ratio: 1.0,
            knee: 0.0,
            rms: false,
            att: 0.0,
            rel: 0.0,
            rms_coef: coef(10.0, sample_rate),
            makeup: Smoothed::with_ms(1.0, sample_rate, 20.0),
            ms: 0.0,
            env: 0.0,
            gr_meter: 0.0,
            reference: false,
            rc: RefCompressor::default(),
            ref_c: [0.0; 3],
        };
        s.apply_params(true);
        s
    }

    fn apply_params(&mut self, snap: bool) {
        self.threshold = self.pv.v("threshold");
        self.ratio = self.pv.v("ratio");
        self.knee = self.pv.v("knee");
        self.att = coef(self.pv.v("attack"), self.sr);
        self.rel = coef(self.pv.v("release"), self.sr);
        self.rms = self.pv.idx("detector") == 1;
        let reference = self.pv.on("reference_mode");
        // a switch of mode carries the current gain over, so the gain does not step
        if reference && !self.reference {
            self.rc.gain = db_to_gain(self.env);
        } else if !reference && self.reference {
            self.env = lin_db(self.rc.gain);
        }
        self.reference = reference;
        self.ref_c = [
            coef(REF_ATTACK_SCALE * self.pv.v("attack"), self.sr),
            coef(REF_RELEASE_SCALE * self.pv.v("release"), self.sr),
            coef(REF_DETECTOR_RELEASE_MS, self.sr),
        ];
        self.makeup.set(db_to_gain(self.pv.v("makeup")));
        if snap {
            self.makeup.snap();
        }
    }

    /// Static curve at the current settings.
    pub fn curve(&self, x_db: f32) -> f32 {
        compressor_curve(x_db, self.threshold, self.ratio, self.knee)
    }

    /// Current gain reduction in dB (≤ 0), for metering.
    pub fn gain_reduction_db(&self) -> f32 {
        self.gr_meter
    }
}

impl AudioEffect for Compressor {
    param_plumbing!("compressor");
    fn transfer_db(&self, band: usize, input_db: f32) -> Option<f32> {
        (band == 0).then(|| self.curve(input_db) + self.pv.v("makeup"))
    }
    fn reset(&mut self) {
        self.makeup.snap();
        self.ms = 0.0;
        self.env = 0.0;
        self.gr_meter = 0.0;
        self.rc = RefCompressor::default();
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        for i in 0..n {
            let mut peak = 0.0f32;
            let mut sq = 0.0f32;
            for ch in channels.iter() {
                let x = ch[i];
                peak = peak.max(x.abs());
                sq = sq.max(x * x);
            }
            if self.reference {
                let level_db = self.rc.detect(peak, self.ref_c[2]);
                let g = self.rc.smooth(self.curve(level_db) - level_db, self.ref_c[0], self.ref_c[1]) * self.makeup.tick();
                for ch in channels.iter_mut() {
                    ch[i] *= g;
                }
                continue;
            }
            let level_db = if self.rms {
                self.ms = self.rms_coef * self.ms + (1.0 - self.rms_coef) * sq;
                if !(1e-30..=f32::MAX).contains(&self.ms) {
                    self.ms = 0.0;
                }
                10.0 * self.ms.max(1e-20).log10()
            } else {
                lin_db(peak)
            };
            let target = self.curve(level_db) - level_db;
            let c = if target < self.env { self.att } else { self.rel };
            self.env = c * self.env + (1.0 - c) * target;
            if !(1e-9..=f32::MAX).contains(&self.env.abs()) {
                self.env = 0.0;
            }
            let g = db_to_gain(self.env) * self.makeup.tick();
            for ch in channels.iter_mut() {
                ch[i] *= g;
            }
        }
        self.gr_meter = if self.reference { lin_db(self.rc.gain) } else { self.env };
    }
}

// ---------------------------------------------------------------------------------------------

/// Downward expander / noise gate with hold (ratio ≥ 10 behaves as a gate).
pub struct Gate {
    pv: ParamValues,
    sr: f32,
    threshold: f32,
    ratio: f32,
    range: f32,
    att: f32,
    rel: f32,
    hold: u32,
    hold_left: u32,
    env: f32,
}

impl Gate {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("threshold", "Threshold", -90.0, 0.0, -40.0, Unit::Decibels),
        ParamSpec::log("ratio", "Ratio", 1.0, 100.0, 10.0, Unit::Ratio),
        ParamSpec::new("range", "Range", 0.0, 90.0, 60.0, Unit::Decibels),
        ParamSpec::log("attack", "Attack", 0.01, 100.0, 1.0, Unit::Milliseconds),
        ParamSpec::new("hold", "Hold", 0.0, 2000.0, 50.0, Unit::Milliseconds),
        ParamSpec::log("release", "Release", 1.0, 3000.0, 150.0, Unit::Milliseconds),
    ];

    pub fn new(sample_rate: f32, _channels: usize) -> Self {
        let mut s = Gate {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            threshold: 0.0,
            ratio: 1.0,
            range: 0.0,
            att: 0.0,
            rel: 0.0,
            hold: 0,
            hold_left: 0,
            env: 0.0,
        };
        s.apply_params(true);
        s
    }

    fn apply_params(&mut self, _snap: bool) {
        self.threshold = self.pv.v("threshold");
        self.ratio = self.pv.v("ratio");
        self.range = self.pv.v("range");
        self.att = coef(self.pv.v("attack"), self.sr);
        self.rel = coef(self.pv.v("release"), self.sr);
        self.hold = (self.pv.v("hold") * 0.001 * self.sr) as u32;
    }

    pub fn curve(&self, x_db: f32) -> f32 {
        expander_curve(x_db, self.threshold, self.ratio, self.range)
    }
}

impl AudioEffect for Gate {
    param_plumbing!("gate");
    fn transfer_db(&self, band: usize, input_db: f32) -> Option<f32> {
        (band == 0).then(|| self.curve(input_db))
    }
    fn reset(&mut self) {
        self.env = 0.0;
        self.hold_left = 0;
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        for i in 0..n {
            let peak = channels.iter().fold(0.0f32, |a, c| a.max(c[i].abs()));
            let level = lin_db(peak);
            let target = self.curve(level) - level;
            if target >= self.env {
                // Opening (or staying open): attack.
                self.env = self.att * self.env + (1.0 - self.att) * target;
                if target >= 0.0 {
                    self.hold_left = self.hold;
                }
            } else if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.env = self.rel * self.env + (1.0 - self.rel) * target;
                if !self.env.is_finite() {
                    self.env = 0.0;
                }
            }
            let g = db_to_gain(self.env);
            for ch in channels.iter_mut() {
                ch[i] *= g;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// Look-ahead brick-wall limiter.
///
/// The required gain for each (optionally true-peak) detected sample is held with a sliding
/// minimum for as long as the sample sits in the delay line, released with a one-pole, and then
/// smoothed with a moving average as long as the `lookahead` time, so the gain starts falling
/// that long before the peak and has reached its target when the peak leaves the delay line. The
/// delay line is always the longest look-ahead, so the latency does not change with the
/// parameter. A final clip at the ceiling guarantees the sample peak never exceeds it.
pub struct Limiter {
    pv: ParamValues,
    sr: f32,
    in_gain: Smoothed,
    ceiling: f32,
    rel: f32,
    /// Reference timing (#6491): release as a one-pole in dB, with the fitted scale.
    db_release: bool,
    true_peak: bool,
    /// Look-ahead (samples) and detector alignment delay.
    look: usize,
    det_delay: usize,
    bank: PolyphaseBank,
    interp: Vec<Interpolator>,
    /// Per-channel delay line (ring), length `look + det_delay + 1`.
    delay: Vec<Vec<f32>>,
    wpos: usize,
    gains: Vec<LimiterGain>,
    // Per-channel detector peaks, then their gain envelopes for the current sample.
    levels: Vec<f32>,
    link_mix: Smoothed,
    /// After the ramp shortens: the longer windows the sliding minimum keeps, each until the
    /// requests made with it have aged out (window, until sample), so a request already in it
    /// stays until its peak has left the delay line.
    holds: Vec<(u64, u64)>,
    t: u64,
    gr_meter: f32,
}

/// One gain envelope. Linked channels feed the same peak into each envelope.
struct LimiterGain {
    /// Gain requests wait here for `look + 1 - ramp` samples, so the ramp starts `ramp` samples
    /// before the peak leaves the delay line, whatever the look-ahead (empty at the longest).
    lag: Vec<f32>,
    lag_pos: usize,
    /// Monotonic deque for the sliding minimum: (sample index, gain).
    minq: VecDeque<(u64, f32)>,
    /// Box filter ring (the look-ahead ramp) and running sum.
    box_ring: Vec<f32>,
    box_pos: usize,
    box_sum: f64,
    rel_state: f32,
}

impl LimiterGain {
    fn new(look: usize) -> Self {
        Self {
            lag: Vec::new(),
            lag_pos: 0,
            minq: VecDeque::with_capacity(look + 2),
            box_ring: vec![1.0; look + 1],
            box_pos: 0,
            box_sum: (look + 1) as f64,
            rel_state: 1.0,
        }
    }

    fn resize(&mut self, look: usize, ramp: usize, t: u64) {
        let g = if self.box_ring.is_empty() { self.rel_state } else { (self.box_sum / self.box_ring.len() as f64) as f32 };
        self.box_ring = vec![g; ramp];
        self.box_pos = 0;
        self.box_sum = g as f64 * ramp as f64;
        let waiting: Vec<f32> = (0..self.lag.len()).map(|i| self.lag[(self.lag_pos + i) % self.lag.len()]).collect();
        let len = look + 1 - ramp;
        let (release_now, keep) = waiting.split_at(waiting.len().saturating_sub(len));
        if let Some(m) = release_now.iter().copied().reduce(f32::min) {
            self.minq.retain(|&(_, v)| v < m);
            self.minq.push_back((t, m));
        }
        let mut lag = vec![1.0; len];
        let start = len - keep.len();
        lag[start..].copy_from_slice(keep);
        self.lag = lag;
        self.lag_pos = 0;
    }

    fn reset(&mut self) {
        self.lag.iter_mut().for_each(|v| *v = 1.0);
        self.lag_pos = 0;
        self.minq.clear();
        self.box_ring.iter_mut().for_each(|v| *v = 1.0);
        self.box_pos = 0;
        self.box_sum = self.box_ring.len() as f64;
        self.rel_state = 1.0;
    }

    /// `db_release`: release as a one-pole in dB (the reference timing, #6491) instead of in
    /// linear gain.
    fn tick(&mut self, det: f32, ceiling: f32, rel: f32, db_release: bool, t: u64, window: u64) -> f32 {
        let greq = if det > ceiling { ceiling / det } else { 1.0 };
        // A request waits for the part of the delay line beyond the ramp.
        let greq = if self.lag.is_empty() {
            greq
        } else {
            let waited = self.lag[self.lag_pos];
            self.lag[self.lag_pos] = greq;
            self.lag_pos = (self.lag_pos + 1) % self.lag.len();
            waited
        };
        // Sliding minimum over the last `window` values.
        while let Some(&(_, v)) = self.minq.back() {
            if v >= greq {
                self.minq.pop_back();
            } else {
                break;
            }
        }
        self.minq.push_back((t, greq));
        while let Some(&(idx, _)) = self.minq.front() {
            if idx + window <= t {
                self.minq.pop_front();
            } else {
                break;
            }
        }
        let m = self.minq.front().map_or(1.0, |&(_, v)| v);
        // Release.
        self.rel_state = if m < self.rel_state {
            m
        } else if db_release {
            // a one-pole on the gain in dB, from `lin_db`'s −200 dB floor at worst (a gain of 0
            // after an infinite sample must not hold it at silence)
            if m == self.rel_state { m } else { db_to_gain(rel * lin_db(self.rel_state) + (1.0 - rel) * lin_db(m)).min(m) }
        } else {
            self.rel_state + (m - self.rel_state) * (1.0 - rel)
        };
        // Moving average over the look-ahead ramp.
        self.box_sum += self.rel_state as f64 - self.box_ring[self.box_pos] as f64;
        self.box_ring[self.box_pos] = self.rel_state;
        self.box_pos = (self.box_pos + 1) % self.box_ring.len();
        let g = (self.box_sum / self.box_ring.len() as f64) as f32;
        // Periodically re-sum to cancel floating-point drift.
        if (t + 1).is_multiple_of(65536) {
            self.box_sum = self.box_ring.iter().map(|&v| v as f64).sum();
        }
        g
    }
}

impl Limiter {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("input_gain", "Input Boost", -30.0, 30.0, 0.0, Unit::Decibels),
        ParamSpec::new("ceiling", "Ceiling", -30.0, 0.0, -1.0, Unit::Decibels),
        ParamSpec::log("release", "Release", 1.0, 1000.0, 60.0, Unit::Milliseconds),
        ParamSpec::new("lookahead", "Look-Ahead", 0.0, Self::MAX_LOOKAHEAD_MS, 5.0, Unit::Milliseconds),
        ParamSpec::toggle("true_peak", "True Peak", true),
        ParamSpec::toggle("link", "Link Channels", true),
        // hidden: set by the project's `reference_dynamics` flag (#6491), never shown
        ParamSpec::toggle("reference_mode", "Reference Timing", false),
    ];
    /// The longest look-ahead, and the delay the limiter always imposes: latency never depends on
    /// a parameter (the mixer compensates it once), so `lookahead` changes only how long before a
    /// peak the gain starts to fall (#905).
    pub const MAX_LOOKAHEAD_MS: f32 = 30.0;

    pub fn new(sample_rate: f32, channels: usize) -> Self {
        let channels = channels.max(1);
        let bank = PolyphaseBank::new(true_peak_factor(sample_rate as f64).max(2));
        let look = ((Self::MAX_LOOKAHEAD_MS * 0.001 * sample_rate).round() as usize).max(1);
        let det_delay = bank.delay();
        let dlen = look + det_delay + 1;
        let mut s = Limiter {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            in_gain: Smoothed::with_ms(1.0, sample_rate, 20.0),
            ceiling: 1.0,
            rel: 0.0,
            db_release: false,
            true_peak: true,
            look,
            det_delay,
            bank,
            interp: vec![Interpolator::default(); channels],
            delay: vec![vec![0.0; dlen]; channels],
            wpos: 0,
            levels: vec![0.0; channels],
            link_mix: Smoothed::with_ms(1.0, sample_rate, 5.0),
            gains: (0..channels).map(|_| LimiterGain::new(look)).collect(),
            holds: Vec::new(),
            t: 0,
            gr_meter: 0.0,
        };
        s.apply_params(true);
        s
    }

    /// The longest window still held from a ramp that was shortened (0 when none is).
    fn held_window(&self) -> u64 {
        self.holds.iter().filter(|&&(_, until)| until > self.t).map(|&(w, _)| w).max().unwrap_or(0)
    }

    /// The gain ramp before a peak, in samples: `lookahead` ms plus the peak's own sample (the
    /// window the fixed 5 ms limiter always had was `look + 1`), at least one sample, never more
    /// than the delay line looks ahead.
    fn ramp(&self) -> usize {
        ((self.pv.v("lookahead") * 0.001 * self.sr).round() as usize + 1).clamp(1, self.look + 1)
    }

    fn apply_params(&mut self, snap: bool) {
        self.in_gain.set(db_to_gain(self.pv.v("input_gain")));
        self.ceiling = db_to_gain(self.pv.v("ceiling"));
        self.db_release = self.pv.on("reference_mode");
        let scale = if self.db_release { REF_HARD_LIMITER_RELEASE_SCALE } else { 1.0 };
        self.rel = coef(scale * self.pv.v("release"), self.sr);
        self.true_peak = self.pv.on("true_peak");
        self.link_mix.set(if self.pv.on("link") { 1.0 } else { 0.0 });
        if snap || self.t == 0 {
            self.link_mix.snap();
        }
        // The moving average is as long as the look-ahead, and gain requests wait for the rest
        // of the delay line first. Resized to the new ramp without losing anything: the requests
        // waiting in the lag ring stay (the oldest ones a shorter ring cannot hold are released
        // into the sliding minimum now, so a peak already in the delay line keeps its reduction),
        // the sliding minimum keeps its entries (for the longer window, until they have all come
        // out), and the moving average is refilled with its current output, so the gain does not
        // step.
        let ramp = self.ramp();
        if ramp != self.gains[0].box_ring.len() {
            // only a shorter ramp holds the one it replaces, for as long as that ramp's requests
            // can still be in the sliding minimum (a longer one renews nothing)
            let old = self.gains[0].box_ring.len() as u64;
            if (ramp as u64) < old {
                let (t, until) = (self.t, self.t + old);
                // expired holds go, and so does any no longer and no later than this one; each
                // hold keeps its own window and end, so a later change never extends an older one
                self.holds.retain(|&(w, u)| u > t && !(w <= old && u <= until));
                self.holds.push((old, until));
            }
            for gain in &mut self.gains {
                gain.resize(self.look, ramp, self.t);
            }
        }
        if snap {
            self.in_gain.snap();
        }
    }

    /// Current gain reduction in dB (≤ 0).
    pub fn gain_reduction_db(&self) -> f32 {
        self.gr_meter
    }
}

impl AudioEffect for Limiter {
    param_plumbing!("limiter");
    fn latency(&self) -> usize {
        self.look + self.det_delay
    }
    fn reset(&mut self) {
        self.in_gain.snap();
        self.link_mix.snap();
        self.interp.iter_mut().for_each(Interpolator::reset);
        self.delay.iter_mut().for_each(|d| d.iter_mut().for_each(|v| *v = 0.0));
        self.wpos = 0;
        self.holds.clear();
        self.gains.iter_mut().for_each(LimiterGain::reset);
        self.t = 0;
        self.holds.clear();
        self.gr_meter = 0.0;
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        let nch = channels.len().min(self.delay.len());
        let dlen = self.delay[0].len();
        // the ramp: a request is held this long, and the moving average is this long
        let window = self.gains[0].box_ring.len() as u64;
        let linked = self.pv.on("link");
        let mut last_g = None;
        for i in 0..n {
            let g_in = self.in_gain.tick();
            let det_pos = (self.wpos + dlen - self.det_delay) % dlen;
            let out_pos = (self.wpos + 1) % dlen; // oldest = look + det_delay samples ago
            let held = window.max(self.held_window());
            let mut det = 0.0f32;
            for ch in 0..nch {
                let x = channels[ch][i] * g_in;
                self.delay[ch][self.wpos] = x;
                let aligned = self.delay[ch][det_pos].abs();
                let tp = if self.true_peak { self.interp[ch].push_peak(&self.bank, x) } else { 0.0 };
                self.levels[ch] = aligned.max(tp);
                det = det.max(self.levels[ch]);
            }
            // Keep pending reductions across mode changes. Blend toward the most restrictive
            // gain so a running switch never increases a channel above its own envelope.
            let mut reduction = 1.0_f32;
            for (level, gain) in self.levels[..nch].iter_mut().zip(&mut self.gains) {
                *level = gain.tick(if linked { det } else { *level }, self.ceiling, self.rel, self.db_release, self.t, held);
                reduction = reduction.min(*level);
            }
            let mix = self.link_mix.tick();
            for ch in 0..nch {
                let g = if mix == 1.0 { reduction } else { self.levels[ch] + mix * (reduction - self.levels[ch]) };
                let y = self.delay[ch][out_pos] * g;
                channels[ch][i] = y.clamp(-self.ceiling, self.ceiling);
            }
            self.wpos = (self.wpos + 1) % dlen;
            self.t += 1;
            last_g = Some(reduction);
        }
        if let Some(g) = last_g {
            self.gr_meter = lin_db(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loudness::LoudnessMeter;
    use crate::testutil::*;

    const SR: f32 = 48000.0;

    #[test]
    fn relinking_a_running_limiter_ramps_the_quieter_channel() {
        let mut fx = Limiter::new(SR, 2);
        assert!(fx.set_param("true_peak", 0.0));
        assert!(fx.set_param("link", 0.0));
        fx.reset();
        let n = fx.latency() * 2;
        let (mut left, mut right) = (vec![2.0; n], vec![0.1; n]);
        fx.process(&mut [&mut left, &mut right]);
        let before = right[n - 1];
        assert_eq!(before, 0.1);

        assert!(fx.set_param("link", 1.0));
        left.fill(2.0);
        right.fill(0.1);
        fx.process(&mut [&mut left, &mut right]);
        let after = right[n - 1];
        assert!(after < before);
        assert!((after / 0.1 - left[n - 1] / 2.0).abs() < 1e-5);
        assert!(left.iter().all(|&v| v <= fx.ceiling));
        let jump = (before - after) / 10.0;
        assert!((right[0] - before).abs() < jump);
        assert!(right.windows(2).all(|w| (w[1] - w[0]).abs() < jump));
    }

    #[test]
    fn unlinked_limiter_matches_two_mono_limiters_without_moving_the_peak() {
        for rate in [44100.0, 96000.0] {
            let mut fx = Limiter::new(rate, 2);
            let latency = fx.latency();
            let mut left = vec![0.0; latency * 4];
            let right = vec![0.05; left.len()];
            left[latency] = 2.0;
            let peak = 2 * latency;
            let (mut l, mut r) = (left.clone(), right.clone());
            fx.process(&mut [&mut l, &mut r]);
            assert!(r[peak] < right[peak] * 0.6);
            assert!((l[peak] / 2.0 - r[peak] / 0.05).abs() < 1e-5);

            assert!(fx.set_param("link", 0.0));
            fx.reset();
            assert_eq!(fx.latency(), latency);
            let (mut l, mut r) = (left.clone(), right.clone());
            for (a, b) in l.chunks_mut(79).zip(r.chunks_mut(79)) {
                fx.process(&mut [a, b]);
            }
            for (mut input, output) in [(left, l), (right, r)] {
                Limiter::new(rate, 1).process(&mut [&mut input]);
                assert_eq!(output, input);
            }
        }
    }

    #[test]
    fn compressor_static_curve() {
        let c = |x| compressor_curve(x, -20.0, 4.0, 0.0);
        assert_eq!(c(-30.0), -30.0);
        assert_eq!(c(-20.0), -20.0);
        assert_eq!(c(0.0), -15.0);
        // Soft knee: continuous at both knee edges, midpoint below the hard curve.
        let k = |x| compressor_curve(x, -20.0, 4.0, 10.0);
        assert!((k(-25.0) + 25.0).abs() < 1e-5);
        assert!((k(-15.0) - c(-15.0)).abs() < 1e-5);
        assert!(k(-20.0) < -20.0);
        assert!((k(-20.0) - (-20.0 + (0.25 - 1.0) * 25.0 / 20.0)).abs() < 1e-5);
        // Monotonic.
        let mut prev = f32::MIN;
        for i in 0..800 {
            let y = k(-80.0 + i as f32 * 0.1);
            assert!(y >= prev);
            prev = y;
        }
    }

    #[test]
    fn compressor_steady_state_matches_curve() {
        for detector in [0.0, 1.0] {
            let mut c = Compressor::new(SR, 2);
            c.set_param("threshold", -20.0);
            c.set_param("ratio", 4.0);
            c.set_param("knee", 0.0);
            c.set_param("makeup", 3.0);
            c.set_param("detector", detector);
            // Constant (DC) level: peak and RMS detectors agree.
            for level_db in [-40.0f32, -10.0, -2.0] {
                c.reset();
                let v = db_to_gain(level_db);
                let mut l = vec![v; 48000];
                let mut r = vec![-v; 48000];
                c.process(&mut [&mut l, &mut r]);
                let out_db = lin_db(l[47999]);
                let expect = compressor_curve(level_db, -20.0, 4.0, 0.0) + 3.0;
                assert!((out_db - expect).abs() < 0.05, "det {detector} in {level_db}: {out_db} vs {expect}");
                assert_eq!(l[47999], -r[47999]);
            }
        }
    }

    #[test]
    fn compressor_attack_time() {
        let mut c = Compressor::new(SR, 1);
        c.set_param("threshold", -20.0);
        c.set_param("ratio", 20.0);
        c.set_param("knee", 0.0);
        c.set_param("attack", 10.0);
        let mut x = vec![1.0f32; 4800];
        c.process(&mut [&mut x]);
        // After one time constant ~63% of the final reduction (in dB) is applied.
        let final_db = compressor_curve(0.0, -20.0, 20.0, 0.0);
        let at_tau = lin_db(x[480]);
        assert!((at_tau / final_db - 0.632).abs() < 0.02, "{at_tau} / {final_db}");
    }

    #[test]
    fn gate_attenuates_below_threshold_and_holds() {
        let mut g = Gate::new(SR, 1);
        g.set_param("threshold", -30.0);
        g.set_param("ratio", 100.0);
        g.set_param("range", 40.0);
        g.set_param("hold", 100.0);
        g.set_param("release", 10.0);
        let loud = db_to_gain(-10.0);
        let quiet = db_to_gain(-50.0);
        let mut x: Vec<f32> = (0..48000).map(|i| if i < 24000 { loud } else { quiet }).collect();
        g.process(&mut [&mut x]);
        assert!((lin_db(x[23999]) + 10.0).abs() < 0.01);
        // During hold (100 ms) the gate stays open.
        assert!((lin_db(x[24000 + 2400]) + 50.0).abs() < 0.01);
        // Well after hold + release: attenuated by the full range.
        assert!((lin_db(x[47999]) + 90.0).abs() < 0.1, "{}", lin_db(x[47999]));
        assert!((expander_curve(-40.0, -30.0, 2.0, 60.0) + 50.0).abs() < 1e-6);
    }

    #[test]
    fn limiter_never_exceeds_ceiling() {
        let mut rng = Rng::new(7);
        for tp in [0.0, 1.0] {
            let mut lim = Limiter::new(SR, 2);
            lim.set_param("ceiling", -1.0);
            lim.set_param("input_gain", 12.0);
            lim.set_param("true_peak", tp);
            let ceiling = db_to_gain(-1.0);
            let mut all_l = Vec::new();
            let mut all_r = Vec::new();
            for block in 0..200 {
                let len = 1 + (rng.next_u64() % 700) as usize;
                let mut l: Vec<f32> = (0..len).map(|_| rng.uniform() * 0.8).collect();
                let mut r: Vec<f32> = (0..len).map(|_| rng.uniform() * 0.3).collect();
                if block % 7 == 0 {
                    l[len / 2] = 4.0; // impulse
                    r[0] = -3.0;
                }
                lim.process(&mut [&mut l, &mut r]);
                assert!(l.iter().chain(&r).all(|v| v.abs() <= ceiling + 1e-7));
                all_l.extend_from_slice(&l);
                all_r.extend_from_slice(&r);
            }
            if tp == 1.0 {
                // With true-peak detection the reconstructed peak stays close to the ceiling.
                let mut m = LoudnessMeter::new(SR as f64, 2);
                m.process(&[&all_l, &all_r]);
                assert!(m.true_peak_dbtp() < -1.0 + 0.6, "TP {}", m.true_peak_dbtp());
            }
        }
    }

    #[test]
    fn limiter_is_transparent_below_ceiling_with_reported_latency() {
        let mut lim = Limiter::new(SR, 1);
        let lat = lim.latency();
        let x = sine(1000.0, 0.3, SR as f64, 4800, 0.0);
        let mut y = x.clone();
        lim.process(&mut [&mut y]);
        for i in lat..4800 {
            assert!((y[i] - x[i - lat]).abs() < 1e-6);
        }
    }

    #[test]
    fn limiter_reduces_loud_sine_to_ceiling_smoothly() {
        let mut lim = Limiter::new(SR, 1);
        lim.set_param("ceiling", -6.0);
        let mut x = sine(200.0, 1.0, SR as f64, 48000, 0.0);
        lim.process(&mut [&mut x]);
        let tail = &x[24000..];
        let peak = tail.iter().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!((lin_db(peak) + 6.0).abs() < 0.3, "{}", lin_db(peak));
    }

    /// #905: a quiet 997 Hz sine with a 1 ms pulse at 0.25 s. With 30 ms of look-ahead the gain
    /// is already well down in the 5 ms before the pulse leaves the limiter; with 0 ms it is not
    /// touched until the pulse itself. The latency is the same for both.
    #[test]
    fn limiter_lookahead_sets_how_early_the_gain_falls() {
        let pulse_at = 12000usize;
        let input: Vec<f32> = (0..48000)
            .map(|n| if (pulse_at..pulse_at + 48).contains(&n) { 0.9 } else { 0.08 * (2.0 * std::f32::consts::PI * 997.0 * n as f32 / SR).sin() })
            .collect();
        let run = |lookahead_ms: f32| {
            let mut lim = Limiter::new(SR, 1);
            lim.set_param("ceiling", -6.0);
            lim.set_param("true_peak", 0.0);
            lim.set_param("lookahead", lookahead_ms);
            let lat = lim.latency();
            let mut y = input.clone();
            lim.process(&mut [&mut y]);
            let exit = pulse_at + lat;
            // the sine's peak in the 5 ms before the pulse comes out, and the pulse itself
            let before = y[exit - 240..exit - 1].iter().fold(0.0f32, |a, v| a.max(v.abs()));
            let pulse = y[exit..exit + 48].iter().fold(0.0f32, |a, v| a.max(v.abs()));
            (lat, before, pulse)
        };
        let (lat0, before0, pulse0) = run(0.0);
        let (lat30, before30, pulse30) = run(30.0);
        assert_eq!(lat0, lat30, "latency does not depend on the look-ahead");
        assert!(pulse0 <= db_to_gain(-6.0) + 1e-6 && pulse30 <= db_to_gain(-6.0) + 1e-6, "both limit the pulse: {pulse0} {pulse30}");
        assert!(before0 > 0.079, "0 ms: the sine before the pulse is untouched, peak {before0}");
        assert!(before30 < 0.07, "30 ms: the gain fell ahead of the pulse, peak {before30}");
        // 7 ms (the effect's default) sits between the two
        let (_, before7, _) = run(7.0);
        assert!(before7 < before0 && before7 > before30, "{before0} {before7} {before30}");
    }

    /// The limiter as it was before #905 (main at 6c3948a3): a fixed 5 ms look-ahead, the delay
    /// line, the sliding minimum and the moving average all that long. Kept here, in full, so the
    /// new limiter can be checked against it sample for sample.
    mod before_905 {
        use super::*;

        pub struct OldLimiter {
            ceiling: f32,
            rel: f32,
            true_peak: bool,
            look: usize,
            det_delay: usize,
            bank: PolyphaseBank,
            interp: Vec<Interpolator>,
            delay: Vec<Vec<f32>>,
            wpos: usize,
            minq: VecDeque<(u64, f32)>,
            box_ring: Vec<f32>,
            box_pos: usize,
            box_sum: f64,
            rel_state: f32,
            t: u64,
        }

        impl OldLimiter {
            pub fn new(sample_rate: f32, channels: usize, ceiling_db: f32, release_ms: f32, true_peak: bool) -> Self {
                let bank = PolyphaseBank::new(true_peak_factor(sample_rate as f64).max(2));
                let look = ((5.0 * 0.001 * sample_rate).round() as usize).max(1);
                let det_delay = bank.delay();
                let dlen = look + det_delay + 1;
                OldLimiter {
                    ceiling: db_to_gain(ceiling_db),
                    rel: coef(release_ms, sample_rate),
                    true_peak,
                    look,
                    det_delay,
                    bank,
                    interp: vec![Interpolator::default(); channels],
                    delay: vec![vec![0.0; dlen]; channels],
                    wpos: 0,
                    minq: VecDeque::with_capacity(look + 2),
                    box_ring: vec![1.0; look + 1],
                    box_pos: 0,
                    box_sum: (look + 1) as f64,
                    rel_state: 1.0,
                    t: 0,
                }
            }

            pub fn latency(&self) -> usize {
                self.look + self.det_delay
            }

            pub fn process(&mut self, channels: &mut [&mut [f32]]) {
                let n = block_len(channels);
                let nch = channels.len().min(self.delay.len());
                let dlen = self.delay[0].len();
                let window = (self.look + 1) as u64;
                for i in 0..n {
                    let det_pos = (self.wpos + dlen - self.det_delay) % dlen;
                    let out_pos = (self.wpos + 1) % dlen;
                    let mut det = 0.0f32;
                    for ch in 0..nch {
                        let x = channels[ch][i];
                        self.delay[ch][self.wpos] = x;
                        let aligned = self.delay[ch][det_pos].abs();
                        let tp = if self.true_peak { self.interp[ch].push_peak(&self.bank, x) } else { 0.0 };
                        det = det.max(aligned.max(tp));
                    }
                    let greq = if det > self.ceiling { self.ceiling / det } else { 1.0 };
                    while let Some(&(_, v)) = self.minq.back() {
                        if v >= greq {
                            self.minq.pop_back();
                        } else {
                            break;
                        }
                    }
                    self.minq.push_back((self.t, greq));
                    while let Some(&(idx, _)) = self.minq.front() {
                        if idx + window <= self.t {
                            self.minq.pop_front();
                        } else {
                            break;
                        }
                    }
                    let m = self.minq.front().map_or(1.0, |&(_, v)| v);
                    self.rel_state = if m < self.rel_state { m } else { self.rel_state + (m - self.rel_state) * (1.0 - self.rel) };
                    self.box_sum += self.rel_state as f64 - self.box_ring[self.box_pos] as f64;
                    self.box_ring[self.box_pos] = self.rel_state;
                    self.box_pos = (self.box_pos + 1) % self.box_ring.len();
                    let g = (self.box_sum / self.box_ring.len() as f64) as f32;
                    for ch in 0..nch {
                        let y = self.delay[ch][out_pos] * g;
                        channels[ch][i] = y.clamp(-self.ceiling, self.ceiling);
                    }
                    self.wpos = (self.wpos + 1) % dlen;
                    self.t += 1;
                    if self.t.is_multiple_of(65536) {
                        self.box_sum = self.box_ring.iter().map(|&v| v as f64).sum();
                    }
                }
            }
        }
    }

    /// #905: changing the look-ahead while audio plays steps nowhere and loses nothing: under a
    /// steady reduction (a sine over the ceiling) the sample at the change is the same as without
    /// it and the ones after it stay within a hair of it (a window of another length smooths the
    /// same requests a little differently, which is the setting's job, not a click), and a peak
    /// already in the delay line when the ramp shortens still comes out limited by the smooth
    /// gain, with the ramp before it, not only by the final clip.
    #[test]
    fn limiter_lookahead_changes_keep_pending_requests_and_do_not_step() {
        let ceiling = -6.0f32;
        let loud: Vec<f32> = (0..48000).map(|n| 0.9 * (2.0 * std::f32::consts::PI * 440.0 * n as f32 / SR).sin()).collect();
        let steady = |switch: Option<(usize, f32)>| {
            let mut lim = Limiter::new(SR, 1);
            lim.set_param("ceiling", ceiling);
            lim.set_param("true_peak", 0.0);
            lim.set_param("lookahead", 30.0);
            let mut y = loud.clone();
            match switch {
                Some((pos, ms)) => {
                    lim.process(&mut [&mut y[..pos]]);
                    lim.set_param("lookahead", ms);
                    lim.process(&mut [&mut y[pos..]]);
                }
                None => lim.process(&mut [&mut y]),
            }
            y
        };
        let plain = steady(None);
        for (pos, ms) in [(20000usize, 5.0f32), (20000, 0.0)] {
            let switched = steady(Some((pos, ms)));
            assert!((switched[pos] - plain[pos]).abs() < 1e-3, "30 -> {ms} ms: the output stepped at the change: {} vs {}", switched[pos], plain[pos]);
            // 0 ms follows every request at once (a hard limit on a sine), which is the setting
            // itself, so only the longer window is held to the steady output afterwards
            if ms > 0.0 {
                let worst = (pos..pos + 480).map(|n| (switched[n] - plain[n]).abs()).fold(0.0f32, f32::max);
                assert!(worst < 0.02, "30 -> {ms} ms: a click after the change, {worst} off the steady output");
            }
        }

        // in flight: a pulse enters, then the ramp shortens from 30 ms to 5 ms before it comes out
        let pulse_at = 12000usize;
        let input: Vec<f32> = (0..48000)
            .map(|n| if (pulse_at..pulse_at + 48).contains(&n) { 0.9 } else { 0.08 * (2.0 * std::f32::consts::PI * 997.0 * n as f32 / SR).sin() })
            .collect();
        let mut lim = Limiter::new(SR, 1);
        lim.set_param("ceiling", ceiling);
        lim.set_param("true_peak", 0.0);
        lim.set_param("lookahead", 30.0);
        let lat = lim.latency();
        let mut y = input.clone();
        let cut = pulse_at + 200; // the pulse has been detected, and is still inside the delay line
        lim.process(&mut [&mut y[..cut]]);
        lim.set_param("lookahead", 5.0);
        lim.process(&mut [&mut y[cut..]]);
        let exit = pulse_at + lat;
        let pulse = y[exit..exit + 48].iter().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!(pulse <= db_to_gain(ceiling) + 1e-6, "the pulse is limited: {pulse}");
        // the smooth gain, not the final clip: the sample before the pulse comes out is already
        // held down below the sine's untouched level
        let before = y[exit - 240..exit - 1].iter().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!(before < 0.075, "the reduction requested for the pulse survived the ramp change: peak before the pulse {before}");
    }

    /// #905: a request older than the new, shorter ramp still holds until its peak has left the
    /// delay line: with a fast release, the gain would otherwise rise again before the pulse and
    /// only the final clip would catch it.
    #[test]
    fn limiter_shorter_lookahead_holds_requests_older_than_the_new_ramp() {
        let ceiling = -6.0f32;
        let pulse_at = 12000usize;
        let input: Vec<f32> = (0..48000)
            .map(|n| if (pulse_at..pulse_at + 48).contains(&n) { 0.9 } else { 0.08 * (2.0 * std::f32::consts::PI * 997.0 * n as f32 / SR).sin() })
            .collect();
        let mut lim = Limiter::new(SR, 1);
        lim.set_param("ceiling", ceiling);
        lim.set_param("true_peak", 0.0);
        lim.set_param("release", 1.0);
        lim.set_param("lookahead", 30.0);
        let lat = lim.latency();
        let mut y = input.clone();
        // 600 samples after the pulse came in: older than the 241-sample ramp of 5 ms
        let cut = pulse_at + 600;
        lim.process(&mut [&mut y[..cut]]);
        lim.set_param("lookahead", 5.0);
        lim.process(&mut [&mut y[cut..]]);
        let exit = pulse_at + lat;
        let before = y[exit - 240..exit - 1].iter().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!(before < 0.075, "the request was dropped before its pulse came out: peak before the pulse {before}");
    }

    /// #905: the longer window is held only for requests from before the ramp shortened. A
    /// look-ahead that keeps changing (keyframed) above the new value does not hold the 30 ms
    /// window forever: after a while the window is the current ramp's.
    #[test]
    fn limiter_changing_lookahead_does_not_renew_the_longer_window() {
        let mut lim = Limiter::new(SR, 1);
        lim.set_param("lookahead", 30.0);
        let mut y = vec![0.0f32; 4800];
        lim.process(&mut [&mut y]);
        lim.set_param("lookahead", 5.0);
        lim.process(&mut [&mut y[..100]]);
        let ten_ms = (0.010 * SR).round() as u64 + 1;
        for i in 0..40 {
            lim.set_param("lookahead", 10.0);
            lim.process(&mut [&mut y[..100]]);
            lim.set_param("lookahead", 6.0);
            lim.process(&mut [&mut y[..100]]);
            // once the 30 ms ramp's requests have aged out (1,441 samples), the window in use is
            // at most the 10 ms one the changes keep replacing
            if i >= 8 {
                assert!(lim.held_window() <= ten_ms, "change {i}: a {} sample window is still held", lim.held_window());
            }
        }
    }

    /// #905: at the default look-ahead (5 ms, the value the old fixed window had, and what the
    /// export loudness pass uses through `Limiter::new`) the new limiter's output is the old
    /// limiter's output shifted by the 25 ms the longer delay line adds, sample for sample, over a
    /// signal with a sine bed, two pulses over the ceiling and a burst: nothing but the delay
    /// changed for the default, and the delay is compensated through `latency()`.
    #[test]
    fn limiter_at_the_default_lookahead_is_the_old_limiter_delayed() {
        let input: Vec<f32> = (0..96000)
            .map(|n| {
                let t = n as f32 / SR;
                let bed = 0.3 * (2.0 * std::f32::consts::PI * 311.0 * t).sin();
                let pulse = if (20000..20080).contains(&n) || (50000..50010).contains(&n) { 1.4 } else { 0.0 };
                let burst = if (70000..74000).contains(&n) { 0.9 * (2.0 * std::f32::consts::PI * 2203.0 * t).sin() } else { 0.0 };
                bed + pulse + burst
            })
            .collect();
        for (ceiling_db, release_ms, true_peak) in [(-1.0f32, 60.0f32, true), (-6.0, 200.0, false), (-3.0, 10.0, true)] {
            let mut old = before_905::OldLimiter::new(SR, 1, ceiling_db, release_ms, true_peak);
            let mut old_out = input.clone();
            old.process(&mut [&mut old_out]);
            let mut new = Limiter::new(SR, 1);
            new.set_param("ceiling", ceiling_db);
            new.set_param("release", release_ms);
            new.set_param("true_peak", if true_peak { 1.0 } else { 0.0 });
            assert!((new.pv.v("lookahead") - 5.0).abs() < 1e-6, "the default look-ahead is the old fixed 5 ms");
            let mut new_out = input.clone();
            new.process(&mut [&mut new_out]);
            let shift = new.latency() - old.latency();
            assert_eq!(shift, (25.0 * 0.001 * SR).round() as usize, "the delay line grew by 25 ms");
            let worst = (0..input.len() - shift).map(|n| (new_out[n + shift] - old_out[n]).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-6, "ceiling {ceiling_db} dB release {release_ms} ms true peak {true_peak}: worst difference {worst}");
        }
    }
}
