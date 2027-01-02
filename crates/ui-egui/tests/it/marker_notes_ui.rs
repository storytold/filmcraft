//! Headless UI tests of Marker Notes (#5175): while the Program playhead is parked on a sequence
//! marker, its name and notes are written over the picture; the wrench menu turns them off.
//! Landing on markers is announced once; a picture hidden in any way and shown again announces
//! them again; a resized monitor does not.

use egui_kittest::kittest::{By, NodeT, Queryable};
use filmcraft_engine::autosave::MarkerNotesPosition;
use serde_json::{Value, json};

use crate::support::{Drive, Launch, builder, demo_session, driver};

driver! {
    Driver
}

impl Driver {
    /// A marker `frames` long (0 = a point marker) at sequence frame `at`.
    fn marker(&mut self, at: i64, frames: i64, name: &str, comment: &str) -> u64 {
        let rate = self.harness.state().session.sequence_rate();
        let p = json!({"time": rate.tick_of(at).0, "name": name, "comment": comment, "durationFrames": frames});
        self.exec("markers.add", p)["marker"].as_u64().expect("marker id")
    }

    /// Parks the playhead on sequence frame `frame` and returns the notes shown over the picture.
    fn notes_at(&mut self, frame: i64) -> Vec<(String, String, [f64; 4])> {
        self.exec("playhead.set", json!({"frame": frame}));
        self.frames(3);
        let picture = self.ok("ui.elements", json!({"prefix": "program.picture"}));
        let picture = rect(&picture.as_array().expect("elements")[0]);
        let notes = self.ok("ui.elements", json!({"prefix": "program.markerNotes."}));
        notes
            .as_array()
            .expect("elements")
            .iter()
            .map(|e| {
                let r = rect(e);
                assert!(
                    r[0] >= picture[0] && r[1] >= picture[1] && r[0] + r[2] <= picture[0] + picture[2] + 0.5 && r[1] + r[3] <= picture[1] + picture[3] + 0.5,
                    "the notes stay inside the picture: {r:?} in {picture:?}"
                );
                (e["id"].as_str().unwrap_or_default().to_owned(), e["label"].as_str().unwrap_or_default().to_owned(), r)
            })
            .collect()
    }

    /// The demo project with time passing between frames, so announcements end; frames 1/600 s
    /// apart keep an announcement up for many frames while the tests look for it.
    fn timed() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 600.0))
    }

    /// Whether a polite live region holds a node whose name contains `text`.
    fn announced(&self, text: &str) -> bool {
        let live = By::new().predicate(|n| n.live() == egui::accesskit::Live::Polite);
        self.harness.query_all(live).any(|region| {
            let mut stack = vec![region];
            while let Some(node) = stack.pop() {
                if node.accesskit_node().label().is_some_and(|label| label.contains(text)) {
                    return true;
                }
                stack.extend(node.children());
            }
            false
        })
    }

    /// Waits until `text` is announced, then until the live region has let it go.
    fn heard(&mut self, what: &str, text: &str) {
        self.wait_until(&format!("{what}: the announcement"), |d| d.announced(text));
        self.wait_until(&format!("{what}: the announcement to end"), |d| !d.announced(text));
    }

    /// The number of plates over the picture, or none when the picture is not shown.
    fn plates(&mut self) -> Option<usize> {
        let picture = self.ok("ui.elements", json!({"prefix": "program.picture"}));
        if picture.as_array().is_none_or(Vec::is_empty) {
            return None;
        }
        self.ok("ui.elements", json!({"prefix": "program.markerNotes."})).as_array().map(Vec::len)
    }

    /// A pointer or key event, then a frame.
    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }
}

/// The notes of the parked marker below: what the announcements are looked for by.
const NOTES: &str = "Typo in the second line";

/// Parks on a marker and hears it once; then `hide` hides the Program picture and `show` shows it
/// again, and the same marker is announced again.
fn announced_again_after(what: &str, d: &mut Driver, hide: impl FnOnce(&mut Driver), show: impl FnOnce(&mut Driver)) {
    assert_eq!(d.notes_at(48).len(), 1, "{what}: the plate shows");
    d.heard(what, NOTES);
    d.frames(20);
    assert!(!d.announced(NOTES), "{what}: staying parked announces nothing more");
    hide(d);
    d.frames(5);
    assert!(d.ok("ui.elements", json!({"prefix": "program.markerNotes."})).as_array().is_some_and(Vec::is_empty), "{what}: hidden");
    show(d);
    d.frames(5);
    // the picture's return alone, not a move of the playhead, announces it
    let frame = d.harness.state().session.sequence_rate().frame_at(d.harness.state().session.playhead());
    assert_eq!(frame, 48, "{what}: the playhead stays on the marker");
    assert_eq!(d.plates(), Some(1), "{what}: the plate shows again");
    assert!(d.announced(NOTES), "{what}: the marker is announced again");
}

fn rect(e: &Value) -> [f64; 4] {
    let r = e["rect"].as_array().expect("rect");
    [0, 1, 2, 3].map(|i| r[i].as_f64().unwrap_or_default())
}

#[test]
fn the_notes_of_the_marker_under_the_parked_playhead_are_written_over_the_picture() {
    let mut d = Driver::demo();
    let point = d.marker(48, 0, "Fix caption", "Typo in the second line");
    let range = d.marker(96, 24, "", "Trim this shot");
    d.marker(150, 0, "", "");

    let shown = d.notes_at(48);
    assert_eq!(shown.len(), 1, "one marker under the playhead: {shown:?}");
    assert_eq!(shown[0].0, format!("program.markerNotes.{point}"));
    assert!(shown[0].1.contains("Fix caption") && shown[0].1.contains("Typo in the second line"), "name and notes: {}", shown[0].1);
    assert!(d.notes_at(49).is_empty(), "gone one frame after a point marker");

    for frame in [96, 108, 119] {
        let shown = d.notes_at(frame);
        assert!(shown.len() == 1 && shown[0].1.contains("Trim this shot"), "inside the range marker at {frame}: {shown:?}");
        assert_eq!(shown[0].0, format!("program.markerNotes.{range}"));
    }
    assert!(d.notes_at(120).is_empty(), "gone after the range marker's last frame");
    assert!(d.notes_at(150).is_empty(), "a marker with no name or notes has nothing to show");

    // coincident markers are all shown while they fit, stacked, not drawn over each other
    for name in ["Second note", "Third note"] {
        d.marker(48, 0, name, "");
    }
    d.marker(48, 0, "Fourth note", &"a long note that has to wrap ".repeat(8));
    let shown = d.notes_at(48);
    assert_eq!(shown.len(), 4, "all four coincident markers: {shown:?}");
    // in the picture's top left corner unless moved, stacked down from the first marker
    let picture = d.ok("ui.elements", json!({"prefix": "program.picture"}));
    let picture = rect(&picture.as_array().expect("elements")[0]);
    let first = shown.iter().find(|s| s.0 == format!("program.markerNotes.{point}")).expect("the first marker's plate").2;
    assert!(first[0] - picture[0] < picture[2] * 0.1 && first[1] - picture[1] < picture[3] * 0.1, "in the top left corner: {first:?} in {picture:?}");
    // down the picture in marker order (markers added at one time need not keep the order they were added in)
    let order: Vec<String> = d.harness.state().session.active_sequence().expect("a sequence").markers.iter().map(|m| m.id.0.to_string()).collect();
    let place = |key: &str| order.iter().position(|id| key.ends_with(&format!(".{id}")));
    for (key, _, r) in &shown {
        for (other, _, o) in &shown {
            assert_eq!(place(key) < place(other), r[1] < o[1], "in marker order: {key} at {r:?}, {other} at {o:?}");
        }
        assert!((r[0] - first[0]).abs() < 0.5, "one left edge: {r:?}, {first:?}");
        assert!(r[2] <= picture[2] * 0.5 + 0.5, "at most half the picture wide: {r:?} in {picture:?}");
    }
    for (i, a) in shown.iter().enumerate() {
        for b in &shown[i + 1..] {
            let (a, b) = (a.2, b.2);
            assert!(a[1] + a[3] <= b[1] || b[1] + b[3] <= a[1], "the plates do not overlap: {a:?} {b:?}");
        }
    }
}

#[test]
fn the_wrench_menu_turns_marker_notes_off_and_on() {
    let mut d = Driver::demo();
    d.marker(48, 0, "Fix caption", "");
    assert_eq!(d.notes_at(48).len(), 1, "on by default");

    d.ok("ui.click", json!({"id": "program.settings"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "program.settings.markerNotes"}));
    d.frames(2);
    assert!(d.notes_at(48).is_empty(), "turned off from the wrench menu");

    d.ok("ui.menu.invoke", json!({"id": "view.markerNotes", "params": {"enabled": true}}));
    assert_eq!(d.notes_at(48).len(), 1, "turned back on through automation");
}

#[test]
fn the_wrench_menu_moves_marker_notes_and_the_place_is_kept() {
    let dir = tempfile::tempdir().expect("a folder");
    let prefs = dir.path().join("preferences.json");
    let mut session = demo_session();
    session.prefs_path = Some(prefs.clone());
    let mut d = Driver::open(session, builder());
    d.marker(48, 0, "Fix caption", NOTES);
    d.ok("ui.menu.invoke", json!({"id": "view.markerNotes", "params": {"enabled": false}}));
    let centre = |r: [f64; 4]| (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let picture = d.ok("ui.elements", json!({"prefix": "program.picture"}));
    let middle = centre(rect(&picture.as_array().expect("elements")[0]));

    d.ok("ui.click", json!({"id": "program.settings"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "program.settings.markerNotesPosition"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "program.settings.markerNotes.bottomRight"}));
    d.frames(3);
    let shown = d.notes_at(48);
    assert_eq!(shown.len(), 1, "choosing a place turns the notes on");
    let at = centre(shown[0].2);
    assert!(at.0 > middle.0 && at.1 > middle.1, "at the bottom right: {at:?} about {middle:?}");

    // more notes stack upwards from the bottom, still in marker order from the top
    let one = shown[0].2;
    d.marker(48, 0, "Second note", "");
    let order: Vec<String> = d.harness.state().session.active_sequence().expect("a sequence").markers.iter().map(|m| m.id.0.to_string()).collect();
    let mut two = d.notes_at(48);
    two.sort_by_key(|(key, _, _)| order.iter().position(|id| key.ends_with(&format!(".{id}"))));
    assert_eq!(two.len(), 2);
    let (high, low) = (two[0].2, two[1].2);
    let end = |r: [f64; 4]| r[1] + r[3];
    assert!(end(high) <= low[1] && (end(low) - end(one)).abs() < 1.0, "the stack ends where one plate did: {two:?}, {one:?}");
    // the next start has the place, and that the notes were turned off
    d.ok("ui.menu.invoke", json!({"id": "view.markerNotes", "params": {"enabled": false}}));
    let next = filmcraft_engine::autosave::Preferences::load(&prefs);
    assert_eq!(next.monitor, filmcraft_engine::autosave::MonitorPrefs { marker_notes: false, marker_notes_position: MarkerNotesPosition::BottomRight });

    d.ok("ui.menu.invoke", json!({"id": "view.markerNotes.topCenter"}));
    // each plate is centred, whatever its width
    for (_, _, r) in d.notes_at(48) {
        let at = centre(r);
        assert!((at.0 - middle.0).abs() < 1.0 && at.1 < middle.1, "at the top centre: {at:?} about {middle:?}");
    }
}

#[test]
fn marker_notes_are_announced_again_after_cinema() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    announced_again_after(
        "Cinema",
        &mut d,
        |d| drop(d.ok("ui.menu.invoke", json!({"id": "view.fullScreenProgram"}))),
        |d| drop(d.ok("ui.menu.invoke", json!({"id": "view.fullScreenProgram"}))),
    );
}

#[test]
fn marker_notes_are_announced_again_after_no_sequence_was_open() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    let sequence = d.harness.state().session.state.active_sequence.expect("a sequence").0;
    announced_again_after(
        "no sequence open",
        &mut d,
        |d| drop(d.exec("sequence.close", json!({}))),
        |d| drop(d.exec("sequence.open", json!({"item": sequence}))),
    );
}

#[test]
fn marker_notes_are_announced_again_after_the_panel_was_closed() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    announced_again_after(
        "the panel closed",
        &mut d,
        |d| drop(d.ok("ui.panel.close", json!({"panel": "Program"}))),
        |d| drop(d.ok("ui.panel.show", json!({"panel": "Program"}))),
    );
}

#[test]
fn marker_notes_are_announced_again_after_the_trim_monitor() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    let clip = d.harness.state().session.active_sequence().expect("a sequence").video_tracks[0].items[0].id.0;
    announced_again_after(
        "the Trim Monitor",
        &mut d,
        |d| drop(d.ok("engine.execute", json!({"command": "trim.selectEditPoint", "params": {"clip": clip, "edge": "out", "kind": "roll"}}))),
        |d| drop(d.ok("engine.execute", json!({"command": "trim.clear", "params": {}}))),
    );
}

#[test]
fn marker_notes_are_announced_again_after_the_multicam_preview_was_hidden() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    // the multicam grid shows the picture as its preview; without the preview the picture is hidden
    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView", "params": {"enabled": true}}));
    announced_again_after(
        "the multicam preview",
        &mut d,
        |d| drop(d.exec("multicam.showPreviewMonitor", json!({"enabled": false}))),
        |d| drop(d.exec("multicam.showPreviewMonitor", json!({"enabled": true}))),
    );
}

#[test]
fn playback_hides_the_plates_and_stopping_on_the_marker_announces_it_again() {
    let mut d = Driver::timed();
    d.marker(48, 0, "Fix caption", NOTES);
    announced_again_after(
        "playback",
        &mut d,
        |d| drop(d.ok("ui.set", json!({"playback": {"hold": true, "frame": 48}}))),
        |d| drop(d.ok("ui.set", json!({"playback": null}))),
    );
}

#[test]
fn marker_notes_are_announced_again_after_the_slip_monitor() {
    let mut session = demo_session();
    session.execute("sequence.snap", json!({"on": false})).expect("snapping off");
    let mut d = Driver::open(session, builder().with_step_dt(1.0 / 600.0));
    d.marker(48, 0, "Fix caption", NOTES);
    // a V1 clip's middle, where the Slip tool takes a drag
    let id = format!("timeline.clip.{}", d.harness.state().session.active_sequence().expect("a sequence").video_tracks[0].items[1].id.0);
    let els = d.ok("ui.elements", json!({"prefix": id}));
    let r = rect(els.as_array().expect("elements").iter().find(|e| e["id"] == id.as_str()).expect("the clip"));
    let at = egui::pos2((r[0] + r[2] / 2.0) as f32, (r[1] + 8.0) as f32);
    announced_again_after(
        "the Slip Monitor",
        &mut d,
        |d| {
            d.send(egui::Event::Key { key: egui::Key::Y, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
            d.send(egui::Event::Key { key: egui::Key::Y, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() });
            d.send(egui::Event::PointerMoved(at));
            d.send(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
            d.send(egui::Event::PointerMoved(at + egui::vec2(8.0, 0.0)));
            assert!(d.harness.state().tl.preview.slip().is_some(), "the slip drag started");
        },
        |d| {
            // back where it started: the slip changes nothing
            d.send(egui::Event::PointerMoved(at));
            d.send(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        },
    );
}

#[test]
fn a_resized_monitor_announces_nothing_new() {
    let mut d = Driver::timed();
    let names = ["First note", "Second note", "Third note", "Fourth note"];
    for name in names {
        d.marker(48, 0, name, "");
    }
    assert_eq!(d.notes_at(48).len(), 4, "all four plates fit");
    d.heard("four markers", "Fourth note");
    // a window too short for all four plates draws fewer, the picture still shown; what is under
    // the playhead is unchanged
    let size = d.harness.ctx.content_rect().size();
    let mut fewer = None;
    for height in (300..900).rev().step_by(40) {
        d.harness.set_size(egui::vec2(size.x, height as f32));
        d.frames(5);
        for name in names {
            assert!(!d.announced(name), "a resize announces nothing: {name} at {height} high");
        }
        if let Some(n) = d.plates().filter(|n| (1..4).contains(n)) {
            fewer = Some((height, n));
            break;
        }
    }
    let (height, n) = fewer.expect("a window height that fits some of the plates, not all");
    let more = d.ok("ui.elements", json!({"prefix": "program.markerNotesMore"}));
    // in whatever language the interface shows
    let text = more[0]["label"].as_str().unwrap_or_default();
    assert!(text.contains(&(4 - n).to_string()), "the picture says how many notes are left out: {text:?}");
    let picture = d.ok("ui.elements", json!({"prefix": "program.picture"}));
    let (picture, count) = (rect(&picture[0]), rect(&more[0]));
    for side in [0, 1] {
        assert!(count[side] >= picture[side] && count[side] + count[side + 2] <= picture[side] + picture[side + 2], "inside: {count:?} in {picture:?}");
    }
    for (_, _, r) in d.notes_at(48) {
        assert!(r[1] + r[3] <= count[1], "under the plates: {count:?}, {r:?}");
    }
    assert!((1..4).contains(&n), "{n} plates at {height} high");
    for name in names {
        assert!(!d.announced(name), "a resize announces nothing: {name}");
    }
    d.harness.set_size(size);
    d.frames(5);
    assert_eq!(d.notes_at(48).len(), 4);
    assert!(!d.has("program.markerNotesMore"), "nothing is left out any more");
    for name in names {
        assert!(!d.announced(name), "nor does the window growing back: {name}");
    }
}

#[test]
fn each_plate_is_one_accessibility_node() {
    let mut d = Driver::timed();
    let first = d.marker(48, 0, "Fix caption", NOTES);
    let second = d.marker(48, 0, "", "Trim this shot");
    assert_eq!(d.notes_at(48).len(), 2);
    // after the announcement ends, the plate's text is only on the plate's own node, a Label named
    // by label and by value (a screen reader reads a Label's value)
    d.heard("two markers", "Trim this shot");
    let tree = d.ok("ui.accessTree", json!({}));
    let labels = [format!("Fix caption: {NOTES}"), "Trim this shot".to_owned()];
    for label in &labels {
        let holds = |n: &&Value| ["name", "value"].iter().any(|key| n[key].as_str() == Some(label.as_str()));
        let nodes: Vec<&Value> = tree["nodes"].as_array().expect("nodes").iter().filter(holds).collect();
        assert_eq!(nodes.len(), 1, "one node for the plate {label:?}: {nodes:?}");
        assert_eq!(nodes[0]["role"], "Label", "the plate reads as a label: {nodes:?}");
        assert_eq!(nodes[0]["value"].as_str(), Some(label.as_str()), "a screen reader reads the label's value: {nodes:?}");
    }
    // in marker order under their parent, as they stand on screen and are announced
    let nodes = tree["nodes"].as_array().expect("nodes");
    let node_of = |label: &str| nodes.iter().find(|n| n["name"].as_str() == Some(label)).and_then(|n| n["id"].as_u64()).expect("the plate's node");
    let (a, b) = (node_of(&labels[0]), node_of(&labels[1]));
    let siblings = nodes
        .iter()
        .filter_map(|n| n["children"].as_array())
        .map(|children| children.iter().filter_map(Value::as_u64).collect::<Vec<u64>>())
        .find(|children| children.contains(&a) && children.contains(&b))
        .expect("the plates share a parent");
    // the sequence's marker order (markers added at one time need not keep the order they were added in)
    let order: Vec<u64> = d.harness.state().session.active_sequence().expect("a sequence").markers.iter().map(|m| m.id.0).collect();
    let in_markers = |id: u64| order.iter().position(|m| *m == id);
    let in_tree = |node: u64| siblings.iter().position(|c| *c == node);
    assert_eq!(in_markers(first) < in_markers(second), in_tree(a) < in_tree(b), "the plates' nodes follow the markers' order: {siblings:?}");
    let keys: Vec<String> = d.notes_at(48).into_iter().map(|(id, _, _)| id).collect();
    for id in [first, second] {
        assert!(keys.contains(&format!("program.markerNotes.{id}")), "each plate keyed by its marker: {keys:?}");
    }
}
