//! FilmCraft extension data carried through lossy interchange formats.
//!
//! FilmCraft keeps data the shared timeline model has no native field for in each object's `ext`
//! JSON (effect masks and character interpolation, transition Start/End progress, track mix
//! settings, custom colours, labels and marker details). OTIO writes those extensions already;
//! FCP7 XML, FCPXML, EDL and Premiere projects do not. For those formats the exporter embeds one
//! base64 JSON snapshot of the FilmCraft extension fields (an XML comment, or `* FILMCRAFT-EXT`
//! comment lines in an EDL) that other applications ignore, and the importer restores it by
//! sequence, track, clip, effect, transition and marker structure. Extensions are accepted only
//! up to a bounded size and are validated as they are applied.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use filmcraft_project as film;
use filmcraft_project::{EffectInstance, ItemId, Marker, Project, Sequence, Track, TrackItem, Transition};
use filmcraft_time::Tick;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const VERSION: u64 = 1;
const MAX_PATCH_BYTES: usize = 32 << 20;
const XML_PREFIX: &str = "<!--filmcraft-ext:";
const XML_SUFFIX: &str = "-->";
const EDL_PREFIX: &str = "* FILMCRAFT-EXT ";
const AAF_STREAM: &str = "FilmCraftExt";
const OMF_PROPERTY: &str = "FilmCraft:CMOB:Extension";
/// Bento refuses values above 16 MiB; leave headroom for the container and base64 overhead.
const OMF_MAX_ENCODED: usize = 12 << 20;
const AAF_MAX_ENCODED: u64 = 64 << 20;

fn to_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn from_json<T: DeserializeOwned>(value: &Value) -> Option<T> {
    serde_json::from_value(value.clone()).ok()
}

fn patch_is_empty(patch: &Value) -> bool {
    let sequences_empty = patch.get("sequences").and_then(Value::as_array).is_none_or(Vec::is_empty);
    let media_empty = patch.get("media_items").and_then(Value::as_array).is_none_or(Vec::is_empty);
    let palette_empty = ["custom_colors", "custom_color_names"].iter().all(|key| {
        patch.pointer(&format!("/project/{key}")).is_none_or(|v| v.as_object().is_none_or(|o| o.is_empty()) && v.as_array().is_none_or(|a| a.is_empty()))
    });
    sequences_empty && media_empty && palette_empty
}

fn encode_patch(patch: &Value) -> Option<String> {
    let bytes = serde_json::to_vec(patch).ok()?;
    (bytes.len() <= MAX_PATCH_BYTES).then(|| base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn decode_patch(text: &str) -> Option<Value> {
    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(cleaned).ok()?;
    if bytes.len() > MAX_PATCH_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    (value.get("version").and_then(Value::as_u64) == Some(VERSION)).then_some(value)
}

/// Encode a non-empty patch when its base64 text fits `max_encoded` bytes.
fn encode_bounded(patch: &Value, max_encoded: usize) -> Option<Vec<u8>> {
    if patch_is_empty(patch) {
        return None;
    }
    let bytes = serde_json::to_vec(patch).ok()?;
    if bytes.len() > MAX_PATCH_BYTES {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    (encoded.len() <= max_encoded).then(|| encoded.into_bytes())
}

fn decode_bytes(data: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(data).ok()?;
    decode_patch(text)
}

/// Embed `patch` as a root stream of an AAF compound file, keeping every existing AAF storage,
/// stream and class id; other AAF readers ignore the extra stream.
pub(crate) fn embed_aaf(bytes: &[u8], patch: &Value) -> Vec<u8> {
    use filmcraft_cfb::{CompoundFile, EntryKind, Version, Writer};
    let Some(encoded) = encode_bounded(patch, AAF_MAX_ENCODED as usize) else { return bytes.to_vec() };
    let Ok(cf) = CompoundFile::open(bytes) else { return bytes.to_vec() };
    let version = if cf.version == 3 { Version::V3 } else { Version::V4 };
    let mut out = Writer::new(version);
    out.set_clsid(Writer::ROOT, cf.root().clsid);
    let mut nodes = std::collections::HashMap::new();
    nodes.insert(0usize, Writer::ROOT);
    for id in cf.walk() {
        let Some(entry) = cf.entry(id) else { return bytes.to_vec() };
        let Some(parent) = entry.parent else { return bytes.to_vec() };
        let Some(&parent) = nodes.get(&parent) else { return bytes.to_vec() };
        let node = match entry.kind {
            EntryKind::Storage => out.storage(parent, &entry.name, entry.clsid),
            EntryKind::Stream => match cf.read(id) {
                Ok(data) => out.stream(parent, &entry.name, data),
                Err(_) => return bytes.to_vec(),
            },
            _ => continue,
        };
        let Ok(node) = node else { return bytes.to_vec() };
        nodes.insert(id, node);
    }
    if out.stream(Writer::ROOT, AAF_STREAM, encoded).is_err() {
        return bytes.to_vec();
    }
    out.finish()
}

/// Remove and decode the extension stream of an AAF file.
pub(crate) fn extract_aaf(bytes: &[u8]) -> Option<Value> {
    let cf = filmcraft_cfb::CompoundFile::open(bytes).ok()?;
    let id = cf.child(0, AAF_STREAM)?;
    let data = cf.read_capped(id, AAF_MAX_ENCODED).ok()?;
    decode_bytes(&data)
}

fn push_be32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// Append a Bento value and its TOC entries for a string property. The existing heap stays at the
/// same offsets; only the TOC moves after the new value bytes.
fn append_bento_property(bytes: &[u8], encoded: &[u8], property: &str) -> Option<Vec<u8>> {
    use crate::omf::bento::{Container, LABEL_SIZE, MAGIC};
    if bytes.len() < LABEL_SIZE || bytes[bytes.len() - LABEL_SIZE..bytes.len() - LABEL_SIZE + 8] != MAGIC {
        return None;
    }
    let container = Container::open(bytes).ok()?;
    let cmob = container.object_ids().find(|&object| container.get(object, "OMFI:OOBJ:ObjClass").is_some_and(|value| value.starts_with(b"CMOB")))?;
    let string_type = container.id_of("omfi:String")?;
    let label = &bytes[bytes.len() - LABEL_SIZE..];
    let toc_at = usize::try_from(u32::from_be_bytes(label[16..20].try_into().ok()?)).ok()?;
    let toc_len = usize::try_from(u32::from_be_bytes(label[20..24].try_into().ok()?)).ok()?;
    let toc = bytes.get(toc_at..toc_at.checked_add(toc_len)?)?;
    let mut heap = bytes[..toc_at].to_vec();
    let encoded_offset = u32::try_from(heap.len()).ok()?;
    heap.extend_from_slice(encoded);
    let mut ops = Vec::new();
    let property_id = container.object_ids().max().unwrap_or(1).checked_add(1)?;
    let property_name: Vec<u8> = property.bytes().chain(std::iter::once(0)).collect();
    let name_offset = u32::try_from(heap.len()).ok()?;
    heap.extend_from_slice(&property_name);
    // Global property-name object: OMF readers resolve our property by its name.
    ops.push(1);
    push_be32(&mut ops, property_id);
    ops.push(2);
    push_be32(&mut ops, 24);
    ops.push(3);
    push_be32(&mut ops, 21);
    ops.push(5);
    push_be32(&mut ops, name_offset);
    push_be32(&mut ops, u32::try_from(property_name.len()).ok()?);
    // The property value on the composition mob.
    ops.push(1);
    push_be32(&mut ops, cmob);
    ops.push(2);
    push_be32(&mut ops, property_id);
    ops.push(3);
    push_be32(&mut ops, string_type);
    ops.push(5);
    push_be32(&mut ops, encoded_offset);
    push_be32(&mut ops, u32::try_from(encoded.len()).ok()?);
    let mut out = heap;
    let new_toc_at = u32::try_from(out.len()).ok()?;
    out.extend_from_slice(toc);
    out.extend_from_slice(&ops);
    let new_toc_len = u32::try_from(toc.len().checked_add(ops.len())?).ok()?;
    let mut new_label = label.to_vec();
    new_label[16..20].copy_from_slice(&new_toc_at.to_be_bytes());
    new_label[20..24].copy_from_slice(&new_toc_len.to_be_bytes());
    out.extend_from_slice(&new_label);
    Some(out)
}

/// Embed `patch` as a private property on an OMF composition mob (other OMF readers ignore it).
pub(crate) fn embed_omf(bytes: &[u8], patch: &Value) -> Vec<u8> {
    let Some(encoded) = encode_bounded(patch, OMF_MAX_ENCODED) else { return bytes.to_vec() };
    append_bento_property(bytes, &encoded, OMF_PROPERTY).unwrap_or_else(|| bytes.to_vec())
}

/// Remove and decode the extension property of an OMF file.
pub(crate) fn extract_omf(bytes: &[u8]) -> Option<Value> {
    let container = crate::omf::bento::Container::open(bytes).ok()?;
    let cmob = container.object_ids().find(|&object| container.get(object, "OMFI:OOBJ:ObjClass").is_some_and(|value| value.starts_with(b"CMOB")))?;
    let data = container.get(cmob, OMF_PROPERTY)?;
    decode_bytes(&data)
}

/// Embed `patch` as an XML comment just before `closing` (for example `</fcpxml>`).
pub(crate) fn embed_xml(xml: &str, closing: &str, patch: &Value) -> String {
    if patch_is_empty(patch) {
        return xml.to_string();
    }
    let Some(encoded) = encode_patch(patch) else { return xml.to_string() };
    let comment = format!("{XML_PREFIX}{encoded}{XML_SUFFIX}");
    let Some(at) = xml.rfind(closing) else { return xml.to_string() };
    let mut out = String::with_capacity(xml.len() + comment.len() + 1);
    out.push_str(&xml[..at]);
    out.push_str(&comment);
    out.push('\n');
    out.push_str(&xml[at..]);
    out
}

/// Remove the embedded XML extension comment from `text` and decode it.
pub(crate) fn extract_xml(text: &str) -> (String, Option<Value>) {
    let Some(start) = text.find(XML_PREFIX) else { return (text.to_string(), None) };
    let rest = &text[start + XML_PREFIX.len()..];
    let Some(end) = rest.find(XML_SUFFIX) else { return (text.to_string(), None) };
    let patch = decode_patch(&rest[..end]);
    let after = start + XML_PREFIX.len() + end + XML_SUFFIX.len();
    let mut clean = String::with_capacity(text.len() - (after - start));
    clean.push_str(&text[..start]);
    clean.push_str(&text[after..]);
    (clean, patch)
}

/// Append the extension snapshot to an EDL as ignored comment lines.
pub(crate) fn embed_edl(text: &str, patch: &Value) -> String {
    if patch_is_empty(patch) {
        return text.to_string();
    }
    let Some(encoded) = encode_patch(patch) else { return text.to_string() };
    let chunks: Vec<&str> = encoded.as_bytes().chunks(900).filter_map(|chunk| std::str::from_utf8(chunk).ok()).collect();
    let total = chunks.len();
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    for (index, chunk) in chunks.into_iter().enumerate() {
        out.push_str(EDL_PREFIX);
        out.push_str(&format!("{}/{} ", index + 1, total));
        out.push_str(chunk);
        out.push('\n');
    }
    out
}

/// Remove `* FILMCRAFT-EXT` comment lines from an EDL and decode the snapshot.
pub(crate) fn extract_edl(text: &str) -> (String, Option<Value>) {
    let mut clean = String::with_capacity(text.len());
    let mut chunks: Vec<(usize, usize, String)> = Vec::new();
    let mut found = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix(EDL_PREFIX) {
            found = true;
            let mut parts = rest.splitn(2, ' ');
            let header = parts.next().unwrap_or("");
            let payload = parts.next().unwrap_or("");
            if let Some((index, total)) = header.split_once('/')
                && let (Ok(index), Ok(total)) = (index.parse::<usize>(), total.parse::<usize>())
            {
                chunks.push((total, index, payload.to_string()));
            }
        } else {
            clean.push_str(line);
        }
    }
    let patch = found.then(|| {
        chunks.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let joined: String = chunks.into_iter().map(|(_, _, chunk)| chunk).collect();
        decode_patch(&joined)
    });
    (clean, patch.flatten())
}

fn effect_ext(e: &EffectInstance) -> Value {
    let text_interpolation: Vec<&String> =
        e.params.iter().filter(|(_, p)| p.text_interpolation != film::keyframe::TextInterpolation::Hold).map(|(name, _)| name).collect();
    json!({
        "masks": e.masks,
        "post_fader": e.post_fader,
        "essential": e.essential,
        "layer": e.layer,
        "analysis": e.analysis,
        "cursor": e.cursor,
        "text_interpolation": text_interpolation,
    })
}

fn effect_has_ext(e: &EffectInstance) -> bool {
    !e.masks.is_empty()
        || e.post_fader
        || e.essential
        || e.layer.is_some()
        || e.analysis.is_some()
        || e.cursor.is_some()
        || e.params.values().any(|p| p.text_interpolation != film::keyframe::TextInterpolation::Hold)
}

fn marker_has_extra(m: &Marker) -> bool {
    m.custom_color.is_some() || !m.author.is_empty() || !m.url.is_empty()
}

fn markers_extras(markers: &[Marker]) -> Value {
    Value::Array(
        markers
            .iter()
            .enumerate()
            .filter(|(_, marker)| marker_has_extra(marker))
            .map(|(index, marker)| {
                json!({
                    "index": index,
                    "start": marker.start.0,
                    "name": marker.name,
                    "custom_color": marker.custom_color,
                    "author": marker.author,
                    "url": marker.url,
                })
            })
            .collect(),
    )
}

fn effect_patches(effects: &[EffectInstance]) -> Value {
    let mut ordinals: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for effect in effects {
        let ordinal = ordinals.entry(effect.effect.as_str()).or_default();
        let current = *ordinal;
        *ordinal += 1;
        if effect_has_ext(effect) {
            out.push(json!({"id": effect.effect, "ordinal": current, "ext": effect_ext(effect)}));
        }
    }
    Value::Array(out)
}

fn clip_patch(index: usize, clip: &TrackItem) -> Option<Value> {
    let markers = markers_extras(&clip.markers);
    let effects = effect_patches(&clip.effects);
    let has_markers = markers.as_array().is_some_and(|m| !m.is_empty());
    let has_effects = effects.as_array().is_some_and(|e| !e.is_empty());
    (clip.custom_label_color.is_some() || has_markers || has_effects).then(|| {
        json!({
            "index": index,
            "start": clip.start.0,
            "duration": clip.duration.0,
            "name": clip.name,
            "custom_label_color": clip.custom_label_color,
            "markers": markers,
            "effects": effects,
        })
    })
}

fn transition_patch(index: usize, transition: &Transition) -> Option<Value> {
    (transition.progress_start != 0.0 || transition.progress_end != 100.0).then(|| {
        json!({
            "index": index,
            "start": transition.start.0,
            "duration": transition.duration.0,
            "effect": transition.effect.effect,
            "progress_start": transition.progress_start,
            "progress_end": transition.progress_end,
        })
    })
}

fn mix_patch(track: &Track) -> Value {
    let mut mix = serde_json::Map::new();
    if !track.sync_lock {
        mix.insert("sync_lock".into(), json!(false));
    }
    if track.muted {
        mix.insert("muted".into(), json!(true));
    }
    if track.solo {
        mix.insert("solo".into(), json!(true));
    }
    if track.volume_db != 0.0 {
        mix.insert("volume_db".into(), json!(track.volume_db));
    }
    if track.pan != 0.0 {
        mix.insert("pan".into(), json!(track.pan));
    }
    if !track.effects.is_empty() {
        mix.insert("effects".into(), to_json(&track.effects));
    }
    Value::Object(mix)
}

fn track_patch(kind: &str, index: usize, track: &Track) -> Option<Value> {
    let mix = mix_patch(track);
    let clips: Vec<Value> = track.items.iter().enumerate().filter_map(|(i, clip)| clip_patch(i, clip)).collect();
    let transitions: Vec<Value> = track.transitions.iter().enumerate().filter_map(|(i, tr)| transition_patch(i, tr)).collect();
    let has_mix = mix.as_object().is_some_and(|mix| !mix.is_empty());
    if !has_mix && clips.is_empty() && transitions.is_empty() {
        return None;
    }
    Some(json!({
        "kind": kind,
        "index": index,
        "mix": mix,
        "clips": clips,
        "transitions": transitions,
    }))
}

fn sequence_patch(item: &film::ProjectItem, seq: &Sequence) -> Option<Value> {
    let mut tracks: Vec<Value> = seq.video_tracks.iter().enumerate().filter_map(|(i, t)| track_patch("video", i, t)).collect();
    tracks.extend(seq.audio_tracks.iter().enumerate().filter_map(|(i, t)| track_patch("audio", i, t)));
    let markers = markers_extras(&seq.markers);
    let has_markers = markers.as_array().is_some_and(|m| !m.is_empty());
    let composition = seq.composition.as_ref().map(|comp| {
        let mut value = json!({
            "duration": comp.duration.0,
            "background": comp.background,
            "document": comp.document,
        });
        if let Some(linked) = &comp.linked {
            value["linked"] = to_json(linked);
        }
        value
    });
    let has_extra = item.custom_label_color.is_some()
        || seq.master_volume_db != 0.0
        || !seq.master_effects.is_empty()
        || has_markers
        || !tracks.is_empty()
        || composition.is_some();
    has_extra.then(|| {
        let mut out = serde_json::Map::new();
        out.insert("name".into(), json!(item.name));
        if let Some(composition) = composition {
            out.insert("composition".into(), composition);
        }
        if let Some(color) = item.custom_label_color {
            out.insert("custom_label_color".into(), to_json(&color));
        }
        if seq.master_volume_db != 0.0 {
            out.insert("master_volume_db".into(), json!(seq.master_volume_db));
        }
        if !seq.master_effects.is_empty() {
            out.insert("master_effects".into(), to_json(&seq.master_effects));
        }
        if has_markers {
            out.insert("markers".into(), markers);
        }
        if !tracks.is_empty() {
            out.insert("tracks".into(), Value::Array(tracks));
        }
        Value::Object(out)
    })
}

/// Build the extension snapshot of `project`, limited to the sequences reachable from `root`
/// (all sequences when `root` is `None`). Empty extension data yields an empty snapshot that is
/// not embedded in exported files.
pub(crate) fn snapshot(project: &Project, root: Option<ItemId>) -> Value {
    let mut sequence_ids = Vec::new();
    if let Some(root) = root {
        let mut pending = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(item) = project.item(id) else { continue };
            match &item.kind {
                film::ItemKind::Sequence(seq) => {
                    pending.extend(seq.all_tracks().flat_map(|track| track.items.iter().map(|clip| clip.item)));
                    sequence_ids.push(id);
                }
                film::ItemKind::Subclip { parent, .. } => pending.push(*parent),
                _ => {}
            }
        }
    } else {
        sequence_ids.extend(project.items.values().filter(|item| item.as_sequence().is_some()).map(|item| item.id));
    }
    let sequences: Vec<Value> = sequence_ids
        .iter()
        .filter_map(|id| {
            let item = project.item(*id)?;
            let seq = item.as_sequence()?;
            sequence_patch(item, seq)
        })
        .collect();
    let media_items: Vec<Value> = project
        .items
        .values()
        .filter_map(|item| {
            let media = item.as_media()?;
            (item.custom_label_color.is_some() || media.markers.iter().any(marker_has_extra)).then(|| {
                json!({
                    "name": item.name,
                    "custom_label_color": item.custom_label_color,
                    "markers": markers_extras(&media.markers),
                })
            })
        })
        .collect();
    let mut patch = serde_json::Map::new();
    patch.insert("version".into(), json!(VERSION));
    if !project.custom_colors.is_empty() || !project.custom_color_names.is_empty() {
        patch.insert(
            "project".into(),
            json!({
                "custom_colors": to_json(&project.custom_colors),
                "custom_color_names": to_json(&project.custom_color_names),
            }),
        );
    }
    if !sequences.is_empty() {
        patch.insert("sequences".into(), Value::Array(sequences));
    }
    if !media_items.is_empty() {
        patch.insert("media_items".into(), Value::Array(media_items));
    }
    Value::Object(patch)
}

fn find_marker_mut<'a>(markers: &'a mut [Marker], patch: &Value) -> Option<&'a mut Marker> {
    let index = patch.get("index").and_then(Value::as_u64).map(|index| index as usize);
    let start = patch.get("start").and_then(Value::as_i64);
    let name = patch.get("name").and_then(Value::as_str);
    if let Some(index) = index {
        let matches = markers.get(index).is_some_and(|marker| start.is_none_or(|s| marker.start.0 == s) && name.is_none_or(|n| marker.name == n));
        if matches {
            return markers.get_mut(index);
        }
    }
    let (start, name) = (start?, name?);
    markers.iter_mut().find(|marker| marker.start.0 == start && marker.name == name)
}

fn restore_markers(markers: &mut [Marker], patch: Option<&Value>) {
    let Some(entries) = patch.and_then(Value::as_array) else { return };
    for entry in entries {
        let Some(marker) = find_marker_mut(markers, entry) else { continue };
        if let Some(value) = entry.get("custom_color") {
            marker.custom_color = from_json(value).unwrap_or(marker.custom_color);
        }
        if let Some(value) = entry.get("author").and_then(Value::as_str) {
            marker.author = value.to_string();
        }
        if let Some(value) = entry.get("url").and_then(Value::as_str) {
            marker.url = value.to_string();
        }
    }
}

fn apply_effect_ext(effect: &mut EffectInstance, ext: &Value) {
    if let Some(value) = ext.get("masks")
        && let Some(masks) = from_json(value)
    {
        effect.masks = masks;
    }
    if let Some(value) = ext.get("post_fader").and_then(Value::as_bool) {
        effect.post_fader = value;
    }
    if let Some(value) = ext.get("essential").and_then(Value::as_bool) {
        effect.essential = value;
    }
    if let Some(value) = ext.get("layer")
        && let Some(layer) = from_json(value)
    {
        effect.layer = layer;
    }
    if let Some(value) = ext.get("analysis")
        && let Some(analysis) = from_json(value)
    {
        effect.analysis = analysis;
    }
    if let Some(value) = ext.get("cursor")
        && let Some(cursor) = from_json(value)
    {
        effect.cursor = cursor;
    }
    if let Some(names) = ext.get("text_interpolation").and_then(Value::as_array) {
        for (name, param) in effect.params.iter_mut() {
            param.text_interpolation = if names.iter().any(|n| n.as_str() == Some(name.as_str())) {
                film::keyframe::TextInterpolation::Characters
            } else {
                film::keyframe::TextInterpolation::Hold
            };
        }
    }
}

fn restore_clip_effects(clip: &mut TrackItem, patches: Option<&Value>) {
    let Some(entries) = patches.and_then(Value::as_array) else { return };
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Value::as_str) else { continue };
        let ordinal = entry.get("ordinal").and_then(Value::as_u64).unwrap_or(0) as usize;
        let Some(ext) = entry.get("ext") else { continue };
        if let Some(effect) = clip.effects.iter_mut().filter(|effect| effect.effect == id).nth(ordinal) {
            apply_effect_ext(effect, ext);
        }
    }
}

fn restore_clip(clip: &mut TrackItem, patch: &Value) {
    if let Some(value) = patch.get("custom_label_color") {
        clip.custom_label_color = from_json(value).unwrap_or(clip.custom_label_color);
    }
    restore_markers(&mut clip.markers, patch.get("markers"));
    restore_clip_effects(clip, patch.get("effects"));
}

fn restore_track(track: &mut Track, patch: &Value) {
    if let Some(mix) = patch.get("mix") {
        if let Some(value) = mix.get("sync_lock").and_then(Value::as_bool) {
            track.sync_lock = value;
        }
        if let Some(value) = mix.get("muted").and_then(Value::as_bool) {
            track.muted = value;
        }
        if let Some(value) = mix.get("solo").and_then(Value::as_bool) {
            track.solo = value;
        }
        if let Some(value) = mix.get("volume_db").and_then(Value::as_f64).filter(|v| v.is_finite()) {
            track.volume_db = value;
        }
        if let Some(value) = mix.get("pan").and_then(Value::as_f64).filter(|v| v.is_finite()) {
            track.pan = value;
        }
        if let Some(effects) = mix.get("effects").and_then(from_json::<Vec<EffectInstance>>) {
            track.effects = effects;
        }
    }
    if let Some(entries) = patch.get("clips").and_then(Value::as_array) {
        for entry in entries {
            let index = entry.get("index").and_then(Value::as_u64).map(|i| i as usize);
            let start = entry.get("start").and_then(Value::as_i64);
            let duration = entry.get("duration").and_then(Value::as_i64);
            let name = entry.get("name").and_then(Value::as_str);
            let found = index.filter(|i| {
                track.items.get(*i).is_some_and(|clip| {
                    start.is_none_or(|s| clip.start.0 == s) && duration.is_none_or(|d| clip.duration.0 == d) && name.is_none_or(|n| clip.name == n)
                })
            });
            let position = found
                .or_else(|| index.filter(|i| track.items.get(*i).is_some_and(|clip| name.is_none_or(|n| clip.name == n))))
                .or_else(|| {
                    track.items.iter().position(|clip| {
                        start.is_some_and(|s| clip.start.0 == s) && duration.is_some_and(|d| clip.duration.0 == d) && name.is_some_and(|n| clip.name == n)
                    })
                })
                .or_else(|| name.and_then(|name| track.items.iter().position(|clip| clip.name == name)));
            if let Some(clip) = position.and_then(|i| track.items.get_mut(i)) {
                restore_clip(clip, entry);
            }
        }
    }
    if let Some(entries) = patch.get("transitions").and_then(Value::as_array) {
        for entry in entries {
            let index = entry.get("index").and_then(Value::as_u64).map(|i| i as usize);
            let start = entry.get("start").and_then(Value::as_i64);
            let duration = entry.get("duration").and_then(Value::as_i64);
            let effect = entry.get("effect").and_then(Value::as_str);
            let found = index.filter(|i| {
                track.transitions.get(*i).is_some_and(|tr| {
                    start.is_none_or(|s| tr.start.0 == s) && duration.is_none_or(|d| tr.duration.0 == d) && effect.is_none_or(|e| tr.effect.effect == e)
                })
            });
            let position = found
                .or_else(|| index.filter(|i| track.transitions.get(*i).is_some_and(|tr| effect.is_none_or(|e| tr.effect.effect == e))))
                .or_else(|| {
                    track.transitions.iter().position(|tr| {
                        start.is_some_and(|s| tr.start.0 == s) && duration.is_some_and(|d| tr.duration.0 == d) && effect.is_some_and(|e| tr.effect.effect == e)
                    })
                })
                .or_else(|| effect.and_then(|effect| track.transitions.iter().position(|tr| tr.effect.effect == effect)));
            if let Some(transition) = position.and_then(|i| track.transitions.get_mut(i)) {
                if let Some(value) = entry.get("progress_start").and_then(Value::as_f64).filter(|v| v.is_finite()) {
                    transition.progress_start = value;
                }
                if let Some(value) = entry.get("progress_end").and_then(Value::as_f64).filter(|v| v.is_finite()) {
                    transition.progress_end = value;
                }
            }
        }
    }
}

fn restore_sequence(project: &mut Project, seq_id: ItemId, patch: &Value) {
    if let Some(value) = patch.get("custom_label_color")
        && let Some(item) = project.item_mut(seq_id)
    {
        item.custom_label_color = from_json(value).unwrap_or(item.custom_label_color);
    }
    let Some(seq) = project.sequence_mut(seq_id) else { return };
    if let Some(settings) = patch.get("settings").and_then(from_json::<film::SequenceSettings>)
        && settings.validate().is_ok()
    {
        seq.settings = settings;
    }
    if let Some(value) = patch.get("master_volume_db").and_then(Value::as_f64).filter(|v| v.is_finite()) {
        seq.master_volume_db = value;
    }
    if let Some(effects) = patch.get("master_effects").and_then(from_json::<Vec<EffectInstance>>) {
        seq.master_effects = effects;
    }
    restore_markers(&mut seq.markers, patch.get("markers"));
    if let Some(tracks) = patch.get("tracks").and_then(Value::as_array) {
        for track_patch in tracks {
            let kind = track_patch.get("kind").and_then(Value::as_str).unwrap_or("");
            let index = track_patch.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
            let tracks = match kind {
                "video" => &mut seq.video_tracks,
                "audio" => &mut seq.audio_tracks,
                _ => continue,
            };
            if let Some(track) = tracks.get_mut(index) {
                restore_track(track, track_patch);
            }
        }
    }
    if let Some(composition) = patch.get("composition")
        && let (Some(duration), Some(background), Some(document)) = (
            composition.get("duration").and_then(Value::as_i64).filter(|duration| *duration > 0),
            composition.get("background").and_then(|value| {
                let channels = value.as_array()?;
                if channels.len() != 4 {
                    return None;
                }
                let mut out = [0u8; 4];
                for (slot, channel) in out.iter_mut().zip(channels) {
                    *slot = u8::try_from(channel.as_u64()?).ok()?;
                }
                Some(out)
            }),
            composition.get("document").filter(|document| document.is_object()),
        )
    {
        let linked = composition.get("linked").and_then(from_json::<film::LinkedEffectCraftFile>);
        seq.composition = Some(Box::new(film::SequenceComposition { document: document.clone(), background, duration: Tick(duration), linked }));
    }
}

fn restore_palette(project: &mut Project, patch: &Value, report: &mut crate::Report) {
    if let Some(colors) = patch.get("custom_colors").and_then(Value::as_array) {
        let mut overflow = false;
        for color in colors.iter().filter_map(Value::as_str).filter_map(film::HexColor::parse) {
            if project.custom_colors.contains(&color) {
                continue;
            }
            if project.custom_colors.len() >= 64 {
                overflow = true;
                break;
            }
            project.custom_colors.push(color);
        }
        if overflow {
            report.warn("Embedded FilmCraft palettes exceed the 64-color project limit; additional colors were not imported.");
        }
    }
    if let Some(names) = patch.get("custom_color_names").and_then(Value::as_object) {
        for (key, value) in names {
            if let (Some(color), Some(name)) = (film::HexColor::parse(key), value.as_str())
                && project.custom_colors.contains(&color)
                && name.len() <= 128
                && !name.chars().any(char::is_control)
            {
                project.custom_color_names.entry(color).or_insert_with(|| name.to_owned());
            }
        }
    }
}

fn restore_media_items(project: &mut Project, entries: Option<&Value>) {
    let Some(entries) = entries.and_then(Value::as_array) else { return };
    for entry in entries {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        let Some((_, item)) = project.items.iter_mut().find(|(_, item)| item.as_media().is_some() && item.name == name) else { continue };
        if let Some(value) = entry.get("custom_label_color") {
            item.custom_label_color = from_json(value).unwrap_or(item.custom_label_color);
        }
        if let Some(media) = item.as_media_mut() {
            restore_markers(&mut media.markers, entry.get("markers"));
        }
    }
}

/// Restore the extension snapshot into an imported project, matching sequences, tracks, clips,
/// effects, transitions and markers by structure. Unknown or malformed parts are ignored.
pub(crate) fn restore(imported: &mut crate::Imported, patch: &Value, report: &mut crate::Report) {
    if patch.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return;
    }
    let project = &mut imported.project;
    if let Some(meta) = patch.get("project") {
        restore_palette(project, meta, report);
    }
    restore_media_items(project, patch.get("media_items"));
    let mut seq_ids: Vec<ItemId> = project.items.values().filter(|item| item.as_sequence().is_some()).map(|item| item.id).collect();
    seq_ids.sort_by_key(|id| id.0);
    let mut used = BTreeSet::new();
    let Some(patches) = patch.get("sequences").and_then(Value::as_array) else { return };
    for sequence_patch in patches {
        let name = sequence_patch.get("name").and_then(Value::as_str).unwrap_or("");
        let matched = seq_ids
            .iter()
            .copied()
            .find(|id| !used.contains(id) && project.item(*id).is_some_and(|item| item.name == name))
            .or_else(|| seq_ids.iter().copied().find(|id| !used.contains(id)));
        if let Some(id) = matched {
            used.insert(id);
            restore_sequence(project, id, sequence_patch);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{Label, Mask, MaskPath, Param, ParamValue, SequenceSettings, TransitionAlign, TransitionId, find_effect};
    use filmcraft_time::{FrameRate, Tick, TimeRange};

    #[test]
    fn snapshot_restores_effect_transition_track_palette_and_marker_extensions() {
        let rate = FrameRate::FPS_24;
        let mut project = Project::new("Extensions");
        let graphic = project.add_item("Graphic", Label::Iris, film::ItemKind::Graphic { width: 64, height: 36, rate }, None);
        let seq_id = project.new_sequence("Seq", SequenceSettings { width: 64, height: 36, frame_rate: rate, ..Default::default() }, 1, 0, None);
        let (clip_id, item_id) = {
            let item = project.make_track_item(graphic, film::TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
            let clip_id = item.id;
            project.sequence_mut(seq_id).unwrap().video_tracks[0].items.push(item);
            (clip_id, graphic)
        };
        let transition_id = TransitionId(project.alloc_id());
        project.sequence_mut(seq_id).unwrap().video_tracks[0].transitions.push(Transition {
            id: transition_id,
            effect: find_effect("cross_dissolve").unwrap().instance(),
            start: Tick::ZERO,
            duration: rate.tick_of(8),
            from: None,
            to: Some(clip_id),
            align: TransitionAlign::StartAtCut,
            reverse: false,
            progress_start: 25.0,
            progress_end: 75.0,
        });
        {
            let (_, clip) = project.sequence_mut(seq_id).unwrap().find_item_mut(clip_id).unwrap();
            let opacity = clip.effects.iter_mut().find(|effect| effect.effect == "opacity").unwrap();
            opacity.masks.push(Mask::new("Mask (1)", MaskPath::rect(1.0, 2.0, 30.0, 20.0)));
            let mut text = Param::new(ParamValue::Text("Hi".into()));
            text.text_interpolation = film::keyframe::TextInterpolation::Characters;
            opacity.params.insert("text".into(), text);
            clip.custom_label_color = Some(film::HexColor([1, 2, 3]));
        }
        {
            let track = &mut project.sequence_mut(seq_id).unwrap().video_tracks[0];
            track.muted = true;
            track.solo = true;
            track.volume_db = -2.5;
            track.pan = 12.0;
        }
        project.item_mut(seq_id).unwrap().custom_label_color = Some(film::HexColor([4, 5, 6]));
        let marker_id = film::MarkerId(project.alloc_id());
        project.sequence_mut(seq_id).unwrap().markers.push(Marker {
            url: "https://example.com/m".into(),
            author: "Author".into(),
            custom_color: Some(film::HexColor([7, 8, 9])),
            id: marker_id,
            start: rate.tick_of(4),
            duration: Tick::ZERO,
            name: "Marker".into(),
            comment: "note".into(),
            kind: film::MarkerKind::Comment,
            color: Label::Green,
            script: None,
        });
        project.custom_colors.push(film::HexColor([10, 11, 12]));
        project.custom_color_names.insert(film::HexColor([10, 11, 12]), "Palette".into());
        let patch = snapshot(&project, Some(seq_id));

        let mut imported = crate::Imported { project: project.clone(), sequences: vec![seq_id] };
        {
            let item = imported.project.item_mut(seq_id).unwrap();
            item.custom_label_color = None;
            let seq = imported.project.sequence_mut(seq_id).unwrap();
            seq.markers[0].custom_color = None;
            seq.markers[0].author.clear();
            seq.markers[0].url.clear();
            seq.video_tracks[0].muted = false;
            seq.video_tracks[0].solo = false;
            seq.video_tracks[0].volume_db = 0.0;
            seq.video_tracks[0].pan = 0.0;
            seq.video_tracks[0].transitions[0].progress_start = 0.0;
            seq.video_tracks[0].transitions[0].progress_end = 100.0;
            let (_, clip) = seq.find_item_mut(clip_id).unwrap();
            clip.custom_label_color = None;
            let opacity = clip.effects.iter_mut().find(|effect| effect.effect == "opacity").unwrap();
            opacity.masks.clear();
            opacity.params.get_mut("text").unwrap().text_interpolation = film::keyframe::TextInterpolation::Hold;
        }
        imported.project.custom_colors.clear();
        imported.project.custom_color_names.clear();
        restore(&mut imported, &patch, &mut crate::Report::default());
        let restored = imported.project.sequence(seq_id).unwrap();
        assert_eq!(imported.project.item(seq_id).unwrap().custom_label_color, Some(film::HexColor([4, 5, 6])));
        assert_eq!(imported.project.custom_colors, vec![film::HexColor([10, 11, 12])]);
        assert_eq!(imported.project.custom_color_names.get(&film::HexColor([10, 11, 12])).map(String::as_str), Some("Palette"));
        assert_eq!(restored.video_tracks[0].transitions[0].progress_start, 25.0);
        assert_eq!(restored.video_tracks[0].transitions[0].progress_end, 75.0);
        assert!(restored.video_tracks[0].muted && restored.video_tracks[0].solo);
        assert_eq!((restored.video_tracks[0].volume_db, restored.video_tracks[0].pan), (-2.5, 12.0));
        let marker = &restored.markers[0];
        assert_eq!(marker.custom_color, Some(film::HexColor([7, 8, 9])));
        assert_eq!((marker.author.as_str(), marker.url.as_str()), ("Author", "https://example.com/m"));
        let (_, clip) = restored.find_item(clip_id).unwrap();
        assert_eq!(clip.custom_label_color, Some(film::HexColor([1, 2, 3])));
        let opacity = clip.effects.iter().find(|effect| effect.effect == "opacity").unwrap();
        assert_eq!(opacity.masks.len(), 1);
        assert_eq!(opacity.masks[0].name, "Mask (1)");
        assert_eq!(opacity.params["text"].text_interpolation, film::keyframe::TextInterpolation::Characters);
        assert_eq!(restored.find_item(clip_id).unwrap().1.item, item_id);
    }
}
