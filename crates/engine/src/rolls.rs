//! How far the cuts of a sequence may roll.

use std::cell::Cell;
use std::collections::HashMap;

use filmcraft_edit::{EditCtx, EditError, roll_limit};
use filmcraft_project::{ClipId, ItemId, Sequence, Track, TrackItem, Transition};
use filmcraft_time::Tick;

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
}

impl<'a> RollLimits<'a> {
    /// The cuts of `seq`; a cut takes its linked cuts with it when `follow_links` is on.
    pub fn new(seq: &'a Sequence, follow_links: bool) -> Self {
        READS.set(READS.get() + 1);
        let mut limits =
            RollLimits { clips: HashMap::new(), transitions: HashMap::new(), linked: HashMap::new(), min_duration: seq.settings.frame_rate.frame_duration() };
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
    /// left in each clip. 0 when a cut would roll by another amount (a clip whose Out point is past the end of its
    /// media rolls the other way).
    pub fn clamp(&self, cuts: &[Cut], delta: Tick, ctx: &EditCtx) -> Result<Tick> {
        let mut d = delta;
        for &cut in cuts {
            let x = self.limit(cut, d, ctx)?;
            if x.abs() < d.abs() {
                d = x;
            }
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
        let ctx = EditCtx {
            next_id: &mut next,
            media_duration: &durations,
            media_start: &starts,
            min_duration: self.min_duration,
            keeps_silence: &|c| s.keeps_silence(c),
        };
        self.clamp(&self.cuts(left, right), delta, &ctx)
    }

    fn limit(&self, cut: Cut, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
        let clip = |id: ClipId| {
            let (track, item) = self.clips.get(&id).ok_or(EditError::NoItem(id))?;
            if track.locked { Err(EditError::Locked) } else { Ok(*item) }
        };
        let transitions = self.transitions.get(&cut).into_iter().flatten().copied();
        let kind = self.clips.get(&cut.0).ok_or(EditError::NoItem(cut.0))?.0.kind;
        roll_limit(clip(cut.0)?, clip(cut.1)?, kind, transitions, delta, ctx).map_err(EngineError::from)
    }
}
