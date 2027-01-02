//! The controls bar under a monitor's picture.

use craft::behavior::IconId;
use craft::theme::TypeRole;
use craft::timeline::ui::TimecodeField;
use craft::ui::bars::{Bar, BarGroup, BarKind};
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::pickers::Select;
use craft::ui::text::FieldLook;
use filmcraft_project::marked_end;
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::monitor::Which;
use crate::panels::monitor_time::StripCtx;
use crate::panels::monitor_view::{self, ZOOMS};
use crate::state::PlaybackRes;

#[derive(Clone, Copy, Debug, PartialEq)]
enum ZoomPick {
    Fit,
    Level(usize),
    Other,
}

fn dispatch(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which, command: &str) {
    if let Some(Err(error)) = monitor_view::route(app, ctx, &format!("view.{command}"), &json!({"monitor": monitor_view::prefix(which)})) {
        app.ui.status = error;
    }
}

/// A row of the settings menu: its automation key under the monitor's `settings`, its label, its check, and whether
/// the menu stays open when it runs.
struct SettingsItem<'a> {
    key: &'a str,
    label: &'a str,
    checked: bool,
    toggle: bool,
}

fn menu_command(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, item: SettingsItem<'_>, command: &str, params: serde_json::Value) {
    let SettingsItem { key, label, checked, toggle } = item;
    let prefix = monitor_view::prefix(which);
    if MenuItem::new(label.to_string()).check(checked).keep_open(toggle).automation_key(format!("{prefix}.settings.{key}")).show(ui).ran
        && let Err(error) = crate::menus::invoke(app, ui.ctx(), command, params)
    {
        app.ui.status = error;
    }
}

fn view_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, key: &str, label: &str, checked: bool, toggle: bool) {
    let prefix = monitor_view::prefix(which);
    if MenuItem::new(label.to_string()).check(checked).keep_open(toggle).automation_key(format!("{prefix}.settings.{key}")).show(ui).ran {
        dispatch(app, ui.ctx(), which, key);
    }
}

/// A row of the settings menu that runs an action: it has no check mark, so a screen reader does not read it as
/// a check box that is off.
fn action_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, (key, label, keep_open): (&str, &str, bool), command: &str, params: serde_json::Value) {
    let prefix = monitor_view::prefix(which);
    if MenuItem::new(label.to_string()).keep_open(keep_open).automation_key(format!("{prefix}.settings.{key}")).show(ui).ran
        && let Err(error) = crate::menus::invoke(app, ui.ctx(), command, params)
    {
        app.ui.status = error;
    }
}

/// The Safe Zones submenu: show, next, one checked row per layout, the strength of the fill, reload.
fn safe_zone_rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which) {
    let prefix = monitor_view::prefix(which);
    let on = crate::panels::safe_zones::is_on(app, which);
    let prefs = app.session.prefs.guides.safe_zone.clone();
    let layouts: Vec<(String, String)> = app.session.safe_zones.layouts().map(|l| (l.id.clone(), crate::panels::safe_zones::name(l))).collect();
    // keyed as its rows are, so the control channel opens the submenu by its name
    Menu::submenu_row_keyed(ui, tl!("Safe Zones"), format!("{prefix}.settings.safeZone"), true, None, |ui, _| {
        let item = SettingsItem { key: "safeZone.show", label: tl!("Show Safe Zones"), checked: on, toggle: true };
        menu_command(app, ui, which, item, "view.safeZone", json!({"monitor": prefix}));
        action_row(app, ui, which, ("safeZone.next", tl!("Next Safe Zone Layout"), true), "view.safeZone.next", json!({"monitor": prefix}));
        Divider::horizontal().show(ui);
        for (id, name) in &layouts {
            let key = format!("safeZone.choose.{id}");
            let item = SettingsItem { key: &key, label: name, checked: *id == prefs.layout, toggle: false };
            menu_command(app, ui, which, item, "view.safeZone.choose", json!({"monitor": prefix, "layout": id}));
        }
        Divider::horizontal().show(ui);
        for (key, label, percent) in [("light", tl!("Light Fill"), 25), ("medium", tl!("Medium Fill"), 50), ("strong", tl!("Strong Fill"), 75)] {
            let key = format!("safeZone.strength.{key}");
            let item = SettingsItem { key: &key, label, checked: prefs.strength == percent, toggle: false };
            menu_command(app, ui, which, item, "view.safeZone.strength", json!({"percent": percent}));
        }
        Divider::horizontal().show(ui);
        action_row(app, ui, which, ("safeZone.reload", tl!("Reload Safe Zone Files"), false), "view.safeZone.reload", json!({}));
    });
}

fn settings(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which) {
    let prefix = monitor_view::prefix(which);
    let view = monitor_view::view(app, which).clone();
    let use_gpu = monitor_view::uses_gpu_compositor(app, which, &view);
    let button = IconButton::new(IconId::new("wrench")).label(tl!("Settings")).automation_key(format!("{prefix}.settings")).show(ui);
    Menu::new(tl!("Settings")).opened_by(&button.response, Trigger::Click).show(ui, |ui, _| {
        view_row(app, ui, which, "display.composite", tl!("Composite Video"), view.display_mode() == Some(crate::state::DisplayMode::Composite), false);
        Menu::submenu_row(ui, tl!("RGBA Channels"), |ui, _| {
            for (key, label, mode) in [
                ("display.alpha", tl!("Alpha"), crate::state::DisplayMode::Alpha),
                ("display.red", tl!("Red"), crate::state::DisplayMode::Red),
                ("display.green", tl!("Green"), crate::state::DisplayMode::Green),
                ("display.blue", tl!("Blue"), crate::state::DisplayMode::Blue),
            ] {
                view_row(app, ui, which, key, label, view.display_mode() == Some(mode), false);
            }
        });
        if which == Which::Program {
            view_row(app, ui, which, "display.multicam", tl!("Multi-Camera"), view.multicam, false);
            view_row(app, ui, which, "display.comparison", tl!("Comparison View"), view.display_mode() == Some(crate::state::DisplayMode::Comparison), false);
        } else {
            view_row(
                app,
                ui,
                which,
                "display.audioWaveform",
                tl!("Audio Waveform"),
                view.display_mode() == Some(crate::state::DisplayMode::AudioWaveform),
                false,
            );
            view_row(
                app,
                ui,
                which,
                "display.videoAndWaveform",
                tl!("Video and Audio Waveform Split"),
                view.display_mode() == Some(crate::state::DisplayMode::VideoAndWaveform),
                false,
            );
        }
        Divider::horizontal().show(ui);
        for (label, group, current) in [(tl!("Playback Resolution"), "playbackRes", view.res), (tl!("Paused Resolution"), "pausedRes", view.paused_res)] {
            // keyed as its rows are, so the control channel opens the submenu by its name
            let head = format!("{}.settings.{group}", monitor_view::prefix(which));
            Menu::submenu_row_keyed(ui, label, head, true, None, |ui, _| {
                for (key, resolution) in monitor_view::RES_NAMES {
                    view_row(
                        app,
                        ui,
                        which,
                        &format!("{group}.{key}"),
                        monitor_view::resolution_choice_label(resolution, use_gpu),
                        current == resolution,
                        false,
                    );
                }
            });
        }
        // keyed as the resolution submenus are, so the control channel opens it by name
        let head = format!("{}.settings.cpuPreview", monitor_view::prefix(which));
        Menu::submenu_row_keyed(ui, tl!("CPU Preview"), head, true, None, |ui, _| {
            for (key, mode) in monitor_view::CPU_PREVIEW_NAMES {
                view_row(app, ui, which, &format!("cpuPreview.{key}"), crate::i18n::t(mode.label()), view.cpu_preview == mode, false);
            }
        });
        view_row(app, ui, which, "highQualityPlayback", tl!("High Quality Playback"), view.high_quality, true);
        Divider::horizontal().show(ui);
        view_row(app, ui, which, "showRulers", tl!("Show Rulers"), view.show_rulers, true);
        Menu::submenu_row(ui, tl!("Centering Grid"), |ui, _| {
            view_row(app, ui, which, "centerGrid", tl!("Centering Grid"), view.center_grid, true);
            Divider::horizontal().show(ui);
            for (key, pattern) in crate::panels::monitor_view::CENTER_GRID_NAMES {
                view_row(
                    app,
                    ui,
                    which,
                    &format!("centerGrid.{key}"),
                    crate::i18n::t(pattern.label()),
                    view.center_grid && view.center_grid_pattern == pattern,
                    false,
                );
            }
        });
        let item = SettingsItem { key: "monitorFullScreen", label: tl!("Full Screen on Monitor"), checked: false, toggle: false };
        menu_command(app, ui, which, item, "view.monitorFullScreen", json!({"monitor": prefix}));
        if which == Which::Program {
            let item = SettingsItem { key: "restoreProgramMonitor", label: tl!("Restore Program Monitor"), checked: false, toggle: false };
            menu_command(app, ui, which, item, "view.restoreProgramMonitor", json!({"monitor": prefix}));
        }
        view_row(app, ui, which, "showGuides", tl!("Show Guides"), view.show_guides, true);
        if !view.guides.is_empty() {
            view_row(app, ui, which, "lockGuides", tl!("Lock Guides"), view.lock_guides, true);
            view_row(app, ui, which, "clearGuides", tl!("Clear Guides"), false, false);
        }
        if which == Which::Program {
            view_row(app, ui, which, "snapInProgramMonitor", tl!("Snap in Program Monitor"), view.snap, true);
        }
        view_row(app, ui, which, "transparencyGrid", tl!("Transparency Grid"), view.transparency_grid, true);
        Divider::horizontal().show(ui);
        view_row(app, ui, which, "safeMargins", tl!("Safe Margins"), view.safe_margins, true);
        safe_zone_rows(app, ui, which);
        view_row(app, ui, which, "showTransportControls", tl!("Show Transport Controls"), view.show_transport, true);
        Divider::horizontal().show(ui);
        if which == Which::Program {
            // production's row only set a flag; here it opens and closes the Video Scopes panel
            let scopes = crate::dock::PanelKind::LumetriScopes;
            let open = app.ui.dock.contains(&scopes);
            let (command, params) =
                if open { ("window.closePanel".to_string(), json!({"panel": scopes.id()})) } else { (crate::menus::panel_command_id(scopes), json!({})) };
            let item = SettingsItem { key: "videoScopes", label: tl!("Video Scopes"), checked: open, toggle: true };
            menu_command(app, ui, which, item, &command, params);
        }
        let looping = if which == Which::Source { app.source_playback.clock.looping } else { app.playback.looping };
        let label = if which == Which::Source { tl!("Loop marked range") } else { tl!("Loop") };
        let item = SettingsItem { key: "loop", label, checked: looping, toggle: true };
        menu_command(app, ui, which, item, "playback.loop", json!({"monitor": prefix}));
        if which == Which::Program {
            Divider::horizontal().show(ui);
            let multicam = app.session.state.multicam_view.clone();
            let follows = app.session.state.multicam_audio_follows_video;
            let recording = app.ui.multicam_record;
            for (key, label, on, command) in [
                ("multicam.audioFollowsVideo", tl!("Multi-Camera Audio Follows Video"), follows, "multicam.audioFollowsVideo"),
                ("multicam.recordToggle", tl!("Multi-Camera Record"), recording, "multicam.recordToggle"),
                ("multicam.selectionTopDown", tl!("Multi-Camera Selection Top Down"), multicam.top_down, "multicam.selectionTopDown"),
                ("multicam.showPreviewMonitor", tl!("Show Multi-Camera Preview Monitor"), multicam.show_preview, "multicam.showPreviewMonitor"),
                ("multicam.autoAdjustQuality", tl!("Auto-Adjust Multi-Camera Playback Quality"), multicam.auto_quality, "multicam.autoAdjustQuality"),
                ("multicam.transmitView", tl!("Transmit Multi-Camera View"), multicam.transmit, "multicam.transmitView"),
            ] {
                menu_command(app, ui, which, SettingsItem { key, label, checked: on, toggle: true }, command, json!({"enabled": !on}));
            }
            Menu::submenu_row(ui, tl!("Multi-Camera Layout"), |ui, _| {
                for (layout, label) in [("auto", tl!("Automatic")), ("2x2", "2 × 2"), ("3x3", "3 × 3"), ("4x4", "4 × 4")] {
                    let key = format!("multicam.gridLayout.{layout}");
                    let item = SettingsItem { key: &key, label, checked: multicam.layout_name() == layout, toggle: false };
                    menu_command(app, ui, which, item, "multicam.gridLayout", json!({"layout": layout}));
                }
            });
            let item = SettingsItem { key: "multicam.editCamerasDialog", label: tl!("Edit Cameras…"), checked: false, toggle: false };
            menu_command(app, ui, which, item, "multicam.editCamerasDialog", json!({}));
        }
    });
}

fn choices(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, source_drag: bool) {
    let prefix = monitor_view::prefix(which);
    let rt = &app.ui.monitors[which as usize].view;
    let zoom = rt.device_zoom() as f32;
    let current =
        if rt.is_fit() { ZoomPick::Fit } else { ZOOMS.iter().position(|(_, level)| (zoom - level).abs() < 0.0001).map_or(ZoomPick::Other, ZoomPick::Level) };
    let mut zooms = Vec::new();
    if current == ZoomPick::Other {
        zooms.push(Entry::new(ZoomPick::Other, format!("{:.0}%", zoom * 100.0)));
    }
    zooms.push(Entry::new(ZoomPick::Fit, tl!("Fit")).key("fit"));
    zooms.push(Entry::separator());
    zooms.extend(ZOOMS.iter().enumerate().map(|(i, (key, _))| Entry::new(ZoomPick::Level(i), format!("{key}%")).key(*key)));
    if let Some(pick) = Select::new(tl!("Select Zoom Level"), Bind::given(current), &zooms).automation_key(format!("{prefix}.zoom")).show(ui).value().copied() {
        match pick {
            ZoomPick::Fit => dispatch(app, ui.ctx(), which, "magnification.fit"),
            ZoomPick::Level(i) => dispatch(app, ui.ctx(), which, &format!("magnification.{}", ZOOMS[i].0)),
            ZoomPick::Other => {}
        }
    }
    if source_drag {
        super::source_drag::buttons(app, ui);
    }
    let view = monitor_view::view(app, which);
    let resolution = view.res;
    let use_gpu = monitor_view::uses_gpu_compositor(app, which, view);
    let entries: Vec<_> = PlaybackRes::ALL.into_iter().map(|r| Entry::new(r, monitor_view::resolution_choice_label(r, use_gpu).to_string())).collect();
    if let Some(pick) = Select::new(tl!("Select Playback Resolution"), Bind::given(resolution), &entries)
        .automation_key(format!("{prefix}.resolution"))
        .show(ui)
        .value()
        .copied()
        && let Some((key, _)) = monitor_view::RES_NAMES.iter().find(|(_, resolution)| *resolution == pick)
    {
        dispatch(app, ui.ctx(), which, &format!("playbackRes.{key}"));
    }
    settings(app, ui, which);
}

fn timecode(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, strip: &StripCtx) -> egui::Vec2 {
    let prefix = monitor_view::prefix(which);
    let minimum = if which == Which::Program { filmcraft_time::Tick::ZERO } else { strip.origin };
    let field = TimecodeField::new(tl!("Current Time"), Bind::given(strip.time), strip.format)
        .min(minimum)
        .look(FieldLook::Inline)
        .large()
        .automation_key(format!("{prefix}.timecode"))
        .show(ui);
    super::time_display::menu(app, ui, &field.response, &format!("{prefix}.timecode"));
    if let Some(time) = field.edit.events.landed() {
        // Source's clock keeps its own anchor and would put the old time back: it stops first, as Source's other
        // seeks do
        if which == Which::Source {
            app.stop_source();
        }
        let command = if which == Which::Program { "playhead.set" } else { "source.setPlayhead" };
        if let Err(error) = app.session.execute(command, json!({"time": time.0})) {
            app.ui.status = error.to_string();
        }
    }
    if let Some(error) = &field.error {
        app.ui.status = craft::ui::runtime::env::Env::of(ui).words::<craft::timeline::ui::TimecodeWords>().message(error);
    }
    field.response.rect.size()
}

/// The duration at the strip's end: in the current time's face and size (the large timecode's role), muted beside its
/// accent, as production wrote it.
fn duration(ui: &mut egui::Ui, strip: &StripCtx) {
    duration_text(strip).show(ui);
}

fn duration_text(strip: &StripCtx) -> Text {
    let end = marked_end(strip.mark_out, strip.rate).unwrap_or(strip.end);
    let start = strip.mark_in.unwrap_or(strip.origin);
    Text::new(craft::timeline::format_time(end - start, &strip.format)).role(TypeRole::BodyLarge).shade(Shade::Muted)
}

/// The playback status badge: its words, or in the compact form a mark that says the same without colour. Either way
/// the translated status is the tooltip.
fn playback_status(compact: bool, dropped: bool) -> craft::ui::display::Badge {
    use craft::theme::variant::Emphasis;
    use craft::ui::display::Badge;
    use craft::ui::style::Variant;

    let (label, mark, tone) = status_label(dropped);
    Badge::new(if compact { mark } else { label }).tooltip(label).variant(Variant::look(Emphasis::Soft, tone))
}

/// The translated status, its compact mark and its tone.
fn status_label(dropped: bool) -> (&'static str, &'static str, craft::theme::variant::Tone) {
    use craft::theme::variant::Tone;
    if dropped { (tl!("Dropping frames"), "!", Tone::Warn) } else { (tl!("Playing in time"), "●", Tone::Good) }
}

/// The width the status slot needs: that of the wider of the two statuses in the form shown, so the slot keeps its
/// size through Play, drops and Stop and a long translation is not cut.
fn status_width(ui: &egui::Ui, compact: bool) -> f32 {
    [false, true].into_iter().map(|dropped| playback_status(compact, dropped).measure_in(ui, craft::behavior::Proposal::Ideal).x).fold(0.0, f32::max)
}

/// Whether the words of the status fit the first line of the bar, beside the time field `field` wide and the
/// duration, in a bar `room` wide.
fn status_fits(ui: &egui::Ui, room: f32, field: f32, strip: &StripCtx) -> bool {
    let env = craft::ui::runtime::env::Env::of(ui);
    let tokens = env.tokens.tokens();
    let duration = duration_text(strip).measure_in(ui, craft::behavior::Proposal::Ideal).x;
    let needed = field + tokens.space.gap.item + status_width(ui, false) + tokens.space.gap.item + duration + 2.0 * tokens.space.pad.regular;
    room >= needed
}

/// The controls `Bar` of `which` over the time strip `strip`: the current time at the start, the duration at the end
/// and the view choices between them, on a centred line of their own when the three do not fit one line. The Program
/// bar also holds the playback status in a slot after the current time, in words where they fit beside the time and the
/// duration and as a mark otherwise. It stands close under the picture and over the strip, as production's controls
/// row did, so the picture keeps its height.
pub(crate) fn controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, strip: &StripCtx) {
    // Use the whole bar width, including during the bar's group measurement pass.
    let room = ui.available_width();
    let mut compact = false;
    let mut slot = None;
    Bar::new(tl!("Monitor controls"), BarKind::Options).under_picture().show_middle_drops(ui, |ui, group| match group {
        BarGroup::Start => {
            let field = timecode(app, ui, which, strip);
            if which == Which::Program {
                // Keep the row the same size through Play, drops and Stop. Reflowing the
                // bar on Stop costs a layout pass while the audio meters are settling.
                compact = !status_fits(ui, room, field.x, strip);
                slot = Some(craft::ui::layout::place_in_flow(ui, egui::vec2(status_width(ui, compact), field.y)));
            }
        }
        BarGroup::Middle => choices(app, ui, which, which == Which::Source),
        _ => duration(ui, strip),
    });
    if let Some(rect) = slot
        && app.program_playing()
    {
        let dropped = app.playback.meter.counts().1 > 0;
        let badge = playback_status(compact, dropped).show_at(ui, rect);
        if compact {
            // the mark is all it draws; the accessible name is the status
            ui.ctx().accesskit_node_builder(badge.id, |node| node.set_label(status_label(dropped).0.to_owned()));
        }
    }
}
