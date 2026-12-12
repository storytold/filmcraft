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

#[derive(Clone)]
enum MonitorFrame {
    Sdr(egui::TextureId),
    Hdr { slot: u8, view: eframe::wgpu::TextureView, headroom: f32, content: filmcraft_color::DisplayContent, opaque: bool },
}

struct PreparedPicture {
    shown: Option<MonitorFrame>,
    reference: Option<MonitorFrame>,
}

struct FrameLookup<'a> {
    key: FrameKey,
    back: crate::frames::Lookback,
    asked: &'a [FrameKey],
    recent: Option<FrameKey>,
}

fn present_program_hdr(
    app: &mut FilmcraftApp,
    tex_name: &str,
    lookup: &FrameLookup<'_>,
    display_headroom: f32,
    content: filmcraft_color::DisplayContent,
) -> (Option<MonitorFrame>, Option<FrameKey>) {
    let found = app
        .frames
        .get_plan(&lookup.key)
        .map(|p| (lookup.key, p))
        .or_else(|| app.frames.nearest_plan(lookup.key, lookup.back))
        .or_else(|| lookup.asked.iter().find_map(|k| app.frames.get_plan(k).map(|p| (*k, p))))
        .or_else(|| lookup.recent.and_then(|k| app.frames.get_plan(&k).map(|p| (k, p))));
    match found {
        Some((k, plan)) => match app.gpu_present_hdr(k, &plan, content) {
            Some((view, _)) => {
                (Some(MonitorFrame::Hdr { slot: crate::app::hdr_monitor::SLOT_PROGRAM, view, headroom: display_headroom, content, opaque: true }), Some(k))
            }
            None => (app.texture_existing(tex_name).map(|(id, _)| MonitorFrame::Sdr(id)), app.texture_key(tex_name)),
        },
        None => match app.gpu.as_ref().and_then(|g| g.program_hdr_view.clone().map(|v| (v, g.program_hdr_content, g.program_hdr_key))) {
            Some((view, retained_content, retained_key)) => (
                Some(MonitorFrame::Hdr {
                    slot: crate::app::hdr_monitor::SLOT_PROGRAM,
                    view,
                    headroom: display_headroom,
                    content: retained_content,
                    opaque: true,
                }),
                retained_key,
            ),
            None => (app.gpu.as_ref().and_then(|g| g.texture).map(MonitorFrame::Sdr), app.gpu.as_ref().and_then(|g| g.last_key)),
        },
    }
}

fn present_source_hdr(app: &mut FilmcraftApp, tex_name: &str, lookup: &FrameLookup<'_>, display_headroom: f32) -> (Option<MonitorFrame>, Option<FrameKey>) {
    let found = app
        .frames
        .get_hdr_image(&lookup.key)
        .map(|img| (lookup.key, img))
        .or_else(|| app.frames.nearest_hdr_image(lookup.key, lookup.back))
        .or_else(|| lookup.asked.iter().find_map(|k| app.frames.get_hdr_image(k).map(|img| (*k, img))))
        .or_else(|| lookup.recent.and_then(|k| app.frames.get_hdr_image(&k).map(|img| (k, img))));
    match found {
        Some((k, hdr_img)) => match app.gpu_present_hdr_image(k, &hdr_img.image, hdr_img.content) {
            Some((view, _)) => (
                Some(MonitorFrame::Hdr {
                    slot: crate::app::hdr_monitor::SLOT_SOURCE,
                    view,
                    headroom: display_headroom,
                    content: hdr_img.content,
                    opaque: true,
                }),
                Some(k),
            ),
            None => (app.texture_existing(tex_name).map(|(id, _)| MonitorFrame::Sdr(id)), app.texture_key(tex_name)),
        },
        None => match app.gpu.as_ref().and_then(|g| g.source_hdr_tex.view().map(|v| (v, g.source_hdr_content, g.source_hdr_key))) {
            Some((view, retained_content, retained_key)) => (
                Some(MonitorFrame::Hdr {
                    slot: crate::app::hdr_monitor::SLOT_SOURCE,
                    view,
                    headroom: display_headroom,
                    content: retained_content,
                    opaque: true,
                }),
                retained_key,
            ),
            None => (app.texture_existing(tex_name).map(|(id, _)| MonitorFrame::Sdr(id)), app.texture_key(tex_name)),
        },
    }
}

fn present_program_sdr(app: &mut FilmcraftApp, lookup: &FrameLookup<'_>) -> (Option<MonitorFrame>, Option<FrameKey>) {
    let found = app
        .frames
        .get_plan(&lookup.key)
        .map(|p| (lookup.key, p))
        .or_else(|| app.frames.nearest_plan(lookup.key, lookup.back))
        .or_else(|| lookup.asked.iter().find_map(|k| app.frames.get_plan(k).map(|p| (*k, p))))
        .or_else(|| lookup.recent.and_then(|k| app.frames.get_plan(&k).map(|p| (k, p))));
    match found {
        // a frame the GPU couldn't show (over its texture limit) is not on screen
        Some((k, plan)) => app.gpu_present(k, &plan).map_or((None, None), |(id, _)| (Some(MonitorFrame::Sdr(id)), Some(k))),
        None => (app.gpu.as_ref().and_then(|g| g.texture).map(MonitorFrame::Sdr), app.gpu.as_ref().and_then(|g| g.last_key)),
    }
}

/// Classify `target` (before HDR target wrapping) for HDR surface presentation:
/// - HDR working sequences (`Rec2100Pq`/`Rec2100Hlg`) and PQ/HLG media → [`DisplayContent::Hdr`]
///   (smooth highlight roll-off up to display headroom),
/// - Wide-gamut SDR (`wide_gamut: true` Rec. 709 sequences, Display P3 / BT.2020 SDR media) →
///   [`DisplayContent::WideGamutSdr`] (SDR white capped at `1.0` while preserving P3/BT.2020
///   primaries),
/// - Ordinary Rec. 709 SDR → [`DisplayContent::Sdr`] (per-channel `0.0..=1.0` clipping matching
///   SDR Rec. 709 monitors and exports WYSIWYG).
fn target_display_content(project: &filmcraft_project::Project, target: Target) -> filmcraft_color::DisplayContent {
    use filmcraft_color::DisplayContent;
    match target {
        Target::Sequence(seq_id) | Target::SequencePlan(seq_id, _) | Target::SequencePlanHdr(seq_id, ..) | Target::SequenceLive(seq_id) => {
            project.sequence(seq_id).map_or(DisplayContent::Sdr, |s| DisplayContent::from_pipeline(&s.settings.color))
        }
        Target::Item(item_id) | Target::ItemHdr(item_id, _) => match project.item(item_id).map(|pi| &pi.kind) {
            Some(ItemKind::Sequence(s)) => DisplayContent::from_pipeline(&s.settings.color),
            _ => project.resolve_media(item_id).map_or(DisplayContent::Sdr, |(_, media, _)| {
                let cs = media.interpret.color_space.or_else(|| media.info.video.as_ref().map(|v| filmcraft_color::ColorSpace::from_info(&v.color)));
                cs.map_or(DisplayContent::Sdr, DisplayContent::from_color_space)
            }),
        },
        Target::MulticamGrid(..) | Target::MulticamAngle(..) => DisplayContent::Sdr,
    }
}

/// Choose [`HdrPresentParams`] (headroom + clamping mode) from `content` and `display_headroom`.
#[cfg(test)]
fn hdr_mode_for_content(content: filmcraft_color::DisplayContent, display_headroom: f32) -> (f32, filmcraft_gpu::hdr_present::HdrPresentMode) {
    let p = filmcraft_gpu::hdr_present::HdrPresentParams::for_content(content, [0.0; 4], display_headroom, true);
    (p.headroom, p.mode)
}

/// Choose `(headroom, HdrPresentMode)` for `HdrPresentPipeline` from the project target metadata.
#[cfg(test)]
fn hdr_present_mode(project: &filmcraft_project::Project, target: Target, display_headroom: f32) -> (f32, filmcraft_gpu::hdr_present::HdrPresentMode) {
    hdr_mode_for_content(target_display_content(project, target), display_headroom)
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
    let scale = quantize_scale(res.scale());
    let frame = rate.frame_at(time);
    let rev = match target {
        Target::Item(i) | Target::ItemHdr(i, _) => app.item_revision(i),
        _ => app.session.revision,
    };
    let size_key = (scale * 1000.0) as u32;
    let channel = display.is_channel();
    // the GPU compositor's output is opaque, so the Transparency Grid takes the CPU frames
    let grid = mv.transparency_grid && !channel;
    let hdr_headroom = app.hdr_display_headroom(ctx.viewport_id());
    let use_hdr = hdr_headroom.is_some() && app.gpu.is_some() && !channel && !grid && !pc.compare && !crate::panels::menu_commands::software_renderer(app);
    let use_gpu = which == Which::Program && app.gpu.is_some() && !channel && !grid && !crate::panels::menu_commands::software_renderer(app);
    // render previews are opaque, so the grid and Display Mode ▸ Alpha take live renders
    let live = grid || display == DisplayMode::Alpha;
    let cpu_target = target;
    let caps_of = |g: &crate::GpuState| filmcraft_render::plan::DeviceCaps {
        resident_nv12: g.resident_nv12.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)),
        ..g.compositor.caps()
    };
    let white_bits = crate::frames::hdr_graphics_white_key(app.session.prefs.color.hdr_graphics_white_nits());
    let target = match (hdr_headroom.filter(|_| use_hdr), app.gpu.as_ref().filter(|_| use_gpu), target) {
        (Some(_), Some(g), Target::Sequence(s)) => Target::SequencePlanHdr(s, caps_of(g), white_bits),
        (Some(_), _, Target::Item(i)) => Target::ItemHdr(i, white_bits),
        (None, Some(g), Target::Sequence(s)) => Target::SequencePlan(s, caps_of(g)),
        (_, None, Target::Sequence(s)) if live => Target::SequenceLive(s),
        (_, _, t) => t,
    };
    // Draft decoding (opt-in): only while playing at 1/2 resolution or lower.
    let draft = crate::frames::draft_playback(playing, scale, app.session.prefs.playback.draft_decode);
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
    let recent = playing_recent(app, key, dir);
    let lookup = FrameLookup { key, back, asked: &asked, recent };
    let (shown, on_screen) = if let Some(headroom) = hdr_headroom.filter(|_| use_hdr) {
        if which == Which::Program {
            let content = target_display_content(&app.session.project, cpu_target);
            present_program_hdr(app, &tex_name, &lookup, headroom, content)
        } else {
            present_source_hdr(app, &tex_name, &lookup, headroom)
        }
    } else if use_gpu {
        present_program_sdr(app, &lookup)
    } else {
        let (tex, shown_key) = cpu_texture_as(app, ctx, &tex_name, key, &asked, recent, display, grid, back);
        (tex.map(MonitorFrame::Sdr), shown_key)
    };
    let exact = on_screen == Some(key);
    if which == Which::Program {
        app.program_shown = on_screen;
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
        let tex = if mv.transparency_grid {
            cpu_texture_as(app, ctx, &format!("monitor-{prefix}-ref-grid"), rkey, &[], None, DisplayMode::Composite, true, crate::frames::Lookback::backward(6))
                .0
        } else {
            cpu_texture(app, ctx, &format!("monitor-{prefix}-ref"), rkey, &[], None, DisplayMode::Composite).0
        };
        tex.map(MonitorFrame::Sdr)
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
    frame_picture: Option<&'a MonitorFrame>,
    reference: bool,
    cinema: bool,
    name: &'a str,
}

fn picture_canvas(app: &mut FilmcraftApp, ui: &mut egui::Ui, picture: PicturePass<'_>) {
    let PicturePass { area, which, mv, frame, frame_picture, reference, cinema, name } = picture;
    use craft::behavior::{
        Axis, PixelSize, ZoomScheme,
        geometry::{SnapOptions, SnapTargets},
        kurbo::{Point, Rect as DocRect},
    };
    use craft::theme::variant::{Emphasis, Tone};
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
    let armed = which == Which::Program && !reference && !cinema && app.ui.eyedropper.is_some();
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
    let dot = (which == Which::Program && !reference && !cinema && app.program_playing()).then_some(if app.playback.meter.counts().1 > 0 {
        Tone::Warn
    } else {
        Tone::Good
    });
    let mut hosted = None;
    let mut background = false;
    let mut source_double_click = false;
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
                match frame_picture {
                    Some(MonitorFrame::Sdr(texture)) => {
                        painter.picture(*texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0);
                    }
                    Some(MonitorFrame::Hdr { slot, view, headroom, content, opaque }) if rect.width() > 0.0 && rect.height() > 0.0 => {
                        let params = filmcraft_gpu::hdr_present::HdrPresentParams::for_content(*content, [0.0; 4], *headroom, *opaque);
                        let cb = crate::app::hdr_monitor::HdrMonitorCallback::new(*slot, view.clone(), rect, params);
                        painter.painter.add(egui::Shape::Callback(eframe::egui_wgpu::Callback::new_paint_callback(rect, cb)));
                    }
                    _ => {}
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
            if let Some(tone) = dot {
                use craft::ui::contract::Gap;
                use craft::ui::display::Badge;
                use craft::ui::style::Variant;
                let label = if tone == Tone::Warn { tl!("Dropping frames") } else { tl!("Playing in time") };
                // In the picture area's top start corner, where production's drop dot stood; the badge keeps its words,
                // so its colour is not the only signal.
                Stack::new().fill().pad(Pad::Control).show_at(ui, body.rect, |ui, _| {
                    Row::new().fill_width().gap(Gap::Tight).show(ui, |ui, _| {
                        Badge::new(label).variant(Variant::look(Emphasis::Soft, tone)).show(ui);
                    });
                });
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
    }
    if armed {
        app.eyedropper.focus = false;
        crate::panels::eyedropper::finish(app);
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
                    for (frame_picture, reference) in [(prepared.reference.as_ref(), true), (prepared.shown.as_ref(), false)] {
                        Stack::new().fill().show(ui, |ui, body| {
                            let pass = PicturePass { area: body.rect, which, mv: &current, frame: frame_size, frame_picture, reference, cinema: false, name };
                            picture_canvas(&mut app.borrow_mut(), ui, pass);
                        });
                    }
                });
            });
    } else {
        let request = FrameRequest { target, rate, time, duration, prefix, compare: false };
        let prepared = prepare_picture(app, &ctx, which, &mv, &request);
        picture_canvas(
            app,
            ui,
            PicturePass { area: video_area, which, mv: &mv, frame: frame_size, frame_picture: prepared.shown.as_ref(), reference: false, cinema, name },
        );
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
mod hdr_content_tests {
    use super::*;
    use filmcraft_color::{ColorInfo, ColorPipeline, ColorSpace, Primaries, Transfer, WorkingSpace};
    use filmcraft_media::{Generator, MediaSource, generators::GeneratorSource};
    use filmcraft_project::{Label, MediaClip, MediaRef, Project, SequenceSettings};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND};

    fn add_clip(p: &mut Project, name: &str, color: ColorInfo, override_cs: Option<ColorSpace>) -> filmcraft_project::ItemId {
        let g = GeneratorSource::new(Generator::BlackVideo, 16, 16, FrameRate::FPS_24, Tick(TICKS_PER_SECOND));
        let mut info = g.info().clone();
        if let Some(v) = info.video.as_mut() {
            v.color = color;
        }
        let mut clip = MediaClip {
            media: MediaRef::Generator(Generator::BlackVideo),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        };
        clip.interpret.color_space = override_cs;
        p.add_item(name, Label::Iris, ItemKind::Media(Box::new(clip)), None)
    }

    #[test]
    fn target_display_content_distinguishes_sdr_wide_gamut_and_hdr() {
        use filmcraft_color::DisplayContent;
        use filmcraft_gpu::hdr_present::HdrPresentMode;

        let mut p = Project::new("hdr-headroom-policy");
        let sdr_seq = p.new_sequence("sdr", SequenceSettings::default(), 1, 0, None);
        let wide_sdr_seq = p.new_sequence(
            "wide-sdr",
            SequenceSettings { color: ColorPipeline { wide_gamut: true, ..ColorPipeline::REC709 }, ..Default::default() },
            1,
            0,
            None,
        );
        let pq_seq = p.new_sequence(
            "pq",
            SequenceSettings { color: ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 }, ..Default::default() },
            1,
            0,
            None,
        );
        let hlg_seq = p.new_sequence(
            "hlg",
            SequenceSettings { color: ColorPipeline { working: WorkingSpace::Rec2100Hlg, ..ColorPipeline::REC709 }, ..Default::default() },
            1,
            0,
            None,
        );
        assert_eq!(target_display_content(&p, Target::Sequence(sdr_seq)), DisplayContent::Sdr);
        assert_eq!(target_display_content(&p, Target::Sequence(wide_sdr_seq)), DisplayContent::WideGamutSdr);
        assert_eq!(target_display_content(&p, Target::Sequence(pq_seq)), DisplayContent::Hdr);
        assert_eq!(target_display_content(&p, Target::Sequence(hlg_seq)), DisplayContent::Hdr);
        assert_eq!(target_display_content(&p, Target::Item(sdr_seq)), DisplayContent::Sdr);
        assert_eq!(target_display_content(&p, Target::Item(wide_sdr_seq)), DisplayContent::WideGamutSdr);
        assert_eq!(target_display_content(&p, Target::Item(pq_seq)), DisplayContent::Hdr);

        let sdr_clip = add_clip(&mut p, "sdr", ColorInfo::REC709, None);
        let pq_clip = add_clip(&mut p, "pq", ColorInfo { transfer: Transfer::Pq, primaries: Primaries::Bt2020, ..ColorInfo::REC709 }, None);
        let hlg_clip = add_clip(&mut p, "hlg", ColorInfo { transfer: Transfer::Hlg, primaries: Primaries::Bt2020, ..ColorInfo::REC709 }, None);
        let bt2020_sdr = add_clip(&mut p, "bt2020-sdr", ColorInfo { transfer: Transfer::Bt709, primaries: Primaries::Bt2020, ..ColorInfo::REC709 }, None);
        let p3_sdr = add_clip(&mut p, "p3-sdr", ColorInfo { transfer: Transfer::Srgb, primaries: Primaries::P3D65, ..ColorInfo::REC709 }, None);
        let slog3_clip = add_clip(&mut p, "slog3", ColorInfo::REC709, Some(ColorSpace::SLog3SGamut3Cine));
        let pq_override = add_clip(&mut p, "pq-override", ColorInfo::REC709, Some(ColorSpace::Rec2100Pq));
        assert_eq!(target_display_content(&p, Target::Item(sdr_clip)), DisplayContent::Sdr);
        assert_eq!(target_display_content(&p, Target::Item(pq_clip)), DisplayContent::Hdr);
        assert_eq!(target_display_content(&p, Target::Item(hlg_clip)), DisplayContent::Hdr);
        assert_eq!(target_display_content(&p, Target::Item(bt2020_sdr)), DisplayContent::WideGamutSdr);
        assert_eq!(target_display_content(&p, Target::Item(p3_sdr)), DisplayContent::WideGamutSdr);
        assert_eq!(target_display_content(&p, Target::Item(slog3_clip)), DisplayContent::Sdr);
        assert_eq!(target_display_content(&p, Target::Item(pq_override)), DisplayContent::Hdr);

        // HDR targets pass live display headroom with HdrRollOff; wide-gamut SDR keeps headroom 1.0
        // with WideGamutSdrClip; ordinary Rec. 709 SDR clips per-channel with SdrClip.
        assert_eq!(hdr_present_mode(&p, Target::Sequence(pq_seq), 2.5), (2.5, HdrPresentMode::HdrRollOff));
        assert_eq!(hdr_present_mode(&p, Target::Item(pq_clip), 2.5), (2.5, HdrPresentMode::HdrRollOff));
        assert_eq!(hdr_present_mode(&p, Target::Sequence(wide_sdr_seq), 2.5), (1.0, HdrPresentMode::WideGamutSdrClip));
        assert_eq!(hdr_present_mode(&p, Target::Item(p3_sdr), 2.5), (1.0, HdrPresentMode::WideGamutSdrClip));
        assert_eq!(hdr_present_mode(&p, Target::Item(bt2020_sdr), 2.5), (1.0, HdrPresentMode::WideGamutSdrClip));
        assert_eq!(hdr_present_mode(&p, Target::Sequence(sdr_seq), 2.5), (1.0, HdrPresentMode::SdrClip));
        assert_eq!(hdr_present_mode(&p, Target::Item(sdr_clip), 2.5), (1.0, HdrPresentMode::SdrClip));
        // Retained view policy stays attached to the retained content while tracking current display headroom.
        assert_eq!(hdr_mode_for_content(DisplayContent::Hdr, 4.0), (4.0, HdrPresentMode::HdrRollOff));
        assert_eq!(hdr_mode_for_content(DisplayContent::Hdr, 2.0), (2.0, HdrPresentMode::HdrRollOff));
        assert_eq!(hdr_mode_for_content(DisplayContent::WideGamutSdr, 4.0), (1.0, HdrPresentMode::WideGamutSdrClip));
        assert_eq!(hdr_mode_for_content(DisplayContent::Sdr, 4.0), (1.0, HdrPresentMode::SdrClip));
    }
}
