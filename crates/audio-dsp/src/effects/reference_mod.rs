//! Reference-fitted models of the modulation and echo effects (#6411, #6342).
//!
//! Provenance: the structures and constants here were fitted to measurements of the reference
//! application's exports (A12/A13), recorded privately by a separate observer session, under the
//! clean-room rules as amended by RFC-0085. The models are FilmCraft's own small DSP; no measured
//! output is stored in this repository.
//!
//! * **Phaser:** a cascade of second-order all-pass sections with a fixed pole radius set by
//!   Intensity, swept in the log domain from `Upper Frequency × (1 − Depth)` up to the Upper
//!   Frequency by a raised-sine LFO, mixed 1 − mix / mix with the dry signal.
//! * **Flanger:** a dry tap and a symmetric pair of taps around it (an early one and a late one),
//!   the late one inside a feedback comb, so the wet signal reaches both before and after the dry
//!   signal. The dry path is delayed by a constant latency to make room for the early tap.
//! * **Chorus:** a mono band-limited wet voice, subtracted from the right channel and added to the
//!   left, behind a dry path scaled by a fitted constant (`CHORUS_DRY`).
//! * **Analog Delay:** one echo filter per mode (low-pass biquad and level, the Analog mode also
//!   inverts), a Trash-dependent echo level, and Spread as the mid/side balance of the echo input.
//!
//! Every engine is deterministic, allocation-free while processing and has a constant latency.

use std::f64::consts::PI;

use super::util::{DelayLine, Envelope, coef, wrap_phase};
use crate::{Smoothed, block_len, flush, flush32};

/// The two behaviours of a modulation effect that has a reference model.
pub(crate) const MODEL_CHOICES: &[&str] = &["Classic", "Reference"];

const SM: f32 = 20.0;

/// Most all-pass sections a reference Phaser runs.
pub(crate) const MAX_SECTIONS: usize = 12;

// ---------------------------------------------------------------------------------- phaser

/// Settings of the reference Phaser (already in DSP units).
pub(crate) struct PhaserSettings {
    pub stages: usize,
    /// Pole radius of every section, from Intensity.
    pub radius: f64,
    pub upper: f32,
    pub depth: f32,
    pub rate: f32,
    /// Left-channel LFO offset in cycles.
    pub diff: f64,
    /// Seconds before the clip's first sample at which the chain starts (negative: after it); the
    /// LFO is at 0 at the clip's first sample.
    pub warmup: f32,
    pub feedback: f32,
    pub mix: f32,
    pub gain: f32,
}

/// Pole radius of the Phaser's sections for an Intensity in 0..1 at sample rate `sr`: the radius
/// fitted at 48 kHz, taken to the power 48000 / `sr` so the notch width does not depend on the rate.
pub(crate) fn phaser_radius(intensity: f32, sr: f32) -> f64 {
    (0.02 + 0.96 * intensity.clamp(0.0, 1.0) as f64).powf(48000.0 / sr.max(1.0) as f64)
}

pub(crate) struct RefPhaser {
    z1: Vec<[f64; MAX_SECTIONS]>,
    z2: Vec<[f64; MAX_SECTIONS]>,
    fb_state: Vec<f64>,
    phase: f64,
    started: bool,
    radius: Smoothed,
    mix: Smoothed,
    fb: Smoothed,
    gain: Smoothed,
}

impl RefPhaser {
    pub(crate) fn new(channels: usize, sr: f32) -> Self {
        let ch = channels.max(1);
        let sm = |v| Smoothed::with_ms(v, sr, SM);
        RefPhaser {
            z1: vec![[0.0; MAX_SECTIONS]; ch],
            z2: vec![[0.0; MAX_SECTIONS]; ch],
            fb_state: vec![0.0; ch],
            phase: 0.0,
            started: false,
            radius: sm(0.0),
            mix: sm(0.0),
            fb: sm(0.0),
            gain: sm(1.0),
        }
    }

    pub(crate) fn set(&mut self, s: &PhaserSettings, snap: bool) {
        self.radius.set(s.radius as f32);
        self.mix.set(s.mix);
        self.fb.set(s.feedback);
        self.gain.set(s.gain);
        if snap {
            self.radius.snap();
            self.mix.snap();
            self.fb.snap();
            self.gain.snap();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.z1.iter_mut().for_each(|z| *z = [0.0; MAX_SECTIONS]);
        self.z2.iter_mut().for_each(|z| *z = [0.0; MAX_SECTIONS]);
        self.fb_state.iter_mut().for_each(|v| *v = 0.0);
        self.phase = 0.0;
        self.started = false;
        self.radius.snap();
        self.mix.snap();
        self.fb.snap();
        self.gain.snap();
    }

    pub(crate) fn process(&mut self, channels: &mut [&mut [f32]], s: &PhaserSettings, sr: f32) {
        let n = block_len(channels);
        let nch = channels.len().min(self.z1.len());
        if n == 0 {
            return;
        }
        if !self.started {
            self.phase = wrap_phase(-(s.rate as f64 * s.warmup as f64));
            self.started = true;
        }
        let stages = s.stages.clamp(1, MAX_SECTIONS);
        let upper = s.upper.min(sr * 0.45).max(20.0);
        let lowest = (upper * (1.0 - s.depth.clamp(0.0, 1.0))).max(20.0).min(upper);
        let ln_ratio = (lowest as f64 / upper as f64).ln();
        let step = s.rate as f64 / sr as f64;
        for i in 0..n {
            // Keep the fitted f64 coefficient once the ramp has settled.
            let r = if self.radius.is_smoothing() { self.radius.tick() as f64 } else { s.radius }.clamp(0.0, 0.999);
            let r2 = r * r;
            let (mix, fb, gain) = (self.mix.tick() as f64, self.fb.tick() as f64, self.gain.tick());
            for ch in 0..nch {
                let off = if ch == 0 { s.diff } else { 0.0 };
                let g = 0.5 - 0.5 * (2.0 * PI * wrap_phase(self.phase + off)).sin();
                let fc = upper as f64 * (ln_ratio * g).exp();
                let b1 = -2.0 * r * (2.0 * PI * fc / sr as f64).cos();
                let x = channels[ch][i] as f64;
                let mut y = x + fb * self.fb_state[ch];
                for k in 0..stages {
                    let o = r2 * y + self.z1[ch][k];
                    self.z1[ch][k] = flush(b1 * y - b1 * o + self.z2[ch][k]);
                    self.z2[ch][k] = flush(y - r2 * o);
                    y = o;
                }
                self.fb_state[ch] = flush(y);
                channels[ch][i] = (((1.0 - mix) * x + mix * y) * gain as f64) as f32;
            }
            self.phase = wrap_phase(self.phase + step);
        }
    }
}

// --------------------------------------------------------------------------------- flanger

/// Settings of the reference Flanger.
pub(crate) struct FlangerSettings {
    pub initial_ms: f32,
    pub final_ms: f32,
    pub phasing_deg: f32,
    /// Feedback in −1..1.
    pub feedback: f32,
    pub rate: f32,
    pub inverted: bool,
    pub special: bool,
    /// The reference's "Sinusoidal" switch: on sweeps linearly (triangle), off sweeps along a
    /// raised cosine.
    pub linear_sweep: bool,
    pub mix: f32,
    pub warmup: f32,
}

/// Longest delay a flanger sweep can reach, in milliseconds.
const FLANGER_MAX_MS: f32 = 20.0;
/// Level of each wet tap.
const FLANGER_TAP: f32 = 0.5;
/// Share of the stereo phasing the linear sweep keeps.
const LINEAR_PHASING_SHARE: f64 = 0.38;
/// Seconds of its cycle the sweep is already into when the clip starts.
const FLANGER_LEAD_S: f64 = 0.105;

/// Equivalent warm-up at the current rate after a sweep has already advanced by
/// `cycles` from its initial phase. Discard whole cycles before converting to f32.
pub fn sweep_warmup(flanger: bool, initial_hz: f64, pre_s: f32, cycles: f64, current_hz: f64) -> f32 {
    let lead = if flanger { FLANGER_LEAD_S } else { 0.0 };
    let phase = initial_hz * (lead - pre_s as f64) + cycles;
    (lead - phase.fract() / current_hz) as f32
}

pub(crate) struct RefFlanger {
    hist: Vec<DelayLine>,
    comb: Vec<DelayLine>,
    latency: usize,
    phase: f64,
    started: bool,
    initial_ms: Smoothed,
    final_ms: Smoothed,
    mix: Smoothed,
    fb: Smoothed,
}

impl RefFlanger {
    /// Constant latency (samples) of every reference flanger at `sr`.
    pub(crate) fn latency_for(sr: f32) -> usize {
        ((FLANGER_MAX_MS + 1.0) * 0.001 * sr).ceil() as usize
    }

    pub(crate) fn new(channels: usize, sr: f32) -> Self {
        let ch = channels.max(1);
        let latency = Self::latency_for(sr);
        let sm = |v| Smoothed::with_ms(v, sr, SM);
        RefFlanger {
            hist: vec![DelayLine::new(2 * latency + 4); ch],
            comb: vec![DelayLine::new(latency + 4); ch],
            latency,
            phase: 0.0,
            started: false,
            initial_ms: sm(0.0),
            final_ms: sm(0.0),
            mix: sm(0.0),
            fb: sm(0.0),
        }
    }

    pub(crate) fn latency(&self) -> usize {
        self.latency
    }

    pub(crate) fn set(&mut self, s: &FlangerSettings, snap: bool) {
        self.initial_ms.set(s.initial_ms);
        self.final_ms.set(s.final_ms);
        self.mix.set(s.mix);
        self.fb.set(s.feedback.clamp(-0.95, 0.95));
        if snap {
            self.initial_ms.snap();
            self.final_ms.snap();
            self.mix.snap();
            self.fb.snap();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.hist.iter_mut().for_each(DelayLine::reset);
        self.comb.iter_mut().for_each(DelayLine::reset);
        self.phase = 0.0;
        self.started = false;
        self.initial_ms.snap();
        self.final_ms.snap();
        self.mix.snap();
        self.fb.snap();
    }

    pub(crate) fn process(&mut self, channels: &mut [&mut [f32]], s: &FlangerSettings, sr: f32) {
        let n = block_len(channels);
        let nch = channels.len().min(self.hist.len());
        if n == 0 {
            return;
        }
        if !self.started {
            self.phase = wrap_phase(s.rate as f64 * (FLANGER_LEAD_S - s.warmup as f64));
            self.started = true;
        }
        let ms = sr * 0.001;
        let max_rho = FLANGER_MAX_MS * ms;
        let d = self.latency as f32;
        let phasing = s.phasing_deg as f64 / 360.0 * if s.linear_sweep { LINEAR_PHASING_SHARE } else { 1.0 };
        let (early, late, loop_sign) = if s.special {
            (0.0, 2.0 * FLANGER_TAP, 1.0)
        } else if s.inverted {
            (FLANGER_TAP, -FLANGER_TAP, 1.0)
        } else {
            (-FLANGER_TAP, -FLANGER_TAP, -1.0)
        };
        let step = s.rate as f64 / sr as f64;
        for i in 0..n {
            let r0 = (self.initial_ms.tick() * ms).clamp(0.0, max_rho);
            let r1 = (self.final_ms.tick() * ms).clamp(0.0, max_rho);
            let (mix, fb) = (self.mix.tick(), self.fb.tick() * loop_sign);
            for ch in 0..nch {
                let p = wrap_phase(self.phase + if ch >= 1 { phasing } else { 0.0 });
                let shape = if s.linear_sweep { 1.0 - (2.0 * p - 1.0).abs() } else { 0.5 - 0.5 * (2.0 * PI * p).cos() } as f32;
                let rho = r0 + (r1 - r0) * shape;
                let x = channels[ch][i];
                self.hist[ch].push(x);
                let dry = self.hist[ch].read(d);
                let early_tap = if early == 0.0 { 0.0 } else { early * self.hist[ch].read(d - rho) };
                let late_tap = late * self.hist[ch].read(d + rho - 1.0);
                // the comb's loop is one sample shorter than the sweep; its newest sample is
                // one sample old, so a loop of `l` samples reads at `l - 1`
                let looped = self.comb[ch].read((rho - 2.0).max(0.0));
                let c = late_tap + fb * looped;
                self.comb[ch].push(c);
                channels[ch][i] = (1.0 - mix) * dry + mix * (early_tap + c);
            }
            self.phase = wrap_phase(self.phase + step);
        }
    }
}

// ---------------------------------------------------------------------------------- chorus

/// Settings of the reference Chorus.
pub(crate) struct ChorusSettings {
    pub speed: f32,
    /// 0..1.
    pub width: f32,
    /// 0..1.
    pub intensity: f32,
    /// 0..1.
    pub transience: f32,
    /// 0..1.
    pub mix: f32,
    pub warmup: f32,
}

/// Fitted level the dry signal keeps when the wet voice is fully in (about -0.69 dB).
const CHORUS_DRY: f32 = 0.924;
/// Longest voice delay (ms), reached at Width 0, and how far Width 100 % pulls it in.
const CHORUS_DELAY_MS: f32 = 9.56;
const CHORUS_SWING_MS: f32 = 1.4;

pub(crate) struct RefChorus {
    line: DelayLine,
    low: f64,
    band: f64,
    fast: Envelope,
    slow: Envelope,
    phase: f64,
    started: bool,
    mix: Smoothed,
    width: Smoothed,
    intensity: Smoothed,
}

impl RefChorus {
    pub(crate) fn new(sr: f32) -> Self {
        let sm = |v| Smoothed::with_ms(v, sr, SM);
        RefChorus {
            line: DelayLine::new((0.012 * sr) as usize),
            low: 0.0,
            band: 0.0,
            fast: Envelope::default(),
            slow: Envelope::default(),
            phase: 0.0,
            started: false,
            mix: sm(0.0),
            width: sm(0.0),
            intensity: sm(0.0),
        }
    }

    pub(crate) fn set(&mut self, s: &ChorusSettings, snap: bool) {
        self.mix.set(s.mix);
        self.width.set(s.width);
        self.intensity.set(s.intensity);
        if snap {
            self.mix.snap();
            self.width.snap();
            self.intensity.snap();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.line.reset();
        self.low = 0.0;
        self.band = 0.0;
        self.fast.env = 0.0;
        self.slow.env = 0.0;
        self.phase = 0.0;
        self.started = false;
        self.mix.snap();
        self.width.snap();
        self.intensity.snap();
    }

    pub(crate) fn process(&mut self, channels: &mut [&mut [f32]], n: usize, s: &ChorusSettings, sr: f32) {
        if n == 0 || channels.is_empty() {
            return;
        }
        if !self.started {
            self.phase = wrap_phase(-(s.speed as f64 * s.warmup as f64));
            self.started = true;
        }
        let nch = channels.len();
        let ms = sr * 0.001;
        let a_hp = 1.0 - (-2.0 * PI * 150.0 / sr as f64).exp();
        let a_lp = 1.0 - (-2.0 * PI * 8000.0 / sr as f64).exp();
        let (fa, fr, sa, sr_) = (coef(0.5, sr), coef(20.0, sr), coef(30.0, sr), coef(200.0, sr));
        let step = s.speed as f64 / sr as f64;
        for i in 0..n {
            let (mix, width, inten) = (self.mix.tick(), self.width.tick(), self.intensity.tick());
            let mono = if nch >= 2 { 0.5 * (channels[0][i] + channels[1][i]) } else { channels[0][i] };
            // band-limit the voice: one-pole high-pass near 150 Hz, one-pole low-pass near 8 kHz
            self.low = flush(self.low + a_hp * (mono as f64 - self.low));
            self.band = flush(self.band + a_lp * (mono as f64 - self.low - self.band));
            let voice = self.band as f32;
            let u = (0.5 - 0.5 * (2.0 * PI * self.phase).cos()) as f32;
            let delay = (CHORUS_DELAY_MS - CHORUS_SWING_MS * width * u) * ms;
            let y = self.line.read(delay - 1.0);
            self.line.push(flush32(voice + 0.28 * inten * y));
            let mut wet = (0.11 + 0.70 * inten) * y * (2.0 * mix);
            if s.transience > 0.0 {
                let a = mono.abs();
                let f = self.fast.tick(fa, fr, a);
                let sl = self.slow.tick(sa, sr_, a);
                let boost = if sl > 1e-9 { ((f - sl) / sl).clamp(0.0, 2.0) } else { 0.0 };
                wet *= 1.0 + s.transience * boost;
            }
            let dry = 1.0 - (1.0 - CHORUS_DRY) * (2.0 * mix).min(1.0);
            for (ch, c) in channels.iter_mut().enumerate() {
                let w = match (nch, ch) {
                    (1, _) => wet,
                    (_, 0) => wet,
                    (_, 1) => -wet,
                    _ => 0.0,
                };
                c[i] = dry * c[i] + w;
            }
            self.phase = wrap_phase(self.phase + step);
        }
    }
}

// -------------------------------------------------------------------------- analog delay

/// Echo filter of one Analog Delay mode: a low-pass biquad, a level (negative inverts) and the
/// samples at 48 kHz the echo arrives later than the Delay setting (a fitted constant, scaled with the
/// sample rate).
pub(crate) struct EchoVoice {
    pub cutoff: f32,
    pub q: f32,
    pub level: f32,
    pub offset: f32,
}

/// Tape, Tape/Tube and Analog.
pub(crate) const ECHO_VOICES: [EchoVoice; 3] = [
    EchoVoice { cutoff: 6295.0, q: 0.343, level: 1.056, offset: 1.15 },
    EchoVoice { cutoff: 4133.0, q: 0.579, level: 0.702, offset: 1.65 },
    EchoVoice { cutoff: 1508.0, q: 0.897, level: -1.474, offset: 2.4 },
];

/// Echo level for a Trash setting in 0..2, relative to the default 25 %.
pub(crate) fn trash_level(trash: f32) -> f32 {
    let t = trash.clamp(0.0, 2.0);
    let at = |t: f32| 1.017 + 0.787 * t * t;
    at(t) / at(0.25)
}

/// RBJ low-pass biquad, direct form II transposed.
#[derive(Clone, Copy, Default)]
pub(crate) struct Biquad {
    z1: f64,
    z2: f64,
}

impl Biquad {
    pub(crate) fn lowpass(cutoff: f32, q: f32, sr: f32) -> [f64; 5] {
        let w0 = 2.0 * PI * (cutoff.min(sr * 0.45).max(20.0) as f64) / sr as f64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        let a0 = 1.0 + alpha;
        [(1.0 - c) / 2.0 / a0, (1.0 - c) / a0, (1.0 - c) / 2.0 / a0, -2.0 * c / a0, (1.0 - alpha) / a0]
    }
    #[inline]
    pub(crate) fn tick(&mut self, k: &[f64; 5], x: f64) -> f64 {
        let y = k[0] * x + self.z1;
        self.z1 = flush(k[1] * x - k[3] * y + self.z2);
        self.z2 = flush(k[2] * x - k[4] * y);
        y
    }
    pub(crate) fn reset(&mut self) {
        *self = Biquad::default();
    }
}

#[cfg(test)]
mod tests {
    use crate::AudioEffect;
    use crate::effects::create_effect;
    use crate::testutil::*;

    #[test]
    fn trash_keeps_its_reference_level_and_continues_above_one_hundred_percent() {
        assert_eq!(super::trash_level(0.25), 1.0);
        assert!(super::trash_level(2.0) > super::trash_level(1.0));
    }

    const SR: f32 = 48000.0;

    fn fx(id: &str, params: &[(&str, f32)]) -> Box<dyn AudioEffect> {
        let mut e = create_effect(id, SR, 2).unwrap_or_else(|| panic!("no effect {id}"));
        for (p, v) in params {
            assert!(e.set_param(p, *v), "{id}.{p}");
        }
        e.reset();
        e
    }

    /// Process `l`/`r` (plus the effect's latency of silence) and return the output with the latency
    /// removed, so sample `i` of the output answers sample `i` of the input.
    fn run(e: &mut dyn AudioEffect, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let lat = e.latency();
        let (mut a, mut b) = (l.to_vec(), r.to_vec());
        a.extend(std::iter::repeat_n(0.0, lat));
        b.extend(std::iter::repeat_n(0.0, lat));
        for (ca, cb) in a.chunks_mut(256).zip(b.chunks_mut(256)) {
            e.process(&mut [ca, cb]);
        }
        (a[lat..].to_vec(), b[lat..].to_vec())
    }

    fn impulse(n: usize, at: usize) -> Vec<f32> {
        let mut x = vec![0.0f32; n];
        x[at] = 0.5;
        x
    }

    /// Depth of the amplitude modulation of a steady tone: spread of its 10 ms envelope over the
    /// mean, from 1 s on.
    fn am_depth(y: &[f32]) -> f64 {
        let w = SR as usize / 100;
        let env: Vec<f64> = y[SR as usize..].chunks_exact(w).map(rms).collect();
        let mean = env.iter().sum::<f64>() / env.len() as f64;
        (env.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / env.len() as f64).sqrt() / mean
    }

    /// Magnitude (dB) of the left channel's response to an impulse at the given frequencies.
    fn response_db(e: &mut dyn AudioEffect, freqs: &[f64]) -> Vec<f64> {
        let n = 8192;
        let (y, _) = run(e, &impulse(n, 0), &vec![0.0; n]);
        freqs
            .iter()
            .map(|&f| {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (i, &v) in y.iter().enumerate() {
                    let w = 2.0 * std::f64::consts::PI * f * i as f64 / SR as f64;
                    re += v as f64 * w.cos();
                    im -= v as f64 * w.sin();
                }
                db(re.hypot(im) / 0.5)
            })
            .collect()
    }

    fn log_grid(lo: f64, hi: f64, n: usize) -> Vec<f64> {
        (0..n).map(|i| lo * (hi / lo).powf(i as f64 / (n - 1) as f64)).collect()
    }

    /// Local minima deeper than `depth` dB.
    fn notches(r: &[f64], depth: f64) -> usize {
        (1..r.len() - 1).filter(|&i| r[i] < depth && r[i] <= r[i - 1] && r[i] <= r[i + 1]).count()
    }

    #[test]
    fn empty_blocks_do_not_latch_the_initial_sweep() {
        for id in ["phaser", "flanger_reference", "chorus_flanger"] {
            let settings: &[(&str, f32)] = if id == "flanger_reference" { &[] } else { &[("model", 1.0)] };
            let render = |empty| {
                let mut e = fx(id, settings);
                if empty {
                    e.process(&mut [&mut [], &mut []]);
                }
                assert!(e.set_param("warmup", 0.37));
                run(e.as_mut(), &impulse(4096, 0), &impulse(4096, 0))
            };
            assert!(render(true) == render(false), "{id}");
        }
    }

    const PHASER_AT_REF: [(&str, f32); 5] = [("stages", 2.0), ("intensity", 95.0), ("depth", 70.0), ("upper_freq", 14000.0), ("mix", 50.0)];

    #[test]
    fn phaser_model_only_turns_the_phase_of_a_steady_tone() {
        let tone = sine(440.0, 0.5, SR as f64, 3 * SR as usize, 0.0);
        let mut settings = PHASER_AT_REF.to_vec();
        settings.push(("rate", 1.0));
        let classic = run(fx("phaser", &settings).as_mut(), &tone, &tone).0;
        settings.push(("model", 1.0));
        let reference = run(fx("phaser", &settings).as_mut(), &tone, &tone).0;
        assert!(am_depth(&classic) > 0.1, "the classic sweep crosses the tone: {}", am_depth(&classic));
        assert!(am_depth(&reference) < 0.03, "{}", am_depth(&reference));
    }

    #[test]
    fn phaser_depth_sweeps_the_notch_down_into_the_audio_range() {
        let tone = sine(200.0, 0.5, SR as f64, 2 * SR as usize, 0.0);
        let dip = |depth: f32| {
            let y = run(fx("phaser", &[("model", 1.0), ("depth", depth), ("rate", 1.0), ("stages", 2.0)]).as_mut(), &tone, &tone).0;
            let w = SR as usize / 100;
            y[SR as usize / 2..].chunks_exact(w).map(rms).fold(f64::MAX, f64::min) / rms(&tone)
        };
        assert!(db(dip(100.0)) < -15.0, "a full sweep reaches 200 Hz: {}", db(dip(100.0)));
        assert!(db(dip(0.0)) > -1.0, "no sweep, no notch at 200 Hz: {}", db(dip(0.0)));
    }

    #[test]
    fn phaser_stages_set_the_number_of_notches_and_intensity_their_width() {
        let grid = log_grid(100.0, 20000.0, 400);
        let static_phaser = |stages: f32, intensity: f32| {
            fx("phaser", &[("model", 1.0), ("depth", 0.0), ("upper_freq", 3000.0), ("stages", stages), ("intensity", intensity), ("mix", 50.0)])
        };
        let two = notches(&response_db(static_phaser(2.0, 95.0).as_mut(), &grid), -15.0);
        let six = notches(&response_db(static_phaser(6.0, 95.0).as_mut(), &grid), -15.0);
        assert!(two >= 1 && six > two, "{two} notches with 2 stages, {six} with 6");
        let narrow = response_db(static_phaser(2.0, 95.0).as_mut(), &grid).iter().filter(|&&v| v < -3.0).count();
        let wide = response_db(static_phaser(2.0, 40.0).as_mut(), &grid).iter().filter(|&&v| v < -3.0).count();
        assert!(narrow < wide, "a higher intensity gives narrower notches: {narrow} against {wide}");
    }

    #[test]
    fn phaser_phase_difference_offsets_the_left_sweep_and_warmup_shifts_the_cycle() {
        let n = SR as usize;
        let noise: Vec<f32> = {
            let mut r = Rng::new(9);
            (0..n).map(|_| r.uniform() * 0.5).collect()
        };
        let run_with = |extra: &[(&str, f32)]| {
            let mut s = vec![("model", 1.0), ("depth", 100.0), ("rate", 1.0), ("phase_diff", 0.0)];
            s.extend_from_slice(extra);
            run(fx("phaser", &s).as_mut(), &noise, &noise)
        };
        let together = run_with(&[]);
        assert!(together.0 == together.1, "equal sweeps keep identical channels equal");
        let apart = run_with(&[("phase_diff", 180.0)]);
        let gap = apart.0.iter().zip(&apart.1).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(gap > 0.05, "{gap}");
        // one second of warm-up at 1 Hz is a whole cycle: the same sound; a quarter is not
        assert!(run_with(&[("warmup", 1.0)]).0 == together.0);
        assert!(run_with(&[("warmup", 0.25)]).0 != together.0);
    }

    #[test]
    fn flanger_model_has_one_constant_latency_and_the_classic_one_none() {
        let latency = |id: &str, p: &[(&str, f32)]| fx(id, p).latency();
        let reference = latency("flanger_reference", &[]);
        assert!(reference >= (0.020 * SR) as usize, "room for the longest sweep: {reference}");
        assert_eq!(reference, latency("flanger_reference", &[("initial_delay", 0.1), ("final_delay", 20.0), ("feedback", -100.0), ("mix", 100.0)]));
        assert_eq!(latency("flanger", &[]), 0);
    }

    /// Static sweep of 3 ms (144 samples), no feedback, 50 % mix: an impulse in the left channel.
    fn flanger_taps(extra: &[(&str, f32)]) -> (Vec<f32>, usize, usize) {
        let mut s = vec![("initial_delay", 3.0), ("final_delay", 3.0), ("feedback", 0.0), ("mix", 50.0)];
        s.extend_from_slice(extra);
        let mut e = fx("flanger_reference", &s);
        let lat = e.latency();
        let at = 4000;
        let n = at + lat + 2000;
        let mut a = impulse(n, at);
        let mut b = vec![0.0f32; n];
        for (ca, cb) in a.chunks_mut(256).zip(b.chunks_mut(256)) {
            e.process(&mut [ca, cb]);
        }
        (a, at + lat, 144)
    }

    #[test]
    fn flanger_wet_taps_straddle_the_dry_signal() {
        let (y, dry, rho) = flanger_taps(&[]);
        assert!((y[dry] - 0.25).abs() < 0.01, "the dry impulse keeps 1 - mix of its level: {}", y[dry]);
        let near = |c: usize| (c - 2..=c + 2).map(|i| y[i].abs()).fold(0.0f32, f32::max);
        let (early, late) = (near(dry - rho), near(dry + rho - 1));
        assert!(early > 0.05 && late > 0.05, "a wet tap on each side of the dry signal: {early}, {late}");
        // and nothing before the early tap or between the taps and the dry signal
        assert!(y[..dry - rho - 4].iter().all(|v| v.abs() < 1e-6));
        assert!(y[dry - rho + 4..dry - 4].iter().all(|v| v.abs() < 1e-6));
        // the classic flanger has no output before the impulse and no latency
        let mut c = fx("flanger", &[("initial_delay", 3.0), ("final_delay", 3.0), ("feedback", 0.0), ("mix", 50.0)]);
        let mut a = impulse(8000, 4000);
        let mut b = vec![0.0f32; 8000];
        c.process(&mut [&mut a, &mut b]);
        assert!(a[..4000].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn flanger_feedback_alternates_in_sign_unless_inverted() {
        let echo = |extra: &[(&str, f32)]| {
            let (y, dry, rho) = flanger_taps(&[("feedback", 60.0)].iter().chain(extra).copied().collect::<Vec<_>>());
            let near = |c: usize| (c - 2..=c + 2).map(|i| y[i]).fold(0.0f32, |m, v| if v.abs() > m.abs() { v } else { m });
            (near(dry + rho - 1), near(dry + 2 * (rho - 1)))
        };
        let (a, b) = echo(&[]);
        assert!(a * b < 0.0 && b.abs() < a.abs(), "{a} then {b}");
        let (a, b) = echo(&[("inverted", 1.0)]);
        assert!(a * b > 0.0 && b.abs() < a.abs(), "inverted: {a} then {b}");
        // the special mode drops the early tap
        let (y, dry, rho) = flanger_taps(&[("special", 1.0)]);
        assert!(y[dry - rho - 2..dry - 4].iter().all(|v| v.abs() < 1e-6));
        assert!(y[dry + rho - 3..dry + rho + 1].iter().any(|v| *v > 0.05));
    }

    #[test]
    fn flanger_sweep_is_linear_when_the_reference_switch_is_on() {
        // an impulse at time t sees the early tap at `dry - rho(t)`: compare the two sweeps there
        let tap_at = |t: f64, linear: f32| {
            let mut e = fx(
                "flanger_reference",
                &[("initial_delay", 0.1), ("final_delay", 20.0), ("feedback", 0.0), ("mix", 100.0), ("rate", 1.0), ("sinusoidal", linear)],
            );
            let lat = e.latency();
            let at = (t * SR as f64) as usize;
            let n = at + lat + 2000;
            let mut a = impulse(n, at);
            let mut b = vec![0.0f32; n];
            for (ca, cb) in a.chunks_mut(256).zip(b.chunks_mut(256)) {
                e.process(&mut [ca, cb]);
            }
            let early = a[at..at + lat].iter().enumerate().max_by(|x, y| x.1.abs().total_cmp(&y.1.abs())).map_or(0, |p| p.0);
            (lat - early) as f64
        };
        // early in the cycle (the sweep starts a little into it) the linear sweep is further along
        let (cos, lin) = (tap_at(0.1, 0.0), tap_at(0.1, 1.0));
        assert!(lin > cos + 20.0, "{lin} against {cos}");
    }

    #[test]
    fn chorus_model_keeps_the_level_and_puts_the_wet_voice_in_opposite_channels() {
        let n = 2 * SR as usize;
        let (l, r) = {
            let mut g = Rng::new(21);
            let a = |g: &mut Rng| -> Vec<f32> { (0..n).map(|_| g.uniform() * 0.5).collect() };
            (a(&mut g), a(&mut g))
        };
        let level = |model: f32| {
            let (a, _) = run(fx("chorus_flanger", &[("model", model)]).as_mut(), &l, &r);
            db(rms(&a[SR as usize / 2..]) / rms(&l[SR as usize / 2..]))
        };
        assert!(level(1.0).abs() < 1.0, "{}", level(1.0));
        assert!(level(0.0) < -3.0, "the classic chorus is quieter: {}", level(0.0));
        // a mono input comes out with opposite wet in the two channels, more of it at a higher intensity
        let side = |intensity: f32| {
            let (a, b) = run(fx("chorus_flanger", &[("model", 1.0), ("intensity", intensity)]).as_mut(), &l, &l);
            rms(&a.iter().zip(&b).map(|(x, y)| x - y).collect::<Vec<_>>())
        };
        assert!(side(0.0) > 0.0 && side(100.0) > 2.0 * side(0.0), "{} {}", side(0.0), side(100.0));
    }

    #[test]
    fn chorus_model_leaves_the_flanger_mode_and_a_dry_mix_alone() {
        let x: Vec<f32> = {
            let mut g = Rng::new(5);
            (0..9000).map(|_| g.uniform() * 0.5).collect()
        };
        let a = run(fx("chorus_flanger", &[("mode", 1.0)]).as_mut(), &x, &x);
        let b = run(fx("chorus_flanger", &[("mode", 1.0), ("model", 1.0)]).as_mut(), &x, &x);
        assert!(a == b, "the combined effect's Flanger mode has no reference model");
        let dry = run(fx("chorus_flanger", &[("model", 1.0), ("mix", 0.0), ("transience", 0.0)]).as_mut(), &x, &x);
        assert!(dry.0.iter().zip(&x).all(|(y, x)| (y - x).abs() < 1e-5), "mix 0 passes the signal");
    }

    /// The left echo of a unit impulse at 1 s through the Analog Delay set to a 300 ms single echo.
    fn echo(extra: &[(&str, f32)], input_right: bool) -> (Vec<f32>, Vec<f32>) {
        let mut s = vec![("dry", 0.0), ("wet", 100.0), ("delay", 300.0), ("feedback", 0.0), ("trash", 25.0), ("spread", 100.0), ("model", 1.0)];
        s.extend_from_slice(extra);
        let n = 3 * SR as usize;
        let mut a = if input_right { vec![0.0; n] } else { impulse(n, 48000) };
        let mut b = if input_right { impulse(n, 48000) } else { vec![0.0; n] };
        let mut e = fx("analog_delay", &s);
        for (ca, cb) in a.chunks_mut(256).zip(b.chunks_mut(256)) {
            e.process(&mut [ca, cb]);
        }
        (a, b)
    }

    fn echo_at(y: &[f32]) -> &[f32] {
        &y[48000 + 14400 - 100..48000 + 14400 + 100]
    }

    #[test]
    fn analog_delay_model_filters_the_first_echo_and_inverts_in_analog_mode() {
        let spread_over = |y: &[f32]| {
            let e: f64 = y.iter().map(|v| (*v as f64).powi(2)).sum();
            let peak = y.iter().map(|v| (*v as f64).powi(2)).fold(0.0, f64::max);
            peak / e
        };
        let tape = echo(&[("mode", 0.0)], false).0;
        let classic = {
            let mut e = fx("analog_delay", &[("dry", 0.0), ("wet", 100.0), ("delay", 300.0), ("feedback", 0.0), ("spread", 0.0)]);
            let mut a = impulse(3 * SR as usize, 48000);
            let mut b = vec![0.0f32; a.len()];
            e.process(&mut [&mut a, &mut b]);
            a
        };
        assert!(spread_over(echo_at(&classic)) > 0.9, "the classic first echo is a single sample");
        assert!(spread_over(echo_at(&tape)) < 0.5, "the reference first echo is smeared by its filter: {}", spread_over(echo_at(&tape)));
        let peak_of = |y: &[f32]| y.iter().copied().fold(0.0f32, |m, v| if v.abs() > m.abs() { v } else { m });
        assert!(peak_of(echo_at(&tape)) > 0.0);
        assert!(peak_of(echo_at(&echo(&[("mode", 2.0)], false).0)) < 0.0, "Analog mode inverts the echo");
        // Tape/Tube is darker and quieter than Tape, Analog darker still
        let peak = |m: f32| peak_of(echo_at(&echo(&[("mode", m)], false).0)).abs();
        assert!(peak(1.0) < peak(0.0));
        // the echo arrives at the Delay setting
        let at = echo_at(&tape).iter().enumerate().max_by(|x, y| x.1.abs().total_cmp(&y.1.abs())).map_or(0, |p| p.0);
        assert!(at.abs_diff(100) <= 6, "{at}");
    }

    #[test]
    fn analog_delay_trash_raises_the_echo_and_spread_moves_it_between_the_channels() {
        let energy = |trash: f32| echo_at(&echo(&[("trash", trash)], false).0).iter().map(|v| (*v as f64).powi(2)).sum::<f64>();
        assert!(energy(0.0) < energy(25.0) && energy(25.0) < energy(100.0));
        // an impulse in the left channel only: at Spread 100 % the right channel stays silent, at 0 % both hear it equally
        let (_, right) = echo(&[], false);
        assert!(right.iter().all(|v| v.abs() < 1e-6));
        let (l0, r0) = echo(&[("spread", 0.0)], false);
        let (el, er) = (rms(echo_at(&l0)), rms(echo_at(&r0)));
        assert!(er > 0.0 && (el / er - 1.0).abs() < 0.05, "{el} {er}");
    }
}
