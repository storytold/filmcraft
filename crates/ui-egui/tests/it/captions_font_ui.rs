//! Headless UI tests for the track-style controls in the Text panel's Captions tab.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, painted_texts, pointer_drag_path, start};
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        // the font list names every installed family, and some names are in scripts the interface
        // fonts do not cover (macOS lists "इनाईमाथी" for InaiMathi): draw those as boxes
        let harness = build(builder().allow_missing_glyphs(), app);
        start(Driver { harness, tx })
    }

    fn track(&mut self, track: u64) -> Value {
        let r = self.exec("captions.list", json!({}));
        r["tracks"].as_array().unwrap().iter().find(|t| t["id"] == json!(track)).expect("track").clone()
    }

    fn font(&mut self, track: u64) -> String {
        self.track(track)["style"]["font"].as_str().unwrap().to_string()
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
    let options = d.ids("text.captions.style.font.option.");
    assert!(!options.is_empty(), "the font list is open");
    assert!(!options.iter().any(|o| o.starts_with("text.captions.style.font.option..")), "private faces offered: {options:?}");
    // with system fonts the list is long: scroll until the bundled serif is on screen
    let serif = "text.captions.style.font.option.Noto Serif";
    for _ in 0..200 {
        let shown = d.ids("text.captions.style.font.option.");
        if shown.iter().any(|o| o == serif) {
            break;
        }
        // wheel over a row in the middle (the edge rows are clipped by the popup)
        let Some(mid) = shown.get(shown.len() / 2) else { break };
        d.ok("ui.scroll", json!({"id": mid, "dy": -120.0}));
        d.frames(2);
    }
    d.ok("ui.click", json!({"id": serif}));
    d.frames(3);
    assert_eq!(d.font(track), "Noto Serif");
}

#[test]
fn caption_outline_controls_edit_only_the_active_tracks_style() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let other = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    let first = d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "First"}))["caption"].as_u64().unwrap();
    let second = d.exec("captions.add", json!({"track": track, "seconds": 2, "durationSeconds": 1, "text": "Second"}))["caption"].as_u64().unwrap();
    d.click("text.tab.Captions");

    let other_style = d.track(other)["style"].clone();
    let style_id = "text.captions.style";
    let controls = d.ok("ui.elements", json!({"prefix":format!("{style_id}.outline")}));
    for key in ["outlineWidth", "outlineColor"] {
        let id = format!("{style_id}.{key}");
        let field = controls.as_array().unwrap().iter().find(|f| f["id"] == id).unwrap_or_else(|| panic!("the track style has no {id} control"));
        assert_eq!(field["enabled"], false);
    }
    d.harness.get_by_role_and_label(Role::CheckBox, "Outline").click_accesskit();
    d.frames(3);
    let initial_width = d.track(track)["style"]["outline"].as_f64().unwrap();
    assert!(initial_width > 0.0);
    d.harness.get_by_role_and_label(Role::SpinButton, "Outline Width px").set_value_accesskit(initial_width + 3.0);
    d.frames(3);
    let typed_width = d.track(track)["style"]["outline"].as_f64().unwrap();
    assert!(typed_width > initial_width);
    let undo = d.app().session.history.undo.len();
    let [x, y, w, h] = d.expect_rect(&format!("{style_id}.outlineWidth"));
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 45.0, "y": cy}, "steps": 5}));
    d.frames(3);
    let style = d.track(track)["style"].clone();
    assert!(style["outline"].as_f64().unwrap() > typed_width, "releasing the drag keeps the chosen outline width");
    assert_eq!(d.app().session.history.undo.len(), undo + 1, "the drag is one undo step");

    d.click(&format!("{style_id}.outlineColor"));
    assert!(d.harness.query_by_role_and_label(Role::ColorWell, "Outline Color").is_some());
    d.harness.get_by_role_and_label(Role::SpinButton, "R").set_value_accesskit(160.0);
    d.frames(3);
    let changed = d.track(track)["style"].clone();
    assert_ne!(changed["outlineColor"], style["outlineColor"]);
    d.ok("ui.key", json!({"key":"Escape"}));
    d.frames(3);
    d.click(&format!("{style_id}.background"));
    let no_box = d.track(track)["style"].clone();
    assert_eq!(no_box["background"], false);
    assert_eq!(no_box["outline"], changed["outline"]);
    assert_eq!(no_box["outlineColor"], changed["outlineColor"]);

    d.click(&format!("text.captions.{second}.text"));
    d.ok("ui.key", json!({"key":"End"}));
    d.ok("ui.type", json!({"text":" changed"}));
    d.click("text.captions.search");
    let edited = d.track(track);
    let captions = edited["captions"].as_array().unwrap();
    assert_eq!(captions.iter().find(|c| c["id"] == first).unwrap()["text"], "First");
    assert_eq!(captions.iter().find(|c| c["id"] == second).unwrap()["text"], "Second changed");
    assert_eq!(edited["style"], no_box);
    d.click(&format!("{style_id}.outline"));
    let off = d.track(track)["style"].clone();
    assert_eq!(off["outline"].as_f64(), Some(0.0));
    assert_eq!(off["outlineColor"], changed["outlineColor"]);
    assert_eq!(off["background"], false);
    assert_eq!(d.track(other)["style"], other_style);
}

#[test]
fn caption_style_drags_commit_once_on_release() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "First"}));
    d.click("text.tab.Captions");
    d.harness.get_by_role_and_label(Role::CheckBox, "Outline").click_accesskit();
    d.frames(3);
    for (id, key) in [("text.captions.style.outlineWidth", "outline"), ("text.captions.style.size", "size")] {
        let value = |d: &mut Driver| d.track(track)["style"][key].as_f64().unwrap();
        let undo = |d: &mut Driver| d.app().session.history.undo.len();
        let [x, y, w, h] = d.expect_rect(id);
        let at = egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32);
        let (before, steps) = (value(&mut d), undo(&mut d));
        // a drag that comes back to where it started changes nothing
        pointer_drag_path(&mut d, at, &[20.0, 45.0, 20.0, 0.0], 2, false);
        assert_eq!((value(&mut d), undo(&mut d)), (before, steps), "{key}: a drag back to its start is not an edit");
        // Escape during a drag puts the value back
        pointer_drag_path(&mut d, at, &[20.0, 45.0], 2, true);
        assert_eq!((value(&mut d), undo(&mut d)), (before, steps), "{key}: Escape cancels the drag");
        // the pointer rests for some frames before the release: the dragged value still counts
        pointer_drag_path(&mut d, at, &[20.0, 45.0], 3, false);
        let dragged = value(&mut d) - before;
        assert!(dragged > 0.0, "{key}: releasing after the pointer rested keeps the dragged value");
        assert_eq!(undo(&mut d), steps + 1, "{key}: the drag is one undo step");
        // the commit is the value where the pointer ended, not one from the way there: a single move to the same
        // place, from the committed value, changes it by the same amount
        let committed = value(&mut d);
        pointer_drag_path(&mut d, at, &[45.0], 3, false);
        let direct = value(&mut d) - committed;
        assert!((dragged - direct).abs() < dragged * 0.1, "{key}: the drag commits {dragged}, a direct move to its end changes the value by {direct}");
    }
}

/// Every text shape on screen, with the colour of its first run.
fn painted_text(d: &Driver) -> Vec<(String, egui::Color32)> {
    painted_texts(&d.harness).iter().filter_map(|t| t.galley.job.sections.first().map(|sec| (t.galley.text().to_string(), sec.format.color))).collect()
}

/// Relative luminance (WCAG) of an opaque colour.
fn luminance(c: egui::Color32) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

// Regression test for #1072: the Captions tab's "Import captions file…" button label was always
// white, so it vanished against the light grey button in light mode.
#[test]
fn import_captions_button_label_is_legible_in_both_themes() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.ok("ui.click", json!({"id": "text.tab.Captions"}));
    for theme in ["dark", "light"] {
        d.ok("ui.set", json!({"theme": theme}));
        d.frames(3);
        assert!(d.ids("text.captions.import").iter().any(|i| i == "text.captions.import"), "{theme}: the empty Captions tab offers the import button");
        let field_bg = d.harness.state().tokens.field_bg;
        let (_, color) = painted_text(&d)
            .into_iter()
            .find(|(text, _)| text.starts_with("Import captions file"))
            .unwrap_or_else(|| panic!("{theme}: the button label is not drawn"));
        let (hi, lo) = (luminance(color).max(luminance(field_bg)), luminance(color).min(luminance(field_bg)));
        let contrast = (hi + 0.05) / (lo + 0.05);
        assert!(contrast >= 4.5, "{theme}: label {color:?} on {field_bg:?} has contrast {contrast:.2}:1");
    }
}
