//! The Timeline's and monitors' current-time timecodes, driven headless through the control
//! channel: dragging scrubs the playhead (1 frame per point, never before the start), a click
//! turns the timecode into a field where Enter goes to the typed time and Escape cancels. The
//! Timecode panel's marked-span rows read the span the marks give everywhere else.

use crate::support::{Drive, builder, demo_session, driver, launch, start};
use filmcraft_project::ClipId;
use filmcraft_time::{FrameRate, TimeDisplay, parse_timecode};
use filmcraft_ui_egui::panels::panel_state::{TcMode, TcSource, TimecodeRow};
use filmcraft_ui_egui::panels::timecode::row_text;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with item 5 open in the Source Monitor.
    fn with_source() -> Self {
        let mut session = demo_session();
        session.execute("source.open", json!({"item": 5})).expect("source clip");
        let (harness, tx) = launch(session, builder());
        start(Driver { harness, tx })
    }
    /// Centre of an element, from `ui.elements`.
    fn centre(&mut self, id: &str) -> (f64, f64) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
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
    /// What the Timecode panel's `mode` row on `source` reads, in frames.
    fn panel_frames(&self, source: TcSource, mode: TcMode) -> i64 {
        let shown = row_text(self.harness.state(), &TimecodeRow { source, mode, display: Some(TimeDisplay::Frames) }).value;
        shown.parse().unwrap_or_else(|_| panic!("{shown:?} is not a frame count"))
    }
}

#[test]
fn the_source_in_out_and_remaining_rows_read_the_length_insert_places() {
    let mut d = Driver::with_source();
    d.exec("markers.markIn", json!({"target": "source", "frame": 10}));
    d.exec("markers.markOut", json!({"target": "source", "frame": 19}));
    d.exec("source.setPlayhead", json!({"frame": 10}));
    let in_out = d.panel_frames(TcSource::Source, TcMode::InOut);
    let remaining = d.panel_frames(TcSource::Source, TcMode::Remaining);
    let placed = d.exec("source.insert", json!({}));
    let s = &d.harness.state().session;
    let q = s.active_sequence().unwrap();
    // the rows count the clip's frames and the clip counts the sequence's: alike only at one rate
    assert_eq!(d.source_rate(), q.settings.frame_rate);
    let (_, clip) = q.find_item(ClipId(placed["clips"][0].as_u64().unwrap())).unwrap();
    let length = q.settings.frame_rate.frame_at(clip.duration);
    assert_eq!(in_out, length, "In/Out reads the length Insert places, Out frame included");
    assert_eq!(remaining, length, "from the In mark, Remaining reads the same length");
}

#[test]
fn the_program_in_out_row_reads_the_range_export_takes() {
    let mut d = Driver::with_source();
    d.exec("markers.markIn", json!({"target": "program", "frame": 10}));
    d.exec("markers.markOut", json!({"target": "program", "frame": 19}));
    let in_out = d.panel_frames(TcSource::Program, TcMode::InOut);
    let s = &d.harness.state().session;
    let range = filmcraft_export::export_range(&s.project, s.state.active_sequence.unwrap(), &Default::default()).unwrap();
    assert_eq!(in_out, s.sequence_rate().frame_at(range.duration), "In/Out reads the range Export takes, Out frame included");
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
fn escape_cancels_and_a_bad_time_is_reported_without_moving() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    let status = d.harness.state().ui.status.clone();
    d.type_into("timeline.timecode", "abc", "Enter");
    assert_eq!(d.frame(), 30);
    assert_ne!(d.harness.state().ui.status, status);
    // the field keeps the text that does not parse until Escape gives the time back and ends the
    // edit; then the readout scrubs again
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert_eq!(d.frame(), 30, "Escape commits nothing");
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
    let mut d = Driver::with_source();
    d.harness.ctx.set_pixels_per_point(2.0);
    d.frames(4);
    for (panel, x) in [("Source", 70), ("Program", 360)] {
        d.ok("engine.execute", json!({"command": "window.floatPanel", "params": {"panel": panel, "rect": [x, 100, 250, 360]}}));
    }
    let project = d.harness.state().session.project.clone();
    d.set_frame(30);
    let source = d.source_frame();
    d.drag_by("program.timecode", 20.0);
    assert_eq!(d.frame(), 50);
    assert_eq!(d.source_frame(), source);
    let program = d.harness.state().session.playhead();
    let source = d.source_frame();
    d.drag_by("source.timecode", 20.0);
    assert_eq!(d.source_frame(), source + 20);
    assert_eq!(d.harness.state().session.playhead(), program);
    d.type_into("source.timecode", "100", "Enter");
    assert_eq!(d.source_frame(), parse_timecode("100", d.source_rate(), false, 0).unwrap());
    assert_eq!(d.harness.state().session.playhead(), program);
    let source = d.source_frame();
    d.type_into("program.timecode", "200", "Enter");
    let s = &d.harness.state().session;
    assert_eq!(d.frame(), parse_timecode("200", s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame, 0).unwrap());
    assert_eq!(d.source_frame(), source);
    assert!(std::sync::Arc::ptr_eq(&project, &s.project));
}
