//! Keyboard traversal reaches actual controls and preserves document/playback state.

use std::sync::Arc;

use crate::support::demo_session;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use filmcraft_ui_egui::{FilmcraftApp, dock::PanelKind, state::Tool};

fn key(h: &mut Harness<'_, FilmcraftApp>, key: Key, modifiers: Modifiers) {
    for pressed in [true, false] {
        h.event(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
        h.step();
    }
    h.run_steps(2);
    assert!(h.state().ui_error.is_none());
}

#[test]
fn tool_shortcuts_pick_tools_and_traversal_changes_nothing() {
    let session = demo_session();
    let project = session.project.clone();
    let playheads = session.state.playheads.clone();
    let app = FilmcraftApp::new(session, &egui::Context::default());
    let mut h = crate::support::harness().with_size(vec2(1200.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.run_steps(4);
    h.state_mut().ui.dock = craft::behavior::dock::Layout::new(Some(craft::behavior::dock::Node::tabs(vec![PanelKind::Tools], 0)), Vec::new());
    h.run_steps(3);
    // The tool shortcuts choose a tool from the keyboard.
    key(&mut h, Key::B, Modifiers::NONE);
    assert_eq!(h.state().ui.tool, Tool::Ripple, "B chooses the Ripple Edit tool");
    key(&mut h, Key::V, Modifiers::NONE);
    assert_eq!(h.state().ui.tool, Tool::Selection, "V chooses the Selection tool");
    // Tab moves focus between the framework's stops; neither it nor Space on what it reached changes
    // the tool, starts playback or edits the project.
    for _ in 0..6 {
        key(&mut h, Key::Tab, Modifiers::NONE);
    }
    let reached = h.ctx.memory(|m| m.focused());
    assert!(reached.is_some(), "Tab gives some control the keyboard focus");
    key(&mut h, Key::Space, Modifiers::NONE);
    assert_eq!(h.state().ui.tool, Tool::Selection, "traversal does not activate a tool");
    assert!(!h.state().playback.playing, "Space belongs to the focused control");
    assert_eq!(h.state().session.state.playheads, playheads);
    assert!(Arc::ptr_eq(&h.state().session.project, &project));
}
