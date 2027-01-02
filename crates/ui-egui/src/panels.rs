//! Panel bodies. `show` dispatches on [`PanelKind`]; what a drag carries between panels is
//! `crate::drag::DragPayload`.

pub(crate) mod about;
mod attributes_dialog;
pub mod audio_fx_editor;
pub mod caption_export;
pub mod caption_import;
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod folder_recovery;
pub mod frame_export;
pub mod graphics;
pub mod graphics_templates;
pub mod home;
pub mod import_mode;
pub mod info;
pub(crate) mod info_dialogs;
pub mod interchange_export;
pub mod keyboard;
pub(crate) mod labels;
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
pub(crate) mod new_project;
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
pub mod speech_model;
pub mod text;
pub mod time_display;
pub mod timecode;
pub mod timeline;
pub mod timeline_automation;
pub mod timeline_volume;
pub mod tools;
pub(crate) mod track_dialogs;
pub mod transcript_export;
pub mod transform_handles;
pub mod transition_controls;
pub mod trim_monitor;
pub mod tts;
pub mod voiceover;
pub mod workspaces;

use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// A list's `events` without the selection changes that keys made, for a list whose click opens or applies a row and
/// whose arrow keys only move through the rows. `shown` is the list's shown rows.
///
/// The list reports a click that a screen reader or an agent asked for as `Keys`, as it does an arrow key. In a pass
/// with key input, such a click is told from a key by the request for a click on its row.
pub(crate) fn without_key_moves<K: PartialEq, E>(
    ctx: &egui::Context,
    shown: &[craft::ui::contract::ShownRow<K>],
    events: Vec<craft::ui::contract::CollectionEvent<K, E>>,
) -> Vec<craft::ui::contract::CollectionEvent<K, E>> {
    use craft::behavior::SelectionChange;
    use craft::ui::contract::{CollectionEvent, LeadSource};
    if !craft::ui::runtime::keys::keyed(ctx) {
        return events;
    }
    let click_count = |key: &K| {
        shown.iter().find(|row| row.key == *key).map_or(0, |row| ctx.input(|input| input.num_accesskit_action_requests(row.id, egui::accesskit::Action::Click)))
    };
    /// The row of a single-item pick that can count against its click requests.
    fn picked<K, E>(event: &CollectionEvent<K, E>) -> Option<&K> {
        match event {
            CollectionEvent::Selection { by: LeadSource::Pointer, .. } => None,
            CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } if keys.len() == 1 => keys.first(),
            CollectionEvent::Selection { change: SelectionChange::Toggle(key), .. } | CollectionEvent::Picked { key, .. } => Some(key),
            _ => None,
        }
    }
    let kept: Vec<bool> = events
        .iter()
        .enumerate()
        .map(|(at, event)| match event {
            CollectionEvent::Selection { by: LeadSource::Pointer, .. } => true,
            // Requests follow key navigation, so keep the last pick for each request on this row.
            CollectionEvent::Selection { .. } => picked(event).is_some_and(|key| {
                let clicks = click_count(key);
                events[at + 1..].iter().filter(|later| picked(later) == Some(key)).take(clicks).count() < clicks
            }),
            _ => true,
        })
        .collect();
    events.into_iter().zip(kept).filter_map(|(event, kept)| kept.then_some(event)).collect()
}

/// A panel's empty state (no sequence, nothing selected): the framework's empty-state notice saying
/// `message`, filling the room it is shown in, so it stands in the middle of the panel's body as
/// production's did. The caller adds its actions and shows it.
pub(crate) fn empty_state<'a>(message: impl Into<craft::ui::runtime::env::Label>) -> craft::ui::notices::Notice<'a> {
    use craft::ui::contract::Props as _;
    craft::ui::notices::Notice::new(craft::theme::variant::Tone::Neutral, message)
        .layout(craft::ui::notices::NoticeLayout::Centred)
        // Production's empty states stack their buttons, as wide as the widest.
        .centred_actions(craft::ui::notices::CentredActions::Column)
        .sizing(craft::ui::contract::Sizing::Fill)
}

/// Shows `notice` as a feature's invitation (`EmptyStateLook::Feature`): production drew the Text panel's empty states
/// (Add captions, Transcribe sequence) with a 40 px picture, a 16 px semibold title and 200 px buttons, larger than
/// its other panels' empty states (row 1778).
pub(crate) fn show_feature_empty_state(notice: craft::ui::notices::Notice<'_>, ui: &mut egui::Ui) {
    use craft::ui::contract::Show as _;
    craft::ui::runtime::env::with_env(
        ui,
        |overrides| {
            overrides.values.set(craft::ui::notices::EmptyStateLook::Feature);
        },
        |ui| {
            notice.show(ui);
        },
    );
}

/// A child `Ui` for a list panel's body in `rect` (History, Events, Progress), inset on every side by the theme's
/// padding inside panels (`space.pad.regular`), as production inset those panels' content from the panel's edge.
pub(crate) fn padded_body(ui: &mut egui::Ui, rect: egui::Rect) -> egui::Ui {
    let pad = craft::ui::runtime::env::Env::of(ui).tokens.tokens().space.pad.regular;
    ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(pad)))
}

/// The texts and values of running jobs elsewhere (an export queue item, a row of the Progress
/// panel) as last shown, by key: each changes at most every [`SteadyTexts::EVERY`] seconds.
#[derive(Default)]
pub struct SteadyTexts(std::collections::HashMap<String, (f64, Box<dyn std::any::Any + Send>)>);

impl SteadyTexts {
    /// More often than about once a second, a changing number is flicker rather than news.
    pub const EVERY: f64 = 1.0;

    /// The value [`SteadyTexts::sample`] would give for `key` at `now` without making one: for a caller whose `make`
    /// needs what it cannot lend while this is borrowed, or is costly to set up.
    pub fn fresh<V: Clone + Send + 'static>(&self, key: &str, now: f64) -> Option<V> {
        let (at, value) = self.0.get(key)?;
        (*at..*at + Self::EVERY).contains(&now).then(|| value.downcast_ref::<V>().cloned()).flatten()
    }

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

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, p: PanelKind, rect: egui::Rect) {
    match p {
        PanelKind::Program if slip_monitor::active(app) => slip_monitor::show(app, ui, rect),
        PanelKind::Program if !app.session.state.edit_points.is_empty() => trim_monitor::show(app, ui, rect),
        PanelKind::Program => monitor::show(app, ui, rect, monitor::Which::Program),
        PanelKind::Source => {
            // Help's example clip shows in its private monitor (#5364).
            if script::with_example_monitor(app, |preview| monitor::show(preview, ui, rect, monitor::Which::Source)).is_none() {
                monitor::show(app, ui, rect, monitor::Which::Source);
            }
        }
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
        PanelKind::Metadata => metadata::show(app, ui, rect),
        PanelKind::Timecode => timecode::show(app, ui, rect),
        PanelKind::Events => events::events(app, ui, rect),
        PanelKind::Progress => events::progress(app, ui, rect),
        PanelKind::ReferenceMonitor => reference::show(app, ui, rect),
        PanelKind::Text => text::show(app, ui, rect),
        PanelKind::Script => script::show(app, ui, rect),
        PanelKind::EssentialSound => essential_sound::show(app, ui),
        PanelKind::TextToSpeech => tts::show(app, ui),
        PanelKind::ProjectNotes => notes::show(app, ui),
        other => {
            let text = tlf!("{panel} — coming in a later milestone", panel = crate::i18n::I18N.t(crate::i18n::lang(), other.title()));
            use craft::ui::contract::Show as _;
            empty_state(text).show(ui);
        }
    }
}

pub(crate) mod transcript_cache;

pub mod custom_colors;
pub mod marker_menu;
pub mod marker_properties;
pub mod source_drag;

pub mod markers_panel;
pub mod palette_manager;
