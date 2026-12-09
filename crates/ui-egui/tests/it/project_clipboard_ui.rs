//! Copy, Cut and Paste of Project-panel items. The Edit menu's clipboard ids mean the panel's
//! items while it has the focus, and Paste lands in the bin the panel shows.

use serde_json::json;

use crate::support::{Drive, Launch, demo_footage, driver};

/// Sends `Cmd`+`key` the way egui-winit does: the modifier, then the press and release.
fn chord(d: &mut Driver, key: egui::Key) {
    let mods = egui::Modifiers::COMMAND;
    let ev = |pressed| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: mods };
    d.harness.input_mut().events.extend([egui::Event::ModifiersChanged(mods), ev(true), ev(false)]);
    d.frames(2);
    d.harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    d.frames(1);
}

driver!(Driver);

#[test]
fn cmd_c_in_the_project_panel_fills_the_item_clipboard() {
    let mut d = Driver::demo();
    let (_, items) = demo_footage(d.app());
    d.ok("ui.set", json!({"focused": "Project"}));
    d.exec("project.select", json!({"items": [items[0], items[1]]}));
    d.frames(2);
    chord(&mut d, egui::Key::C);
    let copied = d.app().session.state.item_clipboard.clone();
    assert_eq!(copied.len(), 2, "Copy took the panel's selection: {copied:?}");
    assert!(!d.app().session.state.item_clipboard_cut, "Copy does not mark a Cut");
    assert!(d.app().session.state.clipboard.is_empty(), "the timeline clipboard stays empty");
}

#[test]
fn cmd_x_then_cmd_v_moves_the_panel_selection_into_the_shown_bin() {
    let mut d = Driver::demo();
    let (footage, items) = demo_footage(d.app());
    let selected = items[..2].to_vec();
    d.ok("ui.set", json!({"focused": "Project"}));
    d.exec("project.select", json!({"items": selected}));
    d.frames(2);
    chord(&mut d, egui::Key::X);
    assert!(d.app().session.state.item_clipboard_cut, "Cmd+X marks a Cut");
    chord(&mut d, egui::Key::V);
    // Paste lands in the bin the panel shows, not where the items came from.
    let shown = d.app().session.project.root.id.0;
    assert_ne!(shown, footage, "the demo panel shows the root bin, not Footage");
    let project = &d.app().session.project;
    for id in &selected {
        let item = filmcraft_project::ItemId(*id);
        assert_eq!(project.root.parent_of(item), Some(filmcraft_project::BinId(shown)), "Paste put {id} in the shown bin");
    }
    assert!(d.app().session.state.item_clipboard.is_empty(), "Paste empties the clipboard");
}

#[test]
fn deleting_the_panel_selection_removes_every_selected_item() {
    let mut d = Driver::demo();
    let (_, items) = demo_footage(d.app());
    let selected = items[..3].to_vec();
    d.ok("ui.set", json!({"focused": "Project"}));
    d.exec("project.select", json!({"items": selected}));
    d.frames(2);
    let before = d.app().session.project.items.len();
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    let removed = before - d.app().session.project.items.len();
    assert_eq!(removed, 3, "Clear removes the whole selection, not just the anchor");
    for id in &selected {
        assert!(!d.app().session.project.items.contains_key(&filmcraft_project::ItemId(*id)), "{id} is gone");
    }
}
