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
//! - **Ripple delete** removes items and closes the gap on their tracks and every sync-locked, unlocked track;
//!   a clip that starts before the gap stays, unless it follows a linked clip that moves. It fails only when a clip
//!   would land on another one or before the start of the sequence.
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

use filmcraft_project::{
    ClipId, EffectInstance, ItemId, ParamValue, Sequence, Track, TrackId, TrackItem, TrackKind, Transition, TransitionAlign, TransitionId,
};
use filmcraft_time::{FrameRate, Tick, TimeRange};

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
    /// Names the clips a Ripple Delete would move onto another one (or before the start), with their tracks.
    #[error("Ripple Delete would put clips on top of each other: {0} (move or trim one of them, or turn off that track's Sync Lock)")]
    RippleBlocked(String),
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
    split_with_transitions(track, t, ctx, links, false)
}

/// Split as [`split_track_at`] does. With `razor`, a two-sided transition that starts before the
/// cut stays on its cut (#6933): the right piece becomes its outgoing clip, provided the two pieces
/// are [`continuous`], so the right piece plays what the left one showed before the razor.
fn split_with_transitions(track: &mut Track, t: Tick, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>, razor: bool) -> Option<ClipId> {
    let (old_id, new_id) = split_track_item(track, t, ctx, links)?;
    // A one-sided fade spanning the split is removed.
    track
        .transitions
        .retain(|tr| !(tr.start < t && t < tr.end() && (tr.from == Some(old_id) || tr.to == Some(old_id)) && !(tr.from.is_some() && tr.to.is_some())));
    // A razor leaves the right piece touching the next clip. Range edits can open a gap or
    // replace part of the transition, so they keep the split rule that drops it.
    let follows = razor
        && match (track.item(old_id), track.item(new_id)) {
            (Some(left), Some(right)) => continuous(left, right),
            _ => false,
        };
    for tr in &mut track.transitions {
        if tr.from == Some(old_id) && (tr.start >= t || (follows && tr.to.is_some())) {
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
    if range.is_empty() {
        return Vec::new();
    }
    split_track_at(track, range.start, ctx, links);
    split_track_at(track, range.end(), ctx, links);
    let mut removed = Vec::new();
    track.items.retain(|i| {
        let inside = i.start >= range.start && i.end() <= range.end();
        if inside {
            removed.push(i.id);
        }
        !inside
    });
    // an overwrite places its clip after this: nothing is fitted to the gap it leaves for now
    drop_orphans(track);
    removed
}

/// Shift every item starting at or after `at` by `delta`.
pub fn shift_track_from(track: &mut Track, at: Tick, delta: Tick) {
    // A transition follows its incoming clip. Decide before the items move: it may start before
    // `at` (a razor keeps a dissolve on its cut) while its cut moves.
    let moves: Vec<bool> = track
        .transitions
        .iter()
        .map(|tr| tr.start >= at || (tr.end() > at && tr.from.is_none()) || tr.to.and_then(|c| track.item(c)).is_some_and(|to| to.start >= at))
        .collect();
    for i in &mut track.items {
        if i.start >= at {
            i.start += delta;
        }
    }
    for (tr, moves) in track.transitions.iter_mut().zip(moves) {
        if moves {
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
/// A one-sided fade needs only its clip. Moves nothing.
fn drop_orphans(track: &mut Track) {
    let ids: HashMap<ClipId, (Tick, Tick)> = track.items.iter().map(|i| (i.id, (i.start, i.end()))).collect();
    track.transitions.retain(|tr| match (tr.from, tr.to) {
        (Some(f), Some(t)) => matches!((ids.get(&f), ids.get(&t)), (Some(&(_, end)), Some(&(start, _))) if end == start),
        (Some(c), None) | (None, Some(c)) => ids.contains_key(&c),
        (None, None) => false,
    });
}

/// Drop orphaned transitions ([`drop_orphans`]). A transition that stays is also fitted into the extent
/// around its cut ([`clips_span`], [`keep_within_clips`]): an edit that moved or removed the clips
/// there (a ripple delete, say) may leave it reaching past them. The outgoing side reaches across
/// the pieces that carry its media on ([`same_media`]), the incoming side across every clip that
/// [`touches`] the one before, so a change to how a piece looks never moves a transition.
///
/// This is for a finished layout: a move fitted between two steps of an edit (an overwrite that
/// has cleared its range but not placed its clip) would stay. `Session::edit` runs this on every
/// sequence an edit changed, so commands need not call it themselves; the steps in this crate
/// only [`drop_orphans`].
pub fn remove_orphan_transitions(track: &mut Track) {
    drop_orphans(track);
    let mut spans: Vec<Option<(Tick, Tick, Tick)>> = track.transitions.iter().map(|tr| clips_span(track, tr, same_media, touches)).collect();
    spans.reverse();
    track.transitions.retain_mut(|tr| {
        let span = spans.pop().flatten();
        match (tr.from, tr.to, span) {
            // a stored alignment depends only on whether it sits at either end of the cut, so no frame is needed
            (Some(_), Some(_), Some(span)) => {
                keep_within_clips(tr, span, Tick::ZERO);
                true
            }
            (Some(_), Some(_), None) => false,
            _ => true,
        }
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
/// speed change). Fades on resized clips are placed on the new edge. Other transitions shift
/// with their anchor, and a transition between two clips also stays within the room around its cut
/// ([`clips_span`], [`keep_within_clips`]): before it, the pieces that carry the outgoing media on
/// ([`same_media`]); after it, every clip that [`touches`] the one before, except past a piece this
/// edit shortened, where only its own media counts (a ripple trim of the incoming clip pulls the
/// next shot up to it).
fn transitions_follow_cuts(before: &Sequence, after: &mut Sequence) {
    let frame = after.settings.frame_rate.frame_duration();
    for track in after.all_tracks_mut() {
        let Some(old) = before.track(track.id) else { continue };
        let prior_durations: HashMap<ClipId, Tick> = old.items.iter().map(|i| (i.id, i.duration)).collect();
        let reaches = |a: &TrackItem, b: &TrackItem| touches(a, b) && (same_media(a, b) || prior_durations.get(&a.id).is_none_or(|d| *d <= a.duration));
        let shifts: Vec<_> = track
            .transitions
            .iter()
            .map(|tr| {
                if let Some(clip) = fade_clip(tr)
                    && let (Some(prior), Some(edge)) = (old.item(clip), fade_edge(track, clip))
                    && prior.duration != edge.range.duration
                {
                    return (Tick::ZERO, None, Some(edge));
                }
                let d = match (transition_anchor(old, tr), transition_anchor(track, tr)) {
                    (Some(a), Some(b)) => b - a,
                    _ => Tick::ZERO,
                };
                (d, clips_span(track, tr, same_media, reaches), None)
            })
            .collect();
        for (tr, (d, within, fade_edge)) in track.transitions.iter_mut().zip(shifts) {
            if let Some(edge) = fade_edge {
                // Speed/Duration may already have fitted this fade. Use the final edge once.
                place_edge_fade(tr, &edge);
                continue;
            }
            tr.start += d;
            if let Some(span) = within {
                keep_within_clips(tr, span, frame);
            }
        }
    }
}

/// Effect id of the hidden remix state (`filmcraft_render::remix::EFFECT`; this crate cannot depend
/// on the renderer).
const REMIX_EFFECT: &str = "remix";

/// Whether the renderer times `e` from the start of its clip, or over the clip's length
/// (`FxCtx::seconds` and `FxEnv::clip_seconds` in `filmcraft_render`; this crate cannot depend on
/// the renderer). Every piece of a cut starts that time again.
fn uses_clip_time(e: &EffectInstance) -> bool {
    match e.effect.as_str() {
        "auto_reframe" | "camera_shake" | "grow" | "light_leaks" | "lightning" | "move" | "posterize_time" | "shrink" | "spin" | "strobe"
        | "vr_digital_glitch" | "warp_stabilizer" | "wave_warp" | "wiggle" | "write_on" => true,
        // of the burn-in's sources only Frame Count counts from the clip's start
        "metadata_burnin" => e.param("source").is_some_and(|p| matches!(p.value, ParamValue::Choice(4))),
        _ => false,
    }
}

/// Whether the adjacent pieces `a` (left) and `b` (right) can stand in for each other across their
/// cut: either one can be extended over the other's time and show or sound the same as the
/// neighbour did. A transition may then reach across the cut, and a razor may hand it to the
/// right piece.
fn continuous(a: &TrackItem, b: &TrackItem) -> bool {
    // The mixer extends the endpoint's audio over the whole crossfade. Its mute
    // must agree with every piece it plays over, even with identical media timing.
    let muted = |it: &TrackItem| it.essential.as_ref().is_some_and(|sound| sound.mute);
    // A remixed clip has no linear media to extend: it plays only inside its own range.
    let remixed = |it: &TrackItem| it.effects.iter().any(|e| e.effect == REMIX_EFFECT && e.enabled);
    // Rolls, crawls and protected intros/outros restart on each piece. Even
    // matching settings cannot extend one piece's local clock over its neighbour.
    let local_time = |it: &TrackItem| it.graphic.as_deref().is_some_and(|m| m.roll.mode != filmcraft_project::RollMode::Off || m.has_responsive_time());
    // So do some effects: Strobe Light on the right piece starts over at the cut.
    let clip_timed = |it: &TrackItem| it.effects.iter().any(|e| e.enabled && uses_clip_time(e));
    // Matching holds are through edits even after a slip. Without Hold Filters
    // the endpoint's animation must still meet its neighbour at the split.
    muted(a) == muted(b)
        && !remixed(a)
        && !remixed(b)
        && !local_time(a)
        && !local_time(b)
        && !clip_timed(a)
        && !clip_timed(b)
        && through::is_through_edit(a, b)
        && (a.frame_hold.is_none() || a.effect_time_at(b.start).0.abs_diff(b.effect_time_at(b.start).0) <= through::MEDIA_SLACK)
}

/// Whether `b` starts where `a` ends.
fn touches(a: &TrackItem, b: &TrackItem) -> bool {
    a.end() == b.start
}

/// Whether `b` starts where `a` ends and carries its media on: same source, speed and direction,
/// with source times that continue, or the same held frame. How each piece looks (effects, gain,
/// enabled state, camera angle, a frame hold) does not count.
fn same_media(a: &TrackItem, b: &TrackItem) -> bool {
    // splitting a still (a hold with Hold Filters on) gives both pieces the same In point
    let still = |it: &TrackItem| it.hold_filters && it.frame_hold.is_some();
    let (end, start) = if a.reverse { (b.source_out(), a.source_in) } else { (a.source_out(), b.source_in) };
    touches(a, b)
        && a.item == b.item
        && a.speed == b.speed
        && a.reverse == b.reverse
        && (end.0.abs_diff(start.0) <= through::MEDIA_SLACK
            || (a.frame_hold.is_some() && a.frame_hold == b.frame_hold)
            || ((still(a) || still(b)) && a.source_in == b.source_in))
}

/// Extent of both sides of a cut (#6933): the outgoing clip with the neighbours before it that
/// `before` accepts, the incoming clip with those after it that `after` accepts.
///
/// Resizing a transition passes [`continuous`] for both. Fitting one after an edit must not move
/// it because a piece merely looks different, so it passes [`same_media`] before the cut. After
/// the cut it takes any clip that [`touches`] (but see [`transitions_follow_cuts`]): a transition
/// over a razored incoming clip plays that clip's left piece past its end, whatever follows.
/// Basing the limits on the current duration would lose room each time the user shortens it.
fn clips_span(
    track: &Track,
    tr: &Transition,
    before: impl Fn(&TrackItem, &TrackItem) -> bool,
    after: impl Fn(&TrackItem, &TrackItem) -> bool,
) -> Option<(Tick, Tick, Tick)> {
    let (from, to) = (tr.from?, tr.to?);
    let mut left = track.items.iter().position(|it| it.id == from)?;
    let mut right = track.items.iter().position(|it| it.id == to)?;
    let cut = track.items[right].start;
    while left > 0 && before(&track.items[left - 1], &track.items[left]) {
        left -= 1;
    }
    while right + 1 < track.items.len() && after(&track.items[right], &track.items[right + 1]) {
        right += 1;
    }
    let (lo, hi) = (track.items[left].start, track.items[right].end());
    (lo < hi).then_some((lo, cut, hi))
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

fn fade_clip(tr: &Transition) -> Option<ClipId> {
    match (tr.from, tr.to) {
        (None, Some(clip)) | (Some(clip), None) => Some(clip),
        _ => None,
    }
}

struct FadeEdge {
    range: TimeRange,
    keep_duration: bool,
}

fn fade_edge(track: &Track, clip: ClipId) -> Option<FadeEdge> {
    let item = track.item(clip)?;
    // Track::multicam_fade_span bounds the rendered audio even when a break
    // leaves only the anchor piece. Keep the requested duration so it can regrow.
    Some(FadeEdge { range: item.range(), keep_duration: track.kind == TrackKind::Audio && item.multicam.is_some() })
}

fn place_edge_fade(tr: &mut Transition, edge: &FadeEdge) {
    if !edge.keep_duration {
        tr.duration = tr.duration.min(edge.range.duration);
    }
    tr.start = if tr.from.is_none() { edge.range.start } else { edge.range.end() - tr.duration };
}

/// Keep a clip's one-sided transitions (a fade in from nothing, a fade out to nothing) on its edges
/// after a regular trim moved them (#374). Ordinary fades fit within the clip. Transitions between
/// two clips are left alone: a regular trim cannot move their cut.
fn fades_follow_edges(track: &mut Track, clip: ClipId) {
    let Some(edge) = fade_edge(track, clip) else { return };
    for tr in &mut track.transitions {
        if fade_clip(tr) == Some(clip) {
            place_edge_fade(tr, &edge);
        }
    }
}

/// Keep each transition between two clips within them ([`keep_within_clips`]) after a regular trim
/// or a non-ripple speed change made a clip shorter. Every transition of the track is checked: a
/// shorter clip can also end the run of media ([`same_media`]) before a cut, or of touching clips
/// ([`touches`]) after it, that a transition beside it reached across.
fn transitions_stay_within_clips(track: &mut Track, frame: Tick) {
    let spans: Vec<Option<(Tick, Tick, Tick)>> = track.transitions.iter().map(|tr| clips_span(track, tr, same_media, touches)).collect();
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
    let mut links = HashMap::new();
    let mut ids = Vec::new();
    for (tid, _) in &placements {
        if track_mut(seq, *tid)?.locked {
            return Err(EditError::Locked);
        }
    }
    for (tid, item) in placements {
        let t = track_mut(seq, tid)?;
        clear_track_range(t, item.range(), ctx, &mut links);
        ids.push(item.id);
        place(t, item);
    }
    Ok(ids)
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
        if let Some(id) = split_with_transitions(tr, t, ctx, &mut links, true) {
            out.push(id);
        }
    }
    out
}

/// Razor only the given items (and their linked partners if listed) at `t`.
pub fn razor_items(seq: &mut Sequence, items: &[ClipId], t: Tick, ctx: &mut EditCtx) -> Vec<ClipId> {
    split_items_at(seq, items, t, ctx, true)
}

/// Split only the given items at `t` like [`razor_items`], but with the rule of any other range
/// edit for transitions: one that starts before `t` keeps the left piece and is dropped. For
/// callers that change the right piece afterwards (a frame hold, a new camera angle): the part of
/// a dissolve before `t` must not play the changed piece.
pub fn split_items(seq: &mut Sequence, items: &[ClipId], t: Tick, ctx: &mut EditCtx) -> Vec<ClipId> {
    split_items_at(seq, items, t, ctx, false)
}

fn split_items_at(seq: &mut Sequence, items: &[ClipId], t: Tick, ctx: &mut EditCtx, razor: bool) -> Vec<ClipId> {
    let tracks: Vec<TrackId> = items.iter().filter_map(|c| seq.find_item(*c).map(|(tid, _)| tid)).collect();
    let mut links = HashMap::new();
    let mut out = Vec::new();
    for tr in seq.all_tracks_mut() {
        if tr.locked || !tracks.contains(&tr.id) {
            continue;
        }
        // only split if the item at t is one of ours
        if tr.item_at(t).is_some_and(|i| items.contains(&i.id))
            && let Some(id) = split_with_transitions(tr, t, ctx, &mut links, razor)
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
        // a ripple delete or a move goes on from here: nothing is fitted yet
        drop_orphans(tr);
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
    let moves = ripple_plan(&work, &spans, |t| affected.contains(&t))?;
    move_clips_left(&mut work, moves);
    for span in spans.iter().rev() {
        for ct in work.caption_tracks.iter_mut().filter(|c| !c.locked && c.sync_lock) {
            captions::extract_range(ct, *span);
        }
    }
    *seq = work;
    Ok(spans)
}

/// How far left a clip starting at a given time moves when `gaps` (in time order, apart) close from the last to the
/// first: each one takes along what then starts in or after it.
fn ripple_shift(gaps: &[TimeRange]) -> impl Fn(Tick) -> Tick {
    // for the first k gaps: their length together, and how late a clip, less that length, must start to move by all
    let (mut closed, mut floor) = (vec![Tick::ZERO], vec![Tick(i64::MIN)]);
    let (mut total, mut least) = (Tick::ZERO, Tick(i64::MIN));
    for g in gaps {
        total += g.duration;
        least = least.max(g.start - total);
        closed.push(total);
        floor.push(least);
    }
    move |start| {
        let k = gaps.partition_point(|g| g.start <= start);
        if start - closed[k] >= floor[k] {
            return closed[k];
        }
        // it starts in a gap, and moving by that one takes it to before an earlier one
        let at = gaps[..k].iter().rev().fold(start, |at, g| if at >= g.start { at - g.duration } else { at });
        start - at
    }
}

/// The clips that move left when a Ripple Delete closes `gaps` (in time order, apart and empty on the `edited`
/// tracks), each with how far.
///
/// On the edited and the sync-locked tracks a clip that starts before a gap stays where it is, also when it runs on
/// into the gap (a music bed), and a clip that starts in or after it moves. Linked clips stay together: the clip on
/// the edited track decides, or the first track's one when none is there, and its partners go as far as it does,
/// wherever they start. Refused when a clip would land on another one or before the start of the sequence, naming
/// them; clips that already overlap and move as far as each other are not in the way. Locked tracks take no part.
///
/// One pass over the clips for all the gaps: the menus ask this several times a frame while a gap is selected.
fn ripple_plan(seq: &Sequence, gaps: &[TimeRange], edited: impl Fn(TrackId) -> bool) -> Result<Vec<(ClipId, Tick)>> {
    let mut tracks: Vec<&Track> = seq.all_tracks().filter(|t| !t.locked && (edited(t.id) || t.sync_lock)).collect();
    tracks.sort_by_key(|t| !edited(t.id));
    // the clips that decide for their link: those on the first track that has it, by link and then by time
    let mut deciding: Vec<(u64, usize, &TrackItem)> =
        tracks.iter().enumerate().flat_map(|(n, t)| t.items.iter().filter_map(move |i| i.link.map(|l| (l, n, i)))).collect();
    deciding.sort_by_key(|(link, n, _)| (*link, *n));
    let mut first = None;
    deciding.retain(|&(link, n, _)| {
        let (first_link, first_track) = *first.get_or_insert((link, n));
        if first_link != link {
            first = Some((link, n));
        }
        first_link != link || first_track == n
    });
    let shared = |a: &TrackItem, b: &TrackItem| (a.end().min(b.end()) - a.start.max(b.start)).max(Tick::ZERO);
    let shift = ripple_shift(gaps);
    let mut moves = Vec::new();
    let mut blocked = Blocked::default();
    for (n, t) in tracks.iter().enumerate() {
        let mut clips: Vec<(Tick, Tick, &TrackItem)> = Vec::with_capacity(t.items.len());
        for i in &t.items {
            // several clips can share one link: the one it plays with longest decides, else the nearest
            let partner = i.link.and_then(|link| {
                let from = deciding.partition_point(|d| d.0 < link);
                let group = &deciding[from..];
                let group = &group[..group.partition_point(|d| d.0 == link)];
                if group.first().is_none_or(|d| d.1 == n) {
                    return None;
                }
                // clips of one track are in time order and apart: the ones over `i`, or one on each side of it
                let at = group.partition_point(|d| d.2.end() <= i.start);
                let over = group[at..].partition_point(|d| d.2.start < i.end());
                let near = if over > 0 { &group[at..at + over] } else { &group[at.saturating_sub(1)..group.len().min(at + 1)] };
                near.iter().map(|d| d.2).min_by_key(|p| (-shared(p, i).0, (p.start.0 - i.start.0).abs()))
            });
            let by = shift(partner.map_or(i.start, |p| p.start));
            if by != Tick::ZERO {
                moves.push((i.id, by));
            }
            clips.push((i.start - by, by, i));
        }
        blocked.check(seq, t.id, clips);
    }
    match blocked.into_error() {
        Some(e) => Err(e),
        None => Ok(moves),
    }
}

/// The collisions a Ripple Delete would cause: the first few in words, and how many there are.
#[derive(Default)]
struct Blocked {
    named: Vec<String>,
    count: usize,
}

impl Blocked {
    fn add(&mut self, text: impl FnOnce() -> String) {
        const NAMED: usize = 6;
        if self.named.len() < NAMED {
            self.named.push(text());
        }
        self.count += 1;
    }

    /// Look at one track's clips where they would end up: (new start, how far it moved left, clip).
    fn check(&mut self, seq: &Sequence, track: TrackId, mut clips: Vec<(Tick, Tick, &TrackItem)>) {
        clips.sort_by_key(|c| c.0);
        // the clip that reaches furthest so far
        let mut last: Option<(Tick, Tick, &TrackItem)> = None;
        for (start, by, i) in clips {
            // only the edit's own doing: a clip that stays may already start before the sequence (an imported project)
            if by != Tick::ZERO && start < Tick::ZERO {
                self.add(|| format!("{} \u{201c}{}\u{201d} would start before the sequence does", track_label(seq, track), i.name));
            }
            // two that move as far as each other overlap only if they already did (a project from an older build)
            if let Some((other_start, other_by, other)) = last
                && other_start + other.duration > start
                && other_by != by
            {
                let (a, b) = if by != Tick::ZERO { (i, other) } else { (other, i) };
                self.add(|| format!("{} \u{201c}{}\u{201d} would land on \u{201c}{}\u{201d}", track_label(seq, track), a.name, b.name));
            }
            if last.is_none_or(|(s, _, l)| start + i.duration > s + l.duration) {
                last = Some((start, by, i));
            }
        }
    }

    fn into_error(self) -> Option<EditError> {
        let more = self.count - self.named.len();
        let mut text = self.named.join("; ");
        if more > 0 {
            text.push_str(&format!("; and {more} more"));
        }
        (self.count > 0).then_some(EditError::RippleBlocked(text))
    }
}

/// Move each of the `moves` clips left, with the transitions into it and its fade out. A transition between two clips
/// that no longer meet is dropped (linked sounds that follow different pictures can come apart).
fn move_clips_left(seq: &mut Sequence, moves: Vec<(ClipId, Tick)>) {
    let moves: HashMap<ClipId, Tick> = moves.into_iter().collect();
    for t in seq.all_tracks_mut() {
        for i in &mut t.items {
            i.start -= moves.get(&i.id).copied().unwrap_or(Tick::ZERO);
        }
        for x in &mut t.transitions {
            x.start -= x.to.or(x.from).and_then(|c| moves.get(&c).copied()).unwrap_or(Tick::ZERO);
        }
        t.sort();
        remove_orphan_transitions(t);
    }
}

/// Close the gap containing `t` on a track (Ripple Delete on a gap): what starts in or after it moves left on every
/// sync-locked track, and a clip that starts before it stays unless it follows a linked clip that moves
/// ([`ripple_plan`]).
pub fn close_gap(seq: &mut Sequence, track: TrackId, t: Tick) -> Result<()> {
    let (_, moves) = gap_plan(seq, track, t)?;
    move_clips_left(seq, moves);
    Ok(())
}

/// The gap on `track` at `t` that [`close_gap`] would close, or why it can't (a locked track, no gap there, clips
/// that would land on others). Changes nothing, so menus can grey out Ripple Delete on a gap that won't close
/// (#2960).
pub fn closable_gap(seq: &Sequence, track: TrackId, t: Tick) -> Result<TimeRange> {
    gap_plan(seq, track, t).map(|(gap, _)| gap)
}

/// [`closable_gap`] with the clips that move.
fn gap_plan(seq: &Sequence, track: TrackId, t: Tick) -> Result<(TimeRange, Vec<(ClipId, Tick)>)> {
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
    let moves = ripple_plan(seq, &[gap], |t| t == track)?;
    Ok((gap, moves))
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
/// transitions that would travel with a move are copied with them. Returns the copies' ids in
/// the order of `moves`.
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
    // worked out on the original ids, then moved over to the copies (only transitions whose every
    // clip is copied travel; one whose partner stays with the originals is not duplicated)
    let carried = carried_transitions(&work, &placed);
    let mut ids = HashMap::new();
    let mut links = HashMap::new();
    let mut groups = HashMap::new();
    for (_, it) in &mut placed {
        let id = ClipId(ctx.alloc());
        ids.insert(it.id, id);
        it.id = id;
        if let Some(l) = it.link {
            it.link = Some(*links.entry(l).or_insert_with(|| ctx.alloc()));
        }
        // copies of grouped clips form a group of their own, never one with the originals
        if let Some(g) = it.group {
            it.group = Some(*groups.entry(g).or_insert_with(|| ctx.alloc()));
        }
    }
    // a copy whose linked partner is not copied is not linked
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for l in placed.iter().filter_map(|(_, it)| it.link) {
        *counts.entry(l).or_default() += 1;
    }
    for (_, it) in &mut placed {
        if it.link.is_some_and(|l| counts.get(&l).copied().unwrap_or(0) < 2) {
            it.link = None;
        }
    }
    let out = if insert_mode { insert(&mut work, placed, ctx)? } else { overwrite(&mut work, placed, ctx)? };
    for (dest, mut tr) in carried {
        tr.id = TransitionId(ctx.alloc());
        tr.from = tr.from.and_then(|c| ids.get(&c).copied());
        tr.to = tr.to.and_then(|c| ids.get(&c).copied());
        let t = track_mut(&mut work, dest)?;
        if [tr.from, tr.to].into_iter().flatten().all(|c| t.item(c).is_some()) && (tr.from.is_some() || tr.to.is_some()) {
            t.transitions.push(tr);
            t.sort();
        }
    }
    *seq = work;
    Ok(out)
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

/// Whether a clip whose duration grows by `ext` from the end it plays towards (the Out edge, or a
/// reversed clip's In edge) still stays inside `media`. The source Out is rounded from the whole
/// duration, so an extension the media reaches can still land the source Out a tick past it (#4812).
fn out_growth_fits(it: &TrackItem, ext: Tick, speed: f64, media: Tick) -> bool {
    it.duration.0.checked_add(ext.0).and_then(|d| it.source_in.0.checked_add(src_of(Tick(d), speed).0)).is_some_and(|out| out <= media.0)
}

/// Largest exact-tick extension near `ext` (from `avail / speed`) that satisfies `fits`.
/// Keeps sample-accurate handles for audio trims while enforcing the rounded source-duration
/// check and recovering a 1-tick float-division undershoot.
fn exact_media_limit(ext: Tick, avail: Tick, speed: f64, fits: impl Fn(Tick) -> bool) -> Tick {
    if ext <= Tick::ZERO {
        return ext;
    }
    if fits(ext) {
        let next = Tick(ext.0.saturating_add(1));
        if next > ext && (next.0 as f64 * speed) <= avail.0 as f64 && fits(next) { next } else { ext }
    } else if !fits(Tick::ZERO) {
        Tick::ZERO
    } else {
        let (mut lo, mut hi) = (0i64, ext.0);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if fits(Tick(mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Tick(lo)
    }
}

/// The frame boundary one frame before `t`, which must be one.
fn frame_before(rate: FrameRate, t: Tick) -> Tick {
    rate.tick_of(rate.frame_at(t).saturating_sub(1))
}

/// The frame boundary one frame after `t`, which must be one.
fn frame_after(rate: FrameRate, t: Tick) -> Tick {
    rate.tick_of(rate.frame_at(t).saturating_add(1))
}

/// Largest extension from `end` in the positive direction that lands on a frame boundary reached
/// by the media (#4704, #4812). Used for Out trims and for Ripple In trims, where `start` stays
/// fixed and the clip's end moves forward.
fn frame_media_limit_from_end(rate: FrameRate, end: Tick, ext: Tick, fits_ext: impl Fn(Tick) -> bool) -> Tick {
    let fits = |t: Tick| fits_ext(Tick(t.0.saturating_sub(end.0)));
    let mut last = rate.snap(Tick(end.0.saturating_add(ext.0)));
    if last >= end && !fits(last) {
        last = frame_before(rate, last);
    } else {
        // the division can land a tick short of a whole frame, so a boundary the media
        // still reaches is kept instead of being rounded away (#4812)
        let after = frame_after(rate, last);
        if fits(after) {
            last = after;
        }
    }
    Tick(last.0.saturating_sub(end.0)).max(Tick::ZERO)
}

/// Neighbours on the same track: (previous end, next start).
fn neighbours(track: &Track, id: ClipId) -> (Tick, Tick) {
    let idx = track.items.iter().position(|i| i.id == id).unwrap_or(0);
    let prev_end = if idx > 0 { track.items[idx - 1].end() } else { Tick::ZERO };
    let next_start = track.items.get(idx + 1).map(|i| i.start).unwrap_or(Tick::MAX);
    (prev_end, next_start)
}

/// Compute the `(lo, hi)` delta bounds a trim may apply for a single clip.
fn trim_bounds(seq: &Sequence, clip: ClipId, edge: Edge, mode: TrimMode, ctx: &EditCtx) -> Result<(Tick, Tick)> {
    let tid = unlocked_track(seq, clip)?;
    let (_, it) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let tr = seq.track(tid).ok_or(EditError::NoTrack(tid))?;
    let frame_grid = tr.kind == TrackKind::Video;
    let (prev_end, next_start) = neighbours(tr, clip);
    let media = media_len(ctx, it);
    let speed = it.speed.abs().max(1e-9);
    match edge {
        Edge::In => {
            // extending left (d<0) needs media before source_in; shortening needs min duration
            // a reversed clip plays source_out down to source_in, so its In edge consumes media after source_out
            let handle = match (it.reverse, media) {
                (true, Some(m)) => (m - it.source_out()).max(Tick::ZERO),
                (true, None) => Tick::MAX,
                (false, _) => head(ctx, it),
            };
            let max_ext = if handle == Tick::MAX {
                Tick::MAX
            } else {
                let ext = Tick((handle.0 as f64 / speed).floor() as i64);
                // a reversed clip's In edge consumes media after its source Out, which is rounded
                // from the whole duration rather than from the extension alone (#4812)
                let fits_ext = |ext: Tick| match (it.reverse, media) {
                    (true, Some(m)) => out_growth_fits(it, ext, speed, m),
                    _ => src_of(ext, speed) <= handle,
                };
                if ext <= Tick::ZERO {
                    ext
                } else if !frame_grid {
                    exact_media_limit(ext, handle, speed, fits_ext)
                } else if mode == TrimMode::Ripple {
                    frame_media_limit_from_end(seq.settings.frame_rate, it.end(), ext, fits_ext)
                } else {
                    // stop at the first frame boundary the media reaches, so the In edge stays on a frame
                    // when the clip's speed is not 100% (#4704)
                    let rate = seq.settings.frame_rate;
                    let limit = Tick(it.start.0.saturating_sub(ext.0));
                    let fits = |t: Tick| fits_ext(Tick(it.start.0.saturating_sub(t.0)));
                    // the division can land a tick past a whole frame, so a boundary the media still
                    // reaches is kept instead of being rounded away (#4812)
                    let mut first = rate.snap(limit);
                    let before = frame_before(rate, first);
                    if fits(before) {
                        first = before;
                    } else if !fits(first) {
                        first = frame_after(rate, first);
                    }
                    Tick(it.start.0.saturating_sub(first.0)).max(Tick::ZERO)
                }
            };
            let lo = if mode == TrimMode::Regular { (-(it.start - prev_end)).max(-max_ext) } else { -max_ext };
            let hi = it.duration - ctx.min_duration;
            // a frame hold needs no source head, but a Regular trim still stops at the previous clip
            let lo = match (it.frame_hold.is_some(), mode) {
                (true, TrimMode::Regular) => -(it.start - prev_end),
                (true, _) => Tick::MIN,
                (false, _) => lo,
            };
            Ok((lo, hi.max(lo)))
        }
        Edge::Out => {
            let lo = -(it.duration - ctx.min_duration);
            let mut hi = if mode == TrimMode::Regular { next_start - it.end() } else { Tick::MAX };
            let remain = if it.reverse && it.frame_hold.is_none() {
                // a reversed clip's Out edge consumes media before source_in
                Some(head(ctx, it))
            } else {
                media.map(|m| m - it.source_out())
            };
            if let Some(remain) = remain.filter(|r| *r != Tick::MAX) {
                let ext = Tick((remain.0 as f64 / speed).floor() as i64);
                // the source Out is rounded from the whole duration, so ask where the clip's
                // source Out actually lands rather than how much the extension costs alone (#4812)
                let fits_ext = |ext: Tick| match (it.reverse, media) {
                    // a reversed clip's Out edge consumes media before source_in, which `head` measures
                    (true, _) => src_of(ext, speed) <= remain,
                    (false, Some(m)) => out_growth_fits(it, ext, speed, m),
                    (false, None) => true,
                };
                let limit = if ext <= Tick::ZERO {
                    ext
                } else if !frame_grid {
                    exact_media_limit(ext, remain, speed, fits_ext)
                } else {
                    frame_media_limit_from_end(seq.settings.frame_rate, it.end(), ext, fits_ext)
                };
                hi = hi.min(limit);
            }
            Ok((lo, hi.max(lo)))
        }
    }
}

/// Compute the clamped delta a trim may apply (for UI feedback while dragging).
pub fn clamp_trim(seq: &Sequence, clip: ClipId, edge: Edge, mode: TrimMode, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
    let (lo, hi) = trim_bounds(seq, clip, edge, mode, ctx)?;
    Ok(delta.clamp(lo, hi))
}

fn align_delta_to_video_frame(video: &TrackItem, rate: FrameRate, edge: Edge, mode: TrimMode, delta: Tick) -> Tick {
    let invert = edge == Edge::In && mode == TrimMode::Ripple;
    let (base, m) = match (edge, mode) {
        (Edge::In, TrimMode::Ripple) => (video.end(), -delta),
        (Edge::In, TrimMode::Regular) => (video.start, delta),
        (Edge::Out, _) => (video.end(), delta),
    };
    let target = Tick(base.0.saturating_add(m.0));
    let aligned = if m > Tick::ZERO {
        Tick(rate.snap(target).0.saturating_sub(base.0)).max(Tick::ZERO)
    } else {
        let mut snapped = rate.snap(target);
        if snapped < target {
            snapped = frame_after(rate, snapped);
        }
        -Tick(base.0.saturating_sub(snapped.0)).max(Tick::ZERO)
    };
    if invert { -aligned } else { aligned }
}

/// Compute the clamped delta a multi-clip trim may apply across `clips`. When the group includes an
/// unlocked video clip and a non-video partner, any finite group boundary in `delta`'s direction is
/// aligned onto the video clip's frame grid even when `delta` lands exactly on that boundary.
pub fn clamp_trim_group(seq: &Sequence, clips: &[ClipId], edge: Edge, mode: TrimMode, delta: Tick, ctx: &EditCtx) -> Result<Tick> {
    let mut d = delta;
    let mut any = false;
    let mut video: Option<&TrackItem> = None;
    let mut has_non_video = false;
    let mut group_lo = Tick::MIN;
    let mut group_hi = Tick::MAX;
    for c in clips {
        match trim_bounds(seq, *c, edge, mode, ctx) {
            Err(EditError::Locked) => continue,
            Err(e) => return Err(e),
            Ok((lo, hi)) => {
                any = true;
                if let Some((tid, it)) = seq.find_item(*c)
                    && let Some(tr) = seq.track(tid)
                {
                    if tr.kind == TrackKind::Video {
                        if video.is_none() {
                            video = Some(it);
                        }
                    } else {
                        has_non_video = true;
                    }
                }
                group_lo = group_lo.max(lo);
                group_hi = group_hi.min(hi);
                let x = d.clamp(lo, hi);
                if x.0.unsigned_abs() < d.0.unsigned_abs() {
                    d = x;
                }
            }
        }
    }
    if !any {
        return Err(EditError::Locked);
    }
    if d == Tick::ZERO || d.0.signum() != delta.0.signum() || !has_non_video {
        return Ok(d);
    }
    let Some(video) = video else {
        return Ok(d);
    };
    let rate = seq.settings.frame_rate;
    if delta > Tick::ZERO && group_hi > Tick::ZERO && group_hi < Tick::MAX {
        let aligned = align_delta_to_video_frame(video, rate, edge, mode, group_hi);
        d = d.min(aligned);
    } else if delta < Tick::ZERO && group_lo < Tick::ZERO && group_lo > -Tick::MAX {
        let aligned = align_delta_to_video_frame(video, rate, edge, mode, group_lo);
        d = d.max(aligned);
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
            fades_follow_edges(track, clip);
            transitions_stay_within_clips(track, frame);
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
    let d = clamp_trim_group(seq, clips, edge, TrimMode::Ripple, delta, ctx)?;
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
    let Some(&last) = open.last() else {
        return Err(EditError::Locked);
    };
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
    if d == Tick::ZERO {
        // Recomputing from rounded source ticks can change the rate without moving either edge.
        return seq.find_item(last).map(|(_, it)| it.speed.abs()).ok_or(EditError::NoItem(last));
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
        let (tid, it) = seq.find_item_mut(*c).ok_or(EditError::NoItem(*c))?;
        if edge == Edge::In {
            it.start += d;
        }
        it.duration = new_dur;
        it.speed = speed;
        fades_follow_edges(track_mut(seq, tid)?, *c);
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
        fades_follow_edges(track, *clip);
        if !ripple {
            transitions_stay_within_clips(track, frame);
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
