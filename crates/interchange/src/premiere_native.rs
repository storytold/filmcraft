//! Native `.prproj` open/save: FilmCraft bindings and save policy on top of `craft-prproj` expand/patch/encode.
//! The FilmCraft project comes from `craft-prproj`; this module maps FilmCraft ids and decides which fields to patch.
//! Clean-room from user-owned / hand-written XML. MIT OR Apache-2.0.

use std::collections::{BTreeMap, BTreeSet};

use craft_prproj::{FieldPatch, ObjectKey};
use filmcraft_project::{ClipId, ItemId, ItemKind, MediaRef, Project};
use filmcraft_time::Tick;
use roxmltree::Node;
use serde::{Deserialize, Serialize};

use crate::{Error, Level, Report, Result};

/// Expanded XML size bound (same as `craft_prproj::MAX_DOCUMENT_BYTES`).
pub const MAX_DOCUMENT_BYTES: usize = craft_prproj::MAX_DOCUMENT_BYTES;

fn warning(report: &mut Report, message: impl Into<String>) {
    report.push(Level::Warning, message);
}

fn pr(e: craft_prproj::Error) -> Error {
    Error::Other(e.to_string())
}

/// Expanded Premiere XML kept for open/save.
pub type NativeSource = craft_prproj::Source;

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
    craft_prproj::expand(bytes).map_err(pr)
}

/// Gzip (or plain) bytes for a `.prproj` file from the expanded source.
pub fn encode(source: &NativeSource, gzip: bool) -> Result<Vec<u8>> {
    craft_prproj::encode(source, gzip).map_err(pr)
}

/// Patch mapped timeline and media fields from `project` into `source`. Unmapped Premiere data is left alone and listed in `report`.
pub fn sync_from_project(source: &mut NativeSource, bindings: &NativeBindings, project: &Project, report: &mut Report) -> Result<()> {
    // One parse + object index for the whole Save; patches applied high-to-low so offsets stay valid.
    let doc = roxmltree::Document::parse(source.xml()).map_err(|e| Error::Other(e.to_string()))?;
    let objects = index_xml_objects(&doc);
    let clips = index_project_clips(project);
    let conflicting_clips = conflicting_shared_clip_oids(bindings, &clips);
    let mut warned_shared = BTreeSet::<String>::new();
    let mut pending: Vec<(ObjectKey, String, &'static str, String)> = Vec::new();

    for (clip_id, object_id) in &bindings.track_items {
        let Some(clip) = clips.get(clip_id).copied() else {
            warning(report, format!("Premiere track item {object_id}: FilmCraft clip gone; left unchanged in the project file"));
            continue;
        };
        let end = clip.start + clip.duration;
        pending.push((ObjectKey::Id, object_id.clone(), "Start", clip.start.0.to_string()));
        pending.push((ObjectKey::Id, object_id.clone(), "End", end.0.to_string()));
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
            pending.push((ObjectKey::Id, clip_oid.clone(), "InPoint", clip.source_in.0.to_string()));
            pending.push((ObjectKey::Id, clip_oid.clone(), "OutPoint", source_out.0.to_string()));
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
            pending.push((ObjectKey::Uid, media_uid.clone(), field, path.clone()));
        }
    }
    for (item_id, seq_uid) in &bindings.sequences {
        let Some(item) = project.item(*item_id) else {
            warning(report, format!("Premiere sequence {seq_uid}: FilmCraft sequence gone; left unchanged in the project file"));
            continue;
        };
        let Some(seq) = project.sequence(*item_id) else { continue };
        pending.push((ObjectKey::Uid, seq_uid.clone(), "Name", item.name.clone()));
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
    let patches: Vec<FieldPatch<'_>> = pending.iter().map(|(object, id, field, value)| FieldPatch { object: *object, id, field, value }).collect();
    let patched = craft_prproj::apply_patches(source, &patches).map_err(pr)?;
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
    Ok(names.iter().all(|name| again.xml().contains(&format!("<{name}"))))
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
    let doc = roxmltree::Document::parse(source.xml()).ok()?;
    let objects = index_xml_objects(&doc);
    let item = object_node(&objects, "ObjectID", track_item_object_id)?;
    let sub_ref = item.descendants().find(|n| n.is_element() && n.tag_name().name() == "SubClip").and_then(|n| n.attribute("ObjectRef"))?;
    let sub_node = object_node(&objects, "ObjectID", sub_ref)?;
    sub_node.descendants().find(|n| n.is_element() && n.tag_name().name() == "Clip").and_then(|n| n.attribute("ObjectRef")).map(str::to_string)
}

/// Expand bytes and build save bindings from a `craft-prproj` document beside the FilmCraft project from the same open.
pub fn bindings_for_bytes(bytes: &[u8], project: &Project, base_dir: Option<&str>) -> Result<(NativeSource, NativeBindings)> {
    let source = expand(bytes)?;
    let mut report = craft_prproj::Report::default();
    let document = craft_prproj::read(bytes, base_dir, &mut report).map_err(|e| Error::Other(e.to_string()))?;
    let bindings = bindings_from_open(&document, project, &source)?;
    Ok((source, bindings))
}

/// Build save bindings by walking a `craft-prproj` document beside the FilmCraft project from the same open.
/// Matches Premiere sequences to FilmCraft sequence items by name (first unused match wins).
pub fn bindings_from_open(document: &craft_prproj::Document, project: &Project, source: &NativeSource) -> Result<NativeBindings> {
    let mut bindings = NativeBindings::default();
    let xml = roxmltree::Document::parse(source.xml()).map_err(|e| Error::Other(e.to_string()))?;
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
        assert!(source.xml().contains("OrphanCustom"));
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
        assert!(source.xml().contains("<Name>Renamed</Name>"), "{}", source.xml());
        assert!(source.xml().contains("OrphanCustom"));
    }
}
