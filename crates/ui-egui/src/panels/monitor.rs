//! Source and Program monitors.
//!
//! Frames come from the background [`FrameServer`](crate::frames::FrameServer) at the *smaller* of
//! the playback resolution and the on-screen resolution (so a small monitor never pays for 4K).
//! While playing we prefetch the next frames in priority order; while scrubbing the exact frame is
//! requested first and the nearest cached frame is shown until it arrives (no black flashes), or
//! failing that the frame asked for a refresh earlier, so the picture follows a scrub or a value
//! that is dragged instead of waiting for the mouse to rest.

use craft::theme::TypeRole;
use craft_ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft_ui::display::{Shade, Text};
use craft_ui::layout_components::Stack;
use egui::{Rect, pos2, vec2};
use filmcraft_project::ItemKind;
use filmcraft_time::{Tick, TimeDisplay, format_time};
use serde_json::json;

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};
use crate::panels::monitor_view;
use crate::state::DisplayMode;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Which {
    Source,
    Program,
}

/// A monitor's transient runtime state in `UiState::monitors`: Source is slot 0, Program slot 1.
pub(crate) fn runtime(app: &FilmcraftApp, which: Which) -> &crate::state::MonitorRuntime {
    &app.ui.monitors[match which {
        Which::Source => 0,
        Which::Program => 1,
    }]
}

/// [`runtime`], mutable.
pub(crate) fn runtime_mut(app: &mut FilmcraftApp, which: Which) -> &mut crate::state::MonitorRuntime {
    &mut app.ui.monitors[match which {
        Which::Source => 0,
        Which::Program => 1,
    }]
}

#[derive(Clone, Copy)]
struct FrameRequest {
    target: Target,
    rate: filmcraft_time::FrameRate,
    time: Tick,
    duration: Tick,
    prefix: &'static str,
    compare: bool,
}

struct PreparedPicture {
    shown: Option<egui::TextureId>,
    reference: Option<egui::TextureId>,
}

/// Request the frame and update playback state before painting the picture.
fn prepare_picture(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which, mv: &crate::state::MonitorView, pc: &FrameRequest) -> PreparedPicture {
    let FrameRequest { target, rate, time, duration, prefix, .. } = *pc;
    let display = mv.display_mode().unwrap_or(DisplayMode::Composite);
    let playing = if which == Which::Program { app.playback.playing } else { app.source_playback.clock.playing };
    let res = mv.effective_res(playing);
    // Frames render at the resolution's fraction of the frame size, and the monitor scales them to
    // fit. Capping at the on-screen size made Full, 1/2 and often 1/4 render the same frame on a
    // small monitor, so the setting did nothing (#1420).
    let frame = rate.frame_at(time);
    let rev = match target {
        Target::Item(i) => app.item_revision(i),
        _ => app.session.render_revision(),
    };
    let channel = display.is_channel();
    // the GPU compositor's output is opaque, so the Transparency Grid takes the CPU frames
    let grid = mv.transparency_grid && !channel;
    let use_gpu = monitor_view::uses_gpu_compositor(app, which, mv);
    let res = monitor_view::compositor_resolution(res, use_gpu);
    // A timeline scrub stops the clock. Track only drags that change the
    // requested picture, leaving unrelated pointer gestures at paused quality.
    let dragging = !playing && ctx.input(|i| i.pointer.primary_down() && i.pointer.is_decidedly_dragging());
    let rt = runtime_mut(app, which);
    let previous = rt.last_picture.replace((frame, rev));
    rt.editing_picture = dragging && (rt.editing_picture || previous.is_some_and(|last| last != (frame, rev)));
    let editing = rt.editing_picture;
    let auto = res == crate::state::PlaybackRes::Auto && !mv.high_quality;
    let meter = if which == Which::Program { &mut app.playback.meter } else { &mut app.source_playback.clock.meter };
    let pressure = editing || (auto && playing && mv.cpu_preview == craft_preview_policy::Mode::Adaptive && meter.adaptive_pressure());
    let limit = mv.cpu_preview.scale_limit(auto, playing || editing, pressure);
    let scale = quantize_scale(res.scale().min(limit as f32));
    let size_key = (scale * 1000.0) as u32;
    // render previews are opaque, so the grid and Display Mode ▸ Alpha take live renders
    let live = grid || display == DisplayMode::Alpha;
    let cpu_target = target;
    let target = match (app.gpu.as_ref().filter(|_| use_gpu), target) {
        (Some(g), Target::Sequence(s)) => {
            let caps = filmcraft_render::plan::DeviceCaps {
                resident_nv12: g.resident_nv12.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)),
                ..g.compositor.caps()
            };
            Target::SequencePlan(s, caps)
        }
        (None, Target::Sequence(s)) if live => Target::SequenceLive(s),
        (_, t) => t,
    };
    // Draft decoding (opt-in): only while playing at 1/2 resolution or lower.
    let draft = crate::frames::draft_playback(
        playing,
        scale,
        app.session.prefs.playback.draft_decode && (use_gpu || mv.cpu_preview != craft_preview_policy::Mode::Accuracy),
    );
    let key = FrameKey { target, frame, size: size_key, revision: rev, draft };
    let project = app.session.project.clone();
    let speed = if which == Which::Program { app.playback.speed } else { app.source_playback.clock.speed };
    // while playing, which way: frames on the other side of the playhead are not due yet
    let dir = playing.then(|| play_direction(speed));
    if playing {
        let preroll = which == Which::Program && app.playback.preroll.is_some();
        app.frames.schedule_playback(key, rate, scale, &project, speed, preroll);
        if preroll {
            app.playback.preroll_ready = app.frames.preroll_ready(key, app.playback.speed, rate.frame_at(duration) - 1);
            if app.playback.preroll_ready {
                ctx.request_repaint();
            }
        }
    } else {
        app.frames.request(key, rate.tick_of(frame), scale, &project, 0);
    }
    let asked = asked_before(app, prefix, key, playing);
    let tex_name = if channel {
        format!("monitor-{prefix}-{display:?}")
    } else if grid {
        format!("monitor-{prefix}-grid")
    } else {
        format!("monitor-{prefix}")
    };
    // behind the playhead in the play direction: in reverse playback the pictures still
    // finishing (kept running by `schedule_playback`) are above it
    let back = crate::frames::Lookback { frames: app.frames.plan_lookback(key.target, rate.as_f64()), dir: dir.unwrap_or(1) };
    let (shown, on_screen) = if use_gpu {
        let found = app
            .frames
            .get_plan(&key)
            .map(|p| (key, p))
            .or_else(|| app.frames.nearest_plan(key, back))
            .or_else(|| asked.iter().find_map(|k| app.frames.get_plan(k).map(|p| (*k, p))))
            .or_else(|| playing_recent(app, key, dir).and_then(|k| app.frames.get_plan(&k).map(|p| (k, p))));
        match found {
            // a frame the GPU couldn't show (over its texture limit) is not on screen
            Some((k, plan)) => app.gpu_present(k, &plan).map_or((None, None), |(id, _)| (Some(id), Some(k))),
            // The decoder may still be catching up, but a stand-in must belong to this document.
            None => app.gpu.as_ref().filter(|g| g.presented_epoch == app.session.document_epoch).map_or((None, None), |g| (g.texture, g.last_key)),
        }
    } else if grid {
        let recent = playing_recent(app, key, dir);
        cpu_texture_as(app, ctx, &tex_name, key, &asked, recent, display, true, back)
    } else {
        let recent = playing_recent(app, key, dir);
        cpu_texture_as(app, ctx, &tex_name, key, &asked, recent, display, false, back)
    };
    let exact = on_screen == Some(key);
    if which == Which::Program {
        app.program_shown = on_screen.filter(|_| shown.is_some());
        app.program_plan_requested = matches!(target, Target::SequencePlan(..)).then_some(frame);
    }
    if !playing && !exact {
        app.monitor_inexact = true;
    }
    if playing {
        let clock = if which == Which::Program { &mut app.playback } else { &mut app.source_playback.clock };
        if std::mem::take(&mut clock.hidden) {
            clock.meter.resync(frame, exact);
        } else {
            clock.meter.refresh(frame, exact);
        }
    }
    let reference = if pc.compare {
        let rf = rate.frame_at(Tick(mv.compare_ref.unwrap_or(time.0)));
        let rtarget = match cpu_target {
            Target::Sequence(s) if mv.transparency_grid => Target::SequenceLive(s),
            t => t,
        };
        let rkey = FrameKey { target: rtarget, frame: rf, size: size_key, revision: rev, draft: false };
        app.frames.request_shown(rkey, rate.tick_of(rf), scale, &project, 1);
        if mv.transparency_grid {
            cpu_texture_as(app, ctx, &format!("monitor-{prefix}-ref-grid"), rkey, &[], None, DisplayMode::Composite, true, crate::frames::Lookback::backward(6))
                .0
        } else {
            cpu_texture(app, ctx, &format!("monitor-{prefix}-ref"), rkey, &[], None, DisplayMode::Composite).0
        }
    } else {
        None
    };
    PreparedPicture { shown, reference }
}

/// Show a prepared frame and the controls that act on its canvas.
struct PicturePass<'a> {
    area: Rect,
    which: Which,
    mv: &'a crate::state::MonitorView,
    frame: (u32, u32),
    texture: Option<egui::TextureId>,
    reference: bool,
    cinema: bool,
    name: &'a str,
}

fn picture_canvas(app: &mut FilmcraftApp, ui: &mut egui::Ui, picture: PicturePass<'_>) {
    let PicturePass { area, which, mv, frame, texture, reference, cinema, name } = picture;
    use craft::behavior::{
        Axis, PixelSize, ZoomScheme,
        geometry::{SnapOptions, SnapTargets},
        kurbo::{Point, Rect as DocRect},
    };
    use craft::ui::canvas::{
        AppPaint, Canvas, CanvasScrollbars, HandTool, NavigationOptions, RasterDisplay, Rulers, ShownBars, Snap, ToolHost, ViewFit, WheelScheme, canvas_space,
        tool_pass,
    };
    use craft::ui::canvas_controls::{Guides, SafeMargins};
    use craft::ui::contract::{Bind, Pad, RowAlign};
    use craft::ui::layout_components::{Row, Stack};
    use craft::ui::primitives::Checker;
    use craft::ui::runtime::{env::Env, focus::FocusRequest};
    use std::sync::Arc;

    let ctx = ui.ctx().clone();
    if !craft::ui::runtime::measure::effect(&ctx, "monitor canvas") {
        return;
    }
    let prefix = if which == Which::Program { "program" } else { "source" };
    let canvas_id = ui.make_persistent_id((prefix, if reference { "reference-canvas" } else { "picture-canvas" }));
    // The document is in square pixels (the frame's width times its pixel aspect), as the canvas
    // controls of graphics, masks and transform handles place their parts.
    let aspect = monitor_view::pixel_aspect(app, which);
    let doc = DocRect::new(0.0, 0.0, f64::from(frame.0) * aspect, f64::from(frame.1));
    let size = PixelSize::new(doc.width().round() as u32, frame.1);
    let ppp = ctx.pixels_per_point();
    let scheme = Env::of_root(&ctx).view().get::<ZoomScheme>();
    let force_fit = reference || cinema || mv.display == DisplayMode::Comparison;
    let mut held = if force_fit { craft::ui::dialog::FullWindowView::new() } else { runtime(app, which).view };
    let ruled = mv.show_rulers && !reference && !cinema;
    // the view lies inside the rulers, so the saved pan is clamped to what is left of the area
    let shown = if ruled { Rulers::content_rect(&craft::ui::style::StyleCx::of_env(&ctx, &Env::of(ui)), area) } else { area };
    held = held.settled(shown, size, ppp, &scheme).fitting(ViewFit::EdgeToEdge);
    if !force_fit {
        sync_held_view(&mut held, mv, doc);
    }
    // the saved guides are in frame pixels: a vertical guide's x is stretched into the document
    let mut guides = monitor_view::canvas_guides(&mv.guides);
    for guide in &mut guides {
        if guide.along == Axis::Y {
            guide.position *= aspect;
        }
    }
    let shown_guides = guides.clone();
    let mut options = SnapOptions::default();
    options.on = which == Which::Program && mv.snap && !reference && !cinema;
    options.guides = mv.show_guides;
    options.grid = false;
    options.layers = false;
    options.selection = false;
    let targets = SnapTargets::new().with_document(&options, doc, guides.iter().map(|g| (g.along, g.position)), None);
    let mut navigation = NavigationOptions::default();
    // Plain wheel scrolls a magnified monitor vertically, Shift+wheel sideways, two-finger swipe both
    // ways, and Cmd/Ctrl+wheel or a pinch zooms about the pointer (#2685).
    navigation.wheel = WheelScheme::Scroll;
    navigation.flick_panning = false;
    let mut zero = Point::ZERO;
    let rulers = ruled.then(|| {
        // The monitors' rulers count from the frame's corner, as production's did: no zero point to drag.
        Rulers::new(tl!("Rulers"), Bind::bound(&mut zero))
            .origin_locked(true)
            .automation_key(format!("{prefix}.ruler"))
            .top_key(format!("{prefix}.ruler.top"))
            .left_key(format!("{prefix}.ruler.left"))
    });
    let mut canvas = Canvas::new(tl!("Picture"))
        .id(canvas_id)
        .view(held.view())
        .fitted(held.is_fit())
        .document(held.target())
        .navigation(navigation)
        .snap(Snap::new(Arc::new(targets), options))
        .with_rulers(rulers);
    if which == Which::Program && !reference && app.eyedropper.focus {
        canvas = canvas.request_focus(FocusRequest::Take);
    }
    let armed = which == Which::Program && !reference && !cinema && crate::panels::eyedropper::is_armed(app);
    if armed {
        crate::panels::eyedropper::prepare(app);
    }
    if which == Which::Source && !reference && !cinema {
        let payload = crate::panels::source_drag::payload(app, true, true);
        if let Some(payload) = payload {
            runtime_mut(app, which).drag_tool.preview = crate::drag::DragPayload::Source(payload).preview(app);
        }
        runtime_mut(app, which).drag_tool.payload = payload;
    }
    let path = if which == Which::Program && !reference && !cinema && !armed { crate::panels::motion_path::path(app) } else { None };
    let mut hosted = None;
    let mut scrolled = None;
    let mut background = false;
    let mut source_double_click = false;
    let output = canvas
        .show_at(ui, area, |ui, body| {
            // A picture magnified past the monitor gets scroll bars along its overflowing axes (#2685).
            // Shown first so a press or drag on a bar stays out of the picture's overlays and tools.
            let mut over_scrollbars = false;
            if !force_fit {
                let current = canvas_space(&body.env).map_or_else(|| held.view(), |space| space.view);
                let mut next = current;
                let bars = CanvasScrollbars::new(tl!("Picture"), Bind::bound(&mut next), doc)
                    .bars(ShownBars::Overflowing)
                    .automation_key(format!("{prefix}.scroll"))
                    .show_at(ui, body.rect);
                expose_scrollbar_regions(ui, prefix, body.rect, &current, doc);
                over_scrollbars = bars.over;
                if next != current {
                    scrolled = Some(next);
                }
            }
            if !reference && !cinema && mv.show_guides {
                Guides::new(tl!("Guides"), canvas_id, Bind::bound(&mut guides)).automation_key(prefix).interactive(!mv.lock_guides).show_at(ui, body.rect);
            }
            if which == Which::Program && !reference && !cinema && !armed {
                crate::panels::graphics::canvas_controls(app, ui, body);
                crate::panels::graphics::session::show(app, ui);
                crate::panels::masks::canvas_controls(app, ui);
                crate::panels::transform_handles::canvas_controls(app, ui, frame);
            }
            if !reference && !cinema && !over_scrollbars {
                if let Some(space) = canvas_space(&body.env) {
                    background = which == Which::Program && space.background().pressed.is_some();
                }
                if let Some(pass) = tool_pass(&body.env) {
                    if which == Which::Source {
                        use craft::behavior::{PointerButton, PressPhase};
                        source_double_click = matches!(pass.press.phase, PressPhase::Release { start, click: true, .. }
                        if start.button == PointerButton::Primary && start.clicks == 2
                            && pass.space.as_ref().is_some_and(|space| {
                                let point = space.view.to_doc(start.origin);
                                point.x >= 0.0 && point.y >= 0.0 && point.x < doc.x1 && point.y < doc.y1
                            }));
                    }
                    if armed {
                        if let Some(tool) = crate::panels::eyedropper::tool(app) {
                            hosted = Some(ToolHost::new().run(ui, &pass, tool));
                        }
                    } else if which == Which::Program && app.mask_pen.is_some() {
                        if let Some(tool) = crate::panels::masks::pen_tool(app) {
                            hosted = Some(ToolHost::new().run(ui, &pass, tool));
                        }
                        crate::panels::masks::pen_holds_deletes(app, ui.ctx(), pass.id);
                    } else if app.ui.tool == crate::state::Tool::Hand {
                        let tool = runtime_mut(app, which).hand_tool.get_or_insert_with(|| HandTool::new(navigation));
                        tool.options = navigation;
                        hosted = Some(ToolHost::new().run(ui, &pass, tool));
                    } else if which == Which::Source {
                        let response = ToolHost::new().run(ui, &pass, &mut runtime_mut(app, which).drag_tool);
                        if matches!(pass.press.phase, craft::behavior::PressPhase::DragStart { .. })
                            && matches!(response.gesture, Some(craft::behavior::GesturePhase::Update))
                        {
                            app.stop_source();
                        }
                        hosted = Some(response);
                    } else if let Some(tool) = crate::panels::graphics::active_tool(app, pass.id) {
                        hosted = Some(ToolHost::new().run(ui, &pass, tool));
                    }
                }
            }
            // the motion path's keyframe squares, registered for automation once the picture is painted
            let mut path_keys: Vec<(Rect, String)> = Vec::new();
            // The picture's rectangle on screen, captured from the same quad that paints it: the
            // grid follows the letterbox, zoom and pan instead of marking the viewport's thirds.
            let mut picture_rect = None;
            let paint = AppPaint::new(|painter: &craft::ui::primitives::ContentPainterCx<'_>, view: craft::behavior::CanvasView| {
                let rect = Rect::from_points(&view.quad(doc));
                picture_rect = Some(rect);
                if cinema {
                    painter.painter.rect_filled(view.rect, 0.0, egui::Color32::BLACK);
                }
                if let Some(texture) = texture {
                    painter.picture(texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0);
                }
                if let Some(path) = &path {
                    path_keys = path.paint(painter, &view);
                }
            });
            let key = if reference { "program.compare.reference".to_owned() } else { format!("{prefix}.picture") };
            let mut raster = RasterDisplay::painted(tl!("Picture"), size, paint).automation_key(key).picture();
            if mv.transparency_grid {
                raster = raster.checkerboard(Checker::new());
            }
            raster.show_at(ui, body.rect);
            for (rect, id) in path_keys {
                crate::automation::access_region(ui, &id, rect, "motion path keyframe");
            }
            if mv.safe_margins && !reference && !cinema {
                SafeMargins::new(tl!("Safe Margins")).cross().show_at(ui, body.rect);
            }
            if mv.center_grid && !reference && !cinema {
                let rect = picture_rect.unwrap_or(body.rect);
                crate::panels::monitor_view::center_grid(ui.painter(), rect, mv.center_grid_pattern);
            }
            if !reference && !cinema && mv.display != DisplayMode::Composite && mv.display != DisplayMode::Comparison {
                let label = match mv.display {
                    DisplayMode::Alpha => tl!("Alpha"),
                    DisplayMode::Red => tl!("Red"),
                    DisplayMode::Green => tl!("Green"),
                    DisplayMode::Blue => tl!("Blue"),
                    DisplayMode::AudioWaveform => tl!("Audio Waveform"),
                    DisplayMode::VideoAndWaveform => tl!("Video and Waveform"),
                    _ => tl!("Composite"),
                };
                // the mode's name sits in the picture area's top end corner
                Stack::new().fill().pad(Pad::Control).show_at(ui, body.rect, |ui, _| {
                    Row::new().fill_width().align(RowAlign::End).show(ui, |ui, _| {
                        Text::new(label).role(TypeRole::Caption).shade(Shade::Faint).show(ui);
                    });
                });
            }
        })
        .output;
    if !reference && !cinema {
        // The canvas reports every press its tool region receives as a background press; a hosted
        // Selection or Type tool lets go of the layers itself on a click on empty picture (its
        // press and release), so only a press nothing but the background took is handled here.
        let tool_has_it = hosted.is_some() && app.ui.tool != crate::state::Tool::Hand;
        if background && !armed && !tool_has_it {
            crate::panels::graphics::deselect_on_monitor(app);
        }
        if which == Which::Program && !armed {
            crate::panels::masks::pen_events(app);
            crate::panels::graphics::finish(app);
        }
        if source_double_click {
            app.ui.status = name.to_owned();
        }
        if mv.show_guides && guides != shown_guides {
            for guide in &mut guides {
                if guide.along == Axis::Y {
                    guide.position /= aspect;
                }
            }
            monitor_view::view_mut(app, which).guides = monitor_view::app_guides(&guides);
        }
        if !force_fit {
            let next = scrolled.or_else(|| hosted.and_then(|response| response.view)).or(output.view);
            commit_held_view(app, which, held, next, doc, ppp, &scheme);
        }
    }
    if armed {
        app.eyedropper.focus = false;
        crate::panels::eyedropper::finish(app);
    }
}

/// Syncs `held` from the stored [`MonitorView`], sanitizing out-of-range zoom and clamping pan to `doc`.
fn sync_held_view(held: &mut craft::ui::dialog::FullWindowView, mv: &crate::state::MonitorView, doc: craft::behavior::kurbo::Rect) {
    use craft::ui::canvas::{CanvasScrollbars, ViewCommands};

    let sane = monitor_view::sane_zoom(mv.zoom);
    match sane {
        None if !held.is_fit() => {
            held.apply(ViewCommands::FitOnScreen);
        }
        Some(zoom) if held.is_fit() || (held.device_zoom() - f64::from(zoom)).abs() > 1e-6 => {
            held.set_device_zoom(f64::from(zoom));
        }
        _ => {}
    }
    if sane.is_some() {
        let mut view = held.view();
        let pan = monitor_view::finite_pan(mv.pan);
        view.center = doc.center() - view.unmap_vec(pan);
        CanvasScrollbars::clamp(&mut view, doc);
        *held = held.took(view);
    }
}

/// Applies a canvas/scrollbar/tool view change to `held` (clamping zoom to 10%–1600% without
/// reversing a gesture and clamping pan to `doc`) and writes the settled zoom and pan back to state.
fn commit_held_view(
    app: &mut FilmcraftApp,
    which: Which,
    mut held: craft::ui::dialog::FullWindowView,
    next: Option<craft::behavior::CanvasView>,
    doc: craft::behavior::kurbo::Rect,
    ppp: f32,
    scheme: &craft::behavior::ZoomScheme,
) {
    use craft::behavior::canvas::zoom;
    use craft::ui::canvas::{CanvasScrollbars, ViewCommands};

    if let Some(mut view) = next {
        let (before_zoom, before_center) = if held.is_fit() {
            let mut fitted = view;
            ViewCommands::FitOnScreen.apply(&mut fitted, &held.target(), None, ppp, scheme);
            (zoom::device(&fitted, ppp), fitted.center)
        } else {
            (held.device_zoom(), held.view().center)
        };
        let next_zoom = zoom::device(&view, ppp);
        let apply = if (next_zoom - before_zoom).abs() > 1e-9 {
            match monitor_view::clamp_gesture_zoom(before_zoom, next_zoom) {
                None => false,
                Some(clamped) => {
                    if (clamped - next_zoom).abs() > 1e-9 {
                        let anchor = monitor_view::gesture_anchor(before_center, before_zoom, &view, next_zoom);
                        zoom::about(&mut view, anchor, clamped, false, ppp);
                    }
                    true
                }
            }
        } else {
            true
        };
        if apply {
            CanvasScrollbars::clamp(&mut view, doc);
            held = held.took(view);
        }
    }
    runtime_mut(app, which).view = held;
    let view = held.view();
    let pan = view.map_vec(doc.center() - view.center);
    let saved = monitor_view::view_mut(app, which);
    saved.zoom = (!held.is_fit()).then_some(held.device_zoom() as f32);
    saved.pan = [pan.x, pan.y];
}

/// Exposes `<prefix>.scroll.horizontal` and `<prefix>.scroll.vertical` automation regions matching
/// the overflowing docked bars drawn by [`CanvasScrollbars`].
fn expose_scrollbar_regions(ui: &egui::Ui, prefix: &str, rect: Rect, view: &craft::behavior::CanvasView, doc: craft::behavior::kurbo::Rect) {
    if !(view.zoom.is_finite() && view.zoom > 0.0 && doc.width() > 0.0 && doc.height() > 0.0) {
        return;
    }
    let has_h = f64::from(view.rect.width()) / view.zoom < doc.width();
    let has_v = f64::from(view.rect.height()) / view.zoom < doc.height();
    if !has_h && !has_v {
        return;
    }
    let env = craft::ui::runtime::env::Env::of(ui);
    let thickness = env.tokens.size.icon.md;
    let margin = env.tokens.space.gap.tight;
    let width = thickness.min((rect.width() - 2.0 * margin).max(0.0)).min((rect.height() - 2.0 * margin).max(0.0));
    if width <= 0.0 {
        return;
    }
    if has_h {
        let h_right = if has_v { rect.right() - 2.0 * margin - width } else { rect.right() - margin };
        let h_rect = Rect::from_min_max(pos2(rect.left() + margin, rect.bottom() - margin - width), pos2(h_right, rect.bottom() - margin));
        if h_rect.is_positive() {
            crate::automation::access_region(ui, &format!("{prefix}.scroll.horizontal"), h_rect, "horizontal scroll bar");
        }
    }
    if has_v {
        let v_bottom = if has_h { rect.bottom() - 2.0 * margin - width } else { rect.bottom() - margin };
        let v_rect = Rect::from_min_max(pos2(rect.right() - margin - width, rect.top() + margin), pos2(rect.right() - margin, v_bottom));
        if v_rect.is_positive() {
            crate::automation::access_region(ui, &format!("{prefix}.scroll.vertical"), v_rect, "vertical scroll bar");
        }
    }
}

fn reference_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, rate: filmcraft_time::FrameRate, drop_frame: bool, display: TimeDisplay) {
    use craft::ui::bars::{Bar, BarKind};
    use craft::ui::buttons::Button;

    let reference = Tick(app.ui.program.compare_ref.unwrap_or(app.session.playhead().0));
    let tc = format_time(reference, rate, drop_frame, display, 48_000);
    // Production's bar: the reference time at the start, then previous, next and Set as small filled buttons at the end.
    let filled = craft::ui::buttons::FILLED;
    let app = std::cell::RefCell::new(app);
    Bar::new(tl!("Reference"), BarKind::Status)
        .trailing(|ui, _| {
            if Button::new("◀").variant(filled).tooltip(tl!("Reference: previous frame")).automation_key("program.compare.prev").show(ui).clicked() {
                app.borrow_mut().ui.program.compare_ref = Some((reference - rate.frame_duration()).max(Tick::ZERO).0);
            }
            if Button::new("▶").variant(filled).tooltip(tl!("Reference: next frame")).automation_key("program.compare.next").show(ui).clicked() {
                app.borrow_mut().ui.program.compare_ref = Some((reference + rate.frame_duration()).0);
            }
            let set = Button::new(tl!("Set"))
                .variant(filled)
                .tooltip(tl!("Set the reference to the playhead"))
                .automation_key("program.compare.set")
                .show(ui)
                .clicked();
            if set {
                let mut app = app.borrow_mut();
                if let Some(Err(error)) = monitor_view::route(&mut app, ui.ctx(), "view.compare.setReference", &json!({"monitor": "program"})) {
                    app.ui.status = error;
                }
            }
        })
        .show(ui, |ui, _| {
            Text::new(tlf!("Reference  {tc}", tc)).role(TypeRole::Caption).shade(Shade::Faint).show(ui);
        });
}

/// The monitor's settings as drawn: cinema mode shows the finished picture, and the saved settings
/// are back when it ends.
fn shown_view(saved: &crate::state::MonitorView, cinema: bool) -> crate::state::MonitorView {
    let mut mv = saved.clone();
    if cinema {
        mv.display = DisplayMode::Composite;
        mv.multicam = false;
        mv.safe_margins = false;
        mv.center_grid = false;
        mv.transparency_grid = false;
        mv.zoom = None;
        mv.show_rulers = false;
    }
    mv
}

/// The Source panel's menu rows: `source.open {item}` per history entry, `source.close` and
/// `source.closeAll`, the two Close rows together after the clips as production listed them. The clip's Close is keyed
/// `closeClip`: a host row keyed `close` stands for Close Panel and the dock lifts it into the closing rows.
pub fn source_panel_rows(app: &FilmcraftApp) -> Vec<craft_ui::menu::PanelRow> {
    use craft::keymap::CommandRef;
    use craft_ui::menu::PanelRow;

    let mut rows: Vec<_> = app
        .session
        .state
        .source_history
        .iter()
        .filter(|id| app.session.project.item(**id).is_some())
        .map(|id| {
            PanelRow::keyed(format!("recent.{}", id.0), PanelRow::Command(CommandRef::with_params("source.open", json!({"item": id.0, "ifDifferent": true}))))
        })
        .collect();
    if !rows.is_empty() {
        rows.push(PanelRow::Separator);
    }
    rows.push(PanelRow::keyed("closeClip", PanelRow::Command(CommandRef::new("source.close"))));
    rows.push(PanelRow::keyed("closeAll", PanelRow::Command(CommandRef::new("source.closeAll"))));
    rows
}

/// The In/Out draft in progress on a monitor.
pub fn range_draft(app: &FilmcraftApp, which: Which) -> Option<filmcraft_time::TimeRange> {
    let item = match which {
        Which::Source => app.session.state.source_item,
        Which::Program => app.session.state.active_sequence,
    }?;
    runtime(app, which).range.filter(|draft| draft.item == item.0 && draft.revision == app.session.revision).map(|draft| draft.preview)
}

pub(crate) fn empty_monitor(ui: &mut egui::Ui, rect: Rect, text: &str) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    super::empty_state(text.to_owned()).show(&mut child);
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, which: Which) {
    // The voice-over countdown and recording badge stand at the top of the Program monitor, as production's.
    if which == Which::Program {
        super::voiceover::overlay(app, ui, rect);
    }
    let cinema = app.ui.fullscreen_program && which == Which::Program;
    let show_transport = monitor_view::view(app, which).show_transport;
    // the Source monitor's time ruler starts at `origin` (a subclip restricted to its range)
    let mut origin = Tick::ZERO;
    let (target, frame_size, rate, time, duration, drop_frame, mark_in, mark_out, name) = match which {
        Which::Program => {
            let Some(seq_id) = app.session.state.active_sequence else {
                empty_monitor(ui, rect, tl!("(no sequences)"));
                return;
            };
            // A damaged project can name an active sequence that no longer exists.
            let Some(q) = app.session.active_sequence() else {
                empty_monitor(ui, rect, tl!("(no sequences)"));
                return;
            };
            (
                Target::Sequence(seq_id),
                (q.settings.width, q.settings.height),
                q.settings.frame_rate,
                app.session.playhead(),
                q.duration(),
                q.settings.drop_frame,
                q.mark_in,
                q.mark_out,
                app.session.project.item(seq_id).map(|i| i.name.clone()).unwrap_or_default(),
            )
        }
        Which::Source => {
            let Some(item) = app.session.state.source_item else {
                empty_monitor(ui, rect, tl!("(no clips)"));
                return;
            };
            let Some(pi) = app.session.project.item(item) else { return };
            let Some(view) = filmcraft_engine::clip_ops::source_view(&app.session, item) else { return };
            // a subclip shows its parent media's frames
            let size = match app.session.project.item(view.media).map(|i| &i.kind) {
                Some(ItemKind::Media(m)) => m.info.video.as_ref().map(|v| (v.width, v.height)).unwrap_or((0, 0)),
                Some(ItemKind::Sequence(s)) => (s.settings.width, s.settings.height),
                _ => (1920, 1080),
            };
            let mut view = view;
            if let Some(range) = range_draft(app, which) {
                view.mark_in = Some(range.start);
                view.mark_out = Some(Tick(range.end().0.saturating_sub(view.rate.frame_duration().0)).max(view.start));
            }
            origin = view.start;
            (Target::Item(item), size, view.rate, app.session.state.source_playhead, view.end, false, view.mark_in, view.mark_out, pi.name.clone())
        }
    };
    // both monitors show time in the active sequence's Display Format
    let time_display = app.session.active_sequence().map(|q| q.settings.display).unwrap_or_default();
    // Display implicit full-clip marks without writing them into the project on open.
    let draft = range_draft(app, which);
    let (mark_in, mark_out) = if which == Which::Source {
        (
            Some(draft.map(|r| r.start).unwrap_or(mark_in.unwrap_or(origin))),
            Some(
                draft
                    .map(|r| Tick(r.end().0.saturating_sub(rate.frame_duration().0)))
                    .unwrap_or_else(|| mark_out.unwrap_or_else(|| (duration - rate.frame_duration()).max(origin))),
            ),
        )
    } else {
        (
            mark_in.map(|m| draft.map(|r| r.start).unwrap_or(m)),
            mark_out.map(|m| draft.map(|r| Tick(r.end().0.saturating_sub(rate.frame_duration().0))).unwrap_or(m)),
        )
    };
    let strip = crate::panels::monitor_time::StripCtx {
        origin,
        end: duration,
        time,
        rate,
        format: craft::timeline::TimeFormat::timecode(rate).drop_frame(drop_frame).display(time_display),
        mark_in,
        mark_out,
    };
    let data = PictureContent { which, target, frame_size, rate, time, duration, drop_frame, time_display, name: &name, strip, cinema };
    if cinema {
        picture_content(app, ui, rect, &data);
    } else {
        let app = std::cell::RefCell::new(app);
        Stack::new()
            .fill()
            .footer(|ui, _| {
                let mut app = app.borrow_mut();
                crate::panels::monitor_controls::controls(&mut app, ui, which, &strip);
                // The strip stands in from the panel's sides as the controls bar's content does, as production's.
                Stack::new()
                    .fill_width()
                    .pad(craft::ui::contract::Pad::Regular)
                    .pad_edges(craft::ui::contract::PadEdges::Inline)
                    .show(ui, |ui, _| crate::panels::monitor_time::strip(&mut app, ui, which, &strip));
                if show_transport {
                    crate::panels::monitor_transport::row(&mut app, ui, which);
                }
            })
            .show_at(ui, rect, |ui, body| {
                // The picture stands clear of the timecode row under it.
                let mut area = body.rect;
                area.max.y -= craft::ui::runtime::env::Env::of(ui).tokens.tokens().space.gap.row.min(area.height());
                picture_content(&mut app.borrow_mut(), ui, area, &data);
            });
    }
}

#[derive(Clone, Copy)]
struct PictureContent<'a> {
    which: Which,
    target: Target,
    frame_size: (u32, u32),
    rate: filmcraft_time::FrameRate,
    time: Tick,
    duration: Tick,
    drop_frame: bool,
    time_display: TimeDisplay,
    name: &'a str,
    strip: crate::panels::monitor_time::StripCtx,
    cinema: bool,
}

fn picture_content(app: &mut FilmcraftApp, ui: &mut egui::Ui, area: Rect, data: &PictureContent<'_>) {
    use craft::ui::contract::Gap;
    use craft::ui::layout_components::Row;

    let mv = shown_view(monitor_view::view(app, data.which), data.cinema);
    let multicam = !data.cinema && data.which == Which::Program && mv.multicam;
    if !multicam {
        picture_video(app, ui, area, data);
        return;
    }
    let preview = app.session.state.multicam_view.show_preview;
    // The grid and the preview are two equal cells the area's height, a tight gap apart, as production's.
    let app = std::cell::RefCell::new(app);
    Row::new().fill().gap(Gap::Tight).show_at(ui, area, |ui, _| {
        Stack::new().fill().show(ui, |ui, _| crate::panels::multicam::grid(&mut app.borrow_mut(), ui));
        if preview {
            Stack::new().fill().show(ui, |ui, body| picture_video(&mut app.borrow_mut(), ui, body.rect, data));
        }
    });
}

fn picture_video(app: &mut FilmcraftApp, ui: &mut egui::Ui, video_area: Rect, data: &PictureContent<'_>) {
    let PictureContent { which, target, frame_size, rate, time, duration, drop_frame, time_display, name, strip, cinema } = *data;
    let prefix = if which == Which::Program { "program" } else { "source" };
    let ctx = ui.ctx().clone();
    if !craft::ui::runtime::measure::effect(&ctx, "monitor picture") {
        return;
    }
    let mv = shown_view(monitor_view::view(app, which), cinema);
    let display = mv.display_mode().unwrap_or(DisplayMode::Composite);
    let has_video = frame_size.0 > 0 && frame_size.1 > 0;
    // Source waveform modes: Audio Waveform (or an audio-only clip) and the video/waveform split.
    let source_item = if which == Which::Source { app.session.state.source_item } else { None };
    let wave_only = source_item.is_some() && (!has_video || display == DisplayMode::AudioWaveform);
    let (video_area, wave_area) = if wave_only {
        (video_area, Some(video_area))
    } else if source_item.is_some() && display == DisplayMode::VideoAndWaveform {
        let (video, wave) = video_area.split_top_bottom_at_fraction(0.62);
        (video, Some(wave))
    } else {
        (video_area, None)
    };
    if let Some(wa) = wave_area {
        Stack::new().fill().show_at(ui, wa, |ui, _| crate::panels::monitor_time::waveform(app, ui, which, &strip));
    }
    let show_picture = has_video && !wave_only;
    let compare = !cinema && which == Which::Program && show_picture && display == DisplayMode::Comparison;
    if !show_picture {
        return;
    }
    if compare {
        use craft::ui::contract::Gap;
        use craft::ui::layout_components::Row;
        let app = std::cell::RefCell::new(app);
        Stack::new()
            .fill()
            // One bar under both pictures, as production's.
            .footer(|ui, _| reference_bar(&mut app.borrow_mut(), ui, rate, drop_frame, time_display))
            .show_at(ui, video_area, |ui, body| {
                if !craft::ui::runtime::measure::effect(ui.ctx(), "comparison frame request") {
                    return;
                }
                let request = FrameRequest { target, rate, time, duration, prefix, compare: true };
                let current = shown_view(monitor_view::view(&app.borrow(), which), cinema);
                let prepared = prepare_picture(&mut app.borrow_mut(), &ctx, which, &current, &request);
                // Two equal cells the body's height, a tight gap apart, as production's: each picture fits its cell.
                Row::new().fill().gap(Gap::Tight).show_at(ui, body.rect, |ui, _| {
                    for (texture, reference) in [(prepared.reference, true), (prepared.shown, false)] {
                        Stack::new().fill().show(ui, |ui, body| {
                            let pass = PicturePass { area: body.rect, which, mv: &current, frame: frame_size, texture, reference, cinema: false, name };
                            picture_canvas(&mut app.borrow_mut(), ui, pass);
                        });
                    }
                });
            });
    } else {
        let request = FrameRequest { target, rate, time, duration, prefix, compare: false };
        let prepared = prepare_picture(app, &ctx, which, &mv, &request);
        picture_canvas(app, ui, PicturePass { area: video_area, which, mv: &mv, frame: frame_size, texture: prepared.shown, reference: false, cinema, name });
    }
}

const ASKED_KEYS: usize = 64;

/// Note that the monitor `prefix` asks for `key`, and return the frames it asked for on the passes
/// before, newest first: the stand-ins for `key` while it renders.
///
/// A value that is dragged asks for a new revision on every pass, and a scrub for a new frame, so
/// the frame asked for is never the one that is ready; the one asked for a pass earlier usually
/// is, and showing it keeps the picture one pass behind the mouse instead of frozen until the
/// mouse rests. Playback has its own schedule and remembers nothing (what was on screen before
/// Play is no stand-in for where it stopped).
pub(crate) fn asked_before(app: &mut FilmcraftApp, prefix: &str, key: FrameKey, playing: bool) -> Vec<FrameKey> {
    let asked = app.monitor_asked.entry(prefix.to_string()).or_default();
    if playing {
        asked.clear();
        return Vec::new();
    }
    // another sequence or clip: its pictures are not this one's
    asked.retain(|k| k.target == key.target && *k != key);
    let before: Vec<FrameKey> = asked.iter().rev().copied().collect();
    asked.push_back(key);
    while asked.len() > ASKED_KEYS {
        asked.pop_front();
    }
    before
}

/// 1 when playing forward, -1 backward.
fn play_direction(speed: f64) -> i64 {
    if speed < 0.0 { -1 } else { 1 }
}

/// While playing, a frame to show when the one due is not ready at the project's revision: the
/// same frame (or one just played) rendered for one of the last few revisions (#1673).
fn playing_recent(app: &FilmcraftApp, key: FrameKey, dir: Option<i64>) -> Option<FrameKey> {
    dir.and_then(|dir| app.frames.recent(key, dir, crate::frames::PLAYING_RECENT_BACK, crate::frames::PLAYING_REVISION_LAG))
}

/// A monitor texture from the CPU frame path: the exact frame, else the nearest cached one before
/// it, else the newest ready one of `asked` (see [`asked_before`]), else `recent` (while playing),
/// with the display mode's channel mapping. Returns the texture and the frame it shows. The monitor
/// itself calls [`cpu_texture_as`] with the GPU path's look-back while playing.
pub(crate) fn cpu_texture(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    name: &str,
    key: FrameKey,
    asked: &[FrameKey],
    recent: Option<FrameKey>,
    mode: DisplayMode,
) -> (Option<egui::TextureId>, Option<FrameKey>) {
    cpu_texture_as(app, ctx, name, key, asked, recent, mode, false, crate::frames::Lookback::backward(6))
}

/// [`cpu_texture`], looking back `back` frames (in the play direction) instead of six earlier
/// ones, and keeping the frame's alpha when `alpha` is set (the Transparency Grid).
#[allow(clippy::too_many_arguments)]
fn cpu_texture_as(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    name: &str,
    key: FrameKey,
    asked: &[FrameKey],
    recent: Option<FrameKey>,
    mode: DisplayMode,
    alpha: bool,
    back: crate::frames::Lookback,
) -> (Option<egui::TextureId>, Option<FrameKey>) {
    let found = app
        .frames
        .get(&key)
        .map(|img| (key, img))
        .or_else(|| back.frames_before(key.frame).map(|frame| FrameKey { frame, ..key }).find_map(|k| app.frames.get(&k).map(|img| (k, img))))
        .or_else(|| asked.iter().find_map(|k| app.frames.get(k).map(|img| (*k, img))))
        .or_else(|| recent.and_then(|k| app.frames.get(&k).map(|img| (k, img))));
    match found {
        Some((k, img)) => {
            let tex = if mode.is_channel() {
                app.texture_for_mapped(ctx, name, k, &img, |i| monitor_view::channel_view(i, mode))
            } else if alpha {
                app.texture_with_alpha(ctx, name, k, &img)
            } else {
                app.texture_for(ctx, name, k, &img)
            };
            (Some(tex), Some(k))
        }
        None => (app.texture_existing(name).map(|(id, _)| id), app.texture_key(name)),
    }
}

pub fn quantize_scale(s: f32) -> f32 {
    // Buckets keep the cache effective while resizing the panel.
    let buckets = [1.0 / 32.0, 1.0 / 16.0, 1.0 / 8.0, 0.1875, 0.25, 0.375, 0.5, 0.75, 1.0];
    *buckets.iter().find(|b| **b >= s - 1e-4).unwrap_or(&1.0)
}

pub fn fit(area: Rect, w: f32, h: f32) -> Rect {
    let s = (area.width() / w).min(area.height() / h);
    Rect::from_center_size(area.center(), vec2(w * s, h * s))
}
