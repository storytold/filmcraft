//! Headless UI tests of the M8.9 / M12.6 panels: Video Scopes (layouts, the settings menu,
//! footer), Metadata (edit a field by typing, undo), Timecode, Events, Progress and the Reference
//! Monitor, each opened from Window ▸ and driven by automation id through the control channel.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write `panels-*.png`.

#![allow(dead_code)]

use std::sync::Arc;

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::{By, Queryable};
use filmcraft_engine::Session;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn with(session: Session) -> Self {
        Self::open(session, with_snapshots(builder()))
    }
    fn demo() -> Self {
        let session = demo_session();
        Self::with(session)
    }

    /// The id and rect of each automation element whose id starts with `prefix`.
    fn rects(&mut self, prefix: &str) -> Vec<(String, egui::Rect)> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let r: Vec<f32> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect();
                (e["id"].as_str().unwrap().to_string(), egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3])))
            })
            .collect()
    }

    /// The bounds of the open dock panel menu in the main window's access tree.
    fn panel_menu_rect(&self) -> Option<egui::Rect> {
        let tree = craft::ui::runtime::windows::WindowHost::of(&self.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("an access tree");
        let menus = tree.with_role(craft::ui::runtime::access::Role::MENU);
        assert!(menus.len() <= 1, "{} menus are open", menus.len());
        menus.first().map(|&menu| tree.bounds_of(menu).expect("the panel menu's bounds"))
    }

    /// The place of the icon of the row keyed `row`, as the last frame's pointer record has it: a
    /// row's icon is a pointer part of the row, with no access node of its own (the row's name says
    /// what it shows). `None` when the row shows no icon, or no single row has the key.
    fn row_icon(&mut self, row: &str) -> Option<egui::Rect> {
        let ctx = self.harness.ctx.clone();
        let tree = craft::ui::runtime::windows::WindowHost::of(&ctx).access_tree_view(egui::ViewportId::ROOT)?;
        let nodes = tree.find_key(row);
        let [node] = nodes.as_slice() else { return None };
        let icon = craft::ui::testing::pointer::part_rect_of_node(&ctx, (*node).into(), craft::behavior::PartKey::new("icon"))?;
        let bounds = tree.bounds_of(*node)?;
        assert!(bounds.contains_rect(icon), "{row}'s icon {icon:?} lies inside the row {bounds:?}");
        Some(icon)
    }

    fn label(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).and_then(|e| e["label"].as_str().map(str::to_string)).unwrap_or_default()
    }

    /// The value a field shows (its whole text), where `label` is its accessible name.
    fn value(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).and_then(|e| e["value"].as_str().map(str::to_string)).unwrap_or_default()
    }

    fn ui_panels(&mut self) -> Value {
        self.ok("ui.inspect", json!({}))["ui"]["panels"].clone()
    }

    /// The value the Info panel's row named `row` shows; `None` when Info shows no such row.
    fn info_row(&mut self, row: &str) -> Option<String> {
        let panel = self.harness.get(By::new().predicate(|n| n.author_id() == Some("panel.Info")));
        panel.query_all(By::new().label(row)).find_map(|n| n.value())
    }
}

#[test]
fn every_panel_opens_from_the_window_menu() {
    let mut d = Driver::demo();
    let menu = d.ok("ui.menu.list", json!({}));
    let window: Vec<String> =
        menu.as_array().unwrap().iter().filter(|m| m["path"] == json!(["Window"])).filter_map(|m| m["label"].as_str().map(str::to_string)).collect();
    for p in ["Events", "Video Scopes", "Metadata", "Progress", "Project Notes", "Reference Monitor", "Timecode"] {
        assert!(window.iter().any(|w| w == p), "{p} not in Window: {window:?}");
    }
    for (panel, key) in [
        ("LumetriScopes", "scopes.wrench"),
        ("Metadata", "metadata."),
        ("Timecode", "timecode.row.0"),
        ("Events", "events.clearAll"),
        ("Progress", "progress.showFinished"),
        ("ReferenceMonitor", "reference.gang"),
        ("ProjectNotes", "notes.text"),
    ] {
        d.ok("ui.menu.invoke", json!({"id": format!("window.panel.{panel}")}));
        d.frames(3);
        assert!(d.has(&format!("panel.tab.{panel}")), "{panel} has no tab");
        assert!(!d.ids(key).is_empty(), "{panel}: no {key} widgets");
        assert_eq!(d.ok("ui.inspect", json!({}))["ui"]["focused"], json!(panel));
    }
}

/// #284 point 3: the panel menu's Maximize Frame keeps the layout (Restore Frame brings it back),
/// and closing every panel still leaves a dock that Window ▸ can reopen panels into.
#[test]
fn panel_menu_maximize_restores_and_an_empty_dock_reopens() {
    use filmcraft_ui_egui::dock::PanelKind;
    let dir = tempfile::tempdir().unwrap();
    let mut d = Driver::open(crate::support::in_browser_dir(crate::support::demo_session(), dir.path()), crate::support::builder());
    let layout = d.app().ui.dock.clone();
    d.click("panel.menu.Program");
    assert_eq!(d.label("panel.menu.Program.maximize"), "Maximize Frame");
    d.click("panel.menu.Program.maximize");
    assert_eq!(d.app().ui.keys.maximized, Some(PanelKind::Program));
    assert!(!d.has("panel.Timeline"), "only the maximized panel is shown");
    d.click("panel.menu.Program");
    assert_eq!(d.label("panel.menu.Program.maximize"), "Restore Frame");
    d.click("panel.menu.Program.maximize");
    assert_eq!(d.app().ui.keys.maximized, None);
    assert_eq!(d.app().ui.dock, layout, "the layout survives maximize / restore");
    assert!(d.has("panel.Timeline"));

    for p in layout.panels() {
        d.ok("ui.panel.close", json!({"panel": p.id()}));
    }
    assert_eq!(d.app().ui.dock.root, None);
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Program"}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Timeline"}));
    d.frames(3);
    assert!(d.has("panel.tab.Program") && d.has("panel.tab.Timeline"));
}

/// The Source panel menu: Close Panel, then the recent clips, then the clip's Close beside Close All.
#[test]
fn the_source_panel_menu_keeps_its_two_close_rows_together_after_the_clips() {
    let mut d = Driver::demo();
    let first = d.app().session.project.items.iter().find(|(_, item)| item.name == "Ocean_Sunset.mp4").map(|(id, _)| id.0).expect("a clip");
    d.exec("source.open", json!({"item": first}));
    d.frames(3);
    d.click("panel.menu.Source");
    let top = |d: &mut Driver, id: &str| {
        let found = d.ok("ui.elements", json!({"prefix": id})).as_array().and_then(|all| all.iter().find(|e| e["id"] == id).cloned());
        crate::support::rect_of(&found.unwrap_or_else(|| panic!("no {id}")))[1]
    };
    let (panel, clip) = (top(&mut d, "panel.menu.Source.close"), top(&mut d, &format!("panel.menu.Source.recent.{first}")));
    let (close, close_all) = (top(&mut d, "panel.menu.Source.closeClip"), top(&mut d, "panel.menu.Source.closeAll"));
    assert!(panel < clip && clip < close, "Close Panel, then the clips, then the clip's Close");
    assert!(close < close_all, "Close All follows the clip's Close");
    assert_eq!(d.label("panel.menu.Source.closeClip"), "Close");
}

/// The History panel menu: Delete Redoable Actions asks for OK and then forgets the dimmed steps
/// (Backspace in the History panel asks the same), and Clear History forgets every step. The
/// project stays as it is.
#[test]
fn history_panel_menu_deletes_redoable_actions_and_clears_the_history() {
    let mut d = Driver::demo();
    for name in ["A", "B", "C"] {
        d.exec("file.newBin", json!({"name": name}));
    }
    d.exec("edit.undo", json!({}));
    d.exec("edit.undo", json!({}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.History"}));
    d.frames(3);
    let redo = |d: &mut Driver| d.exec("history.list", json!({}))["redo"].as_array().unwrap().len();
    assert_eq!(redo(&mut d), 2);
    let project = d.app().session.project.clone();

    d.click("panel.menu.History");
    assert_eq!(d.label("panel.menu.History.deleteRedoable"), "Delete Redoable Actions");
    assert_eq!(d.label("panel.menu.History.clear"), "Clear History");
    d.click("panel.menu.History.deleteRedoable");
    assert!(d.has("history.deleteRedoable.ok"), "Delete Redoable Actions asks first");
    assert_eq!(redo(&mut d), 2, "nothing is deleted before OK");
    d.click("history.deleteRedoable.cancel");
    assert!(!d.has("history.deleteRedoable.ok"));
    assert_eq!(redo(&mut d), 2, "Cancel keeps the steps");

    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    assert!(d.has("history.deleteRedoable.ok"), "Backspace in the History panel asks too");
    d.click("history.deleteRedoable.ok");
    assert!(!d.has("history.deleteRedoable.ok"));
    assert_eq!(redo(&mut d), 0);
    assert_eq!(*d.app().session.project, *project, "the project does not change");

    d.click("panel.menu.History");
    d.click("panel.menu.History.clear");
    assert_eq!(d.exec("history.list", json!({})), json!({"undo": [], "redo": []}));
    assert_eq!(*d.app().session.project, *project, "the project does not change");
    assert!(!d.app().session.is_enabled("history.clear"), "an empty history has nothing to clear");
}

/// Each History row shows the icon of the command that made its step, oldest first, and an undone
/// step keeps its icon. The Open row has none. Clicking a row still moves the project to it.
#[test]
fn history_rows_show_the_command_icon() {
    let mut d = Driver::demo();
    let n0 = d.app().session.history.undo.len();
    d.exec("file.newBin", json!({"name": "A"}));
    d.exec("markers.add", json!({}));
    d.exec("edit.undo", json!({}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.History"}));
    d.frames(3);
    let (bin, marker) = (format!("history.row.{}", n0 + 1), format!("history.row.{}", n0 + 2));
    assert_eq!(d.label("history.row.0"), "Open");
    assert!(d.row_icon("history.row.0").is_none(), "the starting state is not an action");
    assert!(d.row_icon(&bin).is_some(), "an action row shows an icon");
    assert!(d.row_icon(&marker).is_some(), "an undone step keeps its icon");
    assert!(!d.has(&format!("history.row.{}", n0 + 3)));

    d.click(&marker);
    assert_eq!(d.app().session.history.redo.len(), 0, "clicking the undone row redoes it");
    assert!(d.row_icon(&marker).is_some());
    d.click(&bin);
    assert_eq!(d.app().session.history.redo.len(), 1);
    assert!(d.row_icon(&marker).is_some(), "the icon stays with its row through undo");
}

#[test]
fn lumetri_scopes_layouts_menu_and_footer() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Color"}));
    d.ok("ui.panel.show", json!({"panel": "LumetriScopes"}));
    // the default: RGB parade, Rec. 709, 8 Bit, Clamp Signal
    d.wait_for("scopes.view.parade");
    assert_eq!(d.label("scopes.space"), "Rec. 709");
    let p = d.ui_panels();
    assert_eq!((p["scopes"]["shown"].clone(), p["scopes"]["scale"].clone(), p["scopes"]["clamp"].clone()), (json!(["parade"]), json!("bits8"), json!(true)));
    d.snapshot("panels-scopes-parade", Some("scopes."));
    // the wrench menu: add the YUV vectorscope, switch the waveform type through its submenu
    d.click("scopes.wrench");
    assert!(d.has("scopes.menu.vectorscopeYuv"), "{:?}", d.ids("scopes.menu"));
    d.click("scopes.menu.vectorscopeYuv");
    d.wait_for("scopes.view.vectorscopeYuv");
    assert!(d.has("scopes.view.parade"));
    // Clamp Signal in the footer
    d.click("scopes.clamp");
    assert_eq!(d.ui_panels()["scopes"]["clamp"], json!(false));
    // all five scopes in a grid, through ui.set; then a preset
    d.ok("ui.set", json!({"panels": {"scopes": {"shown": ["vectorscopeYuv", "vectorscopeHls", "histogram", "parade", "waveform"], "waveformType": "yc", "paradeType": "rgbWhite", "brightness": "bright", "targets": "100"}}}));
    for k in ["vectorscopeYuv", "vectorscopeHls", "histogram", "parade", "waveform"] {
        d.wait_for(&format!("scopes.view.{k}"));
    }
    let rects: Vec<Value> = d.ok("ui.elements", json!({"prefix": "scopes.view."})).as_array().unwrap().iter().map(|e| e["rect"].clone()).collect();
    assert_eq!(rects.len(), 5);
    d.snapshot("panels-scopes-five", Some("scopes."));
    d.click("scopes.wrench");
    d.ok("ui.click", json!({"id": "scopes.menu.presets"}));
    d.frames(3);
    d.wait_for("scopes.menu.preset.5");
    d.click("scopes.menu.preset.5");
    let s = d.ui_panels()["scopes"].clone();
    assert_eq!(s["preset"], json!("Four Scopes (YUV, float, no clamp)"), "{s}");
    assert_eq!((s["scale"].clone(), s["clamp"].clone(), s["paradeType"].clone()), (json!("float"), json!(false), json!("yuv")));
    assert_eq!(s["shown"].as_array().unwrap().len(), 4);
    // colour space: Rec. 601 shows in the footer
    d.ok("ui.set", json!({"panels": {"scopes": {"colorSpace": "rec601"}}}));
    d.frames(3);
    assert_eq!(d.label("scopes.space"), "Rec. 601");
    // the numbers behind it, for agents
    let r = d.exec("scopes.read", json!({"scopes": ["histogram"], "colorSpace": "601", "bins": false}));
    assert_eq!(r["matrix"], "Bt601");
    assert!(r["histogram"]["samples"].as_u64().unwrap() > 1000, "{r}");
}

#[test]
fn metadata_panel_edits_a_field_with_undo() {
    let mut d = Driver::demo();
    let item = d.app().session.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).min().unwrap();
    d.app().session.state.project_selection = vec![item];
    d.app().ui.focused = filmcraft_ui_egui::dock::PanelKind::Project;
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Metadata"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.frames(3);
    let name = d.app().session.project.item(item).unwrap().name.clone();
    assert_eq!(d.label("metadata.header"), format!("Clip: {name}"));
    for id in [
        "metadata.field.Name",
        "metadata.label",
        "metadata.field.MediaStart",
        "metadata.field.MediaDuration",
        "metadata.field.Scene",
        "metadata.field.LogNote",
        "metadata.field.FilePath",
        "metadata.section.File",
    ] {
        assert!(d.has(id), "{id} missing: {:?}", d.ids("metadata."));
    }
    d.snapshot("panels-metadata", Some("metadata."));
    // type into Scene and commit with Enter: one undo step
    let undo0 = d.app().session.history.undo.len();
    d.click("metadata.field.Scene");
    d.ok("ui.type", json!({"text": "42A"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.app().session.project.item(item).unwrap().metadata.get("Scene").map(String::as_str), Some("42A"));
    assert_eq!(d.app().session.history.undo.len(), undo0 + 1);
    assert_eq!(d.value("metadata.field.Scene"), "42A");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert!(!d.app().session.project.item(item).unwrap().metadata.contains_key("Scene"));
    // the same edit from an agent
    d.exec("metadata.set", json!({"item": item.0, "field": "Tape Name", "value": "A001"}));
    d.frames(2);
    assert_eq!(d.value("metadata.field.TapeName"), "A001");
}

/// #620: notes typed into Project Notes land in the project; one typing session is one undo step.
#[test]
fn project_notes_panel_types_into_the_project_with_undo() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "window.panel.ProjectNotes"}));
    d.frames(3);
    let undo0 = d.app().session.history.undo.len();
    d.click("notes.text");
    d.ok("ui.type", json!({"text": "Fix logo"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Enter"}));
    d.ok("ui.type", json!({"text": "at 1:02"}));
    d.frames(3);
    assert_eq!(d.app().session.project.notes, "Fix logo\nat 1:02");
    assert_eq!(d.app().session.history.undo.len(), undo0 + 1);
    assert_eq!(d.value("notes.text"), "Fix logo\nat 1:02");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(d.app().session.project.notes, "");
    // an agent writes them, the panel shows them
    d.exec("project.setNotes", json!({"text": "From the script"}));
    d.frames(2);
    assert_eq!(d.value("notes.text"), "From the script");
}

#[test]
fn events_and_progress_panels() {
    let mut d = Driver::demo();
    d.exec("events.clear", json!({}));
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Events"}));
    d.frames(2);
    // a failed command shows up as an error row
    let r = d.call("engine.execute", json!({"command": "presets.rename", "params": {}}));
    assert_eq!(r["ok"], json!(false));
    d.frames(2);
    let rows: Vec<String> = d.ids("events.row.").into_iter().filter(|id| !id["events.row.".len()..].contains('.')).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(d.label(&rows[0]).contains("name"), "{}", d.label(&rows[0]));
    d.click(&rows[0]);
    assert!(d.has("events.details"));
    d.snapshot("panels-events", Some("events."));
    // filter: errors only still shows it; Clear All empties the list
    d.ok("ui.set", json!({"panels": {"events": {"level": "error"}}}));
    d.frames(2);
    assert!(d.ids("events.row.").iter().any(|id| *id == rows[0]));
    d.click("events.clearAll");
    assert!(d.ids("events.row.").is_empty());
    assert!(d.app().session.log.entries.is_empty());
}

/// Cancelling a running job sets its flag, its row then reads Cancelled without a cancel button and
/// the Events log records both ends; unchecking "show finished" hides it.
#[test]
fn progress_panel_cancels_and_hides_finished_jobs() {
    let mut d = Driver::demo();
    d.exec("events.clear", json!({}));
    let job = filmcraft_engine::Job {
        id: 4242,
        label: "Export demo.mp4".into(),
        progress: Arc::new(Default::default()),
        result: Arc::new(std::sync::Mutex::new(None)),
        kind: filmcraft_engine::JobKind::Other,
    };
    job.progress.total.store(10, std::sync::atomic::Ordering::Relaxed);
    job.progress.done.store(4, std::sync::atomic::Ordering::Relaxed);
    d.app().session.jobs.push(job.clone());
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Progress"}));
    d.frames(3);
    assert!(d.label("progress.item.4242").contains("40 %"), "{}", d.label("progress.item.4242"));
    d.snapshot("panels-progress", Some("progress."));
    d.click("progress.item.4242.cancel");
    assert!(job.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
    *job.result.lock().unwrap() = Some(Err("cancelled".into()));
    d.frames(3);
    assert!(!d.has("progress.item.4242.cancel"));
    assert!(d.label("progress.item.4242").contains("Cancelled"));
    // the Events panel logged the job
    let ev = d.exec("events.list", json!({}));
    let msgs: Vec<&str> = ev["entries"].as_array().unwrap().iter().filter_map(|e| e["message"].as_str()).collect();
    assert!(msgs.contains(&"Started: Export demo.mp4") && msgs.contains(&"Cancelled: Export demo.mp4"), "{msgs:?}");
    // hide finished jobs
    d.click("progress.showFinished");
    assert!(!d.has("progress.item.4242"));
}

/// A saved state from before the Events panel counted seen entries and the Timecode rows chose a
/// display loads, and a row with no chosen display saves without the key.
#[test]
fn an_old_ui_state_with_seen_and_explicit_displays_loads() {
    use filmcraft_ui_egui::panels::panel_state::PanelsState;
    let old: PanelsState = serde_json::from_value(json!({
        "events": {"seen": 7},
        "timecode": {"rows": [{"mode": "current", "display": "Timecode"}]}
    }))
    .unwrap();
    let saved = serde_json::to_value(&old).unwrap();
    assert!(saved["events"].get("seen").is_none(), "the dropped counter is ignored on load and not saved: {saved}");
    assert_eq!(saved["timecode"]["rows"][0]["display"], json!("Timecode"));
    let open: PanelsState = serde_json::from_value(json!({"timecode": {"rows": [{"mode": "current"}]}})).unwrap();
    let saved = serde_json::to_value(&open).unwrap();
    assert!(saved["timecode"]["rows"][0].get("display").is_none(), "{saved}");
}

#[test]
fn reference_monitor_parks_gangs_and_shows_scopes() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "window.panel.ReferenceMonitor"}));
    d.frames(3);
    assert_eq!(d.label("reference.timecode"), "00:00:00:00");
    d.exec("playhead.set", json!({"timecode": "00:00:03:00"}));
    d.frames(2);
    // parked: the playhead moved, the reference did not
    assert_eq!(d.label("reference.timecode"), "00:00:00:00");
    d.click("reference.matchPlayhead");
    assert_eq!(d.label("reference.timecode"), "00:00:03:00");
    d.click("reference.stepForward");
    assert_eq!(d.label("reference.timecode"), "00:00:03:01");
    // ganged: follows the playhead
    d.click("reference.gang");
    assert_eq!(d.ui_panels()["reference"]["ganged"], json!(true));
    d.exec("playhead.set", json!({"timecode": "00:00:01:00"}));
    d.frames(2);
    assert_eq!(d.label("reference.timecode"), "00:00:01:00");
    d.wait_for("reference.picture");
    d.snapshot("panels-reference-composite", Some("reference."));
    // scopes of the reference frame
    d.ok("ui.set", json!({"panels": {"reference": {"display": "scopes"}}}));
    d.frames(2);
    assert!(d.has("reference.picture"), "the scope area keeps the picture's id");
    d.wait_for("reference.scopes.view.vectorscopeYuv");
    d.wait_for("reference.scopes.view.waveform");
    d.snapshot("panels-reference-scopes", Some("reference."));
    // a restored list holding one kind twice: unchecking it still leaves a scope
    d.ok("ui.set", json!({"panels": {"reference": {"scopes": ["waveform", "waveform"]}}}));
    d.frames(2);
    let area = d.expect_rect("reference.picture");
    d.ok("ui.click", json!({"x": area[0] + area[2] / 2.0, "y": area[1] + area[3] / 2.0, "button": "right"}));
    d.frames(3);
    d.click("reference.scope.waveform");
    d.frames(2);
    assert_eq!(d.ui_panels()["reference"]["scopes"], json!(["waveform", "waveform"]), "the only kind shown stays");
}

/// Select two different sources using the same Project-row and Timeline-clip clicks as an editor.
fn inspector_selection_driver() -> (Driver, filmcraft_project::ItemId, filmcraft_project::ItemId, filmcraft_project::ClipId) {
    let mut d = Driver::demo();
    let seq = d.app().session.active_sequence().unwrap();
    let a = seq.video_tracks[0].items[0].item;
    let clip = seq.video_tracks[0].items.iter().find(|clip| clip.item != a).unwrap();
    let (b, clip) = (clip.item, clip.id);
    let bin = d
        .app()
        .session
        .project
        .root
        .children
        .iter()
        .find_map(|entry| match entry {
            filmcraft_project::BinEntry::Bin(bin) if bin.name == "Footage" => Some(bin.id.0),
            _ => None,
        })
        .unwrap();
    d.exec("project.view.set", json!({"view":"list"}));
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Metadata"}));
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Info"}));
    d.click("panel.tab.Project");
    d.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin,"how":"inPlace"}}));
    d.click(&format!("project.item.{}", a.0));
    assert_eq!(d.app().session.state.project_selection, vec![a]);
    d.click(&format!("timeline.clip.{}", clip.0));
    assert!(d.app().session.state.selection.contains(&clip));
    (d, a, b, clip)
}

#[test]
fn metadata_keeps_the_timeline_item_when_its_tab_and_field_take_focus() {
    let (mut d, a, b, _) = inspector_selection_driver();
    let b_name = d.app().session.project.item(b).unwrap().name.clone();
    assert_eq!(d.label("metadata.header"), format!("Clip: {b_name}"));
    d.click("panel.tab.Metadata");
    assert_eq!(d.label("metadata.header"), format!("Clip: {b_name}"), "inspector focus must not reactivate the old Project selection");
    let before = serde_json::to_value(&d.app().session.project).unwrap();
    let undo = d.app().session.history.undo.len();
    d.click("metadata.field.Scene");
    d.ok("ui.type", json!({"text":"42B"}));
    d.ok("ui.key", json!({"key":"Enter"}));
    d.frames(3);
    assert_eq!(d.app().session.project.item(b).unwrap().metadata.get("Scene").map(String::as_str), Some("42B"));
    assert!(!d.app().session.project.item(a).unwrap().metadata.contains_key("Scene"));
    assert_eq!(d.app().session.history.undo.len(), undo + 1);
    let after = serde_json::to_value(&d.app().session.project).unwrap();
    d.exec("edit.undo", json!({}));
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), before);
    d.exec("edit.redo", json!({}));
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), after);
    d.snapshot("panels-metadata-timeline-selection", Some("metadata."));
}

#[test]
fn info_follows_the_timeline_item_and_keeps_sequence_information() {
    let (mut d, _, b, _) = inspector_selection_driver();
    let name = d.app().session.project.item(b).unwrap().name.clone();
    d.click("panel.tab.Info");
    assert!(d.harness.query_all_by_label(&name).next().is_some(), "Info must show the selected Timeline item's name");
    assert_eq!(d.label("info.item"), name, "the item header belongs to Info, not another panel");
    assert!(!d.label("info.sequence").is_empty());
    assert!(d.harness.query_all_by_label("Settings").next().is_some(), "Info keeps its lower sequence-information section");
    d.snapshot("panels-info-timeline-selection", None);
}

#[test]
fn info_tracks_follow_cuts_and_renames_while_the_live_readouts_change() {
    let mut d = Driver::demo();
    let (first, second, cut, audio) = {
        let seq = d.harness.state().session.active_sequence().unwrap();
        let clips = &seq.video_tracks[0].items;
        (clips[0].name.clone(), clips[1].name.clone(), seq.settings.frame_rate.frame_at(clips[1].start), seq.audio_tracks[0].items[0].id)
    };
    assert_ne!(first, second);
    d.ok("ui.panel.show", json!({"panel": "Info"}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.ok("ui.set", json!({"holdPerf": {"fps": 60, "queued": 2}}));
    d.frames(4);
    let time = d.info_row("Playhead").unwrap();
    let stats = d.info_row("UI").unwrap();
    assert_eq!(d.info_row("Video 1").as_deref(), Some(first.as_str()));

    d.exec("playhead.set", json!({"frame": 1}));
    d.ok("ui.set", json!({"holdPerf": {"fps": 30, "queued": 1}}));
    d.frames(3);
    assert_eq!(d.info_row("Video 1").as_deref(), Some(first.as_str()));
    assert_ne!(d.info_row("Playhead").unwrap(), time);
    assert_ne!(d.info_row("UI").unwrap(), stats);

    d.exec("clip.rename", json!({"clip": audio.0, "name": "Ocean ambience"}));
    d.frames(3);
    assert_eq!(d.info_row("Audio 1").as_deref(), Some("Ocean ambience"));
    d.exec("playhead.set", json!({"frame": cut}));
    d.frames(3);
    assert_eq!(d.info_row("Video 1"), Some(second));
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(3);
    assert_eq!(d.info_row("Audio 1").as_deref(), Some("Ocean ambience"));
}

/// A subclip has no media of its own: Info shows it the media rows of the movie it subclips.
#[test]
fn info_shows_a_subclip_the_media_rows_of_its_movie() {
    let mut d = Driver::demo();
    let movie = d
        .app()
        .session
        .project
        .items
        .values()
        .filter(|i| i.as_media().is_some_and(|m| m.info.has_video() && m.info.has_audio()))
        .map(|i| i.id)
        .min()
        .expect("a movie with picture and sound");
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Info"}));
    d.exec("project.select", json!({"items":[movie.0]}));
    d.frames(3);
    let rows = |d: &mut Driver| ["Video", "Codec", "Audio"].map(|row| d.info_row(row));
    let movie_rows = rows(&mut d);
    assert!(movie_rows.iter().all(Option::is_some), "the movie shows every media row: {movie_rows:?}");
    // Make Subclip selects the subclip it makes
    let subclip = d.exec("clip.makeSubclip", json!({"item": movie.0, "startFrame": 24, "endFrame": 48}))["item"].as_u64().unwrap();
    d.frames(3);
    let name = d.app().session.project.item(filmcraft_project::ItemId(subclip)).unwrap().name.clone();
    assert_eq!(d.label("info.item"), name, "Info shows the subclip");
    assert_eq!(rows(&mut d), movie_rows);
}

/// A subclip item reads its own rate as the default; Info shows its Duration at its media's rate.
#[test]
fn info_shows_a_subclip_duration_at_its_media_rate() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Info"}));
    // media at a rate other than the one a subclip item reports for itself, so the timecodes differ
    d.exec("file.newSequence", json!({"fps": 25}));
    let bars = d.exec("file.newBarsAndTone", json!({"seconds": 4}))["item"].as_u64().unwrap();
    // Make Subclip selects the subclip it makes
    let subclip = d.exec("clip.makeSubclip", json!({"item": bars, "startFrame": 10, "endFrame": 40}))["item"].as_u64().unwrap();
    d.frames(3);
    let want = {
        let project = &d.app().session.project;
        let it = project.item(filmcraft_project::ItemId(subclip)).unwrap();
        let rate = project.resolve_media(it.id).expect("the subclip has its media").1.frame_rate();
        assert_ne!(rate, filmcraft_time::FrameRate::default(), "the media carries a rate of its own");
        filmcraft_time::format_time(it.duration(), rate, false, filmcraft_time::TimeDisplay::Timecode, 48000)
    };
    assert_eq!(d.info_row("Duration"), Some(want), "Info reads the subclip's duration at the media's rate");
}

/// Info counts a drop-frame item's Duration drop-frame, as the Metadata panel's Media Duration does (#6419): 70 seconds
/// at 29.97 is 2098 frames, `00;01;10;00` drop-frame and `00:01:09:28` non-drop.
#[test]
fn info_shows_a_drop_frame_items_duration_drop_frame() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Info"}));
    let item =
        d.exec("file.newOfflineFile", json!({"fps": 29.97, "timecode": "00:00:00;00", "seconds": 70, "video": true, "audio": false}))["item"].as_u64().unwrap();
    d.exec("project.select", json!({"items":[item]}));
    d.frames(3);
    assert_eq!(d.info_row("Duration").as_deref(), Some("00;01;10;00"));
}

/// The demo project with its first movie's video given a Dolby Vision configuration (an iPhone's
/// 8.4) and that movie selected in the Project panel: the driver, and the label the configuration
/// has in English.
fn dolby_vision_clip() -> (Driver, String) {
    let mut session = demo_session();
    let dv = filmcraft_engine::dolby_vision::DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]).expect("an 8.4 configuration");
    let project = Arc::make_mut(&mut session.project);
    let movie = project.items.values().filter(|i| i.as_media().is_some_and(|m| m.info.has_video())).map(|i| i.id).min().expect("a movie");
    let video = project.item_mut(movie).and_then(|i| i.as_media_mut()).and_then(|m| m.info.video.as_mut()).expect("its video");
    video.dolby_vision = Some(dv);
    let mut d = Driver::with(session);
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Info"}));
    d.exec("project.select", json!({"items":[movie.0]}));
    d.frames(3);
    (d, dv.label(String::from))
}

/// The Info panel names the selected clip's Dolby Vision configuration.
#[test]
fn info_names_a_clip_s_dolby_vision_configuration() {
    let (mut d, label) = dolby_vision_clip();
    assert_eq!(d.info_row(filmcraft_engine::dolby_vision::CAPTION), Some(label));
}

/// The Properties dialog (File ▸ Get Media File Properties for ▸ Selection…) names it too.
#[test]
fn properties_name_a_clip_s_dolby_vision_configuration() {
    let (mut d, label) = dolby_vision_clip();
    d.ok("ui.menu.invoke", json!({"id": "file.mediaProperties"}));
    d.frames(2);
    let line = d.value("properties.file.0.dolbyVision");
    assert!(line.starts_with(filmcraft_engine::dolby_vision::CAPTION) && line.contains(&label), "the Properties dialog's line: {line:?}");
}

#[test]
fn inspectors_follow_reselected_project_items_and_clear_without_stale_targets() {
    let (mut d, a, b, clip) = inspector_selection_driver();
    let a_name = d.app().session.project.item(a).unwrap().name.clone();
    let b_name = d.app().session.project.item(b).unwrap().name.clone();
    let timeline_selection = d.app().session.state.selection.clone();
    let undo = d.app().session.history.undo.len();
    let playhead = d.app().session.playhead();
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), b_name);
    // Selection ownership also follows actual source clicks while both inspectors are hidden.
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Source"}));
    d.click("panel.tab.Project");
    d.click(&format!("project.item.{}", a.0));
    d.click(&format!("timeline.clip.{}", clip.0));
    d.ok("ui.menu.invoke", json!({"id":"window.panel.Metadata"}));
    d.frames(3);
    assert_eq!(d.label("metadata.header"), format!("Clip: {b_name}"));
    d.click("panel.tab.Project");
    d.click(&format!("project.item.{}", a.0));
    d.click("panel.tab.Metadata");
    assert_eq!(d.label("metadata.header"), format!("Clip: {a_name}"));
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), a_name);
    assert_eq!(d.app().session.state.selection, timeline_selection);
    assert_eq!(d.app().session.state.project_selection, vec![a]);
    assert_eq!(d.app().session.history.undo.len(), undo, "inspector focus does not create edits");
    assert_eq!(d.app().session.playhead(), playhead);

    // Preserve Metadata's existing fallback in both directions when a selection is cleared.
    d.click(&format!("timeline.clip.{}", clip.0));
    d.ok("ui.key", json!({"key":"Cmd+Shift+A"}));
    assert!(d.app().session.state.selection.is_empty());
    d.click("panel.tab.Metadata");
    assert_eq!(d.label("metadata.header"), format!("Clip: {a_name}"));
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), a_name);
    d.click(&format!("timeline.clip.{}", clip.0));
    d.click("panel.tab.Project");
    d.ok("ui.key", json!({"key":"Cmd+Shift+A"}));
    assert!(d.app().session.state.project_selection.is_empty());
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), b_name);
    d.click("panel.tab.Metadata");
    assert_eq!(d.label("metadata.header"), format!("Clip: {b_name}"));
    d.ok("ui.set", json!({"theme":"light"}));
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), b_name, "theme and inspector changes keep the selection source");
    d.snapshot("panels-info-timeline-selection-light", Some("info."));

    d.click(&format!("timeline.clip.{}", clip.0));
    d.ok("ui.key", json!({"key":"Cmd+Shift+A"}));
    assert!(d.app().session.state.selection.is_empty());
    d.click("panel.tab.Metadata");
    assert!(d.has("metadata.empty"));
    d.click("panel.tab.Info");
    assert!(!d.has("info.item"));
    assert!(!d.label("info.sequence").is_empty(), "active sequence details remain with no clip selected");

    d.click("panel.tab.Project");
    d.click(&format!("project.item.{}", a.0));
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), a_name);
    d.exec("file.newProject", json!({"name":"Fresh inspector project"}));
    d.frames(3);
    assert!(!d.has("info.item"), "no item identity is retained from the old project");
    assert!(!d.has("info.sequence"));
    d.click("panel.tab.Metadata");
    assert!(d.has("metadata.empty"));
}

#[test]
fn inspector_source_defaults_when_loading_an_older_ui_state() {
    let ui = filmcraft_ui_egui::state::UiState::default();
    let mut saved = serde_json::to_value(&ui).unwrap();
    saved["panels"].as_object_mut().unwrap().remove("inspectorSource");
    let restored: filmcraft_ui_egui::state::UiState = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.panels.inspector_source, filmcraft_ui_egui::panels::panel_state::InspectorSource::Project);
    assert_eq!(restored.panels.scopes, ui.panels.scopes);
}

#[test]
fn middle_closing_an_inactive_project_tab_keeps_the_inspector_target() {
    let (mut d, _, b, _) = inspector_selection_driver();
    let name = d.app().session.project.item(b).unwrap().name.clone();
    d.click("panel.tab.Info");
    assert_eq!(d.label("info.item"), name);
    assert!(d.has("panel.tab.Project"), "the inactive Project tab must be visible before closing it");
    let project = serde_json::to_value(&d.app().session.project).unwrap();
    let state = d.exec("state.inspect", json!({}));
    let history = d.exec("history.list", json!({}));
    let revision = d.app().session.revision;

    // The dock closes a tab by a middle click only where its tabs show close buttons, which
    // FilmCraft's do not: the inactive tab closes from its panel command instead.
    d.ok("ui.panel.close", json!({"panel": "Project"}));
    d.frames(3);
    assert!(!d.has("panel.tab.Project"), "closing the inactive tab removes it");
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), project);
    assert_eq!(d.exec("state.inspect", json!({})), state);
    assert_eq!(d.exec("history.list", json!({})), history);
    assert_eq!(d.app().session.revision, revision);
    let focused = d.app().ui.focused;
    let source = d.app().ui.panels.inspector_source;
    assert_eq!(d.label("info.item"), name, "closing a tab must not select its stale item; focused={focused:?}, source={source:?}");
}

/// #2264, #2265: with the graphic editor focused and a layer selected, Edit ▸ Copy / Paste /
/// Duplicate act on graphic layers; with the Timeline focused they stay clip edits.
#[test]
fn edit_copy_paste_duplicate_act_on_graphic_layers_in_the_graphic_editor() {
    let mut d = Driver::demo();
    let clip = d.exec("graphics.newRectangle", json!({"position": [300, 200], "size": [100, 60]}))["clip"].as_u64().unwrap();
    d.exec("graphics.newEllipse", json!({"clip": clip, "position": [500, 400], "size": [40, 40]}));
    let count = |d: &mut Driver| d.exec("graphics.list", json!({"clip": clip}))["layers"].as_array().unwrap().len();
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    // the Timeline has focus: Copy copies the clip, not a layer
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(2);
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    assert!(d.app().session.state.layer_clipboard.is_empty());
    // the graphic editor has focus: Copy / Paste / Duplicate act on the selected layer
    d.ok("ui.set", json!({"focused": "Properties"}));
    d.frames(2);
    d.ok("ui.menu.invoke", json!({"id": "edit.copy"}));
    assert_eq!(d.app().session.state.layer_clipboard.len(), 1);
    d.ok("ui.menu.invoke", json!({"id": "edit.paste"}));
    assert_eq!(count(&mut d), 3);
    assert_eq!(d.app().session.state.graphic_layers, vec![2], "the pasted layer is selected");
    d.ok("ui.menu.invoke", json!({"id": "edit.duplicate"}));
    assert_eq!(count(&mut d), 4);
    assert_eq!(d.app().session.state.graphic_layers, vec![3]);
    // Edit ▸ Paste is enabled for copied layers, whatever the clip clipboard holds (#2460 review)
    d.app().session.state.clipboard.clear();
    let paste = |d: &mut Driver| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == "edit.paste").unwrap()["enabled"] == true
    };
    assert!(paste(&mut d), "Paste is enabled for the copied layer");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(2);
    assert!(!paste(&mut d), "the Timeline has no clips to paste");
    // Cmd+D duplicates the layer in the graphic editor, not a transition (#2460 review)
    for panel in ["Properties", "Essential Graphics"] {
        d.ok("ui.set", json!({"focused": panel}));
        d.frames(2);
        let n = count(&mut d);
        d.ok("ui.key", json!({"key": "Cmd+D"}));
        d.frames(2);
        assert_eq!(count(&mut d), n + 1, "Cmd+D in {panel}");
    }
}

/// #2264, #2265: a right-click on a row of the layer list opens Copy, Paste, Duplicate and Delete Layer for that
/// layer, whichever one is selected.
#[test]
fn the_layer_list_menu_acts_on_the_clicked_layer() {
    let mut d = Driver::demo();
    let clip = d.exec("graphics.newRectangle", json!({"position": [300, 200], "size": [100, 60]}))["clip"].as_u64().unwrap();
    d.exec("graphics.newEllipse", json!({"clip": clip, "position": [500, 400], "size": [40, 40]}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [1]}));
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.frames(3);
    let kinds = |d: &mut Driver| -> Vec<String> {
        let list = d.exec("graphics.list", json!({"clip": clip}));
        list["layers"].as_array().unwrap().iter().map(|l| l["kind"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(kinds(&mut d), ["Rectangle", "Ellipse"]);
    let open = |d: &mut Driver, layer: usize| {
        d.ok("ui.click", json!({"id": format!("graphics.layers.{layer}"), "button": "right"}));
        d.frames(3);
    };
    let choose = |d: &mut Driver, layer: usize, part: &str| {
        open(d, layer);
        d.click(&format!("graphics.layers.{layer}.menu.{part}"));
        d.frames(3);
        assert!(!d.has(&format!("graphics.layers.{layer}.menu.{part}")), "choosing {part} closes the menu");
    };
    // nothing copied yet: Paste is there but does nothing
    open(&mut d, 0);
    d.click("graphics.layers.0.menu.paste");
    d.frames(3);
    assert_eq!(kinds(&mut d).len(), 2, "Paste is disabled with nothing copied");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    choose(&mut d, 0, "copy");
    choose(&mut d, 1, "paste");
    assert_eq!(kinds(&mut d), ["Rectangle", "Ellipse", "Rectangle"], "the clicked rectangle was copied, not the selected ellipse");
    choose(&mut d, 1, "duplicate");
    assert_eq!(kinds(&mut d), ["Rectangle", "Ellipse", "Ellipse", "Rectangle"]);
    choose(&mut d, 0, "delete");
    assert_eq!(kinds(&mut d), ["Ellipse", "Ellipse", "Rectangle"]);
}

#[test]
fn metadata_custom_name_edits_without_renaming_clip() {
    let mut d = Driver::demo();
    let item = d.app().session.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).min().unwrap();
    let name = d.app().session.project.item(item).unwrap().name.clone();
    d.exec("metadata.set", json!({"item": item.0, "fields": {"metadata:Name": "", "metadata:Label": "custom label"}}));
    d.app().session.state.project_selection = vec![item];
    d.ok("ui.menu.invoke", json!({"id": "window.panel.Metadata"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.frames(3);
    // Scroll the metadata panel to the stored fields, below the file properties.
    d.ok("ui.scroll", json!({"id": "metadata.field.Scene", "dy": -1500.0}));
    d.frames(3);
    d.click("metadata.field.metadata:Name");
    d.ok("ui.type", json!({"text": "original"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.app().session.project.item(item).unwrap().name, name);
    assert_eq!(d.app().session.project.item(item).unwrap().metadata["Name"], "original");
    d.snapshot("panels-metadata-custom", Some("metadata."));
    // Engine-visible identities remain separate from their display labels.
    let fields = filmcraft_engine::panels::metadata_fields(&d.app().session.project, item, String::from);
    assert!(fields.iter().any(|f| f.id == "Name" && f.value == name));
    assert!(fields.iter().any(|f| f.id == "metadata:Name" && f.value == "original"));
}

/// #2719: opening the Presets folder scans `<data dir>/Effect Presets`, so a preset file copied
/// there while the app is running shows up without choosing Scan or restarting.
#[test]
fn opening_presets_folder_scans_the_library() {
    let data = tempfile::tempdir().unwrap();
    let mut session = demo_session();
    session.presets.set_dir(data.path());
    let library = session.presets.library_dir().unwrap();
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.frames(3);

    let name = "Dropped While Running";
    let mut preset = serde_json::to_value(&d.app().session.presets.all()[0]).unwrap();
    preset["name"] = json!(name);
    let file = json!({"format": "filmcraft.effect-presets", "version": 1, "presets": [preset]});
    std::fs::write(library.join("dropped.json"), serde_json::to_vec(&file).unwrap()).unwrap();
    d.frames(2);
    assert!(!d.app().session.presets.all().iter().any(|p| p.name == name), "nothing scans before the folder opens");

    d.click("effects.folder.Presets");
    assert!(d.app().session.presets.all().iter().any(|p| p.name == name), "opening Presets loads the dropped file");
    // The list shows only the rows in view (next's dock gives the panel a shorter body): scroll it a row at a time
    // until the newly scanned preset, the last of the Presets folder, comes into view.
    let list = d.element("effects.list").expect("the effects list");
    for _ in 0..20 {
        if d.ids("effects.preset.").iter().any(|id| id.ends_with(name)) {
            break;
        }
        d.ok("ui.scroll", json!({"x": list[0] + list[2] / 2.0, "y": list[1] + list[3] / 2.0, "dy": -20.0}));
        d.frames(3);
    }
    assert!(d.ids("effects.preset.").iter().any(|id| id.ends_with(name)), "{:?}", d.ids("effects.preset."));
}

/// A folder of presets (a `Folder ▸ Name` preset) is keyed `effects.presetFolder.Presets/<path>`, apart from the
/// Effects folders, and opens to its presets.
#[test]
fn a_preset_folder_keeps_its_own_key() {
    let data = tempfile::tempdir().unwrap();
    let mut session = demo_session();
    session.presets.set_dir(data.path());
    let library = session.presets.library_dir().unwrap();
    let mut preset = serde_json::to_value(&session.presets.all()[0]).unwrap();
    preset["name"] = json!("Wedding ▸ Warm Glow");
    let file = json!({"format": "filmcraft.effect-presets", "version": 1, "presets": [preset]});
    std::fs::write(library.join("wedding.json"), serde_json::to_vec(&file).unwrap()).unwrap();
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.frames(3);
    d.click("effects.folder.Presets");
    assert!(d.has("effects.presetFolder.Presets/Wedding"), "{:?}", d.ids("effects."));
    assert!(!d.has("effects.folder.Presets/Wedding"));
    d.click("effects.presetFolder.Presets/Wedding");
    assert!(d.ids("effects.preset.").iter().any(|id| id.ends_with("Warm Glow")), "{:?}", d.ids("effects.preset."));
}

/// Each requested click toggles its Effects folder once, even beside arrow keys that move through the folders.
#[test]
fn a_requested_click_opens_an_effects_folder_once_beside_arrow_keys() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Effects"}));
    d.app().ui.expanded_fx.clear();
    d.frames(3);
    // the arrow keys go from Lumetri Presets to Audio Effects, then to Audio Transitions
    for (arrows, clicked, expanded) in [
        (1, &["Audio Transitions"][..], "Audio Transitions"),
        (1, &["Audio Effects"][..], "Audio Effects"),
        (2, &["Audio Effects"][..], "Audio Effects"),
        (1, &["Audio Effects", "Audio Transitions", "Audio Effects"][..], "Audio Transitions"),
    ] {
        d.click("effects.folder.Lumetri Presets");
        d.app().ui.expanded_fx.clear();
        // past the double click time
        d.frames(60);
        let arrow = egui::Event::Key { key: egui::Key::ArrowDown, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let clicks: Vec<_> = clicked.iter().map(|folder| d.requested_click(&format!("effects.folder.{folder}"))).collect();
        d.harness.input_mut().events.extend(std::iter::repeat_n(arrow, arrows).chain(clicks));
        d.frames(3);
        assert_eq!(d.app().ui.expanded_fx, [expanded], "{arrows} arrow keys with clicks on {clicked:?}");
    }
}

/// #3669: opening a clip in the Source monitor must also focus it, so Space plays that clip.
#[test]
fn opening_a_clip_in_source_focuses_it_so_space_plays_it() {
    let (mut d, a, _, _) = inspector_selection_driver();
    d.click("panel.tab.Project");
    // what a double-click on a Project item runs
    d.exec("source.open", json!({"item": a.0}));
    d.frames(3);
    assert_eq!(d.app().session.state.source_item, Some(a));
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Source, "Source takes focus");
    assert!(!d.app().source_playback.clock.playing);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert!(d.app().source_playback.clock.playing, "Space plays the Source clip");
}

/// #3669: a closed Source panel is reopened (not left hidden) when a clip opens in it.
#[test]
fn opening_a_clip_in_source_reopens_a_closed_source_panel() {
    use filmcraft_ui_egui::dock::PanelKind;
    let (mut d, a, _, _) = inspector_selection_driver();
    d.ok("ui.panel.close", json!({"panel": PanelKind::Source.id()}));
    d.frames(2);
    assert!(!d.app().ui.dock.contains(&PanelKind::Source), "Source is closed");
    d.exec("source.open", json!({"item": a.0}));
    d.frames(3);
    assert!(d.app().ui.dock.contains(&PanelKind::Source), "Source is docked again");
    assert_eq!(d.app().ui.focused, PanelKind::Source);
}

/// #3669: another maximized panel no longer hides the Source monitor that just got focus.
#[test]
fn opening_a_clip_in_source_clears_another_panels_maximize() {
    use filmcraft_ui_egui::dock::PanelKind;
    let (mut d, a, _, _) = inspector_selection_driver();
    d.app().ui.keys.maximized = Some(PanelKind::Project);
    d.exec("source.open", json!({"item": a.0}));
    d.frames(3);
    assert_eq!(d.app().ui.keys.maximized, None, "the maximize is cleared so Source is visible");
    assert_eq!(d.app().ui.focused, PanelKind::Source);
}

/// #4689 review: each panel's ≡ menu keeps the size it measured, so a short menu opened first does
/// not shrink the next panel's menu. Without a per-panel id the Project menu took the 190×108 of the
/// Program menu before it and scrolled its own items out of sight.
#[test]
fn a_short_panel_menu_does_not_shrink_the_next_panels_menu() {
    fn rect(d: &mut Driver, id: &str) -> egui::Rect {
        d.rects(id).into_iter().find(|(i, _)| i == id).map(|(_, r)| r).unwrap()
    }
    fn escape(d: &mut Driver) {
        d.harness.input_mut().events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
        d.frames(2);
    }
    let mut d = Driver::demo();
    d.click("panel.menu.Program");
    let short = d.panel_menu_rect().expect("the panel menu is open");
    escape(&mut d);
    assert!(d.panel_menu_rect().is_none(), "Escape closes the Program menu");
    d.click("panel.menu.Project");
    let menu = d.panel_menu_rect().expect("the panel menu is open");
    let save = rect(&mut d, "project.menu.saveProject");
    assert!(menu.height() > short.height(), "the Project menu {menu:?} kept the Program menu's {short:?}");
    assert!(menu.width() >= short.width(), "the Project menu {menu:?} kept the Program menu's {short:?}");
    assert!(menu.contains_rect(save), "the Project menu {menu:?} scrolls its own items out of sight: Save Project at {save:?}");
}

/// #4689 review: a panel's ≡ menu measures itself again each time it opens, so the Source menu
/// grows with the recent clips opened since it last opened instead of keeping its first size and
/// scrolling Close and Close All out of sight.
#[test]
fn the_source_panel_menu_grows_with_the_clips_opened_since_it_last_opened() {
    fn rect(d: &mut Driver, id: &str) -> egui::Rect {
        d.rects(id).into_iter().find(|(i, _)| i == id).map(|(_, r)| r).unwrap()
    }
    let mut d = Driver::demo();
    let mut items = Vec::new();
    let seq = d.app().session.active_sequence().unwrap();
    for track in seq.video_tracks.iter().chain(seq.audio_tracks.iter()) {
        for clip in &track.items {
            if !items.contains(&clip.item) {
                items.push(clip.item);
            }
        }
    }
    assert!(items.len() >= 2, "the demo has clips of {} items", items.len());
    d.click("panel.menu.Source");
    let empty = d.panel_menu_rect().expect("the panel menu is open");
    d.harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    });
    d.frames(2);
    assert!(d.panel_menu_rect().is_none(), "Escape closes the Source menu");
    for item in &items {
        d.exec("source.open", json!({"item": item.0}));
        d.frames(1);
    }
    d.frames(2);
    d.click("panel.menu.Source");
    let menu = d.panel_menu_rect().expect("the panel menu is open");
    let close_all = rect(&mut d, "panel.menu.Source.closeAll");
    assert!(menu.height() > empty.height(), "the Source menu {menu:?} kept its size {empty:?} from before the clips");
    assert!(menu.contains_rect(close_all), "the Source menu {menu:?} scrolls Close All out of sight at {close_all:?}");
}

/// #4689: the Project panel's ≡ menu is as wide as its items, not the window, so a click on the
/// Timeline beside it is a click elsewhere and closes it, as Escape does.
#[test]
fn project_panel_menu_closes_on_a_click_on_the_timeline_and_on_escape() {
    fn send(d: &mut Driver, event: egui::Event) {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    }
    fn rect(d: &mut Driver, id: &str) -> egui::Rect {
        d.rects(id).into_iter().find(|(i, _)| i == id).map(|(_, r)| r).unwrap()
    }
    let mut d = Driver::demo();
    let timeline = rect(&mut d, "panel.Timeline").center();
    d.click("panel.menu.Project");
    assert!(d.has("project.menu.closeProject"), "the menu opens");
    let menu = d.panel_menu_rect().expect("the panel menu is open");
    assert!(menu.width() < 800.0 && !menu.contains(timeline), "the menu {menu:?} reaches across the Timeline at {timeline:?}");
    send(&mut d, egui::Event::PointerMoved(timeline));
    for pressed in [true, false] {
        send(&mut d, egui::Event::PointerButton { pos: timeline, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
    d.frames(2);
    assert!(!d.has("project.menu.closeProject"), "a click on the Timeline leaves the menu open");

    d.click("panel.menu.Project");
    assert!(d.has("project.menu.closeProject"), "the menu opens again");
    send(&mut d, egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    d.frames(2);
    assert!(!d.has("project.menu.closeProject"), "Escape leaves the menu open");
}

/// `ui.debug.job` replaces and clears only its own stand-ins: a live job keeps its tracking and its queue item, and a
/// stand-in moved to another queue item leaves the first one.
#[test]
fn debug_jobs_touch_only_their_own_stand_ins() {
    use filmcraft_engine::export_tools::QueueStatus;
    let dir = tempfile::tempdir().unwrap();
    let mut d = Driver::demo();
    let add = |d: &mut Driver, name: &str| {
        d.exec("export.queue.add", json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": dir.path().join(name)}))["added"][0].as_u64().unwrap()
    };
    let (a, b) = (add(&mut d, "a.wav"), add(&mut d, "b.wav"));
    let status = |d: &mut Driver, id: u64| {
        let item = d.app().session.export_queue.items.iter().find(|item| item.id == id).unwrap();
        (item.status, item.job)
    };
    // a live job encoding item A
    let live = 9_001;
    d.app().session.jobs.push(filmcraft_engine::Job::new(live, "Export".into(), filmcraft_engine::JobKind::Queue));
    if let Some(item) = d.app().session.export_queue.items.iter_mut().find(|item| item.id == a) {
        (item.status, item.job) = (QueueStatus::Encoding, Some(live));
    }
    for params in [json!({"id": live, "clear": true}), json!({"id": live, "label": "Stand-in"})] {
        let reply = d.call("ui.debug.job", params);
        assert_eq!(reply["ok"], json!(false), "{reply}");
    }
    assert!(d.app().session.jobs.iter().any(|job| job.id == live), "the live job is still tracked");
    assert_eq!(status(&mut d, a), (QueueStatus::Encoding, Some(live)), "its queue item still encodes");

    // a stand-in moved from item B to item A's place leaves B
    let stand_in = 9_002;
    d.app().session.jobs.retain(|job| job.id != live);
    if let Some(item) = d.app().session.export_queue.items.iter_mut().find(|item| item.id == a) {
        (item.status, item.job) = (QueueStatus::Ready, None);
    }
    d.ok("ui.debug.job", json!({"id": stand_in, "queueItem": b}));
    d.ok("ui.debug.job", json!({"id": stand_in, "queueItem": a}));
    assert_eq!(status(&mut d, b), (QueueStatus::Ready, None), "the first item is no longer encoding");
    assert_eq!(status(&mut d, a), (QueueStatus::Encoding, Some(stand_in)));
    d.ok("ui.debug.job", json!({"id": stand_in, "clear": true}));
    assert_eq!(status(&mut d, a), (QueueStatus::Ready, None));
}

/// A text-to-speech hold never takes the place of a real synthesis: its continuation (which creates the narration)
/// stays attached, and clearing the hold leaves it.
#[test]
fn a_tts_hold_leaves_a_real_synthesis_attached() {
    use filmcraft_ui_egui::panels::tts::Pending;
    let mut d = Driver::demo();
    d.app().session.jobs.push(filmcraft_engine::Job::new(4_242, "Synthesizing speech".into(), filmcraft_engine::JobKind::Other));
    let real = Pending { cmd: "tts.create".into(), params: json!({}), play: false, job: 4_242 };
    d.app().ui.tts.pending = Some(real);
    let reply = d.call("ui.set", json!({"ttsHold": {"synthesizing": true}}));
    assert_eq!(reply["ok"], json!(false), "{reply}");
    d.ok("ui.set", json!({"ttsHold": null}));
    assert_eq!(d.app().ui.tts.pending.as_ref().map(|p| (p.cmd.clone(), p.job)), Some(("tts.create".into(), 4_242)));
}

/// A request queued behind a layout change in the same pass reads the layout drawn after the change: a client that
/// pipelines `ui.panel.show` and `ui.elements` finds the shown panel's widgets.
#[test]
fn a_request_behind_a_layout_change_reads_the_new_layout() {
    use filmcraft_ui_egui::control::ControlRequest;
    let mut d = Driver::demo();
    assert!(d.ids("timecode.row.").is_empty(), "the demo layout shows no Timecode panel");
    let (show, show_reply) = ControlRequest::new("ui.panel.show", json!({"panel": "Timecode"}));
    let (elements, elements_reply) = ControlRequest::new("ui.elements", json!({"prefix": "timecode.row."}));
    let (_, tx) = d.parts();
    tx.send(show).unwrap();
    tx.send(elements).unwrap();
    let mut replies = (None, None);
    for _ in 0..600 {
        d.frames(1);
        replies.0 = replies.0.take().or_else(|| show_reply.try_recv().ok());
        replies.1 = replies.1.take().or_else(|| elements_reply.try_recv().ok());
        if replies.0.is_some() && replies.1.is_some() {
            break;
        }
    }
    assert_eq!(replies.0.expect("ui.panel.show answered")["ok"], json!(true));
    let elements = replies.1.expect("ui.elements answered");
    assert!(!elements["result"].as_array().expect("element rows").is_empty(), "the pipelined read sees the shown panel: {elements}");
}

/// `ui.elements` reports each element's widget id, and `ui.focus` takes it: a dock tab found by its key gets focus.
#[test]
fn a_dock_tab_widget_id_from_ui_elements_takes_focus() {
    let mut d = Driver::demo();
    let tab = d.find_element("panel.tab.Program").expect("the Program panel's tab");
    let widget = tab["widgetId"].as_str().expect("a widget id").to_owned();
    d.ok("ui.focus", json!({"id": widget}));
    d.frames(3);
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"].clone();
    assert_eq!(focus["widgetId"], json!(widget), "{focus}");
    assert_eq!(focus["elementIds"], json!(["panel.tab.Program"]));
}

/// Two connected displays, as the chooser lists them, whatever machine the test runs on.
fn two_displays() -> Vec<filmcraft_ui_egui::state::MonitorChoice> {
    let display = |index: usize, name: &str, x: i32, primary: bool| filmcraft_ui_egui::state::MonitorChoice {
        index,
        name: name.to_string(),
        width: 1920,
        height: 1080,
        x,
        y: 0,
        primary,
    };
    vec![display(0, "Left", 0, true), display(1, "Right", 1920, false)]
}

fn list_displays(displays: Option<Result<Vec<filmcraft_ui_egui::state::MonitorChoice>, String>>) {
    filmcraft_ui_egui::panels::keyboard::set_displays_for_test(displays);
}

fn chooser_is_open(d: &mut Driver) -> bool {
    d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|open| open.iter().any(|dialog| dialog["key"] == "monitorFullScreen"))
}

fn open_chooser(d: &mut Driver) {
    d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen"}));
    d.frames(3);
    assert!(chooser_is_open(d));
}

/// The chooser's choice, if it is one of the displays it shows.
fn picked_display(d: &mut Driver) -> Option<String> {
    let open = d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().clone();
    let dialog = open.iter().find(|dialog| dialog["key"] == "monitorFullScreen").expect("the chooser is open");
    let id = format!("monitorFullScreen.display.{}", dialog["fields"]["display"].as_str().expect("a choice"));
    d.has(&id).then_some(id)
}

fn says(d: &mut Driver, text: &str) -> bool {
    let tree = d.ok("ui.accessTree", json!({}));
    let holds = |node: &serde_json::Value| ["name", "value", "description"].iter().any(|key| node[key].as_str().is_some_and(|shown| shown.contains(text)));
    tree["nodes"].as_array().unwrap().iter().any(holds)
}

#[test]
fn view_full_screen_on_monitor_opens_the_display_chooser() {
    // The View menu item asks which connected display to use; it must never be a silent no-op.
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    let r = d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen"}));
    assert_eq!(r["dialog"], "monitorFullScreen");
    assert_eq!(r["displays"].as_array().map(Vec::len), Some(2), "the chooser offers the displays that were connected");
    d.frames(3);
    assert!(chooser_is_open(&mut d));
    assert_eq!(d.ids("monitorFullScreen.display.").len(), 2, "every display has a choice");
    assert_eq!(picked_display(&mut d).as_deref(), Some("monitorFullScreen.display.0"), "the primary display is picked");
    save_snapshot(&mut d, 2, "panels-full-screen-display.png");
    d.click("monitorFullScreen.cancel");
    d.frames(3);
    assert!(!chooser_is_open(&mut d), "Cancel closes the chooser");
    assert!(d.app().ui.dock.floating.is_empty(), "Cancel leaves the monitor docked");
    list_displays(None);
}

#[test]
fn the_display_chooser_answers_to_the_keyboard_alone() {
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    open_chooser(&mut d);
    // It is modal: the editor behind it takes no shortcuts.
    d.ok("ui.key", json!({"key": "L"}));
    d.frames(3);
    assert!(!d.app().playback.playing, "the sequence behind doesn't play");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!chooser_is_open(&mut d), "Esc closes the chooser");
    assert!(d.app().ui.dock.floating.is_empty(), "Esc leaves the monitor docked");
    d.ok("ui.key", json!({"key": "L"}));
    d.frames(3);
    assert!(d.app().playback.playing, "L plays once the chooser is closed");
    d.ok("ui.key", json!({"key": "K"}));
    open_chooser(&mut d);
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(!chooser_is_open(&mut d), "Enter goes full screen");
    assert!(!d.app().ui.dock.floating.is_empty());
    list_displays(None);
}

#[test]
fn full_screen_on_monitor_without_a_display_list_uses_the_windows_own_monitor() {
    // The web build cannot list displays: the window's own monitor is used and the monitor floats.
    list_displays(Some(Ok(Vec::new())));
    let mut d = Driver::demo();
    let r = d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen"}));
    assert_eq!(r["fullScreen"], true);
    d.frames(3);
    assert!(!chooser_is_open(&mut d), "no chooser without displays to choose from");
    assert!(!d.app().ui.dock.floating.is_empty(), "the monitor floats for full screen");
    assert!(d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"})).is_object());
    assert!(d.app().ui.dock.floating.is_empty(), "Restore Program Monitor docks it again");
    list_displays(None);
}

#[test]
fn full_screen_on_monitor_reports_a_display_list_that_cannot_be_read() {
    list_displays(Some(Err("permission denied".into())));
    let mut d = Driver::demo();
    for params in [json!({}), json!({"display": 0})] {
        let v = d.call("ui.menu.invoke", json!({"id": "view.monitorFullScreen", "params": params}));
        let text = v.to_string();
        assert!(text.contains("could not list the connected displays") && text.contains("permission denied"), "{text}");
        assert!(d.app().ui.dock.floating.is_empty(), "nothing floats");
        d.frames(3);
        assert!(!chooser_is_open(&mut d));
    }
    list_displays(None);
}

#[test]
fn full_screen_on_monitor_refuses_a_display_that_is_not_connected() {
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    let v = d.call("ui.menu.invoke", json!({"id": "view.monitorFullScreen", "params": {"display": 5}}));
    assert!(v.to_string().contains("display 5 is not connected"), "{v}");
    assert!(d.app().ui.dock.floating.is_empty(), "nothing floats");
    // a connected one works
    let r = d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen", "params": {"display": 1}}));
    assert_eq!(r["display"], 1);
    assert!(!d.app().ui.dock.floating.is_empty());
    list_displays(None);
}

#[test]
fn the_chooser_follows_a_display_that_moved_and_asks_again_when_it_is_gone() {
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    open_chooser(&mut d);
    d.click("monitorFullScreen.display.1");
    d.frames(2);
    assert_eq!(picked_display(&mut d).as_deref(), Some("monitorFullScreen.display.1"));
    assert!(d.app().ui.dock.floating.is_empty(), "picking a display waits for Full Screen");
    // the displays are listed in another order by the time "Right" is chosen: its index follows it
    let mut swapped = two_displays();
    swapped.reverse();
    swapped[0].index = 0;
    swapped[1].index = 1;
    list_displays(Some(Ok(swapped)));
    d.click("monitorFullScreen.ok");
    d.frames(3);
    assert!(!chooser_is_open(&mut d), "the pick went through");
    assert!(!d.app().ui.dock.floating.is_empty());
    d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
    // now "Right" is unplugged while the chooser is open: nothing floats, the chooser stays with what is connected
    list_displays(Some(Ok(two_displays())));
    open_chooser(&mut d);
    d.click("monitorFullScreen.display.1");
    list_displays(Some(Ok(vec![two_displays().remove(0)])));
    d.click("monitorFullScreen.ok");
    d.frames(3);
    assert!(chooser_is_open(&mut d), "the chooser stays open");
    assert!(says(&mut d, "The connected displays changed. Choose again."), "and says why");
    assert_eq!(d.ids("monitorFullScreen.display.").len(), 1, "with the displays as they are now");
    assert_eq!(picked_display(&mut d), None, "and none is picked");
    save_snapshot(&mut d, 2, "panels-full-screen-display-changed.png");
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert!(chooser_is_open(&mut d) && d.app().ui.dock.floating.is_empty(), "nothing floated for a display that is gone");
    let left = d.ids("monitorFullScreen.display.").remove(0);
    d.click(&left);
    d.frames(2);
    assert!(!says(&mut d, "The connected displays changed"), "a new pick clears the message");
    d.click("monitorFullScreen.ok");
    d.frames(3);
    assert!(!chooser_is_open(&mut d));
    assert!(!d.app().ui.dock.floating.is_empty(), "the display that is left goes full screen");
    list_displays(None);
}

#[test]
fn the_chooser_says_why_full_screen_failed() {
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    open_chooser(&mut d);
    list_displays(Some(Err("permission denied".into())));
    d.click("monitorFullScreen.ok");
    d.frames(3);
    assert!(chooser_is_open(&mut d));
    assert!(says(&mut d, "permission denied"));
    assert!(d.app().ui.dock.floating.is_empty(), "nothing floats");
    list_displays(None);
}

#[test]
fn a_monitor_floating_with_other_panels_goes_full_screen_alone() {
    use craft_behavior::dock::{Action, DockPlacement};
    use filmcraft_ui_egui::dock::PanelKind;
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    // the Program monitor and the Source monitor share one floating window
    let rect = egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(500.0, 400.0));
    d.app().apply_dock(Action::float(PanelKind::Source, rect)).unwrap();
    d.app().apply_dock(Action::move_beside(PanelKind::Program, PanelKind::Source, DockPlacement::tab(None))).unwrap();
    let shared = |d: &mut Driver| d.app().ui.dock.floating.iter().any(|w| w.contains(&PanelKind::Program) && w.panels().count() > 1);
    assert!(shared(&mut d), "the setup put two panels in one window");
    d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen", "params": {"display": 0}}));
    assert!(!shared(&mut d), "the monitor left the shared window");
    let own = d.app().ui.dock.floating.iter().find(|w| w.contains(&PanelKind::Program)).map(|w| w.panels().count());
    assert_eq!(own, Some(1), "and has a window of its own");
    assert!(d.app().ui.dock.floating.iter().any(|w| w.contains(&PanelKind::Source)), "the Source monitor keeps its window");
    list_displays(None);
}

#[test]
fn full_screen_on_monitor_reopens_a_closed_monitor() {
    // Full Screen on Monitor must work even when the Program panel was closed: it comes back,
    // floats and can be restored, instead of failing with "could not be floated".
    list_displays(Some(Ok(two_displays())));
    let mut d = Driver::demo();
    let startup = d.app().ui.dock.clone();
    d.ok("ui.panel.close", json!({"panel": "Program"}));
    assert!(!d.app().ui.dock.contains(&filmcraft_ui_egui::dock::PanelKind::Program));
    let r = d.ok("ui.menu.invoke", json!({"id": "view.monitorFullScreen", "params": {"display": 1}}));
    assert_eq!(r["fullScreen"], true);
    assert_eq!(d.app().ui.dock.floating.len(), 1, "the reopened Program monitor floats");
    d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
    assert!(d.app().ui.dock.floating.is_empty(), "Restore docks the reopened monitor again");
    assert_eq!(d.app().ui.dock, startup, "Restore puts the reopened monitor back top-right");
    list_displays(None);
}

#[test]
fn restore_program_monitor_returns_the_preview_top_right_like_startup() {
    // Restore Program Monitor means the startup position (top right, beside the Source monitor),
    // not whichever spot Full Screen on Monitor happened to float the preview from.
    let mut d = Driver::demo();
    let startup = d.app().ui.dock.clone();
    // Closed: the View menu item brings it back at the startup position.
    d.ok("ui.panel.close", json!({"panel": "Program"}));
    let r = d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
    assert_eq!(r["restored"], "Program");
    assert_eq!(d.app().ui.dock, startup, "a closed preview comes back top-right");
    // Docked elsewhere: it moves back instead of staying at the bottom left.
    d.ok(
        "ui.menu.invoke",
        json!({"id": "window.dockAction", "params": {"action": {"Move": {"panel": "Program", "anchor": "Project", "placement": {"Split": "Bottom"}}}}}),
    );
    assert_ne!(d.app().ui.dock, startup, "the preview moves away from the startup position");
    d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
    assert_eq!(d.app().ui.dock, startup, "a docked preview moves back top-right");
}

#[test]
fn restore_program_monitor_rebuilds_each_workspace_startup_slot() {
    // The preview does not always start merely right of the Source: in All Panels it shares a
    // nested split with the Lumetri Color column, and the Color/Captions workspaces use their
    // own split size. Restore must reproduce the workspace's startup frame, not a generic one.
    use filmcraft_ui_egui::dock::{WORKSPACES, slug};
    for name in WORKSPACES {
        let mut d = Driver::demo();
        d.ok("ui.menu.invoke", json!({"id": format!("window.workspace.{}", slug(name))}));
        d.frames(2);
        let startup = d.app().ui.dock.clone();
        d.ok("ui.panel.close", json!({"panel": "Program"}));
        d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
        assert_eq!(d.app().ui.dock, startup, "{name}: a closed preview comes back where it starts");
        d.ok(
            "ui.menu.invoke",
            json!({"id": "window.dockAction", "params": {"action": {"Move": {"panel": "Program", "anchor": "Project", "placement": {"Split": "Bottom"}}}}}),
        );
        d.ok("ui.menu.invoke", json!({"id": "view.restoreProgramMonitor"}));
        assert_eq!(d.app().ui.dock, startup, "{name}: a moved preview returns to its startup frame");
        d.frames(3);
        assert_eq!(d.app().ui.dock, startup, "{name}: the restored layout stays after the next frames");
        let focused = d.app().ui.focused;
        assert!(filmcraft_ui_egui::dock::LayoutExt::visible_panels(&d.app().ui.dock).contains(&focused), "{name}: the focused {focused:?} is on show");
    }
}

#[test]
fn info_track_values_follow_the_shared_column_when_selection_shrinks() {
    // Replayed rows live inside a translated paint chunk, outside painted_texts' flat list.
    fn find(shape: &egui::Shape, transform: egui::emath::TSTransform, panel: egui::Rect, value: &str) -> Option<f32> {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, transform, panel, value)),
            egui::Shape::PaintChunk(shapes) => shapes.iter().find_map(|s| find(&s.shape, transform * s.transform_after_tessellation, panel, value)),
            egui::Shape::Text(t) if t.galley.text() == value && panel.contains(transform * t.pos) => Some((transform * t.pos).x),
            _ => None,
        }
    }

    let (mut d, _) = dolby_vision_clip();
    d.exec("playhead.set", json!({"frame": 0}));
    let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("clip.rename", json!({"clip": clip.0, "name":"V1 probe"}));
    d.frames(5);
    let positions = |d: &mut Driver| {
        let playhead = d.info_row("Playhead").unwrap();
        assert_eq!(d.info_row("Video 1").as_deref(), Some("V1 probe"));
        let panel = d.harness.get(By::new().predicate(|n| n.author_id() == Some("panel.Info"))).rect();
        let x = |value| d.harness.output().shapes.iter().find_map(|s| find(&s.shape, s.transform_after_tessellation, panel, value)).unwrap();
        (x(&playhead), x("V1 probe"))
    };
    let movie = d.harness.state().session.state.project_selection[0];
    let wide = positions(&mut d);
    d.exec("project.select", json!({"items":[]}));
    d.frames(10);
    let narrow = positions(&mut d);
    d.exec("project.select", json!({"items":[movie.0]}));
    d.frames(10);
    let restored = positions(&mut d);
    d.exec("project.select", json!({"items":[]}));
    d.frames(10);
    let cleared = positions(&mut d);
    assert!(narrow.0 < wide.0, "the Dolby Vision label widened the column");
    for (live, track) in [wide, narrow, restored, cleared] {
        assert!((live - track).abs() < 1.0, "playhead {live}, track {track}");
    }
}
