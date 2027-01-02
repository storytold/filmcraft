//! Live spectrum analysis for the equaliser editors' display. Nothing here changes any sound.
//!
//! * [`TapRing`]: the samples a mixer point carries, each stamped with its stream position. The
//!   mixer writes blocks at their positions without waiting or allocating; the UI reads the window
//!   that ends at the playhead, so the picture matches what is heard, whichever mixing pass (the
//!   play-ahead thread, the loudness meter's own pass) wrote the samples.
//! * [`SpectrumAnalyzer`]: a Hann-windowed FFT folded into log-spaced bands, in dB relative to
//!   full scale (a full-scale sine reads 0 dB in its band).
//! * [`SpectrumBallistics`]: per-band attack and release smoothing with a held peak, falling to
//!   [`FLOOR_DB`] when no fresh spectrum arrives (playback stopped).

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use crate::fft::Fft;

/// FFT length: 85 ms at 48 kHz, bins 11.7 Hz apart.
pub const FFT_SIZE: usize = 4096;
/// The lowest and highest band edges (Hz), the span of the editors' frequency axis.
pub const LOW_HZ: f64 = 20.0;
pub const HIGH_HZ: f64 = 20_000.0;
/// The level of silence (dB): every band rests here.
pub const FLOOR_DB: f32 = -96.0;

/// Time constants of [`SpectrumBallistics`] (seconds), and how fast levels fall without input
/// and held peaks fall after their hold (dB per second).
const ATTACK_S: f32 = 0.01;
const RELEASE_S: f32 = 0.25;
const STOPPED_FALL_DB_S: f32 = 60.0;
const PEAK_HOLD_S: f32 = 1.0;
const PEAK_FALL_DB_S: f32 = 15.0;

/// A ring of mono samples stamped with their stream positions. Writers and readers never block:
/// a slot is a value and the position it holds, both atomics (no `unsafe`).
#[derive(Debug)]
pub struct TapRing {
    values: Vec<AtomicU32>,
    stamps: Vec<AtomicI64>,
}

impl TapRing {
    /// A ring that holds the newest `capacity` positions (at least [`FFT_SIZE`]).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(FFT_SIZE);
        Self { values: (0..capacity).map(|_| AtomicU32::new(0)).collect(), stamps: (0..capacity).map(|_| AtomicI64::new(i64::MIN)).collect() }
    }

    fn slot(&self, position: i64) -> usize {
        // the length is at least FFT_SIZE, so the cast back is exact
        position.rem_euclid(self.values.len() as i64) as usize
    }

    /// Store the mean of `channels` (planar, the shortest sets the length) at positions `start..`.
    pub fn write<C: AsRef<[f32]>>(&self, start: i64, channels: &[C]) {
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        if frames == 0 {
            return;
        }
        let scale = 1.0 / channels.len() as f32;
        for i in 0..frames {
            let sum: f32 = channels.iter().map(|c| c.as_ref().get(i).copied().unwrap_or(0.0)).sum();
            let position = start.saturating_add(i as i64);
            let slot = self.slot(position);
            if let (Some(value), Some(stamp)) = (self.values.get(slot), self.stamps.get(slot)) {
                value.store((sum * scale).to_bits(), Ordering::Relaxed);
                stamp.store(position, Ordering::Release);
            }
        }
    }

    /// Fill `out` with the positions `end - out.len()..end`; a position the ring does not hold reads
    /// as silence. Returns how many positions it held.
    pub fn read(&self, end: i64, out: &mut [f32]) -> usize {
        let first = end.saturating_sub(out.len() as i64);
        let mut held = 0;
        for (i, x) in out.iter_mut().enumerate() {
            let position = first.saturating_add(i as i64);
            let slot = self.slot(position);
            *x = match (self.values.get(slot), self.stamps.get(slot)) {
                (Some(value), Some(stamp)) if stamp.load(Ordering::Acquire) == position => {
                    held += 1;
                    f32::from_bits(value.load(Ordering::Relaxed))
                }
                _ => 0.0,
            };
        }
        held
    }
}

/// One display band: the FFT bins it spans (fractional bin numbers).
#[derive(Clone, Copy, Debug)]
struct Band {
    low: f32,
    high: f32,
    centre: f32,
}

/// A Hann-windowed [`FFT_SIZE`]-point FFT folded into log-spaced bands from [`LOW_HZ`] to
/// [`HIGH_HZ`]. Allocation-free after construction.
#[derive(Clone, Debug)]
pub struct SpectrumAnalyzer {
    fft: Fft,
    window: Vec<f32>,
    re: Vec<f32>,
    im: Vec<f32>,
    power: Vec<f32>,
    bands: Vec<Band>,
    frequencies: Vec<f64>,
}

impl SpectrumAnalyzer {
    /// An analyzer for audio at `sample_rate` with `bands` display bands (at least 2).
    pub fn new(sample_rate: u32, bands: usize) -> Self {
        let n = FFT_SIZE;
        let bands = bands.max(2);
        let sr = f64::from(sample_rate.max(1));
        let window = (0..n).map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32).collect();
        let ratio = HIGH_HZ / LOW_HZ;
        let at = |share: f64| LOW_HZ * ratio.powf(share);
        let bin = |hz: f64| (hz * n as f64 / sr) as f32;
        let frequencies: Vec<f64> = (0..bands).map(|k| at((k as f64 + 0.5) / bands as f64)).collect();
        let bands = (0..bands)
            .map(|k| Band {
                low: bin(at(k as f64 / bands as f64)),
                high: bin(at((k + 1) as f64 / bands as f64)),
                centre: bin(at((k as f64 + 0.5) / bands as f64)),
            })
            .collect();
        Self { fft: Fft::new(n), window, re: vec![0.0; n], im: vec![0.0; n], power: vec![0.0; n / 2 + 1], bands, frequencies }
    }

    /// The centre frequency (Hz) of each band.
    pub fn frequencies(&self) -> &[f64] {
        &self.frequencies
    }

    /// The spectrum of the newest [`FFT_SIZE`] samples of `samples` (fewer are padded with silence
    /// before them) into `out`, one level in dB per band (bands past `out` are skipped).
    pub fn analyze(&mut self, samples: &[f32], out: &mut [f32]) {
        let n = FFT_SIZE;
        let take = samples.len().min(n);
        let pad = n - take;
        let newest = samples.get(samples.len() - take..).unwrap_or_default();
        for (i, (re, w)) in self.re.iter_mut().zip(&self.window).enumerate() {
            *re = if i < pad { 0.0 } else { newest.get(i - pad).copied().unwrap_or(0.0) * w };
        }
        self.im.fill(0.0);
        self.fft.forward(&mut self.re, &mut self.im);
        // |X|² over (N/4)², the Hann window's coherent gain: a full-scale sine is 1 in its bin
        let norm = 16.0 / (n as f32 * n as f32);
        for (p, (re, im)) in self.power.iter_mut().zip(self.re.iter().zip(&self.im)) {
            *p = (re * re + im * im) * norm;
        }
        let last = (self.power.len() - 1) as f32;
        for (band, level) in self.bands.iter().zip(out.iter_mut()) {
            let power = if band.low >= last {
                0.0
            } else {
                // the strongest bin inside the band, or the interpolated power at its centre when the
                // band is narrower than a bin (the low end)
                let inside = (band.low.ceil() as usize..=(band.high.min(last).floor() as usize))
                    .filter_map(|b| self.power.get(b).copied())
                    .fold(None, |a: Option<f32>, p| Some(a.map_or(p, |a| a.max(p))));
                inside.unwrap_or_else(|| {
                    let below = band.centre.floor();
                    let t = band.centre - below;
                    let at = |b: f32| self.power.get(b as usize).copied().unwrap_or(0.0);
                    at(below) * (1.0 - t) + at(below + 1.0) * t
                })
            };
            *level = (10.0 * power.max(1e-12).log10()).max(FLOOR_DB);
        }
    }
}

/// Per-band smoothing of successive spectra, with peaks held above the levels.
#[derive(Clone, Debug)]
pub struct SpectrumBallistics {
    levels: Vec<f32>,
    peaks: Vec<f32>,
    /// Seconds since each peak was last pushed up.
    held: Vec<f32>,
}

impl SpectrumBallistics {
    /// `bands` levels and peaks, all at [`FLOOR_DB`].
    pub fn new(bands: usize) -> Self {
        Self { levels: vec![FLOOR_DB; bands], peaks: vec![FLOOR_DB; bands], held: vec![0.0; bands] }
    }

    /// Advance by `dt` seconds: towards `fresh` levels (attack and release), or, with none
    /// (playback stopped), falling to the floor.
    pub fn update(&mut self, fresh: Option<&[f32]>, dt: f32) {
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.5) } else { 0.0 };
        let (attack, release) = (1.0 - (-dt / ATTACK_S).exp(), 1.0 - (-dt / RELEASE_S).exp());
        for (i, level) in self.levels.iter_mut().enumerate() {
            *level = match fresh.and_then(|f| f.get(i)).filter(|v| v.is_finite()) {
                Some(&target) => *level + (target - *level) * if target > *level { attack } else { release },
                None => *level - STOPPED_FALL_DB_S * dt,
            }
            .max(FLOOR_DB);
        }
        for ((peak, held), level) in self.peaks.iter_mut().zip(&mut self.held).zip(&self.levels) {
            if *level >= *peak {
                *peak = *level;
                *held = 0.0;
            } else if fresh.is_none() {
                // stopped: the peaks leave with the levels, without a hold
                *peak = (*peak - STOPPED_FALL_DB_S * dt).max(*level);
            } else {
                *held += dt;
                if *held > PEAK_HOLD_S {
                    *peak = (*peak - PEAK_FALL_DB_S * dt).max(*level);
                }
            }
        }
    }

    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    pub fn peaks(&self) -> &[f32] {
        &self.peaks
    }

    /// Whether every level and peak rests at the floor (nothing left to draw or animate).
    pub fn settled(&self) -> bool {
        self.levels.iter().chain(&self.peaks).all(|v| *v <= FLOOR_DB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(hz: f64, amplitude: f32, len: usize) -> Vec<f32> {
        (0..len).map(|i| amplitude * (std::f64::consts::TAU * hz * i as f64 / f64::from(SR)).sin() as f32).collect()
    }

    /// The band whose centre is nearest `hz` on the log axis.
    fn band_of(a: &SpectrumAnalyzer, hz: f64) -> usize {
        a.frequencies().iter().enumerate().min_by(|x, y| (x.1 / hz).ln().abs().total_cmp(&(y.1 / hz).ln().abs())).map_or(0, |(i, _)| i)
    }

    #[test]
    fn a_sine_peaks_at_its_frequency_near_its_level() {
        let bands = 96;
        let mut a = SpectrumAnalyzer::new(SR, bands);
        let bin = f64::from(SR) / FFT_SIZE as f64;
        for (hz, amplitude) in [(1_000.0, 1.0_f32), (100.0, 0.5), (8_000.0, 0.25)] {
            let mut out = vec![0.0; bands];
            a.analyze(&sine(hz, amplitude, FFT_SIZE), &mut out);
            let (loudest, level) = out.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).map(|(i, v)| (i, *v)).unwrap_or_default();
            // the peak lies within the analysis' resolution: a band, or an FFT bin where bins are wider than bands
            let centre = a.frequencies()[loudest];
            let band_width = centre * ((HIGH_HZ / LOW_HZ).powf(1.0 / bands as f64) - 1.0);
            assert!((centre - hz).abs() <= bin.max(band_width), "{hz} Hz peaks at {centre} Hz");
            // Hann scalloping loses at most 1.5 dB; nothing reads louder than the tone
            let expected = 20.0 * amplitude.log10();
            assert!(level > expected - 1.6 && level < expected + 0.5, "{hz} Hz reads {level} dB, not near {expected} dB");
            // a band two octaves away is far below the tone
            let far = band_of(&a, hz * 4.0).min(bands - 1);
            assert!(out[far] < expected - 40.0, "{hz} Hz leaks {} dB two octaves up", out[far]);
        }
    }

    #[test]
    fn silence_rests_at_the_floor() {
        let mut a = SpectrumAnalyzer::new(SR, 64);
        let mut out = vec![0.0; 64];
        a.analyze(&vec![0.0; FFT_SIZE], &mut out);
        assert!(out.iter().all(|v| *v <= FLOOR_DB));
        // fewer samples than the FFT, or none, are padded, not refused
        a.analyze(&[], &mut out);
        assert!(out.iter().all(|v| *v <= FLOOR_DB));
    }

    #[test]
    fn the_ring_returns_the_window_ending_at_a_position_and_marks_gaps() {
        let ring = TapRing::new(FFT_SIZE * 2);
        let left: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        let right: Vec<f32> = left.iter().map(|x| -x + 2.0).collect();
        ring.write(5_000, &[&left[..], &right[..]]);
        let mut out = vec![9.0; 10];
        assert_eq!(ring.read(5_010, &mut out), 10);
        assert!(out.iter().all(|v| *v == 1.0), "the channels are averaged");
        // half of the window lies before anything was written: it reads as silence
        assert_eq!(ring.read(5_005, &mut out), 5);
        assert!(out[..5].iter().all(|v| *v == 0.0));
        // a position written over by a later lap no longer reads as the old one
        ring.write(5_000 + (FFT_SIZE * 2) as i64, &[&left[..10]]);
        assert_eq!(ring.read(5_010, &mut out), 0);
    }

    #[test]
    fn levels_follow_input_and_fall_to_the_floor_when_it_stops() {
        let mut b = SpectrumBallistics::new(2);
        for _ in 0..30 {
            b.update(Some(&[-6.0, -60.0]), 1.0 / 60.0);
        }
        assert!(b.levels()[0] > -7.0 && b.levels()[1] < b.levels()[0], "levels rise to the input");
        // a quiet frame: the level releases slowly and the peak holds
        b.update(Some(&[-90.0, -90.0]), 1.0 / 60.0);
        assert!(b.levels()[0] > -30.0 && b.peaks()[0] > b.levels()[0]);
        for _ in 0..240 {
            b.update(None, 1.0 / 60.0);
        }
        assert!(b.settled(), "four seconds after playback stops nothing is left");
    }
}
