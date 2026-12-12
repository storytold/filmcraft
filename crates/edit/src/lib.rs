//! Timeline edit algebra.
//!
//! Every function takes a `&mut Sequence` (the engine passes a copy-on-write clone) and either
//! applies the whole edit or returns an error leaving the sequence untouched (functions validate
//! first, or work on a clone). Track items never overlap afterwards (checked in tests).
//!
//! Semantics follow Premiere Pro:
//! - **Overwrite** replaces whatever is under the new item on its track.
//! - **Insert** pushes material right on the target tracks *and every sync-locked, unlocked track*.
//! - **Lift** leaves a gap; **Extract** closes it (ripple) on targeted + sync-locked tracks.
//! - **Ripple delete** removes items and closes the gap; fails if a sync-locked track has material in
//!   the gap (it would lose sync).
//! - Trims: regular, ripple, roll, slip, slide and rate stretch, all limited by media handles and
//!   neighbouring items.
//!
//! Keyframes are stored in media time, so trims and splits never need to move them.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod captions;
pub mod frame_size;
pub mod multicam;
pub mod through;
pub mod transcript;
pub mod transitions;

use std::collections::{HashMap, HashSet};

use filmcraft_project::{ClipId, ItemId, Sequence, Track, TrackId, TrackItem, Transition, TransitionAlign, TransitionId};
use filmcraft_time::{Tick, TimeRange};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("no such track item {0:?}")]
    NoItem(ClipId),
    #[error("no such track {0:?}")]
    NoTrack(TrackId),
    #[error("track is locked")]
    Locked,
    /// Names the sync-locked track (`A2`) whose clip is in the way.
    #[error("this edit would break sync: {0} is sync-locked and has a clip in the way (turn off its sync lock, or lock the track, to make this edit)")]
    SyncLockConflict(String),
    #[error("not enough media (handles) for this trim")]
    NoHandles,
    #[error("edit would make a clip shorter than one frame")]
    TooShort,
    #[error("nothing to do")]
    Nothing,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, EditError>;

/// Supplies fresh ids and media durations to edits.
pub struct EditCtx<'a> {
    pub next_id: &'a mut u64,
    /// Media duration of a project item (None = unlimited, e.g. stills / adjustment layers): the
    /// latest media time its clips may show.
    pub media_duration: &'a dyn Fn(ItemId) -> Option<Tick>,
    /// The earliest media time clips of a project item may show (a subclip that restricts trims
    /// starts at its In point; everything else at 0).
    pub media_start: &'a dyn Fn(ItemId) -> Tick,
    /// Minimum item duration (one sequence frame).
    pub min_duration: Tick,
}

impl EditCtx<'_> {
    pub fn alloc(&mut self) -> u64 {
        let v = *self.next_id;
        *self.next_id += 1;
        v
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimMode {
    Regular,
    Ripple,
}

// ---------------------------------------------------------------------------------------------
// Track-level primitives
// ---------------------------------------------------------------------------------------------

/// Split the item strictly containing `t` into two. Returns the new (right) item's id.
/// `links` maps old link groups to the new group for right-hand pieces (so linked partners split
/// in the same operation stay linked to each other).
pub fn split_track_at(track: &mut Track, t: Tick, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>) -> Option<ClipId> {
    let (old_id, new_id) = split_track_item(track, t, ctx, links)?;
    // transitions: those after the cut that referenced the left piece now reference the right one;
    // a transition spanning the cut on this clip's interior is removed.
    track
        .transitions
        .retain(|tr| !(tr.start < t && t < tr.end() && (tr.from == Some(old_id) || tr.to == Some(old_id)) && !(tr.from.is_some() && tr.to.is_some())));
    for tr in &mut track.transitions {
        if tr.start >= t && tr.from == Some(old_id) {
            tr.from = Some(new_id);
        }
    }
    Some(new_id)
}

/// Split the clip and its link group. The caller places any transitions on the resulting edges.
fn split_track_item(track: &mut Track, t: Tick, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>) -> Option<(ClipId, ClipId)> {
    let idx = track.items.iter().position(|i| i.start < t && t < i.end())?;
    let left = &mut track.items[idx];
    let mut right = left.clone();
    let cut = t - left.start;
    left.duration = cut;
    let new_id = ClipId(ctx.alloc());
    right.id = new_id;
    right.start = t;
    right.duration -= cut;
    // a frame hold advances too: its picture is the held frame, but its effects animate from
    // `source_in` (Hold Filters off), so the right piece continues the animation. With Hold Filters
    // on it is a still, and a graphic reads its layers relative to `source_in`: that stays.
    if !right.reverse {
        if !(right.frame_hold.is_some() && right.hold_filters) {
            right.source_in += Tick((cut.0 as f64 * right.speed.abs()).round() as i64);
        }
    } else {
        // reversed: the left piece now shows the later media; keep content continuous
        let left_ref = &mut track.items[idx];
        let consumed = Tick((cut.0 as f64 * left_ref.speed.abs()).round() as i64);
        let total_src = Tick(((cut + right.duration).0 as f64 * left_ref.speed.abs()).round() as i64);
        right.source_in = left_ref.source_in;
        left_ref.source_in += total_src - consumed;
    }
    if let Some(l) = right.link {
        let nl = *links.entry(l).or_insert_with(|| ctx.alloc());
        right.link = Some(nl);
    }
    let old_id = track.items[idx].id;
    track.items.insert(idx + 1, right);
    Some((old_id, new_id))
}

/// Remove all material in `range` on a track (splitting items at the boundaries).
pub fn clear_track_range(track: &mut Track, range: TimeRange, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>) -> Vec<ClipId> {
    clear_track_range_with_splits(track, range, ctx, links, |_, _| {})
}

fn clear_track_range_with_splits(
    track: &mut Track,
    range: TimeRange,
    ctx: &mut EditCtx,
    links: &mut HashMap<u64, u64>,
    mut on_split: impl FnMut(ClipId, ClipId),
) -> Vec<ClipId> {
    if range.is_empty() {
        return Vec::new();
    }
    for at in [range.start, range.end()] {
        let parent = track.item_at(at).map(|it| it.id);
        if let (Some(parent), Some(child)) = (parent, split_track_at(track, at, ctx, links)) {
            on_split(parent, child);
        }
    }
    let mut removed = Vec::new();
    track.items.retain(|i| {
        let inside = i.start >= range.start && i.end() <= range.end();
        if inside {
            removed.push(i.id);
        }
        !inside
    });
    remove_orphan_transitions(track);
    removed
}

/// Shift every item starting at or after `at` by `delta`.
pub fn shift_track_from(track: &mut Track, at: Tick, delta: Tick) {
    for i in &mut track.items {
        if i.start >= at {
            i.start += delta;
        }
    }
    for tr in &mut track.transitions {
        if tr.start >= at || (tr.end() > at && tr.from.is_none()) {
            tr.start += delta;
        }
    }
    track.sort();
}

/// Open a gap of `dur` at `at` (splitting an item that spans `at`).
pub fn insert_track_gap(track: &mut Track, at: Tick, dur: Tick, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>) {
    split_track_at(track, at, ctx, links);
    shift_track_from(track, at, dur);
}

/// Whether `range` holds no items on a track.
pub fn track_range_empty(track: &Track, range: TimeRange) -> bool {
    !track.items.iter().any(|i| i.range().overlaps(&range))
}

/// Drop transitions whose clips no longer exist or are no longer adjacent to them (a transition
/// between two clips must sit on their cut: the outgoing clip's end = the incoming clip's start).
/// A one-sided fade needs only its clip. `Session::edit` runs this on every sequence an edit
/// changed, so commands need not call it themselves.
pub fn remove_orphan_transitions(track: &mut Track) {
    let ids: HashMap<ClipId, (Tick, Tick)> = track.items.iter().map(|i| (i.id, (i.start, i.end()))).collect();
    track.transitions.retain(|tr| match (tr.from, tr.to) {
        (Some(f), Some(t)) => matches!((ids.get(&f), ids.get(&t)), (Some(&(_, end)), Some(&(start, _))) if end == start),
        (Some(c), None) | (None, Some(c)) => ids.contains_key(&c),
        (None, None) => false,
    });
}

/// Where a transition sits: the incoming clip's start, or the outgoing clip's end for a fade to nothing.
fn transition_anchor(track: &Track, tr: &Transition) -> Option<Tick> {
    match (tr.from, tr.to) {
        (_, Some(to)) => track.item(to).map(|i| i.start),
        (Some(from), None) => track.item(from).map(|i| i.end()),
        (None, None) => None,
    }
}

/// Keep transitions on their edit points after an edit moved cuts (ripple trim, roll, slide, ripple
/// speed change): each transition shifts by as much as its anchor clip edge moved. A transition
/// between two clips stays within them, whether its cut moved or one of the clips got shorter
/// ([`keep_within_clips`]).
fn transitions_follow_cuts(before: &Sequence, after: &mut Sequence) {
    let frame = after.settings.frame_rate.frame_duration();
    for track in after.all_tracks_mut() {
        let Some(old) = before.track(track.id) else { continue };
        let shifts: Vec<(Tick, Option<(Tick, Tick, Tick)>)> = track
            .transitions
            .iter()
            .map(|tr| {
                let d = match (transition_anchor(old, tr), transition_anchor(track, tr)) {
                    (Some(a), Some(b)) => b - a,
                    _ => Tick::ZERO,
                };
                (d, clips_span(track, tr))
            })
            .collect();
        for (tr, (d, within)) in track.transitions.iter_mut().zip(shifts) {
            tr.start += d;
            if let Some(span) = within {
                keep_within_clips(tr, span, frame);
            }
        }
    }
}

/// The two clips of a transition between clips as (first clip's start, cut, second clip's end),
/// while they still overlap the cut's span.
fn clips_span(track: &Track, tr: &Transition) -> Option<(Tick, Tick, Tick)> {
    match (tr.from.and_then(|c| track.item(c)), tr.to.and_then(|c| track.item(c))) {
        (Some(f), Some(t)) if f.start < t.end() => Some((f.start, t.start, t.end())),
        _ => None,
    }
}

/// Move a transition that reaches past its two clips (`span`, from [`clips_span`]) back inside
/// them, shortened when the clips are now shorter than it. Its stored alignment follows where that
/// leaves it on the cut, as `transitions::set_span` stores it (interchange): Custom Start has no
/// variant.
fn keep_within_clips(tr: &mut Transition, (lo, cut, hi): (Tick, Tick, Tick), frame: Tick) {
    if tr.start >= lo && tr.end() <= hi {
        return;
    }
    tr.duration = tr.duration.min(hi - lo);
    tr.start = tr.start.clamp(lo, hi - tr.duration);
    tr.align = match transitions::alignment(tr, cut, frame) {
        transitions::Alignment::Start => TransitionAlign::StartAtCut,
        transitions::Alignment::End => TransitionAlign::EndAtCut,
        transitions::Alignment::Center | transitions::Alignment::Custom => TransitionAlign::CenterAtCut,
    };
}

/// Keep a clip's one-sided transitions (a fade in from nothing, a fade out to nothing) on its edges
/// after a regular trim moved them, no longer than the clip (#374). Transitions between two clips
/// are left alone: a regular trim cannot move their cut. `adjust_out` is false when an overwrite
/// split a copy's right edge into a new identity; its out fade is carried on the right fragment.
fn fades_follow_edges(track: &mut Track, clip: ClipId, adjust_out: bool) {
    let Some((start, end, len)) = track.item(clip).map(|i| (i.start, i.end(), i.duration)) else { return };
    for tr in &mut track.transitions {
        match (tr.from, tr.to) {
            (None, Some(to)) if to == clip => {
                tr.duration = tr.duration.min(len);
                tr.start = start;
            }
            (Some(from), None) if from == clip && adjust_out => {
                tr.duration = tr.duration.min(len);
                tr.start = end - tr.duration;
            }
            _ => {}
        }
    }
}

/// Keep each transition between `clip` and its neighbor within the two clips after a regular trim
/// or a non-ripple speed change made `clip` shorter ([`keep_within_clips`]).
fn transitions_stay_within_clips(track: &mut Track, clip: ClipId, frame: Tick) {
    let spans: Vec<Option<(Tick, Tick, Tick)>> =
        track.transitions.iter().map(|tr| clips_span(track, tr).filter(|_| tr.from == Some(clip) || tr.to == Some(clip))).collect();
    for (tr, span) in track.transitions.iter_mut().zip(spans) {
        if let Some(span) = span {
            keep_within_clips(tr, span, frame);
        }
    }
}

fn place(track: &mut Track, item: TrackItem) {
    let idx = track.items.partition_point(|i| i.start <= item.start);
    track.items.insert(idx, item);
}

// ---------------------------------------------------------------------------------------------
// Sequence edits
// ---------------------------------------------------------------------------------------------

fn track_mut(seq: &mut Sequence, id: TrackId) -> Result<&mut Track> {
    seq.track_mut(id).ok_or(EditError::NoTrack(id))
}

/// The clip's track, or [`EditError::Locked`] when that track may not change.
fn unlocked_track(seq: &Sequence, clip: ClipId) -> Result<TrackId> {
    let (tid, _) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    if seq.track(tid).ok_or(EditError::NoTrack(tid))?.locked {
        return Err(EditError::Locked);
    }
    Ok(tid)
}

/// Overwrite edits: each item replaces material on its track.
pub fn overwrite(seq: &mut Sequence, placements: Vec<(TrackId, TrackItem)>, ctx: &mut EditCtx) -> Result<Vec<ClipId>> {
    overwrite_with_fragment_roots(seq, placements, ctx).map(|(ids, _)| ids)
}

/// Track the original identity of each fragment made while placing copies, so a copied fade
/// follows the surviving fragment at its source edge after a later overwrite splits that copy.
fn overwrite_with_fragment_roots(
    seq: &mut Sequence,
    placements: Vec<(TrackId, TrackItem)>,
    ctx: &mut EditCtx,
) -> Result<(Vec<ClipId>, HashMap<ClipId, ClipId>)> {
    let mut links = HashMap::new();
    let mut roots = HashMap::new();
    let mut ids = Vec::new();
    for (tid, _) in &placements {
        if track_mut(seq, *tid)?.locked {
            return Err(EditError::Locked);
        }
    }
    for (tid, item) in placements {
        let t = track_mut(seq, tid)?;
        clear_track_range_with_splits(t, item.range(), ctx, &mut links, |parent, child| {
            roots.insert(child, roots.get(&parent).copied().unwrap_or(parent));
        });
        ids.push(item.id);
        place(t, item);
    }
    Ok((ids, roots))
}

/// Insert edits: open a gap on target tracks and all sync-locked unlocked tracks, then place.
pub fn insert(seq: &mut Sequence, placements: Vec<(TrackId, TrackItem)>, ctx: &mut EditCtx) -> Result<Vec<ClipId>> {
    if placements.is_empty() {
        return Err(EditError::Nothing);
    }
    for (tid, _) in &placements {
        if track_mut(seq, *tid)?.locked {
            return Err(EditError::Locked);
        }
    }
    let at = placements.iter().map(|p| p.1.start).min().unwrap_or_default();
    let dur = placements.iter().map(|p| p.1.end()).max().unwrap_or_default() - at;
    let targets: Vec<TrackId> = placements.iter().map(|p| p.0).collect();
    let mut links = HashMap::new();
    for t in seq.all_tracks_mut() {
        if !t.locked && (targets.contains(&t.id) || t.sync_lock) {
            insert_track_gap(t, at, dur, ctx, &mut links);
        }
    }
    for ct in seq.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
        captions::insert_gap(ct, at, dur, ctx);
    }
    let mut ids = Vec::new();
    for (tid, item) in placements {
        let t = track_mut(seq, tid)?;
        ids.push(item.id);
        place(t, item);
    }
    Ok(ids)
}

/// Add Edit (razor) at `t` on the given tracks (all unlocked tracks when empty). Returns new ids.
pub fn razor(seq: &mut Sequence, tracks: &[TrackId], t: Tick, ctx: &mut EditCtx) -> Vec<ClipId> {
    let mut links = HashMap::new();
    let mut out = Vec::new();
    for tr in seq.all_tracks_mut() {
        if tr.locked || (!tracks.is_empty() && !tracks.contains(&tr.id)) {
            continue;
        }
        if let Some(id) = split_track_at(tr, t, ctx, &mut links) {
            out.push(id);
        }
    }
    out
}

/// Razor only the given items (and their linked partners if listed) at `t`.
pub fn razor_items(seq: &mut Sequence, items: &[ClipId], t: Tick, ctx: &mut EditCtx) -> Vec<ClipId> {
    let tracks: Vec<TrackId> = items.iter().filter_map(|c| seq.find_item(*c).map(|(tid, _)| tid)).collect();
    let mut links = HashMap::new();
    let mut out = Vec::new();
    for tr in seq.all_tracks_mut() {
        if tr.locked || !tracks.contains(&tr.id) {
            continue;
        }
        // only split if the item at t is one of ours
        if tr.item_at(t).is_some_and(|i| items.contains(&i.id))
            && let Some(id) = split_track_at(tr, t, ctx, &mut links)
        {
            out.push(id);
        }
    }
    out
}

/// Lift: remove `range` on tracks, leaving a gap.
pub fn lift(seq: &mut Sequence, tracks: &[TrackId], range: TimeRange, ctx: &mut EditCtx) -> Vec<ClipId> {
    let mut links = HashMap::new();
    let mut removed = Vec::new();
    for tr in seq.all_tracks_mut() {
        if !tr.locked && tracks.contains(&tr.id) {
            removed.extend(clear_track_range(tr, range, ctx, &mut links));
        }
    }
    removed
}

/// Extract: remove `range` on targeted and sync-locked tracks and close the gap.
pub fn extract(seq: &mut Sequence, tracks: &[TrackId], range: TimeRange, ctx: &mut EditCtx) -> Vec<ClipId> {
    let mut links = HashMap::new();
    let mut removed = Vec::new();
    for tr in seq.all_tracks_mut() {
        if tr.locked || !(tracks.contains(&tr.id) || tr.sync_lock) {
            continue;
        }
        removed.extend(clear_track_range(tr, range, ctx, &mut links));
        shift_track_from(tr, range.end(), -range.duration);
    }
    for ct in seq.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
        captions::extract_range(ct, range);
    }
    removed
}

/// Delete track items (leaving gaps).
pub fn delete_items(seq: &mut Sequence, items: &[ClipId]) -> usize {
    let items: HashSet<ClipId> = items.iter().copied().collect();
    let mut n = 0;
    for tr in seq.all_tracks_mut() {
        if tr.locked {
            continue;
        }
        let before = tr.items.len();
        tr.items.retain(|i| !items.contains(&i.id));
        n += before - tr.items.len();
        remove_orphan_transitions(tr);
    }
    n
}

/// The stretches a ripple delete of `items` closes, in time order: the time the deleted items
/// covered, less whatever stays on the tracks that lose an item. Every such track then moves up
/// by the same amount, into time that is free on all of them, so later clips stay in sync and
/// nothing is overwritten. A clip and its linked sound with a split edit have different edges;
/// closing each one's own range would move the tracks twice. Locked tracks lose nothing and do
/// not count.
fn ripple_delete_spans(seq: &Sequence, items: &HashSet<ClipId>) -> Vec<TimeRange> {
    let (mut deleted, mut kept) = (Vec::new(), Vec::new());
    for tr in seq.all_tracks().filter(|t| !t.locked && t.items.iter().any(|i| items.contains(&i.id))) {
        for i in &tr.items {
            if items.contains(&i.id) { deleted.push(i.range()) } else { kept.push(i.range()) }
        }
    }
    let kept = merged(kept);
    let mut spans = Vec::new();
    for r in merged(deleted) {
        let mut at = r.start;
        for k in kept.iter().filter(|k| k.overlaps(&r)) {
            if k.start > at {
                spans.push(TimeRange::from_bounds(at, k.start));
            }
            at = at.max(k.end());
        }
        if at < r.end() {
            spans.push(TimeRange::from_bounds(at, r.end()));
        }
    }
    spans
}

/// How the UI names a track: `V1`, `A2` (by position), else its name.
pub fn track_label(seq: &Sequence, id: TrackId) -> String {
    if let Some(i) = seq.video_tracks.iter().position(|t| t.id == id) {
        return format!("V{}", i + 1);
    }
    if let Some(i) = seq.audio_tracks.iter().position(|t| t.id == id) {
        return format!("A{}", i + 1);
    }
    seq.track(id).map(|t| t.name.clone()).unwrap_or_else(|| format!("track {}", id.0))
}

/// `ranges` in time order, with the ones that touch or overlap joined.
fn merged(mut ranges: Vec<TimeRange>) -> Vec<TimeRange> {
    ranges.sort_by_key(|r| r.start);
    let mut out: Vec<TimeRange> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.start <= last.end() => *last = TimeRange::from_bounds(last.start, last.end().max(r.end())),
            _ => out.push(r),
        }
    }
    out
}

/// Ripple delete track items: remove them and close the resulting gaps. Returns the stretches
/// that were closed, in time order. Refused when no gap can close (what stays on the items'
/// tracks covers all of their time): that would be a plain delete.
pub fn ripple_delete_items(seq: &mut Sequence, items: &[ClipId]) -> Result<Vec<TimeRange>> {
    // Collect the tracks that lose an item (each item on the first track that holds it, as
    // `Sequence::find_item` finds it); the gaps close right-to-left.
    let wanted: HashSet<ClipId> = items.iter().copied().collect();
    let mut owner: HashMap<ClipId, TrackId> = HashMap::with_capacity(wanted.len());
    for tr in seq.all_tracks() {
        for i in tr.items.iter().filter(|i| wanted.contains(&i.id)) {
            owner.entry(i.id).or_insert(tr.id);
        }
    }
    let mut affected: HashSet<TrackId> = HashSet::new();
    for c in items {
        affected.insert(*owner.get(c).ok_or(EditError::NoItem(*c))?);
    }
    let spans = ripple_delete_spans(seq, &wanted);
    if spans.is_empty() && !items.is_empty() {
        let locked = affected.iter().all(|t| seq.track(*t).is_some_and(|tr| tr.locked));
        return Err(if locked { EditError::Locked } else { EditError::Other("no gap can close: other clips on these tracks cover the deleted time".into()) });
    }
    let mut work = seq.clone();
    delete_items(&mut work, items);
    for span in spans.iter().rev() {
        // the gap actually closable: from span.start to the next material on affected tracks
        for tr in work.all_tracks_mut() {
            if tr.locked {
                continue;
            }
            let on_affected = affected.contains(&tr.id);
            if !on_affected && !tr.sync_lock {
                continue;
            }
            if !on_affected && !track_range_empty(tr, *span) {
                return Err(EditError::SyncLockConflict(track_label(seq, tr.id)));
            }
            shift_track_from(tr, span.end(), -span.duration);
        }
        for ct in work.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
            captions::extract_range(ct, *span);
        }
    }
    *seq = work;
    Ok(spans)
}

/// Close the gap containing `t` on a track (Ripple Delete on a gap).
pub fn close_gap(seq: &mut Sequence, track: TrackId, t: Tick) -> Result<()> {
    let gap = closable_gap(seq, track, t)?;
    let mut work = seq.clone();
    for tr in work.all_tracks_mut() {
        if tr.locked || (tr.id != track && !tr.sync_lock) {
            continue;
        }
        shift_track_from(tr, gap.end(), -gap.duration);
    }
    *seq = work;
    Ok(())
}

/// The gap on `track` at `t` that [`close_gap`] would close, or why it can't (a locked track, no
/// gap there, a sync-locked track with a clip in the way). Changes nothing, so menus can grey out
/// Ripple Delete on a gap that won't close (#2960), as Premiere Pro does.
pub fn closable_gap(seq: &Sequence, track: TrackId, t: Tick) -> Result<TimeRange> {
    let tr = seq.track(track).ok_or(EditError::NoTrack(track))?;
    if tr.locked {
        // the other tracks would move while this one stayed put
        return Err(EditError::Locked);
    }
    if tr.item_at(t).is_some() {
        return Err(EditError::Nothing);
    }
    let prev_end = tr.items.iter().filter(|i| i.end() <= t).map(|i| i.end()).max().unwrap_or(Tick::ZERO);
    let next_start = tr.items.iter().filter(|i| i.start > t).map(|i| i.start).min().ok_or(EditError::Nothing)?;
    let gap = TimeRange::from_bounds(prev_end, next_start);
    if let Some(tr) = seq.all_tracks().find(|tr| tr.id != track && !tr.locked && tr.sync_lock && !track_range_empty(tr, gap)) {
        return Err(EditError::SyncLockConflict(track_label(seq, tr.id)));
    }
    Ok(gap)
}

/// Move items by (track, time) offsets with overwrite (default drag) or insert (Cmd-drag) semantics.
/// `moves`: (item, destination track, new start).
pub fn move_items(seq: &mut Sequence, moves: &[(ClipId, TrackId, Tick)], insert_mode: bool, ctx: &mut EditCtx) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for (clip, _, _) in moves {
        if !seen.insert(*clip) {
            return Err(EditError::Other(format!("clip {} is listed more than once in this move", clip.0)));
        }
    }
    let mut work = seq.clone();
    let mut placed = Vec::new();
    for (c, dest, start) in moves {
        let (src, it) = work.find_item(*c).ok_or(EditError::NoItem(*c))?;
        if work.track(src).is_some_and(|t| t.locked) {
            return Err(EditError::Locked);
        }
        let mut it = it.clone();
        if work.track(*dest).ok_or(EditError::NoTrack(*dest))?.locked {
            return Err(EditError::Locked);
        }
        it.start = (*start).max(Tick::ZERO);
        placed.push((*dest, it));
    }
    let carried = carried_transitions(&work, &placed);
    // a transition whose partner stays behind is dropped, as in Premiere
    delete_items(&mut work, &moves.iter().map(|m| m.0).collect::<Vec<_>>());
    if insert_mode {
        insert(&mut work, placed, ctx)?;
    } else {
        overwrite(&mut work, placed, ctx)?;
    }
    for (dest, tr) in carried {
        let t = track_mut(&mut work, dest)?;
        if [tr.from, tr.to].into_iter().flatten().all(|c| t.item(c).is_some()) {
            t.transitions.push(tr);
            t.sort();
        }
    }
    *seq = work;
    Ok(())
}

/// Copy items to (track, time) with overwrite or insert semantics, leaving the originals where
/// they are (Option-drag). `moves`: (item, destination track, start of the copy). The copies get
/// new ids; copies of linked clips are linked to each other, not to the originals, and the
/// transitions that would travel with a move are copied with them. Returns the IDs of every
/// surviving copy fragment in request order, with each request's fragments ordered by start.
pub fn copy_items(seq: &mut Sequence, moves: &[(ClipId, TrackId, Tick)], insert_mode: bool, ctx: &mut EditCtx) -> Result<Vec<ClipId>> {
    let mut work = seq.clone();
    let mut placed = Vec::new();
    for (c, dest, start) in moves {
        let (_, it) = work.find_item(*c).ok_or(EditError::NoItem(*c))?;
        let mut it = it.clone();
        if work.track(*dest).ok_or(EditError::NoTrack(*dest))?.locked {
            return Err(EditError::Locked);
        }
        it.start = (*start).max(Tick::ZERO);
        placed.push((*dest, it));
    }
    let (copies, planned_links) = plan_copy_identities(seq, moves, &mut placed, insert_mode, ctx)?;
    let (_, fragment_roots) =
        if insert_mode { (insert(&mut work, placed, ctx)?, HashMap::new()) } else { overwrite_with_fragment_roots(&mut work, placed, ctx)? };
    let copied_fragments = copied_fragments(&work, &copies, &fragment_roots)?;
    relink_broken_groups(&mut work, &planned_links, insert_mode);
    unlink_lone_fragments(&mut work, &copied_fragments, &fragment_roots);
    let carried = carried_copy_transitions(seq, &work, &copies, &fragment_roots, ctx);
    place_carried_transitions(&mut work, carried)?;
    for &(source, dest, delta, id) in &copies {
        let expected_end = seq.find_item(source).ok_or(EditError::NoItem(source))?.1.end() + delta;
        let adjust_out = work.find_item(id).is_some_and(|(_, copied)| copied.end() == expected_end);
        // The copied out fade follows the fragment retaining the original out edge. Never
        // move one back onto a shortened left fragment.
        fades_follow_edges(track_mut(&mut work, dest)?, id, adjust_out);
    }
    *seq = work;
    Ok(copied_fragments)
}

/// One requested copy: (source clip, destination track, time delta, the copy's id).
type CopyRequest = (ClipId, TrackId, Tick, ClipId);

/// Give every copy its own id and a link that pairs it with the copies made from the same linked
/// group at the same landing. Each requested landing is kept: one source identity can be copied
/// more than once. Returns the copies in request order and the members planned under each new
/// link.
fn plan_copy_identities(
    seq: &Sequence,
    moves: &[(ClipId, TrackId, Tick)],
    placed: &mut [(TrackId, TrackItem)],
    insert_mode: bool,
    ctx: &mut EditCtx,
) -> Result<(Vec<CopyRequest>, HashMap<u64, Vec<CopyRequest>>)> {
    let mut group_counts: HashMap<(u64, Tick), HashMap<ClipId, usize>> = HashMap::new();
    let mut group_destinations: HashMap<(u64, Tick), HashMap<ClipId, HashSet<TrackId>>> = HashMap::new();
    let mut link_source_counts: HashMap<u64, HashMap<ClipId, usize>> = HashMap::new();
    let mut landings = HashSet::new();
    for ((source, dest, _), (_, it)) in moves.iter().zip(placed.iter()) {
        if let Some(link) = it.link {
            // Identical overwrite requests leave one copy at that landing. Counting them twice
            // changes pairing even though the earlier copy cannot survive. Inserts retain both.
            if !insert_mode && !landings.insert((*source, *dest, it.start)) {
                continue;
            }
            let old_start = seq.find_item(*source).ok_or(EditError::NoItem(*source))?.1.start;
            let group = (link, it.start - old_start);
            *group_counts.entry(group).or_default().entry(*source).or_default() += 1;
            group_destinations.entry(group).or_default().entry(*source).or_default().insert(*dest);
            *link_source_counts.entry(link).or_default().entry(*source).or_default() += 1;
        }
    }
    let mut copies = Vec::with_capacity(placed.len());
    let mut planned_links: HashMap<u64, Vec<CopyRequest>> = HashMap::new();
    let mut occurrences: HashMap<(ClipId, Tick, Option<i128>), usize> = HashMap::new();
    let mut links = HashMap::new();
    let mut groups = HashMap::new();
    for ((source, dest, _), (_, it)) in moves.iter().zip(placed.iter_mut()) {
        let (source_track, original) = seq.find_item(*source).ok_or(EditError::NoItem(*source))?;
        let delta = it.start - original.start;
        let track_shift = match it.link {
            Some(link) if repeated_linked_group(&group_counts, &group_destinations, link, delta) => Some(linked_track_shift(seq, source_track, *dest)?),
            _ => None,
        };
        let occurrence = occurrences.entry((*source, delta, track_shift)).or_default();
        let id = ClipId(ctx.alloc());
        copies.push((*source, *dest, delta, id));
        it.id = id;
        if let Some(link) = it.link {
            // A single copy of each linked source stays linked even if their destinations have
            // different offsets. Repeated sources need the offset to distinguish their copies.
            let repeated_source = link_source_counts.get(&link).is_some_and(|counts| counts.values().any(|&count| count > 1));
            let group_delta = repeated_source.then_some(delta);
            let provisional = *links.entry((link, group_delta, track_shift, *occurrence)).or_insert_with(|| ctx.alloc());
            it.link = Some(provisional);
            planned_links.entry(provisional).or_default().push((*source, *dest, delta, id));
        }
        // copies of grouped clips form a group of their own, never one with the originals
        if let Some(g) = it.group {
            it.group = Some(*groups.entry(g).or_insert_with(|| ctx.alloc()));
        }
        *occurrence += 1;
    }
    Ok((copies, planned_links))
}

/// Whether every member of a linked group is copied the same number of times, each to more than
/// one track, at `delta`: same-time linked copies that may be listed out of track order.
fn repeated_linked_group(
    group_counts: &HashMap<(u64, Tick), HashMap<ClipId, usize>>,
    group_destinations: &HashMap<(u64, Tick), HashMap<ClipId, HashSet<TrackId>>>,
    link: u64,
    delta: Tick,
) -> bool {
    group_counts.get(&(link, delta)).is_some_and(|counts| {
        let Some(&first) = counts.values().next() else { return false };
        counts.len() > 1
            && first > 1
            && counts.values().all(|&count| count == first)
            && group_destinations.get(&(link, delta)).is_some_and(|destinations| destinations.values().all(|tracks| tracks.len() > 1))
    })
}

/// How many tracks a copy moves by, so same-time linked copies pair V2 with A2 rather than A3
/// whatever order they were listed in.
fn linked_track_shift(seq: &Sequence, from: TrackId, to: TrackId) -> Result<i128> {
    let from_index = seq.all_tracks().position(|track| track.id == from).ok_or(EditError::NoTrack(from))?;
    let to_index = seq.all_tracks().position(|track| track.id == to).ok_or(EditError::NoTrack(to))?;
    let from_index = i128::try_from(from_index).map_err(|_| EditError::Other("too many tracks to pair linked copies".into()))?;
    let to_index = i128::try_from(to_index).map_err(|_| EditError::Other("too many tracks to pair linked copies".into()))?;
    Ok(to_index - from_index)
}

/// Every live identity each copy left, in request order and by start: an overwrite can split a
/// copy into several fragments, and a request whose first fragment was removed may keep a tail.
fn copied_fragments(work: &Sequence, copies: &[CopyRequest], fragment_roots: &HashMap<ClipId, ClipId>) -> Result<Vec<ClipId>> {
    let mut out = Vec::new();
    for &(_, dest, _, root) in copies {
        let mut fragments: Vec<_> = work
            .track(dest)
            .ok_or(EditError::NoTrack(dest))?
            .items
            .iter()
            .filter(|it| it.id == root || fragment_roots.get(&it.id) == Some(&root))
            .map(|it| (it.start, it.id))
            .collect();
        fragments.sort_by_key(|&(start, id)| (start, id.0));
        out.extend(fragments.into_iter().map(|(_, id)| id));
    }
    Ok(out)
}

/// Exact source/track/time slots describe a copy cohort. Nested duplicate requests share a
/// cohort only when one containing slot-set includes every alternative; incomparable plans
/// retain their own links. A whole planned group moves together, preserving intact pairs.
fn relink_broken_groups(work: &mut Sequence, planned_links: &HashMap<u64, Vec<CopyRequest>>, insert_mode: bool) {
    if insert_mode {
        return;
    }
    type Landing = (ClipId, TrackId, Tick);
    let required: HashMap<u64, HashSet<Landing>> =
        planned_links.iter().map(|(&link, members)| (link, members.iter().map(|m| (m.0, m.1, m.2)).collect())).collect();
    for (&provisional, members) in planned_links {
        let Some(slots) = required.get(&provisional) else { continue };
        let mut greatest: Option<(u64, &HashSet<Landing>)> = None;
        for (&candidate, candidate_slots) in &required {
            if slots.is_subset(candidate_slots)
                && greatest.is_none_or(|(id, current)| candidate_slots.len() > current.len() || (candidate_slots.len() == current.len() && candidate < id))
            {
                greatest = Some((candidate, candidate_slots));
            }
        }
        let Some((link, containing)) = greatest else { continue };
        if required.values().filter(|other| slots.is_subset(other)).any(|other| !other.is_subset(containing)) {
            continue;
        }
        for &(_, _, _, id) in members {
            if let Some((_, it)) = work.find_item_mut(id)
                && it.link == Some(provisional)
            {
                it.link = Some(link);
            }
        }
    }
}

/// A copy whose partners did not survive keeps no link. The link is counted per copied
/// identity, not per fragment: an overwrite that splits one copy twice gives both right-hand
/// fragments the same split link, and two fragments of one copy are not partners.
fn unlink_lone_fragments(work: &mut Sequence, copied_fragments: &[ClipId], fragment_roots: &HashMap<ClipId, ClipId>) {
    let root_of = |id: ClipId| fragment_roots.get(&id).copied().unwrap_or(id);
    let mut holders: HashMap<u64, HashSet<ClipId>> = HashMap::new();
    for &id in copied_fragments {
        if let Some(link) = work.find_item(id).and_then(|(_, it)| it.link) {
            holders.entry(link).or_default().insert(root_of(id));
        }
    }
    for &id in copied_fragments {
        if let Some((_, it)) = work.find_item_mut(id)
            && it.link.is_some_and(|link| holders.get(&link).is_none_or(|roots| roots.len() < 2))
        {
            it.link = None;
        }
    }
}

/// The transitions that travel with the copies: those whose every clip is copied to the same
/// landing, re-pointed at the fragments that kept the original edges.
fn carried_copy_transitions(
    seq: &Sequence,
    work: &Sequence,
    copies: &[CopyRequest],
    fragment_roots: &HashMap<ClipId, ClipId>,
    ctx: &mut EditCtx,
) -> Vec<(TrackId, Transition)> {
    let mut carried = Vec::new();
    for tr in seq.all_tracks().filter(|t| !t.locked).flat_map(|t| &t.transitions) {
        for &copy in copies {
            carry_transition(seq, work, copies, fragment_roots, ctx, tr, copy, &mut carried);
        }
    }
    carried
}

/// Copy `tr` for one copy of one of its clips: a one-sided fade travels with that copy and
/// shrinks to its fragment; a two-sided transition travels once, with its first endpoint, to each
/// landing where its partner was copied too.
#[allow(clippy::too_many_arguments)]
fn carry_transition(
    seq: &Sequence,
    work: &Sequence,
    copies: &[CopyRequest],
    fragment_roots: &HashMap<ClipId, ClipId>,
    ctx: &mut EditCtx,
    tr: &Transition,
    (source, dest, delta, copied_id): CopyRequest,
    carried: &mut Vec<(TrackId, Transition)>,
) {
    if tr.from != Some(source) && tr.to != Some(source) {
        return;
    }
    let partner = if tr.from == Some(source) { tr.to } else { tr.from };
    let partners: Vec<_> = match partner {
        Some(partner) => copies.iter().filter(|&&(id, track, offset, _)| id == partner && track == dest && offset == delta).collect(),
        None => Vec::new(),
    };
    // A two-sided transition is carried from its outgoing clip only: carried from the incoming
    // clip as well, it would be placed twice.
    if partner.is_some() && (partners.is_empty() || tr.from != Some(source)) {
        return;
    }
    let landings = partners.into_iter().map(|entry| Some(entry.3)).collect::<Vec<_>>();
    for partner_id in if partner.is_none() { vec![None] } else { landings } {
        let mut copied = tr.clone();
        copied.id = TransitionId(ctx.alloc());
        copied.start = tr.start + delta;
        copied.from = if tr.from == Some(source) { Some(copied_id) } else { partner_id };
        copied.to = if tr.to == Some(source) { Some(copied_id) } else { partner_id };
        if let Some(from_source) = tr.from {
            let Some((id, _, end, duration)) = copied.from.and_then(|root| edge_fragment(seq, work, fragment_roots, dest, delta, from_source, root, true))
            else {
                continue;
            };
            copied.from = Some(id);
            if partner.is_none() {
                copied.duration = copied.duration.min(duration);
                copied.start = end - copied.duration;
            }
        }
        if let Some(to_source) = tr.to {
            let Some((id, start, _, duration)) = copied.to.and_then(|root| edge_fragment(seq, work, fragment_roots, dest, delta, to_source, root, false))
            else {
                continue;
            };
            copied.to = Some(id);
            if partner.is_none() {
                copied.duration = copied.duration.min(duration);
                copied.start = start;
            }
        }
        carried.push((dest, copied));
    }
}

/// The fragment of the copy rooted at `root` that kept `source`'s out edge (or in edge) at the
/// landing: (id, start, end, duration).
#[allow(clippy::too_many_arguments)]
fn edge_fragment(
    seq: &Sequence,
    work: &Sequence,
    fragment_roots: &HashMap<ClipId, ClipId>,
    dest: TrackId,
    delta: Tick,
    source: ClipId,
    root: ClipId,
    out_edge: bool,
) -> Option<(ClipId, Tick, Tick, Tick)> {
    let original = seq.find_item(source)?.1;
    let edge = if out_edge { original.end() + delta } else { original.start + delta };
    work.track(dest)?
        .items
        .iter()
        .find(|it| (it.id == root || fragment_roots.get(&it.id) == Some(&root)) && if out_edge { it.end() == edge } else { it.start == edge })
        .map(|it| (it.id, it.start, it.end(), it.duration))
}

/// Add the carried transitions whose endpoints survived and, for a two-sided one, still meet at
/// a cut the transition fits in.
fn place_carried_transitions(work: &mut Sequence, carried: Vec<(TrackId, Transition)>) -> Result<()> {
    for (dest, tr) in carried {
        let t = track_mut(work, dest)?;
        let has_endpoints = [tr.from, tr.to].into_iter().flatten().all(|c| t.item(c).is_some());
        let still_a_cut = match (tr.from, tr.to) {
            (Some(from), Some(to)) => t.item(from).zip(t.item(to)).is_some_and(|(a, b)| {
                a.end() == b.start
                    && a.start <= tr.start
                    && tr.end() <= b.end()
                    && !t.items.iter().any(|other| other.id != from && other.id != to && other.range().overlaps(&tr.range()))
            }),
            _ => true,
        };
        if has_endpoints && still_a_cut && (tr.from.is_some() || tr.to.is_some()) {
            t.transitions.push(tr);
            t.sort();
        }
    }
    Ok(())
}

/// The transitions that travel with a move (#227, #374): only those whose every clip moves, onto
/// one track and by one offset (a fade at a moved clip's edge, or the cut between two clips that
/// move together), shifted to where those clips land. A transition whose partner stays behind is
/// dropped, as in Premiere (the drag preview leaves it where it is until the release).
fn carried_transitions(seq: &Sequence, placed: &[(TrackId, TrackItem)]) -> Vec<(TrackId, Transition)> {
    let landing = |c: ClipId| {
        let (dest, it) = placed.iter().find(|(_, it)| it.id == c)?;
        let (_, old) = seq.find_item(c)?;
        Some((*dest, it.start - old.start))
    };
    let mut carried = Vec::new();
    for tr in seq.all_tracks().filter(|t| !t.locked).flat_map(|t| t.transitions.iter()) {
        let endpoints: Vec<ClipId> = [tr.from, tr.to].into_iter().flatten().collect();
        let lands: Vec<(TrackId, Tick)> = endpoints.iter().filter_map(|c| landing(*c)).collect();
        // every clip it sits on must move, onto one track by one offset, or the transition is
        // dropped with the delete below (a partner that stayed behind ends the move)
        if lands.len() == endpoints.len()
            && let Some(&(dest, delta)) = lands.first()
            && lands.iter().skip(1).all(|l| *l == (dest, delta))
        {
            carried.push((dest, Transition { start: tr.start + delta, ..tr.clone() }));
        }
    }
    carried
}

fn media_len(ctx: &EditCtx, item: &TrackItem) -> Option<Tick> {
    if item.frame_hold.is_some() {
        return None;
    }
    (ctx.media_duration)(item.item)
}

/// Media available before a clip's source In (its head handle, media ticks).
fn head(ctx: &EditCtx, item: &TrackItem) -> Tick {
    // media with no length (an image, graphic, or adjustment layer, ..) has no set time,
    // therefore head limit does not apply, like its tail.
    // its source_in may go below 0, which keeps its keyframes true to timeline position (#3367).
    // a frame hold needs no media either: its source_in only places its effects animation and
    // goes below 0 when it is extended to the left.
    if (ctx.media_duration)(item.item).is_none() || item.frame_hold.is_some() {
        return Tick::MAX;
    }
    (item.source_in - (ctx.media_start)(item.item)).max(Tick::ZERO)
}

fn src_of(dur: Tick, speed: f64) -> Tick {
    Tick((dur.0 as f64 * speed.abs()).round() as i64)
}

/// Neighbours on the same track: (previous end, next start).
fn neighbours(track: &Track, id: ClipId) -> (Tick, Tick) {
    let idx = track.items.iter().position(|i| i.id == id).unwrap_or(0);
    let prev_end = if idx > 0 { track.items[idx - 1].end() } else { Tick::ZERO };
    let next_start = track.items.get(idx + 1).map(|i| i.start).unwrap_or(Tick::MAX);
    (prev_end, next_start)
}

/// Compute the clamped delta a trim may apply (for UI feedback while dragging).
pub fn clamp_trim(seq: &Sequence, clip: ClipId, edge: Edge, mode: TrimMode, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
    let tid = unlocked_track(seq, clip)?;
    let (_, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let tr = seq.track(tid).ok_or(EditError::NoTrack(tid))?;
    let (prev_end, next_start) = neighbours(tr, clip);
    let media = media_len(ctx, it);
    let speed = it.speed.abs().max(1e-9);
    let mut d = delta;
    match edge {
        Edge::In => {
            // extending left (d<0) needs media before source_in; shortening needs min duration
            // a reversed clip plays source_out down to source_in, so its In edge consumes media after source_out
            let handle = match (it.reverse, media) {
                (true, Some(m)) => (m - it.source_out()).max(Tick::ZERO),
                (true, None) => Tick::MAX,
                (false, _) => head(ctx, it),
            };
            let max_ext = if handle == Tick::MAX { Tick::MAX } else { Tick((handle.0 as f64 / speed).floor() as i64) };
            let lo = if mode == TrimMode::Regular { (-(it.start - prev_end)).max(-max_ext) } else { -max_ext };
            let hi = it.duration - ctx.min_duration;
            // a frame hold needs no source head, but a Regular trim still stops at the previous clip
            let lo = match (it.frame_hold.is_some(), mode) {
                (true, TrimMode::Regular) => -(it.start - prev_end),
                (true, _) => Tick::MIN,
                (false, _) => lo,
            };
            d = d.clamp(lo, hi);
        }
        Edge::Out => {
            let lo = -(it.duration - ctx.min_duration);
            let mut hi = if mode == TrimMode::Regular { next_start - it.end() } else { Tick::MAX };
            if it.reverse && it.frame_hold.is_none() {
                // a reversed clip's Out edge consumes media before source_in
                hi = hi.min(Tick((head(ctx, it).0 as f64 / speed).floor() as i64));
            } else if let Some(m) = media {
                let remain = Tick(((m - it.source_out()).0 as f64 / speed).floor() as i64);
                hi = hi.min(remain);
            }
            d = d.clamp(lo, hi.max(lo));
        }
    }
    Ok(d)
}

/// What moving one edge by `d` (already clamped) does to the item itself: its length, the media
/// it starts at (a reversed clip consumes media from its other end; a frame hold's picture stays,
/// but its effects animate from `source_in` unless Hold Filters is on), and, for the In edge with
/// `move_start`, where it starts. The trims and the timeline's live trim preview share it, so the
/// preview shows the media the edit will keep (#374).
pub fn move_edge(it: &mut TrackItem, edge: Edge, d: Tick, move_start: bool) {
    let speed = it.speed.abs();
    match edge {
        Edge::In => {
            if !it.reverse && !(it.frame_hold.is_some() && it.hold_filters) {
                it.source_in += src_of(d, speed);
            }
            it.duration -= d;
            if move_start {
                it.start += d;
            }
        }
        Edge::Out => {
            if it.reverse {
                it.source_in -= src_of(d, speed);
            }
            it.duration += d;
        }
    }
}

/// A ripple trim moved later material by `shift` from `cut` (the edited edge's old position): the
/// sync-locked caption tracks follow it, as they do for insert, extract and ripple delete. A longer
/// clip opens a gap at the cut; a shorter one extracts the stretch that closes.
fn captions_follow_ripple(seq: &mut Sequence, edge: Edge, cut: Tick, shift: Tick, ctx: &mut EditCtx) {
    for ct in seq.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
        if shift > Tick::ZERO {
            captions::insert_gap(ct, cut, shift, ctx);
        } else if shift < Tick::ZERO {
            let closing = if edge == Edge::In { TimeRange::new(cut, -shift) } else { TimeRange::new(cut + shift, -shift) };
            captions::extract_range(ct, closing);
        }
    }
}

/// Sync-locked captions after a ripple speed change of the clips that spanned `start..old_end` and
/// are now `delta` longer (`spans`, one per member of a linked group): a speed change plays all of
/// a clip's material, faster or slower, so the captions over it are retimed with it (none is cut),
/// and the captions after the clips move by `shift` with the later clips. A caption across a
/// clip's end keeps its end with the later clips.
fn captions_follow_speed(seq: &mut Sequence, spans: &[(Tick, Tick, Tick)], shift: Tick) {
    if spans.iter().all(|s| s.2 == Tick::ZERO) && shift == Tick::ZERO {
        return;
    }
    let last = spans.iter().map(|s| s.1).max().unwrap_or_default();
    // one clip's retiming: the times before it stay, the times after it move with its end until
    // the last clip of the group ends, and with the later clips after that. `end`: `t` ends a
    // caption, so a caption that ends with a clip ends with its new end.
    let own = |&(s, e, d): &(Tick, Tick, Tick), t: Tick, end: bool| {
        if t < s || (end && t == s) {
            t
        } else if t < e || (end && t == e) {
            let old_len = (e - s).0 as i128;
            s + Tick(((t - s).0 as i128 * (old_len + d.0 as i128) / old_len) as i64)
        } else if t < last || (end && t == last) {
            t + d
        } else {
            t + shift
        }
    };
    // each retiming is monotonic (`shift` is the largest change), and so are their largest and
    // smallest: the captions keep their order, do not overlap, and do not depend on the order of
    // the group. A group that got longer takes the time that moves furthest out, one that got
    // shorter the one that moves furthest in.
    let map = |t: Tick, end: bool| {
        let all = spans.iter().map(|sp| own(sp, t, end));
        if shift > Tick::ZERO { all.max() } else { all.min() }.unwrap_or(t)
    };
    for ct in seq.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
        for c in &mut ct.captions {
            let (ns, ne) = (map(c.start, false), map(c.end(), true));
            c.start = ns;
            c.duration = ne - ns;
        }
        // a caption retimed to less than one tick at an extreme speed has nothing left to show
        ct.captions.retain(|c| c.duration > Tick::ZERO);
        ct.sort();
    }
}

/// Trim one edge of an item (Selection-tool edge drag = Regular; Ripple tool = Ripple).
/// Linked partners should be trimmed by the caller with the same delta.
pub fn trim(seq: &mut Sequence, clip: ClipId, edge: Edge, mode: TrimMode, delta: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    unlocked_track(seq, clip)?;
    let d = clamp_trim(seq, clip, edge, mode, delta, ctx)?;
    if d == Tick::ZERO {
        return Ok(d);
    }
    let (tid, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let old_end = it.end();
    let old_start = it.start;
    let own_link = it.link;
    let mut work = seq.clone();
    {
        let (_, it) = work.find_item_mut(clip).ok_or(EditError::NoItem(clip))?;
        move_edge(it, edge, d, mode == TrimMode::Regular);
    }
    if mode == TrimMode::Ripple {
        let (at, shift) = match edge {
            Edge::In => (old_start + Tick(1), -d),
            Edge::Out => (old_end, d),
        };
        for tr in work.all_tracks_mut() {
            if tr.locked {
                continue;
            }
            if tr.id == tid || tr.sync_lock {
                // the stretch that closes: a shorter head takes it from just after the cut, a
                // shorter tail from just before it
                let closing = if edge == Edge::In { TimeRange::new(old_start, -shift) } else { TimeRange::new(at + shift, -shift) };
                // (the clip's own linked partners are the caller's to trim or leave)
                let in_the_way = tr.items.iter().any(|i| i.range().overlaps(&closing) && (own_link.is_none() || i.link != own_link));
                if tr.id != tid && shift < Tick::ZERO && in_the_way {
                    return Err(EditError::SyncLockConflict(track_label(seq, tr.id)));
                }
                let from = if edge == Edge::In { old_start + Tick(1) } else { old_end };
                for i in &mut tr.items {
                    if i.id != clip && i.start >= from {
                        i.start += shift;
                    }
                }
                tr.sort();
            }
        }
        captions_follow_ripple(&mut work, edge, if edge == Edge::In { old_start } else { old_end }, shift, ctx);
        transitions_follow_cuts(seq, &mut work);
    } else {
        let frame = work.settings.frame_rate.frame_duration();
        if let Ok(track) = track_mut(&mut work, tid) {
            fades_follow_edges(track, clip, true);
            transitions_stay_within_clips(track, clip, frame);
        }
    }
    work.check().map_err(EditError::Other)?;
    *seq = work;
    Ok(d)
}

/// Ripple-trim one edge of a group of linked items (e.g. a clip and its audio partners) as a single
/// edit: every member's edge moves by the same delta, later material on the members' tracks and on
/// sync-locked tracks shifts by the change, and so does a clip that starts before the cut, reaches
/// past it and is linked to a clip that shifts (a split edit). The edit is refused when it would
/// overwrite material on a sync-locked track, or when such a linked clip has no room to follow.
pub fn ripple_trim_group(seq: &mut Sequence, clips: &[ClipId], edge: Edge, delta: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    let Some(&first) = clips.first() else { return Ok(Tick::ZERO) };
    for c in clips {
        unlocked_track(seq, *c)?;
    }
    let mut d = delta;
    for c in clips {
        let x = clamp_trim(seq, *c, edge, TrimMode::Ripple, d, ctx)?;
        if x.abs() < d.abs() {
            d = x;
        }
    }
    if d == Tick::ZERO {
        return Ok(d);
    }
    let mut work = seq.clone();
    // track → shift origin for the members on it
    let mut origins: Vec<(TrackId, Tick)> = Vec::new();
    for c in clips {
        let (tid, it) = work.find_item_mut(*c).ok_or(EditError::NoItem(*c))?;
        let from = match edge {
            Edge::In => it.start + Tick(1),
            Edge::Out => it.end(),
        };
        move_edge(it, edge, d, false);
        if !origins.iter().any(|(t, _)| *t == tid) {
            origins.push((tid, from));
        }
    }
    // a shorter or longer head: the cut is the latest member's start (a sound that leads its picture
    // starts earlier), whichever member was grabbed
    let main_from = if edge == Edge::In {
        origins.iter().map(|o| o.1).max().unwrap_or_default()
    } else {
        let (tid, _) = seq.find_item(first).ok_or(EditError::NoItem(first))?;
        origins.iter().find(|(t, _)| *t == tid).map(|o| o.1).unwrap_or_default()
    };
    let shift = if edge == Edge::In { -d } else { d };
    // where the shift starts on each track that ripples: the members' tracks and the sync-locked ones
    let rippling: Vec<(TrackId, Tick, bool)> = work
        .all_tracks()
        .filter(|tr| !tr.locked)
        .filter_map(|tr| match origins.iter().find(|(t, _)| *t == tr.id) {
            Some(o) => Some((tr.id, o.1, true)),
            None => tr.sync_lock.then_some((tr.id, main_from, false)),
        })
        .collect();
    // A split edit: the linked partner of a later clip can start before the shift does and reach
    // past it (its sound leads the cut). It follows the clip it is linked to, or the two would
    // drift apart.
    // (the trimmed clips' own partners are trimmed, or left alone, by the caller: they never follow)
    let own_links: Vec<u64> = clips.iter().filter_map(|c| work.find_item(*c).and_then(|(_, i)| i.link)).collect();
    let mut shifting_links: Vec<u64> = Vec::new();
    for (tid, from, _) in &rippling {
        let Some(tr) = work.track(*tid) else { continue };
        let later = tr.items.iter().filter(|i| !clips.contains(&i.id) && i.start >= *from);
        shifting_links.extend(later.filter_map(|i| i.link).filter(|l| !own_links.contains(l)));
    }
    // every linked clip: its link, and where it is and ends
    let linked: Vec<(u64, ClipId, Tick)> = work.all_tracks().flat_map(|tr| tr.items.iter().filter_map(|i| i.link.map(|l| (l, i.id, i.end())))).collect();
    for (tid, from, member) in rippling {
        let Some(tr) = work.track_mut(tid) else { continue };
        let follows = |i: &TrackItem| i.start < from && i.end() > from && i.link.is_some_and(|l| shifting_links.contains(&l));
        // An L cut: the sound of a clip that ends at the cut runs on into the shortened head. That clip
        // stays put, so its sound stays with it and the L cut still ends where it did. (Unlinked material
        // across the cut, a music bed, still refuses, and so does a linked clip whose partner reaches past
        // the cut.)
        let stays = |i: &TrackItem| {
            let cut = from - Tick(1);
            let mut partners = linked.iter().filter(|p| Some(p.0) == i.link && p.1 != i.id).peekable();
            edge == Edge::In && i.start < cut && i.link.is_some_and(|l| !own_links.contains(&l)) && partners.peek().is_some() && partners.all(|p| p.2 <= cut)
        };
        if !member && shift < Tick::ZERO {
            // a shorter head closes the stretch just after the cut, a shorter tail the one before it
            let closing = if edge == Edge::In { TimeRange::new(from - Tick(1), -shift) } else { TimeRange::new(from + shift, -shift) };
            let own = |i: &TrackItem| i.link.is_some_and(|l| own_links.contains(&l));
            if tr.items.iter().any(|i| i.range().overlaps(&closing) && !follows(i) && !own(i) && !stays(i)) {
                return Err(EditError::SyncLockConflict(track_label(seq, tid)));
            }
        }
        let followers: Vec<ClipId> = tr.items.iter().filter(|i| !clips.contains(&i.id) && follows(i)).map(|i| i.id).collect();
        for i in &mut tr.items {
            if !clips.contains(&i.id) && (i.start >= from || followers.contains(&i.id)) {
                i.start += shift;
            }
        }
        tr.sort();
        // a transition into a follower from a clip that stayed behind no longer sits on a cut
        let ends: Vec<(ClipId, Tick)> = tr.items.iter().map(|i| (i.id, i.end())).collect();
        let starts: Vec<(ClipId, Tick)> = tr.items.iter().map(|i| (i.id, i.start)).collect();
        tr.transitions.retain(|t| match (t.from, t.to) {
            (Some(a), Some(b)) if followers.contains(&b) => ends.iter().find(|e| e.0 == a).map(|e| e.1) == starts.iter().find(|x| x.0 == b).map(|x| x.1),
            _ => true,
        });
        // a follower with no room (a clip in its way, or the sequence start) blocks the edit
        if tr.items.first().is_some_and(|i| i.start < Tick::ZERO) || tr.items.windows(2).any(|w| w[0].end() > w[1].start) {
            return Err(EditError::SyncLockConflict(track_label(seq, tr.id)));
        }
    }
    captions_follow_ripple(&mut work, edge, if edge == Edge::In { main_from - Tick(1) } else { main_from }, shift, ctx);
    transitions_follow_cuts(seq, &mut work);
    work.check().map_err(EditError::Other)?;
    *seq = work;
    Ok(d)
}

/// The delta [`roll`] moves the cut between `l` and `r` by for `delta`; `on_cut` are the transitions on that cut.
pub fn roll_limit<'a>(l: &TrackItem, r: &TrackItem, on_cut: impl IntoIterator<Item = &'a Transition>, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
    if l.end() != r.start {
        return Err(EditError::Other("items are not adjacent".into()));
    }
    let mut d = delta;
    // left out-point limits
    d = d.max(-(l.duration - ctx.min_duration)).min(r.duration - ctx.min_duration);
    // a transition on this cut moves with it and stays within the two clips
    for x in on_cut {
        d = d.max((l.start - x.start).min(Tick::ZERO)).min((r.end() - x.end()).max(Tick::ZERO));
    }
    // a reversed clip consumes media from the opposite end, so its media limit is the other one
    if l.reverse {
        d = d.min(Tick((head(ctx, l).0 as f64 / l.speed.abs()).floor() as i64));
    } else if let Some(m) = media_len(ctx, l) {
        d = d.min(Tick(((m - l.source_out()).0 as f64 / l.speed.abs()).floor() as i64));
    }
    if r.reverse {
        if let Some(m) = media_len(ctx, r) {
            d = d.max(-Tick(((m - r.source_out()).0 as f64 / r.speed.abs()).floor() as i64));
        }
    } else {
        d = d.max(-Tick((head(ctx, r).0 as f64 / r.speed.abs()).floor() as i64));
    }
    Ok(d)
}

/// Rolling edit between two adjacent items on one track: moves the cut by `delta`.
pub fn roll(seq: &mut Sequence, left: ClipId, right: ClipId, delta: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    unlocked_track(seq, left)?;
    unlocked_track(seq, right)?;
    let (_, l) = seq.find_item(left).ok_or(EditError::NoItem(left))?;
    let (_, r) = seq.find_item(right).ok_or(EditError::NoItem(right))?;
    let on_cut = seq.all_tracks().flat_map(|t| &t.transitions).filter(|x| x.from == Some(left) && x.to == Some(right));
    let d = roll_limit(l, r, on_cut, delta, ctx)?;
    if d == Tick::ZERO {
        return Ok(d);
    }
    let (ls, rs) = (l.speed.abs(), r.speed.abs());
    let before = seq.clone();
    {
        let (_, l) = seq.find_item_mut(left).ok_or(EditError::NoItem(left))?;
        if l.reverse {
            l.source_in -= src_of(d, ls);
        }
        l.duration += d;
    }
    {
        let (_, r) = seq.find_item_mut(right).ok_or(EditError::NoItem(right))?;
        r.start += d;
        r.duration -= d;
        if !r.reverse {
            r.source_in += src_of(d, rs);
        }
    }
    transitions_follow_cuts(&before, seq);
    Ok(d)
}

/// Slip: change which part of the media an item shows without moving it.
pub fn slip(seq: &mut Sequence, clip: ClipId, delta_media: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    unlocked_track(seq, clip)?;
    let (_, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let used = src_of(it.duration, it.speed);
    let max_in = media_len(ctx, it).map(|m| m - used).unwrap_or(Tick::MAX);
    let lo = if (ctx.media_duration)(it.item).is_none() || it.frame_hold.is_some() {
        // media with no length has no set time, therefore no floor either, and a frame hold
        // shows its held frame wherever it is slipped to.
        // its source_in can already be below 0 from a left extension (#3367).
        Tick::MIN
    } else {
        (ctx.media_start)(it.item)
    };
    let new_in = (it.source_in + delta_media).clamp(lo, max_in.max(lo));
    let d = new_in - it.source_in;
    let (_, it) = seq.find_item_mut(clip).ok_or(EditError::NoItem(clip))?;
    it.source_in = new_in;
    Ok(d)
}

/// Slide: move an item between its neighbours, trimming them to keep the gapless span.
pub fn slide(seq: &mut Sequence, clip: ClipId, delta: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    unlocked_track(seq, clip)?;
    let (tid, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let it = it.clone();
    let tr = seq.track(tid).ok_or(EditError::NoTrack(tid))?;
    let idx = tr.items.iter().position(|i| i.id == clip).ok_or(EditError::NoItem(clip))?;
    let prev = idx.checked_sub(1).map(|i| tr.items[i].clone()).filter(|p| p.end() == it.start);
    let next = tr.items.get(idx + 1).cloned().filter(|n| n.start == it.end());
    let mut d = delta;
    if let Some(p) = &prev {
        d = d.max(-(p.duration - ctx.min_duration));
        if p.reverse {
            // a reversed neighbour grows by pulling earlier media in front of its source In
            d = d.min(Tick((head(ctx, p).0 as f64 / p.speed.abs()).floor() as i64));
        } else if let Some(m) = media_len(ctx, p) {
            d = d.min(Tick(((m - p.source_out()).0 as f64 / p.speed.abs()).floor() as i64));
        }
    } else {
        d = d.max(-(it.start - neighbours(tr, clip).0));
    }
    if let Some(n) = &next {
        d = d.min(n.duration - ctx.min_duration);
        if n.reverse {
            // a reversed neighbour grows leftwards by pulling later media behind its source Out
            if let Some(m) = media_len(ctx, n) {
                d = d.max(-Tick(((m - n.source_out()).0 as f64 / n.speed.abs()).floor() as i64));
            }
        } else {
            d = d.max(-Tick((head(ctx, n).0 as f64 / n.speed.abs()).floor() as i64));
        }
    } else {
        d = d.min(neighbours(tr, clip).1 - it.end());
    }
    if d == Tick::ZERO {
        return Ok(d);
    }
    let before = seq.clone();
    let t = seq.track_mut(tid).ok_or(EditError::NoTrack(tid))?;
    if let Some(p) = prev {
        let pi = t.item_mut(p.id).ok_or(EditError::NoItem(p.id))?;
        pi.duration += d;
        if p.reverse {
            pi.source_in -= src_of(d, p.speed);
        }
    }
    if let Some(n) = next {
        let ni = t.item_mut(n.id).ok_or(EditError::NoItem(n.id))?;
        ni.start += d;
        ni.duration -= d;
        if !n.reverse {
            ni.source_in += src_of(d, n.speed);
        }
    }
    let me = t.item_mut(clip).ok_or(EditError::NoItem(clip))?;
    me.start += d;
    transitions_follow_cuts(&before, seq);
    Ok(d)
}

/// Slide several items (a linked picture/sound pair, a selection) by one common delta: the most
/// restrictive item's neighbour limit clamps them all, so their relative timing is kept.
/// Returns the delta applied.
pub fn slide_items(seq: &mut Sequence, clips: &[ClipId], delta: Tick, ctx: &mut EditCtx) -> Result<Tick> {
    let mut d = delta;
    for c in clips {
        let x = slide(&mut seq.clone(), *c, d, ctx)?;
        if x.0.signum() != d.0.signum() {
            d = Tick::ZERO;
        } else if x.abs() < d.abs() {
            d = x;
        }
    }
    if d != Tick::ZERO {
        for c in clips {
            slide(seq, *c, d, ctx)?;
        }
    }
    Ok(d)
}

/// How far `clip` can rate-stretch on `edge` without overlapping a neighbour or going shorter than
/// one frame. Linked partners use this so they all take the tightest room.
pub fn clamp_rate_stretch(seq: &Sequence, clip: ClipId, edge: Edge, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
    let (tid, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let tr = seq.track(tid).ok_or(EditError::NoTrack(tid))?;
    let (prev_end, next_start) = neighbours(tr, clip);
    Ok(match edge {
        Edge::Out => delta.clamp(-(it.duration - ctx.min_duration), next_start - it.end()),
        Edge::In => delta.clamp(-(it.start - prev_end), it.duration - ctx.min_duration),
    })
}

/// Rate stretch: change an item's duration by dragging an edge, adjusting speed to keep the same media.
pub fn rate_stretch(seq: &mut Sequence, clip: ClipId, edge: Edge, delta: Tick, ctx: &mut EditCtx) -> Result<f64> {
    rate_stretch_items(seq, &[clip], edge, delta, ctx)
}

/// Rate stretch a clip and its linked partners as one edit: the tightest neighbour on any member
/// clamps them all, so they keep one speed. A neighbour on the sound track cannot leave the picture
/// stretching further (and the pair still linked at different rates).
pub fn rate_stretch_items(seq: &mut Sequence, clips: &[ClipId], edge: Edge, delta: Tick, ctx: &mut EditCtx) -> Result<f64> {
    // clips on locked tracks are left as they are; with every clip locked the edit is refused
    let mut open = Vec::with_capacity(clips.len());
    for &c in clips {
        match unlocked_track(seq, c) {
            Ok(_) => open.push(c),
            Err(EditError::Locked) => {}
            Err(e) => return Err(e),
        }
    }
    if open.is_empty() {
        return Err(EditError::Locked);
    }
    let clips = open.as_slice();
    let mut d = delta;
    for c in clips {
        let x = clamp_rate_stretch(seq, *c, edge, d, ctx)?;
        if x.0.signum() != d.0.signum() {
            d = Tick::ZERO;
        } else if x.abs() < d.abs() {
            d = x;
        }
    }
    let mut speed = 1.0;
    for c in clips {
        let (_, it) = seq.find_item(*c).ok_or(EditError::NoItem(*c))?;
        let src_len = it.source_out() - it.source_in;
        let new_dur = match edge {
            Edge::Out => it.duration + d,
            Edge::In => it.duration - d,
        };
        speed = src_len.0 as f64 / new_dur.0 as f64;
        let (_, it) = seq.find_item_mut(*c).ok_or(EditError::NoItem(*c))?;
        if edge == Edge::In {
            it.start += d;
        }
        it.duration = new_dur;
        it.speed = speed;
    }
    Ok(speed)
}

/// Set speed/duration (Clip ▸ Speed/Duration…). `ripple` shifts following material.
pub fn set_speed(seq: &mut Sequence, clip: ClipId, speed: f64, reverse: bool, ripple: bool, ctx: &mut EditCtx) -> Result<()> {
    set_speed_group(seq, &[clip], speed, reverse, ripple, ctx)
}

/// Speed/Duration on a clip and its linked partners on other tracks (its sound) as a single edit.
/// `clips` holds at most one clip per track. Every member takes the speed, and with `ripple` the
/// later material moves once, on the members' tracks and on sync-locked tracks. Rippling each
/// member on its own would move the later clips once per member. When the members' lengths change
/// by different amounts (a split edit), the later material moves by the largest change, so no
/// member is overlapped and the tracks stay in sync. Nothing changes when the edit fails.
pub fn set_speed_group(seq: &mut Sequence, clips: &[ClipId], speed: f64, reverse: bool, ripple: bool, ctx: &mut EditCtx) -> Result<()> {
    if !(speed.is_finite() && speed > 0.0) {
        return Err(EditError::Other("speed must be positive".into()));
    }
    for clip in clips {
        unlocked_track(seq, *clip)?;
    }
    let mut work = seq.clone();
    // per member track: where its later material starts, and by how much the member's length changed
    let mut origins: Vec<(TrackId, Tick, Tick)> = Vec::new();
    for clip in clips {
        let (tid, it) = work.find_item(*clip).ok_or(EditError::NoItem(*clip))?;
        if origins.iter().any(|o| o.0 == tid) {
            return Err(EditError::Other("clips on one track change speed one at a time".into()));
        }
        let src_len = it.source_out() - it.source_in;
        // a tiny speed saturates the cast: keep the clip's end representable
        let room = Tick(Tick::MAX.0.saturating_sub(it.start.0.max(0)));
        let mut new_dur = Tick((src_len.0 as f64 / speed).round() as i64).min(room).max(ctx.min_duration);
        let old_end = it.end();
        let tr = work.track(tid).ok_or(EditError::NoTrack(tid))?;
        let (_, next_start) = neighbours(tr, *clip);
        if !ripple {
            new_dur = new_dur.min(next_start - it.start);
        }
        let delta = new_dur - it.duration;
        let (_, it) = work.find_item_mut(*clip).ok_or(EditError::NoItem(*clip))?;
        it.speed = speed;
        it.reverse = reverse;
        it.duration = new_dur;
        let frame = work.settings.frame_rate.frame_duration();
        let track = work.track_mut(tid).ok_or(EditError::NoTrack(tid))?;
        fades_follow_edges(track, *clip, true);
        if !ripple {
            transitions_stay_within_clips(track, *clip, frame);
        }
        origins.push((tid, old_end, delta));
    }
    let main_from = origins.first().map(|o| o.1).unwrap_or_default();
    let shift = origins.iter().map(|o| o.2).max().unwrap_or_default();
    if ripple && shift != Tick::ZERO {
        for tr in work.all_tracks_mut() {
            if tr.locked {
                continue;
            }
            let member = origins.iter().find(|o| o.0 == tr.id).map(|o| o.1);
            if member.is_none() && !tr.sync_lock {
                continue;
            }
            let from = member.unwrap_or(main_from);
            for i in &mut tr.items {
                if !clips.contains(&i.id) && i.start >= from {
                    // later clips must still end on the representable timeline
                    let start = i.start.0.checked_add(shift.0).filter(|s| s.checked_add(i.duration.0).is_some());
                    i.start = Tick(start.ok_or_else(|| EditError::Other("the speed change would move later clips past the end of the timeline".into()))?);
                }
            }
            tr.sort();
        }
    }
    if ripple {
        let mut spans = Vec::with_capacity(origins.len());
        for (clip, &(_, old_end, delta)) in clips.iter().zip(&origins) {
            spans.push((work.find_item(*clip).ok_or(EditError::NoItem(*clip))?.1.start, old_end, delta));
        }
        captions_follow_speed(&mut work, &spans, shift);
    }
    if ripple {
        transitions_follow_cuts(seq, &mut work);
    }
    work.check().map_err(EditError::Other)?;
    *seq = work;
    Ok(())
}

/// Add a transition at the cut between `from` and `to` (or at a single clip edge).
pub fn add_transition(seq: &mut Sequence, track: TrackId, mut tr: Transition, ctx: &mut EditCtx) -> Result<TransitionId> {
    let t = seq.track_mut(track).ok_or(EditError::NoTrack(track))?;
    if t.locked {
        return Err(EditError::Locked);
    }
    tr.id = TransitionId(ctx.alloc());
    // Replace an existing transition at the same place.
    t.transitions.retain(|x| !(x.range().overlaps(&tr.range()) && (x.from == tr.from || x.to == tr.to)));
    let id = tr.id;
    t.transitions.push(tr);
    t.sort();
    Ok(id)
}

#[cfg(test)]
mod tests;
