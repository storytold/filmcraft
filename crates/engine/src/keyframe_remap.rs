//! Moving keyframes of a Time Remapped clip along the timeline (`effects.moveKeyframes`).
//!
//! A keyframe sits at a media time, and the speed keyframes decide when that media plays. Moving a
//! speed keyframe changes the very curve that places it, so its new media time is solved against the
//! curve the move leaves behind: the keyframe then lands where it was dropped. Other keyframes moved
//! with it are placed on that curve too.

use filmcraft_project::{Keyframe, Param, TrackItem, time_remap::TimeMap};
use filmcraft_time::Tick;

/// Timeline ticks a speed key may miss its place by: at 1 % speed one tick of media is 100 ticks of
/// timeline.
const CLOSE: f64 = 256.0;
/// Steps of the search for a key's media time (a straight line nearly always, so it takes one or two).
const MAX_STEPS: usize = 100;
/// Times the moved speed keys are gone over. One is enough unless a key placed later moves one
/// placed before it.
const MAX_SWEEPS: usize = 4;
/// Keys a moved one is tried between when its place isn't on a single straight line.
const MAX_CROSSINGS: usize = 256;

/// The keyframes of one remapped clip that move.
pub(crate) struct RemapMove {
    reverse: bool,
    source_in: f64,
    source_out: f64,
    /// Timeline ticks from the clip's start to the next clip, where a slower clip is cut.
    room: f64,
    /// The media a moved speed key may sit on: the first and the last the clip shows.
    media: (f64, f64),
    /// Timeline ticks to stay inside the end where the clip's last media plays, which moves up to this
    /// far when the new length is made whole frames (`filmcraft_edit::remap`).
    margin: f64,
    map: TimeMap,
    /// The Speed parameter without the keys that move away.
    rest: Param,
    /// (place in the request, key), in the order the clip plays them.
    speed: Vec<(usize, Keyframe)>,
    other: Vec<(usize, Keyframe)>,
    placed: Vec<(usize, Tick)>,
}

impl RemapMove {
    /// `moved`: each key with its place in the request and whether it is a speed key. None when the
    /// clip is not remapped. `next_start`: where the next clip on the track starts.
    pub fn new(it: &TrackItem, next_start: Option<Tick>, frame: Tick, moved: Vec<(usize, Keyframe, bool)>, copy: bool) -> Option<RemapMove> {
        let map = it.time_map()?;
        let mut rest = it.effect("time_remap")?.param("speed")?.clone();
        let (speed, other): (Vec<_>, Vec<_>) = moved.into_iter().partition(|(.., speed)| *speed);
        let strip = |keys: Vec<(usize, Keyframe, bool)>| keys.into_iter().map(|(i, k, _)| (i, k)).collect::<Vec<_>>();
        let (mut speed, other) = (strip(speed), strip(other));
        speed.sort_by_key(|(_, k)| k.time);
        if !copy {
            rest.keyframes.retain(|k| speed.binary_search_by_key(&k.time, |(_, m)| m.time).is_err());
        }
        if it.reverse {
            speed.reverse();
        }
        // up to the start of the last frame, or as far as a key already is
        let ends = [it.moving_source_time_at(it.start), it.moving_source_time_at(it.end() - frame)];
        let (mut first, mut last) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
        for (_, k) in &speed {
            first = first.min(k.time);
            last = last.max(k.time);
        }
        Some(RemapMove {
            reverse: it.reverse,
            source_in: it.source_in.0 as f64,
            source_out: it.source_out().0 as f64,
            room: next_start.map_or(f64::INFINITY, |t| (t - it.start).0 as f64),
            media: (first.0 as f64, last.0 as f64),
            margin: frame.0 as f64 / 100_000.0 + 1.0,
            map,
            rest,
            speed,
            other,
            placed: Vec::new(),
        })
    }

    /// Where each key ended up, after [`RemapMove::place`].
    pub fn placed(&self) -> impl Iterator<Item = (usize, Tick)> + '_ {
        self.placed.iter().copied()
    }

    /// Timeline time from the clip's start to media time `m` (as `TrackItem::timeline_time_of`,
    /// unrounded).
    fn time_of(&self, map: &TimeMap, m: f64) -> f64 {
        if self.reverse { self.end(map) - map.timeline_at(m + 1.0) } else { map.timeline_at(m) - map.timeline_at(self.source_in) }
    }

    fn media_at(&self, map: &TimeMap, t: f64) -> f64 {
        if self.reverse { map.media_at(self.end(map) - t) - 1.0 } else { map.media_at(map.timeline_at(self.source_in) + t) }
    }

    /// Where on `map` the last media the clip shows ends. The clip keeps its media when its speed
    /// changes, up to the next clip (`filmcraft_edit::remap`): a reversed clip cut there starts on
    /// other media, which moves every keyframe.
    fn end(&self, map: &TimeMap) -> f64 {
        map.timeline_at(self.source_out).min(map.timeline_at(self.source_in) + self.room)
    }

    /// The curve with the moved speed keys at `at`.
    fn curve(&self, at: &[f64]) -> Option<TimeMap> {
        let mut p = self.rest.clone();
        let moved: Vec<Keyframe> = self.speed.iter().zip(at).map(|((_, k), m)| Keyframe { time: Tick(m.round() as i64), ..k.clone() }).collect();
        // a key dropped on another replaces it
        p.keyframes.retain(|k| !moved.iter().any(|m| m.time == k.time));
        p.keyframes.extend(moved);
        p.keyframes.sort_by_key(|k| k.time);
        TimeMap::from_param(&p)
    }

    /// Place every key `delta` further along the timeline. Err holds a shorter move to try when the
    /// keys can't all go that far: past the clip's media, past the end the new speed gives the clip,
    /// or where the curve jumps (a speed key that passes another changes the speed of the media
    /// between them).
    pub fn place(&mut self, delta: i64) -> Result<(), i64> {
        self.placed.clear();
        let delta_f = delta as f64;
        let target = |k: &Keyframe| self.time_of(&self.map, k.time.0 as f64) + delta_f;
        let targets: Vec<f64> = self.speed.iter().map(|(_, k)| target(k)).collect();
        let mut at: Vec<f64> = self.speed.iter().map(|(_, k)| k.time.0 as f64).collect();
        let (first, last) = self.media;
        let mut order: Vec<usize> = (0..at.len()).collect();
        let mut fits = order.is_empty();
        for sweep in 0..MAX_SWEEPS {
            let mut solved = 0;
            while let Some(map) = self.curve(&at) {
                let misses = |m: f64, want: f64| m < first - 1.0 || m > last + 1.0 || (self.time_of(&map, m) - want).abs() > CLOSE;
                let miss = |i: usize| at.get(i).zip(targets.get(i)).is_some_and(|(m, t)| misses(*m, *t));
                let Some(step) = (solved..order.len()).find(|&n| order.get(n).is_some_and(|&i| miss(i))) else {
                    fits = !(0..at.len()).any(miss);
                    break;
                };
                let Some((&i, &want)) = order.get(step).and_then(|i| Some((i, targets.get(*i)?))) else { break };
                // At first the keys still to place keep their distance to the one being placed, so a
                // group that moves as one is placed by its first key.
                let with = if sweep == 0 { i + 1..at.len() } else { 0..0 };
                self.solve(&mut at, i, with, want, delta_f).map_err(|less| less.round() as i64)?;
                solved = step + 1;
            }
            if fits {
                break;
            }
            // a key placed later moved one placed before it: go over them the other way round
            order.reverse();
        }
        if !fits {
            return Err(delta / 2);
        }
        let map = if at.is_empty() { None } else { self.curve(&at) };
        let map = map.as_ref().unwrap_or(&self.map);
        let mut to: Vec<f64> = self.other.iter().map(|(_, k)| target(k)).collect();
        if !self.speed.is_empty() {
            // a new speed can make the clip shorter than where another parameter's key goes
            let last = self.end(map) - map.timeline_at(self.source_in) - 1.0;
            let over = to.iter().map(|t| t - last).fold(0.0, f64::max);
            if over > 0.0 {
                // the overshoot less, but the new length depends on the move: never past half of it
                return Err(if delta > 0 { (delta_f - over.ceil()).max(delta_f / 2.0) as i64 } else { delta / 2 });
            }
            for t in &mut to {
                *t = if self.reverse { t.max(self.margin) } else { t.min(last - self.margin) };
            }
        }
        let mut placed: Vec<(usize, Tick)> = self.speed.iter().zip(&at).map(|((i, _), m)| (*i, Tick(*m as i64))).collect();
        placed.extend(self.other.iter().zip(to).map(|((i, _), t)| (*i, Tick(self.media_at(map, t).round() as i64))));
        self.placed = placed;
        Ok(())
    }

    /// Move key `i` (and the keys `with` it, as far) to the media time that plays at `want`. Err
    /// holds the longest part of the move `delta` found that key `i` can make, or half of it to try
    /// when none was found.
    fn solve(&self, at: &mut [f64], i: usize, with: std::ops::Range<usize>, want: f64, delta: f64) -> Result<(), f64> {
        let Some(&from) = at.get(i) else { return Ok(()) };
        let start = at.to_vec();
        let moves = |j: usize| j == i || with.contains(&j);
        // (media, how late (positive) the key plays there), in whole ticks as it is stored
        let late = |m: f64| {
            let m = m.round();
            let shifted: Vec<f64> = start.iter().enumerate().map(|(j, s)| if moves(j) { s + (m - from) } else { *s }).collect();
            (m, self.curve(&shifted).map_or(f64::INFINITY, |map| self.time_of(&map, m) - want))
        };
        let (lo, hi) = self.media;
        // never back past where the key was before the drag, against the way it is dragged
        let dragged = (delta > 0.0) != self.reverse;
        let before = self.speed.get(i).map_or(from, |(_, k)| k.time.0 as f64);
        let (lo, hi) = if dragged { (lo.max(before.min(hi)), hi) } else { (lo, hi.min(before.max(lo))) };
        // A key goes the way it has to along the timeline to play at `want`: the way it is dragged
        // at first, and back when a later key's place moved it too far (the other way along the
        // media on a reversed clip). The place is a straight line in `m` only between two other keys
        // and can jump where the key passes one, so the same drop can be reached further back too:
        // the key would jump over keys it was not dragged across. Look on that side only, from the
        // key outwards, between each two keys it passes, and take the first place found.
        let mut p = late(from);
        let forward = (p.1 < 0.0) != self.reverse;
        let way = if forward { 1.0 } else { -1.0 };
        let others = self.rest.keyframes.iter().map(|k| k.time.0 as f64).chain(start.iter().enumerate().filter(|(j, _)| !moves(*j)).map(|(_, m)| *m));
        let mut crossings: Vec<f64> = others
            .flat_map(|o| start.iter().enumerate().filter(|(j, _)| moves(*j)).take(MAX_CROSSINGS).map(move |(_, s)| o + (from - s)))
            .filter(|m| *m > lo && *m < hi && (m - from) * way > 0.0)
            .collect();
        crossings.sort_by(|a, b| (a - from).abs().total_cmp(&(b - from).abs()));
        crossings.dedup();
        crossings.truncate(MAX_CROSSINGS);
        let mut tried = vec![p];
        let mut place = None;
        for c in crossings {
            let (before, on, after) = (late((c - way).clamp(lo, hi)), late(c), late((c + way).clamp(lo, hi)));
            tried.extend([before, on, after]);
            place = root(&late, p, before).or_else(|| root(&late, on, on));
            if place.is_some() {
                break;
            }
            p = after;
        }
        if place.is_none() {
            let end = late(if forward { hi } else { lo });
            tried.push(end);
            place = root(&late, p, end);
        }
        let Some(m) = place else {
            // as far as the key gets on this side of where it should be; a shorter move can still fit
            // when no place tried shows one (a key placed earlier moves with the move), so try half
            let less = tried.iter().map(|(_, l)| delta + l).filter(|d| if delta > 0.0 { *d > 0.0 && *d < delta } else { *d < 0.0 && *d > delta });
            return Err(less.max_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap_or(delta / 2.0));
        };
        for (_, v) in at.iter_mut().enumerate().filter(|(j, _)| moves(*j)) {
            *v += m - from;
        }
        Ok(())
    }
}

/// The media time between `p` and `q` (media, lateness) where `late` is nearest to nothing, if that
/// is [`CLOSE`].
fn root(late: &impl Fn(f64) -> (f64, f64), p: (f64, f64), q: (f64, f64)) -> Option<f64> {
    // the two ends of the search: first too early, then too late
    let (mut a, mut b) = if p.1 <= q.1 { (p, q) } else { (q, p) };
    if a.1 < 0.0 && b.1 > 0.0 {
        for step in 0..MAX_STEPS {
            if (b.0 - a.0).abs() <= 1.0 || a.1.abs().min(b.1) <= CLOSE / 4.0 {
                break;
            }
            // the place is a straight line in `m` between two other keys: aim, and halve what is
            // left every other step for when it isn't
            let m = if step % 2 == 0 { (a.0 * b.1 - b.0 * a.1) / (b.1 - a.1) } else { (a.0 + b.0) / 2.0 };
            let at = late(m);
            if at.1 <= 0.0 {
                a = at;
            } else {
                b = at;
            }
        }
    }
    let near = if a.1.abs() <= b.1.abs() { a } else { b };
    (near.1.abs() <= CLOSE).then_some(near.0)
}
