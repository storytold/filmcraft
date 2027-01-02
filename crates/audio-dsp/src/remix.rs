//! Music remix: retime a piece of music to a target duration by cutting it at musically similar
//! beat boundaries (Clip ▸ Remix).
//!
//! ```text
//! mono mix ─► STFT (≈46 ms Hann, ¼ hop) ─► log-magnitude spectral flux = onset envelope
//!          ─► tempo: autocorrelation of the envelope, 50–200 BPM, log-Gaussian prior at 120 BPM
//!          ─► beats: dynamic programming (onset strength + penalty on beat-to-beat deviation
//!             from the period, squared log ratio), backtracked from the strongest end
//!          ─► per beat: 12-bin chroma and 12 mel cepstra (26 mel bands, DCT-II, c0 dropped)
//!          ─► beat self-similarity S(i, j) = 0.6 · cos(chroma) + 0.4 · (1 + cos(z-scored cepstra)) / 2
//! plan:  output = piece₀ ⧺ piece₁ ⧺ … ⧺ piece_k; each joint leaves the source at a beat boundary
//!        b_i and continues at another beat boundary b_j, chosen where the context of the jump
//!        (the beats before and after) is most similar: J(i, j) = mean of S along the diagonals
//!        through (i, j) over `CONTEXT` beats on both sides.
//! render: pieces concatenated with an equal-power crossfade centred on every joint.
//! ```
//!
//! **Parameters** (Premiere's Remix "Segments" and "Variations" sliders; our own semantics):
//!
//! | parameter | range | default | meaning |
//! |---|---|---|---|
//! | segments | 0 … 100 | 50 | number of joints: 0–33 → 1, 34–67 → 2, 68–100 → 3 (more when a long extension needs them) |
//! | variations | 0 … 100 | 50 | how far from the evenly spaced positions a joint may move to find a better match: ±(1 + 7·v/100) beats |
//!
//! The first piece starts at the beginning of the source and the last ends at its end (intro and
//! outro are kept). Joints jump an even number of beats when they can: slow music is often read at
//! double tempo, and an odd jump would cut it half a beat off. Music that counts in three, or is
//! too slow to be read at double tempo, may jump any number. Other music stays whole when the target
//! is at most a beat from its own length. The plan length is always within one beat of the target.
//! Everything is deterministic: the same audio, target and parameters give the same plan.
//!
//! Positions are in samples of the analysed signal (`i64`).

use crate::fft::Fft;

/// Beats of context on each side of a joint that the similarity looks at.
pub const CONTEXT: usize = 4;
/// Longest distance, in beats, looked at to tell whether the music counts in three.
const LONGEST_REPEAT_LAG: i64 = 10;
/// Tempo of the slowest music, just under the 40 BPM of the slowest songs.
const SLOWEST_BPM: f64 = 38.0;
/// Least `repeat_strength` of music in three.
const MIN_THREE_STRENGTH: f32 = 0.01;
/// Shortest piece, in beats (no stutter edits).
pub const MIN_PIECE_BEATS: usize = 4;
/// Crossfade at each joint (seconds).
pub const XFADE_S: f64 = 0.02;
/// Long enough for a complete music cue while bounding the audio decoded and analysed by Remix.
pub const MAX_ANALYSIS_SECONDS: u64 = 10 * 60;
/// A dense similarity matrix is useful for planning, but must remain a bounded allocation.
const MAX_SIMILARITY_CELLS: usize = 4_000_000;
/// Remix analysis supports ordinary production and high-resolution audio rates, not arbitrary
/// integers supplied through a public library API.
pub const MAX_ANALYSIS_SAMPLE_RATE: u32 = 384_000;
/// Most pieces a plan may have. A planned remix has a handful of joints (a few hundred for a very
/// long extension); a stored plan with more is damaged or hostile.
pub const MAX_PIECES: usize = 65_536;
/// The longest a project may run, in seconds, rounded up: `Tick::MAX` (`i64::MAX / 4` ticks at 254 016 000 000
/// ticks/s) is 9.08 million seconds. (This crate has no dependencies, so the figure is repeated here.)
const MAX_PROJECT_SECONDS: i64 = 9_100_000;
/// Most output samples a plan may describe: the longest project at the highest rate remix supports, so no
/// valid plan reaches it. A render reads at most two pieces per output sample it produces, so the work of
/// rendering a playable plan is bounded by its output samples, whatever the piece count.
pub const MAX_OUTPUT_SAMPLES: i64 = MAX_ANALYSIS_SAMPLE_RATE as i64 * MAX_PROJECT_SECONDS;

/// One piece of the output: `len` samples read from the source at `src`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub src: i64,
    pub len: i64,
}

/// A remix: pieces played one after the other, crossfaded over `xfade` samples at the joints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub pieces: Vec<Piece>,
    pub xfade: i64,
}

impl Plan {
    /// The plan that plays the source unchanged.
    pub fn identity(len: i64, xfade: i64) -> Plan {
        Plan { pieces: vec![Piece { src: 0, len }], xfade }
    }
    /// Output length (samples).
    pub fn len(&self) -> i64 {
        self.pieces.iter().map(|p| p.len).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Output position of each joint (the start of every piece after the first).
    pub fn joints(&self) -> Vec<i64> {
        let mut out = Vec::new();
        let mut d = 0;
        for p in &self.pieces[..self.pieces.len().saturating_sub(1)] {
            d += p.len;
            out.push(d);
        }
        out
    }
    /// The source positions each joint cuts at: (end of the outgoing piece, start of the incoming one).
    pub fn cuts(&self) -> Vec<(i64, i64)> {
        self.pieces.windows(2).map(|w| (w[0].src + w[0].len, w[1].src)).collect()
    }
    /// Whether playback can follow this plan with bounded work: at most [`MAX_PIECES`] pieces and [`MAX_OUTPUT_SAMPLES`] output samples, a
    /// non-negative crossfade, non-negative lengths, and, when there are joints, every piece at
    /// least as long as the crossfade and non-empty. Then no more than two pieces contribute to any
    /// output sample, and every position [`render`] computes fits in `i64`.
    pub fn is_playable(&self) -> bool {
        self.is_playable_within(MAX_OUTPUT_SAMPLES)
    }
    /// [`Self::is_playable`] with the output limit in the plan's own units: a plan stored in ticks
    /// (see `filmcraft-render`'s `Remix`) passes the project's longest duration in ticks instead.
    pub fn is_playable_within(&self, max_output: i64) -> bool {
        if self.pieces.is_empty() || self.pieces.len() > MAX_PIECES || self.xfade < 0 {
            return false;
        }
        let joined = self.pieces.len() > 1;
        let x = self.xfade;
        let mut total = 0i64;
        for p in &self.pieces {
            if p.len < 0 || (joined && (p.len == 0 || p.len < x)) {
                return false;
            }
            // render reads from `src − xfade/2` to `src + len + xfade/2`
            if p.src.checked_sub(x).is_none() || p.src.checked_add(p.len).and_then(|e| e.checked_add(x)).is_none() {
                return false;
            }
            match total.checked_add(p.len) {
                Some(t) if t <= max_output => total = t,
                _ => return false,
            }
        }
        total.checked_add(x).is_some()
    }
}

/// Remix sliders (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub segments: f64,
    pub variations: f64,
}

impl Default for Params {
    fn default() -> Self {
        Params { segments: 50.0, variations: 50.0 }
    }
}

/// What the planner needs to know about the music.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    pub sample_rate: u32,
    /// Source length (samples).
    pub len: i64,
    /// Beat positions (samples), increasing.
    pub beats: Vec<i64>,
    /// Beat period (samples).
    pub period: f64,
    /// Tempo (beats per minute).
    pub bpm: f64,
    /// Beat self-similarity, `beats.len()²`, row-major; beat `i` is `[beats[i], beats[i + 1])`
    /// (the last runs to the end).
    pub sim: Vec<f32>,
}

impl Analysis {
    pub fn sim(&self, i: usize, j: usize) -> f32 {
        let m = self.beats.len();
        self.sim[i * m + j]
    }

    /// How well a jump from beat boundary `i` (the source is left there) to beat boundary `j`
    /// (playback continues there) fits: mean similarity of the beats after `i` and after `j`, and
    /// of the beats before them, over [`CONTEXT`] beats. 0 … 1.
    pub fn jump_score(&self, i: usize, j: usize) -> f32 {
        let m = self.beats.len();
        let (mut s, mut n) = (0f32, 0f32);
        for k in 0..CONTEXT {
            if i + k < m && j + k < m {
                s += self.sim(i + k, j + k);
                n += 1.0;
            }
            if i > k && j > k {
                s += self.sim(i - 1 - k, j - 1 - k);
                n += 1.0;
            }
        }
        if n > 0.0 { s / n } else { 0.0 }
    }

    /// Mean similarity of beats whose `numbers` are `lag` apart, if there are any.
    fn lag_similarity(&self, numbers: &[i64], lag: i64) -> Option<f32> {
        let partner = |number: &i64| numbers.binary_search(&number.saturating_add(lag)).ok();
        let pairs = numbers.iter().enumerate().filter_map(|(i, number)| partner(number).map(|j| self.sim(i, j)));
        let (sum, count) = pairs.fold((0.0, 0usize), |(sum, count), sim| (sum + sim, count + 1));
        (count > 0).then_some(sum / count as f32)
    }

    /// How much more alike beats are a multiple of `count` apart than one beat more or less.
    fn repeat_strength(&self, count: usize) -> f32 {
        let numbers = self.beat_numbers();
        let similarity = |lag| self.lag_similarity(&numbers, lag);
        let peak = |lag: i64| Some(similarity(lag)? - (similarity(lag - 1)? + similarity(lag + 1)?) / 2.0);
        let peaks: Vec<f32> = (count as i64..=LONGEST_REPEAT_LAG).step_by(count).filter_map(peak).collect();
        peaks.iter().sum::<f32>() / peaks.len().max(1) as f32
    }

    /// Whether the music counts its beats in three (3/4), where a jump of three beats fits.
    fn counts_in_three(&self) -> bool {
        let three = self.repeat_strength(3);
        three > MIN_THREE_STRENGTH && three > self.repeat_strength(2)
    }

    /// Whether the music may be half as fast as the beats found, which then lie between its own beats too.
    fn may_be_double_tempo(&self) -> bool {
        self.bpm >= 2.0 * SLOWEST_BPM
    }

    /// The number of each beat, counting the ones the tracker missed. Counted from beat to beat, so
    /// a small error of the period doesn't add up.
    fn beat_numbers(&self) -> Vec<i64> {
        let steps = self.beats.windows(2).map(|w| ((w[1] - w[0]) as f64 / self.period).round() as i64);
        std::iter::once(0)
            .chain(steps.scan(0i64, |n, step| {
                *n = n.saturating_add(step);
                Some(*n)
            }))
            .collect()
    }
}

/// Why music cannot be remixed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemixError {
    /// The source sample rate is zero or above the supported analysis limit.
    InvalidSampleRate,
    /// The source would exceed the bounded Remix analysis duration.
    TooLong,
    /// The detected beat grid would need too much similarity storage or work.
    TooComplex,
    /// Not enough rhythmic content to find a beat (silence, noise, speech).
    NoBeat,
    /// The source has fewer beats than a remix needs.
    TooShort,
    /// The target is shorter than the intro and outro the remix keeps.
    TargetTooShort,
}

impl std::fmt::Display for RemixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RemixError::InvalidSampleRate => "the audio sample rate is not supported for remix analysis",
            RemixError::TooLong => "the music is too long to remix",
            RemixError::TooComplex => "the music has too many beats to remix",
            RemixError::NoBeat => "no beat found in the audio",
            RemixError::TooShort => "the music is too short to remix",
            RemixError::TargetTooShort => "the target duration is too short for this music",
        })
    }
}

impl std::error::Error for RemixError {}

// ------------------------------------------------------------------------------------- analysis

fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos() as f32).collect()
}

/// Magnitude spectra of `x` with frame `n` and `hop` (frames start at `t·hop`).
fn stft_mag(x: &[f32], n: usize, hop: usize) -> Vec<Vec<f32>> {
    let fft = Fft::new(n);
    let w = hann(n);
    let frames = if x.len() >= n { (x.len() - n) / hop + 1 } else { 1 };
    let mut re = vec![0f32; n];
    let mut im = vec![0f32; n];
    let mut out = Vec::with_capacity(frames);
    for t in 0..frames {
        let s = t * hop;
        for i in 0..n {
            re[i] = x.get(s + i).copied().unwrap_or(0.0) * w[i];
            im[i] = 0.0;
        }
        fft.forward(&mut re, &mut im);
        out.push((0..n / 2 + 1).map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt()).collect());
    }
    out
}

/// STFT frame for the onset envelope: the power of two nearest to 46 ms (1024 at 22.05 kHz, 2048
/// at 44.1/48 kHz).
fn onset_frame(sr: u32) -> usize {
    // `onset_envelope` is public on its own, so it must remain bounded even outside `analyze`.
    let n = (sr.min(MAX_ANALYSIS_SAMPLE_RATE) as f64 * 0.046).max(256.0);
    1usize << n.log2().round() as u32
}

/// Below this normalised autocorrelation at the beat period there is no usable pulse.
const MIN_PULSE: f64 = 0.1;

/// Onset strength per hop: half-wave rectified log-magnitude spectral flux, normalised to unit
/// standard deviation. Returns (envelope, frame size, hop).
pub fn onset_envelope(x: &[f32], sr: u32) -> (Vec<f32>, usize, usize) {
    let n = onset_frame(sr);
    let hop = n / 4;
    let mags = stft_mag(x, n, hop);
    let mut env = vec![0f32; mags.len()];
    let lg: Vec<Vec<f32>> = mags.iter().map(|m| m.iter().map(|v| (1.0 + 1000.0 * v).ln()).collect()).collect();
    for t in 1..lg.len() {
        env[t] = lg[t].iter().zip(&lg[t - 1]).map(|(a, b)| (a - b).max(0.0)).sum();
    }
    let mean = env.iter().sum::<f32>() / env.len().max(1) as f32;
    let sd = (env.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / env.len().max(1) as f32).sqrt();
    if sd > 0.0 {
        env.iter_mut().for_each(|v| *v /= sd);
    }
    (env, n, hop)
}

/// Beat period in envelope frames from the autocorrelation (50–200 BPM, prior centred at 120 BPM).
fn tempo(env: &[f32], frame_rate: f64) -> Option<f64> {
    let mean = env.iter().sum::<f32>() / env.len().max(1) as f32;
    let e: Vec<f32> = env.iter().map(|v| v - mean).collect();
    let lo = (frame_rate * 60.0 / 200.0).floor().max(2.0) as usize;
    let hi = ((frame_rate * 60.0 / 50.0).ceil() as usize).min(e.len() / 2);
    if hi <= lo + 2 {
        return None;
    }
    let ac = |lag: usize| -> f64 { e.iter().zip(&e[lag..]).map(|(a, b)| (*a as f64) * (*b as f64)).sum::<f64>() / (e.len() - lag) as f64 };
    let raw: Vec<f64> = (lo - 1..=hi + 1).map(ac).collect();
    let weighted = |k: usize| {
        let lag = (lo - 1 + k) as f64;
        let bpm = 60.0 * frame_rate / lag;
        raw[k] * (-0.5 * ((bpm / 120.0).log2() / 1.0).powi(2)).exp()
    };
    let (mut best, mut bk) = (f64::MIN, 0usize);
    for k in 1..raw.len() - 1 {
        let w = weighted(k);
        if w > best {
            best = w;
            bk = k;
        }
    }
    if best <= 0.0 || raw[bk] <= MIN_PULSE * ac(0) {
        return None;
    }
    // parabolic refinement on the raw autocorrelation
    let (a, b, c) = (raw[bk - 1], raw[bk], raw[bk + 1]);
    let den = a - 2.0 * b + c;
    let d = if den < 0.0 { (0.5 * (a - c) / den).clamp(-0.5, 0.5) } else { 0.0 };
    Some((lo - 1 + bk) as f64 + d)
}

/// Dynamic-programming beat tracker: frame indices of beats.
fn track_beats(env: &[f32], period: f64) -> Vec<usize> {
    let n = env.len();
    let mut score = vec![0f64; n];
    let mut back = vec![usize::MAX; n];
    let tight = 100.0;
    let lo = (period * 0.5).round().max(1.0) as usize;
    let hi = (period * 2.0).round() as usize;
    for t in 0..n {
        let mut best = 0.0f64;
        let mut arg = usize::MAX;
        if t >= lo {
            for prev in t.saturating_sub(hi)..=t - lo {
                let r = ((t - prev) as f64 / period).ln();
                let v = score[prev] - tight * r * r;
                if arg == usize::MAX || v > best {
                    best = v;
                    arg = prev;
                }
            }
        }
        score[t] = env[t] as f64 + if arg == usize::MAX { 0.0 } else { best.max(0.0) };
        back[t] = if arg != usize::MAX && best > 0.0 { arg } else { usize::MAX };
    }
    // strongest end within the last period
    let tail = n.saturating_sub(period.ceil() as usize + 1);
    let mut t = (tail..n).max_by(|&a, &b| score[a].total_cmp(&score[b]).then(b.cmp(&a))).unwrap_or(0);
    let mut beats = vec![t];
    while back[t] != usize::MAX {
        t = back[t];
        beats.push(t);
    }
    beats.reverse();
    beats
}

fn hz_to_mel(f: f64) -> f64 {
    2595.0 * (1.0 + f / 700.0).log10()
}

fn mel_to_hz(m: f64) -> f64 {
    700.0 * (10f64.powf(m / 2595.0) - 1.0)
}

/// Mel bands of the cepstra.
const BANDS: usize = 26;

/// Triangular mel filterbank (26 bands, 30 Hz … min(8 kHz, Nyquist)) for an `n`-point STFT: per
/// band, the bins it covers with their weights, in increasing bin order. Every other bin has
/// weight 0 in that band.
fn mel_weights(sr: u32, n: usize) -> Vec<Vec<(usize, f64)>> {
    let hz = |k: usize| k as f64 * sr as f64 / n as f64;
    let fmax = (sr as f64 / 2.0).min(8000.0);
    let (m0, m1) = (hz_to_mel(30.0), hz_to_mel(fmax));
    let edges: Vec<f64> = (0..BANDS + 2).map(|i| mel_to_hz(m0 + (m1 - m0) * i as f64 / (BANDS + 1) as f64)).collect();
    (0..BANDS)
        .map(|b| {
            let (l, cn, r) = (edges[b], edges[b + 1], edges[b + 2]);
            (0..n / 2 + 1)
                .filter_map(|k| {
                    let f = hz(k);
                    if f > l && f < cn {
                        Some((k, (f - l) / (cn - l)))
                    } else if f >= cn && f < r {
                        Some((k, (r - f) / (r - cn)))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .collect()
}

/// Mel band energies of one magnitude spectrum.
fn mel_bands(mel: &[Vec<(usize, f64)>], mag: &[f32]) -> [f64; BANDS] {
    let mut band = [0f64; BANDS];
    for (e, weights) in band.iter_mut().zip(mel) {
        for &(k, w) in weights {
            let v = mag[k];
            *e += w * (v as f64) * (v as f64);
        }
    }
    band
}

/// Per-beat chroma (12) and cepstra (12) from a 4× larger STFT.
fn beat_features(x: &[f32], sr: u32, beats: &[i64]) -> (Vec<[f32; 12]>, Vec<[f32; 12]>) {
    let n = (onset_frame(sr) * 2).max(1024);
    let hop = n / 2;
    let mags = stft_mag(x, n, hop);
    let bins = n / 2 + 1;
    let hz = |k: usize| k as f64 * sr as f64 / n as f64;
    // chroma map
    let pc: Vec<Option<usize>> = (0..bins)
        .map(|k| {
            let f = hz(k);
            (55.0..=5000.0).contains(&f).then(|| (((12.0 * (f / 440.0).log2()).round() as i64 + 9).rem_euclid(12)) as usize)
        })
        .collect();
    let mel = mel_weights(sr, n);
    let mut frame_chroma = Vec::with_capacity(mags.len());
    let mut frame_cep = Vec::with_capacity(mags.len());
    for m in &mags {
        let mut c = [0f32; 12];
        for (k, v) in m.iter().enumerate() {
            if let Some(p) = pc[k] {
                c[p] += v * v;
            }
        }
        frame_chroma.push(c);
        let band = mel_bands(&mel, m);
        let lb: Vec<f64> = band.iter().map(|e| (e + 1e-10).ln()).collect();
        let mut cep = [0f32; 12];
        for (q, c) in cep.iter_mut().enumerate() {
            let q = q + 1;
            *c = lb.iter().enumerate().map(|(b, v)| v * (std::f64::consts::PI * q as f64 * (b as f64 + 0.5) / BANDS as f64).cos()).sum::<f64>() as f32;
        }
        frame_cep.push(cep);
    }
    // Frames and beats are both ordered. Assign every frame once instead of scanning the entire
    // feature timeline for every beat interval.
    let mut chroma = vec![[0f32; 12]; beats.len()];
    let mut cep = vec![[0f32; 12]; beats.len()];
    let mut counts = vec![0f32; beats.len()];
    let end = x.len() as i64;
    let mut beat = 0;
    for (t, (fc, fq)) in frame_chroma.iter().zip(&frame_cep).enumerate() {
        let centre = (t * hop + n / 2) as i64;
        while beat + 1 < beats.len() && centre >= beats[beat + 1] {
            beat += 1;
        }
        if centre >= beats[beat] && centre < end {
            for k in 0..12 {
                chroma[beat][k] += fc[k];
                cep[beat][k] += fq[k];
            }
            counts[beat] += 1.0;
        }
    }
    for ((c, q), count) in chroma.iter_mut().zip(&mut cep).zip(counts) {
        if count > 0.0 {
            q.iter_mut().for_each(|v| *v /= count);
        }
        let norm = c.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            c.iter_mut().for_each(|v| *v /= norm);
        }
    }
    // z-score the cepstra across beats
    let m = cep.len().max(1) as f32;
    for k in 0..12 {
        let mean = cep.iter().map(|c| c[k]).sum::<f32>() / m;
        let sd = (cep.iter().map(|c| (c[k] - mean).powi(2)).sum::<f32>() / m).sqrt().max(1e-6);
        cep.iter_mut().for_each(|c| c[k] = (c[k] - mean) / sd);
    }
    (chroma, cep)
}

fn similarity_cells(beats: usize) -> Result<usize, RemixError> {
    beats.checked_mul(beats).filter(|&n| n <= MAX_SIMILARITY_CELLS).ok_or(RemixError::TooComplex)
}

fn norm(a: &[f32; 12]) -> f32 {
    a.iter().map(|v| v * v).sum::<f32>().sqrt()
}

/// Cosine similarity of `a` and `b`, given their norms.
fn cos(a: &[f32; 12], na: f32, b: &[f32; 12], nb: f32) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    if na > 0.0 && nb > 0.0 { d / (na * nb) } else { 0.0 }
}

/// Fills the beat self-similarity matrix `sim` (`m²`, row-major, symmetric).
fn fill_similarity(sim: &mut [f32], chroma: &[[f32; 12]], cep: &[[f32; 12]]) {
    let m = chroma.len();
    let chroma_norm: Vec<f32> = chroma.iter().map(norm).collect();
    let cep_norm: Vec<f32> = cep.iter().map(norm).collect();
    for i in 0..m {
        for j in i..m {
            let s = 0.6 * cos(&chroma[i], chroma_norm[i], &chroma[j], chroma_norm[j]) + 0.4 * (1.0 + cos(&cep[i], cep_norm[i], &cep[j], cep_norm[j])) * 0.5;
            sim[i * m + j] = s;
            sim[j * m + i] = s;
        }
    }
}

/// How far [`Analysis::beats`] sit before the attack of each beat (half a crossfade), samples.
pub fn beat_lead(sample_rate: u32) -> i64 {
    (XFADE_S * 0.5 * sample_rate as f64).round() as i64
}

fn local_max(env: &[f32], t: usize, r: usize) -> f32 {
    env[t.saturating_sub(r)..(t + r + 1).min(env.len())].iter().copied().fold(0.0, f32::max)
}

/// Analyse planar audio (channels are summed to mono).
pub fn analyze(channels: &[&[f32]], sample_rate: u32) -> Result<Analysis, RemixError> {
    if sample_rate == 0 || sample_rate > MAX_ANALYSIS_SAMPLE_RATE {
        return Err(RemixError::InvalidSampleRate);
    }
    let len = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if (len as u64) > u64::from(sample_rate).saturating_mul(MAX_ANALYSIS_SECONDS) {
        return Err(RemixError::TooLong);
    }
    let k = 1.0 / channels.len().max(1) as f32;
    let mono: Vec<f32> = (0..len).map(|i| channels.iter().map(|c| c.get(i).copied().unwrap_or(0.0)).sum::<f32>() * k).collect();
    let (env, n, hop) = onset_envelope(&mono, sample_rate);
    let frame_rate = sample_rate as f64 / hop as f64;
    let period = tempo(&env, frame_rate).ok_or(RemixError::NoBeat)?;
    let mut frames = track_beats(&env, period);
    // weak beats at the edges (silence before / after the music) are not beats
    let mut strengths: Vec<f32> = frames.iter().map(|&t| local_max(&env, t, 2)).collect();
    strengths.sort_by(f32::total_cmp);
    let median = strengths.get(strengths.len() / 2).copied().unwrap_or(0.0);
    while frames.first().is_some_and(|&t| local_max(&env, t, 2) < 0.3 * median) {
        frames.remove(0);
    }
    while frames.last().is_some_and(|&t| local_max(&env, t, 2) < 0.3 * median) {
        frames.pop();
    }
    // …and edge beats off the grid (the tracker's end search can settle on an off-beat)
    let off_grid = |a: usize, b: usize| ((b - a) as f64 / period - 1.0).abs() > 0.05;
    while frames.len() > 2 && off_grid(frames[frames.len() - 2], frames[frames.len() - 1]) {
        frames.pop();
    }
    while frames.len() > 2 && off_grid(frames[0], frames[1]) {
        frames.remove(0);
    }
    // the flux of frame t peaks as soon as an attack enters the newer window, at about
    // t·hop + n − ¾·hop (measured on generated drums); joints sit half a crossfade earlier so a joint's fade is over
    // when the beat's attack starts
    let mut beats: Vec<i64> =
        frames.iter().map(|&t| (t * hop + n) as i64 - 3 * hop as i64 / 4 - beat_lead(sample_rate)).filter(|&b| b > 0 && b < len as i64).collect();
    beats.dedup();
    if beats.len() < 2 * MIN_PIECE_BEATS + 2 {
        return Err(if beats.len() < 4 { RemixError::NoBeat } else { RemixError::TooShort });
    }
    let (chroma, cep) = beat_features(&mono, sample_rate, &beats);
    let m = beats.len();
    let mut sim = vec![0f32; similarity_cells(m)?];
    fill_similarity(&mut sim, &chroma, &cep);
    let period_s = period * hop as f64;
    Ok(Analysis { sample_rate, len: len as i64, beats, period: period_s, bpm: 60.0 * sample_rate as f64 / period_s, sim })
}

// ------------------------------------------------------------------------------------- planning

/// Most joints a plan may use. Extending a short source to a long target adds joints until each
/// jump fits, which a degenerate source (a tiny span between the intro and outro) never satisfies.
const MAX_PLAN_JOINTS: usize = 1024;

/// Number of joints the Segments slider asks for.
pub fn joints_for(segments: f64) -> usize {
    1 + (segments.clamp(0.0, 100.0) / 34.0).floor() as usize
}

/// Plan a remix of the analysed music to `target` samples.
pub fn plan(a: &Analysis, target: i64, params: Params) -> Result<Plan, RemixError> {
    if a.may_be_double_tempo()
        && !a.counts_in_three()
        && let Ok(even) = plan_joints(a, target, params, true)
    {
        return Ok(even);
    }
    plan_joints(a, target, params, false)
}

/// [`plan`], whose joints jump an even number of beats when they can if `even_jumps`.
fn plan_joints(a: &Analysis, target: i64, params: Params, even_jumps: bool) -> Result<Plan, RemixError> {
    let xfade = (XFADE_S * a.sample_rate as f64).round() as i64;
    let len = a.len;
    let b = &a.beats;
    let m = b.len();
    // an invalid analysis is refused before the period is used for the identity check
    if m < 2 || !a.period.is_finite() || a.period <= 0.0 {
        return Err(RemixError::TooShort);
    }
    let half = (a.period / 2.0) as i64;
    // at most a beat away, no even jump ends closer than the whole song
    let near = if even_jumps { a.period as i64 } else { half };
    if (target - len).abs() <= near {
        return Ok(Plan::identity(len, xfade));
    }
    let min_piece = (MIN_PIECE_BEATS as f64 * a.period) as i64;
    if target < 2 * min_piece {
        return Err(RemixError::TargetTooShort);
    }
    let window = 1 + (7.0 * params.variations.clamp(0.0, 100.0) / 100.0).round() as usize;
    // samples of the shortest jump
    let jump = if even_jumps { 2.0 * a.period } else { a.period };
    let mut k = joints_for(params.segments).min(((target - len).abs() as f64 / jump).round().max(1.0) as usize);
    // pieces may not get shorter than the minimum
    while k > 1 && target / (k as i64 + 1) < min_piece {
        k -= 1;
    }
    // a backwards jump can span at most the music between the intro and outro pieces
    if target > len {
        let max_span = (len - 2 * min_piece).max(a.period as i64);
        while k < MAX_PLAN_JOINTS && ((target - len) as f64 / k as f64) > max_span as f64 * 0.9 && (target / (k as i64 + 2)) >= min_piece {
            k += 1;
        }
    }
    let cutter = Cutter { a, target, numbers: a.beat_numbers(), min_piece, window, jump, even_jumps, half: half.max(1) };
    let mut pieces = Vec::new();
    let mut at = Position { src: 0, out: 0 };
    for left in (1..=k as i64).rev() {
        let (i, j) = cutter.best_cut(at, left).ok_or(RemixError::TargetTooShort)?;
        pieces.push(Piece { src: at.src, len: b[i] - at.src });
        at = cutter.after(at, i, j);
    }
    pieces.push(Piece { src: at.src, len: len - at.src });
    Ok(Plan { pieces, xfade })
}

/// Where a piece starts: in the source, and in the output.
#[derive(Clone, Copy)]
struct Position {
    src: i64,
    out: i64,
}

/// Places the joints of one plan, first to last. A cut `(i, j)` leaves the source at beat `i` and goes on at beat `j`.
struct Cutter<'a> {
    a: &'a Analysis,
    target: i64,
    numbers: Vec<i64>,
    min_piece: i64,
    /// Beats looked at on each side of the ideal place.
    window: usize,
    /// Samples of the shortest jump.
    jump: f64,
    even_jumps: bool,
    /// Half a beat in samples.
    half: i64,
}

impl Cutter<'_> {
    /// The best cut from `at` with `left` joints to place, this one included: jumping evenly comes first, then landing
    /// the final joint close to the target, then similarity.
    fn best_cut(&self, at: Position, left: i64) -> Option<(usize, usize)> {
        let mut best: Option<(f32, (usize, i64), usize, usize)> = None;
        for (i, j) in self.cuts(at, left) {
            let odd_jumps = if self.even_jumps { self.odd_jumps(at, left, (i, j)) } else { 0 };
            let landing = if left == 1 { self.error(self.after(at, i, j)).abs() / self.half } else { 0 };
            let misses = (odd_jumps, landing);
            let score = self.a.jump_score(i, j);
            let better = best.is_none_or(|(s, m, bi, bj)| match misses.cmp(&m) {
                std::cmp::Ordering::Equal => score > s || (score == s && (i, j) < (bi, bj)),
                order => order.is_lt(),
            });
            if better {
                best = Some((score, misses, i, j));
            }
        }
        best.map(|(_, _, i, j)| (i, j))
    }

    /// How many odd jumps a cut brings: its own, and the last one's when an even one can't follow (2 when none can).
    fn odd_jumps(&self, at: Position, left: i64, (i, j): (usize, usize)) -> usize {
        let own = usize::from(self.is_odd(i, j));
        if left != 2 {
            return own;
        }
        let last = self.cuts(self.after(at, i, j), 1).map(|(i, j)| usize::from(self.is_odd(i, j))).min();
        own + last.unwrap_or(2)
    }

    fn is_odd(&self, i: usize, j: usize) -> bool {
        (self.numbers[j] - self.numbers[i]) % 2 != 0
    }

    fn after(&self, at: Position, i: usize, j: usize) -> Position {
        Position { src: self.a.beats[j], out: at.out + self.a.beats[i] - at.src }
    }

    /// What the output misses at the target when the source plays on to its end from `at`.
    fn error(&self, at: Position) -> i64 {
        (self.target - at.out) - (self.a.len - at.src)
    }

    /// The cuts possible from `at` with `left` joints to place, near where they split the rest evenly.
    fn cuts(&self, at: Position, left: i64) -> impl Iterator<Item = (usize, usize)> {
        let b = &self.a.beats;
        let last_beat = b.len() - 1;
        let around = move |beat: usize| beat.saturating_sub(self.window)..=(beat + self.window).min(last_beat);
        let piece = (self.target - at.out) / (left + 1);
        // source skipped (+) or replayed (−) per joint
        let span = -self.error(at) / left;
        around(self.closest(at.src + piece))
            .filter(move |&i| b[i] - at.src >= self.min_piece)
            .flat_map(move |i| around(self.closest(b[i] + span)).map(move |j| (i, j)))
            .filter(move |&(i, j)| self.jumps_toward_target(i, j) && self.can_finish(self.after(at, i, j), left - 1))
    }

    fn closest(&self, x: i64) -> usize {
        let b = &self.a.beats;
        let next = b.partition_point(|&v| v < x).min(b.len() - 1);
        if next > 0 && (x - b[next - 1]).abs() <= (b[next] - x).abs() { next - 1 } else { next }
    }

    fn jumps_toward_target(&self, i: usize, j: usize) -> bool {
        j != i && (self.a.beats[j] > self.a.beats[i]) == (self.target < self.a.len)
    }

    /// Whether `joints` more joints can still reach the target from `at`.
    fn can_finish(&self, at: Position, joints: i64) -> bool {
        // how far from the target the last joint may land
        // (an even jump can miss it by exactly a beat, and beat places are rounded)
        let tolerance = if self.even_jumps { (self.a.period * 1.01) as i64 } else { self.half * 2 };
        let rest = self.a.len - at.src;
        if rest < self.min_piece {
            return false;
        }
        let missing = -self.error(at);
        if joints == 0 {
            return missing.abs() <= tolerance;
        }
        // each joint must still skip (or replay) a whole jump, between pieces of the minimum length
        let jumps = joints as f64 * self.jump;
        let least = if self.even_jumps { jumps - tolerance as f64 } else { jumps * 0.75 };
        // the output may end past the target by as much
        let longest = if self.even_jumps { self.target + tolerance } else { self.target };
        longest - at.out >= (joints + 1) * self.min_piece && missing.signum() == (self.a.len - self.target).signum() && missing.abs() as f64 >= least
    }
}

// ------------------------------------------------------------------------------------- render

/// Render output samples `[out0, out0 + n)` of `plan` with `channels` channels. `read(src, len)`
/// returns planar source samples `[src, src + len)` (silence outside the source is fine). Each
/// joint at output position `J` crossfades over `[J − xfade/2, J + xfade/2)` with equal-power
/// gains; the result does not depend on how the output is cut into requests.
pub fn render(plan: &Plan, out0: i64, n: usize, channels: usize, read: &mut dyn FnMut(i64, usize) -> Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0f32; n]; channels];
    // a plan that would stack many pieces on the same output (or overflow its positions) plays silence
    if !plan.is_playable() || out0.checked_add(n as i64).is_none() {
        return out;
    }
    let x = plan.xfade.max(0);
    let h0 = x / 2;
    let h1 = x - h0;
    let end = out0 + n as i64;
    let last = plan.pieces.len().saturating_sub(1);
    let mut d = 0i64;
    for (pi, p) in plan.pieces.iter().enumerate() {
        let (ds, de) = (d, d + p.len);
        d = de;
        let fade_in = pi > 0 && x > 0;
        let fade_out = pi < last && x > 0;
        let s = if fade_in { ds - h0 } else { ds };
        let e = if fade_out { de + h1 } else { de };
        let (a, z) = (s.max(out0), e.min(end));
        if z <= a {
            continue;
        }
        let len = (z - a) as usize;
        let buf = read(p.src + (a - ds), len);
        for i in 0..len {
            let o = a + i as i64;
            let mut g = 1.0f64;
            if fade_in && o < ds + h1 {
                let u = (o - (ds - h0)) as f64 + 0.5;
                g *= (u / x as f64 * std::f64::consts::FRAC_PI_2).sin();
            }
            if fade_out && o >= de - h0 {
                let u = (o - (de - h0)) as f64 + 0.5;
                g *= (u / x as f64 * std::f64::consts::FRAC_PI_2).cos();
            }
            let g = g as f32;
            let k = (o - out0) as usize;
            for (c, dst) in out.iter_mut().enumerate() {
                let src = buf.get(c.min(buf.len().saturating_sub(1))).and_then(|ch| ch.get(i)).copied().unwrap_or(0.0);
                dst[k] += src * g;
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------------- serialise

impl Plan {
    /// Text form: `xfade;src,len;src,len;…` (the unit is the caller's).
    pub fn to_text(&self) -> String {
        let mut s = self.xfade.to_string();
        for p in &self.pieces {
            s.push_str(&format!(";{},{}", p.src, p.len));
        }
        s
    }
    /// Parses [`Plan::to_text`]; `None` unless the plan [is playable](Plan::is_playable).
    pub fn from_text(s: &str) -> Option<Plan> {
        Plan::from_text_within(s, MAX_OUTPUT_SAMPLES)
    }
    /// [`Plan::from_text`] with the output limit in the stored plan's units (see [`Plan::is_playable_within`]).
    pub fn from_text_within(s: &str, max_output: i64) -> Option<Plan> {
        let mut it = s.split(';');
        let xfade = it.next()?.trim().parse().ok()?;
        let mut pieces = Vec::new();
        for p in it {
            if pieces.len() >= MAX_PIECES {
                return None;
            }
            let (a, b) = p.split_once(',')?;
            pieces.push(Piece { src: a.trim().parse().ok()?, len: b.trim().parse().ok()? });
        }
        let plan = Plan { pieces, xfade };
        plan.is_playable_within(max_output).then_some(plan)
    }
}

/// Generated rhythmic test music: drums on every beat, a bass note per beat and a chord pad per
/// bar following `sections` of four-bar progressions. Returns stereo planar audio and the true
/// beat positions (samples). Used by tests here, in the engine and in the UI.
#[cfg(any(test, feature = "test-util"))]
pub fn test_music(sr: u32, bpm: f64, bars: usize, seed: u32) -> (Vec<Vec<f32>>, Vec<i64>) {
    let beat = sr as f64 * 60.0 / bpm;
    let n = (bars as f64 * 4.0 * beat).round() as usize;
    let mut l = vec![0f32; n];
    let mut rng = seed.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let mut noise = move || {
        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (rng >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
    };
    // chord roots (semitones from A3 = 220 Hz): section A: C Am F G, B: Dm G Em A
    let a_sec = [3, 0, 8, 10];
    let b_sec = [5, 10, 7, 0];
    let form = [a_sec, a_sec, b_sec, a_sec, b_sec, a_sec];
    let minor = |r: i32| matches!(r, 0 | 5 | 7);
    let tau = std::f64::consts::TAU;
    let mut beats = Vec::new();
    for bar in 0..bars {
        let root = form[(bar / 4) % form.len()][bar % 4];
        let third = if minor(root) { 3 } else { 4 };
        let notes = [root, root + third, root + 7];
        let b0 = (bar as f64 * 4.0 * beat).round() as usize;
        let b1 = (((bar + 1) as f64) * 4.0 * beat).round() as usize;
        for (i, s) in l.iter_mut().enumerate().take(b1.min(n)).skip(b0) {
            let t = (i - b0) as f64 / sr as f64;
            let env = (1.0 - (-t * 30.0).exp()) * 0.9f64.powf(t);
            let mut v = 0.0;
            for nt in notes {
                let f = 220.0 * 2f64.powf(nt as f64 / 12.0);
                v += (tau * f * i as f64 / sr as f64).sin() + 0.3 * (tau * 2.0 * f * i as f64 / sr as f64).sin();
            }
            *s += (0.06 * env * v) as f32;
        }
        for q in 0..4 {
            let start = ((bar * 4 + q) as f64 * beat).round() as usize;
            beats.push(start as i64);
            let bass_f = 110.0 * 2f64.powf(root as f64 / 12.0) / if q % 2 == 0 { 1.0 } else { 2.0f64.powf(-7.0 / 12.0) };
            let dur = (beat * 0.9) as usize;
            for k in 0..dur.min(n.saturating_sub(start)) {
                let t = k as f64 / sr as f64;
                let i = start + k;
                // kick (1 and 3) or snare (2 and 4)
                if q % 2 == 0 {
                    let f = 50.0 + 90.0 * (-t * 25.0).exp();
                    l[i] += (0.8 * (-t * 9.0).exp() * (tau * f * t).sin()) as f32;
                } else if t < 0.2 {
                    l[i] += 0.35 * (-t as f32 * 22.0).exp() * noise();
                }
                // bass
                l[i] += (0.15 * (-t * 3.0).exp() * (tau * bass_f * t).sin()) as f32;
            }
            // hats on 8ths
            for h in 0..2 {
                let hs = start + (h as f64 * beat / 2.0) as usize;
                for k in 0..(sr as usize / 25).min(n.saturating_sub(hs)) {
                    let t = k as f32 / sr as f32;
                    l[hs + k] += 0.08 * (-t * 120.0).exp() * noise();
                }
            }
        }
    }
    let r = l.clone();
    (vec![l, r], beats)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 22_050;

    fn music(bpm: f64, bars: usize) -> (Vec<Vec<f32>>, Vec<i64>, Analysis) {
        let (m, truth) = test_music(SR, bpm, bars, 7);
        let refs: Vec<&[f32]> = m.iter().map(Vec::as_slice).collect();
        let a = analyze(&refs, SR).expect("analysis");
        (m, truth, a)
    }

    #[test]
    fn finds_tempo_and_beats() {
        for (bpm, sr) in [(100.0, SR), (120.0, SR), (128.0, SR), (120.0, 48_000), (90.0, 44_100)] {
            let (m, truth) = test_music(sr, bpm, 16, 7);
            let refs: Vec<&[f32]> = m.iter().map(Vec::as_slice).collect();
            let a = analyze(&refs, sr).expect("analysis");
            assert!((a.bpm - bpm).abs() < 1.0, "bpm {} vs {bpm}", a.bpm);
            // every detected beat (plus the lead) is within 10 ms of a true beat; at most 2 true beats missed
            let tol = (0.010 * sr as f64) as i64;
            let mut worst = 0;
            for b in a.beats.iter().map(|b| b + beat_lead(sr)) {
                let d = truth.iter().map(|t| (t - b).abs()).min().unwrap();
                if d > tol {
                    eprintln!("beat {b} off by {d} (first true {}, last true {}, len {})", truth[0], truth[truth.len() - 1], a.len);
                }
                worst = worst.max(d);
            }
            assert!(worst <= tol, "worst beat error {} samples ({bpm} BPM)", worst);
            assert!(a.beats.len() + 2 >= truth.len(), "{} beats of {}", a.beats.len(), truth.len());
            eprintln!("{bpm} BPM at {sr} Hz: detected {:.2}, {} beats, worst error {:.1} ms", a.bpm, a.beats.len(), worst as f64 * 1000.0 / sr as f64);
        }
    }

    #[test]
    fn similarity_prefers_same_section() {
        let (_, _, a) = music(120.0, 24);
        // bar 0 (A section, C chord) is closer to bar 4 (A, C) than to bar 8 (B, Dm)
        let first = |bar: usize| a.beats.iter().position(|&b| b >= (bar as f64 * 4.0 * a.period) as i64 - (a.period / 4.0) as i64).unwrap();
        let (i, ja, jb) = (first(1), first(5), first(9));
        assert!(a.jump_score(i, ja) > a.jump_score(i, jb), "{} vs {}", a.jump_score(i, ja), a.jump_score(i, jb));
    }

    #[test]
    fn plans_hit_targets_at_beat_boundaries() {
        let (_, _, a) = music(120.0, 24); // 48 s
        let beat = a.period as i64;
        for secs in [20.0, 30.0, 40.0, 47.0, 60.0, 75.0, 100.0] {
            for segments in [0.0, 50.0, 100.0] {
                for variations in [0.0, 50.0, 100.0] {
                    let target = (secs * SR as f64) as i64;
                    let p = plan(&a, target, Params { segments, variations }).expect("plan");
                    let err = (p.len() - target).abs();
                    assert!(err <= beat, "{secs} s seg {segments} var {variations}: error {err} > beat {beat}");
                    assert_eq!(p.pieces[0].src, 0, "starts at the intro");
                    let lastp = p.pieces.last().unwrap();
                    assert_eq!(lastp.src + lastp.len, a.len, "ends at the outro");
                    for (out_end, in_start) in p.cuts() {
                        assert!(a.beats.contains(&out_end), "cut out at {out_end} is not a beat");
                        assert!(a.beats.contains(&in_start), "cut in at {in_start} is not a beat");
                    }
                    assert!(p.is_playable(), "planned remix must survive a save and reload: {p:?}");
                    for pc in &p.pieces {
                        assert!(pc.len >= (MIN_PIECE_BEATS as f64 * a.period) as i64 - 2, "piece too short: {pc:?}");
                    }
                    if segments == 50.0 && variations == 50.0 {
                        eprintln!("{secs} s: {} pieces, error {:.1} ms", p.pieces.len(), err as f64 * 1000.0 / SR as f64);
                    }
                }
            }
        }
    }

    /// Cuts of the plan for `target` that move the music by about half a beat of `beat` samples.
    fn cuts_off_the_beat(plan: &Plan, beat: f64) -> usize {
        let off = |&(out_end, in_start): &(i64, i64)| {
            let beats = (in_start - out_end) as f64 / beat;
            (beats - beats.round()).abs() > 0.2
        };
        plan.cuts().iter().filter(|cut| off(cut)).count()
    }

    #[test]
    fn slow_music_read_at_double_tempo_is_cut_on_the_beat() {
        for bpm in [60.0, 66.0, 70.0, 80.0] {
            let (_, _, a) = music(bpm, 24);
            let scaled = [0.5, 0.6, 0.75, 0.9, 1.2, 1.5, 2.0].map(|scale| (a.len as f64 * scale) as i64);
            let few_beats = [-4.0, -3.0, -2.0, -0.9, -0.6, 0.6, 0.9, 2.0, 3.0, 4.0].map(|beats| a.len + (beats * a.period) as i64);
            for target in scaled.into_iter().chain(few_beats) {
                for (segments, variations) in [(0.0, 50.0), (50.0, 0.0), (50.0, 50.0), (100.0, 50.0), (100.0, 100.0)] {
                    let p = plan(&a, target, Params { segments, variations }).expect("plan");
                    let case = format!("{bpm} BPM read as {:.0}, {:+} samples, segments {segments}, variations {variations}", a.bpm, target - a.len);
                    assert_eq!(cuts_off_the_beat(&p, SR as f64 * 60.0 / bpm), 0, "{case}");
                    assert!((p.len() - target).abs() as f64 <= a.period, "{case}: more than a beat from the target");
                }
            }
        }
    }

    /// Beats 100 samples apart that sound alike when `alike` says so for their distance.
    fn analysis_of(beats: Vec<i64>, alike: impl Fn(i64) -> bool) -> Analysis {
        let sim = beats.iter().flat_map(|x| beats.iter().map(|y| if alike((x - y) / 100) { 1.0 } else { 0.4 }).collect::<Vec<f32>>()).collect();
        Analysis { sample_rate: SR, len: beats[beats.len() - 1] + 100, beats, period: 100.0, bpm: 120.0, sim }
    }

    #[test]
    fn a_short_song_is_still_remixed_when_even_jumps_cannot_reach_the_target() {
        let (_, _, a) = music(160.0, 6);
        let target = a.len + (11.0 * a.period) as i64;
        let sliders = Params::default();
        assert_eq!(plan_joints(&a, target, sliders, true), Err(RemixError::TargetTooShort));
        assert!(plan(&a, target, sliders).is_ok());
    }

    #[test]
    fn music_in_three_may_jump_three_beats() {
        let waltz = analysis_of((0..60).map(|i| i * 100).collect(), |distance| distance % 3 == 0);
        let one_joint = Params { segments: 0.0, variations: 50.0 };
        let p = plan(&waltz, waltz.len - 900, one_joint).unwrap();
        assert_eq!(p.cuts().iter().map(|(out_end, in_start)| in_start - out_end).collect::<Vec<_>>(), [900]);
    }

    #[test]
    fn music_in_three_is_known_when_the_tracker_missed_beats() {
        let beats = (0..60).filter(|i| ![7, 16, 26, 35, 44, 53].contains(i)).map(|i| i * 100).collect();
        assert!(analysis_of(beats, |distance| distance % 3 == 0).counts_in_three());
    }

    #[test]
    fn even_jumps_may_end_as_far_from_the_target_as_the_last_joint_allows() {
        let song = analysis_of((0..60).map(|i| i * 100).collect(), |distance| distance % 2 == 0);
        for (target, length) in [(6320, 6400), (5680, 5600)] {
            let p = plan(&song, target, Params::default()).unwrap();
            assert_eq!(p.len(), length, "{:?}", p.cuts());
            assert!(p.cuts().iter().all(|(out_end, in_start)| (in_start - out_end) % 200 == 0), "{:?}", p.cuts());
        }
    }

    #[test]
    fn an_even_jump_leaves_room_for_an_even_last_one() {
        let beats = (0..18).filter(|i| ![2, 10].contains(i)).map(|i| i * 100).collect();
        let song = analysis_of(beats, |_| true);
        let p = plan(&song, 1200, Params { segments: 50.0, variations: 0.0 }).unwrap();
        assert!(p.cuts().iter().all(|(out_end, in_start)| (in_start - out_end) % 200 == 0), "{:?}", p.cuts());
    }

    #[test]
    fn an_even_jump_reaches_a_length_halfway_between_two() {
        // an odd number of samples per beat, so that half a beat is rounded
        let song = Analysis { period: 101.0, ..analysis_of((0..60).map(|i| i * 101).collect(), |_| true) };
        for beats in [-19, -7, -3, 3, 7, 19] {
            for segments in [0.0, 50.0, 100.0] {
                let p = plan(&song, song.len + beats * 101, Params { segments, variations: 50.0 }).unwrap();
                assert!(p.cuts().iter().all(|(out_end, in_start)| (in_start - out_end) % 202 == 0), "{beats} beats, segments {segments}: {:?}", p.cuts());
            }
        }
    }

    #[test]
    fn a_length_at_most_a_beat_away_keeps_the_song_whole() {
        let song = analysis_of((0..60).map(|i| i * 100).collect(), |_| true);
        let slow = Analysis { bpm: 60.0, ..song.clone() };
        for off in [-100, -90, -60, 60, 90, 100] {
            for segments in [0.0, 50.0, 100.0] {
                let sliders = Params { segments, variations: 50.0 };
                let p = plan(&song, song.len + off, sliders).unwrap();
                assert!(p.cuts().is_empty(), "{off} samples, segments {segments}: {:?}", p.cuts());
                // its one-beat jump is on the beat
                assert_eq!(plan(&slow, song.len + off, sliders).unwrap().len(), song.len + off.signum() * 100);
            }
        }
    }

    #[test]
    fn music_too_slow_to_be_read_at_double_tempo_may_jump_an_odd_number_of_beats() {
        let song = analysis_of((0..60).map(|i| i * 100).collect(), |distance| distance % 2 == 0);
        let slow = Analysis { bpm: 60.0, ..song.clone() };
        let one_joint = Params { segments: 0.0, variations: 50.0 };
        for beats in [-9, -5, 5, 9] {
            let target = song.len + beats * 100;
            assert_eq!(plan(&slow, target, one_joint).unwrap().len(), target);
            assert_eq!((plan(&song, target, one_joint).unwrap().len() - target).abs(), 100);
        }
    }

    #[test]
    fn even_jumps_may_leave_pieces_that_end_past_the_target() {
        let beats = (0..19).filter(|i| ![6, 8].contains(i)).map(|i| 10 + i * 100).collect();
        let song = analysis_of(beats, |_| true);
        let p = plan(&song, 1290, Params { segments: 50.0, variations: 0.0 }).unwrap();
        assert!(p.cuts().iter().all(|(out_end, in_start)| (in_start - out_end) % 200 == 0), "{:?}", p.cuts());
        assert!((p.len() - 1290).abs() <= 100 && p.pieces.iter().all(|piece| piece.len >= 400), "{:?}", p.pieces);
    }

    #[test]
    fn a_short_song_in_four_is_not_read_as_in_three() {
        let four = analysis_of((0..10).map(|i| i * 100).collect(), |distance| distance % 4 == 0);
        assert!(!four.counts_in_three());
    }

    #[test]
    fn an_even_jump_counts_the_beats_the_tracker_missed() {
        // beats 20, 21 and 33 are missing, and the period is read 1% long
        let beats = (0..80).filter(|i| ![20, 21, 33].contains(i)).map(|i| i * 100).collect();
        let a = Analysis { period: 101.0, ..analysis_of(beats, |distance| distance % 2 == 0) };
        for target in [2000, 3000, 4000, 5000, 6000] {
            for (out_end, in_start) in plan(&a, target, Params::default()).unwrap().cuts() {
                assert_eq!((in_start - out_end) % 200, 0, "target {target}: from {out_end} to {in_start}");
            }
        }
    }

    #[test]
    fn deterministic_and_parameters_matter() {
        let (_, _, a) = music(120.0, 24);
        let (_, _, a2) = music(120.0, 24);
        assert_eq!(a, a2);
        let t = 30 * SR as i64;
        let p = plan(&a, t, Params::default()).unwrap();
        assert_eq!(p, plan(&a2, t, Params::default()).unwrap());
        let few = plan(&a, t, Params { segments: 0.0, variations: 50.0 }).unwrap();
        let many = plan(&a, t, Params { segments: 100.0, variations: 50.0 }).unwrap();
        assert!(few.pieces.len() < many.pieces.len(), "{} vs {}", few.pieces.len(), many.pieces.len());
        // identity when the target is the source length
        assert_eq!(plan(&a, a.len, Params::default()).unwrap().pieces.len(), 1);
        assert_eq!(plan(&a, SR as i64, Params::default()), Err(RemixError::TargetTooShort));
    }

    #[test]
    fn silence_and_noise_have_no_beat() {
        let z = vec![0f32; SR as usize * 10];
        assert!(analyze(&[&z], SR).is_err());
        let tone: Vec<f32> = (0..SR as usize * 20).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        assert!(analyze(&[&tone], SR).is_err());
        let mut x = 12345u32;
        let noise: Vec<f32> = (0..SR as usize * 20)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        assert!(analyze(&[&noise], SR).is_err());
    }

    #[test]
    fn analysis_duration_and_similarity_storage_are_bounded() {
        let too_long = vec![0.0; MAX_ANALYSIS_SECONDS as usize + 1];
        assert_eq!(analyze(&[&too_long], 1), Err(RemixError::TooLong));
        assert_eq!(similarity_cells(2_000), Ok(4_000_000));
        assert_eq!(similarity_cells(2_001), Err(RemixError::TooComplex));
    }

    #[test]
    fn planning_a_huge_target_from_a_tiny_source_terminates() {
        let beats: Vec<i64> = (0..24).map(|i| i * 10).collect();
        let m = beats.len();
        let a = Analysis { sample_rate: 48_000, len: 240, beats, period: 10.0, bpm: 0.0, sim: vec![0.0; m * m] };
        // 2^50 samples would need ~2^43 joints: the plan gives up at its joint limit instead
        if let Ok(huge) = plan(&a, 1 << 50, Params::default()) {
            assert!(huge.joints().len() <= MAX_PLAN_JOINTS);
        }
        // degenerate analyses are refused, not indexed
        let empty = Analysis { beats: Vec::new(), sim: Vec::new(), ..a.clone() };
        assert_eq!(plan(&empty, 100_000, Params::default()), Err(RemixError::TooShort));
        let zero_period = Analysis { period: 0.0, ..a.clone() };
        assert_eq!(plan(&zero_period, 100_000, Params::default()), Err(RemixError::TooShort));
        // an infinite period must not turn a far target into an identity plan
        let inf_period = Analysis { period: f64::INFINITY, ..a };
        assert_eq!(plan(&inf_period, 100_000, Params::default()), Err(RemixError::TooShort));
    }

    #[test]
    fn public_analysis_rate_is_bounded_before_fft_planning() {
        assert_eq!(analyze(&[], 0), Err(RemixError::InvalidSampleRate));
        assert_eq!(analyze(&[], u32::MAX), Err(RemixError::InvalidSampleRate));
        let (_, n, _) = onset_envelope(&[], u32::MAX);
        assert!(n <= onset_frame(MAX_ANALYSIS_SAMPLE_RATE));
    }

    #[test]
    fn render_crossfades_without_clicks_and_ignores_block_size() {
        let (m, _, a) = music(120.0, 24);
        let p = plan(&a, 30 * SR as i64, Params::default()).unwrap();
        let mut read = |s: i64, n: usize| -> Vec<Vec<f32>> {
            m.iter().map(|c| (0..n as i64).map(|k| c.get((s + k).max(0) as usize).copied().unwrap_or(0.0)).collect()).collect()
        };
        let whole = render(&p, 0, p.len() as usize, 2, &mut read);
        // block-size independence
        let mut cut = vec![Vec::new(), Vec::new()];
        let mut pos = 0i64;
        let mut step = 1usize;
        while pos < p.len() {
            let n = step.min((p.len() - pos) as usize);
            let b = render(&p, pos, n, 2, &mut read);
            for c in 0..2 {
                cut[c].extend_from_slice(&b[c]);
            }
            pos += n as i64;
            step = step * 7 % 4093 + 1;
        }
        assert_eq!(whole, cut);
        // outside crossfades the output equals the source pieces exactly
        let mut d = 0i64;
        for pc in &p.pieces {
            for k in (p.xfade..pc.len - p.xfade).step_by(97) {
                assert_eq!(whole[0][(d + k) as usize], m[0][(pc.src + k) as usize]);
            }
            d += pc.len;
        }
        // no clicks: the largest sample-to-sample step at a joint is no larger than in the music
        let max_step = |x: &[f32]| x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        let music_step = max_step(&m[0]);
        for j in p.joints() {
            let s = (j - p.xfade) as usize;
            let e = (j + p.xfade) as usize;
            assert!(max_step(&whole[0][s..e]) <= music_step * 1.05, "click at joint {j}");
        }
        // equal-power gains: in the fade, gain² of both sides sums to 1
        let plan2 = Plan { pieces: vec![Piece { src: 0, len: 100 }, Piece { src: 0, len: 100 }], xfade: 20 };
        let mut ones = |_s: i64, n: usize| vec![vec![1.0f32; n]];
        let mut first = |s: i64, n: usize| vec![(0..n as i64).map(|k| if s + k < 100 + 10 && s + k >= 0 { 1.0 } else { 0.0 }).collect()];
        let _ = render(&plan2, 0, 200, 1, &mut ones);
        let g = render(&Plan { pieces: vec![Piece { src: 0, len: 100 }, Piece { src: 1000, len: 100 }], xfade: 20 }, 85, 30, 1, &mut first);
        for (i, v) in g[0].iter().enumerate() {
            let o = 85 + i as i64;
            if (90..110).contains(&o) {
                let u = (o - 90) as f64 + 0.5;
                let exp = (u / 20.0 * std::f64::consts::FRAC_PI_2).cos() as f32;
                assert!((v - exp).abs() < 1e-6);
            }
        }
    }

    /// The mel bands and similarity matrix as computed before the sparse filterbank and the
    /// precomputed norms.
    fn reference_bands(x: &[f32], sr: u32) -> Vec<[f64; BANDS]> {
        let n = (onset_frame(sr) * 2).max(1024);
        let hz = |k: usize| k as f64 * sr as f64 / n as f64;
        let fmax = (sr as f64 / 2.0).min(8000.0);
        let (m0, m1) = (hz_to_mel(30.0), hz_to_mel(fmax));
        let edges: Vec<f64> = (0..BANDS + 2).map(|i| mel_to_hz(m0 + (m1 - m0) * i as f64 / (BANDS + 1) as f64)).collect();
        stft_mag(x, n, n / 2)
            .iter()
            .map(|m| {
                let mut band = [0f64; BANDS];
                for (b, e) in band.iter_mut().enumerate() {
                    let (l, cn, r) = (edges[b], edges[b + 1], edges[b + 2]);
                    for (k, v) in m.iter().enumerate() {
                        let f = hz(k);
                        let w = if f > l && f < cn {
                            (f - l) / (cn - l)
                        } else if f >= cn && f < r {
                            (r - f) / (r - cn)
                        } else {
                            0.0
                        };
                        *e += w * (*v as f64) * (*v as f64);
                    }
                }
                band
            })
            .collect()
    }

    fn reference_similarity(chroma: &[[f32; 12]], cep: &[[f32; 12]]) -> Vec<f32> {
        fn cos(a: &[f32; 12], b: &[f32; 12]) -> f32 {
            let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let na = a.iter().map(|v| v * v).sum::<f32>().sqrt();
            let nb = b.iter().map(|v| v * v).sum::<f32>().sqrt();
            if na > 0.0 && nb > 0.0 { d / (na * nb) } else { 0.0 }
        }
        let m = chroma.len();
        let mut sim = vec![0f32; m * m];
        for i in 0..m {
            for j in 0..m {
                sim[i * m + j] = 0.6 * cos(&chroma[i], &chroma[j]) + 0.4 * (1.0 + cos(&cep[i], &cep[j])) * 0.5;
            }
        }
        sim
    }

    #[test]
    fn sparse_mel_bands_and_symmetric_similarity_are_bit_identical() {
        for sr in [8_000, 11_025, 22_050, 44_100, 48_000, 96_000] {
            let (m, truth) = test_music(sr, 120.0, 8, 3);
            let x = &m[0];
            let n = (onset_frame(sr) * 2).max(1024);
            let mel = mel_weights(sr, n);
            let mags = stft_mag(x, n, n / 2);
            let want = reference_bands(x, sr);
            assert_eq!(mags.len(), want.len());
            for (frame, want) in mags.iter().zip(want) {
                assert_eq!(mel_bands(&mel, frame).map(f64::to_bits), want.map(f64::to_bits), "{sr} Hz");
            }
            let (chroma, cep) = beat_features(x, sr, &truth);
            let mut sim = vec![0f32; chroma.len() * chroma.len()];
            fill_similarity(&mut sim, &chroma, &cep);
            let want = reference_similarity(&chroma, &cep);
            assert_eq!(sim.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), "{sr} Hz");
        }
        // zero vectors (silent beats) keep their 0 cosine
        let z = [[0f32; 12]; 3];
        let mut sim = vec![0f32; 9];
        fill_similarity(&mut sim, &z, &z);
        assert_eq!(sim, reference_similarity(&z, &z));
    }

    #[test]
    fn text_roundtrip() {
        let p = Plan { pieces: vec![Piece { src: 0, len: 10 }, Piece { src: 50, len: 7 }], xfade: 3 };
        assert_eq!(Plan::from_text(&p.to_text()), Some(p));
        assert_eq!(Plan::from_text("x"), None);
    }

    #[test]
    fn stored_plans_cannot_stack_pieces() {
        // thousands of empty pieces under one huge crossfade would each read and mix the same window
        let stacked = format!("1000000000{}", ";0,0".repeat(5000));
        assert_eq!(Plan::from_text(&stacked), None);
        // a crossfade longer than a piece lets three pieces overlap
        assert_eq!(Plan::from_text("10;0,100;200,5;300,100"), None);
        assert_eq!(Plan::from_text("-1;0,100;200,100"), None);
        assert_eq!(Plan::from_text("0;0,-5"), None);
        assert_eq!(Plan::from_text(&format!("0;0,{};0,{}", i64::MAX, i64::MAX)), None);
        // the output budget counts samples: the longest project at the highest rate fits, one sample more does not
        assert!(Plan::from_text(&format!("0;0,{}", MAX_OUTPUT_SAMPLES)).is_some());
        assert_eq!(Plan::from_text(&format!("0;0,{};0,1", MAX_OUTPUT_SAMPLES)), None);
        assert!(MAX_OUTPUT_SAMPLES as i128 >= 384_000 * (i64::MAX as i128 / 4 / 254_016_000_000));
        assert_eq!(Plan::from_text(&format!("0;{},1", i64::MAX)), None);
        let many = format!("0{}", ";0,1".repeat(MAX_PIECES + 1));
        assert_eq!(Plan::from_text(&many), None);
        // the identity plan of an empty clip is still a plan
        assert!(Plan::identity(0, 960).is_playable());

        // render refuses an unvalidated hostile plan instead of reading once per piece
        let hostile = Plan { pieces: vec![Piece { src: 0, len: 0 }; 5000], xfade: 1_000_000_000 };
        let mut reads = 0usize;
        let out = render(&hostile, 0, 512, 2, &mut |_, len| {
            reads += 1;
            vec![vec![1.0; len]; 2]
        });
        assert_eq!(reads, 0);
        assert!(out.iter().all(|c| c.len() == 512 && c.iter().all(|&v| v == 0.0)));
    }
}
