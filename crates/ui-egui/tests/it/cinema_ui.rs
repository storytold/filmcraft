//! Cinema mode (#3652), through the control channel: `view.fullScreenProgram` shows the Program
//! monitor alone, Esc leaves it and gives back the focus, the playback keys keep working, and it
//! shows the finished picture whatever the monitor's display settings are.

use crate::support::{Drive, Launch, driver};
use filmcraft_ui_egui::dock::PanelKind;
use filmcraft_ui_egui::state::DisplayMode;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn cinema(&mut self) -> Value {
        self.ok("ui.menu.invoke", json!({"id": "view.fullScreenProgram"}))
    }
    fn ids(&mut self, prefix: &str) -> Vec<String> {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().expect("elements").iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }
}

#[test]
fn entering_and_leaving_keeps_the_focus() {
    let mut d = Driver::demo();
    d.harness.state_mut().ui.focused = PanelKind::Timeline;
    assert_eq!(d.cinema()["fullScreenProgram"], true);
    assert!(d.harness.state().ui.fullscreen_program);
    assert_eq!(d.harness.state().ui.focused, PanelKind::Program, "the Program monitor takes the focus");
    assert_eq!(d.cinema()["fullScreenProgram"], false, "the command leaves it too");
    assert!(!d.harness.state().ui.fullscreen_program);
    assert_eq!(d.harness.state().ui.focused, PanelKind::Timeline, "the focus goes back");
}

#[test]
fn escape_leaves_and_gives_the_focus_back() {
    let mut d = Driver::demo();
    d.harness.state_mut().ui.focused = PanelKind::Timeline;
    d.cinema();
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(!d.harness.state().ui.fullscreen_program, "Esc leaves cinema mode");
    assert_eq!(d.harness.state().ui.focused, PanelKind::Timeline);
}

#[test]
fn the_playback_key_works_in_cinema_mode() {
    let mut d = Driver::demo();
    d.cinema();
    assert!(!d.harness.state().playback.playing);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert!(d.harness.state().playback.playing, "Space plays");
    assert!(d.harness.state().ui.fullscreen_program, "and cinema mode stays on");
}

#[test]
fn cinema_mode_shows_the_composite_and_keeps_the_saved_display() {
    let mut d = Driver::demo();
    d.harness.state_mut().ui.program.display = DisplayMode::Comparison;
    assert!(!d.ids("program.compare").is_empty(), "the Comparison View is showing");
    d.cinema();
    assert!(d.ids("program.compare").is_empty(), "no reference frame in cinema mode");
    assert_eq!(d.harness.state().ui.program.display, DisplayMode::Comparison, "the saved display stays");
    d.cinema();
    assert!(!d.ids("program.compare").is_empty(), "and comes back");
}

/// Ctrl+` enters and leaves, in FilmCraft Default and in the Premiere preset.
#[test]
fn the_key_enters_and_leaves() {
    let mut d = Driver::demo();
    for preset in ["FilmCraft Default", "Premiere Pro Compatible"] {
        d.exec("shortcuts.loadPreset", json!({"name": preset}));
        for entered in [true, false] {
            d.ok("ui.key", json!({"key": "Ctrl+`"}));
            d.frames(2);
            assert_eq!(d.harness.state().ui.fullscreen_program, entered, "{preset}");
        }
    }
}

/// The key was Toggle Full Screen's, so a shortcut set saved before may have given it to another command.
#[test]
fn a_saved_shortcut_on_the_key_keeps_it() {
    let mut d = Driver::demo();
    d.exec("shortcuts.set", json!({"command": "window.nextPanel", "keys": "Ctrl+`", "keepConflicts": true}));
    d.harness.state_mut().ui.focused = PanelKind::Timeline;
    d.ok("ui.key", json!({"key": "Ctrl+`"}));
    d.frames(2);
    assert!(!d.harness.state().ui.fullscreen_program);
    assert_ne!(d.harness.state().ui.focused, PanelKind::Timeline, "the saved command runs");
}

#[test]
fn window_toggle_uses_the_last_request_until_the_desktop_catches_up() {
    use crate::support::{builder, demo_session, save_cropped, with_snapshots};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    let mut d = Driver::open(demo_session(), with_snapshots(builder()));
    let report = |d: &mut Driver, fullscreen| {
        d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().fullscreen = fullscreen;
        d.frames(2);
    };
    report(&mut d, Some(false));
    d.click("header.fullscreen");
    let button = d.harness.get(By::new().predicate(|node| node.author_id() == Some("header.fullscreen")));
    assert_eq!(button.accesskit_node().toggled(), Some(egui::accesskit::Toggled::True));
    save_cropped(&mut d, "window-fullscreen", Some("header.fullscreen"));
    assert_eq!(d.menu("window.toggleFullScreen")["fullScreen"], false, "still reporting windowed after entry");

    report(&mut d, Some(true));
    assert_eq!(d.menu("window.toggleFullScreen")["fullScreen"], false, "external entry");
    assert_eq!(d.menu("window.toggleFullScreen")["fullScreen"], true, "still reporting full screen after exit");

    report(&mut d, Some(false));
    assert_eq!(d.menu("window.toggleFullScreen")["fullScreen"], true, "external exit");
    report(&mut d, None);
    d.cinema();
    assert!(d.harness.state().ui.cinema_was_fullscreen);
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert_eq!(d.menu("window.toggleFullScreen")["fullScreen"], false, "cinema restored full screen");
}
