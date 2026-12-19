//! Headless UI test of the Text panel's box padding fields on the real Captions tab: typing sets the
//! padding, a drag commits once where it ends and on its own axis only, Escape cancels it, and a drag
//! back to the start is no edit.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, pointer_drag_path, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

const PAD_X: &str = "text.captions.style.backgroundPadding.x";
const PAD_Y: &str = "text.captions.style.backgroundPadding.y";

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

    fn padding(&mut self, track: u64) -> [f64; 2] {
        let p = self.style(track)["backgroundPadding"].clone();
        [p[0].as_f64().unwrap(), p[1].as_f64().unwrap()]
    }

    fn undo_len(&mut self) -> usize {
        self.app().session.history.undo.len()
    }

    /// Types `text` into `id`, then moves the keyboard elsewhere so a drag scrubs the field.
    fn type_into(&mut self, id: &str, text: &str) {
        self.click(id);
        self.ok("ui.key", json!({"key": "Cmd+A"}));
        self.ok("ui.type", json!({"text": text}));
        self.ok("ui.key", json!({"key": "Enter"}));
        self.frames(3);
        self.click("text.captions.search");
        self.frames(2);
    }

    fn center(&mut self, id: &str) -> egui::Pos2 {
        let [x, y, w, h] = self.expect_rect(id);
        egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32)
    }
}

#[test]
fn dragging_the_padding_fields_saves_the_new_padding() {
    let (mut d, track) = Driver::captions();
    assert!(d.style(track)["backgroundPadding"].is_null(), "automatic by default");
    d.type_into(PAD_X, "30");
    assert_eq!(d.padding(track), [30.0, 0.0], "typing sets it");
    let steps = d.undo_len();
    let at = d.center(PAD_X);
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 3, false);
    let [x, y] = d.padding(track);
    assert!(x > 30.0 && y == 0.0, "a drag on Pad X saves a wider x, on x only: {x}, {y}");
    assert_eq!(d.undo_len(), steps + 1, "the drag is one undo step");
    let at = d.center(PAD_Y);
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 3, false);
    let [x2, y2] = d.padding(track);
    assert!(x2 == x && y2 > 0.0, "a drag on Pad Y saves a taller y, on y only: {x2}, {y2}");
    let at = d.center(PAD_X);
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 2, true);
    assert_eq!(d.padding(track), [x2, y2], "Escape cancels the drag");
}

#[test]
fn a_drag_back_to_the_stored_padding_changes_nothing() {
    let (mut d, track) = Driver::captions();
    let steps = d.undo_len();
    let at = d.center(PAD_X);
    pointer_drag_path(&mut d, at, &[20.0, 45.0, 20.0, 0.0], 2, false);
    assert!(d.style(track)["backgroundPadding"].is_null(), "automatic padding stays automatic");
    assert_eq!(d.undo_len(), steps, "a drag back to its start is not an edit");
    d.type_into(PAD_X, "30");
    let steps = d.undo_len();
    pointer_drag_path(&mut d, at, &[20.0, 45.0, 20.0, 0.0], 2, false);
    assert_eq!((d.padding(track), d.undo_len()), ([30.0, 0.0], steps), "the drag ended back at 30");
}
