//! Close internal gaps shared by picture overlays without rippling the underlying sequence.

use std::collections::{BTreeSet, HashMap};

use filmcraft_project::{ClipId, Sequence, Track, TrackKind};
use filmcraft_time::{Tick, TimeRange};

use super::{EditError, Result};

/// The lowest enabled picture at each instant owns that section. Adjacent cuts
/// on the same track leave it continuous. Never treat a shifted shot as a second
/// base for the titles above it.
fn base_sections(tracks: &[Track]) -> Vec<(usize, TimeRange)> {
    let mut edges = Vec::new();
    for (index, track) in tracks.iter().enumerate().filter(|(_, track)| track.enabled) {
        for clip in track.items.iter().filter(|clip| clip.enabled) {
            edges.push((clip.start, index, true));
            edges.push((clip.end(), index, false));
        }
    }
    // Ends precede starts at a cut on the same track. Inspect the active set
    // only after processing all edges at that time.
    edges.sort_unstable();
    let mut active = BTreeSet::new();
    let mut sections = Vec::new();
    let mut start = Tick::ZERO;
    for group in edges.chunk_by(|a, b| a.0 == b.0) {
        let previous = active.first().copied();
        for &(_, index, begins) in group {
            if begins {
                active.insert(index);
            } else {
                active.remove(&index);
            }
        }
        if previous != active.first().copied() {
            let at = group[0].0;
            if let Some(index) = previous {
                sections.push((index, TimeRange::from_bounds(start, at)));
            }
            start = at;
        }
    }
    sections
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
        // A shot continuing beyond this section cannot follow the ripple. Moving
        // earlier shots would only transfer the gap to the cut before that shot.
        if clips.iter().any(|c| c.end() > base.end()) {
            return;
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
            if first.start < base.start {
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
    for (index, base) in base_sections(&q.video_tracks) {
        if base.start < within.end() && base.end() > within.start {
            plan.section(&q.video_tracks[index + 1..], base, within);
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
