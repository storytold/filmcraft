//! Premiere Pro project (`.prproj`) export: gzip-compressed `PremiereData` XML.
//!
//! The writer is clean-room, built from the reader's format notes
//! (`craft-prproj`'s `docs/prproj-format.md`) and the synthetic XML fixtures of its tests; it was
//! not derived from Adobe application code or documentation. What FilmCraft has no Premiere
//! equivalent for (shape layers, effects outside the supported list, masks, reversed clips,
//! clip-level markers, custom label colours, search bins, scripts) is named in the export report
//! instead of being dropped silently.
//!
//! The output is meant to be read by Premiere Pro and by `craft-prproj` (which FilmCraft uses to
//! open `.prproj` files). The common project shape is written: project panel bins, media,
//! sequences, subclips, adjustment layers and graphic clips; video and audio tracks; clips with
//! source ranges, speed, links and labels; transitions; sequence and media markers; captions;
//! Motion, Opacity and blend modes, intrinsic audio levels, scalar Lumetri controls and the common
//! built-in effects listed in [`crate::prproj_extra`], including text layers with their Source Text
//! styling, per-character style ranges, and their transform parameters and keyframes.
//! Every sequence, track and item is a root-level object referenced by `ObjectID` or
//! `ObjectUID`, as Premiere stores them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use filmcraft_media::Generator;
use filmcraft_project::{
    ClipId, EffectInstance, ItemId, ItemKind, Keyframe, Label, Marker, MarkerKind, MediaRef, ParamValue, Project, Sequence, SequenceSettings, Track, TrackItem,
    TrackKind, Transition, find_effect,
};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use crate::ExportOptions;
use crate::prproj_extra::{color_to_premiere, float_to_premiere, interp_code, match_name_for, param_id_for, premiere_blend_from_film};

/// Export the whole project as a `.prproj` document (gzip-compressed XML bytes).
pub fn export_project(project: &Project, opts: &ExportOptions, report: &mut crate::Report) -> crate::Result<Vec<u8>> {
    let mut w = Writer::new(project, opts, report);
    let xml = w.write()?;
    let patch = crate::ext_patch::snapshot(project, None);
    let xml = crate::ext_patch::embed_xml(&xml, "</PremiereData>", &patch);
    gzip(xml.as_bytes())
}

/// Export one sequence and the items it uses as a `.prproj` document.
pub fn export_sequence(project: &Project, sequence: ItemId, opts: &ExportOptions, report: &mut crate::Report) -> crate::Result<Vec<u8>> {
    if project.sequence(sequence).is_none() {
        return Err(crate::Error::NoSequence(sequence));
    }
    let subset = sequence_subset(project, sequence);
    export_project(&subset, opts, report)
}

/// The items reachable from `sequence`: the sequence, nested sequences, media, subclips,
/// adjustment layers and graphics it uses, with the project panel pruned to them.
fn sequence_subset(project: &Project, sequence: ItemId) -> Project {
    let mut keep = BTreeSet::new();
    let mut stack = vec![sequence];
    while let Some(id) = stack.pop() {
        if !keep.insert(id) {
            continue;
        }
        let Some(item) = project.item(id) else { continue };
        match &item.kind {
            ItemKind::Sequence(seq) => {
                for t in seq.all_tracks() {
                    for ti in &t.items {
                        stack.push(ti.item);
                    }
                }
            }
            ItemKind::Subclip { parent, .. } => stack.push(*parent),
            ItemKind::Media(_) | ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } | ItemKind::Script(_) => {}
        }
    }
    fn prune(bin: &mut filmcraft_project::Bin, keep: &BTreeSet<ItemId>) {
        bin.children.retain_mut(|c| match c {
            filmcraft_project::BinEntry::Item(id) => keep.contains(id),
            filmcraft_project::BinEntry::Bin(b) => {
                prune(b, keep);
                !b.children.is_empty()
            }
        });
    }
    let mut out = project.clone();
    out.items.retain(|id, _| keep.contains(id));
    prune(&mut out.root, &keep);
    out
}

fn gzip(xml: &[u8]) -> crate::Result<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(xml).map_err(|e| crate::Error::Other(e.to_string()))?;
    gz.finish().map_err(|e| crate::Error::Other(e.to_string()))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

fn element(name: &str, text: &str) -> String {
    format!("<{name}>{}</{name}>", escape(text))
}

fn num(v: f64) -> Option<String> {
    if v.is_finite() { Some(format!("{v}")) } else { None }
}

fn label_index(label: Label) -> usize {
    Label::ALL.iter().position(|l| *l == label).unwrap_or(0)
}

fn label_text(label: Label) -> String {
    format!("BE.Prefs.LabelColors.{}", label_index(label))
}

/// `ticks` per frame for a video rate, rounded to the nearest tick.
fn ticks_per_frame(rate: filmcraft_time::FrameRate) -> Option<i64> {
    if rate.num <= 0 || rate.den <= 0 {
        return None;
    }
    let num = i128::from(rate.num);
    let den = i128::from(rate.den);
    let ticks = i128::from(TICKS_PER_SECOND) * den;
    let rounded = (ticks + num / 2) / num;
    i64::try_from(rounded).ok().filter(|t| *t > 0)
}

/// `ticks` per sample for an audio rate; Premiere stores it in an integer element.
fn ticks_per_sample(rate: u32) -> Option<i64> {
    if rate == 0 || TICKS_PER_SECOND % i64::from(rate) != 0 {
        return None;
    }
    Some(TICKS_PER_SECOND / i64::from(rate))
}

/// The four-character code Premiere stores as a decimal "file path" for generated media.
fn generator_code(g: &Generator) -> Option<&'static str> {
    match g {
        Generator::BlackVideo => Some("BLAK"),
        Generator::ColorMatte { .. } => Some("COLR"),
        Generator::TransparentVideo => Some("TRNV"),
        Generator::CountingLeader => Some("LEAD"),
        Generator::BarsAndTone => Some("BARS"),
        Generator::Demo(_) | Generator::Tone { .. } => None,
    }
}

fn generator_path(code: &str) -> String {
    let bytes: [u8; 4] = code.as_bytes().try_into().unwrap_or(*b"BLAK");
    u32::from_be_bytes(bytes).to_string()
}

/// A filmcraft generator Premiere has no code for is written as black video with a report note.
fn media_code(g: &Generator) -> &'static str {
    generator_code(g).unwrap_or("BLAK")
}

fn normalized_audio_level(db: f64) -> f64 {
    if !db.is_finite() || db <= -287.0 { 0.0 } else { 10f64.powf((db - 15.0) / 20.0).clamp(0.0, 1.0) }
}

/// Which kind of source a timeline clip plays, resolved from its project item.
enum ClipSource {
    Media { media: String, master: Option<String> },
    Sequence { sequence: String },
    Adjustment { media: String, master: String },
    Graphic { media: String },
}

struct Writer<'a> {
    project: &'a Project,
    opts: &'a ExportOptions,
    report: &'a mut crate::Report,
    out: Vec<String>,
    next_id: u64,
    seq_uids: BTreeMap<ItemId, String>,
    media_ids: BTreeMap<ItemId, String>,
    master_ids: BTreeMap<ItemId, String>,
    emitted: BTreeSet<ItemId>,
    warned: BTreeSet<String>,
    panel_items: usize,
    link_groups: BTreeMap<u64, Vec<String>>,
}

impl<'a> Writer<'a> {
    fn new(project: &'a Project, opts: &'a ExportOptions, report: &'a mut crate::Report) -> Self {
        Self {
            project,
            opts,
            report,
            out: Vec::new(),
            next_id: 1,
            seq_uids: BTreeMap::new(),
            media_ids: BTreeMap::new(),
            master_ids: BTreeMap::new(),
            emitted: BTreeSet::new(),
            warned: BTreeSet::new(),
            panel_items: 0,
            link_groups: BTreeMap::new(),
        }
    }

    fn new_id(&mut self) -> String {
        let id = format!("o{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.report.warn(message);
    }

    fn warn_once(&mut self, key: &str, message: impl Into<String>) {
        if self.warned.insert(key.to_string()) {
            self.report.warn(message);
        }
    }

    fn push(&mut self, object: String) {
        self.out.push(object);
    }

    fn write(&mut self) -> crate::Result<String> {
        let ids: Vec<ItemId> = self.project.items.keys().copied().collect();
        // Sequences first: panel entries and clips refer to their ObjectUIDs.
        for id in &ids {
            if self.project.sequence(*id).is_some() {
                let uid = self.new_id();
                self.seq_uids.insert(*id, uid);
            }
        }
        // Media objects for every media item and adjustment layer (timeline sources and panel
        // entries both refer to them).
        for id in &ids {
            let Some(item) = self.project.item(*id) else { continue };
            match &item.kind {
                ItemKind::Media(m) => {
                    let media_id = self.new_id();
                    self.media_ids.insert(*id, media_id.clone());
                    let title = element("Title", &item.name);
                    let path = match &m.media {
                        MediaRef::File { path } => path.clone(),
                        MediaRef::Generator(g) => {
                            if generator_code(g).is_none() {
                                self.warn(format!("generated media \"{}\" has no Premiere equivalent; exported as Black Video", item.name));
                            }
                            generator_path(media_code(g))
                        }
                    };
                    let relative = match (&m.media, &self.opts.relative_to) {
                        (MediaRef::File { path }, Some(dir)) => relative_path(path, dir),
                        _ => None,
                    };
                    let mut object = format!("<Media ObjectUID=\"{media_id}\">{title}");
                    let _ = write!(object, "{}", element("FilePath", &path));
                    if let Some(rel) = relative {
                        let _ = write!(object, "{}", element("RelativePath", &rel));
                    }
                    object.push_str("</Media>");
                    self.push(object);
                }
                ItemKind::AdjustmentLayer { .. } => {
                    let media_id = self.new_id();
                    self.media_ids.insert(*id, media_id.clone());
                    let title = element("Title", &item.name);
                    let path = generator_path("BLAK");
                    self.push(format!("<Media ObjectUID=\"{media_id}\">{title}{}</Media>", element("FilePath", &path)));
                }
                ItemKind::Graphic { .. } => {
                    let media_id = self.new_id();
                    self.media_ids.insert(*id, media_id.clone());
                    let title = element("Title", &item.name);
                    let path = generator_path("GRFV");
                    self.push(format!("<Media ObjectUID=\"{media_id}\">{title}{}</Media>", element("FilePath", &path)));
                }
                _ => {}
            }
        }
        // Project panel: bins, master clips, panel items.
        let root = self.project.root.clone();
        let (root_uid, root_xml) = self.bin_xml(&root, 0, true);
        self.push(root_xml);
        let project_id = self.new_id();
        self.push(format!("<Project ObjectID=\"{project_id}\"><RootProjectItem ObjectURef=\"{root_uid}\"/></Project>"));
        // Sequences.
        for id in &ids {
            if let Some(seq) = self.project.sequence(*id).cloned() {
                self.emit_sequence(*id, &seq);
            }
        }
        if self.panel_items == 0 && self.seq_uids.is_empty() {
            return Err(crate::Error::Empty);
        }
        if !self.project.custom_colors.is_empty() || !self.project.custom_color_names.is_empty() {
            self.warn(
                "This format does not preserve the saved custom-color palette or its swatch names. Use a FilmCraft project or OTIO to retain the palette.",
            );
        }
        if self.project.items.values().any(|i| i.custom_label_color.is_some())
            || self.project.sequences().any(|i| i.as_sequence().is_some_and(|q| q.all_tracks().flat_map(|t| &t.items).any(|c| c.custom_label_color.is_some())))
        {
            self.warn_once("custom-labels", "custom label colours are not exported to Premiere Pro projects; the nearest preset label is used");
        }
        if self.project.sequences().any(|i| {
            i.as_sequence().is_some_and(|q| {
                q.markers.iter().any(|m| !m.author.is_empty()) || q.all_tracks().flat_map(|t| &t.items).any(|c| c.markers.iter().any(|m| !m.author.is_empty()))
            })
        }) || self.project.items.values().filter_map(|i| i.as_media()).any(|m| m.markers.iter().any(|m| !m.author.is_empty()))
        {
            self.warn_once("marker-authors", "marker authors are not exported to Premiere Pro projects");
        }
        if !self.project.search_bins.is_empty() {
            self.warn_once("search-bins", "search bins are not exported to Premiere Pro projects");
        }
        if !self.project.transcripts.is_empty()
            || !self.project.narrations.is_empty()
            || !self.project.source_graphics.is_empty()
            || !self.project.compositing.is_empty()
        {
            self.warn_once("project-extras", "transcripts, narrations, source graphics and compositing documents are not exported to Premiere Pro projects");
        }
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<PremiereData Version=\"3\">\n");
        for object in &self.out {
            xml.push_str(object);
            xml.push('\n');
        }
        xml.push_str("</PremiereData>\n");
        Ok(xml)
    }

    /// A project panel bin and its contents. Returns `(ObjectUID, XML)`. The root bin also
    /// lists any project item not filed in the bin tree.
    fn bin_xml(&mut self, bin: &filmcraft_project::Bin, depth: usize, is_root: bool) -> (String, String) {
        let bin_uid = self.new_id();
        let mut entries = String::new();
        if depth < 64 {
            for entry in &bin.children {
                match entry {
                    filmcraft_project::BinEntry::Bin(child) => {
                        let (uid, xml) = self.bin_xml(child, depth + 1, false);
                        self.push(xml);
                        let _ = write!(entries, "<Item ObjectURef=\"{uid}\"/>");
                    }
                    filmcraft_project::BinEntry::Item(id) => {
                        if let Some(pi) = self.panel_item_xml(*id) {
                            let _ = write!(entries, "<Item ObjectURef=\"{pi}\"/>");
                        }
                    }
                }
            }
        } else {
            self.warn_once("bins-depth", "bins nested deeper than 64 levels were not exported");
        }
        if is_root {
            let ids: Vec<ItemId> = self.project.items.keys().copied().collect();
            for id in ids {
                if self.emitted.contains(&id) {
                    continue;
                }
                let Some(item) = self.project.item(id) else { continue };
                match &item.kind {
                    ItemKind::Graphic { .. } => {}
                    ItemKind::Script(_) => {
                        self.warn_once("scripts", "script documents are not exported to Premiere Pro projects");
                    }
                    _ => {
                        if let Some(pi) = self.panel_item_xml(id) {
                            let _ = write!(entries, "<Item ObjectURef=\"{pi}\"/>");
                        }
                    }
                }
            }
        }
        let name = if bin.name.trim().is_empty() { if is_root { self.project.name.clone() } else { "Bin".to_string() } } else { bin.name.clone() };
        let xml = format!(
            "<BinProjectItem ObjectUID=\"{bin_uid}\"><ProjectItem>{}</ProjectItem><ProjectItemContainer><Items>{entries}</Items></ProjectItemContainer></BinProjectItem>",
            element("Name", &name)
        );
        (bin_uid, xml)
    }

    /// A project panel item (`ClipProjectItem`) and its master clip. Returns the panel item's
    /// ObjectUID when the item is exported, or `None` when it has no Premiere equivalent.
    fn panel_item_xml(&mut self, id: ItemId) -> Option<String> {
        if self.emitted.contains(&id) {
            return None;
        }
        let item = self.project.item(id)?.clone();
        let master_uid = match &item.kind {
            ItemKind::Media(m) => {
                let media_uid = self.media_ids.get(&id)?.clone();
                let video = m.info.has_video();
                let (clip_tag, source_tag) = if video { ("VideoClip", "VideoMediaSource") } else { ("AudioClip", "AudioMediaSource") };
                let source_id = self.new_id();
                self.push(format!("<{source_tag} ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media_uid}\"/></MediaSource></{source_tag}>"));
                let clip_id = self.new_id();
                let duration = m.info.duration.0.max(1);
                let markers = self.markers_owner_xml(&m.markers);
                let clip = format!(
                    "<{clip_tag} ObjectID=\"{clip_id}\"><Clip>{markers}<Source ObjectRef=\"{source_id}\"/><InPoint>0</InPoint><OutPoint>{duration}</OutPoint></Clip></{clip_tag}>"
                );
                let master = self.new_id();
                self.master_ids.insert(id, master.clone());
                let master_xml =
                    format!("<MasterClip ObjectUID=\"{master}\">{}<Clips><Clip ObjectRef=\"{clip_id}\"/></Clips></MasterClip>", element("Name", &item.name));
                self.push(master_xml);
                self.push(clip);
                master
            }
            ItemKind::Subclip { parent, range, restrict_trims } => {
                // The base media item and its Media object, following nested subclips.
                let base = self.resolve_media_item(*parent)?;
                let media_uid = self.media_ids.get(&base)?.clone();
                let source_id = self.new_id();
                let hard = if *restrict_trims { "true" } else { "false" };
                self.push(format!(
                    "<VideoMediaSource ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media_uid}\"/><Content><StartBoundary>{}</StartBoundary><EndBoundary>{}</EndBoundary><BoundariesAreHard>{hard}</BoundariesAreHard></Content></MediaSource></VideoMediaSource>",
                    range.start.0, range.end().0
                ));
                let clip_id = self.new_id();
                self.push(format!(
                    "<VideoClip ObjectID=\"{clip_id}\"><Clip><Source ObjectRef=\"{source_id}\"/><InPoint>{}</InPoint><OutPoint>{}</OutPoint></Clip></VideoClip>",
                    range.start.0, range.end().0
                ));
                let master = self.new_id();
                self.master_ids.insert(id, master.clone());
                self.push(format!(
                    "<MasterClip ObjectUID=\"{master}\">{}<Clips><Clip ObjectRef=\"{clip_id}\"/></Clips></MasterClip>",
                    element("Name", &item.name)
                ));
                master
            }
            ItemKind::Sequence(seq) => {
                let seq_uid = self.seq_uids.get(&id)?.clone();
                let source_id = self.new_id();
                self.push(format!(
                    "<VideoSequenceSource ObjectID=\"{source_id}\"><SequenceSource><Sequence ObjectURef=\"{seq_uid}\"/></SequenceSource></VideoSequenceSource>"
                ));
                let clip_id = self.new_id();
                let end = seq.duration().0.max(1);
                self.push(format!(
                    "<VideoClip ObjectID=\"{clip_id}\"><Clip><Source ObjectRef=\"{source_id}\"/><InPoint>0</InPoint><OutPoint>{end}</OutPoint></Clip></VideoClip>"
                ));
                let master = self.new_id();
                self.master_ids.insert(id, master.clone());
                self.push(format!(
                    "<MasterClip ObjectUID=\"{master}\">{}<Clips><Clip ObjectRef=\"{clip_id}\"/></Clips></MasterClip>",
                    element("Name", &item.name)
                ));
                master
            }
            ItemKind::AdjustmentLayer { duration, .. } => {
                let media_uid = self.media_ids.get(&id)?.clone();
                let source_id = self.new_id();
                self.push(format!(
                    "<VideoMediaSource ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media_uid}\"/></MediaSource></VideoMediaSource>"
                ));
                let clip_id = self.new_id();
                let end = duration.0.max(1);
                self.push(format!(
                    "<VideoClip ObjectID=\"{clip_id}\"><Clip><Source ObjectRef=\"{source_id}\"/><InPoint>0</InPoint><OutPoint>{end}</OutPoint></Clip></VideoClip>"
                ));
                let master = self.new_id();
                self.master_ids.insert(id, master.clone());
                self.push(format!(
                    "<MasterClip ObjectUID=\"{master}\">{}<Clips><Clip ObjectRef=\"{clip_id}\"/></Clips><IsAdjustmentLayer>true</IsAdjustmentLayer></MasterClip>",
                    element("Name", &item.name)
                ));
                master
            }
            ItemKind::Graphic { .. } | ItemKind::Script(_) => return None,
        };
        self.emitted.insert(id);
        self.panel_items += 1;
        let panel_uid = self.new_id();
        let label = element("Column.PropertyText.Label", &label_text(item.label));
        let xml = format!(
            "<ClipProjectItem ObjectUID=\"{panel_uid}\"><ProjectItem>{}<Node><Properties>{label}</Properties></Node></ProjectItem><MasterClip ObjectURef=\"{master_uid}\"/></ClipProjectItem>",
            element("Name", &item.name)
        );
        self.push(xml);
        Some(panel_uid)
    }

    fn resolve_media_item(&self, mut id: ItemId) -> Option<ItemId> {
        for _ in 0..16 {
            match &self.project.item(id)?.kind {
                ItemKind::Media(_) => return Some(id),
                ItemKind::Subclip { parent, .. } => id = *parent,
                _ => return None,
            }
        }
        None
    }

    /// A `MarkerOwner` element for a sequence or master clip, pushing the marker list and marker
    /// objects to `out`.
    fn markers_owner_xml(&mut self, markers: &[Marker]) -> String {
        if markers.is_empty() {
            return String::new();
        }
        let list_id = self.new_id();
        let mut entries = String::new();
        for (index, marker) in markers.iter().enumerate() {
            let marker_id = self.new_id();
            self.push(format!("<Marker ObjectID=\"{marker_id}\">{}</Marker>", element("DVAMarker", &marker_json(marker))));
            let _ = write!(entries, "<Marker Index=\"{index}\"><Second ObjectRef=\"{marker_id}\"/></Marker>");
        }
        self.push(format!("<Markers ObjectID=\"{list_id}\"><Markers>{entries}</Markers></Markers>"));
        format!("<MarkerOwner><Markers ObjectRef=\"{list_id}\"/></MarkerOwner>")
    }

    fn emit_sequence(&mut self, id: ItemId, seq: &Sequence) {
        let seq_uid = self.seq_uids.get(&id).cloned().unwrap_or_else(|| self.new_id());
        self.link_groups.clear();
        let mut group_ids = Vec::new();
        let settings = &seq.settings;
        if let Some(tpf) = ticks_per_frame(settings.frame_rate) {
            let mut track_uids = Vec::new();
            for (index, track) in seq.video_tracks.iter().enumerate() {
                track_uids.push(self.emit_track(track, TrackKind::Video, index, settings));
            }
            let group_id = self.new_id();
            let tracks: String = track_uids.iter().map(|u| format!("<Track ObjectURef=\"{u}\"/>")).collect();
            self.push(format!(
                "<VideoTrackGroup ObjectID=\"{group_id}\"><TrackGroup><FrameRate>{tpf}</FrameRate><Tracks>{tracks}</Tracks></TrackGroup><FrameRect>0,0,{},{}</FrameRect></VideoTrackGroup>",
                settings.width, settings.height
            ));
            group_ids.push(group_id);
        } else {
            self.warn(format!(
                "sequence \"{}\": frame rate {} cannot be stored in Premiere Pro; video tracks skipped",
                seq_name(self.project, id),
                settings.frame_rate
            ));
        }
        if let Some(tps) = ticks_per_sample(settings.sample_rate) {
            let mut track_uids = Vec::new();
            for (index, track) in seq.audio_tracks.iter().enumerate() {
                track_uids.push(self.emit_track(track, TrackKind::Audio, index, settings));
            }
            let group_id = self.new_id();
            let tracks: String = track_uids.iter().map(|u| format!("<Track ObjectURef=\"{u}\"/>")).collect();
            self.push(format!(
                "<AudioTrackGroup ObjectID=\"{group_id}\"><TrackGroup><FrameRate>{tps}</FrameRate><Tracks>{tracks}</Tracks></TrackGroup></AudioTrackGroup>"
            ));
            group_ids.push(group_id);
        } else {
            self.warn(format!(
                "sequence \"{}\": sample rate {} cannot be stored in Premiere Pro; audio tracks skipped",
                seq_name(self.project, id),
                settings.sample_rate
            ));
        }
        // Caption tracks: Premiere stores each caption track in its own group.
        for (index, track) in seq.caption_tracks.iter().enumerate() {
            let mut entries = String::new();
            for caption in &track.captions {
                if caption.duration.0 <= 0 {
                    continue;
                }
                let item_id = self.new_id();
                let block_id = self.new_id();
                let text = caption_payload(&caption.text);
                self.push(format!("<BlockVectorItem ObjectID=\"{block_id}\"><FormattedTextData>{text}</FormattedTextData></BlockVectorItem>"));
                self.push(format!(
                    "<CaptionTrackItem ObjectID=\"{item_id}\"><TrackItem><Start>{}</Start><End>{}</End></TrackItem><BlockVectorItem ObjectRef=\"{block_id}\"/></CaptionTrackItem>",
                    caption.start.0,
                    (caption.start.0 + caption.duration.0).max(caption.start.0)
                ));
                let _ = write!(entries, "<TrackItem ObjectRef=\"{item_id}\"/>");
            }
            let track_uid = self.new_id();
            let muted = if track.enabled { "false" } else { "true" };
            let locked = if track.locked { "true" } else { "false" };
            self.push(format!(
                "<CaptionTrack ObjectUID=\"{track_uid}\"><ClipTrack><Track><Index>{index}</Index><IsMuted>{muted}</IsMuted><IsLocked>{locked}</IsLocked><Node><Properties>{}</Properties></Node></Track><ClipItems><TrackItems>{entries}</TrackItems></ClipItems></ClipTrack></CaptionTrack>",
                element("MZ.TrackName", &track.name)
            ));
            let group_id = self.new_id();
            self.push(format!(
                "<CaptionTrackGroup ObjectID=\"{group_id}\"><TrackGroup><Tracks><Track ObjectURef=\"{track_uid}\"/></Tracks></TrackGroup></CaptionTrackGroup>"
            ));
            group_ids.push(group_id);
        }
        let groups: String = group_ids.iter().map(|g| format!("<TrackGroup><Second ObjectRef=\"{g}\"/></TrackGroup>")).collect();
        let markers = self.markers_owner_xml(&seq.markers);
        let work_out = seq.work_area.map(|r| format!("<MZ.WorkOutPoint>{}</MZ.WorkOutPoint>", (r.start.0 + r.duration.0).max(0))).unwrap_or_default();
        let links: Vec<(u64, Vec<String>)> = std::mem::take(&mut self.link_groups).into_iter().collect();
        for (group, items) in links {
            if items.len() < 2 {
                continue;
            }
            let link_id = self.new_id();
            let refs: String = items.iter().map(|i| format!("<TrackItem ObjectRef=\"{i}\"/>")).collect();
            self.push(format!("<Link ObjectID=\"{link_id}\"><TrackItemGroup><TrackItems>{refs}</TrackItems></TrackItemGroup></Link>"));
            let _ = group;
        }
        self.push(format!(
            "<Sequence ObjectUID=\"{seq_uid}\">{}<Node><Properties><MZ.Sequence.PreviewFrameSizeWidth>{}</MZ.Sequence.PreviewFrameSizeWidth><MZ.Sequence.PreviewFrameSizeHeight>{}</MZ.Sequence.PreviewFrameSizeHeight></Properties></Node>{work_out}{markers}<TrackGroups>{groups}</TrackGroups></Sequence>",
            element("Name", &seq_name(self.project, id)),
            settings.width,
            settings.height
        ));
        if seq.start_timecode != 0 {
            self.warn_once("start-timecode", "sequence start timecodes are not exported to Premiere Pro projects");
        }
    }

    /// One video or audio track and its clip items. Returns the track's ObjectUID.
    fn emit_track(&mut self, track: &Track, kind: TrackKind, index: usize, settings: &SequenceSettings) -> String {
        let track_uid = self.new_id();
        let mut prepared: Vec<(TrackItem, String)> = Vec::new();
        let mut by_clip: BTreeMap<ClipId, String> = BTreeMap::new();
        for item in &track.items {
            if item.duration.0 <= 0 {
                self.warn(format!("clip \"{}\" has no length; not exported", item.name));
                continue;
            }
            if self.clip_source(item, kind).is_some() {
                let ti_id = self.new_id();
                if let Some(link) = item.link {
                    self.link_groups.entry(link).or_default().push(ti_id.clone());
                }
                by_clip.insert(item.id, ti_id.clone());
                prepared.push((item.clone(), ti_id));
            }
        }
        let mut head_tr: BTreeMap<ClipId, String> = BTreeMap::new();
        let mut tail_tr: BTreeMap<ClipId, String> = BTreeMap::new();
        let mut transition_pointers = String::new();
        for tr in &track.transitions {
            let from = tr.from.filter(|c| by_clip.contains_key(c));
            let to = tr.to.filter(|c| by_clip.contains_key(c));
            let missing = tr.from.is_some_and(|c| !by_clip.contains_key(&c)) || tr.to.is_some_and(|c| !by_clip.contains_key(&c));
            if missing || (from.is_none() && to.is_none()) {
                self.warn(format!("transition \"{}\" on track {} has no exported clip at the cut; not exported", transition_name(tr), index + 1));
                continue;
            }
            let tr_id = self.new_id();
            let end = tr.start.0.saturating_add(tr.duration.0.max(0));
            let tag = if kind == TrackKind::Video { "VideoTransitionTrackItem" } else { "AudioTransitionTrackItem" };
            let name = transition_name(tr);
            self.push(format!(
                "<{tag} ObjectID=\"{tr_id}\"><TransitionTrackItem><TrackItem><Start>{}</Start><End>{end}</End></TrackItem>{}</TransitionTrackItem></{tag}>",
                tr.start.0,
                element("DisplayName", &name)
            ));
            let _ = write!(transition_pointers, "<TrackItem ObjectRef=\"{tr_id}\"/>");
            if let Some(from) = from {
                tail_tr.insert(from, tr_id.clone());
            }
            if let Some(to) = to {
                head_tr.insert(to, tr_id.clone());
            }
        }
        let mut clip_pointers = String::new();
        for (item, ti_id) in &prepared {
            if let Some(xml) = self.emit_timeline_clip(item, ti_id, kind, settings, head_tr.get(&item.id), tail_tr.get(&item.id)) {
                self.push(xml);
                let _ = write!(clip_pointers, "<TrackItem ObjectRef=\"{ti_id}\"/>");
            }
        }
        let muted = if track.muted || !track.enabled { "true" } else { "false" };
        let locked = if track.locked { "true" } else { "false" };
        let track_tag = if kind == TrackKind::Video { "VideoClipTrack" } else { "AudioClipTrack" };
        let transition_items = if transition_pointers.is_empty() {
            String::new()
        } else {
            format!("<TransitionItems><TrackItems>{transition_pointers}</TrackItems></TransitionItems>")
        };
        let name = if track.name.trim().is_empty() {
            format!("{} {}", if kind == TrackKind::Video { "Video" } else { "Audio" }, index + 1)
        } else {
            track.name.clone()
        };
        self.push(format!(
            "<{track_tag} ObjectUID=\"{track_uid}\"><ClipTrack><Track><Index>{index}</Index><IsMuted>{muted}</IsMuted><IsLocked>{locked}</IsLocked><Node><Properties>{}</Properties></Node></Track><ClipItems><TrackItems>{clip_pointers}</TrackItems></ClipItems>{transition_items}</ClipTrack></{track_tag}>",
            element("MZ.TrackName", &name)
        ));
        track_uid
    }

    /// What a timeline clip plays, or `None` with a report when the item has no Premiere
    /// equivalent (graphic clips, scripts, missing sources).
    fn clip_source(&mut self, item: &TrackItem, _kind: TrackKind) -> Option<ClipSource> {
        let Some(source_item) = self.project.item(item.item) else {
            self.warn(format!("clip \"{}\" names a source item that is not in the project; not exported", item.name));
            return None;
        };
        match &source_item.kind {
            ItemKind::Media(_) => {
                let media = self.media_ids.get(&item.item)?.clone();
                let master = self.master_ids.get(&item.item).cloned();
                Some(ClipSource::Media { media, master })
            }
            ItemKind::Sequence(_) => {
                let sequence = self.seq_uids.get(&item.item)?.clone();
                Some(ClipSource::Sequence { sequence })
            }
            ItemKind::Subclip { .. } => {
                let base = self.resolve_media_item(item.item)?;
                let media = self.media_ids.get(&base)?.clone();
                let master = self.master_ids.get(&base).or_else(|| self.master_ids.get(&item.item)).cloned();
                Some(ClipSource::Media { media, master })
            }
            ItemKind::AdjustmentLayer { .. } => {
                let media = self.media_ids.get(&item.item)?.clone();
                let master = self.master_ids.get(&item.item)?.clone();
                Some(ClipSource::Adjustment { media, master })
            }
            ItemKind::Graphic { .. } => {
                let media = self.media_ids.get(&item.item)?.clone();
                Some(ClipSource::Graphic { media })
            }
            ItemKind::Script(_) => {
                self.warn_once("scripts", "script documents are not exported to Premiere Pro projects");
                None
            }
        }
    }

    fn emit_timeline_clip(
        &mut self,
        item: &TrackItem,
        ti_id: &str,
        kind: TrackKind,
        settings: &SequenceSettings,
        head: Option<&String>,
        tail: Option<&String>,
    ) -> Option<String> {
        let source = self.clip_source(item, kind)?;
        let video = kind == TrackKind::Video;
        let mut speed = item.speed;
        if !speed.is_finite() || speed <= 0.0 {
            self.warn(format!("clip \"{}\": playback speed {speed} cannot be stored in Premiere Pro; exported at 100%", item.name));
            speed = 1.0;
        }
        if item.reverse {
            self.warn_once("reverse", "reversed clips are exported to Premiere Pro at their forward speed");
        }
        speed = speed.abs().clamp(0.001, 1000.0);
        let source_in = item.source_in.0.max(0);
        let scaled = (item.duration.0 as f64 * speed).round();
        let source_out = if scaled.is_finite() && scaled <= (Tick::MAX.0 - source_in) as f64 { source_in + scaled as i64 } else { Tick::MAX.0 };
        // Components and their objects.
        let components = self.effects_for(item, kind, settings);
        let component_owner = if components.is_empty() {
            String::new()
        } else {
            let chain_id = self.new_id();
            let chain_tag = if video { "VideoComponentChain" } else { "AudioComponentChain" };
            let refs: String = components.iter().map(|c| format!("<Component ObjectRef=\"{c}\"/>")).collect();
            self.push(format!("<{chain_tag} ObjectID=\"{chain_id}\"><Components>{refs}</Components></{chain_tag}>"));
            format!("<ComponentOwner><Components ObjectRef=\"{chain_id}\"/></ComponentOwner>")
        };
        // Source object.
        let source_id = self.new_id();
        let mut master_ref = String::new();
        match &source {
            ClipSource::Media { media, master } => {
                let tag = if video { "VideoMediaSource" } else { "AudioMediaSource" };
                self.push(format!("<{tag} ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media}\"/></MediaSource></{tag}>"));
                if let Some(master) = master {
                    master_ref = format!("<MasterClip ObjectURef=\"{master}\"/>");
                }
            }
            ClipSource::Sequence { sequence } => {
                let tag = if video { "VideoSequenceSource" } else { "AudioSequenceSource" };
                self.push(format!("<{tag} ObjectID=\"{source_id}\"><SequenceSource><Sequence ObjectURef=\"{sequence}\"/></SequenceSource></{tag}>"));
                if let Some(master) = self.master_ids.get(&item.item) {
                    master_ref = format!("<MasterClip ObjectURef=\"{master}\"/>");
                }
            }
            ClipSource::Adjustment { media, master } => {
                let tag = if video { "VideoMediaSource" } else { "AudioMediaSource" };
                self.push(format!("<{tag} ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media}\"/></MediaSource></{tag}>"));
                master_ref = format!("<MasterClip ObjectURef=\"{master}\"/>");
            }
            ClipSource::Graphic { media } => {
                let tag = if video { "VideoMediaSource" } else { "AudioMediaSource" };
                self.push(format!("<{tag} ObjectID=\"{source_id}\"><MediaSource><Media ObjectURef=\"{media}\"/></MediaSource></{tag}>"));
            }
        }
        // Clip object (source range, speed, label).
        let clip_id = self.new_id();
        let clip_tag = if video { "VideoClip" } else { "AudioClip" };
        let label = format!("<Node><Properties>{}</Properties></Node>", element("asl.clip.label.name", &label_text(item.label)));
        self.push(format!(
            "<{clip_tag} ObjectID=\"{clip_id}\"><Clip>{label}<Source ObjectRef=\"{source_id}\"/><InPoint>{source_in}</InPoint><OutPoint>{source_out}</OutPoint><PlaybackSpeed>{}</PlaybackSpeed></Clip></{clip_tag}>",
            num(speed).unwrap_or_else(|| "1".into())
        ));
        // Subclip object pointing at the clip.
        let sub_id = self.new_id();
        self.push(format!("<SubClip ObjectID=\"{sub_id}\">{}<Clip ObjectRef=\"{clip_id}\"/>{master_ref}</SubClip>", element("Name", &item.name)));
        let head_xml = head.map(|t| format!("<HeadTransition ObjectRef=\"{t}\"/>")).unwrap_or_default();
        let tail_xml = tail.map(|t| format!("<TailTransition ObjectRef=\"{t}\"/>")).unwrap_or_default();
        let muted = if item.enabled { String::new() } else { "<IsMuted>true</IsMuted>".into() };
        if !item.markers.is_empty() {
            self.warn_once("clip-markers", "markers on timeline clips are not exported to Premiere Pro projects; use sequence markers or media markers");
        }
        let item_tag = if video { "VideoClipTrackItem" } else { "AudioClipTrackItem" };
        Some(format!(
            "<{item_tag} ObjectID=\"{ti_id}\"><ClipTrackItem>{component_owner}{muted}<TrackItem><Start>{}</Start><End>{}</End></TrackItem><SubClip ObjectRef=\"{sub_id}\"/>{head_xml}{tail_xml}</ClipTrackItem></{item_tag}>",
            item.start.0,
            item.start.0.saturating_add(item.duration.0)
        ))
    }

    /// The components for a clip's effects. Returns the component ObjectIDs in chain order,
    /// pushing component and parameter objects to `out`.
    fn effects_for(&mut self, item: &TrackItem, kind: TrackKind, settings: &SequenceSettings) -> Vec<String> {
        let mut components = Vec::new();
        for effect in &item.effects {
            if !effect.masks.is_empty() {
                self.warn_once("masks", "masks are not exported to Premiere Pro projects");
            }
            let id = effect.effect.as_str();
            let component = if kind == TrackKind::Video {
                match id {
                    "motion" => self.motion_component(effect, settings),
                    "graphic_text" => self.text_component(effect, settings),
                    "graphic_shape" => {
                        self.warn_once("graphic-shape", "shape layers are not exported to Premiere Pro projects");
                        None
                    }
                    "opacity" => self.opacity_component(effect),
                    "time_remap" => {
                        let speed = effect.f64_at("speed", Tick::ZERO);
                        if effect.is_animated() || speed != 100.0 {
                            self.warn_once("time-remap", "Time Remapping is not exported to Premiere Pro projects");
                        }
                        None
                    }
                    "lumetri" => self.lumetri_component(effect),
                    _ => self.standard_component(effect, settings),
                }
            } else {
                match id {
                    "volume" => self.audio_level_component(effect, "Internal Volume Stereo", "volume"),
                    "channel_volume" => self.audio_level_component(effect, "Internal Channel Volume Stereo", "channel_volume"),
                    "panner" => {
                        let balance = effect.f64_at("balance", Tick::ZERO);
                        if effect.is_animated() || balance != 0.0 {
                            self.warn_once("panner", "the Panner effect is not exported to Premiere Pro projects");
                        }
                        None
                    }
                    _ => self.standard_component(effect, settings),
                }
            };
            if let Some(c) = component {
                components.push(c);
            }
        }
        components
    }

    fn opacity_component(&mut self, effect: &EffectInstance) -> Option<String> {
        let opacity = effect.params.get("opacity");
        let blend = effect.params.get("blend");
        let blend_index = match blend.map(|p| &p.value) {
            Some(ParamValue::Choice(i)) => *i,
            Some(ParamValue::Float(f)) if f.is_finite() => *f as u32,
            _ => 0,
        };
        let changed = !effect.enabled || opacity.is_some_and(|p| p.is_animated() || (p.f64_at(Tick::ZERO) - 100.0).abs() > 1e-6) || blend_index != 0;
        if !changed {
            return None;
        }
        let component_id = self.new_id();
        let mut refs = String::new();
        let def = find_effect("opacity")?;
        let opacity_def = def.param("opacity")?;
        if let Some(body) = param_body("opacity", Some(1), opacity_def, opacity, 1.0, 1.0) {
            let param_id = self.new_id();
            self.push(format!("<VideoComponentParam ObjectID=\"{param_id}\">{body}</VideoComponentParam>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        let blend_id = self.new_id();
        let premiere = premiere_blend_from_film(blend_index);
        let mut body = String::from("<ParameterID>2</ParameterID><Name>Blend Mode</Name>");
        let _ = write!(body, "{}", element("CurrentValue", &premiere.to_string()));
        let _ = write!(body, "{}", element("StartKeyframe", &format!("-254016000000,{premiere},0,0")));
        body.push_str("<IsTimeVarying>false</IsTimeVarying>");
        self.push(format!("<VideoComponentParam ObjectID=\"{blend_id}\">{body}</VideoComponentParam>"));
        let _ = write!(refs, "<Param ObjectRef=\"{blend_id}\"/>");
        let bypass = if effect.enabled { String::new() } else { "<Bypass>true</Bypass>".into() };
        self.push(format!(
            "<VideoFilterComponent ObjectID=\"{component_id}\">{bypass}<Component><DisplayName>Opacity</DisplayName><Params>{refs}</Params></Component><MatchName>AE.ADBE Opacity</MatchName></VideoFilterComponent>"
        ));
        Some(component_id)
    }

    fn standard_component(&mut self, effect: &EffectInstance, settings: &SequenceSettings) -> Option<String> {
        let id = effect.effect.as_str();
        let Some(match_name) = match_name_for(id) else {
            let name = find_effect(id).map(|d| d.name.to_string()).unwrap_or_else(|| id.to_string());
            self.warn_once(&format!("effect:{id}"), format!("effect \"{name}\" is not exported to Premiere Pro projects"));
            return None;
        };
        let def = find_effect(id)?;
        let (w, h) = (f64::from(settings.width.max(1)), f64::from(settings.height.max(1)));
        let component_id = self.new_id();
        let mut refs = String::new();
        let audio = matches!(def.kind, filmcraft_project::effect::EffectKind::Audio);
        for pdef in &def.params {
            let param = effect.params.get(pdef.id);
            let premiere_id = param_id_for(id, pdef.id);
            let Some(body) = param_body(id, premiere_id, pdef, param, w, h) else { continue };
            let param_id = self.new_id();
            let tag = if matches!(pdef.kind, filmcraft_project::ParamKind::Point) {
                "PointComponentParam"
            } else if audio {
                "AudioComponentParam"
            } else {
                "VideoComponentParam"
            };
            self.push(format!("<{tag} ObjectID=\"{param_id}\">{body}</{tag}>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        let bypass = if effect.enabled { String::new() } else { "<Bypass>true</Bypass>".into() };
        let (tag, match_tag) = if audio { ("AudioFilterComponent", "FilterMatchName") } else { ("VideoFilterComponent", "MatchName") };
        self.push(format!(
            "<{tag} ObjectID=\"{component_id}\">{bypass}<Component><DisplayName>{}</DisplayName><Params>{refs}</Params></Component><{match_tag}>{}</{match_tag}></{tag}>",
            escape(def.name),
            escape(match_name)
        ));
        Some(component_id)
    }

    fn motion_component(&mut self, effect: &EffectInstance, settings: &SequenceSettings) -> Option<String> {
        let (w, h) = (f64::from(settings.width.max(1)), f64::from(settings.height.max(1)));
        let position = effect.params.get("position");
        let scale = effect.params.get("scale");
        let rotation = effect.params.get("rotation");
        let static_point = |p: Option<&filmcraft_project::Param>| -> (f64, f64) {
            let p = p.map(|p| &p.value);
            match p {
                Some(ParamValue::Vec2(v)) if v.x.is_finite() && v.y.is_finite() => (v.x / w, v.y / h),
                _ => (0.5, 0.5),
            }
        };
        let (px, py) = static_point(position);
        let scale_value = scale.map(|p| p.f64_at(Tick::ZERO)).filter(|v| v.is_finite()).unwrap_or(100.0);
        let rotation_value = rotation.map(|p| p.f64_at(Tick::ZERO)).filter(|v| v.is_finite()).unwrap_or(0.0);
        let component_id = self.new_id();
        let mut refs = String::new();
        // Position (ParameterID 1)
        {
            let param_id = self.new_id();
            let animated = position.is_some_and(|p| p.is_animated());
            let mut body = String::from("<ParameterID>1</ParameterID><Name>Position</Name>");
            let keys = if animated {
                position.and_then(|p| {
                    let hold = keyframes_hold(&p.keyframes);
                    self.motion_keys(p, |v| match v {
                        ParamValue::Vec2(v) if v.x.is_finite() && v.y.is_finite() => format!("{}:{}", v.x / w, v.y / h),
                        _ => "0.5:0.5".into(),
                    })
                    .map(|keys| (keys, hold))
                })
            } else {
                None
            };
            if let Some((keys, hold)) = keys {
                let _ = write!(body, "<IsTimeVarying>true</IsTimeVarying><StartKeyframe>-254016000000,{px}:{py},0,0</StartKeyframe>");
                if hold == Some(true) {
                    body.push_str("<DiscontinuousInterpolate>true</DiscontinuousInterpolate>");
                }
                let _ = write!(body, "<Keyframes>{keys}</Keyframes>");
            } else {
                let _ = write!(body, "<IsTimeVarying>false</IsTimeVarying><StartKeyframe>-254016000000,{px}:{py},0,0</StartKeyframe>");
            }
            self.push(format!("<PointComponentParam ObjectID=\"{param_id}\">{body}</PointComponentParam>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        // Scale (ParameterID 2) and Rotation (ParameterID 5)
        for (pid, name, param, value) in [("2", "Scale", scale, scale_value), ("5", "Rotation", rotation, rotation_value)] {
            let param_id = self.new_id();
            let mut body = format!("<ParameterID>{pid}</ParameterID><Name>{name}</Name>");
            let keys = param.filter(|p| p.is_animated()).and_then(|p| {
                let hold = keyframes_hold(&p.keyframes);
                self.motion_keys(p, |v| match v {
                    ParamValue::Float(v) if v.is_finite() => format!("{v}"),
                    ParamValue::Choice(v) => format!("{v}"),
                    _ => format!("{value}"),
                })
                .map(|keys| (keys, hold))
            });
            if let Some((keys, hold)) = keys {
                let _ = write!(body, "<IsTimeVarying>true</IsTimeVarying><StartKeyframe>-254016000000,{value},0,0</StartKeyframe>");
                if hold == Some(true) {
                    body.push_str("<DiscontinuousInterpolate>true</DiscontinuousInterpolate>");
                }
                let _ = write!(body, "<Keyframes>{keys}</Keyframes>");
            } else {
                let _ = write!(body, "<IsTimeVarying>false</IsTimeVarying><StartKeyframe>-254016000000,{value},0,0</StartKeyframe>");
            }
            self.push(format!("<VideoComponentParam ObjectID=\"{param_id}\">{body}</VideoComponentParam>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        self.push(format!(
            "<VideoFilterComponent ObjectID=\"{component_id}\"><Component><DisplayName>Motion</DisplayName><Params>{refs}</Params></Component><MatchName>AE.ADBE Motion</MatchName></VideoFilterComponent>"
        ));
        Some(component_id)
    }

    /// Keyframe list for Motion. `None` when keyframes cannot be written (non-finite value).
    fn motion_keys(&mut self, p: &filmcraft_project::Param, format: impl Fn(&ParamValue) -> String) -> Option<String> {
        if !p
            .keyframes
            .iter()
            .all(|k| matches!(k.value, ParamValue::Float(v) if v.is_finite()) || matches!(k.value, ParamValue::Vec2(v) if v.x.is_finite() && v.y.is_finite()))
        {
            self.warn_once("motion-keys", "Motion keyframes with non-finite values were exported as their static values");
            return None;
        }
        if p.keyframes.iter().any(|k| !matches!(k.interp, filmcraft_project::Interpolation::Linear | filmcraft_project::Interpolation::Hold)) {
            self.warn_once("motion-easing", "Motion keyframe easing is exported to Premiere Pro as linear or hold segments");
        }
        let mut keys = String::new();
        for k in &p.keyframes {
            let _ = write!(keys, "{},{};", k.time.0, format(&k.value));
        }
        Some(keys)
    }

    fn text_component(&mut self, effect: &EffectInstance, settings: &SequenceSettings) -> Option<String> {
        let param = effect.params.get("text");
        if param.is_some_and(|p| p.is_animated()) {
            self.warn_once("animated-text", "animated Source Text is exported to Premiere Pro as its first text; text keyframes are not exported");
        }
        const TRANSFORMS: [&str; 7] = ["text", "position", "anchor", "scale", "scale_width", "rotation", "opacity"];
        if effect.params.iter().any(|(id, p)| p.is_animated() && !TRANSFORMS.contains(&id.as_str())) {
            self.warn_once(
                "animated-text-style",
                "animated text styling is exported to Premiere Pro as its first value; only text position, scale, rotation, anchor and opacity keyframes are exported",
            );
        }
        let bool_param = |id: &str| matches!(effect.params.get(id).map(|p| p.value_at(Tick::ZERO)), Some(ParamValue::Bool(true)));
        let fill_kind = effect.params.get("fill_kind").map(|p| p.value_at(Tick::ZERO));
        let gradient = bool_param("fill")
            && match fill_kind {
                Some(ParamValue::Choice(1)) => true,
                Some(ParamValue::Float(v)) if v.is_finite() && v as u32 == 1 => true,
                _ => false,
            };
        if gradient {
            self.warn_once(
                "graphic-text-gradient",
                "text gradient fills are exported to Premiere Pro as solid fills; the gradient is kept as project metadata",
            );
        }
        if bool_param("stroke2") {
            self.warn_once("graphic-text-stroke2", "the second text stroke is kept as project metadata only in Premiere Pro projects");
        }
        if effect.layer.as_ref().and_then(|l| l.pin.as_ref()).is_some_and(|p| p.any()) {
            self.warn_once("graphic-pins", "responsive pins on graphic layers are not exported to Premiere Pro projects");
        }

        let (w, h) = (f64::from(settings.width.max(1)), f64::from(settings.height.max(1)));
        let component_id = self.new_id();
        let mut refs = String::new();
        let payload = crate::prproj_text::source_text_payload(effect);
        let source_id = self.new_id();
        self.push(format!(
            "<VideoComponentParam ObjectID=\"{source_id}\"><ParameterID>1</ParameterID><Name>Source Text</Name><IsTimeVarying>false</IsTimeVarying><StartKeyframeValue Encoding=\"base64\">{payload}</StartKeyframeValue></VideoComponentParam>"
        ));
        let _ = write!(refs, "<Param ObjectRef=\"{source_id}\"/>");

        let point_text = |param: Option<&filmcraft_project::Param>, default: (f64, f64)| -> String {
            match param.map(|p| p.value_at(Tick::ZERO)) {
                Some(ParamValue::Vec2(v)) if v.x.is_finite() && v.y.is_finite() => format!("{}:{}", v.x / w, v.y / h),
                _ => format!("{}:{}", default.0, default.1),
            }
        };
        let scalar_text = |id: &str, default: f64| -> String {
            let v = effect.params.get(id).map(|p| p.value_at(Tick::ZERO)).and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(default);
            format!("{v}")
        };
        let point_format = |v: &ParamValue| match v {
            ParamValue::Vec2(v) if v.x.is_finite() && v.y.is_finite() => Some(format!("{}:{}", v.x / w, v.y / h)),
            _ => None,
        };
        let scalar_format = |v: &ParamValue| match v {
            ParamValue::Float(v) if v.is_finite() => Some(format!("{v}")),
            _ => None,
        };

        let position_static = point_text(effect.params.get("position"), (0.5, 0.5));
        let anchor_static = point_text(effect.params.get("anchor"), (0.0, 0.0));
        let scale_static = scalar_text("scale", 100.0);
        let scale_width_static = scalar_text("scale_width", 100.0);
        let rotation_static = scalar_text("rotation", 0.0);
        let opacity_static = scalar_text("opacity", 100.0);
        let uniform = matches!(effect.params.get("uniform_scale").map(|p| p.value_at(Tick::ZERO)), Some(ParamValue::Bool(true)));

        // The Text component's parameters, in Premiere's order: Source Text is parameter 1, and
        // the remaining 21 follow the public parameter table of `AE.ADBE Text`.
        let specs: Vec<(i32, &str, bool, String)> = vec![
            (2, "Transform", false, self.text_param_body(2, "Transform", None, "false".into(), |_| None)),
            (3, "Position", true, self.text_param_body(3, "Position", effect.params.get("position"), position_static, point_format)),
            (4, "Scale", false, self.text_param_body(4, "Scale", effect.params.get("scale"), scale_static, scalar_format)),
            (5, "Horizontal Scale", false, self.text_param_body(5, "Horizontal Scale", effect.params.get("scale_width"), scale_width_static, scalar_format)),
            (6, " ", false, self.text_param_body(6, " ", None, uniform.to_string(), |_| None)),
            (7, "Rotation", false, self.text_param_body(7, "Rotation", effect.params.get("rotation"), rotation_static, scalar_format)),
            (8, "Opacity", false, self.text_param_body(8, "Opacity", effect.params.get("opacity"), opacity_static, scalar_format)),
            (9, "Anchor Point", true, self.text_param_body(9, "Anchor Point", effect.params.get("anchor"), anchor_static, point_format)),
            (10, " ", false, self.text_param_body(10, " ", None, "false".into(), |_| None)),
            (11, " ", false, self.text_param_body(11, " ", None, "0".into(), |_| None)),
            (12, " ", false, self.text_param_body(12, " ", None, "0".into(), |_| None)),
            (13, "start", false, self.text_param_body(13, "start", None, "-1".into(), |_| None)),
            (14, "end", false, self.text_param_body(14, "end", None, "-1".into(), |_| None)),
            (15, " ", false, self.text_param_body(15, " ", None, "false".into(), |_| None)),
            (16, " ", false, self.text_param_body(16, " ", None, "false".into(), |_| None)),
            (17, " ", false, self.text_param_body(17, " ", None, "false".into(), |_| None)),
            (18, " ", false, self.text_param_body(18, " ", None, "false".into(), |_| None)),
            (19, "Parent Width", false, self.text_param_body(19, "Parent Width", None, "0".into(), |_| None)),
            (20, "Parent Height", false, self.text_param_body(20, "Parent Height", None, "0".into(), |_| None)),
            (21, "Parent Rotation", false, self.text_param_body(21, "Parent Rotation", None, "0".into(), |_| None)),
            (22, " ", false, self.text_param_body(22, " ", None, "false".into(), |_| None)),
        ];
        for (_, _, point, body) in specs {
            let param_id = self.new_id();
            let tag = if point { "PointComponentParam" } else { "VideoComponentParam" };
            self.push(format!("<{tag} ObjectID=\"{param_id}\">{body}</{tag}>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        let name = match effect.params.get("name").map(|p| p.value_at(Tick::ZERO)) {
            Some(ParamValue::Text(name)) if !name.is_empty() => format!("<InstanceName>{}</InstanceName>", escape(&name)),
            _ => String::new(),
        };
        let bypass = if effect.enabled { String::new() } else { "<Bypass>true</Bypass>".into() };
        self.push(format!(
            "<VideoFilterComponent ObjectID=\"{component_id}\">{bypass}<Component><DisplayName>Text</DisplayName>{name}<Params>{refs}</Params></Component><MatchName>AE.ADBE Text</MatchName></VideoFilterComponent>"
        ));
        Some(component_id)
    }

    /// One parameter body of the `AE.ADBE Text` component, with its keyframes when animated.
    fn text_param_body(
        &mut self,
        id: i32,
        name: &str,
        p: Option<&filmcraft_project::Param>,
        static_text: String,
        format: impl Fn(&ParamValue) -> Option<String>,
    ) -> String {
        let mut keys = String::new();
        let mut animated = p.is_some_and(|p| p.is_animated());
        if animated && let Some(p) = p {
            for k in &p.keyframes {
                match format(&k.value) {
                    Some(v) => {
                        let _ = write!(keys, "{},{v},{};", k.time.0, interp_code(k.interp));
                    }
                    None => {
                        animated = false;
                        break;
                    }
                }
            }
        }
        if !animated || keys.is_empty() {
            if p.is_some_and(|p| p.is_animated()) {
                self.warn_once("text-keys", "text transform keyframes with non-finite values were exported as their static values");
            }
            return format!(
                "<ParameterID>{id}</ParameterID><Name>{}</Name><IsTimeVarying>false</IsTimeVarying><StartKeyframe>-254016000000,{static_text},0,0</StartKeyframe>",
                escape(name)
            );
        }
        if p.is_some_and(|p| {
            p.keyframes.iter().any(|k| matches!(k.interp, filmcraft_project::Interpolation::EaseIn | filmcraft_project::Interpolation::EaseOut))
        }) {
            self.warn_once("text-easing", "text transform ease-in/ease-out keyframes are exported to Premiere Pro as Bezier segments");
        }
        format!(
            "<ParameterID>{id}</ParameterID><Name>{}</Name><IsTimeVarying>true</IsTimeVarying><StartKeyframe>-254016000000,{static_text},0,0</StartKeyframe><Keyframes>{keys}</Keyframes>",
            escape(name)
        )
    }

    fn lumetri_component(&mut self, effect: &EffectInstance) -> Option<String> {
        // Stable Premiere Lumetri ParameterIDs for the scalar controls `craft-prproj` reads.
        const MAPPED: [(&str, &str, bool, &str); 23] = [
            ("basic_on", "3", true, "Basic Correction"),
            ("temperature", "7", false, "Temperature"),
            ("tint", "8", false, "Tint"),
            ("exposure", "11", false, "Exposure"),
            ("contrast", "12", false, "Contrast"),
            ("highlights", "13", false, "Highlights"),
            ("shadows", "14", false, "Shadows"),
            ("whites", "15", false, "Whites"),
            ("blacks", "16", false, "Blacks"),
            ("saturation", "20", false, "Saturation"),
            ("creative_on", "23", true, "Creative"),
            ("look_intensity", "26", false, "Intensity"),
            ("faded_film", "28", false, "Faded Film"),
            ("sharpen", "29", false, "Sharpen"),
            ("vibrance", "30", false, "Vibrance"),
            ("creative_sat", "31", false, "Saturation"),
            ("curves_on", "37", true, "Curves"),
            ("wheels_on", "46", true, "Color Wheels & Match"),
            ("vignette_on", "50", true, "Vignette"),
            ("vignette_amount", "51", false, "Amount"),
            ("vignette_midpoint", "52", false, "Midpoint"),
            ("vignette_roundness", "53", false, "Roundness"),
            ("vignette_feather", "54", false, "Feather"),
        ];
        let def = find_effect("lumetri");
        let mut extra = false;
        if let Some(def) = def {
            for (id, param) in &effect.params {
                if MAPPED.iter().any(|(mapped, ..)| *mapped == id) {
                    continue;
                }
                let default = def.param(id).map(|p| &p.default);
                if param.is_animated() || default.is_some_and(|d| !param_eq(&param.value, d)) {
                    extra = true;
                    break;
                }
            }
        }
        if extra {
            self.warn_once(
                "lumetri-extra",
                "Color Grading controls other than its scalar basic, creative and vignette sliders (curves, wheels, LUTs, HSL) are not exported to Premiere Pro projects",
            );
        }
        let component_id = self.new_id();
        let mut refs = String::new();
        let mut seen = BTreeSet::new();
        for (film_id, premiere_id, switch, name) in MAPPED {
            if !seen.insert(premiere_id) {
                continue;
            }
            let Some(param) = effect.params.get(film_id) else { continue };
            let param_id = self.new_id();
            let mut body = format!("<ParameterID>{premiere_id}</ParameterID>{}", element("Name", name));
            let value_text = |v: &ParamValue| -> Option<String> {
                if switch {
                    match v {
                        ParamValue::Bool(b) => Some(b.to_string()),
                        ParamValue::Float(f) if f.is_finite() => Some((*f != 0.0).to_string()),
                        _ => None,
                    }
                } else {
                    match v {
                        ParamValue::Float(f) if f.is_finite() => Some(format!("{f}")),
                        ParamValue::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
                        _ => None,
                    }
                }
            };
            let Some(current) = value_text(&param.value) else { continue };
            let _ = write!(body, "{}", element("CurrentValue", &current));
            if param.is_animated() && !switch {
                if param.keyframes.iter().any(|k| !matches!(k.interp, filmcraft_project::Interpolation::Linear)) {
                    self.warn_once("lumetri-easing", "Color Grading keyframe easing is exported to Premiere Pro as linear segments");
                }
                let mut keys = String::new();
                let mut ok = true;
                for k in &param.keyframes {
                    let Some(v) = value_text(&k.value) else {
                        ok = false;
                        break;
                    };
                    let _ = write!(keys, "{},{};", k.time.0, v);
                }
                if ok && !keys.is_empty() {
                    let _ = write!(body, "{}", element("Keyframes", &keys));
                }
            } else if param.is_animated() && switch {
                self.warn_once("lumetri-switch-keys", "animated Color Grading section switches are exported to Premiere Pro as their static values");
            }
            self.push(format!("<VideoComponentParam ObjectID=\"{param_id}\">{body}</VideoComponentParam>"));
            let _ = write!(refs, "<Param ObjectRef=\"{param_id}\"/>");
        }
        if refs.is_empty() {
            return None;
        }
        let bypass = if effect.enabled { String::new() } else { "<Bypass>true</Bypass>".into() };
        self.push(format!(
            "<VideoFilterComponent ObjectID=\"{component_id}\">{bypass}<Component><DisplayName>Lumetri Color</DisplayName><Params>{refs}</Params></Component><MatchName>AE.ADBE Lumetri</MatchName></VideoFilterComponent>"
        ));
        Some(component_id)
    }

    fn audio_level_component(&mut self, effect: &EffectInstance, match_name: &str, kind: &str) -> Option<String> {
        let component_id = self.new_id();
        let mut params = String::new();
        let (bypass, left, right) = if kind == "volume" {
            (effect.params.get("bypass"), effect.params.get("level"), None)
        } else {
            (effect.params.get("bypass"), effect.params.get("left"), effect.params.get("right"))
        };
        let bypass_id = self.new_id();
        let bypass_on = bypass.and_then(|p| p.value.as_bool()).unwrap_or(false);
        self.push(format!("<AudioComponentParam ObjectID=\"{bypass_id}\"><Name>Mute</Name><CurrentValue>{bypass_on}</CurrentValue></AudioComponentParam>"));
        let _ = write!(params, "<Param Index=\"0\" ObjectRef=\"{bypass_id}\"/>");
        if bypass.is_some_and(|p| p.is_animated()) {
            self.warn_once("audio-bypass", "automated audio bypass is exported to Premiere Pro as its static value");
        }
        let mut add_level = |index: &str, name: &str, param: Option<&filmcraft_project::Param>| {
            let param_id = self.new_id();
            let db = param.map(|p| p.f64_at(Tick::ZERO)).unwrap_or(0.0);
            let current = normalized_audio_level(db);
            let mut body = format!("{}<CurrentValue>{current}</CurrentValue>", element("Name", name));
            if let Some(p) = param.filter(|p| p.is_animated()) {
                if p.keyframes.iter().any(|k| !matches!(k.interp, filmcraft_project::Interpolation::Linear)) {
                    self.warn_once("audio-easing", "audio level keyframe easing is exported to Premiere Pro as linear segments");
                }
                let mut keys = String::new();
                for k in &p.keyframes {
                    let value = match k.value {
                        ParamValue::Float(f) => normalized_audio_level(f),
                        _ => 0.0,
                    };
                    let _ = write!(keys, "{},{value},0,0;", k.time.0);
                }
                if !keys.is_empty() {
                    let _ = write!(body, "{}", element("Keyframes", &keys));
                }
            }
            self.push(format!("<AudioComponentParam ObjectID=\"{param_id}\">{body}</AudioComponentParam>"));
            let _ = write!(params, "<Param Index=\"{index}\" ObjectRef=\"{param_id}\"/>");
        };
        add_level("1", "Level", left);
        if kind != "volume" {
            add_level("2", "Right", right);
        }
        self.push(format!(
            "<AudioFilterComponent ObjectID=\"{component_id}\"><AudioComponent><Component><Params>{params}</Params></Component></AudioComponent><FilterMatchName>{match_name}</FilterMatchName></AudioFilterComponent>"
        ));
        Some(component_id)
    }
}

fn param_eq(a: &ParamValue, b: &ParamValue) -> bool {
    a == b
}

fn format_param_value(
    value: &ParamValue,
    kind: &filmcraft_project::ParamKind,
    effect_id: &str,
    premiere_id: Option<i32>,
    width: f64,
    height: f64,
) -> Option<String> {
    use filmcraft_project::ParamKind;
    match kind {
        ParamKind::Float { .. } | ParamKind::Angle => {
            let v = value.as_f64()?;
            num(float_to_premiere(effect_id, premiere_id, v))
        }
        ParamKind::Bool => {
            let mut b = value.as_bool().unwrap_or(false);
            if effect_id == "transform" && premiere_id == Some(9) {
                b = !b;
            }
            Some(b.to_string())
        }
        ParamKind::Choice(options) => {
            let index = match value {
                ParamValue::Choice(i) => *i,
                _ => value.as_f64().unwrap_or(0.0).max(0.0) as u32,
            };
            let index = if options.is_empty() || index as usize >= options.len() { 0 } else { index };
            Some(index.to_string())
        }
        ParamKind::Point => {
            let (x, y) = match value {
                ParamValue::Vec2(v) if v.x.is_finite() && v.y.is_finite() => (v.x, v.y),
                _ => (width / 2.0, height / 2.0),
            };
            Some(format!("{}:{}", x / width.max(1.0), y / height.max(1.0)))
        }
        ParamKind::Color => Some(color_to_premiere(value.as_color()?).to_string()),
        ParamKind::Text | ParamKind::Curve { .. } | ParamKind::Wheel | ParamKind::Path => None,
    }
}

fn param_body(
    effect_id: &str,
    premiere_id: Option<i32>,
    pdef: &filmcraft_project::ParamDef,
    param: Option<&filmcraft_project::Param>,
    width: f64,
    height: f64,
) -> Option<String> {
    let mut body = String::new();
    if let Some(pid) = premiere_id {
        let _ = write!(body, "<ParameterID>{pid}</ParameterID>");
    }
    let _ = write!(body, "{}", element("Name", pdef.label));
    let value = param.map(|p| &p.value).unwrap_or(&pdef.default);
    let static_text = format_param_value(value, &pdef.kind, effect_id, premiere_id, width, height)?;
    let _ = write!(body, "{}", element("CurrentValue", &static_text));
    let _ = write!(body, "{}", element("StartKeyframe", &format!("-254016000000,{static_text},0,0")));
    let mut keys = String::new();
    if let Some(p) = param {
        for k in &p.keyframes {
            if let Some(v) = format_param_value(&k.value, &pdef.kind, effect_id, premiere_id, width, height) {
                let _ = write!(keys, "{},{},{};", k.time.0, v, interp_code(k.interp));
            }
        }
    }
    if keys.is_empty() {
        body.push_str("<IsTimeVarying>false</IsTimeVarying>");
    } else {
        body.push_str("<IsTimeVarying>true</IsTimeVarying>");
        let _ = write!(body, "{}", element("Keyframes", &keys));
    }
    Some(body)
}

fn keyframes_hold(keys: &[Keyframe]) -> Option<bool> {
    let hold = keys.iter().all(|k| matches!(k.interp, filmcraft_project::Interpolation::Hold));
    let linear = keys.iter().all(|k| matches!(k.interp, filmcraft_project::Interpolation::Linear));
    if hold {
        Some(true)
    } else if linear {
        Some(false)
    } else {
        None
    }
}

fn transition_name(tr: &Transition) -> String {
    match tr.effect.effect.as_str() {
        "cross_dissolve" => "Cross Dissolve".into(),
        "dip_to_black" => "Dip to Black".into(),
        "dip_to_white" => "Dip to White".into(),
        "constant_power" => "Constant Power".into(),
        "constant_gain" => "Constant Gain".into(),
        other => find_effect(other).map(|d| filmcraft_project::interchange_name(d).to_string()).unwrap_or_else(|| other.to_string()),
    }
}

fn seq_name(project: &Project, id: ItemId) -> String {
    project.item(id).map(|i| i.name.clone()).unwrap_or_else(|| "Sequence".into())
}

fn relative_path(path: &str, dir: &str) -> Option<String> {
    let path = std::path::Path::new(path);
    let dir = std::path::Path::new(dir);
    let rel = path.strip_prefix(dir).ok()?;
    let text = rel.to_string_lossy().replace('\\', "/");
    (!text.is_empty()).then_some(text)
}

/// The `DVAMarker` JSON record Premiere stores for one marker, with its exact colour.
fn marker_json(marker: &Marker) -> String {
    let [r, g, b] = marker.rgb();
    let color: u32 = 0xff00_0000 | (u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r);
    let cue = serde_json::json!({ "color": color }).to_string();
    let kind = match marker.kind {
        MarkerKind::Comment => "Comment",
        MarkerKind::Chapter => "Chapter",
        MarkerKind::Segmentation => "Segmentation",
        MarkerKind::WebLink => "WebLink",
        MarkerKind::FlashCue => "FlashCuePoint",
    };
    let mut record = serde_json::Map::new();
    record.insert("mStartTime".into(), serde_json::json!({ "ticks": marker.start.0 }));
    record.insert("mDuration".into(), serde_json::json!({ "ticks": marker.duration.0 }));
    record.insert("mName".into(), serde_json::Value::String(marker.name.clone()));
    record.insert("mComment".into(), serde_json::Value::String(marker.comment.clone()));
    record.insert("mType".into(), serde_json::Value::String(kind.into()));
    record.insert("mCuePointList".into(), serde_json::json!([{ "mKey": "k", "mValue": cue }]));
    if !marker.url.is_empty() {
        record.insert("mLocation".into(), serde_json::Value::String(marker.url.clone()));
    }
    serde_json::json!({ "DVAMarker": record }).to_string()
}

/// A caption text payload in the length-prefixed UTF-8 envelope the reader decodes: a 32-bit
/// character count, the UTF-8 bytes and a terminating NUL.
fn caption_payload(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len() + 8);
    bytes.extend_from_slice(&(text.chars().count() as u32).to_le_bytes());
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(&[0, 0]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
