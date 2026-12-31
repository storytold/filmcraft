//! Close internal gaps shared by picture overlays without rippling the underlying sequence.

use std::collections::HashMap;

use filmcraft_project::{ClipId, Sequence, Track, TrackKind};
use filmcraft_time::{Tick, TimeRange};

use super::{EditError, Result};

/// Contiguous enabled shots form one base even when they come from several clips.
fn picture_runs(track: &Track) -> Vec<TimeRange> {
    let mut runs: Vec<TimeRange> = Vec::new();
    if track.enabled {
        for clip in track.items.iter().filter(|clip| clip.enabled) {
            if let Some(last) = runs.last_mut()
                && last.end() == clip.start
            {
                last.duration += clip.duration;
            } else {
                runs.push(clip.range());
            }
        }
    }
    runs
}

#[derive(Default)]
struct Plan {
    shifts: HashMap<ClipId, Tick>,
    count: usize,
    closed: Tick,
}

impl Plan {
    /// Sweep the union of the upper tracks. An overlapping stack belongs together,
    /// including when it straddles a boundary and must stay where it is.
    fn section(&mut self, upper: &[Track], base: TimeRange, within: TimeRange) {
        let mut clips = Vec::new();
        for track in upper {
            let first = track.items.partition_point(|c| c.end() <= base.start);
            clips.extend(track.items[first..].iter().take_while(|c| c.start < base.end()));
        }
        clips.sort_unstable_by_key(|c| c.start);
        let mut rest = clips.as_slice();
        let mut previous = None;
        let mut shift = Tick::ZERO;
        while let Some(first) = rest.first() {
            let mut end = first.end();
            let mut len = 1;
            while let Some(next) = rest.get(len)
                && next.start < end
            {
                end = end.max(next.end());
                len += 1;
            }
            let (stack, tail) = rest.split_at(len);
            rest = tail;
            if first.start < base.start || end > base.end() {
                continue;
            }
            if let Some(start) = previous
                && start < first.start
                && start >= within.start
                && first.start <= within.end()
            {
                self.count += 1;
                shift += first.start - start;
            }
            previous = Some(end);
            if shift > Tick::ZERO {
                self.shifts.extend(stack.iter().map(|c| (c.id, shift)));
            }
        }
        self.closed += shift;
    }
}

/// Close only gaps shared by all overlays above the lowest continuous picture.
/// A break in that picture ends the ripple, even if later titles are on the same track.
pub fn close_gaps(q: &mut Sequence, within: TimeRange) -> Result<(usize, Tick)> {
    let mut plan = Plan::default();
    let runs: Vec<_> = q.video_tracks.iter().map(picture_runs).collect();
    for (index, sections) in runs.iter().enumerate() {
        let upper = &q.video_tracks[index + 1..];
        for &base in sections {
            // A continuous overlay on a lower base fills the gap. It cannot also
            // act as a new base and pack the tracks above it independently.
            let covered = runs[..index].iter().any(|lower| {
                let i = lower.partition_point(|r| r.end() <= base.start);
                lower.get(i).is_some_and(|r| r.start <= base.start && r.end() >= base.end())
            });
            if !covered && base.start < within.end() && base.end() > within.start {
                plan.section(upper, base, within);
            }
        }
    }
    if plan.count > 0 {
        // An audio collision or a split group can invalidate the whole plan on a later track.
        let mut next = q.clone();
        apply_shifts(&mut next, plan.shifts)?;
        *q = next;
    }
    Ok((plan.count, plan.closed))
}

fn apply_shifts(q: &mut Sequence, mut shifts: HashMap<ClipId, Tick>) -> Result<()> {
    let mut links = HashMap::new();
    let mut groups = HashMap::new();
    // Video tracks precede audio tracks. Resolve each sound's shift from its picture.
    for track in q.all_tracks_mut() {
        let mut moved = false;
        for clip in &mut track.items {
            let mut shift = shifts.get(&clip.id).copied().unwrap_or(Tick::ZERO);
            if let Some(link) = clip.link {
                let picture = *links.entry(link).or_insert(shift);
                if track.kind == TrackKind::Audio {
                    shift = picture;
                } else if picture != shift {
                    return Err(EditError::Other("closing gaps would split linked clips".into()));
                }
            }
            if clip.group.is_some_and(|id| *groups.entry(id).or_insert(shift) != shift) {
                return Err(EditError::Other("closing gaps would split a group".into()));
            }
            if shift > Tick::ZERO {
                if track.locked {
                    return Err(EditError::Locked);
                }
                if clip.start < shift {
                    return Err(EditError::Other("linked sound would start before the sequence".into()));
                }
                moved = true;
                shifts.insert(clip.id, shift);
                clip.start -= shift;
            }
        }
        if moved {
            track.check().map_err(EditError::Other)?;
            for tr in &mut track.transitions {
                let from = tr.from.map(|id| shifts.get(&id).copied().unwrap_or(Tick::ZERO));
                let to = tr.to.map(|id| shifts.get(&id).copied().unwrap_or(Tick::ZERO));
                if from.is_some() && to.is_some() && from != to {
                    return Err(EditError::Other("closing gaps would split a transition".into()));
                }
                tr.start -= from.or(to).unwrap_or(Tick::ZERO);
            }
            track.transitions.sort_by_key(|tr| tr.start);
        }
    }
    Ok(())
}
