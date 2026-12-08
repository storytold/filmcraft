//! Headless UI tests of pressing a marker on the Timeline ruler: the press selects the marker and leaves the playhead,
//! and Clear Selected Marker then clears that marker rather than the one at the playhead.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag_by, rect_of};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 60.0))
    }

    fn has_marker(&self, id: u64) -> bool {
        self.harness.state().session.active_sequence().unwrap().markers.iter().any(|m| m.id.0 == id)
    }

    /// A point marker at `frame`, with the Timeline focused.
    fn add_marker(&mut self, frame: i64) -> u64 {
        self.ok("ui.set", json!({"focused": "Timeline"}));
        let id = self.exec("markers.add", json!({"frame": frame, "name": "Pressed"}))["marker"].as_u64().unwrap();
        self.frames(4);
        id
    }

    /// The middle of the Timeline element whose id ends with `suffix`.
    fn element_center(&mut self, suffix: &str) -> egui::Pos2 {
        let found = self.elements("timeline").into_iter().find(|e| e["id"].as_str().is_some_and(|i| i.ends_with(suffix)));
        let r = rect_of(&found.unwrap_or_else(|| panic!("no timeline element ending with {suffix}")));
        egui::pos2((r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32)
    }
}

/// A click on a marker's flag, or a drag of it, leaves the playhead where it was.
#[test]
fn pressing_or_dragging_a_marker_leaves_the_playhead() {
    let mut d = Driver::demo();
    let id = d.add_marker(48);
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(2);
    let before = d.harness.state().session.playhead();
    let flag = d.element_center(&format!("marker.{id}"));
    pointer_drag_by(&mut d, flag, 0.0, 0.0, 1, 3);
    assert_eq!(d.harness.state().session.playhead(), before, "a click on the marker left the playhead");
    let flag = d.element_center(&format!("marker.{id}"));
    pointer_drag_by(&mut d, flag, 80.0, 0.0, 8, 3);
    assert_eq!(d.harness.state().session.playhead(), before, "a drag of the marker left the playhead");
}

/// Clear Selected Marker clears the clicked marker, not the one under the playhead.
#[test]
fn clear_selected_marker_clears_the_clicked_marker() {
    let mut d = Driver::demo();
    let at_playhead = d.add_marker(0);
    let clicked = d.add_marker(48);
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(2);
    let flag = d.element_center(&format!("marker.{clicked}"));
    pointer_drag_by(&mut d, flag, 0.0, 0.0, 1, 3);
    // the playhead is on the other marker when Clear Selected Marker runs, whatever the click did to it
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(2);
    d.exec("markers.clearCurrent", json!({"target": "program"}));
    d.frames(2);
    assert!(!d.has_marker(clicked), "the clicked marker is cleared");
    assert!(d.has_marker(at_playhead), "the marker at the playhead stays");
}
