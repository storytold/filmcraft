//! Close internal gaps shared by picture overlays without rippling the underlying sequence.

use std::collections::HashMap;

use filmcraft_project::{ClipId, Sequence, Track, TrackKind};
use filmcraft_time::{Tick, TimeRange};

use super::{EditError, Result};

/// A continuous picture under the whole run distinguishes overlays from alternating cuts.
/// A caption or music bed alone must never cause a picture track to be packed.
fn covers_run(track: &Track, start: Tick, end: Tick) -> bool {
    let mut until = start;
    for clip in &track.items {
        if clip.start > until {
            break;
        }
        if clip.enabled {
            until = until.max(clip.end());
            if until >= end {
                return true;
            }
        }
    }
    false
}

/// Close only time empty on *all* layers above a continuous base picture. A title
/// starting late in a shot follows the shot even when it is the only item on its track.
/// Returns the number and total duration of the gaps removed.
pub fn close_gaps(q: &mut Sequence, within: TimeRange) -> Result<(usize, Tick)> {
    let mut tracks = q.video_tracks.iter();
    let Some(base) = tracks.find(|t| !t.items.is_empty()) else { return Ok((0, Tick::ZERO)) };
    let mut clips: Vec<_> = tracks.flat_map(|t| &t.items).collect();
    clips.sort_unstable_by_key(|c| c.start);
    let Some(first) = clips.first() else { return Ok((0, Tick::ZERO)) };
    let start = first.start;
    let mut until = start;
    let mut shifts = HashMap::new();
    let mut count = 0;
    let mut closed = Tick::ZERO;
    for clip in clips {
        if until < clip.start && until >= within.start && clip.start <= within.end() {
            count += 1;
            closed += clip.start - until;
        }
        until = until.max(clip.end());
        if closed > Tick::ZERO {
            shifts.insert(clip.id, closed);
        }
    }
    if count == 0 || !base.enabled || !covers_run(base, start, until) {
        return Ok((0, Tick::ZERO));
    }

    // An audio collision or a split group can invalidate the whole plan on a later track.
    let mut next = q.clone();
    apply_shifts(&mut next, shifts)?;
    *q = next;
    Ok((count, closed))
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
