//! Native lined scripts. A line's identity is independent of wrapping and its current row.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use filmcraft_time::Tick;

use crate::{ItemId, Label, MediaIdentity};

/// Candle colors are independent of Project-item labels. Default follows the
/// Script canvas background, while White and Gray remain explicit colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScriptColor {
    #[default]
    Default,
    White,
    Gray,
    Violet,
    Iris,
    Caribbean,
    Lavender,
    Cerulean,
    Forest,
    Rose,
    Mango,
    Purple,
    Blue,
    Teal,
    Magenta,
    Tan,
    Green,
    Brown,
    Yellow,
}

impl ScriptColor {
    fn is_default(&self) -> bool {
        *self == Self::Default
    }

    pub const ALL: [Self; 19] = [
        Self::Default,
        Self::White,
        Self::Gray,
        Self::Violet,
        Self::Iris,
        Self::Caribbean,
        Self::Lavender,
        Self::Cerulean,
        Self::Forest,
        Self::Rose,
        Self::Mango,
        Self::Purple,
        Self::Blue,
        Self::Teal,
        Self::Magenta,
        Self::Tan,
        Self::Green,
        Self::Brown,
        Self::Yellow,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::White => "White",
            Self::Gray => "Gray",
            Self::Violet => "Violet",
            Self::Iris => "Iris",
            Self::Caribbean => "Caribbean",
            Self::Lavender => "Lavender",
            Self::Cerulean => "Cerulean",
            Self::Forest => "Forest",
            Self::Rose => "Rose",
            Self::Mango => "Mango",
            Self::Purple => "Purple",
            Self::Blue => "Blue",
            Self::Teal => "Teal",
            Self::Magenta => "Magenta",
            Self::Tan => "Tan",
            Self::Green => "Green",
            Self::Brown => "Brown",
            Self::Yellow => "Yellow",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|color| color.name() == name)
    }
    pub fn label(self) -> Option<Label> {
        match self {
            Self::Default | Self::White | Self::Gray => None,
            Self::Violet => Some(Label::Violet),
            Self::Iris => Some(Label::Iris),
            Self::Caribbean => Some(Label::Caribbean),
            Self::Lavender => Some(Label::Lavender),
            Self::Cerulean => Some(Label::Cerulean),
            Self::Forest => Some(Label::Forest),
            Self::Rose => Some(Label::Rose),
            Self::Mango => Some(Label::Mango),
            Self::Purple => Some(Label::Purple),
            Self::Blue => Some(Label::Blue),
            Self::Teal => Some(Label::Teal),
            Self::Magenta => Some(Label::Magenta),
            Self::Tan => Some(Label::Tan),
            Self::Green => Some(Label::Green),
            Self::Brown => Some(Label::Brown),
            Self::Yellow => Some(Label::Yellow),
        }
    }
}

macro_rules! script_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u64);
    };
}

script_id!(ScriptLineId);
script_id!(ScriptSlateId);
script_id!(ScriptTakeId);
script_id!(ScriptMarkId);

/// Snapshot of the text and timing a script generation last wrote to an output. Comparing it
/// with the current output tells a script sync whether the user edited the output by hand.
/// Older projects have links without a stamp; those outputs are reported as untracked instead of
/// being mistaken for clean outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptOutputStamp {
    /// Stable fingerprint of the generated text (the marker name and comment for a marker).
    pub fingerprint: u64,
    pub start: Tick,
    pub duration: Tick,
}

/// Link from generated output (a marker, caption or text graphic clip) back to its script item,
/// line and last generated text/timing stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptClipLink {
    pub script: ItemId,
    pub line: ScriptLineId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<ScriptOutputStamp>,
}

/// Media planned to cover a script line (typically a B-roll row), linked from the Project panel by
/// item id. Like a take, the link keeps the source name and file identity after the Project item is
/// deleted so the row can show a missing source and be relinked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptMediaLink {
    /// Linked Project item; `None` after that item is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ItemId>,
    pub source_name: String,
    /// Source In in the linked media's frame space; `None` uses the clip's mark In, subclip range or
    /// the start of the media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_in: Option<Tick>,
    /// Planned source span; `None` uses the marked span or the line's target duration, within the
    /// remaining media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<Tick>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_identity: Option<MediaIdentity>,
}

/// How a script row is labelled and used: a lined screenplay with setups, takes and candles, or a
/// social-media script with editable roles (Hook, Chapter, Key point, B-roll, CTA…).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptMode {
    #[default]
    Lined,
    SocialMedia,
}

impl ScriptMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lined => "lined",
            Self::SocialMedia => "socialMedia",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "lined" | "linedscript" | "screenplay" => Some(Self::Lined),
            "socialmedia" | "socialmediascript" | "social" => Some(Self::SocialMedia),
            _ => None,
        }
    }
}

/// Screenplay formatting attached to a logical row, independent of its production labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScriptElement {
    SceneHeading,
    Action,
    Character,
    Dialogue,
    Parenthetical,
    Transition,
}

impl ScriptElement {
    /// Default for a new row entered after a typed screenplay element.
    pub fn following(self) -> Self {
        match self {
            Self::Character | Self::Parenthetical | Self::Dialogue => Self::Dialogue,
            Self::SceneHeading | Self::Transition | Self::Action => Self::Action,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptLine {
    pub id: ScriptLineId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<ScriptElement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// The line's role in a social-media script (`Hook`, `Chapter`, `Key point`, `B-roll`, `CTA`…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Target speaking/on-screen duration of this line in seconds; `None` inherits the role or
    /// document default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_seconds: Option<f64>,
    /// Media linked to this line for shoot planning and B-roll insertion. Optional so older
    /// scripts and Lined mode rows read unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<ScriptMediaLink>,
    /// Checked in the shooting plan when this line's linked footage is considered shot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shot: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptMark {
    pub id: ScriptMarkId,
    pub line: ScriptLineId,
    /// Time in the linked source's frame space, never display timecode.
    pub source_time: Tick,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptLineColor {
    pub line: ScriptLineId,
    pub color: ScriptColor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptTake {
    pub id: ScriptTakeId,
    /// None after the linked Project item is deleted; the slate and range remain for replacement.
    pub source: Option<ItemId>,
    pub source_name: String,
    pub start_line: ScriptLineId,
    pub end_line: ScriptLineId,
    /// Chosen thumbnail frame for this candle. None uses its first visible mark or source In.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_time: Option<Tick>,
    #[serde(default)]
    pub color: ScriptColor,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub line_colors: Vec<ScriptLineColor>,
    /// Off-screen is a line-level annotation. Rendering coalesces adjacent lines into passages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offscreen_lines: Vec<ScriptLineId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<ScriptMark>,
    /// Identity of the underlying linked file where available; timecode alone is not identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_identity: Option<MediaIdentity>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptSlate {
    pub id: ScriptSlateId,
    /// Default follows the theme outline. Each take and row retains its own fill.
    #[serde(default, skip_serializing_if = "ScriptColor::is_default")]
    pub outline_color: ScriptColor,
    pub name: String,
    /// Optional independent row for the setup thumbnail; defaults to its first candle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_line: Option<ScriptLineId>,
    /// Thumbnail and candle-group center in viewport-width units, including scrolled positions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_x: Option<f32>,
    pub takes: Vec<ScriptTake>,
}

/// A leading `[Role]` on a Markdown/plain script row, with the rest of the row after it.
fn markdown_role_prefix(content: &str) -> Option<(String, &str)> {
    let rest = content.strip_prefix('[')?;
    let end = rest.find(']')?;
    let role = ScriptDocument::clean_role(Some(&rest[..end])).ok().flatten()?;
    Some((role, rest[end + 1..].trim_start()))
}

/// One row of a simple Markdown/text social-media script: its role and line text.
fn markdown_row(content: &str) -> (Option<String>, &str) {
    if let Some((role, text)) = markdown_role_prefix(content) {
        return (Some(role), text);
    }
    if content.starts_with('#') {
        return (Some("Chapter".to_owned()), content.trim_start_matches('#').trim_start());
    }
    if let Some(text) = content.strip_prefix("- ").or_else(|| content.strip_prefix("* ")) {
        return (Some("B-roll".to_owned()), text.trim());
    }
    if let Some(text) = content.strip_prefix("> ") {
        return (Some("Key point".to_owned()), text.trim());
    }
    (None, content)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptDocument {
    pub next_id: u64,
    pub lines: Vec<ScriptLine>,
    pub slates: Vec<ScriptSlate>,
    #[serde(default, skip_serializing_if = "ScriptMode::is_lined")]
    pub mode: ScriptMode,
    /// Default target duration of a script line in seconds when neither the line nor its role sets one.
    #[serde(default = "default_target_seconds", skip_serializing_if = "is_default_target_seconds")]
    pub default_duration_seconds: f64,
    /// Target duration in seconds for each role (`Hook`, `Chapter`, `B-roll`…).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_durations: BTreeMap<String, f64>,
}

impl Default for ScriptDocument {
    fn default() -> Self {
        Self {
            next_id: 0,
            lines: Vec::new(),
            slates: Vec::new(),
            mode: ScriptMode::Lined,
            default_duration_seconds: default_target_seconds(),
            role_durations: BTreeMap::new(),
        }
    }
}

fn default_target_seconds() -> f64 {
    5.0
}

fn is_default_target_seconds(seconds: &f64) -> bool {
    (*seconds - default_target_seconds()).abs() < 1e-9
}

impl ScriptMode {
    fn is_lined(&self) -> bool {
        *self == ScriptMode::Lined
    }
}

impl ScriptDocument {
    /// Editable setup rows above the writing position in a new screenplay.
    pub const LEADING_SETUP_ROWS: usize = 4;

    /// Maximum accepted plain text size and logical line count. Source text is untrusted input.
    pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
    pub const MAX_LINES: usize = 50_000;
    pub const MAX_LINE_BYTES: usize = 16_384;
    pub const MAX_SLATES: usize = 10_000;
    /// Bound stored horizontal geometry to 10,000 viewport widths.
    pub const MAX_THUMBNAIL_X: f32 = 10_000.0;
    pub const MAX_TAKES: usize = 50_000;
    pub const MAX_ANNOTATIONS: usize = 200_000;
    /// Maximum byte length of a script line role.
    pub const MAX_ROLE_BYTES: usize = 64;

    pub fn new() -> Self {
        Self { next_id: 1, ..Self::default() }
    }

    /// Validate a target duration in seconds: finite, between 0.1 and 3600.
    pub fn clean_seconds(seconds: f64) -> Result<f64, &'static str> {
        if !seconds.is_finite() || !(0.1..=3600.0).contains(&seconds) {
            return Err("a target duration must be between 0.1 and 3600 seconds");
        }
        Ok(seconds)
    }

    /// The resolved target duration of `line` in seconds: its own override, else its role's
    /// duration, else the document default.
    pub fn line_seconds(&self, line: &ScriptLine) -> f64 {
        line.target_seconds.or_else(|| line.role.as_deref().and_then(|role| self.role_durations.get(role).copied())).unwrap_or(self.default_duration_seconds)
    }

    /// Sum of the resolved target durations of all non-empty lines in seconds.
    pub fn total_seconds(&self) -> f64 {
        self.lines.iter().filter(|line| !line.text.trim().is_empty()).map(|line| self.line_seconds(line)).sum()
    }

    /// Trim `role`, turn an empty role into `None`, and refuse one that is too long or holds control
    /// characters.
    pub fn clean_role(role: Option<&str>) -> Result<Option<String>, &'static str> {
        let Some(role) = role.map(str::trim).filter(|role| !role.is_empty()) else { return Ok(None) };
        if role.len() > Self::MAX_ROLE_BYTES {
            return Err("a script line role exceeds the 64-byte limit");
        }
        if role.chars().any(char::is_control) {
            return Err("a script line role contains a control character");
        }
        Ok(Some(role.to_owned()))
    }

    /// Import logical lines without changing indentation, blank rows or repeated dialogue.
    /// A terminal line break is not interpreted as an extra blank line.
    pub fn from_text(text: &str) -> Result<Self, &'static str> {
        if text.len() > Self::MAX_TEXT_BYTES {
            return Err("script text exceeds the 4 MiB limit");
        }
        let mut doc = Self::new();
        if text.is_empty() {
            return Ok(doc);
        }
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        for row in body.split_terminator('\n') {
            if doc.lines.len() >= Self::MAX_LINES {
                return Err("script text exceeds the 50,000-line limit");
            }
            if row.len() > Self::MAX_LINE_BYTES.saturating_add(1) {
                return Err("a script line exceeds the 16 KiB limit");
            }
            let id = ScriptLineId(doc.alloc_id()?);
            let content = row.strip_suffix('\r').unwrap_or(row);
            if content.len() > Self::MAX_LINE_BYTES {
                return Err("a script line exceeds the 16 KiB limit");
            }
            doc.lines.push(ScriptLine {
                id,
                text: content.to_owned(),
                element: None,
                scene: None,
                page: None,
                role: None,
                target_seconds: None,
                media: None,
                shot: false,
            });
        }
        Ok(doc)
    }

    /// Import a simple Markdown/text social-media script. `#` headings become `Chapter` lines,
    /// `- ` / `* ` bullets become `B-roll` lines, `> ` quotes become `Key point` lines, and an
    /// explicit `[Hook] …`, `[B-roll] …` or other `[Role]` prefix sets that line's role. The
    /// document opens in [`ScriptMode::SocialMedia`].
    pub fn from_markdown(text: &str) -> Result<Self, &'static str> {
        if text.len() > Self::MAX_TEXT_BYTES {
            return Err("script text exceeds the 4 MiB limit");
        }
        let mut doc = Self::new();
        doc.mode = ScriptMode::SocialMedia;
        if text.is_empty() {
            return Ok(doc);
        }
        let body = text.strip_prefix('\u{feff}').unwrap_or(text);
        for row in body.split_terminator('\n') {
            if doc.lines.len() >= Self::MAX_LINES {
                return Err("script text exceeds the 50,000-line limit");
            }
            if row.len() > Self::MAX_LINE_BYTES.saturating_add(1) {
                return Err("a script line exceeds the 16 KiB limit");
            }
            let content = row.strip_suffix('\r').unwrap_or(row).trim();
            if content.len() > Self::MAX_LINE_BYTES {
                return Err("a script line exceeds the 16 KiB limit");
            }
            let id = ScriptLineId(doc.alloc_id()?);
            let (role, line_text) = markdown_row(content);
            doc.lines.push(ScriptLine {
                id,
                text: line_text.to_owned(),
                element: None,
                scene: None,
                page: None,
                role,
                target_seconds: None,
                media: None,
                shot: false,
            });
        }
        Ok(doc)
    }

    pub fn alloc_id(&mut self) -> Result<u64, &'static str> {
        let id = self.next_id;
        if id == 0 {
            return Err("script has exhausted its IDs");
        }
        self.next_id = id.checked_add(1).ok_or("script has exhausted its IDs")?;
        Ok(id)
    }

    /// Sum visible text and the line separators that a plain-text export would need.
    pub fn text_bytes(&self) -> Option<usize> {
        let characters = self.lines.iter().try_fold(0usize, |sum, row| sum.checked_add(row.text.len()))?;
        characters.checked_add(self.lines.len().saturating_sub(1))
    }

    pub fn annotation_count(&self) -> Option<usize> {
        self.slates.iter().flat_map(|slate| &slate.takes).try_fold(0usize, |sum, take| {
            sum.checked_add(take.marks.len()).and_then(|n| n.checked_add(take.offscreen_lines.len())).and_then(|n| n.checked_add(take.line_colors.len()))
        })
    }

    /// Validate untrusted serialized scripts before an editor can mutate them. Stable IDs are
    /// unique across all node types. Annotations may live on hidden lines outside candle
    /// coverage so shortening and re-expanding a take never discards editorial work.
    pub fn validate(&self) -> Result<(), String> {
        if self.lines.len() > Self::MAX_LINES || self.slates.len() > Self::MAX_SLATES {
            return Err("too many script lines or slates".into());
        }
        if self.text_bytes().is_none_or(|bytes| bytes > Self::MAX_TEXT_BYTES) {
            return Err("script text exceeds the 4 MiB limit".into());
        }
        let mut ids = BTreeSet::new();
        let mut greatest = 0;
        let mut accept_id = |id: u64| -> Result<(), String> {
            if id == 0 || !ids.insert(id) {
                return Err(format!("duplicate or zero script ID {id}"));
            }
            greatest = greatest.max(id);
            Ok(())
        };
        let mut positions = BTreeMap::new();
        for (index, row) in self.lines.iter().enumerate() {
            accept_id(row.id.0)?;
            if row.text.len() > Self::MAX_LINE_BYTES || row.scene.as_ref().is_some_and(|s| s.len() > 256) || row.page.as_ref().is_some_and(|s| s.len() > 256) {
                return Err("script line or Scene/Page label exceeds its size limit".into());
            }
            if Self::clean_role(row.role.as_deref()).is_err() || row.role.as_deref().is_some_and(|role| role != role.trim()) {
                return Err("script line role exceeds its size limit or is invalid".into());
            }
            if row.target_seconds.is_some_and(|seconds| Self::clean_seconds(seconds).is_err()) {
                return Err("script line target duration must be between 0.1 and 3600 seconds".into());
            }
            if let Some(link) = &row.media {
                if link.source_name.len() > 4096 {
                    return Err("script line media name exceeds its size limit".into());
                }
                if link.source.is_some_and(|id| id.0 == 0) {
                    return Err("script line media has a zero source ID".into());
                }
                if link.duration.is_some_and(|duration| duration <= Tick::ZERO) {
                    return Err("script line media duration must be positive".into());
                }
            }
            positions.insert(row.id, index);
        }
        if Self::clean_seconds(self.default_duration_seconds).is_err() {
            return Err("script default target duration must be between 0.1 and 3600 seconds".into());
        }
        for (role, seconds) in &self.role_durations {
            if Self::clean_role(Some(role)) != Ok(Some(role.clone())) || Self::clean_seconds(*seconds).is_err() {
                return Err("script role duration has an invalid role or duration".into());
            }
        }
        let mut take_count = 0usize;
        let mut annotation_count = 0usize;
        for slate in &self.slates {
            accept_id(slate.id.0)?;
            if slate.thumbnail_line.is_some_and(|line| !positions.contains_key(&line)) {
                return Err("script setup thumbnail refers to a missing line".into());
            }
            if slate.thumbnail_x.is_some_and(|x| !x.is_finite() || !(0.0..=Self::MAX_THUMBNAIL_X).contains(&x)) {
                return Err("script setup thumbnail position exceeds the horizontal canvas bounds".into());
            }
            if slate.name.len() > 4096 {
                return Err("script slate name exceeds its size limit".into());
            }
            take_count = take_count.checked_add(slate.takes.len()).ok_or("too many script takes")?;
            if take_count > Self::MAX_TAKES {
                return Err("too many script takes".into());
            }
            for take in &slate.takes {
                accept_id(take.id.0)?;
                if take.source_name.len() > 4096 {
                    return Err("script take source name exceeds its size limit".into());
                }
                if take.source.is_some_and(|id| id.0 == 0) {
                    return Err("script take has a zero source ID".into());
                }
                let Some((&a, &b)) = positions.get(&take.start_line).zip(positions.get(&take.end_line)) else {
                    return Err("script take refers to a missing line".into());
                };
                if a > b {
                    return Err("script take has reversed coverage".into());
                }
                annotation_count = annotation_count
                    .checked_add(take.offscreen_lines.len())
                    .and_then(|n| n.checked_add(take.marks.len()))
                    .and_then(|n| n.checked_add(take.line_colors.len()))
                    .ok_or("too many script annotations")?;
                if annotation_count > Self::MAX_ANNOTATIONS {
                    return Err("too many script annotations".into());
                }
                for line in &take.offscreen_lines {
                    if !positions.contains_key(line) {
                        return Err("off-screen annotation refers to a missing line".into());
                    }
                }
                let mut colored = BTreeSet::new();
                for entry in &take.line_colors {
                    if !colored.insert(entry.line) || !positions.contains_key(&entry.line) {
                        return Err("candle color is duplicated or refers to a missing line".into());
                    }
                }
                for mark in &take.marks {
                    accept_id(mark.id.0)?;
                    if !positions.contains_key(&mark.line) {
                        return Err("script mark refers to a missing line".into());
                    }
                }
            }
        }
        if self.next_id == 0 || self.next_id <= greatest {
            return Err("script next_id does not follow its object IDs".into());
        }
        Ok(())
    }

    pub fn line_index(&self, id: ScriptLineId) -> Option<usize> {
        self.lines.iter().position(|line| line.id == id)
    }

    pub fn take(&self, id: ScriptTakeId) -> Option<&ScriptTake> {
        self.slates.iter().flat_map(|slate| &slate.takes).find(|take| take.id == id)
    }

    pub fn take_mut(&mut self, id: ScriptTakeId) -> Option<&mut ScriptTake> {
        self.slates.iter_mut().flat_map(|slate| &mut slate.takes).find(|take| take.id == id)
    }

    pub fn line_range(&self, start: ScriptLineId, end: ScriptLineId) -> Option<(usize, usize)> {
        let a = self.line_index(start)?;
        let b = self.line_index(end)?;
        (a <= b).then_some((a, b))
    }

    /// First stored mark on a currently covered line, for the default thumbnail frame.
    /// Hidden marks remain in storage but cannot choose a visible thumbnail.
    pub fn first_visible_mark_time(&self, take: &ScriptTake) -> Option<Tick> {
        let (start, end) = self.line_range(take.start_line, take.end_line)?;
        take.marks.iter().find(|mark| self.line_index(mark.line).is_some_and(|row| (start..=end).contains(&row))).map(|mark| mark.source_time)
    }

    /// A deleted line loses its marks and annotations. Endpoints move to the nearest surviving
    /// line inside the old coverage, or the take is removed if no covered line remains.
    pub fn delete_line(&mut self, line: ScriptLineId) -> bool {
        let Some(index) = self.line_index(line) else { return false };
        let indexes: BTreeMap<ScriptLineId, usize> = self.lines.iter().enumerate().map(|(i, row)| (row.id, i)).collect();
        let ranges: BTreeMap<ScriptTakeId, Option<(ScriptLineId, ScriptLineId)>> = self
            .slates
            .iter()
            .flat_map(|slate| slate.takes.iter())
            .filter_map(|take| {
                let (&a, &b) = (indexes.get(&take.start_line)?, indexes.get(&take.end_line)?);
                if a > b {
                    return None;
                }
                let left = if a == index { a.saturating_add(1) } else { a };
                let right = if b == index { b.saturating_sub(1) } else { b };
                let kept = (left <= right).then(|| self.lines.get(left).zip(self.lines.get(right)).map(|(x, y)| (x.id, y.id))).flatten();
                Some((take.id, kept))
            })
            .collect();
        self.lines.remove(index);
        for slate in &mut self.slates {
            if slate.thumbnail_line == Some(line) {
                slate.thumbnail_line = None;
            }
            slate.takes.retain(|take| ranges.get(&take.id).is_none_or(Option::is_some));
            for take in &mut slate.takes {
                if let Some(Some((a, b))) = ranges.get(&take.id) {
                    take.start_line = *a;
                    take.end_line = *b;
                }
                take.marks.retain(|mark| mark.line != line);
                take.offscreen_lines.retain(|id| *id != line);
                take.line_colors.retain(|entry| entry.line != line);
            }
        }
        true
    }

    pub fn unbind_source(&mut self, source: ItemId) {
        for take in self.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
            if take.source == Some(source) {
                take.source = None;
            }
        }
        for line in &mut self.lines {
            if let Some(link) = &mut line.media
                && link.source == Some(source)
            {
                link.source = None;
            }
        }
    }

    /// The media linked to `line`, if any.
    pub fn line_media(&self, line: ScriptLineId) -> Option<&ScriptMediaLink> {
        self.lines.iter().find(|row| row.id == line)?.media.as_ref()
    }

    pub fn shift_source_time(&mut self, sources: &[ItemId], delta: Tick) {
        for take in self.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
            if take.source.is_some_and(|id| sources.contains(&id)) {
                for mark in &mut take.marks {
                    // Preserve signed time: a relink can place a mark before the new source's
                    // start. Cueing then reports it as unavailable instead of changing its frame.
                    mark.source_time = Tick(mark.source_time.0.saturating_sub(delta.0));
                }
            }
        }
        for line in &mut self.lines {
            if let Some(link) = &mut line.media
                && link.source.is_some_and(|id| sources.contains(&id))
                && let Some(source_in) = &mut link.source_in
            {
                *source_in = Tick(source_in.0.saturating_sub(delta.0));
            }
        }
    }

    pub fn unverified_marked_takes(&self, sources: &[ItemId], identity: Option<MediaIdentity>) -> usize {
        self.slates
            .iter()
            .flat_map(|slate| &slate.takes)
            .filter(|take| {
                take.source.is_some_and(|id| sources.contains(&id))
                    && !take.marks.is_empty()
                    && (take.source_identity.is_none() || take.source_identity != identity)
            })
            .count()
    }

    /// A media relink keeps Project item IDs and Script marks stable. Refresh linked takes'
    /// file identities after a verified or explicitly confirmed same-footage relink.
    pub fn relink_sources(&mut self, sources: &[ItemId], identity: Option<MediaIdentity>) {
        for take in self.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
            if take.source.is_some_and(|id| sources.contains(&id)) {
                take.source_identity = identity;
            }
        }
        for line in &mut self.lines {
            if let Some(link) = &mut line.media
                && link.source.is_some_and(|id| sources.contains(&id))
            {
                link.source_identity = identity;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_row_labels_and_indentation_round_trip_without_a_role() {
        let legacy = serde_json::json!({"id":1,"text":"    A line","scene":"1A","page":"3"});
        let row: ScriptLine = serde_json::from_value(legacy.clone()).unwrap();
        assert!(row.element.is_none());
        assert_eq!(serde_json::to_value(row).unwrap(), legacy);
    }

    #[test]
    fn text_import_preserves_logical_rows() {
        let doc = ScriptDocument::from_text("\u{feff} A\r\n\r\nA\n").unwrap();
        assert_eq!(doc.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), [" A", "", "A"]);
        assert_eq!(doc.lines.iter().map(|l| l.id.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(ScriptDocument::from_text(&"x".repeat(ScriptDocument::MAX_LINE_BYTES + 1)).is_err());
    }

    #[test]
    fn markdown_import_marks_social_media_mode_and_roles() {
        let doc = ScriptDocument::from_markdown("# Intro\n[Hook] Start strong\n- Show B-roll\n> Key idea\n[Custom Role] Hello\nPlain").unwrap();
        assert_eq!(doc.mode, ScriptMode::SocialMedia);
        let rows: Vec<_> = doc.lines.iter().map(|line| (line.role.as_deref(), line.text.as_str())).collect();
        assert_eq!(
            rows,
            [
                (Some("Chapter"), "Intro"),
                (Some("Hook"), "Start strong"),
                (Some("B-roll"), "Show B-roll"),
                (Some("Key point"), "Key idea"),
                (Some("Custom Role"), "Hello"),
                (None, "Plain"),
            ]
        );
        assert!(doc.validate().is_ok());
        assert!(ScriptDocument::clean_role(Some(&"x".repeat(ScriptDocument::MAX_ROLE_BYTES + 1))).is_err());
        let mut damaged = doc.clone();
        damaged.lines[0].role = Some("bad\nrole".into());
        assert!(damaged.validate().is_err());
        assert_eq!(ScriptDocument::from_text("Line").unwrap().mode, ScriptMode::Lined, "plain import stays lined");
    }

    #[test]
    fn script_pacing_resolves_line_role_and_default_seconds() {
        let mut doc = ScriptDocument::from_markdown("[Hook] Open\n# Chapter\n- B-roll\nPlain").unwrap();
        assert!((doc.total_seconds() - 20.0).abs() < 1e-9, "four lines of five seconds");
        doc.default_duration_seconds = 4.0;
        assert!((doc.total_seconds() - 16.0).abs() < 1e-9);
        doc.role_durations.insert("Hook".into(), 2.0);
        assert_eq!(doc.line_seconds(&doc.lines[0]), 2.0);
        assert!((doc.total_seconds() - 14.0).abs() < 1e-9);
        doc.lines[3].target_seconds = Some(1.5);
        assert_eq!(doc.line_seconds(&doc.lines[3]), 1.5);
        assert!((doc.total_seconds() - 11.5).abs() < 1e-9);
        assert!(doc.validate().is_ok());
        doc.lines[3].target_seconds = Some(0.0);
        assert!(doc.validate().is_err(), "a zero line target is refused");
        doc.lines[3].target_seconds = None;
        doc.default_duration_seconds = f64::NAN;
        assert!(doc.validate().is_err());
        doc.default_duration_seconds = 5.0;
        doc.role_durations.insert("bad\nrole".into(), 2.0);
        assert!(doc.validate().is_err());
    }

    #[test]
    fn deleting_a_line_discards_its_marks_but_keeps_remaining_coverage() {
        let mut doc = ScriptDocument::from_text("one\ntwo\nthree").unwrap();
        doc.slates.push(ScriptSlate {
            outline_color: ScriptColor::Default,
            id: ScriptSlateId(4),
            name: "setup".into(),
            thumbnail_line: None,
            thumbnail_x: None,
            takes: vec![ScriptTake {
                id: ScriptTakeId(5),
                source: Some(ItemId(9)),
                source_name: "clip".into(),
                start_line: ScriptLineId(1),
                end_line: ScriptLineId(3),
                thumbnail_time: None,
                color: ScriptColor::Blue,
                line_colors: vec![ScriptLineColor { line: ScriptLineId(2), color: ScriptColor::Rose }],
                offscreen_lines: vec![ScriptLineId(2)],
                marks: vec![ScriptMark { id: ScriptMarkId(6), line: ScriptLineId(2), source_time: Tick(42) }],
                source_identity: None,
            }],
        });
        assert!(doc.delete_line(ScriptLineId(2)));
        let take = doc.take(ScriptTakeId(5)).unwrap();
        assert_eq!((take.start_line.0, take.end_line.0), (1, 3));
        assert!(take.marks.is_empty());
        assert!(take.offscreen_lines.is_empty());
        assert!(take.line_colors.is_empty());
        assert_eq!(doc.lines.len(), 2);
    }

    #[test]
    fn validator_rejects_duplicate_and_stale_ids_but_keeps_hidden_marks() {
        let mut doc = ScriptDocument::from_text("first\nsecond").unwrap();
        assert!(doc.validate().is_ok());
        doc.lines[1].id = doc.lines[0].id;
        assert!(doc.validate().is_err());
        doc.lines[1].id = ScriptLineId(2);
        doc.next_id = 2;
        assert!(doc.validate().is_err());
        doc.next_id = 4;
        doc.slates.push(ScriptSlate {
            outline_color: ScriptColor::Default,
            id: ScriptSlateId(3),
            name: "setup".into(),
            thumbnail_line: None,
            thumbnail_x: None,
            takes: vec![ScriptTake {
                id: ScriptTakeId(4),
                source: None,
                source_name: "gone".into(),
                start_line: ScriptLineId(1),
                end_line: ScriptLineId(1),
                thumbnail_time: None,
                color: ScriptColor::Blue,
                line_colors: vec![],
                offscreen_lines: vec![],
                marks: vec![ScriptMark { id: ScriptMarkId(5), line: ScriptLineId(2), source_time: Tick(-100) }],
                source_identity: None,
            }],
        });
        doc.next_id = 6;
        assert!(doc.validate().is_ok(), "hidden marks and signed source times remain valid stored data");
        assert_eq!(doc.first_visible_mark_time(doc.take(ScriptTakeId(4)).unwrap()), None);
        doc.slates[0].takes[0].end_line = ScriptLineId(2);
        assert_eq!(doc.first_visible_mark_time(doc.take(ScriptTakeId(4)).unwrap()), Some(Tick(-100)));
        doc.slates[0].takes[0].marks[0].line = ScriptLineId(99);
        assert!(doc.validate().is_err(), "marks on deleted or nonexistent lines remain invalid");
    }
}
