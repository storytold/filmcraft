//! Dialog dispatch and Audio Gain.

use super::command_forms::{self, Accepted, FormOwner};
use crate::{Dialog, FilmcraftApp};
use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::{
    env::UnitKind,
    memory::{Lifetime, SaveKey},
};
use serde_json::{Value, json};

/// The dialog host of the main window; do not lock it from a hosted dialog.
pub(crate) fn host(ctx: &egui::Context) -> craft::ui::shell::WindowDialogs {
    craft::ui::shell::WindowDialogs::of(ctx, &craft::ui::runtime::env::WindowKey::main())
}

/// Show the windows that need the shell body UI.
pub(crate) fn windows(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    crate::widgets::color_picker::poll_hosted(app, ui);
    // owed by dialogs-w3: dg.A2, neutral until dialogs-w3 writes it (runs every frame)
    let _ = (app, ui);
}

/// Open the Audio Gain dialog.
#[allow(dead_code)] // P3(dialogs-w3): dg.A4
// owed by dialogs-w3: dg.A4 (the pilot app batch reaches it; dialogs-w3 writes the behaviour)
pub(crate) fn open_audio_gain(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<serde_json::Value, String> {
    let _ = (app, ctx);
    Err("the Audio Gain dialog is not available yet".into())
}

pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    crate::panels::marker_properties::poll(app, ctx);
    crate::panels::custom_colors::show(app, ctx);
    crate::panels::palette_manager::show(app, ctx);
    crate::panels::media_dialogs::show(app, ctx);
    crate::panels::color_dialogs::show(app, ctx);
    crate::panels::clip_dialogs::show(app, ctx);
    crate::panels::menu_dialogs::show(app, ctx);
    crate::panels::graphics_templates::show(app, ctx);
    crate::panels::presets::save_dialog(app, ctx);
    crate::panels::audio_fx_editor::show(app, ctx);
    crate::panels::multicam::show_dialog(app, ctx);
    crate::panels::multicam::show_edit_cameras(app, ctx);
    crate::panels::monitor_view::dialogs(app, ctx);
    crate::panels::graphics::dialogs(app, ctx);
    crate::panels::workspaces::dialogs(app, ctx);
    crate::panels::voiceover::show(app, ctx);
    crate::panels::remix::show(app, ctx);
    // owed by dialogs-w3: the failed-link notice takes a Ui and runs in `windows` (dg.A2)
    crate::panels::interchange_export::show(app, ctx);
    crate::panels::caption_export::show(app, ctx);
    crate::panels::frame_export::show(app, ctx);
    crate::panels::project_dialogs::show(app, ctx);
    crate::panels::media_browser::dialogs(app, ctx);
    crate::panels::misc::history_dialogs(app, ctx);
    let Some(d) = app.dialog else { return };
    if let Some(still_open) = crate::panels::file_dialogs::show(app, ctx, d) {
        if !still_open && app.dialog == Some(d) {
            app.dialog = None;
        }
        return;
    }
    let mut open = true;
    match d {
        Dialog::About => {
            egui::Window::new(tl!("About FilmCraft"))
                .id(egui::Id::unique("About FilmCraft"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .pivot(egui::Align2::CENTER_CENTER)
                .default_pos(crate::widgets::dialog_center(ctx))
                .show(ctx, |ui| about(app, ui));
            if crate::widgets::escape_closes(ctx) {
                open = false;
            }
        }
        // owed by dialogs-w3: rewritten when dialogs-w3 moves to shortcuts::show(app, ui) in `windows` (dg.A2)
        Dialog::Shortcuts => return,
        Dialog::AudioGain => {
            if !audio_gain(app, ctx) {
                app.dialog = None;
            }
            return;
        }
        Dialog::DeleteTracks => {
            if !delete_tracks(app, ctx) {
                app.dialog = None;
            }
            return;
        }
        Dialog::AddTracks => {
            if !add_tracks(app, ctx) {
                app.dialog = None;
            }
            return;
        }
        Dialog::TransitionDuration => {
            if !crate::panels::transition_controls::duration_dialog(app, ctx) && app.dialog == Some(d) {
                app.dialog = None;
            }
            return;
        }
        Dialog::SequenceSettings => {
            if !crate::panels::sequence_settings::show(app, ctx) && app.dialog == Some(d) {
                app.dialog = None;
            }
            return;
        }
        Dialog::ClipMismatch => {
            if !crate::panels::clip_mismatch::show(app, ctx) && app.dialog == Some(d) {
                app.dialog = None;
            }
            return;
        }
        Dialog::NewSequence | Dialog::Preferences | Dialog::Recovery | Dialog::RevertConfirm => {}
    }
    if !open {
        app.dialog = None;
    }
    crate::links::show_failed(app, ui);
    crate::widgets::color_picker::poll_hosted(app, ui);
}

struct AudioGain;

impl FormOwner for AudioGain {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        let mode = result.fields.text("mode").unwrap_or("adjust");
        let db = result.fields.number(&format!("{mode}.value")).unwrap_or(0.0);
        match app.session.execute("clip.audioGain", json!({"mode": mode, "db": db})) {
            Ok(_) => result.remember(ctx),
            Err(error) => app.ui.status = error.to_string(),
        }
        Accepted::Close
    }
}

/// Open the remembered Audio Gain form.
pub(crate) fn open_audio_gain(app: &mut FilmcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let peak = app.session.execute("clip.audioPeak", json!({})).ok().and_then(|value| value["peakDb"].as_f64());
    let peak = peak.map(|value| format!("{value:.1} dB")).unwrap_or_else(|| "—".into());
    let form = HostedParamDialog::new(ctx, "audioGain", DialogFields::new(), move |fields| {
        let options = [
            ("set", tl!("Set Gain to:")),
            ("adjust", tl!("Adjust Gain by:")),
            ("normalizeMax", tl!("Normalize Max Peak to:")),
            ("normalizeAll", tl!("Normalize All Peaks to:")),
        ];
        let mut rows = vec![
            Param::new("mode", "", ParamKind::radio(options.iter().map(|(id, label)| ((*id).into(), (*label).into())).collect(), Some("adjust".into())))
                .stacked_options(),
        ];
        for (id, _) in options {
            rows.push(
                Param::number(format!("{id}.value"), "", 0.0, 0.1, 1)
                    .bounds(Some(-96.0), Some(96.0))
                    .unit(UnitKind::Decibels)
                    .under_option(id)
                    .enabled_when("mode", id),
            );
        }
        rows.push(Param::read_only_text("peak", tl!("Peak Amplitude:"), peak.clone()));
        ParamDialog::new("audioGain", tl!("Audio Gain"), rows)
            .values(Bind::bound(fields))
            .remember(SaveKey::new("filmcraft.audioGain"))
            .remember_for(Lifetime::Saved)
    });
    command_forms::open(app, ctx, form, Box::new(AudioGain))
}

/// Route dialog events once per pass; queued events are consumed only on the pass that receives them.
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if std::mem::take(&mut app.offer_recovery) {
        let remaining = app.session.recovery_candidates().len();
        super::recovery::offer(app, ctx, remaining);
    }
    command_forms::pump(app, ctx);
    super::save_prompts::pump(app, ctx);
    command_forms::colors(app, ctx);
    super::marker_properties::poll(app, ctx);
    super::custom_colors::poll(app, ctx);
    super::palette_manager::poll(app, ctx);
    super::link_media::poll(app, ctx);
    super::info_dialogs::poll(app, ctx);
    super::clip_mismatch::poll(app, ctx);
    super::recovery::poll(app, ctx);
    super::mixer::show_hide::poll(app, ctx);
    super::audio_fx_editor::poll(app, ctx);
    super::voiceover::poll(app, ctx);
    super::project_dialogs::pump(app, ctx);
    super::media_browser::columns::pump(app, ctx);
    super::export_mode::presets::poll(app, ctx);
    super::monitor_view::poll_guides(app, ctx);
    super::workspaces::dialogs(app, ctx);
    super::misc::history_dialogs(app, ctx);
}
