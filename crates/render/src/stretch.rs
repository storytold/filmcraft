//! Speed/Duration ▸ Maintain Audio Pitch: a speed-changed clip's audio is time-stretched with
//! WSOLA ([`Wsola`]) instead of resampled (varispeed), so it keeps its pitch.
//!
//! Output hops lie on a grid of timeline samples (hop `k` starts at sample `k * hop`). Grain `k` is
//! read near the source sample the clip shows at the start of hop `k`, aligned to grain `k - 1`, so
//! a chain read in order gives the same samples however the reads are cut.
//!
//! Each reader keeps its own chain, the way clip effect chains are kept ([`crate::audio_fx`]): a
//! read continues the chain whose last read ended exactly where it starts, and takes that chain out
//! of the cache while it runs. Playback, Render Audio, a loudness pass or a scrub reading the same
//! clip at the same time therefore never continue each other's chains, and a read that continues
//! no chain (a seek) starts a fresh one a few grains early.
//!
//! Grains only read the clip's own source span, from its in point to its out point in playing
//! order; source outside it reads as silence, so no audio from the handles plays (varispeed never
//! plays it either). Grains are aligned on the channels the clip plays (its `source_channels` pick,
//! see [`crate::audio::played_channels`]), and only those channels are stretched.
//!
//! Positions count along the clip's playing direction: `q = s` forwards and `q = -s` reversed,
//! where `s` is the source sample (at the sequence rate). Grains always read forwards in `q`.

use filmcraft_audio_dsp::stretch::Wsola;
use filmcraft_frame::AudioBuffer;
use filmcraft_project::TrackItem;
use filmcraft_time::Tick;

use crate::audio::{Pass, SourceAudio};
use crate::mixer::lock;

/// Grains a new chain starts before the first hop it plays.
const WARMUP: i64 = 4;
/// Longest source span (samples) one read takes (a very fast clip read in one long request); a
/// longer one falls back to varispeed.
const MAX_SPAN: i64 = 1 << 24;

/// Clip id, what the grain positions depend on, sample rate.
pub(crate) type Key = (u64, u64, u32);

/// Where one reader's chain stands after its last read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Chain {
    /// `(grain, q)` of the chain's last two grains.
    last: [(i64, i64); 2],
}

impl Chain {
    /// The position of grain `g`, when it is one of the chain's last two.
    fn position(&self, g: i64) -> Option<i64> {
        self.last.iter().find(|(k, _)| *k == g).map(|(_, q)| *q)
    }
}

fn key(item: &TrackItem, sr: u32, w: usize) -> Key {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (item.item, item.start, item.duration, item.source_in, item.speed.to_bits(), item.reverse, item.audio_stream).hash(&mut h);
    (&item.source_channels, w).hash(&mut h);
    (item.id.0, h.finish(), sr)
}

/// Whether the clip's audio is time-stretched rather than resampled: Maintain Audio Pitch is on
/// and the clip plays at another speed (`speed` = its absolute speed). A frame hold has no speed.
pub(crate) fn applies(item: &TrackItem, speed: f64) -> bool {
    item.maintain_pitch && item.frame_hold.is_none() && speed.is_finite() && (speed - 1.0).abs() >= 1e-9
}

/// The clip's source audio for timeline samples `[a0, a0 + n)` (inside the clip), time-stretched
/// to the clip's speed with its pitch kept, in the source's channels; the channels the clip does
/// not play on a track of `w` channels are left silent. `None` when the source has no audio there
/// or the span is too long to read at once (the caller then resamples). A `pass` that asks
/// only has the source read: the chain stays where it was and the result is silence.
pub(crate) fn read(item: &TrackItem, src: SourceAudio, a0: i64, n: usize, sr: u32, w: usize, pass: Pass) -> Option<AudioBuffer> {
    let ws = Wsola::new(sr);
    let (h, tol) = (ws.hop() as i64, ws.tolerance() as i64);
    let last = a0.checked_add(i64::try_from(n).ok()?)?.checked_sub(1)?;
    if last < a0 {
        return None;
    }
    let (k0, k1) = (a0.div_euclid(h), last.div_euclid(h));
    let rate = i64::from(sr.max(1));
    let dir = if item.reverse { -1 } else { 1 };
    // q of the source sample the clip shows at timeline sample `x`, and where hop `k` starts
    let q_at = |x: i64| item.source_time_at(Tick::from_units(x, rate)).to_units_floor(rate).saturating_mul(dir);
    let nominal = |k: i64| q_at(k.saturating_mul(h));
    // the clip's own source in playing order, `[q_in, q_out)`: grains read silence outside it
    let (q_in, q_out) = (q_at(item.start.to_units_floor(rate)), q_at(item.end().to_units_floor(rate)));
    // `[lo, hi)`: every q the grains from `first - 1`, at `before`, to `k1` read. Positions stay
    // within the tolerance of their nominal ones, and a grain is two hops long.
    let window = |first: i64, before: i64| {
        let lo = before.min(nominal(first).saturating_sub(tol));
        (lo, before.max(nominal(k1).saturating_add(tol)).saturating_add(2 * h))
    };
    // the source over `[lo, hi)`: only the part inside the clip's own is read, `skip` samples in
    let source = |(lo, hi): (i64, i64)| {
        let len = hi.checked_sub(lo).filter(|span| (1..=MAX_SPAN).contains(span)).and_then(|span| usize::try_from(span).ok())?;
        let (r0, r1) = (lo.max(q_in), hi.min(q_out));
        let rlen = usize::try_from(r1.checked_sub(r0)?).ok().filter(|l| *l > 0)?;
        let skip = usize::try_from(r0.checked_sub(lo)?).ok()?;
        let raw = if dir > 0 { src(r0, rlen)? } else { src(1 - r1, rlen)? }.channels;
        (!raw.is_empty()).then_some((raw, len, skip, rlen))
    };
    let key = key(item, sr, w);
    // this reader's chain: the one its previous read left off at `a0`
    let taken = lock(pass.asks.map_or(&pass.states.stretches, |standing| &standing.stretches)).take(&key, a0);
    // `before`: the position of grain `first - 1`, which the chain continues from
    let chained = taken.and_then(|c| c.position(k0 - 1));
    let (first, before) = chained.map_or((k0 - WARMUP, nominal(k0 - WARMUP - 1)), |q| (k0, q));
    let (lo, hi) = window(first, before);
    let read = source((lo, hi));
    if pass.asks.is_some() {
        if read.is_none() && chained.is_none() && !filmcraft_media::pending::is_set() {
            // Nothing is loading, so a chain that starts anew can't read this much at once. The mix
            // can go on from one its block left just before, whose shorter read may fit. That is
            // asked for besides what the caller resamples: in halves, as from the earliest place
            // that chain can stand at it may be too much again. That place is up to twice the
            // tolerance early. What is longer still fits no stretch, and asking for sound the mix
            // never reads could take more room than the media still loading has.
            let (lo, hi) = window(k0, nominal(k0 - 1).saturating_sub(tol));
            if hi.saturating_sub(lo) <= MAX_SPAN + 2 * tol {
                let mid = lo.midpoint(hi);
                let _ = (source((lo, mid)), source((mid, hi)));
            }
        }
        return read.map(|(raw, ..)| AudioBuffer::silence(sr, raw.len(), n));
    }
    let (raw, len, skip, rlen) = read?;
    let played = crate::audio::played_channels(item, raw.len(), w);
    // channels the clip doesn't play stay empty: not stretched, and they don't steer the grains
    let input: Vec<Vec<f32>> = raw
        .into_iter()
        .enumerate()
        .map(|(c, mut ch)| {
            if !played.contains(&c) {
                return Vec::new();
            }
            ch.resize(rlen, 0.0);
            if dir < 0 {
                ch.reverse();
            }
            let mut full = vec![0.0f32; len];
            if let Some(dst) = full.get_mut(skip..skip.saturating_add(rlen)) {
                dst.copy_from_slice(&ch);
            }
            full
        })
        .collect();
    let mut guide = vec![0.0f32; len];
    for c in input.iter().filter(|c| !c.is_empty()) {
        for (g, x) in guide.iter_mut().zip(c) {
            *g += *x;
        }
    }
    // pos[i]: grain `first - 1 + i`
    let mut pos = Vec::with_capacity(usize::try_from(k1 - first + 2).unwrap_or(0));
    pos.push(before);
    for k in first..=k1 {
        let prev = pos.last().copied().unwrap_or(before);
        pos.push(lo + ws.align(&guide, prev + h - lo, nominal(k) - lo));
    }
    let at = |k: i64| usize::try_from(k - first + 1).ok().and_then(|i| pos.get(i)).copied();
    let mut out = AudioBuffer::silence(sr, input.len(), n);
    for (o, c) in out.channels.iter_mut().zip(&input) {
        if c.is_empty() {
            continue;
        }
        for k in k0..=k1 {
            let (Some(prev), Some(cur)) = (at(k - 1), at(k)) else { continue };
            let start = k * h;
            for x in start.max(a0)..(start + h).min(a0 + n as i64) {
                let t = (x - start) as usize;
                let r = ws.rise(t);
                let (a, b) = ((prev + h + t as i64 - lo) as usize, (cur + t as i64 - lo) as usize);
                let s = c.get(a).copied().unwrap_or(0.0) * (1.0 - r) + c.get(b).copied().unwrap_or(0.0) * r;
                if let Some(o) = o.get_mut((x - a0) as usize) {
                    *o = s;
                }
            }
        }
    }
    if let (Some(q0), Some(q1)) = (at(k1 - 1), at(k1)) {
        // two readers that ended at the same sample: the next read there continues the newer one
        lock(&pass.states.stretches).put_only(key, last + 1, Chain { last: [(k1 - 1, q0), (k1, q1)] });
    }
    Some(out)
}
