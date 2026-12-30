//! Sequence markers that move with the clips they are over.

use std::collections::HashMap;

use filmcraft_project::{ClipId, Sequence, Track, TrackItem};
use filmcraft_time::{Tick, TimeRange};

/// A clip the edit kept: where it was and where it is.
struct KeptClip {
    old: TimeRange,
    new: TimeRange,
}

impl KeptClip {
    fn moved(&self) -> bool {
        self.old != self.new
    }

    /// Where the edit put `t`, a time over the old clip: as far into the new one, in proportion.
    fn place(&self, t: Tick) -> Tick {
        let into = i128::from((t - self.old.start).0) * i128::from(self.new.duration.0) / i128::from(self.old.duration.0);
        self.new.start + Tick(into as i64)
    }
}

/// The clips an edit kept on one track, in order.
struct TrackMap(Vec<KeptClip>);

impl TrackMap {
    fn new(before: &Track, now: &HashMap<ClipId, TimeRange>) -> Self {
        let kept = |i: &TrackItem| now.get(&i.id).map(|new| KeptClip { old: i.range(), new: *new });
        Self(before.items.iter().filter_map(kept).filter(|c| c.old.duration > Tick::ZERO).collect())
    }

    /// Whether `t` is over a clip that moved or was retimed (`moved`), or over one that did neither.
    fn has_clip_at(&self, t: Tick, moved: bool) -> bool {
        self.0.iter().any(|c| c.old.contains(t) && c.moved() == moved)
    }

    /// The start of the first clip from `t` on that moved.
    fn next_move(&self, t: Tick) -> Option<Tick> {
        self.0.iter().find(|c| c.old.start >= t && c.moved()).map(|c| c.old.start)
    }

    /// The end of the last clip that moved.
    fn last_move(&self) -> Option<Tick> {
        self.0.iter().rfind(|c| c.moved()).map(|c| c.old.end())
    }

    /// Where a marker's start at `t` goes, or its end (`end`), which belongs to the clip that ends there. In empty time
    /// it goes with the next clip, but not into the clip before it, unless the edit put them the other way round.
    fn place(&self, t: Tick, end: bool) -> Tick {
        let next = self.0.iter().position(|c| if end { c.old.end() >= t } else { c.old.end() > t }).unwrap_or(self.0.len());
        let clip = self.0.get(next);
        if let Some(clip) = clip.filter(|c| if end { c.old.start < t } else { c.old.start <= t }) {
            return clip.place(t);
        }
        let previous = next.checked_sub(1).map(|n| &self.0[n]);
        let shift = clip.map(|c| c.new.start - c.old.start).or(previous.map(|c| c.new.end() - c.old.end()));
        let before = previous.map(|c| c.new.end()).filter(|end| clip.is_none_or(|next| *end <= next.new.start));
        (t + shift.unwrap_or_default()).max(before.unwrap_or_default())
    }
}

/// The track a marker at `t` goes with, `tracks` being topmost first: the one with the clip it is over, or in empty
/// time the one with the next clip that moved, and after them all the last. A clip that moved comes before one that
/// didn't, so the markers under a title or an adjustment layer over the whole film go with the clips below it.
fn track_at(tracks: &[TrackMap], t: Tick) -> Option<&TrackMap> {
    let over = |moved| tracks.iter().find(|track| track.has_clip_at(t, moved));
    let next = || tracks.iter().filter_map(|track| Some((track.next_move(t)?, track))).min_by_key(|(start, _)| *start);
    let last = || tracks.iter().filter_map(|track| Some((track.last_move()?, track))).max_by_key(|(end, _)| *end);
    over(true).or_else(|| over(false)).or_else(|| next().or_else(last).map(|(_, track)| track))
}

/// Move the sequence markers with the clips after a ripple speed change (`before`: the sequence it started from).
///
/// Both ends of a marker go with the clips of the track its start is over ([`track_at`]); when that would put the end
/// before the start, as with clips that changed order, the marker keeps its length. One that is only over a clip that
/// kept its place, such as a clip on a locked track, stays.
pub fn markers_follow_clips(before: &Sequence, after: &mut Sequence) {
    if after.markers.is_empty() {
        return;
    }
    let now = after.all_tracks().flat_map(|t| &t.items).map(|i| (i.id, i.range())).collect();
    let tracks: Vec<TrackMap> = before.video_tracks.iter().rev().chain(&before.audio_tracks).map(|t| TrackMap::new(t, &now)).collect();
    for m in &mut after.markers {
        let Some(track) = track_at(&tracks, m.start) else { continue };
        let start = track.place(m.start, false);
        if m.duration > Tick::ZERO {
            let end = track.place(m.start + m.duration, true);
            m.duration = if end > start { end - start } else { m.duration };
        }
        m.start = start;
    }
    after.markers.sort_by_key(|m| m.start);
}
