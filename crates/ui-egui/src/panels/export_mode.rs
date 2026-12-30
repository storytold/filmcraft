//! Export mode (header "Export"), laid out like Premiere 26: Destinations and the export queue on
//! the left; the Media File settings in the middle (File Name, Location, Preset, Format, then the
//! Video, Audio, Multiplexer, Captions, Effects and Metadata sections); the preview, Range,
//! Scaling, the Summary with the estimated file size, and Send to Queue / Export on the right.
//!
//! Escape goes back to Edit mode. Each export remembers its Location and Range for the next launch
//! (`Preferences::export`).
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
//! `export.preview.scrub`, `export.preview.timecode`, `export.scaling`, `export.summary`, `export.estimate`, `export.sendToQueue`, `export.button`.
use filmcraft_engine::export::presets::{DEFAULT_PRESET, preset_key};
use filmcraft_engine::export::{
    AudioCodec, BitrateMode, ExportSettings, ExrCompression, FieldOrder, Format, GpuRendering, H264Profile, HardwareEncoding, Multiplexer, MxfVideoCodec,
    Placement, SampleFormat, Scaling, TextOverlay, UncompressedPixelFormat, builtin_presets, format_bytes,
};
use filmcraft_engine::export_tools::ExportPrefs;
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

/// Where the folder Quick Export shows comes from. Only a chosen one stays put; the others are worked out again each
/// time, so they follow the preference and the folder the last export used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuickFolder {
    /// Picked, typed or set for Quick Export.
    #[default]
    Chosen,
    /// The folder the last export left in the preferences.
    Remembered,
    /// The default folder.
    Default,
}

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
    pub(crate) quick_folder: QuickFolder,
    /// The default folder last worked out and what it came from (the preference and the project
    /// path), so the per-frame sync does not touch the filesystem again until either changes.
    #[serde(skip)]
    pub(crate) default_dir: Option<((String, Option<String>), std::path::PathBuf)>,
    pub quick_preset: String,
    /// The sequence and its In/Out marks the Range was last chosen for: when either changes, the
    /// Range follows them again (Source In/Out with marks set, else Entire Source; #2749). Part of
    /// the state, so a `ui.set` of other export fields keeps it (and a chosen Range stays).
    pub range_for: Option<(u64, Option<i64>, Option<i64>)>,
    /// The remembered folder and range are in the session but could not be written to disk, so the next export writes
    /// them again even when they are the same.
    #[serde(skip)]
    prefs_unsaved: bool,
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
    /// The start-up state: defaults plus what the last export left in the preferences. Anything
    /// unusable (a folder that has gone, an unknown range) keeps its default.
    pub fn restored(p: &ExportPrefs) -> Self {
        let mut ex = Self::default();
        if usable_folder(&p.location) {
            ex.location = p.location.clone();
        }
        if preview::RANGES.iter().any(|(k, _)| *k == p.range) {
            ex.range = p.range.clone();
        }
        if p.custom_start.is_finite() && p.custom_end.is_finite() && 0.0 <= p.custom_start && p.custom_start < p.custom_end && p.custom_end <= 86_400.0 {
            ex.custom_start = p.custom_start;
            ex.custom_end = p.custom_end;
        }
        ex
    }

    /// Takes over the state of `old` that is not serialized (the queue selection, the open Preset Manager, the preset
    /// picker): a `ui.set` patch replaces the state through JSON, which leaves these out.
    pub(crate) fn keep_unserialized(&mut self, old: ExportUi) {
        self.queue_selection = old.queue_selection;
        self.manager_dialog = old.manager_dialog;
        self.picker = old.picker;
        self.prefs_unsaved = old.prefs_unsaved;
    }
}

pub(super) fn usable_folder(location: &str) -> bool {
    let dir = filmcraft_engine::export_tools::expand_home(location.trim());
    !dir.is_empty() && std::path::Path::new(&dir).is_dir()
}

fn save_export_prefs(app: &mut FilmcraftApp, export: ExportPrefs) {
    if export == app.session.prefs.export && !app.ui.export.prefs_unsaved {
        return;
    }
    let mut prefs = app.session.prefs.clone();
    prefs.export = export;
    let saved = app.session.set_prefs(prefs);
    app.ui.export.prefs_unsaved = saved.is_err();
    if let Err(e) = saved {
        app.ui.status = e.to_string();
    }
}

/// Keep the folder and range of an export that has started, for the next one and the next launch.
/// A folder that still follows the default is left blank so the preference and project folder keep
/// deciding it.
pub(super) fn remember_settings(app: &mut FilmcraftApp) {
    let ex = &app.ui.export;
    let location = if ex.location_uses_default { String::new() } else { ex.location.trim().to_string() };
    let export = ExportPrefs { location, range: ex.range.clone(), custom_start: ex.custom_start, custom_end: ex.custom_end };
    save_export_prefs(app, export);
}

/// Keep the folder a Quick Export wrote to. It has no Range of its own, so the remembered one stays.
/// A folder that still follows the default is not pinned, so the preference can still move it.
pub(super) fn remember_quick_folder(app: &mut FilmcraftApp, path: &str) {
    if app.ui.export.quick_folder == QuickFolder::Default {
        return;
    }
    let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) else { return };
    let location = dir.to_string_lossy().to_string();
    app.ui.export.location = location.clone();
    app.ui.export.location_uses_default = false;
    let export = ExportPrefs { location, ..app.session.prefs.export.clone() };
    save_export_prefs(app, export);
}

/// The remembered Range when this sequence can use it (a Work Area needs one to exist).
fn remembered_range(app: &FilmcraftApp, seq: filmcraft_engine::project::ItemId) -> Option<String> {
    let range = &app.session.prefs.export.range;
    let known = preview::RANGES.iter().any(|(k, _)| *k == range);
    (known && range_exists(app, seq, range)).then(|| range.clone())
}

/// Whether the sequence has what `range` exports: Work Area needs one.
fn range_exists(app: &FilmcraftApp, seq: filmcraft_engine::project::ItemId, range: &str) -> bool {
    range != "workArea" || app.session.project.sequence(seq).is_some_and(|q| q.work_area.is_some())
}

/// Escape in Export mode goes back to Edit when nothing else took it: an open dropdown, popover,
/// Preset Manager dialog or focused text field handles Escape first, and a held mouse button means
/// Escape cancels a drag.
fn escape_to_edit(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.ui.mode != crate::state::Mode::Export
        || app.ui.export.manager_dialog.is_some()
        || app.ui.export.quick_open
        || app.native_dialog_open()
        || ctx.input(|i| i.pointer.any_down())
        || crate::framework::field_focused(ctx, None)
    {
        return;
    }
    let overlay = egui::Popup::is_any_open(ctx)
        || ctx.memory(|m| m.areas().visible_layer_ids().iter().any(|l| matches!(l.order, egui::Order::Middle | egui::Order::Foreground)));
    if !overlay && crate::framework::take_window_cancel(ctx) {
        app.ui.mode = crate::state::Mode::Edit;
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
            quick_folder: QuickFolder::Chosen,
            default_dir: None,
            quick_preset: String::new(),
            range_for: None,
            prefs_unsaved: false,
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

/// Engine params for the current settings (`file.exportMedia` / `export.queue.add`).
pub fn export_params(app: &FilmcraftApp) -> Value {
    let ex = &app.ui.export;
    let mut p = json!({"path": output_path(ex), "settings": settings_json(&ex.settings), "range": ex.range});
    if ex.range == "custom" {
        p["startSeconds"] = json!(ex.custom_start);
        p["endSeconds"] = json!(ex.custom_end);
    }
    p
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
    // Only when the sequence or its marks change, so a Range picked by hand (or `ui.set`) stays, or
    // when the work area the Range named is gone.
    let marks = app.session.project.sequence(seq).map(|q| (q.mark_in.map(|t| t.0), q.mark_out.map(|t| t.0))).unwrap_or_default();
    let now = Some((seq.0, marks.0, marks.1));
    if app.ui.export.range_for != now || !range_exists(app, seq, &app.ui.export.range) {
        app.ui.export.range_for = now;
        // the last export's Range wins over the marks
        app.ui.export.range = remembered_range(app, seq).unwrap_or_else(|| if marks.0.is_some() || marks.1.is_some() { "inOut" } else { "entire" }.into());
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
    escape_to_edit(app, ui.ctx());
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
