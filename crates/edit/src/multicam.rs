//! Multi-camera editing: switching angles, recording cuts live, healing through edits and
//! flattening multi-camera clips into the clips they show.
//!
//! A multi-camera clip is a track item whose [`TrackItem::multicam`] is set; it refers to a
//! multi-camera source sequence. Its angle is a camera index of that source.

use std::collections::{BTreeMap, HashMap, HashSet};

use filmcraft_project::{ClipId, ItemId, Mask, MulticamSel, Project, Sequence, Track, TrackId, TrackItem, TrackKind, is_modified_intrinsic};
use filmcraft_time::{Tick, TimeRange};

use crate::unnest::unnest_motion;
use crate::{EditCtx, EditError, Result, remove_orphan_transitions, split_track_at, split_track_item};

/// Whether `it` is a multi-camera clip (enabled or not).
pub fn is_multicam(it: &TrackItem) -> bool {
    it.multicam.is_some()
}

/// Set the angle of multi-camera clips. Returns how many changed.
pub fn set_angle(seq: &mut Sequence, clips: &[ClipId], angle: u32) -> usize {
    let mut n = 0;
    for t in seq.all_tracks_mut() {
        if t.locked {
            continue;
        }
        for it in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
            if let Some(m) = &mut it.multicam
                && m.angle != angle
            {
                m.angle = angle;
                n += 1;
            }
        }
    }
    n
}

/// Enable or disable multi-camera behaviour of clips (Multi-Camera ▸ Enable). Clips that are not
/// multi-camera clips are left alone. Returns how many changed.
pub fn set_enabled(seq: &mut Sequence, clips: &[ClipId], enabled: bool) -> usize {
    let mut n = 0;
    for t in seq.all_tracks_mut() {
        for it in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
            if let Some(m) = &mut it.multicam
                && m.enabled != enabled
            {
                m.enabled = enabled;
                n += 1;
            }
        }
    }
    n
}

/// Two adjacent pieces of one multi-camera clip that a cut between them would not change.
fn continuous(a: &TrackItem, b: &TrackItem) -> bool {
    a.multicam.is_some() && !a.reverse && a.frame_hold.is_none() && a.source_out() == b.source_in && crate::through::is_through_edit(a, b)
}

/// Remove through edits between pieces of the same multi-camera clip showing the same angle,
/// for edit points in `range` (inclusive of its ends). Returns the ids of the removed pieces.
pub fn heal_track(track: &mut Track, range: TimeRange) -> Vec<ClipId> {
    heal_track_where(track, |a, b| b.start >= range.start && b.start <= range.end() && continuous(a, b))
}

fn heal_track_where(track: &mut Track, can_join: impl Fn(&TrackItem, &TrackItem) -> bool) -> Vec<ClipId> {
    let mut removed = Vec::new();
    let mut i = 0;
    while i + 1 < track.items.len() {
        let (a, b) = (&track.items[i], &track.items[i + 1]);
        if can_join(a, b) {
            let (aid, bid) = (a.id, b.id);
            let dur = b.duration;
            track.items[i].duration += dur;
            track.items.remove(i + 1);
            track.transitions.retain(|tr| !(tr.from == Some(aid) && tr.to == Some(bid)));
            for tr in &mut track.transitions {
                if tr.from == Some(bid) {
                    tr.from = Some(aid);
                }
                if tr.to == Some(bid) {
                    tr.to = Some(aid);
                }
            }
            removed.push(bid);
        } else {
            i += 1;
        }
    }
    remove_orphan_transitions(track);
    removed
}

/// One live switch: from `time` on, show `angle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub time: Tick,
    pub angle: u32,
    /// Whether linked audio follows this particular switch.
    pub switch_audio: bool,
}

/// For simultaneous presses, keep the last one that applies to this track kind.
fn track_cuts(cuts: impl Iterator<Item = Cut>) -> Vec<Cut> {
    let mut by_time = BTreeMap::new();
    for cut in cuts {
        by_time.insert(cut.time, cut);
    }
    by_time.into_values().collect()
}

/// A linked edit can disappear only when every member on both sides can join its
/// partner at the same time. Decide on the unsimplified tracks so track order cannot
/// change the outcome. Right-hand clip IDs stay valid across consecutive joins.
fn recorded_joins(seq: &Sequence, participants: &HashSet<ClipId>, first: Tick, end: Tick) -> HashSet<ClipId> {
    let mut group_sizes = HashMap::<u64, usize>::new();
    let mut linked = HashMap::<(u64, u64, Tick), Vec<ClipId>>::new();
    let mut joins = HashSet::new();
    for track in seq.all_tracks() {
        for link in track.items.iter().filter_map(|item| item.link) {
            *group_sizes.entry(link).or_default() += 1;
        }
        for pair in track.items.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if b.start < first || b.start > end || !participants.contains(&a.id) || !participants.contains(&b.id) {
                continue;
            }
            if !continuous(a, b) || track.transitions.iter().any(|tr| tr.from == Some(a.id) || tr.to == Some(b.id)) {
                continue;
            }
            match (a.link, b.link) {
                (Some(left), Some(right)) => linked.entry((left, right, b.start)).or_default().push(b.id),
                (None, None) => {
                    joins.insert(b.id);
                }
                _ => {}
            }
        }
    }
    for ((left, right, _), members) in linked {
        if group_sizes.get(&left) == Some(&members.len()) && group_sizes.get(&right) == Some(&members.len()) {
            joins.extend(members);
        }
    }
    joins
}

/// Keep audio transitions attached to their actual clip edges. A fade keeps its
/// full timeline range across a picture edit, even if the edge piece gets shorter.
fn split_recorded_audio(track: &mut Track, at: Tick, ctx: &mut EditCtx, links: &mut HashMap<u64, u64>) -> Option<ClipId> {
    let (left, right) = split_track_item(track, at, ctx, links)?;
    for transition in &mut track.transitions {
        if transition.from == Some(left) {
            transition.from = Some(right);
        }
    }
    Some(right)
}

/// Apply a live pass to the source's video and linked audio tracks. Each eligible cut runs
/// until the next eligible cut on that track, or until the pass ends. Locked tracks are skipped.
/// Through edits are healed; returns the number of edit points inside the recorded range.
pub fn record(seq: &mut Sequence, tracks: &[TrackId], source: ItemId, cuts: &[Cut], end: Tick, ctx: &mut EditCtx) -> usize {
    let before_end = cuts.iter().copied().filter(|cut| cut.time < end);
    let video = track_cuts(before_end.clone());
    let audio = track_cuts(before_end.filter(|cut| cut.switch_audio));
    let Some(first) = video.first().map(|c| c.time) else { return 0 };
    let mut participants = HashSet::new();
    let mut video_links = HashSet::new();
    for tr in seq.video_tracks.iter().filter(|tr| tracks.contains(&tr.id) && !tr.locked) {
        for item in tr.items.iter().filter(|i| i.item == source && is_multicam(i) && i.end() >= first && i.start <= end) {
            participants.insert(item.id);
            video_links.extend(item.link);
        }
    }
    for tr in seq.audio_tracks.iter().filter(|tr| tracks.contains(&tr.id) && !tr.locked) {
        participants.extend(tr.items.iter().filter(|i| i.item == source && is_multicam(i) && i.link.is_some_and(|l| video_links.contains(&l))).map(|i| i.id));
    }

    let mut links_by_time = HashMap::new();
    for tr in seq.all_tracks_mut().filter(|tr| !tr.locked && tracks.contains(&tr.id)) {
        // Split linked picture and sound together even when only one angle changes.
        // Right-to-left splitting gives both partners the same original link at each cut.
        let split = match tr.kind {
            TrackKind::Audio => split_recorded_audio,
            TrackKind::Video => split_track_at,
        };
        for t in std::iter::once(end).chain(video.iter().rev().map(|c| c.time)) {
            if tr.item_at(t).is_some_and(|i| i.start < t && participants.contains(&i.id))
                && let Some(right) = split(tr, t, ctx, links_by_time.entry(t).or_default())
            {
                participants.insert(right);
            }
        }
        let cuts = match tr.kind {
            TrackKind::Video => &video,
            TrackKind::Audio => &audio,
        };
        for (k, c) in cuts.iter().enumerate() {
            let r_end = cuts.get(k + 1).map_or(end, |n| n.time);
            for it in tr.items.iter_mut().filter(|i| i.start >= c.time && i.end() <= r_end && participants.contains(&i.id)) {
                if let Some(m) = &mut it.multicam {
                    m.angle = c.angle;
                }
            }
        }
    }
    let joins = recorded_joins(seq, &participants, first, end);
    let mut points = 0;
    for tr in seq.all_tracks_mut().filter(|tr| !tr.locked && tracks.contains(&tr.id)) {
        heal_track_where(tr, |_, b| joins.contains(&b.id));
        points += tr.items.iter().filter(|i| i.start > first && i.start < end && participants.contains(&i.id)).count();
    }
    points
}

/// The clips `outer`, a multi-camera (or any nested) clip of `seq`, shows, as track items of `seq`:
/// the parts of the items of `source_track`, a track of the sequence `nested` it plays, inside the
/// clip's source range, moved to timeline time.
/// Inner links are remapped through `links` (so a flattened video/audio pair stays linked).
/// Fails for clips with a speed change, reverse or frame hold (no exact flattening).
pub fn flatten_items(
    project: &Project,
    (seq, outer): (&Sequence, &TrackItem),
    (nested, source_track): (&Sequence, &Track),
    ctx: &mut EditCtx,
    links: &mut HashMap<u64, u64>,
) -> Result<Vec<TrackItem>> {
    if (outer.speed - 1.0).abs() > 1e-9 || outer.reverse || outer.frame_hold.is_some() {
        return Err(EditError::Other("can't flatten a clip with a speed change, reverse or frame hold".into()));
    }
    let (s0, s1) = (outer.source_in, outer.source_out());
    let mut out = Vec::new();
    for ni in source_track.items.iter().filter(|i| i.start < s1 && i.end() > s0) {
        let mut it = ni.clone();
        if it.start < s0 {
            let cut = s0 - it.start;
            it.source_in += Tick((cut.0 as f64 * it.speed.abs()).round() as i64);
            it.duration -= cut;
            it.start = s0;
        }
        if it.end() > s1 {
            it.duration = s1 - it.start;
        }
        if it.duration <= Tick::ZERO {
            continue;
        }
        it.start = outer.start + (it.start - s0);
        it.id = ClipId(ctx.alloc());
        it.link = it.link.map(|l| *links.entry(l).or_insert_with(|| ctx.alloc()));
        it.group = None;
        // the outer clip's look carries over: its standard effects follow the inner ones, its Motion goes into theirs, and
        // of Opacity, Volume and the like it replaces those that only it has changed
        for e in &outer.effects {
            // keyed in the time of `nested`, the inner clip's effects in that of its media
            let mut e = e.clone();
            for p in e.params.values_mut().chain(e.masks.iter_mut().flat_map(Mask::params_mut)) {
                p.keyframes.iter_mut().for_each(|k| k.time = ni.moving_source_time_at(k.time));
                p.keyframes.sort_by_key(|k| k.time);
            }
            if !e.def().is_some_and(|d| d.intrinsic) {
                it.effects.push(e);
            } else if e.effect == "motion" {
                unnest_motion(project, (seq, outer), nested, &mut it, e);
            } else if is_modified_intrinsic(&e)
                && let Some(slot) = it.effects.iter_mut().find(|x| x.effect == e.effect)
                && !is_modified_intrinsic(slot)
            {
                *slot = e;
            }
        }
        out.push(it);
    }
    Ok(out)
}

/// Replace a multi-camera clip on `track` by `pieces` (from [`flatten_items`]); pieces whose
/// track is not `track` go to the tracks given with them. Returns the new ids.
pub fn replace_with(seq: &mut Sequence, clip: ClipId, pieces: Vec<(TrackId, TrackItem)>, ctx: &mut EditCtx) -> Result<Vec<ClipId>> {
    let (tid, _) = seq.find_item(clip).ok_or(EditError::NoItem(clip))?;
    let t = seq.track_mut(tid).ok_or(EditError::NoTrack(tid))?;
    if t.locked {
        return Err(EditError::Locked);
    }
    t.items.retain(|i| i.id != clip);
    remove_orphan_transitions(t);
    crate::overwrite(seq, pieces, ctx)
}

/// The multi-camera selection a freshly edited multi-camera clip gets.
pub fn default_sel(angle: u32) -> MulticamSel {
    MulticamSel { enabled: true, angle }
}
