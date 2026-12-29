//! The Rate Stretch tool with Shift on a selection of several clips: dragging one selected clip's edge stretches every
//! selected clip by the same factor on its own length and speed, each keeping its own start.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// (start, duration, speed) of `clip`.
    fn state(&mut self, clip: u64) -> (Tick, Tick, f64) {
        let s = self.harness.state();
        s.session.active_sequence().unwrap().find_item(ClipId(clip)).map(|(_, it)| (it.start, it.duration, it.speed)).unwrap()
    }

    /// Press at `at`, move right by `dx` a few pixels a frame, release; Shift held through it when `shift`.
    fn edge_drag(&mut self, at: egui::Pos2, dx: f32, shift: bool) {
        self.edge_drag_with(at, dx, shift, |_| {});
    }

    /// [`Self::edge_drag`] with `meanwhile` run while the pointer rests at the end of the drag, before the release.
    fn edge_drag_with(&mut self, at: egui::Pos2, dx: f32, shift: bool, meanwhile: impl FnOnce(&mut Self)) {
        let mods = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
        let push = |d: &mut Self, e: egui::Event| d.harness.input_mut().events.push(e);
        push(self, egui::Event::ModifiersChanged(mods));
        push(self, egui::Event::PointerMoved(at));
        self.frames(1);
        push(self, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
        self.frames(1);
        let steps = 40;
        let mut p = at;
        for _ in 0..steps {
            p.x += dx / steps as f32;
            push(self, egui::Event::PointerMoved(p));
            self.frames(1);
        }
        meanwhile(self);
        push(self, egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
        self.frames(2);
        push(self, egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(3);
    }
}

/// The first two clips of V1 selected, the third lifted out so there is room after them: (first, second).
fn two_selected() -> (Driver, u64, u64) {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1000.0)));
    let ids: Vec<u64> = d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| it.id.0).collect();
    d.exec("timeline.select", json!({"clips": [ids[2]]}));
    d.exec("edit.clear", json!({}));
    d.exec("timeline.select", json!({"clips": [ids[0], ids[1]]}));
    d.ok("ui.set", json!({"tool": "RateStretch"}));
    d.frames(3);
    (d, ids[0], ids[1])
}

/// The first and third clips of V1 selected with the others lifted out, so the two have a gap between them and room to
/// grow: (first, second selected).
fn two_apart() -> (Driver, u64, u64) {
    let mut d = Driver::open(demo_session(), builder().with_size(egui::vec2(1600.0, 1000.0)));
    let ids: Vec<u64> = d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|it| it.id.0).collect();
    let others: Vec<u64> = ids.iter().copied().enumerate().filter(|(n, _)| *n != 0 && *n != 2).map(|(_, id)| id).collect();
    d.exec("timeline.select", json!({"clips": others}));
    d.exec("edit.clear", json!({}));
    d.exec("timeline.select", json!({"clips": [ids[0], ids[2]]}));
    d.ok("ui.set", json!({"tool": "RateStretch"}));
    d.frames(3);
    (d, ids[0], ids[2])
}

/// Shift-dragging a selected clip's Out edge grows both selected clips by the same factor, each keeping its own start,
/// so the gap between them stays open and neither is carried to another place.
#[test]
fn shift_dragging_an_edge_stretches_every_selected_clip_and_keeps_each_start() {
    let (mut d, first, second) = two_apart();
    let before = (d.state(first), d.state(second));
    let edge = d.ok("ui.timeline.locate", json!({"clip": second, "edge": "out"}));
    let at = egui::pos2(edge["x"].as_f64().unwrap() as f32 - 1.0, edge["y"].as_f64().unwrap() as f32);
    d.edge_drag(at, 60.0, true);
    let after = (d.state(first), d.state(second));
    assert_eq!(after.0.0, before.0.0, "the first clip keeps its start");
    assert_eq!(after.1.0, before.1.0, "the dragged clip keeps its start");
    assert!(after.1.1 > before.1.1, "the dragged clip got longer: {before:?} then {after:?}");
    assert!(after.0.1 > before.0.1, "the other selected clip got longer too: {before:?} then {after:?}");
    assert!(after.0.0 + after.0.1 <= after.1.0, "the gap between them stays open");
    let factor = |b: Tick, a: Tick| a.0 as f64 / b.0 as f64;
    assert!((factor(before.0.1, after.0.1) - factor(before.1.1, after.1.1)).abs() < 0.05, "both by the same factor");
    assert!(after.0.2 < before.0.2 && after.1.2 < before.1.2, "both play slower");
}

/// Without Shift the Rate Stretch tool still stretches the dragged clip alone.
#[test]
fn without_shift_only_the_dragged_clip_stretches() {
    let (mut d, first, second) = two_selected();
    let before = d.state(first);
    let edge = d.ok("ui.timeline.locate", json!({"clip": second, "edge": "out"}));
    let at = egui::pos2(edge["x"].as_f64().unwrap() as f32 - 1.0, edge["y"].as_f64().unwrap() as f32);
    let second_before = d.state(second);
    d.edge_drag(at, 60.0, false);
    assert!(d.state(second).1 > second_before.1, "the dragged clip stretched");
    assert_eq!(d.state(first), before, "the other selected clip stays as it was");
}

/// A script that selects another clip in place of one of the stretched ones while the pointer rests: the release stretches the
/// clips the drag showed, and leaves the one it did not show alone.
#[test]
fn a_shift_drag_releases_on_the_block_it_showed() {
    let (mut d, first, second) = two_selected();
    let other = d.app().session.active_sequence().unwrap().video_tracks[0].items[2].id.0;
    let before = (d.state(first), d.state(second), d.state(other));
    let edge = d.ok("ui.timeline.locate", json!({"clip": second, "edge": "out"}));
    let at = egui::pos2(edge["x"].as_f64().unwrap() as f32 - 1.0, edge["y"].as_f64().unwrap() as f32);
    // shorter: the clips are adjacent, and each keeps its own start, so there is no room to grow
    d.edge_drag_with(at, -60.0, true, |d| {
        d.exec("timeline.select", json!({"clips": [second, other]}));
        assert_eq!(d.state(second), before.1, "the drag still runs");
    });
    assert!(d.state(second).1 < before.1.1, "the dragged clip got shorter");
    assert!(d.state(first).1 < before.0.1, "and so did the clip shown with it");
    assert_eq!(d.state(other), before.2, "the clip selected meanwhile was never shown stretched: it stays");
}
