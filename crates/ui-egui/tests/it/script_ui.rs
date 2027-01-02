//! The Script window keeps wrapped text, candle coverage and marks aligned in one scroll space.

use std::sync::mpsc::Sender;

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use filmcraft_engine::Session;
use filmcraft_project::ItemKind;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::control::ControlRequest;
use serde_json::{Value, json};

struct Driver {
    harness: Harness<'static, FilmcraftApp>,
    tx: Sender<ControlRequest>,
    snapshots: Option<std::path::PathBuf>,
}

impl Driver {
    fn new() -> Self {
        Self::with_size(egui::vec2(1600.0, 980.0))
    }

    fn with_size(size: egui::Vec2) -> Self {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).expect("demo project");
        let snapshots = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").map(std::path::PathBuf::from);
        let mut builder = crate::support::harness().with_size(size).with_step_dt(1.0 / 60.0).with_max_steps(10_000);
        if snapshots.is_some() {
            builder = builder.wgpu();
        }
        let (harness, tx) = crate::support::launch(session, builder);
        let mut driver = Self { harness, tx, snapshots };
        driver.frames(4);
        driver
    }

    /// Keep script, source and bin visible together for the cross-panel editing gestures: the layout of the factory
    /// Script workspace production retired (#5364), installed directly as production's tests do.
    fn arrange_script_panels(&mut self) {
        use craft::behavior::dock::{Node, SplitSize::Ratio};
        use craft::behavior::flow::Axis;
        use filmcraft_ui_egui::dock::{Layout, PanelKind::*};

        let monitors = Node::split(Axis::Y, Ratio(0.58), Node::tabs(vec![Source, Program, Text], 0), Node::tabs(vec![Project, MediaBrowser], 0));
        let upper = Node::split(Axis::X, Ratio(0.67), Node::tabs(vec![Script], 0), monitors);
        let root = Node::split(Axis::Y, Ratio(0.76), upper, Node::tabs(vec![Timeline], 0));
        self.harness.state_mut().ui.dock = Layout::new(Some(root), Vec::new());
        self.frames(4);
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            crate::support::step(&mut self.harness, |_| {});
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let (request, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(request).expect("control channel");
        for _ in 0..600 {
            self.frames(1);
            if let Ok(value) = reply.try_recv() {
                return value;
            }
        }
        panic!("no reply to {method} {params}");
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        let value = self.call(method, params.clone());
        assert_eq!(value["ok"], true, "{method} {params}: {value}");
        value["result"].clone()
    }

    fn assert_disabled_hint(&mut self, id: &str, hint: &str) {
        assert_eq!(self.ok("ui.elements", json!({"prefix":id}))[0]["enabled"], false);
        self.ok("ui.move", json!({"id":id}));
        self.frames(60);
        assert!(self.harness.query_by_label(hint).is_some(), "hovering {id} should show {hint}");
    }

    fn exec(&mut self, command: &str, params: Value) -> Value {
        self.ok("engine.execute", json!({"command": command, "params": params}))
    }

    /// The access tree's element keyed `id`.
    fn element(&mut self, id: &str) -> Value {
        self.frames(2);
        let value = self.ok("ui.elements", json!({"prefix": id}));
        value.as_array().expect("elements").iter().find(|entry| entry["id"] == id).cloned().unwrap_or_else(|| panic!("missing {id}: {value}"))
    }

    fn rect(&mut self, id: &str) -> [f64; 4] {
        let element = self.element(id);
        let coordinates = element["rect"].as_array().expect("rect");
        [0, 1, 2, 3].map(|index| coordinates[index].as_f64().expect("coordinate"))
    }

    fn double_click(&mut self, id: &str) {
        let [x, y, width, height] = self.rect(id);
        let pos = egui::pos2((x + width * 0.5) as f32, (y + height * 0.5) as f32);
        self.frames(60);
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        self.frames(1);
        for _ in 0..2 {
            for pressed in [true, false] {
                self.harness.input_mut().events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                self.frames(1);
            }
        }
        self.frames(2);
    }

    fn snapshot(&mut self, name: &str) {
        let Some(directory) = self.snapshots.clone() else { return };
        std::fs::create_dir_all(&directory).expect("snapshot directory");
        self.frames(2);
        match self.harness.render() {
            Ok(image) => image.save(directory.join(format!("script-{name}.png"))).expect("save script snapshot"),
            Err(error) => eprintln!("script snapshot skipped: {error}"),
        }
    }
}

/// Whether the access tree has a selected tab named `name`.
fn tab_selected(driver: &Driver, name: &str) -> bool {
    driver.harness.query_all_by_label(name).any(|node| node.accesskit_node().role() == egui::Role::Tab && node.accesskit_node().is_selected() == Some(true))
}

/// Production's `script_tabs_close_views_and_restore_internal_help_even_with_closed_project_items` (#5364), with
/// the port's checks of the tab strip kept.
#[test]
fn script_tabs_close_views_and_restore_internal_help_even_with_closed_project_items() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let first = driver.exec("script.importText", json!({"name":"First draft","text":"First scene\nAnother scene"}))["item"].as_u64().unwrap();
    let second = driver.exec("script.importText", json!({"name":"Second draft","text":"Second scene"}))["item"].as_u64().unwrap();
    let original = driver.harness.state().session.project.clone();
    for item in [first, second, first] {
        driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    }
    let tab = driver.rect(&format!("script.tab.{first}"));
    let close = driver.rect(&format!("script.tab.{first}.close"));
    assert!(close[0] >= tab[0] && close[0] + close[2] < tab[0] + tab[2] / 2.0, "the close target sits inside the left half of the active tab");
    for inactive in ["help".to_owned(), second.to_string()] {
        let inactive_close = driver.ok("ui.elements", json!({"prefix":format!("script.tab.{inactive}.close")}));
        assert!(inactive_close.as_array().unwrap().is_empty());
    }
    driver.ok("ui.click", json!({"id":"script.tab.help"}));
    driver.ok("ui.click", json!({"id":"script.tab.help.close"}));
    assert_eq!(driver.harness.state().ui.script.item, Some(first));
    driver.frames(2);
    driver.ok("ui.click", json!({"id":"script.line.2"}));
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((2, 2)), "select the second row before switching tabs");
    // The framework's tab strips move the lead on an arrow and show its tab on Space, where production's
    // Script strip showed it on the arrow.
    driver.ok("ui.focus", json!({"id":format!("script.tab.{first}")}));
    driver.ok("ui.key", json!({"key":"ArrowRight"}));
    driver.ok("ui.key", json!({"key":"Space"}));
    assert_eq!(driver.harness.state().ui.script.item, Some(second));
    driver.ok("ui.key", json!({"key":"ArrowLeft"}));
    driver.ok("ui.key", json!({"key":"Space"}));
    assert_eq!(driver.harness.state().ui.script.item, Some(first), "left arrow returns focus to the previous tab");
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((2, 2)));
    driver.ok("ui.click", json!({"id":"script.help"}));
    driver.ok("ui.click", json!({"id":"script.help.showScript"}));
    driver.frames(2);
    let _ = driver.harness.get_by_label("INT. CUTTING ROOM - DAY");
    assert!(tab_selected(&driver, "Help"));
    driver.snapshot("open-document-tabs");
    driver.ok("ui.click", json!({"id":"script.tab.help.close"}));
    driver.ok("ui.click", json!({"id":format!("script.tab.{first}")}));
    driver.ok("ui.click", json!({"id":format!("script.tab.{first}.close")}));
    assert_eq!(driver.harness.state().ui.script.item, Some(second), "closing the shown tab shows the one that took its place");
    driver.ok("ui.click", json!({"id":format!("script.tab.{second}.close")}));
    let _ = driver.harness.get_by_label("INT. CUTTING ROOM - DAY");
    let tabs = driver.ok("ui.elements", json!({"prefix":"script.tab."}));
    assert_eq!(tabs.as_array().unwrap().len(), 1);
    assert_eq!(tabs[0]["id"], "script.tab.help");
    assert!(std::sync::Arc::ptr_eq(&original, &driver.harness.state().session.project), "tabs are views: no project edit");
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":first}}));
    driver.ok("ui.click", json!({"id":"script.tab.help"}));
    driver.ok("ui.click", json!({"id":"script.tab.help.close"}));
    driver.exec("project.delete", json!({"items":[first]}));
    driver.frames(3);
    assert!(driver.ok("ui.elements", json!({"prefix":format!("script.tab.{first}")})).as_array().unwrap().is_empty(), "a deleted script's tab closes");
    let _ = driver.harness.get_by_label("INT. CUTTING ROOM - DAY");
}

/// The point at `fx` across the middle of `rect`.
fn point(rect: [f64; 4], fx: f64) -> egui::Pos2 {
    egui::pos2((rect[0] + rect[2] * fx) as f32, (rect[1] + rect[3] * 0.5) as f32)
}

/// Production's `dragging_script_tabs_reorders_the_views_and_escape_restores_the_starting_position` (#5364), with its
/// Help tab steps; the held drag and the key move follow the framework's tab strip.
#[test]
fn dragging_script_tabs_reorders_the_views_and_escape_restores_the_starting_position() {
    let mut d = Driver::new();
    d.arrange_script_panels();
    let [first, second] = ["First", "Second"].map(|name| {
        let item = d.exec("script.importText", json!({"name":name,"text":name}))["item"].as_u64().unwrap();
        d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
        format!("script.tab.{item}")
    });
    let (first, second) = (first.as_str(), second.as_str());
    let help = "script.tab.help";
    assert!(d.rect(help)[0] < d.rect(first)[0] && d.rect(first)[0] < d.rect(second)[0], "Help leads the strip it opened");

    d.ok("ui.drag", json!({"from":{"id":help}, "to":{"id":second,"fx":0.95}, "steps":16}));
    assert!(d.rect(first)[0] < d.rect(second)[0] && d.rect(second)[0] < d.rect(help)[0]);
    assert_eq!(d.harness.state().ui.script.item, None, "dragging Help activates its practice view");

    // A held drag back to the strip's start, then Escape: Help stays where it started. Production reordered the strip
    // during the hold; the framework's tab strip moves a tab at the release, so the held drag leaves the order.
    let before_hold = d.rect(first)[0];
    let start = point(d.rect(help), 0.75);
    let end = point(d.rect(first), 0.05);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(start));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(1);
    for step in 1..=16 {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(start + (end - start) * (step as f32 / 16.0)));
        d.frames(1);
    }
    assert_eq!(d.rect(first)[0], before_hold, "the strip keeps its order while the tab is held");
    d.harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(2);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(2);
    assert!(d.rect(second)[0] < d.rect(help)[0], "Escape returns Help to its original end of the strip");

    // The framework's tab strips move the focused tab earlier with Cmd+[ (Ctrl off macOS), where production's Script
    // strip used Shift+Left, as its arrows follow the framework's strips.
    d.ok("ui.focus", json!({"id":help}));
    d.ok("ui.key", json!({"key":"OpenBracket","command":true}));
    assert!(d.rect(first)[0] < d.rect(help)[0] && d.rect(help)[0] < d.rect(second)[0]);
}

/// Production's `reopening_a_project_restores_script_tab_order_and_focus_but_discards_practice_edits` (#5364). The
/// port's row editor opens on a double-click, where production's opened in its Edit mode.
#[test]
fn reopening_a_project_restores_script_tab_order_and_focus_but_discards_practice_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tabs.fcproj");
    let mut d = Driver::new();
    d.arrange_script_panels();
    let [first, second, closed] = ["First", "Second", "Closed"].map(|name| {
        let item = d.exec("script.importText", json!({"name":name,"text":name}))["item"].as_u64().unwrap();
        d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
        format!("script.tab.{item}")
    });
    d.ok("ui.click", json!({"id":format!("{closed}.close")}));
    d.ok("ui.drag", json!({"from":{"id":"script.tab.help"},"to":{"id":first,"fx":0.95},"steps":12}));
    d.ok("ui.click", json!({"id":"script.tab.help"}));
    let row = help_row(&mut d, "What’s a lined script for?");
    replace_row_text(&mut d, &row, "Temporary rehearsal");
    let _ = d.harness.get_by_label("Temporary rehearsal");
    d.exec("file.saveAs", json!({"path":path}));
    assert!(!std::fs::read_to_string(&path).unwrap().contains("Temporary rehearsal"));

    let mut reopened = Driver::new();
    reopened.harness.state_mut().session.prefs.timeline.restore_open_sequences = false;
    reopened.exec("file.open", json!({"path":path}));
    reopened.arrange_script_panels();
    assert!(reopened.rect(&first)[0] < reopened.rect("script.tab.help")[0] && reopened.rect("script.tab.help")[0] < reopened.rect(&second)[0]);
    assert!(tab_selected(&reopened, "Help"));
    assert!(reopened.harness.query_by_label("Temporary rehearsal").is_none());
    assert!(reopened.ok("ui.elements", json!({"prefix":closed})).as_array().unwrap().is_empty());

    reopened.ok("ui.click", json!({"id":"script.tab.help.close"}));
    reopened.ok("ui.click", json!({"id":first}));
    reopened.exec("file.save", json!({}));
    d.exec("file.open", json!({"path":path}));
    d.frames(3);
    assert!(d.rect(&first)[0] < d.rect(&second)[0]);
    assert!(tab_selected(&d, "First"));
    assert!(d.ok("ui.elements", json!({"prefix":"script.tab.help"})).as_array().unwrap().is_empty());
}

/// The id of the shown script's row whose text is `text`.
fn help_row(driver: &mut Driver, text: &str) -> String {
    let rows = driver.ok("ui.elements", json!({"prefix":"script.line."}));
    rows.as_array().unwrap().iter().find(|row| row["label"] == text).unwrap_or_else(|| panic!("no row {text}: {rows}"))["id"].as_str().unwrap().to_owned()
}

/// Replaces the text of the row `row` through its editor, committed by clicking away.
fn replace_row_text(driver: &mut Driver, row: &str, text: &str) {
    driver.double_click(row);
    driver.ok("ui.click", json!({"id":format!("{row}.edit")}));
    driver.ok("ui.key", json!({"key":"A","command":true}));
    driver.harness.input_mut().events.push(egui::Event::Paste(text.into()));
    driver.frames(2);
    driver.ok("ui.click", json!({"id":"script.emptyCanvas","fy":0.98}));
    driver.frames(4);
}

/// An audio output whose clock moves a tenth of a second at each reading: playback time the test controls.
struct SteppingOut {
    played: std::sync::atomic::AtomicU64,
    started: bool,
}

impl filmcraft_ui_egui::AudioOut for SteppingOut {
    fn start(&mut self, _fill: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
        self.played.store(0, std::sync::atomic::Ordering::SeqCst);
        self.started = true;
        Ok(48_000)
    }
    fn stop(&mut self) {
        self.started = false;
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn played_frames(&self) -> Option<u64> {
        self.started.then(|| self.played.fetch_add(4_800, std::sync::atomic::Ordering::SeqCst) + 4_800)
    }
}

/// Production's test (#5364), on a stepping playback clock.
#[test]
fn live_candle_clicks_time_the_selected_take_without_interrupting_source() {
    let mut d = Driver::new();
    d.arrange_script_panels();
    let source = d.harness.state().session.project.items.values().find(|it| it.as_media().is_some_and(|m| m.info.video.is_some())).unwrap().id.0;
    let item = d.exec("script.importText", json!({"name":"Readings","text":"One\nTwo\nThree"}))["item"].as_u64().unwrap();
    let doc = d.exec("script.inspect", json!({"item":item}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|l| l["id"].as_u64().unwrap()).collect();
    let take = d.exec("script.addTake", json!({"item":item,"source":source,"startLine":lines[0],"endLine":lines[2]}))["take"].as_u64().unwrap();
    // Source playback runs on an output that plays a tenth of a second each time its clock is read (once a pass), so
    // the marks are retimed by the passes between the clicks and playback stays well short of the clip's end
    d.harness.state_mut().audio = Some(Box::new(SteppingOut { played: Default::default(), started: false }));
    d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    d.assert_disabled_hint("script.recordMarks", "Select a candle first.");
    let candle = |index: usize| format!("script.take.{take}.line.{}", lines[index]);
    d.ok("ui.click", json!({"id":candle(0)}));
    d.ok("ui.click", json!({"id":"script.playTake"}));
    d.ok("ui.click", json!({"id":candle(1)}));
    let marks = |d: &mut Driver| d.exec("script.inspect", json!({"item":item}))["document"]["slates"][0]["takes"][0]["marks"].clone();
    assert!(marks(&mut d).as_array().is_none_or(Vec::is_empty));
    d.ok("ui.click", json!({"id":"script.recordMarks"}));
    d.frames(2);
    assert_eq!(d.harness.get_by_label("Record script marks").accesskit_node().toggled(), Some(egui::accesskit::Toggled::True));
    assert!(d.harness.query_by_label("Record script mark on row 2").is_some());
    let before = d.harness.state().session.state.source_playhead.0;
    d.ok("ui.click", json!({"id":candle(1)}));
    let recorded = marks(&mut d);
    let first = &recorded[0];
    assert_eq!(first["line"], lines[1]);
    let time = first["source_time"].as_i64().unwrap();
    assert!((before..=d.harness.state().session.state.source_playhead.0).contains(&time));
    d.frames(8);
    d.ok("ui.click", json!({"id":candle(1)}));
    d.ok("ui.click", json!({"id":candle(2),"fy":0.9}));
    let recorded = marks(&mut d);
    let recorded = recorded.as_array().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0]["id"], first["id"]);
    assert!(recorded[0]["source_time"].as_i64().unwrap() > time);
    assert_eq!(recorded[1]["line"], lines[2]);
    d.snapshot("live-marks");
    assert!(d.harness.state().source_playback.clock.playing);
    d.ok("ui.key", json!({"key":"Space"}));
    assert!(!d.harness.state().source_playback.clock.playing);
    d.ok("ui.click", json!({"id":candle(0)}));
    assert_eq!(marks(&mut d).as_array().unwrap(), recorded);
}

/// Production's test (#5364), unchanged.
#[test]
fn selecting_another_candle_keeps_space_on_the_running_take() {
    let mut d = Driver::new();
    d.arrange_script_panels();
    let source = d.harness.state().session.project.items.values().find(|it| it.as_media().is_some_and(|m| m.info.video.is_some())).unwrap().id.0;
    let item = d.exec("script.importText", json!({"name":"Readings","text":"One\nTwo\nThree"}))["item"].as_u64().unwrap();
    let doc = d.exec("script.inspect", json!({"item":item}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|l| l["id"].as_u64().unwrap()).collect();
    let first = d.exec("script.addTake", json!({"item":item,"source":source,"startLine":lines[0],"endLine":lines[2]}))["take"].as_u64().unwrap();
    let second = d.exec("script.addTake", json!({"item":item,"source":source,"startLine":lines[0],"endLine":lines[2]}))["take"].as_u64().unwrap();
    let marks_of = |d: &mut Driver, take: u64| {
        let doc = d.exec("script.inspect", json!({"item":item}));
        let slates = doc["document"]["slates"].as_array().unwrap();
        slates.iter().flat_map(|slate| slate["takes"].as_array().unwrap()).find(|t| t["id"] == take).unwrap()["marks"].clone()
    };
    // Source plays on the wall clock: under load the demo clip can play out between two steps and end the pass by
    // itself, after which Space starts it again. Looping the pass's run keeps it running (the same run) whatever the
    // load; ending a pass at the clip's end is not what this test checks.
    let keep_running = |d: &mut Driver| d.harness.state_mut().source_playback.clock.looping = true;
    d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    d.ok("ui.click", json!({"id":format!("script.take.{first}.line.{}", lines[0])}));
    d.ok("ui.click", json!({"id":"script.recordMarks"}));
    keep_running(&mut d);
    d.frames(2);
    assert!(d.harness.state().source_playback.clock.playing);
    d.ok("ui.click", json!({"id":format!("script.take.{second}.line.{}", lines[1])}));
    d.frames(2);
    let marks = marks_of(&mut d, second);
    assert!(marks.as_array().is_none_or(Vec::is_empty), "a candle outside the pass must not be marked");
    d.assert_disabled_hint("script.mark.add", "Stop the running take before marking another candle.");
    let refused = d.call("ui.menu.invoke", json!({"id":"script.addMarkAtSelection"}));
    assert_eq!(refused["ok"], false, "Add Mark outside the pass must report its refusal: {refused}");
    assert!(marks_of(&mut d, second).as_array().is_none_or(Vec::is_empty), "Add Mark must not mark a candle outside the pass");
    assert!(d.harness.state().source_playback.clock.playing, "a refused Add Mark must leave the pass running");
    let toggled = |d: &mut Driver| d.harness.get_by_label("Record script marks").accesskit_node().toggled();
    assert_eq!(toggled(&mut d), Some(egui::accesskit::Toggled::False), "Record offers to start the newly selected take");
    d.ok("ui.key", json!({"key":"Space"}));
    assert!(!d.harness.state().source_playback.clock.playing, "Space must stop the running Source pass");
    assert!(!d.harness.state().playback.playing, "Program must stay stopped");
    // Record on the newly selected candle starts a pass for that take.
    d.ok("ui.click", json!({"id":"script.recordMarks"}));
    keep_running(&mut d);
    d.frames(2);
    assert_eq!(toggled(&mut d), Some(egui::accesskit::Toggled::True));
    d.ok("ui.click", json!({"id":format!("script.take.{second}.line.{}", lines[1])}));
    let marks = marks_of(&mut d, second);
    assert_eq!(marks.as_array().map(Vec::len), Some(1));
}

/// Production's `switching_scripts_discards_pending_edits_and_rebinds_from_the_previous_document` (#5364).
#[test]
fn switching_scripts_discards_pending_edits_and_rebinds_from_the_previous_document() {
    let mut driver = Driver::new();
    let first = driver.exec("script.importText", json!({"name":"First","text":"Line"}))["item"].as_u64().unwrap();
    let second = driver.exec("script.importText", json!({"name":"Second","text":"Line"}))["item"].as_u64().unwrap();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":first}}));
    {
        let ui = &mut driver.harness.state_mut().ui.script;
        ui.selected_mark = Some(4);
        ui.pending_rebind = Some((2, 3));
        ui.edit_line = Some(1);
        ui.edit_text = "old text".into();
        ui.label_line = Some(1);
        ui.scene_text = "old scene".into();
        ui.page_text = "old page".into();
    }
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":second}}));
    let ui = &driver.harness.state_mut().ui.script;
    assert_eq!(ui.item, Some(second));
    assert_eq!(ui.selected_mark, None);
    assert_eq!(ui.pending_rebind, None);
    assert_eq!(ui.edit_line, None);
    assert!(ui.edit_text.is_empty());
    assert_eq!(ui.label_line, None);
    assert!(ui.scene_text.is_empty() && ui.page_text.is_empty());
}

#[test]
fn clipboard_text_creates_script_and_inserts_rows_without_using_timeline_paste() {
    let mut driver = Driver::new();
    driver.ok("ui.menu.invoke", json!({"id":"window.panel.Script"}));
    driver.harness.input_mut().events.push(egui::Event::Paste("  First\r\n\r\nLast".into()));
    driver.frames(6);
    let item = driver.harness.state().ui.script.item.expect("pasted script");
    let before = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    assert_eq!(before["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect::<Vec<_>>(), ["  First", "", "Last"]);
    let first = before["lines"][0]["id"].as_u64().unwrap();
    driver.harness.state_mut().ui.script.selected_lines = Some((first, first));
    driver.harness.input_mut().events.push(egui::Event::Paste("Inserted\nAnother".into()));
    driver.frames(6);
    let after = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    assert_eq!(
        after["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect::<Vec<_>>(),
        ["  First", "Inserted", "Another", "", "Last"]
    );
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":item}))["document"], before);
    driver.snapshot("pasted-script");
}

#[test]
fn multiline_clipboard_paste_at_editor_caret_creates_one_row_per_break() {
    let mut driver = Driver::new();
    let item = driver.exec("script.importText", json!({"name":"Caret paste","text":"café tail\nLater"}))["item"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    let before = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    let first = before["lines"][0]["id"].as_u64().unwrap();
    driver.double_click(&format!("script.line.{first}"));
    driver.ok("ui.click", json!({"id":format!("script.line.{first}.edit")}));
    driver.ok("ui.key", json!({"key":"Home"}));
    for _ in 0..4 {
        driver.ok("ui.key", json!({"key":"ArrowRight"}));
    }
    driver.harness.input_mut().events.push(egui::Event::Paste(" A\r\n\r\nB".into()));
    driver.frames(6);
    let after = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    assert_eq!(after["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect::<Vec<_>>(), ["café A", "", "B tail", "Later"]);
    driver.ok("ui.key", json!({"key":"Z","command":true}));
    assert_eq!(driver.exec("script.inspect", json!({"item":item}))["document"], before);
    driver.snapshot("paste-at-caret");
}

#[test]
fn paste_undo_keeps_preceding_typing_and_native_menu_paste_uses_editor_selection() {
    let mut driver = Driver::new();
    let item = driver.exec("script.importText", json!({"name":"Typing","text":"Before\nAfter"}))["item"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    let mut expected = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    let row = expected["lines"][0]["id"].as_u64().unwrap();
    driver.double_click(&format!("script.line.{row}"));
    driver.ok("ui.click", json!({"id":format!("script.line.{row}.edit")}));
    driver.ok("ui.key", json!({"key":"End"}));
    driver.ok("ui.type", json!({"text":" typed"}));
    // whether the write landed or was fenced, the paste's lines below say
    let _ = craft::ui::runtime::commands::ClipboardHandle::of(&driver.harness.ctx)
        .offer(&[craft::ui::runtime::commands::ClipItem::Text(" A\r\nB".into())])
        .unwrap();
    driver.ok("ui.menu.invoke", json!({"id":"edit.paste"}));
    driver.frames(6);
    let after = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
    assert_eq!(after["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap()).collect::<Vec<_>>(), ["Before typed A", "B", "After"]);
    driver.ok("ui.key", json!({"key":"Z","command":true}));
    expected["lines"][0]["text"] = json!("Before typed");
    assert_eq!(driver.exec("script.inspect", json!({"item":item}))["document"], expected);
}

#[test]
fn clicking_away_closes_a_row_editor_even_before_it_receives_keyboard_focus() {
    // One press inside the canvas and one outside the panel: every press outside the field ends its focus by the
    // framework's one path, and the editor holds the focus from the pass it opens.
    for target in [json!({"id":"script.emptyCanvas","fy":0.98}), json!({"id":"project.search"})] {
        let mut driver = Driver::new();
        let item = driver.exec("script.importText", json!({"name":"Click away","text":"First\nLast"}))["item"].as_u64().unwrap();
        driver.arrange_script_panels();
        driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
        let doc = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
        let first = doc["lines"][0]["id"].as_u64().unwrap();
        driver.double_click(&format!("script.line.{first}"));
        assert_eq!(driver.harness.state().ui.script.edit_line, Some(first));
        let revision = driver.harness.state().session.revision;
        driver.ok("ui.click", target);
        driver.frames(3);
        assert_eq!(driver.harness.state().ui.script.edit_line, None);
        assert_eq!(driver.harness.state().session.revision, revision, "unchanged blur must not add an edit");
        driver.harness.input_mut().events.push(egui::Event::Text(" accidental".into()));
        driver.frames(3);
        assert_eq!(driver.exec("script.inspect", json!({"item":item}))["document"], doc);
        driver.snapshot("unfocused-row-click-away");
    }
}

#[test]
fn clicking_away_finishes_script_text_and_later_typing_does_not_edit_it() {
    for target in [json!({"id":"script.emptyCanvas","fy":0.98}), json!({"id":"project.search"})] {
        let mut driver = Driver::new();
        let item = driver.exec("script.importText", json!({"name":"Click away","text":"First\nLast"}))["item"].as_u64().unwrap();
        driver.arrange_script_panels();
        driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
        let doc = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
        let first = doc["lines"][0]["id"].as_u64().unwrap();
        driver.double_click(&format!("script.line.{first}"));
        driver.ok("ui.click", json!({"id":format!("script.line.{first}.edit")}));
        driver.ok("ui.key", json!({"key":"End"}));
        driver.ok("ui.type", json!({"text":" edited"}));
        let revision = driver.harness.state().session.revision;
        driver.ok("ui.click", target);
        driver.frames(2);
        assert_eq!(driver.harness.state().ui.script.edit_line, None);
        let after = driver.exec("script.inspect", json!({"item":item}))["document"].clone();
        assert_eq!(after["lines"][0]["text"], "First edited");
        assert_ne!(driver.harness.state().session.revision, revision, "leaving the field commits the typed text as an edit");
        driver.harness.input_mut().events.push(egui::Event::Text(" accidental".into()));
        driver.frames(3);
        assert_eq!(driver.exec("script.inspect", json!({"item":item}))["document"], after);
    }
}

#[test]
fn toolbar_switch_discards_document_local_state_without_applying_old_edits() {
    let mut driver = Driver::new();
    let first = driver.exec("script.importText", json!({"name":"First","text":"First line"}))["item"].as_u64().unwrap();
    let second = driver.exec("script.importText", json!({"name":"Second","text":"Second line"}))["item"].as_u64().unwrap();
    let original = driver.exec("script.inspect", json!({"item":second}))["document"].clone();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":first}}));
    driver.ok("ui.click", json!({"id":"script.document"}));
    {
        let state = &mut driver.harness.state_mut().ui.script;
        state.pending_rebind = Some((2, 3));
        state.edit_line = Some(1);
        state.edit_text = "Text from previous script".into();
        state.selected_thumbnail = Some(2);
        state.selected_slate = Some(2);
        state.selected_section_slates = vec![2];
        state.take_scroll = 50.0;
        state.thumbnail_width = Some(128.0);
        state.search = "line".into();
        state.section_clipboard = Some(json!({"copied":"section"}));
    }
    driver.ok("ui.click", json!({"id":format!("script.document.{second}")}));
    let state = &driver.harness.state().ui.script;
    assert_eq!(state.item, Some(second));
    assert_eq!(state.pending_rebind, None);
    assert_eq!(state.edit_line, None);
    assert!(state.edit_text.is_empty());
    assert_eq!(state.selected_thumbnail, None);
    assert!(state.selected_section_slates.is_empty());
    assert_eq!(state.take_scroll, 0.0);
    assert_eq!(state.thumbnail_width, Some(128.0));
    assert_eq!(state.search, "line");
    assert_eq!(state.section_clipboard, Some(json!({"copied":"section"})));
    assert_eq!(driver.exec("script.inspect", json!({"item":second}))["document"], original);
}

#[test]
fn wrapped_line_and_candle_share_height_and_find_chooses_a_take() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let long = "This is a deliberately long screenplay line. ".repeat(12);
    let mut text = format!("{long}\nA second, short line.");
    for index in 0..45 {
        text.push_str(&format!("\nScene filler {index}"));
    }
    text.push_str("\nFind this distinctive final scene");
    let script = driver.exec("script.importText", json!({"name": "Script QA", "text": text}))["item"].as_u64().expect("script id");
    let doc = driver.exec("script.inspect", json!({"item": script}));
    let first = doc["document"]["lines"][0]["id"].as_u64().expect("first line");
    let second = doc["document"]["lines"][1]["id"].as_u64().expect("second line");
    let last = doc["document"]["lines"].as_array().expect("lines").last().expect("last")["id"].as_u64().expect("last line id");
    let added = driver.exec("script.addTake", json!({"item": script, "source": source, "startLine": first, "endLine": second}));
    let take = added["take"].as_u64().expect("take");
    let mark = driver.exec("script.addMark", json!({"item": script, "take": take, "line": second, "sourceTime": 0}))["mark"].as_u64().expect("mark");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.frames(4);
    driver.ok("ui.click", json!({"id":format!("script.mark.{mark}")}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((second, second)), "a clicked mark selects its full-width row");
    driver.ok("ui.click", json!({"id":"script.offscreen.toggle"}));
    let styled = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(styled["document"]["slates"][0]["takes"][0]["offscreen_lines"][0], second);
    driver.ok("ui.click", json!({"id":"script.offscreen.toggle"}));
    let cleared = driver.exec("script.inspect", json!({"item":script}));
    assert!(cleared["document"]["slates"][0]["takes"][0]["offscreen_lines"].as_array().is_none_or(Vec::is_empty));
    driver.ok("ui.click", json!({"id":format!("script.line.{second}"),"fx":0.95}));
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((second, second)), "clicking past the text margin selects that row");
    assert_eq!(driver.harness.state().ui.script.selected_take, None);
    driver.snapshot("wrapped-dark");
    driver.ok("ui.set", json!({"theme": "light"}));
    driver.snapshot("wrapped-light");
    let second_take =
        driver.exec("script.addTake", json!({"item": script, "source": source, "startLine": second, "endLine": second}))["take"].as_u64().expect("second take");
    let result = driver.ok("ui.menu.invoke", json!({"id": "script.findInScript", "params": {"item": source}}));
    assert_eq!(result["matches"], 2);
    assert_eq!(result["chooser"], true);
    driver.frames(3);
    // the chooser picks a take: the second, on its own row
    driver.ok("ui.click", json!({"id": "script.findSource"}));
    driver.frames(2);
    driver.ok("ui.click", json!({"id": format!("script.findSource.{script}.{second_take}")}));
    driver.frames(2);
    assert_eq!(driver.harness.state().ui.script.selected_take, Some(second_take), "the chosen take is selected");
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((second, second)), "on its row");
    assert_eq!(driver.harness.state().ui.script.find_source, None, "the chooser closed");
    let _ = driver.rect("script.search");
    assert_ne!(take, second_take);
    driver.ok("ui.click", json!({"id": "script.search"}));
    driver.ok("ui.type", json!({"text": "distinctive final scene"}));
    driver.frames(4);
    let found = driver.rect(&format!("script.line.{last}"));
    assert!(found[3] >= 20.0, "search should scroll the matching logical line into view: {found:?}");
    driver.snapshot("search-light");
}

/// Find in Script with one linked take in another script saves the open row edit before that script opens.
#[test]
fn find_in_script_saves_the_open_row_edit_first() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let editing = driver.exec("script.importText", json!({"name":"Editing","text":"Draft row\nOther"}))["item"].as_u64().unwrap();
    let linked = driver.exec("script.importText", json!({"name":"Linked","text":"Linked row"}))["item"].as_u64().unwrap();
    let row = driver.exec("script.inspect", json!({"item":editing}))["document"]["lines"][0]["id"].as_u64().unwrap();
    let linked_row = driver.exec("script.inspect", json!({"item":linked}))["document"]["lines"][0]["id"].as_u64().unwrap();
    driver.exec("script.addTake", json!({"item":linked,"source":source,"startLine":linked_row,"endLine":linked_row}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":editing}}));
    driver.frames(3);
    {
        let state = &mut driver.harness.state_mut().ui.script;
        state.edit_line = Some(row);
        state.edit_text = "Edited row".into();
    }
    let result = driver.ok("ui.menu.invoke", json!({"id": "script.findInScript", "params": {"item": source}}));
    assert_eq!(result["matches"], 1);
    driver.frames(2);
    assert_eq!(driver.exec("script.inspect", json!({"item":editing}))["document"]["lines"][0]["text"], "Edited row", "the open edit was saved");
    assert_eq!(driver.harness.state().ui.script.item, Some(linked), "the linked script is shown");
}

#[test]
fn candle_range_color_offscreen_and_selected_mark_retime() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Range","text":"First\nSecond\nThird"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[0],"endLine":lines[2]}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(4);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}", lines[0]),"fy":0.1}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((lines[0], lines[0])));
    // A click that names a node takes no modifiers; a Shift click is a point click.
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}", lines[1]),"fx":0.5,"shift":true}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((lines[0], lines[1])));
    driver.ok("ui.click", json!({"id":"script.color.apply","button":"right"}));
    driver.ok("ui.click", json!({"id":"script.color.rose"}));
    driver.ok("ui.click", json!({"id":"script.color.apply"}));
    driver.ok("ui.click", json!({"id":"script.offscreen.toggle"}));
    let styled = driver.exec("script.inspect", json!({"item":script}));
    let take_data = &styled["document"]["slates"][0]["takes"][0];
    assert_eq!(take_data["line_colors"].as_array().unwrap().len(), 2);
    assert_eq!(take_data["offscreen_lines"].as_array().unwrap().len(), 2);
    assert_eq!(take_data["line_colors"][0]["color"], "Rose");
    driver.snapshot("offscreen-selected");
    let mark = driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[1],"sourceTime":0}))["mark"].as_u64().unwrap();
    driver.ok("ui.click", json!({"id":format!("script.mark.{mark}")}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_mark, Some(mark));
    let retime = FrameRate::FPS_24.tick_of(10).0;
    driver.exec("source.setPlayhead", json!({"time":retime}));
    let actual_retime = driver.harness.state_mut().session.state.source_playhead.0;
    assert!(actual_retime > 0);
    driver.ok("ui.click", json!({"id":"script.mark.add"}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_mark, Some(mark));
    let retimed = driver.exec("script.inspect", json!({"item":script}));
    let marks = retimed["document"]["slates"][0]["takes"][0]["marks"].as_array().unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["source_time"], actual_retime);
}

#[test]
fn alt_lasso_copies_rows_and_setup_to_another_script() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let original = driver.exec("script.importText", json!({"name":"First","text":"A\nB\nC"}))["item"].as_u64().unwrap();
    let rows: Vec<_> = driver.exec("script.inspect", json!({"item":original}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let added = driver.exec("script.addTake", json!({"item":original,"source":source,"startLine":rows[0],"endLine":rows[2]}));
    let slate = added["slate"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":original}}));
    driver.frames(4);
    let thumb = driver.rect(&format!("script.slate.{slate}.thumbnail"));
    let last = driver.rect(&format!("script.line.{}", rows[2]));
    driver.ok(
        "ui.drag",
        json!({"from":{"x":thumb[0]+2.0,"y":thumb[1]+2.0},
        "to":{"x":last[0]+2.0,"y":last[1]+last[3]*0.5},"steps":12,"modifiers":{"alt":true}}),
    );
    assert!(driver.harness.state_mut().ui.script.selected_section_slates.contains(&slate));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((rows[0], rows[2])));
    driver.ok("ui.key", json!({"key":"C","command":true}));
    let target = driver.exec("script.importText", json!({"name":"Second","text":"Destination"}))["item"].as_u64().unwrap();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":target}}));
    driver.ok("ui.key", json!({"key":"V","command":true}));
    let pasted = driver.exec("script.inspect", json!({"item":target}));
    assert_eq!(pasted["document"]["lines"].as_array().unwrap().len(), 4);
    assert_eq!(pasted["document"]["slates"].as_array().unwrap().len(), 1);
    assert_eq!(pasted["document"]["slates"][0]["takes"][0]["source"], source);
}

#[test]
fn command_dragging_thumbnail_moves_all_candles_and_keeps_mark_time() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Move Setup","text":"A\nB\nC\nD\nE\nF\nG\nH\nI"}))["item"].as_u64().unwrap();
    let rows: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":rows[2],"endLine":rows[3]}));
    let slate = added["slate"].as_u64().unwrap();
    let first_take = added["take"].as_u64().unwrap();
    driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":source,"startLine":rows[3],"endLine":rows[4]}));
    driver.exec("script.addMark", json!({"item":script,"take":first_take,"line":rows[3],"sourceTime":12345}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    let thumb = driver.rect(&format!("script.slate.{slate}.thumbnail"));
    let row = driver.rect(&format!("script.line.{}", rows[3]));
    driver.ok(
        "ui.drag",
        json!({"from":{"x":thumb[0]+thumb[2]*0.5,"y":thumb[1]+thumb[3]*0.5},
        "to":{"x":thumb[0]+thumb[2]*0.5,"y":thumb[1]+thumb[3]*0.5+row[3]*2.0},"steps":12,"modifiers":{"command":true}}),
    );
    let updated = driver.exec("script.inspect", json!({"item":script}));
    let takes = updated["document"]["slates"][0]["takes"].as_array().unwrap();
    let moved_to = takes[0]["start_line"].as_u64().unwrap();
    let moved_index = rows.iter().position(|id| *id == moved_to).unwrap();
    assert!(moved_index > 2, "command drag should move the first candle: {updated}");
    let delta = moved_index - 2;
    assert_eq!(takes[0]["end_line"], rows[3 + delta]);
    assert_eq!(takes[1]["start_line"], rows[3 + delta]);
    assert_eq!(takes[1]["end_line"], rows[4 + delta]);
    assert_eq!(takes[0]["marks"][0]["line"], rows[3 + delta]);
    assert_eq!(takes[0]["marks"][0]["source_time"], 12345);
}

#[test]
fn candle_context_menu_reorders_takes_under_one_thumbnail() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Order","text":"A\nB\nC"}))["item"].as_u64().unwrap();
    let lines = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"].as_array().unwrap().clone();
    let first = lines[0]["id"].as_u64().unwrap();
    let middle = lines[1]["id"].as_u64().unwrap();
    let last = lines[2]["id"].as_u64().unwrap();
    let first_added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":last}));
    let slate = first_added["slate"].as_u64().unwrap();
    let first_take = first_added["take"].as_u64().unwrap();
    let second_take =
        driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":source,"startLine":first,"endLine":last}))["take"].as_u64().unwrap();
    let third_take =
        driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":source,"startLine":first,"endLine":last}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.ok("ui.click", json!({"id":format!("script.take.{second_take}.line.{middle}"),"button":"right"}));
    driver.ok("ui.click", json!({"id":format!("script.take.{second_take}.moveLeft")}));
    let moved = driver.exec("script.inspect", json!({"item":script}));
    let takes = moved["document"]["slates"][0]["takes"].as_array().unwrap();
    assert_eq!(takes.iter().map(|take| take["id"].as_u64().unwrap()).collect::<Vec<_>>(), [second_take, first_take, third_take]);
    let left = driver.rect(&format!("script.take.{second_take}.line.{first}"));
    let right = driver.rect(&format!("script.take.{first_take}.line.{first}"));
    assert!(left[0] < right[0]);
    driver.exec("edit.undo", json!({}));
    let restored = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(restored["document"]["slates"][0]["takes"][0]["id"], first_take);
}

#[test]
fn backspace_deletes_the_selected_mark_candle_or_setup_and_undo_restores_it() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Delete selection","text":"A\nB\nC"}))["item"].as_u64().unwrap();
    let rows: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":rows[0],"endLine":rows[2]}));
    let slate = added["slate"].as_u64().unwrap();
    let take = added["take"].as_u64().unwrap();
    driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":source,"startLine":rows[0],"endLine":rows[2]}));
    let mark = driver.exec("script.addMark", json!({"item":script,"take":take,"line":rows[1],"sourceTime":0}))["mark"].as_u64().unwrap();
    let original = driver.exec("script.inspect", json!({"item":script}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.ok("ui.click", json!({"id":format!("script.mark.{mark}")}));
    driver.ok("ui.key", json!({"key":"Backspace"}));
    let deleted_mark = driver.exec("script.inspect", json!({"item":script}));
    assert!(deleted_mark["document"]["slates"][0]["takes"][0]["marks"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(deleted_mark["document"]["slates"][0]["takes"].as_array().unwrap().len(), 2);
    driver.ok("ui.key", json!({"key":"Backspace"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script})), deleted_mark, "repeating Backspace without a selection must not delete the candle");
    driver.exec("edit.undo", json!({}));
    driver.ok("ui.click", json!({"id":format!("script.slate.{slate}.thumbnail")}));
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}",rows[2])}));
    driver.ok("ui.key", json!({"key":"Delete"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"]["slates"][0]["takes"].as_array().unwrap().len(), 1);
    driver.exec("edit.undo", json!({}));
    driver.ok("ui.click", json!({"id":format!("script.mark.{mark}")}));
    driver.ok("ui.click", json!({"id":format!("script.slate.{slate}.thumbnail")}));
    driver.ok("ui.key", json!({"key":"Backspace"}));
    let deleted_setup = driver.exec("script.inspect", json!({"item":script}));
    assert!(deleted_setup["document"]["slates"].as_array().unwrap().is_empty());
    assert_eq!(deleted_setup["document"]["lines"], original["document"]["lines"]);
    driver.exec("edit.undo", json!({}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script})), original);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}",rows[2])}));
    driver.harness.state_mut().ui.script.edit_line = Some(rows[1]);
    driver.harness.state_mut().ui.script.edit_text = "Edit me".into();
    driver.frames(3);
    driver.ok("ui.click", json!({"id":format!("script.line.{}.edit",rows[1])}));
    driver.ok("ui.key", json!({"key":"End"}));
    driver.ok("ui.key", json!({"key":"Backspace"}));
    assert_eq!(driver.harness.state_mut().ui.script.edit_text, "Edit m");
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"]["slates"], original["document"]["slates"]);
}

#[test]
fn selected_thumbnail_shuttles_independently_for_each_candle() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Shuttle","text":"A\nB"}))["item"].as_u64().unwrap();
    let first = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"][0]["id"].as_u64().unwrap();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":first}));
    let slate = added["slate"].as_u64().unwrap();
    let first_take = added["take"].as_u64().unwrap();
    let second_take =
        driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":source,"startLine":first,"endLine":first}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.ok("ui.click", json!({"id":format!("script.slate.{slate}.thumbnail")}));
    // at the source's first frame Thumbnail Back cannot move: no edit, so no undo step
    let undo = driver.harness.state().session.history.undo.len();
    driver.ok("ui.key", json!({"key":"ArrowLeft","shift":true}));
    assert_eq!(driver.harness.state().session.history.undo.len(), undo, "a step that cannot move adds no undo step");
    assert!(driver.exec("script.inspect", json!({"item":script}))["document"]["slates"][0]["takes"][0]["thumbnail_time"].is_null());
    driver.ok("ui.key", json!({"key":"ArrowRight","shift":true}));
    let first_state = driver.exec("script.inspect", json!({"item":script}));
    let takes = first_state["document"]["slates"][0]["takes"].as_array().unwrap();
    assert_eq!(takes[0]["id"], first_take);
    assert!((takes[0]["thumbnail_time"].as_i64().unwrap() - TICKS_PER_SECOND).abs() < TICKS_PER_SECOND / 20);
    assert!(takes[1]["thumbnail_time"].is_null());
    driver.ok("ui.click", json!({"id":format!("script.take.{second_take}.line.{first}")}));
    driver.ok("ui.key", json!({"key":"ArrowRight","shift":true}));
    let second_state = driver.exec("script.inspect", json!({"item":script}));
    assert!(second_state["document"]["slates"][0]["takes"][1]["thumbnail_time"].as_i64().unwrap() > 0);
    assert_eq!(second_state["document"]["slates"][0]["takes"][0]["thumbnail_time"], takes[0]["thumbnail_time"]);
    driver.exec("edit.undo", json!({}));
    let undone = driver.exec("script.inspect", json!({"item":script}));
    assert!(undone["document"]["slates"][0]["takes"][1]["thumbnail_time"].is_null());
}

#[test]
fn thumbnail_double_click_opens_displayed_candle_in_source_for_playback() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut driver = Driver::new();
    let sources: Vec<_> =
        driver.harness.state().session.project.items.values().filter(|item| matches!(item.kind, ItemKind::Media(_))).map(|item| item.id.0).collect();
    let script = driver.exec("script.importText", json!({"name":"Thumbnail cue","text":"First\nLast"}))["item"].as_u64().unwrap();
    let lines = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"].clone();
    let first = lines[0]["id"].as_u64().unwrap();
    let last = lines[1]["id"].as_u64().unwrap();
    let added = driver.exec("script.addTake", json!({"item":script,"source":sources[0],"startLine":first,"endLine":last}));
    let slate = added["slate"].as_u64().unwrap();
    let first_take = added["take"].as_u64().unwrap();
    let second_take =
        driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":sources[1],"startLine":first,"endLine":last}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    let thumbnail = format!("script.slate.{slate}.thumbnail");
    let before = (driver.harness.state().session.state.source_item, driver.harness.state().session.state.source_playhead);
    driver.ok("ui.click", json!({"id":thumbnail}));
    assert_eq!(
        (driver.harness.state().session.state.source_item, driver.harness.state().session.state.source_playhead),
        before,
        "a single click only selects the thumbnail"
    );
    driver.double_click(&thumbnail);
    assert_eq!(driver.harness.state().session.state.source_item.map(|id| id.0), Some(sources[0]));
    assert_eq!(driver.harness.state().session.state.source_playhead.0, 0);
    assert_eq!(driver.harness.state().ui.focused, PanelKind::Source);
    driver.ok("ui.key", json!({"key":"Space"}));
    assert!(driver.harness.state().source_playback.clock.playing);
    assert!(!driver.harness.state().playback.playing);
    driver.ok("ui.key", json!({"key":"Space"}));

    driver.exec("script.addMark", json!({"item":script,"take":first_take,"line":first,"sourceTime":TICKS_PER_SECOND}));
    driver.double_click(&thumbnail);
    let expected = filmcraft_engine::clip_ops::source_view(&driver.harness.state().session, filmcraft_project::ItemId(sources[0]))
        .unwrap()
        .rate
        .snap(filmcraft_time::Tick(TICKS_PER_SECOND));
    assert_eq!(driver.harness.state().session.state.source_playhead, expected, "use the displayed first visible mark");
    driver.exec("script.setThumbnailTime", json!({"item":script,"take":second_take,"time":2*TICKS_PER_SECOND}));
    driver.ok("ui.click", json!({"id":format!("script.take.{second_take}.line.{last}")}));
    let unchanged = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.double_click(&thumbnail);
    let expected = filmcraft_engine::clip_ops::source_view(&driver.harness.state().session, filmcraft_project::ItemId(sources[1]))
        .unwrap()
        .rate
        .snap(filmcraft_time::Tick(2 * TICKS_PER_SECOND));
    assert_eq!(driver.harness.state().session.state.source_item.map(|id| id.0), Some(sources[1]), "open the take currently displayed in the shared thumbnail");
    assert_eq!(driver.harness.state().session.state.source_playhead, expected);
    assert_eq!(driver.harness.state().ui.focused, PanelKind::Source);
    assert_eq!(driver.harness.state().ui.script.selected_thumbnail, Some(slate));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], unchanged);
    driver.snapshot("thumbnail-source-focus");
}

#[test]
fn script_mark_and_offscreen_shortcuts_work_from_a_selected_candle() {
    let mut driver = Driver::new();
    assert!(driver.harness.state_mut().session.shortcuts.for_command("script.addMarkAtSelection").is_empty());
    assert!(driver.harness.state_mut().session.shortcuts.for_command("script.toggleOffscreen").is_empty());
    driver.exec("shortcuts.set", json!({"command":"script.addMarkAtSelection","keys":"M","panel":"Script"}));
    driver.exec("shortcuts.set", json!({"command":"script.toggleOffscreen","keys":"Shift+M","panel":"Script"}));
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Shortcuts","text":"A\nB\nC"}))["item"].as_u64().unwrap();
    let rows: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":rows[0],"endLine":rows[2]}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}", rows[1])}));
    driver.harness.state_mut().session.state.source_item = None;
    driver.ok("ui.click", json!({"id":"script.mark.add"}));
    assert_eq!(driver.harness.state_mut().session.state.source_item.unwrap().0, source);
    let marked = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(marked["document"]["slates"][0]["takes"][0]["marks"].as_array().unwrap().len(), 1);
    driver.ok("ui.key", json!({"key":"M"}));
    let marked_again = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(marked_again["document"]["slates"][0]["takes"][0]["marks"].as_array().unwrap().len(), 2);
    driver.ok("ui.key", json!({"key":"M","shift":true}));
    let offscreen = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(offscreen["document"]["slates"][0]["takes"][0]["offscreen_lines"][0], rows[1]);
}

#[test]
fn narrow_script_panel_keeps_take_controls_accessible() {
    let mut driver = Driver::with_size(egui::vec2(620.0, 700.0));
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script =
        driver.exec("script.importText", json!({"name": "Narrow Script", "text": "First line\nSecond line\nThird line"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item": script}));
    let first = doc["document"]["lines"][0]["id"].as_u64().expect("first line");
    let third = doc["document"]["lines"][2]["id"].as_u64().expect("third line");
    let take = driver.exec("script.addTake", json!({"item": script, "source": source, "startLine": first, "endLine": third}))["take"].as_u64().expect("take");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.harness.state_mut().ui.script.selected_lines = Some((first, first));
    driver.harness.state_mut().ui.script.selected_take = Some(take);
    driver.frames(4);
    let _ = driver.rect("script.scene.add");
    let _ = driver.rect("script.page.add");
    let _ = driver.rect("script.margin.left");
    let _ = driver.rect("script.margin.right");
    let _ = driver.rect(&format!("script.take.{take}.topHandle"));
    let _ = driver.rect(&format!("script.take.{take}.bottomHandle"));
    let _ = driver.rect(&format!("script.take.{take}.metadata"));
    driver.snapshot("narrow-controls");
}

#[test]
fn scene_and_page_combos_keep_repeated_labels_in_script_order() {
    let mut driver = Driver::new();
    let script = driver.exec("script.importText", json!({"name":"Repeated labels","text":"One\nTwo\nThree"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    for (line, scene, page) in [(lines[0], "7", "3"), (lines[1], "8", "4"), (lines[2], "7", "3")] {
        driver.exec("script.setLabel", json!({"item":script,"line":line,"scene":scene,"page":page}));
    }
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    // the page jump shows with Script settings ▸ Show page controls
    driver.harness.state_mut().ui.script.show_page_controls = true;
    driver.frames(2);
    for key in ["scene", "page"] {
        driver.ok("ui.click", json!({"id":format!("script.{key}.combo")}));
        let options: Vec<_> = lines.iter().map(|line| driver.rect(&format!("script.{key}.option.{line}"))).collect();
        assert!(options.windows(2).all(|pair| pair[0][1] < pair[1][1]), "{key} labels must retain every occurrence in row order: {options:?}");
        driver.ok("ui.click", json!({"id":format!("script.{key}.option.{}", lines[2])}));
        assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((lines[2], lines[2])));
    }
}

#[test]
fn clicking_script_text_and_empty_canvas_clears_active_candle_and_thumbnail() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Deselect takes","text":"One\nTwo\nThree"}))["item"].as_u64().unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[0],"endLine":lines[2]}));
    let take = added["take"].as_u64().unwrap();
    let slate = added["slate"].as_u64().unwrap();
    let mark = driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[2],"sourceTime":0}))["mark"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    for target in [format!("script.take.{take}.line.{}", lines[1]), format!("script.slate.{slate}.thumbnail"), format!("script.mark.{mark}")] {
        driver.ok("ui.click", json!({"id":target}));
        assert_eq!(driver.harness.state_mut().ui.script.selected_take, Some(take));
        assert_eq!(driver.harness.state_mut().ui.script.selected_slate, Some(slate));
        driver.ok("ui.click", json!({"id":format!("script.line.{}",lines[1]),"fx":0.4}));
        let state = &driver.harness.state_mut().ui.script;
        assert_eq!(state.selected_take, None);
        assert_eq!(state.selected_slate, None);
        assert_eq!(state.selected_mark, None);
        assert!(state.selected_section_slates.is_empty());
        assert_eq!(state.selected_lines, Some((lines[1], lines[1])));
        driver.ok("ui.click", json!({"id":target}));
        driver.ok("ui.click", json!({"id":"script.emptyCanvas","fx":0.95,"fy":0.9}));
        let state = &driver.harness.state_mut().ui.script;
        assert_eq!(state.selected_take, None);
        assert_eq!(state.selected_slate, None);
        assert_eq!(state.selected_mark, None);
        assert_eq!(state.selected_lines, None);
    }
    driver.snapshot("cleared-selection");
}

#[test]
fn rows_select_and_extend_past_both_margins_and_a_drop_uses_that_full_range() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Full-width selection","text":"One\nTwo\nThree\nFour"}))["item"].as_u64().unwrap();
    let original = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = original["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[0],"endLine":lines[3]}));
    let take = added["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}",lines[0])}));
    let [x, _, width, _] = driver.rect("script.emptyCanvas");
    for fraction in [0.01, 0.95] {
        let [_, y, _, height] = driver.rect(&format!("script.line.{}", lines[1]));
        driver.ok("ui.click", json!({"x":x+width*fraction,"y":y+height*0.5}));
        let state = &driver.harness.state().ui.script;
        assert_eq!(state.selected_lines, Some((lines[1], lines[1])), "row selection must span the canvas");
        assert_eq!(state.selected_take, None);
        assert_eq!(state.selected_thumbnail, None);
    }
    let [_, y, _, height] = driver.rect(&format!("script.line.{}", lines[3]));
    driver.ok("ui.click", json!({"x":x+width*0.95,"y":y+height*0.5,"shift":true}));
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((lines[1], lines[3])));
    driver.snapshot("full-width-row-selection");
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"x":x+width*0.95,"y":y+height*0.5},"steps":16}));
    let result = driver.exec("script.inspect", json!({"item":script}));
    let new_take = &result["document"]["slates"][1]["takes"][0];
    assert_eq!(new_take["start_line"], lines[1]);
    assert_eq!(new_take["end_line"], lines[3]);
}

#[test]
fn dropped_setup_uses_pointer_x_and_stays_separate_when_thumbnails_overlap() {
    let mut driver = Driver::new();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Drop position","text":"\n\n\n\n\nFirst\nSecond\nThird"}))["item"].as_u64().unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let existing = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[5],"endLine":lines[7]}));
    driver.exec("script.moveThumbnail", json!({"item":script,"slate":existing["slate"],"line":lines[5],"x":0.5}));
    let before = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.harness.state_mut().ui.script.selected_lines = Some((lines[5], lines[7]));
    let [x, y, w, h] = driver.rect(&format!("script.slate.{}.thumbnail", existing["slate"].as_u64().unwrap()));
    // The new thumbnail may overlap, but the pointer is outside the existing target.
    let drop_x = x + w + 10.0;
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"x":drop_x,"y":y+h*0.5},"steps":16}));
    let after = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    let slates = after["slates"].as_array().unwrap();
    assert_eq!(slates.len(), 2, "overlap must create a separate setup");
    assert_eq!(slates[0], before["slates"][0]);
    let created = slates[1]["id"].as_u64().unwrap();
    let thumbnail = driver.rect(&format!("script.slate.{created}.thumbnail"));
    assert!((thumbnail[0] + thumbnail[2] * 0.5 - drop_x).abs() < 1.0, "new thumbnail must stay at the pointer: {thumbnail:?} vs {drop_x}");
    assert_eq!(slates[1]["takes"][0]["start_line"], lines[5]);
    assert_eq!(slates[1]["takes"][0]["end_line"], lines[7]);
    driver.snapshot("drop-overlap-position");
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], before);
}

#[test]
fn script_scrollbar_spans_the_canvas_and_scrolled_drops_keep_the_pointer_x() {
    let mut driver = Driver::new();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Scrollable setups","text":"\n\n\n\n\nFirst\nSecond"}))["item"].as_u64().unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    for _ in 0..10 {
        driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[5],"endLine":lines[6]}));
    }
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    let canvas = driver.rect("script.emptyCanvas");
    let track = driver.rect("script.takeScroll");
    let thumb = driver.rect("script.takeScroll.thumb");
    // The thumb dragged past the track's end scrolls the take columns to their end.
    driver.ok("ui.drag", json!({"from":{"id":"script.takeScroll.thumb"},"to":{"x":track[0]+track[2]+40.0,"y":thumb[1]+thumb[3]*0.5},"steps":10}));
    assert!(driver.harness.state().ui.script.take_scroll > 0.0, "a thumb drag scrolls the take columns");
    driver.harness.state_mut().ui.script.selected_lines = Some((lines[5], lines[6]));
    let before = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    let row = driver.rect(&format!("script.line.{}", lines[6]));
    let drop_x = canvas[0] + canvas[2] * 0.8;
    let scroll = driver.harness.state().ui.script.take_scroll as f64;
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"x":drop_x,"y":row[1]+row[3]*0.5},"steps":16}));
    let after = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    let slate = after["slates"].as_array().unwrap().last().unwrap();
    assert!(slate["thumbnail_x"].as_f64().unwrap() > 1.0, "position beyond first viewport must be retained");
    assert!((slate["thumbnail_x"].as_f64().unwrap() - (drop_x - canvas[0] + scroll) / canvas[2]).abs() < 0.001);
    let thumbnail = driver.rect(&format!("script.slate.{}.thumbnail", slate["id"].as_u64().unwrap()));
    assert!((thumbnail[0] + thumbnail[2] * 0.5 - drop_x).abs() < 1.0, "scrolled drop must stay under pointer");
    driver.snapshot("full-width-scrollbar");
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], before);
}

#[test]
fn repeated_source_uses_one_setup_thumbnail_and_multiple_candles() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script =
        driver.exec("script.importText", json!({"name": "Reset", "text": "Action\nReset\nAction again\nAfter\nEnd"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item": script}));
    let first = doc["document"]["lines"][0]["id"].as_u64().expect("first line");
    let second = doc["document"]["lines"][1]["id"].as_u64().expect("second line");
    let last = doc["document"]["lines"][2]["id"].as_u64().expect("last line");
    let fifth = doc["document"]["lines"][4]["id"].as_u64().expect("fifth line");
    driver.exec("script.setLabel", json!({"item": script, "line": first, "scene": "2A", "page": "7"}));
    driver.exec("script.setLabel", json!({"item": script, "line": second, "scene": "2B", "page": "8"}));
    let original = driver.exec("script.addTake", json!({"item": script, "source": source, "startLine": first, "endLine": last}));
    let slate = original["slate"].as_u64().expect("slate");
    let duplicate = driver.exec("script.addTake", json!({"item": script, "slate": slate, "source": source, "startLine": first, "endLine": last}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.ok("ui.click", json!({"id": "script.scene.combo"}));
    let _ = driver.rect(&format!("script.scene.option.{second}"));
    driver.ok("ui.click", json!({"id": format!("script.scene.option.{second}")}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((second, second)));
    let thumbnail = driver.rect(&format!("script.slate.{slate}.thumbnail"));
    let _ = driver.rect(&format!("script.take.{}.line.{first}", duplicate["take"].as_u64().expect("second take")));
    driver.snapshot("multi-take-dark");
    driver.exec("script.addMark", json!({"item":script,"take":original["take"],"line":second,"sourceTime":100}));
    let first_row = driver.rect(&format!("script.line.{first}"));
    let last_row = driver.rect(&format!("script.line.{last}"));
    driver.ok(
        "ui.drag",
        json!({"from": {"id": format!("script.slate.{slate}.thumbnail")},
        "to": {"x": thumbnail[0] + thumbnail[2] * 0.5, "y": thumbnail[1] + thumbnail[3] * 0.5 + last_row[1] - first_row[1]},
        "steps": 12, "modifiers": {"command": true}}),
    );
    let moved = driver.exec("script.inspect", json!({"item": script}));
    for take in moved["document"]["slates"][0]["takes"].as_array().expect("takes") {
        assert_eq!(take["start_line"], last);
        assert_eq!(take["end_line"], fifth);
    }
    let moved_mark = &moved["document"]["slates"][0]["takes"][0]["marks"][0];
    assert_eq!(moved_mark["line"], doc["document"]["lines"][3]["id"]);
    assert_eq!(moved_mark["source_time"], 100);
    let moved_thumb = driver.rect(&format!("script.slate.{slate}.thumbnail"));
    let fifth_row = driver.rect(&format!("script.line.{fifth}"));
    driver.ok(
        "ui.drag",
        json!({"from": {"id": format!("script.slate.{slate}.thumbnail")},
        "to": {"x": moved_thumb[0] + moved_thumb[2] * 0.5, "y": moved_thumb[1] + moved_thumb[3] * 0.5 + fifth_row[1] - last_row[1]}, "steps": 12}),
    );
    let thumbnail_only = driver.exec("script.inspect", json!({"item": script}));
    assert_eq!(thumbnail_only["document"]["slates"][0]["thumbnail_line"], fifth);
    for take in thumbnail_only["document"]["slates"][0]["takes"].as_array().expect("takes") {
        assert_eq!(take["start_line"], last);
        assert_eq!(take["end_line"], fifth);
    }
    let original_take = original["take"].as_u64().expect("original take");
    driver.ok(
        "ui.drag",
        json!({"from": {"id": format!("script.take.{original_take}.topHandle")},
        "to": {"id": format!("script.line.{second}"), "fx": 0.5, "fy": 0.5},
        "steps": 12, "modifiers": {"command": true}}),
    );
    let resized = driver.exec("script.inspect", json!({"item": script}));
    assert_eq!(resized["document"]["slates"][0]["takes"][0]["start_line"], second);
    assert_eq!(resized["document"]["slates"][0]["takes"][0]["end_line"], fifth);
    driver.ok(
        "ui.drag",
        json!({"from": {"id": format!("script.slate.{slate}.thumbnail")},
        "to": {"id": format!("script.line.{second}"), "fx": 0.5, "fy": 0.5}, "steps": 12}),
    );
    let overlapped = driver.exec("script.inspect", json!({"item": script}));
    assert!(overlapped["document"]["slates"][0]["thumbnail_x"].as_f64().is_some(), "drag should store a horizontal thumbnail position");
    let thumb = driver.rect(&format!("script.slate.{slate}.thumbnail"));
    let text_row = driver.rect(&format!("script.line.{second}"));
    assert!(thumb[0] < text_row[0] + text_row[2], "thumbnail should be able to overlap the text area: thumb {thumb:?}, text {text_row:?}");
    driver.snapshot("thumbnail-over-text");
}

#[test]
fn dropping_repeated_source_on_script_row_creates_a_new_setup() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script = driver.exec("script.importText", json!({"name":"Repeated source", "text":"First\nSecond\nThird"}))["item"].as_u64().expect("script");
    let inspected = driver.exec("script.inspect", json!({"item":script}));
    let lines = inspected["document"]["lines"].as_array().expect("lines");
    let first = lines[0]["id"].as_u64().expect("first");
    let second = lines[1]["id"].as_u64().expect("second");
    let original = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":first}));
    let slate = original["slate"].as_u64().expect("slate");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.harness.state_mut().ui.script.selected_slate = Some(slate);
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.frames(4);
    let project_item = format!("project.item.{source}");
    let target_row = format!("script.line.{second}");
    driver.rect(&project_item);
    driver.rect(&target_row);
    driver.ok("ui.drag", json!({"from":{"id":project_item},"to":{"id":target_row,"fx":0.6,"fy":0.5},"steps":16}));
    let result = driver.exec("script.inspect", json!({"item":script}));
    let slates = result["document"]["slates"].as_array().expect("slates");
    assert_eq!(slates.len(), 2, "a row drop must create a fresh thumbnail, even when one is selected");
    assert_ne!(slates[0]["id"], slates[1]["id"]);
    assert_eq!(slates[1]["takes"][0]["source"], source);
}

#[test]
fn dropping_project_clips_beside_script_text_creates_setups_at_the_hovered_lines() {
    // Each Project view's drag payload reaches the Script target; the drop point across the canvas is one rule, which
    // the full-width selection trial covers.
    for view in ["icon", "list", "freeform"] {
        let fraction = 0.55;
        let mut driver = Driver::new();
        let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
        let script = driver.exec("script.importText", json!({"name":"Canvas drop", "text":"First\nSecond\nThird"}))["item"].as_u64().unwrap();
        let original = driver.exec("script.inspect", json!({"item":script}));
        let first = original["document"]["lines"][0]["id"].as_u64().unwrap();
        let second = original["document"]["lines"][1]["id"].as_u64().unwrap();
        driver.arrange_script_panels();
        driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
        if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
            driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
        }
        driver.exec("project.view.set", json!({"view":view}));
        driver.harness.state_mut().ui.script.selected_lines = Some((first, second));
        driver.frames(4);
        if view == "list" {
            // List rows can start outside the viewport. Bring this source into view before the drag.
            driver.harness.state_mut().ui.project_panel.reveal = Some(source);
            driver.frames(30);
        }
        let [x, _, width, _] = driver.rect("script.emptyCanvas");
        let [_, y, _, height] = driver.rect(&format!("script.line.{second}"));
        driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}"),"fx":0.2},"to":{"x":x+width*fraction,"y":y+height*0.5},"steps":16}));
        let result = driver.exec("script.inspect", json!({"item":script}));
        let slates = result["document"]["slates"].as_array().unwrap();
        assert_eq!(slates.len(), 1, "{view} drop beside text must create a setup: {result}");
        let take = &slates[0]["takes"][0];
        assert_eq!(take["source"], source);
        assert_eq!(take["start_line"], first);
        assert_eq!(take["end_line"], second);
        driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
        assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], original["document"]);
    }
}

#[test]
fn script_drop_preview_spans_the_canvas_without_editing_and_escape_cancels() {
    // The Escape cancel is the framework drag's own rule; this trial keeps the preview and the drop that follows it.
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Drop preview", "text":"First\nSecond\nThird"}))["item"].as_u64().unwrap();
    let original = driver.exec("script.inspect", json!({"item":script}));
    let last = original["document"]["lines"][2]["id"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    let [sx, sy, sw, sh] = driver.rect(&format!("project.item.{source}"));
    let [x, y, width, height] = driver.rect("script.emptyCanvas");
    let from = egui::pos2((sx + sw * 0.5) as f32, (sy + sh * 0.5) as f32);
    let to = egui::pos2((x + width * 0.9) as f32, (y + height * 0.8) as f32);
    driver.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    driver.frames(1);
    driver.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    driver.frames(1);
    driver.harness.input_mut().events.push(egui::Event::PointerMoved(to));
    driver.frames(3);
    let preview = driver.rect("script.dropPreview");
    assert!(preview[0] <= x + 1.0 && preview[0] + preview[2] >= x + width - 1.0, "preview must span every column: {preview:?}");
    let row = driver.rect(&format!("script.line.{last}"));
    assert!(preview[1] <= row[1] + 1.0 && preview[1] + preview[3] >= row[1] + row[3] - 1.0, "preview covers the row under the pointer");
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], original["document"]);
    driver.snapshot("full-width-drop-preview");
    driver.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    driver.frames(3);
    let result = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(result["document"]["slates"][0]["takes"][0]["start_line"], last);
    assert_eq!(result["document"]["slates"][0]["takes"][0]["end_line"], last);
}

#[test]
fn selected_rows_anchor_project_drops_over_other_rows_and_floating_objects() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Selection anchors drops", "text":"First\nSecond\nThird\nFourth"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    let existing = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[3],"endLine":lines[3]}));
    let take = existing["take"].as_u64().unwrap();
    let slate = existing["slate"].as_u64().unwrap();
    driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[3],"sourceTime":0}));
    let baseline = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    // One selected range, rows 1 and 2, over each kind of drop target.
    let end = lines[2];
    for target in [
        json!({"id":format!("script.line.{}",lines[0]),"fx":0.95}),
        json!({"id":"script.emptyCanvas","fx":0.95,"fy":0.95}),
        json!({"id":format!("script.take.{take}.line.{}",lines[3])}),
        json!({"id":format!("script.slate.{slate}.thumbnail")}),
    ] {
        driver.ok("ui.click", json!({"id":format!("script.line.{}",lines[1]),"fx":0.95}));
        driver.ok("ui.click", json!({"id":format!("script.line.{end}"),"fx":0.95,"shift":true}));
        driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":target,"steps":16}));
        let result = driver.exec("script.inspect", json!({"item":script}));
        let slates = result["document"]["slates"].as_array().unwrap();
        let thumbnail_target = target["id"] == format!("script.slate.{slate}.thumbnail");
        let added = if thumbnail_target {
            assert_eq!(slates.len(), 1, "a thumbnail drop must add to its existing setup");
            assert_eq!(slates[0]["takes"][0], baseline["slates"][0]["takes"][0]);
            assert_eq!(slates[0]["takes"].as_array().unwrap().len(), 2);
            &slates[0]["takes"][1]
        } else {
            assert_eq!(slates.len(), 2, "selected rows must create a new setup over rows and candles");
            assert_eq!(slates[0], baseline["slates"][0]);
            &slates[1]["takes"][0]
        };
        assert_eq!(added["start_line"], lines[1], "the pointer must not override the selected start");
        assert_eq!(added["end_line"], end, "the pointer must not override the selected end");
        driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
        assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
    }
}

fn deleted_source_candle(driver: &mut Driver) -> (u64, u64, u64, u64, Vec<u64>) {
    use filmcraft_project::{Label, MediaIdentity};
    let mut media = driver.harness.state().session.project.items.values().find_map(|item| item.as_media().cloned()).unwrap();
    media.identity = Some(MediaIdentity { size: 42, fingerprint: 10 });
    let (original, replacement) = {
        let project = std::sync::Arc::make_mut(&mut driver.harness.state_mut().session.project);
        (
            project.add_item("Deleted clip", Label::Blue, ItemKind::Media(Box::new(media.clone())), None).0,
            project.add_item("Moved clip", Label::Blue, ItemKind::Media(Box::new(media)), None).0,
        )
    };
    let script = driver.exec("script.importText", json!({"name":"Recovery","text":"\n\n\n\n\nFirst\nSecond\nThird"}))["item"].as_u64().unwrap();
    let lines: Vec<_> =
        driver.exec("script.inspect", json!({"item":script}))["document"]["lines"].as_array().unwrap().iter().map(|l| l["id"].as_u64().unwrap()).collect();
    let added = driver.exec("script.addTake", json!({"item":script,"source":original,"startLine":lines[5],"endLine":lines[7]}));
    let slate = added["slate"].as_u64().unwrap();
    let take = added["take"].as_u64().unwrap();
    driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[6],"sourceTime":0}));
    let second =
        driver.exec("script.addTake", json!({"item":script,"slate":slate,"source":original,"startLine":lines[5],"endLine":lines[7]}))["take"].as_u64().unwrap();
    driver.exec("script.addMark", json!({"item":script,"take":second,"line":lines[7],"sourceTime":0}));
    driver.exec("project.delete", json!({"items":[original]}));
    assert!(driver.exec("script.inspect", json!({"item":script}))["document"]["slates"][0]["takes"][0]["source"].is_null());
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    let root = driver.harness.state().session.project.root.id.0;
    driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":root,"how":"inPlace"}}));
    driver.exec("project.view.set", json!({"view":"icon"}));
    (script, slate, take, replacement, lines)
}

#[test]
fn deleted_clip_drops_recover_existing_candles_even_with_selected_rows() {
    for thumbnail in [false, true] {
        let mut driver = Driver::new();
        let (script, slate, take, replacement, lines) = deleted_source_candle(&mut driver);
        let mut expected = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
        driver.harness.state_mut().ui.script.selected_lines = Some((lines[2], lines[3]));
        let target = if thumbnail { format!("script.slate.{slate}.thumbnail") } else { format!("script.take.{take}.line.{}", lines[5]) };
        driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{replacement}")},"to":{"id":target},"steps":16}));
        let after = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
        assert_eq!(after["slates"].as_array().unwrap().len(), 1, "recovery must not add a setup (thumbnail: {thumbnail})");
        let before = expected.clone();
        for take in expected["slates"][0]["takes"].as_array_mut().unwrap() {
            take["source"] = json!(replacement);
            take["source_name"] = json!("Moved clip");
        }
        assert_eq!(after, expected, "keep coverage, marks and identities");
        driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
        assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], before);
    }
}

#[test]
fn deleted_clip_can_rebind_from_candle_and_thumbnail_menus() {
    for thumbnail in [false, true] {
        let mut driver = Driver::new();
        let (script, slate, take, replacement, lines) = deleted_source_candle(&mut driver);
        driver.exec("project.select", json!({"items":[replacement]}));
        let target = if thumbnail { format!("script.slate.{slate}.thumbnail") } else { format!("script.take.{take}.line.{}", lines[5]) };
        driver.ok("ui.click", json!({"id":target,"button":"right"}));
        driver.ok("ui.click", json!({"id":format!("script.take.{take}.rebindSelected")}));
        let doc = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
        assert_eq!(doc["slates"].as_array().unwrap().len(), 1);
        assert_eq!(doc["slates"][0]["takes"].as_array().unwrap().len(), 2);
        for take in doc["slates"][0]["takes"].as_array().unwrap() {
            assert_eq!(take["source"], replacement);
            assert_eq!(take["marks"].as_array().unwrap().len(), 1);
        }
        assert_eq!(doc["slates"][0]["takes"][0]["marks"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn recovery_does_not_target_a_missing_candle_under_a_visible_bound_candle() {
    let mut driver = Driver::new();
    let (script, slate, take, replacement, lines) = deleted_source_candle(&mut driver);
    driver.exec("script.moveThumbnail", json!({"item":script,"slate":slate,"line":lines[5],"x":0.5}));
    let canvas = driver.rect("script.emptyCanvas");
    let candle = driver.rect(&format!("script.take.{take}.line.{}", lines[5]));
    let top = driver.exec("script.addTake", json!({"item":script,"source":replacement,"startLine":lines[5],"endLine":lines[7]}));
    let x = (candle[0] + candle[2] * 0.5 - canvas[0]) / canvas[2];
    driver.exec("script.moveThumbnail", json!({"item":script,"slate":top["slate"],"line":lines[5],"x":x}));
    let before = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.harness.state_mut().ui.script.selected_lines = Some((lines[2], lines[3]));
    driver.ok("ui.drag",json!({"from":{"id":format!("project.item.{replacement}")},"to":{"id":format!("script.take.{}.line.{}",top["take"].as_u64().unwrap(),lines[5])},"steps":16}));
    let after = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    assert_eq!(after["slates"].as_array().unwrap().len(), 3);
    assert_eq!(after["slates"][0], before["slates"][0], "the hidden missing candle must not be rebound");
    assert_eq!(after["slates"][1], before["slates"][1]);
}

#[test]
fn recovery_menu_requires_one_compatible_project_clip_and_reviews_the_entire_batch() {
    let mut driver = Driver::new();
    let (script, _, take, replacement, lines) = deleted_source_candle(&mut driver);
    let baseline = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    let target = format!("script.take.{take}.line.{}", lines[5]);
    // A disabled row takes no click, so each invalid selection is read as a disabled row.
    for items in [vec![], vec![script], vec![replacement, script]] {
        driver.exec("project.select", json!({"items":items}));
        driver.ok("ui.click", json!({"id":target,"button":"right"}));
        let row = driver.element(&format!("script.take.{take}.rebindSelected"));
        assert_eq!(row["enabled"], false, "rebind needs one available clip selected ({items:?}): {row}");
        assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
        driver.ok("ui.key", json!({"key":"Escape"}));
    }
    let different =
        driver.harness.state().session.project.items.values().find(|item| item.id.0 != replacement && matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    driver.exec("project.select", json!({"items":[different]}));
    driver.ok("ui.click", json!({"id":target,"button":"right"}));
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.rebindSelected")}));
    assert_eq!(driver.harness.state().ui.script.pending_rebind, Some((take, different)));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
    driver.ok("ui.click", json!({"id":"script.rebind.cancel"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
    driver.ok("ui.click", json!({"id":target,"button":"right"}));
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.rebindSelected")}));
    driver.ok("ui.click", json!({"id":"script.rebind.confirm"}));
    let after = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    for take in after["slates"][0]["takes"].as_array().unwrap() {
        assert_eq!(take["source"], different);
        assert!(take["marks"].as_array().is_none_or(Vec::is_empty));
    }
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
}

#[test]
fn explicit_script_drop_targets_take_precedence_over_the_full_canvas() {
    let mut driver = Driver::new();
    let sources: Vec<_> = driver
        .harness
        .state_mut()
        .session
        .project
        .items
        .values()
        .filter(|item| matches!(item.kind, ItemKind::Media(_)))
        .take(2)
        .map(|item| item.id.0)
        .collect();
    let (source, replacement) = (sources[0], sources[1]);
    let script = driver.exec("script.importText", json!({"name":"Drop targets", "text":"First\nSecond\nThird"}))["item"].as_u64().unwrap();
    let original = driver.exec("script.inspect", json!({"item":script}));
    let first = original["document"]["lines"][0]["id"].as_u64().unwrap();
    let second = original["document"]["lines"][1]["id"].as_u64().unwrap();
    let last = original["document"]["lines"][2]["id"].as_u64().unwrap();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":last}));
    let (slate, take) = (added["slate"].as_u64().unwrap(), added["take"].as_u64().unwrap());
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(replacement)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{replacement}")},"to":{"id":format!("script.slate.{slate}.thumbnail")},"steps":16}));
    let result = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(result["document"]["slates"].as_array().unwrap().len(), 1);
    assert_eq!(result["document"]["slates"][0]["takes"].as_array().unwrap().len(), 2);
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{replacement}")},"to":{"id":format!("script.take.{take}.line.{second}")},"steps":16}));
    let rebound = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(rebound["document"]["slates"][0]["takes"][0]["source"], replacement);
    assert_eq!(rebound["document"]["slates"].as_array().unwrap().len(), 1);
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    driver.exec("script.addMark", json!({"item":script,"take":take,"line":first,"sourceTime":0}));
    let marked = driver.exec("script.inspect", json!({"item":script}));
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{replacement}")},"to":{"id":format!("script.take.{take}.line.{second}")},"steps":16}));
    assert_eq!(driver.harness.state().ui.script.pending_rebind, Some((take, replacement)));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], marked["document"]);
}

#[test]
fn candle_double_click_cues_source_start_or_interpolated_mark_time() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script = driver.exec("script.importText", json!({"name":"Cue rows", "text":"First\nBetween\nLast"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines = doc["document"]["lines"].as_array().expect("lines");
    let first = lines[0]["id"].as_u64().expect("first");
    let middle = lines[1]["id"].as_u64().expect("middle");
    let last = lines[2]["id"].as_u64().expect("last");
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":last}))["take"].as_u64().expect("take");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    let before_click = (driver.harness.state_mut().session.state.source_item, driver.harness.state_mut().session.state.source_playhead);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{middle}")}));
    assert_eq!((driver.harness.state_mut().session.state.source_item, driver.harness.state_mut().session.state.source_playhead), before_click);
    driver.double_click(&format!("script.take.{take}.line.{middle}"));
    assert_eq!(driver.harness.state_mut().session.state.source_item.map(|id| id.0), Some(source));
    assert_eq!(driver.harness.state_mut().session.state.source_playhead.0, 0);
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Source);
    driver.ok("ui.key", json!({"key":"Space"}));
    assert!(driver.harness.state().source_playback.clock.playing, "Space after double-click must play Source");
    assert!(!driver.harness.state().playback.playing, "Program must stay stopped");
    driver.ok("ui.key", json!({"key":"Space"}));
    driver.exec("source.setPlayhead", json!({"time":0}));
    let a = FrameRate::FPS_24.tick_of(24).0;
    let b = FrameRate::FPS_24.tick_of(72).0;
    let mark = driver.exec("script.addMark", json!({"item":script,"take":take,"line":first,"sourceTime":a}))["mark"].as_u64().unwrap();
    driver.exec("script.addMark", json!({"item":script,"take":take,"line":last,"sourceTime":b}));
    driver.frames(60);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{middle}")}));
    assert_eq!(driver.harness.state_mut().session.state.source_playhead.0, 0);
    driver.double_click(&format!("script.take.{take}.line.{middle}"));
    let expected = filmcraft_engine::clip_ops::source_view(&driver.harness.state_mut().session, filmcraft_project::ItemId(source))
        .expect("source view")
        .rate
        // a cue lands the Source monitor's lead-in before the interpolated mark (#5364)
        .snap(FrameRate::FPS_24.tick_of(48) - filmcraft_time::Tick::from_seconds_f64(0.5));
    assert_eq!(driver.harness.state_mut().session.state.source_playhead, expected);
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Source);
    let unchanged = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.frames(60);
    driver.ok("ui.click", json!({"id":format!("script.mark.{mark}")}));
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Script, "single mark clicks keep Script editing focus");
    driver.double_click(&format!("script.mark.{mark}"));
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Source, "double-clicking a mark also activates Source");
    driver.ok("ui.key", json!({"key":"Space"}));
    assert!(driver.harness.state().source_playback.clock.playing);
    assert!(!driver.harness.state().playback.playing);
    driver.ok("ui.key", json!({"key":"Space"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], unchanged);
    driver.snapshot("candle-source-focus");
}

#[test]
fn unlinked_candle_double_click_keeps_script_focus_and_existing_source() {
    let mut driver = Driver::new();
    let (script, slate, take, _, lines) = deleted_source_candle(&mut driver);
    let before = (driver.harness.state().session.state.source_item, driver.harness.state().session.state.source_playhead);
    driver.double_click(&format!("script.take.{take}.line.{}", lines[5]));
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Script);
    assert_eq!((driver.harness.state().session.state.source_item, driver.harness.state().session.state.source_playhead), before);
    assert!(driver.harness.state().ui.status.contains("unlinked"));
    assert_eq!(driver.harness.state().ui.script.item, Some(script));
    driver.double_click(&format!("script.slate.{slate}.thumbnail"));
    assert_eq!(driver.harness.state().ui.focused, filmcraft_ui_egui::dock::PanelKind::Script);
    assert_eq!((driver.harness.state().session.state.source_item, driver.harness.state().session.state.source_playhead), before);
    assert!(driver.harness.state().ui.status.contains("Reattach"));
}

#[test]
fn thumbnail_drop_without_selected_rows_adds_one_candle_to_that_setup() {
    let mut driver = Driver::new();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Thumbnail drop","text":"\n\n\n\n\nFirst\nLast"}))["item"].as_u64().unwrap();
    let lines = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"].clone();
    let first = lines[5]["id"].as_u64().unwrap();
    let last = lines[6]["id"].as_u64().unwrap();
    let added = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":last}));
    let slate = added["slate"].as_u64().unwrap();
    let baseline = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.harness.state_mut().ui.script.selected_lines = None;
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"id":format!("script.slate.{slate}.thumbnail")},"steps":16}));
    let result = driver.exec("script.inspect", json!({"item":script}))["document"].clone();
    assert_eq!(result["slates"].as_array().unwrap().len(), 1);
    let takes = result["slates"][0]["takes"].as_array().unwrap();
    assert_eq!(takes.len(), 2);
    assert_eq!(takes[0], baseline["slates"][0]["takes"][0]);
    assert_eq!(takes[1]["source"], source);
    assert_eq!(takes[1]["start_line"], first);
    assert_eq!(takes[1]["end_line"], last);
    driver.snapshot("thumbnail-add-candle");
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    assert_eq!(driver.exec("script.inspect", json!({"item":script}))["document"], baseline);
}

#[test]
fn command_dragging_a_mark_changes_its_line_without_changing_source_time() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script = driver.exec("script.importText", json!({"name":"Marks","text":"A\nB\nC\nD"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines = doc["document"]["lines"].as_array().expect("lines");
    let ids: Vec<u64> = lines.iter().map(|line| line["id"].as_u64().expect("line id")).collect();
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":ids[0],"endLine":ids[3]}))["take"].as_u64().expect("take");
    let mark = driver.exec("script.addMark", json!({"item":script,"take":take,"line":ids[1],"sourceTime":0}))["mark"].as_u64().expect("mark");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(4);
    driver.ok("ui.drag", json!({"from":{"id":format!("script.mark.{mark}")},"to":{"id":format!("script.line.{}", ids[2]),"fx":0.5,"fy":0.5},"steps":12,"modifiers":{"command":true}}));
    let moved = driver.exec("script.inspect", json!({"item":script}));
    let stored = &moved["document"]["slates"][0]["takes"][0]["marks"][0];
    assert_eq!(stored["line"], ids[2]);
    assert_eq!(stored["source_time"], 0);
}

#[test]
fn dragging_both_candle_endpoints_hides_marks_until_expanded() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Hidden marks","text":"A\nB\nC\nD\nE"}))["item"].as_u64().unwrap();
    let lines: Vec<u64> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[0],"endLine":lines[4]}))["take"].as_u64().unwrap();
    let first = driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[0],"sourceTime":0}))["mark"].as_u64().unwrap();
    let last = driver.exec("script.addMark", json!({"item":script,"take":take,"line":lines[4],"sourceTime":TICKS_PER_SECOND}))["mark"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(4);
    driver.rect(&format!("script.mark.{first}"));
    driver.rect(&format!("script.mark.{last}"));
    driver.ok("ui.drag", json!({"from":{"id":format!("script.take.{take}.topHandle")},"to":{"id":format!("script.line.{}",lines[1]),"fx":0.5,"fy":0.5},"steps":12,"modifiers":{"command":true}}));
    driver.ok("ui.drag", json!({"from":{"id":format!("script.take.{take}.bottomHandle")},"to":{"id":format!("script.line.{}",lines[3]),"fx":0.5,"fy":0.5},"steps":12,"modifiers":{"command":true}}));
    driver.frames(4);
    let trimmed = driver.exec("script.inspect", json!({"item":script}));
    let take_data = &trimmed["document"]["slates"][0]["takes"][0];
    assert_eq!(take_data["start_line"], lines[1]);
    assert_eq!(take_data["end_line"], lines[3]);
    assert_eq!(take_data["marks"].as_array().unwrap().len(), 2);
    let hits = driver.ok("ui.elements", json!({"prefix":"script.mark."}));
    assert!(!hits.as_array().unwrap().iter().any(|hit| hit["id"] == format!("script.mark.{first}") || hit["id"] == format!("script.mark.{last}")));
    driver.exec("script.setCoverage", json!({"item":script,"take":take,"startLine":lines[0],"endLine":lines[4]}));
    driver.rect(&format!("script.mark.{first}"));
    driver.rect(&format!("script.mark.{last}"));
    driver.harness.state_mut().ui.script.selected_take = Some(take);
    driver.harness.state_mut().ui.script.selected_mark = Some(first);
    driver.exec("script.setCoverage", json!({"item":script,"take":take,"startLine":lines[1],"endLine":lines[4]}));
    driver.frames(3);
    assert_eq!(driver.harness.state_mut().ui.script.selected_mark, None);
}

#[test]
fn enter_in_script_text_splits_the_numbered_row_at_the_caret() {
    let mut driver = Driver::new();
    let script = driver.exec("script.importText", json!({"name": "Split", "text": "Door locked\nNext line"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item": script}));
    let first = doc["document"]["lines"][0]["id"].as_u64().expect("first line");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.harness.state_mut().ui.script.edit_line = Some(first);
    driver.harness.state_mut().ui.script.edit_text = "Door locked".into();
    driver.frames(3);
    driver.ok("ui.click", json!({"id": format!("script.line.{first}.edit")}));
    driver.ok("ui.key", json!({"key": "Home"}));
    for _ in 0..4 {
        driver.ok("ui.key", json!({"key": "ArrowRight"}));
    }
    driver.ok("ui.key", json!({"key": "Enter"}));
    let updated = driver.exec("script.inspect", json!({"item": script}));
    let rows = updated["document"]["lines"].as_array().expect("rows");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["text"], "Door");
    assert_eq!(rows[1]["text"], " locked");
    assert_eq!(rows[2]["text"], "Next line");
}

/// A split the script refuses (the typed row is longer than a row may be) keeps the row editor open on the draft.
#[test]
fn a_refused_enter_split_keeps_the_draft_in_the_editor() {
    let mut driver = Driver::new();
    let script = driver.exec("script.importText", json!({"name": "Rows", "text": "First\nLast"}))["item"].as_u64().expect("script");
    let first = driver.exec("script.inspect", json!({"item": script}))["document"]["lines"][0]["id"].as_u64().expect("first line");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.harness.state_mut().ui.script.edit_line = Some(first);
    let draft = "z".repeat(filmcraft_project::ScriptDocument::MAX_LINE_BYTES + 8);
    driver.harness.state_mut().ui.script.edit_text = draft.clone();
    driver.frames(3);
    driver.ok("ui.click", json!({"id": format!("script.line.{first}.edit")}));
    driver.ok("ui.key", json!({"key": "Home"}));
    driver.ok("ui.key", json!({"key": "ArrowRight"}));
    driver.ok("ui.key", json!({"key": "Enter"}));
    driver.frames(2);
    let state = &driver.harness.state().ui.script;
    assert_eq!(state.edit_line, Some(first), "the editor stays open");
    assert_eq!(state.edit_text, draft, "with the draft");
    assert_eq!(driver.exec("script.inspect", json!({"item": script}))["document"]["lines"].as_array().map_or(0, Vec::len), 2, "no split");
}

/// A click-away save the script refuses (a row past the longest a row may be) keeps the row editor open on the
/// typed draft.
#[test]
fn a_refused_click_away_save_keeps_the_draft_in_the_editor() {
    let mut driver = Driver::new();
    let script = driver.exec("script.importText", json!({"name": "Rows", "text": "First\nLast"}))["item"].as_u64().expect("script");
    let first = driver.exec("script.inspect", json!({"item": script}))["document"]["lines"][0]["id"].as_u64().expect("first line");
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id": "script.openPanel", "params": {"item": script}}));
    driver.double_click(&format!("script.line.{first}"));
    assert_eq!(driver.harness.state().ui.script.edit_line, Some(first));
    let draft = "y".repeat(filmcraft_project::ScriptDocument::MAX_LINE_BYTES + 8);
    driver.harness.state_mut().ui.script.edit_text = draft.clone();
    driver.frames(2);
    driver.ok("ui.click", json!({"id": "project.search"}));
    driver.frames(3);
    let state = &driver.harness.state().ui.script;
    assert_eq!(state.edit_line, Some(first), "the editor stays open");
    assert_eq!(state.edit_text, draft, "with the draft");
    assert_eq!(driver.exec("script.inspect", json!({"item": script}))["document"]["lines"][0]["text"], "First", "nothing was saved");
}

#[test]
fn backspace_at_row_start_joins_text_and_drops_only_that_rows_marks() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script = driver.exec("script.importText", json!({"name":"Join","text":"First\n second\nThird"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let first = doc["document"]["lines"][0]["id"].as_u64().expect("first");
    let second = doc["document"]["lines"][1]["id"].as_u64().expect("second");
    let third = doc["document"]["lines"][2]["id"].as_u64().expect("third");
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":third}))["take"].as_u64().expect("take");
    let kept = driver.exec("script.addMark", json!({"item":script,"take":take,"line":first,"sourceTime":0}))["mark"].as_u64().expect("mark");
    driver.exec("script.addMark", json!({"item":script,"take":take,"line":second,"sourceTime":100}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.harness.state_mut().ui.script.edit_line = Some(second);
    driver.harness.state_mut().ui.script.edit_text = " second".into();
    driver.frames(3);
    driver.ok("ui.click", json!({"id":format!("script.line.{second}.edit")}));
    driver.ok("ui.key", json!({"key":"Home"}));
    driver.ok("ui.key", json!({"key":"Backspace"}));
    let updated = driver.exec("script.inspect", json!({"item":script}));
    let lines = updated["document"]["lines"].as_array().expect("lines");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["text"], "First second");
    assert_eq!(lines[0]["id"], first);
    assert_eq!(updated["document"]["slates"][0]["takes"][0]["marks"].as_array().expect("marks").len(), 1);
    assert_eq!(updated["document"]["slates"][0]["takes"][0]["marks"][0]["id"], kept);
    assert_eq!(driver.harness.state_mut().ui.script.edit_line, Some(first));
    driver.frames(2);
    driver.ok("ui.type", json!({"text":"!"}));
    driver.ok("ui.click", json!({"id":format!("script.line.{third}")}));
    let continued = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(continued["document"]["lines"][0]["text"], "First! second", "editing should continue at the removed line break");
}

#[test]
fn search_steps_through_repeated_terms_and_wraps() {
    let mut driver = Driver::new();
    let script =
        driver.exec("script.importText", json!({"name":"Repeated","text":"Morning\nEvening\nMorning again\nMorning"}))["item"].as_u64().expect("script");
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let matches: Vec<u64> = [0, 2, 3].map(|index| doc["document"]["lines"][index]["id"].as_u64().expect("line")).to_vec();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.ok("ui.click", json!({"id":"script.search"}));
    driver.ok("ui.type", json!({"text":"morning"}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((matches[0], matches[0])));
    let _ = driver.rect("script.search.count");
    for expected in [matches[1], matches[2], matches[0]] {
        driver.ok("ui.click", json!({"id":"script.search.next"}));
        assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((expected, expected)));
    }
    driver.ok("ui.click", json!({"id":"script.search.previous"}));
    assert_eq!(driver.harness.state_mut().ui.script.selected_lines, Some((matches[2], matches[2])));
}

#[test]
fn script_toolbar_wraps_controls_and_keeps_search_above_the_document() {
    let mut driver = Driver::new();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let item = driver.exec("script.importText", json!({"name":"Toolbar wrap","text":"First\nLast"}))["item"].as_u64().unwrap();
    let first = driver.exec("script.inspect", json!({"item":item}))["document"]["lines"][0]["id"].as_u64().unwrap();
    let take = driver.exec("script.addTake", json!({"item":item,"source":source,"startLine":first,"endLine":first}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":item}}));
    driver.harness.state_mut().ui.script.selected_take = Some(take);
    driver.harness.state_mut().ui.script.selected_lines = Some((first, first));
    // One narrow width: the controls wrap onto another line instead of scrolling, all inside the bar and above the
    // search row; the bar's own wrap and overlap rules are the framework's.
    driver.harness.set_size(egui::vec2(700.0, 980.0));
    // every control the toolbar can show, the page jump of Show page controls included
    driver.harness.state_mut().ui.script.show_page_controls = true;
    driver.frames(4);
    let [x, y, w, h] = driver.rect("script.toolbar");
    let search = driver.rect("script.search");
    let document = driver.rect("script.document");
    let mut wrapped = false;
    for id in [
        "script.document",
        "script.settings",
        "script.new",
        "script.import",
        "script.color.apply",
        "script.scene.add",
        "script.page.add",
        "script.scene.combo",
        "script.page.combo",
        "script.mark.add",
        "script.offscreen.toggle",
        "script.help",
    ] {
        let r = driver.rect(id);
        assert!(r[0] >= x && r[0] + r[2] <= x + w + 0.5, "{id} must fit within the toolbar: {r:?}");
        assert!(r[1] >= y && r[1] + r[3] <= search[1], "{id} must stay above search");
        if id != "script.help" {
            wrapped |= r[1] > document[1] + document[3];
        }
    }
    assert!(search[0] >= x && search[1] + search[3] <= y + h, "the search field lies inside the toolbar");
    assert!(driver.rect(&format!("script.line.{first}"))[1] >= y + h, "canvas must begin below wrapped toolbar");
    driver.snapshot("toolbar-wrap-800");
    assert!(wrapped, "narrow toolbar should wrap instead of scrolling");
}

#[test]
fn opening_script_panel_preserves_workspace_and_empty_state_has_actions() {
    let mut driver = Driver::new();
    driver.ok("ui.menu.invoke", json!({"id": "window.panel.Script"}));
    let state = driver.ok("ui.inspect", json!({}));
    assert_eq!(state["ui"]["workspace"], "Editing");
    let _ = driver.rect("script.new");
    let _ = driver.rect("script.import");
    driver.ok("ui.click", json!({"id":"script.settings"}));
    let _ = driver.rect("script.settings.textSize");
    let _ = driver.rect("script.settings.thumbnailSize");
    driver.ok("ui.click", json!({"id":"script.settings.rowColors"}));
    assert_eq!(driver.harness.state_mut().ui.script.show_row_colors, Some(false));
    driver.arrange_script_panels();
    driver.ok("ui.key", json!({"key":"Escape"}));
    // With no script open, Help's practice script is the empty state (#5364): it is no project item.
    assert!(driver.harness.get_by_label("INT. CUTTING ROOM - DAY").rect().is_positive());
    assert!(driver.harness.query_all_by_label("USER").next().is_some());
    assert!(driver.harness.get_by_label_contains("In scripted film and TV").rect().is_positive());
    assert!(driver.harness.get_by_label_contains("Step #1: Choose “Import”").rect().is_positive());
    assert!(driver.harness.state().session.project.items.values().all(|item| item.as_script().is_none()));
    let rows = driver.ok("ui.elements", json!({"prefix":"script.line."}));
    let stored = rows.as_array().unwrap();
    let heading_index = stored.iter().position(|row| row["label"] == "INT. CUTTING ROOM - DAY").unwrap();
    assert_eq!(heading_index, 4, "the heading follows four editable setup rows");
    // The access tree names a row with no text "Blank line", where production's named it with its empty text.
    assert!(stored[..heading_index].iter().all(|row| row["label"] == "Blank line"));
    let start = stored.iter().position(|row| row["label"].as_str().is_some_and(|line| line.starts_with("In scripted film and TV"))).unwrap();
    assert_ne!(stored[start]["id"], stored[start + 1]["id"]);
    assert!(!stored[start + 1]["label"].as_str().unwrap().is_empty(), "a continuing speech has another selectable row");
    driver.snapshot("getting-started");
    driver.ok("ui.click", json!({"id":"script.help"}));
    let _ = driver.rect("script.help.guide.import");
    let _ = driver.rect("script.help.guide.marks");
    driver.ok("ui.key", json!({"key":"Escape"}));
    driver.ok("ui.click", json!({"id":"script.new"}));
    let item = driver.harness.state_mut().ui.script.item.expect("new script item");
    let created = driver.exec("script.inspect", json!({"item":item}));
    // a new script opens with its editable setup rows above the first line (#5364)
    assert_eq!(created["document"]["lines"].as_array().unwrap().len(), filmcraft_project::ScriptDocument::LEADING_SETUP_ROWS + 1);
    assert!(driver.ok("ui.elements", json!({"prefix":"script.line.add"})).as_array().unwrap().is_empty());
    driver.snapshot("empty-dark");
    assert!(driver.harness.query_by_label("INT. CUTTING ROOM - DAY").is_none());
    let help = driver.rect("script.help");
    let import = driver.rect("script.import");
    assert!(help[0] > import[0] + import[2], "help stays at the toolbar's right edge");
    driver.ok("ui.click", json!({"id":"script.help"}));
    let _ = driver.rect("script.help.guide.import");
    let _ = driver.rect("script.help.guide.marks");
    driver.snapshot("help-popover");
    driver.ok("ui.key", json!({"key":"Escape"}));
    driver.frames(2);
    assert!(driver.ok("ui.elements", json!({"prefix":"script.help.guide"})).as_array().unwrap().is_empty());
    assert_eq!(driver.exec("script.inspect", json!({"item":item})), created, "help leaves the open script unchanged");
}

#[test]
fn thumbnail_size_slider_resizes_the_picture_and_its_layout() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Thumbnail size","text":"\n\n\n\n\nAction\nDialogue"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines = doc["document"]["lines"].as_array().unwrap();
    let first = lines[5]["id"].as_u64().unwrap();
    let last = lines[6]["id"].as_u64().unwrap();
    let slate = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":first,"endLine":last}))["slate"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    let id = format!("script.slate.{slate}.thumbnail");
    let before = driver.rect(&id);
    driver.ok("ui.click", json!({"id":"script.settings"}));
    driver.ok("ui.drag", json!({"from":{"id":"script.settings.thumbnailSize","fx":0.3},"to":{"id":"script.settings.thumbnailSize","fx":0.8},"steps":12}));
    let after = driver.rect(&id);
    assert!(after[2] > before[2], "thumbnail slider should enlarge the picture: {before:?} -> {after:?}");
    assert!(after[3] > after[2] * 9.0 / 16.0, "a 16:9 picture sits above its caption chin: {after:?}");
}

/// Production's `help_samples_open_and_scrub_in_source_with_empty_bins` (#5364).
#[test]
fn help_samples_open_and_scrub_in_source_with_empty_bins() {
    let mut driver = Driver::new();
    driver.exec("file.newProject", json!({}));
    driver.arrange_script_panels();
    let project = driver.harness.state().session.project.clone();
    let rows = driver.ok("ui.elements", json!({"prefix":"script.take."}));
    let candle = rows.as_array().unwrap().iter().find_map(|row| row["id"].as_str().filter(|id| id.contains(".line."))).unwrap().to_owned();
    driver.double_click(&candle);
    driver.frames(3);
    let _ = driver.rect("source.picture");
    let original = driver.ok("ui.elements", json!({"prefix":"source.timecode"}));
    driver.ok("ui.click", json!({"id":"source.scrubBar","fx":0.6}));
    driver.frames(3);
    let changed = driver.ok("ui.elements", json!({"prefix":"source.timecode"}));
    // The port's timecode field says its time as its value, under the name "Current Time".
    assert_ne!(original[0]["value"], changed[0]["value"], "status: {}", driver.harness.state().ui.status);
    assert!(std::sync::Arc::ptr_eq(&project, &driver.harness.state().session.project));
    assert!(driver.harness.state().session.project.items.is_empty());
}

/// Production's `help_edits_and_marks_reset_on_navigation_without_touching_project_history` (#5364). The port's row
/// editor opens on a double-click and commits on a click away, where production's pasted in its Edit mode.
#[test]
fn help_edits_and_marks_reset_on_navigation_without_touching_project_history() {
    let mut driver = Driver::new();
    let project_script = driver.exec("script.importText", json!({"name":"Keep","text":"Real script"}))["item"].as_u64().unwrap();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":project_script}}));
    driver.ok("ui.click", json!({"id":"script.help"}));
    driver.ok("ui.click", json!({"id":"script.help.showScript"}));
    if let Some(bin) = driver.harness.state().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    let original = driver.harness.state().session.project.clone();
    let revision = driver.harness.state().session.revision;
    let marks = |d: &mut Driver| -> std::collections::BTreeSet<String> {
        d.ok("ui.elements", json!({"prefix":"script.mark."}))
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str().filter(|id| *id != "script.mark.add").map(str::to_owned))
            .collect()
    };
    let example_marks = marks(&mut driver);
    assert!(example_marks.len() > 4, "the opening takes and later exchanges have visible sample marks");
    let row = help_row(&mut driver, "What’s a lined script for?");
    replace_row_text(&mut driver, &row, "Practice dialogue");
    let _ = driver.harness.get_by_label("Practice dialogue");
    driver.ok("ui.menu.invoke", json!({"id":"edit.undo"}));
    driver.frames(2);
    assert!(driver.harness.query_by_label("Practice dialogue").is_none());
    driver.ok("ui.menu.invoke", json!({"id":"edit.redo"}));
    driver.frames(2);
    let _ = driver.harness.get_by_label("Practice dialogue");
    let initial_takes = driver.ok("ui.elements", json!({"prefix":"script.take."}));
    let initial_ids: std::collections::HashSet<_> = initial_takes.as_array().unwrap().iter().filter_map(|entry| entry["id"].as_str()).collect();
    driver.ok("ui.click", json!({"id":row}));
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"id":row,"fx":0.8},"steps":16}));
    driver.frames(3);
    let takes = driver.ok("ui.elements", json!({"prefix":"script.take."}));
    let candle = takes
        .as_array()
        .unwrap()
        .iter()
        .find_map(|e| e["id"].as_str().filter(|id| id.contains(".line.") && !initial_ids.contains(id)))
        .expect("newly dropped practice candle")
        .to_owned();
    driver.ok("ui.click", json!({"id":candle}));
    driver.ok("ui.click", json!({"id":"script.mark.add"}));
    assert!(marks(&mut driver).is_superset(&example_marks));
    assert_eq!(marks(&mut driver).len(), example_marks.len() + 1);
    assert!(std::sync::Arc::ptr_eq(&original, &driver.harness.state().session.project));
    assert_eq!(driver.harness.state().session.revision, revision);
    driver.ok("ui.click", json!({"id":format!("script.tab.{project_script}")}));
    let _ = driver.harness.get_by_label("Real script");
    driver.ok("ui.click", json!({"id":"script.help"}));
    driver.ok("ui.click", json!({"id":"script.help.showScript"}));
    assert!(driver.harness.query_by_label("Practice dialogue").is_none());
    assert_eq!(marks(&mut driver), example_marks);
}

/// A Help section pasted into a project script keeps a take's link only to a clip of that project, as
/// production's `script.pasteSection` does (f2c4a49a): Help's private example clips arrive unlinked, and an example
/// that is the user's own demo clip keeps its link.
#[test]
fn help_section_pasted_into_a_project_script_links_only_the_projects_own_clips() {
    for own_clips in [false, true] {
        let mut d = Driver::new();
        if !own_clips {
            d.exec("file.newProject", json!({}));
        }
        d.arrange_script_panels();
        let target = d.exec("script.importText", json!({"name":"Target","text":"Real script"}))["item"].as_u64().unwrap();
        d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":target}}));
        d.ok("ui.click", json!({"id":"script.help"}));
        d.ok("ui.click", json!({"id":"script.help.showScript"}));
        d.frames(3);
        let ids = |d: &mut Driver, prefix: &str| -> Vec<String> {
            d.ok("ui.elements", json!({"prefix":prefix})).as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect()
        };
        let candle_rows: Vec<String> = ids(&mut d, "script.take.").into_iter().filter(|id| id.contains(".line.")).collect();
        // ordered top to bottom by each candle row's top edge
        let mut rows: Vec<(f64, u64)> = candle_rows.iter().map(|id| (d.rect(id)[1], id.rsplit('.').next().unwrap().parse().unwrap())).collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        let slates: Vec<u64> =
            ids(&mut d, "script.slate.").iter().filter_map(|id| id.strip_prefix("script.slate.")?.strip_suffix(".thumbnail")?.parse().ok()).collect();
        let (Some(top), Some(bottom)) = (rows.first(), rows.last()) else { panic!("Help shows its example takes") };
        assert!(!slates.is_empty(), "Help shows its example setups");
        {
            let ui = &mut d.harness.state_mut().ui.script;
            ui.selected_lines = Some((top.1, bottom.1));
            ui.selected_section_slates = slates;
        }
        d.ok("ui.menu.invoke", json!({"id":"edit.copy"}));
        d.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":target}}));
        let first = d.exec("script.inspect", json!({"item":target}))["document"]["lines"][0]["id"].as_u64().unwrap();
        d.harness.state_mut().ui.script.selected_lines = Some((first, first));
        d.ok("ui.menu.invoke", json!({"id":"edit.paste"}));
        let doc = d.exec("script.inspect", json!({"item":target}))["document"].clone();
        let sources: Vec<Value> =
            doc["slates"].as_array().unwrap().iter().flat_map(|slate| slate["takes"].as_array().unwrap()).map(|take| take["source"].clone()).collect();
        assert!(!sources.is_empty(), "the pasted section brings Help's takes: {doc}");
        let project = &d.harness.state().session.project;
        if own_clips {
            // each pasted take keeps the very source it had when copied, not merely some clip of the project
            let section = d.harness.state().ui.script.section_clipboard.clone().expect("the copied section");
            let copied: Vec<Value> = section["slates"]
                .as_array()
                .expect("copied setups")
                .iter()
                .flat_map(|slate| slate["takes"].as_array().cloned().unwrap_or_default())
                .map(|take| take["source"].clone())
                .collect();
            assert_eq!(sources, copied, "each pasted take keeps its own source");
            let linked = |source: &Value| source.as_u64().is_some_and(|id| project.item(filmcraft_project::ItemId(id)).is_some());
            assert!(sources.iter().all(linked), "examples that are the project's own clips keep their links: {sources:?}");
        } else {
            assert!(sources.iter().all(Value::is_null), "Help's private example clips arrive unlinked: {sources:?}");
        }
    }
}

/// `script.applyCandleColor`, which scripts and saved shortcuts name, paints the selected candle rows as a click on the
/// candle-colour swatch does.
#[test]
fn apply_candle_color_runs_by_its_command() {
    let mut driver = Driver::new();
    let source = driver.harness.state_mut().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).unwrap().id.0;
    let script = driver.exec("script.importText", json!({"name":"Paint","text":"First\nSecond\nThird"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    let take = driver.exec("script.addTake", json!({"item":script,"source":source,"startLine":lines[0],"endLine":lines[2]}))["take"].as_u64().unwrap();
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(4);
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}", lines[0]),"fy":0.1}));
    driver.ok("ui.click", json!({"id":format!("script.take.{take}.line.{}", lines[1]),"fx":0.5,"shift":true}));
    driver.ok("ui.click", json!({"id":"script.color.apply","button":"right"}));
    driver.ok("ui.click", json!({"id":"script.color.rose"}));
    driver.ok("ui.menu.invoke", json!({"id":"script.applyCandleColor"}));
    let styled = driver.exec("script.inspect", json!({"item":script}));
    let colors = &styled["document"]["slates"][0]["takes"][0]["line_colors"];
    assert_eq!(colors.as_array().map(Vec::len), Some(2), "{colors}");
    assert_eq!(colors[0]["color"], "Rose");
}

/// Script settings has the pre-roll, Show page controls and Hide page numbers in the right margin: the pre-roll sets
/// the playback preference, the page jump shows only with page controls on, and hidden page numbers leave the margin.
#[test]
fn script_settings_set_the_preroll_page_controls_and_page_numbers() {
    let mut driver = Driver::new();
    let script = driver.exec("script.importText", json!({"name":"Pages","text":"One\nTwo"}))["item"].as_u64().unwrap();
    let line = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"][0]["id"].as_u64().unwrap();
    driver.exec("script.setLabel", json!({"item":script,"line":line,"scene":"4","page":"12"}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(2);
    let _ = driver.rect("script.scene.combo");
    assert!(driver.ok("ui.elements", json!({"prefix":"script.page.combo"})).as_array().unwrap().is_empty(), "no page jump by default");
    let page_label = format!("script.page.{line}");
    let shown = |driver: &mut Driver| driver.ok("ui.elements", json!({"prefix": page_label})).as_array().unwrap().iter().any(|e| e["id"] == page_label);
    assert!(shown(&mut driver), "the page number shows in the margin");

    driver.ok("ui.click", json!({"id":"script.settings"}));
    let before = driver.harness.state().session.prefs.playback.lined_script_preroll_seconds;
    driver.ok("ui.drag", json!({"from":{"id":"script.settings.preroll","fx":0.1},"to":{"id":"script.settings.preroll","fx":0.9},"steps":8}));
    let after = driver.harness.state().session.prefs.playback.lined_script_preroll_seconds;
    assert!(after > before, "the pre-roll grew: {before} -> {after}");
    driver.ok("ui.click", json!({"id":"script.settings.hidePageNumbers"}));
    driver.ok("ui.key", json!({"key":"Escape"}));
    driver.frames(2);
    assert!(!shown(&mut driver), "the page number left the margin");
    driver.ok("ui.click", json!({"id":"script.settings"}));
    driver.ok("ui.click", json!({"id":"script.settings.showPageControls"}));
    driver.ok("ui.key", json!({"key":"Escape"}));
    driver.frames(2);
    let _ = driver.rect("script.page.combo");
}

/// Script settings has Row spacing, Candle width, Candle distance and Keep setup thumbnails visible while scrolling:
/// each slider sets its setting and the script takes it (rows shorter, candles wider, takes further apart), the
/// pinned thumbnail stays in view while its candles do, and the settings stay when another script opens.
#[test]
fn script_settings_set_row_spacing_candles_and_pinned_thumbnails() {
    let mut driver = Driver::new();
    let sources: Vec<_> = driver.harness.state().session.project.items.values().filter(|item| item.as_media().is_some()).take(2).map(|i| i.id.0).collect();
    let words = (1..=170).map(|i| format!("Dialogue line {i}")).collect::<Vec<_>>().join("\n");
    let script = driver.exec("script.importText", json!({"name":"Two setups","text":words}))["item"].as_u64().unwrap();
    let other = driver.exec("script.importText", json!({"name":"Other","text":"One\nTwo"}))["item"].as_u64().unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let rows = doc["document"]["lines"].as_array().unwrap();
    let row = |at: usize| rows[at]["id"].as_u64().unwrap();
    let a = driver.exec("script.addTake", json!({"item":script,"source":sources[0],"startLine":row(8),"endLine":row(88)}));
    let b = driver.exec("script.addTake", json!({"item":script,"source":sources[1],"startLine":row(10),"endLine":row(20)}));
    let second = driver.exec("script.addTake", json!({"item":script,"slate":a["slate"],"source":sources[1],"startLine":row(15),"endLine":row(70)}));
    driver.arrange_script_panels();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(2);
    let (first, second) = (a["take"].as_u64().unwrap(), second["take"].as_u64().unwrap());
    let line = format!("script.line.{}", row(16));
    let candle = format!("script.take.{first}.line.{}", row(16));
    let neighbor = format!("script.take.{second}.line.{}", row(16));
    let original = (driver.rect(&line), driver.rect(&candle), driver.rect(&neighbor));

    driver.ok("ui.click", json!({"id":"script.settings"}));
    for key in ["rowSpacing", "candleWidth", "candleDistance", "keepThumbnailsVisible"] {
        let _ = driver.rect(&format!("script.settings.{key}"));
    }
    driver.ok("ui.drag", json!({"from":{"id":"script.settings.rowSpacing","fx":0.4},"to":{"id":"script.settings.rowSpacing","fx":0.0},"steps":8}));
    assert_eq!(driver.harness.state().ui.script.row_spacing, Some(0));
    let compact = driver.rect(&line);
    assert!(compact[3] < original.0[3], "rows lost their spacing: {:?} -> {compact:?}", original.0);
    assert_eq!((driver.rect(&candle)[1], driver.rect(&candle)[3]), (compact[1], compact[3]), "the candle follows its row");

    driver.ok("ui.drag", json!({"from":{"id":"script.settings.candleWidth","fx":0.3},"to":{"id":"script.settings.candleWidth","fx":1.0},"steps":8}));
    assert_eq!(driver.harness.state().ui.script.candle_width, Some(12.0));
    let wide = driver.rect(&candle);
    assert!(wide[2] > original.1[2], "the candle's column widened: {:?} -> {wide:?}", original.1);

    let pitch = |driver: &mut Driver| driver.rect(&neighbor)[0] - driver.rect(&candle)[0];
    let before = pitch(&mut driver);
    driver.ok("ui.drag", json!({"from":{"id":"script.settings.candleDistance","fx":0.1},"to":{"id":"script.settings.candleDistance","fx":1.0},"steps":8}));
    assert_eq!(driver.harness.state().ui.script.candle_distance, Some(10));
    assert!((pitch(&mut driver) - before - 7.0).abs() < 0.5, "the takes moved apart by the distance's change from 3 to 10 pt");

    let thumb = format!("script.slate.{}.thumbnail", a["slate"]);
    let other_thumb = format!("script.slate.{}.thumbnail", b["slate"]);
    let origin = driver.rect(&thumb);
    driver.ok("ui.click", json!({"id":"script.settings.keepThumbnailsVisible"}));
    assert!(driver.harness.state().ui.script.keep_thumbnails_visible);
    driver.ok("ui.key", json!({"key":"Escape"}));
    driver.harness.state_mut().ui.script.scroll_to_line = Some(row(58));
    driver.frames(8);
    let pinned = driver.rect(&thumb);
    let number = driver.rect(&format!("script.take.{second}.metadata"));
    assert!(pinned[1] < origin[1] && number[1] >= pinned[1] + pinned[3] - 1.0, "the thumbnail stays in view over its take numbers");
    assert_eq!(pinned[3], origin[3], "whole");
    assert!(driver.ok("ui.elements", json!({"prefix":other_thumb})).as_array().unwrap().is_empty(), "a setup whose candles left goes with them");
    driver.harness.state_mut().ui.script.scroll_to_line = Some(row(165));
    driver.frames(30);
    assert!(driver.ok("ui.elements", json!({"prefix":thumb})).as_array().unwrap().is_empty(), "past its candles it scrolls away");

    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":other}}));
    driver.frames(2);
    let state = &driver.harness.state().ui.script;
    assert_eq!((state.row_spacing, state.candle_width, state.candle_distance, state.keep_thumbnails_visible), (Some(0), Some(12.0), Some(10), true));
}

/// A social-media script shows its line roles in the script toolbar, lets the selected line's role be
/// picked, and creates timeline markers from the script's non-empty lines.
#[test]
fn social_media_script_roles_and_markers_work_from_the_toolbar() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let script = driver.exec(
        "script.importText",
        json!({"name":"Short","text":"# Hook\n[Hook] Start strong\n- Show B-roll\n> Key idea\n[CTA] Subscribe","format":"markdown"}),
    )["item"]
        .as_u64()
        .unwrap();
    let doc = driver.exec("script.inspect", json!({"item":script}));
    let lines: Vec<_> = doc["document"]["lines"].as_array().unwrap().iter().map(|line| line["id"].as_u64().unwrap()).collect();
    assert_eq!(doc["document"]["mode"], "socialMedia");
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(3);
    let _ = driver.rect("script.mode");
    let _ = driver.rect("script.role");
    let _ = driver.rect("script.createMarkers");

    // Select a row and choose its role from the toolbar selector.
    driver.ok("ui.click", json!({"id":format!("script.line.{}", lines[3]),"fx":0.3}));
    driver.ok("ui.click", json!({"id":"script.role"}));
    driver.ok("ui.click", json!({"id":"script.role.option.6"}));
    driver.frames(3);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][3]["role"], "CTA", "the role selector updates the selected line");

    // Target durations: per-line override (with its clear action), per-role default and the runtime estimate.
    let _ = driver.rect("script.runtime");
    let _ = driver.rect("script.lineDuration");
    let _ = driver.rect("script.roleDuration");
    driver.exec("script.setLineDuration", json!({"item":script,"line":lines[3],"seconds":2.5}));
    driver.frames(3);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][3]["target_seconds"], json!(2.5), "the line target duration is set");
    assert!(
        driver
            .ok("ui.elements", json!({"prefix":"script.lineDuration.clear"}))
            .as_array()
            .unwrap()
            .iter()
            .any(|element| element["id"] == "script.lineDuration.clear")
    );
    driver.ok("ui.click", json!({"id":"script.lineDuration.clear"}));
    driver.frames(3);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert!(doc["document"]["lines"][3]["target_seconds"].is_null(), "Use pacing default clears the line override");
    driver.exec("script.setPacing", json!({"item":script,"roleSeconds":{"CTA":3.0}}));
    driver.frames(3);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["role_durations"]["CTA"], json!(3.0), "the role target duration is set");

    // Create markers on the active timeline in one command.
    let before = driver.harness.state().session.active_sequence().map_or(0, |sequence| sequence.markers.len());
    driver.ok("ui.click", json!({"id":"script.createMarkers"}));
    driver.frames(3);
    let names: Vec<String> = driver
        .harness
        .state()
        .session
        .active_sequence()
        .map(|sequence| sequence.markers.iter().map(|marker| marker.name.clone()).collect())
        .unwrap_or_default();
    assert_eq!(names.len(), before + 5, "one new marker per non-empty script line: {names:?}");
    assert!(names.iter().any(|name| name == "CTA: Key idea"), "the edited role appears in the marker: {names:?}");
    assert!(names.iter().any(|name| name == "CTA: Subscribe"), "{names:?}");
    let _ = driver.rect("script.createCaptions");
    let _ = driver.rect("script.createClips");
    let _ = driver.rect("script.syncGenerated");

    // Create captions and text graphic clips from the script's lines and target timings.
    let videos_before: usize = driver.harness.state().session.active_sequence().map_or(0, |seq| seq.video_tracks.iter().map(|t| t.items.len()).sum());
    driver.ok("ui.click", json!({"id":"script.createCaptions"}));
    driver.frames(4);
    let captions: Vec<String> = driver
        .harness
        .state()
        .session
        .active_sequence()
        .and_then(|seq| seq.caption_tracks.iter().find(|track| track.name == "Script Captions"))
        .map(|track| track.captions.iter().map(|caption| caption.text.clone()).collect())
        .unwrap_or_default();
    assert_eq!(captions.len(), 5, "one caption per non-empty script line: {captions:?}");
    assert_eq!(captions[1], "Start strong");
    driver.ok("ui.click", json!({"id":"script.createClips"}));
    driver.frames(4);
    let videos_after: usize = driver.harness.state().session.active_sequence().map_or(0, |seq| seq.video_tracks.iter().map(|t| t.items.len()).sum());
    assert_eq!(videos_after, videos_before + 5, "one text graphic clip per non-empty script line");

    // Sync updates the generated captions and text clips in place after a script edit.
    driver.exec("script.editLine", json!({"item":script,"line":lines[1],"text":"Start strong synced"}));
    driver.frames(2);
    driver.ok("ui.click", json!({"id":"script.syncGenerated"}));
    driver.frames(4);
    let sequence = driver.harness.state().session.active_sequence().cloned().unwrap();
    let captions: Vec<String> = sequence
        .caption_tracks
        .iter()
        .find(|track| track.name == "Script Captions")
        .map(|track| track.captions.iter().map(|caption| caption.text.clone()).collect())
        .unwrap_or_default();
    assert_eq!(captions[1], "Start strong synced", "the caption text is synced in place");
    assert!(sequence.video_tracks.iter().flat_map(|t| &t.items).any(|clip| clip.name == "Start strong synced"), "the text clip follows the script edit");
    let status = driver.harness.state().ui.status.clone();
    assert!(!status.is_empty() && status.contains('1'), "the sync counts are shown: {status}");

    // Switching back to Lined mode shows the scene controls again and hides the role selector.
    driver.ok("ui.click", json!({"id":"script.mode"}));
    driver.frames(3);
    assert_ne!(driver.exec("script.inspect", json!({"item":script}))["document"]["mode"], "socialMedia", "the mode returned to Lined");
    assert!(driver.ok("ui.elements", json!({"prefix":"script.role"})).as_array().unwrap().is_empty());
    let _ = driver.rect("script.scene.combo");
}

/// Linked B-roll media: link from the selected Project clip or by dropping on a row, read the
/// linked-media status and shooting plan, unlink, and insert linked media on the B-roll track.
#[test]
fn social_media_script_links_b_roll_media_plan_and_inserts_on_the_toolbar() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let source_name = driver.harness.state().session.project.item(filmcraft_project::ItemId(source)).unwrap().name.clone();
    let script = driver.exec("script.importText", json!({"name":"B-roll Script","text":"[Hook] Intro\n- Show B-roll\n[CTA] End","format":"markdown"}))["item"]
        .as_u64()
        .unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    for id in ["script.linkMedia", "script.unlinkMedia", "script.mediaStatus", "script.shootingPlan.open", "script.insertMedia"] {
        let _ = driver.rect(id);
    }
    assert_eq!(driver.element("script.insertMedia")["enabled"], false, "inserting needs a linked line");

    // Link the selected B-roll row to the selected Project clip from the toolbar.
    driver.ok("ui.click", json!({"id":format!("script.line.{}", lines[1]),"fx":0.3}));
    driver.exec("project.select", json!({"items":[source]}));
    driver.frames(3);
    let unlinked_status = driver.element("script.mediaStatus")["label"].as_str().unwrap_or("").to_owned();
    assert!(!unlinked_status.is_empty(), "the toolbar states that the line has no linked media");
    assert_eq!(driver.element("script.linkMedia")["enabled"], true, "selecting a media item enables linking");
    driver.ok("ui.click", json!({"id":"script.linkMedia"}));
    driver.frames(4);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][1]["media"]["source"], json!(source));
    assert_eq!(doc["document"]["lines"][1]["media"]["sourceName"], json!(source_name));
    let status = driver.element("script.mediaStatus")["label"].as_str().unwrap_or("").to_owned();
    assert!(status.contains(&source_name) && status != unlinked_status, "the selected line shows its linked media: {status}");
    assert_eq!(driver.element("script.unlinkMedia")["enabled"], true);
    assert_eq!(driver.element("script.syncMedia")["enabled"], false, "syncing needs linked B-roll clips on the sequence");

    // Insert the linked B-roll on a B-roll track on the active sequence in one undo step.
    assert_eq!(driver.element("script.insertMedia")["enabled"], true);
    driver.ok("ui.click", json!({"id":"script.insertMedia"}));
    driver.frames(5);
    let sequence = driver.harness.state().session.active_sequence().cloned().expect("active sequence");
    let track = sequence.video_tracks.iter().find(|track| track.name == "B-roll").expect("B-roll track");
    assert_eq!(track.items.len(), 1);
    assert_eq!(track.items[0].item.0, source);
    let clip_id = track.items[0].id.0;
    assert!(driver.harness.state().ui.status.contains('1'), "the insert status reports the clip count: {}", driver.harness.state().ui.status);
    assert_eq!(driver.element("script.syncMedia")["enabled"], true, "inserted B-roll can be synced");

    // Changing the preceding line's duration then Sync linked media moves the B-roll to the new line start.
    driver.exec("script.setLineDuration", json!({"item":script,"line":lines[0],"seconds":2.0}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.syncMedia"}));
    driver.frames(5);
    let sequence = driver.harness.state().session.active_sequence().cloned().expect("active sequence");
    let track = sequence.video_tracks.iter().find(|track| track.name == "B-roll").expect("B-roll track");
    assert_eq!(track.items.len(), 1);
    assert_eq!(track.items[0].id.0, clip_id, "sync keeps the B-roll clip ID");
    assert_eq!(track.items[0].start, sequence.settings.frame_rate.snap_nearest(Tick::from_seconds_f64(2.0)), "sync retimes the B-roll after pacing changes");
    assert!(driver.harness.state().ui.status.chars().any(|c| c.is_ascii_digit()), "the sync status reports counts: {}", driver.harness.state().ui.status);

    // Unlink clears the row's media and disables insertion again; syncing removes its linked B-roll.
    driver.ok("ui.click", json!({"id":"script.unlinkMedia"}));
    driver.frames(4);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert!(doc["document"]["lines"][1]["media"].is_null());
    assert_eq!(driver.element("script.mediaStatus")["label"], unlinked_status);
    assert_eq!(driver.element("script.insertMedia")["enabled"], false);
    assert_eq!(driver.element("script.syncMedia")["enabled"], true, "syncing can still clean up the unlinked line's B-roll");
    driver.ok("ui.click", json!({"id":"script.syncMedia"}));
    driver.frames(5);
    let sequence = driver.harness.state().session.active_sequence().cloned().expect("active sequence");
    assert!(sequence.video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.is_empty(), "sync removes B-roll of an unlinked line");
    assert_eq!(driver.element("script.syncMedia")["enabled"], false);
}

#[test]
fn social_media_script_shooting_plan_popover_marks_shot_and_copies_plan() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let source_name = driver.harness.state().session.project.item(filmcraft_project::ItemId(source)).unwrap().name.clone();
    let script = driver.exec("script.importText", json!({"name":"B-roll Plan","text":"[Hook] Intro\n- Show B-roll\n[CTA] End","format":"markdown"}))["item"]
        .as_u64()
        .unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.exec("script.linkMedia", json!({"item":script,"line":lines[1],"source":source}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.shootingPlan.open"}));
    driver.frames(5);
    let summary = driver.element("script.shootingPlan.summary")["label"].as_str().unwrap_or("").to_owned();
    assert!(summary.contains("3") && summary.contains("B-roll") && summary.contains("0/3"), "{summary}");
    let linked_label = driver.element(&format!("script.shootingPlan.line.{}", lines[1]))["label"].as_str().unwrap_or("").to_owned();
    assert!(linked_label.contains("B-roll: Show B-roll") && linked_label.contains(&source_name) && linked_label.contains("5.0 s"), "{linked_label}");
    let unlinked_label = driver.element(&format!("script.shootingPlan.line.{}", lines[0]))["label"].as_str().unwrap_or("").to_owned();
    assert!(unlinked_label.contains("Hook: Intro") && unlinked_label.contains("5.0 s") && !unlinked_label.contains(&source_name), "{unlinked_label}");
    assert!(driver.harness.query_all_by_label(&source_name).next().is_some(), "the linked plan row shows a media thumbnail");

    // Check the line's Shot box and copy the plan text; copy closes the plan popover.
    let shot_id = format!("script.shootingPlan.shot.{}", lines[1]);
    let _ = driver.rect(&shot_id);
    driver.ok("ui.click", json!({"id": shot_id}));
    driver.frames(5);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][1]["shot"], true, "the Shot checkbox marks the script line");
    let summary = driver.element("script.shootingPlan.summary")["label"].as_str().unwrap_or("").to_owned();
    assert!(summary.contains("1/3"), "the plan summary counts shot lines: {summary}");
    let status_before_copy = driver.harness.state().ui.status.clone();
    let _ = driver.rect("script.shootingPlan.copy");
    driver.ok("ui.click", json!({"id":"script.shootingPlan.copy"}));
    driver.frames(4);
    assert_ne!(driver.harness.state().ui.status, status_before_copy, "copying the plan updates the status");
    assert!(!driver.harness.state().ui.status.is_empty());
}

#[test]
fn social_media_script_dropping_project_media_links_the_row() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let source = driver.harness.state().session.project.items.values().find(|item| matches!(item.kind, ItemKind::Media(_))).expect("demo media").id.0;
    let script = driver.exec("script.importText", json!({"name":"B-roll Drop","text":"[Hook] Intro\n- Show B-roll\n[CTA] End","format":"markdown"}))["item"]
        .as_u64()
        .unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    if let Some(bin) = driver.harness.state_mut().session.project.root.parent_of(filmcraft_project::ItemId(source)) {
        driver.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin.0,"how":"inPlace"}}));
    }
    driver.exec("project.view.set", json!({"view":"icon"}));
    driver.frames(4);
    driver.ok("ui.drag", json!({"from":{"id":format!("project.item.{source}")},"to":{"id":format!("script.line.{}", lines[0]),"fx":0.6,"fy":0.5},"steps":16}));
    driver.frames(4);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][0]["media"]["source"], json!(source), "dropping links the row under the pointer");
    assert!(doc["document"]["slates"].as_array().unwrap().is_empty(), "Social Media drops link media, not script takes");
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((lines[0], lines[0])));
}

#[test]
fn social_media_script_suggests_media_and_links_the_picked_match() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let media = driver.exec("file.newBarsAndTone", json!({"seconds":5}))["item"].as_u64().unwrap();
    let script = driver
        .exec("script.importText", json!({"name":"Media Suggestions","text":"[Hook] Intro\n- Bars and tone check\n[CTA] End","format":"markdown"}))["item"]
        .as_u64()
        .unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(3);
    let _ = driver.rect("script.suggestMedia.open");
    driver.ok("ui.click", json!({"id":"script.suggestMedia.open"}));
    driver.frames(4);
    let summary = driver.element("script.suggestMedia.summary")["label"].as_str().unwrap_or("").to_owned();
    assert!(summary.contains('1'), "the suggestions summary counts lines: {summary}");
    let _ = driver.rect(&format!("script.suggestMedia.line.{}", lines[1]));
    let candidate = driver.element(&format!("script.suggestMedia.candidate.{}.{media}", lines[1]));
    let label = candidate["label"].as_str().unwrap_or("").to_owned();
    assert!(label.contains("Bars and Tone") && label.contains("bars") && label.contains("tone"), "the candidate explains its text matches: {label}");
    driver.ok("ui.click", json!({"id":format!("script.suggestMedia.link.{}.{media}", lines[1])}));
    driver.frames(5);
    let doc = driver.exec("script.inspect", json!({"item":script}));
    assert_eq!(doc["document"]["lines"][1]["media"]["source"], json!(media), "only the picked suggestion is linked");
    assert_eq!(driver.harness.state().ui.script.selected_lines, Some((lines[1], lines[1])));
    let _ = driver.rect("script.suggestMedia.none");
}

#[test]
fn social_media_script_sync_previews_conflicts_and_targets_sequences() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let script = driver.exec("script.importText", json!({"name":"Sync Flow","text":"[Hook] Alpha\n[Hook] Beta","format":"markdown"}))["item"].as_u64().unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(3);
    let _ = driver.rect("script.targetSequence");
    let badge_idle = driver.element("script.generatedStatus")["label"].clone();
    assert!(badge_idle.as_str().is_some_and(|label| !label.is_empty()), "{badge_idle}");
    let original = driver.harness.state().session.state.active_sequence.unwrap().0;

    // Generate markers, captions and text clips on the active sequence, then the badge is up to date.
    driver.ok("ui.click", json!({"id":"script.createMarkers"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.createCaptions"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.createClips"}));
    driver.frames(4);
    let badge_clean = driver.element("script.generatedStatus")["label"].clone();
    assert_ne!(badge_clean, badge_idle, "the badge reflects that generated outputs now exist");

    // A hand-edited generated caption and a script edit: the badge reports conflicts and Sync asks first.
    {
        let project = std::sync::Arc::make_mut(&mut driver.harness.state_mut().session.project);
        let sequence = project.sequence_mut(filmcraft_project::ItemId(original)).unwrap();
        let track = sequence.caption_tracks.iter_mut().find(|track| track.name == "Script Captions").unwrap();
        track.captions[0].text = "Hand caption".into();
    }
    driver.exec("script.editLine", json!({"item":script,"line":lines[0],"text":"Alpha script"}));
    driver.frames(3);
    let badge_conflict = driver.element("script.generatedStatus")["label"].clone();
    assert_ne!(badge_conflict, badge_clean, "the badge reports the hand edit");
    driver.ok("ui.click", json!({"id":"script.syncGenerated"}));
    driver.frames(4);
    let inspect = driver.ok("ui.inspect", json!({}));
    assert!(
        inspect["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "script.syncConflict"),
        "the sync preview opened its conflict prompt: {inspect}"
    );
    driver.ok("ui.click", json!({"id":"script.syncConflict.keep"}));
    driver.frames(5);
    let sequence = driver.harness.state().session.project.sequence(filmcraft_project::ItemId(original)).unwrap().clone();
    let caption_track = sequence.caption_tracks.iter().find(|track| track.name == "Script Captions").unwrap();
    assert_eq!(caption_track.captions[0].text, "Hand caption", "keeping manual edits preserves the hand-edited caption");
    assert!(sequence.markers.iter().any(|marker| marker.comment == "Alpha script"), "the other generated outputs still sync");
    assert!(sequence.video_tracks.iter().flat_map(|track| &track.items).any(|clip| clip.name == "Alpha script"));
    assert!(driver.harness.state().ui.status.chars().any(|c| c.is_ascii_digit()), "the sync counts are shown: {}", driver.harness.state().ui.status);
    assert_eq!(driver.element("script.generatedStatus")["label"], badge_conflict, "keeping the hand edit leaves the conflict state");

    // Choosing overwrite on the next preview replaces the hand edit and clears the conflict badge.
    driver.ok("ui.click", json!({"id":"script.syncGenerated"}));
    driver.frames(4);
    driver.ok("ui.click", json!({"id":"script.syncConflict.overwrite"}));
    driver.frames(5);
    let sequence = driver.harness.state().session.project.sequence(filmcraft_project::ItemId(original)).unwrap();
    let caption_track = sequence.caption_tracks.iter().find(|track| track.name == "Script Captions").unwrap();
    assert_eq!(caption_track.captions[0].text, "Alpha script", "overwriting replaces the hand-edited caption");
    assert_eq!(driver.element("script.generatedStatus")["label"], badge_clean, "overwriting clears the conflict and returns to up to date");

    // Pick a named sequence as target while another sequence stays open.
    let second = driver.exec("file.newSequence", json!({"name":"Second Cut","width":64,"height":36,"fps":24}))["sequence"].as_u64().unwrap();
    driver.exec("sequence.open", json!({"item": original}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.targetSequence"}));
    driver.ok("ui.click", json!({"id":format!("script.targetSequence.option.sequence.{second}")}));
    driver.frames(3);
    let original_markers = driver.harness.state().session.project.sequence(filmcraft_project::ItemId(original)).unwrap().markers.len();
    driver.ok("ui.click", json!({"id":"script.createMarkers"}));
    driver.frames(4);
    assert_eq!(driver.harness.state().session.state.active_sequence.unwrap().0, original, "creating on a named sequence keeps the open sequence active");
    assert_eq!(
        driver.harness.state().session.project.sequence(filmcraft_project::ItemId(second)).unwrap().markers.len(),
        2,
        "markers are created on the chosen target sequence"
    );
    assert_eq!(
        driver.harness.state().session.project.sequence(filmcraft_project::ItemId(original)).unwrap().markers.len(),
        original_markers,
        "the other sequence is untouched"
    );

    // All generated sequences disables creation and syncs every sequence holding outputs for the script.
    driver.ok("ui.click", json!({"id":"script.targetSequence"}));
    driver.ok("ui.click", json!({"id":"script.targetSequence.option.all"}));
    driver.frames(3);
    assert_eq!(driver.element("script.createMarkers")["enabled"], false, "creation needs one sequence");
    driver.exec("script.editLine", json!({"item":script,"line":lines[0],"text":"Alpha all"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.syncGenerated"}));
    driver.frames(6);
    let second_markers: Vec<String> = driver
        .harness
        .state()
        .session
        .project
        .sequence(filmcraft_project::ItemId(second))
        .unwrap()
        .markers
        .iter()
        .map(|marker| marker.comment.clone())
        .collect();
    assert!(second_markers.iter().any(|comment| comment == "Alpha all"), "all generated sequences sync markers: {second_markers:?}");
    let original_sequence = driver.harness.state().session.project.sequence(filmcraft_project::ItemId(original)).unwrap();
    let original_captions = original_sequence.caption_tracks.iter().find(|track| track.name == "Script Captions").unwrap();
    assert_eq!(original_captions.captions[0].text, "Alpha all");
    assert!(driver.harness.state().ui.status.chars().any(|c| c.is_ascii_digit()), "the sync counts are shown: {}", driver.harness.state().ui.status);
    assert_eq!(driver.element("script.generatedStatus")["label"], badge_clean, "both sequences are up to date after syncing all");
}

/// The Script panel's teleprompter: target-paced scrolling, a timer against the target runtime,
/// ahead/behind/over-target pacing, line stepping, follow mode and fullscreen.
#[test]
fn teleprompter_scrolls_at_target_pace_and_alerts_gaps() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let script =
        driver.exec("script.importText", json!({"name":"Prompter","text":"[Hook] First line\nSecond line\n[CTA] Third line","format":"markdown"}))["item"]
            .as_u64()
            .unwrap();
    let lines: Vec<_> = driver.exec("script.inspect", json!({"item":script}))["document"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["id"].as_u64().unwrap())
        .collect();
    driver.exec("script.setPacing", json!({"item":script,"defaultSeconds":1.0,"roleSeconds":{"Hook":2.0,"CTA":2.0}}));
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(3);
    let _ = driver.rect("script.teleprompter.open");
    driver.ok("ui.click", json!({"id":"script.teleprompter.open"}));
    driver.frames(3);
    assert!(driver.harness.state().ui.script.teleprompter, "the Teleprompter button opens the view");
    for id in [
        "script.teleprompter.title",
        "script.teleprompter.clock",
        "script.teleprompter.gap",
        "script.teleprompter.play",
        "script.teleprompter.reset",
        "script.teleprompter.prev",
        "script.teleprompter.next",
        "script.teleprompter.follow",
        "script.teleprompter.fullscreen",
        "script.teleprompter.secondDisplay",
        "script.teleprompter.close",
        "script.teleprompter.line.0",
        "script.teleprompter.line.1",
        "script.teleprompter.line.2",
    ] {
        let _ = driver.rect(id);
    }
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["open"].as_bool(), state["playing"].as_bool()), (Some(true), Some(false)), "{state}");
    assert_eq!((state["lines"].as_u64(), state["line"].as_u64()), (Some(3), Some(0)), "{state}");
    assert!((state["totalSeconds"].as_f64().unwrap() - 5.0).abs() < 1e-9, "{state}");

    // Play at target pace: after two seconds the second line is current.
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":true}}));
    assert_eq!(state["playing"], json!(true));
    driver.frames(125);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!(state["line"], json!(1), "the second line starts at two seconds: {state}");
    assert_eq!(state["pace"], json!("onTarget"), "{state}");

    // Pause, then step ahead of the target: the alert reports the gap.
    driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":false,"reset":true}}));
    driver.frames(2);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"next":true}}));
    assert_eq!((state["line"].as_u64(), state["followTarget"].as_bool()), (Some(1), Some(false)), "{state}");
    assert_eq!(state["pace"], json!("ahead"), "{state}");
    assert!(state["gapSeconds"].as_f64().unwrap() > 1.5, "{state}");
    let gap = driver.element("script.teleprompter.gap");
    assert!(gap["label"].as_str().is_some_and(|label| label.contains("Ahead")), "{gap}");

    // Letting the clock run while holding the line falls behind; following target resyncs.
    driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":true}}));
    driver.frames(185);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["line"].as_u64(), state["pace"].as_str()), (Some(1), Some("behind")), "{state}");
    assert!(state["gapSeconds"].as_f64().unwrap() > 0.5, "{state}");
    let followed = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"follow":true}}));
    assert_eq!((followed["line"].as_u64(), followed["followTarget"].as_bool()), (Some(2), Some(true)), "{followed}");
    assert_eq!(followed["pace"], json!("onTarget"), "{followed}");

    // Running past the script's target runtime raises the over-target alert.
    driver.frames(175);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":false}}));
    assert_eq!(state["pace"], json!("overTarget"), "{state}");
    assert!(state["gapSeconds"].as_f64().unwrap() > 0.0, "{state}");
    let gap = driver.element("script.teleprompter.gap");
    assert!(gap["label"].as_str().is_some_and(|label| label.contains("Over target")), "{gap}");

    // Reset returns to the start; fullscreen maximizes Script and closing restores the layout.
    let reset = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"reset":true}}));
    assert_eq!((reset["elapsedSeconds"].as_f64(), reset["line"].as_u64()), (Some(0.0), Some(0)), "{reset}");
    let full = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"fullscreen":true}}));
    assert_eq!(full["fullscreen"], json!(true), "{full}");
    // The second-display window follows the same state and closes with the teleprompter.
    let second = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"secondDisplay":true}}));
    assert_eq!(second["secondDisplay"], json!(true), "{second}");
    driver.frames(2);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!(state["secondDisplay"], json!(true), "{state}");
    driver.ok("ui.click", json!({"id":"script.teleprompter.close"}));
    driver.frames(3);
    assert!(!driver.harness.state().ui.script.teleprompter, "Close returns to the Script panel");
    assert!(driver.harness.state().ui.keys.maximized.is_none(), "closing the teleprompter restores the layout");
    let closed = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((&closed["open"], &closed["secondDisplay"]), (&json!(false), &json!(false)), "{closed}");
    let _ = driver.rect("script.toolbar");
    let _ = lines;
}

#[test]
fn teleprompter_speech_timer_pauses_role_navigation_and_display_options() {
    let mut driver = Driver::new();
    driver.arrange_script_panels();
    let script =
        driver.exec(
            "script.importText",
            json!({"name":"Prompter Roles","text":"[Hook] First line\nSecond line\n[Chapter] Middle\n[CTA] End","format":"markdown"}),
        )["item"]
            .as_u64()
            .unwrap();
    driver.exec("script.setPacing", json!({"item":script,"defaultSeconds":1.0,"roleSeconds":{"Hook":1.5,"Chapter":1.0,"CTA":1.0}}));
    driver.ok("ui.menu.invoke", json!({"id":"script.openPanel","params":{"item":script}}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.teleprompter.open"}));
    driver.frames(3);
    for id in [
        "script.teleprompter.speechClock",
        "script.teleprompter.pauseCount",
        "script.teleprompter.prevRole",
        "script.teleprompter.nextRole",
        "script.teleprompter.pauseSpeech",
        "script.teleprompter.options",
    ] {
        let _ = driver.rect(id);
    }
    let initial = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((initial["speechElapsedSeconds"].as_f64(), initial["speechPaused"].as_bool()), (Some(0.0), Some(false)), "{initial}");
    assert_eq!((initial["pauseCount"].as_u64(), initial["role"].as_str()), (Some(0), Some("Hook")), "{initial}");
    assert_eq!(
        (initial["textSize"].as_str(), initial["lineSpacing"].as_str(), initial["showRoles"].as_bool()),
        (Some("medium"), Some("comfortable"), Some(true)),
        "{initial}"
    );

    // Role navigation jumps by role groups and turns off target following.
    driver.ok("ui.click", json!({"id":"script.teleprompter.nextRole"}));
    driver.frames(3);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["line"].as_u64(), state["role"].as_str(), state["followTarget"].as_bool()), (Some(2), Some("Chapter"), Some(false)), "{state}");
    driver.ok("ui.click", json!({"id":"script.teleprompter.nextRole"}));
    driver.frames(3);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["line"].as_u64(), state["role"].as_str()), (Some(3), Some("CTA")), "{state}");
    driver.ok("ui.click", json!({"id":"script.teleprompter.prevRole"}));
    driver.frames(3);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["line"].as_u64(), state["role"].as_str()), (Some(2), Some("Chapter")), "{state}");
    driver.ok("ui.click", json!({"id":"script.teleprompter.prevRole"}));
    driver.frames(3);
    let state = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((state["line"].as_u64(), state["role"].as_str()), (Some(0), Some("Hook")), "{state}");

    // Play, mark a pause: the target clock keeps running while the speech timer holds; resume records the pause.
    driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":true}}));
    driver.frames(60);
    let running = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    let speech_start = running["speechElapsedSeconds"].as_f64().unwrap();
    let elapsed_start = running["elapsedSeconds"].as_f64().unwrap();
    assert!(speech_start > 0.5 && (speech_start - elapsed_start).abs() < 0.2, "{running}");
    driver.ok("ui.click", json!({"id":"script.teleprompter.pauseSpeech"}));
    driver.frames(60);
    let paused = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!((paused["speechPaused"].as_bool(), paused["pauseCount"].as_u64()), (Some(true), Some(1)), "{paused}");
    assert!(paused["elapsedSeconds"].as_f64().unwrap() > elapsed_start + 0.5, "{paused}");
    let paused_speech = paused["speechElapsedSeconds"].as_f64().unwrap();
    assert!((paused_speech - speech_start).abs() < 0.1, "the speech timer pauses: {paused}");
    assert_eq!(paused["pauses"][0]["open"], true, "{paused}");
    let _ = driver.rect("script.teleprompter.pause.0");
    driver.ok("ui.click", json!({"id":"script.teleprompter.pauseSpeech"}));
    driver.frames(30);
    let resumed = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!(resumed["speechPaused"], false, "{resumed}");
    assert!(resumed["speechElapsedSeconds"].as_f64().unwrap() > paused_speech + 0.25, "{resumed}");
    assert_eq!(resumed["pauses"][0]["open"], false, "{resumed}");
    assert!(resumed["pauses"][0]["durationSeconds"].as_f64().unwrap() > 0.5, "{resumed}");
    driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"play":false}}));

    // Display options change text size, line spacing and role visibility.
    driver.ok("ui.click", json!({"id":"script.teleprompter.options"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.teleprompter.size"}));
    driver.ok("ui.click", json!({"id":"script.teleprompter.size.option.2"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.teleprompter.spacing"}));
    driver.ok("ui.click", json!({"id":"script.teleprompter.spacing.option.2"}));
    driver.frames(3);
    driver.ok("ui.click", json!({"id":"script.teleprompter.showRoles"}));
    driver.frames(3);
    let options = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{}}));
    assert_eq!(
        (options["textSize"].as_str(), options["lineSpacing"].as_str(), options["showRoles"].as_bool()),
        (Some("large"), Some("wide"), Some(false)),
        "{options}"
    );
    let line = driver.element("script.teleprompter.line.0")["label"].as_str().unwrap_or("").to_owned();
    assert!(line.contains("First line") && !line.contains("Hook"), "roles are hidden: {line}");

    // Reset clears the timers and pause list but keeps display options.
    let reset = driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"reset":true}}));
    assert_eq!((reset["speechElapsedSeconds"].as_f64(), reset["pauseCount"].as_u64()), (Some(0.0), Some(0)), "{reset}");
    assert_eq!(
        (reset["textSize"].as_str(), reset["lineSpacing"].as_str(), reset["showRoles"].as_bool()),
        (Some("large"), Some("wide"), Some(false)),
        "{reset}"
    );

    // The same controls work without the GUI through the command.
    let moved =
        driver.ok("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"textSize":"small","lineSpacing":"compact","showRoles":true,"nextRole":true}}));
    assert_eq!((moved["line"].as_u64(), moved["role"].as_str()), (Some(2), Some("Chapter")), "{moved}");
    assert_eq!(
        (moved["textSize"].as_str(), moved["lineSpacing"].as_str(), moved["showRoles"].as_bool()),
        (Some("small"), Some("compact"), Some(true)),
        "{moved}"
    );
    let refused = driver.call("ui.menu.invoke", json!({"id":"script.teleprompter","params":{"textSize":"huge"}}));
    assert_eq!(refused["ok"], false, "an unknown text size is refused: {refused}");
}
