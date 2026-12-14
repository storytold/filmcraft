//! Headless UI tests of the Edit Marker dialog (#3023): double-clicking a marker on the Timeline
//! ruler opens it, OK applies the fields in one undo step, Cancel changes nothing.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 60.0))
    }
    fn marker(&self, id: u64) -> filmcraft_project::Marker {
        self.harness.state().session.active_sequence().unwrap().markers.iter().find(|m| m.id.0 == id).unwrap().clone()
    }

    /// One new marker at 2 s (the demo has others), and the Timeline focused.
    fn setup(&mut self) -> u64 {
        self.ok("ui.set", json!({"focused": "Timeline"}));
        let id = self.exec("markers.add", json!({"time": filmcraft_time::Tick::from_seconds_f64(2.0).0, "name": "First"}))["marker"].as_u64().unwrap();
        self.frames(4);
        id
    }

    fn click(&mut self, id: &str, count: u64) {
        if count > 1 {
            // a repeated click goes with a point, not a node
            let r = self.expect_rect(id);
            self.ok("ui.click", json!({"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0, "count": count}));
        } else {
            self.ok("ui.click", json!({"id": id}));
        }
        self.frames(2);
    }

    /// A double click at the middle of the marker's own element, which opens Edit Marker.
    fn double_click_marker(&mut self, id: u64) {
        let suffix = format!("marker.{id}");
        let found = self.elements("timeline").into_iter().find(|e| e["id"].as_str().is_some_and(|i| i.ends_with(&suffix)));
        let r = crate::support::rect_of(&found.unwrap_or_else(|| panic!("no timeline element for marker {id}")));
        self.ok("ui.click", json!({"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0, "count": 2}));
        self.frames(2);
    }

    /// Escape closes the hosted Edit Marker dialog, as its Cancel does.
    fn close_marker_dialog(&mut self) {
        self.ok("ui.key", json!({"key": "Escape"}));
        self.frames(2);
        assert!(self.harness.state().ui.marker_properties.is_none(), "Escape closed Edit Marker");
    }

    fn type_into(&mut self, id: &str, text: &str) {
        self.click(id, 3);
        self.ok("ui.type", json!({"text": text}));
        self.frames(2);
    }
}

fn sequence_markers(d: &Driver) -> usize {
    d.harness.state().session.active_sequence().unwrap().markers.len()
}

/// Opening another project closes an open Edit Marker with its project and says nothing: the status keeps its hint.
#[test]
fn opening_another_project_closes_edit_marker_without_an_error() {
    let mut d = Driver::demo();
    let id = d.setup();
    d.double_click_marker(id);
    assert!(d.harness.state().ui.marker_properties.is_some(), "the double click opened Edit Marker");
    d.exec("file.openDemoProject", json!({"force": true}));
    d.frames(4);
    assert!(d.harness.state().ui.marker_properties.is_none(), "the dialog went with its project");
    let status = d.harness.state().ui.status.to_string();
    assert!(!status.contains("Marker owner is unavailable"), "and no error took the status: {status}");
}

/// Add Marker on the frame of a marker opens that marker's Edit Marker dialog instead of putting a
/// second marker on top of it: from the key, the Timeline's button and the Program monitor's.
#[test]
fn add_marker_on_a_marker_opens_its_dialog() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = sequence_markers(&d);
    for how in ["key", "timeline.toggle.marker", "program.transport.markers.add"] {
        let at = d.marker(id).start;
        d.harness.state_mut().session.set_playhead(at);
        d.ok("ui.set", json!({"focused": "Timeline"}));
        if how == "key" {
            d.ok("ui.key", json!({"key": "M"}));
            d.frames(2);
        } else {
            d.click(how, 1);
        }
        assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(id), "{how}: the marker's dialog");
        assert_eq!(sequence_markers(&d), before, "{how}: no second marker");
        d.close_marker_dialog();
    }
    // a null time is no time to Add Marker, so the playhead's marker opens, and the reply names it
    let at = d.marker(id).start;
    d.harness.state_mut().session.set_playhead(at);
    let reply = d.ok("ui.menu.invoke", json!({"command": "markers.add", "params": {"time": null}}));
    d.frames(2);
    assert_eq!(reply, json!({"dialog": "editMarker", "marker": id}));
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(id));
    assert_eq!(sequence_markers(&d), before, "no second marker");
    d.close_marker_dialog();
    // a script's markers.add is not a key or a button: it adds the marker it asks for
    let reply = d.ok("engine.execute", json!({"command": "markers.add", "params": {"name": "Second"}}));
    d.frames(2);
    assert!(reply["marker"].as_u64().is_some_and(|m| m != id), "{reply}");
    assert!(d.harness.state().ui.marker_properties.is_none(), "no dialog");
    assert_eq!(sequence_markers(&d), before + 1);
}

/// Two markers already stacked on one frame: Add Marker opens the one drawn on top, the later one.
#[test]
fn add_marker_on_stacked_markers_opens_the_top_one() {
    let mut d = Driver::demo();
    let first = d.setup();
    let at = d.marker(first).start;
    let top = d.exec("markers.add", json!({"time": at.0, "name": "Top"}))["marker"].as_u64().unwrap();
    d.frames(2);
    let before = sequence_markers(&d);
    d.harness.state_mut().session.set_playhead(at);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(2);
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(top), "the marker drawn on top");
    assert_eq!(sequence_markers(&d), before, "no third marker");
}

/// Off a marker Add Marker adds one, and a time given to it always adds, even on a marker.
#[test]
fn add_marker_off_a_marker_or_with_a_time_adds_one() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = sequence_markers(&d);
    let at = d.marker(id).start;
    let rate = d.harness.state().session.sequence_rate();
    d.harness.state_mut().session.set_playhead(at + rate.frame_duration());
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(2);
    assert_eq!(sequence_markers(&d), before + 1, "a frame later is off the marker");
    assert!(d.harness.state().ui.marker_properties.is_none());
    d.ok("ui.menu.invoke", json!({"command": "markers.add", "params": {"time": at.0}}));
    d.frames(2);
    assert_eq!(sequence_markers(&d), before + 2, "a time given adds");
    assert!(d.harness.state().ui.marker_properties.is_none());
}

/// The Source monitor's Add Marker does the same with the clip's markers.
#[test]
fn add_marker_in_the_source_monitor_on_a_marker_opens_its_dialog() {
    use filmcraft_ui_egui::panels::marker_properties::Owner;
    let mut d = Driver::demo();
    d.exec("source.open", json!({"item": 5}));
    d.frames(4);
    let id = d.exec("markers.add", json!({"target": "source"}))["marker"].as_u64().unwrap();
    d.frames(2);
    let count = |d: &Driver| filmcraft_engine::clip_ops::source_view(&d.harness.state().session, filmcraft_project::ItemId(5)).unwrap().markers.len();
    let before = count(&d);
    d.click("source.transport.markers.add", 1);
    let draft = d.harness.state().ui.marker_properties.as_ref().map(|m| (m.marker, m.owner));
    assert_eq!(draft, Some((id, Owner::Source(5))), "the clip marker's dialog");
    assert_eq!(count(&d), before, "no second marker on the clip");
}

/// Renaming a marker keeps a duration the dialog cannot show exactly: one that is not a whole number
/// of frames, and one beyond the duration control's range.
#[test]
fn ok_keeps_a_duration_that_was_not_edited() {
    for ticks in [|frame: i64| frame * 10 + 1, |frame: i64| frame * 20_000_000] {
        let mut d = Driver::demo();
        let id = d.setup();
        let frame = d.harness.state().session.sequence_rate().tick_of(1).0;
        let want = filmcraft_time::Tick(ticks(frame));
        d.harness
            .state_mut()
            .session
            .edit_sequence("Set duration", |q, _, _| {
                q.markers.iter_mut().filter(|m| m.id.0 == id).for_each(|m| m.duration = want);
                Ok(())
            })
            .expect("set the duration");
        d.double_click_marker(id);
        d.type_into("markerProperties.name", "Renamed");
        d.click("markerProperties.apply", 1);
        let m = d.marker(id);
        assert_eq!((m.name.as_str(), m.duration), ("Renamed", want), "only the name changed");
    }
}

/// A marker menu's Edit Marker… and Custom Color… open the marker of the owner the menu names, a
/// source clip's marker included, whichever panel has the focus.
#[test]
fn edit_marker_from_a_menu_opens_the_named_owners_marker() {
    use filmcraft_ui_egui::panels::marker_properties::Owner;
    for extra in [json!({}), json!({"customColor": true})] {
        let mut d = Driver::demo();
        d.exec("source.open", json!({"item": 5}));
        d.frames(4);
        let id = d.exec("markers.add", json!({"target": "source"}))["marker"].as_u64().unwrap();
        // the Timeline (not the Source monitor) has the focus, as with the Markers panel scoped to Source
        d.ok("ui.set", json!({"focused": "Timeline"}));
        d.frames(2);
        let mut params = json!({"target": "source", "item": 5, "marker": id});
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        d.ok("ui.menu.invoke", json!({"id": "markers.properties", "params": params}));
        d.frames(2);
        let draft = d.harness.state().ui.marker_properties.as_ref().map(|m| (m.marker, m.owner));
        assert_eq!(draft, Some((id, Owner::Source(5))), "the clip marker's dialog for {params}");
    }
}

/// The sequence's frame rate changing under an open Edit Marker closes it with a word: its times are
/// frames at the old rate, and a save would put the marker somewhere other than shown.
#[test]
fn a_frame_rate_change_closes_edit_marker() {
    let mut d = Driver::demo();
    let id = d.setup();
    d.double_click_marker(id);
    assert!(d.harness.state().ui.marker_properties.is_some(), "the double click opened Edit Marker");
    let before = d.marker(id);
    let fps = d.harness.state().session.sequence_rate().as_f64();
    d.exec("sequence.settings", json!({"fps": if (fps - 30.0).abs() < 0.5 { 25.0 } else { 30.0 }}));
    d.frames(4);
    assert!(d.harness.state().ui.marker_properties.is_none(), "the dialog closed");
    let status = d.harness.state().ui.status.to_string();
    assert!(status.contains("frame rate"), "and said why: {status}");
    assert_eq!(d.marker(id), before, "the marker did not move");
}
