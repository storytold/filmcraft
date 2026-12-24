//! The Timeline's and monitors' current-time timecodes, driven headless through the control
//! channel: dragging scrubs the playhead (1 frame per point, never before the start), a click
//! turns the timecode into a field where Enter goes to the typed time and Escape cancels.

use super::hot_number_ui::Driver;
use crate::support::{Drive, builder, demo_session, launch, start};
use filmcraft_time::{FrameRate, parse_timecode};
use serde_json::json;

impl Driver {
    /// The demo project with item 5 open in the Source Monitor.
    fn with_source() -> Self {
        let mut session = demo_session();
        session.execute("source.open", json!({"item": 5})).expect("source clip");
        let (harness, tx) = launch(session, builder());
        start(Driver { harness, tx, background: false })
    }
    /// Centre of an element, from `ui.elements`.
    fn centre(&mut self, id: &str) -> (f64, f64) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    fn label(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == id).and_then(|e| e["label"].as_str()).unwrap_or_default().to_string()
    }
    fn drag_by(&mut self, id: &str, dx: f64) {
        let (x, y) = self.centre(id);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + dx, "y": y}}));
    }
    fn type_into(&mut self, id: &str, text: &str, key: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.ok("ui.type", json!({"text": text}));
        self.ok("ui.key", json!({"key": key}));
    }
    fn frame(&self) -> i64 {
        let s = &self.harness.state().session;
        s.sequence_rate().frame_at(s.playhead())
    }
    fn source_rate(&self) -> FrameRate {
        filmcraft_engine::clip_ops::source_view(&self.harness.state().session, filmcraft_project::ItemId(5)).unwrap().rate
    }
    fn source_frame(&self) -> i64 {
        self.source_rate().frame_at(self.harness.state().session.state.source_playhead)
    }
    fn set_frame(&mut self, f: i64) {
        self.harness.state_mut().session.execute("playhead.set", json!({"frame": f})).unwrap();
        self.frames(2);
    }
}

#[test]
fn dragging_the_timeline_timecode_scrubs_and_stops_at_the_start() {
    let mut d = Driver::with_source();
    let before = d.harness.state().session.project.to_json();
    d.set_frame(30);
    d.drag_by("timeline.timecode", 20.0);
    assert_eq!(d.frame(), 50, "1 frame per point");
    d.drag_by("timeline.timecode", -12.0);
    assert_eq!(d.frame(), 38);
    d.drag_by("timeline.timecode", -300.0);
    assert_eq!(d.frame(), 0, "never before the start");
    assert_eq!(d.harness.state().session.project.to_json(), before, "scrubbing does not edit the project");
}

#[test]
fn typing_in_the_timeline_timecode_goes_to_that_time() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    d.type_into("timeline.timecode", "1000", "Enter");
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap(), "the whole value was selected and replaced");
    d.type_into("timeline.timecode", "+15", "Enter");
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap() + 15, "relative to the current time");
}

#[test]
fn arrow_keys_move_the_caret_instead_of_committing() {
    let mut d = Driver::with_source();
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    // Left on the selected value lands before its last digit: Delete removes that digit
    d.set_frame(30);
    let tc = d.label("timeline.timecode");
    d.ok("ui.click", json!({"id": "timeline.timecode"}));
    d.ok("ui.key", json!({"key": "Left"}));
    assert_eq!(d.frame(), 30, "Left neither commits nor steps the playhead");
    d.ok("ui.key", json!({"key": "Delete"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    let mut expect = tc.clone();
    expect.pop();
    assert_eq!(d.frame(), parse_timecode(&expect, rate, df, 0).unwrap(), "{tc} without its last digit");
    // Right goes to the end: Backspace removes the last digit, then a new one is typed
    d.set_frame(30);
    d.ok("ui.click", json!({"id": "timeline.timecode"}));
    d.ok("ui.key", json!({"key": "Right"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.ok("ui.type", json!({"text": "9"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    let mut expect = tc.clone();
    expect.pop();
    expect.push('9');
    assert_eq!(d.frame(), parse_timecode(&expect, rate, df, 0).unwrap(), "{tc} with its last digit replaced");
}

/// Control input reaches a window in the background, which egui sees focused only on the frames
/// that carry the input: a click still selects the whole time and Left still moves the caret.
#[test]
fn arrow_keys_move_the_caret_in_a_background_window() {
    let mut d = Driver::with_source();
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    d.set_frame(30);
    let tc = d.label("timeline.timecode");
    d.background = true;
    for (method, params) in [("ui.click", json!({"id": "timeline.timecode"})), ("ui.key", json!({"key": "Left"}))] {
        d.ok(method, params);
        d.frames(4);
        assert_eq!(d.frame(), 30, "nothing is committed before Enter");
    }
    d.ok("ui.key", json!({"key": "Delete"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    let mut expect = tc.clone();
    expect.pop();
    assert_eq!(d.frame(), parse_timecode(&expect, rate, df, 0).unwrap(), "{tc} without its last digit");
    d.type_into("timeline.timecode", "1000", "Enter");
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap(), "the whole time was selected and replaced");
}

#[test]
fn escape_cancels_and_a_bad_time_is_reported_without_moving() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    d.type_into("timeline.timecode", "1000", "Escape");
    assert_eq!(d.frame(), 30, "Escape cancels");
    d.type_into("timeline.timecode", "abc", "Enter");
    assert_eq!(d.frame(), 30);
    assert!(d.harness.state().ui.status.contains("timecode"), "status: {}", d.harness.state().ui.status);
    // after a cancel or an error the readout scrubs again
    d.drag_by("timeline.timecode", 10.0);
    assert_eq!(d.frame(), 40);
}

#[test]
fn the_program_and_source_timecodes_move_their_own_playheads() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    d.drag_by("program.timecode", 20.0);
    assert_eq!(d.frame(), 50);
    let program = d.harness.state().session.playhead();
    let source = d.source_frame();
    d.drag_by("source.timecode", 20.0);
    assert_eq!(d.source_frame(), source + 20);
    assert_eq!(d.harness.state().session.playhead(), program, "the Source timecode leaves the sequence alone");
    d.type_into("source.timecode", "100", "Enter");
    assert_eq!(d.source_frame(), parse_timecode("100", d.source_rate(), false, 0).unwrap(), "1 s at the clip's own rate");
    assert_eq!(d.harness.state().session.playhead(), program);
}

#[test]
fn compact_floating_monitor_timecodes_keep_drag_typing_escape_and_caret_routing() {
    for scale in [1.0, 2.0] {
        let mut d = Driver::with_source();
        d.harness.ctx.set_pixels_per_point(scale);
        d.frames(4);
        for (panel, x) in [("Source", 70), ("Program", 360)] {
            d.ok("engine.execute", json!({"command": "window.floatPanel", "params": {"panel": panel, "rect": [x, 100, 250, 360]}}));
        }
        let project = d.harness.state().session.project.clone();
        d.set_frame(30);
        d.drag_by("program.timecode", 20.0);
        assert_eq!(d.frame(), 50);
        let program = d.harness.state().session.playhead();
        let source = d.source_frame();
        d.drag_by("source.timecode", 20.0);
        assert_eq!(d.source_frame(), source + 20);
        assert_eq!(d.harness.state().session.playhead(), program);
        d.type_into("program.timecode", "1000", "Escape");
        assert_eq!(d.harness.state().session.playhead(), program);
        d.type_into("source.timecode", "100", "Enter");
        assert_eq!(d.source_frame(), parse_timecode("100", d.source_rate(), false, 0).unwrap());
        assert_eq!(d.harness.state().session.playhead(), program);
        d.ok("ui.click", json!({"id": "program.timecode"}));
        d.ok("ui.key", json!({"key": "Left"}));
        assert_eq!(d.harness.state().session.playhead(), program, "caret arrows must not seek");
        d.ok("ui.key", json!({"key": "Escape"}));
        d.type_into("program.timecode", "200", "Enter");
        let s = &d.harness.state().session;
        assert_eq!(d.frame(), parse_timecode("200", s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame, 0).unwrap());
        assert!(std::sync::Arc::ptr_eq(&project, &s.project));
    }
}

/// The Effect Controls footer timecode is the same field: it scrubs by dragging and takes a typed
/// time, moving the sequence's playhead.
#[test]
fn the_effect_controls_timecode_scrubs_and_types_like_the_timeline_one() {
    let mut d = Driver::demo();
    let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.harness.state_mut().session.execute("timeline.select", json!({"clips": [clip]})).unwrap();
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.frames(3);
    d.set_frame(30);
    d.drag_by("effectControls.timecode", 20.0);
    assert_eq!(d.frame(), 50, "1 frame per point");
    d.drag_by("effectControls.timecode", -300.0);
    assert_eq!(d.frame(), 0, "never before the start");
    d.type_into("effectControls.timecode", "1000", "Enter");
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap());
}

/// The Audio Track Mixer's current time is the same field: it moves the sequence's playhead.
#[test]
fn the_audio_track_mixer_timecode_scrubs_and_types_like_the_timeline_one() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "AudioTrackMixer"}));
    d.frames(3);
    d.set_frame(30);
    d.drag_by("audioTrackMixer.timecode", 20.0);
    assert_eq!(d.frame(), 50, "1 frame per point");
    d.drag_by("audioTrackMixer.timecode", -300.0);
    assert_eq!(d.frame(), 0, "never before the start");
    d.type_into("audioTrackMixer.timecode", "1000", "Enter");
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap());
}

/// The Reference Monitor's timecode scrubs and types its own frame, leaving the playhead alone.
#[test]
fn the_reference_monitor_timecode_scrubs_and_types_its_own_frame() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "window.panel.ReferenceMonitor"}));
    d.frames(3);
    d.set_frame(30);
    let playhead = d.harness.state().session.playhead();
    d.drag_by("reference.timecode", 20.0);
    let rate = d.harness.state().session.sequence_rate();
    assert_eq!(rate.frame_at(filmcraft_time::Tick(d.harness.state().ui.panels.reference.time)), 20, "from the start, 1 frame per point");
    assert_eq!(d.harness.state().session.playhead(), playhead, "the Timeline's playhead stays");
    d.type_into("reference.timecode", "+10", "Enter");
    assert_eq!(rate.frame_at(filmcraft_time::Tick(d.harness.state().ui.panels.reference.time)), 30);
    d.drag_by("reference.timecode", -300.0);
    assert_eq!(d.harness.state().ui.panels.reference.time, 0, "never before the start");
}

/// Clicking Gang to Program while a typed time is still in the Reference Monitor's timecode
/// commits the time and sets Gang to the opposite of what the button showed.
#[test]
fn gang_to_program_turns_off_when_clicked_with_a_typed_time_pending() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "window.panel.ReferenceMonitor"}));
    d.frames(3);
    d.set_frame(30);
    d.harness.state_mut().ui.panels.reference.ganged = true;
    d.frames(2);
    d.ok("ui.click", json!({"id": "reference.timecode"}));
    d.ok("ui.type", json!({"text": "+10"}));
    d.ok("ui.click", json!({"id": "reference.gang"}));
    d.frames(2);
    let r = &d.harness.state().ui.panels.reference;
    assert!(!r.ganged, "Gang showed on, so the click turns it off");
    let rate = d.harness.state().session.sequence_rate();
    assert_eq!(rate.frame_at(filmcraft_time::Tick(r.time)), 40, "the typed time is kept");
}

/// A drag on, or a time typed into, any timecode that moves the sequence's playhead stops playback,
/// as a press on the Timeline ruler does; playing on would put the playhead back.
#[test]
fn the_playhead_timecodes_stop_playback() {
    for (id, panel) in [
        ("timeline.timecode", None),
        ("program.timecode", None),
        ("effectControls.timecode", Some("EffectControls")),
        ("audioTrackMixer.timecode", Some("AudioTrackMixer")),
    ] {
        for typed in [false, true] {
            let mut d = Driver::demo();
            let clip = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
            d.harness.state_mut().session.execute("timeline.select", json!({"clips": [clip]})).unwrap();
            if let Some(panel) = panel {
                d.ok("ui.panel.show", json!({"panel": panel}));
            }
            d.frames(3);
            d.set_frame(30);
            d.harness.state_mut().play(1.0);
            assert!(d.harness.state().playback.playing);
            if typed {
                d.type_into(id, "200", "Enter");
            } else {
                d.drag_by(id, 20.0);
            }
            assert!(!d.harness.state().playback.playing, "{id}, typed {typed}: playback stops");
            let at = d.frame();
            d.frames(6);
            assert_eq!(d.frame(), at, "{id}, typed {typed}: and the playhead stays where it was put");
        }
    }
}

/// With Selection Follows Playhead on, a scrub from the Effect Controls timecode over a gap clears
/// the selection the panel shows; the drag still goes on across the gap.
#[test]
fn an_effect_controls_scrub_goes_on_across_a_gap() {
    let mut d = Driver::demo();
    let first = {
        let seq = d.harness.state().session.active_sequence().unwrap();
        seq.video_tracks[0].items[0].id.0
    };
    // only the first clip stays, so past its end no clip is under the playhead
    let rest: Vec<u64> = {
        let seq = d.harness.state().session.active_sequence().unwrap();
        seq.all_tracks().flat_map(|t| t.items.iter()).map(|i| i.id.0).filter(|c| *c != first).collect()
    };
    let s = &mut d.harness.state_mut().session;
    s.execute("timeline.select", json!({"clips": rest, "linked": false})).unwrap();
    s.execute("edit.clear", json!({})).unwrap();
    s.execute("sequence.selectionFollowsPlayhead", json!({"on": true})).unwrap();
    let end = {
        let seq = s.active_sequence().unwrap();
        seq.settings.frame_rate.frame_at(seq.video_tracks[0].items[0].end())
    };
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.set_frame(end - 5);
    d.frames(3);
    let (x, y) = d.centre("effectControls.timecode");
    let at = |dx: f64| egui::pos2((x + dx) as f32, y as f32);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.0)));
    d.frames(1);
    d.harness.input_mut().events.push(button(at(0.0), true));
    d.frames(1);
    for step in 1..=10 {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at(f64::from(step) * 4.0)));
        d.frames(1);
    }
    assert!(d.harness.state().session.state.selection.is_empty(), "nothing is selected in the gap");
    assert_eq!(d.frame(), end + 35, "the drag went on past the clip's end");
    d.harness.input_mut().events.push(button(at(40.0), false));
    d.frames(2);
}

/// Dragged past the last frame, the Reference Monitor's timecode holds there, so dragging back moves
/// it at once.
#[test]
fn the_reference_monitor_timecode_holds_at_the_last_frame() {
    let mut d = Driver::demo();
    d.ok("ui.menu.invoke", json!({"id": "window.panel.ReferenceMonitor"}));
    d.frames(3);
    let (rate, last) = {
        let seq = d.harness.state().session.active_sequence().unwrap();
        let rate = seq.settings.frame_rate;
        (rate, rate.frame_at(seq.duration()) - 1)
    };
    d.harness.state_mut().ui.panels.reference.time = rate.tick_of(last - 5).0;
    d.frames(2);
    let (x, y) = d.centre("reference.timecode");
    let at = |dx: f64| egui::pos2((x + dx) as f32, y as f32);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    d.harness.input_mut().events.push(egui::Event::PointerMoved(at(0.0)));
    d.frames(1);
    d.harness.input_mut().events.push(button(at(0.0), true));
    d.frames(1);
    let frame = |d: &Driver| rate.frame_at(filmcraft_time::Tick(d.harness.state().ui.panels.reference.time));
    for (dx, expected) in [(10.0, last), (30.0, last), (28.0, last - 2)] {
        d.harness.input_mut().events.push(egui::Event::PointerMoved(at(dx)));
        d.frames(1);
        assert_eq!(frame(&d), expected, "dragged to {dx}");
    }
    d.harness.input_mut().events.push(button(at(28.0), false));
    d.frames(2);
}
