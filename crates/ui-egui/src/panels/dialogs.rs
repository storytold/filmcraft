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

/// The hosted dialogs whose footer stands at the end edge: production laid their buttons out right to left, Cancel
/// then the accented OK at the window's end edge (Sequence Settings, Add Tracks, Set Transition Duration, Export Frame,
/// Keyboard Shortcuts), where the root's footer (`appearance::root_env`) stands at the start as production's other
/// dialogs did.
const END_FOOTERS: &[&str] = &["sequenceSettings", "addTracks", "transitionDuration", "exportFrame", "shortcuts"];

/// The look of a prompt production drew as one of its small egui windows rather than a message box (the error window,
/// the failed-link notice): the form dialogs' title bar and footer.
pub(crate) fn small_window(overrides: &mut craft::ui::runtime::env::Overrides) {
    overrides.values.set(craft::ui::dialog::PromptLook::Dialog);
}

/// The alpha of the black production's egui modals laid over the window behind them (egui's modal backdrop), where its
/// windows left it clear.
pub(crate) const MODAL_SHADE: u8 = 100;

/// The hosted dialogs production showed as egui modals, which dimmed the window behind them: the Save Project
/// prompt (asked before quitting, closing, opening a project or starting a new one), the revert and recovery
/// questions, Clip Mismatch, Marker Properties and the Project Colors manager.
const SHADED: &[&str] =
    &["quit", "closeProject", "openProject", "openDemoProject", "newProject.save", "revert", "recovery", "clipMismatch", "markerProperties", "palette"];

/// Gives the main window's dialog host the looks of the dialogs that stand apart from the root's.
fn dialog_looks(ctx: &egui::Context) {
    host(ctx).with(|host| {
        for key in END_FOOTERS {
            host.key_env(*key, |values| {
                values.set(craft::ui::sections::DialogFooterLook::End);
            });
        }
        for key in SHADED {
            host.key_env(*key, |values| {
                values.set(craft::ui::style::ModalBackdrop::Shade(MODAL_SHADE));
            });
        }
    });
}

/// Show the windows that need the shell body UI.
pub(crate) fn windows(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let open = match app.dialog {
        Some(Dialog::About) => Some(super::about::show(app, ui)),
        Some(Dialog::Preferences) => Some(super::settings::show(app, ui)),
        _ => None,
    };
    if open == Some(false) {
        app.dialog = None;
    }
    super::info_dialogs::show_system_info(app, ui);
    crate::links::show_failed(app, ui);
    super::caption_import::show_warnings(app, ui);
    super::caption_export::show_warnings(app, ui);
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
                .stacked_options()
                .options_keyed_by_dialog(),
        ];
        for (id, _) in options {
            rows.push(
                Param::number(format!("{id}.value"), "", 0.0, 0.1, 1)
                    .bounds(Some(-96.0), Some(96.0))
                    .unit(UnitKind::Decibels)
                    // Production's gain fields wrote their tenth ("0.0 dB") where its other form numbers trimmed (q837).
                    .keep_decimals()
                    .under_option(id)
                    .beside_previous()
                    .enabled_when("mode", id),
            );
        }
        rows.push(Param::read_only_text("peak", tl!("Peak Amplitude:"), peak.clone()));
        ParamDialog::new("audioGain", tl!("Audio Gain"), rows)
            .values(Bind::bound(fields))
            .remember(SaveKey::new("filmcraft.audioGain"))
            .remember_for(Lifetime::Saved)
            // Production accented Audio Gain's OK, in a window 340 px wide.
            .accent_ok(true)
            .shaped(command_forms::width(craft::ui::contract::LeastWidth::Points(324)))
    });
    command_forms::open(app, ctx, form, Box::new(AudioGain))
}

/// Route dialog events once per pass; queued events are consumed only on the pass that receives them.
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    dialog_looks(ctx);
    crate::appearance::follow_mode_pref(app, ctx);
    if std::mem::take(&mut app.offer_recovery) {
        super::recovery::offer(app, ctx);
    }
    command_forms::pump(app, ctx);
    super::save_prompts::pump(app, ctx);
    command_forms::colors(app, ctx);
    super::marker_properties::poll(app, ctx);
    super::custom_colors::poll(app, ctx);
    super::palette_manager::poll(app, ctx);
    super::media_dialogs::poll_link_media(app, ctx);
    super::shortcuts::poll(app, ctx);
    super::clip_mismatch::poll(app, ctx);
    super::timeline::numbered::poll(app, ctx);
    super::recovery::poll(app, ctx);
    super::audio_fx_editor::poll(app, ctx);
    super::voiceover::poll(app, ctx);
    super::project_dialogs::pump(app, ctx);
    super::media_browser::columns::pump(app, ctx);
    super::export_mode::presets::poll(app, ctx);
    super::monitor_view::poll_guides(app, ctx);
    super::workspaces::dialogs(app, ctx);
    super::misc::history_dialogs(app, ctx);
}
