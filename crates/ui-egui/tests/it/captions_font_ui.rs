//! Headless UI tests for the track-style controls in the Text panel's Captions tab.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, egui_rect, painted_texts, pointer_drag_path, reveal_in_panel, start};
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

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
    let shown: Vec<String> = painted_texts(&d.harness).iter().map(|t| t.galley.text().to_owned()).collect();
    assert!(!shown.iter().any(|name| name.starts_with('.')), "private face offered: {shown:?}");
    assert!(d.harness.ctx.memory(|m| m.focused()).is_some() && d.harness.ctx.egui_wants_keyboard_input(), "the picker's search field has the focus");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Noto Serif"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.font(track), "Noto Serif");
}

/// The outline controls (#5479) edit the shown track's style only: the width and colour stay greyed out while the
/// outline is off, a typed width and a dragged one each commit once, and the text of the captions is left alone.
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
    for key in ["outlineWidth", "outlineColor"] {
        let id = format!("{style_id}.{key}");
        let field = d.find_element(&id).unwrap_or_else(|| panic!("the track style has no {id} control"));
        assert_eq!(field["enabled"], false, "{id} is greyed out while the outline is off");
    }
    d.click(&format!("{style_id}.outline"));
    d.frames(3);
    let initial_width = d.track(track)["style"]["outline"].as_f64().unwrap();
    assert!(initial_width > 0.0, "turning the outline on gives it a width");
    assert_eq!(d.find_element(&format!("{style_id}.outlineWidth")).map(|f| f["enabled"].clone()), Some(json!(true)));

    // a typed width
    d.click(&format!("{style_id}.outlineWidth"));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": format!("{}", initial_width + 3.0)}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    let typed_width = d.track(track)["style"]["outline"].as_f64().unwrap();
    assert!(typed_width > initial_width, "the typed width {typed_width} is kept");

    // a dragged width: one undo step. The typed field keeps the keyboard, where a drag selects its text: focus
    // moves elsewhere first, as a user's click on another control would.
    d.click("text.captions.search");
    d.frames(2);
    let undo = d.app().session.history.undo.len();
    let [x, y, w, h] = d.expect_rect(&format!("{style_id}.outlineWidth"));
    let at = egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32);
    pointer_drag_path(&mut d, at, &[20.0, 45.0], 0, false);
    let style = d.track(track)["style"].clone();
    assert!(style["outline"].as_f64().unwrap() > typed_width, "releasing the drag keeps the chosen outline width");
    assert_eq!(d.app().session.history.undo.len(), undo + 1, "the drag is one undo step");

    // the colour, through the popover's picker in its RGB model
    d.click(&format!("{style_id}.outlineColor"));
    d.frames(3);
    {
        use egui_kittest::kittest::NodeT as _;
        let model = d
            .harness
            .query_all_by_role(Role::ComboBox)
            .find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Color model")))
            .map(|n| n.rect().center())
            .expect("the picker's colour model menu");
        d.ok("ui.click", json!({"x": model.x, "y": model.y}));
        d.frames(3);
        let rgb = d.harness.query_all_by_label("RGB").next().map(|n| n.rect().center()).expect("RGB in the colour model menu");
        d.ok("ui.click", json!({"x": rgb.x, "y": rgb.y}));
        d.frames(3);
        let red = d.harness.get_by_role_and_label(Role::SpinButton, "Red").rect().center();
        d.ok("ui.drag", json!({"from": {"x": red.x, "y": red.y}, "to": {"x": red.x + 120.0, "y": red.y}, "steps": 4}));
        d.frames(3);
    }
    let changed = d.track(track)["style"].clone();
    assert_ne!(changed["outlineColor"], style["outlineColor"], "the picker sets the outline colour");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    d.click(&format!("{style_id}.background"));
    d.frames(3);
    let no_box = d.track(track)["style"].clone();
    assert_eq!(no_box["background"], false);
    assert_eq!(no_box["outline"], changed["outline"]);
    assert_eq!(no_box["outlineColor"], changed["outlineColor"]);

    d.click(&format!("text.captions.{second}.text"));
    d.ok("ui.key", json!({"key": "End"}));
    d.ok("ui.type", json!({"text": " changed"}));
    d.click("text.captions.search");
    d.frames(3);
    let edited = d.track(track);
    let captions = edited["captions"].as_array().unwrap();
    assert_eq!(captions.iter().find(|c| c["id"] == first).unwrap()["text"], "First");
    assert_eq!(captions.iter().find(|c| c["id"] == second).unwrap()["text"], "Second changed");
    assert_eq!(edited["style"], no_box);
    d.click(&format!("{style_id}.outline"));
    d.frames(3);
    let off = d.track(track)["style"].clone();
    assert_eq!(off["outline"].as_f64(), Some(0.0));
    assert_eq!(off["outlineColor"], changed["outlineColor"], "turning the outline off keeps its colour");
    assert_eq!(off["background"], false);
    assert_eq!(d.track(other)["style"], other_style, "the other track's style is untouched");
}

/// A drag on the size, the outline width (#5479) or an offset (#2476) commits once, on release, the value where the
/// pointer ended, also when the pointer rested before the release; a drag back to its start and an Escaped drag change
/// nothing. No drag changes another setting of the style.
#[test]
fn caption_style_drags_commit_once_on_release() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "First"}));
    d.click("text.tab.Captions");
    d.click("text.captions.style.outline");
    // the two offsets differ, so a drag of one that also set the other would show
    d.exec("captions.setStyle", json!({"track": track, "offsetY": 0.25}));
    d.frames(3);
    for (id, key) in [
        ("text.captions.style.outlineWidth", "outline"),
        ("text.captions.style.size", "size"),
        ("text.captions.style.offsetX", "offsetX"),
        ("text.captions.style.offsetY", "offsetY"),
    ] {
        reveal_in_panel(&mut d, id);
        let value = |d: &mut Driver| d.track(track)["style"][key].as_f64().unwrap();
        let undo = |d: &mut Driver| d.app().session.history.undo.len();
        let [x, y, w, h] = d.expect_rect(id);
        let at = egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32);
        let mut expected = d.track(track)["style"].clone();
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
        let style = d.track(track)["style"].clone();
        expected[key] = style[key].clone();
        assert_eq!(style, expected, "{key}: the rest of the style stays as it was");
    }
}

/// #2476, #1364: a percentage typed key by key into an offset field moves the track's captions once, when the edit
/// ends, and leaves the other axis alone; the same percentage typed again is no edit, nor is typing ended by Escape. An
/// arrow key is one edit.
#[test]
fn a_typed_caption_offset_commits_once() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "First"}));
    d.click("text.tab.Captions");
    d.frames(3);
    // once, before the field has the focus: a focused number field takes the wheel this turns, which is an edit
    reveal_in_panel(&mut d, "text.captions.style.offsetY");
    let steps = d.app().session.history.undo.len();
    for pass in ["first", "second"] {
        d.click("text.captions.style.offsetY");
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        for key in ["-", "2", "5"] {
            d.ok("ui.type", json!({"text": key}));
            d.frames(2);
        }
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(3);
        let style = d.track(track)["style"].clone();
        assert_eq!((style["offsetX"].as_f64(), style["offsetY"].as_f64()), (Some(0.0), Some(-0.25)), "{pass} time typed");
        assert_eq!(d.app().session.history.undo.len(), steps + 1, "{pass} time typed");
    }
    let state = |d: &mut Driver| (d.track(track)["style"]["offsetY"].as_f64().unwrap(), d.app().session.history.undo.len());
    d.click("text.captions.style.offsetY");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "7"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert_eq!(state(&mut d), (-0.25, steps + 1), "Escape drops the typed value");
    d.click("text.captions.style.offsetY");
    d.ok("ui.key", json!({"key": "ArrowUp"}));
    d.frames(3);
    let (stepped, undo) = state(&mut d);
    assert!(stepped > -0.25, "an arrow key steps the offset: {stepped}");
    assert_eq!(undo, steps + 2, "an arrow key is one undo step");
}

/// A user scrubs one style field, then drags another back to its start and drags it again, pressing Escape mid-drag:
/// the drag is cancelled, as main's egui fields did (#5479), although the field scrubbed first has the keyboard focus.
#[test]
fn escape_cancels_a_scrub_after_another_field_was_scrubbed() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 0, "durationSeconds": 1, "text": "First"}));
    d.click("text.tab.Captions");
    d.click("text.captions.style.outline");
    d.frames(3);
    let at = |d: &mut Driver, id: &str| {
        let [x, y, w, h] = d.expect_rect(id);
        egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32)
    };
    let size = at(&mut d, "text.captions.style.size");
    pointer_drag_path(&mut d, size, &[20.0, 45.0], 3, false);
    let before = (d.track(track)["style"]["outline"].as_f64(), d.app().session.history.undo.len());
    let outline = at(&mut d, "text.captions.style.outlineWidth");
    pointer_drag_path(&mut d, outline, &[20.0, 45.0, 20.0, 0.0], 2, false);
    assert_eq!((d.track(track)["style"]["outline"].as_f64(), d.app().session.history.undo.len()), before, "a drag back to its start is no edit");
    pointer_drag_path(&mut d, outline, &[20.0, 45.0], 2, true);
    let after = (d.track(track)["style"]["outline"].as_f64(), d.app().session.history.undo.len());
    assert_eq!(after, before, "Escape cancels the outline drag after a size scrub");
}

/// The track style strip in a narrow Text panel (#3362 follow-up): the outline colour swatch stays inside the panel,
/// and the "Align" and "Position" captions stay on the row of their buttons. 760 pt at 2× gives a 237 pt panel; 640 pt
/// at 1× gives 199 pt, where the panel scrolls vertically; 1140 pt gives 357 pt, where the swatch also ran past the edge;
/// 1600 pt, the default window, gives 503 pt, where "Position" ended the line above its buttons. Each size runs with the
/// outline off (the swatch greyed out) and on, and each caption must stay the accessible name of its button group.
#[test]
fn caption_style_strip_keeps_its_groups_whole_in_a_narrow_panel() {
    let sizes = [(760.0, 2.0, 237.0), (640.0, 1.0, 199.0), (1140.0, 1.0, 357.0), (1600.0, 1.0, 503.0)];
    // the swatch is drawn greyed out while the outline is off, so its place must not depend on the outline
    for ((window, scale, expected), outline) in sizes.into_iter().flat_map(|size| [(size, false), (size, true)]) {
        let session = demo_session();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = build(builder().allow_missing_glyphs().with_size(egui::vec2(window, 980.0)).with_pixels_per_point(scale), app);
        let mut d = start(Driver { harness, tx });
        d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
        let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
        d.exec("captions.add", json!({"track": track, "seconds": 1.0, "text": "Hello"}));
        d.frames(2);
        d.click("text.tab.Captions");
        if outline {
            d.click("text.captions.style.outline");
        }
        d.frames(3);
        let on = if outline { "on" } else { "off" };

        let panel = d.expect_rect("panel.Text");
        assert!((panel[2] - expected).abs() < 2.0, "the Text panel is {} pt wide at a {window} pt window, not {expected}", panel[2]);
        let (left, right) = (panel[0], panel[0] + panel[2]);

        reveal_in_panel(&mut d, "text.captions.style.outlineColor");
        let swatch = d.expect_rect("text.captions.style.outlineColor");
        assert!(
            swatch[0] >= left && swatch[0] + swatch[2] <= right,
            "at {expected} pt with the outline {on} the outline colour swatch spans x {}–{}, past the panel's {left}–{right}",
            swatch[0],
            swatch[0] + swatch[2]
        );

        for (caption, first) in [("Align", "text.captions.style.align.left"), ("Position", "text.captions.style.anchor.top")] {
            reveal_in_panel(&mut d, first);
            // in the narrowest panel the middle of the panel is the caption list, which takes the scroll: scroll with
            // the pointer over the style strip, as a user would, until the buttons are inside the panel
            for _ in 0..20 {
                let b = d.expect_rect(first);
                if b[1] + b[3] <= panel[1] + panel[3] {
                    break;
                }
                let menu = d.expect_rect("text.captions.style.menu");
                d.ok("ui.scroll", json!({"x": menu[0] + menu[2] / 2.0, "y": menu[1] + menu[3] / 2.0, "dy": -40.0}));
                d.frames(3);
            }
            let button = d.expect_rect(first);
            assert!(
                button[1] + button[3] <= panel[1] + panel[3],
                "at {expected} pt with the outline {on} the {caption} buttons (bottom y {}) are still below the Text panel (bottom y {}) after scrolling",
                button[1] + button[3],
                panel[1] + panel[3]
            );
            let label = painted_texts(&d.harness)
                .into_iter()
                .filter(|t| t.galley.text() == caption)
                .map(|t| t.visual_bounding_rect())
                .find(|r| f64::from(r.center().x) >= left && f64::from(r.center().x) <= right)
                .unwrap_or_else(|| panic!("no {caption} caption painted in the Text panel at {expected} pt"));
            let cy = f64::from(label.center().y);
            assert!(
                cy >= button[1] && cy <= button[1] + button[3],
                "at {expected} pt the {caption} caption (y {cy}) is not on the row of its first button (y {}–{})",
                button[1],
                button[1] + button[3]
            );
            assert!(
                f64::from(label.max.x) <= button[0],
                "at {expected} pt the {caption} caption ends at x {} after its first button starts at x {}",
                label.max.x,
                button[0]
            );
            // the field around the buttons keeps the caption as the accessible name of the button group
            let group = d.harness.get_by_role_and_label(Role::RadioGroup, caption).rect();
            assert!(
                group.contains(egui_rect(button).center()),
                "at {expected} pt the {caption} radio group ({group:?}) does not hold its first button {button:?}"
            );
        }
    }
}
