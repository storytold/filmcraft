use super::*;
use crate::frames::GpuPlan;
use filmcraft_render::plan::{DeviceCaps, FramePlan};

/// Exercise the same device, compositor registration and scope panel as the desktop app.
/// The general UI suite can run without an adapter; run this test explicitly on hardware.
#[test]
#[ignore = "requires a hardware adapter supported by the desktop compositor"]
fn resident_program_scopes_draw_native_texture_without_cpu_frame_requests() {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", serde_json::json!({})).expect("demo sequence");
    let mut harness = egui_kittest::Harness::builder().wgpu().build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        let mut app = FilmcraftApp::new(session);
        app.set_wgpu(cc.wgpu_render_state.clone().expect("headless wgpu device"));
        app
    });
    let dock_ctx = harness.ctx.clone();
    let app = harness.state_mut();
    assert!(app.supports_gpu_scopes(), "run this check on a supported hardware adapter");
    let target = Target::SequencePlan(app.session.state.active_sequence.expect("active sequence"), DeviceCaps::ALL);
    let key = FrameKey { target, frame: 5, revision: app.session.revision, size: 250, draft: false };
    let plan = FramePlan::Image(filmcraft_render::Image::new(64, 32));
    let prepared = filmcraft_gpu::prepare(&plan);
    let (monitor, _) = app.gpu_present(key, &GpuPlan { plan, prepared }).expect("resident monitor picture");
    app.program_shown = Some(key);

    let ctx = egui::Context::default();
    let st = app.ui.panels.scopes.clone();
    let draw = |app: &mut FilmcraftApp, frame, reference| {
        let before = app.frames.stats();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
            draw_live(app, ui, area, &[ScopeKind::Histogram], &st, frame, reference);
        });
        let native = out.shapes.iter().map(|s| s.shape.texture_id()).find(|id| matches!(id, egui::TextureId::User(_)));
        out.textures_delta.clear();
        let after = app.frames.stats();
        (native, (after.request_hits + after.request_misses) - (before.request_hits + before.request_misses))
    };

    let (texture, requests) = draw(app, key.frame, false);
    let scope = texture.expect("panel actually drew a native trace texture");
    assert_ne!(scope, monitor, "the trace texture must be separate from the monitor");
    assert_eq!(requests, 0);
    app.playback.playing = true;
    assert_eq!(draw(app, key.frame + 1, false), (Some(scope), 0), "playback scopes follow the displayed picture");
    assert!(draw(app, key.frame + 1, true).1 > 0, "reference requests its own frame at another time");
    app.playback.playing = false;
    assert!(draw(app, key.frame + 1, false).1 > 0, "a paused seek must not plot the previous frame");

    // The Color workspace visits Scopes before Program. Check the first dock pass that
    // actually presents each requested frame, so a one-pass lag cannot pass this check.
    app.set_workspace("Color");
    app.ui.panels.scopes.shown = vec![ScopeKind::Histogram];
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 900.0));
    for frame in [0, 3] {
        let time = app.session.sequence_rate().tick_of(frame);
        app.session.execute("playhead.set", serde_json::json!({"time": time.0})).expect("seek");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let mut matched = false;
            let mut out = dock_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                app.auto.begin_frame();
                app.dock_area(ui, screen);
                if let Some(shown) = app.program_picture()
                    && matches!(shown.target, Target::SequencePlan(_, _))
                    && shown.frame == frame
                {
                    let cell = app.auto.find_current("scopes.view.histogram").expect("visible Color scope");
                    let rows = ((cell.rect[3] - 20.0) * ui.ctx().pixels_per_point()).clamp(64.0, 256.0) as usize;
                    let source = hash_of(("preview", shown));
                    let expected = hash_of((source, settings_key(&app.ui.panels.scopes), ScopeKind::Histogram, rows));
                    assert_eq!(app.rendered_scope_key("scopes-histogram"), Some((app.session.document_epoch, expected, true)), "shown frame {frame}");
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

    app.ui.keys.maximized = Some(crate::dock::PanelKind::LumetriScopes);
    let mut out = dock_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        app.dock_area(ui, screen);
        assert!(app.program_picture().is_none(), "a hidden Program cannot supply its previous picture");
    });
    out.textures_delta.clear();
}
