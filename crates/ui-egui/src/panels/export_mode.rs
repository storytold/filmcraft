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
//! `export.preview.scrub`, `export.preview.timecode`, `export.scaling`, `export.summary`, `export.estimate`, `export.sendToQueue`, `export.button`;
//! the Entire Source warning: `export.entireWarning.<useInOut|entire|cancel|dontShow>`.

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
    /// `entire` | `inOut` | `workArea` | `custom`. Follows the sequence's In/Out points (Source
    /// In/Out when either is set) until picked, see [`sync_sequence`].
    pub range: String,
    /// The "export the entire sequence?" warning, open for an Export or Send to Queue click.
    pub confirm_entire: Option<PendingExport>,
    /// The session's `document_epoch` the warning was opened under: a project replaced while it
    /// is up (the replacement can keep the sequence id) drops it, see [`drop_stale_warning`].
    pub confirm_epoch: Option<u64>,
    /// The active sequence id the warning was opened for.
    pub confirm_seq: Option<u64>,
    /// Its "Don't show this again" checkbox.
    pub confirm_dont_show: bool,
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
    /// The Export page's render queue selection.
    #[serde(skip)]
    pub queue_selection: craft::behavior::Selection<craft::timeline::ui::RenderItemId>,
    /// The open Preset Manager's dialog id.
    #[serde(skip)]
    pub(super) manager_dialog: Option<egui::Id>,
    /// The open Entire Source warning's dialog id.
    #[serde(skip)]
    pub(super) confirm_dialog: Option<egui::Id>,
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
    /// Takes over the state of `old` that is not serialized (the queue selection, the open Preset Manager, the
    /// open Entire Source warning, the preset picker): a `ui.set` patch replaces the state through JSON, which
    /// leaves these out.
    pub(crate) fn keep_unserialized(&mut self, old: ExportUi) {
        self.queue_selection = old.queue_selection;
        self.manager_dialog = old.manager_dialog;
        self.confirm_dialog = old.confirm_dialog;
        self.picker = old.picker;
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
            confirm_entire: None,
            confirm_epoch: None,
            confirm_seq: None,
            confirm_dont_show: false,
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
            queue_selection: Default::default(),
            manager_dialog: None,
            confirm_dialog: None,
            picker: Default::default(),
        }
    }
}

/// Which button the Entire Source warning is holding back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingExport {
    Export,
    Queue,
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

/// Whether the active sequence has an In or Out point.
fn has_marks(app: &FilmcraftApp) -> bool {
    app.session.active_sequence().is_some_and(|q| q.mark_in.is_some() || q.mark_out.is_some())
}

/// Export (or queue) the current settings. Nothing starts while an export runs: the buttons are
/// disabled then, but the Entire Source warning can be confirmed after an export began from the
/// control channel while it was open.
fn send_export(app: &mut FilmcraftApp, to: PendingExport) {
    let blocked = match to {
        PendingExport::Export => is_export_busy(app),
        PendingExport::Queue => are_settings_locked(app),
    };
    if blocked {
        app.ui.status = tl!("An export is already running").into();
        return;
    }
    match to {
        PendingExport::Export => match app.session.execute("file.exportMedia", export_params(app)) {
            Ok(v) => app.ui.status = tlf!("Exporting {path}", path = v["path"].as_str().unwrap_or("")),
            Err(e) => app.ui.status = e.to_string(),
        },
        PendingExport::Queue => {
            let mut p = export_params(app);
            if app.ui.export.preset != CUSTOM {
                // the queue shows which preset an item came from
                p["preset"] = json!(app.ui.export.preset);
            }
            match app.session.execute("export.queue.add", p) {
                Ok(_) => app.ui.status = tl!("Added to the export queue").into(),
                Err(e) => app.ui.status = e.to_string(),
            }
        }
    }
}

struct EntireSourceWarningDialog {
    to: PendingExport,
    dont_show: bool,
}

impl craft::ui::dialog::StackDialog for EntireSourceWarningDialog {
    type Result = (&'static str, bool);

    fn id(&self) -> egui::Id {
        egui::Id::unique("export.entireWarning")
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &craft::ui::dialog::DialogStack) -> Option<craft::ui::dialog::DialogResult<Self::Result>> {
        use craft::ui::choice::Checkbox;
        use craft::ui::contract::{Bind, LeastWidth, Props as _, Show as _, ShowContainer as _};
        use craft::ui::dialog::{Dialog, DialogResult};
        use craft::ui::display::Text;
        use craft::ui::sections::{DialogRole, FooterButton};

        let entire = match self.to {
            PendingExport::Export => tl!("Export Entire Sequence"),
            PendingExport::Queue => tl!("Queue Entire Sequence"),
        };
        let buttons = vec![
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel).key("cancel"),
            FooterButton::new(entire, DialogRole::Other).key("entire"),
            FooterButton::new(tl!("Use Source In/Out"), DialogRole::Accept).key("useInOut"),
        ];
        let shown = Dialog::new(tl!("Export the entire sequence?"))
            .automation_key("export.entireWarning")
            .least_width(LeastWidth::Points(444))
            .buttons(buttons)
            .show(ui, |ui, _| {
                Text::new(tl!("This sequence has In/Out points, but Range is set to Entire Source, so the whole sequence will be exported.")).show(ui);
                Checkbox::new(Bind::bound(&mut self.dont_show)).label(tl!("Don't show this again")).automation_key("export.entireWarning.dontShow").show(ui);
            });
        match shown.output.picked {
            Some(1) => Some(DialogResult::Ok(("entire", self.dont_show))),
            Some(2) => Some(DialogResult::Ok(("inOut", self.dont_show))),
            _ => shown.output.result(|| ("inOut", self.dont_show)),
        }
    }
}

fn close_entire_warning(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if let Some(id) = app.ui.export.confirm_dialog.take() {
        crate::panels::dialogs::host(ctx).with(|h| {
            h.cancel_by_id(ctx, id);
            h.take_by_id::<EntireSourceWarningDialog>(id);
        });
    }
    app.ui.export.confirm_entire = None;
    app.ui.export.confirm_epoch = None;
    app.ui.export.confirm_seq = None;
    app.ui.export.confirm_dont_show = false;
}

/// Export or Send to Queue: asks first when Range is Entire Source although In/Out points are set
/// (Settings ▸ General ▸ "Warn before exporting the entire sequence…" turns this off).
pub(super) fn request_export(app: &mut FilmcraftApp, ctx: &egui::Context, to: PendingExport) {
    if app.ui.export.range == "entire" && has_marks(app) && app.session.prefs.general.show_export_range_warning {
        close_entire_warning(app, ctx);
        let id = crate::panels::dialogs::host(ctx).with(|h| h.open(EntireSourceWarningDialog { to, dont_show: false }));
        app.ui.export.confirm_entire = Some(to);
        app.ui.export.confirm_epoch = Some(app.session.document_epoch);
        app.ui.export.confirm_seq = app.session.state.active_sequence.map(|s| s.0);
        app.ui.export.confirm_dont_show = false;
        app.ui.export.confirm_dialog = Some(id);
    } else {
        send_export(app, to);
    }
}

/// Drop a pending Entire Source warning once the active sequence is no longer the one it was
/// opened for (a control-channel `sequence.open` can switch it while the warning is up), the
/// project has been replaced (`file.open` of another project can reuse the sequence id), or
/// the In/Out marks were cleared, so the answer never exports another sequence or cleared marks.
fn drop_stale_warning(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if app.ui.export.confirm_entire.is_none() {
        return;
    }
    let active = app.session.state.active_sequence.map(|s| s.0);
    let replaced = app.ui.export.confirm_epoch.is_some_and(|e| e != app.session.document_epoch);
    let seq_changed = app.ui.export.confirm_seq != active;
    if replaced || seq_changed || !has_marks(app) {
        close_entire_warning(app, ctx);
    }
}

/// Applies the answer of an open Entire Source warning dialog.
pub(crate) fn poll_entire_warning(app: &mut FilmcraftApp, ctx: &egui::Context) {
    drop_stale_warning(app, ctx);
    let Some(id) = app.ui.export.confirm_dialog else { return };
    let host = crate::panels::dialogs::host(ctx);
    if let Some(dont_show) = host.with(|h| h.get_by_id::<EntireSourceWarningDialog>(id).map(|d| d.dont_show)) {
        app.ui.export.confirm_dont_show = dont_show;
    }
    let Some(result) = host.with(|h| h.take_by_id::<EntireSourceWarningDialog>(id)) else { return };
    let Some(to) = app.ui.export.confirm_entire.take() else {
        app.ui.export.confirm_dialog = None;
        return;
    };
    app.ui.export.confirm_dialog = None;
    app.ui.export.confirm_epoch = None;
    app.ui.export.confirm_seq = None;
    let craft::ui::dialog::DialogResult::Ok((range, dont_show)) = result else {
        app.ui.export.confirm_dont_show = false;
        return;
    };
    app.ui.export.confirm_dont_show = dont_show;
    let save_error = if dont_show {
        let mut prefs = app.session.prefs.clone();
        prefs.general.show_export_range_warning = false;
        app.session.set_prefs(prefs).err()
    } else {
        None
    };
    // Resync cached sequence metadata (`range_for`, file name, location) before applying the
    // chosen range so the export uses the marked range and the next frame keeps the choice.
    sync_sequence(app);
    app.ui.export.range = range.into();
    send_export(app, to);
    // keep a failed save visible after the export's own status
    if let Some(e) = save_error {
        app.ui.status = format!("{} · {}", app.ui.status, tlf!("\"Don't show this again\" wasn't saved: {e}", e = e));
    }
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::ColumnWidth;
    use craft::ui::contract::{Gap, Pad, Props as _, Show as _, ShowContainer as _};
    use craft::ui::layout_components::{Grid, Stack};
    use craft::ui::sections::Panel;
    use craft::ui::style::SurfaceKind;

    drop_stale_warning(app, ui.ctx());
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
