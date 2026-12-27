//! The time strip and the waveform under a monitor.

use craft::timeline::{
    FollowMode, TimeView,
    ui::view::TimeCommand,
    ui::{DragEvent, MarkerEdit, MarkerStrip, RangeGrab, RulerLook, RulerWithMarkers, TimelineRuler, TimelineView, WaveData, WaveformStrip},
};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, Gap, Props as _, Show as _, ShowContainer as _};
use craft::ui::layout_components::Stack;
use craft::ui::menu::Menu;
use filmcraft_engine::{
    clip_ops::source_view,
    source_monitor::{RangeEdge, adjust_range},
};
use filmcraft_time::{FrameRate, Tick};
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::{
    monitor::{self, Which},
    monitor_view, source_drag,
};

/// The factor one zoom-key step applies, as [`TimelineView`]'s own zoom keys use.
const KEY_ZOOM: f64 = 1.6;

/// Zoom `which`'s time ruler by a View zoom command about the monitor's playhead, as the Timeline's own
/// time view does. Returns whether the monitor has a time view to zoom.
pub(crate) fn zoom_time(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which, command: TimeCommand) -> bool {
    let (origin, end, playhead) = match which {
        Which::Program => {
            let Some(seq) = app.session.active_sequence() else { return false };
            (Tick::ZERO, seq.duration(), app.session.playhead())
        }
        Which::Source => {
            let Some(item) = app.session.state.source_item else { return false };
            let Some(view) = filmcraft_engine::clip_ops::source_view(&app.session, item) else { return false };
            (view.start, view.end, app.session.state.source_playhead)
        }
    };
    // Use the ruler's own width when it has been drawn, so the maximum zoom matches the strip's mapping.
    let stored_width = f64::from(monitor_view::view(app, which).strip_width);
    let width = if stored_width > 0.0 { stored_width } else { f64::from(ctx.content_rect().width().max(1.0)) };
    let view = monitor_view::view_mut(app, which);
    if command == TimeCommand::Fit {
        view.time_zoom = None;
        ctx.request_repaint();
        return true;
    }
    let span = (end - origin).seconds();
    if !(span > 0.0 && span.is_finite()) {
        return false;
    }
    let current = view
        .time_zoom
        .filter(|[a, b]| a.is_finite() && b.is_finite() && a < b)
        .map(|[a, b]| [a.clamp(0.0, 1.0), b.clamp(0.0, 1.0)])
        .filter(|[a, b]| a < b)
        .unwrap_or([0.0, 1.0]);
    let current_span = current[1] - current[0];
    let playhead = ((playhead - origin).seconds() / span).clamp(0.0, 1.0);
    let factor = if command == TimeCommand::ZoomIn { KEY_ZOOM } else { 1.0 / KEY_ZOOM };
    let min_span = (width / (span * TimeView::MAX_ZOOM)).clamp(1.0e-9, 1.0);
    let new_span = if command == TimeCommand::ZoomIn {
        // Stop at the strip's maximum zoom without widening a stored range that is already narrower.
        (current_span / factor).max(min_span.min(current_span))
    } else {
        (current_span / factor).min(1.0)
    };
    if new_span >= 1.0 {
        view.time_zoom = None;
    } else {
        let anchor = if playhead >= current[0] && playhead <= current[1] { (playhead - current[0]) / current_span } else { 0.5 };
        let start = (playhead - anchor * new_span).clamp(0.0, 1.0 - new_span);
        view.time_zoom = Some([start, start + new_span]);
    }
    ctx.request_repaint();
    true
}

/// Ticks in one sample at 48 kHz.
pub(crate) const TICKS_PER_SAMPLE_48K: f64 = filmcraft_time::TICKS_PER_SECOND as f64 / 48_000.0;

/// What the strip and the waveform of a monitor show: the strip's origin, end, rate, format and marks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StripCtx {
    /// The time at the strip's left end.
    pub origin: Tick,
    /// The time at the strip's right end.
    pub end: Tick,
    /// The monitor's current time.
    pub time: Tick,
    /// The frame rate the strip counts in.
    pub rate: FrameRate,
    /// How the strip shows times.
    pub format: craft::timeline::TimeFormat,
    /// The In mark.
    pub mark_in: Option<Tick>,
    /// The Out mark.
    pub mark_out: Option<Tick>,
}

/// The time strip of `which`.
pub(crate) fn strip(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, ctx: &StripCtx) {
    let item = if which == Which::Source { app.session.state.source_item } else { app.session.state.active_sequence };
    if monitor::runtime(app, which).range.is_some_and(|d| Some(d.item) != item.map(|i| i.0) || d.revision != app.session.revision) {
        monitor::runtime_mut(app, which).range = None;
    }
    let owner = super::marker_properties::Owner::current(app, which == Which::Source);
    let markers = owner.and_then(|o| o.details(app)).map(|(_, _, _, m)| m).unwrap_or_default();
    let shown: Vec<_> = markers
        .iter()
        .map(|m| craft::timeline::Marker {
            id: craft::timeline::MarkerId(m.id.0),
            start: m.start,
            duration: m.duration,
            name: m.name.clone(),
            comment: m.comment.clone(),
            color: super::labels::marker_color(m.color),
            custom: m.custom_color.map(|c| c.0),
        })
        .collect();
    let prefix = monitor_view::prefix(which);
    let width = ui.available_width().max(1.0);
    monitor_view::view_mut(app, which).strip_width = width;
    let (mut time_view, mut fitted) = time_view(app, ui, which, ctx, width);
    let mut playhead = ctx.time;
    let follow = match app.session.prefs.timeline.auto_scroll.as_str() {
        "noScroll" => FollowMode::None,
        "smoothScroll" => FollowMode::Center,
        _ => FollowMode::Page,
    };
    let playing = if which == Which::Source { app.source_playback.clock.playing } else { app.playback.playing };
    let draft = monitor::runtime(app, which).range;
    let source = if which == Which::Source { item.and_then(|item| source_view(&app.session, item)) } else { None };
    // A subclip's range is fixed: its band is drawn but its ends and body scrub like the rest of the bar.
    let fixed = source.as_ref().is_some_and(|view| view.subclip.is_some());
    // The Source StripCtx carries display fallbacks; only stored marks authorize moving its range body.
    let body_movable = which != Which::Source || source.as_ref().is_some_and(|view| view.mark_in.is_some() && view.mark_out.is_some());
    let marks = draft.map(|d| (Some(d.preview.start), Some(d.preview.end() - ctx.rate.frame_duration()))).unwrap_or_else(|| {
        if which == Which::Source {
            (Some(ctx.mark_in.unwrap_or(ctx.origin)), Some(ctx.mark_out.unwrap_or(ctx.end - ctx.rate.frame_duration())))
        } else {
            (ctx.mark_in, ctx.mark_out)
        }
    });
    let mut marker_output = None;
    let mut ruler_output = None;
    TimelineView::new(tl!("Time"), Bind::bound(&mut time_view), ctx.format, ctx.end)
        .strip()
        .bar()
        .fitted(Bind::bound(&mut fitted))
        .fit_origin(ctx.origin)
        .follow(follow, playing, ctx.time)
        .bar_keys(format!("{prefix}.zoomBar"), format!("{prefix}.zoomBar.track"))
        .show(ui, |ui, _| {
            Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                let strip = MarkerStrip::new(tl!("Markers"), &shown).automation_key(prefix);
                let ruler = TimelineRuler::new(tl!("Time ruler"), Bind::bound(&mut playhead))
                    .look(RulerLook::Monitor)
                    .in_out(marks)
                    .in_out_fixed(fixed)
                    .in_out_body_movable(body_movable)
                    .automation_key(format!("{prefix}.scrubBar"))
                    .playhead_key(format!("{prefix}.playhead"))
                    .range_keys(format!("{prefix}.range.in"), format!("{prefix}.range.out"))
                    .range_body_key(format!("{prefix}.range.body"));
                // Production's flags stood on the scrub bar's top (`MarkerPlacement::InRuler`, set at the root).
                let (strip, ruler) = RulerWithMarkers::new(strip, ruler).show(ui);
                marker_output = Some(strip);
                ruler_output = Some(ruler);
                // room under the ticks, so the zoom bar stands clear of them
                Stack::new().fill_width().show(ui, |_, _| {});
            });
        });
    save_view(app, which, ctx, width, time_view, fitted);
    if let Some(output) = ruler_output {
        // The ruler emits press proposals in its update; each pass sees only its own events.
        if !output.playhead.events.is_empty() {
            seek(app, which, ctx.rate.snap(playhead));
        }
        if let Some(event) = output.in_out {
            range_event(app, which, ctx, item, event);
        }
    }
    if let (Some(output), Some(owner)) = (marker_output, owner) {
        for edit in output.edits {
            match edit {
                MarkerEdit::Open(id) => {
                    if let Some(marker) = markers.iter().find(|m| m.id.0 == id.0) {
                        super::marker_properties::open_owned(app, ui.ctx(), marker, owner);
                    }
                }
                // a press on either flag of a marker seeks to its start, as a press on the ruler seeks
                MarkerEdit::Pressed(id) => {
                    if let Some(start) = markers.iter().find(|m| m.id.0 == id.0).map(|m| m.start) {
                        seek(app, which, ctx.rate.snap(start.max(Tick::ZERO)));
                    }
                }
                _ => {}
            }
        }
        if let Some(id) = output.context {
            let anchor = match craft::ui::runtime::pointer::hover_point_in(ui.ctx(), output.response.rect) {
                Some(point) => Anchor::Point(point),
                None => Anchor::Rect(output.response.rect),
            };
            monitor::runtime_mut(app, which).marker_menu = Some((id.0, anchor));
        }
        if let Some((id, anchor)) = monitor::runtime(app, which).marker_menu.clone() {
            let mut open = false;
            if let Some(marker) = markers.iter().find(|m| m.id.0 == id) {
                let nodes = super::marker_menu::owned_nodes(app, marker, owner, "monitor.markerMenu");
                open = true;
                let shown = Menu::context(tl!("Marker menu"), &output.response)
                    .anchor(anchor)
                    .open(Bind::bound(&mut open))
                    .show(ui, |ui, _| craft::menu::context::rows(ui, &nodes));
                if shown.output.closed.is_some() {
                    open = false;
                }
            }
            if !open {
                monitor::runtime_mut(app, which).marker_menu = None;
            }
        }
    } else {
        monitor::runtime_mut(app, which).marker_menu = None;
    }
}

/// Stops `which`'s transport and moves its playhead to `time`.
fn seek(app: &mut FilmcraftApp, which: Which, time: Tick) {
    if which == Which::Source {
        app.stop_source();
    } else {
        app.stop_for_scrub();
    }
    let command = if which == Which::Source { "source.setPlayhead" } else { "playhead.set" };
    if let Err(e) = app.session.execute(command, json!({"time": time.0})) {
        app.ui.status = e.to_string();
    }
}

/// The waveform of `which`.
pub(crate) fn waveform(app: &mut FilmcraftApp, ui: &mut egui::Ui, which: Which, ctx: &StripCtx) {
    let item = if which == Which::Source { app.session.state.source_item } else { app.session.state.active_sequence };
    let peaks = item.and_then(|item| super::timeline::request_peaks(app, ui.ctx(), item, 0));
    let data = match peaks.as_deref().filter(|_| which != Which::Source || !app.holds.source_waveform_pending) {
        None => {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            WaveData::Pending
        }
        Some(pairs) if pairs.is_empty() => WaveData::Silent,
        // The peaks are of the whole media from its start: a restricted subclip's strip starts at the subclip's start,
        // in the media's time, so its buckets still start at zero.
        Some(pairs) => WaveData::buckets(pairs, 256.0 * TICKS_PER_SAMPLE_48K / filmcraft_time::TICKS_PER_SECOND as f64, Tick::ZERO),
    };
    let (mut view, _) = time_view(app, ui, which, ctx, ui.available_width().max(1.0));
    let mut playhead = ctx.time;
    // the waveform lifts the marked audio alone, as the Drag Audio Only button does
    let source = if which == Which::Source { source_drag::payload(app, false, true) } else { None };
    let drag = source.map(|source| {
        let drag = crate::drag::DragPayload::Source(source);
        let preview = drag.preview(app);
        (drag, preview)
    });
    // The strip's origin, so the room its fit leaves before the origin stays and the wave lines up under the strip.
    let output = TimelineView::new(tl!("Time"), Bind::bound(&mut view), ctx.format, ctx.end).plain().fit_origin(ctx.origin).show(ui, |ui, _| {
        let mut wave = WaveformStrip::new(tl!("Waveform"), data)
            // like the ruler, the strip takes the Out mark and adds its frame itself
            .in_out((ctx.mark_in, ctx.mark_out))
            .playhead(Bind::bound(&mut playhead))
            .automation_key(format!("{}.waveform", monitor_view::prefix(which)));
        if let Some((payload, preview)) = &drag {
            wave = wave.drag_source(payload.clone(), preview.clone());
        }
        wave.show(ui)
    });
    if let Some(output) = output.inner {
        if output.response.drag_started() && which == Which::Source {
            app.stop_source();
        }
        if !output.playhead.events.is_empty() {
            seek(app, which, ctx.rate.snap(playhead));
        }
    }
}

fn time_view(app: &FilmcraftApp, ui: &egui::Ui, which: Which, ctx: &StripCtx, width: f32) -> (TimeView, bool) {
    let zoom = monitor_view::view(app, which).time_zoom;
    if zoom.is_none() {
        // The strip's own fit (`TimelineView::fit_origin`), so the view it is handed is the one it keeps: an empty
        // sequence's zero span would otherwise ask for a zoom the strip corrects, and writes back, every pass.
        let tokens = &craft::ui::runtime::env::Env::of(ui).tokens;
        return (TimelineView::origin_fit(tokens, ctx.origin, ctx.end, width), true);
    }
    let [a, b] = zoom.filter(|[a, b]| a.is_finite() && b.is_finite() && a < b).map(|[a, b]| [a.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]).unwrap_or([0.0, 1.0]);
    let span = (ctx.end - ctx.origin).seconds().max(0.000_001);
    let start = ctx.origin + Tick::from_seconds_f64(a * span);
    (TimeView::new(start, f64::from(width) / ((b - a).max(0.000_001) * span)), false)
}

fn save_view(app: &mut FilmcraftApp, which: Which, ctx: &StripCtx, width: f32, view: TimeView, fitted: bool) {
    let span = (ctx.end - ctx.origin).seconds();
    if fitted || span <= 0.0 || !view.points_per_second.is_finite() || view.points_per_second <= 0.0 {
        monitor_view::view_mut(app, which).time_zoom = None;
    } else {
        // The strip's bar scrolls into the room past the end; the saved range stays inside the sequence, so a scroll past
        // the end holds the view's width and stops with its right end on the end (clamping only `b` would shrink it).
        let visible = (f64::from(width) / view.points_per_second / span).clamp(0.0, 1.0);
        let a = ((view.start - ctx.origin).seconds() / span).clamp(0.0, 1.0 - visible);
        let b = a + visible;
        monitor_view::view_mut(app, which).time_zoom = Some([a, b]);
    }
}

fn range_event(
    app: &mut FilmcraftApp,
    which: Which,
    ctx: &StripCtx,
    item: Option<filmcraft_project::ItemId>,
    event: DragEvent<craft::timeline::ui::InOutDrag>,
) {
    let Some(item) = item else {
        monitor::runtime_mut(app, which).range = None;
        return;
    };
    let Some(view) = source_view(&app.session, item) else {
        monitor::runtime_mut(app, which).range = None;
        return;
    };
    let bounds = filmcraft_time::TimeRange::from_bounds(view.start, view.end);
    let original = view.selected_range();
    let enabled = view.subclip.is_none() && view.start.0 >= 0 && view.end > view.start;
    let commit = matches!(&event, DragEvent::Commit(_));
    if let DragEvent::Begin(value) = &event {
        if !enabled {
            return;
        }
        if which == Which::Source {
            app.stop_source();
        } else {
            app.stop();
        }
        app.ui.focused = if which == Which::Source { crate::dock::PanelKind::Source } else { crate::dock::PanelKind::Program };
        monitor::runtime_mut(app, which).range =
            Some(crate::state::RangeDraft { item: item.0, grab: value.grab, original, preview: original, revision: app.session.revision });
    }
    match event {
        DragEvent::Begin(value) | DragEvent::Update(value) | DragEvent::Commit(value) => {
            let Some(mut draft) = monitor::runtime(app, which).range else { return };
            let (edge, delta) = match draft.grab {
                RangeGrab::Start => (RangeEdge::In, value.range.start - draft.original.start),
                RangeGrab::End => (RangeEdge::Out, value.range.end() - draft.original.end()),
                RangeGrab::Move => (RangeEdge::Move, value.range.start - draft.original.start),
                _ => {
                    monitor::runtime_mut(app, which).range = None;
                    return;
                }
            };
            match adjust_range(bounds, draft.original, ctx.rate, edge, delta) {
                Ok(preview) => draft.preview = preview,
                Err(error) => {
                    app.ui.status = error.to_string();
                    monitor::runtime_mut(app, which).range = None;
                    return;
                }
            }
            if commit {
                monitor::runtime_mut(app, which).range = None;
                // The ruler starts a drag only after slop; unchanged releases make no edit.
                if draft.preview != draft.original {
                    let mut params = json!({"item":item.0});
                    if edge != RangeEdge::Out {
                        params["in"] = json!(draft.preview.start.0);
                    }
                    if edge != RangeEdge::In {
                        params["out"] = json!(draft.preview.end().0.saturating_sub(ctx.rate.frame_duration().0).max(view.start.0));
                    }
                    if let Err(error) = app.session.execute("project.setMarks", params) {
                        app.ui.status = error.to_string();
                    }
                }
            } else {
                monitor::runtime_mut(app, which).range = Some(draft);
            }
        }
        DragEvent::Cancel => monitor::runtime_mut(app, which).range = None,
        _ => {}
    }
}
