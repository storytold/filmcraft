//! The Timeline panel host.
//!
//! The panel itself is the framework's `Timeline`; this module maps the app's sequence, saved view
//! values and settings onto it each pass and applies the edits it reports, as engine commands.

use craft::behavior::columns::ColumnWidth;
use craft::timeline::FollowMode;
use craft::timeline::ui::LabelPalette;
use craft::timeline::ui::ruler::SplitMarks as UiSplitMarks;
use craft::timeline::ui::ruler::{RenderBarState, RenderSpan};
use craft::timeline::ui::stack;
use craft::timeline::ui::view::WheelScroll;
use craft::timeline::ui::{Timeline, TimelineTool};
use egui::{Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_project::{ItemId, Label, Sequence};
use filmcraft_time::TimeRange;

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
mod scrollbars;
mod sliders;
mod toolbar;
mod waveforms;

#[cfg(test)]
pub(crate) use menus::{CLIP_MENU, EDIT_POINT_TYPES};
pub(crate) use probe::{hit_json, locate};
pub use scrollbars::geometry::{max_pps, max_scroll, min_pps, scroll_to_reveal, timeline_extent, zoom_about};
pub(crate) use scrollbars::{capture_controls, reconcile_controls_capture};
pub use scrollbars::{
    controls_listening, flush_pending_zoombar_view_change, flush_pending_zoombar_view_change_before_document_replacement, route_forwarded_slider_shortcut,
    route_slider_shortcut, set_track_slider_hidden, set_zoombar_hidden, sync_slider_bindings, zoombar_cursor_watchdog,
};
pub(crate) use waveforms::request_peaks;

/// A pointer gesture on the Timeline that the slider code needs to know about.
#[derive(Clone, Debug)]
pub enum Drag {
    /// A clip move (`copy` when it duplicates).
    Move { copy: bool },
    /// The zoom bar's thumb or edge (`mode` 0 middle, 1 and 2 the edges) from where it was grabbed.
    ZoomBar { grab: f32, start: f64, start_pps: f64, mode: u8 },
}

/// The vertical space between the video and audio panes' divider and the Mix row (points).
pub const DIVIDER_H: f32 = 5.0;
/// The Mix row's height (points).
pub const MASTER_H: f32 = 34.0;

/// One shown track row of the last pass.
#[derive(Clone, Debug)]
pub struct LayoutRow {
    pub track: filmcraft_project::TrackId,
    pub kind: filmcraft_project::TrackKind,
    /// The track's place among the tracks of its kind.
    pub index: usize,
    pub rect: Rect,
}

/// Geometry of the Timeline body as the last pass laid it out, for the sliders and the control channel.
#[derive(Clone, Debug)]
pub struct Layout {
    pub content: Rect,
    pub ruler: Rect,
    /// The track rows the widget showed, each with its index among the tracks of its kind.
    pub rows: Vec<LayoutRow>,
    pub pps: f64,
    pub scroll: f64,
    pub split_y: f32,
    /// The audio pane: its top and its bottom.
    pub audio_top: f32,
    pub audio_bottom: f32,
    pub v_scroll: f32,
    pub a_scroll: f32,
}

/// Waveform peaks are kept per audio stream: (item, index into the media's `audio_streams`).
pub type PeakKey = (ItemId, usize);

/// Session state of the Timeline.
#[derive(Default)]
pub struct TlState {
    /// The cached waveform peaks.
    pub peaks: waveforms::PeakCache,
    /// The Duplicate Frame Markers.
    pub duplicates: clips::DuplicateCache,
    /// The thumbnail tiles the clip painter wants and the textures `clips::pump` uploaded for them.
    pub thumbs: clips::ThumbWants,
    /// The live gesture preview.
    pub preview: preview::Preview,
    /// The open Timeline menu.
    pub menus: menus::TimelineMenus,
    /// Last frame's rows, for the control channel's point queries.
    pub rows: Vec<craft::timeline::ui::TimelineRow>,
    /// Last frame's time axis.
    pub axis: Option<craft::timeline::ui::TimeAxis>,
    /// Last frame's edge zones, `None` before the first shown pass.
    pub zones: Option<craft::timeline::EdgeZones>,
    /// The sequence the cached rows, axis and zones lay out.
    pub laid_out: Option<ItemId>,
    /// The sequence and start a playback follow scrolled to, so it does not dirty the saved view.
    pub playback_auto_scroll: Option<(ItemId, f64)>,
    /// The sequence and playhead a playback stop left, for the next draw to reveal.
    pub playback_stop_reveal: Option<(ItemId, f64)>,
    /// Where the button of a running Slip or Slide went down, so its release can apply the pointer's last move.
    pub slip_press_x: Option<f32>,
    /// A track-height animation in flight: the video and audio heights it ends on, and their step.
    pub track_anim: Option<[f32; 4]>,
    pub drag: Option<Drag>,
    pub layout: Option<Layout>,
    pub zoom_anchor: Option<(f64, f32)>,
    pub zoombar_cursor_lock: Option<Pos2>,
    pub zoombar_cursor_viewport: Option<egui::ViewportId>,
    pub zoombar_track_control: bool,
    pub zoombar_unlock_catchup: bool,
    pub track_slider_dragging: bool,
    pub track_ring_w: [f32; 2],
    pub playhead_captured: bool,
    pub playhead_capture_vis: f64,
    pub playhead_capture_u: f64,
    pub zoombar_point_cursor: bool,
    pub zoombar_resize_cursor: bool,
    pub zoombar_hide_dialog_open: bool,
    pub track_hide_dialog_open: bool,
    pub track_slider_settings_pos: Option<Pos2>,
    pub zoombar_settings_pos: Option<Pos2>,
    pub zoombar_ring_w: f32,
}

impl TlState {
    /// Forget cached waveform peaks, duplicate markers and wanted thumbnails: they are keyed by item id, and ids repeat
    /// across projects (opening another project would otherwise show the old project's).
    pub fn reset_media_caches(&mut self) {
        self.peaks.clear();
        self.duplicates.clear();
        self.thumbs.clear();
    }

    /// Whether the cached rows, axis and zones lay out `sequence`: after a switch to another sequence
    /// they hold the old one's tracks and time mapping until the Timeline is shown again.
    pub fn lays_out(&self, sequence: Option<ItemId>) -> bool {
        sequence.is_some() && self.laid_out == sequence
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

/// The first clip into a sequence that was fitted while empty fits it again, unless the zoom was
/// changed in between; any other change of the zoom, or content, ends the wait.
fn refit_after_first_clip(v: &mut crate::state::TimelineView, empty: bool) {
    if let Some(fitted) = v.fit_empty
        && (!empty || v.time.points_per_second != fitted)
    {
        v.fit_requested |= v.time.points_per_second == fitted;
        v.fit_empty = None;
    }
}

/// The work area bar's tooltip: its start, end and duration in the sequence's time display, as production's said.
fn work_area_tip(seq: &Sequence) -> String {
    let Some(area) = seq.work_area else { return tl!("Work Area Bar").into() };
    let settings = &seq.settings;
    let fmt = |tick| filmcraft_time::format_time(tick, settings.frame_rate, settings.drop_frame, settings.display, 48000);
    [tlf!("Start: {tc}", tc = fmt(area.start)), tlf!("End: {tc}", tc = fmt(area.end())), tlf!("Duration: {tc}", tc = fmt(area.duration))].join("\n")
}

/// The render bar under the ruler: the engine's render state of each stretch of `seq` (or the one a control hold
/// set), green for a rendered preview, yellow for one that should play in real time and red for one that needs
/// rendering. A stretch that plays natively draws nothing.
fn render_bar(app: &FilmcraftApp, seq: ItemId) -> Vec<RenderSpan> {
    use filmcraft_engine::previews::BarState;
    let bar = app.holds.render_bar.clone().unwrap_or_else(|| app.session.previews.bar(&app.session.project, seq));
    bar.iter()
        .filter_map(|span| {
            let (state, tooltip) = match span.state {
                BarState::None => return None,
                BarState::Yellow => (RenderBarState::RealTime, tl!("Unrendered: should play back in real time")),
                BarState::Red => (RenderBarState::NeedsRender, tl!("Unrendered: render to play back in real time")),
                BarState::Green => (RenderBarState::Rendered, tl!("Rendered preview")),
            };
            (span.end > span.start).then(|| RenderSpan::new(TimeRange::new(span.start, span.end - span.start), state, tooltip))
        })
        .collect()
}

/// Hand the zoom bar's and wheel's targets to the widget, which eases the shown view toward them itself.
fn ease_view(app: &mut FilmcraftApp, _ctx: &egui::Context) {
    let v = &mut app.ui.timeline;
    if v.time == v.mirror_time() {
        (v.pps, v.scroll) = (v.target_pps, v.target_scroll);
    }
    v.before_show();
}

/// Draw the Timeline over `rect` and apply what the user did. With no (or a damaged) active
/// sequence it shows the empty state.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let ctx = ui.ctx().clone();
    clips::pump(app, &ctx);
    sliders::before(app, ui);
    let full = rect;
    let bands = sliders::bands(app, full);
    let rect = bands.widget;
    // The project snapshot is an `Arc` clone: the sequence stays readable while commands mutate the session.
    let project = app.session.project.clone();
    app.tl.preview.keep_for(app.session.state.active_sequence);
    let Some((seq_id, seq)) = app.session.state.active_sequence.and_then(|id| Some((id, project.sequence(id)?))) else {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| empty::show(app, ui));
        app.auto.publish(ui);
        return;
    };
    refit_after_first_clip(&mut app.ui.timeline, seq.duration().seconds() <= 0.0);
    sliders::limits(app, &ctx, seq);
    ease_view(app, &ctx);
    let scroll_before = app.ui.timeline.target_scroll;
    app.tl.playback_auto_scroll = None;
    let tip = app.tl.preview.tip();
    // The widget draws its own zoom bar and vertical bar along the bottom and right edges of what it is given. Give
    // it that room past the clip, so only the Timeline sliders show and take the pointer.
    let widget_rect = Rect::from_min_max(rect.min, rect.max + egui::vec2(sliders::WIDGET_BAR, sliders::WIDGET_BAR));
    let saved_clip = ui.clip_rect();
    ui.set_clip_rect(saved_clip.intersect(rect));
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
        let render_bar = render_bar(shared, seq_id);
        let nest_on = !shared.session.state.sequences_as_clips;
        // A sequence with no saved view is fitted when it is first shown.
        let fit = tv.fit_requested;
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
                    .render_bar(&render_bar)
                    .work_area_tooltip(work_area_tip(seq))
                    .gesture_bands(drops::move_bands(shared.tl.preview.new_tracks()))
                    .drops::<crate::drag::DragPayload>(drops::rule(shared))
                    .drops::<craft::ui::runtime::drag::OsFiles>(drops::files_rule(shared));
                match tip {
                    Some(tip) => timeline.drag_tip(tip),
                    None => timeline,
                }
                .show_at(ui, widget_rect)
            },
        );
        (output, model.finish())
    };
    let tv = &mut app.ui.timeline;
    ui.set_clip_rect(saved_clip);
    // a pan past a pane's home position clamps here, before the view is saved, so the next sync records no out-of-range value
    (tv.v_scroll, tv.a_scroll) = (v_scroll.max(0.0), a_scroll.max(0.0));
    tv.after_show(view);
    // following the playhead while it plays moves the view without the user: it is not an unsaved view change
    if app.playback.playing
        && app.ui.timeline.follow
        && app.session.prefs.timeline.auto_scroll != "noScroll"
        && app.ui.timeline.target_scroll != scroll_before
        && !ctx.input(|i| i.pointer.any_down())
    {
        app.tl.playback_auto_scroll = Some((seq_id, app.ui.timeline.target_scroll));
    }

    let response = output.response;
    if let Some(axis) = &output.axis {
        let _ = axis;
        app.last_timeline_width = output.rows.first().map_or(app.last_timeline_width, |row| rect.max.x - row.lane_left);
        app.last_timeline_center_x = output.rows.first().map_or(app.last_timeline_center_x, |row| (rect.max.x + row.lane_left) / 2.0);
    }
    sliders::after(app, ui, &bands, seq, &output.rows);
    if output.axis.is_some() {
        let tv = &mut app.ui.timeline;
        if tv.fit_requested {
            // An empty sequence fits its 1 s minimum: remember that zoom, so its first clip fits again.
            tv.fit_empty = (seq.duration().seconds() <= 0.0).then_some(tv.time.points_per_second);
        }
        app.ui.timeline.fit_requested = false;
        app.tl.rows = output.rows;
        app.tl.axis = output.axis;
        app.tl.zones = Some(output.zones);
        app.tl.laid_out = Some(seq_id);
    }
    if let Some(toolbar) = &output.toolbar {
        toolbar::after(app, ui.ctx(), toolbar);
        toolbar::settings(app, ui, &toolbar.settings);
    }
    if let Some(error) = &output.timecode_error {
        app.ui.status = craft::ui::runtime::env::Env::of(ui).words::<craft::timeline::ui::TimecodeWords>().message(error);
    }
    edits::apply(app, &ctx, output.edits);
    menus::show(app, ui, &response);
    app.auto.publish(ui);
}
