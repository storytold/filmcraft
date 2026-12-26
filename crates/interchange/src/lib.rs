//! Timeline interchange for FilmCraft: import and export of
//!
//! - **CMX 3600 EDL** (`.edl`) with the common comment extensions (`* FROM CLIP NAME:`,
//!   `* SOURCE FILE:`, `* LOC:`), `M2` speed lines, dissolves, wipes, key events, audio channels and
//!   drop-frame timecode ([`edl`]);
//! - **Final Cut Pro 7 XML** (`xmeml` v4/v5, the dialect Premiere Pro reads and writes) ([`craft_timeline::fcp7`]);
//! - **FCPXML** 1.9–1.11 (`fcpxml`);
//! - **OpenTimelineIO** JSON (`.otio`) (`otio`);
//! - **AAF** (`.aaf`, Edit Protocol, structured storage) ([`aaf`]);
//! - **OMF Interchange 2.0** (`.omf`, Bento) for audio post ([`omf`]).
//!
//! AAF and OMF can embed or consolidate audio: [`essence::audio_needs`] lists what the caller
//! (the engine) has to render, and [`essence::MediaOptions`] passes the result back in.
//!
//! Every importer returns a standalone [`Project`] fragment ([`Imported`]) that the caller merges into
//! the open project with [`merge_into`], plus a [`Report`] of everything that could not be represented
//! (unmapped effects, speed ramps, …). Exporters take a sequence of a project and never fail on
//! unsupported features either; they record them in the report instead.
//!
//! All time math is exact on [`filmcraft_time::Tick`]s: document frame counts, SMPTE timecode and
//! rational seconds (`1001/24000s`) map onto ticks without rounding for every broadcast rate.
//!
//! This crate is L2: it does no file I/O. Media references are strings (absolute paths, or paths
//! resolved against the `base_dir` passed to the importer); the engine probes/relinks them.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod aaf;
pub mod ale;
pub mod edl;
pub mod essence;
#[cfg(test)]
#[allow(dead_code, reason = "Legacy parser fixtures retained for their regression tests")]
mod fcpxml;
pub mod omf;

mod common;
mod comp;
mod timeline_model;
pub use craft_audio::essence_pcm as wav;
#[cfg(test)]
mod xml;

use std::collections::{BTreeMap, HashMap};

use filmcraft_project::{Bin, BinEntry, BinId, ClipId, EffectInstance, ItemId, ItemKind, MarkerId, ParamValue, Project, Sequence, TrackId, TransitionId};
use filmcraft_time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};

pub use common::{file_url_to_path, path_to_file_url, resolve_path};
pub use comp::ExtractedMedia;

/// The sequences the XML writers (FCP7 XML, FCPXML) put in their file: `root` and each sequence a
/// clip reaches (through subclips too), every sequence once however many clips use it. They write a
/// nested child at any depth, so the visited set is the only limit. Bins and sequences no clip
/// reaches are not written, so they are not here. AAF has a depth limit and reuses a nested
/// composition, so it takes the sequences its composition builder wrote instead (`comp::from_project`).
fn written_sequences(project: &Project, root: ItemId) -> Vec<&Sequence> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        match project.items.get(&id).map(|item| &item.kind) {
            Some(filmcraft_project::ItemKind::Sequence(seq)) => {
                out.push(seq.as_ref());
                pending.extend(seq.all_tracks().flat_map(|t| &t.items).map(|c| c.item));
            }
            Some(filmcraft_project::ItemKind::Subclip { parent, .. }) => pending.push(*parent),
            _ => {}
        }
    }
    out
}

fn saved_fade(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_fade(&effect.effect)
        && !matches!(effect.param(filmcraft_project::effect::REFERENCE_FADE).map(|p| &p.value), Some(ParamValue::Bool(true)))
}

/// The warning for each Exponential Fade saved with FilmCraft's earlier curve that an export writes.
const SAVED_FADE_WARN: &str =
    "An Exponential Fade from an older project uses FilmCraft's earlier curve; it gets the current curve when this file is read back.";

/// EDL, FCP7 XML, AAF and OMF name an Exponential Fade without its curve, and one read back from
/// them gets the current curve (`filmcraft_project::effect::REFERENCE_FADE`). Warn once for each
/// transition on the exported `tracks` saved before that curve (no flag), whose sound changes.
/// An EDL without EFFECT NAME comments writes only `D`, so the effect is not named at all on
/// read back: audio becomes Constant Power and video Cross Dissolve, not an Exponential Fade.
///
/// The warning for each Exponential Fade (saved or current) that an EDL without EFFECT NAME
/// comments loses: only `D` is written, so it reads back as Constant Power on audio and Cross
/// Dissolve on video, not as an Exponential Fade.
const UNNAMED_FADE_WARN: &str = "An Exponential Fade is written as a plain dissolve (D) with no EFFECT NAME comment; it reads back as Constant Power on audio and Cross Dissolve on video, not as an Exponential Fade.";

/// Whether an Exponential Fade on `tracks` loses its identity when no EFFECT NAME comment is
/// written: a saved one loses its curve and its name, a current one loses its name alone.
/// Used by `warn_saved_fades` only, when `effect_names` is off.
fn unnamed_fade(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_fade(&effect.effect)
}

fn warn_saved_fades<'a>(tracks: impl IntoIterator<Item = &'a filmcraft_project::Track>, report: &mut Report, effect_names: bool) {
    if effect_names {
        let saved = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| saved_fade(&t.effect)).count();
        report.push_n(Level::Warning, SAVED_FADE_WARN, u32::try_from(saved).unwrap_or(u32::MAX));
        return;
    }
    let unnamed = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| unnamed_fade(&t.effect)).count();
    report.push_n(Level::Warning, UNNAMED_FADE_WARN, u32::try_from(unnamed).unwrap_or(u32::MAX));
}

/// Warn once when an export cannot carry exact marker metadata, including nested/source markers.
fn warn_marker_metadata_loss(project: &Project, sequence: ItemId, report: &mut Report) {
    if !project.custom_colors.is_empty() {
        report.warn("This format does not preserve the saved custom-color palette or its swatch names. Use a FilmCraft project or OTIO to retain the palette.");
    }
    let mut pending = std::collections::BTreeSet::from([sequence]);
    let mut seen = std::collections::BTreeSet::new();
    let extra = |m: &filmcraft_project::Marker| m.custom_color.is_some() || !m.author.is_empty() || !m.url.is_empty();
    while let Some(id) = pending.pop_first() {
        if !seen.insert(id) {
            continue;
        }
        let Some(item) = project.item(id) else { continue };
        let has_extra = item.custom_label_color.is_some()
            || match &item.kind {
                ItemKind::Sequence(seq) => {
                    let mut found = seq.markers.iter().any(extra);
                    for clip in seq.all_tracks().flat_map(|track| &track.items) {
                        found |= clip.markers.iter().any(extra) || clip.custom_label_color.is_some();
                        if !seen.contains(&clip.item) {
                            pending.insert(clip.item);
                        }
                    }
                    found
                }
                ItemKind::Media(media) => media.markers.iter().any(extra),
                ItemKind::Subclip { parent, .. } => {
                    if !seen.contains(parent) {
                        pending.insert(*parent);
                    }
                    false
                }
                _ => false,
            };
        if has_extra {
            report.warn("This format does not preserve marker authors or exact custom colors (including clip labels), or marker URLs. Use a FilmCraft project or OTIO for those properties.");
            return;
        }
    }
}

fn saved_bars(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_bars(&effect.effect)
        && !matches!(effect.param(filmcraft_project::effect::REFERENCE_BARS).map(|p| &p.value), Some(ParamValue::Bool(true)))
}

/// The warning for each Iris Cross saved with its earlier cross that an export writes.
const SAVED_BARS_WARN: &str = "An Iris Cross from an older project grows its cross from the centre; it gets full-length bars when this file is read back.";

/// EDL, FCP7 XML, FCPXML and AAF name an Iris Cross without its shape, and one read back from them
/// gets full-length bars (`filmcraft_project::effect::REFERENCE_BARS`). Warn once for each
/// transition on the exported `tracks` saved before that change (no flag), whose picture changes.
/// An EDL without EFFECT NAME comments writes only `D`, so an Iris Cross is not named at all on
/// read back: it becomes Cross Dissolve, not an Iris Cross.
///
/// The warning for each Iris Cross (saved or current) that an EDL without EFFECT NAME comments
/// loses: only `D` is written, so it reads back as Cross Dissolve, not as an Iris Cross.
const UNNAMED_BARS_WARN: &str =
    "An Iris Cross is written as a plain dissolve (D) with no EFFECT NAME comment; it reads back as Cross Dissolve, not as an Iris Cross.";

/// Whether an Iris Cross on `tracks` loses its identity when no EFFECT NAME comment is written:
/// a saved one loses its shape and its name, a current one loses its name alone.
/// Used by `warn_saved_bars` only, when `effect_names` is off.
fn unnamed_bars(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_bars(&effect.effect)
}

fn warn_saved_bars<'a>(tracks: impl IntoIterator<Item = &'a filmcraft_project::Track>, report: &mut Report, effect_names: bool) {
    if effect_names {
        let saved = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| saved_bars(&t.effect)).count();
        report.push_n(Level::Warning, SAVED_BARS_WARN, u32::try_from(saved).unwrap_or(u32::MAX));
        return;
    }
    let unnamed = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| unnamed_bars(&t.effect)).count();
    report.push_n(Level::Warning, UNNAMED_BARS_WARN, u32::try_from(unnamed).unwrap_or(u32::MAX));
}

/// An interchange format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Format {
    /// CMX 3600 edit decision list.
    Edl,
    /// Final Cut Pro 7 XML interchange (`xmeml`), as read/written by Premiere Pro.
    Fcp7Xml,
    /// Final Cut Pro X XML (1.9–1.11).
    Fcpxml,
    /// OpenTimelineIO JSON.
    Otio,
    /// Advanced Authoring Format (AAF Edit Protocol, structured storage).
    Aaf,
    /// OMF Interchange 2.0 (Bento container).
    Omf,
    /// Premiere Pro project (`.prproj`: gzip-compressed XML), read through `craft-prproj`. Found by
    /// its extension. Import only: it is not in [`Format::ALL`], and [`export`] refuses it.
    Prproj,
}

impl Format {
    /// The formats FilmCraft both imports and exports. [`Format::Prproj`] is import only.
    pub const ALL: [Format; 6] = [Format::Edl, Format::Fcp7Xml, Format::Fcpxml, Format::Otio, Format::Aaf, Format::Omf];

    pub fn name(self) -> &'static str {
        match self {
            Format::Edl => "CMX 3600 EDL",
            Format::Fcp7Xml => "Final Cut Pro XML",
            Format::Fcpxml => "FCPXML",
            Format::Otio => "OpenTimelineIO",
            Format::Aaf => "AAF",
            Format::Omf => "OMF",
            Format::Prproj => "Premiere Pro project",
        }
    }

    /// Default file extension (without the dot).
    pub fn extension(self) -> &'static str {
        match self {
            Format::Edl => "edl",
            Format::Fcp7Xml => "xml",
            Format::Fcpxml => "fcpxml",
            Format::Otio => "otio",
            Format::Aaf => "aaf",
            Format::Omf => "omf",
            Format::Prproj => "prproj",
        }
    }

    /// Format for a file extension (case-insensitive, with or without the dot). `.xml` is ambiguous
    /// between xmeml and FCPXML; use [`detect`] when the bytes are available.
    pub fn from_extension(ext: &str) -> Option<Format> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "edl" => Some(Format::Edl),
            "xml" => Some(Format::Fcp7Xml),
            "fcpxml" | "fcpxmld" => Some(Format::Fcpxml),
            "otio" => Some(Format::Otio),
            "aaf" => Some(Format::Aaf),
            "omf" | "omfi" => Some(Format::Omf),
            "prproj" => Some(Format::Prproj),
            _ => None,
        }
    }
}

/// Sniff the format of a document from its bytes, using the file extension as a hint.
pub fn detect(bytes: &[u8], extension: Option<&str>) -> Option<Format> {
    // Premiere saves gzip-compressed XML that nothing else here reads, so the name decides; a damaged
    // file then gets the Premiere reader's parse error, not "unsupported".
    if extension.and_then(Format::from_extension) == Some(Format::Prproj) {
        return Some(Format::Prproj);
    }
    if aaf::sniff(bytes) {
        return Some(Format::Aaf);
    }
    if omf::sniff(bytes) && extension.is_none_or(|e| matches!(Format::from_extension(e), None | Some(Format::Omf))) {
        return Some(Format::Omf);
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    if head.starts_with('<') {
        if head.contains("<xmeml") {
            return Some(Format::Fcp7Xml);
        }
        if head.contains("<fcpxml") {
            return Some(Format::Fcpxml);
        }
        return extension.and_then(Format::from_extension).filter(|f| matches!(f, Format::Fcp7Xml | Format::Fcpxml));
    }
    if head.starts_with('{') {
        if head.contains("\"OTIO_SCHEMA\"") {
            return Some(Format::Otio);
        }
        return extension.and_then(Format::from_extension).filter(|f| *f == Format::Otio);
    }
    if edl::looks_like_edl(head) {
        return Some(Format::Edl);
    }
    extension.and_then(Format::from_extension).filter(|f| *f == Format::Edl)
}

/// Error from an importer or exporter. Unsupported *features* never error; they go in the [`Report`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("{format} parse error: {message}")]
    Parse { format: &'static str, message: String },
    #[error("the document contains no timeline")]
    Empty,
    #[error("no sequence {0:?} in the project")]
    NoSequence(ItemId),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub(crate) fn parse(format: Format, message: impl Into<String>) -> Error {
        Error::Parse { format: format.name(), message: message.into() }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Severity of a report entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Level {
    /// Informational (an assumption the importer made).
    Info,
    /// Something was dropped or approximated.
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportEntry {
    pub level: Level,
    pub message: String,
    /// How many times this message occurred.
    pub count: u32,
}

/// What an import/export could not represent exactly. Identical messages are merged with a count.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub entries: Vec<ReportEntry>,
}

/// Sequences nested inside each other that an importer follows before treating the rest as a gap;
/// every level is a native recursion in the FCP7 and FCPXML readers.
pub const MAX_NESTING_DEPTH: usize = 64;

/// Distinct messages a report keeps; a document can produce one per element, so beyond this
/// they collapse into a single counted entry (the lookup in [`Report::push`] stays bounded too).
pub const MAX_REPORT_ENTRIES: usize = 2000;

impl Report {
    pub fn push(&mut self, level: Level, message: impl Into<String>) {
        self.push_n(level, message, 1);
    }
    /// Record `count` occurrences of one message in a single step.
    pub fn push_n(&mut self, level: Level, message: impl Into<String>, count: u32) {
        if count == 0 {
            return;
        }
        let mut message = message.into();
        if self.entries.len() >= MAX_REPORT_ENTRIES && !self.entries.iter().any(|e| e.level == level && e.message == message) {
            message = "further diagnostics omitted".into();
        }
        if let Some(e) = self.entries.iter_mut().find(|e| e.level == level && e.message == message) {
            e.count = e.count.saturating_add(count);
        } else {
            self.entries.push(ReportEntry { level, message, count });
        }
    }
    pub fn warn(&mut self, message: impl Into<String>) {
        self.push(Level::Warning, message);
    }
    pub fn info(&mut self, message: impl Into<String>) {
        self.push(Level::Info, message);
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn warnings(&self) -> impl Iterator<Item = &ReportEntry> {
        self.entries.iter().filter(|e| e.level == Level::Warning)
    }
    pub fn has_warnings(&self) -> bool {
        self.warnings().next().is_some()
    }
    /// Whether any entry contains `needle` (case-insensitive).
    pub fn mentions(&self, needle: &str) -> bool {
        let n = needle.to_ascii_lowercase();
        self.entries.iter().any(|e| e.message.to_ascii_lowercase().contains(&n))
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for e in &self.entries {
            let lvl = match e.level {
                Level::Info => "info",
                Level::Warning => "warning",
            };
            if e.count > 1 {
                writeln!(f, "{lvl}: {} (×{})", e.message, e.count)?;
            } else {
                writeln!(f, "{lvl}: {}", e.message)?;
            }
        }
        Ok(())
    }
}

/// The result of an import: a standalone project fragment.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// Bins, media items and sequences read from the document (ids local to this fragment).
    pub project: Project,
    /// Top-level sequences, in document order (nested sequences are items too but not listed here).
    pub sequences: Vec<ItemId>,
}

/// Import options beyond the defaults of [`import`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportOptions {
    /// Directory relative media paths are resolved against (normally the document's directory).
    pub base_dir: Option<String>,
    /// EDLs carry no frame rate: the rate to interpret timecode at (default: guessed, 29.97 for
    /// drop-frame lists, else 24 unless frame fields show otherwise).
    pub edl_frame_rate: Option<FrameRate>,
    /// Name for documents without a title (EDL without `TITLE:`).
    pub name: Option<String>,
}

/// Import a document. `base_dir` resolves relative media paths.
pub fn import(bytes: &[u8], format: Format, base_dir: Option<&str>) -> Result<(Imported, Report)> {
    import_with(bytes, format, &ImportOptions { base_dir: base_dir.map(str::to_string), ..Default::default() })
}

/// Import a document with explicit options.
///
/// AAF and OMF documents may embed audio: [`aaf::import`] / [`omf::import`] also return it.
pub fn import_with(bytes: &[u8], format: Format, opts: &ImportOptions) -> Result<(Imported, Report)> {
    if matches!(format, Format::Aaf | Format::Omf) {
        let (imported, extracted, mut report) = if format == Format::Aaf { aaf::import(bytes, opts)? } else { omf::import(bytes, opts)? };
        if !extracted.is_empty() {
            report.warn(format!("{} embedded audio file(s) were not extracted", extracted.len()));
        }
        return Ok((imported, report));
    }
    if format == Format::Prproj {
        // gzip or plain XML: `craft-prproj` takes the bytes as they are on disk.
        let mut report = Report::default();
        let mut imported = timeline_model::import_prproj(bytes, opts, &mut report)?;
        finish_import(&mut imported, &mut report)?;
        return Ok((imported, report));
    }
    let text = decode_text(bytes);
    let mut report = Report::default();
    let imported = match format {
        Format::Edl => edl::import(&text, opts, &mut report)?,
        Format::Fcp7Xml => timeline_model::import_fcp7(&text, opts, &mut report)?,
        Format::Fcpxml => timeline_model::import_fcpxml(&text, opts, &mut report)?,
        Format::Otio => timeline_model::import_otio(&text, opts, &mut report)?,
        Format::Aaf | Format::Omf => return Err(Error::Other("AAF / OMF are binary documents".into())),
        Format::Prproj => return Err(Error::Other("Premiere Pro projects are binary documents".into())),
    };
    let mut imported = imported;
    finish_import(&mut imported, &mut report)?;
    Ok((imported, report))
}

/// The last step of every import ([`import_with`], [`aaf::import`], [`omf::import`]): bound what
/// the frame arithmetic can't hold ([`bound_start_timecodes`]), then keep every sequence within the
/// time range a saved project can be opened with ([`bound_sequence_times`]).
pub(crate) fn finish_import(imported: &mut Imported, report: &mut Report) -> Result<()> {
    bound_start_timecodes(imported, report);
    bound_sequence_times(imported, report)
}

/// Project load refuses a sequence that fails `Sequence::check_bounds`, so an imported clip past
/// the supported time range (an FCPXML `offset` of 10 000 000 s) was saved into a project that no
/// longer opened (#2786). Repaired here, with a warning, as other out-of-range values are: marks
/// and a work area outside the range are cleared, a clip, transition or caption that runs past it
/// is shortened to end there, and one that starts outside it is left out (with the transitions into
/// and out of it). A sequence that still fails the check (its settings: the host decides about
/// those) refuses the import.
pub(crate) fn bound_sequence_times(imported: &mut Imported, report: &mut Report) -> Result<()> {
    use filmcraft_project::bounded_time_range as bounded;
    // Shortened to end at Tick::MAX if it starts inside the range; None to leave it out.
    let fit = |start: Tick, duration: Tick| -> Option<Tick> {
        if bounded(start, duration) {
            Some(duration)
        } else if bounded(start, Tick::ZERO) && duration > Tick::ZERO {
            let room = Tick(Tick::MAX.0.saturating_sub(start.0));
            (room > Tick::ZERO).then_some(room)
        } else {
            None
        }
    };
    for item in imported.project.items.values_mut() {
        let name = item.name.clone();
        let Some(seq) = item.as_sequence_mut() else { continue };
        let mut changed = 0usize;
        for mark in [&mut seq.mark_in, &mut seq.mark_out] {
            if mark.is_some_and(|t| !bounded(t, Tick::ZERO)) {
                *mark = None;
                changed += 1;
            }
        }
        if seq.work_area.is_some_and(|r| !bounded(r.start, r.duration)) {
            seq.work_area = None;
            changed += 1;
        }
        for track in seq.all_tracks_mut() {
            let before = track.items.len() + track.transitions.len();
            track.items.retain_mut(|it| match fit(it.start, it.duration) {
                Some(d) => {
                    changed += usize::from(d != it.duration);
                    it.duration = d;
                    true
                }
                None => false,
            });
            // A transition into or out of a clip left out goes with it.
            let kept: std::collections::HashSet<ClipId> = track.items.iter().map(|it| it.id).collect();
            track.transitions.retain(|t| t.from.is_none_or(|c| kept.contains(&c)) && t.to.is_none_or(|c| kept.contains(&c)));
            track.transitions.retain_mut(|t| match fit(t.start, t.duration) {
                Some(d) => {
                    changed += usize::from(d != t.duration);
                    t.duration = d;
                    true
                }
                None => false,
            });
            changed += before.saturating_sub(track.items.len() + track.transitions.len());
        }
        for track in &mut seq.caption_tracks {
            let before = track.captions.len();
            track.captions.retain_mut(|c| match fit(c.start, c.duration) {
                Some(d) => {
                    changed += usize::from(d != c.duration);
                    c.duration = d;
                    true
                }
                None => false,
            });
            changed += before.saturating_sub(track.captions.len());
        }
        if changed > 0 {
            report.warn(format!("sequence \"{name}\": {changed} item(s) beyond the supported time range were shortened or left out"));
        }
        if seq.settings.validate().is_ok() {
            seq.check_bounds().map_err(|e| Error::Other(format!("sequence \"{name}\" cannot be imported: {e}")))?;
        }
    }
    Ok(())
}

/// Start timecodes beyond this many frames (about 100 hours at the highest accepted rate) are not
/// timecodes: a value near `i64::MAX` made the export overflow adding frame numbers to it.
const MAX_START_TIMECODE: u64 = 360_000_000_000;

/// Reset what a document carries beyond what the frame arithmetic can hold, and say so: frame rates
/// above `common::MAX_RATE` per second (an FCPXML `frameDuration` of `1/9223372036854775807s` made
/// `frames_round` overflow on export) and start timecodes beyond `MAX_START_TIMECODE` frames. One pass
/// after every import, so no format can let such a number through.
pub(crate) fn bound_start_timecodes(imported: &mut Imported, report: &mut Report) {
    for item in imported.project.items.values_mut() {
        let name = item.name.clone();
        if let Some(seq) = item.as_sequence_mut() {
            if !common::plausible_rate(seq.settings.frame_rate) {
                report.warn(format!("sequence \"{name}\" has an implausible frame rate ({}); the default was used", seq.settings.frame_rate));
                seq.settings.frame_rate = FrameRate::default();
            }
            if seq.start_timecode.unsigned_abs() > MAX_START_TIMECODE {
                report.warn(format!("sequence \"{name}\" has an out-of-range start timecode ({} frames); it starts at 0", seq.start_timecode));
                seq.start_timecode = 0;
            }
        } else if let Some(media) = item.as_media_mut() {
            if let Some(v) = media.info.video.as_mut()
                && !common::plausible_rate(v.frame_rate)
            {
                report.warn(format!("media \"{name}\" has an implausible frame rate ({}); the default was used", v.frame_rate));
                v.frame_rate = FrameRate::default();
            }
            if media.info.start_timecode.is_some_and(|tc| tc.unsigned_abs() > MAX_START_TIMECODE) {
                report.warn(format!("media \"{name}\" has an out-of-range start timecode; it was ignored"));
                media.info.start_timecode = None;
            }
        }
    }
}

fn saved_brighter(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_brighter(&effect.effect)
        && !matches!(effect.param(filmcraft_project::effect::REFERENCE_BRIGHTER).map(|p| &p.value), Some(ParamValue::Bool(true)))
}

/// The warning for each Non-Additive Dissolve saved with its earlier fades that an export writes.
const SAVED_BRIGHTER_WARN: &str = "A Non-Additive Dissolve from an older project fades each clip before keeping the brighter one; it keeps the brighter clip throughout when this file is read back.";

/// EDL, FCP7 XML, FCPXML and AAF name a Non-Additive Dissolve without how it compares, and one read
/// back from them keeps the brighter clip throughout (`filmcraft_project::effect::REFERENCE_BRIGHTER`).
/// Warn once for each transition on the exported `tracks` saved before that change (no flag), whose
/// picture changes.
/// An EDL without EFFECT NAME comments writes only `D`, so a Non-Additive Dissolve is not named
/// at all on read back: it becomes Cross Dissolve, not a Non-Additive Dissolve.
///
/// The warning for each Non-Additive Dissolve (saved or current) that an EDL without EFFECT NAME
/// comments loses: only `D` is written, so it reads back as Cross Dissolve, not as a
/// Non-Additive Dissolve.
const UNNAMED_BRIGHTER_WARN: &str =
    "A Non-Additive Dissolve is written as a plain dissolve (D) with no EFFECT NAME comment; it reads back as Cross Dissolve, not as a Non-Additive Dissolve.";

/// Whether a Non-Additive Dissolve on `tracks` loses its identity when no EFFECT NAME comment is
/// written: a saved one loses its comparison and its name, a current one loses its name alone.
/// Used by `warn_saved_brighter` only, when `effect_names` is off.
fn unnamed_brighter(effect: &EffectInstance) -> bool {
    filmcraft_project::effect::has_reference_brighter(&effect.effect)
}

fn warn_saved_brighter<'a>(tracks: impl IntoIterator<Item = &'a filmcraft_project::Track>, report: &mut Report, effect_names: bool) {
    if effect_names {
        let saved = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| saved_brighter(&t.effect)).count();
        report.push_n(Level::Warning, SAVED_BRIGHTER_WARN, u32::try_from(saved).unwrap_or(u32::MAX));
        return;
    }
    let unnamed = tracks.into_iter().flat_map(|t| &t.transitions).filter(|t| unnamed_brighter(&t.effect)).count();
    report.push_n(Level::Warning, UNNAMED_BRIGHTER_WARN, u32::try_from(unnamed).unwrap_or(u32::MAX));
}

fn decode_text(bytes: &[u8]) -> String {
    // UTF-8 (with or without BOM); fall back to Latin-1 for old EDLs.
    let b = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// How EDL reel names are derived from media.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReelMode {
    /// From the media file name (without extension), sanitised and truncated.
    #[default]
    FileName,
    /// From the clip name.
    ClipName,
    /// Every event uses reel `AX` (clip names/source files identify the media in comments).
    Ax,
}

/// EDL export options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdlOptions {
    /// Video track to export (0 = V1). `None` exports audio only.
    pub video_track: Option<usize>,
    /// Audio tracks to include (0 = A1); at most four (A, A2, A3, A4).
    pub audio_tracks: Vec<usize>,
    pub reel_mode: ReelMode,
    /// Maximum reel name length: 8 (strict CMX 3600) or 32 (extended).
    pub reel_len: usize,
    /// Write `* FROM CLIP NAME:` / `* TO CLIP NAME:` comments.
    pub clip_names: bool,
    /// Write `* SOURCE FILE:` comments.
    pub source_files: bool,
    /// Write `* EFFECT NAME:` comments for transitions.
    pub effect_names: bool,
    /// Write sequence markers as `* LOC:` comments.
    pub markers: bool,
}

impl Default for EdlOptions {
    fn default() -> Self {
        Self {
            video_track: Some(0),
            audio_tracks: vec![0, 1, 2, 3],
            reel_mode: ReelMode::FileName,
            reel_len: 8,
            clip_names: true,
            source_files: true,
            effect_names: true,
            markers: true,
        }
    }
}

/// FCPXML document version to write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FcpxmlVersion {
    V1_9,
    #[default]
    V1_10,
    V1_11,
}

impl FcpxmlVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            FcpxmlVersion::V1_9 => "1.9",
            FcpxmlVersion::V1_10 => "1.10",
            FcpxmlVersion::V1_11 => "1.11",
        }
    }
}

/// Export options.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportOptions {
    /// Write media paths relative to this directory where possible (EDL `SOURCE FILE`, OTIO
    /// `target_url`). XML formats always use absolute `file://` URLs for absolute paths.
    pub relative_to: Option<String>,
    /// Document/title name (default: the sequence name).
    pub name: Option<String>,
    pub edl: EdlOptions,
    /// `xmeml` version attribute (4 or 5).
    pub xmeml_version: u32,
    pub fcpxml_version: FcpxmlVersion,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { relative_to: None, name: None, edl: EdlOptions::default(), xmeml_version: 4, fcpxml_version: FcpxmlVersion::default() }
    }
}

/// Export `sequence` of `project` (and the media/nested sequences it uses).
pub fn export(project: &Project, sequence: ItemId, format: Format, opts: &ExportOptions) -> Result<(Vec<u8>, Report)> {
    if project.sequence(sequence).is_none() {
        return Err(Error::NoSequence(sequence));
    }
    if format == Format::Aaf {
        return aaf::export(project, sequence, &aaf::AafOptions { name: opts.name.clone(), ..Default::default() });
    }
    if format == Format::Omf {
        return omf::export(project, sequence, &omf::OmfOptions { name: opts.name.clone(), ..Default::default() });
    }
    let mut report = Report::default();
    let text = match format {
        Format::Edl => edl::export(project, sequence, opts, &mut report)?,
        Format::Fcp7Xml => timeline_model::export_fcp7(project, sequence, opts, &mut report)?,
        Format::Fcpxml => timeline_model::export_fcpxml(project, sequence, opts, &mut report)?,
        Format::Otio => timeline_model::export_otio(project, sequence, opts, &mut report)?,
        Format::Aaf | Format::Omf => return Err(Error::Other("AAF / OMF are binary documents".into())),
        Format::Prproj => return Err(Error::Other("Premiere Pro projects are read, not written".into())),
    };
    Ok((text.into_bytes(), report))
}

/// Premiere's "Export ▸ EDL" with one list per video track: returns `(suggested suffix, document)`
/// for every non-empty video track (`"V1"`, `"V2"`, …). Audio tracks go in the V1 list.
pub fn export_edl_per_track(project: &Project, sequence: ItemId, opts: &ExportOptions) -> Result<(Vec<(String, Vec<u8>)>, Report)> {
    let seq = project.sequence(sequence).ok_or(Error::NoSequence(sequence))?;
    let mut report = Report::default();
    let mut out = Vec::new();
    for (i, t) in seq.video_tracks.iter().enumerate() {
        if t.items.is_empty() {
            continue;
        }
        let mut o = opts.clone();
        o.edl.video_track = Some(i);
        if !out.is_empty() {
            o.edl.audio_tracks.clear();
        }
        let text = edl::export(project, sequence, &o, &mut report)?;
        out.push((format!("V{}", i + 1), text.into_bytes()));
    }
    if out.is_empty() {
        let text = edl::export(project, sequence, opts, &mut report)?;
        out.push(("V1".into(), text.into_bytes()));
    }
    Ok((out, report))
}

/// Merge an imported fragment into `target`, re-allocating every id so nothing collides. The
/// fragment's root children go into `bin` (or the root). Returns the new ids of the fragment's
/// top-level sequences.
pub fn merge_into(target: &mut Project, fragment: Imported, bin: Option<BinId>) -> Vec<ItemId> {
    let Imported { project: frag, sequences } = fragment;
    for color in &frag.custom_colors {
        if !target.custom_colors.contains(color) {
            if target.custom_colors.len() >= 64 {
                continue;
            }
            target.custom_colors.push(*color);
        }
        if let Some(name) = frag.custom_color_names.get(color) {
            target.custom_color_names.entry(*color).or_insert_with(|| name.clone());
        }
    }
    let mut ids = FragmentIds { items: frag.items.keys().map(|&id| (id, ItemId(target.alloc_id()))).collect(), luts: HashMap::new() };
    for mut lut in frag.luts {
        lut.id = ids.lut(target, &lut.id).to_string();
        target.luts.push(lut);
    }

    let mut new_items = BTreeMap::new();
    for (old, mut it) in frag.items {
        it.id = ids.item(target, old);
        it.created = it.id.0;
        if let Some(stack) = it.metadata.get_mut(filmcraft_project::FREEFORM_STACK)
            && let Ok(old) = stack.parse()
        {
            *stack = ids.item(target, ItemId(old)).0.to_string();
        }
        match &mut it.kind {
            ItemKind::Sequence(seq) => ids.sequence(target, std::sync::Arc::make_mut(seq)),
            ItemKind::Subclip { parent, .. } => *parent = ids.item(target, *parent),
            ItemKind::Media(m) => {
                for marker in &mut m.markers {
                    marker.id = MarkerId(target.alloc_id());
                }
            }
            ItemKind::Script(doc) => {
                for take in std::sync::Arc::make_mut(doc).slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                    take.source = take.source.map(|source| ids.item(target, source));
                }
            }
            ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } => {}
        }
        new_items.insert(it.id, it);
    }
    let mut root = frag.root;
    ids.bin(target, &mut root);
    target.items.extend(new_items);
    for (old, transcript) in frag.transcripts {
        let id = ids.item(target, old);
        target.transcripts.insert(id, transcript);
    }
    for (old, narration) in frag.narrations {
        let id = ids.item(target, old);
        target.narrations.insert(id, narration);
    }
    for (old, mut graphic) in frag.source_graphics {
        let id = ids.item(target, old);
        ids.effects(target, &mut graphic.layers);
        target.source_graphics.insert(id, graphic);
    }
    for mut search in frag.search_bins {
        search.id = BinId(target.alloc_id());
        target.search_bins.push(search);
    }
    let dest = match bin.and_then(|b| target.root.find_bin_mut(b)) {
        Some(b) => b,
        None => &mut target.root,
    };
    dest.children.extend(root.children);
    sequences.iter().filter_map(|s| ids.items.get(s).copied()).filter(|s| target.sequence(*s).is_some()).collect()
}

struct FragmentIds {
    items: HashMap<ItemId, ItemId>,
    luts: HashMap<String, String>,
}

impl FragmentIds {
    // Reserve a fresh id for a missing reference too. Leaving the original id in place could
    // make a clip with deleted footage, for example, play an unrelated item from the destination.
    fn item(&mut self, target: &mut Project, old: ItemId) -> ItemId {
        *self.items.entry(old).or_insert_with(|| ItemId(target.alloc_id()))
    }

    fn lut(&mut self, target: &mut Project, old: &str) -> &str {
        self.luts.entry(old.to_string()).or_insert_with(|| format!("lut{}", target.alloc_id()))
    }

    fn effects(&mut self, target: &mut Project, effects: &mut [EffectInstance]) {
        for effect in effects.iter_mut().filter(|effect| effect.effect == "lumetri") {
            for name in ["input_lut", "look_lut"] {
                if let Some(param) = effect.param_mut(name) {
                    for value in std::iter::once(&mut param.value).chain(param.keyframes.iter_mut().map(|key| &mut key.value)) {
                        if let ParamValue::Text(reference) = value
                            && let Some(old) = reference.trim().strip_prefix("lib:")
                        {
                            *reference = format!("lib:{}", self.lut(target, old));
                        }
                    }
                }
            }
        }
    }

    fn sequence(&mut self, target: &mut Project, seq: &mut Sequence) {
        let mut tracks = HashMap::new();
        for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
            let old = track.id;
            track.id = TrackId(target.alloc_id());
            tracks.entry(old).or_insert(track.id);
        }
        let mut track_id = |target: &mut Project, old| *tracks.entry(old).or_insert_with(|| TrackId(target.alloc_id()));
        let (mut links, mut groups) = (HashMap::new(), HashMap::new());
        for marker in &mut seq.markers {
            marker.id = MarkerId(target.alloc_id());
        }
        for t in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
            let mut clips = HashMap::new();
            for clip in &mut t.items {
                let id = ClipId(target.alloc_id());
                clips.insert(clip.id, id);
                clip.id = id;
                clip.item = self.item(target, clip.item);
                clip.link = clip.link.map(|old| *links.entry(old).or_insert_with(|| target.alloc_id()));
                clip.group = clip.group.map(|old| *groups.entry(old).or_insert_with(|| target.alloc_id()));
                for marker in &mut clip.markers {
                    marker.id = MarkerId(target.alloc_id());
                }
                self.effects(target, &mut clip.effects);
            }
            for transition in &mut t.transitions {
                transition.id = TransitionId(target.alloc_id());
                transition.from = transition.from.and_then(|id| clips.get(&id).copied());
                transition.to = transition.to.and_then(|id| clips.get(&id).copied());
                self.effects(target, std::slice::from_mut(&mut transition.effect));
            }
            self.effects(target, &mut t.effects);
        }
        let strips = seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks).map(|t| &mut t.mixer);
        for mixer in strips.chain([&mut seq.master_mixer]) {
            mixer.output = mixer.output.map(|id| track_id(target, id));
            for send in &mut mixer.sends {
                send.target = track_id(target, send.target);
            }
        }
        self.effects(target, &mut seq.master_effects);
        for track in &mut seq.caption_tracks {
            track.id = TrackId(target.alloc_id());
            for caption in &mut track.captions {
                caption.id = ClipId(target.alloc_id());
            }
        }
        if let Some(multicam) = &mut seq.multicam {
            for camera in &mut multicam.cameras {
                camera.video_track = camera.video_track.map(|id| track_id(target, id));
                for track in &mut camera.audio_tracks {
                    *track = track_id(target, *track);
                }
                camera.source = camera.source.map(|id| self.item(target, id));
            }
        }
        if let Some(merged) = &mut seq.merged {
            merged.video = merged.video.map(|id| self.item(target, id));
            for item in &mut merged.audio {
                *item = self.item(target, *item);
            }
        }
    }

    fn bin(&mut self, target: &mut Project, bin: &mut Bin) {
        for child in &mut bin.children {
            match child {
                BinEntry::Item(id) => *id = self.item(target, *id),
                BinEntry::Bin(sub) => {
                    sub.id = BinId(target.alloc_id());
                    self.bin(target, sub);
                }
            }
        }
    }
}

/// After probing a media file imported from an EDL (whose source times are absolute timecode),
/// shift every use of `item` so source times become media-relative: subtracts the media's start
/// timecode (`start_tc_frames` at `rate`) from `source_in`, frame holds and keyframes.
pub fn rebase_source_timecode(project: &mut Project, item: ItemId, start_tc_frames: i64, rate: FrameRate) {
    let off = rate.tick_of(start_tc_frames);
    if off == Tick::ZERO {
        return;
    }
    for it in project.items.values_mut() {
        if let ItemKind::Sequence(seq) = &mut it.kind {
            let seq = std::sync::Arc::make_mut(seq);
            for t in seq.all_tracks_mut() {
                for ti in t.items.iter_mut().filter(|ti| ti.item == item) {
                    ti.source_in -= off;
                    if let Some(h) = &mut ti.frame_hold {
                        *h -= off;
                    }
                    for e in &mut ti.effects {
                        for p in e.params.values_mut() {
                            for k in &mut p.keyframes {
                                k.time -= off;
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(m) = project.item_mut(item).and_then(|i| i.as_media_mut()) {
        m.info.start_timecode = Some(start_tc_frames);
        m.markers.iter_mut().for_each(|mk| mk.start -= off);
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn report_keeps_a_bounded_number_of_distinct_messages() {
        let mut r = Report::default();
        for i in 0..(MAX_REPORT_ENTRIES * 2) {
            r.warn(format!("line {i} is not recognised"));
        }
        assert_eq!(r.entries.len(), MAX_REPORT_ENTRIES + 1);
        let last = r.entries.last().unwrap();
        assert_eq!((last.message.as_str(), last.count as usize), ("further diagnostics omitted", MAX_REPORT_ENTRIES));
        // known messages still merge after the cap
        r.warn("line 0 is not recognised");
        assert_eq!(r.entries[0].count, 2);
    }

    #[test]
    fn repeated_counts_merge_in_one_step() {
        let mut r = Report::default();
        r.push_n(Level::Info, "skipped", 0);
        assert!(r.entries.is_empty());
        r.push_n(Level::Info, "skipped", 3);
        r.push_n(Level::Info, "skipped", u32::MAX);
        assert_eq!((r.entries.len(), r.entries[0].count), (1, u32::MAX));
    }
}

#[cfg(test)]
mod sequence_time_tests {
    use super::*;
    use filmcraft_project::{Caption, CaptionFormat, CaptionTrack};
    use filmcraft_time::TimeRange;

    const TWO_CUTS: &str = "TITLE: Bounds
FCM: NON-DROP FRAME

001  A001     V     C        00:00:00:00 00:00:04:00 01:00:00:00 01:00:04:00
002  A002     V     C        00:00:00:00 00:00:04:00 01:00:04:00 01:00:08:00
";

    fn caption(id: u64, start: Tick, duration: Tick) -> Caption {
        Caption { id: ClipId(id), start, duration, text: "c".into(), speaker: None, cue_id: None, settings: String::new() }
    }

    /// The repairs besides leaving out a clip that starts past the range (the FCPXML integration
    /// test): a clip or caption that runs past `Tick::MAX` ends there, one that starts at
    /// `Tick::MAX` has no room and is left out, and out-of-range marks and work area are cleared.
    #[test]
    fn items_past_the_range_are_shortened_or_left_out_and_marks_cleared() {
        let (mut imp, _) = import(TWO_CUTS.as_bytes(), Format::Edl, None).unwrap();
        let id = imp.sequences[0];
        let room = Tick(10);
        let s = imp.project.sequence_mut(id).unwrap();
        let clips = &mut s.video_tracks[0].items;
        assert_eq!(clips.len(), 2);
        clips[0].start = Tick(Tick::MAX.0 - room.0);
        clips[1].start = Tick::MAX;
        let mut captions = CaptionTrack::new(TrackId(9_000), "C".into(), CaptionFormat::Subtitle);
        captions.captions = vec![caption(9_001, Tick(Tick::MAX.0 - room.0), Tick(100)), caption(9_002, Tick(0), Tick(100))];
        s.caption_tracks.push(captions);
        s.mark_in = Some(Tick(Tick::MIN.0.saturating_sub(1)));
        s.mark_out = Some(Tick(5));
        s.work_area = Some(TimeRange::new(Tick::MAX, Tick(1)));
        assert!(s.check_bounds().is_err());

        let mut report = Report::default();
        bound_sequence_times(&mut imp, &mut report).unwrap();
        let s = imp.project.sequence(id).unwrap();
        assert_eq!(s.check_bounds(), Ok(()));
        let clips = &s.video_tracks[0].items;
        assert_eq!(clips.len(), 1, "the clip at Tick::MAX has no room");
        assert_eq!((clips[0].start, clips[0].duration), (Tick(Tick::MAX.0 - room.0), room));
        let kept: Vec<(Tick, Tick)> = s.caption_tracks[0].captions.iter().map(|c| (c.start, c.duration)).collect();
        assert_eq!(kept, [(Tick(Tick::MAX.0 - room.0), room), (Tick(0), Tick(100))]);
        assert_eq!((s.mark_in, s.mark_out, s.work_area), (None, Some(Tick(5)), None));
        // Two marks/work area cleared, one clip left out, one clip and one caption shortened.
        assert!(report.mentions("5 item(s) beyond the supported time range"), "{report}");
    }

    /// A sequence already within the range is left as it is, with no warning.
    #[test]
    fn sequences_within_the_range_are_unchanged() {
        let (mut imp, _) = import(TWO_CUTS.as_bytes(), Format::Edl, None).unwrap();
        let before = imp.project.sequence(imp.sequences[0]).cloned();
        let mut report = Report::default();
        bound_sequence_times(&mut imp, &mut report).unwrap();
        assert_eq!(imp.project.sequence(imp.sequences[0]).cloned(), before);
        assert!(!report.mentions("beyond the supported time range"), "{report}");
    }
}
