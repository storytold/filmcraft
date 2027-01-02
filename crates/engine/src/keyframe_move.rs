//! Atomic edits of keys across effect/mask parameters: movement, where the common timeline delta
//! keeps relative timing intact, including at the clip boundaries, and interpolation. Selection
//! itself is a UI concern.
use std::collections::{BTreeMap, HashSet};

use filmcraft_project::{ClipId, Keyframe, Param, Sequence, TrackItem};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Result, Session, commands::bad, keyframe_remap::RemapMove};

const COMMAND: &str = "effects.moveKeyframes";
const MAX_KEYS: usize = 4096;
/// Times a move is shortened to keep speed keys on the clip's media (each one takes off what was
/// too much, so one or two do).
const MAX_HOLD_BACKS: usize = 8;
/// Times moved keys are fitted to the clip they leave behind: a speed key that gives way by a tick
/// can move the clip's edge by one.
const MAX_SETTLES: usize = 4;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct Key {
    clip: u64,
    effect: usize,
    param: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mask: Option<usize>,
    time: Tick,
}

type Lane = (u64, usize, Option<usize>, String);
/// The moved keys of each parameter by their place in the request, in media order before the move.
type Lanes = BTreeMap<Lane, Vec<usize>>;

fn param_mut<'a>(sequence: &'a mut Sequence, lane: &Lane, command: &str) -> Result<&'a mut Param> {
    let (_, it) = sequence.find_item_mut(ClipId(lane.0)).ok_or_else(|| bad(command, "clip does not exist"))?;
    let effect = it.effects.get_mut(lane.1).ok_or_else(|| bad(command, "effect does not exist"))?;
    match lane.2 {
        Some(mask) => effect.masks.get_mut(mask).and_then(|m| m.param_mut(&lane.3)),
        None => effect.params.get_mut(&lane.3),
    }
    .ok_or_else(|| bad(command, "parameter does not exist"))
}

fn direction(it: &TrackItem) -> f64 {
    it.speed.abs() * if it.reverse { -1.0 } else { 1.0 }
}

/// Put the moved keys (`saved`, as they were) at `to`.
fn put_keys(sequence: &mut Sequence, lanes: &Lanes, saved: &[(Keyframe, f64)], to: &[Tick], copy: bool) -> Result<()> {
    for (lane, order) in lanes {
        let param = param_mut(sequence, lane, COMMAND)?;
        let moved: Vec<(Tick, Keyframe)> =
            order.iter().filter_map(|&i| Some((saved.get(i)?, *to.get(i)?))).map(|((k, _), time)| (k.time, Keyframe { time, ..k.clone() })).collect();
        let to: HashSet<_> = moved.iter().map(|(_, k)| k.time).collect();
        if copy {
            // When copying, keep originals intact and overwrite any colliding keyframes at destination.
            param.keyframes.retain(|k| !to.contains(&k.time));
        } else {
            let from: HashSet<_> = moved.iter().map(|(t, _)| *t).collect();
            // Remove all originals before inserting any destination: selected keys can move into
            // each other's old positions without overwriting a key still waiting to be moved.
            param.keyframes.retain(|k| !from.contains(&k.time) && !to.contains(&k.time));
        }
        param.keyframes.extend(moved.into_iter().map(|(_, k)| k));
        param.keyframes.sort_by_key(|k| k.time);
    }
    Ok(())
}

/// Keep the keys of one parameter apart, in order and inside `shown` (first and last media time):
/// keys a tick or so apart can round to one media time where the clip plays slower. False when they
/// don't fit.
fn separate(to: &mut [Tick], order: &[usize], shown: Option<(Tick, Tick)>) -> bool {
    let mut least = shown.map(|(first, _)| first);
    for &i in order {
        let Some(t) = to.get_mut(i) else { continue };
        *t = least.map_or(*t, |l| l.max(*t));
        least = Some(*t + Tick(1));
    }
    let Some((first, last)) = shown else { return true };
    let mut most = last;
    for &i in order.iter().rev() {
        let Some(t) = to.get_mut(i) else { continue };
        *t = most.min(*t);
        most = *t - Tick(1);
    }
    order.first().and_then(|&i| to.get(i)).is_none_or(|t| *t >= first)
}

/// The keys' final media times, from where the move puts them (`to`): apart from each other, and on
/// media the remapped clips (`remapped`) show once the edit has retimed them. None when they can't
/// all be, or only by leaving where the move puts them.
fn settle(s: &Session, lanes: &Lanes, saved: &[(Keyframe, f64)], remapped: &BTreeMap<u64, Vec<usize>>, to: &[Tick], copy: bool) -> Result<Option<Vec<Tick>>> {
    let mut at = to.to_vec();
    let mut shown: BTreeMap<u64, (Tick, Tick)> = BTreeMap::new();
    for _ in 0..MAX_SETTLES {
        for (lane, order) in lanes {
            if !separate(&mut at, order, shown.get(&lane.0).copied()) {
                return Ok(None);
            }
        }
        // keys only give way to each other and to rounding, never more ticks than there can be keys
        if at.iter().zip(to).any(|(a, t)| (*a - *t).0.unsigned_abs() > MAX_KEYS as u64) {
            return Ok(None);
        }
        if remapped.is_empty() {
            return Ok(Some(at));
        }
        // the clips as the edit leaves them
        let id = s.state.active_sequence.ok_or(crate::EngineError::NoSequence)?;
        let mut project = (*s.project).clone();
        put_keys(project.sequence_mut(id).ok_or(crate::EngineError::NoSequence)?, lanes, saved, &at, copy)?;
        crate::follow_time_remapping(Some(&*s.project), &mut project)?;
        let sequence = project.sequence(id).ok_or(crate::EngineError::NoSequence)?;
        for clip in remapped.keys() {
            let Some((_, it)) = sequence.find_item(ClipId(*clip)) else { continue };
            let (a, b) = (it.moving_source_time_at(it.start), it.moving_source_time_at(it.end() - Tick(1)));
            shown.insert(*clip, (a.min(b), a.max(b)));
        }
        let on_clip = |(clip, keys): (&u64, &Vec<usize>)| {
            shown.get(clip).is_none_or(|(first, last)| keys.iter().filter_map(|&i| at.get(i)).all(|t| t >= first && t <= last))
        };
        if remapped.iter().all(on_clip) {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

pub(crate) fn move_many(s: &mut Session, p: &Value) -> Result<Value> {
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(COMMAND, "need keyframes"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(COMMAND, "keyframe count must be between 1 and 4096"));
    }
    let requested = p.get("delta").and_then(Value::as_i64).ok_or_else(|| bad(COMMAND, "need an integer timeline delta"))?;
    let copy = p.get("copy").and_then(Value::as_bool).unwrap_or(false);
    let mut keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(COMMAND, "invalid keyframe reference"))?;
    let mut unique = HashSet::new();
    let mut saved = Vec::with_capacity(keys.len());
    let q = s.active_sequence().ok_or(crate::EngineError::NoSequence)?;
    let frame = q.settings.frame_rate.frame_duration();
    let (mut low, mut high) = (i64::MIN, i64::MAX);
    for key in &keys {
        if key.param.len() > 256 || !unique.insert(key.clone()) {
            return Err(bad(COMMAND, "duplicate or invalid keyframe reference"));
        }
        let (_, it) = q.find_item(ClipId(key.clip)).ok_or_else(|| bad(COMMAND, "clip does not exist"))?;
        let effect = it.effects.get(key.effect).ok_or_else(|| bad(COMMAND, "effect does not exist"))?;
        let param = match key.mask {
            Some(mask) => effect.masks.get(mask).and_then(|m| m.param(&key.param)),
            None => effect.params.get(&key.param),
        }
        .ok_or_else(|| bad(COMMAND, "parameter does not exist"))?;
        let k = param.keyframes.iter().find(|k| k.time == key.time).ok_or_else(|| bad(COMMAND, "keyframe does not exist"))?;
        let speed = direction(it);
        if !speed.is_finite() || speed == 0.0 || it.duration < frame {
            return Err(bad(COMMAND, "clip has no movable keyframe range"));
        }
        let a = it.moving_source_time_at(it.start);
        let b = it.moving_source_time_at(it.end() - frame);
        // a speed change moves a remapped clip's keyframes off the frames, so one can sit past the
        // start of the last frame
        let last = if it.is_remapped() { it.moving_source_time_at(it.end() - Tick(1)) } else { b };
        if key.time < a.min(last) || key.time > a.max(last) {
            return Err(bad(COMMAND, "keyframe is outside the visible clip range"));
        }
        // a remapped clip's keyframes move along its speed curve
        let (da, db) = if it.is_remapped() {
            let at = it.timeline_time_of(key.time);
            ((it.start - at).0.min(0) as f64, (it.end() - frame - at).0.max(0) as f64)
        } else {
            ((a - key.time).0 as f64 / speed, (b - key.time).0 as f64 / speed)
        };
        low = low.max(da.min(db).ceil() as i64);
        high = high.min(da.max(db).floor() as i64);
        saved.push((k.clone(), speed));
    }
    if low > high {
        return Err(bad(COMMAND, "keyframes have no common movement range"));
    }
    // the keys of each remapped clip, by their place in `keys`
    let mut remapped: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (i, key) in keys.iter().enumerate() {
        if q.find_item(ClipId(key.clip)).is_some_and(|(_, it)| it.is_remapped()) {
            remapped.entry(key.clip).or_default().push(i);
        }
    }
    let mut remaps = Vec::with_capacity(remapped.len());
    for (clip, at) in &remapped {
        let Some((track, it)) = q.find_item(ClipId(*clip)) else { continue };
        let next_start = q.track(track).and_then(|t| t.items.iter().map(|n| n.start).filter(|s| *s > it.start).min());
        let speed_effect = it.effects.iter().position(|e| e.effect == "time_remap");
        let moved = at
            .iter()
            .filter_map(|&i| {
                let (key, (k, _)) = (keys.get(i)?, saved.get(i)?);
                Some((i, k.clone(), Some(key.effect) == speed_effect && key.mask.is_none() && key.param == "speed"))
            })
            .collect();
        remaps.extend(RemapMove::new(it, next_start, frame, moved, copy));
    }
    let mut lanes = Lanes::new();
    for (i, key) in keys.iter().enumerate() {
        lanes.entry((key.clip, key.effect, key.mask, key.param.clone())).or_default().push(i);
    }
    for order in lanes.values_mut() {
        order.sort_by_key(|&i| saved.get(i).map(|(k, _)| k.time));
    }
    // a speed key stays on media the clip shows, which can hold the whole selection back further
    let mut delta = requested.clamp(low, high);
    let mut settled = None;
    // A speed key right on the clip's edge can't be fitted by moving it a tick at a time: the clip's
    // length snaps to whole frames when it is this close to them (`filmcraft_edit::remap`), and the
    // edge moves with the key. Stopping short of that is enough, so try it before half the move.
    let mut inside = Some(2 * (frame.0 / 100_000 + 1));
    for _ in 0..MAX_HOLD_BACKS {
        if delta == 0 {
            break;
        }
        let less = match remaps.iter_mut().find_map(|r| r.place(delta).err()) {
            Some(less) => less,
            None => {
                let mut to: Vec<Tick> = saved.iter().map(|(k, speed)| k.time + Tick((delta as f64 * speed).round() as i64)).collect();
                for (i, time) in remaps.iter().flat_map(RemapMove::placed) {
                    if let Some(t) = to.get_mut(i) {
                        *t = time;
                    }
                }
                settled = settle(s, &lanes, &saved, &remapped, &to, copy)?;
                if settled.is_some() {
                    break;
                }
                inside.take().map_or(delta / 2, |ticks| delta - delta.signum() * ticks)
            }
        };
        // towards no move at all, never past it
        delta = if delta > 0 { less.clamp(0, delta - 1) } else { less.clamp(delta + 1, 0) };
    }
    let Some(to) = settled else {
        return Ok(json!({"delta":0,"keyframes":keys}));
    };
    for (key, time) in keys.iter_mut().zip(&to) {
        key.time = *time;
    }
    let action = if copy { "Copy Keyframes" } else { "Move Keyframes" };
    s.edit_sequence(action, |sequence, _, _| put_keys(sequence, &lanes, &saved, &to, copy))?;
    Ok(json!({"delta":delta,"keyframes":keys}))
}

/// `effects.setInterpolation` given a `keyframes` list: every listed key changes in one undo step,
/// so a menu applies to the whole selection (#1916).
pub(crate) fn interpolate_many(s: &mut Session, p: &Value) -> Result<Value> {
    const SET: &str = "effects.setInterpolation";
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(SET, "need keyframes"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(SET, "keyframe count must be between 1 and 4096"));
    }
    let keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(SET, "invalid keyframe reference"))?;
    let kind = crate::commands::interpolation_p(p);
    s.edit_sequence("Keyframe Interpolation", |sequence, _, _| {
        for key in &keys {
            let lane = (key.clip, key.effect, key.mask, key.param.clone());
            let param = param_mut(sequence, &lane, SET)?;
            let k = param.keyframes.iter_mut().find(|k| k.time == key.time).ok_or_else(|| bad(SET, "keyframe does not exist"))?;
            k.interp = kind;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Deletes selected keys across lanes in one edit.
pub(crate) fn delete_many(s: &mut Session, p: &Value) -> Result<Value> {
    const DELETE: &str = "effects.deleteKeyframes";
    let raw = p.get("keyframes").and_then(Value::as_array).ok_or_else(|| bad(DELETE, "need keyframes"))?;
    if raw.is_empty() || raw.len() > MAX_KEYS {
        return Err(bad(DELETE, "keyframe count must be between 1 and 4096"));
    }
    let keys: Vec<Key> = serde_json::from_value(Value::Array(raw.clone())).map_err(|_| bad(DELETE, "invalid keyframe reference"))?;
    let mut unique = HashSet::new();
    if keys.iter().any(|key| key.param.len() > 256 || !unique.insert(key.clone())) {
        return Err(bad(DELETE, "duplicate or invalid keyframe reference"));
    }
    s.edit_sequence("Delete Keyframes", |sequence, _, _| {
        for key in &keys {
            let lane = (key.clip, key.effect, key.mask, key.param.clone());
            let param = param_mut(sequence, &lane, DELETE)?;
            if !param.remove_keyframe_at(key.time) {
                return Err(bad(DELETE, "keyframe does not exist"));
            }
        }
        Ok(())
    })?;
    Ok(json!({"removed": keys.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::Interpolation;
    use std::sync::Arc;

    fn fixture() -> (Session, Vec<Value>) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
        let mut keys = Vec::new();
        for (param, seconds) in [("scale", 0.5), ("scale", 1.0), ("rotation", 1.5)] {
            s.execute("playhead.set", json!({"seconds":seconds})).unwrap();
            s.execute("effects.addKeyframe", json!({"clip":clip.0,"effect":"motion","param":param})).unwrap();
            let it = s.active_sequence().unwrap().find_item(clip).unwrap().1;
            let effect = it.effects.iter().position(|e| e.effect == "motion").unwrap();
            keys.push(json!({"clip":clip.0,"effect":effect,"param":param,"time":it.source_time_at(s.playhead()).0}));
        }
        (s, keys)
    }

    fn values(s: &Session, key: &Value) -> Vec<Keyframe> {
        let it = s.active_sequence().unwrap().find_item(ClipId(key["clip"].as_u64().unwrap())).unwrap().1;
        it.effects[key["effect"].as_u64().unwrap() as usize].params[key["param"].as_str().unwrap()].keyframes.clone()
    }

    #[test]
    fn deleting_keys_across_lanes_is_atomic_and_undoable() {
        const DELETE: &str = "effects.deleteKeyframes";
        let (mut session, keys) = fixture();
        let original = session.project.clone();
        let undo = session.history.undo.len();
        let mut missing = keys[2].clone();
        missing["param"] = json!("missing");
        for request in [json!([keys[0], missing]), json!([keys[0], keys[0]]), json!([])] {
            assert!(session.execute(DELETE, json!({"keyframes": request})).is_err());
            assert!(Arc::ptr_eq(&session.project, &original));
            assert_eq!(session.history.undo.len(), undo);
        }
        session.execute(DELETE, json!({"keyframes": [keys[0], keys[2]]})).unwrap();
        assert_eq!(values(&session, &keys[0]).len(), 1);
        assert!(values(&session, &keys[2]).is_empty());
        assert_eq!(session.history.undo.len(), undo + 1);
        session.undo();
        assert_eq!(serde_json::to_value(&session.project).unwrap(), serde_json::to_value(original).unwrap());
    }

    #[test]
    fn movement_across_lanes_is_atomic_and_one_undo_step() {
        let (mut s, keys) = fixture();
        let project = s.project.clone();
        let before = values(&s, &keys[0]);
        let undo = s.history.undo.len();
        // Scale's first key moves into the second one's old position. Both must survive.
        let delta = before[1].time - before[0].time;
        let result = s.execute(COMMAND, json!({"keyframes":keys,"delta":delta.0})).unwrap();
        let after = values(&s, &keys[0]);
        assert_eq!(after.len(), 2);
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(new.time, old.time + delta);
            assert_eq!(serde_json::to_value(&new.value).unwrap(), serde_json::to_value(&old.value).unwrap());
            assert_eq!(new.interp, old.interp);
            assert_eq!(new.in_influence, old.in_influence);
            assert_eq!(new.out_influence, old.out_influence);
        }
        assert_eq!(result["keyframes"][2]["time"].as_i64().unwrap(), keys[2]["time"].as_i64().unwrap() + delta.0);
        assert_eq!(s.history.undo.len(), undo + 1);
        let moved = serde_json::to_value(&s.project).unwrap();
        s.undo();
        assert_eq!(serde_json::to_value(&s.project).unwrap(), serde_json::to_value(project).unwrap());
        s.redo();
        assert_eq!(serde_json::to_value(&s.project).unwrap(), moved);
    }

    #[test]
    fn bounds_clamp_the_group_without_changing_its_spacing() {
        let (mut s, keys) = fixture();
        let undo = s.history.undo.len();
        let result = s.execute(COMMAND, json!({"keyframes":keys,"delta":i64::MAX})).unwrap();
        let delta = result["delta"].as_i64().unwrap();
        assert!(delta > 0 && delta < i64::MAX);
        for (old, new) in keys.iter().zip(result["keyframes"].as_array().unwrap()) {
            assert_eq!(new["time"].as_i64().unwrap() - old["time"].as_i64().unwrap(), delta);
        }
        assert_eq!(s.history.undo.len(), undo + 1);
        s.execute(COMMAND, json!({"keyframes":result["keyframes"],"delta":i64::MAX})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1, "a boundary no-op creates no edit");
    }

    #[test]
    fn invalid_references_and_hostile_requests_cannot_make_partial_edits() {
        let (mut s, keys) = fixture();
        let before = s.project.clone();
        let undo = s.history.undo.len();
        let mut invalid = keys[1].clone();
        invalid["param"] = json!("missing");
        for request in [
            json!({"keyframes":[keys[0],invalid],"delta":100}),
            json!({"keyframes":[keys[0],keys[0]],"delta":100}),
            json!({"keyframes":[],"delta":100}),
            json!({"keyframes":vec![keys[0].clone();MAX_KEYS+1],"delta":100}),
            json!({"keyframes":[{"clip":keys[0]["clip"],"effect":u64::MAX,"param":"scale","time":0}],"delta":i64::MIN}),
            json!({"keyframes":keys,"delta":"fast"}),
        ] {
            assert!(s.execute(COMMAND, request).is_err());
            assert!(Arc::ptr_eq(&before, &s.project));
            assert_eq!(s.history.undo.len(), undo);
        }
    }

    #[test]
    fn interpolation_of_listed_keys_across_lanes_is_one_undo_step() {
        const SET: &str = "effects.setInterpolation";
        let (mut s, keys) = fixture();
        let project = s.project.clone();
        let undo = s.history.undo.len();
        s.execute(SET, json!({"keyframes":[keys[0],keys[2]],"interpolation":"hold"})).unwrap();
        let interps = |s: &Session, key: &Value| values(s, key).iter().map(|k| k.interp).collect::<Vec<_>>();
        assert_eq!(interps(&s, &keys[0]), [Interpolation::Hold, Interpolation::Linear], "the unlisted Scale key stays linear");
        assert_eq!(interps(&s, &keys[2]), [Interpolation::Hold]);
        assert_eq!(s.history.undo.len(), undo + 1);
        s.undo();
        assert_eq!(serde_json::to_value(&s.project).unwrap(), serde_json::to_value(&project).unwrap());

        let before = s.project.clone();
        let mut invalid = keys[1].clone();
        invalid["time"] = json!(invalid["time"].as_i64().unwrap() + 1);
        for request in [
            json!({"keyframes":[keys[0],invalid],"interpolation":"hold"}),
            json!({"keyframes":[],"interpolation":"hold"}),
            json!({"keyframes":vec![keys[0].clone();MAX_KEYS+1],"interpolation":"hold"}),
            json!({"keyframes":[{"clip":keys[0]["clip"],"effect":u64::MAX,"param":"scale","time":0}],"interpolation":"hold"}),
            json!({"keyframes":[{"clip":keys[0]["clip"],"effect":0,"param":"scale","mask":3,"time":0}],"interpolation":"hold"}),
            json!({"keyframes":"all","interpolation":"hold"}),
        ] {
            assert!(s.execute(SET, request).is_err());
            assert!(Arc::ptr_eq(&before, &s.project));
        }
    }

    #[test]
    fn media_times_follow_clip_speed_and_reverse() {
        for reverse in [false, true] {
            let (mut s, keys) = fixture();
            let clip = ClipId(keys[0]["clip"].as_u64().unwrap());
            s.edit_sequence("test speed", |q, _, _| {
                let it = q.find_item_mut(clip).unwrap().1;
                it.speed = 2.0;
                it.reverse = reverse;
                Ok(())
            })
            .unwrap();
            let delta = Tick::from_seconds_f64(0.1);
            let result = s.execute(COMMAND, json!({"keyframes":keys,"delta":delta.0})).unwrap();
            for (old, new) in keys.iter().zip(result["keyframes"].as_array().unwrap()) {
                let diff = new["time"].as_i64().unwrap() - old["time"].as_i64().unwrap();
                assert_eq!(diff, delta.0 * 2 * if reverse { -1 } else { 1 });
            }
        }
    }

    #[test]
    fn copy_keyframes_preserves_originals_and_creates_duplicates() {
        let (mut s, keys) = fixture();
        let clip = ClipId(keys[0]["clip"].as_u64().unwrap());
        let before_it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        let scale_before = before_it.effect("motion").unwrap().param("scale").unwrap().keyframes.clone();
        assert_eq!(scale_before.len(), 2);

        let delta = Tick::from_seconds_f64(0.2);
        let result = s.execute(COMMAND, json!({"keyframes": keys[..2], "delta": delta.0, "copy": true})).unwrap();
        assert_eq!(result["delta"], delta.0);

        let after_it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        let scale_after = after_it.effect("motion").unwrap().param("scale").unwrap().keyframes.clone();
        assert_eq!(scale_after.len(), 4, "both originals and copied keyframes are present");

        for orig in &scale_before {
            assert!(scale_after.iter().any(|k| k.time == orig.time && k.value == orig.value));
        }
        for orig in &scale_before {
            assert!(scale_after.iter().any(|k| k.time == orig.time + delta && k.value == orig.value));
        }

        s.execute("edit.undo", json!({})).unwrap();
        let undone_it = s.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
        let scale_undone = undone_it.effect("motion").unwrap().param("scale").unwrap().keyframes.clone();
        assert_eq!(scale_undone, scale_before);
    }
}
