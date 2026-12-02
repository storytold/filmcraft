//! #4324: a flag beside the monitor's timecode while the playhead is on a marker, so an editor
//! cutting to music sees the hit while watching the picture, without looking at the Timeline ruler.

use egui::vec2;
use serde_json::{Value, json};

use crate::support::{Drive, Launch, builder, demo_session, driver};

driver!(Driver);

impl Driver {
    /// The demo project in a window of the given size.
    fn sized(width: f32, height: f32) -> Self {
        Self::open(demo_session(), builder().with_size(vec2(width, height)))
    }

    fn marker(&mut self, params: Value) -> u64 {
        self.exec("markers.add", params)["marker"].as_u64().expect("a marker id")
    }
}

/// Program monitor: the flag appears on a marker's frame, both ends of a range marker, coincident
/// markers all show, and nothing is left as soon as the playhead moves off.
#[test]
fn program_monitor_flags_the_marker_under_the_playhead() {
    let mut d = Driver::demo();
    let rate = d.harness.state().session.sequence_rate();
    let at = rate.tick_of(48);
    let beat = d.marker(json!({"time": at.0, "name": "Beat"}));
    let beat_flag = format!("program.marker.{beat}");
    d.exec("playhead.set", json!({"time": at.0}));
    d.frames(3);
    assert!(d.has(&beat_flag), "the flag shows on the marker's frame");
    // one frame later it is gone
    d.exec("playhead.set", json!({"time": rate.tick_of(49).0}));
    d.frames(3);
    assert!(!d.has(&beat_flag), "the flag clears as soon as the playhead moves off");

    // A range marker flags its start and its end (start + duration).
    let range = d.marker(json!({"time": at.0, "durationFrames": 10, "name": "Range"}));
    let range_flag = format!("program.marker.{range}");
    d.exec("playhead.set", json!({"time": at.0}));
    d.frames(3);
    assert!(d.has(&beat_flag) && d.has(&range_flag), "coincident markers all show");
    d.exec("playhead.set", json!({"time": rate.tick_of(58).0}));
    d.frames(3);
    assert!(d.has(&range_flag), "the end of a range marker flags too");
    assert!(!d.has(&beat_flag), "a marker that ended earlier does not");

    // A marker on another frame does not light up at this one.
    let other = d.marker(json!({"time": rate.tick_of(72).0, "name": "Later"}));
    assert!(!d.has(&format!("program.marker.{other}")), "a marker elsewhere stays hidden");
}

/// The Source monitor shows the same flag for its clip's markers.
#[test]
fn source_monitor_flags_the_marker_under_the_source_playhead() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Source"}));
    d.frames(3);
    let item = d.exec("file.newColorMatte", json!({"color": "#3366ff", "width": 64, "height": 48, "seconds": 4.0}))["item"].as_u64().expect("an item");
    d.exec("source.open", json!({"item": item}));
    let rate = d.harness.state().session.sequence_rate();
    let at = rate.tick_of(12);
    let id = d.marker(json!({"target": "source", "time": at.0, "name": "Clip beat"}));
    let flag = format!("source.marker.{id}");
    d.exec("source.setPlayhead", json!({"time": at.0}));
    d.frames(3);
    assert!(d.has(&flag), "the Source monitor flags its clip's marker");
    d.exec("source.setPlayhead", json!({"time": rate.tick_of(13).0}));
    d.frames(3);
    assert!(!d.has(&flag), "and clears when the source playhead moves off");
}

/// The flags' strip is its own room on the controls row: a wide monitor keeps the whole strip
/// between the zoom and resolution controls, so neither can draw over a flag.
#[test]
fn flags_reserve_their_own_space_between_zoom_and_resolution() {
    let mut d = Driver::demo();
    let rate = d.harness.state().session.sequence_rate();
    let at = rate.tick_of(48);
    let beat = d.marker(json!({"time": at.0, "name": "Beat"}));
    d.exec("playhead.set", json!({"time": at.0}));
    d.frames(3);
    let flag = d.expect_rect(&format!("program.marker.{beat}"));
    let zoom = d.expect_rect("program.zoom");
    let resolution = d.expect_rect("program.resolution");
    assert!(flag[0] >= zoom[0] + zoom[2], "the flag {flag:?} starts after the zoom control {zoom:?}");
    assert!(flag[0] + flag[2] <= resolution[0], "the flag {flag:?} stops before the resolution control {resolution:?}");
}

/// Past the eight flags the strip holds, the rest become one "+N" badge that names them on hover,
/// instead of silently disappearing.
#[test]
fn coincident_markers_past_the_strip_overflow_into_a_counted_badge() {
    let mut d = Driver::sized(1200.0, 900.0);
    let rate = d.harness.state().session.sequence_rate();
    let at = rate.tick_of(48);
    for n in 0..20 {
        d.marker(json!({"time": at.0, "name": format!("Beat {n}")}));
    }
    d.exec("playhead.set", json!({"time": at.0}));
    d.frames(3);
    let shown = d.ids("program.marker.").len();
    let badge = d.find_element("program.markerOverflow").expect("an overflow badge when more than the strip holds");
    assert!(shown < 20, "the strip cannot show all twenty: {shown}");
    assert_eq!(badge["label"], json!(format!("+{}", 20 - shown)), "the badge counts the flags it stands for");
}
