//! Source and Program monitors.
//!
//! Frames come from the background [`FrameServer`](crate::frames::FrameServer) at the *smaller* of
//! the playback resolution and the on-screen resolution (so a small monitor never pays for 4K).
//! While playing we prefetch the next frames in priority order; while scrubbing the exact frame is
//! requested first and the nearest cached frame is shown until it arrives (no black flashes), or
//! failing that the frame asked for a refresh earlier, so the picture follows a scrub or a value
//! that is dragged instead of waiting for the mouse to rest.

use craft::theme::TypeRole;
use craft_ui::contract::{Politeness, Props as _, Show as _, ShowContainer as _, announce};
use craft_ui::display::{Shade, Text};
use craft_ui::layout_components::Stack;
use egui::{Color32, Rect, Sense, pos2, vec2};
use filmcraft_engine::autosave::MarkerNotesPosition;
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
        AppPaint, Canvas, HandTool, NavigationOptions, RasterDisplay, Rulers, Snap, ToolHost, ViewCommands, ViewFit, WheelScheme, canvas_space, tool_pass,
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
    let scheme = Env::of_root(&ctx).view().get::<ZoomScheme>();
    let force_fit = reference || cinema || mv.display == DisplayMode::Comparison;
    let mut held = if force_fit { craft::ui::dialog::FullWindowView::new() } else { runtime(app, which).view };
    held = held.settled(area, size, ctx.pixels_per_point(), &scheme).fitting(ViewFit::EdgeToEdge);
    if !force_fit {
        match mv.zoom {
            None if !held.is_fit() => {
                held.apply(ViewCommands::FitOnScreen);
            }
            Some(zoom) if held.is_fit() || (held.device_zoom() - f64::from(zoom)).abs() > 1e-6 => {
                held.set_device_zoom(f64::from(zoom));
            }
            _ => {}
        }
        if mv.zoom.is_some() {
            let mut view = held.view();
            let pan = egui::vec2(mv.pan[0], mv.pan[1]);
            view.center = doc.center() - view.unmap_vec(pan);
            held = held.took(view);
        }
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
    navigation.wheel = WheelScheme::Zoom;
    let mut zero = Point::ZERO;
    let rulers = (mv.show_rulers && !reference && !cinema).then(|| {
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
    let mut background = false;
    let mut source_double_click = false;
    // The picture as this pass paints it, inside the canvas body (the rulers left out): where the
    // Marker Notes plates go.
    let mut painted_picture = None;
    let output = canvas
        .show_at(ui, area, |ui, body| {
            if !reference && !cinema && mv.show_guides {
                Guides::new(tl!("Guides"), canvas_id, Bind::bound(&mut guides)).automation_key(prefix).interactive(!mv.lock_guides).show_at(ui, body.rect);
            }
            if which == Which::Program && !reference && !cinema && !armed {
                crate::panels::graphics::canvas_controls(app, ui, body);
                crate::panels::graphics::session::show(app, ui);
                crate::panels::masks::canvas_controls(app, ui);
                crate::panels::transform_handles::canvas_controls(app, ui, frame);
            }
            if !reference && !cinema {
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
            painted_picture = picture_rect.map(|rect| rect.intersect(body.rect));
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
            if let Some(view) = hosted.and_then(|response| response.view).or(output.view) {
                held = held.took(view);
            }
            runtime_mut(app, which).view = held;
            let view = held.view();
            let pan = view.map_vec(doc.center() - view.center);
            let saved = monitor_view::view_mut(app, which);
            saved.zoom = (!held.is_fit()).then_some(held.device_zoom() as f32);
            saved.pan = [pan.x, pan.y];
        }
        let picture = painted_picture.unwrap_or_else(|| Rect::from_points(&held.view().quad(doc)).intersect(area));
        marker_notes(app, ui, which, picture);
    }
    if armed {
        app.eyedropper.focus = false;
        crate::panels::eyedropper::finish(app);
    }
}

/// Whether the frame `frame` is on the marker `m`: its own frame, or any frame of a range marker.
fn on_marker(m: &filmcraft_project::Marker, frame: i64, rate: filmcraft_time::FrameRate) -> bool {
    on_span(m.start, m.duration, frame, rate)
}

/// Whether the frame `frame` is on a marker at `start` lasting `duration`: the frame of `start`,
/// and for a range every frame up to the one holding its last tick. A range ending inside a frame
/// takes that frame in; one ending on a frame boundary does not take in the frame that starts there.
fn on_span(start: Tick, duration: Tick, frame: i64, rate: filmcraft_time::FrameRate) -> bool {
    let first = rate.frame_at(start);
    let last = if duration > Tick::ZERO { rate.frame_at(Tick(start.0.saturating_add(duration.0).saturating_sub(1))).max(first) } else { first };
    (first..=last).contains(&frame)
}

/// A marker under the parked Program playhead with a name or notes to show.
struct MarkerNote {
    id: u64,
    name: String,
    comment: String,
    colour: Color32,
}

impl MarkerNote {
    /// The note as a screen reader reads it: its name and notes.
    fn label(&self) -> String {
        match (self.name.is_empty(), self.comment.is_empty()) {
            (false, false) => format!("{}: {}", self.name, self.comment),
            (false, true) => self.name.clone(),
            _ => self.comment.clone(),
        }
    }
}

/// Marker Notes: while the Program playhead is parked on sequence markers, their names and notes
/// are written over the visible picture `area` where the preferences place them, each with its marker's colour.
/// Monitor display only: nothing is rendered into the sequence or an export. The plates appear
/// away from keyboard focus, so landing on markers is announced politely, once. The announcement
/// reads every note under the playhead, also one the picture has no room for, so a resized
/// monitor that fits more or fewer plates announces nothing. The notes are announced again when
/// they change: the playhead lands on other markers, a note is edited, playback stops on them,
/// Marker Notes is turned back on, or the picture returns after the app hid it (see
/// [`announced_marker_notes`]).
fn marker_notes(app: &FilmcraftApp, ui: &mut egui::Ui, which: Which, area: Rect) {
    if which != Which::Program {
        return;
    }
    let notes = marker_notes_under_playhead(app);
    marker_note_plates(ui, area, &notes, app.session.prefs.monitor.marker_notes_position);
    let shown: Vec<(u64, String)> = notes.iter().map(|note| (note.id, note.label())).collect();
    let ctx = ui.ctx();
    let (viewport, pass) = (ctx.viewport_id(), ctx.cumulative_pass_nr());
    let previous = announced_marker_notes(ctx, viewport, pass);
    if let Some(text) = marker_notes_announcement(&previous, &shown) {
        announce(ctx, text, Politeness::Polite);
    }
    ctx.data_mut(|d| d.insert_temp(marker_notes_key(), AnnouncedNotes { viewport, pass, notes: shown }));
}

/// The Marker Notes last announced (marker id and text, in marker order), and the window and pass
/// of the Program picture that last looked at them.
#[derive(Clone)]
struct AnnouncedNotes {
    viewport: egui::ViewportId,
    pass: u64,
    notes: Vec<(u64, String)>,
}

/// Where the Program monitor keeps the Marker Notes it last announced.
fn marker_notes_key() -> egui::Id {
    egui::Id::unique("filmcraft.programMarkerNotesAnnounced")
}

/// The Marker Notes announced as of the pass before `pass` of the window `viewport`, or none when
/// the Program picture was not painted in that pass. Every way the app hides the picture skips its
/// paint in the passes it is hidden (Cinema, the multicam grid without its preview, the Trim or
/// Slip Monitor in its place, its tab hidden or closed, no sequence open), so the notes are
/// announced again when it returns. Moving the Program panel to another window counts as its
/// return, as passes are counted per window. A window the system minimizes or covers keeps its
/// passes going or runs none, so its notes are not announced again.
fn announced_marker_notes(ctx: &egui::Context, viewport: egui::ViewportId, pass: u64) -> Vec<(u64, String)> {
    ctx.data(|d| d.get_temp::<AnnouncedNotes>(marker_notes_key()))
        .filter(|last| last.viewport == viewport && (last.pass == pass || last.pass.saturating_add(1) == pass))
        .map(|last| last.notes)
        .unwrap_or_default()
}

/// What Marker Notes announces when the notes under the playhead change from `previous` to `shown`
/// (marker id and text, in marker order): the new notes' text, one sentence each, or nothing when
/// they are unchanged (so a parked playhead is announced once, not on every paint) or when there
/// are none.
fn marker_notes_announcement(previous: &[(u64, String)], shown: &[(u64, String)]) -> Option<String> {
    if shown.is_empty() || previous == shown {
        return None;
    }
    let mut text = String::new();
    for (_, note) in shown {
        if !text.is_empty() {
            // a note that ends its own sentence is not given a second full stop
            if !text.ends_with(['.', '!', '?', '…', '。', '！', '？']) {
                text.push('.');
            }
            text.push(' ');
        }
        text.push_str(note);
    }
    Some(text)
}

/// The markers under the parked Program playhead with a name or notes to show, in marker order;
/// none while Marker Notes is off or the Program plays.
fn marker_notes_under_playhead(app: &FilmcraftApp) -> Vec<MarkerNote> {
    if !app.session.prefs.monitor.marker_notes || app.program_playing() {
        return Vec::new();
    }
    let Some(q) = app.session.active_sequence() else { return Vec::new() };
    let rate = q.settings.frame_rate;
    let frame = rate.frame_at(app.session.playhead());
    let labels = &app.session.prefs.labels;
    q.markers
        .iter()
        .filter(|m| on_marker(m, frame, rate) && !(m.name.trim().is_empty() && m.comment.trim().is_empty()))
        .map(|m| {
            let c = m.custom_color.map_or_else(|| labels.rgb(m.color), |c| c.0);
            MarkerNote { id: m.id.0, name: m.name.trim().to_owned(), comment: m.comment.trim().to_owned(), colour: Color32::from_rgb(c[0], c[1], c[2]) }
        })
        .collect()
}

/// Plates measured in vain for one stack before the search for a shorter one ends: it bounds the
/// text laid out on each paint when very many markers share a frame.
const MARKER_NOTES_MISSES: usize = 256;

/// The plates that fit in `room`, by index in marker order, of `count` plates `height` tall each
/// and `spacing` apart. When not all fit, room is kept for a line `more` tall that says how many
/// are left out; a plate too tall for the room left is left out and a shorter one after it may
/// still fit. `least` is a height plate `i` cannot be shorter than, known without laying its text
/// out: a plate that cannot fit is not measured. After [`MARKER_NOTES_MISSES`] plates measured in
/// vain the rest are left out, and counted like the others.
fn fitting_plates(count: usize, room: f32, spacing: f32, more: f32, least: impl Fn(usize) -> f32, mut height: impl FnMut(usize) -> f32) -> Vec<usize> {
    let mut misses = 0;
    let mut fits = |i: usize, left: &mut f32| {
        if misses >= MARKER_NOTES_MISSES || least(i) > *left {
            return false;
        }
        let h = height(i);
        let fits = h <= *left;
        if fits {
            *left -= h + spacing;
        } else {
            misses += 1;
        }
        fits
    };
    let mut left = room;
    if (0..count).all(|i| fits(i, &mut left)) {
        return (0..count).collect();
    }
    let mut left = room - more - spacing;
    (0..count).filter(|i| fits(*i, &mut left)).collect()
}

/// The measures of the Marker Notes plates over a picture `area`.
struct PlateMeasures {
    /// The size of a name; notes are a little smaller.
    text: f32,
    /// Between a plate's edge and its text.
    pad: f32,
    /// The part of the picture the plates keep to.
    room: Rect,
    /// The widest a plate gets.
    width: f32,
}

impl PlateMeasures {
    /// From the picture's shorter side, so an upright picture gets the text a wide one of that
    /// height does and the margins leave room in a narrow one.
    fn new(area: Rect) -> Self {
        let share = area.width().min(area.height()) * 0.04;
        let text = share.clamp(11.0, 22.0);
        let pad = (text * 0.6).round();
        let room = area.shrink(share.max(pad));
        // half the picture's width, so the notes keep to their side of it, but wide enough to read on a narrow one
        let width = (area.width() * 0.5).clamp(text * 16.0, text * 40.0).min(room.width());
        Self { text, pad, room, width }
    }
}

/// Draws the plates of `notes` over `area` at `position`, stacked downwards in marker order. The
/// earliest notes keep their place when the room runs out, and a last plate says how many are
/// left out. Each plate is one accessibility node, a Label keyed `program.markerNotes.<marker id>`
/// (`program.markerNotesMore` for the count), in the order they stand.
fn marker_note_plates(ui: &mut egui::Ui, area: Rect, notes: &[MarkerNote], position: MarkerNotesPosition) {
    if notes.is_empty() || area.width() < 80.0 || area.height() < 60.0 {
        return;
    }
    // Over the picture, not the panel: a dark plate keeps white text readable on any frame, in every theme.
    let PlateMeasures { text: size, pad, room, width } = PlateMeasures::new(area);
    // the marker's colour, at the plate's left edge
    let bar_width = 4.0;
    let wrap = width - 2.0 * pad - bar_width;
    let spacing = (pad * 0.5).round();
    let painter = ui.painter().clone();
    let galley_of = |text: &str, font: egui::FontId, rows: usize| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, Color32::WHITE, wrap);
        job.wrap.max_rows = rows;
        painter.layout_job(job)
    };
    // a plate's title and body, the gap between them, and the plate's size
    let plate_of = |name: &str, comment: &str| {
        let title = (!name.is_empty()).then(|| galley_of(name, egui::FontId::new(size, egui::FontFamily::Name(craft::ui::fonts::SEMIBOLD.into())), 1));
        let body = (!comment.is_empty()).then(|| galley_of(comment, egui::FontId::proportional(size * 0.85), 5));
        let gap = if title.is_some() && body.is_some() { (size * 0.25).round() } else { 0.0 };
        let text_w = title.iter().chain(body.iter()).map(|g| g.size().x).fold(0.0, f32::max);
        let text_h = title.as_ref().map_or(0.0, |g| g.size().y) + gap + body.as_ref().map_or(0.0, |g| g.size().y);
        let plate = vec2((text_w + 2.0 * pad + bar_width).min(width), text_h + 2.0 * pad);
        (title, body, gap, plate)
    };
    let more = |n: usize| tlf!("+{n} more", n);
    // one row, whatever the count: the room kept for it is the room it takes
    let count_plate = |text: &str| {
        let row = galley_of(text, egui::FontId::proportional(size * 0.85), 1);
        let plate = vec2((row.size().x + 2.0 * pad).min(width), row.size().y + 2.0 * pad);
        (None, Some(row), 0.0, plate)
    };
    let more_height = count_plate(&more(notes.len())).3.y;
    // a plate with one row of what its marker has: a name, notes or both
    let one_row = [plate_of("0", "").3.y, plate_of("", "0").3.y, plate_of("0", "0").3.y];
    let least = |i: usize| match (notes[i].name.is_empty(), notes[i].comment.is_empty()) {
        (false, true) => one_row[0],
        (true, _) => one_row[1],
        (false, false) => one_row[2],
    };
    let fitting = fitting_plates(notes.len(), room.height(), spacing, more_height, least, |i| plate_of(&notes[i].name, &notes[i].comment).3.y);
    // the plates from the top down: each one's key, spoken text, colour bar and layout
    let mut plates: Vec<_> = fitting
        .iter()
        .filter_map(|i| notes.get(*i))
        .map(|note| (format!("program.markerNotes.{}", note.id), note.label(), Some(note.colour), plate_of(&note.name, &note.comment)))
        .collect();
    let left_out = notes.len() - plates.len();
    if left_out > 0 && more_height <= room.height() {
        // with no note above it there is nothing for the count to be more than
        let text = if plates.is_empty() { tlf!("Notes: {n}", n = left_out) } else { more(left_out) };
        let layout = count_plate(&text);
        plates.push(("program.markerNotesMore".to_owned(), text, None, layout));
    }
    // the share of the room left over that stands before the plates, across and down
    let (across, down) = match position {
        MarkerNotesPosition::TopLeft => (0.0, 0.0),
        MarkerNotesPosition::TopCenter => (0.5, 0.0),
        MarkerNotesPosition::TopRight => (1.0, 0.0),
        MarkerNotesPosition::BottomLeft => (0.0, 1.0),
        MarkerNotesPosition::BottomCenter => (0.5, 1.0),
        MarkerNotesPosition::BottomRight => (1.0, 1.0),
    };
    let stack = plates.iter().map(|(_, _, _, (_, _, _, plate))| plate.y + spacing).sum::<f32>() - spacing;
    let mut top = room.min.y + (room.height() - stack) * down;
    for (key, label, colour, (title, body, gap, plate)) in plates {
        let plate = Rect::from_min_size(pos2(room.min.x + (room.width() - plate.x) * across, top), plate);
        top = plate.max.y + spacing;
        painter.rect_filled(plate, 3.0, Color32::from_black_alpha(185));
        // a glyph wider than the narrowest plate's text stays inside it
        let painter = painter.with_clip_rect(plate.intersect(painter.clip_rect()));
        let mut x = plate.min.x + pad;
        if let Some(colour) = colour {
            // the bar follows the plate's rounded left corners
            let bar = egui::CornerRadius { nw: 3, sw: 3, ne: 0, se: 0 };
            painter.rect_filled(Rect::from_min_size(plate.min, vec2(bar_width, plate.height())), bar, colour);
            x += bar_width;
        }
        let mut y = plate.min.y + pad;
        if let Some(g) = title {
            let h = g.size().y;
            painter.galley(pos2(x, y), g, Color32::WHITE);
            y += h + gap;
        }
        if let Some(g) = body {
            painter.galley(pos2(x, y), g, Color32::WHITE);
        }
        // One accessibility node per plate: static text, named by label and by value as AccessKit
        // reads a Label (and as egui and craft name theirs), keyed for automation.
        let response = ui.interact(plate, ui.scope_id().with(("program-marker-notes", &key)), Sense::hover());
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(egui::accesskit::Role::Label);
            node.set_label(label.clone());
            node.set_value(label);
            node.set_author_id(key);
            node.set_bounds(egui::accesskit::Rect {
                x0: f64::from(plate.min.x),
                y0: f64::from(plate.min.y),
                x1: f64::from(plate.max.x),
                y1: f64::from(plate.max.y),
            });
        });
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

#[cfg(test)]
mod tests {
    use super::{
        AnnouncedNotes, PlateMeasures, Rect, Tick, announced_marker_notes, fitting_plates, marker_notes_announcement, marker_notes_key, on_span, pos2, vec2,
    };
    use filmcraft_time::FrameRate;

    /// A range marker 1.5 frames long covers its first two frames; one exactly a frame long, only
    /// its first; a point marker, only its own.
    #[test]
    fn a_range_marker_covers_the_frame_its_end_falls_in() {
        let rate = FrameRate { num: 24, den: 1 };
        let one = rate.tick_of(1);
        let half = Tick(one.0 + one.0 / 2);
        assert!(on_span(Tick::ZERO, half, 0, rate) && on_span(Tick::ZERO, half, 1, rate) && !on_span(Tick::ZERO, half, 2, rate));
        assert!(on_span(Tick::ZERO, one, 0, rate) && !on_span(Tick::ZERO, one, 1, rate));
        assert!(on_span(one, Tick::ZERO, 1, rate) && !on_span(one, Tick::ZERO, 2, rate));
    }

    /// When not every plate fits, room is kept for the line that says how many are left out.
    #[test]
    fn plates_left_out_leave_room_to_say_so() {
        let fit = |heights: &[f32], room| fitting_plates(heights.len(), room, 5.0, 20.0, |_| 10.0, |i| heights[i]);
        // all fit exactly: no room is kept for the count
        assert_eq!(fit(&[30.0, 30.0], 65.0), [0, 1]);
        // one point less, and the count takes the second plate's place
        assert_eq!(fit(&[30.0, 30.0], 64.0), [0]);
        // a plate too tall is passed over for a shorter one after it, however many come first
        assert_eq!(fit(&[30.0, 200.0, 30.0], 100.0), [0, 2]);
        let mut many = vec![200.0; 100];
        many.push(30.0);
        assert_eq!(fit(&many, 100.0), [100]);
        assert!(fit(&[200.0], 100.0).is_empty());
        // of very many plates, those that cannot fit are not laid out, and the search for a shorter one ends
        // (4 points: less than the 5 left over, so only measuring tells that a plate does not fit)
        for (least, bound) in [(30.0, 10), (4.0, 1000)] {
            let mut measured = 0;
            let full = fitting_plates(
                100_000,
                100.0,
                5.0,
                20.0,
                |_| least,
                |_| {
                    measured += 1;
                    30.0
                },
            );
            assert!(full == [0, 1] && measured < bound, "{full:?}, measured {measured}");
        }
    }

    /// The plates keep inside the picture and leave room for text, whatever shape of it shows: a
    /// zoomed picture can show as a narrow strip.
    #[test]
    fn plates_keep_inside_a_picture_of_any_shape() {
        for (w, h) in [(80.0, 60.0), (80.0, 1100.0), (281.0, 500.0), (960.0, 540.0), (3000.0, 60.0)] {
            let area = Rect::from_min_size(pos2(100.0, 50.0), vec2(w, h));
            let m = PlateMeasures::new(area);
            assert!(area.contains_rect(m.room) && m.room.is_positive(), "{w} x {h}: {:?}", m.room);
            assert!(m.width <= m.room.width() && m.width - 2.0 * m.pad > 2.0 * m.text, "{w} x {h}: {} wide", m.width);
        }
    }

    /// Landing on markers announces their notes once; staying on them, or leaving them, does not;
    /// landing on a different set announces again, one sentence per note.
    #[test]
    fn marker_notes_are_announced_when_the_shown_set_changes() {
        let a = vec![(1, "Intro: check the logo".to_owned())];
        let ab = vec![(1, "Intro: check the logo".to_owned()), (2, "Fix colour".to_owned())];
        let landed = marker_notes_announcement(&[], &a);
        assert!(landed.as_deref().is_some_and(|t| t.contains("check the logo")));
        assert_eq!(marker_notes_announcement(&a, &a), None);
        assert_eq!(marker_notes_announcement(&a, &[]), None);
        let more = marker_notes_announcement(&a, &ab);
        assert!(more.as_deref().is_some_and(|t| t.contains("check the logo") && t.contains("Fix colour")));
        // one sentence per note, without a second full stop after a note that ends its own
        let ended = vec![(1, "Fix colour.".to_owned()), (2, "Trim".to_owned()), (3, "Why?".to_owned()), (4, "Done".to_owned())];
        assert_eq!(marker_notes_announcement(&[], &ended).as_deref(), Some("Fix colour. Trim. Why? Done"));
    }

    /// What was announced holds only while the Program picture is painted pass after pass: a pass
    /// without its paint (the picture hidden in any way) forgets it, as does another window.
    #[test]
    fn marker_notes_announced_hold_only_while_the_picture_is_painted_every_pass() {
        let ctx = egui::Context::default();
        let main = egui::ViewportId::ROOT;
        let a = vec![(1, "Intro: check the logo".to_owned())];
        ctx.data_mut(|d| d.insert_temp(marker_notes_key(), AnnouncedNotes { viewport: main, pass: 10, notes: a.clone() }));
        // the same pass (painted twice) and the next one remember it: no announcement
        assert_eq!(announced_marker_notes(&ctx, main, 10), a);
        assert_eq!(marker_notes_announcement(&announced_marker_notes(&ctx, main, 11), &a), None);
        // a pass without the paint (the picture hidden) forgets it: the same notes are announced again
        assert!(announced_marker_notes(&ctx, main, 12).is_empty());
        assert!(marker_notes_announcement(&announced_marker_notes(&ctx, main, 12), &a).is_some());
        // another window counts its own passes
        assert!(announced_marker_notes(&ctx, egui::ViewportId::from_hash_of("floating"), 11).is_empty());
    }
}
