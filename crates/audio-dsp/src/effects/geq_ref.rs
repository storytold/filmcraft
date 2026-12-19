//! Graphic equalisers (10, 20 and 30 bands) with the band shape of the reference application (#6500).
//!
//! Each band is a raised-cosine (cos²) window on a log-frequency axis that reaches zero at the
//! neighbouring band centres, applied to the *linear* amplitude, so two neighbours always sum to
//! one and equal gains give a flat response. The shape is the same for 10, 20 and 30 bands, scaled
//! by the band spacing (1, 1/2 and 1/3 octave). The reference is zero-phase: it is realised here as
//! a linear-phase FIR, a Hann-windowed ~1321-tap (at 48 kHz) impulse response applied by a
//! uniformly partitioned FFT convolution. The latency is constant (the FIR's centre plus one
//! convolution block), whatever the gains.
//!
//! The response is linear in the band gains, so every band's FIR and partition spectra are designed
//! once per `(bands, sample rate)` (shared by all instances) and a gain change only forms the
//! weighted sum of them, at the next convolution block, crossfading from the previous filter over
//! that block. A change of the master gain alone does not touch the filter.
//!
//! The finite FIR smears the narrow low bands (a 1321-tap Hann window has a main lobe of about
//! +-73 Hz at 48 kHz), so the realised gain of a low band is less than its setting;
//! [`AudioEffect::response_db`] reports the realised response, not the ideal one. [`HALF_TAPS_48K`]
//! sets the length (and so the resolution, and the latency, which stays constant).
//!
//! The window length, shape and the hold of the outer bands' gain beyond the first and last centre
//! are fitted to recordings of the reference (one band at +-12 dB in each equaliser); the outer
//! behaviour was not recorded.

use super::filters::GraphicEq;
use crate::fft::Fft;
use crate::{AudioEffect, ParamSpec, ParamValues, Smoothed, block_len, db_to_gain, param_plumbing};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex, OnceLock};

const SMOOTH_MS: f32 = 30.0;
/// Convolution block (partition) size in samples.
const PART: usize = 128;
/// Half length of the FIR at 48 kHz: the impulse peaks at tap 660 of 1321.
const HALF_TAPS_48K: f64 = 660.0;

/// The per-band FIRs of one `(band count, sample rate)`, shared by every instance.
struct Bands {
    /// FIR centre tap (samples of delay it adds) and length (`2 * centre + 1`).
    centre: usize,
    taps: usize,
    parts: usize,
    /// `N` FIRs of `taps` samples, and their partition spectra (`PART + 1` bins, re/im
    /// interleaved, `parts` per band).
    fir: Vec<f32>,
    spec: Vec<f32>,
    block_fft: Fft,
}

impl Bands {
    fn new<const N: usize>(sr: f64, per_octave: f64, one_khz: usize) -> Bands {
        // Even at very low sequence rates the Hann window needs two edges and a centre
        let centre = (HALF_TAPS_48K * sr / 48000.0).round().max(1.0) as usize;
        let taps = 2 * centre + 1;
        let parts = taps.div_ceil(PART);
        let grid = ((16384.0 * sr / 48000.0).ceil() as usize).max(2 * taps).next_power_of_two();
        let (design_fft, block_fft) = (Fft::new(grid), Fft::new(2 * PART));
        let half = grid / 2;
        // per grid bin: the lower band of the pair that encloses it and the upper one's weight
        let pairs: Vec<(usize, f32)> = (0..=half)
            .map(|k| {
                let hz = k as f64 * sr / grid as f64;
                let u = ((hz.max(1e-3) / 1000.0).log2() * per_octave + one_khz as f64).clamp(0.0, (N - 1) as f64);
                let i = (u.floor() as usize).min(N - 2);
                (i, (0.5 * PI * (u - i as f64)).sin().powi(2) as f32)
            })
            .collect();
        let (bins2, span) = (2 * (PART + 1), (taps - 1) as f64);
        let (mut re, mut im) = (vec![0.0f32; grid], vec![0.0f32; grid]);
        let (mut pre, mut pim) = (vec![0.0f32; 2 * PART], vec![0.0f32; 2 * PART]);
        let (mut fir, mut spec) = (vec![0.0f32; N * taps], vec![0.0f32; N * parts * bins2]);
        for b in 0..N {
            for (k, &(i, w1)) in pairs.iter().enumerate() {
                let w = if i == b {
                    1.0 - w1
                } else if i + 1 == b {
                    w1
                } else {
                    0.0
                };
                re[k] = w;
                re[(grid - k) % grid] = w;
            }
            im.iter_mut().for_each(|v| *v = 0.0);
            design_fft.inverse(&mut re, &mut im);
            for n in 0..taps {
                let r = n as isize - centre as isize;
                let window = 0.5 * (1.0 + (2.0 * PI * r as f64 / span).cos());
                fir[b * taps + n] = (f64::from(re[r.rem_euclid(grid as isize) as usize]) / grid as f64 * window) as f32;
            }
            for p in 0..parts {
                pre.iter_mut().for_each(|v| *v = 0.0);
                pim.iter_mut().for_each(|v| *v = 0.0);
                for j in 0..PART {
                    if p * PART + j < taps {
                        pre[j] = fir[b * taps + p * PART + j];
                    }
                }
                block_fft.forward(&mut pre, &mut pim);
                let dst = &mut spec[(b * parts + p) * bins2..(b * parts + p + 1) * bins2];
                for k in 0..=PART {
                    dst[2 * k] = pre[k];
                    dst[2 * k + 1] = pim[k];
                }
            }
        }
        Bands { centre, taps, parts, fir, spec, block_fft }
    }
}

/// The shared [`Bands`] of `N` bands at `sr`, designed on first use.
fn bands_for<const N: usize>(sr: f64, per_octave: f64, one_khz: usize) -> Arc<Bands> {
    // Keep room for all three EQs at two common rates. Even six 30-band designs at
    // the maximum sequence rate (384 kHz) retain less than 24 MiB including the FFT plans.
    const MAX_DESIGNS: usize = 6;
    type Cache = Mutex<VecDeque<(usize, u64, Arc<Bands>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut c = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, b)) = c.iter().find(|(n, s, _)| *n == N && *s == sr.to_bits()) {
        return Arc::clone(b);
    }
    let b = Arc::new(Bands::new::<N>(sr, per_octave, one_khz));
    if c.len() == MAX_DESIGNS {
        c.pop_front();
    }
    c.push_back((N, sr.to_bits(), Arc::clone(&b)));
    b
}

/// Graphic equaliser with `N` (10, 20 or 30) bands; see the module documentation.
pub struct GraphicEqRef<const N: usize> {
    pv: ParamValues,
    sr: f64,
    bands: Arc<Bands>,
    /// Target linear band gains, and the combined FIR they make (for `response_db`).
    gains: [f32; N],
    fir: Vec<f32>,
    /// Partition spectra of the filter in use and of the one before it (crossfaded out).
    h: Vec<f32>,
    h_prev: Vec<f32>,
    /// The gains changed: form `h` at the next block boundary.
    dirty: bool,
    /// Crossfade from `h_prev` to `h` over the block being convolved.
    xfade: bool,
    /// A block has been convolved since construction or reset (the first filter needs no fade).
    primed: bool,
    /// Per channel: ring of input spectra (same layout as `h`), the last `2 * PART` inputs, the
    /// block being collected and the block last convolved.
    fdl: Vec<Vec<f32>>,
    hist: Vec<Vec<f32>>,
    inbuf: Vec<Vec<f32>>,
    outbuf: Vec<Vec<f32>>,
    head: usize,
    pos: usize,
    re: Vec<f32>,
    im: Vec<f32>,
    out: Smoothed,
    // Master gain is sampled on input, then applied to the matching output sample.
    gain_delay: Vec<f32>,
    gain_pos: usize,
    /// Times the partition spectra were formed (tests).
    #[cfg(test)]
    designs: usize,
}

impl<const N: usize> GraphicEqRef<N> {
    pub const PARAMS: &'static [ParamSpec] = GraphicEq::<N>::PARAMS;
    const ID: &'static str = match N {
        10 => "graphic_eq_10_reference",
        20 => "graphic_eq_20_reference",
        _ => "graphic_eq_30_reference",
    };
    /// Bands per octave, and the index of the band centred on 1 kHz.
    const PER_OCTAVE: f64 = match N {
        10 => 1.0,
        20 => 2.0,
        _ => 3.0,
    };
    const ONE_KHZ: usize = match N {
        10 => 5,
        20 => 10,
        _ => 16,
    };

    pub fn new(sample_rate: f32, channels: usize) -> Self {
        let sr = if sample_rate.is_finite() { f64::from(sample_rate.clamp(1.0, 384_000.0)) } else { 48_000.0 };
        let bands = bands_for::<N>(sr, Self::PER_OCTAVE, Self::ONE_KHZ);
        let ch = channels.max(1);
        let spectra = bands.parts * 2 * (PART + 1);
        let mut s = GraphicEqRef {
            pv: ParamValues::new(Self::PARAMS),
            sr,
            gains: [f32::NAN; N],
            fir: vec![0.0; bands.taps],
            h: vec![0.0; spectra],
            h_prev: vec![0.0; spectra],
            dirty: true,
            xfade: false,
            primed: false,
            fdl: vec![vec![0.0; spectra]; ch],
            hist: vec![vec![0.0; 2 * PART]; ch],
            inbuf: vec![vec![0.0; PART]; ch],
            outbuf: vec![vec![0.0; PART]; ch],
            head: 0,
            pos: 0,
            re: vec![0.0; 2 * PART],
            im: vec![0.0; 2 * PART],
            out: Smoothed::with_ms(1.0, sr as f32, SMOOTH_MS),
            gain_delay: vec![1.0; bands.centre + PART],
            gain_pos: 0,
            bands,
            #[cfg(test)]
            designs: 0,
        };
        s.apply_params(true);
        s
    }

    fn apply_params(&mut self, snap: bool) {
        self.out.set(db_to_gain(self.pv.v("gain")));
        if snap {
            self.out.snap();
        }
        let mut g = [0.0f32; N];
        for (k, v) in g.iter_mut().enumerate() {
            *v = db_to_gain(self.pv.v(Self::PARAMS[k].id));
        }
        // a change of the master gain alone leaves the filter as it is
        if g != self.gains {
            self.gains = g;
            self.dirty = true;
            let t = self.bands.taps;
            self.fir.iter_mut().for_each(|v| *v = 0.0);
            for (k, &gk) in g.iter().enumerate() {
                for (d, s) in self.fir.iter_mut().zip(&self.bands.fir[k * t..(k + 1) * t]) {
                    *d += gk * s;
                }
            }
        }
    }

    /// Form the partition spectra from the target gains, keeping the previous ones to fade from.
    fn redesign(&mut self) {
        std::mem::swap(&mut self.h, &mut self.h_prev);
        let len = self.h.len();
        self.h.iter_mut().for_each(|v| *v = 0.0);
        for (k, &gk) in self.gains.iter().enumerate() {
            for (d, s) in self.h.iter_mut().zip(&self.bands.spec[k * len..(k + 1) * len]) {
                *d += gk * s;
            }
        }
        self.dirty = false;
        self.xfade = self.primed;
        #[cfg(test)]
        {
            self.designs += 1;
        }
    }

    /// Convolve the input spectra of channel `c` with `h`; the unscaled output lands in
    /// `re[PART..]`.
    fn convolve(&mut self, c: usize, prev: bool) {
        let bins2 = 2 * (PART + 1);
        let (fdl, h) = (&self.fdl[c], if prev { &self.h_prev } else { &self.h });
        let mut acc = [0.0f32; 2 * (PART + 1)];
        for p in 0..self.bands.parts {
            let xi = ((self.head + p) % self.bands.parts) * bins2;
            let (x, h) = (&fdl[xi..xi + bins2], &h[p * bins2..(p + 1) * bins2]);
            for k in 0..=PART {
                let (xr, xi) = (x[2 * k], x[2 * k + 1]);
                acc[2 * k] += xr * h[2 * k] - xi * h[2 * k + 1];
                acc[2 * k + 1] += xr * h[2 * k + 1] + xi * h[2 * k];
            }
        }
        for k in 0..2 * PART {
            let m = if k <= PART { k } else { 2 * PART - k };
            self.re[k] = acc[2 * m];
            self.im[k] = if k <= PART { acc[2 * m + 1] } else { -acc[2 * m + 1] };
        }
        self.bands.block_fft.inverse(&mut self.re, &mut self.im);
    }

    /// Convolve the collected block of channel `c` and fill its output block (crossfading from the
    /// previous filter after a redesign).
    fn block(&mut self, c: usize) {
        let bins2 = 2 * (PART + 1);
        let hist = &mut self.hist[c];
        hist.copy_within(PART.., 0);
        hist[PART..].copy_from_slice(&self.inbuf[c]);
        self.re.copy_from_slice(hist);
        self.im.iter_mut().for_each(|v| *v = 0.0);
        self.bands.block_fft.forward(&mut self.re, &mut self.im);
        let slot = self.head * bins2;
        for k in 0..=PART {
            self.fdl[c][slot + 2 * k] = self.re[k];
            self.fdl[c][slot + 2 * k + 1] = self.im[k];
        }
        let s = 1.0 / (2 * PART) as f32;
        if self.xfade {
            self.convolve(c, true);
            for k in 0..PART {
                self.outbuf[c][k] = self.re[PART + k] * s;
            }
        }
        self.convolve(c, false);
        for k in 0..PART {
            let new = self.re[PART + k] * s;
            self.outbuf[c][k] = if self.xfade {
                let old = self.outbuf[c][k];
                old + (new - old) * ((k + 1) as f32 / PART as f32)
            } else {
                new
            };
        }
    }
}

impl<const N: usize> AudioEffect for GraphicEqRef<N> {
    param_plumbing!(Self::ID);
    fn latency(&self) -> usize {
        self.bands.centre + PART
    }
    /// The realised response of the designed FIR (not the ideal band curve), plus master gain.
    fn response_db(&self, freq: f64) -> Option<f64> {
        let (c, w) = (self.bands.centre, 2.0 * PI * freq / self.sr);
        let sum = f64::from(self.fir[c]) + 2.0 * (1..=c).map(|m| f64::from(self.fir[c + m]) * (w * m as f64).cos()).sum::<f64>();
        Some(20.0 * sum.abs().max(1e-9).log10() + f64::from(self.pv.v("gain")))
    }
    fn reset(&mut self) {
        self.out.snap();
        for c in 0..self.fdl.len() {
            self.fdl[c].iter_mut().for_each(|v| *v = 0.0);
            self.hist[c].iter_mut().for_each(|v| *v = 0.0);
            self.inbuf[c].iter_mut().for_each(|v| *v = 0.0);
            self.outbuf[c].iter_mut().for_each(|v| *v = 0.0);
        }
        self.gain_delay.fill(db_to_gain(self.pv.v("gain")));
        self.gain_pos = 0;
        self.head = 0;
        self.pos = 0;
        self.primed = false;
        self.xfade = false;
        self.dirty = true;
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        let nch = channels.len().min(self.fdl.len());
        if nch == 0 {
            return;
        }
        for i in 0..n {
            let gain = std::mem::replace(&mut self.gain_delay[self.gain_pos], self.out.tick());
            self.gain_pos += 1;
            if self.gain_pos == self.gain_delay.len() {
                self.gain_pos = 0;
            }
            for (c, ch) in channels[..nch].iter_mut().enumerate() {
                let x = ch[i];
                // Leave headroom for both unscaled FFTs and the sum over partitions
                self.inbuf[c][self.pos] = if x.is_finite() { x.clamp(-1e20, 1e20) } else { 0.0 };
                ch[i] = self.outbuf[c][self.pos] * gain;
            }
            // Absent channels advance with silence, retaining only their convolution tail
            for missing in &mut self.inbuf[nch..] {
                missing[self.pos] = 0.0;
            }
            self.pos += 1;
            if self.pos == PART {
                self.pos = 0;
                if self.dirty {
                    self.redesign();
                }
                // the ring slot of the new block is the one before the head
                self.head = (self.head + self.bands.parts - 1) % self.bands.parts;
                for c in 0..self.fdl.len() {
                    self.block(c);
                }
                self.xfade = false;
                self.primed = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::GraphicEqRef;
    use crate::AudioEffect;
    use crate::effects::create_effect;

    const SR: f32 = 48000.0;

    #[test]
    fn master_gain_automation_follows_the_latency_of_the_audio() {
        let render = |change| {
            let mut eq = GraphicEqRef::<10>::new(SR, 1);
            let delay = eq.latency();
            eq.process(&mut [&mut vec![0.1; delay * 3]]);
            if change {
                assert!(eq.set_param("gain", -12.0));
            }
            let mut signal = vec![0.1; delay + 4800];
            eq.process(&mut [&mut signal]);
            (signal, delay)
        };
        let (base, delay) = render(false);
        let (changed, _) = render(true);
        assert_eq!(base[..delay], changed[..delay]);
        assert!(changed[delay + 4799].abs() < base[delay + 4799].abs() * 0.5);
    }

    /// The impulse response of `id` with `set` applied, and its latency.
    fn impulse(id: &str, set: &[(&str, f32)]) -> (Vec<f32>, usize) {
        let mut fx = create_effect(id, SR, 2).unwrap();
        for (p, v) in set {
            assert!(fx.set_param(p, *v));
        }
        // let the saved biquads' gain smoothing settle first
        fx.process(&mut [&mut [0.0; 4800][..], &mut [0.0; 4800][..]]);
        let n = 8192;
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        l[0] = 1.0;
        for (a, b) in l.chunks_mut(100).zip(r.chunks_mut(100)) {
            fx.process(&mut [a, b]);
        }
        (l, fx.latency())
    }

    /// Magnitude (dB) of an impulse response at `hz`, with its delay removed.
    fn mag_db(h: &[f32], hz: f64) -> f64 {
        mag_db_at(h, hz, SR)
    }

    fn mag_db_at(h: &[f32], hz: f64, sample_rate: f32) -> f64 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (n, v) in h.iter().enumerate() {
            let a = std::f64::consts::TAU * hz * n as f64 / f64::from(sample_rate);
            re += f64::from(*v) * a.cos();
            im -= f64::from(*v) * a.sin();
        }
        20.0 * re.hypot(im).log10()
    }

    /// #6500: a band is zero-phase (its impulse response is symmetric about the latency), flat on
    /// top, and gone one band spacing away; the biquad bell it replaces has long skirts.
    #[test]
    fn a_band_is_zero_phase_flat_topped_and_ends_at_its_neighbours() {
        let (h, lat) = impulse("graphic_eq_10_reference", &[("b6", 12.0)]);
        let peak = h.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0;
        assert_eq!(peak, lat, "the impulse response peaks at the latency");
        for k in 1..600 {
            assert!((h[lat + k] - h[lat - k]).abs() < 1e-5 * h[lat].abs().max(1.0), "asymmetric at {k}");
        }
        let top = mag_db(&h, 1000.0);
        assert!((top - 12.0).abs() < 0.3, "{top}");
        assert!(mag_db(&h, 1000.0 * 2f64.powf(0.1)) > top - 0.5, "flat top");
        assert!(mag_db(&h, 2000.0) < 0.5 && mag_db(&h, 500.0) < 0.5, "back to 0 dB at the neighbouring bands");
        let (old, _) = impulse("graphic_eq_10", &[("b6", 12.0)]);
        assert!(mag_db(&old, 2000.0) > 1.5, "the saved biquad bell still has skirts there");
    }

    /// #6500: two neighbouring gains crossfade and sum to one, so equal gains are flat at every
    /// frequency, whatever the band count.
    #[test]
    fn equal_gains_are_flat_across_the_spectrum() {
        for (id, n) in [("graphic_eq_10_reference", 10), ("graphic_eq_20_reference", 20), ("graphic_eq_30_reference", 30)] {
            let set: Vec<(String, f32)> = (1..=n).map(|b| (format!("b{b}"), 6.0)).collect();
            let set: Vec<(&str, f32)> = set.iter().map(|(a, v)| (a.as_str(), *v)).collect();
            let (h, _) = impulse(id, &set);
            for hz in [60.0, 150.0, 700.0, 1500.0, 5000.0, 12000.0] {
                let m = mag_db(&h, hz);
                assert!((m - 6.0).abs() < 0.15, "{id} at {hz} Hz: {m}");
            }
        }
    }

    /// The latency is the same at every setting, and follows the sample rate (the FIR is as long in
    /// seconds), never the gains.
    #[test]
    fn latency_follows_the_sample_rate_and_not_the_gains() {
        let lat = |sr: f32, gain: f32| {
            let mut fx = create_effect("graphic_eq_30_reference", sr, 2).unwrap();
            fx.set_param("b17", gain);
            fx.process(&mut [&mut [0.0; 300][..], &mut [0.0; 300][..]]);
            fx.latency()
        };
        assert_eq!(lat(48000.0, 0.0), lat(48000.0, 24.0));
        assert_eq!(lat(96000.0, 0.0), lat(96000.0, -24.0));
        assert!(lat(96000.0, 0.0) > lat(48000.0, 0.0) * 3 / 2);
        assert!(lat(48000.0, 0.0) > 600);
    }

    #[test]
    fn one_khz_band_matches_the_display_at_a_four_khz_sequence_rate() {
        let mut fx = GraphicEqRef::<10>::new(4000.0, 1);
        assert!(fx.set_param("b6", 12.0));
        let mut impulse = vec![0.0; 1024];
        impulse[0] = 1.0;
        fx.process(&mut [&mut impulse]);
        let peak = mag_db_at(&impulse, 1000.0, 4000.0);
        assert!(peak > mag_db_at(&impulse, 500.0, 4000.0) + 10.0);
        assert!((peak - fx.response_db(1000.0).unwrap()).abs() < 0.1);
        assert!(GraphicEqRef::<10>::new(1.0, 1).response_db(0.0).unwrap().is_finite());
    }

    #[test]
    fn missing_channel_keeps_its_tail_without_repeating_the_input() {
        let render = |mono| {
            let mut fx = GraphicEqRef::<10>::new(SR, 2);
            fx.set_param("b6", 12.0);
            let mut right = [0.0; super::PART];
            right[0] = 1.0;
            fx.process(&mut [&mut [0.0; super::PART], &mut right]);
            if mono {
                fx.process(&mut [&mut [0.0; super::PART]]);
            } else {
                fx.process(&mut [&mut [0.0; super::PART], &mut [0.0; super::PART]]);
            }
            let mut tail = vec![0.0; 2048];
            fx.process(&mut [&mut [0.0; 2048], &mut tail]);
            tail
        };
        let expected = render(false);
        assert!(expected.iter().any(|v| v.abs() > 0.5));
        assert_eq!(render(true), expected);
    }

    /// Hostile input: NaN, infinity and huge samples neither reach the output nor the following
    /// blocks. The first call's own output is checked too: without the guard the NaN comes out
    /// within it.
    #[test]
    fn non_finite_input_does_not_poison_the_output() {
        let mut fx = create_effect("graphic_eq_20_reference", SR, 2).unwrap();
        let mut l = vec![0.1f32; 4000];
        l[10] = f32::NAN;
        l[20] = f32::INFINITY;
        l[30..32].fill(f32::MAX);
        l[3998..].fill(-f32::MAX);
        let mut r = l.clone();
        fx.process(&mut [&mut l, &mut r]);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()), "first call");
        let (mut l, mut r) = (vec![0.0f32; 4000], vec![0.0f32; 4000]);
        fx.process(&mut [&mut l, &mut r]);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
    }

    /// #6500 review: `response_db` is the response the filter really has, at every band centre,
    /// though the narrow low bands are smeared by the finite FIR (the setting of a 30-band +12 dB at
    /// 50 Hz is not reached) and the ideal curve would claim otherwise.
    #[test]
    fn response_db_reports_the_realised_response_at_every_band_centre() {
        for (id, n) in [("graphic_eq_10_reference", 10usize), ("graphic_eq_20_reference", 20), ("graphic_eq_30_reference", 30)] {
            for band in [1usize, n / 4, n / 2, n - 1] {
                let name = format!("b{band}");
                let (h, lat) = impulse(id, &[(name.as_str(), 12.0)]);
                let mut fx = create_effect(id, SR, 2).unwrap();
                fx.set_param(&name, 12.0);
                // band `band` (1-based) sits (band - 1 - the 1 kHz band) steps from 1 kHz
                let (per_octave, one_khz) = ([1.0f64, 2.0, 3.0][n / 10 - 1], [5.0f64, 10.0, 16.0][n / 10 - 1]);
                let hz = 1000.0 * 2f64.powf((band as f64 - 1.0 - one_khz) / per_octave);
                let _ = lat;
                let (shown, got) = (fx.response_db(hz).unwrap(), mag_db(&h, hz));
                assert!((shown - got).abs() < 0.5, "{id} band {band} at {hz:.1} Hz: shown {shown}, realised {got}");
            }
        }
        // the smear is real: a 30-band +12 dB at about 50 Hz does not reach 12 dB
        let (h, _) = impulse("graphic_eq_30_reference", &[("b4", 12.0)]);
        assert!(mag_db(&h, 49.6) < 8.0);
    }

    /// #6500: the narrow low bands are smeared by the finite FIR, as the reference's are (measured
    /// there: a 30-band +12 dB at 50 Hz reaches about +3.7 dB, a 10-band +12 dB at 63 Hz about +8.5
    /// and its first band is a shelf that lifts 20 Hz as much as 31 Hz). Pinned as intended: a
    /// longer filter would be more accurate and less like the reference.
    #[test]
    fn low_bands_are_smeared_and_the_first_band_is_a_shelf() {
        let (h, _) = impulse("graphic_eq_30_reference", &[("b4", 12.0)]);
        let at_50 = mag_db(&h, 49.6);
        assert!(at_50 > 1.0 && at_50 < 6.0, "50 Hz band realises {at_50} dB");
        // the same setting two octaves up is far more accurate
        let (h, _) = impulse("graphic_eq_30_reference", &[("b11", 12.0)]);
        assert!(mag_db(&h, 250.0) > at_50 + 4.0);
        let (h, _) = impulse("graphic_eq_10_reference", &[("b2", 12.0)]);
        let (at_63, leak_125) = (mag_db(&h, 62.5), mag_db(&h, 125.0));
        assert!(at_63 < 11.0 && leak_125 > 1.5, "63 Hz {at_63}, leaking {leak_125} to 125 Hz");
        let (h, _) = impulse("graphic_eq_10_reference", &[("b1", 12.0)]);
        assert!(mag_db(&h, 20.0) >= mag_db(&h, 31.25) - 0.05, "the first band holds below its centre");
        assert!(mag_db(&h, 125.0) < 1.0);
    }

    /// #6500 review: an instant change of a gain fades from the previous filter over one block, so
    /// the output has no step; a master-gain change alone leaves the filter untouched.
    #[test]
    fn a_gain_step_does_not_click_and_master_gain_does_not_redesign() {
        let n = 12000;
        let x: Vec<f32> = (0..n).map(|i| (0.3 * (std::f64::consts::TAU * 1000.0 * i as f64 / 48000.0).sin()) as f32).collect();
        let mut fx = GraphicEqRef::<10>::new(SR, 2);
        let (mut l, mut r) = (x.clone(), x.clone());
        fx.process(&mut [&mut l[..6000], &mut r[..6000]]);
        let designs = fx.designs;
        fx.set_param("gain", -6.0);
        fx.process(&mut [&mut l[6000..6100], &mut r[6000..6100]]);
        assert_eq!(fx.designs, designs, "the master gain alone rebuilt the filter");
        fx.set_param("b6", 12.0);
        fx.process(&mut [&mut l[6100..], &mut r[6100..]]);
        assert_eq!(fx.designs, designs + 1);
        let step = (6100..n).map(|i| (l[i] - l[i - 1]).abs()).fold(0.0f32, f32::max);
        // a 1 kHz tone of up to 0.6 moves 0.13 per sample; an unfaded filter swap jumps by far more
        assert!(step < 0.2, "largest step {step}");
        // and it did reach the boost
        let peak = l[n - 400..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak > 0.5, "{peak}");
    }
}
