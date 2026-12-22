//! Headless UI tests of Maximize or Restore Active Frame Width: the frame in focus takes the whole width of the window
//! and keeps its height, so the panels above and below it stay and the ones beside it step aside until it is restored.
//! The real `FilmcraftApp` under `egui_kittest` with the demo project.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_shot, with_shots};
use craft::behavior::dock::{Action, DockEdge, DockPlacement, Layout, Node, SplitSize, Target};
use craft::behavior::flow::Axis;
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::{Value, json};

const COMMAND: &str = "window.maximizeFrameWidth";

driver!(Driver);

impl Driver {
    /// The demo project with the Timeline in focus.
    fn demo() -> Self {
        let mut d = Self::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
        d.ok("ui.panel.show", json!({"panel": "Timeline"}));
        d.frames(3);
        d
    }

    /// The tab of the panel titled `title`, when it shows: left, top, right, bottom.
    fn tab(&mut self, title: &str) -> Option<[f32; 4]> {
        let id = format!("panel.tab.{title}");
        let els = self.ok("ui.elements", json!({"prefix": id}));
        let el = els.as_array().unwrap_or_else(|| panic!("{title}: {els}")).iter().find(|e| e["id"] == id.as_str())?.clone();
        let r = el["rect"].as_array()?;
        let n = |i: usize| r[i].as_f64().map(|v| v as f32);
        Some([n(0)?, n(1)?, n(0)? + n(2)?, n(1)? + n(3)?])
    }

    /// The Timeline's tab, at the left end of its frame: where it is tells where the frame begins.
    fn timeline(&mut self) -> [f32; 4] {
        self.tab("Timeline").expect("the Timeline's tab shows")
    }

    fn toggle(&mut self, command: &str) -> Value {
        let r = self.ok("ui.menu.invoke", json!({"id": command}));
        self.frames(3);
        r
    }
}

/// The Timeline takes the whole width and keeps its height: the monitors above it stay, the panels beside it step
/// aside, and the same command brings them back where they were.
#[test]
fn the_frame_in_focus_takes_the_whole_width_and_keeps_its_height() {
    let mut d = Driver::demo();
    let before = d.timeline();
    let (project, program) = (d.tab("Project"), d.tab("Program"));
    assert!(project.is_some() && program.is_some(), "the demo shows Project beside the Timeline and Program above it: {project:?} {program:?}");
    assert!(before[0] > 200.0, "the Timeline begins right of the Project panel: {before:?}");

    d.toggle(COMMAND);
    save_shot(&mut d, 10, "frame-width-on.png");
    let wide = d.timeline();
    assert!(wide[0] < 40.0, "the Timeline begins at the window's left edge: {wide:?}");
    assert!((wide[1] - before[1]).abs() < 1.0, "the Timeline keeps its top edge: {before:?} then {wide:?}");
    assert_eq!(d.tab("Project"), None, "the panel beside the Timeline steps aside");
    assert_eq!(d.tab("Program"), program, "the monitor above the Timeline stays where it was");

    d.toggle(COMMAND);
    assert_eq!(d.timeline(), before, "the same command restores the layout");
    assert_eq!(d.tab("Project"), project, "the Project panel is back where it was");
}

/// Maximize Frame and the width command are one state: each takes over from the other, and each restores its own.
#[test]
fn maximize_frame_takes_over_from_the_width_and_back() {
    let mut d = Driver::demo();
    let before = d.timeline();
    d.toggle(COMMAND);
    d.toggle("window.maximizeFrame");
    assert_eq!(d.tab("Program"), None, "Maximize Frame shows the Timeline alone");
    d.toggle(COMMAND);
    assert!(d.tab("Program").is_some() && d.tab("Project").is_none(), "the width command takes over from Maximize Frame");
    d.toggle(COMMAND);
    assert_eq!(d.timeline(), before, "and restores the layout");
}

/// The command is in the Window menu with a default key, and the key runs it.
#[test]
fn the_width_command_has_a_menu_row_and_a_key() {
    let mut d = Driver::demo();
    let menus = d.ok("ui.menu.list", json!({}));
    let row = menus.as_array().unwrap().iter().find(|m| m["id"] == COMMAND).unwrap_or_else(|| panic!("no menu row for {COMMAND}")).clone();
    assert_eq!(row["label"], "Maximize or Restore Active Frame Width", "{row}");
    let key = row["shortcut"].as_str().unwrap_or_else(|| panic!("the row has a default key: {row}")).to_owned();
    let before = d.timeline();
    d.ok("ui.key", json!({"key": key}));
    d.frames(3);
    assert!(d.timeline()[0] < 40.0, "{key} widens the Timeline");
    d.ok("ui.key", json!({"key": key}));
    d.frames(3);
    assert_eq!(d.timeline(), before, "{key} again restores it");
}

/// The width key pressed three times with a Timeline clip in focus: widen, restore, widen the Timeline again. The third
/// press used to widen the panel on the Timeline's left: restoring moved the focus there. The keys go in as a keyboard
/// sends them (Backtick with Alt and Shift, each modifier change its own event).
#[test]
fn the_width_key_three_times_widens_the_timeline_again() {
    let mut d = Driver::demo();
    let first = d.app().session.active_sequence().expect("sequence").video_tracks[0].items[0].id.0;
    d.ok("ui.click", json!({"id": format!("timeline.clip.{first}")}));
    d.frames(3);
    let before = d.timeline();
    let press = |d: &mut Driver| {
        let held = egui::Modifiers { alt: true, shift: true, ..egui::Modifiers::NONE };
        let events = &mut d.harness.input_mut().events;
        events.push(egui::Event::ModifiersChanged(held));
        events.push(egui::Event::Key { key: egui::Key::Backtick, physical_key: Some(egui::Key::Backtick), pressed: true, repeat: false, modifiers: held });
        events.push(egui::Event::Key { key: egui::Key::Backtick, physical_key: Some(egui::Key::Backtick), pressed: false, repeat: false, modifiers: held });
        events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        d.frames(3);
    };
    let state = |d: &mut Driver| {
        let s = d.ok("ui.docking", json!({}));
        (s["focused"].clone(), s["maximized"].clone(), s["maximizedWidth"].clone())
    };
    press(&mut d);
    assert!(d.timeline()[0] < 40.0, "the first press widens the Timeline: {:?}", state(&mut d));
    press(&mut d);
    assert_eq!(d.timeline(), before, "the second press restores it");
    press(&mut d);
    let now = state(&mut d);
    assert!(d.timeline()[0] < 40.0, "the third press widens the Timeline again: {now:?}");
    assert!(d.tab("Project").is_none(), "and not the panel beside it: {now:?}");
}

/// The key is the user's to change: Edit ▸ Keyboard Shortcuts finds the command by its name, records a new key on
/// it, and from then on the new key widens the frame and the old one does not.
#[test]
fn the_width_key_is_changed_in_keyboard_shortcuts() {
    let mut d = Driver::demo();
    let before = d.timeline();
    d.ok("ui.menu.invoke", json!({"id": "app.keyboardShortcuts"}));
    d.frames(4);
    d.ok("ui.click", json!({"id": "shortcuts.search"}));
    d.ok("ui.type", json!({"text": "Frame Width"}));
    d.frames(2);
    let rows = d.ok("ui.elements", json!({"prefix": "shortcuts.row."}));
    let row = format!("shortcuts.row.{COMMAND}");
    assert!(rows.as_array().unwrap().iter().any(|e| e["id"] == row.as_str()), "the search finds the command: {rows}");
    save_shot(&mut d, 6, "frame-width-shortcut-found.png");
    d.ok("ui.click", json!({"id": format!("shortcuts.cell.{COMMAND}")}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Alt+Shift+F9"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.shortcuts.primary(COMMAND).as_deref(), Some("Alt+Shift+F9"), "the recorded key is the command's");
    save_shot(&mut d, 6, "frame-width-shortcut-assigned.png");
    d.ok("ui.click", json!({"id": "shortcuts.ok"}));
    d.frames(3);
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.frames(3);

    d.ok("ui.key", json!({"key": "Alt+Shift+`"}));
    d.frames(3);
    assert_eq!(d.timeline(), before, "the old key no longer widens the frame");
    assert!(d.tab("Project").is_some(), "and the layout is as it was");
    d.ok("ui.key", json!({"key": "Alt+Shift+F9"}));
    d.frames(3);
    assert!(d.timeline()[0] < 40.0 && d.tab("Program").is_some(), "the new key widens the frame");
}

/// A workspace change or a float of the widened frame ends the width maximize without the command: what automation
/// reads then says no frame is maximized, across the width or whole.
#[test]
fn a_width_maximize_ended_another_way_leaves_no_width_mode() {
    let ends = [("window.workspace.color", json!({})), ("window.panel.float", json!({"panel": "Timeline"}))];
    for (end, params) in ends {
        let mut d = Driver::demo();
        d.toggle(COMMAND);
        assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], true, "{end}: the Timeline is widened first");
        d.ok("ui.menu.invoke", json!({"id": end, "params": params}));
        d.frames(3);
        let state = d.ok("ui.docking", json!({}));
        assert_eq!(state["maximized"], Value::Null, "{end}: {state}");
        assert_eq!(state["maximizedWidth"], false, "{end} ends the width mode too: {state}");
    }
}

/// A saved layout can hold a dock: columns side by side, each with its own fixed width. A frame of one of them takes
/// the whole width too: the other columns step aside, its own column grows, and the group below it in that column stays.
#[test]
fn a_frame_in_a_dock_column_takes_the_whole_width() {
    let mut d = Driver::demo();
    let tabs = |panel| Node::tabs(vec![panel], 0);
    let columns = Node::split(Axis::X, SplitSize::Ratio(0.5), tabs(PanelKind::Project), tabs(PanelKind::Timeline));
    let mut layout = Layout::new(Some(Node::split(Axis::X, SplitSize::Ratio(0.5), tabs(PanelKind::Program), columns)), Vec::new());
    for action in [
        Action::move_group(PanelKind::Project, Target::new_dock(DockEdge::End)),
        Action::move_group(PanelKind::Timeline, Target::at(PanelKind::Project, DockPlacement::column(true))),
        Action::open_at(PanelKind::Info, PanelKind::Timeline, DockPlacement::group(true, None)),
    ] {
        layout.apply(action).unwrap();
    }
    d.app().ui.dock = layout.clone();
    d.frames(3);
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.frames(3);
    let before = d.timeline();
    let (project, info) = (d.tab("Project").expect("Project is in the column at the window's edge"), d.tab("Info"));
    assert!(before[0] < project[0] && info.is_some(), "the Timeline's column is beside Project's, with Info below: {before:?} {project:?} {info:?}");
    // the right end of the Timeline's first track: how far its frame reaches
    let reach = |d: &mut Driver| {
        let track = d.ok("ui.elements", json!({"prefix": "timeline.track.V1"}))[0]["rect"].clone();
        track[0].as_f64().zip(track[2].as_f64()).map(|(left, width)| left + width).expect("the Timeline shows its tracks") as f32
    };
    assert!(reach(&mut d) < project[0], "the Timeline ends before Project's column");

    d.toggle(COMMAND);
    save_shot(&mut d, 6, "frame-width-dock-column.png");
    assert!(d.tab("Project").is_none() && d.tab("Program").is_none(), "the panels beside the Timeline step aside");
    assert!(d.tab("Info").is_some(), "the group below it stays");
    let wide = d.timeline();
    assert!(wide[0] < 40.0 && reach(&mut d) > project[0], "the Timeline takes the window's width: {wide:?} to {}", reach(&mut d));

    d.toggle(COMMAND);
    assert_eq!((d.timeline(), d.tab("Project")), (before, Some(project)), "the same command restores the layout");
    assert_eq!(d.app().ui.dock, layout, "and the column keeps its own width");
}
