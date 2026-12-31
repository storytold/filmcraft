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
        let prior = frames
            .range(..a.pts)
            .filter_map(|(&pts, picture)| match picture {
                Picture::Decoded(f) => Some((pts, f)),
                Picture::Skipped(p) => p.as_ref().map(|(t, f)| (*t, f)),
            })
            .max_by_key(|(pts, _)| *pts)
            .map(|(pts, f)| (pts, f.clone()));
        frames.insert(a.pts, Picture::Skipped(prior));
    }
    true
}

/// Skipped times and decoded pictures share one budget.
pub(super) fn trim<T>(frames: &mut BTreeMap<i64, Picture<T>>, want: i64, limit: usize) {
    while frames.len() > limit {
        let Some(far) = frames.keys().copied().max_by_key(|p| p.abs_diff(want)) else { break };
        frames.remove(&far);
    }
}
