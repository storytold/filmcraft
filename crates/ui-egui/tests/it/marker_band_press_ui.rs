//! #5384: a press on a range marker's band on the Timeline ruler scrubs like the rest of the ruler.
//!
//! The band was hit-tested as the marker itself, so a press there put the playhead on the
//! marker's start (#695), and a drag that began a pixel later put it back under the pointer: the
//! playhead flickered, and a long range marker pulled every press on the ruler's top row to its
//! start. The pentagon still picks the marker (`timeline_hit`'s tests); the band keeps its context
//! menu and dialog (`sequence_ui`).

use crate::support::{Drive, Launch, driver, egui_rect};
use serde_json::json;

driver! {
    Driver
}

impl Driver {
    /// Presses and releases the primary button at `pos` without moving the pointer.
    fn click_at(&mut self, pos: egui::Pos2) {
        for pressed in [true, false] {
            self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
            self.harness.input_mut().events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.frames(2);
        }
    }

    fn playhead(&mut self) -> i64 {
        self.harness.state().session.playhead().0
    }
}

#[test]
fn a_press_on_a_range_band_puts_the_playhead_under_the_pointer() {
    let mut d = Driver::demo_snap_off();
    let frames = d.exec("sequence.inspect", json!({}))["durationFrames"].as_i64().expect("duration");
    d.exec("markers.add", json!({"time": 0, "name": "Whole", "durationFrames": frames}));
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(3);
    let ruler = egui_rect(d.expect_rect("timeline.ruler"));
    // the band's row: 2 to 10 px below the top of the ruler, as `marker_range_rect` draws it
    let on_band = egui::pos2(ruler.center().x, ruler.min.y + 6.0);
    d.click_at(on_band);
    let on_band_tick = d.playhead();
    assert!(on_band_tick > 0, "a press on the band went to the marker's start");
    // the same press below the band lands on the same frame
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(2);
    d.click_at(egui::pos2(on_band.x, ruler.center().y));
    assert_eq!(d.playhead(), on_band_tick);
}

#[test]
fn a_press_beside_a_range_end_on_its_band_scrubs() {
    let mut d = Driver::demo_snap_off();
    let frames = d.exec("sequence.inspect", json!({}))["durationFrames"].as_i64().expect("duration");
    let id = d.exec("markers.add", json!({"frame": frames / 4, "name": "Part", "durationFrames": frames / 4}))["marker"].as_u64().expect("marker id");
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(3);
    let ruler = egui_rect(d.expect_rect("timeline.ruler"));
    let end = egui_rect(d.expect_rect(&format!("timeline.markerEnd.{id}")));
    // 3 px inside the end, on the band: the full flag rectangle reaches here, its painted half does not
    let near_end = egui::pos2(end.center().x - 3.0, ruler.min.y + 6.0);
    d.click_at(near_end);
    let near_end_tick = d.playhead();
    // the same press below the band, where no marker is hit, lands on the same frame
    d.exec("playhead.set", json!({"frame": 0}));
    d.frames(2);
    d.click_at(egui::pos2(near_end.x, ruler.center().y));
    assert_eq!(near_end_tick, d.playhead(), "a press beside the end flag went to the marker's start");
}
