//! Effect parameters that name a video track by its position: Track Matte Key's Matte, Compound
//! Blur's Blur Layer and Gradient Wipe's Gradient Layer.

use filmcraft_project::effect::TRACK_CHOICES;
use filmcraft_project::{ParamKind, ParamValue, Sequence, TrackId};

/// The video tracks of `seq` from the bottom up, for [`follow`].
pub fn order(seq: &Sequence) -> Vec<TrackId> {
    seq.video_tracks.iter().map(|t| t.id).collect()
}

/// After video tracks were added or removed: each parameter that names a track goes on naming the
/// one it named in `before` ([`order`]), at its new position. One whose track is gone names none.
pub fn follow(seq: &mut Sequence, before: &[TrackId]) {
    let now = order(seq);
    if now == before {
        return;
    }
    let position = |choice: u32| {
        let named = before.get(usize::try_from(choice.checked_sub(1)?).ok()?)?;
        Some(now.iter().zip(1..).find(|(t, _)| *t == named).map_or(0, |(_, n)| n))
    };
    for e in seq.video_tracks.iter_mut().flat_map(|t| &mut t.items).flat_map(|i| &mut i.effects) {
        let Some(def) = e.def() else { continue };
        for p in def.params.iter().filter(|p| p.kind == ParamKind::Choice(TRACK_CHOICES)) {
            if let Some(ParamValue::Choice(c)) = e.params.get_mut(p.id).map(|p| &mut p.value)
                && let Some(new) = position(*c)
            {
                *c = new;
            }
        }
    }
}
