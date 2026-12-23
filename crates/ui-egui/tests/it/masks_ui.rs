//! Effect masks in the UI, driven headless through the control channel: create masks from the
//! Effect Controls mask icons, edit them on the Program monitor (vertex, Bézier handle, feather and
//! expansion drags in the mask's clip pixels), the vertex selection, the pen's draft beside the
//! undo history; apply and save effect presets.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu and writes PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, reveal_in_effect_controls, save_settled_shot, with_shots};
use serde_json::{Value, json};

/// The key of the Effect Controls pen toggle, whose on state is the armed pen.
const PEN: &str = "effectControls.opacity.mask.pen";

driver!(pub(crate) Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_shots(builder().with_step_dt(1.0 / 60.0)))
    }
    pub(crate) fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
    pub(crate) fn center(&mut self, id: &str) -> (f64, f64) {
        let r = self.rect(id);
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    pub(crate) fn drag(&mut self, id: &str, dx: f64, dy: f64) {
        let (x, y) = self.center(id);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + dx, "y": y + dy}, "steps": 6}));
        self.frames(2);
    }
    pub(crate) fn masks(&mut self) -> Vec<Value> {
        self.exec("masks.list", json!({}))["masks"].as_array().unwrap().clone()
    }
    pub(crate) fn shot(&mut self, name: &str) {
        save_settled_shot(self, &format!("{name}.png"));
    }
    /// Whether the mask pen is armed: its toggle in Effect Controls is on.
    fn pen_armed(&mut self) -> bool {
        use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
        let node = self.harness.get(By::new().predicate(|n| n.author_id() == Some(PEN)));
        node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
    }
}

fn v0(m: &Value, i: usize) -> (f64, f64) {
    let p = &m["path"]["vertices"][i]["p"];
    (p[0].as_f64().unwrap(), p[1].as_f64().unwrap())
}

#[test]
fn create_and_edit_masks_on_the_monitor() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("effects.apply", json!({"effect": "gaussian_blur"}));
    d.exec("effects.setParam", json!({"clip": id, "effect": "gaussian_blur", "param": "blurriness", "value": 30.0}));
    d.frames(4);
    // ellipse mask from the Effect Controls icon
    // fold Motion and Time Remapping so the Gaussian Blur rows are on screen
    for fx in ["motion", "time_remap"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
        d.frames(2);
    }
    d.ok("ui.click", json!({"id": "effectControls.gaussian_blur.mask.ellipse"}));
    d.frames(3);
    let m = d.masks();
    assert_eq!(m.len(), 1, "{m:?}");
    assert_eq!(m[0]["selected"], true);
    assert_eq!(m[0]["name"], "Mask (1)");
    d.rect("effectControls.gaussian_blur.mask0");
    // The mask's rows sit below the panel's shown part until the list is scrolled to them.
    reveal_in_effect_controls(&mut d, "effectControls.gaussian_blur.mask0.feather.stopwatch", Driver::rect);
    d.rect("effectControls.gaussian_blur.mask0.feather.stopwatch");
    d.shot("mask-ellipse-selected");

    // drag the top vertex up: one undo step for the gesture
    let undo0 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let before = v0(&m[0], 0);
    d.drag("program.mask.vertex.0", 0.0, -30.0);
    let m = d.masks();
    let after = v0(&m[0], 0);
    assert!(after.1 < before.1 - 20.0, "vertex moved up: {before:?} → {after:?}");
    assert!((after.0 - before.0).abs() < 1e-6);
    let undo1 = d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    assert_eq!(undo1, undo0 + 1, "one undo step per drag");

    // Bézier handle of vertex 1 (the right vertex of the ellipse)
    let out_before = m[0]["path"]["vertices"][1]["out"].clone();
    d.drag("program.mask.out.1", 0.0, 25.0);
    let m = d.masks();
    assert_ne!(m[0]["path"]["vertices"][1]["out"], out_before);

    // feather handle (at the top) outward = up grows the feather
    let f0 = m[0]["feather"].as_f64().unwrap();
    d.drag("program.mask.offset.0", 0.0, -20.0);
    let m = d.masks();
    let f1 = m[0]["feather"].as_f64().unwrap();
    assert!(f1 > f0 + 10.0, "feather {f0} → {f1}");
    // expansion handle (at the bottom) outward = down
    let e0 = m[0]["expansion"].as_f64().unwrap();
    d.drag("program.mask.expansion.offset.0", 0.0, 20.0);
    let m = d.masks();
    let e1 = m[0]["expansion"].as_f64().unwrap();
    assert!(e1 > e0, "expansion {e0} → {e1}");
    assert_eq!(m[0]["feather"].as_f64().unwrap(), f1, "the expansion drag leaves the feather alone");
    let ratio = (f1 - f0) / (e1 - e0);
    assert!(ratio > 1.3 && ratio < 2.7, "feather grows about twice as fast: {ratio}");
    d.drag("program.mask.offset.0", 0.0, 200.0);
    assert!(d.masks()[0]["feather"].as_f64().unwrap() >= 0.0, "feather cannot go negative");

    d.shot("mask-edited");
}

/// The feather and expansion handles follow the pointer to the end of a drag, on a rotated and scaled clip too, and
/// change their own property only.
#[test]
fn feather_and_expansion_handles_follow_the_whole_drag() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let id = clip["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": clip["start"].as_i64().unwrap() + clip["duration"].as_i64().unwrap() / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "ellipse"}));
    // half size, upside down: the handle at the top of the mask is at the bottom of the screen
    for (scale, rotation, up) in [(100.0, 0.0, -1.0), (50.0, 180.0, 1.0)] {
        d.exec("effects.setParam", json!({"clip": id, "effect": "motion", "param": "scale", "value": scale}));
        d.exec("effects.setParam", json!({"clip": id, "effect": "motion", "param": "rotation", "value": rotation}));
        d.frames(3);
        for (handle, param, other, dy) in
            [("program.mask.offset.0", "feather", "expansion", 24.0 * up), ("program.mask.expansion.offset.0", "expansion", "feather", -24.0 * up)]
        {
            let (at, before) = (d.center(handle), d.masks()[0].clone());
            d.drag(handle, 0.0, dy);
            let (to, after) = (d.center(handle), d.masks()[0].clone());
            assert!((to.0 - at.0).abs() < 1.0 && (to.1 - at.1 - dy).abs() < 1.0, "{param}: dragged by {dy}, moved {at:?} → {to:?}");
            assert!(after[param].as_f64() > before[param].as_f64(), "{param}: {before} → {after}");
            assert_eq!(after[other], before[other]);
            d.exec("edit.undo", json!({}));
            d.frames(2);
            assert_eq!(d.masks()[0], before, "one undo takes the drag back");
        }
    }
}

/// The feather and expansion handles move along the direction their drag is measured in, whatever the distance does to
/// the contour: another peak of the mask becomes its highest, or a rectangle is shrunk past its middle.
#[test]
fn feather_and_expansion_handles_stay_on_their_point_of_the_mask() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let id = clip["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": clip["start"].as_i64().unwrap() + clip["duration"].as_i64().unwrap() / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "ellipse"}));
    // a snap to the frame's middle or edge would bend the drag
    d.menu("view.snapInProgramMonitor");
    let ellipse = d.masks()[0].clone();
    let (points, n) = (|i| v0(&ellipse, i), ellipse["path"]["vertices"].as_array().unwrap().len());
    let (left, right) = ((0..n).map(|i| points(i).0).fold(f64::MAX, f64::min), (0..n).map(|i| points(i).0).fold(f64::MIN, f64::max));
    let (top, bottom) = ((0..n).map(|i| points(i).1).fold(f64::MAX, f64::min), (0..n).map(|i| points(i).1).fold(f64::MIN, f64::max));
    let (x, y, r) = ((left + right) / 2.0, (top + bottom) / 2.0, (right - left).min(bottom - top) / 2.0);
    let peaks = &[(-1.0, 0.9), (-0.5, -1.0), (-0.1, -0.2), (0.5, -0.97), (1.1, -0.2), (1.0, 0.9)][..];
    let square = &[(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)][..];
    for (shape, expansion, handle) in [(peaks, 0.0, "program.mask.offset.0"), (square, -0.8 * r, "program.mask.expansion.offset.0")] {
        let vertices: Vec<_> = shape.iter().map(|(px, py)| json!({"p": [x + px * r, y + py * r], "in": [0, 0], "out": [0, 0]})).collect();
        let path = json!({"closed": true, "vertices": vertices});
        d.exec("masks.set", json!({"clip": id, "effect": "opacity", "mask": 0, "path": path, "expansion": expansion}));
        d.frames(3);
        let (at, dy) = (d.center(handle), -30.0);
        d.drag(handle, 0.0, dy);
        let to = d.center(handle);
        // the drag's part along the handle's direction, and nothing across it
        let (mx, my) = (to.0 - at.0, to.1 - at.1);
        assert!(my < -5.0 && (mx.hypot(my) - (my * dy).sqrt()).abs() < 1.0, "{handle}: dragged up by 30, moved by {mx}, {my}");
    }
}

/// A mask's properties stand in their effect's property column, as production's did: the mask's stopwatches line up
/// with the effect's own, so a mask's longer names keep the same room.
#[test]
fn a_masks_properties_line_up_with_their_effects_properties() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("effects.apply", json!({"effect": "gaussian_blur"}));
    d.frames(4);
    for fx in ["motion", "time_remap"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
        d.frames(2);
    }
    d.ok("ui.click", json!({"id": "effectControls.gaussian_blur.mask.ellipse"}));
    d.frames(3);
    let own = d.rect("effectControls.gaussian_blur.blurriness.stopwatch");
    reveal_in_effect_controls(&mut d, "effectControls.gaussian_blur.mask0.feather.stopwatch", Driver::rect);
    let mask = d.rect("effectControls.gaussian_blur.mask0.feather.stopwatch");
    assert!((mask[0] - own[0]).abs() < 1.0, "the mask's stopwatch at x {} stands in the effect's column at x {}", mask[0], own[0]);
}

/// The selected mask's outline and handles are drawn on the Program monitor only while its clip
/// is selected, as Motion's box is: selecting another clip, or none, hides them (#1341).
#[test]
fn mask_handles_follow_the_clip_selection() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let (id, start, dur) = (items[0]["clip"].as_u64().unwrap(), items[0]["start"].as_i64().unwrap(), items[0]["duration"].as_i64().unwrap());
    let other = items[1]["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "ellipse"}));
    d.frames(3);
    assert!(d.has("program.mask.vertex.0"), "handles of the selected clip's mask");
    d.shot("mask-clip-selected");
    for clips in [json!([other]), json!([])] {
        d.exec("timeline.select", json!({"clips": clips}));
        d.frames(3);
        assert!(!d.has("program.mask.vertex.0"), "no handles with {clips} selected");
        assert!(!d.has("program.mask"), "no mask overlay with {clips} selected");
        d.shot(&format!("mask-clip-deselected-{}", clips.as_array().map_or(0, Vec::len)));
    }
    d.exec("timeline.select", json!({"clips": [id]}));
    d.frames(3);
    assert!(d.has("program.mask.vertex.0"), "the handles come back with the clip");
    d.exec("playhead.set", json!({"time": start + dur}));
    d.frames(3);
    assert!(!d.has("program.mask.vertex.0"), "handles are hidden outside the clip");
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.frames(3);
    assert!(d.has("program.mask.vertex.0"), "handles return when the playhead returns to the clip");
}

/// A vertex deletion, by the overlay or by a command while other vertices are selected, must not
/// leave a selection whose indices name different vertices (#3150).
#[test]
fn deleting_a_vertex_drops_the_vertex_selection() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    for by_command in [false, true] {
        d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "polygon", "center": [800, 540], "size": [600, 400]}));
        d.frames(3);
        let mask = d.masks().len() - 1;
        if by_command {
            // select corners 1 and 2, then a command deletes corner 0: their indices now name 0 and 1
            d.ok("ui.click", json!({"id": "program.mask.vertex.1"}));
            d.frames(2);
            let (x, y) = d.center("program.mask.vertex.2");
            d.ok("ui.click", json!({"x": x, "y": y, "modifiers": {"shift": true}}));
            d.frames(2);
            d.exec("masks.removeVertex", json!({"clip": id, "effect": "opacity", "mask": mask, "vertex": 0}));
        } else {
            // the overlay deletes the selected corner 0
            d.ok("ui.click", json!({"id": "program.mask.vertex.0"}));
            d.frames(2);
            d.ok("ui.key", json!({"key": "Delete"}));
        }
        d.frames(2);
        assert_eq!(d.masks()[mask]["path"]["vertices"].as_array().map_or(0, Vec::len), 3, "corner 0 is gone (by command: {by_command})");
        let pts = |d: &mut Driver| -> Vec<(f64, f64)> {
            let m = d.masks();
            (0..3).map(|i| v0(&m[mask], i)).collect()
        };
        let p0 = pts(&mut d);
        d.drag("program.mask.vertex.1", 0.0, -20.0);
        let p1 = pts(&mut d);
        let moved: Vec<usize> = (0..3).filter(|i| p1[*i] != p0[*i]).collect();
        assert_eq!(moved, vec![1], "only the dragged vertex moves (by command: {by_command}): {p0:?} → {p1:?}");
    }
}

/// The modal owns the first Escape. Without the modal, another Escape cancels the pen draft.
#[test]
fn marker_dialog_escape_does_not_discard_an_unfinished_pen_mask() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    let time = start + dur / 2;
    d.exec("playhead.set", json!({"time": time}));
    d.exec("timeline.select", json!({"clips": [id]}));
    let marker_time = filmcraft_time::Tick::from_seconds_f64(2.0).0;
    let marker = d.exec("markers.add", json!({"time": marker_time, "name": "Mask draft"}))["marker"].as_u64().unwrap();
    d.frames(3);
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    let pic = d.rect("program.picture");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.3}));
    d.frames(2);
    assert!(d.pen_armed(), "the pen draft is open");
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(3);
    let r = d.rect(&format!("timeline.marker.{marker}"));
    let pos = egui::pos2((r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32);
    // Match sequence_ui's physical click pacing: the control channel waits
    // for each action and cannot guarantee a double click within egui's guard.
    d.frames(60);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
            d.frames(1);
        }
    }
    d.frames(3);
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty(), "the marker dialog is open");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty(), "the modal must close");
    assert!(d.pen_armed(), "the draft remains open");
    for (x, y) in [(0.6, 0.3), (0.6, 0.6)] {
        d.ok("ui.click", json!({"x": pic[0] + pic[2] * x, "y": pic[1] + pic[3] * y}));
        d.frames(2);
    }
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    let masks = d.masks();
    assert_eq!(masks.len(), 1, "the first anchor survived the dialog: {masks:?}");
    assert_eq!(masks[0]["path"]["vertices"].as_array().unwrap().len(), 3);

    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.3}));
    d.frames(2);
    assert!(d.pen_armed());
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(!d.pen_armed(), "without the modal, Escape discards the draft");
    assert_eq!(d.masks(), masks, "discarding the draft leaves the mask unchanged");
}

/// Delete / Backspace and Cmd+Z take back the last pen point while a mask is drawn: the draft is
/// outside the undo history, so the keys must not reach Clear (on the clip being masked) or Undo
/// (of the previous project edit). The last point taken back closes the draft (#1345).
#[test]
fn delete_and_undo_take_back_the_last_pen_point() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    // a project edit for a stray Undo to revert
    d.exec("effects.apply", json!({"effect": "gaussian_blur"}));
    d.frames(3);
    let undo_len = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    let clip_there = |d: &mut Driver| {
        let seq = d.exec("sequence.inspect", json!({}));
        seq["video"][0]["items"].as_array().unwrap().iter().any(|c| c["clip"].as_u64() == Some(id))
    };
    let undo0 = undo_len(&mut d);
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    let pic = d.rect("program.picture");
    let at = |fx: f64, fy: f64| json!({"x": pic[0] + pic[2] * fx, "y": pic[1] + pic[3] * fy});
    for (fx, fy) in [(0.3, 0.3), (0.6, 0.3), (0.6, 0.6)] {
        d.ok("ui.click", at(fx, fy));
        d.frames(2);
    }
    // with the Timeline focused, Delete and Backspace are Clear on the selected clip
    d.ok("ui.set", json!({"focused": "Timeline"}));
    // Redo is not a take-back
    d.ok("ui.key", json!({"key": "Shift+Cmd+Z"}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    assert!(clip_there(&mut d), "Delete cleared the clip being masked");
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(2);
    assert_eq!(undo_len(&mut d), undo0, "Cmd+Z undid a project edit while drawing");
    // one point left: two more, then a click on the first closes the mask with three vertices
    for (fx, fy) in [(0.35, 0.65), (0.25, 0.5)] {
        d.ok("ui.click", at(fx, fy));
        d.frames(2);
    }
    d.ok("ui.click", at(0.3, 0.3));
    d.frames(3);
    assert_eq!(undo_len(&mut d), undo0 + 1, "closing the mask is one undo step");
    let m = d.masks();
    let pen = m.iter().find(|x| x["effectId"] == "opacity").unwrap_or_else(|| panic!("opacity mask: {m:?}"));
    assert_eq!(pen["path"]["vertices"].as_array().unwrap().len(), 3, "{pen}");
    let (p0, p1) = (v0(pen, 0), v0(pen, 1));
    assert!(p1.1 > p0.1 + 50.0, "second vertex is the one placed after the take-backs: {p0:?} {p1:?}");

    // The completed mask is a single project edit and can be undone normally.
    d.exec("edit.undo", json!({}));
    d.frames(2);
    assert_eq!(undo_len(&mut d), undo0);
    assert!(d.masks().iter().all(|x| x["effectId"] != "opacity"), "Undo removed the pen mask");
}

#[test]
fn presets_bin_drag_and_save_dialog() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    // Presets bin: open the folder, double-click a built-in preset
    d.ok("ui.click", json!({"id": "effects.folder.Presets"}));
    d.frames(2);
    d.rect("effects.preset.Soft Vignette");
    // drag the preset onto the clip in the timeline
    let (fx0, fy0) = d.center("effects.preset.Soft Vignette");
    let (cx, cy) = d.center(&format!("timeline.clip.{id}"));
    d.ok("ui.drag", json!({"from": {"x": fx0, "y": fy0}, "to": {"x": cx, "y": cy}, "steps": 10}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let fx = seq["video"][0]["items"][0]["effects"].as_array().unwrap().clone();
    let bc = fx.iter().find(|e| e["effect"] == "brightness_contrast").unwrap_or_else(|| panic!("{fx:?}"));
    assert_eq!(bc["masks"], 1);
    d.shot("presets-bin");
    // Save Preset dialog from the effect's context menu (opened through the command-equivalent UI state)
    for fx in ["motion", "opacity", "time_remap"] {
        d.ok("ui.click", json!({"id": format!("effectControls.effect.{fx}.twirl")}));
        d.frames(2);
    }
    // Effect Controls: property fields must be reachable by name as well.
    d.harness.check_accessibility();
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast.savePreset"}));
    d.frames(2);
    d.harness.check_accessibility();
    d.rect("savePreset.name");
    d.ok("ui.click", json!({"id": "savePreset.name"}));
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "My Vignette"}));
    d.ok("ui.click", json!({"id": "savePreset.keyframes.anchorIn"}));
    d.shot("save-preset-dialog");
    d.ok("ui.click", json!({"id": "savePreset.ok"}));
    d.frames(3);
    let l = d.exec("presets.list", json!({}));
    let mine = l["presets"].as_array().unwrap().iter().find(|p| p["name"] == "My Vignette").cloned().expect("saved");
    assert_eq!(mine["keyframes"], "Anchor to In Point");
    assert_eq!(mine["masks"], 1);
    d.rect("effects.preset.My Vignette");
}

/// Effect Controls ▸ right-click an effect offers both Save Preset and Apply Preset, and a preset
/// chosen there configures that effect in place instead of adding a duplicate below it.
#[test]
fn effect_context_menu_applies_a_saved_preset_in_place() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let items = seq["video"][0]["items"].as_array().unwrap().clone();
    let (a, b) = (items[0]["clip"].as_u64().unwrap(), items[1]["clip"].as_u64().unwrap());
    d.exec("timeline.select", json!({"clips": [a]}));
    d.exec("effects.apply", json!({"clips": [a], "effect": "brightness_contrast"}));
    d.exec("effects.setParam", json!({"clip": a, "effect": "brightness_contrast", "param": "contrast", "value": 60.0}));
    d.exec("presets.save", json!({"clip": a, "name": "Punchy", "keyframes": "none"}));

    d.exec("timeline.select", json!({"clips": [b]}));
    d.exec("effects.apply", json!({"clips": [b], "effect": "brightness_contrast"}));
    // collapse the intrinsic effect so its rows and the new effect are on screen
    d.ok("ui.click", json!({"id": "effectControls.effect.motion.twirl"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let before = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    let bc = before.iter().find(|e| e["effect"] == "brightness_contrast").expect("effect added: {before:?}");
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(0.0)"));

    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast", "button": "right"}));
    d.frames(2);
    d.rect("effectControls.effect.brightness_contrast.savePreset");
    d.rect("effectControls.effect.brightness_contrast.applyPreset");
    d.rect("effectControls.effect.brightness_contrast.resetEffect");
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast.applyPreset"}));
    d.frames(2);
    d.harness.check_accessibility();
    d.rect("effectControls.effect.brightness_contrast.applyPreset.Punchy");
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast.applyPreset.Punchy"}));
    d.frames(3);

    let seq = d.exec("sequence.inspect", json!({}));
    let after = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    assert_eq!(after.len(), before.len(), "configured in place, no duplicate: {after:?}");
    let bc = after.iter().find(|e| e["effect"] == "brightness_contrast").unwrap();
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(60.0)"), "{bc}");
    // one undo step puts the old settings back
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(2);
    let seq = d.exec("sequence.inspect", json!({}));
    let undone = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    let bc = undone.iter().find(|e| e["effect"] == "brightness_contrast").unwrap();
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(0.0)"), "{bc}");

    // the same menu resets the effect to its defaults
    d.exec("effects.setParam", json!({"clip": b, "effect": "brightness_contrast", "param": "contrast", "value": 30.0}));
    d.frames(2);
    let seq = d.exec("sequence.inspect", json!({}));
    let changed = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    let bc = changed.iter().find(|e| e["effect"] == "brightness_contrast").unwrap();
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(30.0)"), "the temporary value is in place: {bc}");
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast.resetEffect"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let reset = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    let bc = reset.iter().find(|e| e["effect"] == "brightness_contrast").unwrap();
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(0.0)"), "Reset Effect restored the default: {bc}");
}

#[test]
fn mask_shortcuts_edit_a_closed_path_in_the_program_monitor() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let id = clip["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": clip["start"].as_i64().unwrap() + clip["duration"].as_i64().unwrap() / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "polygon", "center": [800, 540], "size": [600, 400]}));
    d.frames(3);
    let mask = d.masks().len() - 1;
    let vertices = |d: &mut Driver| d.masks()[mask]["path"]["vertices"].as_array().unwrap().clone();
    let original = vertices(&mut d);
    let (x, y) = d.center("program.mask.vertex.0");
    let (u, v) = d.center("program.mask.vertex.1");
    d.ok("ui.click", json!({"x": x + (u-x)*0.35, "y": y + (v-y)*0.35, "modifiers": {"command": true}}));
    d.frames(3);
    let added = vertices(&mut d);
    assert_eq!(added.len(), original.len() + 1, "command click adds one point on the edge");
    let (px, py) = d.center("program.mask.vertex.1");
    assert!((px - x - (u - x) * 0.35).hypot(py - y - (v - y) * 0.35) < 3.0, "point added at the click");
    d.ok("ui.click", json!({"id": "program.mask.vertex.1", "modifiers": {"command": true}}));
    d.frames(3);
    assert_eq!(vertices(&mut d), original);
    for smooth in [true, false] {
        d.ok("ui.click", json!({"id":"program.mask.vertex.0","modifiers":{"alt":true}}));
        d.frames(3);
        let edited = vertices(&mut d);
        assert_eq!(edited.len(), original.len());
        assert_eq!(edited[0]["out"] != original[0]["out"], smooth);
    }
    d.exec("edit.undo", json!({}));
    assert_ne!(vertices(&mut d)[0]["out"], original[0]["out"]);

    // A drag that starts with the same modifier must not delete its anchor.
    let (x, y) = d.center("program.mask.vertex.2");
    d.ok("ui.drag", json!({"from":{"x":x, "y":y}, "to":{"x":x+16.0, "y":y+8.0}, "steps":6, "modifiers":{"command":true}}));
    d.frames(2);
    assert_eq!(vertices(&mut d).len(), original.len());

    // A short drag, past the overlay's slop but inside egui's click distance, is still a drag.
    for modifiers in [json!({"command": true}), json!({"alt": true})] {
        let before = vertices(&mut d);
        let (x, y) = d.center("program.mask.vertex.2");
        d.ok("ui.drag", json!({"from":{"x":x, "y":y}, "to":{"x":x+4.5, "y":y}, "steps":3, "modifiers": modifiers}));
        d.frames(2);
        let after = vertices(&mut d);
        assert_eq!(after.len(), before.len(), "a short modified drag keeps the vertex count");
        assert_eq!(after[2]["out"], before[2]["out"], "a short modified drag does not convert the vertex");
    }
}

#[test]
fn command_click_splits_the_ellipse_without_flattening_it() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let id = clip["clip"].as_u64().unwrap();
    d.exec("playhead.set", json!({"time": clip["start"].as_i64().unwrap() + clip["duration"].as_i64().unwrap() / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "ellipse", "center": [800, 540], "size": [600, 400]}));
    d.frames(3);
    let mask = d.masks().len() - 1;
    let original = d.masks()[mask]["path"].clone();
    let (x, y) = d.center("program.mask.vertex.0");
    let (u, v) = d.center("program.mask.vertex.1");
    let k = std::f64::consts::FRAC_1_SQRT_2;
    d.ok("ui.click", json!({"x": x + (u-x)*k, "y": v - (v-y)*k, "modifiers": {"command": true}}));
    d.frames(3);
    let path = d.masks()[mask]["path"].clone();
    let points = path["vertices"].as_array().unwrap();
    assert_eq!(points.len(), 5);
    assert_ne!(points[1]["in"], json!([0.0, 0.0]));
    assert_ne!(points[1]["out"], json!([0.0, 0.0]));
    assert_ne!(points[0]["out"], original["vertices"][0]["out"]);
    assert_ne!(points[2]["in"], original["vertices"][1]["in"]);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.masks()[mask]["path"], original);
}
