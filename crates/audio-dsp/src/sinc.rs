//! Band-limited resampling with Kaiser-windowed sinc kernels: [`SincKernel`] converts between two
//! sample rates (playback on a device at another rate, nested sequences), and [`VarispeedKernel`]
//! reads a source at any speed (clip speed changes).
//!
//! Output frame `n` reads source position `n * from / to`, found from `n` alone in integer maths,
//! and its taps are always summed in the same order, so a sample is bit-identical however a stream
//! is cut into requests.
//!
//! The filter has 64 zero crossings either side at the cutoff and a Kaiser window with beta 9. The
//! cutoff is 0.97 of the source's Nyquist frequency when converting up and 0.95 of the output's
//! when converting down. The weights of each phase sum to 1. Source frames outside the window a
//! caller passes, and non-finite samples, read as silence.
//!
//! [`VarispeedKernel`] reads at whatever position it is given, so its bank holds evenly spaced
//! fractions of a frame and blends the two rows around a position. It has the same window, a cutoff
//! of 0.97 up to 100 % speed and 0.95 / speed above, and reads at most 1024 frames on each side:
//! past about 15x the window gets shorter and the cutoff stays.

use std::f64::consts::PI;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const ZERO_CROSSINGS: f64 = 64.0;
const KAISER_BETA: f64 = 9.0;
/// Prototype table entries per zero crossing.
const TABLE_RES: usize = 512;
/// Most weights a precomputed phase bank holds (1 MiB of f32).
const MAX_BANK_WEIGHTS: u64 = 1 << 18;
/// Most source frames read on each side. Ratios beyond about 120:1 get a higher cutoff instead.
const MAX_REACH: usize = 8192;
/// Accumulators of the dot product; a phase's taps are padded with zeros to a multiple of this.
const LANES: usize = 8;
/// Kernels [`SincKernel::shared`] keeps.
const CACHED_KERNELS: usize = 16;
/// Kernels [`VarispeedKernel::shared`] keeps, of up to 1 MiB each. Every clip speed above 100 % has its own,
/// and with more speeds playing at once than this each block would build them again.
const CACHED_SPEEDS: usize = 64;
/// Most source frames a [`VarispeedKernel`] reads on each side.
const MAX_VARISPEED_REACH: usize = 1024;
/// Most and fewest intervals between a [`VarispeedKernel`]'s bank rows.
const MAX_VARISPEED_PHASES: usize = 512;
const MIN_VARISPEED_PHASES: usize = 16;

/// Kaiser-windowed sinc kernel for converting `from` Hz to `to` Hz.
pub struct SincKernel {
    /// The rate pair in lowest terms: output frame `n` sits at source position `n * step / phases`.
    step: u32,
    phases: u32,
    /// Fraction of the source's Nyquist frequency.
    cutoff: f64,
    reach: usize,
    /// Weights per phase: `2 * reach + 1`, rounded up to a multiple of [`LANES`].
    taps: usize,
    /// `phases * taps` weights, phase-major. `None` when that is too many: each sample's weights
    /// then come from the prototype table.
    bank: Option<Vec<f32>>,
}

impl std::fmt::Debug for SincKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SincKernel").field("step", &self.step).field("phases", &self.phases).field("reach", &self.reach).finish_non_exhaustive()
    }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    let y = x * x / 4.0;
    for k in 1..64 {
        term *= y / (f64::from(k) * f64::from(k));
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

/// The sinc `u` zero crossings from its centre, under the Kaiser window at `x` of its half width;
/// `i0_beta` is `bessel_i0(KAISER_BETA)`.
fn windowed_sinc(u: f64, x: f64, i0_beta: f64) -> f64 {
    let sinc = if u < 1e-12 { 1.0 } else { (PI * u).sin() / (PI * u) };
    sinc * bessel_i0(KAISER_BETA * (1.0 - x * x).max(0.0).sqrt()) / i0_beta
}

/// The windowed sinc `u` zero crossings from its centre, the window [`ZERO_CROSSINGS`] wide.
fn prototype(u: f64, i0_beta: f64) -> f64 {
    windowed_sinc(u, u / ZERO_CROSSINGS, i0_beta)
}

/// Scales `weights` to sum to 1.
fn normalise(weights: &mut [f32]) {
    let sum: f64 = weights.iter().map(|w| f64::from(*w)).sum();
    let gain = if sum.abs() > 1e-9 { 1.0 / sum } else { 1.0 };
    for w in weights {
        *w = (f64::from(*w) * gain) as f32;
    }
}

/// [`prototype`] interpolated from a table, for rate pairs without a phase bank.
fn tabulated(u: f64) -> f64 {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let i0_beta = bessel_i0(KAISER_BETA);
        (0..=ZERO_CROSSINGS as usize * TABLE_RES + 1).map(|i| prototype(i as f64 / TABLE_RES as f64, i0_beta) as f32).collect()
    });
    let at = u * TABLE_RES as f64;
    let i = at as usize;
    match (table.get(i), table.get(i.saturating_add(1))) {
        (Some(&a), Some(&b)) => f64::from(a) + f64::from(b - a) * (at - i as f64),
        _ => 0.0,
    }
}

#[inline]
fn accumulate(lanes: &mut [f32; LANES], weights: &[f32], samples: &[f32]) {
    for ((lane, w), x) in lanes.iter_mut().zip(weights).zip(samples) {
        *lane += w * x;
    }
}

#[inline]
fn total([a, b, c, d, e, f, g, h]: [f32; LANES]) -> f32 {
    ((a + e) + (c + g)) + ((b + f) + (d + h))
}

/// The sum of `weights[j] * window[first + j]`, over a multiple of [`LANES`] weights, always added
/// in the same order. Indices outside the window, and non-finite samples, read as silence.
#[inline]
fn dot(weights: &[f32], window: &[f32], first: i128) -> f32 {
    let inside = usize::try_from(first).ok().and_then(|i| window.get(i..)?.get(..weights.len()));
    if let Some(samples) = inside {
        let mut lanes = [0.0f32; LANES];
        for (w, x) in weights.as_chunks::<LANES>().0.iter().zip(samples.as_chunks::<LANES>().0) {
            accumulate(&mut lanes, w, x);
        }
        let out = total(lanes);
        if out.is_finite() {
            return out;
        }
    }
    // at the window's edges, or with a non-finite sample: tap by tap, in the same order
    let mut lanes = [0.0f32; LANES];
    let mut at = first;
    for w in weights.as_chunks::<LANES>().0 {
        let mut x = [0.0f32; LANES];
        for v in &mut x {
            *v = usize::try_from(at).ok().and_then(|i| window.get(i)).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
            at += 1;
        }
        accumulate(&mut lanes, w, &x);
    }
    let out = total(lanes);
    if out.is_finite() { out } else { 0.0 }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

impl SincKernel {
    /// The kernel for a rate pair, built once and shared. Rates of 0 are treated as 1 Hz.
    pub fn shared(from: u32, to: u32) -> Arc<SincKernel> {
        static CACHE: Mutex<Vec<Arc<SincKernel>>> = Mutex::new(Vec::new());
        let (from, to) = (from.max(1), to.max(1));
        let g = gcd(from, to);
        let (step, phases) = (from / g, to / g);
        let find = |cache: &mut Vec<Arc<SincKernel>>| {
            let i = cache.iter().position(|k| (k.step, k.phases) == (step, phases))?;
            // most recently used last: the first is the one to drop
            let kernel = cache.remove(i);
            cache.push(kernel.clone());
            Some(kernel)
        };
        if let Some(kernel) = find(&mut CACHE.lock().unwrap_or_else(PoisonError::into_inner)) {
            return kernel;
        }
        // built outside the lock: another thread may be converting at another rate meanwhile
        let built = Arc::new(Self::build(step, phases, true));
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kernel) = find(&mut cache) {
            return kernel;
        }
        if cache.len() >= CACHED_KERNELS {
            cache.remove(0);
        }
        cache.push(built.clone());
        built
    }

    fn build(step: u32, phases: u32, with_bank: bool) -> Self {
        let identity = step == phases;
        let cutoff = if identity {
            1.0
        } else {
            let cutoff = if phases > step { 0.97 } else { 0.95 * f64::from(phases) / f64::from(step) };
            cutoff.max(ZERO_CROSSINGS / MAX_REACH as f64)
        };
        let reach = if identity { 0 } else { ((ZERO_CROSSINGS / cutoff).ceil() as usize).min(MAX_REACH) };
        let taps = (2 * reach + 1).next_multiple_of(LANES);
        let mut kernel = Self { step, phases, cutoff, reach, taps, bank: None };
        if identity {
            // exactly the sample itself
            let mut bank = vec![0.0; taps];
            if let Some(centre) = bank.first_mut() {
                *centre = 1.0;
            }
            kernel.bank = Some(bank);
        } else if with_bank && u64::from(phases) * taps as u64 <= MAX_BANK_WEIGHTS {
            let i0_beta = bessel_i0(KAISER_BETA);
            let mut bank = vec![0.0; phases as usize * taps];
            for (phase, weights) in (0..phases).zip(bank.chunks_exact_mut(taps)) {
                kernel.write_weights(phase, weights, |u| prototype(u, i0_beta));
            }
            kernel.bank = Some(bank);
        }
        kernel
    }

    /// The weights of `phase`: `filter` at each tap's distance from the position, scaled to sum
    /// to 1.
    fn write_weights(&self, phase: u32, weights: &mut [f32], filter: impl Fn(f64) -> f64) {
        let frac = f64::from(phase) / f64::from(self.phases);
        for (j, w) in weights.iter_mut().enumerate() {
            let u = (frac - (j as f64 - self.reach as f64)).abs() * self.cutoff;
            *w = if u < ZERO_CROSSINGS { filter(u) as f32 } else { 0.0 };
        }
        normalise(weights);
    }

    /// The weights of `phase`, from the bank or computed into `scratch`.
    fn weights<'a>(&'a self, phase: u32, scratch: &'a mut Vec<f32>) -> &'a [f32] {
        let phase = phase % self.phases.max(1);
        if let Some(weights) = self.bank.as_ref().and_then(|b| b.get(phase as usize * self.taps..)?.get(..self.taps)) {
            return weights;
        }
        scratch.resize(self.taps, 0.0);
        self.write_weights(phase, scratch, tabulated);
        scratch
    }

    /// Source frames read on each side of a position: output needs source frames
    /// `s - reach() ..= s + reach()`.
    pub fn reach(&self) -> usize {
        self.reach
    }

    /// Whole source frame and exact phase remainder for absolute output frame `out`. A position
    /// beyond `i64` is held at its end.
    pub fn position(&self, out: i64) -> (i64, u32) {
        let at = i128::from(out) * i128::from(self.step);
        let phases = i128::from(self.phases.max(1));
        let s = at.div_euclid(phases);
        let s = i64::try_from(s).unwrap_or(if s < 0 { i64::MIN } else { i64::MAX });
        (s, at.rem_euclid(phases) as u32)
    }

    /// The source window (first frame, frames) that output frames `first .. first + frames` read,
    /// the reach on both sides included.
    pub fn window(&self, first: i64, frames: usize) -> (i64, usize) {
        let reach = i64::try_from(self.reach).unwrap_or(i64::MAX);
        let start = self.position(first).0.saturating_sub(reach);
        if frames == 0 {
            return (start, 0);
        }
        let last = first.saturating_add(i64::try_from(frames - 1).unwrap_or(i64::MAX));
        let end = self.position(last).0.saturating_add(reach);
        (start, usize::try_from(end.saturating_sub(start)).unwrap_or(0).saturating_add(1))
    }

    #[inline]
    fn apply(&self, weights: &[f32], window: &[f32], window_start: i64, s: i64) -> f32 {
        // the window index of the first tap
        dot(weights, window, i128::from(s) - self.reach as i128 - i128::from(window_start))
    }

    /// The converted sample at source frame `s` + `phase`, reading `window[j]` as source frame
    /// `window_start + j`; frames outside the window are silence; non-finite samples read as 0.
    #[cfg(test)]
    pub(crate) fn sample(&self, window: &[f32], window_start: i64, s: i64, phase: u32) -> f32 {
        let mut scratch = Vec::new();
        self.apply(self.weights(phase, &mut scratch), window, window_start, s)
    }

    /// Writes output frame `first + k` of `window[c]` to `dst[c][k]`, for every `k` in `frames`
    /// that `dst[c]` has. `window[c][j]` is source frame `window_start + j`. `scratch` holds the
    /// weights of rate pairs without a phase bank; reused between calls, converting does not
    /// allocate.
    pub fn convert(&self, window: &[Vec<f32>], window_start: i64, first: i64, dst: &mut [Vec<f32>], frames: Range<usize>, scratch: &mut Vec<f32>) {
        let end = frames.end.min(dst.iter().map(Vec::len).max().unwrap_or(0));
        for k in frames.start..end {
            let (s, phase) = self.position(first.saturating_add(i64::try_from(k).unwrap_or(i64::MAX)));
            let weights = self.weights(phase, scratch);
            for (d, x) in dst.iter_mut().zip(window) {
                if let Some(d) = d.get_mut(k) {
                    *d = self.apply(weights, x, window_start, s);
                }
            }
        }
    }
}

/// The cutoff, as a fraction of the source's Nyquist frequency, for reading `speed` source frames
/// per output frame.
fn varispeed_cutoff(speed: f64) -> f64 {
    let speed = speed.abs();
    let speed = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
    if speed <= 1.0 { 0.97 } else { 0.95 / speed }
}

/// Band-limited reading of a source at any speed, for clip speed changes.
pub struct VarispeedKernel {
    /// Fraction of the source's Nyquist frequency.
    cutoff: f64,
    reach: usize,
    /// Weights per row: `2 * reach + 2`, rounded up to a multiple of [`LANES`].
    taps: usize,
    /// Intervals between the bank's rows.
    phases: usize,
    /// `(phases + 1) * taps` weights: row `p` reads at the fraction `p / phases` of a frame.
    bank: Vec<f32>,
}

impl std::fmt::Debug for VarispeedKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VarispeedKernel").field("cutoff", &self.cutoff).field("reach", &self.reach).field("phases", &self.phases).finish_non_exhaustive()
    }
}

impl VarispeedKernel {
    /// The kernel for reading `speed` source frames per output frame (its absolute value;
    /// non-finite or 0 = 1.0), built once and shared.
    pub fn shared(speed: f64) -> Arc<VarispeedKernel> {
        static CACHE: Mutex<Vec<Arc<VarispeedKernel>>> = Mutex::new(Vec::new());
        let cutoff = varispeed_cutoff(speed);
        let find = |cache: &mut Vec<Arc<VarispeedKernel>>| {
            let i = cache.iter().position(|k| k.cutoff.to_bits() == cutoff.to_bits())?;
            // most recently used last: the first is the one to drop
            let kernel = cache.remove(i);
            cache.push(kernel.clone());
            Some(kernel)
        };
        if let Some(kernel) = find(&mut CACHE.lock().unwrap_or_else(PoisonError::into_inner)) {
            return kernel;
        }
        // built outside the lock: another thread may be reading at another speed meanwhile
        let built = Arc::new(Self::build(cutoff));
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kernel) = find(&mut cache) {
            return kernel;
        }
        if cache.len() >= CACHED_SPEEDS {
            cache.remove(0);
        }
        cache.push(built.clone());
        built
    }

    fn build(cutoff: f64) -> Self {
        let half_width = (ZERO_CROSSINGS / cutoff).min(MAX_VARISPEED_REACH as f64);
        let reach = (half_width.ceil() as usize).min(MAX_VARISPEED_REACH);
        let taps = (2 * reach + 2).next_multiple_of(LANES);
        let mut phases = MAX_VARISPEED_PHASES;
        while phases > MIN_VARISPEED_PHASES && (phases + 1) as u64 * taps as u64 > MAX_BANK_WEIGHTS {
            phases /= 2;
        }
        let i0_beta = bessel_i0(KAISER_BETA);
        let mut bank = vec![0.0f32; (phases + 1) * taps];
        for (phase, weights) in bank.chunks_exact_mut(taps).enumerate() {
            let frac = phase as f64 / phases as f64;
            for (j, w) in weights.iter_mut().enumerate() {
                let d = (j as f64 - reach as f64 - frac).abs();
                *w = if d < half_width { windowed_sinc(d * cutoff, d / half_width, i0_beta) as f32 } else { 0.0 };
            }
            normalise(weights);
        }
        Self { cutoff, reach, taps, phases, bank }
    }

    /// Output at whole source frame `s` + a fraction reads source frames
    /// `s - reach() ..= s + reach() + 1`.
    pub fn reach(&self) -> usize {
        self.reach
    }

    /// The weights at `frac` of a frame: the two bank rows around it, blended.
    fn blend(&self, frac: f32, weights: &mut [f32]) {
        let frac = if frac.is_finite() { f64::from(frac).clamp(0.0, 1.0) } else { 0.0 };
        let at = frac * self.phases as f64;
        let row = (at as usize).min(self.phases.saturating_sub(1));
        let t = (at - row as f64) as f32;
        let rows = self.bank.get(row * self.taps..).and_then(|b| b.get(..2 * self.taps));
        if let Some((lower, upper)) = rows.map(|r| r.split_at(self.taps)) {
            for ((w, a), b) in weights.iter_mut().zip(lower).zip(upper) {
                *w = a + (b - a) * t;
            }
        }
    }

    /// Writes `dst[c][k]` = `window[c]` read at `positions[k]` = (whole source frame, fraction in
    /// 0..1). `window[c][j]` is source frame `window_start + j`; frames outside it and non-finite
    /// samples are silence. Channels whose window is empty are left untouched.
    pub fn read(&self, window: &[Vec<f32>], window_start: i64, positions: &[(i64, f32)], dst: &mut [Vec<f32>]) {
        let mut weights = vec![0.0f32; self.taps];
        for (k, &(s, frac)) in positions.iter().enumerate() {
            self.blend(frac, &mut weights);
            // the window index of the first tap
            let first = i128::from(s) - self.reach as i128 - i128::from(window_start);
            for (d, x) in dst.iter_mut().zip(window) {
                if x.is_empty() {
                    continue;
                }
                if let Some(d) = d.get_mut(k) {
                    *d = dot(&weights, x, first);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames).map(|i| (2.0 * PI * hz * i as f64 / f64::from(rate)).sin() as f32).collect()
    }

    /// `src` converted, without the outputs whose taps reach past either end of it.
    fn converted(kernel: &SincKernel, src: &[f32]) -> Vec<f32> {
        let reach = kernel.reach() as i64;
        let out = (0i64..).map(|n| kernel.position(n)).skip_while(|p| p.0 < reach);
        out.take_while(|p| p.0 < src.len() as i64 - reach).map(|(s, phase)| kernel.sample(src, 0, s, phase)).collect()
    }

    fn db_rms(x: &[f32]) -> f64 {
        10.0 * (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).log10()
    }

    #[test]
    fn audible_tones_keep_their_level_and_those_above_the_new_nyquist_are_removed() {
        for (from, to) in [(48_000, 44_100), (44_100, 48_000)] {
            let kernel = SincKernel::shared(from, to);
            for hz in [1_000.0, 10_000.0, 15_000.0, 18_000.0] {
                let src = tone(hz, from, 9_600);
                let level = db_rms(&converted(&kernel, &src)) - db_rms(&src);
                assert!(level.abs() < 0.1, "{from}→{to}: {hz} Hz changes by {level:.3} dB");
            }
        }
        let src = tone(23_000.0, 48_000, 9_600);
        let left = db_rms(&converted(&SincKernel::shared(48_000, 44_100), &src)) - db_rms(&src);
        assert!(left < -80.0, "23 kHz at 44.1 kHz is only {left:.1} dB down");
    }

    #[test]
    fn a_constant_stays_constant_and_equal_rates_are_the_identity() {
        // banked, then table pairs (no small common ratio)
        for (from, to) in [(48_000, 44_100), (44_100, 96_000), (48_000, 43_637), (48_000, 7_999)] {
            let kernel = SincKernel::shared(from, to);
            let src = vec![0.625f32; 4_000];
            let out = converted(&kernel, &src);
            assert!(!out.is_empty() && out.iter().all(|v| (v - 0.625).abs() < 1e-5), "{from}→{to}");
        }
        let kernel = SincKernel::shared(44_100, 44_100);
        assert_eq!(kernel.reach(), 0);
        let src = tone(9_000.0, 44_100, 16);
        for (n, x) in src.iter().enumerate() {
            let (s, phase) = kernel.position(n as i64);
            assert_eq!(kernel.sample(&src, 0, s, phase), *x);
        }
    }

    #[test]
    fn the_phase_bank_and_the_prototype_table_agree() {
        let src: Vec<f32> = (0..2_000).map(|i| (i as f32 * 0.071).sin() * 0.6 + (i as f32 * 1.93).sin() * 0.3).collect();
        for (step, phases) in [(160, 147), (147, 160), (2, 1), (1, 2)] {
            let (bank, table) = (SincKernel::build(step, phases, true), SincKernel::build(step, phases, false));
            assert!(bank.bank.is_some() && table.bank.is_none());
            let (a, b) = (converted(&bank, &src), converted(&table, &src));
            let worst = a.iter().zip(&b).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(a.len() == b.len() && worst < 1e-4, "{step}/{phases}: {worst}");
        }
    }

    #[test]
    fn hostile_rates_positions_and_samples_do_not_panic() {
        let window = [1.0, f32::NAN, f32::INFINITY, -1.0];
        for (from, to) in [(0, 0), (1, u32::MAX), (u32::MAX, 1), (u32::MAX, u32::MAX - 1)] {
            let kernel = SincKernel::shared(from, to);
            assert!(kernel.reach() <= MAX_REACH);
            for out in [i64::MIN, -1, 0, 1, i64::MAX] {
                let (s, phase) = kernel.position(out);
                for start in [i64::MIN, 0, i64::MAX] {
                    assert!(kernel.sample(&window, start, s, phase).is_finite());
                }
                let (start, frames) = kernel.window(out, 8);
                assert!(start <= s && frames > 0);
            }
        }
        // a non-finite sample reads as 0
        let kernel = SincKernel::shared(48_000, 44_100);
        let mut clean = vec![0.5f32; 400];
        let mut dirty = clean.clone();
        (clean[200], dirty[200]) = (0.0, f32::NAN);
        assert_eq!(kernel.sample(&dirty, 0, 190, 7), kernel.sample(&clean, 0, 190, 7));
    }

    /// `frames` positions from frame `first`, `speed` source frames apart.
    fn positions(first: i64, speed: f64, frames: usize) -> Vec<(i64, f32)> {
        (0..frames).map(|k| first as f64 + k as f64 * speed).map(|p| (p.floor() as i64, (p - p.floor()) as f32)).collect()
    }

    fn read_at(speed: f64, src: &[f32], at: &[(i64, f32)]) -> Vec<f32> {
        let mut out = [vec![0.0f32; at.len()]];
        VarispeedKernel::shared(speed).read(&[src.to_vec()], 0, at, &mut out);
        let [out] = out;
        out
    }

    #[test]
    fn varispeed_tones_keep_their_level_and_match_the_ideal_tone() {
        let rate = 48_000u32;
        // tones within each speed's passband
        for (speed, tones) in [
            (0.5, [1_000.0, 10_000.0, 20_000.0]),
            (0.973, [1_000.0, 10_000.0, 20_000.0]),
            (1.5, [1_000.0, 8_000.0, 13_000.0]),
            (2.0, [1_000.0, 5_000.0, 10_000.0]),
        ] {
            for hz in tones {
                let src = tone(hz, rate, 12_000);
                let at = positions(400, speed, 4_000);
                let out = read_at(speed, &src, &at);
                let error: Vec<f32> =
                    out.iter().zip(&at).map(|(v, &(s, f))| v - (2.0 * PI * hz * (s as f64 + f64::from(f)) / f64::from(rate)).sin() as f32).collect();
                let worst = db_rms(&error) - db_rms(&out);
                assert!(worst < -80.0, "{speed}x, {hz} Hz: error {worst:.1} dB");
                assert!((db_rms(&out) - db_rms(&src)).abs() < 0.01, "{speed}x, {hz} Hz: level");
            }
        }
    }

    #[test]
    fn varispeed_removes_what_would_alias() {
        let src = tone(15_000.0, 48_000, 12_000);
        let out = read_at(2.0, &src, &positions(400, 2.0, 4_000));
        let left = db_rms(&out) - db_rms(&src);
        assert!(left < -80.0, "15 kHz read at 2x is only {left:.1} dB down");
    }

    #[test]
    fn varispeed_keeps_a_constant_constant() {
        let src = vec![0.625f32; 12_000];
        for speed in [0.25, 1.0, 1.37, 2.0, 16.0, 100.0] {
            let at = positions(1_100, speed, 97);
            let out = read_at(speed, &src, &at);
            assert!(out.iter().all(|v| (v - 0.625).abs() < 1e-5), "{speed}x: {out:?}");
        }
    }

    #[test]
    fn varispeed_kernels_are_bounded_and_shared() {
        assert!(Arc::ptr_eq(&VarispeedKernel::shared(0.25), &VarispeedKernel::shared(-1.0)));
        // many speeds playing at once keep their kernels from block to block
        let speeds: Vec<f64> = (0..32).map(|k| 3.0 + f64::from(k) / 100.0).collect();
        let first: Vec<_> = speeds.iter().map(|s| VarispeedKernel::shared(*s)).collect();
        assert!(speeds.iter().zip(&first).all(|(s, k)| Arc::ptr_eq(&VarispeedKernel::shared(*s), k)));
        for speed in [1.0, 2.0, 15.0, 16.0, 100.0, 1e300] {
            let kernel = VarispeedKernel::shared(speed);
            assert!(kernel.reach() <= MAX_VARISPEED_REACH && kernel.taps >= 2 * kernel.reach() + 2, "{speed}x");
            assert!(kernel.phases >= MIN_VARISPEED_PHASES && kernel.bank.len() as u64 <= MAX_BANK_WEIGHTS, "{speed}x: {}", kernel.bank.len());
        }
        assert_eq!(VarispeedKernel::shared(1.0).reach(), 66);
        assert_eq!(VarispeedKernel::shared(100.0).reach(), MAX_VARISPEED_REACH);
    }

    #[test]
    fn hostile_varispeed_speeds_positions_and_samples_do_not_panic() {
        let window = vec![vec![1.0, f32::NAN, f32::INFINITY, -1.0], Vec::new()];
        let positions = [(i64::MIN, 0.0), (i64::MAX, 1.0), (-1, f32::NAN), (0, f32::INFINITY), (1, -7.0), (2, 7.0)];
        for speed in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, 1e-300, 1e300, f64::MAX, f64::MIN_POSITIVE, -2.0] {
            let kernel = VarispeedKernel::shared(speed);
            for start in [i64::MIN, 0, i64::MAX] {
                let mut out = vec![vec![9.0f32; positions.len()], vec![9.0f32; 2]];
                kernel.read(&window, start, &positions, &mut out);
                assert!(out[0].iter().all(|v| v.is_finite()), "{speed}: {out:?}");
                // a channel with an empty window is left as it was
                assert_eq!(out[1], [9.0, 9.0]);
            }
            // fewer outputs than positions, and none at all
            kernel.read(&window, 0, &positions, &mut [Vec::new()]);
            kernel.read(&window, 0, &positions, &mut []);
        }
    }
}
