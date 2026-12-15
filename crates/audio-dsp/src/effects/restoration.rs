//! Restoration: DeHum (harmonic notch comb) and DeNoise (STFT spectral gating).

use super::stft::{Pairing, Plan, Spectral, StftChannel, fft_size, stream};
use crate::biquad::{Biquad, Coeffs, FilterType};
use crate::{AudioEffect, ParamSpec, ParamValues, Smoothed, Unit, block_len, db_to_gain, param_plumbing};

const MAX_HARMONICS: usize = 10;

/// A notch's zeros sit on its centre frequency whatever its Q; Q only sets how fast the notch
/// settles on a hum that starts (about `Q / (π·f)` per neper, so ~0.7 s for 40 dB at 60 Hz, Q 30).
/// A fresh DeHum therefore starts its fundamental's notch at this Q, which settles within about
/// 50 ms, and the harmonics' notches at the same width; it holds them for `START_HOLD_S` from the
/// first non-silent sample and then narrows them to the set Q over `START_GLIDE_S`.
const START_Q: f64 = 2.0;
const START_HOLD_S: f64 = 0.05;
const START_GLIDE_S: f64 = 0.4;
/// Samples between coefficient updates during the start-up glide.
const START_STEP: usize = 16;

/// Removes mains hum: a cascade of notches at the fundamental (50/60 Hz) and its harmonics.
pub struct DeHum {
    pv: ParamValues,
    sr: f32,
    coeffs: [Coeffs; MAX_HARMONICS],
    /// Per-stage enable cross-fade (so changing the harmonic count is click-free).
    stage_mix: [Smoothed; MAX_HARMONICS],
    state: Vec<[Biquad; MAX_HARMONICS]>,
    amount: Smoothed,
    /// Waiting for the first non-silent sample since `new`/`reset`: the start-up Q is held.
    armed: bool,
    /// Samples since that first non-silent sample, up to `start_len`.
    since_onset: usize,
    start_len: usize,
}

impl DeHum {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::choice("frequency", "Frequency", &["50 Hz", "60 Hz"], 0),
        ParamSpec::new("harmonics", "Harmonics", 1.0, MAX_HARMONICS as f32, 8.0, Unit::None),
        ParamSpec::log("q", "Notch Q", 1.0, 100.0, 60.0, Unit::Q),
        ParamSpec::new("amount", "Amount", 0.0, 100.0, 100.0, Unit::Percent),
    ];

    pub fn new(sample_rate: f32, channels: usize) -> Self {
        let mut s = DeHum {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            coeffs: [Coeffs::IDENTITY; MAX_HARMONICS],
            stage_mix: [Smoothed::with_ms(0.0, sample_rate, 20.0); MAX_HARMONICS],
            state: vec![[Biquad::new(); MAX_HARMONICS]; channels.max(1)],
            amount: Smoothed::with_ms(1.0, sample_rate, 20.0),
            armed: true,
            since_onset: 0,
            start_len: ((START_HOLD_S + START_GLIDE_S) * sample_rate as f64).round() as usize,
        };
        s.apply_params(true);
        s
    }

    /// The fundamental's notch Q at the current point of the start-up: `START_Q` (or the set Q, if lower) until
    /// the hold ends, then an exponential glide that reaches the set Q exactly.
    fn current_q(&self) -> f64 {
        let q = self.pv.v("q") as f64;
        let start = START_Q.min(q);
        if self.since_onset >= self.start_len {
            return q;
        }
        // Only the steps the audio loop designs at count: a redesign at any other sample (a host
        // re-sending unchanged parameters at a block or request start) must reproduce the
        // coefficients in force, or the output would depend on where the blocks are cut.
        let stepped = self.since_onset / START_STEP * START_STEP;
        let t = stepped as f64 / self.sr as f64 - START_HOLD_S;
        if t <= 0.0 { start } else { start * (q / start).powf(t / START_GLIDE_S) }
    }

    fn design_notches(&mut self) {
        let f0 = if self.pv.idx("frequency") == 1 { 60.0 } else { 50.0 };
        let (q1, q) = (self.current_q(), self.pv.v("q") as f64);
        for k in 0..MAX_HARMONICS {
            // During the start-up every notch has the fundamental's width (and settling time),
            // so the program between the harmonics keeps its level.
            let qk = (q1 * (k + 1) as f64).min(q);
            self.coeffs[k] = Coeffs::design(FilterType::Notch, self.sr as f64, f0 * (k + 1) as f64, qk, 0.0);
        }
    }

    fn apply_params(&mut self, snap: bool) {
        let f0 = if self.pv.idx("frequency") == 1 { 60.0 } else { 50.0 };
        let h = self.pv.v("harmonics").round() as usize;
        self.design_notches();
        for k in 0..MAX_HARMONICS {
            let f = f0 * (k + 1) as f64;
            let active = k < h && f < self.sr as f64 * 0.45;
            self.stage_mix[k].set(if active { 1.0 } else { 0.0 });
            if snap {
                self.stage_mix[k].snap();
            }
        }
        self.amount.set(self.pv.v("amount") / 100.0);
        if snap {
            self.amount.snap();
        }
    }
}

impl AudioEffect for DeHum {
    param_plumbing!("dehum");
    fn reset(&mut self) {
        self.state.iter_mut().for_each(|s| s.iter_mut().for_each(Biquad::reset));
        self.stage_mix.iter_mut().for_each(Smoothed::snap);
        self.amount.snap();
        self.armed = true;
        self.since_onset = 0;
        self.design_notches();
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        let nch = channels.len().min(self.state.len());
        for i in 0..n {
            // Start-up: the glide is timed from the first non-silent sample, so a silent
            // pre-roll does not use it up before the hum arrives.
            if self.armed && channels[..nch].iter().any(|c| c[i] != 0.0) {
                self.armed = false;
            }
            if !self.armed && self.since_onset < self.start_len {
                self.since_onset += 1;
                if self.since_onset.is_multiple_of(START_STEP) || self.since_onset == self.start_len {
                    self.design_notches();
                }
            }
            let mut mix = [0.0f64; MAX_HARMONICS];
            for (m, s) in mix.iter_mut().zip(self.stage_mix.iter_mut()) {
                *m = s.tick() as f64;
            }
            let amt = self.amount.tick() as f64;
            for ch in 0..nch {
                let dry = channels[ch][i] as f64;
                let mut x = dry;
                for k in 0..MAX_HARMONICS {
                    let st = &mut self.state[ch][k];
                    if mix[k] > 0.0 {
                        let y = st.tick(&self.coeffs[k], x);
                        x += mix[k] * (y - x);
                    } else {
                        st.reset();
                    }
                }
                channels[ch][i] = (dry + amt * (x - dry)) as f32;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// Minimum-statistics sub-windows.
const MS_SUBWINDOWS: usize = 8;
/// Length of the minimum-statistics search window (seconds).
const MS_WINDOW_S: f32 = 1.5;
/// Bias compensation of the minimum of smoothed periodograms (≈ +4 dB).
const MS_BIAS: f32 = 2.5;
const PSD_SMOOTH: f32 = 0.8;
/// Start-up: frames after the window has filled with signal during which the smoothed PSD settles
/// before it feeds the minimum (a single periodogram's minimum would sit far below the floor).
const PSD_SETTLE_FRAMES: usize = 4;
/// A frame below this energy (relative to `n²`, about -143 dBFS of white noise) is digital
/// silence: the zeros before a fresh chain's first sample or the renderer's silent pre-roll.
const SILENT_ENERGY: f32 = 1e-15;

#[derive(Clone, Debug)]
struct NoiseState {
    psd: Vec<f32>,
    cur_min: Vec<f32>,
    ring: Vec<f32>,
    ring_pos: usize,
    frames_in_sub: usize,
    gains: Vec<f32>,
    started: bool,
    /// Consecutive non-silent, finite frames since `new`/`reset`, up to the end of the start-up.
    live: usize,
}

impl NoiseState {
    fn new(bins: usize) -> Self {
        NoiseState {
            psd: vec![0.0; bins],
            cur_min: vec![f32::INFINITY; bins],
            ring: vec![f32::INFINITY; bins * MS_SUBWINDOWS],
            ring_pos: 0,
            frames_in_sub: 0,
            gains: vec![1.0; bins],
            started: false,
            live: 0,
        }
    }
    fn reset(&mut self) {
        self.psd.iter_mut().for_each(|v| *v = 0.0);
        self.cur_min.iter_mut().for_each(|v| *v = f32::INFINITY);
        self.ring.iter_mut().for_each(|v| *v = f32::INFINITY);
        self.gains.iter_mut().for_each(|v| *v = 1.0);
        self.ring_pos = 0;
        self.frames_in_sub = 0;
        self.started = false;
        self.live = 0;
    }
}

/// Broadband noise reduction by spectral gating: the noise floor of every STFT bin is tracked
/// continuously with minimum statistics (so no "learn" step is needed), and bins that do not
/// rise above `floor × threshold` are attenuated by `reduction`, with per-bin attack/release
/// and light frequency smoothing to avoid musical noise.
pub struct DeNoise {
    pv: ParamValues,
    n: usize,
    hop: usize,
    sub_frames: usize,
    spec: Spectral,
    stft: Vec<StftChannel>,
    noise: Vec<NoiseState>,
    smoothed_gains: Vec<f32>,
    floor: f32,
    thr: f32,
    release: f32,
}

impl DeNoise {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("reduction", "Reduction", 0.0, 40.0, 12.0, Unit::Decibels),
        ParamSpec::new("threshold", "Threshold", 0.0, 20.0, 6.0, Unit::Decibels),
        ParamSpec::new("smoothing", "Smoothing", 0.0, 100.0, 50.0, Unit::Percent),
    ];

    pub fn new(sample_rate: f32, channels: usize) -> Self {
        let n = fft_size(sample_rate);
        let hop = n / 4;
        let bins = n / 2 + 1;
        let sub_frames = ((MS_WINDOW_S * sample_rate / hop as f32 / MS_SUBWINDOWS as f32).round() as usize).max(1);
        let ch = channels.max(1);
        let mut s = DeNoise {
            pv: ParamValues::new(Self::PARAMS),
            n,
            hop,
            sub_frames,
            spec: Spectral::new(n, true),
            stft: vec![StftChannel::new(n); ch],
            noise: vec![NoiseState::new(bins); ch],
            smoothed_gains: vec![1.0; bins],
            floor: 1.0,
            thr: 1.0,
            release: 0.5,
        };
        s.apply_params(true);
        s
    }

    fn apply_params(&mut self, _snap: bool) {
        self.floor = db_to_gain(-self.pv.v("reduction"));
        self.thr = 10f32.powf(self.pv.v("threshold") / 10.0);
        // 0 % → fast (0.6 per frame), 100 % → slow (0.03 per frame).
        self.release = 0.6 - 0.57 * self.pv.v("smoothing") / 100.0;
    }
}

impl AudioEffect for DeNoise {
    param_plumbing!("denoise");
    fn latency(&self) -> usize {
        self.n
    }
    fn reset(&mut self) {
        self.stft.iter_mut().for_each(StftChannel::reset);
        self.noise.iter_mut().for_each(NoiseState::reset);
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let len = block_len(channels);
        let (n, hop, sub_frames) = (self.n, self.hop, self.sub_frames);
        let (floor, thr, release) = (self.floor, self.thr, self.release);
        let scale = 1.0 / (n as f32 * 2.0);
        let (states, sg) = (&mut self.noise, &mut self.smoothed_gains);
        // Start-up of a fresh chain: frames that still reach back into the zeros before the first
        // sample (or into a silent pre-roll) would put a floor far too low into the minimum for a
        // whole search window, so every bin would pass for about 1.5 s. The PSD is tracked only
        // once a window holds nothing but signal, and feeds the minimum once it has settled;
        // until then the floor is unknown and every bin is reduced.
        let window_frames = n / hop;
        let started_up = window_frames + PSD_SETTLE_FRAMES + 1;
        let silent = SILENT_ENERGY * (n * n) as f32;
        stream(&mut self.stft, &mut self.spec, channels, len, Plan { hop, scale, pairing: Pairing::SynthesisOnly }, &mut |ch, _, re, im| {
            let st = &mut states[ch];
            let bins = n / 2 + 1;
            if st.live < started_up {
                let energy: f32 = re[..bins].iter().zip(&im[..bins]).map(|(r, i)| r * r + i * i).sum();
                if energy.is_finite() && energy > silent {
                    st.live += 1;
                } else {
                    st.live = 0;
                    st.started = false;
                }
            }
            let track_psd = st.live > window_frames;
            let feed_min = st.live >= started_up;
            let tracked = if track_psd { bins } else { 0 };
            let mut accepted = true;
            for k in 0..tracked {
                let p = re[k] * re[k] + im[k] * im[k];
                let psd = if st.started { PSD_SMOOTH * st.psd[k] + (1.0 - PSD_SMOOTH) * p } else { p };
                // A frame with a NaN or inf input sample would leave the recursion non-finite
                // for good; skip it instead, also for the minimum statistics (a rejected bin
                // would otherwise record its stale zero as the noise floor).
                if psd.is_finite() {
                    st.psd[k] = psd;
                    if feed_min {
                        st.cur_min[k] = st.cur_min[k].min(psd);
                    }
                } else {
                    accepted = false;
                }
            }
            // the recursion starts with the first frame that was accepted
            st.started |= accepted && track_psd;
            st.frames_in_sub += 1;
            let rotate = st.frames_in_sub == sub_frames;
            for k in 0..bins {
                let mut m = st.cur_min[k];
                for u in 0..MS_SUBWINDOWS {
                    m = m.min(st.ring[u * bins + k]);
                }
                let noise = m * MS_BIAS;
                let target = if st.psd[k] > noise * thr { 1.0 } else { floor };
                let g = &mut st.gains[k];
                let c = if target > *g { 0.7 } else { release };
                *g += (target - *g) * c;
                if rotate {
                    st.ring[st.ring_pos * bins + k] = st.cur_min[k];
                    st.cur_min[k] = f32::INFINITY;
                }
            }
            if rotate {
                st.ring_pos = (st.ring_pos + 1) % MS_SUBWINDOWS;
                st.frames_in_sub = 0;
            }
            // Frequency smoothing (3-tap) to reduce musical noise.
            for k in 0..bins {
                let a = st.gains[k.saturating_sub(1)];
                let b = st.gains[k];
                let c = st.gains[(k + 1).min(bins - 1)];
                sg[k] = 0.25 * a + 0.5 * b + 0.25 * c;
            }
            for k in 0..bins {
                re[k] *= sg[k];
                im[k] *= sg[k];
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    const SR: f32 = 48000.0;

    #[test]
    fn dehum_removes_hum_keeps_program() {
        let mut d = DeHum::new(SR, 1);
        d.set_param("frequency", 0.0);
        d.set_param("harmonics", 4.0);
        let n = SR as usize * 2;
        let hum = |f: f64| sine(f, 0.2, SR as f64, n, 0.1);
        let (h1, h3, p) = (hum(50.0), hum(150.0), sine(1000.0, 0.2, SR as f64, n, 0.0));
        let mut x: Vec<f32> = (0..n).map(|i| h1[i] + h3[i] + p[i]).collect();
        d.process(&mut [&mut x]);
        let tail = &x[n / 2..];
        assert!(db(tone_amplitude(tail, 50.0, SR as f64) / 0.2) < -30.0);
        assert!(db(tone_amplitude(tail, 150.0, SR as f64) / 0.2) < -30.0);
        assert!(db(tone_amplitude(tail, 1000.0, SR as f64) / 0.2).abs() < 0.2);
        // 60 Hz mode leaves 50 Hz mostly alone.
        let mut d60 = DeHum::new(SR, 1);
        d60.set_param("frequency", 1.0);
        d60.reset();
        let mut y = hum(50.0);
        d60.process(&mut [&mut y]);
        assert!(db(tone_amplitude(&y[n / 2..], 50.0, SR as f64) / 0.2) > -3.0);
    }

    /// A fresh DeHum, also after the renderer's silent pre-roll, has the hum down by tens of dB
    /// within its first 0.2 s; its notches used to ring in over about a second.
    #[test]
    fn dehum_reaches_depth_at_the_start() {
        for lead in [0, SR as usize / 5] {
            let mut d = DeHum::new(SR, 1);
            d.set_param("frequency", 1.0);
            let n = lead + SR as usize / 2;
            let hum = sine(60.0, 0.2, SR as f64, n, 0.0);
            // program at 1 kHz and between the notches at 120 and 180 Hz
            let (high, low) = (sine(1000.0, 0.2, SR as f64, n, 0.0), sine(150.0, 0.2, SR as f64, n, 0.0));
            let mut y: Vec<f32> = (0..n).map(|i| if i < lead { 0.0 } else { hum[i] + high[i] + low[i] }).collect();
            d.process(&mut [&mut y]);
            let w = &y[lead + SR as usize / 10..lead + SR as usize / 5];
            let left = db(tone_amplitude(w, 60.0, SR as f64) / 0.2);
            assert!(left < -40.0, "lead {lead}: hum only {left} dB down at 0.1–0.2 s");
            let kept = db(tone_amplitude(w, 1000.0, SR as f64) / 0.2);
            assert!(kept.abs() < 0.5, "lead {lead}: program changed by {kept} dB");
            let kept = db(tone_amplitude(w, 150.0, SR as f64) / 0.2);
            assert!(kept.abs() < 2.0, "lead {lead}: program at 150 Hz changed by {kept} dB");
        }
    }

    /// Hum plus program at the defaults, as the start-up tests feed them.
    fn hum_and_program(n: usize) -> Vec<f32> {
        let (hum, prog) = (sine(60.0, 0.2, SR as f64, n, 0.0), sine(150.0, 0.2, SR as f64, n, 0.0));
        let mut rng = Rng::new(3);
        (0..n).map(|i| hum[i] + prog[i] + rng.uniform() * 0.01).collect()
    }

    fn dehum_defaults_60() -> DeHum {
        let mut d = DeHum::new(SR, 1);
        d.set_param("frequency", 1.0);
        d
    }

    /// Through the start-up glide the hum stays down in every 50 ms window, not only once the
    /// notches have narrowed, and the program between the notches is back at its level after it.
    #[test]
    fn dehum_stays_down_through_the_glide_and_returns_the_program() {
        let n = SR as usize * 2;
        let mut y = hum_and_program(n);
        dehum_defaults_60().process(&mut [&mut y]);
        // whole cycles of the hum (6) and of the program (15), so the windows measure cleanly
        let win = SR as usize / 10;
        let mut start = SR as usize / 20;
        while start + win <= SR as usize * 6 / 10 {
            let left = db(tone_amplitude(&y[start..start + win], 60.0, SR as f64) / 0.2);
            assert!(left < -40.0, "hum only {left} dB down in the window at {start}");
            start += win / 4;
        }
        let steady = &y[SR as usize * 3 / 2..];
        let late = &y[SR as usize * 9 / 20..SR as usize * 9 / 20 + win * 2];
        let settled = db(tone_amplitude(late, 150.0, SR as f64) / tone_amplitude(steady, 150.0, SR as f64));
        assert!(settled.abs() < 0.1, "program at 150 Hz still {settled} dB off after the glide");
    }

    /// Hosts re-send unchanged parameters at block and request starts: where the blocks are cut
    /// must not change the output, also while the notches glide.
    #[test]
    fn dehum_output_does_not_depend_on_where_the_blocks_are_cut() {
        let n = SR as usize / 2;
        let x = hum_and_program(n);
        let mut whole = x.clone();
        dehum_defaults_60().process(&mut [&mut whole]);
        let mut cut = x;
        let mut d = dehum_defaults_60();
        let (mut at, mut step) = (0, 37);
        while at < n {
            let end = (at + step).min(n);
            d.set_param("q", 60.0);
            d.set_param("harmonics", 8.0);
            d.process(&mut [&mut cut[at..end]]);
            at = end;
            step = 37 + (step * 7 + 11) % 700;
        }
        assert_eq!(whole, cut);
    }

    /// A fresh DeNoise, also after the renderer's silent pre-roll, reduces within its first 0.2 s:
    /// the zeros before the first sample used to set the noise floor for a whole search window.
    #[test]
    fn denoise_reduces_from_the_start() {
        for lead in [0, SR as usize] {
            let mut d = DeNoise::new(SR, 1);
            let (lat, reduction) = (d.latency(), d.param("reduction").unwrap_or(0.0) as f64);
            let n = lead + SR as usize;
            let mut rng = Rng::new(5);
            let tone = sine(1000.0, 0.2, SR as f64, n, 0.0);
            let x: Vec<f32> = (0..n).map(|i| if i < lead { 0.0 } else { tone[i] + rng.uniform() * 0.05 }).collect();
            let mut y = x.clone();
            d.process(&mut [&mut y]);
            let w = lead + SR as usize / 10..lead + SR as usize / 5;
            let red = db(rms(&y[w.start + lat..w.end + lat]) / rms(&x[w]));
            assert!(red < -reduction / 2.0, "lead {lead}: only {red} dB at 0.1–0.2 s");
        }
    }

    #[test]
    fn denoise_zero_reduction_is_delayed_identity() {
        let mut d = DeNoise::new(SR, 1);
        d.set_param("reduction", 0.0);
        let lat = d.latency();
        let mut rng = Rng::new(9);
        let x: Vec<f32> = (0..20000).map(|_| rng.uniform() * 0.5).collect();
        let mut y = x.clone();
        d.process(&mut [&mut y]);
        for i in lat..x.len() {
            assert!((y[i] - x[i - lat]).abs() < 1e-4, "i {i}: {} vs {}", y[i], x[i - lat]);
        }
    }

    #[test]
    fn denoise_reduces_noise_and_keeps_bursts() {
        let mut d = DeNoise::new(SR, 1);
        d.set_param("reduction", 20.0);
        let lat = d.latency();
        let n = SR as usize * 8;
        let mut rng = Rng::new(21);
        let noise: Vec<f32> = (0..n).map(|_| rng.uniform() * 0.02).collect();
        let tone = sine(1000.0, 0.3, SR as f64, n, 0.0);
        // Tone bursts: on for 0.5 s, off for 0.5 s.
        let on = |i: usize| (i / (SR as usize / 2)) % 2 == 1;
        let x: Vec<f32> = (0..n).map(|i| noise[i] + if on(i) { tone[i] } else { 0.0 }).collect();
        let mut y = x.clone();
        d.process(&mut [&mut y]);
        let half = SR as usize / 2;
        // Evaluate the last seconds (after warm-up), aligned for latency, away from edges.
        let seg = |k: usize| {
            let s = k * half + lat + half / 4;
            s..s + half / 2
        };
        let (off, onn) = (seg(14), seg(15));
        let red = db(rms(&y[off.clone()]) / rms(&x[off.start - lat..off.end - lat]));
        assert!(red < -10.0, "noise reduction only {red} dB");
        let kept = db(tone_amplitude(&y[onn.clone()], 1000.0, SR as f64) / 0.3);
        assert!(kept.abs() < 1.0, "tone changed by {kept} dB");
    }

    #[test]
    fn denoise_recovers_from_a_non_finite_first_frame() {
        let mut d = DeNoise::new(SR, 1);
        d.set_param("reduction", 20.0);
        let n = SR as usize * 4;
        let mut rng = Rng::new(21);
        let mut y: Vec<f32> = (0..n).map(|_| rng.uniform() * 0.02).collect();
        let x = y.clone();
        y[10] = f32::NAN;
        d.process(&mut [&mut y]);
        // the stale zero of the rejected first frame must not become the noise floor: the steady
        // noise is still reduced once the estimate has settled
        let tail = n - SR as usize / 2..n;
        assert!(y[tail.clone()].iter().all(|v| v.is_finite()));
        let red = db(rms(&y[tail.clone()]) / rms(&x[tail]));
        assert!(red < -10.0, "noise reduction only {red} dB");
    }
}
