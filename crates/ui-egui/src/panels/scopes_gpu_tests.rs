use super::*;
use crate::frames::GpuPlan;
use filmcraft_render::plan::{DeviceCaps, FramePlan};

/// Exercise the same device, compositor registration and scope panel as the desktop app.
/// The normal Linux gate provides a Vulkan adapter and requires GPU tests.
#[test]
fn resident_program_scopes_draw_native_texture_without_cpu_frame_requests() {
    if std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none() {
        eprintln!("Skipping the native scopes harness. Set FILMCRAFT_REQUIRE_GPU=1 to require a wgpu device.");
        return;
    }
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", serde_json::json!({})).expect("demo sequence");
    let mut harness = egui_kittest::Harness::builder().wgpu().build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        let mut app = FilmcraftApp::new(session, &cc.egui_ctx);
        app.install_gpu_compositor(cc.wgpu_render_state.clone().expect("headless wgpu device"));
        app
    });
    let ctx = harness.ctx.clone();
    ctx.enable_accesskit();
    let app = harness.state_mut();
    assert!(app.supports_gpu_scopes(), "the required adapter must support GPU scopes");
    let target = Target::SequencePlan(app.session.state.active_sequence.expect("active sequence"), DeviceCaps::ALL);
    let key = FrameKey { target, frame: 5, revision: app.session.render_revision(), size: 250, draft: false };
    let plan = FramePlan::Image(filmcraft_render::Image::new(64, 32));
    let prepared = filmcraft_gpu::prepare(&plan);
    let (monitor, _) = app.gpu_present(key, &GpuPlan { plan, prepared }).expect("resident monitor picture");
    app.program_shown = Some(key);
    app.program_plan_requested = Some(key.frame);

    let st = app.ui.panels.scopes.clone();
    let draw = |app: &mut FilmcraftApp, frame, reference| {
        let shown = ScopeKind::ALL;
        let slot = if reference { "reference" } else { "program" };
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        crate::framework::before_input(&ctx, app);
        let before = app.frames.stats();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let picture = scope_picture(app, ui.ctx(), slot, Some(frame), &shown, &st, 3);
            assert!(picture.software.is_none(), "pending and ready GPU scopes must not submit software counts");
            let _ = show_scopes(app, ui, ScopesView { slot, key: slot, outline: None }, &shown, &picture, &st);
        });
        out.textures_delta.clear();
        let native = ctx
            .tessellate(out.shapes, out.pixels_per_point)
            .into_iter()
            .filter_map(|p| match p.primitive {
                egui::epaint::Primitive::Mesh(mesh) if matches!(mesh.texture_id, egui::TextureId::User(_)) => Some(mesh.texture_id),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>();
        if !native.is_empty() {
            let tree = out.platform_output.accesskit_update.expect("scope accessibility tree");
            let unavailable = tl!(" (unavailable)");
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.description().is_some_and(|text| text.contains(tl!("Hue")) && text.contains(tl!("Saturation")) && text.ends_with(unavailable))
            }));
        }
        let after = app.frames.stats();
        (native, (after.request_hits + after.request_misses) - (before.request_hits + before.request_misses))
    };

    let (program, requests) = draw(app, key.frame, false);
    assert_eq!(program.len(), ScopeKind::ALL.len(), "each visible scope needs its own native trace");
    assert!(!program.contains(&monitor), "no trace may reuse the monitor registration");
    assert_eq!(requests, 0);
    for kind in ScopeKind::ALL {
        let expected = live::trace_key(key, ColorSpace::Rec709, kind, &st);
        assert_eq!(app.rendered_scope_key(&format!("program-{}", kind.name())), Some((app.session.document_epoch, expected)));
    }
    app.playback.playing = true;
    let (playing, requests) = draw(app, key.frame + 1, false);
    assert_eq!(playing, program, "playback scopes follow the displayed picture");
    assert_eq!(requests, 0);
    app.ui.panels.reference.ganged = true;
    let (reference, requests) = draw(app, key.frame + 1, true);
    assert_eq!(reference.len(), ScopeKind::ALL.len(), "a ganged reference follows the displayed picture");
    assert!(reference.is_disjoint(&program), "the reference has independent trace registrations");
    assert_eq!(requests, 0);
    app.ui.panels.reference.ganged = false;
    assert_eq!(draw(app, key.frame, true), (reference.clone(), 0), "a parked reference may reuse the exact picture");
    // Program stops showing that picture (an edit it has not rendered yet, or a hidden monitor):
    // the parked reference keeps the traces it drew from it, not an older signal or nothing.
    let drawn = app.rendered_scope_key("reference-histogram");
    app.program_shown = None;
    assert_eq!(draw(app, key.frame, true).0, reference, "a parked reference keeps the traces it drew from Program's picture");
    assert_eq!(app.rendered_scope_key("reference-histogram"), drawn, "the kept traces are not re-rendered");
    app.program_shown = Some(key);
    assert!(draw(app, key.frame + 1, true).1 > 0, "a parked reference requests its own frame at another time");
    let parked = until_drawn(
        || {
            let textures = draw(app, key.frame + 1, true).0;
            // the traces drawn from Program's picture stay until the signal's own replace them
            if app.rendered_scope_key("reference-histogram") == drawn { Default::default() } else { textures }
        },
        "the parked reference's own signal never finished",
    );
    assert_eq!(parked.len(), ScopeKind::ALL.len());
    assert_eq!(draw(app, key.frame + 3, true).0, parked, "a seek of a parked reference keeps its traces until the new signal is ready");
    app.playback.playing = false;
    app.program_plan_requested = Some(key.frame + 2);
    let (waiting, requests) = draw(app, key.frame + 2, false);
    assert_eq!(waiting, program, "a paused seek keeps the last traces while the monitor renders the new frame");
    assert_eq!(requests, 0, "the monitor already owns this frame request");
    for kind in ScopeKind::ALL {
        let expected = live::trace_key(key, ColorSpace::Rec709, kind, &st);
        assert_eq!(
            app.rendered_scope_key(&format!("program-{}", kind.name())),
            Some((app.session.document_epoch, expected)),
            "the kept traces are not re-rendered for the frame still pending"
        );
    }
    // A multicamera grid without the preview can occupy Program without
    // requesting a plan. The scopes then need their own input for GPU plotting.
    app.program_shown = None;
    app.program_plan_requested = None;
    assert!(draw(app, key.frame + 2, false).1 > 0);
    check_signal_sources(app);

    // The Color workspace visits Scopes before Program. Check the first dock pass that
    // actually presents each requested frame, so a one-pass lag cannot pass this check.
    app.set_workspace("Color");
    app.ui.panels.scopes.shown = vec![ScopeKind::Histogram];
    app.ui.panels.scopes.color_space = ColorSpace::Rec709;
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
    for (frame, muted) in [(0, false), (3, false), (3, true)] {
        app.session.execute("effects.muteAll", serde_json::json!({"on": muted})).expect("mute effects");
        let time = app.session.sequence_rate().tick_of(frame);
        app.session.execute("playhead.set", serde_json::json!({"time": time.0})).expect("seek");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let mut matched = false;
            crate::framework::before_input(&ctx, app);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                app.auto.begin_frame();
                app.dock_area(ui, screen);
                if let Some(shown) = app.program_picture()
                    && matches!(shown.target, Target::SequencePlan(_, _))
                    && (shown.frame, shown.revision) == (frame, app.session.monitor_revision())
                {
                    let expected = live::trace_key(shown, ColorSpace::Rec709, ScopeKind::Histogram, &app.ui.panels.scopes);
                    assert_eq!(
                        app.rendered_scope_key("program-histogram"),
                        Some((app.session.document_epoch, expected)),
                        "shown frame {frame}, muted: {muted}"
                    );
                    matched = true;
                }
            });
            out.textures_delta.clear();
            if matched {
                break;
            }
            assert!(std::time::Instant::now() < until, "Program never presented frame {frame}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    app.session.execute("effects.muteAll", serde_json::json!({"on": false})).expect("effects back on");
    let docked = app.ui.dock.clone();
    check_floating_scopes(app, &ctx, screen);
    app.ui.dock = docked;

    // Rec. 2100 scopes of an HDR sequence plot their own working-space signal, never Program's
    // texture. A paused seek must keep their traces until the new signal lands.
    app.session.execute("sequence.colorSettings", serde_json::json!({"workingSpace": "rec2100-pq"})).expect("HDR working space");
    let hdr = until_drawn(|| draw(app, 5, false).0, "the working-space signal never finished");
    assert_eq!(hdr.len(), ScopeKind::ALL.len());
    assert_eq!(draw(app, 8, false).0, hdr, "a paused HDR seek keeps its traces until the new signal is ready");
    app.session.execute("sequence.colorSettings", serde_json::json!({"workingSpace": "rec709"})).expect("SDR working space");

    app.ui.keys.maximized = Some(crate::dock::PanelKind::LumetriScopes);
    crate::framework::before_input(&ctx, app);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        app.dock_area(ui, screen);
        assert!(app.program_picture().is_none(), "a hidden Program cannot supply its previous picture");
        assert!(app.program_plan_requested.is_none());
    });
    out.textures_delta.clear();

    // A hidden Program won't call gpu_present to release a lost device.
    app.gpu.as_ref().unwrap().broken.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::framework::before_input(&ctx, app);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        app.dock_area(ui, screen);
        assert!(app.gpu.is_none(), "scope-only workspace must recover from device failure");
        assert!(app.program_picture().is_none());
    });
    out.textures_delta.clear();
}

/// Draw until the scope worker has finished a signal and traces appear.
fn until_drawn(mut draw: impl FnMut() -> std::collections::BTreeSet<egui::TextureId>, never: &str) -> std::collections::BTreeSet<egui::TextureId> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let textures = draw();
        if !textures.is_empty() {
            return textures;
        }
        assert!(std::time::Instant::now() < until, "{never}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A floating Scopes window runs before a floating Program window behind it in the layout. It
/// cannot be deferred, yet must still plot Program's picture and not a signal of its own.
fn check_floating_scopes(app: &mut FilmcraftApp, ctx: &egui::Context, screen: Rect) {
    use craft::behavior::dock::Action;
    for (panel, rect) in [(crate::dock::PanelKind::LumetriScopes, [20.0, 40.0, 500.0, 400.0]), (crate::dock::PanelKind::Program, [560.0, 40.0, 600.0, 450.0])] {
        app.apply_dock(Action::float(panel, crate::dock::rect_of(rect))).expect("float");
    }
    for frame in [6, 9] {
        let time = app.session.sequence_rate().tick_of(frame);
        app.session.execute("playhead.set", serde_json::json!({"time": time.0})).expect("seek");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut presented = false;
        loop {
            crate::framework::before_input(ctx, app);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                app.auto.begin_frame();
                app.dock_area(ui, screen);
            });
            out.textures_delta.clear();
            let exact = app.program_picture().filter(|shown| matches!(shown.target, Target::SequencePlan(_, _)) && shown.frame == frame && !shown.draft);
            if let Some(shown) = exact {
                // the pass after the one that presented it
                if presented {
                    let expected = live::trace_key(shown, ColorSpace::Rec709, ScopeKind::Histogram, &app.ui.panels.scopes);
                    assert_eq!(app.rendered_scope_key("program-histogram"), Some((app.session.document_epoch, expected)), "shown frame {frame}");
                    break;
                }
                presented = true;
            }
            assert!(std::time::Instant::now() < until, "Program never presented frame {frame}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Reusing an upload allocation must not make an older view valid for a new frame.
fn check_signal_sources(app: &mut FilmcraftApp) {
    use craft_scopes::gpu::{Sampling, ScopeSettings};

    let signal = Signal::from_fn(32, 16, |_, _| [1.1, 0.5, -0.1]);
    let (first, size) = app.scope_signal_source("reference", 1, &signal).expect("float signal upload");
    let (cached, _) = app.scope_signal_source("reference", 1, &signal).expect("cached upload");
    assert_eq!(first, cached);
    let mut settings = ScopeSettings::new(craft_scopes::ScopeKind::Histogram, craft_scopes::Params::default());
    assert!(app.gpu_scope_texture("reference-histogram", 1, &first, size, settings).is_none());
    settings.sampling = Sampling::AsIs;
    assert!(app.gpu_scope_texture("program-histogram", 1, &first, size, settings).is_none());
    assert!(app.gpu_scope_texture("reference-histogram", 1, &first, (16, 16), settings).is_none());
    let id = app.gpu_scope_texture("reference-histogram", 1, &first, size, settings).expect("trace from signal");
    let next = Signal::from_fn(32, 16, |_, _| [0.0, 0.0, 0.0]);
    let (second, _) = app.scope_signal_source("reference", 2, &next).expect("replace upload");
    assert!(app.gpu_scope_texture("reference-histogram", 1, &first, size, settings).is_none());
    assert_eq!(app.gpu_scope_texture("reference-histogram", 2, &second, size, settings), Some(id));
}
