//! Completed WebCodecs requests, kept separately from browser handles for native tests.

use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) struct Attempt {
    pub start: usize,
    pub start_pts: i64,
    pub sample: usize,
    pub pts: i64,
    pub next: usize,
    pub latest: i64,
    pub copying: u32,
    pub flushing: bool,
    pub drained: bool,
}

pub(super) enum Picture<T> {
    Decoded(T),
    Skipped(Option<(i64, T)>),
}

impl<T: Clone> Picture<T> {
    pub(super) fn answer(&self) -> Option<T> {
        match self {
            Self::Decoded(frame) => Some(frame.clone()),
            Self::Skipped(prior) => prior.as_ref().map(|(_, frame)| frame.clone()),
        }
    }
}

/// True releases the decoder to work on another request. Check for a decoded
/// target before eviction, even if other copies are still running.
pub(super) fn finish<T: Clone>(frames: &mut BTreeMap<i64, Picture<T>>, a: Attempt) -> bool {
    if frames.contains_key(&a.pts) {
        return true;
    }
    if a.flushing || a.copying != 0 || a.next <= a.sample || (!a.drained && a.latest <= a.pts) {
        return false;
    }
    // A leading picture from a later group might still be available by starting
    // at the previous keyframe. A file's first group has no such predecessor.
    if a.start == 0 || a.start_pts <= a.pts {
        let prior = nearest_before(frames, a.pts).map(|(_, pts, f)| (pts, f.clone()));
        frames.insert(a.pts, Picture::Skipped(prior));
    }
    true
}

/// Cache key, original presentation time and picture. A skipped entry can
/// refer to an older picture whose own entry has already been evicted.
fn nearest_before<T>(frames: &BTreeMap<i64, Picture<T>>, target: i64) -> Option<(i64, i64, &T)> {
    frames
        .iter()
        .filter_map(|(&key, picture)| match picture {
            Picture::Decoded(f) => Some((key, key, f)),
            Picture::Skipped(p) => p.as_ref().map(|(pts, f)| (key, *pts, f)),
        })
        .filter(|(_, pts, _)| *pts < target)
        .max_by_key(|(_, pts, _)| *pts)
}

/// Skipped times and decoded pictures share one budget.
pub(super) fn trim<T>(frames: &mut BTreeMap<i64, Picture<T>>, want: i64, target: Option<i64>, limit: usize) {
    if frames.len() <= limit {
        return;
    }
    // A thumbnail can collect another request's output while its last copy
    // is pending. Keep the target or its best fallback within the same budget.
    let keep = target.and_then(|pts| if frames.contains_key(&pts) { Some(pts) } else { nearest_before(frames, pts).map(|(key, _, _)| key) });
    // The next request can continue this session beyond its lookahead
    // without decoding those pictures again. Reserve its newest output too.
    let latest = frames.iter().rev().find_map(|(&key, frame)| matches!(frame, Picture::Decoded(_)).then_some(key));
    while frames.len() > limit {
        let Some(far) =
            frames.keys().copied().filter(|&p| (limit == 0 || Some(p) != keep) && (limit < 3 || Some(p) != latest)).max_by_key(|p| p.abs_diff(want))
        else {
            break;
        };
        frames.remove(&far);
    }
}

/// Exclusive end of one feed. When an entire window was consumed without
/// reaching the target, advance by one more bounded window on the next try.
pub(super) fn feed_end(sample: usize, next: usize, len: usize, waiting_for_output: bool) -> usize {
    const LOOKAHEAD: usize = 8;
    let first_end = sample.saturating_add(LOOKAHEAD + 1);
    let end = if waiting_for_output && next >= first_end { next.saturating_add(LOOKAHEAD) } else { first_end };
    end.min(len)
}
