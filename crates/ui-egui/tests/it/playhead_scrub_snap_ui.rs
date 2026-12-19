//! Headless UI tests of a playhead drag over a clip edge that stands between two frames.
//!
//! Edit Audio Between Frames leaves the edge of an audio clip on an audio sample, between two frames of the sequence.
//! With snapping on, a drag of the playhead along the Timeline ruler snaps to clip edges; the playhead itself stands on
//! frames only. The drag stopped following the pointer when it snapped onto such an edge, and the playhead moved again
//! only when the button was let go. The real `FilmcraftApp` under `egui_kittest` with the demo project, the pointer
//! moving a few points per frame as a mouse does.

use crate::support::{Drive, Launch, builder, demo_session, driver, egui_rect, pointer_drag};
use egui::pos2;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

/// The demo's music on A2: an audio clip with no picture linked to it.
const MUSIC: &str = "Ambient_Score.wav";

driver!(Driver);

impl Driver {
    /// The demo project with the Out edge of its music trimmed to a place between two frames, and snapping on.
    /// Returns the time of that edge and its x on the screen.
    fn demo_with_an_edge_between_frames() -> (Self, Tick, f32) {
        let mut session = demo_session();
        session.execute("sequence.snap", json!({"on": false})).expect("snapping off for the trim");
        let mut d = Self::open(session, builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0));
        d.ok("ui.elements", json!({"prefix": "timeline.clip."}));
        d.exec("view.editAudioBetweenFrames", json!({"on": true}));
        d.frames(2);
        let music = {
            let seq = d.harness.state().session.active_sequence().expect("sequence");
            seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.name == MUSIC).expect("the music").id.0
        };
        let (x, y) = d.out_edge(music);
        pointer_drag(&mut d, pos2(x - 1.0, y), pos2(x - 41.3, y), 12);
        d.frames(2);
        d.exec("sequence.snap", json!({"on": true}));
        d.frames(2);
        let edge = {
            let seq = d.harness.state().session.active_sequence().expect("sequence");
            let (_, it) = seq.find_item(ClipId(music)).expect("the music");
            it.end()
        };
        let rate = d.harness.state().session.sequence_rate();
        assert_ne!(rate.snap_nearest(edge), edge, "the test needs an edge between two frames: {edge:?}");
        let x = d.out_edge(music).0;
        (d, edge, x)
    }

    /// Screen x of a clip's Out edge and a y in the band of its track where edges are grabbed.
    fn out_edge(&mut self, clip: u64) -> (f32, f32) {
        let o = self.ok("ui.timeline.locate", json!({"clip": clip, "edge": "out"}));
        let id = format!("timeline.clip.{clip}");
        let els = self.ok("ui.elements", json!({"prefix": id}));
        let el = els.as_array().expect("elements").iter().find(|e| e["id"] == id.as_str()).unwrap_or_else(|| panic!("no {id}: {els}")).clone();
        (o["x"].as_f64().expect("x") as f32, el["rect"][1].as_f64().expect("rect") as f32 + 8.0)
    }

    fn send(&mut self, e: egui::Event) {
        self.harness.input_mut().events.push(e);
        self.frames(1);
    }

    fn playhead(&self) -> Tick {
        self.harness.state().session.playhead()
    }
}

/// The playhead goes on following the pointer after it snapped to an edge between two frames, and letting go does
/// not move it again.
#[test]
fn a_playhead_drag_goes_on_past_a_clip_edge_between_two_frames() {
    let (mut d, edge, x) = Driver::demo_with_an_edge_between_frames();
    let ruler = egui_rect(d.expect_rect("timeline.ruler"));
    let y = ruler.center().y;
    assert!(ruler.left() < x - 90.0 && x + 90.0 < ruler.right(), "the test needs room on the ruler on both sides of the edge at {x}: {ruler:?}");
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let from = pos2(x - 90.0, y);
    d.send(egui::Event::PointerMoved(from));
    d.send(button(from, true));
    // over the edge and on, a few points a frame, to well past where the edge still pulls the playhead
    let mut at = from;
    while at.x < x + 90.0 {
        at.x += 3.0;
        d.send(egui::Event::PointerMoved(at));
    }
    d.frames(2);
    let held = d.playhead();
    assert!(held > edge, "with the button still down the playhead followed the pointer past the edge at {edge:?}: {held:?}");
    d.send(button(at, false));
    d.frames(3);
    assert_eq!(d.playhead(), held, "letting go leaves the playhead where the drag had put it");
}
