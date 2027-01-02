//! Safe zones in the monitors, driven headless through the control channel: the switch is kept per
//! monitor in the preferences and leaves the project alone, the overlay sits at its shares of the
//! picture at any zoom and pan, a layout made for another picture shape is not drawn and says so,
//! and layouts from the data folder can be chosen, are remembered, and are missed when deleted.
//!
//! With `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` the tests also render the window and write
//! `safe-zones-*.png` there.

use std::path::{Path, PathBuf};

use crate::support::{Drive, Launch, builder, demo_session, driver, painted_rects, painted_texts, rect_of, save_snapshot, snapshot_dir, with_snapshots};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::Preferences;
use filmcraft_engine::safe_zones::{BUILT_IN_ID, FOLDER};
use filmcraft_ui_egui::panels::monitor_view;
use serde_json::{Value, json};

driver!(Driver);

/// A 1080 × 1920 sequence that holds one bright clip, so the overlay shows on a picture.
fn vertical_session() -> Session {
    let mut s = Session::default();
    let r = s.execute("file.newColorMatte", json!({"color": "#3366ff", "width": 1080, "height": 1920, "seconds": 2.0})).unwrap();
    s.execute("file.newSequenceFromClip", json!({"items": [r["item"]]})).unwrap();
    s
}

fn data_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("filmcraft-safe-zones-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(FOLDER)).unwrap();
    d
}

/// A 9:16 layout file whose free area is in the left half of the frame and whose one zone is the right half.
fn left_layout(id: &str, name: &str) -> String {
    json!({
        "schema": 1, "id": id, "name": name, "aspect": [9, 16],
        "free": {"x": 0.05, "y": 0.1, "w": 0.3, "h": 0.5},
        "shapes": [{"type": "rect", "x": 0.5, "y": 0, "w": 0.5, "h": 1, "label": "Right half"}]
    })
    .to_string()
}

impl Driver {
    fn vertical() -> Self {
        Self::open(vertical_session(), with_snapshots(builder()))
    }

    /// The demo project: a 16:9 sequence.
    fn wide() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    /// The vertical session as a start of the app finds it in the data folder `data`: its preferences and its
    /// safe zone files are read.
    fn vertical_in(data: &Path) -> Self {
        let mut session = vertical_session();
        session.prefs = Preferences::load(&data.join("preferences.json"));
        session.prefs_path = Some(data.join("preferences.json"));
        session.safe_zones.set_dir(data);
        Self::open(session, builder())
    }

    /// Run a `view.*` command with parameters, as the menus do.
    fn view(&mut self, id: &str, params: Value) -> Value {
        let r = self.ok("ui.menu.invoke", json!({"id": id, "params": params}));
        self.frames(3);
        r
    }

    /// The error a `view.*` command answers.
    fn view_error(&mut self, id: &str, params: Value) -> String {
        let v = self.call("ui.menu.invoke", json!({"id": id, "params": params}));
        assert_eq!(v["ok"], json!(false), "{id} {params} was accepted: {v}");
        self.frames(2);
        v["error"].as_str().unwrap_or_default().to_string()
    }

    fn pref(&mut self, key: &str) -> Value {
        self.exec("prefs.get", json!({"key": key}))
    }

    fn status(&mut self) -> String {
        self.app().ui.status.clone()
    }

    /// The working layouts, as `safeZones.list` gives them.
    fn layouts(&mut self) -> Vec<Value> {
        self.exec("safeZones.list", json!({}))["layouts"].as_array().unwrap().iter().filter(|l| l["error"].is_null()).cloned().collect()
    }

    fn built_in(&mut self) -> Value {
        self.layouts().into_iter().find(|l| l["builtIn"] == json!(true)).expect("the built-in layout is listed")
    }

    /// The overlay's elements in the Program monitor: (id, label, rect).
    fn overlay(&mut self) -> Vec<(String, String, [f64; 4])> {
        self.elements("program.safeZone")
            .iter()
            .map(|e| (e["id"].as_str().unwrap().to_string(), e["label"].as_str().unwrap_or_default().to_string(), rect_of(e)))
            .collect()
    }

    /// The rect of the zone with this label.
    fn zone(&mut self, label: &str) -> [f64; 4] {
        let all = self.overlay();
        all.iter().find(|(id, l, _)| id.starts_with("program.safeZone.zone.") && l == label).unwrap_or_else(|| panic!("no zone labelled {label}: {all:?}")).2
    }

    /// What does not change when the overlay is switched: the dirty flag, the revision and the undo steps.
    fn project_state(&mut self) -> (bool, u64, usize) {
        let s = &self.app().session;
        (s.is_dirty(), s.revision, s.history.undo.len())
    }

    /// When pictures are asked for: let the frame workers deliver, then write the window into `file`.
    fn picture(&mut self, file: &str) {
        if snapshot_dir().is_none() {
            return;
        }
        for _ in 0..8 {
            self.frames(3);
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        save_snapshot(self, 2, file);
    }
}

/// `inner` lies inside `outer`, with `slack` points to spare for rounding.
fn inside(inner: [f64; 4], outer: [f64; 4], slack: f64) -> bool {
    inner[0] >= outer[0] - slack
        && inner[1] >= outer[1] - slack
        && inner[0] + inner[2] <= outer[0] + outer[2] + slack
        && inner[1] + inner[3] <= outer[1] + outer[3] + slack
}

/// The place of `part` in `whole` as shares of its size: (left, top, width, height).
fn shares(part: [f64; 4], whole: [f64; 4]) -> [f64; 4] {
    [(part[0] - whole[0]) / whole[2], (part[1] - whole[1]) / whole[3], part[2] / whole[2], part[3] / whole[3]]
}

#[test]
fn the_safe_zone_switch_is_kept_per_monitor_and_leaves_the_project_alone() {
    let mut d = Driver::vertical();
    let built_in = d.built_in();
    let name = built_in["name"].as_str().unwrap().to_string();
    let before = d.project_state();
    assert_eq!((d.pref("guides.safeZone.program"), d.pref("guides.safeZone.source")), (json!(false), json!(false)), "off at first start");
    assert_eq!(monitor_view::checked(d.app(), "view.safeZone"), Some(false));

    let r = d.view("view.safeZone", json!({"monitor": "program"}));
    assert_eq!((&r["monitor"], &r["safeZone"], &r["fits"]), (&json!("program"), &json!(true), &json!(true)), "{r}");
    assert_eq!((&r["layout"], &r["name"]), (&built_in["id"], &built_in["name"]), "{r}");
    assert_eq!((d.pref("guides.safeZone.program"), d.pref("guides.safeZone.source")), (json!(true), json!(false)));
    assert_eq!(monitor_view::checked(d.app(), "view.safeZone"), Some(true), "the menu row is checked");
    let said_on = d.status();
    assert!(said_on.contains(&name), "the status bar names the layout: {said_on}");
    assert_eq!(d.project_state(), before, "the project is as it was");

    let r = d.view("view.safeZone", json!({"monitor": "program"}));
    assert_eq!(r["safeZone"], json!(false), "{r}");
    assert_eq!(d.pref("guides.safeZone.program"), json!(false));
    let said_off = d.status();
    assert!(!said_off.is_empty() && said_off != said_on, "the status bar says it is off: {said_off}");

    // the Source monitor has its own switch; it shows no clip here, and the answer says so
    let r = d.view("view.safeZone", json!({"monitor": "source", "enabled": true}));
    assert_eq!((&r["monitor"], &r["safeZone"], &r["fits"]), (&json!("source"), &json!(true), &json!(false)), "{r}");
    assert!(r["note"].as_str().is_some_and(|n| !n.is_empty()) && d.status().contains(&name), "{r}; status: {}", d.status());
    assert_eq!((d.pref("guides.safeZone.program"), d.pref("guides.safeZone.source")), (json!(false), json!(true)));
    // `enabled` sets, it does not toggle
    let r = d.view("view.safeZone", json!({"monitor": "source", "enabled": true}));
    assert_eq!(r["safeZone"], json!(true));
    assert_eq!(d.project_state(), before, "the project is as it was");
}

#[test]
fn a_layout_for_another_picture_shape_says_so() {
    let mut d = Driver::wide();
    let name = d.built_in()["name"].as_str().unwrap().to_string();
    let r = d.view("view.safeZone", json!({"monitor": "program"}));
    assert_eq!((&r["safeZone"], &r["fits"]), (&json!(true), &json!(false)), "the switch stays on: {r}");
    let note = r["note"].as_str().expect("a note");
    let (width, height) = {
        let q = d.app().session.active_sequence().unwrap();
        (q.settings.width.to_string(), q.settings.height.to_string())
    };
    assert!(note.contains(&name) && note.contains(&width) && note.contains(&height), "the note names the layout and the picture's size: {note}");
    assert!(note.contains("9:16"), "the note names the shape the layout is made for: {note}");
    assert!(d.status().contains(&name), "status: {}", d.status());
    assert_eq!(d.pref("guides.safeZone.program"), json!(true));
}

#[test]
fn the_safe_zone_overlay_shows_and_hides_from_the_view_menu() {
    let mut d = Driver::vertical();
    let picture = d.expect_rect("program.picture");
    assert!(picture[3] > picture[2] * 1.5, "the premise: the picture is vertical: {picture:?}");
    assert!(d.overlay().is_empty(), "nothing is drawn while the switch is off");
    assert!(!painted_texts(&d.harness).iter().any(|t| t.galley.text() == "Free area"));

    d.view("view.safeZone", json!({"monitor": "program"}));
    let picture = d.expect_rect("program.picture");
    let all = d.expect_rect("program.safeZone");
    for k in 0..4 {
        assert!((all[k] - picture[k]).abs() <= 1.5, "the overlay covers the picture: {all:?} against {picture:?}");
    }
    let name = d.built_in()["name"].as_str().unwrap().to_string();
    assert!(d.find_element("program.safeZone").unwrap()["label"].as_str().unwrap().contains(&name), "the overlay's node names the layout");
    let free = d.expect_rect("program.safeZone.free");
    assert!(inside(free, picture, 0.0), "{free:?} in {picture:?}");
    assert!(free[0] > picture[0] + 1.0 && free[1] > picture[1] + 1.0, "the free area stands clear of the picture's left and top edges");
    assert!(free[0] + free[2] < picture[0] + picture[2] - 1.0 && free[1] + free[3] < picture[1] + picture[3] - 1.0, "and of its right and bottom edges");
    let (buttons, top) = (d.zone("Buttons"), d.zone("Top bar"));
    assert!(buttons[0] >= free[0] + free[2] - 0.5, "the buttons start right of the free area: {buttons:?}, {free:?}");
    assert!(top[1] + top[3] <= free[1] + 0.5, "the top bar ends above the free area: {top:?}, {free:?}");
    for (id, _, rect) in d.overlay() {
        assert!(inside(rect, picture, 1.5), "{id} reaches outside the picture: {rect:?}");
    }
    let texts: Vec<String> = painted_texts(&d.harness).iter().map(|t| t.galley.text().to_string()).collect();
    for label in ["Free area", "Top bar"] {
        assert!(texts.iter().any(|t| t == label), "the label {label} is drawn: {texts:?}");
    }
    // a label is drawn inside its own shape, or not at all when the shape is too small to hold it
    // (the narrow Buttons column at Fit); its access node keeps it either way
    for (label, zone) in [("Free area", free), ("Top bar", top), ("Buttons", buttons)] {
        for t in painted_texts(&d.harness).iter().filter(|t| t.galley.text() == label) {
            let r = t.visual_bounding_rect();
            let r = [f64::from(r.min.x), f64::from(r.min.y), f64::from(r.width()), f64::from(r.height())];
            assert!(inside(r, zone, 0.5), "the label {label} {r:?} stays in its shape {zone:?}");
        }
    }
    d.picture("safe-zones-vertical.png");

    d.view("view.safeZone", json!({"monitor": "program"}));
    assert!(d.overlay().is_empty(), "the overlay is gone: {:?}", d.overlay());
    assert!(!painted_texts(&d.harness).iter().any(|t| t.galley.text() == "Free area"));
}

#[test]
fn the_safe_zone_overlay_follows_zoom_and_pan() {
    let mut d = Driver::vertical();
    d.view("view.safeZone", json!({"monitor": "program"}));
    let fit_picture = d.expect_rect("program.picture");
    let fit_free = d.expect_rect("program.safeZone.free");
    let fit_shares = shares(fit_free, fit_picture);
    let centre = |r: [f64; 4]| [r[0] + r[2] / 2.0, r[1] + r[3] / 2.0];

    // `program.picture` is the part of the picture the viewer shows: below Fit it is the whole picture
    d.view("view.magnification.10", json!({"monitor": "program"}));
    let picture = d.expect_rect("program.picture");
    assert!(picture[2] < fit_picture[2] - 1.0, "the premise: the zoom changed the picture: {fit_picture:?} → {picture:?}");
    let whole = d.expect_rect("program.safeZone");
    for k in 0..4 {
        assert!((whole[k] - picture[k]).abs() <= 1.5, "the overlay covers the zoomed picture: {whole:?} against {picture:?}");
    }
    let free = d.expect_rect("program.safeZone.free");
    let scale = picture[2] / fit_picture[2];
    assert!((free[2] / fit_free[2] - scale).abs() < 0.01, "the free area scales with the picture: {fit_free:?} → {free:?}");
    let now = shares(free, picture);
    for k in 0..4 {
        assert!((now[k] - fit_shares[k]).abs() < 0.01, "the free area keeps its place in the picture: {fit_shares:?} → {now:?}");
    }

    // past the viewer: the overlay spans the whole picture, of which the viewer shows a part
    d.view("view.magnification.200", json!({"monitor": "program"}));
    let shown = d.expect_rect("program.picture");
    let whole = d.expect_rect("program.safeZone");
    assert!(whole[2] > shown[2] + 1.0 && whole[3] > shown[3] + 1.0, "the premise: the picture is larger than the viewer: {whole:?}, {shown:?}");
    assert!(inside(shown, whole, 1.5), "the viewer shows a part of the overlay's picture: {shown:?} in {whole:?}");
    assert!((whole[2] / whole[3] - 9.0 / 16.0).abs() < 0.01, "the overlay keeps the picture's shape: {whole:?}");
    assert!((whole[2] / picture[2] - 20.0).abs() < 0.2, "200 % is twenty times 10 %: {whole:?} against {picture:?}");
    let free = d.expect_rect("program.safeZone.free");
    assert!(free[2] > fit_free[2], "a larger picture has a larger free area: {fit_free:?} → {free:?}");

    // a pan moves the picture under the viewer (the view state says by how much); the overlay moves with it
    let pan_before = d.app().ui.program.pan;
    d.ok("ui.set", json!({"program": {"pan": [pan_before[0] + 40.0, pan_before[1]]}}));
    d.frames(3);
    let pan = d.app().ui.program.pan;
    assert!((pan[0] - pan_before[0]).abs() > 1.0, "the premise: the pan was taken: {pan_before:?} → {pan:?}");
    let (moved, shown_now) = (d.expect_rect("program.safeZone"), d.expect_rect("program.picture"));
    assert!((shown_now[0] - shown[0]).abs() < 1.0, "the premise: the viewer stayed where it was: {shown:?} → {shown_now:?}");
    let step = centre(moved)[0] - centre(whole)[0];
    assert!((step - f64::from(pan[0] - pan_before[0])).abs() < 1.5, "the overlay moved as far as the picture: {step} against {pan_before:?} → {pan:?}");
    let free = d.expect_rect("program.safeZone.free");
    let now = shares(free, moved);
    for k in 0..4 {
        assert!((now[k] - fit_shares[k]).abs() < 0.01, "the free area keeps its place in the picture: {fit_shares:?} → {now:?}");
    }
    d.picture("safe-zones-zoomed.png");
}

#[test]
fn a_layout_for_another_picture_shape_is_not_drawn_and_says_so() {
    let mut d = Driver::wide();
    d.view("view.safeZone", json!({"monitor": "program"}));
    let ids: Vec<String> = d.overlay().into_iter().map(|(id, ..)| id).collect();
    assert!(!ids.iter().any(|id| id == "program.safeZone.free" || id.starts_with("program.safeZone.zone.")), "no stretched layout: {ids:?}");
    let (note, picture) = (d.expect_rect("program.safeZone.note"), d.expect_rect("program.picture"));
    assert!(note[2] > 1.0 && note[3] > 1.0 && inside(note, picture, 1.0), "the note is in the picture: {note:?} in {picture:?}");
    let label = d.find_element("program.safeZone.note").unwrap()["label"].as_str().unwrap().to_string();
    assert!(label.contains("9:16"), "the note's node reads the reason: {label}");
    d.picture("safe-zones-mismatch.png");
}

#[test]
fn the_safe_zone_overlay_asks_for_no_other_frame() {
    let mut d = Driver::vertical();
    for _ in 0..600 {
        if d.harness.state().program_picture().is_some() {
            break;
        }
        d.frames(1);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let before = d.harness.state().program_picture();
    assert!(before.is_some(), "the premise: the Program monitor shows a frame");
    d.view("view.safeZone", json!({"monitor": "program"}));
    d.frames(10);
    assert!(d.has("program.safeZone.free"), "the overlay is on");
    assert_eq!(d.harness.state().program_picture(), before, "the same frame is shown");
}

#[test]
fn a_layout_from_the_folder_can_be_chosen_and_is_remembered() {
    let data = data_dir("choose");
    let file = data.join(FOLDER).join("left.json");
    std::fs::write(&file, left_layout("test.left", "Test Layout")).unwrap();
    {
        let mut d = Driver::vertical_in(&data);
        let r = d.view("view.safeZone.choose", json!({"monitor": "program", "layout": "test.left"}));
        assert_eq!((&r["safeZone"], &r["layout"], &r["name"], &r["fits"]), (&json!(true), &json!("test.left"), &json!("Test Layout"), &json!(true)), "{r}");
        assert!(d.status().contains("Test Layout"), "status: {}", d.status());
        let (free, picture) = (d.expect_rect("program.safeZone.free"), d.expect_rect("program.picture"));
        assert!(free[0] + free[2] / 2.0 < picture[0] + picture[2] / 2.0, "this layout's free area is in the left half: {free:?} in {picture:?}");
        let right = d.zone("Right half");
        assert!(right[0] >= picture[0] + picture[2] / 2.0 - 1.0, "its zone is the right half: {right:?}");
        assert_eq!(d.pref("guides.safeZone.layout"), json!("test.left"));
        assert!(data.join("preferences.json").is_file(), "the choice is written to the preferences file");
    }
    // a new start on the same data folder draws it again without any command
    let mut d = Driver::vertical_in(&data);
    d.frames(3);
    let (free, picture) = (d.expect_rect("program.safeZone.free"), d.expect_rect("program.picture"));
    assert!(free[0] + free[2] / 2.0 < picture[0] + picture[2] / 2.0, "{free:?} in {picture:?}");
    assert!(d.find_element("program.safeZone").unwrap()["label"].as_str().unwrap().contains("Test Layout"));

    // the file is deleted: after a reload nothing is drawn, a note says which layout is missing, and no other is taken
    std::fs::remove_file(&file).unwrap();
    let r = d.view("view.safeZone.reload", json!({}));
    assert!(r["layouts"].as_array().unwrap().iter().all(|l| l["id"] != json!("test.left")), "{r}");
    let ids: Vec<String> = d.overlay().into_iter().map(|(id, ..)| id).collect();
    assert!(!ids.iter().any(|id| id == "program.safeZone.free" || id.starts_with("program.safeZone.zone.")), "nothing is drawn: {ids:?}");
    let label = d.find_element("program.safeZone.note").expect("a note in the picture")["label"].as_str().unwrap().to_string();
    assert!(label.contains("test.left"), "the note names the missing layout: {label}");
    assert_eq!(d.pref("guides.safeZone.layout"), json!("test.left"), "no silent switch to another layout");
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn next_layout_goes_round_and_unknown_layouts_are_refused() {
    let data = data_dir("next");
    std::fs::write(data.join(FOLDER).join("a.json"), left_layout("test.a", "Layout A")).unwrap();
    std::fs::write(data.join(FOLDER).join("b.json"), left_layout("test.b", "Layout B")).unwrap();
    std::fs::write(data.join(FOLDER).join("c-broken.json"), "{").unwrap();
    let mut d = Driver::vertical_in(&data);
    let ids: Vec<Value> = d.layouts().iter().map(|l| l["id"].clone()).collect();
    assert_eq!(ids.len(), 3, "the built-in layout and two files: {ids:?}");
    assert_eq!(ids[0], json!(BUILT_IN_ID));

    // off: the first Next switches the overlay on and keeps the chosen layout
    let r = d.view("view.safeZone.next", json!({"monitor": "program"}));
    assert_eq!((&r["safeZone"], &r["layout"]), (&json!(true), &ids[0]), "{r}");
    // on: as many Next as there are layouts visit each once and end on the first
    let mut visited = Vec::new();
    for _ in 0..ids.len() {
        let r = d.view("view.safeZone.next", json!({"monitor": "program"}));
        assert_eq!(r["safeZone"], json!(true));
        assert_eq!(d.pref("guides.safeZone.layout"), r["layout"]);
        visited.push(r["layout"].clone());
    }
    assert_eq!(visited.last(), Some(&ids[0]), "the round ends where it began: {visited:?}");
    let mut sorted: Vec<String> = visited.iter().map(|v| v.to_string()).collect();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "each layout once: {visited:?}");
    let reload = d.view("view.safeZone.reload", json!({}));
    assert_eq!(reload["layouts"].as_array().unwrap().len(), 4, "{reload}");
    assert!(d.status().contains('3') && d.status().contains('1'), "the status bar counts the layouts and the bad file: {}", d.status());

    let error = d.view_error("view.safeZone.choose", json!({"monitor": "program", "layout": "nope"}));
    assert!(error.contains("nope"), "{error}");
    assert_eq!(d.pref("guides.safeZone.layout"), ids[0], "a refused choice changes nothing");
    let error = d.view_error("view.safeZone.choose", json!({"monitor": "program"}));
    assert!(error.contains("layout"), "{error}");

    // the wrench menu has the same rows, one per working layout, and the chosen one is checked
    d.ok("ui.click", json!({"id": "program.settings"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "program.settings.safeZone"}));
    d.frames(3);
    for row in ["show", "next", "reload", "choose.test.a", "choose.test.b", &format!("choose.{BUILT_IN_ID}")] {
        assert!(d.has(&format!("program.settings.safeZone.{row}")), "the row {row}: {:?}", d.ids("program.settings.safeZone"));
    }
    d.ok("ui.click", json!({"id": "program.settings.safeZone.choose.test.b"}));
    d.frames(3);
    assert_eq!(d.pref("guides.safeZone.layout"), json!("test.b"), "a row of the wrench menu chooses its layout");
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn strength_changes_the_fill_and_refuses_values_out_of_range() {
    let mut d = Driver::vertical();
    d.view("view.safeZone", json!({"monitor": "program"}));
    // the fill of the Top bar: the rectangle painted at the place of its access node
    let fill_alpha = |d: &mut Driver| -> u8 {
        let top = d.zone("Top bar");
        let fills: Vec<u8> = painted_rects(&d.harness)
            .iter()
            .filter(|(r, _)| r.fill.a() > 0 && (f64::from(r.rect.min.x) - top[0]).abs() < 1.0 && (f64::from(r.rect.min.y) - top[1]).abs() < 1.0)
            .filter(|(r, _)| (f64::from(r.rect.width()) - top[2]).abs() < 1.0 && (f64::from(r.rect.height()) - top[3]).abs() < 1.0)
            .map(|(r, _)| r.fill.a())
            .collect();
        *fills.first().unwrap_or_else(|| panic!("no fill painted for the Top bar at {top:?}"))
    };
    let r = d.view("view.safeZone.strength", json!({"percent": 20}));
    assert_eq!(r["strength"], json!(20));
    let light = fill_alpha(&mut d);
    d.view("view.safeZone.strength", json!({"percent": 80}));
    let strong = fill_alpha(&mut d);
    assert!(strong > light, "a stronger fill is more opaque: {light} → {strong}");
    assert_eq!(d.pref("guides.safeZone.strength"), json!(80));
    for bad in [json!(5), json!(101), json!("strong"), Value::Null] {
        let error = d.view_error("view.safeZone.strength", json!({"percent": bad}));
        assert!(error.contains("percent"), "{bad}: {error}");
        assert_eq!(d.pref("guides.safeZone.strength"), json!(80), "{bad} changed the strength");
    }
}

/// Whether a polite live region holds a node whose name contains `text`.
fn announced(d: &Driver, text: &str) -> bool {
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    let live = By::new().predicate(|n| n.live() == egui::accesskit::Live::Polite);
    d.harness.query_all(live).any(|region| {
        let mut stack = vec![region];
        while let Some(node) = stack.pop() {
            if node.accesskit_node().label().is_some_and(|label| label.contains(text)) {
                return true;
            }
            stack.extend(node.children());
        }
        false
    })
}

#[test]
fn the_safe_zone_overlay_is_left_out_of_the_full_screen_view() {
    let mut d = Driver::vertical();
    d.view("view.safeZone", json!({"monitor": "program"}));
    assert!(d.has("program.safeZone.free"), "the premise: the overlay is on in the monitor");
    d.ok("ui.menu.invoke", json!({"id": "view.fullScreenProgram"}));
    d.frames(3);
    assert!(d.harness.state().ui.fullscreen_program, "the premise: the full-screen view is shown");
    assert!(d.has("program.picture"), "the premise: the full-screen view shows the picture");
    assert!(d.overlay().is_empty(), "the full-screen view shows the finished picture only: {:?}", d.overlay());
    assert!(!painted_texts(&d.harness).iter().any(|t| t.galley.text() == "Free area"), "no label is painted over it");
    assert_eq!(d.pref("guides.safeZone.program"), json!(true), "the switch itself stays on");
    d.ok("ui.menu.invoke", json!({"id": "view.fullScreenProgram"}));
    d.frames(3);
    assert!(d.has("program.safeZone.free"), "back in the monitor, the overlay is drawn again");
}

#[test]
fn with_the_status_bar_hidden_a_screen_reader_still_hears_what_changed() {
    let mut d = Driver::vertical();
    let name = d.built_in()["name"].as_str().unwrap().to_string();
    d.ok("ui.set", json!({"showStatusBar": false}));
    d.frames(2);
    assert!(!d.app().ui.show_status_bar, "the premise: the status bar is hidden");
    assert!(!announced(&d, "Safe zones on"), "the premise: nothing is said yet");
    // read in the frame that ran the command: a live region holds a one-time text for a quarter of a second,
    // and each step of the test harness is a quarter of a second
    let said = |d: &mut Driver, text: &str| {
        let v = d.call("ui.menu.invoke", json!({"id": "view.safeZone", "params": {"monitor": "program"}}));
        assert_eq!(v["ok"], json!(true), "{v}");
        announced(d, text)
    };
    assert!(said(&mut d, &format!("Safe zones on: {name}")), "switching on is said in a live region");
    assert!(said(&mut d, "Safe zones off"), "and switching off");
}

#[test]
fn the_safe_zone_menu_rows_say_their_role_and_state() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    fn node(d: &Driver, key: &str) -> (Role, Option<Toggled>, String) {
        let n = d.harness.get(By::new().predicate(|n| n.author_id() == Some(key)));
        let a = n.accesskit_node();
        (a.role(), a.toggled(), a.label().unwrap_or_default().to_string())
    }
    let mut d = Driver::vertical();
    let open = |d: &mut Driver| {
        d.ok("ui.click", json!({"id": "program.settings"}));
        d.frames(2);
        d.ok("ui.click", json!({"id": "program.settings.safeZone"}));
        d.frames(3);
    };
    open(&mut d);
    let (role, toggled, label) = node(&d, "program.settings.safeZone.show");
    assert!(label.starts_with("Show Safe Zones"), "the switch row is named by its label: {label}");
    assert_eq!((role, toggled), (Role::MenuItemCheckBox, Some(Toggled::False)), "the switch row is a check box, off");
    for (key, visible) in [("next", "Next Safe Zone Layout"), ("reload", "Reload Safe Zone Files")] {
        let (role, toggled, label) = node(&d, &format!("program.settings.safeZone.{key}"));
        assert!(label.starts_with(visible), "{key} is named by its label: {label}");
        assert_eq!((role, toggled), (Role::MenuItem, None), "{key} runs an action: it has no checked state to read out");
    }
    let (_, toggled, label) = node(&d, &format!("program.settings.safeZone.choose.{BUILT_IN_ID}"));
    assert!(label.starts_with(d.built_in()["name"].as_str().unwrap()), "a layout row is named by the layout: {label}");
    assert_eq!(toggled, Some(Toggled::True), "the chosen layout's row is checked");
    d.picture("safe-zones-menu.png");

    d.ok("ui.key", json!({"key": "Escape"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    d.view("view.safeZone", json!({"monitor": "program"}));
    open(&mut d);
    assert_eq!(node(&d, "program.settings.safeZone.show").1, Some(Toggled::True), "the switch row reads on once it is on");
}

#[test]
fn labels_that_would_cover_each_other_are_not_both_drawn() {
    // three labelled shapes whose top start corners meet: the free area and two outlines around it
    let data = data_dir("crowded");
    let crowded = json!({
        "schema": 1, "id": "test.crowded", "name": "Crowded", "aspect": [9, 16],
        "free": {"x": 0.1, "y": 0.1, "w": 0.5, "h": 0.5},
        "shapes": [
            {"type": "rect", "x": 0.1, "y": 0.1, "w": 0.6, "h": 0.6, "fill": false, "label": "Inner box"},
            {"type": "rect", "x": 0.1, "y": 0.1, "w": 0.7, "h": 0.7, "fill": false, "label": "Outer box"}
        ]
    });
    std::fs::write(data.join(FOLDER).join("crowded.json"), crowded.to_string()).unwrap();
    let mut d = Driver::vertical_in(&data);
    let r = d.view("view.safeZone.choose", json!({"monitor": "program", "layout": "test.crowded"}));
    assert_eq!(r["fits"], json!(true), "the premise: the layout is drawn: {r}");
    let labels = ["Free area", "Inner box", "Outer box"];
    let drawn: Vec<(String, egui::Rect)> = painted_texts(&d.harness)
        .iter()
        .filter(|t| labels.contains(&t.galley.text()))
        .map(|t| (t.galley.text().to_string(), t.visual_bounding_rect()))
        .collect();
    assert!(drawn.iter().any(|(text, _)| text == "Free area"), "the free area keeps its label: {drawn:?}");
    for (n, (a, ra)) in drawn.iter().enumerate() {
        for (b, rb) in drawn.iter().skip(n + 1) {
            let both = ra.intersect(*rb);
            assert!(both.width() <= 0.0 || both.height() <= 0.0, "the labels {a} {ra:?} and {b} {rb:?} cover each other");
        }
    }
    // a label left out on screen is still read: every labelled shape keeps its access node
    for label in ["Inner box", "Outer box"] {
        d.zone(label);
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// A whole number of percent is taken as a float too (50.0), as the preference itself takes it: clients often send
/// every number as a float. A number with a fraction is still refused.
#[test]
fn strength_takes_a_whole_number_sent_as_a_float() {
    let mut d = Driver::vertical();
    d.view("view.safeZone", json!({"monitor": "program"}));
    let r = d.view("view.safeZone.strength", json!({"percent": 50.0}));
    assert_eq!(r["strength"], json!(50));
    assert_eq!(d.pref("guides.safeZone.strength"), json!(50));
    let error = d.view_error("view.safeZone.strength", json!({"percent": 50.5}));
    assert!(error.contains("percent"), "{error}");
    assert_eq!(d.pref("guides.safeZone.strength"), json!(50), "50.5 changed the strength");
}

/// The label of a line is drawn inside the picture: under a line at the top edge, and moved in from the end edge. Above
/// that line it would be outside the picture, where nothing of the overlay is drawn.
#[test]
fn the_label_of_a_line_at_the_edge_stays_in_the_picture() {
    let data = data_dir("edge-lines");
    let lines = json!({
        "schema": 1, "id": "test.lines", "name": "Lines", "aspect": [9, 16],
        "free": {"x": 0.3, "y": 0.3, "w": 0.4, "h": 0.4},
        "shapes": [
            {"type": "line", "x1": 0, "y1": 0, "x2": 1, "y2": 0, "label": "Notch"},
            {"type": "line", "x1": 1, "y1": 0.5, "x2": 1, "y2": 1, "label": "Edge"}
        ]
    });
    std::fs::write(data.join(FOLDER).join("lines.json"), lines.to_string()).unwrap();
    let mut d = Driver::vertical_in(&data);
    let r = d.view("view.safeZone.choose", json!({"monitor": "program", "layout": "test.lines"}));
    assert_eq!(r["fits"], json!(true), "the premise: the layout is drawn: {r}");
    let picture = d.expect_rect("program.picture");
    for label in ["Notch", "Edge"] {
        let drawn: Vec<egui::Rect> = painted_texts(&d.harness).iter().filter(|t| t.galley.text() == label).map(|t| t.visual_bounding_rect()).collect();
        assert!(!drawn.is_empty(), "the label {label} is drawn");
        for r in drawn {
            let r = [f64::from(r.min.x), f64::from(r.min.y), f64::from(r.width()), f64::from(r.height())];
            assert!(inside(r, picture, 0.5), "the label {label} {r:?} is in the picture {picture:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&data);
}

/// Every closed outline drawn in the last frame as a path: its points.
fn painted_outlines(d: &Driver) -> Vec<Vec<egui::Pos2>> {
    fn walk(s: &egui::Shape, out: &mut Vec<Vec<egui::Pos2>>) {
        match s {
            egui::Shape::Path(p) if p.closed => out.push(p.points.clone()),
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    d.harness.output().shapes.iter().for_each(|c| walk(&c.shape, &mut out));
    out
}

/// A rounded rectangle keeps the corner its file gives it on a large picture too: a quarter of the picture's width is
/// a corner of a quarter of the picture's width, also where that is more than the 255 points a plain rectangle's corner
/// can have.
#[test]
fn a_large_round_corner_is_drawn_as_large_as_its_file_says() {
    let data = data_dir("round");
    let round = json!({
        "schema": 1, "id": "test.round", "name": "Round", "aspect": [9, 16],
        "free": {"x": 0.3, "y": 0.3, "w": 0.4, "h": 0.4},
        "shapes": [{"type": "roundRect", "x": 0.1, "y": 0.1, "w": 0.8, "h": 0.8, "radius": 0.25, "fill": false, "label": "Round"}]
    });
    std::fs::write(data.join(FOLDER).join("round.json"), round.to_string()).unwrap();
    let mut d = Driver::vertical_in(&data);
    let r = d.view("view.safeZone.choose", json!({"monitor": "program", "layout": "test.round"}));
    assert_eq!(r["fits"], json!(true), "the premise: the layout is drawn: {r}");
    d.view("view.magnification.200", json!({"monitor": "program"}));
    let whole = d.expect_rect("program.safeZone");
    let corner = whole[2] * 0.25;
    assert!(corner > 300.0, "the premise: the corner is larger than a plain rectangle's can be: {corner} of {whole:?}");
    let zone = d.zone("Round");
    // the outline's own points: the ones on its top edge begin a corner's width in from its start edge
    let outlines: Vec<Vec<egui::Pos2>> = painted_outlines(&d)
        .into_iter()
        .filter(|points| {
            let bounds = egui::Rect::from_points(points);
            (f64::from(bounds.width()) - zone[2]).abs() < 4.0 && (f64::from(bounds.height()) - zone[3]).abs() < 4.0
        })
        .collect();
    assert!(!outlines.is_empty(), "the rounded rectangle is drawn with its own outline");
    for points in outlines {
        let bounds = egui::Rect::from_points(&points);
        let top_start = points.iter().filter(|p| (p.y - bounds.min.y).abs() < 0.5).map(|p| p.x).fold(f32::INFINITY, f32::min);
        let drawn = f64::from(top_start - bounds.min.x);
        assert!((drawn - corner).abs() < corner * 0.05, "the corner is {drawn} points wide, the file says {corner}");
    }
    let _ = std::fs::remove_dir_all(&data);
}
