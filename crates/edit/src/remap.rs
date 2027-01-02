//! Time Remapping after an edit.
//!
//! A clip's Time Remapping Speed is its speed, as in Premiere:
//! - **Static**, it is the clip's constant speed. Setting it changes the clip's speed, and every
//!   other speed change (Speed/Duration, Rate Stretch, an import) shows up in it.
//! - **Keyframed**, it sets the speed of each part of the media ([`filmcraft_project::TimeMap`]),
//!   and the clip's `speed` holds the average speed, for the code (and the interchange formats)
//!   that only know a constant one.
//!
//! Either way a new speed keeps the media the clip showed and changes its length, as Speed/Duration
//! does without ripple: a slower clip grows up to the next clip on its track and is cut there. A drag
//! is one change of speed: each of its steps starts from the clip as the drag found it
//! ([`from_drag_start`]), so what a slow step cuts off comes back when the drag speeds up again.
//!
//! **Sound.** By default only the picture is remapped, as in Premiere, and the sound keeps its own
//! speed. With Remap Audio turned on, the clip's linked sound from the same source follows: a
//! keyframed curve is copied onto it, a static speed becomes its speed, and it is retimed the same
//! way. It plays varispeed, its pitch rising and falling with the speed. The sound stays in sync
//! with its picture as it was: one that plays some media ahead of or behind the picture (a split
//! edit, where the two have different In points, or a sound slipped to fix a delay) keeps that
//! offset, its In moving so it does, and gets the curve moved by the offset ([`time_remap::shifted`]),
//! so both change speed at the same moment. An edit that would need media from past the ends of
//! the sound's source to keep it in sync is refused. Turned off
//! again, a sound that followed ([`TrackItem::follows_remap`]) goes back to normal speed. The sound's copy of the curve is not
//! edited on its own: it follows the picture. A curve that isn't the picture's is the sound's own
//! (it was unlinked, changed and linked again), and stays.
//!
//! **Locked tracks.** Time Remapping is a clip's timing, so an edit that would change it on a locked
//! track is refused, as a whole.
//!
//! [`follow_time_remapping`] applies these rules after an edit, whichever command made it (the
//! parameter itself, its keyframes and their interpolation, Paste/Remove Attributes, presets), and
//! when a project opens. Speed keyframes saved before Time Remapping played are kept but switched
//! off there, so an older project opens as it played.

use std::collections::HashMap;

use filmcraft_project::{ClipId, EffectInstance, ItemId, Param, ParamValue, Sequence, Track, TrackItem, time_remap};
use filmcraft_time::Tick;

use crate::EditError;

/// Bring every clip's Time Remapping and timing in step after an edit. `before` is the sequence as
/// it was before the edit (None for a new or just-opened one: its clips' static speeds are only
/// brought in line with their speeds). `frame` is the sequence's frame duration: the shortest a
/// clip may become, and the grid a new length snaps to when it is only rounding away from it.
/// `media` gives a source's first media time and its length (None: unlimited), the media a sound
/// kept in sync may use. Fails with [`EditError::Locked`] when the edit changed how a clip on a
/// locked track plays, and with [`EditError::Other`] when a linked sound can't stay in sync.
pub fn follow_time_remapping(
    before: Option<&Sequence>,
    seq: &mut Sequence,
    frame: Tick,
    media: &dyn Fn(ItemId) -> (Tick, Option<Tick>),
) -> Result<(), EditError> {
    // the clips as they were, by id: this runs after every edit, on every clip
    let before: HashMap<ClipId, &TrackItem> =
        before.into_iter().flat_map(|b| b.video_tracks.iter().chain(&b.audio_tracks)).flat_map(|t| &t.items).map(|i| (i.id, i)).collect();
    // pictures whose Time Remapping the edit changed, for their linked sound: (link, source, the
    // picture, the picture its sound followed before the edit if Remap Audio was on, the picture
    // before the edit). Only the
    // edit's own change counts: the static speed showing a new clip speed (Speed/Duration of the
    // picture alone) leaves the sound be.
    let mut changed: Vec<(u64, ItemId, TrackItem, Option<&TrackItem>, Option<&TrackItem>)> = Vec::new();
    for tr in seq.video_tracks.iter_mut() {
        follow_track(&before, tr, frame, |it, old, edited| {
            if let (Some(link), true) = (it.link, edited) {
                changed.push((link, it.item, it.clone(), old.filter(|o| o.remaps_audio()), old));
            }
        })?;
    }
    for tr in seq.audio_tracks.iter_mut() {
        follow_track(&before, tr, frame, |_, _, _| {})?;
        if tr.locked {
            continue;
        }
        let mut moved: Vec<ClipId> = Vec::new();
        for i in 0..tr.items.len() {
            let next_start = tr.items.get(i + 1).map_or(Tick::MAX, |n| n.start);
            let Some(it) = tr.items.get_mut(i) else { continue };
            let old = before.get(&it.id).copied();
            let Some((_, _, picture, followed, picture_before)) = changed.iter().find(|(link, item, ..)| it.link == Some(*link) && it.item == *item) else {
                // a speed the edit gave the sound alone is its own from here on; one it gave the
                // picture as well (Speed/Duration) is still the picture's
                let with_picture =
                    || it.link.is_some() && seq.video_tracks.iter().flat_map(|t| &t.items).any(|p| p.link == it.link && p.item == it.item && same_speed(it, p));
                if it.follows_remap && old.is_some_and(|o| !same_speed(o, it)) && !with_picture() {
                    it.follows_remap = false;
                }
                continue;
            };
            if sync_sound(it, old, (picture, *picture_before), *followed, next_start, frame, media)? {
                moved.push(it.id);
            }
        }
        transitions_follow(tr, moved, frame);
    }
    Ok(())
}

/// The next step of a drag that changes a speed: put the clips whose Time Remapping the step changed,
/// their linked sound and the transitions beside them back as they were at the `start` of the drag,
/// keeping the step's new speed. `now` is the sequence before this step and `seq` after it. Returns
/// the sequence for [`follow_time_remapping`] to follow the step from, or None (and `seq` as it was)
/// when the step changed no speed, or more than speeds changed since the start: it then follows from
/// `now`.
pub fn from_drag_start(start: &Sequence, now: &Sequence, seq: &mut Sequence) -> Option<Sequence> {
    let timing = |i: &TrackItem| (i.start, i.duration, i.source_in, i.reverse, i.frame_hold);
    // each clip the step retimes, and whether its new speed is the step's own (a sound's is its picture's)
    let mut clips: HashMap<ClipId, bool> = HashMap::new();
    let mut links: Vec<(u64, ItemId)> = Vec::new();
    for (tracks, sound) in [(&seq.video_tracks, false), (&seq.audio_tracks, true)] {
        for tr in tracks {
            let known = clips.len();
            for it in &tr.items {
                let (Some((_, was)), Some((_, first))) = (now.find_item(it.id), start.find_item(it.id)) else { continue };
                let edited = was.effect("time_remap") != it.effect("time_remap");
                if !edited && !(sound && it.link.is_some_and(|l| links.contains(&(l, it.item)))) {
                    continue;
                }
                // a step that moves or trims the clip sets its timing itself
                let kept = timing(was) == timing(it) && (first.start, first.reverse, first.frame_hold) == (it.start, it.reverse, it.frame_hold);
                if !kept || first.item != it.item || (edited && first.effect("time_remap").is_none()) {
                    return None;
                }
                clips.insert(it.id, edited);
                links.extend(it.link.filter(|_| !sound).map(|l| (l, it.item)));
            }
            // the clips beside them, which bound their length, are where they were
            let places = |t: &Track| t.items.iter().map(|i| (i.id, i.start)).collect::<Vec<_>>();
            let same = |s: &Sequence| s.track(tr.id).is_some_and(|t| places(t) == places(tr));
            if clips.len() > known && !(same(start) && same(now)) {
                return None;
            }
        }
    }
    if clips.is_empty() {
        return None;
    }
    let mut before = now.clone();
    for tr in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).filter(|t| t.items.iter().any(|i| clips.contains_key(&i.id))) {
        let (Some(first), Some(was)) = (start.track(tr.id), before.track_mut(tr.id)) else { continue };
        if tr.transitions == was.transitions {
            tr.transitions.clone_from(&first.transitions);
        }
        was.transitions.clone_from(&first.transitions);
        for ((it, was), first) in tr.items.iter_mut().zip(&mut was.items).zip(&first.items) {
            let Some(edited) = clips.get(&it.id) else { continue };
            put_back(was, first, true);
            put_back(it, first, !edited);
        }
    }
    Some(before)
}

/// Give `it` the timing of `first`, and its Time Remapping when `speed` is set.
fn put_back(it: &mut TrackItem, first: &TrackItem, speed: bool) {
    (it.duration, it.source_in, it.speed, it.follows_remap) = (first.duration, first.source_in, first.speed, first.follows_remap);
    if !speed {
        return;
    }
    match (it.effect_mut("time_remap"), first.effect("time_remap")) {
        (Some(e), Some(f)) => e.clone_from(f),
        (None, Some(f)) => it.effects.push(f.clone()),
        (_, None) => it.effects.retain(|e| e.effect != "time_remap"),
    }
}

/// [`follow`] every clip of a track; `seen` gets each clip (after), the clip before the edit and
/// whether the edit changed its Time Remapping.
fn follow_track<'a>(
    before: &HashMap<ClipId, &'a TrackItem>,
    tr: &mut Track,
    frame: Tick,
    mut seen: impl FnMut(&TrackItem, Option<&'a TrackItem>, bool),
) -> Result<(), EditError> {
    let mut moved: Vec<ClipId> = Vec::new();
    for i in 0..tr.items.len() {
        let next_start = tr.items.get(i + 1).map_or(Tick::MAX, |n| n.start);
        let Some(it) = tr.items.get_mut(i) else { continue };
        let old = before.get(&it.id).copied();
        let edited = old.is_some_and(|o| o.effect("time_remap").is_some() && o.effect("time_remap") != it.effect("time_remap"));
        let timing = (it.speed, it.duration);
        if follow(it, old, next_start, frame) {
            moved.push(it.id);
        }
        if tr.locked
            && let Some(old) = old
            && old.effect("time_remap") != it.effect("time_remap")
            && (timing != (it.speed, it.duration) || old.time_map() != it.time_map())
        {
            return Err(EditError::Locked);
        }
        seen(it, old, edited);
    }
    transitions_follow(tr, moved, frame);
    Ok(())
}

/// Fit the transitions of the clips whose length changed, as Speed/Duration without ripple does.
fn transitions_follow(tr: &mut Track, moved: Vec<ClipId>, frame: Tick) {
    for id in moved {
        crate::fades_follow_edges(tr, id);
        crate::transitions_stay_within_clips(tr, id, frame);
    }
}

/// Whether two clips play at the same speed: the same curve, or the same constant speed (a curve's
/// average also changes when the clip is trimmed).
fn same_speed(a: &TrackItem, b: &TrackItem) -> bool {
    match (a.is_remapped(), b.is_remapped()) {
        (true, true) => match (a.effect("time_remap"), b.effect("time_remap")) {
            (Some(x), Some(y)) => time_remap::same_curve(x, y),
            _ => false,
        },
        (false, false) => (a.speed.abs() - b.speed.abs()).abs() < 1e-9,
        _ => false,
    }
}

/// A linked sound follows its picture's new Time Remapping (see the module docs). `pictures` is the
/// picture and the picture before the edit; `followed` is that one if Remap Audio was on then.
/// True when the sound's length changed.
fn sync_sound(
    it: &mut TrackItem,
    old: Option<&TrackItem>,
    pictures: (&TrackItem, Option<&TrackItem>),
    followed: Option<&TrackItem>,
    next_start: Tick,
    frame: Tick,
    media: &dyn Fn(ItemId) -> (Tick, Option<Tick>),
) -> Result<bool, EditError> {
    let (picture, picture_before) = pictures;
    // the media the sound plays ahead of its picture, kept
    let offset = match (old, picture_before) {
        (Some(o), Some(p)) if picture.remaps_audio() => sync_offset(it, o, picture, p),
        _ => None,
    };
    let curve = picture.effect("time_remap").filter(|_| picture.is_remapped());
    match curve {
        Some(e) if picture.remaps_audio() => {
            let e = time_remap::shifted(e, offset.unwrap_or(Tick::ZERO));
            match it.effect_mut("time_remap") {
                Some(own) => *own = e,
                None => it.effects.push(e),
            }
        }
        _ => {
            // Remap Audio turned off: a sound that followed plays at normal speed again. One that
            // didn't (its track was locked), or got another curve or speed since, keeps its own.
            let did_follow = it.follows_remap && followed.is_some_and(|p| same_speed(it, p));
            let speed = if picture.remaps_audio() {
                picture.speed.abs()
            } else if did_follow {
                1.0
            } else {
                it.follows_remap &= picture.remaps_audio();
                return Ok(false);
            };
            it.effects.retain(|e| e.effect != "time_remap");
            it.speed = speed;
        }
    }
    it.follows_remap = picture.remaps_audio();
    let moved = match (offset, old) {
        (Some(offset), Some(old)) => keep_in_sync(it, old, picture, offset, next_start, frame, media)?,
        _ => retime(it, old, next_start, frame),
    };
    if it.is_remapped() && it.duration > Tick::ZERO {
        let avg = (it.source_out() - it.source_in).0 as f64 / it.duration.0 as f64;
        if avg.is_finite() && avg > 0.0 {
            it.speed = avg;
        }
    }
    Ok(moved)
}

/// The media sound `old` played ahead of picture `picture_before` before the edit (behind when
/// negative), where the two first played together; one offset all along while the sound followed.
/// None when the sound isn't kept in sync but retimed on its own: a frame hold, a sound reversed
/// unlike its picture, or a sound the edit itself moved or trimmed (that timing is the edit's).
fn sync_offset(it: &TrackItem, old: &TrackItem, picture: &TrackItem, picture_before: &TrackItem) -> Option<Tick> {
    let held = [it, old, picture, picture_before].iter().any(|c| c.frame_hold.is_some());
    let moved = old.start != it.start || old.source_in != it.source_in || old.duration != it.duration || old.reverse != it.reverse;
    if held || moved || it.reverse != picture.reverse || old.reverse != picture_before.reverse {
        return None;
    }
    let t = old.start.max(picture_before.start);
    Some(old.moving_source_time_at(t) - picture_before.moving_source_time_at(t))
}

/// Retime sound `it` (with its new speed or curve) so it plays `offset` of media ahead of
/// `picture` all along, as `old` did: its start stays, the media at its start moves, and the media
/// at its end stays. True when its length changed.
fn keep_in_sync(
    it: &mut TrackItem,
    old: &TrackItem,
    picture: &TrackItem,
    offset: Tick,
    next_start: Tick,
    frame: Tick,
    media: &dyn Fn(ItemId) -> (Tick, Option<Tick>),
) -> Result<bool, EditError> {
    // the media the sound shows first: the picture's there (past its ends at its speeds there)
    let first = picture.moving_source_time_at(it.start) + offset;
    // a reversed clip shows its out point first and ends on its In
    let (from, to) = if it.reverse { (old.source_in, first + Tick(1)) } else { (first, old.source_out()) };
    let (media_start, media_len) = media(it.item);
    let past_start = from < media_start.min(old.source_in);
    let past_end = media_len.is_some_and(|l| to > (media_start + l).max(old.source_out()));
    if past_start || past_end || to <= from {
        return Err(EditError::Other(
            "Remap Audio can't keep the linked sound in sync: it would need media past the ends of its source. Trim the sound, or turn Remap Audio off.".into(),
        ));
    }
    if from == it.source_in && (it.source_out() - to).0.abs() <= 1 {
        return Ok(false);
    }
    it.source_in = from;
    let len = fit(it, from, to, next_start, frame);
    let moved = len != it.duration;
    it.duration = len;
    Ok(moved)
}

/// One clip; true when its length changed.
fn follow(it: &mut TrackItem, old: Option<&TrackItem>, next_start: Tick, frame: Tick) -> bool {
    adopt_saved_before_playback(it, old);
    let Some(e) = it.effect("time_remap") else { return false };
    if !e.enabled {
        // off, the clip plays at its own (average) speed, which shows the media it did
        return false;
    }
    let changed = matches!(old.and_then(|o| o.effect("time_remap")), Some(o) if o != e);
    let Some(speed) = e.param("speed") else { return false };
    if speed.is_animated() {
        let moved = changed && retime(it, old, next_start, frame);
        if it.duration > Tick::ZERO {
            let avg = (it.source_out() - it.source_in).0 as f64 / it.duration.0 as f64;
            if avg.is_finite() && avg > 0.0 {
                it.speed = avg;
            }
        }
        return moved;
    }
    let value = speed.value.as_f64();
    let was_remapped = old.is_some_and(TrackItem::is_remapped);
    if changed && let Some(v) = value {
        let rate = time_remap::rate_of_percent(v);
        if was_remapped || (rate - it.speed.abs()).abs() > 1e-12 {
            it.speed = rate;
            let moved = retime(it, old, next_start, frame);
            mirror(it);
            return moved;
        }
    }
    mirror(it);
    false
}

/// Time Remapping saved before it played (#510) has no Remap Audio parameter, which came with
/// playback. Its speed keyframes never changed the clip, so they are kept but switched off (the
/// effect's fx off): the clip plays as it did, and turning the effect on applies them, to the
/// picture only like a new ramp. Keyframes an edit adds now to such a clip (`old`, without any) are
/// a new ramp, and play. Either way the parameter is then stored, which marks the keyframes as
/// dealt with. A clip without keyframes is left as it was saved: opening an older project must not
/// change clips nobody touched (a project folder would publish them), and a missing Remap Audio
/// reads as off.
fn adopt_saved_before_playback(it: &mut TrackItem, old: Option<&TrackItem>) {
    let animated = |e: &EffectInstance| e.param("speed").is_some_and(Param::is_animated);
    let Some(e) = it.effect_mut("time_remap").filter(|e| !e.params.contains_key("audio") && animated(e)) else { return };
    let new_ramp = old.and_then(|o| o.effect("time_remap")).is_some_and(|o| !animated(o));
    if !new_ramp {
        e.enabled = false;
    }
    e.params.insert("audio".into(), Param::new(ParamValue::Bool(false)));
}

/// The static Time Remapping speed shows the clip's speed.
fn mirror(it: &mut TrackItem) {
    let v = it.speed.abs() * 100.0;
    if let Some(p) = it.effect_mut("time_remap").and_then(|e| e.param_mut("speed"))
        && !p.is_animated()
        && p.value.as_f64() != Some(v)
    {
        *p = Param::new(ParamValue::Float(v));
    }
}

/// Keep the media `old` showed at the clip's new speed: its length changes (up to the next clip on
/// the track). True when it did.
fn retime(it: &mut TrackItem, old: Option<&TrackItem>, next_start: Tick, frame: Tick) -> bool {
    let Some(old) = old else { return false };
    // the edit moved the clip or its media itself: that timing is the edit's own
    if it.frame_hold.is_some() || old.source_in != it.source_in || old.start != it.start || old.duration != it.duration || old.reverse != it.reverse {
        return false;
    }
    let want_out = old.source_out();
    // the clip still ends on the same media (a curve that changed elsewhere, or rounding)
    if (it.source_out() - want_out).0.abs() <= 1 {
        return false;
    }
    let new_dur = fit(it, it.source_in, want_out, next_start, frame);
    if new_dur == it.duration {
        return false;
    }
    it.duration = new_dur;
    true
}

/// The length `it` (at its new speed or curve) takes to play its media from `from` to `to`, up to
/// the next clip on its track and at least a frame.
fn fit(it: &TrackItem, from: Tick, to: Tick, next_start: Tick, frame: Tick) -> Tick {
    let room = Tick(next_start.0.saturating_sub(it.start.0));
    let mut len = it.timeline_span(from, to).round();
    // a curve's timing is exact to a few ticks: a length that close to whole frames is whole frames
    // (a ramp taken off again gives the clip its old length back, not one a tick short of it)
    let f = frame.0.max(1) as f64;
    let frames = (len / f).round() * f;
    if (len - frames).abs() <= f / 100_000.0 {
        len = frames;
    }
    Tick(if len.is_finite() { len as i64 } else { i64::MAX }).max(frame).min(room)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EditCtx, razor, through, trim};
    use filmcraft_project::{Interpolation, ItemId, Label, SequenceSettings};

    const S: i64 = filmcraft_time::TICKS_PER_SECOND;

    fn item(id: u64, start: i64, dur: i64, src: i64) -> TrackItem {
        TrackItem {
            custom_label_color: None,
            maintain_pitch: false,
            id: ClipId(id),
            item: ItemId(1),
            name: "c".into(),
            label: Label::Iris,
            start: Tick(start),
            duration: Tick(dur),
            source_in: Tick(src),
            speed: 1.0,
            reverse: false,
            enabled: true,
            link: None,
            group: None,
            effects: filmcraft_project::effect::intrinsic_video(),
            markers: vec![],
            gain_db: 0.0,
            frame_hold: None,
            scale_to_frame: false,
            essential: None,
            multicam: None,
            time_interpolation: Default::default(),
            hold_filters: false,
            follows_remap: false,
            field_options: None,
            source_channels: Vec::new(),
            audio_stream: 0,
            graphic: None,
        }
    }

    fn seq_with(items: Vec<TrackItem>) -> Sequence {
        let mut p = filmcraft_project::Project::new("t");
        let id = p.new_sequence("s", SequenceSettings::default(), 1, 1, None);
        let mut q = p.sequence(id).unwrap().clone();
        q.video_tracks[0].items = items;
        q
    }

    fn ctx(next: &mut u64) -> EditCtx<'_> {
        EditCtx { next_id: next, media_duration: &|_| Some(Tick(100 * S)), media_start: &|_| Tick::ZERO, min_duration: Tick(1) }
    }

    fn speed(it: &mut TrackItem) -> &mut Param {
        it.effect_mut("time_remap").unwrap().param_mut("speed").unwrap()
    }

    /// The clip's speed ramps from 100 % (at 1 s of media) to 400 % (at 3 s) and stays there.
    fn ramp(it: &mut TrackItem) {
        let p = speed(it);
        p.put_keyframe(Tick(S), ParamValue::Float(100.0));
        p.put_keyframe(Tick(3 * S), ParamValue::Float(400.0));
        p.keyframes[0].interp = Interpolation::Linear;
    }

    fn followed(before: &Sequence, mut after: Sequence) -> Sequence {
        follow_time_remapping(Some(before), &mut after, Tick(1), &|_| (Tick::ZERO, None)).unwrap();
        after
    }

    #[test]
    fn keyframes_keep_the_media_and_change_the_length() {
        let before = seq_with(vec![item(1, 0, 10 * S, 0)]);
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        let it = &q.video_tracks[0].items[0];
        // still ten seconds of media, now played faster
        assert!((it.source_out() - Tick(10 * S)).0.abs() <= 1, "{:?}", it.source_out());
        assert!(it.duration < Tick(5 * S) && it.duration > Tick(3 * S), "{:?}", it.duration);
        // 1 s at 100 %, the ramp (2 s of media in 2·ln4/3 s) and 7 s at 400 %
        let want = S as f64 * (1.0 + 2.0 * 4f64.ln() / 3.0 + 7.0 / 4.0);
        assert!((it.duration.0 as f64 - want).abs() / want < 1e-6, "{:?} vs {want}", it.duration);
        assert!((it.speed - 10.0 * S as f64 / it.duration.0 as f64).abs() < 1e-9, "average speed");
        // media at the timeline: 100 % until 1 s, then faster
        assert_eq!(it.source_time_at(Tick(S / 2)), Tick(S / 2));
        assert!(it.source_time_at(Tick(2 * S)) > Tick(2 * S + S / 2));
    }

    #[test]
    fn a_slower_clip_stops_at_the_next_clip() {
        let before = seq_with(vec![item(1, 0, 4 * S, 0), item(2, 5 * S, 2 * S, 0)]);
        let mut after = before.clone();
        let p = speed(&mut after.video_tracks[0].items[0]);
        p.put_keyframe(Tick::ZERO, ParamValue::Float(50.0));
        let q = followed(&before, after);
        assert_eq!(q.video_tracks[0].items[0].duration, Tick(5 * S));
        assert!(q.check().is_ok());
    }

    #[test]
    fn a_static_value_is_the_clip_speed() {
        let before = seq_with(vec![item(1, 0, 10 * S, 0)]);
        let mut after = before.clone();
        speed(&mut after.video_tracks[0].items[0]).value = ParamValue::Float(200.0);
        let q = followed(&before, after);
        let it = &q.video_tracks[0].items[0];
        assert_eq!((it.speed, it.duration), (2.0, Tick(5 * S)));
        assert_eq!(it.source_out(), Tick(10 * S));
        // and a speed set elsewhere shows up in it
        let before = q.clone();
        let mut after = q;
        after.video_tracks[0].items[0].speed = 0.5;
        let q = followed(&before, after);
        assert_eq!(speed(&mut q.video_tracks[0].items[0].clone()).value, ParamValue::Float(50.0));
    }

    #[test]
    fn turning_keyframes_on_at_the_clip_speed_changes_nothing() {
        let mut it = item(1, 0, 7 * S + 3, 11);
        it.speed = 1.5;
        let before = seq_with(vec![it]);
        let before = followed(&before, before.clone());
        let mut after = before.clone();
        let p = speed(&mut after.video_tracks[0].items[0]);
        p.toggle_animation(Tick(2 * S));
        let q = followed(&before, after);
        let (a, b) = (&before.video_tracks[0].items[0], &q.video_tracks[0].items[0]);
        assert_eq!((a.start, a.duration, a.source_in), (b.start, b.duration, b.source_in));
        assert!((a.source_out() - b.source_out()).0.abs() <= 1);
        // and off again: the clip plays at the value it had at the playhead
        let before = q.clone();
        let mut after = q;
        speed(&mut after.video_tracks[0].items[0]).toggle_animation(Tick(2 * S));
        let q = followed(&before, after);
        assert_eq!(q.video_tracks[0].items[0].duration, a.duration);
        assert_eq!(q.video_tracks[0].items[0].speed, 1.5);
    }

    /// A remapped clip trimmed out as far as its media goes stops on the last frame the media
    /// reaches along its curve, at either edge, forward and reversed.
    #[test]
    fn a_trim_to_the_media_end_stops_on_a_frame_along_the_ramp() {
        let media = Tick(20 * S);
        let far = Tick(1000 * S);
        for reverse in [false, true] {
            for edge in [crate::Edge::In, crate::Edge::Out] {
                for mode in [crate::TrimMode::Regular, crate::TrimMode::Ripple] {
                    let what = format!("reverse {reverse}, {edge:?}, {mode:?}");
                    let mut q = seq_with(vec![item(1, 0, S, 8 * S)]);
                    let frame = q.settings.frame_rate.frame_duration();
                    let it = &mut q.video_tracks[0].items[0];
                    (it.start, it.duration, it.reverse) = (Tick(5000 * frame.0), Tick(37 * frame.0), reverse);
                    for (at, value) in [(1, 100.0), (3, 370.0), (15, 370.0), (18, 43.0)] {
                        speed(it).put_keyframe(Tick(at * S), ParamValue::Float(value));
                    }
                    for k in &mut speed(it).keyframes {
                        k.interp = Interpolation::Linear;
                    }
                    let was = it.clone();
                    let mut n = 100;
                    let mut ctx = EditCtx { next_id: &mut n, media_duration: &|_| Some(media), media_start: &|_| Tick::ZERO, min_duration: frame };
                    let out = if edge == crate::Edge::In { -far } else { far };
                    let d = trim(&mut q, ClipId(1), edge, mode, out, &mut ctx).unwrap();
                    let it = &q.video_tracks[0].items[0];
                    let inside = |it: &TrackItem| it.source_in >= Tick::ZERO && it.source_out() <= media;
                    assert!(d.0.signum() == out.0.signum() && d.0 % frame.0 == 0, "{what}: {d:?} is not whole frames");
                    assert!(inside(it), "{what}: {:?}..{:?}", it.source_in, it.source_out());
                    let mut more = was;
                    crate::move_edge(&mut more, edge, d + Tick(frame.0 * d.0.signum()), false);
                    assert!(!inside(&more), "{what}: another frame fits after {d:?}");
                }
            }
        }
    }

    #[test]
    fn razor_and_trims_keep_the_ramp_on_its_media() {
        let before = seq_with(vec![item(1, 0, 10 * S, 0)]);
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        let whole = q.video_tracks[0].items[0].clone();
        // a razor cut shows every frame where the whole clip did
        let mut cut = q.clone();
        let mut n = 100;
        razor(&mut cut, &[], Tick(2 * S + 12_345), &mut ctx(&mut n));
        let probe = |q: &Sequence, t: Tick| q.video_tracks[0].items.iter().find(|i| i.start <= t && t < i.end()).map(|i| i.source_time_at(t));
        for i in 0..40 {
            let t = Tick(i * whole.duration.0 / 40);
            let (a, b) = (probe(&q, t).unwrap(), probe(&cut, t).unwrap());
            assert!((a - b).0.abs() <= 2, "{t:?}: {a:?} vs {b:?}");
        }
        assert_eq!(through::through_edits(&cut).len(), 1);
        assert_eq!(through::join_through_edits(&mut cut, &[]), 1);
        let joined = followed(&q, cut);
        let j = &joined.video_tracks[0].items[0];
        assert_eq!((j.duration, j.source_in), (whole.duration, whole.source_in));
        // trimming the head off keeps the later frames where they were
        let mut trimmed = q.clone();
        let mut n = 100;
        trim(&mut trimmed, ClipId(1), crate::Edge::In, crate::TrimMode::Regular, Tick(3 * S), &mut ctx(&mut n)).unwrap();
        for i in 0..20 {
            let t = Tick(3 * S + i * (whole.end() - Tick(3 * S)).0 / 20);
            assert!((probe(&q, t).unwrap() - probe(&trimmed, t).unwrap()).0.abs() <= 2, "{t:?}");
        }
    }

    #[test]
    fn constant_speed_is_refused_on_a_remapped_clip() {
        let before = seq_with(vec![item(1, 0, 10 * S, 0)]);
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let mut q = followed(&before, after);
        let mut n = 100;
        assert!(crate::set_speed(&mut q, ClipId(1), 2.0, false, false, &mut ctx(&mut n)).is_err());
        assert!(crate::rate_stretch(&mut q, ClipId(1), crate::Edge::Out, Tick(-S), &mut ctx(&mut n)).is_err());
    }

    #[test]
    fn reversed_clips_play_their_ramp_backwards() {
        let mut it = item(1, 0, 10 * S, 0);
        it.reverse = true;
        let before = seq_with(vec![it]);
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        let it = &q.video_tracks[0].items[0];
        assert!((it.source_out() - Tick(10 * S)).0.abs() <= 1);
        // the clip starts on its last frame and ends on its first, and media only goes back
        assert!((it.source_time_at(it.start) - Tick(10 * S)).0.abs() <= 2);
        assert!(it.source_time_at(it.end() - Tick(1)) < Tick(S / 100));
        let mut last = Tick::MAX;
        for i in 0..100 {
            let m = it.source_time_at(it.start + Tick(i * it.duration.0 / 100));
            assert!(m < last);
            last = m;
            assert!((it.timeline_time_of(m) - (it.start + Tick(i * it.duration.0 / 100))).0.abs() <= 2);
        }
    }

    /// A picture (V1) and its sound (A1) from one source, linked, ten seconds each.
    fn pair() -> Sequence {
        let mut q = seq_with(vec![item(1, 0, 10 * S, 0)]);
        q.video_tracks[0].items[0].link = Some(7);
        let mut sound = item(2, 0, 10 * S, 0);
        sound.effects = filmcraft_project::effect::intrinsic_audio();
        sound.link = Some(7);
        q.audio_tracks[0].items = vec![sound];
        q
    }

    fn sound(q: &Sequence) -> &TrackItem {
        &q.audio_tracks[0].items[0]
    }

    /// Set the picture's Remap Audio.
    fn remap_audio(q: &mut Sequence, on: bool) {
        q.video_tracks[0].items[0].effect_mut("time_remap").unwrap().params.insert("audio".into(), Param::new(ParamValue::Bool(on)));
    }

    /// [`pair`] with Remap Audio turned on.
    fn pair_remapping_audio() -> Sequence {
        let mut q = pair();
        remap_audio(&mut q, true);
        q
    }

    #[test]
    fn the_linked_sound_follows_the_ramp() {
        let before = pair_remapping_audio();
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        let (v, a) = (&q.video_tracks[0].items[0], sound(&q));
        assert!(a.is_remapped());
        assert_eq!((a.start, a.duration, a.source_in), (v.start, v.duration, v.source_in));
        for i in 0..50 {
            let t = Tick(i * v.duration.0 / 50);
            assert_eq!(a.source_time_at(t), v.source_time_at(t), "{t:?}");
        }
        // and back to a constant speed with the stopwatch
        let before = q.clone();
        let mut after = q;
        speed(&mut after.video_tracks[0].items[0]).toggle_animation(Tick(5 * S));
        let q = followed(&before, after);
        let (v, a) = (&q.video_tracks[0].items[0], sound(&q));
        assert!(!a.is_remapped() && a.effect("time_remap").is_none());
        assert_eq!((a.speed, a.duration), (v.speed, v.duration));
    }

    #[test]
    fn a_static_speed_moves_the_sound_too() {
        let before = pair_remapping_audio();
        let mut after = before.clone();
        speed(&mut after.video_tracks[0].items[0]).value = ParamValue::Float(50.0);
        let q = followed(&before, after);
        assert_eq!((sound(&q).speed, sound(&q).duration), (0.5, Tick(20 * S)));
    }

    #[test]
    fn time_remapping_is_picture_only_by_default() {
        let before = pair();
        assert!(!before.video_tracks[0].items[0].remaps_audio());
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        assert!(q.video_tracks[0].items[0].is_remapped());
        assert_eq!(sound(&q), sound(&before));
        // a static speed too
        let mut after = before.clone();
        speed(&mut after.video_tracks[0].items[0]).value = ParamValue::Float(200.0);
        let q = followed(&before, after);
        assert_eq!(q.video_tracks[0].items[0].duration, Tick(5 * S));
        assert_eq!(sound(&q), sound(&before));
    }

    #[test]
    fn turning_remap_audio_off_returns_the_sound_to_normal_speed() {
        let before = pair_remapping_audio();
        let edits: [fn(&mut TrackItem); 2] = [ramp, |it| speed(it).value = ParamValue::Float(200.0)];
        for edit in edits {
            let mut after = before.clone();
            edit(&mut after.video_tracks[0].items[0]);
            let on = followed(&before, after);
            assert!(sound(&on).duration < Tick(10 * S), "the sound followed");
            let mut after = on.clone();
            remap_audio(&mut after, false);
            let off = followed(&on, after);
            let a = sound(&off);
            assert!(a.effect("time_remap").is_none());
            assert_eq!((a.speed, a.duration, a.source_in), (1.0, Tick(10 * S), Tick::ZERO));
            assert_eq!(off.video_tracks[0].items[0].duration, on.video_tracks[0].items[0].duration, "the picture keeps its speed");
        }
    }

    #[test]
    fn turning_remap_audio_off_keeps_a_speed_the_sound_was_given_itself() {
        // Speed/Duration on the sound alone, after it followed the picture
        let mut before = pair_remapping_audio();
        let mut n = 100;
        crate::set_speed(&mut before, ClipId(2), 1.25, false, false, &mut ctx(&mut n)).unwrap();
        let mut after = before.clone();
        remap_audio(&mut after, false);
        let q = followed(&before, after);
        assert_eq!(sound(&q), sound(&before));
    }

    #[test]
    fn a_picture_only_speed_change_leaves_the_sound_be() {
        // Speed/Duration on the picture alone shows up in its static Time Remapping speed, which is
        // not a Time Remapping edit
        let before = pair();
        let mut after = before.clone();
        let mut n = 100;
        crate::set_speed(&mut after, ClipId(1), 2.0, false, false, &mut ctx(&mut n)).unwrap();
        let q = followed(&before, after);
        assert_eq!(q.video_tracks[0].items[0].duration, Tick(5 * S));
        assert_eq!(sound(&q), sound(&before));
    }

    #[test]
    fn a_locked_sound_track_keeps_its_sound() {
        let mut before = pair_remapping_audio();
        before.audio_tracks[0].locked = true;
        let mut after = before.clone();
        ramp(&mut after.video_tracks[0].items[0]);
        let q = followed(&before, after);
        assert_eq!(sound(&q), sound(&before));
    }
    /// A linked sound with a curve of its own is not the picture's to take away.
    #[test]
    fn a_picture_edit_keeps_the_curve_a_linked_sound_was_given_itself() {
        // unlinked, given its own curve, and linked again
        let mut before = pair();
        let mut own = before.video_tracks[0].items[0].effect("time_remap").unwrap().clone();
        own.param_mut("speed").unwrap().put_keyframe(Tick(S), ParamValue::Float(150.0));
        before.audio_tracks[0].items[0].effects.push(own);
        let before = followed(&before.clone(), before);
        for remaps in [false, true] {
            let mut before = before.clone();
            remap_audio(&mut before, remaps);
            let mut after = before.clone();
            remap_audio(&mut after, false);
            speed(&mut after.video_tracks[0].items[0]).value = ParamValue::Float(200.0);
            let q = followed(&before, after);
            assert!(sound(&q).is_remapped());
            assert_eq!(sound(&q), sound(&before), "Remap Audio was {remaps}");
        }
    }

    #[test]
    fn a_locked_track_refuses_a_change_of_timing() {
        let mut open = pair();
        open.audio_tracks[0].items[0].effects.push(open.video_tracks[0].items[0].effect("time_remap").unwrap().clone());
        let edits: [fn(&mut TrackItem); 3] = [ramp, |it| speed(it).value = ParamValue::Float(200.0), |it| speed(it).toggle_animation(Tick(S))];
        for edit in edits {
            for audio in [false, true] {
                let mut before = open.clone();
                let mut after = before.clone();
                let track = if audio { &mut after.audio_tracks[0] } else { &mut after.video_tracks[0] };
                edit(&mut track.items[0]);
                assert!(follow_time_remapping(Some(&before), &mut after.clone(), Tick(1), &|_| (Tick::ZERO, None)).is_ok());
                for q in [&mut before, &mut after] {
                    let track = if audio { &mut q.audio_tracks[0] } else { &mut q.video_tracks[0] };
                    track.locked = true;
                }
                assert!(matches!(follow_time_remapping(Some(&before), &mut after, Tick(1), &|_| (Tick::ZERO, None)), Err(EditError::Locked)), "audio: {audio}");
            }
        }
        // anything else about the clip is not its timing
        let mut before = open.clone();
        before.video_tracks[0].locked = true;
        let mut after = before.clone();
        after.video_tracks[0].items[0].effect_mut("opacity").unwrap().enabled = false;
        assert!(follow_time_remapping(Some(&before), &mut after, Tick(1), &|_| (Tick::ZERO, None)).is_ok());
    }
}
