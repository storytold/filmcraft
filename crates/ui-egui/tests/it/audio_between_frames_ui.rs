//! Headless UI tests of Edit Audio Between Frames, the Timeline's switch for editing audio in audio time units: while
//! it is on, a drag that takes audio clips alone lands on the samples of the sequence, between its frames; a drag that
//! takes a video clip too stays on frames. The real `FilmcraftApp` under `egui_kittest` with the demo project, the
//! pointer moving a few pixels per frame as a mouse does.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag, save_shot, with_shots};
use egui::pos2;
use filmcraft_project::ClipId;
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

const BUTTON: &str = "timeline.toggle.audioBetweenFrames";
const COMMAND: &str = "view.editAudioBetweenFrames";
/// The demo's music on A2: an audio clip with no picture linked to it.
const MUSIC: &str = "Ambient_Score.wav";

driver!(Driver);

impl Driver {
    /// The demo project with snapping off, so drags land where the pointer goes.
    fn demo() -> Self {
        let mut session = demo_session();
        session.execute("sequence.snap", json!({"on": false})).expect("snapping off");
        let mut d = Self::open(session, with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
        d.ok("ui.elements", json!({"prefix": "timeline.clip."}));
        d
    }

    /// The music clip, and the first clip of V1 with the audio linked to it on A1.
    fn clips(&self) -> (u64, u64, u64) {
        let seq = self.harness.state().session.active_sequence().expect("sequence");
        let music = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.name == MUSIC).expect("the music").id.0;
        let video = &seq.video_tracks[0].items[0];
        let audio = seq.audio_tracks[0].items.iter().find(|i| i.link.is_some() && i.link == video.link).expect("linked audio").id.0;
        (music, video.id.0, audio)
    }

    /// A clip's start and end.
    fn span(&self, clip: u64) -> (Tick, Tick) {
        let seq = self.harness.state().session.active_sequence().expect("sequence");
        let (_, it) = seq.find_item(ClipId(clip)).expect("clip");
        (it.start, it.end())
    }

    /// Whether `t` is on a frame of the sequence, and whether it is on one of its audio samples.
    fn on_grids(&self, t: Tick) -> (bool, bool) {
        let settings = &self.harness.state().session.active_sequence().expect("sequence").settings;
        let samples = FrameRate::new(i64::from(settings.sample_rate), 1);
        (settings.frame_rate.snap_nearest(t) == t, samples.snap_nearest(t) == t)
    }

    /// Screen x of a clip's Out edge and a y in the band of its track where edges are grabbed.
    fn out_edge(&mut self, clip: u64) -> (f32, f32) {
        let o = self.ok("ui.timeline.locate", json!({"clip": clip, "edge": "out"}));
        let id = format!("timeline.clip.{clip}");
        let els = self.ok("ui.elements", json!({"prefix": id}));
        let el = els.as_array().expect("elements").iter().find(|e| e["id"] == id.as_str()).unwrap_or_else(|| panic!("no {id}: {els}")).clone();
        (o["x"].as_f64().expect("x") as f32 + 2.0, el["rect"][1].as_f64().expect("rect") as f32 + 8.0)
    }

    /// Drags the Out edge of `clip` to the left by `by` points and lets go.
    fn trim_out(&mut self, clip: u64, by: f32) {
        let (x, y) = self.out_edge(clip);
        pointer_drag(self, pos2(x - 3.0, y), pos2(x - 3.0 - by, y), 12);
        self.frames(2);
    }

    /// Whether the View menu shows the switch checked.
    fn checked(&mut self) -> Value {
        let menus = self.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == COMMAND).expect("View ▸ Edit Audio Between Frames")["checked"].clone()
    }
}

/// The Timeline's button and View ▸ Edit Audio Between Frames are one switch, off at first; it is kept with the
/// window's setup, not in the project.
#[test]
fn the_timeline_button_and_the_view_menu_item_are_one_switch_kept_out_of_the_project() {
    let mut d = Driver::demo();
    d.frames(2);
    let project = serde_json::to_string(&d.harness.state().session.project).expect("project");
    assert_eq!(d.checked(), false, "off at first: every drag lands on frames");
    d.ok("ui.click", json!({"id": BUTTON}));
    d.frames(3);
    assert_eq!(d.checked(), true, "a click on the button turns it on, and the menu item shows it");
    d.menu(COMMAND);
    d.frames(2);
    assert_eq!(d.checked(), false, "the menu item turns it off again");
    assert_eq!(serde_json::to_string(&d.harness.state().session.project).expect("project"), project, "the switch changes nothing in the project");
}

/// With the switch off the music's Out edge lands on a frame, as every edit does. With it on, the same drag lands on
/// an audio sample between two frames.
#[test]
fn an_audio_clip_alone_trims_between_frames_only_while_the_switch_is_on() {
    let mut d = Driver::demo();
    let (music, ..) = d.clips();
    let (_, before) = d.span(music);
    d.trim_out(music, 40.3);
    let (_, off) = d.span(music);
    assert!(off < before, "the drag trimmed the music: {before:?} → {off:?}");
    assert!(d.on_grids(off).0, "with the switch off the edge is on a frame: {off:?}");
    d.exec(COMMAND, json!({"on": true}));
    d.frames(2);
    save_shot(&mut d, 10, "audio-between-frames-on.png");
    d.trim_out(music, 40.3);
    let (_, on) = d.span(music);
    assert!(on < off, "the second drag trimmed it again: {off:?} → {on:?}");
    assert_eq!(d.on_grids(on), (false, true), "with the switch on the edge is on a sample between two frames: {on:?}");
    // a move of the music alone goes between frames too
    let (x, y) = d.out_edge(music);
    pointer_drag(&mut d, pos2(x - 120.0, y + 6.0), pos2(x - 120.0 + 30.3, y + 6.0), 12);
    d.frames(2);
    let (start, _) = d.span(music);
    assert!(start > Tick::ZERO, "the drag moved the music");
    assert_eq!(d.on_grids(start), (false, true), "and its start is on a sample between two frames: {start:?}");
}

/// A drag that takes a video clip stays on frames with the switch on: the audio of a linked pair is trimmed with its
/// picture, and both edges land on a frame together.
#[test]
fn a_linked_pair_stays_on_frames_with_the_switch_on() {
    let mut d = Driver::demo();
    let (_, video, audio) = d.clips();
    d.exec(COMMAND, json!({"on": true}));
    d.frames(2);
    let before = d.span(audio).1;
    d.trim_out(audio, 20.3);
    let (picture, sound) = (d.span(video).1, d.span(audio).1);
    assert!(sound < before, "the drag trimmed the pair: {before:?} → {sound:?}");
    assert_eq!(picture, sound, "the picture and its sound end together");
    assert!(d.on_grids(sound).0, "on a frame: {sound:?}");
}
