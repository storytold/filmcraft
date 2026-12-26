//! Project panel queries: Edit ▸ Find… (column / operator / text rows, match all or any) and
//! search bins (File ▸ New ▸ Search Bin), which are saved queries whose contents update live.
//!
//! A query is evaluated against the text of a column of a project item ([`column_text`]): the
//! name, label, media type, frame rate, duration, video / audio info, file path, or any metadata
//! field (Description, Scene, Shot, Log Note, Tape Name…). `All` searches every column.
//!
//! [`markers`] searches the markers of every sequence, media item and timeline clip.

pub mod markers;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{BinId, ItemId, ItemKind, MediaRef, Project, ProjectItem};

/// How a row compares the column text with the search text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindOp {
    #[default]
    Contains,
    /// The whole column text equals the search text.
    Matches,
    BeginsWith,
    EndsWith,
    DoesNotContain,
}

impl FindOp {
    pub const ALL: [FindOp; 5] = [FindOp::Contains, FindOp::Matches, FindOp::BeginsWith, FindOp::EndsWith, FindOp::DoesNotContain];

    pub fn label(self) -> &'static str {
        match self {
            FindOp::Contains => "Contains",
            FindOp::Matches => "Matches",
            FindOp::BeginsWith => "Begins With",
            FindOp::EndsWith => "Ends With",
            FindOp::DoesNotContain => "Does Not Contain",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            FindOp::Contains => "contains",
            FindOp::Matches => "matches",
            FindOp::BeginsWith => "beginsWith",
            FindOp::EndsWith => "endsWith",
            FindOp::DoesNotContain => "doesNotContain",
        }
    }
    pub fn from_name(s: &str) -> Option<FindOp> {
        let k = s.to_ascii_lowercase().replace([' ', '_', '-'], "");
        FindOp::ALL.into_iter().find(|o| o.name().to_ascii_lowercase() == k || o.label().to_ascii_lowercase().replace(' ', "") == k)
    }
    // Negate DoesNotContain once, after checking all columns and spellings.
    fn positive_match(self, hay: &str, needle: &str) -> bool {
        match self {
            FindOp::Contains | FindOp::DoesNotContain => hay.contains(needle),
            FindOp::Matches => hay == needle,
            FindOp::BeginsWith => hay.starts_with(needle),
            FindOp::EndsWith => hay.ends_with(needle),
        }
    }
}

/// One row of the Find dialog: `<column> <operator> <text>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindRow {
    /// A column name from [`COLUMNS`] or any metadata field; `All` searches every column.
    pub column: String,
    pub op: FindOp,
    pub text: String,
}

/// A Find / search-bin query. Empty rows (no text) are ignored; a query without rows matches
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindQuery {
    pub rows: Vec<FindRow>,
    /// Match: All (every row) or Any (one row is enough).
    pub match_all: bool,
    pub case_sensitive: bool,
    /// Older saved queries compared only the original column text. Missing means
    /// false on disk, while newly constructed queries also match displayed values.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub match_display_values: bool,
}

impl Default for FindQuery {
    fn default() -> Self {
        Self { rows: Vec::new(), match_all: false, case_sensitive: false, match_display_values: true }
    }
}

/// A saved query shown as a bin in the Project panel (File ▸ New ▸ Search Bin). Its contents are
/// the items matching the query, computed when shown, so they follow every change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchBin {
    pub id: BinId,
    pub name: String,
    pub query: FindQuery,
}

/// The columns offered by the Find dialog, in its order (metadata fields after the built-ins).
pub const COLUMNS: [&str; 18] = [
    "All",
    "Name",
    "Label",
    "Media Type",
    "Frame Rate",
    "Media Duration",
    "Video Info",
    "Audio Info",
    "File Path",
    "Tape Name",
    "Description",
    "Comment",
    "Log Note",
    "Scene",
    "Shot",
    "Take",
    "Client",
    "Camera Angle",
];

/// An explicit stored-metadata selector. Strip exactly one prefix, so a key that itself
/// starts with `metadata:` remains addressable. No normalization of user keys is performed.
pub fn metadata_key(column: &str) -> Option<&str> {
    column.strip_prefix("metadata:")
}

pub fn metadata_id(key: &str) -> String {
    format!("metadata:{key}")
}

// Only generated values have aliases. Never translate names, paths or user metadata.
include!(concat!(env!("OUT_DIR"), "/find_aliases.rs"));

/// The Metadata panel shows the codec on a separate row.
pub fn audio_info(a: &filmcraft_media::AudioStreamInfo) -> String {
    format!("{} Hz - {} ch", a.sample_rate, a.channels)
}

/// The text of one column of an item (empty when the item has no such value).
pub fn column_text(p: &Project, it: &ProjectItem, column: &str) -> String {
    if let Some(key) = metadata_key(column) {
        return it.metadata.get(key).cloned().unwrap_or_default();
    }
    // A subclip has no media of its own: its columns read the media its chain of subclips ends in.
    let media = p.resolve_media(it.id).map(|(_, m, _)| m);
    match column.to_ascii_lowercase().as_str() {
        "name" => it.name.clone(),
        "label" => it.label_value(),
        "media type" | "type" => it.type_label().to_string(),
        "frame rate" => {
            if it.has_video() {
                format!("{} fps", p.item_rate(it.id).label())
            } else {
                String::new()
            }
        }
        "media duration" | "duration" => {
            let rate = p.item_rate(it.id);
            // in the media's own count, as the Project panel shows it
            let drop_frame = media.is_some_and(|m| m.info.drop_frame_timecode);
            filmcraft_time::format_timecode_frames(rate.frame_at(it.duration()), rate, drop_frame)
        }
        "video info" => media
            .and_then(|m| m.info.video.as_ref())
            .map(|v| format!("{} x {} ({:.4}) {}", v.width, v.height, v.par.0 as f64 / v.par.1.max(1) as f64, v.codec))
            .unwrap_or_default(),
        "audio info" => media.and_then(|m| m.info.audio()).map(|a| format!("{} {}", audio_info(a), a.codec)).unwrap_or_default(),
        "file path" | "path" => match media.map(|m| &m.media) {
            Some(MediaRef::File { path }) => path.clone(),
            _ => String::new(),
        },
        _ => it.metadata.get(column).cloned().unwrap_or_default(),
    }
}

impl FindQuery {
    /// A one-row query.
    pub fn simple(column: &str, op: FindOp, text: &str) -> Self {
        FindQuery { rows: vec![FindRow { column: column.into(), op, text: text.into() }], match_all: true, ..Self::default() }
    }

    fn active_rows(&self) -> impl Iterator<Item = &FindRow> {
        self.rows.iter().filter(|r| !r.text.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.active_rows().next().is_none()
    }

    fn row_matches(&self, p: &Project, it: &ProjectItem, r: &FindRow) -> bool {
        let hits = |text: &str| {
            if self.case_sensitive { r.op.positive_match(text, &r.text) } else { r.op.positive_match(&text.to_lowercase(), &r.text.to_lowercase()) }
        };
        let column_hits = |column: &str| {
            let original = column_text(p, it, column);
            if hits(&original) {
                return true;
            }
            if !self.match_display_values {
                return false;
            }
            if column.eq_ignore_ascii_case("Media Type") || column.eq_ignore_ascii_case("type") {
                return aliases(&original).iter().any(|label| hits(label));
            }
            if column.eq_ignore_ascii_case("Frame Rate")
                && let Some(rate) = original.strip_suffix(" fps")
            {
                return aliases("{rate} fps").iter().any(|template| hits(&template.replace("{rate}", rate)));
            }
            if column.eq_ignore_ascii_case("Audio Info") {
                // The panel displays the codec separately. Also match its short summary.
                let Some(audio) = p.resolve_media(it.id).and_then(|(_, m, _)| m.info.audio()) else { return false };
                return hits(&audio_info(audio))
                    || aliases("{rate} Hz - {channels} ch")
                        .iter()
                        .any(|template| hits(&template.replace("{rate}", &audio.sample_rate.to_string()).replace("{channels}", &audio.channels.to_string())));
            }
            false
        };
        let found = if r.column.is_empty() || r.column.eq_ignore_ascii_case("all") {
            COLUMNS[1..].iter().any(|c| column_hits(c)) || it.metadata.values().any(|t| hits(t))
        } else {
            column_hits(&r.column)
        };
        if r.op == FindOp::DoesNotContain { !found } else { found }
    }

    /// Does the item match? Graphic sources (not shown in the Project panel) never match.
    pub fn matches(&self, p: &Project, it: &ProjectItem) -> bool {
        if matches!(it.kind, ItemKind::Graphic { .. }) || self.is_empty() {
            return false;
        }
        let mut rows = self.active_rows();
        if self.match_all { rows.all(|r| self.row_matches(p, it, r)) } else { rows.any(|r| self.row_matches(p, it, r)) }
    }

    /// Matching items in Project panel order (bins depth-first, then items not in any bin).
    pub fn find(&self, p: &Project) -> Vec<ItemId> {
        panel_order(p).into_iter().filter(|id| p.item(*id).is_some_and(|it| self.matches(p, it))).collect()
    }
}

/// Every item in Project panel order: bins depth-first, then items not in any bin.
fn panel_order(p: &Project) -> Vec<ItemId> {
    let mut order = Vec::new();
    p.root.all_items(&mut order);
    // Linear: a set of the binned items, not a scan of the order per item (search bins query this every frame).
    let binned: HashSet<ItemId> = order.iter().copied().collect();
    order.extend(p.items.keys().filter(|id| !binned.contains(id)));
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::add_generator_clip;
    use crate::{FrameRate, Generator, Label, Project, Tick, TimeRange};
    use filmcraft_media::generators::GeneratorSource;

    #[test]
    fn saved_predicate_is_live_without_a_language_provider() {
        let mut p = Project::new("Sequence search");
        let original = r#"{"rows":[{"column":"Media Type","op":"matches","text":"Эвлүүлэг"}]}"#;
        let legacy: FindQuery = serde_json::from_str(original).unwrap();
        let saved = serde_json::to_string(&FindQuery::simple("Media Type", FindOp::Matches, "Эвлүүлэг")).unwrap();
        let query: FindQuery = serde_json::from_str(&saved).unwrap();
        assert!(query.find(&p).is_empty());
        let id = p.new_sequence("New", Default::default(), 1, 1, None);
        assert!(legacy.find(&p).is_empty());
        assert_eq!(query.find(&p), vec![id]);
        assert_eq!(FindQuery::simple("Media Type", FindOp::Matches, "Séquence").find(&p), vec![id]);
        assert!(FindQuery::simple("Media Type", FindOp::DoesNotContain, "Эвлүүлэг").find(&p).is_empty());
        assert!(FindQuery::simple("Name", FindOp::Matches, "Эвлүүлэг").find(&p).is_empty());
    }

    #[test]
    fn legacy_audio_predicates_use_only_the_full_column_even_in_all() {
        let mut p = Project::new("Audio search");
        let src = GeneratorSource::new(Generator::BarsAndTone, 1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(4.0));
        let id = add_generator_clip(&mut p, "Bars", &src);
        let full = column_text(&p, p.item(id).unwrap(), "Audio Info");
        let short = "48000 Hz - 2 ch";
        assert!(full.starts_with(short) && full.len() > short.len());
        for column in ["Audio Info", "All"] {
            for (op, text, old, new) in [
                (FindOp::Matches, full.as_str(), true, true),
                (FindOp::Contains, short, true, true),
                (FindOp::Matches, short, false, true),
                (FindOp::EndsWith, "2 ch", false, true),
                (FindOp::Matches, "48000 Гц · 2 суваг", false, true),
                (FindOp::DoesNotContain, "Гц · 2 суваг", true, false),
                (FindOp::DoesNotContain, short, false, false),
            ] {
                let saved = serde_json::json!({"rows":[{"column":column,"op":op,"text":text}]});
                let legacy: FindQuery = serde_json::from_value(saved).unwrap();
                assert_eq!(legacy.find(&p).contains(&id), old, "legacy {column} {op:?} {text}");
                assert_eq!(FindQuery::simple(column, op, text).find(&p).contains(&id), new, "new {column} {op:?} {text}");
            }
        }
    }

    /// A subclip of a subclip shows its media's values in the columns: the streams from the media,
    /// frame rate and duration at the media's rate, as every panel reads them.
    #[test]
    fn subclip_columns_follow_the_chain_to_the_media() {
        let mut p = Project::new("Find");
        // bars at a rate the default is not, so a column read at the wrong rate shows
        assert_ne!(FrameRate::FPS_25, FrameRate::default());
        let src = GeneratorSource::new(Generator::BarsAndTone, 1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(4.0));
        let media = add_generator_clip(&mut p, "Bars", &src);
        let full = TimeRange::new(Tick::ZERO, p.item(media).unwrap().duration());
        let direct = p.add_item("Sub", Label::Iris, ItemKind::Subclip { parent: media, range: full, restrict_trims: true }, None);
        let nested = p.add_item("Sub of Sub", Label::Iris, ItemKind::Subclip { parent: direct, range: full, restrict_trims: true }, None);
        let col = |id: ItemId, column: &str| column_text(&p, p.item(id).unwrap(), column);
        assert!(col(media, "Video Info").contains('x') && col(media, "Audio Info").contains("Hz"), "the bars carry picture and sound");
        for column in ["Frame Rate", "Media Duration", "Video Info", "Audio Info"] {
            assert_eq!(col(nested, column), col(direct, column), "{column} of a subclip of a subclip");
            assert_eq!(col(nested, column), col(media, column), "{column} follows the chain to the media");
        }
    }

    fn project() -> (Project, ItemId, ItemId) {
        let mut p = Project::new("Find");
        let st = crate::SequenceSettings::default();
        let a = p.new_sequence("Interview A", st.clone(), 1, 1, None);
        let b = p.new_sequence("B-Roll Beach", st, 1, 1, None);
        p.item_mut(a).unwrap().metadata.insert("Scene".into(), "12".into());
        p.item_mut(b).unwrap().metadata.insert("Log Note".into(), "sunset, waves".into());
        p.item_mut(b).unwrap().label = Label::Mango;
        (p, a, b)
    }

    #[test]
    fn operators_columns_and_match_modes() {
        let (p, a, b) = project();
        assert_eq!(FindQuery::simple("Name", FindOp::Contains, "beach").find(&p), vec![b]);
        assert_eq!(FindQuery::simple("Name", FindOp::BeginsWith, "inter").find(&p), vec![a]);
        assert_eq!(FindQuery::simple("Name", FindOp::EndsWith, " a").find(&p), vec![a]);
        assert_eq!(FindQuery::simple("Name", FindOp::Matches, "b-roll beach").find(&p), vec![b]);
        assert!(FindQuery::simple("Name", FindOp::Matches, "b-roll").find(&p).is_empty());
        assert_eq!(FindQuery::simple("Name", FindOp::DoesNotContain, "beach").find(&p), vec![a]);
        assert_eq!(FindQuery::simple("Scene", FindOp::Matches, "12").find(&p), vec![a]);
        assert_eq!(FindQuery::simple("Label", FindOp::Matches, "mango").find(&p), vec![b]);
        assert_eq!(FindQuery::simple("All", FindOp::Contains, "waves").find(&p), vec![b]);
        assert_eq!(FindQuery::simple("Media Type", FindOp::Matches, "sequence").find(&p), vec![a, b]);
        // case sensitivity
        let mut q = FindQuery::simple("Name", FindOp::Contains, "beach");
        q.case_sensitive = true;
        assert!(q.find(&p).is_empty());
        // all vs any
        let mut q = FindQuery {
            rows: vec![
                FindRow { column: "Name".into(), op: FindOp::Contains, text: "a".into() },
                FindRow { column: "Scene".into(), op: FindOp::Matches, text: "12".into() },
            ],
            match_all: true,
            ..FindQuery::default()
        };
        assert_eq!(q.find(&p), vec![a]);
        q.match_all = false;
        assert_eq!(q.find(&p), vec![a, b]);
        // empty rows are ignored; no rows match nothing
        q.rows[1].text.clear();
        assert_eq!(q.find(&p), vec![a, b]);
        assert!(FindQuery::default().find(&p).is_empty());
        assert_eq!(FindOp::from_name("Begins With"), Some(FindOp::BeginsWith));
        assert_eq!(FindOp::from_name("doesNotContain"), Some(FindOp::DoesNotContain));
    }
    /// Matches come in Project panel order: bins depth-first, then items in no bin, each once.
    #[test]
    fn find_lists_binned_items_depth_first_then_unbinned_ones() {
        let mut p = Project::new("Order");
        let st = crate::SequenceSettings::default();
        let top = p.new_sequence("Shot top", st.clone(), 1, 1, None);
        let sub = p.add_bin("Sub", None);
        let inner = p.new_sequence("Shot inner", st.clone(), 1, 1, Some(sub));
        let after = p.new_sequence("Shot after", st.clone(), 1, 1, None);
        // An item in no bin (a project that lost the item's bin entry) comes last.
        let loose = p.new_sequence("Shot loose", st, 1, 1, None);
        p.root.children.retain(|c| !matches!(c, crate::BinEntry::Item(i) if *i == loose));
        p.new_sequence("Other", crate::SequenceSettings::default(), 1, 1, None);
        let found = FindQuery::simple("Name", FindOp::BeginsWith, "shot").find(&p);
        assert_eq!(found, vec![top, inner, after, loose]);
    }

    /// Many items: the order is built with a set, so a large project is searched in linear time.
    #[test]
    fn find_on_a_large_project_matches_each_item_once() {
        let mut p = Project::new("Large");
        let st = crate::SequenceSettings::default();
        let bin = p.add_bin("Bin", None);
        let ids: Vec<ItemId> = (0..4000).map(|n| p.new_sequence(&format!("Clip {n}"), st.clone(), 0, 0, (n % 2 == 0).then_some(bin))).collect();
        let found = FindQuery::simple("Name", FindOp::BeginsWith, "clip").find(&p);
        assert_eq!(found.len(), ids.len());
        let in_bin: Vec<ItemId> = ids.iter().copied().step_by(2).collect();
        assert_eq!(&found[..in_bin.len()], in_bin.as_slice());
    }
}
