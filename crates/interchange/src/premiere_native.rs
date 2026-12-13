//! Native `.prproj` open/save: keep the expanded Premiere XML for round-trip, patch mapped fields, gzip on write.
//! The FilmCraft project comes from `craft-prproj`; this module retains XML and ObjectID bindings for Save.
//! Clean-room from user-owned / hand-written XML. MIT OR Apache-2.0.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use filmcraft_project::{ClipId, ItemId, ItemKind, MediaRef, Project};
use filmcraft_time::Tick;
use flate2::Compression;
use flate2::write::GzEncoder;
use roxmltree::Node;
use serde::{Deserialize, Serialize};

use crate::{Error, Level, Report, Result};

/// Expanded XML size bound (same order as `craft_prproj::MAX_DOCUMENT_BYTES`).
pub const MAX_DOCUMENT_BYTES: usize = 512 * 1024 * 1024;

fn warning(report: &mut Report, message: impl Into<String>) {
    report.push(Level::Warning, message);
}

/// Expanded Premiere XML kept for open/save. Unmodeled siblings stay in the text across patches.
#[derive(Clone, Debug)]
pub struct NativeSource {
    /// UTF-8 PremiereData document (never gzip here).
    pub xml: String,
}

/// FilmCraft timing recorded at import / after a successful native Save.
/// Premiere can keep an independent OutPoint; FilmCraft only stores source-in + duration + speed.
/// Save leaves InPoint/OutPoint alone while these still match the live clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipTimingBaseline {
    pub source_in: Tick,
    pub duration: Tick,
    pub speed: f64,
}

/// Maps FilmCraft ids to Premiere ObjectID / ObjectUID strings so Save can patch the XML.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NativeBindings {
    /// Timeline clip → ClipTrackItem ObjectID (`Start` / `End`).
    pub track_items: BTreeMap<ClipId, String>,
    /// Timeline clip → VideoClip / AudioClip ObjectID (`InPoint` / `OutPoint`).
    pub clips: BTreeMap<ClipId, String>,
    /// Media project item → every Media ObjectUID that resolved to it (`FilePath` / `ActualMediaFilePath`).
    /// Two Premiere Media elements can share one file path and one FilmCraft item; Save must patch each UID.
    pub media: BTreeMap<ItemId, Vec<String>>,
    /// Sequence project item → Sequence ObjectUID.
    pub sequences: BTreeMap<ItemId, String>,
    /// Per-clip FilmCraft timing at import (or last adopted Save); gates InPoint/OutPoint rewrites.
    pub clip_timing: BTreeMap<ClipId, ClipTimingBaseline>,
}

/// Gunzip or accept plain XML with the same bounds as `craft-prproj` read.
pub fn expand(bytes: &[u8]) -> Result<NativeSource> {
    let xml = expand_xml(bytes)?;
    Ok(NativeSource { xml })
}

/// Gzip (or plain) bytes for a `.prproj` file from the expanded source.
pub fn encode(source: &NativeSource, gzip: bool) -> Result<Vec<u8>> {
    if source.xml.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::Other("project exceeds 512 MiB limit".into()));
    }
    if !gzip {
        return Ok(source.xml.as_bytes().to_vec());
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(source.xml.as_bytes()).map_err(|e| Error::Other(format!("gzip: {e}")))?;
    encoder.finish().map_err(|e| Error::Other(format!("gzip: {e}")))
}

/// Patch mapped timeline and media fields from `project` into `source`. Unmapped Premiere data is left alone and listed in `report`.
pub fn sync_from_project(source: &mut NativeSource, bindings: &NativeBindings, project: &Project, report: &mut Report) -> Result<()> {
    // One parse + object index for the whole Save; patches applied high-to-low so offsets stay valid.
    let doc = roxmltree::Document::parse(&source.xml).map_err(|e| Error::Other(e.to_string()))?;
    let objects = index_xml_objects(&doc);
    let clips = index_project_clips(project);
    let conflicting_clips = conflicting_shared_clip_oids(bindings, &clips);
    let mut warned_shared = BTreeSet::<String>::new();
    // Deduped by byte range: last queued value for a range wins (agreeing shared clips write the same text).
    let mut patches: BTreeMap<(usize, usize), String> = BTreeMap::new();

    for (clip_id, object_id) in &bindings.track_items {
        let Some(clip) = clips.get(clip_id).copied() else {
            warning(report, format!("Premiere track item {object_id}: FilmCraft clip gone; left unchanged in the project file"));
            continue;
        };
        let end = clip.start + clip.duration;
        queue_field_patch(&source.xml, &objects, "ObjectID", object_id, "Start", &clip.start.0.to_string(), &mut patches)?;
        queue_field_patch(&source.xml, &objects, "ObjectID", object_id, "End", &end.0.to_string(), &mut patches)?;
        if let Some(clip_oid) = bindings.clips.get(clip_id) {
            if conflicting_clips.contains(clip_oid) {
                if warned_shared.insert(clip_oid.clone()) {
                    let names = shared_clip_labels(bindings, &clips, clip_oid);
                    warning(
                        report,
                        format!("{}: shared Premiere clip object {clip_oid} has disagreeing source ranges; InPoint/OutPoint left unchanged", names.join(", ")),
                    );
                }
                continue;
            }
            // Leave Premiere's independent OutPoint alone until FilmCraft timing changes (#5236 P1).
            if bindings.clip_timing.get(clip_id).is_some_and(|b| b.source_in == clip.source_in && b.duration == clip.duration && b.speed == clip.speed) {
                continue;
            }
            let source_out = source_out_ticks(clip);
            queue_field_patch(&source.xml, &objects, "ObjectID", clip_oid, "InPoint", &clip.source_in.0.to_string(), &mut patches)?;
            queue_field_patch(&source.xml, &objects, "ObjectID", clip_oid, "OutPoint", &source_out.0.to_string(), &mut patches)?;
        }
    }
    for (item_id, media_uids) in &bindings.media {
        let Some(item) = project.item(*item_id) else {
            for media_uid in media_uids {
                warning(report, format!("Premiere media {media_uid}: FilmCraft item gone; left unchanged in the project file"));
            }
            continue;
        };
        let ItemKind::Media(media) = &item.kind else { continue };
        let MediaRef::File { path } = &media.media else { continue };
        // Unresolved import placeholders must not overwrite empty Premiere FilePath elements.
        if path.starts_with("__missing_premiere__/") {
            continue;
        }
        for media_uid in media_uids {
            let field = if object_has_child(&objects, "ObjectUID", media_uid, "ActualMediaFilePath") { "ActualMediaFilePath" } else { "FilePath" };
            queue_field_patch(&source.xml, &objects, "ObjectUID", media_uid, field, path, &mut patches)?;
        }
    }
    for (item_id, seq_uid) in &bindings.sequences {
        let Some(item) = project.item(*item_id) else {
            warning(report, format!("Premiere sequence {seq_uid}: FilmCraft sequence gone; left unchanged in the project file"));
            continue;
        };
        let Some(seq) = project.sequence(*item_id) else { continue };
        queue_field_patch(&source.xml, &objects, "ObjectUID", seq_uid, "Name", &item.name, &mut patches)?;
        if seq.settings.width != 0 && seq.settings.height != 0 {
            warning(
                report,
                format!(
                    "{}: sequence frame size {}x{} is not rewritten into Premiere track-group FrameRect yet",
                    item.name, seq.settings.width, seq.settings.height
                ),
            );
        }
    }
    // Sequences / clips added in FilmCraft have no Premiere ObjectUID/ObjectID: name them so Save does not look clean.
    for item in project.sequences() {
        if !bindings.sequences.contains_key(&item.id) {
            warning(report, format!("{}: sequence has no Premiere binding; not written to the project file", item.name));
        }
        let Some(seq) = item.as_sequence() else { continue };
        for track in seq.video_tracks.iter().chain(seq.audio_tracks.iter()) {
            for clip in &track.items {
                if bindings.track_items.contains_key(&clip.id) {
                    continue;
                }
                let clip_label = if clip.name.is_empty() { "unnamed clip" } else { clip.name.as_str() };
                warning(report, format!("{clip_label} in {}: clip has no Premiere binding; not written to the project file", item.name));
            }
        }
    }
    let patched = apply_patches_descending(&mut source.xml, patches);
    warning(
        report,
        format!("Premiere project save updated {patched} mapped field(s); effects, transitions, bins and other unmapped Premiere data were left as opened"),
    );
    Ok(())
}

/// Whether a round-trip of expand → encode(gzip) → expand keeps element names under PremiereData (unknown siblings included).
pub fn retains_unknown_elements(bytes: &[u8], names: &[&str]) -> Result<bool> {
    let source = expand(bytes)?;
    let encoded = encode(&source, true)?;
    let again = expand(&encoded)?;
    Ok(names.iter().all(|name| again.xml.contains(&format!("<{name}"))))
}

fn expand_xml(bytes: &[u8]) -> Result<String> {
    let (limit, message) = input_limit(bytes);
    if bytes.len() > limit {
        return Err(Error::Other(message.into()));
    }
    let expanded = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut expanded = Vec::new();
        use std::io::Read;
        flate2::read::MultiGzDecoder::new(bytes)
            .take(MAX_DOCUMENT_BYTES as u64 + 1)
            .read_to_end(&mut expanded)
            .map_err(|e| Error::Other(format!("gzip: {e}")))?;
        if expanded.len() > MAX_DOCUMENT_BYTES {
            return Err(Error::Other("expanded project exceeds 512 MiB limit".into()));
        }
        expanded
    } else {
        bytes.to_vec()
    };
    String::from_utf8(expanded).map_err(|e| Error::Other(e.to_string()))
}

fn input_limit(header: &[u8]) -> (usize, &'static str) {
    if header.starts_with(&[0x1f, 0x8b]) {
        (64 * 1024 * 1024, "compressed project exceeds 64 MiB input limit")
    } else {
        (MAX_DOCUMENT_BYTES, "project exceeds 512 MiB input limit")
    }
}

fn index_project_clips(project: &Project) -> BTreeMap<ClipId, &filmcraft_project::TrackItem> {
    let mut clips = BTreeMap::new();
    for item in project.items.values() {
        let ItemKind::Sequence(seq) = &item.kind else { continue };
        for track in seq.video_tracks.iter().chain(seq.audio_tracks.iter()) {
            for clip in &track.items {
                clips.insert(clip.id, clip);
            }
        }
    }
    clips
}

/// First element with each ObjectID / ObjectUID (same “first match” rule as a linear scan).
struct XmlObjects<'a, 'input> {
    by_id: BTreeMap<&'a str, Node<'a, 'input>>,
    by_uid: BTreeMap<&'a str, Node<'a, 'input>>,
}

fn index_xml_objects<'a, 'input>(doc: &'a roxmltree::Document<'input>) -> XmlObjects<'a, 'input> {
    let mut by_id = BTreeMap::new();
    let mut by_uid = BTreeMap::new();
    for node in doc.descendants().filter(Node::is_element) {
        if let Some(id) = node.attribute("ObjectID") {
            by_id.entry(id).or_insert(node);
        }
        if let Some(uid) = node.attribute("ObjectUID") {
            by_uid.entry(uid).or_insert(node);
        }
    }
    XmlObjects { by_id, by_uid }
}

fn object_node<'a, 'input>(objects: &XmlObjects<'a, 'input>, attr: &str, id: &str) -> Option<Node<'a, 'input>> {
    match attr {
        "ObjectID" => objects.by_id.get(id).copied(),
        "ObjectUID" => objects.by_uid.get(id).copied(),
        _ => None,
    }
}

fn object_has_child(objects: &XmlObjects<'_, '_>, attr: &str, id: &str, field: &str) -> bool {
    object_node(objects, attr, id).is_some_and(|object| object.descendants().any(|n| n.is_element() && n.tag_name().name() == field))
}

fn queue_field_patch(
    xml: &str,
    objects: &XmlObjects<'_, '_>,
    attr: &str,
    id: &str,
    field: &str,
    value: &str,
    patches: &mut BTreeMap<(usize, usize), String>,
) -> Result<()> {
    let Some(object) = object_node(objects, attr, id) else { return Ok(()) };
    let Some(node) = object.descendants().find(|n| n.is_element() && n.tag_name().name() == field) else {
        return Ok(());
    };
    if let Some((range, replacement)) = text_patch(xml, node, value)? {
        patches.insert((range.start, range.end), replacement);
    }
    Ok(())
}

/// Apply collected text replacements from high offset to low so earlier edits do not shift later ranges.
fn apply_patches_descending(xml: &mut String, patches: BTreeMap<(usize, usize), String>) -> usize {
    let mut list: Vec<_> = patches.into_iter().map(|((start, end), text)| (start..end, text)).collect();
    list.sort_by(|a, b| b.0.start.cmp(&a.0.start).then(b.0.end.cmp(&a.0.end)));
    let mut applied = 0usize;
    let mut next_safe = usize::MAX;
    for (range, replacement) in list {
        if range.end > next_safe {
            continue;
        }
        next_safe = range.start;
        xml.replace_range(range, &replacement);
        applied += 1;
    }
    applied
}

fn source_out_ticks(clip: &filmcraft_project::TrackItem) -> Tick {
    let span = (clip.duration.0 as f64 * clip.speed.abs()).round() as i64;
    Tick(clip.source_in.0.saturating_add(span.max(0)))
}

/// Premiere Clip ObjectIDs bound to more than one timeline item with different source ranges.
fn conflicting_shared_clip_oids(bindings: &NativeBindings, clips: &BTreeMap<ClipId, &filmcraft_project::TrackItem>) -> BTreeSet<String> {
    let mut ranges: BTreeMap<&str, Vec<(Tick, Tick)>> = BTreeMap::new();
    for (clip_id, oid) in &bindings.clips {
        let Some(clip) = clips.get(clip_id).copied() else { continue };
        ranges.entry(oid.as_str()).or_default().push((clip.source_in, source_out_ticks(clip)));
    }
    ranges
        .into_iter()
        .filter_map(|(oid, rs)| {
            let disagree = rs.len() > 1 && rs.windows(2).any(|w| w[0] != w[1]);
            disagree.then(|| oid.to_string())
        })
        .collect()
}

/// Display names for FilmCraft clips that share `clip_oid` (for save warnings).
fn shared_clip_labels(bindings: &NativeBindings, clips: &BTreeMap<ClipId, &filmcraft_project::TrackItem>, clip_oid: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (clip_id, oid) in &bindings.clips {
        if oid != clip_oid {
            continue;
        }
        let label = clips.get(clip_id).map(|c| if c.name.is_empty() { "unnamed clip".into() } else { c.name.clone() }).unwrap_or_else(|| "missing clip".into());
        if !names.contains(&label) {
            names.push(label);
        }
    }
    names
}

/// Replace the text of the first descendant element named `field` under the object with `attr`=`id`.
#[cfg(test)]
fn set_field(xml: &mut String, attr: &str, id: &str, field: &str, value: &str) -> Result<bool> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| Error::Other(e.to_string()))?;
    let objects = index_xml_objects(&doc);
    let mut patches = BTreeMap::new();
    queue_field_patch(xml, &objects, attr, id, field, value, &mut patches)?;
    Ok(apply_patches_descending(xml, patches) > 0)
}

/// Compute a replacement for an element's text without mutating `xml` yet.
fn text_patch(xml: &str, node: Node<'_, '_>, value: &str) -> Result<Option<(std::ops::Range<usize>, String)>> {
    let range = node.range();
    let slice = &xml[range.clone()];
    let name = node.tag_name().name();
    let open_end = open_tag_end(slice, name)?;
    let close = format!("</{name}>");
    let escaped = escape_text(value);
    let Some(close_at) = slice.rfind(&close) else {
        // Self-closing: keep attributes from the original open tag (`<Name vendorFlag="keep"/>`).
        let open = &slice[..open_end];
        let open_prefix = open.trim_end_matches('>').trim_end_matches('/').trim_end();
        return Ok(Some((range, format!("{open_prefix}>{escaped}</{name}>"))));
    };
    if close_at < open_end {
        return Err(Error::Other(format!("malformed <{name}>")));
    }
    let from = range.start + open_end;
    let to = range.start + close_at;
    if xml[from..to] == *escaped {
        return Ok(None);
    }
    Ok(Some((from..to, escaped)))
}

/// Index just past the opening tag's `>`, ignoring `>` inside quoted attribute values (`hint="a>b"`).
fn open_tag_end(slice: &str, name: &str) -> Result<usize> {
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] != b'<' {
        i += 1;
    }
    if i >= bytes.len() {
        return Err(Error::Other(format!("malformed <{name}>")));
    }
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Ok(i + 1),
            _ => {}
        }
        i += 1;
    }
    Err(Error::Other(format!("malformed <{name}>")))
}

fn escape_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            c => o.push(c),
        }
    }
    o
}

/// Record FilmCraft ↔ Premiere ids while building the import.
impl NativeBindings {
    pub fn note_sequence(&mut self, item: ItemId, object_uid: &str) {
        if !object_uid.is_empty() {
            self.sequences.insert(item, object_uid.to_string());
        }
    }

    pub fn note_track_item(&mut self, clip: ClipId, track_item_object_id: &str, clip_object_id: Option<&str>) {
        if !track_item_object_id.is_empty() {
            self.track_items.insert(clip, track_item_object_id.to_string());
        }
        if let Some(id) = clip_object_id.filter(|s| !s.is_empty()) {
            self.clips.insert(clip, id.to_string());
        }
    }

    /// Record FilmCraft timing so Save can leave Premiere InPoint/OutPoint alone until it changes.
    pub fn note_clip_timing(&mut self, clip: ClipId, source_in: Tick, duration: Tick, speed: f64) {
        self.clip_timing.insert(clip, ClipTimingBaseline { source_in, duration, speed });
    }

    /// After a successful native Save, treat the current FilmCraft timing as the new baseline.
    pub fn refresh_clip_timing_baselines(&mut self, project: &Project) {
        let clips = index_project_clips(project);
        let ids: Vec<ClipId> = self.track_items.keys().copied().collect();
        self.clip_timing.clear();
        for clip_id in ids {
            let Some(clip) = clips.get(&clip_id).copied() else { continue };
            self.note_clip_timing(clip_id, clip.source_in, clip.duration, clip.speed);
        }
    }

    pub fn note_media(&mut self, item: ItemId, media_uid: &str) {
        if media_uid.is_empty() {
            return;
        }
        let uids = self.media.entry(item).or_default();
        if !uids.iter().any(|u| u == media_uid) {
            uids.push(media_uid.to_string());
        }
    }
}

/// Resolve a ClipTrackItem ObjectID to its VideoClip/AudioClip ObjectID via SubClip → Clip.
pub fn clip_object_id_from_xml(source: &NativeSource, track_item_object_id: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(&source.xml).ok()?;
    let objects = index_xml_objects(&doc);
    let item = object_node(&objects, "ObjectID", track_item_object_id)?;
    let sub_ref = item.descendants().find(|n| n.is_element() && n.tag_name().name() == "SubClip").and_then(|n| n.attribute("ObjectRef"))?;
    let sub_node = object_node(&objects, "ObjectID", sub_ref)?;
    sub_node.descendants().find(|n| n.is_element() && n.tag_name().name() == "Clip").and_then(|n| n.attribute("ObjectRef")).map(str::to_string)
}

/// Expand bytes and build save bindings from a `craft-prproj` document beside the FilmCraft project from the same open.
pub fn bindings_for_bytes(bytes: &[u8], project: &Project, base_dir: Option<&str>) -> Result<(NativeSource, NativeBindings)> {
    let source = expand(bytes)?;
    let mut report = craft_timeline::Report::default();
    let document = craft_prproj::read(bytes, base_dir, &mut report).map_err(|e| Error::Other(e.to_string()))?;
    let bindings = bindings_from_open(&document, project, &source)?;
    Ok((source, bindings))
}

/// Build save bindings by walking a `craft-prproj` document beside the FilmCraft project from the same open.
/// Matches Premiere sequences to FilmCraft sequence items by name (first unused match wins).
pub fn bindings_from_open(document: &craft_prproj::Document, project: &Project, source: &NativeSource) -> Result<NativeBindings> {
    let mut bindings = NativeBindings::default();
    let xml = roxmltree::Document::parse(&source.xml).map_err(|e| Error::Other(e.to_string()))?;
    let objects = index_xml_objects(&xml);
    let mut used = BTreeSet::<ItemId>::new();
    for pr_seq in &document.sequences {
        let Some(fc_item) = project.items.values().find(|i| i.as_sequence().is_some() && i.name == pr_seq.name && !used.contains(&i.id)) else {
            continue;
        };
        used.insert(fc_item.id);
        bindings.note_sequence(fc_item.id, &pr_seq.object_uid);
        let Some(fc_seq) = fc_item.as_sequence() else { continue };
        let mut pr_video: Vec<_> = pr_seq.tracks.iter().filter(|t| t.kind == "video").collect();
        pr_video.sort_by_key(|t| t.index);
        let mut pr_audio: Vec<_> = pr_seq.tracks.iter().filter(|t| t.kind == "audio").collect();
        pr_audio.sort_by_key(|t| t.index);
        for (ti, pr_track) in pr_video.iter().enumerate() {
            let Some(fc_track) = fc_seq.video_tracks.get(ti) else { continue };
            bind_track_items(&mut bindings, &objects, pr_track, fc_track);
        }
        for (ti, pr_track) in pr_audio.iter().enumerate() {
            let Some(fc_track) = fc_seq.audio_tracks.get(ti) else { continue };
            bind_track_items(&mut bindings, &objects, pr_track, fc_track);
        }
    }
    bind_media_by_path(&mut bindings, project, &objects);
    Ok(bindings)
}

fn bind_track_items(bindings: &mut NativeBindings, objects: &XmlObjects<'_, '_>, pr_track: &craft_prproj::Track, fc_track: &filmcraft_project::Track) {
    for (ci, pr_item) in pr_track.items.iter().enumerate() {
        let Some(clip) = fc_track.items.get(ci) else { continue };
        let clip_oid = object_node(objects, "ObjectID", &pr_item.object_id).and_then(|item| {
            let sub_ref = item.descendants().find(|n| n.is_element() && n.tag_name().name() == "SubClip").and_then(|n| n.attribute("ObjectRef"))?;
            let sub = object_node(objects, "ObjectID", sub_ref)?;
            sub.descendants().find(|n| n.is_element() && n.tag_name().name() == "Clip").and_then(|n| n.attribute("ObjectRef")).map(str::to_string)
        });
        bindings.note_track_item(clip.id, &pr_item.object_id, clip_oid.as_deref());
        bindings.note_clip_timing(clip.id, clip.source_in, clip.duration, clip.speed);
    }
}

fn bind_media_by_path(bindings: &mut NativeBindings, project: &Project, objects: &XmlObjects<'_, '_>) {
    let mut path_to_uids: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in objects.by_uid.values().chain(objects.by_id.values()) {
        if node.tag_name().name() != "Media" {
            continue;
        }
        let uid = node.attribute("ObjectUID").or_else(|| node.attribute("ObjectID")).unwrap_or("");
        if uid.is_empty() {
            continue;
        }
        let path = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "ActualMediaFilePath")
            .and_then(|n| n.text())
            .or_else(|| node.children().find(|n| n.is_element() && n.tag_name().name() == "FilePath").and_then(|n| n.text()))
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let Some(path) = path else { continue };
        path_to_uids.entry(path.to_string()).or_default().push(uid.to_string());
    }
    for item in project.items.values() {
        let ItemKind::Media(media) = &item.kind else { continue };
        let MediaRef::File { path } = &media.media else { continue };
        if let Some(uids) = path_to_uids.get(path) {
            for uid in uids {
                bindings.note_media(item.id, uid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> &'static str {
        r#"<PremiereData>
<Sequence ObjectUID="parent"><Name>Parent</Name><TrackGroups><TrackGroup><Second ObjectRef="group"/></TrackGroup></TrackGroups></Sequence>
<VideoTrackGroup ObjectID="group"><TrackGroup><FrameRate>8467200000</FrameRate><Tracks><Track ObjectURef="track"/></Tracks></TrackGroup></VideoTrackGroup>
<VideoClipTrack ObjectUID="track"><ClipTrack><Track><Index>0</Index></Track><ClipItems><TrackItems><TrackItem ObjectRef="one"/></TrackItems></ClipItems></ClipTrack></VideoClipTrack>
<VideoClipTrackItem ObjectID="one"><ClipTrackItem><TrackItem><Start>0</Start><End>254016000000</End></TrackItem><SubClip ObjectRef="sub-one"/></ClipTrackItem></VideoClipTrackItem>
<SubClip ObjectID="sub-one"><Name>FIRST.MOV</Name><Clip ObjectRef="clip-one"/></SubClip>
<VideoClip ObjectID="clip-one"><Clip><InPoint>0</InPoint><OutPoint>254016000000</OutPoint><PlaybackSpeed>1</PlaybackSpeed><Source ObjectRef="source-one"/></Clip></VideoClip>
<VideoMediaSource ObjectID="source-one"><MediaSource><Media ObjectURef="media-one"/></MediaSource></VideoMediaSource>
<Media ObjectUID="media-one"><Title>first.mov</Title><FilePath>first.mov</FilePath></Media>
<OrphanCustom ObjectUID="keep-me"><Payload>unmodeled</Payload></OrphanCustom>
</PremiereData>"#
    }

    #[test]
    fn gzip_round_trip_keeps_unknown_elements() {
        let source = expand(fixture().as_bytes()).unwrap();
        let gz = encode(&source, true).unwrap();
        assert!(gz.starts_with(&[0x1f, 0x8b]));
        assert!(retains_unknown_elements(&gz, &["OrphanCustom", "Sequence", "Media"]).unwrap());
    }

    #[test]
    fn patch_start_end_and_media_path_keeps_unknown_siblings() {
        let mut source = expand(fixture().as_bytes()).unwrap();
        assert!(set_field(&mut source.xml, "ObjectID", "one", "Start", "100").unwrap());
        assert!(set_field(&mut source.xml, "ObjectID", "one", "End", "200").unwrap());
        assert!(set_field(&mut source.xml, "ObjectUID", "media-one", "FilePath", "relocated.mov").unwrap());
        assert!(source.xml.contains("<Start>100</Start>") && source.xml.contains("<End>200</End>"));
        assert!(source.xml.contains("<FilePath>relocated.mov</FilePath>"));
        assert!(source.xml.contains("OrphanCustom") && source.xml.contains("unmodeled"));
        assert_eq!(clip_object_id_from_xml(&source, "one").as_deref(), Some("clip-one"));
    }

    #[test]
    fn text_patch_ignores_greater_than_inside_quoted_attributes() {
        // A naive find('>') would cut at hint="a>b" and leave an unterminated attribute.
        let xml = r#"<PremiereData><Sequence ObjectUID="s"><Name hint="a>b">Parent</Name></Sequence></PremiereData>"#;
        let mut source = NativeSource { xml: xml.into() };
        assert!(set_field(&mut source.xml, "ObjectUID", "s", "Name", "Renamed").unwrap());
        assert!(source.xml.contains(r#"<Name hint="a>b">Renamed</Name>"#), "{}", source.xml);
        assert!(roxmltree::Document::parse(&source.xml).is_ok(), "patched XML must still parse");
        assert_eq!(open_tag_end(r#"<Name hint='x>y'>T</Name>"#, "Name").unwrap(), r#"<Name hint='x>y'>"#.len());
    }

    #[test]
    fn text_patch_keeps_attributes_when_expanding_self_closing_fields() {
        let xml = r#"<PremiereData><Sequence ObjectUID="s"><Name vendorFlag="keep"/></Sequence></PremiereData>"#;
        let mut source = NativeSource { xml: xml.into() };
        assert!(set_field(&mut source.xml, "ObjectUID", "s", "Name", "Renamed").unwrap());
        assert!(source.xml.contains(r#"<Name vendorFlag="keep">Renamed</Name>"#), "{}", source.xml);
    }

    #[test]
    fn open_bindings_sync_clip_start_through_encode() {
        use crate::{Format, ImportOptions};
        let bytes = fixture().as_bytes();
        let mut report = Report::default();
        let (imported, _) = crate::import_with(bytes, Format::Prproj, &ImportOptions::default()).unwrap();
        let (mut source, bindings) = bindings_for_bytes(bytes, &imported.project, None).unwrap();
        assert!(!bindings.track_items.is_empty());
        let mut project = imported.project;
        {
            let seq = project.sequence_mut(imported.sequences[0]).unwrap();
            seq.video_tracks[0].items[0].start = Tick(50);
            seq.video_tracks[0].items[0].duration = Tick(150);
        }
        sync_from_project(&mut source, &bindings, &project, &mut report).unwrap();
        let encoded = encode(&source, true).unwrap();
        let (imported2, _) = crate::import_with(&encoded, Format::Prproj, &ImportOptions::default()).unwrap();
        let seq2 = imported2.project.sequence(imported2.sequences[0]).unwrap();
        assert_eq!(seq2.video_tracks[0].items[0].start, Tick(50));
        assert_eq!(seq2.video_tracks[0].items[0].duration, Tick(150));
        assert!(source.xml.contains("OrphanCustom"));
    }

    #[test]
    fn sync_renames_bound_sequence_without_import_into() {
        let mut project = Project::new("test");
        let seq = project.new_sequence("Parent", Default::default(), 1, 0, None);
        let mut bindings = NativeBindings::default();
        bindings.note_sequence(seq, "parent");
        {
            let item = project.item_mut(seq).unwrap();
            item.name = "Renamed".into();
        }
        let mut source = expand(fixture().as_bytes()).unwrap();
        let mut report = Report::default();
        sync_from_project(&mut source, &bindings, &project, &mut report).unwrap();
        assert!(source.xml.contains("<Name>Renamed</Name>"), "{}", source.xml);
        assert!(source.xml.contains("OrphanCustom"));
    }
}
