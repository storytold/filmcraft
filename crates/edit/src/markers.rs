//! Sequence markers that move with the clips they are over.

use std::collections::HashMap;

use filmcraft_project::{ClipId, Sequence, TrackItem};
use filmcraft_time::{Tick, TimeRange};

/// A clip that an edit moved or retimed: where it was and where it is.
struct ClipMove {
    old: TimeRange,
    new: TimeRange,
}

impl ClipMove {
    /// Where the edit put `t`, a time over the old clip: as far into the new one, in proportion.
    fn place(&self, t: Tick) -> Tick {
        let into = i128::from((t - self.old.start).0) * i128::from(self.new.duration.0) / i128::from(self.old.duration.0);
        self.new.start + Tick(into as i64)
    }
}

/// What an edit did to the clips it kept, topmost picture first, sounds last.
struct ClipMoves {
    moved: Vec<ClipMove>,
    still: Vec<TimeRange>,
}

impl ClipMoves {
    fn between(before: &Sequence, after: &Sequence) -> Self {
        let items = |q| Sequence::all_tracks(q).flat_map(|t| &t.items);
        let now: HashMap<ClipId, TimeRange> = items(after).map(|i: &TrackItem| (i.id, i.range())).collect();
        let (mut moved, mut still) = (Vec::new(), Vec::new());
        for item in before.video_tracks.iter().rev().chain(&before.audio_tracks).flat_map(|t| &t.items) {
            let old = item.range();
            match now.get(&item.id) {
                Some(new) if *new == old => still.push(old),
                Some(new) if old.duration > Tick::ZERO => moved.push(ClipMove { old, new: *new }),
                _ => {}
            }
        }
        Self { moved, still }
    }

    /// Where a marker's start at `t` goes, or its end (`end`), which belongs to the clip that ends there.
    fn place(&self, t: Tick, end: bool) -> Tick {
        let over = |clip: &TimeRange| if end { clip.start < t && t <= clip.end() } else { clip.contains(t) };
        if let Some(clip) = self.moved.iter().find(|m| over(&m.old)) {
            return clip.place(t);
        }
        if self.still.iter().any(over) || !self.moved.iter().any(|m| m.old.start < t) {
            return t;
        }
        let next = self.moved.iter().filter(|m| m.old.start >= t).min_by_key(|m| m.old.start).map(|m| m.new.start - m.old.start);
        let last = self.moved.iter().max_by_key(|m| m.old.end()).map(|m| m.new.end() - m.old.end());
        t + next.or(last).unwrap_or_default()
    }
}

/// Move the sequence markers with the clips after a ripple speed change (`before`: the sequence it started from).
///
/// A marker over a clip that moved or was retimed goes with it, and one over a clip that did neither (on a locked
/// track) stays. In empty time it goes with the next clip that moved, and after them all with the last. The markers
/// before them stay.
pub fn markers_follow_clips(before: &Sequence, after: &mut Sequence) {
    if after.markers.is_empty() {
        return;
    }
    let clips = ClipMoves::between(before, after);
    for m in &mut after.markers {
        let start = clips.place(m.start, false);
        if m.duration > Tick::ZERO {
            m.duration = (clips.place(m.start + m.duration, true) - start).max(Tick::ZERO);
        }
        m.start = start;
    }
    after.markers.sort_by_key(|m| m.start);
}
