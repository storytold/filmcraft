//! `history.list` with `details`: which command made each step and what it changed, read from the
//! project snapshots the undo history already holds (#2874).

use std::collections::BTreeMap;
use std::mem::discriminant;
use std::sync::Arc;

use filmcraft_media::MediaInfo;
use filmcraft_project::{
    ClipId, EffectInstance, ItemId, ItemKind, Keyframe, MediaClip, Param, Project, ProjectItem, Sequence, SplitMarks, TimeInterpolation, Track, TrackItem,
};
use serde_json::{Map, Value, json};

use crate::clip_ops::FILE_TC;
use crate::commands::{bad, param_value_to_json};
use crate::{HistoryStep, Result, Session};

const CMD: &str = "history.list";
/// How many steps of each stack are detailed without a `limit`: comparing snapshots takes time.
const DEFAULT_LIMIT: usize = 20;
/// The most changes one step lists. A ripple edit can move every clip of a sequence.
const MAX_CHANGES: usize = 50;
/// How many clips moved by the same time one step lists one by one. More come as one change.
const MAX_MOVED: usize = 5;
/// Values whose JSON is longer than this (a stabilizer analysis, a curve with all of its many keyframes new) are left out.
const MAX_VALUE: usize = 2000;
const LONG_VALUE: &str = "(too long to show)";
/// What FilmCraft itself notes about a media file, also when it reads a changed one again: not an edit.
const READ_FROM_FILE: [&str; 4] = ["info", "identity", "lastRead", "proxyMadeFrom"];

/// `history.list`: the labels of both stacks, or with `details` the newest steps with what they changed.
pub(crate) fn list(s: &Session, p: &Value) -> Result<Value> {
    let (undo, redo) = (&s.history.undo, &s.history.redo);
    if !wants_details(p)? {
        let labels = |stack: &[HistoryStep]| stack.iter().map(|step| step.0.clone()).collect::<Vec<_>>();
        return Ok(json!({"undo": labels(undo), "redo": labels(redo)}));
    }
    let limit = limit(p)?;
    let current = s.trim_play.project_before().unwrap_or(&s.project);
    Ok(json!({
        "undo": detailed(undo, current, limit, changes),
        "redo": detailed(redo, current, limit, |step, next| changes(next, step)),
        "undoSteps": undo.len(),
        "redoSteps": redo.len(),
    }))
}

fn wants_details(p: &Value) -> Result<bool> {
    match p.get("details") {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| bad(CMD, "`details` must be true or false")),
    }
}

fn limit(p: &Value) -> Result<usize> {
    match p.get("limit") {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(v) => v.as_u64().filter(|n| *n > 0).and_then(|n| usize::try_from(n).ok()).ok_or_else(|| bad(CMD, "`limit` must be a whole number above 0")),
    }
}

/// The last `limit` steps of `stack`, in its order. `diff` gets a step's own snapshot and the one next to it on the
/// side of the current project.
fn detailed(stack: &[HistoryStep], current: &Arc<Project>, limit: usize, diff: impl Fn(&Project, &Project) -> Vec<Value>) -> Vec<Value> {
    let first = stack.len().saturating_sub(limit);
    let steps = stack.iter().enumerate().skip(first);
    steps
        .map(|(i, (label, snapshot, command, _))| {
            let next = stack.get(i + 1).map_or(current, |step| &step.1);
            let mut changes = diff(snapshot, next);
            let more = changes.len().saturating_sub(MAX_CHANGES);
            keep_the_most_telling(&mut changes);
            let mut step = json!({"label": label, "command": command, "changes": changes});
            if more > 0 {
                step["moreChanges"] = json!(more);
            }
            step
        })
        .collect()
}

/// Cuts `changes` to [`MAX_CHANGES`]. A ripple edit moves every later clip: what else changed goes first, then the clips
/// that moved together, so a long list of removed clips still says that the rest moved.
pub(crate) fn keep_the_most_telling(changes: &mut Vec<Value>) {
    changes.sort_by_key(|change| (only_moved(change), !is_group(change)));
    let others = changes.iter().take_while(|change| !only_moved(change)).count();
    let groups = changes.iter().filter(|change| is_group(change)).count().min(MAX_MOVED);
    if others + groups > MAX_CHANGES {
        changes.drain(MAX_CHANGES - groups..others);
    }
    changes.truncate(MAX_CHANGES);
}

/// Whether this is a group of clips from [`moved_together`].
fn is_group(change: &Value) -> bool {
    change["change"] == "moved"
}

/// Whether all that changed is where a clip, or a group of them, starts.
fn only_moved(change: &Value) -> bool {
    is_group(change) || change["fields"].as_object().is_some_and(|fields| fields.len() == 1 && fields.contains_key("start"))
}

/// Everything that differs between two snapshots: the clips of each sequence, then project items, then the project itself.
fn changes(before: &Project, after: &Project) -> Vec<Value> {
    let mut out = Vec::new();
    for (id, was, is) in paired(&before.items, &after.items) {
        match (was, is) {
            (Some(was), Some(is)) => item_changes(*id, was, is, &mut out),
            (was, is) => out.extend(was.or(is).map(|item| added_or_removed(json!({"item": id.0, "name": item.name}), is.is_some()))),
        }
    }
    let parts = project_parts(before, after);
    if !parts.is_empty() {
        out.push(json!({"change": "edited", "project": parts}));
    }
    out
}

fn item_changes(id: ItemId, was: &ProjectItem, is: &ProjectItem, out: &mut Vec<Value>) {
    match (&was.kind, &is.kind) {
        (ItemKind::Sequence(before), ItemKind::Sequence(after)) if !Arc::ptr_eq(before, after) => sequence_changes(id, &is.name, before, after, out),
        (ItemKind::Sequence(_), ItemKind::Sequence(_)) => {}
        _ if was == is => return,
        _ => {}
    }
    let mut fields = changed_fields(&own_fields(was), &own_fields(is));
    let same_kind = discriminant(&was.kind) == discriminant(&is.kind);
    let missing = if same_kind { left_out } else { |_: &str, _: &Value| Value::Null };
    fields.extend(changed_fields_or(&kind_fields(was), &kind_fields(is), missing));
    fields.retain(|name, _| !READ_FROM_FILE.contains(&name.as_str()));
    if let Some(starts) = start_timecodes_by_hand(was, is) {
        fields.insert("startTimecode".into(), starts);
    }
    if !fields.is_empty() {
        out.push(json!({"item": id.0, "name": is.name, "change": "edited", "fields": fields}));
    }
}

/// The start timecodes of a media item before and after Modify Timecode, which keeps them with what was read from the
/// file and marks the item in its metadata. The mark stays when the file is read again, which brings back its own start.
fn start_timecodes_by_hand(before: &ProjectItem, after: &ProjectItem) -> Option<Value> {
    let (was, is) = (before.as_media()?, after.as_media()?);
    let files_own = [before, after].map(|item| item.metadata.get(FILE_TC));
    let by_hand = files_own.iter().any(Option::is_some);
    if !by_hand || was.info.start_timecode == is.info.start_timecode || read_anew(was, is) || (new_record(was, is) && back_to_files_own(files_own, is)) {
        return None;
    }
    let start = |media: &MediaClip| {
        let frame = media.info.start_timecode?;
        Some(filmcraft_time::format_timecode_frames(frame, media.frame_rate(), media.info.drop_frame_timecode))
    };
    Some(json!([start(was), start(is)]))
}

/// Whether more than the start differs in what was read from the file. Modify Timecode changes the start alone.
fn read_anew(was: &MediaClip, is: &MediaClip) -> bool {
    let but_the_start = |media: &MediaClip| MediaInfo { start_timecode: None, ..media.info.clone() };
    but_the_start(was) != but_the_start(is)
}

/// Whether the file changed on disk between the two. Undo notes that too, and keeps the start that was typed.
fn new_record(was: &MediaClip, is: &MediaClip) -> bool {
    matches!((&was.last_read, &is.last_read), (Some(was), Some(is)) if was.stamp != is.stamp)
}

/// Whether a start typed earlier gave way to the file's own, without a reset, which removes the mark.
fn back_to_files_own(marks: [Option<&String>; 2], is: &MediaClip) -> bool {
    matches!(marks, [Some(_), Some(own)] if own.parse().ok() == is.info.start_timecode)
}

fn sequence_changes(id: ItemId, name: &str, before: &Sequence, after: &Sequence, out: &mut Vec<Value>) {
    let mut moved: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    for (clip, was, is) in paired(&clips(before), &clips(after)) {
        let about =
            |(track, item): &(&Track, &TrackItem)| json!({"sequence": id.0, "clip": clip.0, "name": item.name, "track": track.name, "trackId": track.id.0});
        match (was, is) {
            (Some(was), Some(is)) => {
                let fields = clip_fields(was, is);
                if !fields.is_empty() {
                    let mut change = about(is);
                    change["change"] = json!("edited");
                    change["fields"] = Value::Object(fields);
                    if only_moved(&change) { moved.entry(is.1.start.0 - was.1.start.0).or_default().push(change) } else { out.push(change) }
                }
            }
            (was, is) => out.extend(was.or(is).map(|clip| {
                let mut change = added_or_removed(about(clip), is.is_some());
                // Nothing else tells where a removed clip was, and an added one may have moved since.
                change["start"] = json!(clip.1.start);
                change["duration"] = json!(clip.1.duration);
                change
            })),
        }
    }
    for (by, clips) in moved {
        if clips.len() > MAX_MOVED { out.push(moved_together(id, by, &clips)) } else { out.extend(clips) }
    }
    let parts = sequence_parts(before, after);
    if !parts.is_empty() {
        out.push(json!({"sequence": id.0, "name": name, "change": "edited", "parts": parts}));
    }
}

/// Clips that only moved, all by the same time, as after a ripple edit: their number and the ids of the first ones.
fn moved_together(sequence: ItemId, by: i64, clips: &[Value]) -> Value {
    let ids: Vec<_> = clips.iter().take(MAX_CHANGES).map(|change| &change["clip"]).collect();
    json!({"sequence": sequence.0, "change": "moved", "by": by, "clipCount": clips.len(), "clips": ids})
}

fn added_or_removed(mut about: Value, added: bool) -> Value {
    about["change"] = json!(if added { "added" } else { "removed" });
    about
}

/// Every key of either map, with its value in each.
fn paired<'a, K: Ord, V>(before: &'a BTreeMap<K, V>, after: &'a BTreeMap<K, V>) -> Vec<(&'a K, Option<&'a V>, Option<&'a V>)> {
    let new = after.iter().filter(|(k, _)| !before.contains_key(k)).map(|(k, v)| (k, None, Some(v)));
    before.iter().map(|(k, v)| (k, Some(v), after.get(k))).chain(new).collect()
}

fn clips(q: &Sequence) -> BTreeMap<ClipId, (&Track, &TrackItem)> {
    q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|track| track.items.iter().map(move |item| (item.id, (track, item)))).collect()
}

/// The changed fields of a clip as `name: [old, new]`, effect parameters as `effects.<effect>.<parameter>`.
fn clip_fields((old_track, was): &(&Track, &TrackItem), (new_track, is): &(&Track, &TrackItem)) -> Map<String, Value> {
    let mut fields = Map::new();
    if old_track.id != new_track.id {
        fields.insert("track".into(), json!([old_track.name, new_track.name]));
        fields.insert("trackId".into(), json!([old_track.id.0, new_track.id.0]));
    }
    if was != is {
        let bare = |clip: &TrackItem| fields_of(&TrackItem { effects: Vec::new(), ..clip.clone() });
        fields.extend(changed_fields(&bare(was), &bare(is)));
        if was.effects != is.effects {
            effect_fields(&was.effects, &is.effects, &mut fields);
        }
    }
    fields
}

fn effect_fields(before: &[EffectInstance], after: &[EffectInstance], fields: &mut Map<String, Value>) {
    let (old_names, new_names) = (names(before), names(after));
    if old_names != new_names {
        fields.insert("effects".into(), pair(json!(old_names), json!(new_names)));
    }
    // With one of several alike added or removed, which of them stayed is not known.
    let alike = |effects: &[EffectInstance], id: &str| effects.iter().filter(|e| layer_uid(e).is_none() && e.effect == id).count();
    for (key, was, is) in paired(&named(before), &named(after)) {
        let (Some(was), Some(is)) = (was, is) else { continue };
        if was == is || layer_uid(is).is_none() && alike(before, &is.effect) != alike(after, &is.effect) {
            continue;
        }
        for (param, was, is) in paired(&was.params, &is.params) {
            if was != is {
                fields.insert(format!("effects.{key}.{param}"), param_change(was, is));
            }
        }
        let rest = |e: &EffectInstance| fields_of(&EffectInstance { params: BTreeMap::new(), ..e.clone() });
        for (field, values) in changed_fields(&rest(was), &rest(is)) {
            fields.insert(format!("effects.{key}.{field}"), values);
        }
    }
}

/// The id a text or shape layer keeps when the layers are reordered.
fn layer_uid(effect: &EffectInstance) -> Option<u64> {
    effect.layer.as_ref().map(|layer| layer.uid).filter(|uid| *uid != 0)
}

/// The effects' ids in order, a graphic's layers as `id@<layer uid>`. The second other one with the same id is `id#2`,
/// and so on.
fn names(effects: &[EffectInstance]) -> Vec<String> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    effects
        .iter()
        .map(|effect| {
            if let Some(uid) = layer_uid(effect) {
                return format!("{}@{uid}", effect.effect);
            }
            let n = seen.entry(&effect.effect).or_default();
            *n += 1;
            if *n == 1 { effect.effect.clone() } else { format!("{}#{n}", effect.effect) }
        })
        .collect()
}

fn named(effects: &[EffectInstance]) -> BTreeMap<String, &EffectInstance> {
    names(effects).into_iter().zip(effects).collect()
}

/// A parameter before and after. Of a curve too long to show, only the keyframes that differ, with the number of the
/// others.
fn param_change(was: Option<&Param>, is: Option<&Param>) -> Value {
    let whole = pair(param_value(was), param_value(is));
    let (Some(was), Some(is)) = (was, is) else { return whole };
    let all_shown = whole[0] != LONG_VALUE && whole[1] != LONG_VALUE;
    if all_shown || !was.is_animated() || !is.is_animated() {
        return whole;
    }
    pair(keyframes_not_in(was, is), keyframes_not_in(is, was))
}

fn keyframes_not_in(param: &Param, other: &Param) -> Value {
    let stayed = |k: &Keyframe| other.keyframes.binary_search_by_key(&k.time, |o| o.time).is_ok_and(|i| other.keyframes[i] == *k);
    let changed: Vec<_> = param.keyframes.iter().filter(|k| !stayed(k)).map(keyframe).collect();
    json!({"unchanged": param.keyframes.len() - changed.len(), "keyframes": changed})
}

/// A still parameter's value as `effects.setParam` takes it, or an animated one's keyframes.
fn param_value(param: Option<&Param>) -> Value {
    match param {
        Some(param) if param.is_animated() => json!({"keyframes": param.keyframes.iter().map(keyframe).collect::<Vec<_>>()}),
        Some(param) => param_value_to_json(&param.value),
        None => Value::Null,
    }
}

fn keyframe(k: &Keyframe) -> Value {
    json!({"time": k.time, "value": param_value_to_json(&k.value), "interp": k.interp, "influence": [k.in_influence, k.out_influence]})
}

/// The fields every kind of item has.
fn own_fields(item: &ProjectItem) -> Map<String, Value> {
    let own = json!({"name": item.name, "label": item.label, "customLabelColor": item.custom_label_color, "metadata": item.metadata, "split": item.split});
    own.as_object().cloned().unwrap_or_default()
}

/// The fields of an item's kind. A sequence's timeline is compared by [`sequence_changes`].
fn kind_fields(item: &ProjectItem) -> Map<String, Value> {
    if matches!(item.kind, ItemKind::Sequence(_)) {
        return Map::new();
    }
    fields_of(&item.kind).into_iter().flat_map(|(_, inner)| fields_of(&inner)).collect()
}

fn fields_of(value: &impl serde::Serialize) -> Map<String, Value> {
    match serde_json::to_value(value) {
        Ok(Value::Object(fields)) => fields.into_iter().map(|(name, value)| (camel_case(&name), value)).collect(),
        _ => Map::new(),
    }
}

/// `source_in` as `sourceIn`, the way `sequence.inspect` names it.
fn camel_case(name: &str) -> String {
    let mut words = name.split('_');
    let first = words.next().unwrap_or_default().to_owned();
    words.fold(first, |name, word| {
        let (head, tail) = word.split_at_checked(1).unwrap_or((word, ""));
        name + &head.to_uppercase() + tail
    })
}

/// The fields that differ, each as `[old, new]`.
fn changed_fields(before: &Map<String, Value>, after: &Map<String, Value>) -> Map<String, Value> {
    changed_fields_or(before, after, left_out)
}

/// [`changed_fields`], where `missing` gives the value of a field that one side doesn't have.
fn changed_fields_or(before: &Map<String, Value>, after: &Map<String, Value>, missing: fn(&str, &Value) -> Value) -> Map<String, Value> {
    let names = before.keys().chain(after.keys().filter(|name| !before.contains_key(*name)));
    let value = |fields: &Map<String, Value>, other: &Map<String, Value>, name: &str| {
        fields.get(name).cloned().unwrap_or_else(|| missing(name, other.get(name).unwrap_or(&Value::Null)))
    };
    names
        .map(|name| (name, value(before, after, name), value(after, before, name)))
        .filter(|(_, was, is)| was != is)
        .map(|(name, was, is)| (name.clone(), pair(was, is)))
        .collect()
}

/// What a field that a snapshot leaves out stands for: its default, or null when nothing is set. `other` is its value
/// in the other snapshot.
fn left_out(name: &str, other: &Value) -> Value {
    match (name, other) {
        ("timeInterpolation", _) => json!(TimeInterpolation::default()),
        ("audioStream", _) => json!(0),
        ("split", _) => json!(SplitMarks::default()),
        (_, Value::Bool(_)) => json!(false),
        (_, Value::Array(_)) => json!([]),
        _ => Value::Null,
    }
}

fn pair(was: Value, is: Value) -> Value {
    json!([shown(was), shown(is)])
}

fn shown(value: Value) -> Value {
    if value.to_string().len() > MAX_VALUE { json!(LONG_VALUE) } else { value }
}

/// What changed in a sequence beside its clips.
fn sequence_parts(before: &Sequence, after: &Sequence) -> Vec<&'static str> {
    let transitions = |q: &Sequence| q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| t.transitions.clone()).collect::<Vec<_>>();
    let marks = |q: &Sequence| (q.mark_in, q.mark_out, q.split, q.work_area);
    let mix = |q: &Sequence| (q.master_volume_db, q.master_effects.clone(), q.master_mixer.clone(), q.submix_tracks.clone());
    unequal([
        ("settings", before.settings == after.settings && before.start_timecode == after.start_timecode),
        ("tracks", track_settings(before) == track_settings(after)),
        ("transitions", transitions(before) == transitions(after)),
        ("markers", before.markers == after.markers),
        ("inOut", marks(before) == marks(after)),
        ("captions", before.caption_tracks == after.caption_tracks),
        ("mix", mix(before) == mix(after)),
        ("multicam", before.multicam == after.multicam && before.merged == after.merged),
    ])
}

/// The tracks without what is on them.
fn track_settings(q: &Sequence) -> Vec<Track> {
    q.video_tracks.iter().chain(&q.audio_tracks).map(|t| Track { items: Vec::new(), transitions: Vec::new(), ..t.clone() }).collect()
}

/// What changed in the project beside its items. Its name, also the root bin's, is not an edit: Save As sets it.
fn project_parts(before: &Project, after: &Project) -> Vec<&'static str> {
    unequal([
        ("bins", before.root.children == after.root.children && before.search_bins == after.search_bins),
        ("settings", before.settings == after.settings),
        ("colors", before.custom_colors == after.custom_colors && before.custom_color_names == after.custom_color_names),
        ("luts", before.luts == after.luts),
        ("transcripts", before.transcripts == after.transcripts),
        ("sourceGraphics", before.source_graphics == after.source_graphics),
        ("narrations", before.narrations == after.narrations),
        ("notes", before.notes == after.notes),
    ])
}

fn unequal<const N: usize>(parts: [(&'static str, bool); N]) -> Vec<&'static str> {
    parts.into_iter().filter(|(_, equal)| !equal).map(|(name, _)| name).collect()
}
