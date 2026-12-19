//! The Timeline's toolbar host slot: the Nest member before the framework's buttons, the
//! mapping of the framework buttons' responses to engine commands, and the display settings popover.

use craft::behavior::IconId;
use craft::theme::Variant;
use craft::timeline::ui::stack::TrackSizes;
use craft::timeline::ui::{ThumbnailMode, TimelineToolbar};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::Divider;
use craft::ui::layout_components::Stack;
use craft::ui::popover::Popover;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Env;
use egui::{Response, Ui};
use serde_json::json;

use crate::FilmcraftApp;

/// Shows the Nest toggle, the toolbar's lead member, lit while sequences edit in as nests. The response
/// goes back through the lead slot to [`after`], which runs the command.
pub(crate) fn nest(ui: &mut Ui, on: bool) -> Response {
    ToggleButton::new(tl!("Insert and overwrite sequences as nests or individual clips"), Bind::given(on))
        .icon(IconSpec::svg(IconId::new("nest")))
        .icon_only()
        .automation_key("timeline.toggle.nest")
        .show(ui)
        .edit
        .response
}

/// Maps what the framework's toolbar buttons reported to engine commands. The commands toggle, so no
/// `on` parameter is sent.
pub(crate) fn after(app: &mut FilmcraftApp, ctx: &egui::Context, toolbar: &TimelineToolbar) {
    // The lead slot's members come back in the order `toolbar_lead` returned them: Nest first.
    if toolbar.lead.first().is_some_and(Response::clicked) {
        run(app, "sequence.nestSequences", json!({}));
    }
    if toolbar.snap.value().is_some() {
        run(app, "sequence.snap", json!({}));
    }
    if toolbar.linked_selection.value().is_some() {
        run(app, "sequence.linkedSelection", json!({}));
    }
    // through the menu path, so a marker under the playhead opens instead of stacking
    if toolbar.add_marker.clicked()
        && let Err(e) = crate::menus::invoke(app, ctx, "markers.add", json!({"target": "program"}))
    {
        app.ui.status = e;
    }
}

/// Runs an engine command; a failure goes to the status line.
fn run(app: &mut FilmcraftApp, command: &str, params: serde_json::Value) {
    if let Err(e) = app.session.execute(command, params) {
        app.ui.status = e.to_string();
    }
}

/// The key suffix of a thumbnail mode's radio.
fn mode_key(mode: ThumbnailMode) -> &'static str {
    match mode {
        ThumbnailMode::Head => "head",
        ThumbnailMode::Continuous => "continuous",
        _ => "headAndTail",
    }
}

/// The Timeline display settings popover opened from `opener`: it stays open while options toggle
/// and closes on a click outside or on a track-height action.
pub(crate) fn settings(app: &mut FilmcraftApp, ui: &mut Ui, opener: &Response, pane: crate::dock::PanelKind) {
    let secondary = pane == crate::dock::PanelKind::Timeline2;
    let prefix = if secondary { "timeline2" } else { "timeline" };
    let sizes = TrackSizes::of(&Env::of(ui).tokens);
    // `opened_by` hangs the popover from the button but never opens it: the button's click toggles the open flag the
    // popover is bound to, and an outside press, Escape or a track-height action write it false.
    let open_id = egui::Id::unique(if secondary { "timeline2.settings.open" } else { "timeline.settings.open" });
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    if opener.clicked() {
        open = !open;
    }
    let _ = Popover::new(tl!("Timeline Display Settings"), Bind::bound(&mut open)).opened_by(opener).show(ui, |ui, body| {
        Stack::new().show(ui, |ui, _| {
            {
                let tv = if secondary { &mut app.ui.timeline2 } else { &mut app.ui.timeline };
                Checkbox::new(Bind::bound(&mut tv.show_thumbnails))
                    .label(tl!("Show Video Thumbnails"))
                    .automation_key(format!("{prefix}.settings.showThumbnails"))
                    .show(ui);
                let thumbnails_on = tv.show_thumbnails;
                Stack::new().indent(1).show(ui, |ui, _| {
                    RadioGroup::new(tl!("Video Thumbnails"), Bind::bound(&mut tv.thumbnail_mode)).enabled(thumbnails_on).show(ui, |ui, _| {
                        for (mode, label) in [
                            (ThumbnailMode::Head, tl!("Head")),
                            (ThumbnailMode::HeadAndTail, tl!("Head and Tail")),
                            (ThumbnailMode::Continuous, tl!("Continuous")),
                        ] {
                            Radio::new(mode).label(label).automation_key(format!("{prefix}.settings.thumbnails.{}", mode_key(mode))).show(ui);
                        }
                    });
                });
                Checkbox::new(Bind::bound(&mut tv.show_waveforms))
                    .label(tl!("Show Audio Waveform"))
                    .automation_key(format!("{prefix}.settings.showWaveforms"))
                    .show(ui);
                Checkbox::new(Bind::bound(&mut tv.show_video_names))
                    .label(tl!("Show Video Names"))
                    .automation_key(format!("{prefix}.settings.showVideoNames"))
                    .show(ui);
                Checkbox::new(Bind::bound(&mut tv.show_audio_names))
                    .label(tl!("Show Audio Names"))
                    .automation_key(format!("{prefix}.settings.showAudioNames"))
                    .show(ui);
            }
            Divider::horizontal().show(ui);
            let mut through = app.session.state.show_through_edits;
            let shown = Checkbox::new(Bind::bound(&mut through))
                .label(tl!("Show Through Edits"))
                .automation_key(format!("{prefix}.settings.showThroughEdits"))
                .show(ui);
            if shown.value().is_some() {
                run(app, "sequence.showThroughEdits", json!({"on": through}));
            }
            let mut duplicates = app.session.state.show_duplicate_frame_markers;
            let shown = Checkbox::new(Bind::bound(&mut duplicates))
                .label(tl!("Show Duplicate Frame Markers"))
                .automation_key(format!("{prefix}.settings.showDuplicateFrameMarkers"))
                .show(ui);
            if shown.value().is_some() {
                run(app, "sequence.showDuplicateFrameMarkers", json!({"on": duplicates}));
            }
            Divider::horizontal().show(ui);
            // The track-height actions read as plain menu rows, as production's.
            let expand = Button::new(tl!("Expand All Tracks")).variant(Variant::GHOST).automation_key(format!("{prefix}.settings.expandAll")).show(ui);
            if expand.clicks > 0 {
                let tv = if secondary { &mut app.ui.timeline2 } else { &mut app.ui.timeline };
                tv.video_track_h = sizes.video;
                tv.audio_track_h = sizes.video;
                body.request_close();
            }
            let minimize = Button::new(tl!("Minimize All Tracks")).variant(Variant::GHOST).automation_key(format!("{prefix}.settings.minimizeAll")).show(ui);
            if minimize.clicks > 0 {
                let tv = if secondary { &mut app.ui.timeline2 } else { &mut app.ui.timeline };
                tv.video_track_h = sizes.least;
                tv.audio_track_h = sizes.least;
                body.request_close();
            }
        });
    });
    ui.data_mut(|d| d.insert_temp(open_id, open));
}
