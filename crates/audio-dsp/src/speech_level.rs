//! Offline analysis for Level Speech: the phrases of one spoken clip and the Volume keyframes
//! that bring its quiet phrases up and its loud phrases down.
//!
//! Pure functions on plain slices, like [`crate::ducking`]; times are seconds from the clip's
//! start, levels dB.

/// A phrase starts where the level comes within this many dB of the clip's loud level.
pub const PHRASE_GATE_DB: f32 = 25.0;
/// A sound shorter than this (seconds) is a click or a word cut short, not a phrase.
pub const PHRASE_MIN_S: f32 = 0.3;
/// A gap shorter than this (seconds) is a stop inside a word or between two words, not a pause.
pub const PHRASE_BRIDGE_S: f32 = 0.25;
/// A sound this far (dB) under the clip's speech level is a breath or a noise, not a phrase.
pub const NOT_SPEECH_DB: f64 = 15.0;
/// Hops at or under this level (dB) are digital silence: they are left out of the clip's loud level, so a clip that
/// is mostly silence still has its phrases told apart.
pub const SILENCE_DB: f32 = -100.0;
/// The most a quiet phrase is lifted (dB): more lifts the room with it.
pub const MAX_LIFT_DB: f64 = 6.0;
/// The most a loud phrase is turned down (dB).
pub const MAX_CUT_DB: f64 = 12.0;

/// One phrase of a clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Phrase {
    pub start_s: f64,
    pub end_s: f64,
    /// Mean power of the phrase's hops, in dB.
    pub level_db: f64,
}

/// The phrases of a level envelope (dB per hop of `hop_s` seconds, as
/// [`crate::ducking::envelope_db`] gives it). The loud level is the 95th percentile of the
/// envelope's hops over [`SILENCE_DB`]; a phrase is a region of [`crate::ducking::activity`] over `loud - PHRASE_GATE_DB`, and
/// its level is the mean power of its hops. Regions more than [`NOT_SPEECH_DB`] under the speech
/// level (the mean power of all region hops) are breaths and noises and are dropped. An envelope
/// with a value that is not a number gives no phrases.
pub fn phrases(env_db: &[f32], hop_s: f32) -> Vec<Phrase> {
    if env_db.is_empty() || hop_s.is_nan() || hop_s <= 0.0 || env_db.iter().any(|v| !v.is_finite()) {
        return Vec::new();
    }
    let mut sorted: Vec<f32> = env_db.iter().copied().filter(|v| *v > SILENCE_DB).collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted.sort_by(f32::total_cmp);
    let at = ((sorted.len() - 1) as f64 * 0.95).round() as usize;
    let Some(&loud) = sorted.get(at) else { return Vec::new() };
    let hop = hop_s as f64;
    let power = |v: f32| 10f64.powf(v as f64 / 10.0);
    // (phrase, summed power, hop count)
    let regions: Vec<(Phrase, f64, usize)> = crate::ducking::activity(env_db, hop_s, loud - PHRASE_GATE_DB, PHRASE_MIN_S, PHRASE_BRIDGE_S)
        .into_iter()
        .filter_map(|(a, b)| {
            let (k0, k1) = (((a / hop).round() as usize).min(env_db.len()), ((b / hop).round() as usize).min(env_db.len()));
            let hops = env_db.get(k0..k1)?;
            if hops.is_empty() {
                return None;
            }
            let sum: f64 = hops.iter().map(|v| power(*v)).sum();
            let level_db = 10.0 * (sum / hops.len() as f64).max(1e-30).log10();
            Some((Phrase { start_s: a, end_s: b, level_db }, sum, hops.len()))
        })
        .collect();
    let mean_db = |r: &[&(Phrase, f64, usize)]| {
        let (sum, n) = r.iter().fold((0.0, 0usize), |(s, n), x| (s + x.1, n + x.2));
        if n == 0 { f64::NEG_INFINITY } else { 10.0 * (sum / n as f64).max(1e-30).log10() }
    };
    let all: Vec<&(Phrase, f64, usize)> = regions.iter().collect();
    let first = mean_db(&all);
    regions.iter().filter(|r| r.0.level_db >= first - NOT_SPEECH_DB).map(|r| r.0).collect()
}

/// The speech level of a clip: the mean power of its phrases (each counted by its length), in dB;
/// minus infinity with no phrases.
pub fn speech_level_db(phrases: &[Phrase]) -> f64 {
    let (sum, len) = phrases.iter().fold((0.0, 0.0), |(s, l), p| {
        let d = (p.end_s - p.start_s).max(0.0);
        (s + d * 10f64.powf(p.level_db / 10.0), l + d)
    });
    if len > 0.0 && sum > 0.0 { 10.0 * (sum / len).log10() } else { f64::NEG_INFINITY }
}

/// Volume keyframes `(time_s, level_db)` that move each phrase `strength` percent (0 to 100) of
/// the way to the speech level, around `base_db`: two points per phrase (its start and its end)
/// at `base_db + delta`, `delta` held inside `+MAX_LIFT_DB` and `-MAX_CUT_DB`. Keyframes are linear,
/// so in a pause the level moves in a straight line from one phrase to the next, and before the
/// first phrase and after the last it holds. Fewer than two phrases or strength 0: no keyframes.
pub fn level_keyframes(phrases: &[Phrase], strength: f64, base_db: f64) -> Vec<(f64, f64)> {
    let speech = speech_level_db(phrases);
    if phrases.len() < 2 || strength.is_nan() || strength <= 0.0 || !speech.is_finite() || !base_db.is_finite() {
        return Vec::new();
    }
    let s = strength.min(100.0) / 100.0;
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(phrases.len() * 2);
    for p in phrases {
        let delta = (s * (speech - p.level_db)).clamp(-MAX_CUT_DB, MAX_LIFT_DB);
        for t in [p.start_s, p.end_s] {
            // times strictly rising: a point at or before the last one is not added
            if out.last().is_none_or(|last| t > last.0) {
                out.push((t, base_db + delta));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOP: f32 = 0.01;

    /// An envelope of `secs` seconds at -90 dB with `parts` `(from_s, to_s, level_db)` on it.
    fn env(secs: f64, parts: &[(f64, f64, f32)]) -> Vec<f32> {
        let n = (secs / HOP as f64).round() as usize;
        (0..n)
            .map(|k| {
                let t = k as f64 * HOP as f64;
                parts.iter().filter(|(a, b, _)| (*a..*b).contains(&t)).map(|p| p.2).next_back().unwrap_or(-90.0)
            })
            .collect()
    }

    #[test]
    fn phrases_split_at_pauses_and_skip_soft_sounds() {
        // phrase one 0.5-2.5 s at -20 dB with a 0.1 s stop inside it; a pause; phrase two
        // 3.5-5.5 s, 8 dB quieter; then a 0.5 s noise 20 dB under the speech
        let e = env(8.0, &[(0.5, 2.5, -20.0), (1.4, 1.5, -90.0), (3.5, 5.5, -28.0), (6.5, 7.0, -42.0)]);
        let p = phrases(&e, HOP);
        assert_eq!(p.len(), 2, "two phrases, the stop does not split one and the noise is not one: {p:?}");
        assert!(p[0].end_s < p[1].start_s, "{p:?}");
        assert!(p[0].start_s < 1.4 && p[0].end_s > 1.5, "the 0.1 s stop is inside the first phrase: {p:?}");
        assert!(p[1].end_s < 6.5, "the noise is not part of a phrase: {p:?}");
        assert!(p[0].level_db > p[1].level_db + 6.0, "the first phrase is the louder one: {p:?}");
        let speech = speech_level_db(&p);
        assert!(speech < p[0].level_db && speech > p[1].level_db, "the speech level is between its phrases: {speech}");

        // values that are not numbers: nothing, and no panic
        let mut bad = e.clone();
        bad[300] = f32::NAN;
        assert!(phrases(&bad, HOP).is_empty());
        assert!(phrases(&[], HOP).is_empty());
    }

    #[test]
    fn phrases_of_a_mostly_silent_clip_stay_apart() {
        // 20 s of digital silence with two short phrases 8 dB apart: the silence does not set the loud level, so
        // the pause between them is not taken for part of a phrase
        let mut e = vec![crate::ducking::FLOOR_DB; 2000];
        e[500..540].iter_mut().for_each(|v| *v = -20.0);
        e[1500..1540].iter_mut().for_each(|v| *v = -28.0);
        let p = phrases(&e, HOP);
        assert_eq!(p.len(), 2, "two phrases: {p:?}");
        assert!(p[0].end_s < p[1].start_s && p[0].level_db > p[1].level_db, "{p:?}");
        assert!(phrases(&[crate::ducking::FLOOR_DB; 100], HOP).is_empty(), "silence alone has no phrases");
    }

    #[test]
    fn a_phrase_of_exactly_the_shortest_length_counts() {
        // whole hops at the engine's 10 ms: 30 of them are the shortest phrase, 29 are not one
        let hops = (PHRASE_MIN_S / HOP).round() as usize;
        let with = |n: usize| {
            let mut e = env(4.0, &[(0.5, 1.5, -20.0)]);
            e[250..250 + n].iter_mut().for_each(|v| *v = -24.0);
            phrases(&e, HOP).len()
        };
        assert_eq!(with(hops), 2, "a phrase of exactly {PHRASE_MIN_S} s is kept");
        assert_eq!(with(hops - 1), 1, "one hop shorter is not a phrase");
    }

    #[test]
    fn level_keyframes_hold_in_phrases_and_ramp_in_pauses() {
        let p = [
            Phrase { start_s: 0.5, end_s: 2.0, level_db: -18.0 },
            Phrase { start_s: 2.6, end_s: 4.0, level_db: -40.0 },
            Phrase { start_s: 4.5, end_s: 6.0, level_db: -22.0 },
        ];
        let speech = speech_level_db(&p);
        let base = -3.0;
        let k = level_keyframes(&p, 100.0, base);
        assert_eq!(k.len(), 6, "two points per phrase: {k:?}");
        assert!(k.windows(2).all(|w| w[1].0 > w[0].0), "times strictly rising: {k:?}");
        for (i, ph) in p.iter().enumerate() {
            let (a, b) = (k[2 * i], k[2 * i + 1]);
            assert!((a.0 - ph.start_s).abs() < 1e-9 && (b.0 - ph.end_s).abs() < 1e-9, "points at the phrase's ends: {k:?}");
            assert_eq!(a.1, b.1, "the level holds through a phrase: {k:?}");
            assert!(a.1 - base <= MAX_LIFT_DB + 1e-9 && base - a.1 <= MAX_CUT_DB + 1e-9, "lift and cut stay inside their limits: {k:?}");
            // a quieter phrase than the speech level comes up, a louder one goes down
            assert_eq!((a.1 > base), (ph.level_db < speech), "phrase {i}: {k:?}");
        }
        // the far quieter phrase hits the lift limit
        assert!((k[2].1 - base - MAX_LIFT_DB).abs() < 1e-9, "{k:?}");
        // half the strength moves half as far (inside the limits)
        let half = level_keyframes(&p, 50.0, base);
        assert!(((half[0].1 - base) - (k[0].1 - base) / 2.0).abs() < 1e-9, "{half:?}");
        assert!(level_keyframes(&p, 0.0, base).is_empty(), "strength 0: no curve");
        assert!(level_keyframes(&p[..1], 100.0, base).is_empty(), "one phrase: no curve");
    }
}
