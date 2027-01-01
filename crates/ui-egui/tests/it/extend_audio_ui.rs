//! Headless UI tests of Extend Audio With Silence, the Timeline's switch for making a sound longer than its file: while
//! it is on, the end of an audio clip can be dragged past the file's end, and an effect rings out in the silence there.
//! The real `FilmcraftApp` under `egui_kittest` with the demo project, the pointer moving a few pixels per frame.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the tests also render the UI with wgpu and write PNGs there.

use crate::support::{Drive, Launch, builder, demo_session, driver, save_shot, with_shots};
use egui::{Event, Modifiers, PointerButton, pos2};
use filmcraft_edit::Edge;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

const BUTTON: &str = "timeline.toggle.extendAudio";
const COMMAND: &str = "view.extendAudioWithSilence";

driver!(Driver);

impl Driver {
    /// The demo with snapping off, and the music and a linked picture and its sound alone on a sequence, both whole.
    fn whole_clips() -> (Self, [u64; 3]) {
        let mut session = demo_session();
        session.execute("sequence.snap", json!({"on": false})).expect("snapping off");
        session.execute("file.newSequence", json!({"name": "Whole", "video": 1, "audio": 2})).expect("a sequence");
        let item = |s: &filmcraft_engine::Session, picture: bool| {
            let mut all = s.project.items.values().filter(|i| i.as_media().is_some());
            all.find(|i| if picture { i.has_video() && i.has_audio() } else { i.name == "Ambient_Score.wav" }).expect("a demo clip").id.0
        };
        let (movie, music) = (item(&session, true), item(&session, false));
        session.execute("timeline.place", json!({"item": movie, "track": "V1", "frame": 0})).expect("the movie");
        session.execute("timeline.place", json!({"item": music, "track": "A2", "time": 0})).expect("the music");
        let seq = session.active_sequence().expect("sequence");
        let ids = [seq.audio_tracks[1].items[0].id.0, seq.video_tracks[0].items[0].id.0, seq.audio_tracks[0].items[0].id.0];
        let mut d = Self::open(session, with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
        d.ok("ui.set", json!({"timeline": {"pps": 10.0, "scroll": 0.0}}));
        d.frames(3);
        (d, ids)
    }

    fn length(&self, clip: u64) -> Tick {
        self.harness.state().session.active_sequence().expect("sequence").find_item(ClipId(clip)).expect("clip").1.duration
    }

    /// Drags the Out edge of `clip` by `by` points with `mods` held and lets go.
    fn drag_out(&mut self, clip: u64, by: f32, mods: Modifiers) {
        self.drag(clip, Edge::Out, by, mods);
    }

    /// Drags `edge` of `clip` by `by` points with `mods` held and lets go.
    fn drag(&mut self, clip: u64, edge: Edge, by: f32, mods: Modifiers) {
        let [x, y, w, _] = self.element_rect(&format!("timeline.clip.{clip}")).expect("the clip").map(|v| v as f32);
        let from = pos2(if edge == Edge::In { x + 2.0 } else { x + w - 2.0 }, y + 8.0);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: mods };
        self.event(Event::ModifiersChanged(mods));
        self.event(Event::PointerMoved(from));
        self.event(button(from, true));
        let to = from + egui::vec2(by, 0.0);
        for step in 1..=12u8 {
            self.event(Event::PointerMoved(from.lerp(to, f32::from(step) / 12.0)));
        }
        self.event(button(to, false));
        self.event(Event::ModifiersChanged(Modifiers::NONE));
        self.frames(2);
    }

    /// Sends `event` and runs a frame.
    fn event(&mut self, event: Event) {
        self.harness.input_mut().events.push(event);
        self.frames(1);
    }
}

/// The button and View ▸ Extend Audio With Silence are one switch, off at first and kept out of the project. Off, a sound
/// stops at the end of its file; on, it goes where the pointer does, one undo takes it back, and off again the silence
/// it has stays while it is trimmed.
#[test]
fn the_end_of_a_sound_goes_past_its_file_only_while_the_switch_is_on() {
    let (mut d, [music, ..]) = Driver::whole_clips();
    let whole = d.length(music);
    let near = |a: Tick, seconds: f64| (a.seconds() - seconds).abs() < 0.25;
    assert!(!d.harness.state().ui.extras.extend_audio, "off at first");
    d.drag_out(music, 80.0, Modifiers::NONE);
    assert!(d.length(music) <= whole, "off: the file's end is the limit");
    let project = serde_json::to_string(&d.harness.state().session.project).expect("project");
    d.ok("ui.click", json!({"id": BUTTON}));
    d.frames(3);
    assert!(d.harness.state().ui.extras.extend_audio && d.harness.state().session.extend_audio, "a click on the button turns it on");
    assert_eq!(serde_json::to_string(&d.harness.state().session.project).expect("project"), project, "the switch changes nothing in the project");

    let before = d.length(music);
    d.drag_out(music, 80.0, Modifiers::NONE);
    let long = d.length(music);
    assert!(near(long - before, 8.0), "on: eight seconds of silence more, as far as the pointer went: {:?}", (long - before).seconds());
    save_shot(&mut d, 3, "extend-audio-on.png");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.length(music), before, "one undo takes it back");
    d.exec("edit.redo", json!({}));
    d.menu(COMMAND);
    d.frames(3);
    assert!(!d.harness.state().ui.extras.extend_audio, "the menu item is the same switch");
    d.drag_out(music, -20.0, Modifiers::NONE);
    assert!(near(long - d.length(music), 2.0), "off: a trim takes what it was asked to: {:?}", (long - d.length(music)).seconds());
    let shorter = d.length(music);
    d.drag_out(music, 40.0, Modifiers::NONE);
    assert_eq!(d.length(music), shorter, "off: no new silence");
}

/// A sound a rounding past its file, less than a frame, is no sound made longer: a drag of its end brings it back.
#[test]
fn a_sound_a_rounding_past_its_file_comes_back_to_it() {
    let (mut d, [music, ..]) = Driver::whole_clips();
    let media = {
        let session = &mut d.harness.state_mut().session;
        let seq = session.active_sequence().expect("sequence");
        let (item, frame) = (seq.find_item(ClipId(music)).expect("clip").1.item, seq.settings.frame_rate.frame_duration());
        let media = session.project.item(item).expect("the music").duration();
        let id = session.state.active_sequence.expect("sequence");
        let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(id).expect("sequence");
        seq.find_item_mut(ClipId(music)).expect("clip").1.duration = media + Tick(frame.0 / 2);
        media
    };
    d.frames(2);
    d.drag_out(music, 60.0, Modifiers::NONE);
    assert_eq!(d.length(music), media);
}

/// A reversed sound made longer than its file has the silence at its start: a drag of its In edge takes from it what the
/// pointer went, and a clip that is nothing but silence can be dragged too.
#[test]
fn the_start_of_a_reversed_sound_goes_where_the_pointer_does() {
    for silence_only in [false, true] {
        let (mut d, [music, ..]) = Driver::whole_clips();
        {
            let session = &mut d.harness.state_mut().session;
            let id = session.state.active_sequence.expect("sequence");
            let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(id).expect("sequence");
            let it = seq.find_item_mut(ClipId(music)).expect("clip").1;
            let (whole, more) = (it.duration, Tick(8 * filmcraft_time::TICKS_PER_SECOND));
            it.reverse = true;
            it.duration = if silence_only { more } else { whole + more };
            it.source_in = if silence_only { whole + Tick(more.0 / 8) } else { it.source_in };
        }
        d.frames(3);
        let before = d.length(music);
        d.drag(music, Edge::In, 20.0, Modifiers::NONE);
        let took = (before - d.length(music)).seconds();
        assert!((took - 2.0).abs() < 0.25, "two seconds, silence only {silence_only}: {took:?}");
    }
}

/// A sound linked to a picture stops at the file's end with it; with Option held the sound alone goes on.
#[test]
fn a_linked_sound_goes_on_alone_with_option_held() {
    let (mut d, [_, picture, sound]) = Driver::whole_clips();
    d.exec(COMMAND, json!({"on": true}));
    d.frames(2);
    let (seen, heard) = (d.length(picture), d.length(sound));
    d.drag_out(sound, 60.0, Modifiers::NONE);
    assert!(d.length(picture) <= seen && d.length(sound) <= heard, "together they stop at the end of the file");
    let (seen, heard) = (d.length(picture), d.length(sound));
    d.drag_out(sound, 60.0, Modifiers::ALT);
    assert_eq!(d.length(picture), seen, "the picture stays");
    assert!((d.length(sound) - heard).seconds() > 5.5, "the sound goes on alone: {:?}", (d.length(sound) - heard).seconds());
}

/// The switch stands beside Nest in the Timeline's header, which it leaves as wide as the user set it.
#[test]
fn the_switch_fits_in_the_header() {
    let (mut d, _) = Driver::whole_clips();
    let [nest, switch, last, lanes] =
        ["timeline.toggle.nest", BUTTON, "timeline.toggle.settings", "timeline.tracks"].map(|id| d.element_rect(id).unwrap_or_else(|| panic!("{id}")));
    let right = |r: [f64; 4]| r[0] + r[2];
    assert!(right(nest) <= switch[0] && right(switch) < last[0], "after Nest, before the framework's buttons");
    assert!(right(last) <= lanes[0], "the toolbar ends inside the header: {last:?}, {lanes:?}");
    let width = d.harness.state().ui.timeline.header_w;
    d.harness.state_mut().ui.timeline.header_w = width + 10.0;
    d.frames(2);
    let wider = d.element_rect("timeline.tracks").expect("the lanes");
    assert!((wider[0] - lanes[0] - 10.0).abs() < 0.5, "the buttons need no more than the header's own width: {lanes:?}, {wider:?}");
}

/// The switch is kept with the window's setup, and is off in a setup saved before it was there.
#[test]
fn the_switch_is_kept_and_off_in_older_settings() {
    use filmcraft_ui_egui::state::TimelineSetup;
    let (mut d, _) = Driver::whole_clips();
    d.exec(COMMAND, json!({"on": true}));
    let ui = &d.harness.state().ui;
    let dir = tempfile::tempdir().expect("a folder");
    let path = dir.path().join(TimelineSetup::FILE);
    TimelineSetup::of(&ui.timeline, &ui.extras).save(&path).expect("saved");
    let on = |setup: TimelineSetup| {
        let (mut view, mut extras) = Default::default();
        setup.show(&mut view, &mut extras);
        extras.extend_audio
    };
    assert!(on(TimelineSetup::load(&path)), "on stays on");
    let mut older: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).expect("the file")).expect("json");
    assert!(older.as_object_mut().expect("an object").remove("extendAudio").is_some(), "the premise: it is in the file");
    std::fs::write(&path, older.to_string()).expect("written");
    assert!(!on(TimelineSetup::load(&path)), "an older file has it off");
}

/// A switch left on holds from the first pass, before a frame is drawn, and one that a command turns off in that pass
/// stays off when the first frame comes.
#[test]
fn the_kept_switch_holds_before_the_first_frame() {
    use filmcraft_ui_egui::{FilmcraftApp, state::TimelineSetup};
    let dir = tempfile::tempdir().expect("a folder");
    let on = TimelineSetup { extend_audio: true, ..Default::default() };
    on.save(&dir.path().join(TimelineSetup::FILE)).expect("saved");
    let mut session = demo_session();
    session.prefs_path = Some(dir.path().join("preferences.json"));
    let ctx = egui::Context::default();
    let mut app = FilmcraftApp::new(session, &ctx);
    app.logic_inner(&ctx);
    assert!(app.session.extend_audio, "on from the first pass");
    filmcraft_ui_egui::menus::invoke(&mut app, &ctx, COMMAND, json!({"on": false})).expect("the switch");
    app.logic_inner(&ctx);
    assert!(!app.session.extend_audio, "the kept setup is read once");
}
