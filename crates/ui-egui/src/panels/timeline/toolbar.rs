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
use craft::ui::layout_components::{Row, Stack};
use craft::ui::popover::Popover;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Env;
use craft::ui::value_drag::Slider;
use egui::{Response, Ui};
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::keyboard::{HEIGHT_STEP, MAX_TRACK_H, MIN_TRACK_H};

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
pub(crate) fn settings(app: &mut FilmcraftApp, ui: &mut Ui, opener: &Response) {
    let sizes = TrackSizes::of(&Env::of(ui).tokens);
    // `opened_by` hangs the popover from the button but never opens it: the button's click toggles the open flag the
    // popover is bound to, and an outside press, Escape or a track-height action write it false.
    let open_id = egui::Id::unique("timeline.settings.open");
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    if opener.clicked() {
        open = !open;
    }
    let _ = Popover::new(tl!("Timeline Display Settings"), Bind::bound(&mut open)).opened_by(opener).show(ui, |ui, body| {
        Stack::new().show(ui, |ui, _| {
            Checkbox::new(Bind::bound(&mut app.ui.timeline.show_thumbnails))
                .label(tl!("Show Video Thumbnails"))
                .automation_key("timeline.settings.showThumbnails")
                .show(ui);
            let thumbnails_on = app.ui.timeline.show_thumbnails;
            Stack::new().indent(1).show(ui, |ui, _| {
                RadioGroup::new(tl!("Video Thumbnails"), Bind::bound(&mut app.ui.timeline.thumbnail_mode)).enabled(thumbnails_on).show(ui, |ui, _| {
                    for (mode, label) in
                        [(ThumbnailMode::Head, tl!("Head")), (ThumbnailMode::HeadAndTail, tl!("Head and Tail")), (ThumbnailMode::Continuous, tl!("Continuous"))]
                    {
                        Radio::new(mode).label(label).automation_key(format!("timeline.settings.thumbnails.{}", mode_key(mode))).show(ui);
                    }
                });
            });
            Checkbox::new(Bind::bound(&mut app.ui.timeline.show_waveforms))
                .label(tl!("Show Audio Waveform"))
                .automation_key("timeline.settings.showWaveforms")
                .show(ui);
            Checkbox::new(Bind::bound(&mut app.ui.timeline.show_video_names))
                .label(tl!("Show Video Names"))
                .automation_key("timeline.settings.showVideoNames")
                .show(ui);
            Checkbox::new(Bind::bound(&mut app.ui.timeline.show_audio_names))
                .label(tl!("Show Audio Names"))
                .automation_key("timeline.settings.showAudioNames")
                .show(ui);
            Divider::horizontal().show(ui);
            let mut through = app.session.state.show_through_edits;
            let shown = Checkbox::new(Bind::bound(&mut through)).label(tl!("Show Through Edits")).automation_key("timeline.settings.showThroughEdits").show(ui);
            if shown.value().is_some() {
                run(app, "sequence.showThroughEdits", json!({"on": through}));
            }
            let mut duplicates = app.session.state.show_duplicate_frame_markers;
            let shown = Checkbox::new(Bind::bound(&mut duplicates))
                .label(tl!("Show Duplicate Frame Markers"))
                .automation_key("timeline.settings.showDuplicateFrameMarkers")
                .show(ui);
            if shown.value().is_some() {
                run(app, "sequence.showDuplicateFrameMarkers", json!({"on": duplicates}));
            }
            Divider::horizontal().show(ui);
            // The track-height actions read as plain menu rows, as production's.
            let expand = Button::new(tl!("Expand All Tracks")).variant(Variant::GHOST).automation_key("timeline.settings.expandAll").show(ui);
            if expand.clicks > 0 {
                app.ui.timeline.video_track_h = sizes.video;
                app.ui.timeline.audio_track_h = sizes.video;
                body.request_close();
            }
            let minimize = Button::new(tl!("Minimize All Tracks")).variant(Variant::GHOST).automation_key("timeline.settings.minimizeAll").show(ui);
            if minimize.clicks > 0 {
                app.ui.timeline.video_track_h = sizes.least;
                app.ui.timeline.audio_track_h = sizes.least;
                body.request_close();
            }
            Divider::horizontal().show(ui);
            // Smooth All-Tracks height controls over the full supported range (`MIN_TRACK_H..=MAX_TRACK_H`).
            let avg = ((app.ui.timeline.video_track_h + app.ui.timeline.audio_track_h) * 0.5).clamp(MIN_TRACK_H, MAX_TRACK_H);
            let height_out = Slider::new(Bind::given(f64::from(avg)), f64::from(MIN_TRACK_H)..=f64::from(MAX_TRACK_H))
                .label(tl!("All Tracks Height"))
                .automation_key("timeline.trackHeight.slider")
                .show(ui);
            if let Some(h) = height_out.value() {
                let h = (*h as f32).clamp(MIN_TRACK_H, MAX_TRACK_H);
                app.ui.timeline.video_track_h = h;
                app.ui.timeline.audio_track_h = h;
            }
            Row::new().show(ui, |ui, _| {
                if Button::new("−").tooltip(tl!("Shrink all tracks")).variant(Variant::GHOST).automation_key("timeline.trackHeight.minus").show(ui).clicks > 0
                {
                    app.ui.timeline.video_track_h = (app.ui.timeline.video_track_h - HEIGHT_STEP).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    app.ui.timeline.audio_track_h = (app.ui.timeline.audio_track_h - HEIGHT_STEP).clamp(MIN_TRACK_H, MAX_TRACK_H);
                }
                if Button::new("+").tooltip(tl!("Grow all tracks")).variant(Variant::GHOST).automation_key("timeline.trackHeight.plus").show(ui).clicks > 0 {
                    app.ui.timeline.video_track_h = (app.ui.timeline.video_track_h + HEIGHT_STEP).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    app.ui.timeline.audio_track_h = (app.ui.timeline.audio_track_h + HEIGHT_STEP).clamp(MIN_TRACK_H, MAX_TRACK_H);
                }
                if Button::new(tl!("Equalize"))
                    .tooltip(tl!("Equalize all track heights"))
                    .variant(Variant::GHOST)
                    .automation_key("timeline.trackHeight.equalize")
                    .show(ui)
                    .clicks
                    > 0
                {
                    let h = ((app.ui.timeline.video_track_h + app.ui.timeline.audio_track_h) * 0.5).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    app.ui.timeline.video_track_h = h;
                    app.ui.timeline.audio_track_h = h;
                }
            });
        });
    });
    ui.data_mut(|d| d.insert_temp(open_id, open));
}
