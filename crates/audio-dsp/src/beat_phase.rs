//! Which half of the beat the tracked beats of [`crate::remix::analyze`] sit on.
//!
//! The tracker follows the sharpest attacks. With a soft kick on the beat and hi-hats between, those are the hats:
//! the tempo is right and every beat half a beat late. The kick and the bass tell the two apart.

use std::ops::Range;

use crate::remix::{beat_lead, onset_frame, stft_mag};

/// The frequencies of kick drums and bass notes, Hz.
const BASS: Range<f64> = 30.0..150.0;
/// How much stronger the bass must hit between the beats than on them to move the beats there. A kick on the beat
/// under a loud bass line between the beats stays below it.
const CLEARLY: f32 = 1.5;

/// `beats` (samples, as `analyze` returns them for `mono`), or the places halfway between them when the bass clearly
/// hits there.
pub fn beats_on_the_bass(mono: &[f32], sample_rate: u32, beats: &[i64]) -> Vec<i64> {
    let bass = BassHits::of(mono, sample_rate);
    let between = halfway(beats);
    let strength = bass.mean(&between);
    if strength <= CLEARLY * bass.mean(beats) {
        return beats.to_vec();
    }
    with_ends(beats, between, |at| (0..mono.len() as i64).contains(&at) && bass.at(at) > strength / 2.0)
}

fn halfway(beats: &[i64]) -> Vec<i64> {
    beats.windows(2).map(|b| (b[0] + b[1]) / 2).collect()
}

/// `between` with the half beats before the first and after the last of `beats`, where `hits` hears one.
fn with_ends(beats: &[i64], between: Vec<i64>, hits: impl Fn(i64) -> bool) -> Vec<i64> {
    let ([first, second, ..], [.., before_last, last]) = (beats, beats) else { return between };
    let before = first - (second - first) / 2;
    let after = last + (last - before_last) / 2;
    let end = |at: i64| Some(at).filter(|at| hits(*at));
    end(before).into_iter().chain(between).chain(end(after)).collect()
}

/// How strongly the bass sets in over time.
struct BassHits {
    onsets: Vec<f32>,
    frame: i64,
    hop: i64,
    lead: i64,
}

impl BassHits {
    fn of(mono: &[f32], sample_rate: u32) -> BassHits {
        let frame = onset_frame(sample_rate);
        let hop = frame / 4;
        let bin = |hz: f64| ((hz * frame as f64 / f64::from(sample_rate)).round() as usize).clamp(1, frame / 2);
        let bins = bin(BASS.start)..bin(BASS.end) + 1;
        let level = |v: &f32| (1.0 + 1000.0 * v).ln();
        let bass: Vec<Vec<f32>> = stft_mag(mono, frame, hop).iter().map(|m| m[bins.clone()].iter().map(level).collect()).collect();
        let rise = |w: &[Vec<f32>]| w[1].iter().zip(&w[0]).map(|(now, before)| (now - before).max(0.0)).sum();
        BassHits { onsets: bass.windows(2).map(rise).collect(), frame: frame as i64, hop: hop as i64, lead: beat_lead(sample_rate) }
    }

    /// The strongest onset around the attack of the beat at `beat`.
    fn at(&self, beat: i64) -> f32 {
        // the frame whose newest quarter the attack enters, and as many as it takes a low note to build up
        let enters = (beat + self.lead - self.frame) / self.hop;
        let around = (enters - 1).max(0) as usize..(enters + 6).clamp(0, self.onsets.len() as i64) as usize;
        self.onsets.get(around).unwrap_or_default().iter().copied().fold(0.0, f32::max)
    }

    fn mean(&self, beats: &[i64]) -> f32 {
        beats.iter().map(|b| self.at(*b)).sum::<f32>() / beats.len().max(1) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remix::{analyze, test_music};

    const SR: u32 = 48_000;
    const TAU: f32 = std::f32::consts::TAU;

    /// 24 s of a kick on every beat from `start` seconds on, with a sound halfway to the next beat.
    fn drums(bpm: f32, start: f32, kick: impl Fn(f32) -> f32, between: impl Fn(f32) -> f32) -> (Vec<f32>, Vec<i64>) {
        let beat = SR as f32 * 60.0 / bpm;
        let mut sound = vec![0.0; 24 * SR as usize];
        let mut play = |at: f32, hit: &dyn Fn(f32) -> f32| {
            for (k, v) in sound.iter_mut().skip(at as usize).take(beat as usize).enumerate() {
                *v += hit(k as f32 / SR as f32);
            }
        };
        let kicks: Vec<f32> = (0..).map(|n| start * SR as f32 + n as f32 * beat).take_while(|at| *at < 23.0 * SR as f32).collect();
        for at in &kicks {
            play(*at, &kick);
            play(at + beat / 2.0, &between);
        }
        (sound, kicks.into_iter().map(|at| at as i64).collect())
    }

    /// A kick drum without a click in its attack.
    fn soft_kick(t: f32) -> f32 {
        0.8 * (-t / 0.12).exp() * (TAU * (50.0 * t + 70.0 / 30.0 * (1.0 - (-30.0 * t).exp()))).sin()
    }

    /// A click with all frequencies in it.
    fn click(t: f32) -> f32 {
        (-t * 800.0).exp() * ((t * SR as f32 * 12.99).sin() * 43_758.547).fract()
    }

    fn hat(t: f32) -> f32 {
        0.15 * (-t * 120.0).exp() * (TAU * 7_000.0 * t).sin()
    }

    fn found(sound: &[f32]) -> (Vec<i64>, Vec<i64>) {
        let tracked = analyze(&[sound], SR).unwrap().beats;
        let beats = beats_on_the_bass(sound, SR, &tracked);
        (tracked, beats)
    }

    /// At least nine of ten beats are within 30 ms of one of `kicks`.
    fn on_kicks(beats: &[i64], kicks: &[i64]) -> bool {
        let near = |b: &&i64| kicks.iter().any(|k| (**b + beat_lead(SR) - k).abs() < i64::from(SR) * 3 / 100);
        beats.iter().filter(near).count() * 10 >= beats.len() * 9
    }

    #[test]
    fn beats_tracked_on_the_hats_move_to_soft_kicks() {
        for (bpm, start) in [(100.0, 0.5), (124.0, 1.0), (80.0, 0.5)] {
            let (sound, kicks) = drums(bpm, start, soft_kick, hat);
            let (tracked, beats) = found(&sound);
            assert!(!on_kicks(&tracked, &kicks), "{bpm}: the tracker follows the hats");
            assert!(on_kicks(&beats, &kicks), "{bpm}: {beats:?}");
            assert!((beats[0] + beat_lead(SR) - kicks[0]).abs() < i64::from(SR) * 3 / 100, "{bpm}: the first kick counts");
        }
    }

    #[test]
    fn a_loud_bass_between_the_kicks_does_not_move_the_beats() {
        let bass = |t: f32| 0.8 * (-t / 0.15).exp() * (TAU * 65.0 * t).sin();
        let (sound, kicks) = drums(128.0, 0.5, |t| soft_kick(t) + 0.5 * click(t), |t| bass(t) + hat(t));
        let (tracked, beats) = found(&sound);
        assert!(on_kicks(&tracked, &kicks), "the tracker follows the kicks");
        assert_eq!(beats, tracked);
    }

    #[test]
    fn beats_with_the_bass_or_without_any_stay() {
        let (music, _) = test_music(SR, 120.0, 12, 7);
        let (tracked, beats) = found(&music[0]);
        assert_eq!(beats, tracked);
        let (hats, _) = drums(100.0, 0.5, hat, |_| 0.0);
        let (tracked, beats) = found(&hats);
        assert_eq!(beats, tracked);
    }

    #[test]
    fn a_sample_rate_too_low_for_bass_is_accepted() {
        for rate in [0, 1, 50, 200, 299] {
            assert_eq!(beats_on_the_bass(&vec![0.5; 2_000], rate, &[100, 200, 300]), [100, 200, 300], "{rate} Hz");
        }
    }

    #[test]
    fn few_beats_or_no_sound_are_left_alone() {
        for beats in [&[][..], &[100], &[100, 24_100]] {
            assert_eq!(beats_on_the_bass(&[], SR, beats), beats);
            assert_eq!(beats_on_the_bass(&vec![0.0; 48_000], SR, beats), beats);
        }
    }
}
