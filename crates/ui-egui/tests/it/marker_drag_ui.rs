//! Headless UI tests of dropping a marker dragged on the Timeline ruler: the frame that takes the release draws it
//! where it landed, with no flash back to where the drag started.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag_by, rect_of};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 60.0))
    }

    /// A marker at frame 48 lasting `frames`, and the Timeline focused: on a frame, as a marker added at the playhead is.
    fn add_marker(&mut self, frames: i64) -> u64 {
        self.ok("ui.set", json!({"focused": "Timeline"}));
        let id = self.exec("markers.add", json!({"frame": 48, "name": "Dragged", "durationFrames": frames}))["marker"].as_u64().unwrap();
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

/// The frame that takes the release draws the marker where it was dropped: it never flashes back to where it started.
#[test]
fn a_dropped_marker_is_drawn_where_it_landed_on_the_release_frame() {
    let mut d = Driver::demo();
    let id = d.add_marker(0);
    let suffix = format!("marker.{id}");
    let at = d.element_center(&suffix);
    // the release is queued, not yet run: the next frame is the one that takes it
    pointer_drag_by(&mut d, at, 120.0, 0.0, 12, 0);
    d.frames(1);
    let landed = d.element_center(&suffix);
    assert!(landed.x > at.x + 60.0, "the release frame draws the marker at its drop: {at:?} -> {landed:?}");
}

/// A range marker's end dropped further right is drawn there on the release frame too.
#[test]
fn a_dropped_marker_end_is_drawn_where_it_landed_on_the_release_frame() {
    let mut d = Driver::demo();
    let id = d.add_marker(60);
    let suffix = format!("markerEnd.{id}");
    let at = d.element_center(&suffix);
    pointer_drag_by(&mut d, at, 120.0, 0.0, 12, 0);
    d.frames(1);
    let landed = d.element_center(&suffix);
    assert!(landed.x > at.x + 60.0, "the release frame draws the end at its drop: {at:?} -> {landed:?}");
}
