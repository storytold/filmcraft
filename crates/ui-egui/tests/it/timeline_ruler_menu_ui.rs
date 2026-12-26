//! The Timeline ruler's own context menu (#1535): right-clicking the ruler, away from a marker,
//! opens the In/Out and marker menu at the playhead, not the clip menu of an earlier press.

use crate::support::{Drive, Launch, driver};
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

impl Driver {
    /// Centre of an element, from `ui.elements`.
    fn centre(&mut self, id: &str) -> (f64, f64) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
}

/// Mark Selection in the ruler menu marks the span of the selected clips, whatever the playhead.
#[test]
fn mark_selection_in_the_ruler_menu_marks_the_selected_clips() {
    let mut d = Driver::demo();
    let (clip, start, end) = {
        let it = &d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0];
        (it.id.0, it.start, it.end())
    };
    d.ok("engine.execute", json!({"command": "timeline.select", "params": {"clips": [clip], "linked": false}}));
    d.ok("engine.execute", json!({"command": "playhead.set", "params": {"seconds": 7.0}}));
    d.frames(2);
    let (x, y) = d.centre("timeline.ruler");
    d.ok("ui.click", json!({"x": x + 300.0, "y": y, "button": "right"}));
    d.ok("ui.click", json!({"id": "timeline.rulerMenu.markers.markSelection"}));
    let frame = d.harness.state().session.sequence_rate().frame_duration();
    let q = d.harness.state().session.active_sequence().unwrap();
    assert_eq!(q.mark_in, Some(start), "the In point is the selection's start");
    assert_eq!(q.mark_out, Some(end - frame), "the Out point is its last frame");
}
