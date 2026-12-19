//! Headless UI tests of Edit Audio Between Frames, the Timeline's switch for editing audio in audio time units: while
//! it is on, a drag that takes audio clips alone lands on the samples of the sequence, between its frames; a drag that
//! takes a video clip too stays on frames. The real `FilmcraftApp` under `egui_kittest` with the demo project, the
//! pointer moving a few pixels per frame as a mouse does.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, pointer_drag, reveal_in_effect_controls, save_shot, with_shots};
use egui::pos2;
use filmcraft_project::{ClipId, TrackItem};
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

    /// A clip as the sequence holds it now.
    fn item(&self, clip: u64) -> TrackItem {
        self.harness.state().session.active_sequence().expect("sequence").find_item(ClipId(clip)).expect("clip").1.clone()
    }

    /// The frame `n` frames after the music's start, on the sequence's frame grid.
    fn music_frame(&self, n: i64) -> Tick {
        let (music, ..) = self.clips();
        let rate = self.harness.state().session.sequence_rate();
        rate.tick_of(rate.frame_at(self.span(music).0) + n)
    }

    /// The timeline times of the music's volume keys, in time order.
    fn music_keys(&self) -> Vec<Tick> {
        let (music, ..) = self.clips();
        let it = self.item(music);
        let level = it.effect("volume").and_then(|e| e.param("level")).expect("the music's Volume level");
        // the music plays at its own speed, forward: a key's media time is its clip time
        level.keyframes.iter().map(|k| it.start + (k.time - it.source_in)).collect()
    }

    /// The music with volume keys 10 and 30 frames after its start, zoomed in to 600 points a second (some 25 points a
    /// frame) with its first key in view.
    fn music_with_keys(&mut self) -> u64 {
        let (music, ..) = self.clips();
        for n in [10, 30] {
            let at = self.music_frame(n);
            self.exec("effects.addKeyframe", json!({"clip": music, "effect": "volume", "param": "level", "time": at.0}));
        }
        let scroll = (self.music_frame(10) - Tick::from_seconds_f64(0.5)).max(Tick::ZERO).seconds();
        self.ok("ui.set", json!({"timeline": {"pps": PPS, "scroll": scroll}}));
        self.frames(3);
        music
    }

    /// Points on the timeline for `frames` of the sequence at the zoom of [`Driver::music_with_keys`].
    fn frame_points(&self, frames: f64) -> f32 {
        (self.harness.state().session.sequence_rate().frame_duration().seconds() * frames * PPS) as f32
    }

    /// The centre of the element `id`.
    fn centre_of(&mut self, id: &str) -> egui::Pos2 {
        self.frames(2);
        let r = self.element_rect(id).unwrap_or_else(|| panic!("no element {id}"));
        pos2((r[0] + r[2] / 2.0) as f32, (r[1] + r[3] / 2.0) as f32)
    }
}

/// Points a second of the timeline in the keyframe tests: a frame of the demo's 23.976 fps is some 25 points.
const PPS: f64 = 600.0;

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

/// A volume key dragged on an audio clip's line lands on a frame while the switch is off and where the pointer leaves
/// it, on an audio sample between two frames, while it is on: keys follow Edit Audio Between Frames as the clip's edges
/// do (the demo runs at 24000/1001 fps).
#[test]
fn a_volume_key_dragged_on_the_timeline_follows_the_switch() {
    let mut d = Driver::demo();
    let music = d.music_with_keys();
    let key = format!("timeline.clip.{music}.volume.kf.0");
    for (switch, by) in [(false, 2.4), (true, 2.4)] {
        d.exec(COMMAND, json!({"on": switch}));
        d.frames(2);
        let before = d.music_keys()[0];
        let from = d.centre_of(&key);
        let to = from + egui::vec2(d.frame_points(by), 0.0);
        pointer_drag(&mut d, from, to, 12);
        d.frames(2);
        let after = d.music_keys()[0];
        let moved = (after - before).seconds() * d.harness.state().session.sequence_rate().as_f64();
        assert!((moved - by).abs() < 0.6, "switch {switch}: the key went where the pointer did, {by} frames: {moved} frames");
        if switch {
            assert_eq!(d.on_grids(after), (false, true), "with the switch on the key is on a sample between two frames: {after:?}");
        } else {
            assert!(d.on_grids(after).0, "with the switch off the key is on a frame: {after:?}");
        }
    }
}

/// The Pen adds a volume key where it clicks the line: on a frame with the switch off, on an audio sample between two
/// frames with it on.
#[test]
fn the_pen_adds_a_volume_key_between_frames_only_while_the_switch_is_on() {
    let mut d = Driver::demo();
    let music = d.music_with_keys();
    d.ok("ui.set", json!({"tool": "Pen"}));
    d.frames(2);
    let line = d.centre_of(&format!("timeline.clip.{music}.volume")).y;
    let key = d.centre_of(&format!("timeline.clip.{music}.volume.kf.0")).x;
    for (switch, frames) in [(false, 3.5), (true, 6.5)] {
        d.exec(COMMAND, json!({"on": switch}));
        d.frames(2);
        let before = d.music_keys();
        let x = key + d.frame_points(frames);
        d.ok("ui.click", json!({"x": x, "y": line}));
        d.frames(3);
        let added: Vec<Tick> = d.music_keys().into_iter().filter(|k| !before.contains(k)).collect();
        assert_eq!(added.len(), 1, "switch {switch}: one click adds one key: {before:?} → {added:?}");
        if switch {
            assert_eq!(d.on_grids(added[0]), (false, true), "with the switch on the Pen's key is between two frames: {added:?}");
        } else {
            assert!(d.on_grids(added[0]).0, "with the switch off the Pen's key is on a frame: {added:?}");
        }
    }
}

/// In Effect Controls a dragged key of an audio clip lands on an audio sample between two frames while the switch is
/// on, and a dragged key of a video clip still lands on a frame: a picture's keys stay on frames.
#[test]
fn effect_controls_drags_audio_keys_between_frames_and_video_keys_on_frames() {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "EffectControls"}));
    d.exec(COMMAND, json!({"on": true}));
    let (music, video, _) = d.clips();
    // the music's Volume and the picture's Scale, each with one key 10 frames after the clip's start
    let at = d.music_frame(10);
    d.exec("effects.addKeyframe", json!({"clip": music, "effect": "volume", "param": "level", "time": at.0}));
    let picture = d.item(video).start;
    let rate = d.harness.state().session.sequence_rate();
    let picture_at = rate.tick_of(rate.frame_at(picture) + 10);
    d.exec("effects.addKeyframe", json!({"clip": video, "effect": "motion", "param": "scale", "time": picture_at.0}));
    for (clip, effect, param, audio) in [(music, "volume", "level", true), (video, "motion", "scale", false)] {
        d.exec("timeline.select", json!({"clips": [clip], "linked": false}));
        d.frames(3);
        let lane = format!("effectControls.{effect}.{param}.lane");
        let prefix = format!("effectControls.{effect}.{param}.keyframe.");
        let key =
            d.ok("ui.elements", json!({"prefix": prefix})).as_array().expect("elements").first().expect("the lane's key")["id"].as_str().unwrap().to_owned();
        reveal_in_effect_controls(&mut d, &key, |d, id| d.element_rect(id).unwrap_or_else(|| panic!("no element {id}")));
        // the lane shows the clip's whole length: a hundred frames and two fifths of it, in points
        let width = d.element_rect(&lane).expect("the lane")[2];
        let it = d.item(clip);
        let by = (width * 100.4 / (it.duration.seconds() * rate.as_f64())) as f32;
        let from = d.centre_of(&key);
        let time = |d: &Driver| {
            let it = d.item(clip);
            let k = it.effect(effect).and_then(|e| e.param(param)).expect("the parameter").keyframes[0].time;
            it.start + (k - it.source_in)
        };
        let before = time(&d);
        pointer_drag(&mut d, from, from + egui::vec2(by, 0.0), 12);
        d.frames(3);
        let after = time(&d);
        assert!(after > before, "{effect}: the drag moved the key: {before:?} → {after:?}");
        if audio {
            assert_eq!(d.on_grids(after), (false, true), "the audio key is on a sample between two frames: {after:?}");
        } else {
            assert!(d.on_grids(after).0, "the picture's key is on a frame: {after:?}");
        }
    }
}
