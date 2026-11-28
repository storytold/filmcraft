//! The Timeline panel host.
//!
//! The panel itself is the framework's `Timeline`; this module maps the app's sequence, saved view
//! values and settings onto it each pass and applies the edits it reports, as engine commands.

use std::sync::{Arc, Mutex};

use craft::behavior::columns::ColumnWidth;
use craft::timeline::FollowMode;
use craft::timeline::ui::LabelPalette;
use craft::timeline::ui::ruler::SplitMarks as UiSplitMarks;
use craft::timeline::ui::stack;
use craft::timeline::ui::view::WheelScroll;
use craft::timeline::ui::{Timeline, TimelineTool};
use egui::Rect;
use filmcraft_project::{ItemId, Label};

use crate::FilmcraftApp;
use crate::panels::labels;
use crate::state::Tool;

mod clips;
mod drops;
mod edits;
mod empty;
pub(super) mod lines;
mod menus;
pub(super) mod model;
mod preview;
mod probe;
mod toolbar;
mod waveforms;

use clips::{DuplicateMarkers, DuplicatesKey};

#[cfg(test)]
pub(crate) use menus::{CLIP_MENU, EDIT_POINT_TYPES};
pub(crate) use probe::{hit_json, locate};
pub(crate) use waveforms::request_peaks;

/// Waveform peaks are kept per audio stream: (item, index into the media's `audio_streams`).
pub type PeakKey = (ItemId, usize);

/// Session state of the Timeline.
#[derive(Default)]
pub struct TlState {
    /// The cached waveform peaks.
    pub peaks: waveforms::PeakCache,
    /// The old peak map; the writer removes it with its readers (tl.A1: `peaks` is now the `PeakCache`).
    // owed by dialogs-w5: TlState::peak_maps (panels/menu_dialogs.rs); remove when its readers migrate
    pub peak_maps: Arc<Mutex<std::collections::HashMap<PeakKey, Arc<Vec<(f32, f32)>>>>>,
    /// The Duplicate Frame Markers.
    pub duplicates: clips::DuplicateCache,
    /// The thumbnail tiles the clip painter wants and the textures `clips::pump` uploaded for them (tl.A1, tl.A5).
    pub thumbs: clips::ThumbWants,
    /// The markers being worked out on a background thread, and where the thread leaves them.
    duplicates_pending: Option<DuplicatesKey>,
    duplicates_done: Arc<Mutex<Option<(DuplicatesKey, DuplicateMarkers)>>>,
    /// The live gesture preview (tl.A1, tl.A3).
    pub preview: preview::Preview,
    /// The open Timeline menu.
    pub menus: menus::TimelineMenus,
    /// Last frame's rows, for the control channel's point queries.
    pub rows: Vec<craft::timeline::ui::TimelineRow>,
    /// Last frame's time axis.
    pub axis: Option<craft::timeline::ui::TimeAxis>,
    /// Last frame's edge zones, `None` before the first shown pass.
    pub zones: Option<craft::timeline::EdgeZones>,
}

impl TlState {
    /// Forget cached waveform peaks, duplicate markers and wanted thumbnails: they are keyed by item id, and ids repeat
    /// across projects (opening another project would otherwise show the old project's).
    pub fn reset_media_caches(&mut self) {
        self.peaks.clear();
        self.duplicates.clear();
        self.thumbs.clear();
    }
}

/// The framework tool for the app's tool; the monitor-only tools press as the Selection tool.
pub(super) fn timeline_tool(tool: Tool) -> TimelineTool {
    match tool {
        Tool::TrackSelectForward => TimelineTool::TrackSelectForward,
        Tool::TrackSelectBackward => TimelineTool::TrackSelectBackward,
        Tool::Ripple => TimelineTool::Ripple,
        Tool::Rolling => TimelineTool::Rolling,
        Tool::RateStretch => TimelineTool::RateStretch,
        Tool::Remix => TimelineTool::Remix,
        Tool::Razor => TimelineTool::Razor,
        Tool::Slip => TimelineTool::Slip,
        Tool::Slide => TimelineTool::Slide,
        Tool::Pen => TimelineTool::Pen,
        Tool::Hand => TimelineTool::Hand,
        Tool::Zoom => TimelineTool::Zoom,
        _ => TimelineTool::Selection,
    }
}

/// The user's label colours in `Label::ALL` order, which tracks and clips tint with.
fn label_palette(app: &FilmcraftApp) -> LabelPalette {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let prefs = &app.session.prefs.labels;
    LabelPalette::new(std::array::from_fn(|i| {
        let c = labels::rgba(prefs, Label::ALL[i], None);
        egui::Color32::from_rgb(byte(c.r), byte(c.g), byte(c.b))
    }))
}

/// Draw the Timeline over `rect` and apply what the user did. With no (or a damaged) active
/// sequence it shows the empty state.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let ctx = ui.ctx().clone();
    clips::pump(app, &ctx);
    // The project snapshot is an `Arc` clone: the sequence stays readable while commands mutate the session.
    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| empty::show(app, ui));
        return;
    };
    let tip = app.tl.preview.tip();
    let palette = label_palette(app);
    let storage = model::Storage::new(app, seq);
    let (output, (view, v_scroll, a_scroll)) = {
        let shared: &FilmcraftApp = app;
        let mut model = model::SequenceModel::new(shared, seq, &storage);
        let tv = &shared.ui.timeline;
        let prefs = &shared.session.prefs;
        let follow = match prefs.timeline.auto_scroll.as_str() {
            _ if !tv.follow => FollowMode::None,
            "noScroll" => FollowMode::None,
            "smoothScroll" => FollowMode::Center,
            _ => FollowMode::Page,
        };
        let wheel = if prefs.timeline.mouse_scrolling == "horizontal" { WheelScroll::Time } else { WheelScroll::Tracks };
        let mut split = UiSplitMarks::default();
        (split.video_in, split.video_out) = (seq.split.video_in, seq.split.video_out);
        (split.audio_in, split.audio_out) = (seq.split.audio_in, seq.split.audio_out);
        let nest_on = !shared.session.state.sequences_as_clips;
        // A sequence with no saved view is fitted when it is first shown.
        let fit = tv.fit_requested;
        // PLAN: assumed `craft::ui::runtime::env::with_env` is the public path of the framework's env scope
        let output = craft::ui::runtime::env::with_env(
            ui,
            |scope| {
                scope.values.set(palette);
            },
            |ui| {
                let timeline = Timeline::new(tl!("Timeline"), &mut model)
                    .automation_key("timeline")
                    .fit(fit)
                    // The ids scripts read a track's lock, output and mute switches by (timeline.track.V1.locked).
                    .switch_parts([(stack::LOCK, "locked"), (stack::OUTPUT, "enabled"), (stack::MUTE, "muted")])
                    .tool(timeline_tool(shared.ui.tool))
                    .snap(shared.session.state.snapping)
                    .linked_selection(shared.session.state.linked_selection)
                    .no_modifier_trims(prefs.trim.selection_tool_roll_ripple)
                    .follow(follow, shared.playback.playing)
                    .header_width(ColumnWidth::Fixed(tv.header_w))
                    .divider(tv.split)
                    .content(move |cx, face, visible, info| clips::paint(shared, cx, face, visible, info))
                    .wheel_scroll(wheel)
                    .toolbar_lead(move |ui: &mut egui::Ui| vec![toolbar::nest(ui, nest_on)])
                    .split_marks(split)
                    .work_area_tooltip(tl!("Work Area Bar"))
                    .gesture_bands(drops::move_bands(shared.tl.preview.new_tracks()))
                    .drops::<crate::drag::DragPayload>(drops::rule(shared))
                    .drops::<craft::ui::runtime::drag::OsFiles>(drops::files_rule(shared));
                match tip {
                    Some(tip) => timeline.drag_tip(tip),
                    None => timeline,
                }
                .show_at(ui, rect)
            },
        );
        (output, model.finish())
    };
    let tv = &mut app.ui.timeline;
    (tv.time, tv.v_scroll, tv.a_scroll) = (view, v_scroll, a_scroll);

    let response = output.response;
    if output.axis.is_some() {
        app.ui.timeline.fit_requested = false;
        app.tl.rows = output.rows;
        app.tl.axis = output.axis;
        app.tl.zones = Some(output.zones);
    }
    if let Some(toolbar) = &output.toolbar {
        toolbar::after(app, toolbar);
        toolbar::settings(app, ui, &toolbar.settings);
    }
    if let Some(error) = &output.timecode_error {
        if std::thread::current().name().is_some_and(|n| n.starts_with("timecode_ui::typing_in_the_timeline")) {
            eprintln!("DIAG typing_in_the_timeline_timecode_goes_to_that_time: timecode error {error:?}");
        }
        app.ui.status = craft::ui::runtime::env::Env::of(ui).words::<craft::timeline::ui::TimecodeWords>().message(error);
    }
    if let Some(test) = std::thread::current()
        .name()
        .and_then(|n| n.rsplit("::").next())
        .filter(|n| matches!(*n, "dragging_a_selection_to_the_timeline_places_every_item" | "a_bin_in_the_selection_does_not_stop_the_items_being_placed"))
    {
        let released = ctx.input(|i| i.pointer.any_released());
        if released || !output.edits.is_empty() {
            let kinds: Vec<String> = output.edits.iter().map(|e| format!("{e:?}").chars().take(70).collect()).collect();
            let pointer = ctx.input(|i| i.pointer.latest_pos());
            eprintln!("DIAG {test}: released {released} at {pointer:?}; tracks rect {:?}; edits {kinds:?}", response.rect);
        }
    }
    edits::apply(app, &ctx, output.edits);
    menus::show(app, ui, &response);
}

/// What the wheel and the trackpad did this frame.
// owed by monitors-w11: timeline::wheel_input (panels/monitor_view.rs); remove when its readers migrate
pub(crate) struct WheelInput {
    /// Scroll in points (wheel lines and pages converted), positive = content moves right / down.
    pub(crate) delta: egui::Vec2,
    /// Pinch factor (1 = none).
    pub(crate) pinch: f32,
    command: bool,
    alt: bool,
    shift: bool,
}

/// The wheel events of this frame, read from the events themselves: egui turns Cmd + wheel into a
/// zoom and Shift + wheel into a sideways scroll before anyone asks, and the Timeline has its own
/// meaning for both. The modifiers are those of the events (a script's wheel carries its own).
// owed by monitors-w11: timeline::wheel_input (panels/monitor_view.rs); remove when its readers migrate
pub(crate) fn wheel_input(ctx: &egui::Context) -> WheelInput {
    // Off macOS the runtime folds a smooth Ctrl+wheel into a zoom event; those zooms are read as the
    // Ctrl+wheel they were (framework fallback, `framework::folded_ctrl_wheels`).
    let zoomed = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Zoom(_))).then(|| i.events.clone()));
    let folded = zoomed.map(|events| crate::framework::folded_ctrl_wheels(ctx, &events)).unwrap_or_default();
    ctx.input(|i| {
        let mut w = WheelInput { delta: egui::Vec2::ZERO, pinch: 1.0, command: false, alt: false, shift: false };
        for e in i.events.iter().chain(&folded) {
            match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } => {
                    let points = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => 400.0,
                    };
                    if delta.x.is_finite() && delta.y.is_finite() {
                        w.delta += *delta * points;
                    }
                    w.command |= modifiers.command || modifiers.mac_cmd || modifiers.ctrl;
                    w.alt |= modifiers.alt;
                    w.shift |= modifiers.shift;
                }
                egui::Event::Zoom(_) if !folded.is_empty() => {}
                egui::Event::Zoom(z) if z.is_finite() && *z > 0.0 => w.pinch *= *z,
                _ => {}
            }
        }
        w
    })
}
