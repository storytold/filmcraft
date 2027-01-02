//! Headless UI test of track colour labels (#1186): the track header's colour strip opens the
//! label menu; the label tints the header and the lane and is an undoable track setting.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write `track-color-*.png`.

#![allow(dead_code)]

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    /// A click on the middle of a track header's colour strip, which opens the label menu.
    fn open_strip(&mut self, track: &str) {
        let r = self.expect_rect(&format!("timeline.track.{track}.color"));
        self.ok("ui.click", json!({"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0}));
        self.frames(3);
    }

    /// Chooses the open menu's entry named `name`.
    fn pick(&mut self, name: &str) {
        self.ok("ui.click", json!({"label": name}));
        self.frames(3);
    }
}

fn label(d: &mut Driver, kind: &str, index: usize) -> Value {
    d.exec("sequence.inspect", json!({}))[kind][index]["label"].clone()
}

#[test]
fn the_track_header_strip_sets_a_colour_label() {
    let mut d = Driver::demo();
    assert_eq!(label(&mut d, "video", 0), json!(null));
    let ids = d.ids("timeline.track.");
    for id in ["timeline.track.V1.color", "timeline.track.A1.color"] {
        assert!(ids.iter().any(|i| i == id), "{id} missing from {ids:?}");
    }
    // the strip sits left of the source patch, inside the header
    let strip = d.element("timeline.track.V1.color").unwrap();
    let patch = d.element("timeline.track.V1.sourcePatch").unwrap();
    assert!(strip[0] + strip[2] <= patch[0], "strip {strip:?} overlaps the source patch {patch:?}");
    d.open_strip("V1");
    d.pick("Forest");
    assert_eq!(label(&mut d, "video", 0), json!("Forest"));
    // audio tracks too
    d.open_strip("A1");
    d.pick("Mango");
    assert_eq!(label(&mut d, "audio", 0), json!("Mango"));
    d.snapshot("track-color-labels", None);
    // None clears; undo brings it back
    d.open_strip("V1");
    d.pick("None");
    assert_eq!(label(&mut d, "video", 0), json!(null));
    d.exec("edit.undo", json!({}));
    assert_eq!(label(&mut d, "video", 0), json!("Forest"));
}
