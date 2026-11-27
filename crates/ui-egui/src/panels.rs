//! Panel bodies. `show` dispatches on [`PanelKind`]; what a drag carries between panels is
//! `crate::drag::DragPayload`.

pub(crate) mod about;
pub mod audio_fx_editor;
pub mod caption_export;
pub(crate) mod chooser;
pub mod clip_dialogs;
pub mod clip_mismatch;
pub mod color_dialogs;
pub(crate) mod command_forms;
pub mod dialogs;
pub mod effect_controls;
pub mod effects;
pub mod essential_sound;
pub mod events;
pub mod export_mode;
pub mod eyedropper;
// owed by dialogs-w3: panels::file_dialogs (panels/dialogs.rs, clip_mismatch.rs); remove when its readers migrate
pub mod file_dialogs;
pub mod frame_export;
pub mod graphics;
pub mod graphics_templates;
pub mod import_mode;
pub mod info;
pub(crate) mod info_dialogs;
pub mod interchange_export;
pub mod keyboard;
pub(crate) mod labels;
pub(crate) mod link_media;
pub mod lumetri;
pub mod masks;
pub mod media_browser;
pub mod media_dialogs;
pub(crate) mod menu_commands;
pub mod menu_dialogs;
pub mod metadata;
pub mod meters;
pub mod misc;
pub mod mixer;
pub mod monitor;
pub(crate) mod monitor_controls;
pub(crate) mod monitor_time;
pub(crate) mod monitor_transport;
pub mod monitor_view;
pub mod motion_path;
pub mod multicam;
pub mod notes;
pub mod panel_state;
pub mod presets;
pub mod project;
pub mod project_dialogs;
pub(crate) mod project_forms;
pub(crate) mod project_settings;
pub mod project_views;
pub(crate) mod recovery;
pub mod reference;
pub mod remix;
pub(crate) mod save_prompts;
pub mod scopes;
pub mod script;
pub mod sequence_settings;
pub mod settings;
pub(crate) mod shortcuts;
pub mod slip_monitor;
pub mod text;
pub(crate) mod text_properties;
pub mod timecode;
pub mod timeline;
pub mod timeline_automation;
pub mod timeline_volume;
pub mod tools;
pub(crate) mod track_dialogs;
pub mod transform_handles;
pub mod transition_controls;
pub mod trim_monitor;
pub mod tts;
pub mod voiceover;
pub mod workspaces;

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// The texts and values of running jobs elsewhere (an export queue item, a row of the Progress
/// panel) as last shown, by key: each changes at most every [`SteadyTexts::EVERY`] seconds.
#[derive(Default)]
pub struct SteadyTexts(std::collections::HashMap<String, (f64, Box<dyn std::any::Any + Send>)>);

impl SteadyTexts {
    /// More often than about once a second, a changing number is flicker rather than news.
    pub const EVERY: f64 = 1.0;

    /// The value last shown under `key`, or `make`'s when that is [`SteadyTexts::EVERY`] old at
    /// `now` or was made as another type. Values no longer asked for (their job ended) are let go.
    pub fn sample<V: Clone + Send + 'static>(&mut self, key: &str, now: f64, make: impl FnOnce() -> V) -> V {
        self.0.retain(|_, (at, _)| (*at..*at + 10.0 * Self::EVERY).contains(&now));
        if let Some((at, value)) = self.0.get(key)
            && (*at..*at + Self::EVERY).contains(&now)
            && let Some(value) = value.downcast_ref::<V>()
        {
            return value.clone();
        }
        let value = make();
        self.0.insert(key.to_owned(), (now, Box::new(value.clone())));
        value
    }

    /// The text last shown under `key`, or `make`'s when that is [`SteadyTexts::EVERY`] old at `now`.
    // owed by export-w3, panels-w9: SteadyTexts::get (panels/export_mode/queue.rs, events.rs); remove when its readers migrate
    pub fn get(&mut self, key: &str, now: f64, make: impl FnOnce() -> String) -> String {
        self.sample(key, now, make)
    }
}

// owed by effects-w9, effects-w13, graphics-w2, monitors-w11, monitors-w12, project-w4, project-w7: panels::DragPayload (the old drag slot); remove when its readers migrate
#[derive(Clone, Debug)]
enum DragPayload {
    Item(filmcraft_project::ItemId),
    /// A bin (by id) dragged in the Project panel.
    Bin(u64),
    Source(source_drag::SourceDrag),
    Effect(String),
    /// A graphics template (id, name) from Essential Graphics ▸ Browse.
    Template(String, String),
}

/// Single egui temp slot holding the active drag payload: a project item or bin, a source, an effect or a graphics template.
// owed by effects-w9, effects-w13, graphics-w2, monitors-w11, monitors-w12, project-w4, project-w7: panels::payload_id (the old drag slot); remove when its readers migrate
fn payload_id() -> egui::Id {
    egui::Id::unique("filmcraft-drag-payload")
}

// owed by monitors-w12: panels::start_drag_source (the old drag slot); remove when its readers migrate
pub fn start_drag_source(ui: &egui::Ui, source: source_drag::SourceDrag) {
    ui.ctx().data_mut(|d| d.insert_temp(payload_id(), Some(DragPayloadBox(DragPayload::Source(source)))));
}
// owed by monitors-w11: panels::dragged_source (the old drag slot); remove when its readers migrate
pub fn dragged_source(ui: &egui::Ui) -> Option<source_drag::SourceDrag> {
    match payload(ui) {
        Some(DragPayload::Source(s)) => Some(s),
        _ => None,
    }
}
// owed by project-w4, project-w7: panels::start_drag_item (the old drag slot); remove when its readers migrate
pub fn start_drag_item(ui: &egui::Ui, item: filmcraft_project::ItemId) {
    ui.ctx().data_mut(|d| d.insert_temp(payload_id(), Some(DragPayloadBox(DragPayload::Item(item)))));
}
// owed by project-w4: panels::start_drag_bin (the old drag slot); remove when its readers migrate
pub fn start_drag_bin(ui: &egui::Ui, bin: u64) {
    ui.ctx().data_mut(|d| d.insert_temp(payload_id(), Some(DragPayloadBox(DragPayload::Bin(bin)))));
}
// owed by project-w4: panels::dragged_bin (the old drag slot); remove when its readers migrate
pub fn dragged_bin(ui: &egui::Ui) -> Option<u64> {
    match payload(ui) {
        Some(DragPayload::Bin(b)) => Some(b),
        _ => None,
    }
}
// owed by graphics-w2: panels::start_drag_template (the old drag slot); remove when its readers migrate
pub fn start_drag_template(ui: &egui::Ui, id: &str, name: &str) {
    ui.ctx().data_mut(|d| d.insert_temp(payload_id(), Some(DragPayloadBox(DragPayload::Template(id.to_string(), name.to_string())))));
}
// owed by graphics-w2: panels::dragged_template (the old drag slot); remove when its readers migrate
pub fn dragged_template(ui: &egui::Ui) -> Option<String> {
    match payload(ui) {
        Some(DragPayload::Template(id, _)) => Some(id),
        _ => None,
    }
}
// owed by effects-w13: panels::start_drag_effect (the old drag slot); remove when its readers migrate
pub fn start_drag_effect(ui: &egui::Ui, id: &str) {
    ui.ctx().data_mut(|d| d.insert_temp(payload_id(), Some(DragPayloadBox(DragPayload::Effect(id.to_string())))));
}
/// Prefix of a dragged effect payload that names a Color Grading preset rather than an effect id.
// owed by effects-w9: panels::LUMETRI_PRESET_PREFIX (the old drag slot); remove when its readers migrate
pub const LUMETRI_PRESET_PREFIX: &str = "lumetri:";
/// A Color Grading preset (Effects ▸ Color Grading Presets) dragged onto a clip: an effect payload
/// `lumetri:<name>` the Timeline applies with `lumetri.applyPreset`.
// owed by effects-w13: panels::start_drag_lumetri_preset (the old drag slot); remove when its readers migrate
pub fn start_drag_lumetri_preset(ui: &egui::Ui, name: &str) {
    start_drag_effect(ui, &format!("{LUMETRI_PRESET_PREFIX}{name}"));
}
// owed by effects-w9, effects-w13, graphics-w2, monitors-w11, monitors-w12, project-w4, project-w7: panels::DragPayloadBox (the old drag slot); remove when its readers migrate
#[derive(Clone, Debug)]
struct DragPayloadBox(DragPayload);

// owed by effects-w9, monitors-w11, project-w4, project-w7: panels::payload (the old drag slot); remove when its readers migrate
fn payload(ui: &egui::Ui) -> Option<DragPayload> {
    ui.ctx().data(|d| d.get_temp::<Option<DragPayloadBox>>(payload_id())).flatten().map(|b| b.0)
}
// owed by project-w4, project-w7: panels::dragged_project_item (the old drag slot); remove when its readers migrate
pub fn dragged_project_item(ui: &egui::Ui) -> Option<filmcraft_project::ItemId> {
    match payload(ui) {
        Some(DragPayload::Item(i)) => Some(i),
        Some(DragPayload::Source(s)) => Some(s.item),
        _ => None,
    }
}
/// An item dragged from the Project panel (or the Media Browser), but not a Source Monitor drag,
/// whose In/Out range and video/audio choice only a timeline drop keeps.
// owed by project-w4: panels::dragged_panel_item (the old drag slot); remove when its readers migrate
pub fn dragged_panel_item(ui: &egui::Ui) -> Option<filmcraft_project::ItemId> {
    match payload(ui) {
        Some(DragPayload::Item(i)) => Some(i),
        _ => None,
    }
}
/// The items a drag from the Project panel carries: the whole selection when the dragged item is
/// one of several selected, otherwise just the dragged item.
// owed by project-w4: panels::dragged_selection (the old drag slot); remove when its readers migrate
pub fn dragged_selection(app: &FilmcraftApp, item: filmcraft_project::ItemId) -> Vec<filmcraft_project::ItemId> {
    let sel = &app.session.state.project_selection;
    // the selection can hold bins beside items (one id space): only items can be placed
    if sel.len() > 1 && sel.contains(&item) { sel.iter().copied().filter(|i| app.session.project.item(*i).is_some()).collect() } else { vec![item] }
}
// owed by effects-w9: panels::dragged_effect (the old drag slot); remove when its readers migrate
pub fn dragged_effect(ui: &egui::Ui) -> Option<String> {
    match payload(ui) {
        Some(DragPayload::Effect(e)) => Some(e),
        _ => None,
    }
}
// owed by effects-w9, project-w4: panels::clear_drag (the old drag slot); remove when its readers migrate
pub fn clear_drag(ui: &egui::Ui) {
    ui.ctx().data_mut(|d| d.insert_temp::<Option<DragPayloadBox>>(payload_id(), None));
}

/// Temp-store key marking a cancelled drag until the button is released, so it cannot restart immediately.
// owed by project-w4, project-w7: panels::cancelled_id (the old drag slot); remove when its readers migrate
fn cancelled_id() -> egui::Id {
    egui::Id::unique("filmcraft-drag-cancelled")
}

/// Abandon the drag in progress (Escape, #580): nothing is dropped, and nothing restarts it until
/// the button comes up.
// owed by project-w4: panels::cancel_drag (the old drag slot); remove when its readers migrate
pub fn cancel_drag(ui: &egui::Ui) {
    clear_drag(ui);
    ui.ctx().data_mut(|d| d.insert_temp(cancelled_id(), true));
}

/// Whether the press in progress had its drag cancelled with Escape.
// owed by project-w4, project-w7: panels::drag_cancelled (the old drag slot); remove when its readers migrate
pub fn drag_cancelled(ui: &egui::Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(cancelled_id())).unwrap_or(false)
}

#[cfg(test)]
mod steady_text_tests {
    use std::time::Duration;

    use super::SteadyTexts;

    #[test]
    fn a_text_is_made_again_once_a_second_and_forgotten_when_no_longer_asked_for() {
        let mut texts = SteadyTexts::default();
        assert_eq!(texts.sample("a", 5.0, || String::from("1")), "1");
        assert_eq!(texts.sample("a", 5.9, || String::from("2")), "1");
        assert_eq!(texts.sample("b", 5.9, || String::from("x")), "x", "each key has its own");
        assert_eq!(texts.sample("a", 6.0, || String::from("3")), "3");
        // a clock that went back (a test, a new session) makes the text again
        assert_eq!(texts.sample("a", 1.0, || String::from("4")), "4");
        // another value type under its own key follows the same rule
        assert_eq!(texts.sample("eta", 1.0, || Some(Duration::from_secs(9))), Some(Duration::from_secs(9)));
        assert_eq!(texts.sample("eta", 1.5, || None::<Duration>), Some(Duration::from_secs(9)));
        // "b" and "eta", last made at 5.9 and 1.0, ended long ago
        texts.sample("a", 100.0, || String::from("5"));
        assert_eq!(texts.0.len(), 1);
    }
}

/// ` · 2:05 left`: the time a job has left, as it follows a percentage.
pub fn left_text(d: std::time::Duration) -> String {
    tlf!(" · {time} left", time = filmcraft_engine::export::format_eta(d))
}

/// [`left_text`] for a job or queue item whose JSON has `etaSeconds`, nothing while it is null.
pub fn eta_suffix(job: &serde_json::Value) -> String {
    job["etaSeconds"].as_f64().and_then(|s| std::time::Duration::try_from_secs_f64(s).ok()).map(left_text).unwrap_or_default()
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, p: PanelKind, rect: egui::Rect) {
    match p {
        PanelKind::Program if slip_monitor::active(app) => slip_monitor::show(app, ui, rect),
        PanelKind::Program if !app.session.state.edit_points.is_empty() => trim_monitor::show(app, ui, rect),
        PanelKind::Program => monitor::show(app, ui, rect, monitor::Which::Program),
        PanelKind::Source => monitor::show(app, ui, rect, monitor::Which::Source),
        PanelKind::Timeline => timeline::show(app, ui, rect),
        PanelKind::Project => project::show(app, ui, project::Panel::Main),
        PanelKind::Bin(n) => project::show(app, ui, project::Panel::Bin(n)),
        PanelKind::Tools => tools::show(app, ui),
        PanelKind::Effects => effects::show(app, ui, rect),
        PanelKind::EffectControls => effect_controls::show(app, ui, rect),
        PanelKind::AudioMeters => meters::show(app, ui),
        PanelKind::LumetriColor => lumetri::show(app, ui, rect),
        PanelKind::Properties if graphics::graphic_selected(app) => graphics::properties(app, ui, rect),
        PanelKind::Properties if text::caption_selected(app) => text::caption_properties(app, ui, rect),
        PanelKind::Properties => effect_controls::properties_panel(app, ui, rect),
        PanelKind::EssentialGraphics => graphics_templates::essential_graphics(app, ui, rect),
        PanelKind::History => misc::history(app, ui, rect),
        PanelKind::Markers => misc::markers(app, ui, rect),
        PanelKind::Info => info::show(app, ui),
        PanelKind::MediaBrowser => media_browser::show(app, ui),
        PanelKind::AudioTrackMixer => mixer::track_mixer(app, ui),
        PanelKind::AudioClipMixer => mixer::clip_mixer(app, ui),
        PanelKind::LumetriScopes => scopes::show(app, ui, rect),
        PanelKind::Metadata => metadata::show(app, ui),
        PanelKind::Timecode => timecode::show(app, ui, rect),
        PanelKind::Events => events::events(app, ui, rect),
        PanelKind::Progress => events::progress(app, ui, rect),
        PanelKind::ReferenceMonitor => reference::show(app, ui, rect),
        PanelKind::Text => text::show(app, ui, rect),
        PanelKind::Script => script::show(app, ui, rect),
        PanelKind::EssentialSound => essential_sound::show(app, ui),
        PanelKind::TextToSpeech => tts::show(app, ui, rect),
        PanelKind::ProjectNotes => notes::show(app, ui),
        other => {
            let text = tlf!("{panel} — coming in a later milestone", panel = crate::i18n::I18N.t(crate::i18n::lang(), other.title()));
            use craft::ui::contract::Show as _;
            craft::ui::display::Text::new(text).shade(craft::ui::display::Shade::Faint).show(ui);
        }
    }
}

pub(crate) mod transcript_cache;

pub mod custom_colors;
pub mod marker_menu;
pub mod marker_properties;
pub mod source_drag;
// owed by monitors-w10: panels::source_range (panels/monitor.rs); remove when its readers migrate
pub mod source_range;

pub mod markers_panel;
pub mod palette_manager;
