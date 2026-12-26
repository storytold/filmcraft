//! Headless UI tests of Maximize or Restore Active Frame Width: the frame in focus takes the whole width of the window
//! and keeps its height, so the panels above and below it stay and the ones beside it step aside until it is restored.
//! The real `FilmcraftApp` under `egui_kittest` with the demo project.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag_by, save_shot, with_shots};
use craft::behavior::dock::{Action, DockEdge, DockPlacement, Layout, Node, SplitSize, Target};
use craft::behavior::flow::Axis;
use egui_kittest::kittest::{By, Queryable as _};
use filmcraft_ui_egui::dock::{LayoutExt as _, PanelKind};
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

    /// What automation reads: the focused panel, the maximized one, and whether that is across the width only.
    fn state(&mut self) -> Value {
        let s = self.ok("ui.docking", json!({}));
        json!([s["focused"], s["maximized"], s["maximizedWidth"]])
    }

    /// The first clip of V1.
    fn first_clip(&mut self) -> u64 {
        self.app().session.active_sequence().expect("sequence").video_tracks[0].items[0].id.0
    }

    /// Backtick with `held`, as a keyboard sends it: each modifier change its own event.
    fn press_backtick(&mut self, held: egui::Modifiers) {
        let events = &mut self.harness.input_mut().events;
        let key = |pressed| egui::Event::Key { key: egui::Key::Backtick, physical_key: Some(egui::Key::Backtick), pressed, repeat: false, modifiers: held };
        events.push(egui::Event::ModifiersChanged(held));
        events.push(key(true));
        events.push(key(false));
        events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(3);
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
    assert_eq!(d.state(), json!(["Timeline", "Timeline", true]), "automation reads the width maximize");

    d.toggle(COMMAND);
    assert_eq!(d.timeline(), before, "the same command restores the layout");
    assert_eq!(d.tab("Project"), project, "the Project panel is back where it was");
    assert_eq!(d.state(), json!(["Timeline", null, false]), "and leaves neither a maximized frame nor the width mode");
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
/// press used to widen the panel on the Timeline's left: restoring moved the focus there.
#[test]
fn the_width_key_three_times_widens_the_timeline_again() {
    let mut d = Driver::demo();
    let first = d.first_clip();
    d.click(&format!("timeline.clip.{first}"));
    d.frames(3);
    let before = d.timeline();
    let held = egui::Modifiers { alt: true, shift: true, ..egui::Modifiers::NONE };
    d.press_backtick(held);
    assert!(d.timeline()[0] < 40.0, "the first press widens the Timeline: {}", d.state());
    d.press_backtick(held);
    assert_eq!(d.timeline(), before, "the second press restores it");
    d.press_backtick(held);
    let now = d.state();
    assert!(d.timeline()[0] < 40.0, "the third press widens the Timeline again: {now}");
    assert!(d.tab("Project").is_none(), "and not the panel beside it: {now}");
}

/// The keys of the whole maximize, pressed three times with a Timeline clip in focus, act on the Timeline each time.
#[test]
fn the_maximize_keys_three_times_maximize_the_timeline_again() {
    for held in [egui::Modifiers::SHIFT, egui::Modifiers::NONE] {
        let mut d = Driver::demo();
        let first = d.first_clip();
        d.click(&format!("timeline.clip.{first}"));
        d.frames(3);
        for maximized in [json!("Timeline"), Value::Null, json!("Timeline")] {
            d.press_backtick(held);
            assert_eq!(d.state(), json!(["Timeline", maximized, false]), "{held:?}");
        }
    }
}

/// Restoring with the keys of the whole maximize leaves the focus on its panel also with a control of the Program monitor
/// in focus: the next press maximizes that panel again, not the one drawn where the control was.
#[test]
fn the_maximize_keys_keep_the_focus_with_a_program_control_in_focus() {
    for held in [egui::Modifiers::SHIFT, egui::Modifiers::NONE] {
        let mut d = Driver::demo();
        d.harness.get(By::new().predicate(|n| n.author_id() == Some("program.transport.playback.toggle"))).focus();
        d.frames(3);
        for maximized in [json!("Program"), Value::Null, json!("Program")] {
            d.press_backtick(held);
            assert_eq!(d.state(), json!(["Program", maximized, false]), "{held:?}");
        }
    }
}

/// Key focus that moves in the frame after a maximize, before the layout has settled, still moves the focused panel once
/// it has: the next key acts on the panel that has the keys.
#[test]
fn key_focus_moved_right_after_a_maximize_takes_the_panel_with_it() {
    let mut d = Driver::demo();
    let first = d.first_clip();
    d.click(&format!("timeline.clip.{first}"));
    d.frames(3);
    let ctx = d.harness.ctx.clone();
    filmcraft_ui_egui::menus::invoke(d.app(), &ctx, COMMAND, json!({})).unwrap();
    d.harness.get(By::new().predicate(|n| n.author_id() == Some("program.transport.playback.toggle"))).focus();
    d.frames(4);
    assert_eq!(d.state(), json!(["Program", "Timeline", true]), "the Program monitor has the keys over a widened Timeline");
}

/// The panel menu's Maximize Frame and Restore Frame leave the focus on the Timeline too.
#[test]
fn the_panel_menu_maximizes_and_restores_with_the_timeline_in_focus() {
    let mut d = Driver::demo();
    let first = d.first_clip();
    d.click(&format!("timeline.clip.{first}"));
    d.frames(3);
    for maximized in [json!("Timeline"), Value::Null, json!("Timeline")] {
        d.click("panel.menu.Timeline");
        d.click("panel.menu.Timeline.maximize");
        d.frames(3);
        assert_eq!(d.state(), json!(["Timeline", maximized, false]));
    }
}

/// `panel` names the frame to widen; one that names no panel is an error that changes nothing, not the frame in focus.
#[test]
fn the_width_command_takes_a_panel_and_refuses_an_unknown_one() {
    let mut d = Driver::demo();
    let before = d.ok("ui.docking", json!({}));
    for panel in [json!("Timelin"), json!(5)] {
        let reply = d.call("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": panel}}));
        assert_eq!(reply["ok"], false, "{panel}: {reply}");
        d.frames(3);
        assert_eq!(d.ok("ui.docking", json!({})), before, "{panel} changes nothing");
    }
    d.ok("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": "Program"}}));
    d.frames(3);
    assert_eq!(d.state(), json!(["Program", "Program", true]), "the named frame, not the Timeline in focus");
}

/// Opening a clip in Source ends a width maximize only when it hides Source: the monitors above a widened Timeline
/// stay on screen, the ones beside a widened Program monitor do not.
#[test]
fn opening_a_clip_in_source_ends_only_a_width_maximize_that_hides_it() {
    for (panel, after) in [("Timeline", json!(["Source", "Timeline", true])), ("Program", json!(["Source", null, false]))] {
        let mut d = Driver::demo();
        let clip = d.first_clip();
        d.ok("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": panel}}));
        d.frames(3);
        assert_eq!(d.state(), json!([panel, panel, true]));
        d.exec("source.open", json!({"clip": clip}));
        d.frames(3);
        assert_eq!(d.state(), after, "{panel} was widened");
        assert!(d.has("panel.Source"), "Source shows over a widened {panel}");
    }
}

/// A Source monitor closed while floating opens floating again: nothing lands beside the widened Timeline, so it stays
/// widened. A panel docked beside it does end the mode, or it would open hidden; one docked above it does not.
#[test]
fn only_a_panel_that_lands_beside_a_widened_frame_ends_the_mode() {
    let mut d = Driver::demo();
    let clip = d.first_clip();
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "Source"}}));
    d.ok("ui.panel.close", json!({"panel": "Source"}));
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.toggle(COMMAND);
    assert_eq!(d.state(), json!(["Timeline", "Timeline", true]));
    d.exec("source.open", json!({"clip": clip}));
    d.frames(3);
    assert!(d.app().ui.dock.floating.iter().any(|window| window.contains(&PanelKind::Source)), "Source floats again");
    assert_eq!(d.state(), json!(["Source", "Timeline", true]), "over the Timeline, still widened");

    for (anchor, widened) in [("Program", true), ("Project", false)] {
        d.ok("ui.menu.invoke", json!({"id": "window.dockPanel", "params": {"panel": "Source", "anchor": anchor}}));
        d.frames(3);
        assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], widened, "Source docked with {anchor}");
        assert!(d.has("panel.Source"), "Source shows, docked with {anchor}");
    }
}

/// A floating window stays while a frame is widened; only the docked panels beside the frame step aside.
#[test]
fn a_floating_window_stays_while_a_frame_is_widened() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Info"}));
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "Info"}}));
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.frames(3);
    let layout = d.app().ui.dock.clone();
    assert!(layout.floating.len() == 1 && d.has("panel.Info") && d.tab("Project").is_some());
    d.toggle(COMMAND);
    assert!(d.has("panel.Info"), "the floating Info stays");
    assert_eq!(d.tab("Project"), None, "the panel beside the Timeline steps aside");
    d.toggle(COMMAND);
    assert!(d.has("panel.Info") && d.tab("Project").is_some());
    assert_eq!(d.app().ui.dock, layout, "restored, the layout is as it was");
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

/// The demo project with a saved layout that holds a dock: columns side by side, each with its own fixed width. The
/// Timeline's column, with Info below it, is left of Project's, which is at the window's right edge.
fn in_a_dock_column() -> (Driver, Layout<PanelKind>) {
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
    (d, layout)
}

/// The right end of the Timeline's first track: how far its frame reaches.
fn reach(d: &mut Driver) -> f32 {
    let track = d.ok("ui.elements", json!({"prefix": "timeline.track.V1"}))[0]["rect"].clone();
    track[0].as_f64().zip(track[2].as_f64()).map(|(left, width)| left + width).expect("the Timeline shows its tracks") as f32
}

/// A frame of a dock's column takes the whole width too: the other columns step aside, its own column grows, and the
/// group below it in that column stays.
#[test]
fn a_frame_in_a_dock_column_takes_the_whole_width() {
    let (mut d, layout) = in_a_dock_column();
    let before = d.timeline();
    let (project, info) = (d.tab("Project").expect("Project is in the column at the window's edge"), d.tab("Info"));
    assert!(before[0] < project[0] && info.is_some(), "the Timeline's column is beside Project's, with Info below: {before:?} {project:?} {info:?}");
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

/// The edge of a widened column has nothing to give the width to: dragging it leaves the column as wide as the window, and
/// the width the column had comes back on restore.
#[test]
fn dragging_the_edge_of_a_widened_column_keeps_its_own_width() {
    let (mut d, layout) = in_a_dock_column();
    let before = d.timeline();
    d.toggle(COMMAND);
    let wide = d.timeline();
    let [left, top, width, height] = d.element("dock.columnEdge.Timeline").expect("the column's edge");
    pointer_drag_by(&mut d, egui::pos2(left + width / 2.0, top + height / 2.0), 200.0, 0.0, 5, 3);
    assert_eq!(d.timeline(), wide, "the column stays as wide as the window");
    assert_eq!(d.app().ui.dock, layout, "the layout keeps the column's own width");
    d.toggle(COMMAND);
    assert_eq!(d.timeline(), before, "which comes back on restore");
    // the same drag resizes the column once it is not widened
    let [left, top, width, height] = d.element("dock.columnEdge.Timeline").expect("the column's edge");
    pointer_drag_by(&mut d, egui::pos2(left + width / 2.0, top + height / 2.0), -100.0, 0.0, 5, 3);
    assert!(d.timeline()[0] < before[0] - 50.0, "{before:?} then {:?}", d.timeline());
}

/// A column collapsed to icons shows expanded while its frame is widened and is icons again after the restore.
/// Collapsing a widened column ends the width maximize, so it never reports one over a strip of icons.
#[test]
fn a_collapsed_column_expands_while_widened_and_collapsing_it_ends_the_mode() {
    let (mut d, _) = in_a_dock_column();
    let edge = d.tab("Project").expect("Project's column")[0];
    d.app().apply_dock(Action::set_iconic(PanelKind::Timeline, true)).unwrap();
    d.frames(3);
    let collapsed = d.app().ui.dock.clone();
    assert!(d.ok("ui.elements", json!({"prefix": "timeline.track.V1"})).as_array().unwrap().is_empty(), "the column is icons");

    d.app().ui.focused = PanelKind::Timeline;
    d.toggle(COMMAND);
    assert!(d.timeline()[0] < 40.0 && reach(&mut d) > edge, "the Timeline shows and takes the window's width");
    d.toggle(COMMAND);
    assert_eq!(d.app().ui.dock, collapsed, "restored, the column is icons again");
    assert!(d.tab("Project").is_some(), "beside the other columns");

    d.app().ui.focused = PanelKind::Timeline;
    d.toggle(COMMAND);
    d.harness.get_by_label("Collapse column to icons").click();
    d.frames(3);
    let state = d.ok("ui.docking", json!({}));
    assert_eq!((&state["maximized"], &state["maximizedWidth"]), (&Value::Null, &json!(false)), "collapsing the column ends the mode");
    assert!(d.tab("Project").is_some() && d.app().ui.dock == collapsed, "the other columns are back beside its icons");
}

/// Showing a panel that stepped aside ends the width maximize: it could not be seen otherwise.
#[test]
fn showing_a_panel_beside_a_widened_frame_restores_it() {
    let mut d = Driver::demo();
    d.toggle(COMMAND);
    assert_eq!(d.tab("Project"), None, "the Project panel steps aside");
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.frames(3);
    assert_eq!(d.state(), json!(["Project", null, false]));
    assert!(d.tab("Project").is_some());
}

/// A sequence opened from a widened frame beside the Timeline shows: the width maximize ends.
#[test]
fn opening_a_sequence_beside_a_widened_frame_shows_the_timeline() {
    let mut d = Driver::demo();
    let sequence = d.app().session.state.active_sequence.expect("sequence").0;
    d.ok("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": "Project"}}));
    d.frames(3);
    assert_eq!(d.tab("Timeline"), None, "the Timeline steps aside");
    d.exec("sequence.open", json!({"item": sequence}));
    d.frames(3);
    let state = d.ok("ui.docking", json!({}));
    assert_eq!((&state["maximized"], &state["maximizedWidth"]), (&Value::Null, &json!(false)), "{state}");
    assert!(d.tab("Timeline").is_some());
}

/// Asking for a panel that stepped aside, to activate it or to give it the keys, ends the width maximize: it would
/// stay out of sight otherwise. Asking for one that shows keeps the frame widened.
#[test]
fn activating_or_focusing_a_panel_beside_a_widened_frame_restores_it() {
    let requests = [
        ("ui.menu.invoke", |panel: &str| json!({"id": "window.panel.activate", "params": {"panel": panel}})),
        ("ui.set", |panel: &str| json!({"focused": panel})),
    ] as [(&str, fn(&str) -> Value); 2];
    for (method, params) in requests {
        for (panel, widened) in [("Program", true), ("Project", false)] {
            let mut d = Driver::demo();
            d.toggle(COMMAND);
            d.ok(method, params(panel));
            d.frames(3);
            assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], widened, "{method} {panel}");
            assert!(d.tab(panel).is_some(), "{method}: {panel} shows");
        }
    }
}

/// View > Restore Program Monitor ends a width maximize that hides the Program monitor.
#[test]
fn restoring_the_program_monitor_beside_a_widened_frame_shows_it() {
    let mut d = Driver::demo();
    d.ok("ui.panel.close", json!({"panel": "Program"}));
    d.ok("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": "Source"}}));
    d.frames(3);
    d.toggle("view.restoreProgramMonitor");
    assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], false);
    assert!(d.tab("Program").is_some());
}

/// Select Next and Previous Panel pass over the panels a widened frame hides.
#[test]
fn panel_cycling_skips_the_panels_beside_a_widened_frame() {
    let mut d = Driver::demo();
    d.toggle(COMMAND);
    let beside = d.app().ui.dock.panels_beside(PanelKind::Timeline);
    for command in ["window.nextPanel", "window.prevPanel"] {
        for _ in 0..8 {
            d.toggle(command);
            let focused = d.app().ui.focused;
            assert!(!beside.contains(&focused), "{command} focused a hidden panel: {}", d.state());
        }
    }
}

/// A frame widened out of a column collapsed to icons shows with the group below it, so panel cycling reaches both.
#[test]
fn panel_cycling_reaches_the_panels_of_a_widened_collapsed_column() {
    let (mut d, _) = in_a_dock_column();
    d.app().apply_dock(Action::set_iconic(PanelKind::Timeline, true)).unwrap();
    d.frames(3);
    d.app().ui.focused = PanelKind::Timeline;
    d.toggle(COMMAND);
    let mut reached = Vec::new();
    for _ in 0..4 {
        d.toggle("window.nextPanel");
        reached.push(d.app().ui.focused);
    }
    assert!(reached.contains(&PanelKind::Timeline) && reached.contains(&PanelKind::Info), "{reached:?}");
    assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], true);
}

/// A cue of the Source monitor (`source.open` with `focus: false`) leaves a widened frame as it is, also one that hides
/// Source: the user did not ask to see it.
#[test]
fn a_source_cue_beside_a_widened_frame_leaves_it_widened() {
    let mut d = Driver::demo();
    let item = d.app().session.active_sequence().expect("sequence").video_tracks[0].items[0].item.0;
    d.ok("ui.menu.invoke", json!({"id": COMMAND, "params": {"panel": "Program"}}));
    d.frames(3);
    d.exec("source.open", json!({"item": item, "focus": false}));
    d.frames(3);
    assert_eq!(d.state(), json!(["Program", "Program", true]));
}

/// Asked for by a key or a command while a Timeline clip has the key focus, a panel that stepped aside comes back and
/// keeps the focused panel: the next key acts on it, not on the Timeline the clip is in.
#[test]
fn a_panel_asked_for_with_a_clip_in_focus_keeps_the_focus() {
    let open_search_key = |d: &mut Driver| {
        d.ok("ui.key", json!({"key": "Cmd+Shift+F"}));
    };
    let show = |d: &mut Driver| {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(5.0, 5.0)));
        let ctx = d.harness.ctx.clone();
        filmcraft_ui_egui::menus::invoke(d.app(), &ctx, "window.panel.Project", json!({})).unwrap();
    };
    for (way, ask) in [("the Open Search key", &open_search_key as &dyn Fn(&mut Driver)), ("the Window menu row", &show)] {
        let mut d = Driver::demo();
        let first = d.first_clip();
        d.click(&format!("timeline.clip.{first}"));
        d.frames(3);
        d.toggle(COMMAND);
        ask(&mut d);
        d.frames(4);
        assert_eq!(d.state(), json!(["Project", null, false]), "{way}");
        d.press_backtick(egui::Modifiers::SHIFT);
        assert_eq!(d.state(), json!(["Project", "Project", false]), "{way}: Maximize Frame takes the panel asked for");
    }
}

/// Open in New Tab from a floating bin window, with the Project panel aside, shows the tab: the width maximize ends.
#[test]
fn a_bin_opened_in_a_tab_beside_a_widened_frame_shows_it() {
    let mut d = Driver::demo();
    let bin = d.exec("file.newBin", json!({"name": "Takes"}))["bin"].as_u64().expect("the new bin's id");
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "newWindow"}}));
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.toggle(COMMAND);
    assert_eq!(d.tab("Project"), None, "the Project panel steps aside");
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "newTab"}}));
    d.frames(3);
    assert_eq!(d.ok("ui.docking", json!({}))["maximizedWidth"], false);
    assert!(d.tab("Project").is_some(), "the Project panel shows its new tab");
}
