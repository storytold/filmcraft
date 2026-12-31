//! The bare and Shift number keys run what the shortcut set in force has on them. The framework
//! fires them as a canvas tool's opacity, which FilmCraft's tools do not have.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_engine::shortcuts::AVID_PRESET;
use filmcraft_time::Tick;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::dock::PanelKind;
use filmcraft_ui_egui::state::Tool;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn new() -> Self {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
        start(Driver { harness: build(builder(), app), tx })
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn focus(&mut self, panel: &str) {
        self.ok("ui.set", json!({"focused": panel}));
        self.frames(2);
    }

    fn playhead(&self) -> Tick {
        self.harness.state().session.playhead()
    }
}

/// The default set has Multi-Camera Record On/Off on 0.
#[test]
fn zero_turns_multicam_record_on_and_off() {
    let mut d = Driver::new();
    d.focus("Project");
    let before = d.app().ui.multicam_record;
    d.key("0");
    assert_ne!(d.app().ui.multicam_record, before);
    d.key("0");
    assert_eq!(d.app().ui.multicam_record, before);
}

/// The default set brings the panels forward with Shift and a digit.
#[test]
fn a_shifted_digit_runs_its_command() {
    let mut d = Driver::new();
    d.focus("Project");
    d.key("Shift+3");
    assert_eq!(d.app().ui.focused, PanelKind::Timeline);
}

/// A built-in set with the frame steps on the number row: the key steps instead of picking a camera.
#[test]
fn number_keys_step_the_playhead_in_a_set_that_says_so() {
    let mut d = Driver::new();
    d.exec("shortcuts.loadPreset", json!({"name": AVID_PRESET}));
    d.focus("Timeline");
    let start = d.playhead();
    d.key("4");
    let stepped = d.playhead();
    assert!(stepped > start, "4 steps forward: {}", d.app().ui.status);
    d.key("3");
    assert!(d.playhead() < stepped, "3 steps back: {}", d.app().ui.status);
}

#[test]
fn a_command_assigned_to_a_number_key_runs() {
    for keys in ["1", "Shift+4"] {
        let mut d = Driver::new();
        d.exec("shortcuts.set", json!({"command": "tool.razor", "keys": keys}));
        d.focus("Timeline");
        d.key(keys);
        assert_eq!(d.app().ui.tool, Tool::Razor, "{keys}");
    }
}

#[test]
fn a_number_key_runs_the_focused_panels_command_before_the_applications() {
    let mut d = Driver::new();
    d.exec("shortcuts.set", json!({"command": "tool.razor", "keys": "5"}));
    d.exec("shortcuts.set", json!({"command": "tool.ripple", "keys": "5", "panel": "Timeline"}));
    d.focus("Program");
    d.key("5");
    assert_eq!(d.app().ui.tool, Tool::Razor);
    d.focus("Timeline");
    d.key("5");
    assert_eq!(d.app().ui.tool, Tool::Ripple);
}

/// A digit that only another panel has, or nothing has, does nothing and says nothing.
#[test]
fn a_number_key_with_nothing_on_it_here_does_nothing() {
    let mut d = Driver::new();
    d.exec("shortcuts.clear", json!({"command": "multicam.selectCamera7"}));
    d.exec("shortcuts.set", json!({"command": "tool.razor", "keys": "7", "panel": "Timeline"}));
    d.focus("Program");
    let status = d.app().ui.status.clone();
    d.key("7");
    assert_eq!(d.app().ui.tool, Tool::Selection);
    assert_eq!(d.app().ui.status, status);
}

/// Typing a timecode never runs the command on the digit.
#[test]
fn a_number_key_in_a_text_field_runs_nothing() {
    let mut d = Driver::new();
    d.exec("shortcuts.set", json!({"command": "tool.razor", "keys": "1"}));
    d.focus("Timeline");
    d.click("timeline.timecode");
    let status = d.app().ui.status.clone();
    d.key("1");
    assert_eq!(d.app().ui.tool, Tool::Selection);
    assert_eq!(d.app().ui.status, status);
}
