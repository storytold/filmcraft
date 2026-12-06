//! Headless UI test of the caption track font picker in the Text panel's Captions tab: picking a
//! family sets the track style's font, and macOS-private (`.`-prefixed) faces are not offered.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, painted_texts, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        // the font list names every installed family, and some names are in scripts the interface
        // fonts do not cover (macOS lists "इनाईमाथी" for InaiMathi): draw those as boxes
        let harness = build(builder().allow_missing_glyphs(), app);
        start(Driver { harness, tx })
    }

    fn font(&mut self, track: u64) -> String {
        let r = self.ok("engine.execute", json!({"command": "captions.list", "params": {}}));
        let t = r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track").clone();
        t["style"]["font"].as_str().unwrap().to_string()
    }
}

#[test]
fn caption_font_picker_sets_the_track_font() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    d.ok("engine.execute", json!({"command": "captions.add", "params": {"track": track, "text": "Hello", "seconds": 1.0}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    assert_eq!(d.font(track), "Inter");

    d.ok("ui.click", json!({"id": "text.captions.style.font"}));
    d.frames(3);
    let shown: Vec<String> = painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect();
    assert!(!shown.iter().any(|name| name.starts_with('.')), "private face offered: {shown:?}");
    assert!(d.harness.ctx.memory(|m| m.focused()).is_some() && d.harness.ctx.egui_wants_keyboard_input(), "the picker's search field has the focus");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Noto Serif"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.font(track), "Noto Serif");
}
