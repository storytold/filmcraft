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

/// The keyframes of one remapped clip that move.
pub(crate) struct RemapMove {
    reverse: bool,
    source_in: f64,
    source_out: f64,
    /// The media a moved speed key may sit on: the first and the last the clip shows.
    media: (f64, f64),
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
    /// clip is not remapped.
    pub fn new(it: &TrackItem, frame: Tick, moved: Vec<(usize, Keyframe, bool)>, copy: bool) -> Option<RemapMove> {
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
            media: (first.0 as f64, last.0 as f64),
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
    /// unrounded). The clip keeps its media when its speed changes.
    fn time_of(&self, map: &TimeMap, m: f64) -> f64 {
        if self.reverse { map.timeline_at(self.source_out) - map.timeline_at(m + 1.0) } else { map.timeline_at(m) - map.timeline_at(self.source_in) }
    }

    fn media_at(&self, map: &TimeMap, t: f64) -> f64 {
        if self.reverse { map.media_at(map.timeline_at(self.source_out) - t) - 1.0 } else { map.media_at(map.timeline_at(self.source_in) + t) }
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

    /// Place every key `delta` further along the timeline. Err holds the longest move that keeps the
    /// speed keys on the clip's media, when `delta` is too long.
    pub fn place(&mut self, delta: i64) -> Result<(), i64> {
        self.placed.clear();
        let delta_f = delta as f64;
        let target = |k: &Keyframe| self.time_of(&self.map, k.time.0 as f64) + delta_f;
        let targets: Vec<f64> = self.speed.iter().map(|(_, k)| target(k)).collect();
        let mut at: Vec<f64> = self.speed.iter().map(|(_, k)| k.time.0 as f64).collect();
        let mut solved = 0;
        // The keys still to place keep their distance to the one being placed, so a group that moves
        // as one is placed by its first key.
        while solved < at.len() {
            let Some(map) = self.curve(&at) else { break };
            let (first, last) = self.media;
            let misses = |m: f64, want: f64| m < first - 1.0 || m > last + 1.0 || (self.time_of(&map, m) - want).abs() > CLOSE;
            let miss = (solved..at.len()).find(|&i| at.get(i).zip(targets.get(i)).is_some_and(|(m, t)| misses(*m, *t)));
            let Some(i) = miss else { break };
            let Some(&want) = targets.get(i) else { break };
            self.solve(&mut at, i, want).map_err(|short| (delta_f - short).round() as i64)?;
            solved = i + 1;
        }
        let map = if at.is_empty() { None } else { self.curve(&at) };
        let map = map.as_ref().unwrap_or(&self.map);
        let mut placed: Vec<(usize, Tick)> = self.speed.iter().zip(&at).map(|((i, _), m)| (*i, Tick(m.round() as i64))).collect();
        placed.extend(self.other.iter().map(|(i, k)| (*i, Tick(self.media_at(map, target(k)).round() as i64))));
        self.placed = placed;
        Ok(())
    }

    /// Move key `i` (and the ones after it, as far) to the media time that plays at `want`. Err holds
    /// how far past the clip's media that is, along the timeline.
    fn solve(&self, at: &mut [f64], i: usize, want: f64) -> Result<(), f64> {
        let Some(&from) = at.get(i) else { return Ok(()) };
        let start = at.to_vec();
        // how late (positive) the key plays at media time `m`
        let late = |m: f64| {
            let shifted: Vec<f64> = start.iter().enumerate().map(|(j, s)| if j < i { *s } else { s + (m - from) }).collect();
            self.curve(&shifted).map_or(0.0, |map| self.time_of(&map, m) - want)
        };
        // (media, lateness) of the two ends of the search: first too early, then too late
        let (lo, hi) = self.media;
        let (first, last) = if self.reverse { (hi, lo) } else { (lo, hi) };
        let (mut a, mut b) = ((first, late(first)), (last, late(last)));
        if a.1 > CLOSE {
            return Err(-a.1);
        }
        if b.1 < -CLOSE {
            return Err(-b.1);
        }
        let mut m = if b.1 <= 0.0 { b.0 } else { a.0 };
        if a.1 < 0.0 && b.1 > 0.0 {
            for step in 0..MAX_STEPS {
                if (b.0 - a.0).abs() <= 1.0 {
                    break;
                }
                // the place is a straight line in `m` between two other keys: aim, and halve what
                // is left every other step for when it isn't
                m = if step % 2 == 0 { (a.0 * b.1 - b.0 * a.1) / (b.1 - a.1) } else { (a.0 + b.0) / 2.0 };
                let l = late(m);
                if l.abs() <= CLOSE / 4.0 {
                    break;
                }
                if l < 0.0 {
                    a = (m, l);
                } else {
                    b = (m, l);
                }
            }
        }
        for v in at.iter_mut().skip(i) {
            *v += m - from;
        }
        Ok(())
    }
}
