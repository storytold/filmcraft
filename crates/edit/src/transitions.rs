//! Applied transitions: where one may sit over its cut, its alignment, and moving / resizing /
//! removing one (Effect Controls' Duration and Alignment, dragging its edges or its middle in the
//! Timeline, Delete).
//!
//! Premiere (Align transitions; Change transition duration): a transition between two clips stays
//! over their cut, "Center at Cut", "Start at Cut", "End at Cut" or, once dragged off-centre,
//! "Custom Start". Changing its duration moves both ends equally for Center at Cut / Custom Start,
//! only the end for Start at Cut and only the beginning for End at Cut. A one-sided transition (a
//! fade from or to nothing) starts or ends at its clip's edge.
//!
//! Premiere limits a transition by the media its clips have beyond the cut (handles). FilmCraft
//! does not check handles when applying one, so here a transition may cover at most the clips it
//! joins: from the outgoing clip's start to the incoming clip's end. Two transitions on one clip,
//! one at each end of it, do not cross: each grows up to the other, and where an edit leaves them
//! too little room they share the clip ([`keep_apart`]).

use std::collections::HashMap;

use filmcraft_project::{ClipId, Sequence, Track, TrackItem, Transition, TransitionAlign, TransitionId};
use filmcraft_time::Tick;

use crate::{Edge, EditError, Result};

/// How a transition sits on its cut, as Effect Controls' Alignment menu shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Center,
    Start,
    End,
    /// Premiere's "Custom Start": dragged to a place over the cut that is none of the others.
    Custom,
}

impl Alignment {
    pub const MENU: [Alignment; 3] = [Alignment::Center, Alignment::Start, Alignment::End];

    pub fn id(self) -> &'static str {
        match self {
            Alignment::Center => "center",
            Alignment::Start => "start",
            Alignment::End => "end",
            Alignment::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Alignment::Center => "Center at Cut",
            Alignment::Start => "Start at Cut",
            Alignment::End => "End at Cut",
            Alignment::Custom => "Custom Start",
        }
    }

    /// `center`, `start` or `end` (Custom Start is reached by moving a transition, not chosen).
    pub fn parse(s: &str) -> Option<Alignment> {
        Alignment::MENU.into_iter().find(|a| a.id().eq_ignore_ascii_case(s) || a.label().eq_ignore_ascii_case(s))
    }
}

/// Where a transition may be: `(earliest start, cut, latest end)`. Between two clips that is the
/// outgoing clip's start, the cut and the incoming clip's end; for a fade to or from nothing the cut
/// is its clip's edge. A transition at the other end of one of its clips ends that room, or where the
/// two already cross, leaves it as it is now. `None` when its clips are gone.
pub fn bounds(track: &Track, tr: &Transition) -> Option<(Tick, Tick, Tick)> {
    if let Some(span) = track.multicam_fade_span(tr) {
        let cut = if tr.to.is_some() { span.start } else { span.end() };
        return Some((span.start, cut, span.end()));
    }
    let from = tr.from.and_then(|c| track.item(c));
    let to = tr.to.and_then(|c| track.item(c));
    let (lo, cut, hi) = match (from, to) {
        (Some(f), Some(t)) => (f.start, t.start, t.end()),
        (None, Some(t)) => (t.start, t.start, t.end()),
        (Some(f), None) => (f.start, f.end(), f.end()),
        (None, None) => return None,
    };
    let (before, after) = neighbours(track, tr);
    let lo = before.map_or(lo, |x| lo.max(x.end().min(tr.start)));
    let hi = after.map_or(hi, |x| hi.min(x.start.max(tr.end())));
    Some((lo, cut, hi))
}

/// The transitions at the other ends of the clips `tr` joins: the one at its outgoing clip's start and the one at its
/// incoming clip's end; where two meet at that cut, the one that [`reaches_further`] into the clip. The audio fades of a
/// multicamera clip ([`Track::multicam_fade_span`]) may cross: one is neither among them nor has any itself.
fn neighbours<'a>(track: &'a Track, tr: &Transition) -> (Option<&'a Transition>, Option<&'a Transition>) {
    if track.multicam_fade_span(tr).is_some() {
        return (None, None);
    }
    let find = |edge: Edge, wanted: &dyn Fn(&Transition) -> bool| {
        let others = track.transitions.iter().filter(|x| x.id != tr.id && wanted(x) && track.multicam_fade_span(x).is_none());
        others.reduce(|kept, x| if reaches_further(edge, x, kept) { x } else { kept })
    };
    (find(Edge::In, &|x| tr.from.is_some() && x.to == tr.from), find(Edge::Out, &|x| tr.to.is_some() && x.from == tr.to))
}

/// Whether `x` reaches further into a clip than `other`, both transitions at that `edge` of it: at its start the one that
/// ends later, at its end the one that starts earlier.
fn reaches_further(edge: Edge, x: &Transition, other: &Transition) -> bool {
    match edge {
        Edge::In => x.end() > other.end(),
        Edge::Out => x.start < other.start,
    }
}

/// How much of a clip of `length` the transition at its start keeps, when it covers `head` of the clip and the one at
/// its end `tail`, so the two meet: a share by their lengths, on a whole `frame`, at least one for each. `None` when
/// they do not cross, or the clip has not a frame for each.
fn share(length: Tick, head: Tick, tail: Tick, frame: Tick) -> Option<Tick> {
    let frame = frame.max(Tick(1));
    let (head, tail) = (head.min(length), tail.min(length));
    if head.0.saturating_add(tail.0) <= length.0 || head <= Tick::ZERO || tail <= Tick::ZERO || length.0 < frame.0.saturating_mul(2) {
        return None;
    }
    let keep = i128::from(length.0) * i128::from(head.0) / (i128::from(head.0) + i128::from(tail.0));
    let frames = (keep + i128::from(frame.0) / 2) / i128::from(frame.0) * i128::from(frame.0);
    Some(Tick(frames as i64).clamp(frame, length - frame))
}

/// The alignment a transition is stored with (interchange): Custom Start has no variant, its span says it all.
pub(crate) fn stored_alignment(tr: &Transition, cut: Tick, frame: Tick) -> TransitionAlign {
    match alignment(tr, cut, frame) {
        Alignment::Start => TransitionAlign::StartAtCut,
        Alignment::End => TransitionAlign::EndAtCut,
        Alignment::Center | Alignment::Custom => TransitionAlign::CenterAtCut,
    }
}

/// Shortens the transitions at the two ends of a clip that cross on it, as an edit that made the clip shorter or a
/// paste can leave them, so they meet ([`share`]). Crossed, neither could be resized: each covered the other's end.
pub fn keep_apart(track: &mut Track, frame: Tick) {
    keep_apart_since(track, None, frame);
}

/// [`keep_apart`] after an edit, where `before` is the track as it was: a clip that kept its place and its two
/// transitions is left alone, unless one of them was a multicamera audio fade and no longer is. Fades that crossed before the
/// edit (a project made before they shared their clip can hold them) are so not rewritten by an edit elsewhere on the
/// track.
pub fn keep_apart_since(track: &mut Track, before: Option<&Track>, frame: Tick) {
    if track.transitions.len() < 2 {
        return;
    }
    // the same one of two that meet at a cut as `neighbours` finds
    let reaching = |edge: Edge, clip: fn(&Transition) -> Option<ClipId>| {
        let mut at: HashMap<ClipId, usize> = HashMap::new();
        for (n, x) in track.transitions.iter().enumerate() {
            let Some(clip) = clip(x) else { continue };
            if track.multicam_fade_span(x).is_some() {
                continue;
            }
            let kept = at.entry(clip).or_insert(n);
            if reaches_further(edge, x, &track.transitions[*kept]) {
                *kept = n;
            }
        }
        at
    };
    let (at_start, at_end) = (reaching(Edge::In, |x| x.to), reaching(Edge::Out, |x| x.from));
    for item in &track.items {
        let (Some(&head), Some(&tail)) = (at_start.get(&item.id), at_end.get(&item.id)) else { continue };
        let (first, last) = (&track.transitions[head], &track.transitions[tail]);
        if let Some(old) = before {
            // one that was a multicamera audio fade, and so could cross, is looked at
            let same = |x: &Transition| old.transitions.iter().find(|o| o.id == x.id) == Some(x) && old.multicam_fade_span(x).is_none();
            let kept = |o: &TrackItem| (o.start, o.duration) == (item.start, item.duration);
            if old.item(item.id).is_some_and(kept) && same(first) && same(last) {
                continue;
            }
        }
        let Some(keep) = share(item.duration, first.end() - item.start, item.end() - last.start, frame) else { continue };
        let meet = item.start + keep;
        let first = &mut track.transitions[head];
        first.duration = first.duration.min(meet - first.start);
        first.align = stored_alignment(first, item.start, frame);
        let last = &mut track.transitions[tail];
        let end = last.end();
        last.start = last.start.max(meet);
        last.duration = end - last.start;
        last.align = stored_alignment(last, item.end(), frame);
    }
}

/// `tr`, a transition about to be added, as long as the ones at the other ends of its clips leave it: it shares a clip
/// that is too short for both. One centred on its cut stays centred. Where `tr` takes the place of a transition
/// that is already there, it gets that one's room and no more: the transitions at the other ends stay as they are,
/// however often the place is filled again.
pub fn fit(track: &Track, tr: &Transition, frame: Tick) -> Transition {
    let mut out = tr.clone();
    let item = |c: Option<ClipId>| c.and_then(|c| track.item(c));
    // Those `add_transition` takes away for `tr`, by the clip end they are on. The room one of them leaves is used
    // only when it covered at least a frame of that clip and at least a frame is free: a transition that starts (or
    // ends) on its cut had none there, and the two share the clip.
    let replaced = || track.transitions.iter().filter(|x| x.id != tr.id && x.range().overlaps(&tr.range()));
    let (old_head, old_tail) = (replaced().find(|x| x.from == tr.from), replaced().find(|x| x.to == tr.to));
    let (before, after) = neighbours(track, tr);
    let mut end = tr.end();
    if let (Some(x), Some(clip)) = (before, item(tr.from)) {
        if old_head.is_some_and(|old| x.end() <= old.start && old.start <= clip.end() - frame) && x.end() > out.start {
            out.start = x.end();
        } else if let Some(keep) = share(clip.duration, x.end() - clip.start, clip.end() - tr.start, frame) {
            out.start = clip.start + keep;
        }
    }
    if let (Some(x), Some(clip)) = (after, item(tr.to)) {
        if old_tail.is_some_and(|old| x.start >= old.end() && old.end() >= clip.start + frame) && x.start < end {
            end = x.start;
        } else if let Some(keep) = share(clip.duration, tr.end() - clip.start, clip.end() - x.start, frame) {
            end = clip.start + keep;
        }
    }
    if tr.align == TransitionAlign::CenterAtCut
        && (out.start, end) != (tr.start, tr.end())
        && let Some(cut) = item(tr.to).map(|clip| clip.start)
    {
        let side = (cut - out.start).min(end - cut);
        (out.start, end) = (cut - side, cut + side);
    }
    out.duration = end - out.start;
    out
}

/// Shortens the transitions at the other ends of the clips `tr` joins, so that `tr` has the room it covers.
pub(crate) fn make_room(track: &mut Track, tr: &Transition, frame: Tick) {
    let (before, after) = neighbours(track, tr);
    let (before, after) = (before.map(|x| x.id), after.map(|x| x.id));
    let cut = |clip: Option<ClipId>, at: fn(&filmcraft_project::TrackItem) -> Tick| clip.and_then(|c| track.item(c)).map(at);
    let (start, end) = (cut(tr.from, |clip| clip.start), cut(tr.to, |clip| clip.end()));
    for x in &mut track.transitions {
        if Some(x.id) == before && x.start < tr.start && x.end() > tr.start {
            x.duration = tr.start - x.start;
            x.align = start.map_or(x.align, |cut| stored_alignment(x, cut, frame));
        } else if Some(x.id) == after && x.end() > tr.end() && x.start < tr.end() {
            x.duration = x.end() - tr.end();
            x.start = tr.end();
            x.align = end.map_or(x.align, |cut| stored_alignment(x, cut, frame));
        }
    }
}

/// A transition's alignment on `cut`. Centred means within half a `frame` of the cut, as
/// centring an odd number of frames lands on a frame boundary.
pub fn alignment(tr: &Transition, cut: Tick, frame: Tick) -> Alignment {
    match (tr.from, tr.to) {
        (None, Some(_)) => return Alignment::Start,
        (Some(_), None) => return Alignment::End,
        _ => {}
    }
    if tr.start == cut {
        Alignment::Start
    } else if tr.end() == cut {
        Alignment::End
    } else if (tr.start.0.saturating_mul(2).saturating_add(tr.duration.0) - cut.0.saturating_mul(2)).abs() <= frame.0.max(0) {
        Alignment::Center
    } else {
        Alignment::Custom
    }
}

fn find(seq: &Sequence, id: TransitionId) -> Option<(&Track, &Transition)> {
    seq.all_tracks().find_map(|t| t.transitions.iter().find(|x| x.id == id).map(|x| (t, x)))
}

/// Where a transition would start for `duration` and `align`, keeping its cut (and, for Center
/// at Cut / Custom Start, its centre; `snap` puts a centred start on a frame).
pub fn start_for(seq: &Sequence, id: TransitionId, duration: Tick, align: Alignment, frame: Tick, snap: impl Fn(Tick) -> Tick) -> Option<Tick> {
    let (track, tr) = find(seq, id)?;
    let (_, cut, _) = bounds(track, tr)?;
    let one_sided = alignment(tr, cut, frame);
    let align = match one_sided {
        Alignment::Start | Alignment::End if tr.from.is_none() || tr.to.is_none() => one_sided,
        _ => align,
    };
    Some(match align {
        Alignment::Start => cut,
        Alignment::End => cut - duration,
        Alignment::Center => snap(cut - duration.mul_ratio(1, 2)),
        // Custom Start: the ends move equally, around where it is now
        Alignment::Custom => snap(tr.start + tr.duration.mul_ratio(1, 2) - duration.mul_ratio(1, 2)),
    })
}

/// Move / resize a transition to cover `start .. start + duration`. Refused (leaving the sequence
/// as it was) when its track is locked, it would be shorter than `min`, it would leave its clips or
/// cross another transition on them, or it would no longer touch its cut (a one-sided one must keep its edge).
pub fn set_span(seq: &mut Sequence, id: TransitionId, start: Tick, duration: Tick, min: Tick, frame: Tick) -> Result<()> {
    let (track, tr) = find(seq, id).ok_or_else(|| EditError::Other(format!("no transition {}", id.0)))?;
    if track.locked {
        return Err(EditError::Locked);
    }
    let (lo, cut, hi) = bounds(track, tr).ok_or_else(|| EditError::Other("the transition's clips are gone".into()))?;
    if duration < min.max(Tick(1)) {
        return Err(EditError::Other("a transition lasts at least one frame".into()));
    }
    let end = start.0.checked_add(duration.0).map(Tick).ok_or_else(|| EditError::Other("transition out of range".into()))?;
    if start < lo || end > hi {
        return Err(EditError::Other("a transition can't extend past the clips it joins or over another one on them".into()));
    }
    let on_cut = match (tr.from, tr.to) {
        (None, Some(_)) => start == cut,
        (Some(_), None) => end == cut,
        _ => start <= cut && cut <= end,
    };
    if !on_cut {
        return Err(EditError::Other(if tr.from.is_some() && tr.to.is_some() {
            "a transition between two clips must stay over their cut".into()
        } else {
            "a one-sided transition stays on its clip's edge".into()
        }));
    }
    let tid = track.id;
    let Some(x) = seq.track_mut(tid).and_then(|t| t.transitions.iter_mut().find(|x| x.id == id)) else {
        return Err(EditError::Other(format!("no transition {}", id.0)));
    };
    x.start = start;
    x.duration = duration;
    x.align = stored_alignment(x, cut, frame);
    Ok(())
}

/// Where dragging a transition by `delta` in the Timeline puts it, as `(start, duration)`. Its
/// middle (`edge` None) slides it over the cut. An end trims that end only (Premiere shows the
/// Trim-In / Trim-Out icon there): the other end stays, whatever the alignment, so a Center at
/// Cut transition becomes Custom Start. (A typed duration, in Effect Controls or Set Transition
/// Duration, follows the alignment instead: see [`start_for`].) A fade to or from nothing keeps
/// its clip-edge end, and does not slide. Always clamped to where it may be ([`bounds`], over the
/// cut, at least one `frame`). `None` when its clips are gone.
pub fn drag_span(track: &Track, tr: &Transition, edge: Option<Edge>, delta: Tick, frame: Tick) -> Option<(Tick, Tick)> {
    let (lo, cut, hi) = bounds(track, tr)?;
    let frame = frame.max(Tick(1));
    let (s0, e0, d0) = (tr.start, tr.end(), tr.duration);
    let one_sided = tr.from.is_none() || tr.to.is_none();
    let unchanged = Some((s0, d0));
    match edge {
        None if one_sided => unchanged,
        None => {
            let (min_s, max_s) = (lo.max(cut - d0), (hi - d0).min(cut));
            if min_s > max_s { unchanged } else { Some(((s0 + delta).clamp(min_s, max_s), d0)) }
        }
        Some(Edge::In) if tr.from.is_none() => unchanged,
        Some(Edge::In) => {
            let max_s = cut.min(e0 - frame).max(lo);
            let st = (s0 + delta).clamp(lo, max_s);
            Some((st, e0 - st))
        }
        Some(Edge::Out) if tr.to.is_none() => unchanged,
        Some(Edge::Out) => {
            let min_e = cut.max(s0 + frame).min(hi);
            let en = (e0 + delta).clamp(min_e, hi);
            Some((s0, en - s0))
        }
    }
}

/// Remove transitions (on unlocked tracks). Returns how many went.
pub fn remove(seq: &mut Sequence, ids: &[TransitionId]) -> Result<usize> {
    if seq.all_tracks().any(|t| t.locked && t.transitions.iter().any(|x| ids.contains(&x.id))) {
        return Err(EditError::Locked);
    }
    let mut n = 0;
    for t in seq.all_tracks_mut() {
        let before = t.transitions.len();
        t.transitions.retain(|x| !ids.contains(&x.id));
        n += before - t.transitions.len();
    }
    if n == 0 { Err(EditError::Nothing) } else { Ok(n) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{ItemId, Label, Project, SequenceSettings, TrackItem, TrackKind, find_effect};
    use filmcraft_time::FrameRate;

    const R: FrameRate = FrameRate::FPS_24;

    fn f(n: i64) -> Tick {
        R.tick_of(n)
    }

    fn clip(id: u64, start: i64, dur: i64) -> TrackItem {
        TrackItem {
            custom_label_color: None,
            id: ClipId(id),
            item: ItemId(1),
            name: format!("c{id}"),
            label: Label::Iris,
            start: f(start),
            duration: f(dur),
            source_in: Tick::ZERO,
            speed: 1.0,
            reverse: false,
            enabled: true,
            link: None,
            group: None,
            effects: vec![],
            markers: vec![],
            gain_db: 0.0,
            frame_hold: None,
            scale_to_frame: false,
            essential: None,
            multicam: None,
            time_interpolation: Default::default(),
            maintain_pitch: false,
            hold_filters: false,
            field_options: None,
            source_channels: Vec::new(),
            audio_stream: 0,
            graphic: None,
        }
    }

    fn transition(id: u64, start: i64, dur: i64, from: Option<u64>, to: Option<u64>) -> Transition {
        // any effect: these tests are about where the transition sits
        let effect = find_effect("opacity").unwrap().instance();
        Transition {
            id: TransitionId(id),
            effect,
            start: f(start),
            duration: f(dur),
            from: from.map(ClipId),
            to: to.map(ClipId),
            align: TransitionAlign::CenterAtCut,
            reverse: false,
        }
    }

    /// V1: c1 0..48, c2 48..96, c3 96..144; a centred 24-frame transition on 48 (id 1), a fade in
    /// at 0 (id 2) and a fade out at 144 (id 3).
    fn seq() -> Sequence {
        let mut p = Project::new("t");
        let s = p.new_sequence("s", SequenceSettings { frame_rate: R, ..Default::default() }, 1, 0, None);
        let mut q = p.sequence(s).unwrap().clone();
        let t = &mut q.video_tracks[0];
        t.items = vec![clip(1, 0, 48), clip(2, 48, 48), clip(3, 96, 48)];
        t.transitions = vec![transition(1, 36, 24, Some(1), Some(2)), transition(2, 0, 12, None, Some(1)), transition(3, 132, 12, Some(3), None)];
        q
    }

    fn span(q: &Sequence, id: u64) -> (Tick, Tick) {
        let x = q.video_tracks[0].transitions.iter().find(|x| x.id.0 == id).unwrap();
        (x.start, x.duration)
    }

    fn align(q: &Sequence, id: u64) -> Alignment {
        let (t, x) = find(q, TransitionId(id)).unwrap();
        let (_, cut, _) = bounds(t, x).unwrap();
        alignment(x, cut, f(1))
    }

    #[test]
    fn alignment_reads_the_span() {
        let mut q = seq();
        assert_eq!((align(&q, 1), align(&q, 2), align(&q, 3)), (Alignment::Center, Alignment::Start, Alignment::End));
        set_span(&mut q, TransitionId(1), f(48), f(24), f(1), f(1)).unwrap();
        assert_eq!(align(&q, 1), Alignment::Start);
        set_span(&mut q, TransitionId(1), f(24), f(24), f(1), f(1)).unwrap();
        assert_eq!(align(&q, 1), Alignment::End);
        set_span(&mut q, TransitionId(1), f(40), f(24), f(1), f(1)).unwrap();
        assert_eq!(align(&q, 1), Alignment::Custom);
        // an odd centred duration sits half a frame off the cut and is still Center at Cut
        set_span(&mut q, TransitionId(1), f(42), f(13), f(1), f(1)).unwrap();
        assert_eq!(align(&q, 1), Alignment::Center);
    }

    #[test]
    fn duration_changes_follow_the_alignment() {
        let q = seq();
        let snap = |t: Tick| R.snap(t);
        // Center at Cut: both ends move
        assert_eq!(start_for(&q, TransitionId(1), f(36), Alignment::Center, f(1), snap), Some(f(30)));
        // Start at Cut: only the end moves; End at Cut: only the beginning
        assert_eq!(start_for(&q, TransitionId(1), f(36), Alignment::Start, f(1), snap), Some(f(48)));
        assert_eq!(start_for(&q, TransitionId(1), f(36), Alignment::End, f(1), snap), Some(f(12)));
        // a one-sided transition keeps its edge whatever is asked
        assert_eq!(start_for(&q, TransitionId(2), f(20), Alignment::Center, f(1), snap), Some(f(0)));
        assert_eq!(start_for(&q, TransitionId(3), f(20), Alignment::Center, f(1), snap), Some(f(124)));
    }

    #[test]
    fn custom_start_resizes_around_its_middle() {
        let mut q = seq();
        set_span(&mut q, TransitionId(1), f(40), f(20), f(1), f(1)).unwrap();
        assert_eq!(start_for(&q, TransitionId(1), f(10), Alignment::Custom, f(1), |t| R.snap(t)), Some(f(45)));
    }

    #[test]
    fn spans_stay_on_the_cut_and_inside_the_clips() {
        let mut q = seq();
        let before = q.clone();
        for (id, start, dur) in [
            (1, -1, 24),  // before the outgoing clip
            (1, 40, 60),  // past the incoming clip's end
            (1, 10, 20),  // entirely before the cut
            (1, 50, 10),  // entirely after it
            (1, 40, 0),   // empty
            (2, 1, 12),   // a fade in must start at its clip's start
            (3, 120, 12), // a fade out must end at its clip's end
            (9, 0, 12),   // no such transition
        ] {
            assert!(set_span(&mut q, TransitionId(id), f(start), f(dur), f(1), f(1)).is_err(), "{id} {start} {dur}");
            assert_eq!(q, before, "refused changes leave the sequence as it was");
        }
        // the whole of both clips is allowed, once no fade takes the start of the first
        assert!(set_span(&mut q, TransitionId(1), f(0), f(96), f(1), f(1)).is_err());
        q.video_tracks[0].transitions.retain(|x| x.id.0 != 2);
        set_span(&mut q, TransitionId(1), f(0), f(96), f(1), f(1)).unwrap();
        assert_eq!(span(&q, 1), (f(0), f(96)));
        // Tick::MAX never overflows
        assert!(set_span(&mut q, TransitionId(1), Tick(i64::MAX - 1), Tick(i64::MAX), f(1), f(1)).is_err());
    }

    fn drag(q: &Sequence, id: u64, edge: Option<Edge>, frames: i64) -> (i64, i64) {
        let (t, x) = find(q, TransitionId(id)).unwrap();
        let (st, d) = drag_span(t, x, edge, f(frames), f(1)).unwrap();
        (R.frame_at(st), R.frame_at(d))
    }

    #[test]
    fn dragging_a_transition() {
        let mut q = seq();
        // centred (36..60 over the cut at 48): an end trims that end only, the other stays
        assert_eq!(drag(&q, 1, Some(Edge::In), -4), (32, 28));
        assert_eq!(drag(&q, 1, Some(Edge::Out), -10), (36, 14));
        assert_eq!(drag(&q, 1, Some(Edge::Out), -100), (36, 12), "the end stops at the cut");
        assert_eq!(drag(&q, 1, Some(Edge::Out), 100), (36, 60), "and at the incoming clip's end");
        assert_eq!(drag(&q, 1, Some(Edge::In), -100), (12, 48), "the start at the fade in on the outgoing clip");
        // the middle slides it, staying over the cut and inside the clips
        assert_eq!(drag(&q, 1, None, 5), (41, 24));
        assert_eq!(drag(&q, 1, None, 100), (48, 24));
        assert_eq!(drag(&q, 1, None, -100), (24, 24));
        // not centred: the other end stays
        set_span(&mut q, TransitionId(1), f(40), f(20), f(1), f(1)).unwrap();
        assert_eq!(drag(&q, 1, Some(Edge::In), -4), (36, 24));
        assert_eq!(drag(&q, 1, Some(Edge::In), 100), (48, 12), "the start stops at the cut");
        assert_eq!(drag(&q, 1, Some(Edge::Out), 6), (40, 26));
        assert_eq!(drag(&q, 1, Some(Edge::Out), -100), (40, 8), "the end stops at the cut");
        // a fade in keeps its start, a fade out its end; neither slides
        assert_eq!(drag(&q, 2, Some(Edge::In), 3), (0, 12));
        assert_eq!(drag(&q, 2, Some(Edge::Out), 3), (0, 15));
        assert_eq!(drag(&q, 2, None, 3), (0, 12));
        assert_eq!(drag(&q, 3, Some(Edge::Out), 3), (132, 12));
        assert_eq!(drag(&q, 3, Some(Edge::In), -3), (129, 15));
        // whatever comes out is a span set_span accepts
        for (id, edge, n) in [(1, Some(Edge::In), -70), (1, None, 33), (2, Some(Edge::Out), 99), (3, Some(Edge::In), -99)] {
            let (t, x) = find(&q, TransitionId(id)).unwrap();
            let (st, d) = drag_span(t, x, edge, f(n), f(1)).unwrap();
            let mut c = q.clone();
            set_span(&mut c, TransitionId(id), st, d, f(1), f(1)).unwrap();
        }
    }

    /// A 10 frame clip at 48 with a fade at each end, `head` and `tail` frames long.
    fn short(head: i64, tail: i64) -> Sequence {
        let mut q = seq();
        let t = &mut q.video_tracks[0];
        t.items = vec![clip(1, 0, 48), clip(2, 48, 10)];
        t.transitions = vec![transition(4, 48, head, None, Some(2)), transition(5, 58 - tail, tail, Some(2), None)];
        q
    }

    /// A transition grows up to the one at the other end of its clip, not over it.
    #[test]
    fn a_transition_stops_at_the_next_one_on_its_clip() {
        let mut q = short(3, 4);
        assert_eq!(drag(&q, 4, Some(Edge::Out), 100), (48, 6));
        assert_eq!(drag(&q, 5, Some(Edge::In), -100), (51, 7));
        assert!(set_span(&mut q, TransitionId(4), f(48), f(7), f(1), f(1)).is_err());
        set_span(&mut q, TransitionId(4), f(48), f(6), f(1), f(1)).unwrap();
        // between clips: a fade in on the outgoing clip, a fade out on the incoming one
        let mut q = seq();
        q.video_tracks[0].transitions.push(transition(6, 80, 16, Some(2), None));
        assert_eq!(drag(&q, 1, Some(Edge::In), -100), (12, 48));
        assert_eq!(drag(&q, 1, Some(Edge::Out), 100), (36, 44));
        assert_eq!(drag(&q, 1, None, 100), (48, 24));
        // two that already cross can be made shorter, not longer
        let q = short(8, 9);
        assert_eq!(drag(&q, 4, Some(Edge::Out), 1), (48, 8));
        assert_eq!(drag(&q, 4, Some(Edge::Out), -5), (48, 3));
        assert_eq!(drag(&q, 5, Some(Edge::In), 6), (55, 3));
    }

    /// After an edit only what it changed is looked at: a clip that kept its place and its two transitions keeps
    /// them as they are, crossing or not.
    #[test]
    fn crossing_transitions_the_edit_did_not_touch_stay() {
        let old = short(8, 9);
        let mut q = old.clone();
        keep_apart_since(&mut q.video_tracks[0], Some(&old.video_tracks[0]), f(1));
        assert_eq!(q, old, "nothing changed, nothing shared");
        // the clip got shorter
        let mut q = old.clone();
        q.video_tracks[0].items[1].duration = f(9);
        q.video_tracks[0].transitions[1].start = f(48);
        keep_apart_since(&mut q.video_tracks[0], Some(&old.video_tracks[0]), f(1));
        assert!(span(&q, 4).0 + span(&q, 4).1 <= span(&q, 5).0, "{:?} {:?}", span(&q, 4), span(&q, 5));
        // one of its transitions got longer
        let mut q = old.clone();
        q.video_tracks[0].transitions[0].duration = f(9);
        keep_apart_since(&mut q.video_tracks[0], Some(&old.video_tracks[0]), f(1));
        assert!(span(&q, 4).0 + span(&q, 4).1 <= span(&q, 5).0, "{:?} {:?}", span(&q, 4), span(&q, 5));
        // it stopped being a multicamera clip, whose audio fades may cross
        let mut old = old;
        old.video_tracks[0].kind = TrackKind::Audio;
        old.video_tracks[0].items[1].multicam = Some(filmcraft_project::multicam::MulticamSel { enabled: true, angle: 0 });
        let mut q = old.clone();
        q.video_tracks[0].items[1].multicam = None;
        keep_apart_since(&mut q.video_tracks[0], Some(&old.video_tracks[0]), f(1));
        assert!(span(&q, 4).0 + span(&q, 4).1 <= span(&q, 5).0, "{:?} {:?}", span(&q, 4), span(&q, 5));
    }

    /// Only the audio fades of a multicamera clip may cross: its video transitions share it like those of any clip.
    #[test]
    fn only_multicam_audio_fades_may_cross() {
        for kind in [TrackKind::Video, TrackKind::Audio] {
            // beside a fade at the clip's other end, and beside a crossfade there
            for there in [transition(4, 48, 8, None, Some(2)), transition(4, 40, 16, Some(1), Some(2))] {
                let mut q = short(1, 1);
                let t = &mut q.video_tracks[0];
                t.kind = kind;
                t.items[1].multicam = Some(filmcraft_project::multicam::MulticamSel { enabled: true, angle: 0 });
                t.transitions = vec![there.clone()];
                let added = transition(6, 50, 8, Some(2), None);
                let may_cross = kind == TrackKind::Audio;

                let planned = fit(t, &added, f(1));
                assert_eq!(planned == added, may_cross, "{kind:?}: planned {planned:?}");
                let mut roomy = t.clone();
                make_room(&mut roomy, &added, f(1));
                assert_eq!(roomy.transitions == [there.clone()], may_cross, "{kind:?}: {:?}", roomy.transitions);
                t.transitions.push(added);
                let crossing = t.transitions.clone();
                keep_apart(t, f(1));
                assert_eq!(t.transitions == crossing, may_cross, "{kind:?}: {:?}", t.transitions);
            }
        }
    }

    /// Two transitions that cross on a clip share it by their lengths, each at least a frame.
    #[test]
    fn crossing_transitions_share_their_clip() {
        let shared = |head, tail| {
            let mut q = short(head, tail);
            keep_apart(&mut q.video_tracks[0], f(1));
            (span(&q, 4), span(&q, 5))
        };
        assert_eq!(shared(3, 7), ((f(48), f(3)), (f(51), f(7))), "they meet: nothing to share");
        assert_eq!(shared(10, 10), ((f(48), f(5)), (f(53), f(5))));
        assert_eq!(shared(10, 5), ((f(48), f(7)), (f(55), f(3))), "by their lengths, on a frame");
        assert_eq!(shared(10, 1), ((f(48), f(9)), (f(57), f(1))));
        // between two clips only the side on the crowded clip gives way
        let mut q = short(5, 8);
        q.video_tracks[0].transitions[0] = transition(4, 38, 18, Some(1), Some(2));
        keep_apart(&mut q.video_tracks[0], f(1));
        assert_eq!((span(&q, 4), span(&q, 5)), ((f(38), f(15)), (f(53), f(5))));
        // one that is added takes its room from the other, whose stored alignment follows
        let mut q = short(5, 2);
        q.video_tracks[0].transitions[0] = transition(4, 40, 16, Some(1), Some(2));
        let tr = q.video_tracks[0].transitions[1].clone();
        let tr = Transition { start: f(52), duration: f(6), ..tr };
        make_room(&mut q.video_tracks[0], &tr, f(1));
        assert_eq!(span(&q, 4), (f(40), f(12)));
        // and what is left alone stays as it is
        let q = seq();
        let mut kept = q.clone();
        keep_apart(&mut kept.video_tracks[0], f(1));
        assert_eq!(kept, q);
    }

    /// One transition ends at a cut where another starts: the one that reaches into the clip is the neighbour, in whatever
    /// order the track holds them. What [`fit`] plans for a transition at the clip's other end is then what stays stored.
    #[test]
    fn the_transition_that_reaches_into_the_clip_is_the_neighbour() {
        let at_start = [transition(4, 40, 8, Some(1), Some(2)), transition(5, 48, 6, None, Some(2))];
        let at_end = [transition(4, 58, 8, Some(2), Some(3)), transition(5, 52, 6, Some(2), None)];
        for (pair, added) in [(at_start, transition(6, 52, 12, Some(2), Some(3))), (at_end, transition(6, 42, 12, Some(1), Some(2)))] {
            for swap in [false, true] {
                let mut q = seq();
                let t = &mut q.video_tracks[0];
                t.items = vec![clip(1, 0, 48), clip(2, 48, 10), clip(3, 58, 48)];
                t.transitions = pair.to_vec();
                if swap {
                    t.transitions.swap(0, 1);
                }
                let planned = fit(t, &added, f(1));
                assert!(planned.duration < added.duration, "swapped {swap}: it shares the clip with the one that reaches into it");
                let mut stored = t.clone();
                make_room(&mut stored, &planned, f(1));
                stored.transitions.push(planned);
                let before = stored.clone();
                keep_apart(&mut stored, f(1));
                assert_eq!(stored, before, "swapped {swap}: the stored edit keeps what was planned");
                // the same two, already crossing in a file
                t.transitions.push(added.clone());
                keep_apart(t, f(1));
                let [reaching, added] = [5, 6].map(|id| t.transitions.iter().find(|x| x.id.0 == id).unwrap().range());
                assert!(reaching.end() <= added.start || added.end() <= reaching.start, "swapped {swap}: {reaching:?} crosses {added:?}");
            }
        }
    }

    /// A centred transition that `fit` shortens stays centred on its cut, also when the incoming clip is a
    /// multicamera clip.
    #[test]
    fn a_fitted_transition_stays_centred_before_a_multicam_clip() {
        for multicam in [false, true] {
            let mut q = seq();
            let t = &mut q.video_tracks[0];
            let mut next = clip(2, 40, 100);
            next.multicam = multicam.then_some(filmcraft_project::multicam::MulticamSel { enabled: true, angle: 0 });
            t.items = vec![clip(1, 0, 40), next];
            t.transitions = vec![transition(2, 0, 30, None, Some(1))];
            let fitted = fit(t, &transition(7, 10, 60, Some(1), Some(2)), f(1));
            assert!(fitted.duration < f(60), "multicam: {multicam}: it gave way to the fade");
            assert_eq!(alignment(&fitted, f(40), f(1)), Alignment::Center, "multicam: {multicam}");
        }
    }

    #[test]
    fn locked_tracks_refuse() {
        let mut q = seq();
        q.video_tracks[0].locked = true;
        assert_eq!(set_span(&mut q, TransitionId(1), f(40), f(20), f(1), f(1)), Err(EditError::Locked));
        assert_eq!(remove(&mut q, &[TransitionId(1)]), Err(EditError::Locked));
    }

    #[test]
    fn remove_takes_only_the_named_transitions() {
        let mut q = seq();
        assert_eq!(remove(&mut q, &[TransitionId(1), TransitionId(3)]), Ok(2));
        let left: Vec<u64> = q.video_tracks[0].transitions.iter().map(|x| x.id.0).collect();
        assert_eq!(left, vec![2]);
        assert_eq!(q.video_tracks[0].items.len(), 3, "the clips stay");
        assert_eq!(remove(&mut q, &[TransitionId(1)]), Err(EditError::Nothing));
    }
}
