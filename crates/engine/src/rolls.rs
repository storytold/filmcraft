//! How far the cuts of a sequence may roll.

use std::cell::Cell;
use std::collections::HashMap;

use filmcraft_edit::{EditCtx, EditError, roll_limit, whole_frames_from};
use filmcraft_project::{ClipId, ItemId, Sequence, Track, TrackItem, TrackKind, Transition};
use filmcraft_time::{FrameRate, Tick};

use crate::{EngineError, Result, Session};

/// Two clips that meet at a cut: the outgoing and the incoming one.
pub type Cut = (ClipId, ClipId);

thread_local! {
    /// How many times this thread has read a sequence's cuts ([`RollLimits::reads`]).
    static READS: Cell<u64> = const { Cell::new(0) };
}

/// The cuts of a sequence, read in one walk of it, so that asking about every cut costs one walk and not one per cut:
/// the Timeline asks about each transition in view on every pass.
pub struct RollLimits<'a> {
    clips: HashMap<ClipId, (&'a Track, &'a TrackItem)>,
    transitions: HashMap<Cut, Vec<&'a Transition>>,
    /// The cuts between linked clips on unlocked tracks, by their time and the links of their two clips.
    linked: HashMap<(Tick, u64, u64), Vec<Cut>>,
    min_duration: Tick,
    /// The sequence's frame rate: a roll that moves a picture moves it by whole frames.
    rate: FrameRate,
}

impl<'a> RollLimits<'a> {
    /// The cuts of `seq`; a cut takes its linked cuts with it when `follow_links` is on.
    pub fn new(seq: &'a Sequence, follow_links: bool) -> Self {
        READS.set(READS.get() + 1);
        let rate = seq.settings.frame_rate;
        let mut limits = RollLimits { clips: HashMap::new(), transitions: HashMap::new(), linked: HashMap::new(), min_duration: rate.frame_duration(), rate };
        for track in seq.all_tracks() {
            for item in &track.items {
                limits.clips.entry(item.id).or_insert((track, item));
            }
            for transition in &track.transitions {
                if let (Some(left), Some(right)) = (transition.from, transition.to) {
                    limits.transitions.entry((left, right)).or_default().push(transition);
                }
            }
            if !follow_links || track.locked {
                continue;
            }
            for pair in track.items.windows(2) {
                if let [l, r] = pair
                    && l.end() == r.start
                    && let (Some(left), Some(right)) = (l.link, r.link)
                {
                    limits.linked.entry((r.start, left, right)).or_default().push((l.id, r.id));
                }
            }
        }
        limits
    }

    /// How many times this thread has read a sequence's cuts. Tests check with it that asking about many cuts reads the
    /// sequence once.
    #[doc(hidden)]
    pub fn reads() -> u64 {
        READS.get()
    }

    /// The cuts that roll with the cut between `left` and `right`, as [`crate::commands::linked_roll_pairs`] lists them.
    pub fn cuts(&self, left: ClipId, right: ClipId) -> Vec<Cut> {
        let mut cuts = vec![(left, right)];
        if let (Some((_, l)), Some((_, r))) = (self.clips.get(&left), self.clips.get(&right))
            && let (Some(left_link), Some(right_link)) = (l.link, r.link)
            && let Some(linked) = self.linked.get(&(l.end(), left_link, right_link))
        {
            cuts.extend(linked.iter().filter(|cut| **cut != (left, right)));
        }
        cuts
    }

    /// The delta a roll of every cut in `cuts` can apply together: `delta` clamped by each cut's media and the frame
    /// left in each clip, in whole frames when a picture rolls. 0 when a cut would roll by another amount (a clip whose
    /// Out point is past the end of its media rolls the other way).
    pub fn clamp(&self, cuts: &[Cut], delta: Tick, ctx: &EditCtx) -> Result<Tick> {
        let mut d = delta;
        for &cut in cuts {
            let x = self.limit(cut, d, ctx)?;
            if x.abs() < d.abs() {
                d = x;
            }
        }
        // A picture in the roll stands on frames: a delta asked between two frames, or a partner's limit between two
        // frames (sound trimmed apart with Alt), stops every cut on the frame inside it, so the picture stays on the grid.
        if let Some(at) = self.picture_cut(cuts) {
            d = whole_frames_from(self.rate, at, d);
        }
        if d != Tick::ZERO {
            for &cut in cuts {
                if self.limit(cut, d, ctx)? != d {
                    return Ok(Tick::ZERO);
                }
            }
        }
        Ok(d)
    }

    /// The delta `timeline.roll` would apply to the cut between `left` and `right` for `delta`, without editing.
    pub fn delta(&self, s: &Session, left: ClipId, right: ClipId, delta: Tick) -> Result<Tick> {
        let durations = |id: ItemId| crate::media_duration(&s.project, &s.media, id);
        let starts = |id: ItemId| crate::media_start(&s.project, id);
        let mut next = s.project.next_id;
        let ctx = EditCtx { next_id: &mut next, media_duration: &durations, media_start: &starts, min_duration: self.min_duration };
        self.clamp(&self.cuts(left, right), delta, &ctx)
    }

    /// Where the first cut of `cuts` with a picture on either side stands: the edge a roll counts its frames from.
    pub fn picture_cut(&self, cuts: &[Cut]) -> Option<Tick> {
        let &(_, right) = cuts.iter().find(|&&(left, right)| self.is_picture(left) || self.is_picture(right))?;
        self.clips.get(&right).map(|(_, item)| item.start)
    }

    /// Whether `id` is a clip on a track that is not sound.
    fn is_picture(&self, id: ClipId) -> bool {
        self.clips.get(&id).is_some_and(|(track, _)| track.kind != TrackKind::Audio)
    }

    fn limit(&self, cut: Cut, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
        let clip = |id: ClipId| {
            let (track, item) = self.clips.get(&id).ok_or(EditError::NoItem(id))?;
            if track.locked { Err(EditError::Locked) } else { Ok(*item) }
        };
        let transitions = self.transitions.get(&cut).into_iter().flatten().copied();
        roll_limit(clip(cut.0)?, clip(cut.1)?, transitions, delta, ctx).map_err(EngineError::from)
    }
}
