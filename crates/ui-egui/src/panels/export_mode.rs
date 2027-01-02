//! Export mode (header "Export"), laid out like Premiere 26: Destinations and the export queue on
//! the left; the Media File settings in the middle (File Name, Location, Preset, Format, then the
//! Video, Audio, Multiplexer, Captions, Effects and Metadata sections); the preview, Range,
//! Scaling, the Summary with the estimated file size, and Send to Queue / Export on the right.
//!
//! Every setting lives in [`ExportUi`] (serde, `ui.inspect` / `ui.set {"export": {…}}`) and every
//! action runs an engine command (`file.exportMedia`, `export.queue.*`, `export.presets.*`,
//! `export.quick`).
//!
//! Automation ids: `export.fileName`, `export.location`, `export.preset`, `export.preset.more`,
//! `export.format`, `export.section.<video|audio|multiplexer|captions|effects|metadata>`,
//! `export.video.*`, `export.audio.*`, `export.effects.*`, `export.metadata.*`, `export.range`,
//! `export.captions.warning` and `export.captions.burn` when the selected range would omit captions,
//! `export.preview.seek` (integer `frame`), `export.preview.toggle|first|last|stepBack|stepForward`,
//! `export.preview.scrub`, `export.preview.timecode`, `export.scaling`, `export.summary`, `export.estimate`, `export.sendToQueue`, `export.button`,
//! `export.versionNumber` (the check box), `export.versionNumber.number`, `export.versionNumber.reason`,
//! `export.versionNumber.warning`, `export.versionNumber.refused`; Quick Export: `quickExport.versionNumber`.
use filmcraft_engine::EngineError;
use filmcraft_engine::export::presets::{DEFAULT_PRESET, preset_key};
use filmcraft_engine::export::{
    AudioCodec, BitrateMode, ExportSettings, ExrCompression, FieldOrder, Format, GpuRendering, H264Profile, HardwareEncoding, Multiplexer, MxfVideoCodec,
    Placement, SampleFormat, Scaling, TextOverlay, UncompressedPixelFormat, builtin_presets, format_bytes,
};
use filmcraft_engine::time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};

pub(crate) mod presets;
mod preview;
mod queue;
mod quick;
mod settings;

#[cfg(test)]
pub(crate) use preview::RANGES;
use preview::preview_column;
pub(crate) use preview::{preview_bounds, preview_command};
use queue::queue_column;
pub use quick::quick_export;
#[cfg(test)]
pub(crate) use settings::PARS;
use settings::settings_column;

/// Export mode state.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportUi {
    /// The preset the settings came from ("Custom" once edited).
    pub preset: String,
    pub settings: ExportSettings,
    /// File name without extension, and the folder.
    pub file_name: String,
    pub location: String,
    /// Whether the displayed folder still follows the default.
    #[serde(skip)]
    pub(crate) location_uses_default: bool,
    /// `entire` | `inOut` | `workArea` | `custom`.
    pub range: String,
    pub custom_start: f64,
    pub custom_end: f64,
    /// Expanded settings sections.
    pub open_sections: Vec<String>,
    /// The sequence the file name was taken from.
    pub for_sequence: Option<u64>,
    /// Quick Export popup.
    pub quick_open: bool,
    pub quick_path: String,
    #[serde(skip)]
    pub(crate) quick_folder_uses_default: bool,
    /// The default folder last worked out and what it came from (the preference and the project
    /// path), so the per-frame sync does not touch the filesystem again until either changes.
    #[serde(skip)]
    pub(crate) default_dir: Option<((String, Option<String>), std::path::PathBuf)>,
    pub quick_preset: String,
    /// The sequence and its In/Out marks the Range was last chosen for: when either changes, the
    /// Range follows them again (Source In/Out with marks set, else Entire Source; #2749). Part of
    /// the state, so a `ui.set` of other export fields keeps it (and a chosen Range stays).
    pub range_for: Option<(u64, Option<i64>, Option<i64>)>,
    /// Version Number: the file name gets a version ending (`G08_r2.mov`). `None` follows Settings ▸
    /// Media ▸ "Add version number to export file names". Window state: never saved in a project.
    pub version_number: Option<bool>,
    /// A typed version number, used for the next export only; `None` is the next free number.
    pub version_typed: Option<u32>,
    /// `version_typed` when the running edit of the number began: Escape puts it back.
    #[serde(skip)]
    version_before_edit: Option<u32>,
    /// Quick Export's Version Number, for the next Quick Export only; `None` follows the setting.
    pub quick_version_number: Option<bool>,
    /// The line under Version Number that was announced last (a file is replaced, the number is refused): said once, not
    /// on every frame. Empty while there is none.
    #[serde(skip)]
    version_announced: String,
    /// The Export page's render queue selection.
    #[serde(skip)]
    pub queue_selection: craft::behavior::Selection<craft::timeline::ui::RenderItemId>,
    /// The open Preset Manager's dialog id.
    #[serde(skip)]
    pub(super) manager_dialog: Option<egui::Id>,
    /// The preset picker's state.
    #[serde(skip)]
    picker: craft::ui::patterns::presets::PresetState<craft::ui::patterns::presets::PresetKey<settings::PresetCopy>>,
}
/// A text value that cannot be committed blank.
#[derive(Clone)]
pub(super) struct NonBlank;

impl craft::behavior::Codec for NonBlank {
    type Value = String;

    fn format(&self, value: &String) -> String {
        value.clone()
    }

    fn parse(&self, text: &str, _start: &String) -> Result<String, craft::behavior::NotAValue> {
        if text.trim().is_empty() { Err(craft::behavior::NotAValue) } else { Ok(text.to_owned()) }
    }

    fn applies_as_typed(&self, text: &str) -> bool {
        !text.trim().is_empty()
    }
}

impl ExportUi {
    /// Takes over the state of `old` that is not serialized (the queue selection, the open Preset Manager, the preset
    /// picker, the announced version line, the number from before an edit): a `ui.set` patch replaces the state
    /// through JSON, which leaves these out.
    pub(crate) fn keep_unserialized(&mut self, old: ExportUi) {
        self.queue_selection = old.queue_selection;
        self.manager_dialog = old.manager_dialog;
        self.picker = old.picker;
        self.version_announced = old.version_announced;
        self.version_before_edit = old.version_before_edit;
    }
}

impl Default for ExportUi {
    fn default() -> Self {
        let preset = filmcraft_engine::export::presets::find_builtin(DEFAULT_PRESET).map(|p| p.settings).unwrap_or_default();
        ExportUi {
            preset: DEFAULT_PRESET.into(),
            settings: preset,
            file_name: String::new(),
            location: String::new(),
            location_uses_default: false,
            range: "entire".into(),
            custom_start: 0.0,
            custom_end: 10.0,
            open_sections: vec!["video".into(), "audio".into()],
            for_sequence: None,
            quick_open: false,
            quick_path: String::new(),
            quick_folder_uses_default: false,
            default_dir: None,
            quick_preset: String::new(),
            range_for: None,
            version_number: None,
            version_typed: None,
            version_before_edit: None,
            quick_version_number: None,
            version_announced: String::new(),
            queue_selection: Default::default(),
            manager_dialog: None,
            picker: Default::default(),
        }
    }
}

pub const CUSTOM: &str = "Custom";

fn settings_json(s: &ExportSettings) -> Value {
    serde_json::to_value(s).unwrap_or_default()
}

/// Apply a preset by name (from the engine's library).
pub fn apply_preset(app: &mut FilmcraftApp, name: &str) -> bool {
    match app.session.export_presets.find(name) {
        Some(p) => {
            app.ui.export.settings = p.settings;
            app.ui.export.preset = p.name;
            true
        }
        None => {
            app.ui.status = tlf!("No export preset named `{name}`", name);
            false
        }
    }
}

/// The name that will be used on disk, shared by the path and the settings preview.
fn output_file_name(ex: &ExportUi) -> String {
    // The user picks the folder in Location; the name must stay one component.
    let name = filmcraft_engine::export_tools::file_safe(&ex.file_name);
    format!("{name}.{}", ex.settings.extension())
}

/// Full output path of the current settings.
pub fn output_path(ex: &ExportUi) -> String {
    let dir = filmcraft_engine::export_tools::expand_home(ex.location.trim());
    let file = output_file_name(ex);
    if dir.is_empty() { file } else { std::path::Path::new(&dir).join(file).to_string_lossy().to_string() }
}

/// Engine params for the current settings (`file.exportMedia` / `export.queue.add`). With Version
/// Number on they ask for the typed number or, with `true`, for the next free one: the engine picks
/// it when the export starts, never the page.
pub fn export_params(app: &FilmcraftApp) -> Value {
    let ex = &app.ui.export;
    let mut p = json!({"path": output_path(ex), "settings": settings_json(&ex.settings), "range": ex.range});
    if ex.range == "custom" {
        p["startSeconds"] = json!(ex.custom_start);
        p["endSeconds"] = json!(ex.custom_end);
    }
    if has_version_number(app) {
        p["versionNumber"] = ex.version_typed.map_or(json!(true), |number| json!(number));
    }
    p
}

/// Why an image sequence gets no version number, as the engine says it.
pub(super) fn version_sequence_reason() -> &'static str {
    tl!("Version Number is for single files. An image sequence numbers its own files.")
}

/// Whether the Export page's Version Number box is ticked: the page's own switch, else Settings ▸
/// Media ▸ "Add version number to export file names".
pub(super) fn is_version_ticked(app: &FilmcraftApp) -> bool {
    app.ui.export.version_number.unwrap_or(app.session.prefs.media.export_version_number)
}

/// Whether the page's export gets a version ending: the box is ticked and the format is a single
/// file (an image sequence numbers its own files).
pub(super) fn has_version_number(app: &FilmcraftApp) -> bool {
    is_version_ticked(app) && !app.ui.export.settings.is_image_sequence()
}

/// The file an export of the page's settings would write now, with Version Number on.
#[derive(Clone)]
pub(super) struct VersionPreview {
    /// The whole path.
    pub path: String,
    pub number: Option<u32>,
    /// The names of the files a typed number would replace (the media, its caption file), as one text.
    pub replaces: Option<String>,
}

/// Whether the page's range is one the engine exports: a custom range ends after it starts, and Work Area has a work
/// area. The same tests as the engine's, which answers the others with an error.
fn range_can_be_exported(app: &FilmcraftApp) -> bool {
    let ex = &app.ui.export;
    match ex.range.as_str() {
        "custom" => ex.custom_end > ex.custom_start,
        "workArea" => app.session.active_sequence().is_some_and(|sequence| sequence.work_area.is_some()),
        _ => true,
    }
}

/// What Version Number makes of the page's file name, or `None` with it off. `Err` is the engine's reason when no name
/// can have a version number here (too long, no free number, a folder that cannot be read); another error of the
/// export's settings is not told as one, and gives `None`. The engine is asked
/// (`export.resolve` with the parameters an export sends), for one name at most about once a
/// second, so the output folder is not listed on every frame; the parameters are built only for
/// that ask. While the page's range cannot be exported the engine is not asked: its answer would
/// be an error, written to the session's log each time.
pub(super) fn version_preview(app: &mut FilmcraftApp) -> Option<Result<VersionPreview, String>> {
    if !has_version_number(app) || !range_can_be_exported(app) {
        return None;
    }
    // with the name, the settings that decide which other files are written: the caption file, OP-Atom channel files
    let ex = &app.ui.export;
    let settings = &ex.settings;
    let beside = (&settings.caption_sidecar, settings.caption_sidecar_every_frame, settings.format, settings.has_audio(), settings.audio.channels);
    let key = format!("export.version|{}|{:?}|{beside:?}", output_path(ex), ex.version_typed);
    let now = app.now();
    if let Some(shown) = app.steady_texts.fresh::<Option<Result<VersionPreview, String>>>(&key, now) {
        return shown;
    }
    let mut params = export_params(app);
    let session = &mut app.session;
    app.steady_texts.sample::<Option<Result<VersionPreview, String>>>(&key, now, || {
        let resolved = match session.execute("export.resolve", params.clone()) {
            Ok(resolved) => resolved,
            Err(error) => {
                // the version number is refused when the same export without one is not
                params["versionNumber"] = json!(false);
                session.execute("export.resolve", params).ok()?;
                return Some(Err(match error {
                    EngineError::BadParams { msg, .. } => msg,
                    error => error.to_string(),
                }));
            }
        };
        let path = resolved["path"].as_str()?.to_owned();
        let number = resolved["versionNumber"].as_u64().and_then(|number| u32::try_from(number).ok());
        let warnings = resolved["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let replaced: Vec<&str> = warnings.filter_map(|warning| warning.strip_prefix(filmcraft_engine::export_tools::REPLACES_WARNING)).collect();
        let replaces = (!replaced.is_empty()).then(|| replaced.join(", "));
        Some(Ok(VersionPreview { path, number, replaces }))
    })
}

/// [`filmcraft_engine::export_tools::default_export_dir`], worked out again only when the
/// preference or the project path changes (it can stat `~/Movies`, and this runs every frame).
pub(crate) fn default_dir(app: &mut FilmcraftApp) -> std::path::PathBuf {
    let key = (app.session.prefs.general.default_output_folder.clone(), app.session.path.clone());
    if let Some((cached, dir)) = &app.ui.export.default_dir
        && *cached == key
    {
        return dir.clone();
    }
    let dir = filmcraft_engine::export_tools::default_export_dir(&app.session);
    app.ui.export.default_dir = Some((key, dir.clone()));
    dir
}

fn sync_sequence(app: &mut FilmcraftApp) {
    let Some(seq) = app.session.state.active_sequence else { return };
    if app.ui.export.for_sequence != Some(seq.0) || app.ui.export.file_name.is_empty() {
        app.ui.export.file_name =
            filmcraft_engine::export_tools::file_safe(&app.session.project.item(seq).map(|i| i.name.clone()).unwrap_or_else(|| "Sequence".into()));
        app.ui.export.for_sequence = Some(seq.0);
    }
    if app.ui.export.location_uses_default || app.ui.export.location.trim().is_empty() {
        app.ui.export.location = default_dir(app).to_string_lossy().into_owned();
        app.ui.export.location_uses_default = true;
    }
    // As Premiere does: a sequence with In/Out marks exports that range unless another is chosen.
    // Only when the sequence or its marks change, so a Range picked by hand (or `ui.set`) stays.
    let marks = app.session.project.sequence(seq).map(|q| (q.mark_in.map(|t| t.0), q.mark_out.map(|t| t.0))).unwrap_or_default();
    let now = Some((seq.0, marks.0, marks.1));
    if app.ui.export.range_for != now {
        app.ui.export.range_for = now;
        app.ui.export.range = if marks.0.is_some() || marks.1.is_some() { "inOut" } else { "entire" }.into();
    }
}

/// Export and Quick Export wait for the queue: two encodes at once would compete for the machine.
pub(super) fn is_export_busy(app: &FilmcraftApp) -> bool {
    crate::jobs::running_export(app).is_some() || app.session.export_queue.is_active()
}

/// The settings, the range and Send to Queue lock only while an Export runs (#2670). A queued
/// item keeps its own copy of the settings and the project, so more can be queued while the queue
/// encodes (#4040).
pub(super) fn are_settings_locked(app: &FilmcraftApp) -> bool {
    crate::jobs::running_export(app).is_some()
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::ColumnWidth;
    use craft::ui::contract::{Gap, Pad, Props as _, Show as _, ShowContainer as _};
    use craft::ui::layout_components::{Grid, Stack};
    use craft::ui::sections::Panel;
    use craft::ui::style::SurfaceKind;

    let sequence = app.session.state.active_sequence;
    if sequence.is_some() {
        sync_sequence(app);
    }
    let before = settings_json(&app.ui.export.settings);
    let locked = are_settings_locked(app);
    // Production's shares at a desktop window: a narrow Destinations sidebar, the preview column two fifths of the page.
    // In a narrow window the sidebar stays a dock column wide, as production's fixed sidebar did, so its queue
    // buttons keep their labels.
    let sidebar = {
        let env = craft::ui::runtime::env::Env::of(ui);
        craft::ui::contract::LeastWidth::DockColumn.points(craft::ui::style::StyleCx::of_env(ui.ctx(), &env).tokens)
    };
    // In a narrow window the settings form gives way, cut at its pane's edge, and the preview keeps its column, as
    // production's did.
    let columns = vec![ColumnWidth::fill_at_least(2.0, sidebar), ColumnWidth::fill(3.8).giving_way(), ColumnWidth::fill(4.0)];
    // The three panes stand apart as the edit page's docked panels do, a pane gap of the window's background between them.
    Grid::of_columns(columns).gap(Gap::Pane).fill().show(ui, |ui, _| {
        // The sidebar holds still, as production's: only the queue's list scrolls, and its Start Queue, Stop and Clear
        // Finished stand at the sidebar's foot.
        Stack::new().label(tl!("Destinations")).surface(SurfaceKind::Panel).pad(Pad::Regular).fill().show(ui, |ui, _| queue_column(app, ui));
        // The settings and the preview stand off their panes' edges as production's did (14 px): the control pad
        // inside the panel's own.
        Panel::new(tl!("Media File")).enabled(!locked).show(ui, |ui, _| {
            if sequence.is_some() {
                Stack::new().pad(Pad::Control).fill_width().show(ui, |ui, _| settings_column(app, ui));
            } else {
                super::empty_state(tl!("Open a sequence to export")).show(ui);
            }
        });
        Panel::new(tl!("Preview")).show(ui, |ui, _| {
            if let Some(seq_id) = sequence {
                Stack::new().pad(Pad::Control).fill().show(ui, |ui, _| preview_column(app, ui, seq_id));
            }
        });
    });
    if sequence.is_some()
        && settings_json(&app.ui.export.settings) != before
        && app.ui.export.preset != CUSTOM
        && app.session.export_presets.find(&app.ui.export.preset).is_none_or(|p| settings_json(&p.settings) != settings_json(&app.ui.export.settings))
    {
        app.ui.export.preset = CUSTOM.into();
    }
}

#[cfg(test)]
mod mkv_ui_tests {
    use super::*;

    /// Picking Matroska for each video format it supports names the output `.mkv`.
    #[test]
    fn choosing_matroska_names_the_file_mkv() {
        for format in [Format::H264, Format::Av1, Format::ProRes] {
            let ex = ExportUi {
                settings: ExportSettings { format, multiplexer: Multiplexer::Mkv, ..Default::default() },
                file_name: "Sequence".into(),
                ..Default::default()
            };
            assert_eq!(ex.settings.effective_multiplexer(), Multiplexer::Mkv, "{format:?}");
            assert!(output_path(&ex).ends_with("Sequence.mkv"), "{format:?}: {}", output_path(&ex));
        }
    }

    #[test]
    fn displayed_output_name_matches_the_output_path() {
        let ex = ExportUi { file_name: "My edit?".into(), location: "/exports".into(), ..Default::default() };
        let name = output_file_name(&ex);
        assert_eq!(name, format!("My edit_.{}", ex.settings.extension()));
        let path = output_path(&ex);
        assert_eq!(std::path::Path::new(&path).file_name().and_then(|name| name.to_str()), Some(name.as_str()));
    }

    #[test]
    fn output_path_keeps_a_project_supplied_name_inside_the_location() {
        for name in ["../../outside", "/etc/passwd", r"..\..\outside", "..", "", "  "] {
            let ex = ExportUi { file_name: name.into(), location: "/exports".into(), ..Default::default() };
            let out = std::path::PathBuf::from(output_path(&ex));
            assert_eq!(out.parent(), Some(std::path::Path::new("/exports")), "{name:?} became {out:?}");
        }
    }
}
