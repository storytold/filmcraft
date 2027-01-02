//! Panels floated into their own OS windows, with a stand-in for the OS: each native viewport
//! runs its own frame at the desktop place craft-ui asks for, with the main window's content at
//! the desktop origin.

use std::sync::mpsc::{Sender, channel};

use crate::support::demo_session;
use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

/// What the tests give the native windows and what the windows publish. A test drives at most
/// one native window at a time.
#[derive(Default)]
struct WindowIo {
    focused: bool,
    viewport: Option<(egui::ViewportId, egui::Rect)>,
    events: Vec<egui::Event>,
    /// Re-deliver this frame's window events on the next show of the window, discarding the
    /// current pass so the frame runs a second pass: a dock replaying one frame's batch.
    replay_window_events: bool,
    hovered_files: Vec<egui::HoveredFile>,
    dropped_files: Vec<egui::DroppedFileHandle>,
}

thread_local! {
    static WINDOW: std::cell::RefCell<WindowIo> = std::cell::RefCell::new(WindowIo::default());
}

/// Native windows at their builders' places, reporting that place as their desktop rect.
fn native_host() {
    WINDOW.with(|w| *w.borrow_mut() = WindowIo::default());
    egui::Context::set_immediate_viewport_renderer(|ctx, mut viewport| {
        let id = viewport.ids.this;
        // A viewport builder is a delta after creation: omitted geometry keeps
        // the OS window's last position and size: the place it took in an earlier pass of this
        // frame, before the root input reports it, else the place the root input reports.
        let previous = WINDOW
            .with(|w| w.borrow().viewport.filter(|(shown, _)| *shown == id).map(|(_, place)| place))
            .or_else(|| ctx.input_for(egui::ViewportId::ROOT, |i| i.raw.viewports.get(&id).and_then(|info| info.inner_rect)));
        let size = viewport.builder.inner_size.or_else(|| previous.map(|rect| rect.size())).unwrap_or(egui::vec2(400.0, 300.0));
        let min = viewport.builder.position.or_else(|| previous.map(|rect| rect.min)).unwrap_or_default();
        let place = egui::Rect::from_min_size(min, size);
        let (focused, events, hovered_files, dropped_files, replay) = WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            w.viewport = Some((id, place));
            let events = std::mem::take(&mut w.events);
            // A replaying dock forwards the same batch again on the frame's next pass: put this
            // frame's events back for the next show, and discard this pass to take that pass.
            let replay = w.replay_window_events && !events.is_empty();
            if replay {
                w.replay_window_events = false;
                w.events = events.clone();
            }
            (w.focused, events, std::mem::take(&mut w.hovered_files), std::mem::take(&mut w.dropped_files), replay)
        });
        if replay {
            ctx.request_discard("native_windows_ui: replay the window's events on the next pass");
        }
        let info = egui::ViewportInfo {
            parent: Some(viewport.ids.parent),
            inner_rect: Some(place),
            outer_rect: Some(place),
            focused: Some(focused),
            ..Default::default()
        };
        // The real integration lists every open window, including the root, on
        // child input. Otherwise a drag can treat its source viewport as closed.
        let mut viewports = ctx.input_for(egui::ViewportId::ROOT, |i| i.raw.viewports.clone());
        viewports.insert(id, info);
        let input = egui::RawInput {
            viewport_id: id,
            viewports,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: ctx.input(|i| Some(i.time)),
            focused,
            events,
            hovered_files,
            dropped_files,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui));
        out.textures_delta.clear();
    });
}

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    /// The OS stand-in's desktop pointer, which a panel's own OS window reads during a drag
    /// that started in the main window.
    system: std::sync::Arc<craft::window::system::FakeSystem>,
}

impl Driver {
    /// The demo project with a new sequence open and `source` in the Source Monitor.
    fn new(source: u64) -> Self {
        Self::with_files(source, filmcraft_ui_egui::framework::HostServices::headless().files)
    }

    /// [`Driver::new`] with `files` answering the file dialogs.
    fn with_files(source: u64, files: std::sync::Arc<dyn craft::host::Files>) -> Self {
        native_host();
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name": "Native", "width": 1280, "height": 720, "fps": 24})).unwrap();
        s.prefs.timeline.clip_mismatch_warning = false;
        s.execute("source.open", json!({"item": source})).unwrap();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let system = std::sync::Arc::new(craft::window::system::FakeSystem::new());
        let installed = system.clone();
        let harness = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
            let mut services = filmcraft_ui_egui::framework::HostServices::headless();
            services.files = files;
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, installed, services);

            app
        });
        let mut d = Driver { harness, tx, system };
        d.harness.ctx.set_embed_viewports(false);
        // A main window that reports its desktop place, as under X11: craft-ui otherwise keeps
        // floating windows in-window.
        let main = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 980.0));
        let info = d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default();
        (info.inner_rect, info.outer_rect, info.focused) = (Some(main), Some(main), Some(true));
        d.frames(4);
        d
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            let ctx = self.harness.ctx.clone();
            let mut raw = std::mem::take(self.harness.input_mut());
            // Keep a floated child in the root's next input as long as the last
            // frame drew it, like the native integration. A missing source window
            // otherwise cancels a file drag before its deferred delivery pass.
            raw.viewports.retain(|id, _| *id == egui::ViewportId::ROOT);
            WINDOW.with(|w| {
                let mut w = w.borrow_mut();
                if let Some((id, place)) = w.viewport.take() {
                    raw.viewports.insert(
                        id,
                        egui::ViewportInfo {
                            parent: Some(egui::ViewportId::ROOT),
                            inner_rect: Some(place),
                            outer_rect: Some(place),
                            focused: Some(w.focused),
                            ..Default::default()
                        },
                    );
                }
            });
            eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
            *self.harness.input_mut() = raw;
            ctx.request_repaint();
            self.harness.step();
        }
    }

    fn open_demo_sequence(&mut self) {
        let main = self
            .app()
            .session
            .project
            .items
            .values()
            .find(|item| matches!(item.kind, filmcraft_project::ItemKind::Sequence(_)) && item.duration().0 > 0)
            .map(|item| item.id.0)
            .expect("the demo sequence");
        self.ok("engine.execute", json!({"command": "sequence.open", "params": {"item": main}}));
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(req).unwrap();
        for _ in 0..600 {
            self.frames(1);
            if let Ok(v) = reply.try_recv() {
                return v;
            }
        }
        panic!("no reply to {method} {params}");
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params.clone());
        assert_eq!(v["ok"], json!(true), "{method} {params} failed: {v}");
        v["result"].clone()
    }

    /// Float `panel` into its own OS window at `rect` on the desktop.
    fn float(&mut self, panel: &str, rect: [f32; 4]) {
        self.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": panel, "rect": rect}}));
        self.frames(4);
    }

    /// Every element whose id starts with `prefix`, as `ui.elements` reports it.
    fn elements(&mut self, prefix: &str) -> Vec<Value> {
        self.ok("ui.elements", json!({"prefix": prefix})).as_array().cloned().unwrap_or_default()
    }

    fn element(&mut self, id: &str) -> Value {
        self.elements(id).into_iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}"))
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }

    /// Send a real hosted file drag and drop over the element's native viewport.
    fn drop_files_at(&mut self, element: &str, paths: Vec<std::path::PathBuf>) {
        let mut at = rect(&self.element(element)).center();
        if element.starts_with("timeline.track.") {
            let panel = rect(&self.element("panel.Timeline"));
            at.x = panel.min.x + self.app().ui.timeline.header_w + 60.0;
        }
        let (viewport, place) = WINDOW.with(|w| w.borrow().viewport.unwrap());
        assert_ne!(viewport, egui::ViewportId::ROOT);
        let desktop = place.min + at.to_vec2();
        self.system.set_pointer(Some([desktop.x, desktop.y]));
        WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            w.focused = true;
            w.hovered_files = paths.iter().map(|path| egui::HoveredFile { path: Some(path.clone()), mime: String::new() }).collect();
        });
        self.frames(1);
        WINDOW.with(|w| w.borrow_mut().dropped_files = paths.into_iter().map(|path| std::sync::Arc::new(OsDrop(path)) as _).collect());
        self.frames(12);
    }

    /// The pointer in the main window, which also puts the OS pointer there: the main window's
    /// content starts at the desktop origin.
    fn pointer(&mut self, pos: egui::Pos2, pressed: Option<bool>) {
        self.system.set_pointer(Some([pos.x, pos.y]));
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        if pressed == Some(true) {
            self.frames(1);
        }
        if let Some(pressed) = pressed {
            self.harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        self.frames(1);
    }
}

#[derive(Debug)]
struct OsDrop(std::path::PathBuf);

impl egui::DroppedFile for OsDrop {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|error| error.to_string())
    }
}

fn rect(element: &Value) -> egui::Rect {
    let r: Vec<f32> = element["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
}

#[cfg(target_os = "macos")]
#[test]
fn timeline_coordinates_are_unavailable_while_preferences_owns_input() {
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    d.open_demo_sequence();
    d.ok("ui.set", json!({"timeline": {"fit": true}}));
    d.frames(30);
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    let at = d.ok("ui.timeline.locate", json!({"clip": clip}));
    assert_eq!(d.ok("ui.timeline.hit", at.clone())["clip"], clip);
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    let locate = d.call("ui.timeline.locate", json!({"clip": clip}));
    let hit = d.call("ui.timeline.hit", at);
    for reply in [&locate, &hit] {
        assert!(reply["error"].as_str().is_some_and(|e| e.contains("Preferences")), "locate: {locate}, hit: {hit}");
    }
    d.ok("ui.click", json!({"id": "settings.cancel"}));
    d.frames(4);
    let at = d.ok("ui.timeline.locate", json!({"clip": clip}));
    assert_eq!(d.ok("ui.timeline.hit", at)["clip"], clip);
}

#[cfg(target_os = "macos")]
#[test]
fn about_waits_for_preferences_to_finish() {
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    let response = d.call("ui.menu.invoke", json!({"id": "app.about"}));
    assert_eq!(response["ok"], false, "About must not displace a live Preferences draft");
    assert!(!d.elements("settings.cancel").is_empty());
    d.ok("ui.click", json!({"id": "settings.cancel"}));
    d.frames(4);
    assert!(!d.elements("panel.Timeline").is_empty());
    d.ok("ui.menu.invoke", json!({"id": "app.about"}));
}

#[cfg(target_os = "macos")]
#[test]
fn preferences_does_not_take_a_held_editor_drags_release() {
    use craft::ui::runtime::windows::{Released, WindowHost};
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    let host = WindowHost::of(&d.harness.ctx);
    d.ok("ui.drag", json!({"from": {"x": 4, "y": 4}, "to": {"x": 12, "y": 4}, "steps": 2, "hold": true, "shift": true}));
    assert!(d.harness.ctx.input(|i| i.pointer.primary_down()));
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    assert!(!d.elements("settings.cancel").is_empty());
    d.ok("ui.release", json!({"x": 12, "y": 4}));
    d.frames(4);
    // A second release queues nothing if the editor already let go.
    host.inject_release(egui::ViewportId::ROOT, None, Released::All);
    assert!(host.injected_idle(), "the editor still holds the press or modifiers");
    d.ok("ui.click", json!({"id": "settings.cancel"}));
    d.frames(4);
    assert!(!d.harness.ctx.input(|i| i.pointer.primary_down()));
}

#[cfg(target_os = "macos")]
#[test]
fn preferences_does_not_reopen_with_a_drag_held() {
    use craft::ui::runtime::windows::{Released, WindowHost};
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    let child = WINDOW.with(|w| w.borrow().viewport.unwrap().0);
    let (req, reply) = ControlRequest::new("ui.drag", json!({"from": {"x": 8, "y": 8}, "to": {"x": 48, "y": 8}, "steps": 12, "shift": true}));
    d.tx.send(req).unwrap();
    d.frames(6);
    assert!(d.harness.ctx.input_for(child, |i| i.pointer.primary_down()));
    WINDOW.with(|w| w.borrow_mut().events.push(key_event(egui::Key::Escape, true, egui::Modifiers::NONE)));
    d.frames(36);
    assert_eq!(reply.try_recv().unwrap()["ok"], false);
    assert!(d.ok("ui.inspect", json!({}))["ui"]["settings"].is_null());
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    assert_eq!(WINDOW.with(|w| w.borrow().viewport.unwrap().0), child);
    let host = WindowHost::of(&d.harness.ctx);
    host.inject_release(child, None, Released::All);
    assert!(host.injected_idle(), "a closed Preferences window left a drag held");
}

#[cfg(target_os = "macos")]
#[test]
fn a_held_click_in_the_editor_can_end_while_preferences_is_open() {
    use craft::ui::runtime::windows::{Released, WindowHost};
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    d.ok("ui.click", json!({"x": 4, "y": 4, "hold": true}));
    assert!(d.harness.ctx.input(|i| i.pointer.primary_down()));
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    assert!(!d.elements("settings.cancel").is_empty());
    assert_eq!(d.call("ui.release", json!({"key": "A", "button": "left"}))["ok"], false);
    d.ok("ui.release", json!({"button": "left"}));
    let host = WindowHost::of(&d.harness.ctx);
    host.inject_release(egui::ViewportId::ROOT, None, Released::All);
    assert!(host.injected_idle(), "the editor still holds the click");
}

#[cfg(target_os = "macos")]
#[test]
fn a_release_in_preferences_ends_the_editors_file_hover() {
    use craft::ui::runtime::windows::WindowHost;
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    let host = WindowHost::of(&d.harness.ctx);
    let editor = egui::ViewportId::ROOT;
    let hover = json!({"paths": ["held.png"], "phase": "hover"});
    d.ok("ui.fileDrag", hover.clone());
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    assert!(!d.elements("settings.cancel").is_empty());
    assert_eq!(host.injected_files(editor).len(), 1);
    d.ok("ui.release", json!({"button": "left"}));
    assert_eq!(host.injected_files(editor).len(), 1, "a button release leaves the hover alone");
    d.ok("ui.release", json!({}));
    assert!(host.injected_files(editor).is_empty());
    d.ok("ui.fileDrag", hover);
    assert_eq!(host.injected_files(editor).len(), 1);
    d.ok("ui.release", json!({}));
    assert!(host.injected_files(editor).is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn a_completed_editor_drag_does_not_take_a_preferences_release() {
    use craft::ui::runtime::windows::{Released, WindowHost};
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    for hold in [true, false] {
        d.ok("ui.drag", json!({"from": {"x": 4, "y": 4}, "to": {"x": 12, "y": 4}, "steps": 2, "hold": hold}));
        assert_eq!(d.harness.ctx.input(|i| i.pointer.primary_down()), hold);
    }
    d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
    d.frames(4);
    let child = WINDOW.with(|w| w.borrow().viewport.unwrap().0);
    d.ok("ui.click", json!({"x": 8, "y": 8, "hold": true}));
    assert!(d.harness.ctx.input_for(child, |i| i.pointer.primary_down()));
    d.ok("ui.release", json!({"button": "left"}));
    let host = WindowHost::of(&d.harness.ctx);
    host.inject_release(child, None, Released::All);
    assert!(host.injected_idle(), "Preferences still holds the click after an earlier editor drag");
}

#[cfg(target_os = "macos")]
#[test]
fn control_reaches_preferences_in_its_own_window() {
    let mut d = Driver::new(5);
    d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    WINDOW.with(|w| w.borrow_mut().focused = true);
    for action in ["settings.cancel", "settings.ok", "Escape", "coordinates"] {
        assert!(!d.elements("panel.Timeline").is_empty(), "the editor is addressable before opening Preferences");
        d.ok("ui.menu.invoke", json!({"id": "app.settings.general"}));
        d.frames(4);
        assert!(d.ok("ui.inspect", json!({}))["ui"]["settings"].is_object());
        let (window, place) = WINDOW.with(|w| w.borrow().viewport.expect("Preferences window"));
        assert_ne!(window, egui::ViewportId::ROOT);
        let cancel = rect(&d.element("settings.cancel"));
        assert!(d.elements("panel.Timeline").is_empty(), "blocked editor rectangles are not Preferences coordinates");
        assert!(egui::Rect::from_min_size(egui::Pos2::ZERO, place.size()).contains_rect(cancel));
        if action == "coordinates" {
            d.ok("ui.click", json!({"x": cancel.center().x, "y": cancel.center().y}));
        } else if action == "Escape" {
            let (req, reply) = ControlRequest::new("ui.key", json!({"key": action}));
            d.tx.send(req).unwrap();
            assert!(d.ok("ui.inspect", json!({}))["ui"]["settings"].is_null(), "the next request sees the editor");
            assert_eq!(reply.try_recv().unwrap()["ok"], true);
        } else {
            d.ok("ui.click", json!({"id": action}));
        }
        d.frames(4);
        assert!(d.ok("ui.inspect", json!({}))["ui"]["settings"].is_null(), "{action}");
        assert!(d.elements("settings.cancel").is_empty());
    }
}

/// Route a native-window file session through the framework, not directly to the dock's
/// already-flattened fallback. Only drops over a Timeline track with the preference on place a clip.
#[test]
fn files_dropped_on_the_native_timeline_reach_the_track_once() {
    let dir = tempfile::tempdir().unwrap();
    for (panel, element, enabled, expected) in
        [("Timeline", "timeline.track.V1.target", true, 1), ("Timeline", "timeline.track.V1.target", false, 0), ("Info", "panel.Info", true, 0)]
    {
        let mut d = Driver::new(5);
        d.harness.state_mut().session.prefs.timeline.drop_import_to_timeline = enabled;
        d.float(panel, [900.0, 120.0, 680.0, 420.0]);
        let path = dir.path().join(format!("native_{panel}_{enabled}.png"));
        image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 140, 220, 255])).save(&path).unwrap();
        let before = d.app().session.project.items.len();
        d.drop_files_at(element, vec![path]);
        let clips: usize = d.app().session.active_sequence().unwrap().video_tracks.iter().map(|track| track.items.len()).sum();
        assert_eq!(d.app().session.project.items.len(), before + 1, "{panel}: one bin import");
        assert_eq!(clips, expected, "{panel}, preference {enabled}: {}", d.app().ui.status);
    }
}

/// A dropped project is handled through the normal root confirmation path, not
/// substituted while the native dock body is drawing the old project. Cancel
/// leaves that project dirty, and later passes must not replay the drop.
#[test]
fn a_native_timeline_project_drop_asks_before_replacing_a_dirty_project() {
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("current.fcproj");
    let other = dir.path().join("other.fcproj");
    let mut destination = Session::default();
    destination.execute("file.newProject", json!({"name": "Drop target"})).unwrap();
    destination.execute("file.saveAs", json!({"path": other})).unwrap();

    let mut d = Driver::new(5);
    d.harness.state_mut().session.prefs.timeline.drop_import_to_timeline = true;
    d.ok("engine.execute", json!({"command": "file.saveAs", "params": {"path": current}}));
    d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Unsaved bin"}}));
    assert!(d.app().session.is_dirty());

    d.float("Timeline", [900.0, 120.0, 680.0, 420.0]);
    d.drop_files_at("timeline.track.V1.target", vec![other.clone()]);
    let asks = |d: &mut Driver| d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|ds| ds.iter().any(|dialog| dialog["key"] == "openProject"));
    assert!(asks(&mut d), "the drop asks before replacing the project");
    assert_eq!(d.app().session.path.as_deref(), current.to_str());
    assert!(d.app().session.is_dirty());

    d.ok("ui.click", json!({"id": "openProject.cancel"}));
    d.frames(12);
    assert!(!asks(&mut d), "the consumed drop must not open a second prompt");
    assert_eq!(d.app().session.path.as_deref(), current.to_str());
    assert!(d.app().session.is_dirty());
}

/// An app-modal prompt (the Save changes? question of Quit or Open Project) blocks the panels in
/// native windows through the dialog host: a click in the window changes nothing while it is open.
#[test]
fn the_quit_prompt_blocks_native_windows() {
    let prompts: [(&str, fn(&mut Driver)); 2] = [
        ("quit", |d| {
            d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        }),
        ("open project", |d| {
            d.ok("ui.menu.invoke", json!({"id": "file.open"}));
        }),
    ];
    for (name, ask) in prompts {
        // File ▸ Open Project picks the project first; the prompt asks once one is chosen.
        let chosen = std::env::temp_dir().join(format!("fc-native-open-project-prompt-{}.fcproj", std::process::id()));
        let files = std::sync::Arc::new(craft::host::ScriptedFiles::answering([craft::host::Picked::Paths(vec![chosen])]));
        let mut d = Driver::with_files(5, files);
        d.float("Timeline", [900.0, 120.0, 680.0, 420.0]);
        d.ok("engine.execute", json!({"command": "sequence.addTracks", "params": {}}));
        assert!(d.app().session.is_dirty());
        ask(&mut d);
        d.frames(3);
        let open_dialogs = |d: &mut Driver| d.ok("ui.inspect", json!({}))["dialogs"].as_array().map_or(0, Vec::len);
        assert_eq!(open_dialogs(&mut d), 1, "{name}: the prompt asks first");
        let (playhead, selection, focused) = (d.app().session.playhead(), d.app().session.state.selection.clone(), d.app().ui.focused);
        let at = rect(&d.element("timeline.track.V1.target")).center();
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        WINDOW.with(|w| w.borrow_mut().focused = true);
        window_frame(&mut d, vec![egui::Event::PointerMoved(at)]);
        window_frame(&mut d, vec![button(true)]);
        window_frame(&mut d, vec![button(false)]);
        d.frames(3);
        assert_eq!(open_dialogs(&mut d), 1, "{name}: the prompt is still open");
        assert_eq!(
            (d.app().session.playhead(), d.app().session.state.selection.clone(), d.app().ui.focused),
            (playhead, selection, focused),
            "{name}: the native window took no input"
        );
    }
}

/// Files dropped on a panel in its own OS window import into the bin and place nothing, wherever
/// the Timeline preference points.
#[test]
fn files_dropped_on_native_windows_import_to_the_bin() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Driver::new(5);
    d.harness.state_mut().session.prefs.timeline.drop_import_to_timeline = true;
    d.float("Info", [900.0, 120.0, 680.0, 420.0]);
    let path = dir.path().join("native_import.png");
    image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 140, 220, 255])).save(&path).unwrap();
    let before = d.app().session.project.items.len();
    d.drop_files_at("panel.Info", vec![path]);
    let clips: usize = d.app().session.active_sequence().unwrap().video_tracks.iter().map(|track| track.items.len()).sum();
    assert_eq!(d.app().session.project.items.len(), before + 1, "one bin import");
    assert_eq!(clips, 0, "imported, not placed: {}", d.app().ui.status);
}

/// A Source Monitor drag in the main window reaches the Timeline in its own OS window, and drops
/// the clip there.
#[test]
fn a_source_drag_drops_on_a_timeline_in_its_own_window() {
    let mut d = Driver::new(5);
    let place = egui::pos2(900.0, 120.0);
    d.float("Timeline", [place.x, place.y, 680.0, 420.0]);
    let clips = |d: &Driver| d.app().session.active_sequence().map_or(0, |q| q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>());
    assert_eq!(clips(&d), 0);
    let row = d.element("timeline.track.V1.target");
    assert!(row["window"].is_u64(), "{row}");
    let panel = rect(&d.element("panel.Timeline"));
    // In the native window's coordinates, then on the desktop, where the main window's
    // content starts at the origin.
    let local = egui::pos2(panel.min.x + d.app().ui.timeline.header_w + 60.0, rect(&row).center().y);
    let to = place + local.to_vec2();
    let from = rect(&d.element("source.drag.video")).center();
    d.pointer(from, Some(true));
    d.pointer(from + egui::vec2(0.0, 9.0), None);
    d.pointer(to, None);
    d.pointer(to, None);
    d.pointer(to, Some(false));
    d.frames(3);
    assert_eq!(clips(&d), 1, "status: {}", d.app().ui.status);
}

/// A drag from a Source Monitor in its own OS window reaches the Timeline in the main window,
/// and drops the clip there (#4784).
#[test]
fn a_source_drag_from_its_own_window_drops_on_the_main_timeline() {
    drag_from_a_native_window_to_the_main_timeline("Source", "source.drag.video");
}

/// A drag from a Project panel in its own OS window reaches the Timeline in the main window,
/// and drops the clip there (#4784).
#[test]
fn a_project_item_drag_from_its_own_window_drops_on_the_main_timeline() {
    drag_from_a_native_window_to_the_main_timeline("Project", "project.item.5");
}

/// Float `panel` into its own OS window, drag the element `from` there onto V1 of the main
/// window's Timeline, and see one clip land.
fn drag_from_a_native_window_to_the_main_timeline(panel: &str, from: &str) {
    let mut d = Driver::new(5);
    // the clip at the top of the Project panel, not in a bin
    let root = d.app().session.project.root.id.0;
    d.ok("engine.execute", json!({"command": "project.moveToBin", "params": {"items": [5], "bin": root}}));
    let place = egui::pos2(900.0, 120.0);
    d.float(panel, [place.x, place.y, 680.0, 420.0]);
    let clips = |d: &Driver| d.app().session.active_sequence().map_or(0, |q| q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>());
    assert_eq!(clips(&d), 0);
    let handle = d.element(from);
    assert!(handle["window"].is_u64(), "the floated {panel} is in its own OS window: {handle}");
    let row = d.element("timeline.track.V1.target");
    assert!(row["window"].is_null(), "{row}");
    // In the native window's coordinates: the main window's content starts at the desktop
    // origin, so a main-window point is the desktop point less the native window's place.
    let from = rect(&handle).center();
    let to = egui::pos2(rect(&d.element("panel.Timeline")).min.x + d.app().ui.timeline.header_w + 60.0, rect(&row).center().y) - place.to_vec2();
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    WINDOW.with(|w| w.borrow_mut().focused = true);
    window_frame(&mut d, vec![egui::Event::PointerMoved(from)]);
    window_frame(&mut d, vec![button(from, true)]);
    window_frame(&mut d, vec![egui::Event::PointerMoved(from + egui::vec2(0.0, 9.0))]);
    window_frame(&mut d, vec![egui::Event::PointerMoved(to)]);
    window_frame(&mut d, vec![egui::Event::PointerMoved(to)]);
    window_frame(&mut d, vec![button(to, false)]);
    d.frames(3);
    assert_eq!(clips(&d), 1, "status: {}", d.app().ui.status);
}

/// The window's events for its next frame, and that frame.
fn window_frame(d: &mut Driver, events: Vec<egui::Event>) {
    WINDOW.with(|w| w.borrow_mut().events.extend(events));
    d.frames(1);
}

/// One frame whose window events the stand-in re-delivers on a discarded second pass (see
/// `WindowIo::replay_window_events`), so the dock forwards the same batch twice in one frame.
fn window_frame_replayed(d: &mut Driver, events: Vec<egui::Event>) {
    WINDOW.with(|w| {
        let mut w = w.borrow_mut();
        w.events.extend(events);
        w.replay_window_events = true;
    });
    d.frames(1);
}

fn key_event(key: egui::Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
}

fn click_in(d: &mut Driver, undock: bool, at: egui::Pos2) {
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    if undock {
        WINDOW.with(|w| w.borrow_mut().focused = true);
        window_frame(d, vec![egui::Event::PointerMoved(at)]);
        window_frame(d, vec![button(true)]);
        window_frame(d, vec![button(false)]);
    } else {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at));
        d.frames(1);
        d.harness.input_mut().events.push(button(true));
        d.frames(1);
        d.harness.input_mut().events.push(button(false));
        d.frames(1);
    }
    d.frames(2);
}

/// Presses or releases `key` in the main window, or in the floating one when `undock`;
/// a replayed press is forwarded again on the frame's second pass.
fn tap_key(d: &mut Driver, undock: bool, key: egui::Key, pressed: bool, replay: bool) {
    let event = key_event(key, pressed, egui::Modifiers::NONE);
    if undock && replay && pressed {
        window_frame_replayed(d, vec![event]);
    } else if undock {
        window_frame(d, vec![event]);
    } else {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
}

/// Taps `key` in the Timeline (in its own window when `undock`) and checks the effect of its one command.
/// A replayed press reaches the dock twice in its frame and must still run once.
fn assert_key(d: &mut Driver, undock: bool, key: egui::Key, replay: bool) {
    d.harness.state_mut().stop();
    let rate = d.app().session.sequence_rate();
    let middle = rate.tick_of(12);
    d.harness.state_mut().session.set_playhead(middle);
    d.frames(2);
    // K must stop a running playback, so it has one to stop.
    if key == egui::Key::K {
        d.harness.state_mut().play(1.0);
    }
    let playing = d.app().playback.playing;
    let before = d.app().session.playhead();
    tap_key(d, undock, key, true, replay);
    // The press queues its command in the pass; the app drains it at the next frame's input hook.
    d.frames(1);
    let (after_playing, speed) = (d.app().playback.playing, d.app().playback.speed);
    let after = d.app().session.playhead();
    tap_key(d, undock, key, false, false);
    d.frames(2);
    match key {
        egui::Key::J => assert_eq!(speed, -1.0, "J shuttles left"),
        egui::Key::K => assert!(!after_playing, "K stops playback"),
        egui::Key::L => assert_eq!(speed, 1.0, "L shuttles right"),
        egui::Key::Space => assert_eq!(after_playing, !playing, "Space toggles playback once"),
        egui::Key::ArrowLeft => assert_eq!(after.0, before.0 - rate.frame_duration().0, "Left steps back exactly one frame"),
        egui::Key::ArrowRight => assert_eq!(after.0, before.0 + rate.frame_duration().0, "Right steps forward exactly one frame"),
        _ => unreachable!(),
    }
}

/// Keys pressed in a floating Timeline run their commands, once: the dock hands over the keys
/// nothing in the window took, and the app runs them as the main window's. Docked before
/// undocking, floating and after redocking behave alike; a text field keeps its own keys.
#[test]
fn floating_timeline_keys_run_their_commands_once() {
    let keys = [egui::Key::J, egui::Key::K, egui::Key::L, egui::Key::Space, egui::Key::ArrowLeft, egui::Key::ArrowRight];
    let mut d = Driver::new(5);
    d.open_demo_sequence();
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(2);
    for key in keys {
        assert_key(&mut d, false, key, false);
    }
    d.float("Timeline", [900.0, 120.0, 680.0, 420.0]);
    // A press in the tracks focuses the floating Timeline. The window leaves the arrow keys over
    // (nothing there takes them); they must still step the playhead.
    let tracks = rect(&d.element("timeline.tracks")).center();
    click_in(&mut d, true, tracks);
    for key in keys {
        assert_key(&mut d, true, key, false);
    }
    // The same press forwarded again on the discarded second pass of its frame (Space would
    // toggle twice, an arrow step twice) still runs its command once.
    for key in [egui::Key::Space, egui::Key::ArrowRight] {
        assert_key(&mut d, true, key, true);
    }
    d.ok("ui.menu.invoke", json!({"id": "window.panel.dock", "params": {"panel": "Timeline"}}));
    d.frames(4);
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(2);
    for key in keys {
        assert_key(&mut d, false, key, false);
    }
    // A text field in a floating panel keeps its keys: typing never toggles a shortcut.
    d.float("Project", [900.0, 120.0, 680.0, 420.0]);
    d.frames(3);
    let search = rect(&d.element("project.search")).center();
    click_in(&mut d, true, search);
    let snap = d.app().session.state.snapping;
    window_frame(&mut d, vec![key_event(egui::Key::S, true, egui::Modifiers::NONE)]);
    window_frame(&mut d, vec![egui::Event::Text("s".to_owned())]);
    window_frame(&mut d, vec![key_event(egui::Key::S, false, egui::Modifiers::NONE)]);
    d.frames(2);
    assert_eq!(d.element("project.search")["value"], json!("s"), "the floating search field typed the key");
    assert_eq!(d.app().session.state.snapping, snap, "S is not a shortcut while a text field has the keys");
}

/// `ui.screenshot {panel}` of a panel floated into its own OS window finds the panel there, as `ui.elements` does,
/// rather than refusing it for not being in the main window.
#[test]
fn a_screenshot_names_a_panel_in_its_own_window() {
    let mut d = Driver::new(5);
    d.float("Info", [900.0, 120.0, 680.0, 420.0]);
    assert!(d.element("panel.Info")["window"].is_u64(), "the Info panel is in its own window");
    let (req, reply) = ControlRequest::new("ui.screenshot", json!({"panel": "Info"}));
    d.tx.send(req).unwrap();
    for _ in 0..30 {
        d.frames(1);
        if let Ok(v) = reply.try_recv() {
            let error = v["error"].as_str().unwrap_or_default();
            assert!(!error.contains("no element"), "the floating panel is found: {v}");
            return;
        }
    }
}

/// A slow scrub of a value in Effect Controls is one undo step while the Program monitor or
/// Properties is in its own OS window: those panels draw Effect Controls' values with the button
/// up in their window, which once made each change of the drag its own step (#4577).
#[test]
fn a_scrub_in_effect_controls_is_one_undo_step_beside_a_floating_panel() {
    for panel in ["Program", "Properties"] {
        let mut d = Driver::new(5);
        let main = d
            .app()
            .session
            .project
            .items
            .values()
            .find(|item| matches!(item.kind, filmcraft_project::ItemKind::Sequence(_)) && item.duration().0 > 0)
            .map(|item| item.id.0)
            .expect("the demo sequence");
        d.ok("engine.execute", json!({"command": "sequence.open", "params": {"item": main}}));
        let seq = d.ok("engine.execute", json!({"command": "sequence.inspect", "params": {}}));
        let clip = seq["video"][0]["items"][0]["clip"].as_u64().unwrap();
        d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip]}}));
        d.float(panel, [1000.0, 500.0, 400.0, 300.0]);
        assert!(d.element(&format!("panel.{panel}"))["window"].is_u64(), "{panel} is in its own OS window");
        d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
        d.frames(3);
        let scale = |d: &Driver| {
            let s = &d.app().session;
            let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
            it.effect("motion").unwrap().param("scale").unwrap().f64_at(it.source_time_at(s.playhead()))
        };
        assert_eq!(scale(&d), 100.0);
        // press on the Scale value, 40 small moves, release
        let from = rect(&d.element("effectControls.motion.scale")).center();
        let undo = d.app().session.history.undo.len();
        d.pointer(from, Some(true));
        let mut to = from;
        for i in 1..=40 {
            to = from + egui::vec2(i as f32 * 1.5, 0.0);
            d.pointer(to, None);
        }
        d.pointer(to, Some(false));
        d.frames(3);
        assert!(scale(&d) > 100.0, "the scrub changed Scale ({panel} floating)");
        assert_eq!(d.app().session.history.undo.len(), undo + 1, "the whole scrub is one undo step ({panel} floating)");
        d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
        assert_eq!(scale(&d), 100.0, "one undo brings back the value from before the press ({panel} floating)");
    }
}
