//! Headless UI test for copying caption track styles and saving reusable presets.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo(data: &std::path::Path) -> Self {
        let mut session = demo_session();
        // presets are saved in the app data directory; the test's own, removed with it
        session.caption_style_presets.set_dir(data);
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        start(Driver { harness: build(builder(), app), tx })
    }

    fn ids(&mut self, prefix: &str) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }

    fn size(&mut self, track: u64) -> f64 {
        let r = self.ok("engine.execute", json!({"command": "captions.list", "params": {}}));
        r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track")["style"]["size"].as_f64().unwrap()
    }
}

#[test]
fn caption_style_menu_copies_and_saves_reusable_styles() {
    let data = tempfile::tempdir().expect("temp data dir");
    let mut d = Driver::demo(data.path());
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}))["track"].as_u64().unwrap();
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 42.0}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);

    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    assert!(d.ids("text.captions.style.copy").iter().any(|id| id == "text.captions.style.copy"), "copy action appears in the style menu");
    d.ok("ui.click", json!({"id": "text.captions.style.copy"}));
    d.frames(2);
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 18.0}}));
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.paste"}));
    d.frames(3);
    assert_eq!(d.size(track), 42.0, "paste restores the copied style");

    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.openSave"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.name"}));
    d.ok("ui.type", json!({"text": "Broadcast Blue"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.ok"}));
    d.frames(3);
    d.ok("engine.execute", json!({"command": "captions.setStyle", "params": {"track": track, "size": 22.0}}));
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.0.apply"}));
    d.frames(3);
    assert_eq!(d.size(track), 42.0, "saved style can be applied again");
}

/// The Save Caption Style Preset form belongs to its project: opening another project closes it unsaved.
#[test]
fn the_preset_form_closes_when_another_project_opens() {
    let data = tempfile::tempdir().expect("temp data dir");
    let mut d = Driver::demo(data.path());
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("engine.execute", json!({"command": "captions.newTrack", "params": {"format": "Subtitle"}}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.captions.style.menu"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.captions.style.preset.openSave"}));
    d.frames(2);
    assert!(!d.ids("text.captions.style.preset.ok").is_empty(), "the form is open");
    d.app().session.execute("file.openDemoProject", json!({"force": true})).expect("another project");
    d.frames(3);
    assert!(d.ids("text.captions.style.preset.ok").is_empty(), "the form closed with its project");
    assert!(d.app().session.caption_style_presets.all().is_empty(), "nothing was saved");
}
