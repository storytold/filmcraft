//! Cross-sequence clip copying and hover preview for editing with two timelines visible (#4682).
//!
//! Resolves destination tracks with a pointer-selected track anchor so the hover preview and
//! committed drop always agree, preserve relative time/track offsets, linked partners, and
//! internal transitions, reject locked destination tracks before mutating anything, and leave the
//! source sequence untouched.

use std::collections::{HashMap, HashSet};

use filmcraft_edit as edit;
use filmcraft_project::{ClipId, ItemId, Sequence, TrackId, TrackItem, TrackKind, Transition, TransitionId};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::bad;
use crate::{Result, Session};

const CMD: &str = "timeline.copyToSequence";
const MAX_SEQUENCE_TRACKS: usize = 256;

fn plan_paste_tracks(
    q: &Sequence,
    targeted: &[TrackId],
    items: &[(TrackKind, usize, TrackItem)],
    anchor_override: Option<(Option<usize>, Option<usize>)>,
) -> Result<Vec<Option<usize>>> {
    let plan_kind = |kind: TrackKind, override_anchor: Option<usize>| -> Result<(Option<usize>, Option<usize>)> {
        let min_src = items.iter().filter(|(k, _, _)| *k == kind).map(|(_, ti, _)| *ti).min();
        let Some(min_src) = min_src else {
            return Ok((None, None));
        };
        let tracks = q.tracks(kind);
        if let Some(anchor) = override_anchor {
            return Ok((Some(min_src), Some(anchor)));
        }
        let targeted_idx: Vec<usize> = tracks.iter().enumerate().filter(|(_, t)| targeted.contains(&t.id)).map(|(i, _)| i).collect();
        if targeted_idx.is_empty() {
            // Keep distinct source tracks on distinct destination indices (creating extra tracks
            // if needed) so simultaneous clips never collapse onto the same track.
            Ok((Some(min_src), Some(0)))
        } else if targeted_idx.len() == tracks.len() {
            Ok((Some(0), Some(0)))
        } else {
            Ok((Some(min_src), Some(targeted_idx[0])))
        }
    };
    let (v_ov, a_ov) = anchor_override.unwrap_or((None, None));
    let v_plan = plan_kind(TrackKind::Video, v_ov)?;
    let a_plan = plan_kind(TrackKind::Audio, a_ov)?;
    let mut dests = Vec::with_capacity(items.len());
    for (kind, ti, _) in items {
        let tracks = q.tracks(*kind);
        let (min_src, anchor) = if *kind == TrackKind::Video { v_plan } else { a_plan };
        let dest = if let (Some(min_s), Some(anc)) = (min_src, anchor) {
            let d = anc.checked_add(ti.saturating_sub(min_s)).ok_or_else(|| bad(CMD, "destination track index out of range"))?;
            if d >= MAX_SEQUENCE_TRACKS {
                return Err(bad(CMD, format!("copy exceeds maximum of {MAX_SEQUENCE_TRACKS} tracks")));
            }
            Some(d)
        } else {
            None
        };
        if let Some(d) = dest
            && let Some(tr) = tracks.get(d)
            && tr.locked
        {
            return Err(edit::EditError::Locked.into());
        }
        dests.push(dest);
    }
    Ok(dests)
}

fn ensure_tracks(q: &mut Sequence, kind: TrackKind, needed: usize, ctx: &mut edit::EditCtx) {
    let (tracks, prefix, ch) = match kind {
        TrackKind::Video => (&mut q.video_tracks, "Video", None),
        TrackKind::Audio => (&mut q.audio_tracks, "Audio", Some(q.settings.audio_master)),
    };
    while tracks.len() < needed {
        let n = tracks.len() + 1;
        let mut t = filmcraft_project::Track::new(TrackId(ctx.alloc()), kind, format!("{prefix} {n}"));
        if let Some(c) = ch {
            t.channels = c;
        }
        tracks.push(t);
    }
}

/// One clip's resolved landing position in the destination sequence, used by both the UI hover
/// preview and the committed drop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossDropPreviewItem {
    pub clip: ClipId,
    pub name: String,
    pub kind: TrackKind,
    pub dest_track: usize,
    pub start: Tick,
    pub duration: Tick,
}

/// Validated cross-sequence copy plan ready to preview or apply.
pub(crate) struct CrossDropPlan {
    pub items: Vec<(TrackKind, usize, TrackItem)>,
    pub transitions: Vec<(TrackKind, usize, Transition)>,
    pub dests: Vec<Option<usize>>,
    pub base_time: Tick,
}

/// Collect `clip_ids` from `src` along with internal transitions, normalizing starts relative to
/// the earliest copied clip.
fn collect_source(src: &Sequence, clip_ids: &[ClipId]) -> Result<(Vec<(TrackKind, usize, TrackItem)>, Vec<(TrackKind, usize, Transition)>, Tick)> {
    let want: HashSet<ClipId> = clip_ids.iter().copied().collect();
    if want.is_empty() {
        return Err(bad(CMD, "need at least one clip"));
    }
    let mut min = Tick(i64::MAX);
    let mut found = 0usize;
    for (_, list) in [(TrackKind::Video, &src.video_tracks), (TrackKind::Audio, &src.audio_tracks)] {
        for tr in list {
            for it in &tr.items {
                if want.contains(&it.id) {
                    min = min.min(it.start);
                    found += 1;
                }
            }
        }
    }
    if found != want.len() {
        return Err(bad(CMD, "clip not found in source sequence"));
    }
    let copied = |c: Option<ClipId>| c.is_none_or(|id| want.contains(&id));
    let mut items = Vec::with_capacity(found);
    let mut transitions = Vec::new();
    for (kind, list) in [(TrackKind::Video, &src.video_tracks), (TrackKind::Audio, &src.audio_tracks)] {
        for (ti, tr) in list.iter().enumerate() {
            for it in tr.items.iter().filter(|i| want.contains(&i.id)) {
                items.push((kind, ti, TrackItem { start: it.start - min, ..it.clone() }));
            }
            for x in tr.transitions.iter().filter(|x| (x.from.is_some() || x.to.is_some()) && copied(x.from) && copied(x.to)) {
                transitions.push((kind, ti, Transition { start: x.start - min, ..x.clone() }));
            }
        }
    }
    Ok((items, transitions, min))
}

/// Compute the validated cross-sequence landing plan for `clip_ids` dropped into `dst`.
///
/// `anchor_clip` is the clip grabbed by the pointer (its start aligns to `target_time` while all
/// other clips keep their exact relative time offsets). `anchor_track` is `(kind, dest_track_idx)`
/// under the pointer; that kind anchors so `anchor_clip` lands on `dest_track_idx` (preserving
/// relative track offsets), while the other kind uses `dst`'s targeted tracks (or distinct source
/// offsets starting at track 0 when none are targeted).
pub(crate) fn plan_cross_copy(
    src: &Sequence,
    dst: &Sequence,
    targeted: &[TrackId],
    clip_ids: &[ClipId],
    anchor_clip: Option<ClipId>,
    anchor_track: Option<(TrackKind, usize)>,
    target_time: Tick,
) -> Result<CrossDropPlan> {
    let (items, transitions, _min) = collect_source(src, clip_ids)?;
    let anchor_rel = anchor_clip.and_then(|ac| items.iter().find(|(_, _, it)| it.id == ac).map(|(_, _, it)| it.start)).unwrap_or(Tick::ZERO);
    let rate = dst.settings.frame_rate.sane();
    let base_time = rate.snap_nearest((target_time - anchor_rel).max(Tick::ZERO));

    let anchor_override = match anchor_track {
        Some((kind, dest_ti)) => {
            let min_src = items.iter().filter(|(k, _, _)| *k == kind).map(|(_, ti, _)| *ti).min();
            let anchor_src = anchor_clip.and_then(|ac| items.iter().find(|(k, _, it)| *k == kind && it.id == ac).map(|(_, ti, _)| *ti)).or(min_src);
            let mapped = match (min_src, anchor_src) {
                (Some(ms), Some(asrc)) => {
                    let offset = asrc.saturating_sub(ms);
                    let base = dest_ti.checked_sub(offset).ok_or_else(|| bad(CMD, "anchor track cannot fit copied tracks"))?;
                    Some(base)
                }
                _ => None,
            };
            match kind {
                TrackKind::Video => Some((mapped, None)),
                TrackKind::Audio => Some((None, mapped)),
            }
        }
        None => None,
    };

    let dests = plan_paste_tracks(dst, targeted, &items, anchor_override)?;
    Ok(CrossDropPlan { items, transitions, dests, base_time })
}

/// Pure preview helper used by the Timeline UI while hovering a cross-sequence drag over the
/// second timeline. Uses the exact same track & lock validation as `timeline.copyToSequence`.
pub fn preview_cross_copy(
    src: &Sequence,
    dst: &Sequence,
    targeted: &[TrackId],
    clip_ids: &[ClipId],
    anchor_clip: Option<ClipId>,
    anchor_track: Option<(TrackKind, usize)>,
    target_time: Tick,
) -> Result<Vec<CrossDropPreviewItem>> {
    let plan = plan_cross_copy(src, dst, targeted, clip_ids, anchor_clip, anchor_track, target_time)?;
    let mut out = Vec::with_capacity(plan.items.len());
    for ((kind, _, it), dest) in plan.items.into_iter().zip(plan.dests) {
        let Some(dest_track) = dest else { continue };
        out.push(CrossDropPreviewItem { clip: it.id, name: it.name, kind, dest_track, start: plan.base_time + it.start, duration: it.duration });
    }
    Ok(out)
}

/// Targeting tracks of a specific sequence `seq_id` (independent of `active_sequence`).
pub fn sequence_targeted(s: &Session, seq_id: ItemId) -> Vec<TrackId> {
    s.targeting_for(seq_id).targeted
}

/// Registered command `timeline.copyToSequence`: copy clips (and their internal transitions and
/// links) from `fromSequence` into `toSequence` at `time`, using overwrite (default) or insert
/// (`insert: true`). One undo step; source sequence is never modified.
pub(crate) fn copy_to_sequence(s: &mut Session, p: &Value) -> Result<Value> {
    let from_id = p.get("fromSequence").and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `fromSequence`"))?;
    let to_id = p.get("toSequence").and_then(Value::as_u64).map(ItemId).ok_or_else(|| bad(CMD, "need `toSequence`"))?;
    if from_id == to_id {
        return Err(bad(CMD, "`fromSequence` and `toSequence` must be different sequences"));
    }
    let clip_ids: Vec<ClipId> = p
        .get("clips")
        .and_then(Value::as_array)
        .ok_or_else(|| bad(CMD, "need `clips` array"))?
        .iter()
        .map(|v| v.as_u64().map(ClipId).ok_or_else(|| bad(CMD, "clip ids must be integers")))
        .collect::<Result<_>>()?;
    let anchor_clip = p.get("anchorClip").and_then(Value::as_u64).map(ClipId);
    let target_time = Tick(p.get("time").and_then(Value::as_i64).ok_or_else(|| bad(CMD, "need `time` in ticks"))?);
    let insert = p.get("insert").and_then(Value::as_bool).unwrap_or(false);

    let anchor_track = {
        let dst = s.project.sequence(to_id).ok_or_else(|| bad(CMD, "destination sequence does not exist"))?;
        match (p.get("targetKind").and_then(Value::as_str), p.get("targetTrack")) {
            (Some(k), Some(Value::String(s))) if s.eq_ignore_ascii_case("new") => {
                let kind = if k.eq_ignore_ascii_case("audio") { TrackKind::Audio } else { TrackKind::Video };
                Some((kind, dst.tracks(kind).len()))
            }
            (_, Some(Value::Number(n))) => {
                let raw = n.as_u64().ok_or_else(|| bad(CMD, "invalid `targetTrack`"))?;
                if let Some(i) = dst.video_tracks.iter().position(|t| t.id.0 == raw) {
                    Some((TrackKind::Video, i))
                } else if let Some(i) = dst.audio_tracks.iter().position(|t| t.id.0 == raw) {
                    Some((TrackKind::Audio, i))
                } else {
                    return Err(bad(CMD, "destination track does not exist"));
                }
            }
            (_, None) | (_, Some(Value::Null)) => None,
            _ => return Err(bad(CMD, "invalid `targetTrack`")),
        }
    };

    let targeted = sequence_targeted(s, to_id);
    let plan = {
        let src = s.project.sequence(from_id).ok_or_else(|| bad(CMD, "source sequence does not exist"))?;
        let dst = s.project.sequence(to_id).ok_or_else(|| bad(CMD, "destination sequence does not exist"))?;
        plan_cross_copy(src, dst, &targeted, &clip_ids, anchor_clip, anchor_track, target_time)?
    };

    let label = if insert { "Copy Insert to Sequence" } else { "Copy Clips to Sequence" };
    let placed_ids = s.edit_sequence_id(to_id, label, None, |q, ctx, st| {
        let max_v =
            plan.items.iter().zip(&plan.dests).filter(|((k, _, _), _)| *k == TrackKind::Video).filter_map(|(_, d)| *d).max().map(|d| d + 1).unwrap_or(0);
        let max_a =
            plan.items.iter().zip(&plan.dests).filter(|((k, _, _), _)| *k == TrackKind::Audio).filter_map(|(_, d)| *d).max().map(|d| d + 1).unwrap_or(0);
        ensure_tracks(q, TrackKind::Video, max_v, ctx);
        ensure_tracks(q, TrackKind::Audio, max_a, ctx);
        let mut placements = Vec::new();
        let mut links: HashMap<u64, u64> = HashMap::new();
        let mut groups: HashMap<u64, u64> = HashMap::new();
        let mut new_ids: HashMap<ClipId, ClipId> = HashMap::new();
        for ((kind, _, item), dest) in plan.items.into_iter().zip(plan.dests) {
            let Some(ti) = dest else { continue };
            let Some(t) = q.tracks(kind).get(ti) else { continue };
            let mut it = item.clone();
            it.id = ClipId(ctx.alloc());
            new_ids.insert(item.id, it.id);
            it.start += plan.base_time;
            if let Some(l) = it.link {
                it.link = Some(*links.entry(l).or_insert_with(|| ctx.alloc()));
            }
            if let Some(g) = it.group {
                it.group = Some(*groups.entry(g).or_insert_with(|| ctx.alloc()));
            }
            placements.push((t.id, it));
        }
        let end = placements.iter().map(|p| p.1.end()).max().unwrap_or(plan.base_time);
        let ids = if insert { edit::insert(q, placements, ctx)? } else { edit::overwrite(q, placements, ctx)? };
        for (_, _, x) in &plan.transitions {
            let from = x.from.and_then(|c| new_ids.get(&c).copied());
            let to = x.to.and_then(|c| new_ids.get(&c).copied());
            let tracks: Vec<TrackId> = [from, to].into_iter().flatten().filter_map(|c| q.find_item(c).map(|(t, _)| t)).collect();
            let Some(&track) = tracks.first() else { continue };
            if tracks.len() != [x.from, x.to].into_iter().flatten().count() || tracks.iter().any(|t| *t != track) {
                continue;
            }
            let Some(t) = q.track_mut(track) else { continue };
            t.transitions.push(Transition { id: TransitionId(ctx.alloc()), start: x.start + plan.base_time, from, to, ..x.clone() });
            t.sort();
        }
        if insert && st.ripple_sequence_markers {
            crate::sequence_tools::ripple_markers(&mut q.markers, plan.base_time, end - plan.base_time);
        }
        Ok(ids)
    })?;
    Ok(json!({
        "sequence": to_id.0,
        "clips": placed_ids.iter().map(|c| c.0).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineError;

    #[test]
    fn cross_sequence_copy_preserves_source_links_transitions_and_rejects_locks() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let src_id = s.state.active_sequence.unwrap();
        let rate = s.sequence_rate();
        let (v0, v1, a0, a1, cut_t) = {
            let q = s.project.sequence(src_id).unwrap();
            let c0 = &q.video_tracks[0].items[0];
            let c1 = &q.video_tracks[0].items[1];
            let l0 = q.audio_tracks[0].items.iter().find(|a| a.link == c0.link).unwrap().id;
            let l1 = q.audio_tracks[0].items.iter().find(|a| a.link == c1.link).unwrap().id;
            (c0.id, c1.id, l0, l1, c0.end().0)
        };
        s.execute("playhead.set", json!({"time": cut_t})).unwrap();
        s.execute("sequence.applyVideoTransition", json!({"clip": v0.0, "effect": "cross_dissolve", "edge": "out"})).unwrap();

        let dst_id = ItemId(s.execute("file.newSequence", json!({"name": "Dest", "video": 2, "audio": 2})).unwrap()["sequence"].as_u64().unwrap());
        let src_before = s.project.sequence(src_id).unwrap().clone();
        let dst_v2 = s.project.sequence(dst_id).unwrap().video_tracks[1].id;
        let target_t = rate.tick_of(60);

        // Preview and drop must agree.
        let prev = preview_cross_copy(
            s.project.sequence(src_id).unwrap(),
            s.project.sequence(dst_id).unwrap(),
            &sequence_targeted(&s, dst_id),
            &[v0, v1, a0, a1],
            Some(v0),
            Some((TrackKind::Video, 1)),
            target_t,
        )
        .unwrap();
        assert_eq!(prev.len(), 4);
        assert_eq!(prev[0].dest_track, 1);
        assert_eq!(prev[0].start, target_t);

        let dst_before = s.project.sequence(dst_id).unwrap().clone();
        s.execute(
            "timeline.copyToSequence",
            json!({
                "fromSequence": src_id.0,
                "toSequence": dst_id.0,
                "clips": [v0.0, v1.0, a0.0, a1.0],
                "anchorClip": v0.0,
                "targetTrack": dst_v2.0,
                "time": target_t.0,
                "insert": false,
            }),
        )
        .unwrap();
        assert_eq!(*s.project.sequence(src_id).unwrap(), src_before, "source sequence untouched");
        {
            let dst = s.project.sequence(dst_id).unwrap();
            assert_eq!(dst.video_tracks[1].items.len(), 2);
            assert_eq!(dst.video_tracks[1].items[0].start, target_t);
            let (p0, p1) = (dst.video_tracks[1].items[0].id, dst.video_tracks[1].items[1].id);
            assert!(dst.video_tracks[1].transitions.iter().any(|t| t.from == Some(p0) && t.to == Some(p1)), "internal transition copied");
            assert_eq!(dst.audio_tracks[0].items.len(), 2);
            assert_eq!(dst.video_tracks[1].items[0].link, dst.audio_tracks[0].items[0].link);
        }
        // One undo restores destination completely.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(*s.project.sequence(dst_id).unwrap(), dst_before);

        // Locked destination track causes zero mutation.
        s.execute("timeline.setTrack", json!({"track": dst_v2.0, "locked": true})).unwrap();
        let proj_locked = s.project.clone();
        let hist_locked = s.history.undo.len();
        let err = s
            .execute(
                "timeline.copyToSequence",
                json!({
                    "fromSequence": src_id.0,
                    "toSequence": dst_id.0,
                    "clips": [v0.0, a0.0],
                    "anchorClip": v0.0,
                    "targetTrack": dst_v2.0,
                    "time": target_t.0,
                }),
            )
            .unwrap_err();
        assert!(matches!(err, EngineError::Edit(edit::EditError::Locked)));
        assert_eq!(*s.project, *proj_locked);
        assert_eq!(s.history.undo.len(), hist_locked);
    }

    /// Simultaneous clips from distinct source audio tracks stay on distinct destination tracks
    /// even when the destination has only one untargeted audio track (creating A2 for both
    /// overwrite and insert instead of collapsing both onto A1).
    #[test]
    fn simultaneous_clips_stay_on_distinct_tracks_when_none_targeted() {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let src_id = s.state.active_sequence.unwrap();
        let rate = s.sequence_rate();
        let item = s.project.items.values().find(|i| i.has_audio() && i.as_media().is_some()).map(|i| i.id).unwrap();
        // Place simultaneous audio clips on A1 and A2 in src_id.
        let src_a1 = s.project.sequence(src_id).unwrap().audio_tracks[0].id;
        if s.project.sequence(src_id).unwrap().audio_tracks.len() < 2 {
            s.execute("sequence.addTracks", json!({"video": 0, "audio": 1})).unwrap();
        }
        let src_a2 = s.project.sequence(src_id).unwrap().audio_tracks[1].id;
        let t = rate.tick_of(120);
        let dur = rate.tick_of(24);
        let c1 = ClipId(
            s.execute("timeline.place", json!({"item": item.0, "track": src_a1.0, "time": t.0, "duration": dur.0, "video": false})).unwrap()["clips"][0]
                .as_u64()
                .unwrap(),
        );
        let c2 = ClipId(
            s.execute("timeline.place", json!({"item": item.0, "track": src_a2.0, "time": t.0, "duration": dur.0, "video": false})).unwrap()["clips"][0]
                .as_u64()
                .unwrap(),
        );

        let dst_id = ItemId(s.execute("file.newSequence", json!({"name": "OneAudio", "video": 1, "audio": 1})).unwrap()["sequence"].as_u64().unwrap());
        // Untarget all tracks in destination.
        s.state.targeting.insert(dst_id, crate::Targeting::default());

        for insert in [false, true] {
            s.execute(
                "timeline.copyToSequence",
                json!({
                    "fromSequence": src_id.0,
                    "toSequence": dst_id.0,
                    "clips": [c1.0, c2.0],
                    "time": 0,
                    "insert": insert,
                }),
            )
            .unwrap();
            let dst = s.project.sequence(dst_id).unwrap();
            assert_eq!(dst.audio_tracks.len(), 2, "created A2 for insert={insert}");
            assert_eq!(dst.audio_tracks[0].items.len(), 1, "A1 kept first clip for insert={insert}");
            assert_eq!(dst.audio_tracks[1].items.len(), 1, "A2 kept second clip for insert={insert}");
            s.execute("edit.undo", json!({})).unwrap();
        }
    }
}
