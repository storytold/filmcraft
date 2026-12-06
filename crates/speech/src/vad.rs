//! Energy-based tightening of word bounds.
//!
//! Attention alignment places every word boundary on the next word's start, so the words come
//! out contiguous: silence between words is absorbed into the word before it (and leading silence
//! into the first word), and a start that the alignment puts late lands the pause **and the
//! beginning of the next word** inside the previous word's span. Pause detection and text-based
//! editing need the silences, so every word is measured against 10 ms frames whose level is
//! compared with a threshold set between the clip's noise floor (10th percentile of the levels of
//! frames above −100 dBFS) and its speech level (95th percentile): 30 % of the way up, and at
//! least 6 dB above the floor. Three passes:
//!
//! 1. **A pause inside a word's span ends the word.** A run of at least 200 ms of frames below the
//!    threshold with voice on both sides of it is a pause between two words, never part of one,
//!    and so is a run of at least 120 ms with pitched sound (see pass 3) on both sides: a shorter
//!    dip next to unvoiced sound is the closure of a stop before its release, or the gap between a
//!    breath and the word after it. The word keeps the voice before the pause and the next word,
//!    when it was contiguous, starts at the voice after it. When the voice before the pause is too
//!    short to be the word at all (under half of 50 ms per letter, the sound of a word's last
//!    syllable mis-assigned to the next word) the word starts after the pause instead; the
//!    previous word takes the scrap when it was contiguous and no pause separates its voice from
//!    the scrap (otherwise the scrap is a breath or a click that no word owns). A span that holds
//!    several pauses is cut at the first; the rest cascade through the following words.
//! 2. **Silence at the edges is trimmed.** Each word's start and end are moved inward past
//!    frames below the threshold. A word keeps at least 60 ms.
//! 3. **Breath is not voice.** A level threshold cannot tell a breath, a lip smack or a click
//!    from a word, so an edge that borders a pause is checked for pitch: the normalised
//!    autocorrelation of a 30 ms window over 60–400 Hz. This pass looks only at words longer than
//!    60 ms, and only at an edge with at least 100 ms to the neighbouring word (or no neighbour);
//!    edges in running speech are left to passes 1 and 2. From such an edge it looks up to 5 s
//!    into the word for a voiced frame, and an edge with none is left as it was. The two edges
//!    follow different rules:
//!    - **Tail.** After its last voiced frame a word keeps 80 ms of unvoiced sound whatever it
//!      holds, and beyond that only its final consonant, up to 300 ms after the voice: sound that
//!      hisses like a fricative or a stop's burst (an "s", a "t") or is within 18 dB of the word's
//!      voiced peak, through silent gaps under 200 ms (a stop's closure), plus darker, quieter
//!      sound that lasts no more than 120 ms before silence or the word's end (a "k" or "p"
//!      release). Longer dark sound is a breath, and the word ends before it. Hiss is the energy of
//!      the signal's first difference over its energy: about 0.5 for a breath's noise (shaped by
//!      the open vocal tract, like an "h"), above 1 for an "f" or a "t" and above 2 for an "s".
//!    - **Lead.** An unvoiced lead is cut only when it is both longer than 150 ms and quiet: its
//!      loudest frame at least 8 dB under the word's voiced peak, the loudest voiced frame in the
//!      300 ms from the word's first one. Such a lead is a breath, and the word starts after the
//!      last silent frame in the 250 ms before its voice instead (120 ms ahead of the voice when
//!      the breath runs straight into it, which keeps an unvoiced first consonant), never so
//!      late that the word is left shorter than 60 ms. A shorter lead, or one as loud as the
//!      word, is a consonant and stays.

use filmcraft_project::Word;
use filmcraft_time::Tick;

use crate::{SAMPLE_RATE, TICKS_PER_SAMPLE};

const FRAME: usize = (SAMPLE_RATE / 100) as usize;
const MIN_WORD_FRAMES: usize = 6;
/// A run of silence this long (10 ms frames) between pitched sounds inside a word's span is a pause
/// between words: shorter than the gaps an editor cuts on (a 0.12 s dip between two voiced sounds
/// is a word boundary, not a hesitation).
const MIN_PAUSE_FRAMES: usize = 12;
/// A run of silence this long is a pause whatever borders it. A shorter one next to unvoiced sound
/// is not: the closure of a stop before its release can run past 120 ms, and so can the dip
/// between a breath and the word after it.
const LONG_PAUSE_FRAMES: usize = 20;
/// How long a word is expected to sound, per letter (10 ms frames): the rule of pass 1.
const FRAMES_PER_LETTER: usize = 5;
/// Letters counted towards the expected length (a longer word is no longer than this).
const MAX_LETTERS: usize = 40;
/// Samples in the pitch analysis window (30 ms).
const PITCH_WINDOW: usize = 3 * FRAME;
/// Autocorrelation lags searched for pitch: 400 Hz down to 60 Hz.
const MIN_LAG: usize = SAMPLE_RATE as usize / 400;
const MAX_LAG: usize = SAMPLE_RATE as usize / 60;
/// Normalised autocorrelation at or above this is a voiced frame.
const VOICED: f32 = 0.55;
/// Unvoiced frames a word keeps after its last voiced one, whatever they hold.
const RELEASE_FRAMES: usize = 8;
/// Frames after a word's last voiced one that can hold its final unvoiced consonant (300 ms: a
/// drawn-out final "s", or a "t" after its closure with its aspiration).
const TAIL_FRAMES: usize = 30;
/// A frame whose high-frequency ratio (see [`hiss`]) is at least this sounds like a fricative or a
/// stop's burst ("s", "sh", "f", "th", "t"); a breath's noise is shaped by the open vocal tract,
/// like an "h", and sits well under it.
const HISS: f32 = 1.0;
/// A frame within this much of the word's voiced peak is speech whatever its spectrum (a "k" or
/// "p" release, which is darker than a fricative but much louder than a breath).
const TAIL_DB: f32 = 18.0;
/// Silent frames that end the search for a word's final consonant: the dip pass 1 takes for a
/// pause whatever borders it. A stop's closure before its release is shorter.
const TAIL_GAP_FRAMES: usize = LONG_PAUSE_FRAMES;
/// After a word's voice, sound that neither hisses nor is near the word's level (see [`HISS`],
/// [`TAIL_DB`]) is a stop's release or aspiration when it lasts no more than this before silence
/// or the word's end, and a breath when it lasts longer.
const DARK_FRAMES: usize = 12;
/// An unvoiced lead longer than this (and quiet, see [`BREATH_DB`]) is a breath, not a consonant.
const ONSET_FRAMES: usize = 15;
/// A lead at least this far under the word's voiced peak is a breath.
const BREATH_DB: f32 = 8.0;
/// Unvoiced frames kept ahead of the first voiced one when a breath runs straight into the word
/// (room for an unvoiced first consonant).
const ONSET_KEEP_FRAMES: usize = 12;
/// Frames before a word's first voiced one searched for the last silent frame, where a word with
/// a breath in its lead starts (250 ms; a breath is seldom longer, and a dip further back than
/// this is not the gap between the breath and the word).
const SILENT_SEARCH_FRAMES: usize = 25;
/// Frames from a word's first voiced one over which its voiced peak is measured for the lead
/// rule (300 ms: the first syllable, before the word can tail off).
const PEAK_WINDOW_FRAMES: usize = 30;
/// Frames looked at from a word's edge for its last / first voiced frame (5 s). A word with more
/// unvoiced sound than this at an edge is left alone: it bounds the pitch work per word, and the
/// pause split would have cut a real word long before. Each frame's pitch is computed once.
const PITCH_SCAN: usize = 500;
/// A word borders a pause when at least this many frames separate it from its neighbour.
const PAUSE_EDGE_FRAMES: usize = 10;

/// Frame levels in dBFS (10 ms RMS).
pub fn frame_db(audio: &[f32]) -> Vec<f32> {
    audio
        .chunks(FRAME)
        .map(|c| {
            let e = c.iter().map(|v| v * v).sum::<f32>() / c.len().max(1) as f32;
            10.0 * (e + 1e-12).log10()
        })
        .collect()
}

/// The speech/silence threshold in dBFS.
pub fn threshold(db: &[f32]) -> f32 {
    if db.is_empty() {
        return -60.0;
    }
    // digital silence (< −100 dBFS) would drag the floor far below the recording's own noise
    let mut s: Vec<f32> = db.iter().copied().filter(|v| *v > -100.0).collect();
    if s.is_empty() {
        return -60.0;
    }
    s.sort_by(f32::total_cmp);
    let q = |p: f32| s.get(((s.len() - 1) as f32 * p) as usize).copied().unwrap_or(-60.0);
    let (floor, speech) = (q(0.10), q(0.95));
    (floor + 0.3 * (speech - floor)).max(floor + 6.0)
}

/// The frame range `[a, b)` of a word, clamped to the `frames` of the clip.
fn frames_of(w: &Word, frame_ticks: i64, frames: usize) -> (usize, usize) {
    let a = (w.start.0 / frame_ticks).max(0) as usize;
    let b = ((w.end.0.saturating_add(frame_ticks - 1)) / frame_ticks).max(0) as usize;
    (a.min(frames), b.min(frames).max(a.min(frames)))
}

/// The first pause in `[a, b)` with voice before and after it, as the range of its silent frames:
/// a run of at least [`LONG_PAUSE_FRAMES`] silent frames, or of at least [`MIN_PAUSE_FRAMES`] with
/// pitched sound on both sides of it (between it and the neighbouring dip of that length, or the
/// span's voice ends).
fn first_pause(voiced: &[bool], pitch: &mut Pitch, a: usize, b: usize) -> Option<(usize, usize)> {
    let frames = voiced.get(a..b)?;
    let first_voice = frames.iter().position(|&v| v)?;
    let last_voice = frames.iter().rposition(|&v| v)?;
    // every dip of MIN_PAUSE_FRAMES or more, up to and including the last voiced frame: a pause
    // followed by a single frame of voice (the next word's onset, where the alignment put the
    // boundary) is still a pause
    let mut dips = Vec::new();
    let mut run_start = None;
    for (i, &v) in frames.iter().enumerate().take(last_voice + 1).skip(first_voice) {
        match (v, run_start) {
            (false, None) => run_start = Some(i),
            (true, Some(s)) => {
                if i - s >= MIN_PAUSE_FRAMES {
                    dips.push((a + s, a + i));
                }
                run_start = None;
            }
            _ => {}
        }
    }
    for (k, &(s, e)) in dips.iter().enumerate() {
        if e - s >= LONG_PAUSE_FRAMES {
            return Some((s, e));
        }
        let before = k.checked_sub(1).and_then(|p| dips.get(p)).map_or(a + first_voice, |d| d.1);
        let after = dips.get(k + 1).map_or(a + last_voice + 1, |d| d.0);
        if pitch.any(before, s) && pitch.any(e, after) {
            return Some((s, e));
        }
    }
    None
}

/// Frames a word of `text` is expected to sound for.
fn expected_frames(text: &str) -> usize {
    let letters = text.chars().filter(|c| c.is_alphanumeric()).take(MAX_LETTERS).count();
    letters.saturating_mul(FRAMES_PER_LETTER).max(MIN_WORD_FRAMES)
}

/// Pass 1 of the module docs: cut every word at the first pause inside its span.
fn split_at_pauses(voiced: &[bool], pitch: &mut Pitch, words: &mut [Word], frame_ticks: i64) {
    let tick = |frame: usize| Tick((frame as i64).saturating_mul(frame_ticks));
    // a span can hold several pauses; a word moved past one is measured again (every move
    // skips a pause, so this many is more than there can be)
    let moves = voiced.len() / MIN_PAUSE_FRAMES + 1;
    for i in 0..words.len() {
        for _ in 0..moves {
            let Some(w) = words.get(i) else { return };
            let (a, b) = frames_of(w, frame_ticks, voiced.len());
            let Some((ps, pe)) = first_pause(voiced, pitch, a, b) else { break };
            let voice_before = voiced.get(a..ps).map(|f| f.iter().filter(|&&v| v).count()).unwrap_or(0);
            if voice_before.saturating_mul(2) < expected_frames(&w.text) {
                // too short to be this word: the word is after the pause. The scrap is the
                // previous word's tail when that word was contiguous and no pause separates its
                // voice from the scrap; otherwise (a breath or a click after a silence) no word
                // takes it
                let start = tick(pe);
                let scrap = voiced.get(a..ps).and_then(|f| f.iter().position(|&v| v)).map(|p| a + p);
                if let (Some(scrap), Some(prev)) = (scrap, i.checked_sub(1).and_then(|p| words.get_mut(p)))
                    && prev.end >= tick(a)
                {
                    let (pa, pb) = frames_of(prev, frame_ticks, voiced.len());
                    let prev_voice = voiced.get(pa..pb.min(scrap)).and_then(|f| f.iter().rposition(|&v| v)).map(|p| pa + p);
                    if prev_voice.is_some_and(|v| scrap.saturating_sub(v) <= MIN_PAUSE_FRAMES) {
                        prev.end = tick(ps).max(prev.start);
                    }
                }
                if let Some(w) = words.get_mut(i) {
                    w.start = start.min(w.end);
                }
                continue;
            }
            let old_end = words.get(i).map(|w| w.end).unwrap_or_default();
            if let Some(w) = words.get_mut(i) {
                w.end = tick(ps).max(w.start);
            }
            if let Some(next) = words.get_mut(i + 1)
                && next.start <= old_end
            {
                next.start = tick(pe).min(next.end);
            }
            break;
        }
    }
}

/// Pass 2 of the module docs: move word bounds inward past silent frames.
fn trim_edges(voiced: &[bool], words: &mut [Word], frame_ticks: i64) {
    for w in words {
        let (a, b) = frames_of(w, frame_ticks, voiced.len());
        if b <= a + MIN_WORD_FRAMES {
            continue;
        }
        let mut s = a;
        while s + MIN_WORD_FRAMES < b && !voiced.get(s).copied().unwrap_or(true) {
            s += 1;
        }
        let mut e = b;
        while e > s + MIN_WORD_FRAMES && !voiced.get(e - 1).copied().unwrap_or(true) {
            e -= 1;
        }
        // nothing voiced at all: leave the word alone
        if voiced.get(s..e).is_none_or(|f| !f.iter().any(|&v| v)) {
            continue;
        }
        if s > a {
            w.start = Tick((s as i64).saturating_mul(frame_ticks));
        }
        if e < b {
            w.end = Tick((e as i64).saturating_mul(frame_ticks)).max(w.start);
        }
    }
}

/// Tighten word bounds against the audio (see the module docs): pauses inside a word's span end
/// it, then silence at the edges is trimmed, then breath at an edge that borders a pause. `words`
/// are in time order and non-overlapping (`Transcript::normalize`).
pub fn tighten_words(audio: &[f32], words: &mut [Word]) {
    let db = frame_db(audio);
    if db.is_empty() {
        return;
    }
    let th = threshold(&db);
    let voiced: Vec<bool> = db.iter().map(|&v| v >= th).collect();
    let frame_ticks = TICKS_PER_SAMPLE * FRAME as i64;
    let mut pitch = Pitch::new(audio, &voiced);
    split_at_pauses(&voiced, &mut pitch, words, frame_ticks);
    trim_edges(&voiced, words, frame_ticks);
    trim_unvoiced_edges(audio, &db, &voiced, &mut pitch, words, frame_ticks);
}

/// Pitch per frame, computed on first use: only frames at word edges and around short dips are
/// asked for, and words may overlap.
struct Pitch<'a> {
    audio: &'a [f32],
    loud: &'a [bool],
    cache: Vec<Option<f32>>,
}

impl<'a> Pitch<'a> {
    fn new(audio: &'a [f32], loud: &'a [bool]) -> Self {
        Pitch { audio, loud, cache: vec![None; loud.len()] }
    }

    /// Frame `f` is above the level threshold and pitched.
    fn voiced(&mut self, f: usize) -> bool {
        if !self.loud.get(f).copied().unwrap_or(false) {
            return false;
        }
        let Some(slot) = self.cache.get_mut(f) else { return false };
        let p = match *slot {
            Some(p) => p,
            None => {
                let p = periodicity(self.audio, f);
                *slot = Some(p);
                p
            }
        };
        p >= VOICED
    }

    /// Some frame in `[a, b)` is voiced (at most [`PITCH_SCAN`] frames are looked at).
    fn any(&mut self, a: usize, b: usize) -> bool {
        (a..b).take(PITCH_SCAN).any(|f| self.voiced(f))
    }
}

/// High-frequency ratio of the 10 ms frame `frame`: the energy of the first difference over the
/// energy of the signal. About 2 for white noise, above 2 for an "s", near 0 for a vowel; the
/// noise of a breath or an "h" (shaped by the open vocal tract) sits around 0.5.
fn hiss(audio: &[f32], frame: usize) -> f32 {
    let start = frame.saturating_mul(FRAME);
    let Some(x) = audio.get(start..start.saturating_add(FRAME).min(audio.len())) else { return 0.0 };
    let (mut d, mut e) = (0f32, 0f32);
    for w in x.windows(2) {
        if let [p, q] = *w {
            d += (q - p) * (q - p);
            e += q * q;
        }
    }
    if e > 1e-12 { d / e } else { 0.0 }
}

/// Pitch evidence of the 30 ms window starting at `frame`: the peak normalised autocorrelation
/// over lags from 400 Hz down to 60 Hz (1 = perfectly periodic, 0 = noise or silence).
fn periodicity(audio: &[f32], frame: usize) -> f32 {
    let start = frame.saturating_mul(FRAME);
    let Some(win) = audio.get(start..(start.saturating_add(PITCH_WINDOW)).min(audio.len())) else { return 0.0 };
    if win.len() <= MAX_LAG + MIN_LAG {
        return 0.0;
    }
    let mean = win.iter().sum::<f32>() / win.len() as f32;
    let x: Vec<f32> = win.iter().map(|v| v - mean).collect();
    let mut best = 0f32;
    let mut lag = MIN_LAG;
    while lag <= MAX_LAG && lag < x.len() {
        let (head, tail) = (&x[..x.len() - lag], &x[lag..]);
        let (mut num, mut e0, mut e1) = (0f32, 0f32, 0f32);
        for (a, b) in head.iter().zip(tail) {
            num += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let den = (e0 * e1).sqrt();
        if den > 1e-12 {
            best = best.max(num / den);
        }
        lag += 2;
    }
    best
}

/// Pass 3 of the module docs. Only words longer than [`MIN_WORD_FRAMES`] are looked at, and only
/// at an edge with at least [`PAUSE_EDGE_FRAMES`] to the neighbouring word (or no neighbour). From
/// such an edge the first (or last) voiced frame is searched for up to [`PITCH_SCAN`] frames into
/// the word; an edge with none is left unchanged. The two edges follow different rules:
///
/// - **Tail:** the word keeps [`RELEASE_FRAMES`] after its last voiced frame whatever follows, and
///   beyond that its final consonant within [`TAIL_FRAMES`] of the voice: frames that hiss (at
///   least [`HISS`]) or are within [`TAIL_DB`] of the word's voiced peak over the
///   [`PEAK_WINDOW_FRAMES`] up to its last voiced frame, through silent gaps shorter than
///   [`TAIL_GAP_FRAMES`], and darker sound of at most [`DARK_FRAMES`] that ends in silence or at
///   the word's end. Longer dark sound is a breath and ends the search. A word is never extended.
/// - **Lead:** unvoiced sound before the first voiced frame is cut only when it is longer than
///   [`ONSET_FRAMES`] and its peak is at least [`BREATH_DB`] under the word's voiced peak over the
///   [`PEAK_WINDOW_FRAMES`] from that frame. The word then starts after the last silent frame in
///   the [`SILENT_SEARCH_FRAMES`] before its voice, or [`ONSET_KEEP_FRAMES`] ahead of it when there
///   is none, but never later than [`MIN_WORD_FRAMES`] before its (possibly trimmed) end. A
///   shorter or louder lead is a consonant and stays.
fn trim_unvoiced_edges(audio: &[f32], db: &[f32], loud: &[bool], pitch: &mut Pitch, words: &mut [Word], frame_ticks: i64) {
    let tick = |frame: usize| Tick((frame as i64).saturating_mul(frame_ticks));
    let mut voiced_at = |f: usize| pitch.voiced(f);
    let level = |f: usize| db.get(f).copied().unwrap_or(f32::NEG_INFINITY);
    let n = words.len();
    for i in 0..n {
        let (prev_end, next_start) = (
            i.checked_sub(1).and_then(|p| words.get(p)).map(|w| frames_of(w, frame_ticks, loud.len()).1),
            words.get(i + 1).map(|w| frames_of(w, frame_ticks, loud.len()).0),
        );
        let Some(w) = words.get(i) else { return };
        let (a, b) = frames_of(w, frame_ticks, loud.len());
        if b <= a + MIN_WORD_FRAMES {
            continue;
        }
        let pause_after = next_start.is_none_or(|s| s >= b + PAUSE_EDGE_FRAMES);
        let pause_before = prev_end.is_none_or(|e| a >= e + PAUSE_EDGE_FRAMES);
        let mut new_end = b;
        if pause_after {
            // the last voiced frame, looking back from the end
            let last_voiced = (a..b).rev().take(PITCH_SCAN).find(|&f| voiced_at(f));
            if let Some(v) = last_voiced {
                // the word's final unvoiced consonant: frames after the voice that hiss like a
                // fricative or a burst, or are near the word's voiced peak, through silent gaps
                // shorter than TAIL_GAP_FRAMES (a stop's closure). Other sound (dark and quiet) is a
                // stop's release when it lasts no more than DARK_FRAMES before going silent or
                // reaching the word's end, and a breath when it lasts longer: the search stops there
                let peak = (v.saturating_sub(PEAK_WINDOW_FRAMES).max(a)..=v).filter(|&f| voiced_at(f)).map(level).fold(f32::NEG_INFINITY, f32::max);
                let last = b.min(v + 1 + TAIL_FRAMES);
                let mut consonant_end = v + 1;
                let (mut silent, mut dark) = (0, 0);
                for f in v + 1..last {
                    if !loud.get(f).copied().unwrap_or(false) {
                        if dark > 0 {
                            consonant_end = f;
                            dark = 0;
                        }
                        silent += 1;
                        if silent >= TAIL_GAP_FRAMES {
                            break;
                        }
                    } else if hiss(audio, f) >= HISS || level(f) >= peak - TAIL_DB {
                        consonant_end = f + 1;
                        (silent, dark) = (0, 0);
                    } else {
                        silent = 0;
                        dark += 1;
                        if dark > DARK_FRAMES {
                            break;
                        }
                    }
                }
                if dark > 0 && dark <= DARK_FRAMES && last == b {
                    consonant_end = b;
                }
                new_end = (v + 1 + RELEASE_FRAMES).max(consonant_end).min(b).max(a + MIN_WORD_FRAMES);
            }
        }
        let mut new_start = a;
        if pause_before {
            let first_voiced = (a..new_end).take(PITCH_SCAN).find(|&f| voiced_at(f));
            if let Some(v) = first_voiced
                && v > a + ONSET_FRAMES
            {
                let lead_peak = (a..v).map(level).fold(f32::NEG_INFINITY, f32::max);
                // the word's voiced peak: its loudest voiced frame in the window from its first one
                let word_peak = (v..(v + PEAK_WINDOW_FRAMES).min(new_end)).filter(|&f| voiced_at(f)).map(level).fold(f32::NEG_INFINITY, f32::max);
                if lead_peak <= word_peak - BREATH_DB {
                    // the word starts after the last silent frame before its voice; when the
                    // breath runs straight into the word, 120 ms ahead of the voice, which keeps
                    // an unvoiced first consonant (an "s", an "f")
                    let from = v.saturating_sub(SILENT_SEARCH_FRAMES).max(a);
                    let start = match (from..v).rev().find(|&f| !loud.get(f).copied().unwrap_or(true)) {
                        Some(silent) => silent + 1,
                        None => v.saturating_sub(ONSET_KEEP_FRAMES),
                    };
                    new_start = start.min(new_end.saturating_sub(MIN_WORD_FRAMES)).max(a);
                }
            }
        }
        if let Some(w) = words.get_mut(i) {
            if new_end < b {
                w.end = tick(new_end).max(w.start);
            }
            if new_start > a {
                w.start = tick(new_start).min(w.end);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seconds_tick;

    /// `seconds` of audio: a faint noise floor, with a tone over each `(from, to)` range.
    fn audio(seconds: f64, tones: &[(f64, f64)]) -> Vec<f32> {
        let n = (seconds * SAMPLE_RATE as f64) as usize;
        let mut a: Vec<f32> = (0..n).map(|i| if i % 2 == 0 { 0.0001 } else { 0.0 }).collect();
        for &(from, to) in tones {
            for i in (from * SAMPLE_RATE as f64) as usize..((to * SAMPLE_RATE as f64) as usize).min(n) {
                a[i] = 0.3 * (i as f32 * 0.2).sin();
            }
        }
        a
    }

    fn word(text: &str, from: f64, to: f64) -> Word {
        Word::new(text, seconds_tick(from), seconds_tick(to))
    }

    fn bounds(w: &[Word]) -> Vec<(f64, f64)> {
        let s = |t: Tick| (t.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64 * 100.0).round() / 100.0;
        w.iter().map(|w| (s(w.start), s(w.end))).collect()
    }

    #[test]
    fn silence_is_trimmed_from_words() {
        // 0.0–0.5 silence, 0.5–1.0 tone, 1.0–2.0 silence, 2.0–2.5 tone
        let a = audio(2.5, &[(0.5, 1.0), (2.0, 2.5)]);
        let mut w = vec![word("a", 0.0, 2.0), word("b", 2.0, 2.5)];
        tighten_words(&a, &mut w);
        assert_eq!(w[0].start, seconds_tick(0.5));
        assert_eq!(w[0].end, seconds_tick(1.0));
        assert_eq!((w[1].start, w[1].end), (seconds_tick(2.0), seconds_tick(2.5)));
    }

    #[test]
    fn a_pause_inside_a_word_ends_it_and_the_next_word_starts_after_the_pause() {
        // "hello" sounds 0.0–0.5, a 0.5 s pause, "world" sounds 1.0–1.5; the alignment put the
        // start of "world" 0.5 s late, so "hello" spans the pause and half of "world"
        let a = audio(2.0, &[(0.0, 0.5), (1.0, 1.5)]);
        let mut w = vec![word("hello", 0.0, 1.25), word("world", 1.25, 1.5)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.5), (1.0, 1.5)]);
    }

    #[test]
    fn a_scrap_before_the_pause_goes_to_the_previous_word() {
        // "one" sounds 0.0–0.54 (its last 40 ms assigned to "cute"), a pause, "cute" sounds
        // 0.9–1.3: 40 ms cannot be "cute", so it starts after the pause and "one" takes the scrap
        let a = audio(1.5, &[(0.0, 0.54), (0.9, 1.3)]);
        let mut w = vec![word("one", 0.0, 0.5), word("cute", 0.5, 1.3)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.54), (0.9, 1.3)]);
    }

    #[test]
    fn a_click_after_a_long_silence_is_nobody_s_tail() {
        // "there?" sounds 0.0–0.4, 1.6 s of silence with a 30 ms click at 2.0, "Keep" sounds
        // 2.5–2.8; the alignment ran "there?" up to the click and "Keep" from it: the click is too
        // short to be "Keep", but it is not the tail of "there?" either, so "there?" must not
        // be stretched over the silence to take it
        let a = audio(3.0, &[(0.0, 0.4), (2.0, 2.03), (2.5, 2.8)]);
        let mut w = vec![word("there?", 0.0, 2.0), word("Keep", 2.0, 2.8)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.4), (2.5, 2.8)]);
    }

    #[test]
    fn pauses_cascade_through_late_words() {
        // three words, each 0.3 s of sound with 0.3 s pauses between them; every start but the
        // first is late by a whole pause plus a word
        let a = audio(2.0, &[(0.0, 0.3), (0.6, 0.9), (1.2, 1.5)]);
        let mut w = vec![word("bi", 0.0, 0.9), word("or", 0.9, 1.5), word("something", 1.5, 1.6)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.3), (0.6, 0.9), (1.2, 1.5)]);
    }

    #[test]
    fn a_gap_already_between_words_is_kept() {
        // "x" spans a pause and the first half of the sound 0.6–0.9, but "y" was not contiguous:
        // "x" ends at the pause and "y" is left where it was
        let a = audio(1.5, &[(0.0, 0.3), (0.6, 0.9)]);
        let mut w = vec![word("x", 0.0, 0.75), word("y", 0.8, 0.9)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.3), (0.8, 0.9)]);
    }

    #[test]
    fn short_breaks_inside_a_word_are_not_pauses() {
        // a 100 ms dip (a stop consonant's closure) inside "paper" stays inside it
        let a = audio(1.0, &[(0.0, 0.3), (0.4, 0.8)]);
        let mut w = vec![word("paper", 0.0, 0.8), word("cut", 0.8, 1.0)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.8), (0.8, 1.0)]);
    }

    #[test]
    fn a_120_ms_dip_between_voiced_sounds_ends_the_word_and_a_110_ms_dip_does_not() {
        // "yes" sounds 0.0–0.4 and "so" from the end of the dip to 0.9; the alignment ran "yes"
        // to 0.7. A dip of exactly MIN_PAUSE_FRAMES (120 ms) is a pause: "yes" ends at it and "so"
        // starts after it. One frame less is not, and the words stay as aligned.
        let a = audio(1.0, &[(0.0, 0.4), (0.52, 0.9)]);
        let mut w = vec![word("yes", 0.0, 0.7), word("so", 0.7, 0.9)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.4), (0.52, 0.9)]);

        let a = audio(1.0, &[(0.0, 0.4), (0.51, 0.9)]);
        let mut w = vec![word("yes", 0.0, 0.7), word("so", 0.7, 0.9)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.7), (0.7, 0.9)]);
    }

    #[test]
    fn a_pause_followed_by_one_frame_of_voice_is_still_a_pause() {
        // "yeah." sounds 0.0–0.4, a 1.0 s pause, then the alignment ends it on the first 10 ms of
        // the next word's sound
        let a = audio(2.0, &[(0.0, 0.4), (1.4, 1.8)]);
        let mut w = vec![word("yeah.", 0.0, 1.41), word("so", 1.41, 1.8)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.4), (1.4, 1.8)]);
    }

    /// Unvoiced sound (uniform white noise) with an RMS of `db` dBFS over `(from, to)`, added to
    /// `a`. The tone in `audio` has an RMS of about −13.5 dBFS.
    fn add_noise(a: &mut [f32], from: f64, to: f64, db: f32) {
        // uniform noise of width `w` has an RMS of `w / sqrt(12)`
        let amp = 10f32.powf(db / 20.0) * 12f32.sqrt();
        let mut rng = 12345u32;
        for v in a.iter_mut().take((to * SAMPLE_RATE as f64) as usize).skip((from * SAMPLE_RATE as f64) as usize) {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v += ((rng >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * amp;
        }
    }

    /// Breath noise with an RMS of `db` dBFS over `(from, to)`, added to `a`: white noise through a
    /// one-pole low-pass (`y = 0.75 y' + x`), which puts its hiss (see [`hiss`]) near 0.5, where
    /// an "h" or a breath sits; white noise (2) is as bright as an "f".
    fn add_breath(a: &mut [f32], from: f64, to: f64, db: f32) {
        const R: f32 = 0.75;
        let amp = 10f32.powf(db / 20.0) * 12f32.sqrt() * (1.0 - R * R).sqrt();
        let (mut rng, mut y) = (54321u32, 0f32);
        for v in a.iter_mut().take((to * SAMPLE_RATE as f64) as usize).skip((from * SAMPLE_RATE as f64) as usize) {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            y = R * y + ((rng >> 8) as f32 / (1u32 << 24) as f32 - 0.5);
            *v += y * amp;
        }
    }

    #[test]
    fn the_test_breath_and_the_test_hiss_sit_on_either_side_of_the_hiss_line() {
        let mut a = vec![0f32; SAMPLE_RATE as usize];
        add_breath(&mut a, 0.0, 0.5, -40.0);
        add_noise(&mut a, 0.5, 1.0, -40.0);
        let (breath, fricative) = (hiss(&a, 20), hiss(&a, 70));
        assert!((0.3..0.7).contains(&breath), "breath hiss {breath}");
        assert!(fricative > 1.5, "fricative hiss {fricative}");
        let db = frame_db(&a);
        assert!((db[20] + 40.0).abs() < 2.0 && (db[70] + 40.0).abs() < 2.0, "{} {}", db[20], db[70]);
    }

    #[test]
    fn a_breath_after_the_last_word_is_not_the_word() {
        // "yeah." sounds 0.0–0.5, then a 0.4 s breath (noise about 25 dB under it), then silence
        let mut a = audio(1.5, &[(0.0, 0.5)]);
        add_breath(&mut a, 0.5, 0.9, -40.0);
        let mut w = vec![word("yeah.", 0.0, 0.9)];
        tighten_words(&a, &mut w);
        // the word keeps 80 ms of release after its last voiced frame
        assert_eq!(bounds(&w), [(0.0, 0.58)]);
    }

    #[test]
    fn a_long_breath_after_the_last_word_is_not_the_word() {
        // "yeah." sounds 0.0–0.5, then a 1.2 s sigh above the level threshold: longer than the old
        // one-second scan from the end, so the voice has to be found through it
        let mut a = audio(2.0, &[(0.0, 0.5)]);
        add_breath(&mut a, 0.5, 1.7, -40.0);
        let mut w = vec![word("yeah.", 0.0, 1.7)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.58)]);
    }

    #[test]
    fn a_final_s_after_the_voice_stays() {
        // "this" sounds 0.0–0.5, then a 180 ms "s" (bright noise 16 dB under the vowel): longer than
        // the 80 ms every word keeps, and all of it is the word
        let mut a = audio(1.2, &[(0.0, 0.5)]);
        add_noise(&mut a, 0.5, 0.68, -30.0);
        let mut w = vec![word("this", 0.0, 0.75)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.68)]);
    }

    #[test]
    fn a_quiet_final_f_after_the_voice_stays() {
        // "off" sounds 0.0–0.5, then a 150 ms "f" as quiet as a breath (26 dB under the vowel) but
        // as bright as white noise
        let mut a = audio(1.2, &[(0.0, 0.5)]);
        add_noise(&mut a, 0.5, 0.65, -40.0);
        let mut w = vec![word("off", 0.0, 0.8)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.65)]);
    }

    #[test]
    fn a_breath_after_a_final_s_is_not_the_word() {
        // "yes" sounds 0.0–0.4, its "s" 0.4–0.55, then a 0.6 s breath straight after it
        let mut a = audio(1.5, &[(0.0, 0.4)]);
        add_noise(&mut a, 0.4, 0.55, -30.0);
        add_breath(&mut a, 0.55, 1.15, -40.0);
        let mut w = vec![word("yes", 0.0, 1.15)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.55)]);
    }

    #[test]
    fn a_hiss_that_runs_on_is_cut_300_ms_after_the_voice() {
        // "yes" sounds 0.0–0.5, then 0.7 s of bright noise: no final consonant is that long
        let mut a = audio(1.5, &[(0.0, 0.5)]);
        add_noise(&mut a, 0.5, 1.2, -30.0);
        let mut w = vec![word("yes", 0.0, 1.2)];
        tighten_words(&a, &mut w);
        let (start, end) = bounds(&w)[0];
        assert_eq!(start, 0.0);
        assert!((0.77..=0.80).contains(&end), "end {end} should be about 300 ms after the voice");
    }

    #[test]
    fn a_stop_s_closure_before_its_release_is_not_a_pause() {
        // "mark" sounds 0.0–0.4, a 150 ms closure, then a 60 ms release of dark noise 25 dB under
        // the vowel: the closure is longer than MIN_PAUSE_FRAMES, but no pitch follows it, so the
        // release is the word's
        let mut a = audio(1.2, &[(0.0, 0.4)]);
        add_breath(&mut a, 0.55, 0.61, -38.0);
        let mut w = vec![word("mark", 0.0, 0.61)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.61)]);
    }

    #[test]
    fn a_breath_and_a_short_dip_before_the_first_word_are_not_the_word() {
        // a 0.3 s breath, a 150 ms dip, then "don't" sounds 0.45–0.9: the dip is no pause, as no
        // pitch comes before it, so the word is not put on the breath; the lead rule then starts
        // it in the dip
        let mut a = audio(1.2, &[(0.45, 0.9)]);
        add_breath(&mut a, 0.0, 0.3, -40.0);
        let mut w = vec![word("don't", 0.0, 0.9)];
        tighten_words(&a, &mut w);
        let (start, end) = bounds(&w)[0];
        assert!((0.30..=0.45).contains(&start), "start {start} should sit in the dip before the voice");
        assert_eq!(end, 0.9);
    }

    #[test]
    fn a_breath_before_the_first_word_is_not_the_word() {
        // a 0.3 s breath (noise about 30 dB under the voice), a 40 ms dip, then "so" sounds 0.34–0.8
        let mut a = audio(1.2, &[(0.34, 0.8)]);
        add_noise(&mut a, 0.0, 0.3, -45.0);
        let mut w = vec![word("so", 0.0, 0.8)];
        tighten_words(&a, &mut w);
        assert!((0.28..=0.34).contains(&bounds(&w)[0].0), "start {:?} should sit in the dip before the voice", bounds(&w));
        assert_eq!(bounds(&w)[0].1, 0.8);
    }

    #[test]
    fn a_long_breath_before_the_first_word_is_not_the_word() {
        // a 1.2 s breath, a 40 ms dip, then "so" sounds 1.24–1.7
        let mut a = audio(2.0, &[(1.24, 1.7)]);
        add_noise(&mut a, 0.0, 1.2, -45.0);
        let mut w = vec![word("so", 0.0, 1.7)];
        tighten_words(&a, &mut w);
        assert!((1.18..=1.24).contains(&bounds(&w)[0].0), "start {:?} should sit in the dip before the voice", bounds(&w));
        assert_eq!(bounds(&w)[0].1, 1.7);
    }

    #[test]
    fn a_breath_running_into_the_word_leaves_room_for_a_first_consonant() {
        // a 0.3 s breath (noise about 30 dB under the voice) straight into "fun" sounding 0.3–0.8
        let mut a = audio(1.2, &[(0.3, 0.8)]);
        add_noise(&mut a, 0.0, 0.3, -45.0);
        let mut w = vec![word("fun", 0.0, 0.8)];
        tighten_words(&a, &mut w);
        // 120 ms ahead of the first voiced frame (the 30 ms pitch window reaches the voice a frame or
        // two before it starts)
        let (start, end) = bounds(&w)[0];
        assert!((0.14..=0.20).contains(&start), "start {start} should sit about 120 ms before the voice");
        assert_eq!(end, 0.8);
    }

    #[test]
    fn a_consonant_release_and_a_loud_onset_stay() {
        // 60 ms of unvoiced release (16 dB under the vowel) and a 120 ms unvoiced onset (an "s") at
        // the word's own level: both inside the word. The onset is shorter than ONSET_FRAMES, so its
        // level is not what keeps it; `a_long_unvoiced_lead_at_the_word_level_stays` covers that.
        let mut a = audio(1.2, &[(0.12, 0.6)]);
        add_noise(&mut a, 0.0, 0.12, -14.0);
        add_noise(&mut a, 0.6, 0.66, -30.0);
        let mut w = vec![word("stops", 0.0, 0.66)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.66)]);
    }

    #[test]
    fn a_long_unvoiced_lead_at_the_word_level_stays() {
        // a 0.3 s unvoiced lead as loud as the word (a drawn-out "sh", not a breath) straight into
        // the voice of "shore" sounding 0.3–0.8: longer than ONSET_FRAMES, but not quiet, so it stays
        let mut a = audio(1.2, &[(0.3, 0.8)]);
        add_noise(&mut a, 0.0, 0.3, -14.0);
        let mut w = vec![word("shore", 0.0, 0.8)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.8)]);
    }

    #[test]
    fn the_onset_gate_measures_the_word_by_its_voiced_peak() {
        // a 0.3 s unvoiced lead 5 dB under the vowel (a consonant, not a breath), then "church"
        // sounding 0.3–0.8 with a 100 ms unvoiced burst inside it that is louder than the vowel: the
        // burst is not the word's voiced peak, so the lead stays
        let mut a = audio(1.2, &[(0.3, 0.8)]);
        add_noise(&mut a, 0.0, 0.3, -18.5);
        for v in &mut a[(0.4 * SAMPLE_RATE as f64) as usize..(0.5 * SAMPLE_RATE as f64) as usize] {
            *v = 0.0;
        }
        add_noise(&mut a, 0.4, 0.5, -5.0);
        let mut w = vec![word("church", 0.0, 0.8)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.8)]);
    }

    #[test]
    fn words_in_running_speech_are_left_to_the_pause_rules() {
        // two contiguous words with a noisy tail inside the second: no pause borders the first
        // word's end, so pass 3 does not touch it
        let mut a = audio(1.5, &[(0.0, 0.5), (0.52, 1.0)]);
        add_noise(&mut a, 0.5, 0.52, -30.0);
        let mut w = vec![word("one", 0.0, 0.5), word("two", 0.5, 1.0)];
        tighten_words(&a, &mut w);
        assert_eq!(bounds(&w), [(0.0, 0.5), (0.5, 1.0)]);
    }

    #[test]
    fn hostile_words_never_panic() {
        let a = audio(1.0, &[(0.0, 0.3), (0.6, 0.9)]);
        let mut w = vec![
            Word::new("", Tick(i64::MIN), Tick(i64::MIN)),
            word("past", 5.0, 9.0),
            Word::new("x", Tick(i64::MAX - 1), Tick(i64::MAX)),
            word("zero", 0.2, 0.2),
            word("wide", 0.0, 1.0),
        ];
        tighten_words(&a, &mut w);
        tighten_words(&[], &mut w);
        tighten_words(&[0.0; 16], &mut w);
        assert!(w.iter().all(|w| w.end >= w.start));
    }
}
