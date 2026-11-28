//! Effect masks in the UI, driven headless through the control channel: create masks from the
//! Effect Controls mask icons, edit them on the Program monitor (vertex, Bézier handle, feather,
//! whole-mask drags), draw a pen mask, toggle Inverted, track a mask; apply and save effect presets.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu and writes PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_settled_shot, with_shots};
use serde_json::{Value, json};

driver!(pub(crate) Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_shots(builder().with_step_dt(1.0 / 60.0)))
    }
    pub(crate) fn rect(&mut self, id: &str) -> [f64; 4] {
        self.expect_rect(id)
    }
    /// Scrolls Effect Controls with the wheel over its parameter list until element `id` sits
    /// inside the panel's upper part, where the user sees it: next's dock gives a panel a shorter
    /// body than the old dock did. Stops when the element no longer moves (the list's end).
    fn reveal(&mut self, id: &str) {
        let p = self.rect("panel.EffectControls");
        let mut last = None;
        for _ in 0..30 {
            let e = self.rect(id);
            let dy = if e[1] < p[1] + 40.0 {
                40.0
            } else if e[1] + e[3] > p[1] + p[3] * 0.6 {
                -40.0
            } else {
                return;
            };
            if last == Some(e[1]) {
                return;
            }
            last = Some(e[1]);
            self.ok("ui.scroll", json!({"x": p[0] + 40.0, "y": p[1] + p[3] / 2.0, "dy": dy}));
            self.frames(3);
        }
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

    // feather handle outward (up from the top) grows the feather
    let f0 = m[0]["feather"].as_f64().unwrap();
    d.drag("program.mask.feather", 0.0, -20.0);
    let m = d.masks();
    let f1 = m[0]["feather"].as_f64().unwrap();
    assert!(f1 > f0 + 10.0, "feather {f0} → {f1}");
    // expansion handle (bottom) outward = down
    d.drag("program.mask.expansion", 0.0, 12.0);
    let m = d.masks();
    assert!(m[0]["expansion"].as_f64().unwrap() > 5.0, "{}", m[0]["expansion"]);

    // drag inside the mask moves it
    let c0 = v0(&m[0], 2);
    let body = d.rect("program.mask.body");
    let (bx, by) = (body[0] + body[2] / 2.0, body[1] + body[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": bx, "y": by}, "to": {"x": bx + 40.0, "y": by}, "steps": 5}));
    d.frames(2);
    let m = d.masks();
    let c1 = v0(&m[0], 2);
    assert!(c1.0 > c0.0 + 20.0, "{c0:?} → {c1:?}");
    d.shot("mask-edited");

    // Inverted checkbox (fold Opacity so the row is on screen)
    d.ok("ui.click", json!({"id": "effectControls.effect.opacity.twirl"}));
    d.frames(2);
    d.reveal("effectControls.gaussian_blur.mask0.inverted");
    d.ok("ui.click", json!({"id": "effectControls.gaussian_blur.mask0.inverted"}));
    d.frames(2);
    assert_eq!(d.masks()[0]["inverted"], true);
    d.shot("mask-inverted");
    d.reveal("effectControls.effect.opacity.twirl");
    d.ok("ui.click", json!({"id": "effectControls.effect.opacity.twirl"}));
    d.frames(2);

    // pen mask on Opacity: four clicks, then click the first point to close
    d.reveal("effectControls.opacity.mask.pen");
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    let pic = d.rect("program.picture");
    let pts = [(0.3, 0.3), (0.6, 0.25), (0.65, 0.7), (0.35, 0.75)];
    for (fx, fy) in pts {
        d.ok("ui.click", json!({"x": pic[0] + pic[2] * fx, "y": pic[1] + pic[3] * fy}));
        d.frames(2);
    }
    d.shot("mask-pen-drawing");
    d.ok("ui.click", json!({"x": pic[0] + pic[2] * 0.3, "y": pic[1] + pic[3] * 0.3}));
    d.frames(3);
    let m = d.masks();
    assert_eq!(m.len(), 2, "{m:?}");
    let pen = m.iter().find(|x| x["effectId"] == "opacity").expect("opacity mask");
    assert_eq!(pen["path"]["vertices"].as_array().unwrap().len(), 4);
    assert_eq!(pen["selected"], true);
    d.shot("mask-pen-opacity");

    // mask tracking buttons on the Mask Path row: forward one frame runs a job
    d.rect("effectControls.opacity.mask0.track.fwd");
    d.rect("effectControls.opacity.mask0.trackMethod");
    d.reveal("effectControls.opacity.mask0.track.fwdFrame");
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask0.track.fwdFrame"}));
    d.wait_until("the tracking job to finish", |d| {
        let jobs = d.exec("jobs.list", json!({}));
        jobs.as_array().unwrap().iter().any(|j| j["label"].as_str().unwrap_or("").starts_with("Track") && j["finished"] == true)
    });
    d.frames(3);
    let m = d.masks();
    let pen = m.iter().find(|x| x["effectId"] == "opacity").unwrap();
    assert_eq!(pen["pathKeyframes"].as_array().unwrap().len(), 2, "{pen}");
    d.shot("mask-tracked");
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
        assert!(!d.has("program.mask.body"), "no outline with {clips} selected");
        d.shot(&format!("mask-clip-deselected-{}", clips.as_array().map_or(0, Vec::len)));
    }
    d.exec("timeline.select", json!({"clips": [id]}));
    d.frames(3);
    assert!(d.has("program.mask.vertex.0"), "the handles come back with the clip");
}

/// A marquee dragged from outside the mask selects the vertices it encloses, Shift-click adds one
/// more, and dragging any selected vertex moves them all in one undo step; a plain click goes back
/// to one vertex (#3150).
#[test]
fn marquee_and_shift_click_select_vertices_that_move_together() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    // corners: 0 top-left, 1 top-right, 2 bottom-right, 3 bottom-left
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "polygon", "center": [800, 540], "size": [600, 400]}));
    d.frames(3);
    let pts = |d: &mut Driver| -> Vec<(f64, f64)> {
        let m = d.masks();
        (0..4).map(|i| v0(&m[0], i)).collect()
    };
    let undo_len = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
    // the marquee starts above and left of the shape and encloses the two top corners
    let (a, b) = (d.center("program.mask.vertex.0"), d.center("program.mask.vertex.1"));
    d.ok("ui.drag", json!({"from": {"x": a.0 - 25.0, "y": a.1 - 25.0}, "to": {"x": b.0 + 25.0, "y": b.1 + 25.0}, "steps": 6}));
    d.frames(2);
    let p0 = pts(&mut d);
    let undo0 = undo_len(&mut d);
    d.drag("program.mask.vertex.0", 0.0, -30.0);
    let p1 = pts(&mut d);
    for i in [0, 1] {
        assert!(p1[i].1 < p0[i].1 - 20.0 && (p1[i].0 - p0[i].0).abs() < 1e-6, "vertex {i} moved up with the marquee selection: {p0:?} → {p1:?}");
    }
    for i in [2, 3] {
        assert_eq!(p1[i], p0[i], "vertex {i} outside the marquee stays");
    }
    assert_eq!(undo_len(&mut d), undo0 + 1, "one undo step for the drag");
    d.shot("mask-vertices-marquee");

    // Shift-click adds the bottom-left corner; dragging a selected one moves all three
    let (x, y) = d.center("program.mask.vertex.3");
    d.ok("ui.click", json!({"x": x, "y": y, "modifiers": {"shift": true}}));
    d.frames(2);
    d.drag("program.mask.vertex.1", 20.0, 0.0);
    let p2 = pts(&mut d);
    for i in [0, 1, 3] {
        assert!(p2[i].0 > p1[i].0 + 10.0, "vertex {i} moved right: {p1:?} → {p2:?}");
    }
    assert_eq!(p2[2], p1[2], "the unselected vertex stays");

    // a plain click selects only that vertex again
    d.ok("ui.click", json!({"id": "program.mask.vertex.0"}));
    d.frames(2);
    d.drag("program.mask.vertex.0", 0.0, 20.0);
    let p3 = pts(&mut d);
    assert!(p3[0].1 > p2[0].1 + 10.0, "{p2:?} → {p3:?}");
    for i in [1, 2, 3] {
        assert_eq!(p3[i], p2[i], "vertex {i} left the selection");
    }

    // a graphic layer on the picture still takes its own drag: the marquee is only for empty space
    let at = d.exec("sequence.inspect", json!({}))["playhead"].as_i64().unwrap();
    let title = d.exec("graphics.newText", json!({"text": "Title", "time": at}))["clip"].as_u64().unwrap();
    d.exec("masks.translate", json!({"clip": id, "effect": "opacity", "mask": 0, "delta": [700, 0]}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.frames(3);
    assert!(d.has("program.mask.marquee"), "the mask overlay is on the monitor");
    let q0 = d.exec("graphics.list", json!({"clip": title}))["layers"][0]["quad"][0][0].as_f64().unwrap();
    let lr = d.rect(&format!("program.layer.{title}.0"));
    let (cx, cy) = (lr[0] + lr[2] / 2.0, lr[1] + lr[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 60.0, "y": cy}, "steps": 6}));
    d.frames(2);
    let q1 = d.exec("graphics.list", json!({"clip": title}))["layers"][0]["quad"][0][0].as_f64().unwrap();
    assert!(q1 > q0 + 20.0, "the title moved: {q0} → {q1}");
}

/// A marquee released over a graphic layer still selects: from outside the outline's box and from
/// inside it but outside the shape (#3150).
#[test]
fn a_marquee_released_over_a_graphic_layer_selects_its_vertices() {
    let mut d = Driver::demo();
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    let at = d.exec("sequence.inspect", json!({}))["playhead"].as_i64().unwrap();
    let title = d.exec("graphics.newText", json!({"text": "Title", "time": at, "position": [1000, 600]}))["clip"].as_u64().unwrap();
    d.exec("timeline.select", json!({"clips": [id]}));
    // vertices: 0 top, 1 right, 2 bottom, 3 left; the title sits inside the ellipse
    d.exec("masks.add", json!({"clip": id, "effect": "opacity", "shape": "ellipse", "center": [960, 540], "size": [800, 500]}));
    d.frames(3);
    let pts = |d: &mut Driver| -> Vec<(f64, f64)> {
        let m = d.masks();
        (0..4).map(|i| v0(&m[0], i)).collect()
    };
    let lr = d.rect(&format!("program.layer.{title}.0"));
    let to = (lr[0] + lr[2] / 2.0, lr[1] + lr[3] / 2.0);
    for inset in [-20.0, 1.0] {
        let bb = d.rect("program.mask.body");
        let from = (bb[0] + inset, bb[1] + inset);
        let enclosed: Vec<usize> = (0..4)
            .filter(|i| {
                let (x, y) = d.center(&format!("program.mask.vertex.{i}"));
                x >= from.0 && x <= to.0 && y >= from.1 && y <= to.1
            })
            .collect();
        assert!(!enclosed.is_empty() && enclosed.len() < 4, "the marquee from {from:?} to {to:?} takes some vertices: {enclosed:?}");
        d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": to.0, "y": to.1}, "steps": 6}));
        d.frames(2);
        let p0 = pts(&mut d);
        d.drag(&format!("program.mask.vertex.{}", enclosed[0]), 0.0, -20.0);
        let p1 = pts(&mut d);
        let moved: Vec<usize> = (0..4).filter(|i| p1[*i] != p0[*i]).collect();
        assert_eq!(moved, enclosed, "marquee from {from:?}: {p0:?} → {p1:?}");
    }
}

/// The vertex selection does not outlive a change in the number of vertices: after a Cmd-click
/// deletes one (or an edit elsewhere adds or deletes one), the old indices would name other
/// vertices (#3150).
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
        // select corners 1 and 2, then delete corner 0: they become indices 0 and 1
        d.ok("ui.click", json!({"id": "program.mask.vertex.1"}));
        d.frames(2);
        let (x, y) = d.center("program.mask.vertex.2");
        d.ok("ui.click", json!({"x": x, "y": y, "modifiers": {"shift": true}}));
        d.frames(2);
        if by_command {
            d.exec("masks.removeVertex", json!({"clip": id, "effect": "opacity", "mask": mask, "vertex": 0}));
        } else {
            let (x, y) = d.center("program.mask.vertex.0");
            d.ok("ui.click", json!({"x": x, "y": y, "modifiers": {"command": true}}));
        }
        d.frames(2);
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

/// Shift held while placing pen points snaps each new segment to 45° steps from the previous
/// point; a Shift-drag also constrains the Bézier handle it pulls out (#853).
#[test]
fn shift_constrains_pen_mask_segments_to_45_degrees() {
    let mut d = Driver::demo();
    d.ok("ui.set", json!({"workspace": "Effects"}));
    let seq = d.exec("sequence.inspect", json!({}));
    let clip = &seq["video"][0]["items"][0];
    let (id, start, dur) = (clip["clip"].as_u64().unwrap(), clip["start"].as_i64().unwrap(), clip["duration"].as_i64().unwrap());
    d.exec("playhead.set", json!({"time": start + dur / 2}));
    d.exec("timeline.select", json!({"clips": [id]}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    let pic = d.rect("program.picture");
    let at = |fx: f64, fy: f64| json!({"x": pic[0] + pic[2] * fx, "y": pic[1] + pic[3] * fy});
    // Shift-clicks (control gestures carry their own modifiers since UI.6, #881)
    for (fx, fy) in [(0.3, 0.3), (0.6, 0.34), (0.63, 0.6)] {
        let mut p = at(fx, fy);
        p["modifiers"] = json!({"shift": true});
        d.ok("ui.click", p);
        d.frames(2);
    }
    // a Shift-drag places the fourth point and pulls out its handle
    d.ok("ui.drag", json!({"from": at(0.32, 0.62), "to": at(0.42, 0.64), "steps": 6, "modifiers": {"shift": true}}));
    d.frames(2);
    d.ok("ui.click", at(0.3, 0.3));
    d.frames(3);
    let m = d.masks();
    let pen = m.iter().find(|x| x["effectId"] == "opacity").unwrap_or_else(|| panic!("opacity mask: {m:?}"));
    assert_eq!(pen["path"]["vertices"].as_array().unwrap().len(), 4, "{pen}");
    let (p0, p1, p2, p3) = (v0(pen, 0), v0(pen, 1), v0(pen, 2), v0(pen, 3));
    assert!((p1.1 - p0.1).abs() < 1e-6, "segment 0→1 horizontal: {p0:?} {p1:?}");
    assert!(p1.0 > p0.0 + 50.0, "{p0:?} {p1:?}");
    assert!((p2.0 - p1.0).abs() < 1e-6, "segment 1→2 vertical: {p1:?} {p2:?}");
    assert!(p2.1 > p1.1 + 50.0, "{p1:?} {p2:?}");
    assert!((p3.1 - p2.1).abs() < 1e-6, "segment 2→3 horizontal: {p2:?} {p3:?}");
    let out = &pen["path"]["vertices"][3]["out"];
    let (ox, oy) = (out[0].as_f64().unwrap(), out[1].as_f64().unwrap());
    assert!(ox > 10.0 && oy.abs() < 1e-6, "handle constrained horizontal: {pen}");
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
    let points = d.harness.state().ui.mask_pen.as_ref().unwrap().points.clone();
    assert_eq!(points.len(), 1);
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
    assert!(d.harness.state().ui.marker_properties.is_some());
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(d.harness.state().ui.marker_properties.is_none(), "the modal must close");
    assert_eq!(d.harness.state().ui.mask_pen.as_ref().unwrap().points, points, "the same draft must remain");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(d.harness.state().ui.mask_pen.is_none(), "without the modal, Escape should cancel the draft");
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
    let m = d.masks();
    let pen = m.iter().find(|x| x["effectId"] == "opacity").unwrap_or_else(|| panic!("opacity mask: {m:?}"));
    assert_eq!(pen["path"]["vertices"].as_array().unwrap().len(), 3, "{pen}");
    let (p0, p1) = (v0(pen, 0), v0(pen, 1));
    assert!(p1.1 > p0.1 + 50.0, "second vertex is the one placed after the take-backs: {p0:?} {p1:?}");

    // Backspace on the only point closes the draft; Cmd+Z then undoes as usual
    d.ok("ui.click", json!({"id": "effectControls.opacity.mask.pen"}));
    d.frames(2);
    d.ok("ui.click", at(0.5, 0.5));
    d.frames(2);
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    assert!(clip_there(&mut d), "Backspace cleared the clip being masked");
    assert!(d.ok("ui.elements", json!({"prefix": "program.maskPen"})).as_array().unwrap().is_empty(), "draft still open");
    let undo1 = undo_len(&mut d);
    d.ok("ui.key", json!({"key": "Cmd+Z"}));
    d.frames(2);
    assert_eq!(undo_len(&mut d), undo1 - 1);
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
    d.rect("effectControls.effect.brightness_contrast.reset");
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
    d.ok("ui.click", json!({"id": "effectControls.effect.brightness_contrast.reset"}));
    d.frames(3);
    let seq = d.exec("sequence.inspect", json!({}));
    let reset = seq["video"][0]["items"][1]["effects"].as_array().unwrap().clone();
    let bc = reset.iter().find(|e| e["effect"] == "brightness_contrast").unwrap();
    assert_eq!(bc["params"]["contrast"]["value"], json!("Float(0.0)"), "Reset Effect restored the default: {bc}");
}
