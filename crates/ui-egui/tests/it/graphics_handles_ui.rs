//! Headless UI tests of the handles of graphic layers in the Program monitor: point text scales
//! about its anchor point, a paragraph-text box is resized, a shape's Size follows the handle
//! while its opposite side and anchor point stay (docs/graphics.md).
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and save PNGs there.

use std::sync::mpsc::channel;

use crate::support::{Drive, builder, demo_session, driver, save_shot, start, step, with_shots};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver! {
    Driver {};
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            // the control channel's clicks and keys enter through the input hook
            step(&mut self.harness, |_| {});
        }
    }
}

impl Driver {
    fn new() -> Self {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
        let harness = with_shots(builder().allow_missing_glyphs().with_step_dt(1.0 / 60.0)).build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        start(Driver { harness, tx })
    }

    fn shot(&mut self, name: &str) {
        save_shot(self, 8, &format!("{name}.png"));
    }

    /// Start point-text editing on the Program picture and return its clip id.
    fn start_point_text(&mut self) -> u64 {
        self.ok("ui.set", json!({"tool": "Type"}));
        self.frames(3);
        let pic = self.rect("program.picture");
        self.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.2}));
        self.frames(3);
        self.exec("graphics.list", json!({}))["clip"].as_u64().unwrap()
    }
}

/// The text editor's caret and anchor.
fn caret(d: &Driver) -> (usize, usize) {
    d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.caret, e.anchor)).expect("a text layer is being edited")
}

impl Driver {
    fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
}

impl Driver {
    fn select(&mut self, clip: u64) -> String {
        self.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
        self.ok("ui.set", json!({"tool": "Selection"}));
        self.frames(4);
        format!("program.layer.{clip}.0.")
    }

    /// A selected point-text layer and the prefix of its canvas parts.
    fn point_text(&mut self) -> (u64, String) {
        let r = self.exec("graphics.newText", json!({"text": "Title", "position": [600, 500], "size": 120}));
        let clip = r["clip"].as_u64().unwrap();
        (clip, self.select(clip))
    }

    fn paragraph_text(&mut self) -> (u64, String) {
        let r = self.exec("graphics.newText", json!({"text": FOX, "position": [500, 300], "box": [700, 500], "size": 80}));
        let clip = r["clip"].as_u64().unwrap();
        (clip, self.select(clip))
    }

    fn shape(&mut self) -> String {
        let r = self.exec("graphics.newShape", json!({"shape": "rectangle", "position": [800, 500], "size": [500, 300]}));
        let clip = r["clip"].as_u64().unwrap();
        self.select(clip)
    }

    /// Centre of a canvas part.
    fn at(&mut self, pre: &str, what: &str) -> (f64, f64) {
        let r = self.rect(&format!("{pre}{what}"));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    /// Centre of handle `n` of the layer's box: 0-3 the corners from the top left, clockwise;
    /// 4-7 the edges from the top, clockwise.
    fn handle(&mut self, pre: &str, n: usize) -> (f64, f64) {
        self.at(pre, &format!("handle.{n}"))
    }

    fn drag(&mut self, from: (f64, f64), by: (f64, f64)) {
        // Control gestures use explicit modifiers and isolate ambient native keyboard state.
        let m = self.harness.ctx.input(|input| input.modifiers);
        self.ok(
            "ui.drag",
            json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + by.0, "y": from.1 + by.1}, "steps": 6,
            "modifiers": {"shift":m.shift,"alt":m.alt,"ctrl":m.ctrl,"command":m.command}}),
        );
        self.frames(4);
    }

    fn hold_shift(&mut self, from: (f64, f64), by: (f64, f64)) {
        self.ok("ui.click", json!({"x": from.0, "y": from.1, "hold": true, "shift": true}));
        self.ok("ui.move", json!({"x": from.0 + by.0, "y": from.1 + by.1, "shift": true}));
        self.ok("ui.release", json!({"x": from.0 + by.0, "y": from.1 + by.1}));
        self.frames(4);
    }

    fn drag_handle(&mut self, pre: &str, n: usize, dx: f64, dy: f64) {
        let h = self.handle(pre, n);
        self.drag(h, (dx, dy));
    }

    fn layer(&mut self, clip: u64) -> Value {
        self.exec("graphics.list", json!({"clip": clip}))["layers"][0].clone()
    }
}

const FOX: &str = "The quick brown fox jumps over the lazy dog";

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 1.5 && (a.1 - b.1).abs() < 1.5
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[test]
fn point_text_handles_scale_it_about_its_anchor() {
    let mut d = Driver::new();
    let (clip, pre) = d.point_text();
    let before = d.layer(clip);
    assert_eq!(before["textType"], "point");
    let anchor = d.at(&pre, "anchor");

    // a corner dragged down: the text grows, both axes alike, and the anchor does not move
    d.drag_handle(&pre, 2, 0.0, 40.0);
    let after = d.layer(clip);
    let f = num(&after["scale"]) / 100.0;
    assert!(f > 1.0, "bigger: {f}");
    assert_eq!(after["scale"], after["scaleWidth"], "uniform");
    assert_eq!(after["position"], before["position"]);
    assert_eq!(after["anchor"], before["anchor"]);
    assert!(near(d.at(&pre, "anchor"), anchor), "the anchor stays put");
    d.shot("point-text-scaled");
    // An edge drag also changes both axes together.
    d.drag_handle(&pre, 5, 50.0, 0.0);
    let l = d.layer(clip);
    assert_eq!(l["scale"], l["scaleWidth"], "still uniform");
    assert_ne!(l["scale"], after["scale"]);
    assert!(near(d.at(&pre, "anchor"), anchor));
    d.exec("edit.undo", json!({}));
    assert_eq!(d.layer(clip)["scale"], after["scale"]);
}

#[test]
fn the_anchor_point_can_be_dragged_without_moving_the_layer() {
    let mut d = Driver::new();
    let (clip, pre) = d.point_text();
    d.exec("graphics.set", json!({"clip": clip, "props": {"scale": 200, "scale_width": 200}}));
    d.frames(4);
    let (anchor, tl, br) = (d.at(&pre, "anchor"), d.handle(&pre, 0), d.handle(&pre, 2));
    let before = d.layer(clip);
    d.drag(anchor, (90.0, -40.0));
    let after = d.layer(clip);
    assert!(near(d.at(&pre, "anchor"), (anchor.0 + 90.0, anchor.1 - 40.0)), "the anchor follows the pointer");
    assert!(near(d.handle(&pre, 0), tl) && near(d.handle(&pre, 2), br), "the layer stays where it is");
    // the position moves with the anchor; the anchor moves half as far in the layer's own pixels (scale 200)
    let (dp, da) = (num(&after["position"][0]) - num(&before["position"][0]), num(&after["anchor"][0]) - num(&before["anchor"][0]));
    assert!(dp > 10.0 && (da - dp / 2.0).abs() < 0.01, "position {dp}, anchor {da}");
    assert_eq!(after["scale"], before["scale"]);

    // now a handle scales about the moved anchor
    d.drag_handle(&pre, 2, 0.0, 30.0);
    assert!(near(d.at(&pre, "anchor"), (anchor.0 + 90.0, anchor.1 - 40.0)));
    assert!(num(&d.layer(clip)["scale"]) > 201.0);
}

#[test]
fn paragraph_text_handles_resize_the_box_and_the_text_reflows() {
    let mut d = Driver::new();
    let (clip, pre) = d.paragraph_text();
    let before = d.layer(clip);
    assert_eq!(before["textType"], "paragraph");
    assert_eq!(before["overflow"], false, "{before}");
    let (anchor, tl, br) = (d.at(&pre, "anchor"), d.handle(&pre, 0), d.handle(&pre, 2));
    assert!(near(anchor, tl), "the anchor is on the box's top-left corner: {anchor:?} vs {tl:?}");
    let k = (br.0 - tl.0) / 700.0; // screen points per canvas pixel

    // bottom-right corner: it follows the pointer on both axes, the top-left stays, nothing scales
    let (dx, dy) = (-70.0 * k, 50.0 * k);
    d.drag_handle(&pre, 2, dx, dy);
    let after = d.layer(clip);
    assert!(near(d.handle(&pre, 0), tl));
    assert!(near(d.handle(&pre, 2), (br.0 + dx, br.1 + dy)), "the corner follows the pointer");
    assert!(num(&after["box"][0]) < num(&before["box"][0]));
    assert!(num(&after["box"][1]) > num(&before["box"][1]));
    assert_eq!(after["overflow"], false);
    assert_eq!(after["scale"], 100.0);
    assert_eq!(after["position"], before["position"]);
    assert_eq!(after["anchor"], before["anchor"]);

    // a box too low for its text hides the rest (and says so); the font size is untouched
    d.drag_handle(&pre, 6, 0.0, -400.0 * k);
    let low = d.layer(clip);
    assert_eq!(low["overflow"], true, "{low}");
    d.shot("paragraph-text-overflow");
    assert_eq!(low["scale"], 100.0);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.layer(clip)["overflow"], false);

    // the left edge: it follows the pointer, the right edge stays; the anchor stays on its spot
    // of the picture (now outside the box) and the position is untouched
    let (right, left) = (d.handle(&pre, 5), d.handle(&pre, 7));
    d.drag_handle(&pre, 7, 60.0 * k, 0.0);
    let moved = d.layer(clip);
    assert!(near(d.handle(&pre, 5), right));
    assert!(near(d.handle(&pre, 7), (left.0 + 60.0 * k, left.1)));
    assert!(near(d.at(&pre, "anchor"), anchor), "the anchor stays put");
    assert_eq!(moved["position"], before["position"]);
    assert!(num(&moved["anchor"][0]) < num(&after["anchor"][0]));
    assert!(num(&moved["box"][0]) < num(&after["box"][0]));
    d.shot("paragraph-text-left-edge-moved");
}

#[test]
fn type_tool_drag_makes_paragraph_text_and_a_click_point_text() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    let at = |fx: f64, fy: f64| (pic[0] + pic[2] * fx, pic[1] + pic[3] * fy);
    let (a, b) = (at(0.2, 0.5), at(0.6, 0.8));
    d.drag(a, (b.0 - a.0, b.1 - a.1));
    d.ok("ui.type", json!({"text": FOX}));
    let list = d.exec("graphics.list", json!({}));
    let clip = list["clip"].as_u64().unwrap();
    let l = &list["layers"][0];
    assert_eq!(l["text"], FOX);
    assert_eq!(l["textType"], "paragraph");
    let canvas = (num(&list["canvas"][0]), num(&list["canvas"][1]));
    assert!(
        (num(&l["box"][0]) - canvas.0 * 0.4).abs() < 2.0 && (num(&l["box"][1]) - canvas.1 * 0.3).abs() < 2.0,
        "the box is the dragged rectangle: {}",
        l["box"]
    );
    assert!((num(&l["quad"][0][0]) - canvas.0 * 0.2).abs() < 2.0 && (num(&l["quad"][0][1]) - canvas.1 * 0.5).abs() < 2.0, "{}", l["quad"]);
    assert_eq!(l["scale"], 100.0);
    // the text being typed is the box
    d.shot("paragraph-text-typing");
    let edit = d.rect("program.textEdit");
    assert!((edit[2] - (b.0 - a.0)).abs() < 3.0, "{edit:?}");

    // a click makes point text, in the same graphic
    d.ok("ui.key", json!({"key": "Escape"}));
    let c = at(0.3, 0.2);
    d.ok("ui.click", json!({"x": c.0, "y": c.1}));
    d.ok("ui.type", json!({"text": "Title"}));
    let list = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(list["layers"][1]["textType"], "point");
    assert_eq!(list["layers"][1]["box"], json!(null));
}

/// Composition updates and the final commit belong to one text-edit undo step.
#[test]
fn text_committed_by_an_input_method_is_typed_on_the_monitor() {
    let mut d = Driver::new();
    let clip = new_text_layer(&mut d, None, "A", 500.0);
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 1, "anchor": 1}}));
    d.frames(3);
    d.ok("ui.ime", json!({"preedit": "ni hao"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["Ani hao".to_owned()]);
    d.ok("ui.ime", json!({"commit": "你好"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["A你好".to_owned()]);
    d.ok("ui.key", json!({"key": "Escape"}));
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["A".to_owned()]);
}

/// Moving to another panel while a syllable is still marked keeps it in the layer, as one undo step with the rest of
/// the session's typing.
#[test]
fn marked_text_stays_when_another_panel_ends_the_edit() {
    let mut d = Driver::new();
    let clip = new_text_layer(&mut d, None, "A", 500.0);
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 1, "anchor": 1}}));
    d.frames(3);
    d.ok("ui.ime", json!({"preedit": "한"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "project.search"}));
    d.frames(3);
    assert!(d.harness.state().ui.gfx_edit.is_none(), "the panel change ended the edit");
    assert_eq!(layer_texts(&mut d, clip), vec!["A한".to_owned()], "the marked syllable is kept");
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["A".to_owned()], "one undo takes the session back");
}

#[test]
fn text_in_several_scripts_is_selected_and_typed_by_characters() {
    let mut d = Driver::new();
    let original = "café 日本語 😀";
    let clip = new_text_layer(&mut d, None, original, 500.0);
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.ok("ui.menu.invoke", json!({"id": "graphics.beginTextEditing"}));
    d.frames(3);
    assert_eq!(caret(&d), (original.chars().count(), 0));
    d.ok("ui.type", json!({"text": "界"}));
    d.frames(2);
    assert_eq!(d.layer(clip)["text"], "界");
}

/// End on a soft-wrapped line leaves the caret at that line's end (upstream) across passes: Home then goes back to the
/// same line's start, not to the start of the next line.
#[test]
fn the_caret_keeps_its_side_of_a_soft_wrap() {
    let mut d = Driver::new();
    let clip =
        d.exec("graphics.newText", json!({"text": "alpha beta gamma delta epsilon zeta", "position": [300, 300], "box": [420, 600], "size": 100}))["clip"]
            .as_u64()
            .unwrap();
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 0, "anchor": 0}}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "End"}));
    d.frames(2);
    let (end, _) = caret(&d);
    assert!(end > 0 && end < 30, "End stopped at the first line's wrap: {end}");
    assert!(d.harness.state().ui.gfx_edit.as_ref().is_some_and(|e| e.upstream), "the caret stands at the line's end");
    d.ok("ui.key", json!({"key": "Home"}));
    d.frames(2);
    assert_eq!(caret(&d), (0, 0), "Home went back to the start of the same line");
}

fn layer_texts(d: &mut Driver, clip: u64) -> Vec<String> {
    d.exec("graphics.list", json!({"clip": clip}))["layers"]
        .as_array()
        .map(|layers| layers.iter().map(|layer| layer["text"].as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default()
}

fn new_text_layer(d: &mut Driver, clip: Option<u64>, text: &str, x: f64) -> u64 {
    let mut p = json!({"text": text, "position": [x, 400], "size": 100});
    if let Some(clip) = clip {
        p["clip"] = json!(clip);
    }
    d.exec("graphics.newText", p)["clip"].as_u64().unwrap()
}

/// An explicit `ui.set.gfxEdit` names the layer at that numeric index now. A uid belonging to a
/// layer that a reorder moved elsewhere must not silently retarget the request.
#[test]
fn explicit_gfx_edit_index_selects_the_current_layer_not_a_stale_uid() {
    let mut d = Driver::new();
    let clip = new_text_layer(&mut d, None, "one", 400.0);
    new_text_layer(&mut d, Some(clip), "two", 900.0);
    let uids: Vec<u64> = d.exec("graphics.list", json!({"clip": clip}))["layers"].as_array().unwrap().iter().map(|l| l["uid"].as_u64().unwrap()).collect();
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 3, "anchor": 3}}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((0, uids[0])));

    d.exec("graphics.arrangeLayer", json!({"clip": clip, "layer": 0, "to": "front"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((1, uids[0])), "the edit follows the reordered layer");

    // Index 0 now holds "two", but the request still carries the old "one" uid. The explicit
    // index wins: the current layer at index 0 is selected.
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 3, "anchor": 3, "uid": uids[0]}}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((0, uids[1])), "the stale uid must not retarget the request");
    d.ok("ui.type", json!({"text": "X"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["twoX".to_string(), "one".to_string()]);
}

/// The concrete collision the uid-less fingerprint missed: two layers with identical static
/// geometry (position, size, no name) but different text. Reordering, deleting and undoing must
/// keep typing in the layer the user started editing, not in whatever now occupies its index.
#[test]
fn identical_layers_with_different_text_keep_the_edit_on_the_started_layer() {
    let mut d = Driver::new();
    let clip = d.exec("graphics.newText", json!({"text": "one", "position": [960, 540], "size": 100}))["clip"].as_u64().unwrap();
    d.exec("graphics.newText", json!({"text": "two", "position": [960, 540], "size": 100, "clip": clip}));
    let uids: Vec<u64> = d.exec("graphics.list", json!({"clip": clip}))["layers"].as_array().unwrap().iter().map(|l| l["uid"].as_u64().unwrap()).collect();
    assert_eq!(uids.len(), 2);
    assert!(uids.iter().all(|uid| *uid != 0));
    assert_ne!(uids[0], uids[1], "identical geometry and different text get distinct identities");
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 3, "anchor": 3}}));
    d.frames(3);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((0, uids[0])));

    // Move the edited layer to the front. The other layer now sits at index 0 (same fingerprint).
    d.exec("graphics.arrangeLayer", json!({"clip": clip, "layer": 0, "to": "front"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((1, uids[0])));
    d.ok("ui.type", json!({"text": "X"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["two".to_string(), "oneX".to_string()], "typing followed the uid, not index 0");

    // Delete the layer below it; the edit stays on "oneX" and keeps typing there.
    d.exec("graphics.deleteLayer", json!({"clip": clip, "layer": 0}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((0, uids[0])));
    d.ok("ui.type", json!({"text": "Y"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["oneXY".to_string()]);

    // Undo the typing and then the deletion: the same uid is edited at its restored index.
    d.exec("edit.undo", json!({}));
    d.frames(2);
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.layer, e.uid)), Some((1, uids[0])));
    d.ok("ui.type", json!({"text": "Z"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["two".to_string(), "oneXZ".to_string()]);
}

/// Replacing the project removes the text edit target even when the new project has no sequence.
#[test]
fn new_project_without_a_sequence_clears_the_ime_edit() {
    let mut d = Driver::new();
    d.start_point_text();
    d.ok("ui.type", json!({"text": "x"}));
    d.frames(2);
    assert!(d.harness.state().ui.gfx_edit.is_some());
    d.exec("file.newProject", json!({"name": "Fresh", "force": true}));
    d.frames(3);
    assert!(d.harness.state().ui.gfx_edit.is_none(), "the replaced document has no edit target");
}

/// Reopening the project ends the text edit even when the reopened project has the same clip and layer ids: typing
/// afterwards does not go into the reopened layer.
#[test]
fn reopening_the_project_with_the_same_ids_ends_the_text_edit() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("copy.fcproj");
    let mut d = Driver::new();
    let clip = d.start_point_text();
    d.ok("ui.type", json!({"text": "x"}));
    d.frames(2);
    assert!(d.harness.state().ui.gfx_edit.is_some());
    d.exec("file.saveCopy", json!({"path": copy.to_string_lossy()}));
    d.app().session.execute("file.open", json!({"path": copy.to_string_lossy(), "force": true})).expect("the copy opens");
    d.frames(3);
    assert!(d.harness.state().ui.gfx_edit.is_none(), "the reopened document has no edit target");
    let before = layer_texts(&mut d, clip);
    d.ok("ui.type", json!({"text": "y"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), before, "typing went nowhere into the reopened layer");
}

/// #2430: a click (no drag) in the text being edited on the monitor puts the caret there; before,
/// only a press that moved a little did, and typing went on at the end.
#[test]
fn a_click_in_the_edited_text_moves_the_caret() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.2}));
    d.ok("ui.type", json!({"text": "Title"}));
    d.frames(2);
    let text = d.rect("program.textEdit");
    // just inside the first letter: the caret goes before it
    d.ok("ui.click", json!({"x": text[0] + 1.0, "y": text[1] + text[3] / 2.0}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "X"}));
    d.frames(2);
    assert_eq!(d.exec("graphics.list", json!({}))["layers"][0]["text"], "XTitle");
}

#[test]
fn text_properties_switches_between_point_and_paragraph_text() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let (clip, pre) = d.paragraph_text();
    let tl = d.handle(&pre, 0);
    d.ok("ui.click", json!({"id": "graphics.textProperties"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.textProperties.type"}));
    d.frames(3);
    d.shot("text-properties-type-list");
    d.ok("ui.click", json!({"id": "graphics.textProperties.type.point"}));
    d.frames(3);
    assert_eq!(d.layer(clip)["textType"], "paragraph", "nothing happens before OK");
    d.shot("text-properties-dialog");
    d.ok("ui.click", json!({"id": "graphics.textProperties.ok"}));
    d.frames(4);
    let l = d.layer(clip);
    assert_eq!(l["textType"], "point");
    assert!(l["text"].as_str().unwrap().contains('\n'), "the wrapped lines are real lines now: {}", l["text"]);
    assert!(near(d.at(&pre, "anchor"), tl), "the anchor stays where the box's corner was");
    assert!(d.ok("ui.elements", json!({"prefix": "graphics.textProperties.ok"})).as_array().unwrap().is_empty(), "the dialog closed");
    // its handles scale it now
    d.drag_handle(&pre, 2, 0.0, 40.0);
    assert!(num(&d.layer(clip)["scale"]) > 101.0);

    // Cancel changes nothing
    d.ok("ui.click", json!({"id": "graphics.textProperties"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.textProperties.type"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.textProperties.type.paragraph"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.textProperties.cancel"}));
    d.frames(3);
    assert_eq!(d.layer(clip)["textType"], "point");
}

/// Ligatures alone on vertical text change only the ligatures: no type change is asked for, so none is refused.
#[test]
fn text_properties_ligatures_on_vertical_text_report_no_type_error() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    let clip = d.exec("graphics.newText", json!({"text": "縦書き", "position": [900, 300], "vertical": true, "size": 100}))["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [clip]}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(3);
    d.app().ui.status.clear();
    d.ok("ui.click", json!({"id": "graphics.textProperties"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "graphics.textProperties.ligatures"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "graphics.textProperties.ok"}));
    d.frames(4);
    let status = d.harness.state().ui.status.clone();
    assert!(!status.contains("vertical"), "no type change was refused: {status}");
    assert!(d.ok("ui.elements", json!({"prefix": "graphics.textProperties.ok"})).as_array().unwrap().is_empty(), "the dialog closed");
}

/// Width and height of a layer's box in its own pixels.
fn box_size(l: &Value) -> (f64, f64) {
    let b = &l["localBounds"];
    (num(&b[2]) - num(&b[0]), num(&b[3]) - num(&b[1]))
}

#[test]
fn shape_handles_change_its_size_and_shift_keeps_the_ratio() {
    let mut d = Driver::new();
    let pre = d.shape();
    let clip: u64 = pre.split('.').nth(2).unwrap().parse().unwrap();
    // a corner straight right: only wider, as in Premiere; the Size changes, not the Scale
    let (tl, br, anchor) = (d.handle(&pre, 0), d.handle(&pre, 2), d.at(&pre, "anchor"));
    let before = d.layer(clip);
    d.drag_handle(&pre, 2, 60.0, 0.0);
    let l = d.layer(clip);
    assert_eq!((num(&l["scale"]), num(&l["scaleWidth"])), (100.0, 100.0), "{l}");
    let (w, h) = box_size(&l);
    let (before_w, before_h) = box_size(&before);
    assert!(w > before_w && (h - before_h).abs() < 1e-3, "wider, as tall: {w} x {h}");
    let (tl2, br2) = (d.handle(&pre, 0), d.handle(&pre, 2));
    assert!(near(tl, tl2), "top-left stays put: {tl:?} -> {tl2:?}");
    assert!(near(br2, (br.0 + 60.0, br.1)), "bottom-right follows the pointer: {br:?} -> {br2:?}");
    assert!(near(d.at(&pre, "anchor"), anchor), "the anchor point stays put");
    assert_eq!(l["position"], before["position"]);

    // with Shift both sides grow alike from the opposite corner
    let handle = d.handle(&pre, 2);
    d.hold_shift(handle, (40.0, 0.0));
    let l2 = d.layer(clip);
    let (w2, h2) = box_size(&l2);
    assert!(h2 > h, "taller too: {w2} x {h2}");
    assert!((w2 / h2 - w / h).abs() < 1e-3, "same proportions: {w}x{h} -> {w2}x{h2}");
    assert!(near(d.handle(&pre, 0), tl), "top-left still stays put");
    assert_eq!(num(&l2["scale"]), 100.0);
    // one undo step per drag
    d.exec("edit.undo", json!({}));
    assert_eq!(box_size(&d.layer(clip)), (w, h));
}

/// The Corner Radius of the shape layer of graphic clip `clip`.
fn corner_radius(d: &mut Driver, clip: u64) -> f64 {
    let s = &d.harness.state().session;
    let (_, it) = s.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap();
    let e = it.effects.iter().find(|e| e.effect == "graphic_shape").unwrap();
    e.param("corner_radius").unwrap().value_at(filmcraft_time::Tick::ZERO).as_f64().unwrap()
}

#[test]
fn a_rectangles_corner_circles_round_all_its_corners() {
    let mut d = Driver::new();
    let pre = d.shape();
    let clip: u64 = pre.split('.').nth(2).unwrap().parse().unwrap();
    let (tl, br) = (d.handle(&pre, 0), d.handle(&pre, 2));
    let corners: Vec<(f64, f64)> = (0..4).map(|n| d.at(&pre, &format!("corner.widget.{n}"))).collect();
    // just inside each corner, on its diagonal
    assert!(corners[0].0 > tl.0 + 5.0 && corners[0].1 > tl.1 + 5.0 && corners[2].0 < br.0 - 5.0 && corners[2].1 < br.1 - 5.0, "{corners:?}");

    // Dragging one circle rounds every corner without changing the box.
    d.drag(corners[0], (40.0, 40.0));
    let r = corner_radius(&mut d, clip);
    assert!(r > 0.0, "radius {r}");
    // the circles moved in to the radius, all four alike
    let (tl2, br2) = (d.handle(&pre, 0), d.handle(&pre, 2));
    assert!(near(tl, tl2) && near(br, br2), "the box stays");
    let c0 = d.at(&pre, "corner.widget.0");
    let c2 = d.at(&pre, "corner.widget.2");
    assert!(c0.0 > corners[0].0 && c0.1 > corners[0].1 && c2.0 < corners[2].0 && c2.1 < corners[2].1, "{c0:?} {c2:?}");

    // Dragging outward squares the corners; undo restores the radius.
    d.drag(c0, (-200.0, -200.0));
    assert_eq!(corner_radius(&mut d, clip), 0.0);
    d.exec("edit.undo", json!({}));
    assert_eq!(corner_radius(&mut d, clip), r);
}

#[test]
fn a_hidden_layer_has_no_box_and_cannot_be_clicked() {
    let mut d = Driver::new();
    let pre = d.shape();
    let clip: u64 = pre.split('.').nth(2).unwrap().parse().unwrap();
    let layer = format!("program.layer.{clip}.0");
    let ids = |d: &mut Driver| -> Vec<String> {
        let v = d.ok("ui.elements", json!({"prefix": layer}));
        v.as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect()
    };
    assert!(ids(&mut d).iter().any(|id| id.starts_with(&format!("{layer}."))), "selected layer has parts");
    let r = d.rect(&layer);
    let inside = (r[0] + r[2] / 4.0, r[1] + r[3] / 2.0);

    // visibility off: still selected in the panel, but nothing of it is on the monitor
    d.exec("graphics.set", json!({"clip": clip, "props": {"enabled": false}}));
    d.frames(4);
    assert_eq!(ids(&mut d), Vec::<String>::new());
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": []}));
    d.ok("ui.click", json!({"x": inside.0, "y": inside.1}));
    d.frames(4);

    // visibility on: the click where it was selected nothing, so it has no handles; now it can be clicked
    d.exec("graphics.set", json!({"clip": clip, "layer": 0, "props": {"enabled": true}}));
    d.frames(4);
    assert_eq!(ids(&mut d), vec![layer.clone()], "not selected: no handles");
    // (elsewhere on it, so that the two clicks are not a double click)
    d.ok("ui.click", json!({"x": r[0] + r[2] * 0.75, "y": inside.1}));
    d.frames(4);
    assert!(ids(&mut d).iter().any(|id| id.starts_with(&format!("{layer}."))), "selected layer has parts");
}

/// A graphic on a locked track shows on the Program monitor and stays as it is (#4162): no handles, a drag moves
/// nothing, and the Type tool makes a new graphic instead of adding a layer to it.
#[test]
fn a_graphic_on_a_locked_track_takes_no_edit_on_the_monitor() {
    let mut d = Driver::new();
    let (clip, pre) = d.point_text();
    let layer = pre.trim_end_matches('.').to_string();
    let handles = |d: &mut Driver| d.ok("ui.elements", json!({"prefix": pre})).as_array().unwrap().len();
    assert!(handles(&mut d) > 0, "handles before the lock");
    let track = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(clip)).unwrap().0;
    d.exec("timeline.setTrack", json!({"track": track.0, "locked": true}));
    d.frames(4);
    let body = d.rect(&layer);
    assert_eq!(handles(&mut d), 0, "no handles on a locked track");
    let position = d.layer(clip)["position"].clone();
    d.drag((body[0] + body[2] / 4.0, body[1] + body[3] / 2.0), (60.0, 40.0));
    assert_eq!(d.layer(clip)["position"], position, "a drag leaves the layer where it is");

    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.ok("ui.set", json!({"tool": "Type"}));
    d.frames(3);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.2}));
    d.ok("ui.type", json!({"text": "Other"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    let locked = d.exec("graphics.list", json!({"clip": clip}));
    assert_eq!(locked["layers"].as_array().map(Vec::len), Some(1), "the locked graphic keeps its one layer");
    let made = d.exec("graphics.list", json!({}));
    assert_ne!(made["clip"], json!(clip), "a new graphic takes the text");
    assert_eq!(made["layers"][0]["text"], "Other");

    // a lock set while a drag of several layers runs stops that drag too; the same drag without it moves them
    d.exec("timeline.setTrack", json!({"track": track.0, "locked": false}));
    d.exec("graphics.newShape", json!({"shape": "rectangle", "clip": clip, "position": [1400, 800], "size": [200, 120]}));
    d.ok("ui.set", json!({"tool": "Selection"}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0, 1]}));
    d.frames(4);
    let before = positions(&mut d, clip);
    let body = d.rect(&layer);
    let from = (body[0] + body[2] / 4.0, body[1] + body[3] / 2.0);
    let to = json!({"x": from.0 + 60.0, "y": from.1 + 40.0});
    for locked in [false, true] {
        d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": to, "steps": 6, "hold": true}));
        d.exec("timeline.setTrack", json!({"track": track.0, "locked": locked}));
        d.frames(2);
        d.ok("ui.release", to.clone());
        d.frames(4);
        let after = positions(&mut d, clip);
        if locked {
            assert_eq!(after, before, "the layers of the locked graphic stay");
        } else {
            assert!(after.iter().zip(&before).all(|(a, b)| a.0 > b.0 && a.1 > b.1), "both layers move: {before:?} → {after:?}");
            d.exec("edit.undo", json!({}));
            d.frames(4);
        }
    }
}

/// A double-click on a text layer edits it with all its text selected, so typing replaces it; while
/// it is edited, Select All selects the text again, not the timeline clips, as in Premiere (#1102).
#[test]
fn double_click_and_select_all_select_the_text_being_edited() {
    let mut d = Driver::new();
    let (clip, pre) = d.point_text();
    let (a, b) = (d.handle(&pre, 0), d.handle(&pre, 2));
    d.ok("ui.click", json!({"x": (a.0 + b.0) / 2.0, "y": (a.1 + b.1) / 2.0, "count": 2}));
    d.frames(4);
    let edit = |d: &Driver| d.harness.state().ui.gfx_edit.as_ref().map(|e| (e.clip, e.layer, e.anchor, e.caret));
    assert_eq!(edit(&d), Some((clip, 0, 0, "Title".chars().count())), "the double-click selects the whole text");

    // caret at the end, then Select All by the platform's chord (Cmd+A on macOS, Ctrl+A elsewhere)
    let end = "Title".chars().count();
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "anchor": end, "caret": end}}));
    d.frames(2);
    let selection = d.harness.state().session.state.selection.clone();
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.frames(2);
    assert_eq!(edit(&d), Some((clip, 0, 0, end)), "Select All selects the text being edited");
    assert_eq!(d.harness.state().session.state.selection, selection, "and leaves the timeline selection alone");
}

/// Position of each layer of `clip`, back first.
fn positions(d: &mut Driver, clip: u64) -> Vec<(f64, f64)> {
    let l = d.exec("graphics.list", json!({"clip": clip}));
    l["layers"].as_array().unwrap().iter().map(|x| (num(&x["position"][0]), num(&x["position"][1]))).collect()
}

/// #2186: Shift-click adds layers of a graphic to the selection, Cmd/Ctrl-click takes them out,
/// and dragging a selected layer moves every selected layer together, as one undo step.
#[test]
fn shift_click_selects_several_layers_and_a_drag_moves_them_together() {
    let mut d = Driver::new();
    let r = d.exec("graphics.newShape", json!({"shape": "rectangle", "position": [500, 400], "size": [240, 160]}));
    let clip = r["clip"].as_u64().unwrap();
    d.exec("graphics.newShape", json!({"shape": "ellipse", "clip": clip, "position": [1000, 400], "size": [200, 200]}));
    d.exec("graphics.newShape", json!({"shape": "rectangle", "clip": clip, "position": [1400, 800], "size": [200, 120]}));
    d.select(clip);
    let centre = |d: &mut Driver, l: usize| {
        let r = d.rect(&format!("program.layer.{clip}.{l}"));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    };
    let click = |d: &mut Driver, at: (f64, f64), m: Value| {
        d.ok("ui.click", json!({"x": at.0, "y": at.1, "modifiers": m}));
        d.frames(3);
    };
    let sel = |d: &mut Driver| d.harness.state().session.state.graphic_layers.clone();
    d.frames(10);
    let (c0, c1, c2) = (centre(&mut d, 0), centre(&mut d, 1), centre(&mut d, 2));
    click(&mut d, c1, json!({"shift": true}));
    assert_eq!(sel(&mut d), [0, 1], "Shift-click adds a layer");
    d.shot("graphic-layers-multi-select");

    // dragging one of them moves both by the same amount; the third stays
    let before = positions(&mut d, clip);
    let undo = d.harness.state().session.history.undo.len();
    // (away from the anchor point in the middle, which drags only the anchor)
    let r0 = d.rect(&format!("program.layer.{clip}.0"));
    assert!(near(c0, (r0[0] + r0[2] / 2.0, r0[1] + r0[3] / 2.0)), "the monitor settled");
    let grab = (r0[0] + r0[2] / 4.0, r0[1] + r0[3] / 2.0);
    d.drag(grab, (63.0, 41.0));
    let after = positions(&mut d, clip);
    let moved = |i: usize| (after[i].0 - before[i].0, after[i].1 - before[i].1);
    assert!(moved(0).0 > 20.0 && moved(0).1 > 10.0, "{before:?} → {after:?}");
    assert!(near(moved(0), moved(1)), "both moved alike: {:?} {:?}", moved(0), moved(1));
    assert_eq!(after[2], before[2]);
    assert_eq!(d.harness.state().session.history.undo.len(), undo + 1, "one undo step");
    assert_eq!(sel(&mut d), [0, 1], "the selection stays");
    d.exec("edit.undo", json!({}));
    assert_eq!(positions(&mut d, clip), before);

    // Cmd/Ctrl-click takes a layer out; Shift-click on a selected one too
    click(&mut d, c1, json!({"command": true}));
    assert_eq!(sel(&mut d), [0]);
    click(&mut d, c0, json!({"shift": true}));
    assert!(sel(&mut d).is_empty());
    // a plain click selects only the layer clicked
    click(&mut d, c2, json!({}));
    assert_eq!(sel(&mut d), [2]);

    // Shift-dragging an unselected layer adds it and moves the lot
    let before = positions(&mut d, clip);
    d.hold_shift(grab, (-50.0, 30.0));
    let after = positions(&mut d, clip);
    assert_eq!(sel(&mut d), [2, 0]);
    let moved = |i: usize| (after[i].0 - before[i].0, after[i].1 - before[i].1);
    assert!(moved(0).0 < -20.0 && near(moved(0), moved(2)), "{before:?} → {after:?}");
    assert_eq!(after[1], before[1]);
}

/// `ui.set {gfxEdit}` names the caret in UTF-8 bytes, as the control channel always has: after `é` (two bytes) a
/// typed `X` goes between `é` and `A`, and `ui.inspect` reads the caret back in bytes.
#[test]
fn a_control_caret_is_a_byte_offset() {
    let mut d = Driver::new();
    let clip = new_text_layer(&mut d, None, "\u{e9}AB", 500.0);
    d.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": 0, "caret": 2, "anchor": 2}}));
    d.frames(3);
    assert_eq!(d.ok("ui.inspect", json!({}))["ui"]["gfx_edit"]["caret"], json!(2));
    d.ok("ui.type", json!({"text": "X"}));
    d.frames(2);
    assert_eq!(layer_texts(&mut d, clip), vec!["\u{e9}XAB".to_owned()]);
    assert_eq!(d.ok("ui.inspect", json!({}))["ui"]["gfx_edit"]["caret"], json!(3), "after X, in bytes");
}
