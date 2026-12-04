//! Headless UI tests of the Edit Marker dialog (#3023): double-clicking a marker on the Timeline
//! ruler opens it, OK applies the fields in one undo step, Cancel changes nothing.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), builder().with_step_dt(1.0 / 60.0))
    }
    fn has_element(&mut self, id: &str) -> bool {
        self.ok("ui.elements", json!({"prefix": id})).as_array().is_some_and(|v| v.iter().any(|e| e["id"] == id))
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
        self.ok("ui.click", json!({"id": id, "count": count}));
        self.frames(2);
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
        d.harness.state_mut().ui.marker_properties = None;
        d.frames(2);
    }
    // a null time is no time to Add Marker, so the playhead's marker opens, and the reply names it
    let at = d.marker(id).start;
    d.harness.state_mut().session.set_playhead(at);
    let reply = d.ok("ui.menu.invoke", json!({"command": "markers.add", "params": {"time": null}}));
    d.frames(2);
    assert_eq!(reply, json!({"dialog": "editMarker", "marker": id}));
    assert_eq!(d.harness.state().ui.marker_properties.as_ref().map(|m| m.marker), Some(id));
    assert_eq!(sequence_markers(&d), before, "no second marker");
    d.harness.state_mut().ui.marker_properties = None;
    d.frames(2);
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

#[test]
fn double_clicking_a_marker_opens_the_dialog_and_ok_applies_the_fields() {
    let mut d = Driver::demo();
    let id = d.setup();
    let undo_before = d.harness.state().session.history.undo.len();
    assert!(!d.has_element("markerProperties.apply"), "no dialog before the double-click");
    d.click(&format!("timeline.marker.{id}"), 1);
    assert!(!d.has_element("markerProperties.apply"), "one click only moves the playhead");
    d.click(&format!("timeline.marker.{id}"), 2);
    assert!(d.has_element("markerProperties.apply"), "a double-click opens Edit Marker");
    d.type_into("markerProperties.name", "Renamed");
    d.type_into("markerProperties.comment", "A note");
    d.click("markerProperties.apply", 1);
    assert!(!d.has_element("markerProperties.apply"), "OK closes the dialog");
    let m = d.marker(id);
    assert_eq!((m.name.as_str(), m.comment.as_str()), ("Renamed", "A note"));
    assert_eq!(d.harness.state().session.history.undo.len(), undo_before + 1, "one OK is one undo step");
}

#[test]
fn cancel_leaves_the_marker_alone() {
    let mut d = Driver::demo();
    let id = d.setup();
    let before = d.marker(id);
    d.click(&format!("timeline.marker.{id}"), 2);
    d.type_into("markerProperties.name", "Nope");
    d.click("markerProperties.cancel", 1);
    assert!(!d.has_element("markerProperties.cancel"));
    assert_eq!(d.marker(id), before);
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
        d.click(&format!("timeline.marker.{id}"), 2);
        d.type_into("markerProperties.name", "Renamed");
        d.click("markerProperties.apply", 1);
        let m = d.marker(id);
        assert_eq!((m.name.as_str(), m.duration), ("Renamed", want), "only the name changed");
    }
}

/// Unified markers overhaul (#1785):
/// - Clip markers render on clips, appear in Markers panel under both `All` and `Clip`, and clicking jumps playhead.
/// - 12-color curated filter bar filters both panel and timeline.
/// - Picking a color updates the default color for subsequent `M` presses.
/// - Dragging ruler markers repositions them in 1 undo step.
/// - Double-clicking a clip marker opens Edit Marker (not Source monitor).
/// - Pressing Delete while a clip marker is selected removes only that marker, keeping the clip intact.
#[test]
fn markers_panel_clip_scope_default_color_drag_and_delete() {
    let mut d = Driver::demo();
    d.exec("markers.clearAll", json!({}));
    d.ok("ui.panel.show", json!({"panel": "Markers"}));
    d.ok("ui.set", json!({"timeline": {"pps": 80.0, "videoTrackHeight": 56.0, "audioTrackHeight": 56.0}, "focused": "Timeline"}));
    d.frames(3);

    // Exactly 12 curated marker filter colors (6 primary/secondary hues x Light/Deep).
    let filter_ids: Vec<_> =
        d.ok("ui.elements", json!({"prefix": "markers.filter."})).as_array().unwrap().iter().filter_map(|e| e["id"].as_str().map(str::to_owned)).collect();
    assert_eq!(filter_ids.len(), 12, "12 curated marker filter swatches: {filter_ids:?}");

    // 1. `M` drops a Sequence marker and highlights it.
    let rate = d.harness.state().session.sequence_rate();
    d.exec("timeline.select", json!({"clips": []}));
    d.exec("playhead.set", json!({"time": rate.tick_of(15).0}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(3);
    assert_eq!(d.harness.state().session.active_sequence().unwrap().markers.len(), 1);
    let seq_mid = d.harness.state().session.active_sequence().unwrap().markers[0].id.0;
    assert_eq!(d.harness.state().ui.selected_marker, Some(filmcraft_ui_egui::state::SelectedMarker::Sequence(seq_mid)));

    // 2. Seed two Clip markers on the first video clip; both appear in Markers panel (`All` & `Clip`).
    let seq_info = d.exec("sequence.inspect", json!({}));
    let v_clip = seq_info["video"][0]["items"][0]["clip"].as_u64().unwrap();
    let v_start = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(v_clip)).unwrap().1.start;
    let clip_m_time = v_start + rate.tick_of(30);
    let clip_m2_time = v_start + rate.tick_of(48);
    let (clip_mid, second_clip_mid) = {
        let s = &mut d.harness.state_mut().session;
        let seq_id = s.state.active_sequence.unwrap();
        let proj = std::sync::Arc::make_mut(&mut s.project);
        let id1 = proj.alloc_id();
        let id2 = proj.alloc_id();
        let seq = proj.sequence_mut(seq_id).unwrap();
        let (_, it) = seq.find_item_mut(filmcraft_project::ClipId(v_clip)).unwrap();
        for (id, tl_t, name) in [(id1, clip_m_time, "First Clip Beat"), (id2, clip_m2_time, "Second Clip Beat")] {
            let media_t = it.moving_source_time_at(tl_t);
            it.markers.push(filmcraft_project::Marker {
                id: filmcraft_project::MarkerId(id),
                start: media_t,
                duration: filmcraft_time::Tick::ZERO,
                name: name.into(),
                comment: String::new(),
                url: String::new(),
                author: String::new(),
                kind: filmcraft_project::MarkerKind::Comment,
                color: filmcraft_project::Label::Green,
                custom_color: None,
            });
        }
        (id1, id2)
    };
    d.frames(3);
    assert!(d.has_element(&format!("markers.row.{seq_mid}")), "All scope shows sequence marker");
    assert!(d.has_element(&format!("markers.row.{clip_mid}")), "All scope shows clip marker");

    // Switch to `Clip` scope with `v_clip` selected: only clip markers shown; clicking row jumps playhead to that frame.
    d.exec("timeline.select", json!({"clips": [v_clip], "linked": false}));
    d.frames(2);
    d.click("markers.scope.Clip", 1);
    assert!(!d.has_element(&format!("markers.row.{seq_mid}")));
    assert!(d.has_element(&format!("markers.row.{clip_mid}")));
    d.exec("playhead.set", json!({"time": 0}));
    d.frames(2);
    d.click(&format!("markers.row.{clip_mid}"), 1);
    assert_eq!(d.harness.state().session.playhead(), clip_m_time, "clicking clip marker row jumps playhead");
    assert_eq!(d.harness.state().ui.selected_marker, Some(filmcraft_ui_egui::state::SelectedMarker::Clip { clip: v_clip, marker: clip_mid }));

    // 3. Double-clicking the clip marker on the timeline opens Edit Marker (renames & changes color -> becomes new default).
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.frames(40);
    let cm_id = format!("timeline.clip.{v_clip}.marker.{clip_mid}");
    let cm_rect = d.ok("ui.elements", json!({"prefix": cm_id.clone()})).as_array().unwrap().iter().find(|e| e["id"] == cm_id).unwrap()["rect"].clone();
    let cm_pos = egui::pos2(
        (cm_rect[0].as_f64().unwrap() + cm_rect[2].as_f64().unwrap() * 0.5) as f32,
        (cm_rect[1].as_f64().unwrap() + cm_rect[3].as_f64().unwrap() * 0.5) as f32,
    );
    d.harness.input_mut().events.push(egui::Event::PointerMoved(cm_pos));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos: cm_pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            d.frames(1);
        }
    }
    d.frames(3);
    assert!(d.has_element("markerProperties.apply"), "double-clicking clip marker opened Edit Marker");
    d.type_into("markerProperties.name", "Hero Cut");
    d.click("markerProperties.preset.Rose", 1);
    d.click("markerProperties.apply", 1);
    let updated = d.harness.state().session.active_sequence().unwrap().find_item(filmcraft_project::ClipId(v_clip)).unwrap().1.markers[0].clone();
    assert_eq!(updated.name, "Hero Cut");
    assert_eq!(updated.color, filmcraft_project::Label::Rose);

    // 4. Next `M` press inherits `Rose` as the new default color.
    d.exec("playhead.set", json!({"time": rate.tick_of(60).0}));
    d.frames(2);
    d.ok("ui.key", json!({"key": "M"}));
    d.frames(3);
    let seq_markers = &d.harness.state().session.active_sequence().unwrap().markers;
    assert_eq!(seq_markers.len(), 2);
    let second_seq = seq_markers.iter().find(|m| m.id.0 != seq_mid).unwrap();
    assert_eq!(second_seq.color, filmcraft_project::Label::Rose);

    // 5. Dragging the ruler marker horizontally moves it in 1 undo step.
    let before_start = d.marker(seq_mid).start;
    let r = d.ok("ui.elements", json!({"prefix": format!("timeline.marker.{seq_mid}")})).as_array().unwrap()[0]["rect"].clone();
    let cx = r[0].as_f64().unwrap() + r[2].as_f64().unwrap() * 0.5;
    let cy = r[1].as_f64().unwrap() + r[3].as_f64().unwrap() * 0.5;
    let from = egui::pos2(cx as f32, cy as f32);
    let to = egui::pos2((cx + 48.0) as f32, cy as f32);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(from));
    d.frames(1);
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(1);
    for i in 1..=6 {
        let f = i as f32 / 6.0;
        d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(from.x + (to.x - from.x) * f, cy as f32)));
        d.frames(1);
    }
    d.harness.input_mut().events.push(egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    d.frames(3);
    assert!(d.marker(seq_mid).start > before_start, "dragging ruler marker moved it forward");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.marker(seq_mid).start, before_start, "marker drag is 1 undo step");

    // 6. Pressing Delete on Timeline while a clip marker is selected deletes ONLY that marker, keeping the clip intact.
    d.click(&format!("timeline.clip.{v_clip}.marker.{second_clip_mid}"), 1);
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(2);
    let seq = d.harness.state().session.active_sequence().unwrap();
    let (_, it) = seq.find_item(filmcraft_project::ClipId(v_clip)).expect("clip must remain intact");
    assert_eq!(it.markers.len(), 1, "Delete removed only the selected clip marker");
    assert_eq!(it.markers[0].id.0, clip_mid);
}
