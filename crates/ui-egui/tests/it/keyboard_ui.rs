//! Keyboard parity (M3.12): every Premiere-table entry names a real command, and a few of the keys pressed headlessly
//! reach the commands the framework fires.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_engine::Session;
use filmcraft_engine::shortcut_presets as presets;
use filmcraft_engine::shortcuts::Shortcuts;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn new() -> Self {
        Self::with_session(demo_session())
    }

    fn with_session(s: Session) -> Self {
        Self::with_app(s, |app| app)
    }

    /// The app on `s`, with `prepare` run on it before its first frame, as `main.rs` prepares a launch.
    fn with_app(s: Session, prepare: impl FnOnce(FilmcraftApp) -> FilmcraftApp) -> Self {
        let (tx, rx) = channel();
        let app = prepare(FilmcraftApp::new(s, &egui::Context::default()).with_control(rx));
        let harness = build(builder(), app);
        start(Driver { harness, tx })
    }

    /// The demo with a host file service whose picks stay open until `ui.pick` answers them, as a user with the file
    /// dialog on screen.
    fn picking() -> Self {
        Self::picking_on(demo_session())
    }

    /// [`Self::picking`] on `s`.
    fn picking_on(s: Session) -> Self {
        use craft::host::ScriptedFiles;
        use craft::window::system::NoWindows;
        use filmcraft_ui_egui::framework::{HostServices, install_headless_with};
        let (tx, rx) = channel();
        let services = HostServices { files: std::sync::Arc::new(ScriptedFiles::held()), ..HostServices::headless() };
        let harness = builder().build_eframe(move |cc| {
            install_headless_with(&cc.egui_ctx, std::sync::Arc::new(NoWindows), services);
            FilmcraftApp::new(s, &cc.egui_ctx).with_control(rx)
        });
        start(Driver { harness, tx })
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
        self.frames(2);
    }

    fn app(&self) -> &FilmcraftApp {
        self.harness.state()
    }

    /// Whether a text of the window has `text` in it.
    fn shows(&self, text: &str) -> bool {
        use egui_kittest::kittest::{By, Queryable as _};
        let has = |words: Option<String>| words.is_some_and(|words| words.contains(text));
        self.harness.query_all(By::new().predicate(|a| has(a.value()) || has(a.label()))).next().is_some()
    }

    /// The screen point `{x, y}` on clip `clip` in the Timeline.
    fn clip_point(&mut self, clip: u64) -> Value {
        self.ok("ui.timeline.locate", json!({"clip": clip}))
    }
}

#[test]
fn premiere_table_has_no_dangling_ids_or_new_conflicts() {
    use craft::ui::runtime::commands::{CommandRef, CommandSet as _};
    let ui: Vec<String> = filmcraft_ui_egui::menus::external_commands().into_iter().map(|c| c.id).collect();
    // The engine's commands, the app's UI commands, and the framework's command sets the panels take (the bins' zoom keys).
    let known = |id: &str| {
        filmcraft_engine::find_command(id).is_some()
            || ui.iter().any(|u| u == id)
            || craft::browse::ui::bin::MediaBinCommand::from_ref(&CommandRef::new(id)).is_some()
    };
    for (id, keys, panel) in presets::premiere() {
        assert!(known(id), "Premiere table: `{id}` ({keys} {panel}) is not a command");
    }
    for (id, keys, panel) in presets::RESOLVE {
        assert!(known(id), "Edit table: `{id}` ({keys} {panel}) is not a command");
    }
    for (id, _, _) in presets::FILMCRAFT_PANEL.iter().chain(presets::PREMIERE_PANEL) {
        assert!(known(id), "panel table: `{id}` is not a command");
    }
}

/// The tool commands arrive from the frontend after the engine has built its preset catalog.
#[test]
fn edit_preset_routes_tools_after_frontend_registration() {
    use filmcraft_ui_egui::state::Tool;
    let mut d = Driver::new();
    d.exec("shortcuts.loadPreset", json!({"name": filmcraft_engine::shortcuts::RESOLVE_PRESET}));
    d.focus("Timeline");
    for (key, tool) in [("B", Tool::Razor), ("T", Tool::Ripple), ("A", Tool::Selection)] {
        d.key(key);
        assert_eq!(d.app().ui.tool, tool, "{key}");
    }
    d.exec("shortcuts.loadPreset", json!({"name": filmcraft_engine::shortcuts::DEFAULT_PRESET}));
    d.key("B");
    assert_eq!(d.app().ui.tool, Tool::Ripple);
}

#[test]
fn edit_preset_zooms_without_changing_video_track_height() {
    let mut d = Driver::new();
    d.exec("shortcuts.loadPreset", json!({"name": filmcraft_engine::shortcuts::RESOLVE_PRESET}));
    d.focus("Timeline");
    let before = d.app().ui.timeline.time.points_per_second;
    let height = d.app().ui.timeline.video_track_h;
    d.key("Cmd+=");
    let zoomed = d.app().ui.timeline.time.points_per_second;
    assert!(zoomed > before);
    assert_eq!(d.app().ui.timeline.video_track_h, height);
    d.key("Cmd+-");
    assert!(d.app().ui.timeline.time.points_per_second < zoomed);
    assert_eq!(d.app().ui.timeline.video_track_h, height);
}

#[test]
fn export_select_all_leaves_the_hidden_timeline_alone() {
    use filmcraft_ui_egui::state::Mode;

    let mut d = Driver::new();
    d.exec("file.newSequence", json!({"fps":30,"video":1,"audio":1}));
    let item = d.exec("file.newColorMatte", json!({"seconds":1,"color":"#408080"}))["item"].clone();
    for second in 0..3 {
        d.exec("timeline.place", json!({"item":item,"track":"V1","seconds":second}));
    }
    let selected = d.app().session.active_sequence().unwrap().video_tracks[0].items[1].id;
    d.exec("timeline.select", json!({"clips":[selected.0]}));
    d.focus("Timeline");
    d.key("Cmd+M");
    assert_eq!(d.app().ui.mode, Mode::Export);
    assert_eq!(d.app().session.state.selection, vec![selected]);
    d.key("Cmd+A");
    assert_eq!(d.app().session.state.selection, vec![selected]);

    d.click("export.fileName");
    d.key("Cmd+A");
    d.ok("ui.type", json!({"text":"New name"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.file_name, "New name");
    d.click("header.mode.edit");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert_eq!(d.app().session.state.selection, vec![selected]);
    d.key("Cmd+A");
    assert_eq!(d.app().session.state.selection.len(), 3);
}

#[test]
fn edit_preset_routes_timeline_delete_keys_and_undo() {
    let mut d = Driver::new();
    d.exec("shortcuts.loadPreset", json!({"name":filmcraft_engine::shortcuts::RESOLVE_PRESET}));
    d.exec("file.newSequence", json!({"fps":25,"video":1,"audio":0}));
    let item = d.exec("file.newColorMatte", json!({"seconds":1,"color":"#408080"}))["item"].clone();
    for second in 0..3 {
        d.exec("timeline.place", json!({"item":item,"track":"V1","seconds":second}));
    }
    let clips = |d: &Driver| d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| (c.id.0, c.start)).collect::<Vec<_>>();
    let before = clips(&d);
    assert_eq!(before.len(), 3);
    for (key, last) in [("Backspace", before[2].1), ("Delete", before[1].1)] {
        d.exec("timeline.select", json!({"clips":[before[1].0]}));
        d.focus("Timeline");
        d.key(key);
        assert_eq!(clips(&d), [before[0], (before[2].0, last)], "{key}");
        d.key("Cmd+Z");
        assert_eq!(clips(&d), before);
    }
}

/// Picks `path` through the open Keyboard Shortcuts dialog's Import: the item opens the host's file pick, which
/// `ui.pick` answers. The Import item has no documented id, so it is found by its label.
fn import_through_the_dialog(d: &mut Driver, path: &std::path::Path) {
    let found = d.ok("ui.elements", json!({"prefix": "shortcuts."}));
    let import = found.as_array().unwrap().iter().find(|e| e.to_string().contains("Import")).unwrap_or_else(|| panic!("no Import item: {found}"))["id"].clone();
    d.ok("ui.click", json!({"id": import}));
    d.frames(2);
    d.ok("ui.pick", json!({"files": [path.to_string_lossy()]}));
    d.frames(4);
}

/// A preset file an earlier FilmCraft wrote, picked through the dialog's Import, becomes a set of the dialog whose keys
/// OK puts in force; a Premiere `.kys` shows the engine's message and changes no binding (#2489).
#[test]
fn importing_an_old_preset_and_a_premiere_file_through_the_dialog() {
    let mut d = Driver::picking();
    let dir = std::env::temp_dir().join(format!("filmcraft-keyboard-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // An earlier version's preset: the whole set of bindings, here Add Edit alone on a key it does not have today.
    let old = dir.join("Old Set.json");
    let preset = json!({"format": "filmcraft-keyboard-shortcuts", "name": "Old Set", "bindings": [{"command": "sequence.addEdit", "keys": "Cmd+Alt+F9"}]});
    std::fs::write(&old, preset.to_string()).unwrap();
    let keys = craft::keymap::Trigger::parse("Cmd+Alt+F9").unwrap().portable();
    assert_ne!(d.app().session.shortcuts.primary("sequence.addEdit"), Some(keys.clone()));
    d.ok("ui.menu.invoke", json!({"id": "help.shortcuts"}));
    d.frames(3);
    import_through_the_dialog(&mut d, &old);
    d.ok("ui.click", json!({"id": "shortcuts.ok"}));
    d.frames(3);
    assert_eq!(d.app().session.shortcuts.primary("sequence.addEdit"), Some(keys), "the old preset's keys are in force");

    // A Premiere file is no shortcut set.
    let kys = dir.join("premiere.kys");
    std::fs::write(&kys, b"<not a shortcut set>").unwrap();
    let before = d.app().session.shortcuts.revision();
    d.ok("ui.menu.invoke", json!({"id": "help.shortcuts"}));
    d.frames(3);
    import_through_the_dialog(&mut d, &kys);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(d.app().session.shortcuts.revision(), before, "a file that is no shortcut set changes nothing");
}

/// The demo with the shortcuts as on Windows, whichever system the tests run on, and its data in `dir`.
fn windows_session(dir: &std::path::Path) -> Session {
    let mut s = demo_session();
    s.shortcuts = Shortcuts::for_platform(craft::keymap::Platform::Windows);
    s.shortcuts.set_dir(dir);
    s
}

/// A preset file an earlier FilmCraft wrote, named `name`: Range Marker's and Export's keys are one key off macOS.
fn old_preset(name: &str) -> String {
    json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": name, "modified": true,
        "bindings": [{"command": "markers.addRangeInOut", "keys": "Ctrl+M"}, {"command": "mode.export", "keys": "Cmd+M"}]})
    .to_string()
}

/// What the app says about [`old_preset`]'s key, after the set's name.
fn lost_key() -> String {
    let keys = craft::keymap::Trigger::parse("Ctrl+M").unwrap().display(craft::keymap::Platform::current());
    format!(": {keys} now runs Export, not Add Range Marker")
}

/// #1737: an earlier version's shortcut file has Range Marker on Export's key. The app starts with the key on Export
/// and says in a notice which command lost it; closing the notice ends it, and the next start has nothing to say.
#[test]
fn a_key_taken_out_of_an_old_shortcut_file_is_told_once() {
    let dir = std::env::temp_dir().join(format!("filmcraft-keyboard-notice-{}", std::process::id()));
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("active.json"), old_preset("FilmCraft Default")).unwrap();
    let notices = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "shortcuts.notice"})).as_array().unwrap().len();

    let mut d = Driver::picking_on(windows_session(&dir));
    assert!(notices(&mut d) > 0, "the notice is up");
    assert!(d.shows(&lost_key()), "and names the key and both commands");
    assert!(d.app().session.shortcuts.for_command("markers.addRangeInOut").is_empty());
    d.ok("ui.click", json!({"id": "shortcuts.notice.close"}));
    d.frames(6);
    assert_eq!(notices(&mut d), 0, "closed");

    let mut again = Driver::picking_on(windows_session(&dir));
    assert_eq!(notices(&mut again), 0, "told once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The dialog's Import of such a file says the same in the dialog, OK puts the set in force without the key, and Cancel
/// leaves no set and no notice behind.
#[test]
fn importing_a_set_with_exports_key_twice_says_which_command_lost_it() {
    let dir = std::env::temp_dir().join(format!("filmcraft-keyboard-import-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("old.json");
    std::fs::write(&file, old_preset("Old Set")).unwrap();
    let mut d = Driver::picking_on(windows_session(&dir));
    for end in ["shortcuts.cancel", "shortcuts.ok"] {
        d.ok("ui.menu.invoke", json!({"id": "help.shortcuts"}));
        d.frames(3);
        import_through_the_dialog(&mut d, &file);
        assert!(d.shows(&format!("Old Set{}", lost_key())), "the dialog says which command lost the key");
        d.ok("ui.click", json!({"id": end}));
        d.frames(3);
        let sets = d.exec("shortcuts.presets", json!({}))["custom"].to_string();
        assert_eq!(sets.contains("Old Set"), end == "shortcuts.ok", "{end}: {sets}");
        assert_eq!(d.ok("ui.elements", json!({"prefix": "shortcuts.notice"})), json!([]), "{end}: told in the dialog only");
    }
    assert!(d.app().session.shortcuts.for_command("markers.addRangeInOut").is_empty());
    assert_eq!(d.app().session.shortcuts.for_command("mode.export").len(), 1);

    // "Old Set" is taken now: the dialog stores the file's set as "Old Set 2" and the message names that one.
    d.ok("ui.menu.invoke", json!({"id": "help.shortcuts"}));
    d.frames(3);
    import_through_the_dialog(&mut d, &file);
    assert!(d.shows(&format!("Old Set 2{}", lost_key())), "the message names the set the dialog stores");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The step keys reach the playhead of a sequence a launch opened, and from wherever a click left the focus. A
/// launch left nothing focused, where the runtime takes a plain arrow for the window and drops it, so a step after
/// Space or a pointer press on Play (which takes no focus) did nothing and playback ran on: the Timeline now takes
/// the keys (`focus_panel`). With the transport bar focused (Tab reaches it) its roving group took Left and Right
/// as moves along its buttons. A click on a sequence tab focused the tab, which took them as moves along the strip.
/// (A click on a clip is not here: craft-timeline's clip part declares the arrows as nudges the lane never reads,
/// which no app binding can free.)
#[test]
fn the_step_keys_step_in_the_timeline_a_launch_focused_from_the_transport_bar_and_after_a_tab_click() {
    // The Timeline is given the keys before the first frame, as a launch that opened a sequence gives them: the
    // dock cannot place the focus until the Timeline's body is drawn with its stops, a few passes in.
    let mut d = Driver::with_app(demo_session(), |mut app| {
        app.focus_panel(filmcraft_ui_egui::dock::PanelKind::Timeline);
        app
    });
    let rate = d.app().session.sequence_rate();
    let frame = |d: &mut Driver| rate.frame_at(d.app().session.playhead());
    let focus = |d: &mut Driver| d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    let tab = format!("timeline.tab.{}", d.exec("sequence.inspect", json!({}))["id"].as_u64().unwrap());
    // A pointer press on a point of the element, as a user's click is (`ui.click {id}` alone is the node's own action).
    let press = |d: &mut Driver, id: &str, fx: f64, fy: f64| {
        d.ok("ui.click", json!({"id": id, "fx": fx, "fy": fy}));
        d.frames(2);
    };
    // Playing with Right while it runs stops playback where the step landed, past where it began, and the keys
    // step from there; a frame step while stopped lands on the next frame exactly.
    let steps_and_stops = |d: &mut Driver, from: i64| {
        assert!(d.app().playback.playing, "playback runs before the step (focus {})", focus(d));
        d.key("Right");
        assert!(!d.app().playback.playing, "Right stops playback (focus {})", focus(d));
        let landed = frame(d);
        assert!(landed > from, "Right stepped forward from where playback got to: frame {landed}");
        d.key("Left");
        assert_eq!(frame(d), landed - 1, "Left steps one frame back");
        d.key("Right");
        assert_eq!(frame(d), landed, "Right steps one frame forward");
        d.key("Shift+Right");
        assert_eq!(frame(d), landed + i64::from(d.app().session.prefs.playback.step_many_frames));
    };
    // The Timeline has the keys from the launch; a pointer press on Play takes no focus, so it keeps them.
    let timeline = focus(&mut d);
    assert_eq!(timeline["label"], json!("Timeline"), "the Timeline's body has the focus from the launch: {timeline}");
    d.exec("playhead.set", json!({"time": rate.tick_of(24).0}));
    press(&mut d, "program.transport.playback.toggle", 0.5, 0.5);
    assert_eq!(focus(&mut d), timeline, "the pointer press on Play moved no focus");
    steps_and_stops(&mut d, 24);
    // The transport bar focused: the node's own action focuses Play as Tab does, and the keys move no focus along the bar.
    let from = frame(&mut d);
    d.click("program.transport.playback.toggle");
    assert_eq!(focus(&mut d)["elementIds"][0], json!("program.transport.playback.toggle"), "Play has the focus");
    steps_and_stops(&mut d, from);
    assert_eq!(focus(&mut d)["elementIds"][0], json!("program.transport.playback.toggle"), "the keys moved no focus along the bar");
    // A pointer press on the sequence's tab gives the Timeline the keys, not the tab, and Right steps.
    press(&mut d, &tab, 0.5, 0.5);
    assert_eq!(focus(&mut d)["label"], json!("Timeline"), "the tab click moved the focus into the Timeline");
    d.exec("playhead.set", json!({"time": rate.tick_of(24).0}));
    d.key("Right");
    assert_eq!(frame(&mut d), 25, "Right steps after a click on {tab}");
}

/// A clip opened in the Source monitor (a double-click in the Project panel) puts the focus on the monitor's
/// picture, a canvas that takes the plain and Shift arrows as nudges of its content: the step keys did nothing there
/// and Space played on. The picture now runs what the keymap binds an unused arrow to in its panel: Right steps the
/// Source clip a frame, Shift+Left steps it back the "step many" count, and Up (Go to Previous Edit Point,
/// application-wide) still reaches the sequence.
#[test]
fn the_step_keys_step_the_clip_the_source_monitors_picture_shows() {
    let mut d = Driver::new();
    let item = d.app().session.project.items.values().find(|i| matches!(i.kind, filmcraft_project::ItemKind::Media(_))).unwrap().id.0;
    d.exec("source.open", json!({"item": item}));
    d.frames(3);
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    assert_eq!(focus["label"], json!("Picture"), "the Source monitor's picture has the focus: {focus}");
    let rate = filmcraft_engine::clip_ops::source_view(&d.app().session, filmcraft_project::ItemId(item)).unwrap().rate;
    assert_eq!(d.app().session.state.source_playhead, filmcraft_time::Tick::ZERO);
    d.key("Right");
    assert_eq!(d.app().session.state.source_playhead, rate.tick_of(1), "Right steps the Source clip a frame");
    d.key("Right");
    d.key("Shift+Left");
    let many = i64::from(d.app().session.prefs.playback.step_many_frames);
    assert_eq!(d.app().session.state.source_playhead, rate.tick_of((2 - many).max(0)), "Shift+Left steps back the step-many count");
    assert_eq!(d.ok("ui.inspect", json!({}))["keyboardFocus"]["label"], json!("Picture"), "the keys moved no focus");
}

#[test]
fn new_keys_work_in_the_app() {
    let mut d = Driver::new();
    let seq = d.exec("sequence.inspect", json!({}));
    let v1 = seq["video"][0]["items"].as_array().unwrap().clone();
    let second = &v1[1];
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    let start_of = |d: &mut Driver| {
        d.exec("sequence.inspect", json!({}))["video"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["clip"].as_u64() == Some(clip))
            .map(|i| i["start"].as_i64().unwrap())
            .unwrap()
    };

    // D selects the clip at the playhead
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip), "D selects the clip under the playhead");

    // Cmd+Right (Timeline scope): nudge one frame right; Cmd+Z undoes it
    d.key("Cmd+Right");
    let rate = d.app().session.sequence_rate();
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0);
    d.key("Cmd+Z");
    assert_eq!(start_of(&mut d), start, "undo puts the clip back");

    // Shift+` maximizes the focused frame, again restores it
    d.key("Shift+`");
    assert_eq!(d.app().ui.keys.maximized, Some(filmcraft_ui_egui::dock::PanelKind::Timeline));
    let r = d.ok("ui.elements", json!({"prefix": "panel."}));
    let frames: Vec<&Value> = r.as_array().unwrap().iter().filter(|e| e["id"].as_str().is_some_and(|i| !i["panel.".len()..].contains('.'))).collect();
    assert_eq!(frames.len(), 1, "only the maximized panel is laid out: {r}");
    d.key("Shift+`");
    assert_eq!(d.app().ui.keys.maximized, None);

    // Project scope: Down moves the selection
    d.focus("Project");
    // in List view Down always has a next row (Icon view moves by grid row): open the first bin in place
    d.exec("project.view.set", json!({"view": "list"}));
    let bin = d.app().session.project.root.children.iter().find_map(|e| if let filmcraft_project::BinEntry::Bin(b) = e { Some(b.id.0) } else { None }).unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.frames(3);
    // the keys go to the bin that holds the keyboard focus: a click on one of its rows puts it there
    let card = d.ids("project.item.").into_iter().find(|id| id.split('.').count() == 3).expect("a row in the opened bin");
    d.ok("ui.click", json!({"id": card}));
    d.frames(2);
    d.exec("project.select", json!({"items": []}));
    d.key("Down");
    assert_eq!(d.app().session.state.project_selection.len(), 1);
    let first = d.app().session.state.project_selection[0];
    d.key("Down");
    assert_ne!(d.app().session.state.project_selection[0], first);
}

/// Maximize Frame Under Cursor matches the pointer only against the panels of the window
/// holding it: a panel floated into its own OS window has that window's coordinates, which
/// overlap the main window's.
#[test]
fn maximize_under_cursor_ignores_native_window_rects() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::new();
    // A stand-in for OS windows: each native viewport runs its own frame, with no input. As under egui-winit, the
    // main window's input then lists every open window (`opened`), which the framework keeps per-window records by.
    let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(egui::ViewportId, egui::ViewportInfo)>::new()));
    let record = opened.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let size = viewport.builder.inner_size.unwrap_or(egui::vec2(400.0, 300.0));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        let info = egui::ViewportInfo { inner_rect: Some(screen), ..Default::default() };
        let id = viewport.ids.this;
        if let Ok(mut opened) = record.lock()
            && !opened.iter().any(|(open, _)| *open == id)
        {
            opened.push((id, info.clone()));
        }
        let input = egui::RawInput { viewport_id: id, viewports: std::iter::once((id, info)).collect(), screen_rect: Some(screen), ..Default::default() };
        ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui)).textures_delta.clear();
    });
    d.harness.ctx.set_embed_viewports(false);
    // The main window reports its outer rect, as under X11: without a display variable craft-ui
    // otherwise takes the session for Wayland and keeps floating windows in-window.
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().outer_rect =
        Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0)));
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "Info", "rect": [0, 0, 700, 500]}}));
    d.frames(4);
    let windows = opened.lock().map(|opened| opened.clone()).unwrap_or_default();
    assert!(!windows.is_empty(), "the floated panel opened its own OS window");
    d.harness.input_mut().viewports.extend(windows);
    d.frames(2);
    let elements = d.ok("ui.elements", json!({"prefix": "panel."}));
    let elements = elements.as_array().unwrap();
    let rect = |e: &Value| {
        let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
    };
    let floated = elements.iter().find(|e| e["id"] == "panel.Info").unwrap();
    assert!(floated["window"].is_u64(), "the native window's body carries its window: {floated}");
    let (under, pos) = elements
        .iter()
        .filter(|e| e["window"].is_null())
        .find_map(|e| {
            let panel = PanelKind::from_name(e["id"].as_str()?.strip_prefix("panel.")?)?;
            let overlap = rect(e).intersect(rect(floated));
            overlap.is_positive().then(|| (panel, overlap.center()))
        })
        .expect("a main-window panel overlaps the native window's body rect");
    d.harness.event(egui::Event::PointerMoved(pos));
    d.key("`");
    assert_eq!(d.app().ui.keys.maximized, Some(under));
}

/// Select Next / Previous Panel skip the narrow Tools and Audio Meters strips.
#[test]
fn panel_cycling_skips_tools_and_audio_meters() {
    use filmcraft_ui_egui::dock::{LayoutExt as _, PanelKind};
    let mut d = Driver::new();
    let shown = d.app().ui.dock.visible_panels();
    assert!(shown.contains(&PanelKind::Tools) && shown.contains(&PanelKind::AudioMeters), "{shown:?}");
    for key in ["Ctrl+Shift+.", "Ctrl+Shift+,"] {
        let mut seen = Vec::new();
        for _ in 0..shown.len() * 2 {
            d.key(key);
            seen.push(d.app().ui.focused);
        }
        assert!(!seen.contains(&PanelKind::Tools) && !seen.contains(&PanelKind::AudioMeters), "{key}: {seen:?}");
        assert!(seen.len() > 1 && seen.iter().any(|p| *p != seen[0]), "{key} cycles: {seen:?}");
    }
}

/// Show/Hide Tracks from another panel brings the Audio Track Mixer forward and opens its dialog; Meter Input(s) Only
/// is a toggle command.
#[test]
fn audio_track_mixer_keys_open_show_hide_and_toggle_meter_input_only() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.focus("Timeline");
    let dialog = |d: &mut Driver| !d.ok("ui.elements", json!({"prefix": "mixer.showHide.A1"})).as_array().unwrap().is_empty();
    assert!(!dialog(&mut d));
    let r = d.ok("ui.menu.invoke", json!({"id": "mixer.showHideTracks"}));
    assert_eq!(r["dialog"], "showHideTracks", "the reply names what opened, as it always has: {r}");
    d.frames(2);
    assert!(dialog(&mut d), "mixer.showHideTracks opens the dialog");
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::AudioTrackMixer);
    d.ok("ui.click", json!({"id": "mixer.showHide.ok"}));
    d.frames(2);
    assert!(!dialog(&mut d), "OK closes it");
    assert!(!d.app().ui.mixer_meter_input_only);
    let r = d.ok("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": {"on": true}}));
    assert_eq!(r, json!({"meterInputOnly": true}));
    assert!(d.app().ui.mixer_meter_input_only);
}

/// The Audio Track Mixer's menu button keeps production's key, `mixer.menu`: a click on it opens the menu, whose rows
/// are keyed under it.
#[test]
fn the_mixer_menu_opens_by_productions_key() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"workspace": "Audio"}));
    d.frames(2);
    let rows = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": "mixer.menu."})).as_array().map_or(0, Vec::len);
    assert_eq!(rows(&mut d), 0, "the menu starts closed");
    d.click("mixer.menu");
    d.frames(2);
    assert!(rows(&mut d) > 0, "mixer.menu opens the mixer's menu");
}

/// `mixer.meterInputOnly` refuses parameters that are not an object and leaves the option as it
/// was; null parameters toggle it.
#[test]
fn meter_input_only_refuses_parameters_that_are_not_an_object() {
    let mut d = Driver::new();
    assert!(!d.app().ui.mixer_meter_input_only);
    for params in [json!(true), json!(1), json!("on"), json!([true])] {
        let (req, reply) = ControlRequest::new("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": params}));
        d.tx.send(req).unwrap();
        d.frames(3);
        let response = reply.try_recv().expect("the command is answered");
        assert_eq!(response["ok"], false, "{params}: {response}");
        assert!(!d.app().ui.mixer_meter_input_only, "{params} leaves Meter Input(s) Only off");
    }
    let r = d.ok("ui.menu.invoke", json!({"id": "mixer.meterInputOnly", "params": null}));
    assert_eq!(r, json!({"meterInputOnly": true}));
}

/// Off macOS the menus show `Ctrl+…`, so that is what agents send: a `Ctrl` chord through
/// `ui.key` must act like the physical key, which egui-winit reports as `ctrl` + `command`.
/// Bindings are written `Cmd+…`, so this failed to match (#245).
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_chords_fire_shortcuts_off_macos() {
    let mut d = Driver::new();
    let seq = d.exec("sequence.inspect", json!({}));
    let second = &seq["video"][0]["items"].as_array().unwrap()[1];
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    let start_of = |d: &mut Driver| {
        d.exec("sequence.inspect", json!({}))["video"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["clip"].as_u64() == Some(clip))
            .map(|i| i["start"].as_i64().unwrap())
            .unwrap()
    };
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip));
    let rate = d.app().session.sequence_rate();
    d.key("Ctrl+Right");
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0, "Ctrl+Right nudges");
    // the same chord spelt with the modifier flag
    d.ok("ui.key", json!({"key": "Z", "ctrl": true}));
    d.frames(3);
    assert_eq!(start_of(&mut d), start, "`ctrl: true` undoes");
    d.ok("ui.key", json!({"key": "Right", "ctrl": true}));
    d.frames(3);
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0, "`ctrl: true` nudges");
    // and the bare key does not undo
    d.key("Z");
    assert_eq!(start_of(&mut d), start + rate.tick_of(1).0);
}

#[test]
fn delete_key_clears_the_selected_timeline_clip() {
    // #243: on Windows and Linux keyboards Delete is the forward-delete key; with the Timeline
    // focused it ran Project ▸ Clear (nothing selected there), so the clip stayed.
    let mut d = Driver::new();
    let items = |d: &mut Driver| d.exec("sequence.inspect", json!({}))["video"][0]["items"].as_array().unwrap().clone();
    let second = items(&mut d)[1].clone();
    let (clip, start) = (second["clip"].as_u64().unwrap(), second["start"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + 1_000_000_000}));
    d.focus("Timeline");
    d.key("D");
    assert!(d.app().session.state.selection.iter().any(|c| c.0 == clip), "D selects the clip under the playhead");
    d.key("Delete");
    assert!(!items(&mut d).iter().any(|i| i["clip"].as_u64() == Some(clip)), "Delete removed the selected clip");
    d.key("Cmd+Z");
    assert!(items(&mut d).iter().any(|i| i["clip"].as_u64() == Some(clip)), "and undo brings it back");
}

#[test]
fn shift_delete_ripples_the_targeted_clip_at_the_playhead_only_when_enabled() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let sequence = d.app().session.active_sequence().unwrap();
    let first = sequence.video_tracks[0].items[0].id;
    let wanted = sequence.video_tracks[0].items[1].clone();
    let next = sequence.video_tracks[0].items[2].id;
    let above = sequence.video_tracks[1].items[0].clone();
    let linked = sequence.audio_tracks[0].items.iter().find(|i| i.link == wanted.link).unwrap().id;
    // The top video clip also covers the playhead, but the editor is targeting the one below it.
    let playhead = above.start + sequence.settings.frame_rate.tick_of(2);
    d.exec("timeline.setTargeting", json!({"track":"V2", "targeted":false}));
    d.exec("playhead.set", json!({"time": playhead.0}));
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();

    d.focus("Timeline");
    assert!(!d.app().session.prefs.timeline.ripple_delete_clip_under_playhead);
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "without the setting a selection is required");

    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.focus("Program");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "the shortcut needs Timeline focus");
    d.focus("Timeline");
    d.ok("ui.set", json!({"mode":"export"}));
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "Export mode may retain the prior Timeline focus");
    d.ok("ui.set", json!({"mode":"edit"}));
    d.focus("Timeline");
    d.key("Shift+Delete");

    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_item(wanted.id).is_none());
    assert!(sequence.find_item(linked).is_none(), "linked selection still applies");
    assert_eq!(sequence.find_item(next).unwrap().1.start, wanted.start, "the following clip fills the gap");
    assert_eq!(sequence.find_item(above.id).unwrap().1.start, above.start);
    assert_eq!(d.app().session.playhead(), playhead);
    d.key("Cmd+Z");
    assert_eq!(*d.app().session.project, *before, "one undo restores the ripple");

    d.exec("timeline.select", json!({"clips":[first.0]}));
    d.key("Shift+Delete");
    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_item(first).is_none(), "a selected clip has priority");
    assert!(sequence.find_item(wanted.id).is_some());
}

#[test]
fn shift_delete_with_the_playhead_option_keeps_caption_selection_and_track_locks() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let wanted = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.focus("Timeline");

    let caption = d.exec("captions.add", json!({"seconds":0.5, "durationSeconds":1.0, "text":"Caption"}))["caption"].as_u64().unwrap();
    d.exec("captions.select", json!({"captions":[caption]}));
    d.key("Shift+Delete");
    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_caption(filmcraft_project::ClipId(caption)).is_none());
    assert!(sequence.find_item(wanted).is_some(), "a selected caption has priority");

    d.exec("timeline.select", json!({"clips": []}));
    d.exec("timeline.setTrack", json!({"track":"V1", "locked":true}));
    let before = d.app().session.project.clone();
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "the locked video target and its unlocked audio partner stay put");
}

#[test]
fn shift_delete_with_the_playhead_option_leaves_the_timeline_alone_in_dialogs() {
    use filmcraft_ui_egui::panels::audio_fx_editor::{FxTarget, open};

    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let wanted = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    // Export Captions needs a caption track; an empty one adds no caption selection
    d.exec("captions.newTrack", json!({"format": "Subtitle"}));
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();
    for (command, dialog, cancel) in [
        ("file.newColorMatte", "colorMatte", "colorMatte.cancel"),
        ("file.exportFrame", "exportFrame", "exportFrame.cancel"),
        ("window.workspace.edit", "editWorkspaces", "workspaces.edit.close"),
        ("file.exportAaf", "aafExport", "aafExport.cancel"),
        ("file.exportOmf", "omfExport", "omfExport.cancel"),
        ("captions.export", "captionExport", "captionExport.cancel"),
    ] {
        assert_eq!(d.menu(command)["dialog"], dialog);
        assert!(d.find_element(cancel).is_some(), "{dialog} opened");
        d.focus("Timeline");
        d.key("Shift+Delete");
        assert_eq!(*d.app().session.project, *before, "{dialog} owns interaction despite the previous Timeline focus");
        d.click(cancel);
    }

    d.exec("mixer.addInsert", json!({"strip": "A1", "effect": "highpass"}));
    let strip = d.app().session.active_sequence().unwrap().audio_tracks[0].id.0;
    let ctx = d.harness.ctx.clone();
    open(d.harness.state_mut(), &ctx, FxTarget::Insert { strip, slot: 0 });
    d.frames(3);
    assert!(d.find_element("fxEditor.highpass.close").is_some(), "Track Fx Editor opened");
    let before = d.app().session.project.clone();
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "an open Track Fx Editor prevents the playhead edit");
    d.click("fxEditor.highpass.close");

    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(wanted).is_none(), "the shortcut applies once the dialogs close");
}

/// Remix Properties keeps its draft in the egui context, not in the app state, so it needs its own
/// check. The music clip is the only clip under the playhead.
#[test]
fn shift_delete_with_the_playhead_option_leaves_the_timeline_alone_in_remix_properties() {
    const SR: u32 = 48_000;
    let (music, _) = filmcraft_audio_dsp::remix::test_music(SR, 120.0, 16, 5);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "remix", "audio": 2, "video": 1})).unwrap();
    let interleaved: Vec<f32> = (0..music[0].len()).flat_map(|i| [music[0][i], music[1][i]]).collect();
    let bytes: std::sync::Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&interleaved, SR).into();
    let item = filmcraft_engine::commands::import_bytes(&mut s, "/music.wav", bytes, None).unwrap();
    let clip = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap()["clips"][0].as_u64().unwrap();
    s.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    let mut d = Driver::with_session(s);
    d.exec("clip.remix.enable", json!({}));
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("playhead.set", json!({"seconds":1.0}));
    assert_eq!(d.menu("clip.remix.properties")["dialog"], "remixProperties");
    d.frames(3);
    assert!(d.find_element("remixProperties.cancel").is_some(), "Remix Properties opened");
    d.exec("timeline.select", json!({"clips": []}));
    let before = d.app().session.project.clone();

    d.focus("Timeline");
    d.key("Shift+Delete");
    assert_eq!(*d.app().session.project, *before, "Remix Properties owns interaction despite the previous Timeline focus");
    d.click("remixProperties.cancel");
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).is_none(), "the shortcut applies once the dialog closes");
}

#[test]
fn shift_delete_with_the_playhead_option_ignores_hidden_panel_dialogs() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.menu("mixer.showHideTracks");
    assert!(d.find_element("mixer.showHide.ok").is_some());
    d.ok("ui.panel.close", json!({"panel": "Audio Track Mixer"}));
    d.frames(3);
    assert!(d.find_element("mixer.showHide.ok").is_none());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_none(), "a closed mixer cannot block ripple delete");
    d.key("Cmd+Z");

    d.exec("captions.newTrack", json!({"format": "Subtitle"}));
    d.exec("timeline.select", json!({"clips": []}));
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(3);
    d.click("text.tab.Captions");
    d.click("text.captions.style.menu");
    d.click("text.captions.style.preset.openSave");
    assert!(d.find_element("text.captions.style.preset.cancel").is_some());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_some(), "the visible caption preset dialog still blocks ripple delete");
    // The form belongs to the window, not to the Captions tab: it stays open, and blocking, behind another tab.
    assert_eq!(d.menu("textPanel.showProgramTranscript")["tab"], "Transcript");
    assert!(d.find_element("text.captions.style.preset.cancel").is_some());
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_some(), "the open caption preset dialog still blocks ripple delete");
    d.click("text.captions.style.preset.cancel");
    d.focus("Timeline");
    d.key("Shift+Delete");
    assert!(d.app().session.active_sequence().unwrap().find_item(clip).is_none(), "the shortcut applies once the dialog closes");
}

/// Windows reports Shift+Delete as `Event::Cut` with neither a repeat flag nor a Delete release.
/// It can ripple an explicitly selected clip, but cannot unexpectedly remove the clip under the playhead.
#[test]
fn shift_delete_arriving_as_a_cut_event_requires_a_selection() {
    let mut d = Driver::new();
    for t in ["V2", "V3", "A2", "A3"] {
        d.exec("timeline.setTrack", json!({"track": t, "syncLock": false}));
    }
    let clips: Vec<_> = d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.id).collect();
    d.exec("prefs.set", json!({"key":"timeline.rippleDeleteClipUnderPlayhead", "value":true}));
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"seconds":0.5}));
    d.focus("Timeline");
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    let cut = |d: &mut Driver| {
        d.harness.input_mut().events.push(egui::Event::Cut);
        d.frames(1);
    };
    let present = |d: &Driver, id| d.app().session.active_sequence().unwrap().find_item(id).is_some();

    cut(&mut d);
    cut(&mut d);
    assert!(present(&d, clips[0]), "the first Cut and held repeats cannot delete without a selection");
    d.exec("timeline.select", json!({"clips": [clips[0].0]}));
    cut(&mut d);
    assert!(!present(&d, clips[0]), "Cut still ripples an explicit selection");
    cut(&mut d);
    assert!(present(&d, clips[1]), "holding Shift+Delete cannot ripple the new clip under the playhead");
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(1);
}

#[test]
fn alt_click_isolates_already_selected_linked_clip_before_delete() {
    for audio in [false, true] {
        let mut d = Driver::new();
        d.focus("Timeline");
        let q = d.app().session.active_sequence().unwrap();
        let video = q.video_tracks[0].items[0].clone();
        let sound = q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link == video.link).unwrap().clone();
        let (selected, partner) = if audio { (sound.id, video.id) } else { (video.id, sound.id) };
        d.exec("timeline.select", json!({"clips": [selected.0]}));
        assert_eq!(d.app().session.state.selection.len(), 2);
        let before = d.app().session.project.clone();
        let at = d.clip_point(selected.0);
        d.ok("ui.click", json!({"x": at["x"], "y": at["y"], "modifiers": {"alt": true}}));
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![selected], "Alt-click isolates the already-selected side");
        assert!(d.app().session.state.linked_selection, "the global Linked Selection toggle stays on");
        d.key("Delete");
        let q = d.app().session.active_sequence().unwrap();
        assert!(q.find_item(selected).is_none());
        assert!(q.find_item(partner).is_some(), "Delete keeps the unselected linked partner");
        d.key("Cmd+Z");
        assert_eq!(*d.app().session.project, *before, "one undo restores both sides");
    }
}

#[test]
fn shift_alt_click_toggles_only_the_clicked_linked_side() {
    for audio in [false, true] {
        let mut d = Driver::new();
        d.focus("Timeline");
        let q = d.app().session.active_sequence().unwrap();
        let video = q.video_tracks[0].items[0].clone();
        let sound = q.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link == video.link).unwrap().id;
        let (clicked, partner) = if audio { (sound, video.id) } else { (video.id, sound) };
        d.exec("timeline.select", json!({"clips": [clicked.0]}));
        let before = d.app().session.project.clone();
        let at = d.clip_point(clicked.0);
        let params = json!({"x": at["x"], "y": at["y"], "modifiers": {"alt": true, "shift": true}});
        d.ok("ui.click", params.clone());
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![partner], "Shift+Alt removes only the clicked side");
        d.ok("ui.click", params);
        d.frames(3);
        assert_eq!(d.app().session.state.selection, vec![partner, clicked], "Shift+Alt adds that side back");
        assert!(d.app().session.state.linked_selection);
        assert_eq!(*d.app().session.project, *before, "selection does not edit the document");
    }
}

/// Select Find Box with Effects focused puts the keyboard in the Effects search field.
#[test]
fn select_find_box_focuses_the_effects_search() {
    let mut d = Driver::new();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.ok("ui.set", json!({"focused": "Effects"}));
    d.frames(3);
    let r = d.ok("ui.menu.invoke", json!({"id": "panel.selectFindBox"}));
    assert_eq!(r["focused"], true, "{r}");
    d.frames(3);
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(focus.as_array().is_some_and(|ids| ids.iter().any(|id| id == "effects.search")), "the search field has the keyboard: {focus}");
}
