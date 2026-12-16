//! Ducker: turns the sound down while another signal (the key) is loud.
//!
//! The key is one level per sample (absolute, linear), handed in by the mixer through
//! [`AudioEffect::process_keyed`]. The mixer reads the key one attack time ahead
//! ([`crate::ducking::lookahead_samples`]), so the sound is fully down when the key's own sound
//! starts, and the ducker adds no delay. The state is two whole numbers with exact ends, so any
//! start state gives the same output after [`crate::ducking::settle_seconds`].

use crate::ducking::{ATTACK_MS, BRIDGE_MS, HOLD_MS, RELEASE_MS, lookahead_samples};
use crate::{AudioEffect, ParamSpec, ParamValues, Smoothed, Unit, block_len, db_to_gain, param_plumbing};

/// Gain rider with a key input: Amount (dB) down while the key is above Threshold.
pub struct Ducker {
    pv: ParamValues,
    sr: f32,
    /// Amount in dB, ramped over 20 ms.
    amount: Smoothed,
    /// Threshold as a linear level.
    threshold: f32,
    /// Attack and release in samples (each at least 1).
    attack: u64,
    release: u64,
    /// The sound stays down while the last loud key sample is at most this many samples back:
    /// attack + hold + bridge (the key comes one attack early).
    keep: u64,
    /// Samples since the last key sample above the threshold (saturating).
    since: u64,
    /// How far down, in steps of `1 / (attack * release)`: 0 = full level, `attack * release` =
    /// fully down. Whole numbers, so both ends are reached exactly.
    pos: u64,
    /// The gain of the last sample and what it was made from (Amount, `pos`).
    last: (f32, u64, f32),
}

impl Ducker {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("amount", "Amount", 0.0, 48.0, 12.0, Unit::Decibels),
        ParamSpec::new("threshold", "Threshold", -60.0, 0.0, -40.0, Unit::Decibels),
        ParamSpec::new("attack", "Attack", ATTACK_MS.0, ATTACK_MS.1, crate::ducking::ATTACK_DEFAULT_MS, Unit::Milliseconds),
        ParamSpec::new("hold", "Hold", HOLD_MS.0, HOLD_MS.1, crate::ducking::HOLD_DEFAULT_MS, Unit::Milliseconds),
        ParamSpec::new("release", "Release", RELEASE_MS.0, RELEASE_MS.1, crate::ducking::RELEASE_DEFAULT_MS, Unit::Milliseconds),
    ];

    pub fn new(sample_rate: f32, _channels: usize) -> Self {
        let mut s = Ducker {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            amount: Smoothed::with_ms(0.0, sample_rate, BRIDGE_MS),
            threshold: 0.0,
            attack: 1,
            release: 1,
            keep: 0,
            since: u64::MAX,
            pos: 0,
            last: (0.0, 0, 1.0),
        };
        s.apply_params(true);
        s
    }

    fn samples(&self, ms: f32) -> u64 {
        (ms as f64 * self.sr as f64 / 1000.0).round().max(0.0) as u64
    }

    fn apply_params(&mut self, snap: bool) {
        self.amount.set(self.pv.v("amount"));
        if snap {
            self.amount.snap();
        }
        self.threshold = db_to_gain(self.pv.v("threshold"));
        let attack = lookahead_samples(self.pv.v("attack"), self.sr).max(1) as u64;
        let release = self.samples(self.pv.v("release")).max(1);
        if (attack, release) != (self.attack, self.release) {
            // keep the depth when the step size changes
            let depth = self.pos as f64 / (self.attack * self.release) as f64;
            self.pos = ((depth * (attack * release) as f64).round() as u64).min(attack * release);
            self.attack = attack;
            self.release = release;
        }
        self.keep = attack + self.samples(self.pv.v("hold")) + self.samples(BRIDGE_MS);
    }

    fn run(&mut self, channels: &mut [&mut [f32]], key: &[f32]) {
        let n = block_len(channels);
        let full = self.attack * self.release;
        for i in 0..n {
            // the gain of this sample comes from the key before it, so the sample where the key
            // starts is still at full level
            let amount = self.amount.tick();
            if self.pos > 0 {
                if (amount, self.pos) != (self.last.0, self.last.1) {
                    let depth = self.pos as f64 / full as f64;
                    self.last = (amount, self.pos, db_to_gain(-(amount as f64 * depth) as f32));
                }
                let g = self.last.2;
                for ch in channels.iter_mut() {
                    ch[i] *= g;
                }
            }
            if key.get(i).is_some_and(|k| k.abs() > self.threshold) {
                self.since = 0;
            } else {
                self.since = self.since.saturating_add(1);
            }
            if self.since <= self.keep {
                self.pos = (self.pos + self.release).min(full);
            } else {
                self.pos = self.pos.saturating_sub(self.attack);
            }
        }
    }
}

impl AudioEffect for Ducker {
    param_plumbing!("ducker");
    fn reset(&mut self) {
        self.since = u64::MAX;
        self.pos = 0;
        self.amount.snap();
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        self.run(channels, &[]);
    }
    fn process_keyed(&mut self, channels: &mut [&mut [f32]], key: &[f32]) {
        self.run(channels, key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ducking::{lookahead_samples, settle_seconds};
    use crate::testutil::*;

    const SR: f32 = 48000.0;

    /// A ducker with these settings, settled (no Amount ramp running).
    fn ducker(set: &[(&str, f32)]) -> Ducker {
        let mut d = Ducker::new(SR, 2);
        for (id, v) in set {
            assert!(d.set_param(id, *v), "{id}");
        }
        d.reset();
        d
    }

    /// Steady sound at level 1 under `key`: the output is the gain curve itself.
    fn gain_curve(d: &mut Ducker, key: &[f32]) -> Vec<f32> {
        let mut x = vec![1.0f32; key.len()];
        d.process_keyed(&mut [&mut x], key);
        x
    }

    fn at(seconds: f32) -> usize {
        (seconds * SR) as usize
    }

    /// A key that is silent, with `level` in each `(from, to)` span (seconds).
    fn key(total_s: f32, loud: &[(f32, f32)], level: f32) -> Vec<f32> {
        let mut k = vec![0.0f32; at(total_s)];
        for &(a, b) in loud {
            k[at(a)..at(b)].iter_mut().for_each(|v| *v = level);
        }
        k
    }

    fn down_db(x: f32) -> f32 {
        -crate::gain_to_db(x)
    }

    #[test]
    fn music_is_lower_under_the_key_by_about_the_amount_and_comes_back() {
        // defaults: attack 100 ms, hold 800 ms, release 500 ms
        for amount in [6.0f32, 20.0] {
            let mut d = ducker(&[("amount", amount)]);
            let x = gain_curve(&mut d, &key(3.6, &[(0.5, 1.5)], 0.5));
            assert_eq!(x[at(0.4)], 1.0, "full level before the key");
            let under = down_db(x[at(1.4)]);
            assert!((under - amount).abs() <= 0.5, "amount {amount}: {under} dB down under the key");
            // the key ended at 1.5 s: still down inside the hold time
            let held = down_db(x[at(2.0)]);
            assert!((held - amount).abs() <= 0.5, "amount {amount}: {held} dB down in the hold");
            // and back after hold + release (and the look-ahead, which the key came early by)
            assert!((x[at(3.5)] - 1.0).abs() < 0.001, "amount {amount}: {} at the end", x[at(3.5)]);
        }
    }

    #[test]
    fn music_is_fully_down_when_the_voice_starts() {
        for attack in [10.0f32, 50.0, 200.0] {
            let mut d = ducker(&[("attack", attack)]);
            let look = lookahead_samples(attack, SR);
            let voice_start = at(1.0);
            // the mixer hands the key over `look` samples early
            let key_start = voice_start - look;
            let mut k = vec![0.0f32; at(2.0)];
            k[key_start..].iter_mut().for_each(|v| *v = 0.5);
            let x = gain_curve(&mut d, &k);
            assert_eq!(x[key_start], 1.0, "attack {attack}: still full where the key starts");
            let low = x[at(1.9)];
            assert!((down_db(low) - 12.0).abs() <= 0.5, "attack {attack}: settles {} dB down", down_db(low));
            assert_eq!(x[voice_start], low, "attack {attack}: fully down at the first voice sample");
            assert!(x[voice_start - 1] > low, "attack {attack}: and not earlier than needed");
            assert!(x[key_start..=voice_start].windows(2).all(|w| w[1] <= w[0]), "attack {attack}: never rises on the way down");
        }
    }

    #[test]
    fn no_jump_between_neighbour_samples() {
        for amount in [12.0f32, 48.0] {
            let mut d = ducker(&[("amount", amount), ("attack", ATTACK_MS.0), ("release", RELEASE_MS.0), ("hold", 0.0)]);
            let x = gain_curve(&mut d, &key(1.0, &[(0.1, 0.4)], 0.5));
            let low = x.iter().copied().fold(1.0f32, f32::min);
            let drop = 1.0 - low;
            assert!(drop > 0.5, "amount {amount}: the dip is there ({drop})");
            assert!((x[at(0.95)] - 1.0).abs() < 0.001, "amount {amount}: a whole cycle, back up at the end");
            let step = x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
            assert!(step < drop / 20.0, "amount {amount}: largest step {step} of a drop of {drop}");
        }
    }

    #[test]
    fn a_voice_wave_and_a_short_pause_do_not_let_the_music_rise() {
        // defaults: hold 800 ms. Voice 0.5–1.5 s, a 0.4 s pause, voice 1.9–2.4 s, then silence.
        let n = at(4.4);
        let wave = sine(100.0, 0.5, SR as f64, n, 0.0);
        let mut k = vec![0.0f32; n];
        for (a, b) in [(0.5, 1.5), (1.9, 2.4)] {
            for i in at(a)..at(b) {
                k[i] = wave[i].abs();
            }
        }
        let mut d = ducker(&[]);
        let x = gain_curve(&mut d, &k);
        let down = &x[at(0.7)..at(2.4)];
        let (lo, hi) = down.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        assert!(hi < 0.5, "ducked through the waves and the pause (highest {hi})");
        assert_eq!(lo, hi, "and flat: no wobble with the single waves");
        assert!((x[at(4.3)] - 1.0).abs() < 0.001, "a pause longer than hold + release brings it back ({})", x[at(4.3)]);
    }

    #[test]
    fn any_start_state_is_the_same_after_the_settle_time() {
        for (attack, hold, release) in [(100.0f32, 800.0f32, 500.0f32), (ATTACK_MS.1, HOLD_MS.1, RELEASE_MS.1), (ATTACK_MS.0, HOLD_MS.0, RELEASE_MS.0)] {
            let settle = (settle_seconds(attack, hold, release) * SR as f64).ceil() as usize;
            let gap = at((hold + release) / 1000.0) + 1;
            let mut rng = Rng::new(7);
            let mut patterns: Vec<Vec<f32>> = Vec::new();
            // all silent
            patterns.push(vec![0.0; settle]);
            // one burst at its first sample
            let mut one = vec![0.0f32; settle];
            if let Some(first) = one.first_mut() {
                *first = 0.9;
            }
            patterns.push(one);
            // random bursts with gaps longer than hold + release
            for _ in 0..4 {
                let mut k = vec![0.0f32; settle];
                let mut pos = (rng.next_u64() % 4000) as usize;
                while pos < settle {
                    let len = 1 + (rng.next_u64() % 3000) as usize;
                    k[pos..(pos + len).min(settle)].iter_mut().for_each(|v| *v = 0.9);
                    pos += len + gap + (rng.next_u64() % 2000) as usize;
                }
                patterns.push(k);
            }
            for (n, pattern) in patterns.iter().enumerate() {
                let set = [("attack", attack), ("hold", hold), ("release", release)];
                // one ducker has a history that ends loud, one is fresh
                let mut used = ducker(&set);
                gain_curve(&mut used, &key(2.0, &[(0.2, 0.5), (0.9, 1.0), (1.7, 2.0)], 0.9));
                let mut fresh = ducker(&set);
                let (a, b) = (gain_curve(&mut used, pattern), gain_curve(&mut fresh, pattern));
                assert!(a.first() != b.first(), "the two start in different states (pattern {n})");
                let next = key(1.0, &[(0.2, 0.5)], 0.9);
                let (a, b) = (gain_curve(&mut used, &next), gain_curve(&mut fresh, &next));
                assert!(a.iter().any(|&v| v < 0.5), "the next second has a dip (pattern {n}, attack {attack})");
                assert!(a == b, "equal sample by sample after the settle time (pattern {n}, attack {attack})");
            }
        }
    }

    #[test]
    fn keyed_blocks_of_any_size_give_the_same_output() {
        let n = 60000;
        let mut rng = Rng::new(11);
        let src: Vec<f32> = (0..n).map(|_| rng.uniform() * 0.7).collect();
        let k = key(n as f32 / SR, &[(0.1, 0.3), (0.5, 0.52), (1.0, 1.1)], 0.6);
        let run = |sizes: &mut dyn FnMut() -> usize| {
            let mut d = ducker(&[("attack", 20.0), ("hold", 50.0), ("release", 100.0)]);
            let (mut l, mut r) = (src.clone(), src.clone());
            let mut pos = 0;
            while pos < n {
                let len = sizes().min(n - pos);
                d.process_keyed(&mut [&mut l[pos..pos + len], &mut r[pos..pos + len]], &k[pos..pos + len]);
                pos += len;
            }
            (l, r)
        };
        let big = run(&mut || usize::MAX);
        let mut sizes = Rng::new(5);
        let small = run(&mut || match sizes.next_u64() % 4 {
            0 => 0,
            1 => 1,
            2 => (sizes.next_u64() % 64) as usize,
            _ => (sizes.next_u64() % 3000) as usize,
        });
        assert!(big.0 == small.0 && big.1 == small.1, "block-size dependent output");
        assert_eq!(big.0, big.1, "both channels get the same gain");
        // the dip is there: under the first burst the sound is lower than the source
        let (i0, i1) = (at(0.2), at(0.3));
        assert!(rms(&big.0[i0..i1]) < 0.5 * rms(&src[i0..i1]), "ducked under the key");
        assert_eq!(big.0[..at(0.05)], src[..at(0.05)], "untouched before it");
    }

    #[test]
    fn without_a_key_sound_passes_unchanged() {
        let mut rng = Rng::new(3);
        let src: Vec<f32> = (0..20000).map(|_| rng.uniform()).collect();
        let mut d = ducker(&[]);
        // with a loud key this ducker does lower the sound
        let mut x = src.clone();
        d.process_keyed(&mut [&mut x], &vec![0.5f32; src.len()]);
        assert!(rms(&x[10000..]) < 0.5 * rms(&src[10000..]), "ducked with a key");
        // without one (plain `process`, a silent key, a key under the threshold) it is bit for bit the input
        d.reset();
        let mut x = src.clone();
        d.process(&mut [&mut x]);
        assert_eq!(x, src);
        let mut x = src.clone();
        d.process_keyed(&mut [&mut x], &vec![0.0f32; src.len()]);
        assert_eq!(x, src);
        let mut x = src.clone();
        d.process_keyed(&mut [&mut x], &vec![0.005f32; src.len()]); // −46 dB, under −40 dB
        assert_eq!(x, src);
        // a key shorter than the block counts as silent after its end, and does not panic
        let mut x = src.clone();
        d.process_keyed(&mut [&mut x], &[0.0; 7]);
        assert_eq!(x, src);
    }

    #[test]
    fn wild_times_are_clamped() {
        let look = |ms: f32| lookahead_samples(ms, SR);
        assert!(look(ATTACK_MS.0) > 0 && look(100.0) > look(ATTACK_MS.0) && look(ATTACK_MS.1) > look(100.0));
        assert_eq!(look(1e12), look(ATTACK_MS.1));
        assert_eq!(look(f32::INFINITY), look(ATTACK_MS.1));
        assert_eq!(look(-5.0), look(ATTACK_MS.0));
        assert_eq!(look(f32::NAN), look(100.0), "not a number counts as the default");
        // the ducker counts its attack with the same number: fully down exactly `look` samples after the key
        let mut d = ducker(&[("attack", 1e12)]);
        let x = gain_curve(&mut d, &vec![0.5f32; 2 * look(1e12)]);
        let low = x[x.len() - 1];
        assert!(low < 0.5 && x[look(1e12)] == low && x[look(1e12) - 1] > low);

        let longest = settle_seconds(ATTACK_MS.1, HOLD_MS.1, RELEASE_MS.1);
        let shortest = settle_seconds(ATTACK_MS.0, HOLD_MS.0, RELEASE_MS.0);
        assert!(longest < 3.0, "the mixer's pre-roll limit is 3 s ({longest})");
        assert!(shortest > 0.0 && shortest < longest);
        assert_eq!(settle_seconds(1e12, 1e12, 1e12), longest);
        assert_eq!(settle_seconds(-1e12, -1.0, f32::NEG_INFINITY), shortest);
        assert_eq!(settle_seconds(f32::NAN, f32::NAN, f32::NAN), settle_seconds(100.0, 800.0, 500.0));
    }
}
