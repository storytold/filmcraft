//! The Source monitor takes the keys when a clip is opened in it and when the pointer is pressed or dragged in it,
//! also while a Project panel field or list row still holds the keyboard. The Program monitor's and the Timeline's
//! time rulers do the same for the sequence.

use crate::support::{Drive, Launch, demo_footage, driver, egui_rect};
use serde_json::json;

driver!(Driver);

/// The demo's sound-only clip.
const AUDIO: u64 = 11;

fn open() -> Driver {
    let mut d = Driver::demo();
    d.exec("source.open", json!({"item": AUDIO}));
    d.frames(4);
    d
}

/// A point of the element `id`, `x` of the way across and `y` of the way down.
fn at(d: &mut Driver, id: &str, x: f32, y: f32) -> serde_json::Value {
    let r = egui_rect(d.expect_rect(id));
    json!({"x": r.left() + r.width() * x, "y": r.top() + r.height() * y})
}

/// Types a search into the Project panel, which keeps the keyboard.
fn search(d: &mut Driver) {
    let p = at(d, "project.search", 0.5, 0.5);
    d.ok("ui.click", p);
    d.frames(2);
    d.ok("ui.type", json!({"text": "a"}));
    d.frames(2);
    assert!(d.harness.ctx.text_edit_focused(), "premise: the search field has the keyboard");
}

#[derive(Clone, Copy, Debug)]
enum Act {
    Click,
    Drag,
}

fn act(d: &mut Driver, id: &str, how: Act) {
    match how {
        Act::Click => {
            let p = at(d, id, 0.4, 0.5);
            d.ok("ui.click", p);
        }
        Act::Drag => {
            let (from, to) = (at(d, id, 0.4, 0.5), at(d, id, 0.6, 0.5));
            d.ok("ui.drag", json!({"from": from, "to": to}));
        }
    }
    d.frames(4);
}

/// Presses Space and gives (the Source clip plays, the sequence plays).
fn space(d: &mut Driver) -> (bool, bool) {
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    (d.app().source_playback.clock.playing, d.app().playback.playing)
}

const SOURCE_PARTS: [&str; 6] = ["source.scrubBar", "source.waveform", "source.zoomBar", "source.playhead", "source.volume", "source.name"];

/// Collects every case that fails, so one run names them all.
fn check(holder: &str, hold: impl Fn(&mut Driver)) {
    let mut wrong = Vec::new();
    for id in SOURCE_PARTS {
        for how in [Act::Click, Act::Drag] {
            let mut d = open();
            hold(&mut d);
            act(&mut d, id, how);
            let focused = d.ok("ui.docking", json!({}))["focused"].clone();
            let got = space(&mut d);
            if got != (true, false) || focused != json!("Source") {
                wrong.push(format!("{how:?} {id}: focused {focused}, playing (source, sequence) {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "with the keyboard on {holder}:\n{}", wrong.join("\n"));
}

#[test]
fn space_plays_the_source_after_a_press_or_drag_in_it_from_the_project_search() {
    check("the Project search field", search);
}

#[test]
fn space_plays_the_source_after_a_press_or_drag_in_it_from_a_project_item() {
    check("a Project bin", pick_bin);
}

#[test]
fn space_plays_the_source_after_a_clip_is_opened_while_the_project_search_has_the_keyboard() {
    let mut d = Driver::demo();
    search(&mut d);
    d.exec("source.open", json!({"item": AUDIO}));
    d.frames(4);
    assert!(!d.harness.ctx.text_edit_focused(), "opening a clip ends the typing");
    assert_eq!(space(&mut d), (true, false));
}

/// A press on a Project bin and the keyboard stays on it.
fn pick_bin(d: &mut Driver) {
    let p = at(d, "project.bin.2", 0.5, 0.4);
    d.ok("ui.click", p);
    d.frames(3);
}

/// However a clip gets into the Source monitor, and also the one it shows already, the keys go with it.
#[test]
fn space_plays_the_source_after_a_clip_is_opened_while_a_project_item_has_the_keyboard() {
    let mut wrong = Vec::new();
    for (what, id, params) in [
        ("a clip", "source.open", json!({"item": AUDIO})),
        ("a recent clip that is shown already", "source.open", json!({"item": AUDIO, "ifDifferent": true})),
        ("the Source panel's shortcut", "window.panel.Source", json!({})),
    ] {
        let mut d = open();
        pick_bin(&mut d);
        d.ok("ui.menu.invoke", json!({"id": id, "params": params}));
        d.frames(4);
        let got = space(&mut d);
        if got != (true, false) {
            wrong.push(format!("{what}: playing (source, sequence) {got:?}"));
        }
    }
    for id in ["window.panel.Timeline", "window.panel.Program"] {
        let mut d = open();
        pick_bin(&mut d);
        d.ok("ui.menu.invoke", json!({"id": id}));
        d.frames(4);
        let got = space(&mut d);
        if got != (false, true) {
            wrong.push(format!("{id}: playing (source, sequence) {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Enter on a Project item opens it in the Source monitor, and Space is the Source monitor's.
#[test]
fn space_plays_the_source_after_enter_on_a_project_item() {
    let mut d = Driver::demo();
    let (bin, items) = demo_footage(d.app());
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin}}));
    d.frames(3);
    let p = at(&mut d, &format!("project.item.{}", items[0]), 0.5, 0.4);
    d.ok("ui.click", p);
    d.frames(3);
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    assert_eq!(d.app().session.state.source_item.map(|i| i.0), Some(items[0]), "premise: Enter opened the item");
    assert_eq!(space(&mut d), (true, false));
}

/// The Program monitor and the Timeline ruler take the keys from a Project item too.
#[test]
fn space_plays_the_sequence_after_a_press_or_drag_in_the_timeline_or_program_from_a_project_item() {
    let mut wrong = Vec::new();
    for id in ["program.picture", "program.scrubBar", "program.zoomBar", "timeline.ruler"] {
        for how in [Act::Click, Act::Drag] {
            let mut d = open();
            pick_bin(&mut d);
            act(&mut d, id, how);
            let got = space(&mut d);
            if got != (false, true) {
                wrong.push(format!("{how:?} {id}: playing (source, sequence) {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A drag on the other monitor's and the Timeline's time rulers moves the keys there too.
#[test]
fn space_plays_the_sequence_after_a_drag_on_its_rulers_from_the_project_search() {
    let mut wrong = Vec::new();
    for id in ["program.scrubBar", "timeline.ruler", "program.zoomBar"] {
        for how in [Act::Click, Act::Drag] {
            let mut d = open();
            search(&mut d);
            act(&mut d, id, how);
            let got = space(&mut d);
            if got != (false, true) {
                wrong.push(format!("{how:?} {id}: playing (source, sequence) {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_space_typed_in_the_project_search_stays_text() {
    let mut d = open();
    search(&mut d);
    assert_eq!(space(&mut d), (false, false));
    assert!(d.harness.ctx.text_edit_focused());
}

fn playheads(d: &mut Driver) -> (i64, i64) {
    let source = d.app().session.state.source_playhead.0;
    let sequence = d.app().session.playhead().0;
    (source, sequence)
}

/// Presses `key` and says whether the Source playhead and the sequence playhead moved: -1 back, 1 forward.
fn step(d: &mut Driver, key: &str) -> (i64, i64) {
    let before = playheads(d);
    d.ok("ui.key", json!({"key": key}));
    d.frames(3);
    let after = playheads(d);
    ((after.0 - before.0).signum(), (after.1 - before.1).signum())
}

/// Both playheads away from both ends, so a step either way shows.
fn mid(d: &mut Driver) {
    let second = filmcraft_time::TICKS_PER_SECOND;
    d.exec("source.setPlayhead", json!({"time": 4 * second}));
    d.exec("playhead.set", json!({"time": 4 * second}));
    d.frames(3);
}

/// The arrows, Home and End go with the outline, as Space does: straight after opening, after a press on a part of the
/// Source monitor that takes no focus, and with a Project bin left behind.
#[test]
fn the_arrows_home_and_end_move_the_source_playhead_while_source_has_the_focus() {
    let mut wrong = Vec::new();
    for (holder, part) in [("nothing", None), ("nothing", Some("source.waveform")), ("a bin", Some("source.waveform")), ("a bin", Some("source.zoomBar"))] {
        for (key, way) in [("ArrowRight", 1), ("ArrowLeft", -1), ("Shift+ArrowRight", 1), ("Shift+ArrowLeft", -1), ("End", 1), ("Home", -1)] {
            let mut d = open();
            if holder == "a bin" {
                pick_bin(&mut d);
            }
            if let Some(part) = part {
                act(&mut d, part, Act::Click);
            }
            mid(&mut d);
            let got = step(&mut d, key);
            if got != (way, 0) {
                wrong.push(format!("{key} with {holder} held after {part:?}: moved (source, sequence) {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// With a video clip in the Source monitor both pictures listen for arrows: the focused panel decides.
#[test]
fn the_arrows_step_the_playhead_of_the_focused_panel_with_a_video_clip_in_the_source() {
    let mut wrong = Vec::new();
    let (_, items) = demo_footage(Driver::demo().app());
    for (panel, want) in
        [("source.scrubBar", (1, 0)), ("source.picture", (1, 0)), ("program.scrubBar", (0, 1)), ("program.picture", (0, 1)), ("timeline.ruler", (0, 1))]
    {
        let mut d = Driver::demo();
        d.exec("source.open", json!({"item": items[0]}));
        d.frames(4);
        act(&mut d, panel, Act::Click);
        mid(&mut d);
        let got = step(&mut d, "ArrowRight");
        if got != want {
            wrong.push(format!("after {panel}: moved (source, sequence) {got:?}, expected {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A click on a panel's own tab is a move to it, like a press in it.
#[test]
fn a_click_on_a_monitor_or_timeline_tab_takes_the_keys_from_a_project_item() {
    let mut wrong = Vec::new();
    for (tab, want) in [("panel.tab.Source", (true, false)), ("panel.tab.Program", (false, true)), ("panel.tab.Timeline", (false, true))] {
        let mut d = open();
        pick_bin(&mut d);
        act(&mut d, tab, Act::Click);
        let got = space(&mut d);
        if got != want {
            wrong.push(format!("{tab}: playing (source, sequence) {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A name being typed in the Project panel is kept, and its row does not take the keys back.
#[test]
fn leaving_an_inline_rename_for_the_source_commits_the_name_and_gives_source_the_keys() {
    let mut wrong = Vec::new();
    for part in ["panel.tab.Source", "panel.Source", "source.waveform", "source.scrubBar"] {
        let mut d = open();
        let (bin, items) = demo_footage(d.app());
        d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin}}));
        d.frames(3);
        d.ok("ui.menu.invoke", json!({"id": "projectPanel.rename", "params": {"item": items[0]}}));
        d.frames(4);
        assert!(d.harness.ctx.text_edit_focused(), "premise: the name field has the keyboard");
        d.ok("ui.type", json!({"text": "Renamed"}));
        d.frames(2);
        // a point of the panel's body with nothing on it: just inside its left edge
        if part == "panel.Source" {
            let p = at(&mut d, part, 0.01, 0.6);
            d.ok("ui.click", p);
            d.frames(4);
        } else {
            act(&mut d, part, Act::Click);
        }
        let name = d.app().session.project.item(filmcraft_project::ItemId(items[0])).map(|i| i.name.clone()).unwrap_or_default();
        let text = d.harness.ctx.text_edit_focused();
        let got = space(&mut d);
        if got != (true, false) || text || !name.contains("Renamed") {
            wrong.push(format!("{part}: typing {text}, name {name:?}, playing (source, sequence) {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Clicks the control `id`, closes what it opened, and leaves the keyboard on it. A mode tab gives it back at the click,
/// so there the keyboard goes to it by itself, as with Tab.
fn leave_keys_on(d: &mut Driver, id: &str) {
    let p = at(d, id, 0.5, 0.5);
    d.ok("ui.click", p);
    d.frames(4);
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(4);
    if id.starts_with("header.mode.") {
        assert_eq!(d.harness.ctx.memory(|m| m.focused()), None, "premise: the click left no focus on {id}");
        d.ok("ui.click", json!({"id": id}));
        d.frames(4);
    }
    assert!(d.harness.ctx.memory(|m| m.focused()).is_some(), "premise: {id} has the keyboard");
}

/// A click on a page's tab at the top (also the tab of the page that shows already) leaves Space with the transport.
#[test]
fn space_plays_right_after_a_click_on_a_page_tab() {
    let mut wrong = Vec::new();
    for (from, tab) in [("edit", "edit"), ("import", "edit"), ("export", "edit"), ("edit", "export")] {
        let mut d = open();
        d.ok("ui.set", json!({"mode": from}));
        d.frames(4);
        d.ok("ui.click", json!({"id": format!("header.mode.{tab}")}));
        d.frames(4);
        assert_eq!(format!("{:?}", d.app().ui.mode).to_lowercase(), tab, "premise: the click opens the page");
        d.ok("ui.key", json!({"key": "Space"}));
        d.frames(2);
        let starts = d.app().source_playback.clock.playing || d.app().playback.playing;
        if !starts {
            wrong.push(format!("from {from}, a click on {tab}: Space plays nothing"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A tab pressed and let go somewhere else opens nothing, and leaves Space with the transport too.
#[test]
fn space_plays_after_a_press_on_a_page_tab_that_slides_off() {
    let mut d = open();
    let tab = egui_rect(d.expect_rect("header.mode.export")).center();
    let away = egui_rect(d.expect_rect("timeline.ruler")).center() - egui::vec2(0.0, 60.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    for event in [egui::Event::PointerMoved(tab), button(tab, true), egui::Event::PointerMoved(away), button(away, false)] {
        d.harness.input_mut().events.push(event);
        d.frames(2);
    }
    assert_eq!(format!("{:?}", d.app().ui.mode), "Edit", "premise: the page stays");
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert!(d.app().source_playback.clock.playing || d.app().playback.playing, "Space plays");
    assert_eq!(format!("{:?}", d.app().ui.mode), "Edit", "and opens no page");
}

#[test]
fn space_plays_the_source_after_a_press_or_drag_in_it_from_the_top_bar() {
    for id in ["header.mode.edit", "header.quickExport"] {
        check(id, |d| leave_keys_on(d, id));
    }
}

#[test]
fn space_plays_the_source_after_a_press_or_drag_in_it_from_its_own_menus() {
    for id in ["source.settings", "source.transport.editor"] {
        check(id, |d| leave_keys_on(d, id));
    }
}

/// The Program monitor's menus and the top bar let the keys go to the sequence the same way.
#[test]
fn space_plays_the_sequence_after_a_press_in_the_program_or_timeline_from_a_menu() {
    let mut wrong = Vec::new();
    for holder in ["header.mode.edit", "header.quickExport", "program.transport.editor"] {
        for id in ["program.picture", "program.scrubBar", "program.zoomBar", "timeline.ruler"] {
            let mut d = open();
            leave_keys_on(&mut d, holder);
            act(&mut d, id, Act::Click);
            let got = space(&mut d);
            if got != (false, true) {
                wrong.push(format!("{holder} then {id}: playing (source, sequence) {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A marker keeps the keyboard through a second press on it: Delete removes the marker, never the selected clip.
#[test]
fn delete_after_two_presses_on_a_marker_removes_the_marker_and_no_clip() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    let marker = d.exec("markers.add", json!({"frame": 30, "durationFrames": 0, "name": "Here"}))["marker"].as_u64().unwrap();
    let clip = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
    d.exec("timeline.select", json!({"clips": [clip.0]}));
    d.frames(3);
    let flag = format!("timeline.marker.{marker}");
    for _ in 0..2 {
        let p = at(&mut d, &flag, 0.5, 0.5);
        d.ok("ui.click", p);
        // no double-click, which opens the marker's dialog
        d.frames(60);
    }
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    let sequence = d.app().session.active_sequence().unwrap();
    assert!(sequence.find_item(clip).is_some(), "the selected clip stays");
    assert!(sequence.markers.iter().all(|m| m.id.0 != marker), "the marker is gone");
}
