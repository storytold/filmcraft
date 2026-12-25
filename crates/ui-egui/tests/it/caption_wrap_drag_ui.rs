//! Headless UI test of the Text panel's Wrap field on the real Captions tab: typing sets the wrap
//! width, a drag commits once where it ends, Escape cancels it, and a drag back to the start is no edit.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, pointer_drag_path, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

const WRAP: &str = "text.captions.style.maxWidth";

impl Driver {
    /// The demo project with a captioned subtitle track, on the Text panel's Captions tab; returns the track id.
    fn captions() -> (Self, u64) {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
        let mut d = start(Driver { harness: build(builder().allow_missing_glyphs(), app), tx });
        d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
        let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
        d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "Hello"}));
        d.click("text.tab.Captions");
        d.frames(3);
        (d, track)
    }

    fn style(&mut self, track: u64) -> Value {
        let r = self.exec("captions.list", json!({}));
        r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track")["style"].clone()
    }

    fn wrap(&mut self, track: u64) -> f64 {
        self.style(track)["maxWidth"].as_f64().unwrap()
    }

    fn undo_len(&mut self) -> usize {
        self.app().session.history.undo.len()
    }

    /// Types `text` into the Wrap field, then moves the keyboard elsewhere so a drag scrubs it.
    fn type_wrap(&mut self, text: &str) {
        self.click(WRAP);
        self.ok("ui.key", json!({"key": "Cmd+A"}));
        self.ok("ui.type", json!({"text": text}));
        self.ok("ui.key", json!({"key": "Enter"}));
        self.frames(3);
        self.click("text.captions.search");
        self.frames(2);
    }

    fn wrap_center(&mut self) -> egui::Pos2 {
        let [x, y, w, h] = self.expect_rect(WRAP);
        egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32)
    }
}

#[test]
fn dragging_the_wrap_field_saves_the_new_width() {
    let (mut d, track) = Driver::captions();
    // down from the default first: 90 % has only 10 points of room to grow
    d.type_wrap("60");
    assert!((d.wrap(track) - 0.6).abs() < 1e-3, "typing sets it: {}", d.wrap(track));
    let (steps, at) = (d.undo_len(), d.wrap_center());
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 3, false);
    let dragged = d.wrap(track);
    assert!(dragged > 0.6 && dragged <= 1.0, "releasing the drag keeps the wider wrap: {dragged}");
    assert_eq!(d.undo_len(), steps + 1, "the drag is one undo step");
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 2, true);
    assert_eq!((d.wrap(track), d.undo_len()), (dragged, steps + 1), "Escape cancels the drag");
}

#[test]
fn a_drag_back_to_the_stored_width_changes_nothing() {
    let (mut d, track) = Driver::captions();
    d.type_wrap("60");
    let (steps, at) = (d.undo_len(), d.wrap_center());
    pointer_drag_path(&mut d, at, &[20.0, 45.0, 20.0, 0.0], 2, false);
    assert!((d.wrap(track) - 0.6).abs() < 1e-3, "the drag ended back at 60 %: {}", d.wrap(track));
    assert_eq!(d.undo_len(), steps, "a drag back to its start is not an edit");
}
