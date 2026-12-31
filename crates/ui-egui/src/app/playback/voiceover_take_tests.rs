//! What a key, a menu, a script, Loop or a panicked panel does to a voice-over take that is recording.

use super::*;
use craft::menu::{Backend, CommandRef, Dispatch, Event, MenuBar, NativeMenu};
use filmcraft_engine::Session;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// A microphone that hears what has been spoken so far: each second of speech has its own level.
struct Talker {
    spoken: Arc<AtomicUsize>,
    taken: usize,
}

impl filmcraft_engine::voiceover::AudioInput for Talker {
    fn devices(&self) -> Vec<String> {
        vec!["Microphone".into()]
    }
    fn channels(&self, _: &str) -> u16 {
        1
    }
    fn start(&mut self, _: &str, sample_rate: u32) -> Result<filmcraft_engine::voiceover::InputFormat, String> {
        Ok(filmcraft_engine::voiceover::InputFormat { sample_rate, channels: 1 })
    }
    fn read(&mut self, frames: usize) -> Vec<Vec<f32>> {
        let spoken = self.spoken.load(Ordering::Relaxed);
        let voice = (self.taken..self.taken + frames).map(|i| if i < spoken { (i / 48_000 + 1) as f32 / 100.0 } else { 0.0 }).collect();
        self.taken += frames;
        vec![voice]
    }
    fn discard(&mut self) {
        self.taken = self.spoken.load(Ordering::Relaxed);
    }
    fn stop(&mut self) {}
}

/// A take recording from time 0 on a [`Talker`], by the wall clock from the host time 10 s.
struct Spoken {
    app: FilmcraftApp,
    ctx: egui::Context,
    spoken: Arc<AtomicUsize>,
    dir: tempfile::TempDir,
    now: f64,
}

impl Spoken {
    fn start() -> Self {
        Self::start_with(|_| {})
    }

    /// `prepare` sets the project up before the take begins.
    fn start_with(prepare: impl FnOnce(&mut Session)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("file.projectSettings.scratchDisks", json!({"captured": dir.path().to_string_lossy()})).unwrap();
        session.execute("audio.voiceover.settings", json!({"prerollSeconds": 0.0})).unwrap();
        let spoken = Arc::new(AtomicUsize::new(0));
        session.voiceover.input = Some(Box::new(Talker { spoken: spoken.clone(), taken: 0 }));
        prepare(&mut session);
        session.set_playhead(Tick::ZERO);
        session.execute("audio.voiceover.start", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.audio = None;
        app.set_now_for_test(10.0);
        app.play(1.0);
        app.end_preroll(10.0);
        Self { app, ctx: egui::Context::default(), spoken, dir, now: 10.0 }
    }

    /// Speak on for `seconds` while the app runs, ten passes a second.
    fn speak(&mut self, seconds: u32) {
        for _ in 0..seconds * 10 {
            self.now += 0.1;
            self.spoken.fetch_add(4_800, Ordering::Relaxed);
            self.app.set_now_for_test(self.now);
            // the preroll of a transport that was started again ends here too
            self.app.playback.preroll_ready = true;
            let mut output = self.ctx.run_ui(egui::RawInput { time: Some(self.now), ..Default::default() }, |ui| self.app.advance_playback(ui.ctx()));
            output.textures_delta.clear();
        }
    }

    /// One whole frame of the app at the current host time: the logic pass and the UI pass.
    fn frame(&mut self) {
        crate::framework::install_headless(&self.ctx);
        let mut frame = eframe::Frame::_new_kittest();
        let mut input = egui::RawInput { time: Some(self.now), ..Default::default() };
        eframe::App::raw_input_hook(&mut self.app, &self.ctx, &mut input);
        // the logic pass runs once before the frame, as eframe runs it, not again for a second egui pass
        eframe::App::logic(&mut self.app, &self.ctx, &mut frame);
        let mut output = self.ctx.run_ui(input, |ui| eframe::App::ui(&mut self.app, ui, &mut frame));
        output.textures_delta.clear();
        assert!(self.app.ui_error.is_none(), "a panel failed: {:?}", self.app.ui_error);
    }

    /// The placed take holds every one of the `seconds` spoken, each where it was said.
    fn assert_all_placed(mut self, seconds: usize, what: &str) {
        self.app.stop();
        assert!(!self.app.session.voiceover.recording(), "{what}: {}", self.app.ui.status);
        let file = std::fs::read_dir(self.dir.path()).unwrap().next().unwrap_or_else(|| panic!("{what}: no take was written")).unwrap().path();
        let bytes = std::fs::read(file).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<f32> = bytes[data..].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        assert!(samples.len().abs_diff(seconds * 48_000) < 48_000 / 2, "{what}: {} s were placed", samples.len() as f64 / 48_000.0);
        for second in 0..seconds {
            let heard = samples[second * 48_000 + 24_000];
            assert!((heard - (second + 1) as f32 / 100.0).abs() < 1e-6, "{what}: at {second} s the take holds {heard}");
        }
        let item = self.app.session.project.items.values().find(|item| item.name.starts_with("Voice-over")).unwrap().id;
        let sequence = self.app.session.active_sequence().unwrap();
        let placed = sequence.audio_tracks.iter().flat_map(|t| &t.items).find(|clip| clip.item == item).unwrap();
        assert_eq!(placed.start, Tick::ZERO, "{what}: at the record point");
    }
}

/// A key that changes the speed, plays a range or jumps does not start a running take over, and is told so.
#[test]
fn a_key_during_a_voice_over_take_keeps_what_was_said() {
    let commands = [
        ("playback.forward", json!({})),
        ("playback.reverse", json!({})),
        ("playback.slowForward", json!({})),
        ("playback.slowReverse", json!({})),
        ("playback.inToOut", json!({})),
        ("playback.toOut", json!({})),
        ("playback.inToOutPreroll", json!({})),
        // playback goes by the focused monitor, not by a `target`: these still play the sequence
        ("playback.forward", json!({"target": "source"})),
        ("playback.inToOut", json!({"target": "source"})),
        ("playback.toOut", json!({"target": "source"})),
        ("playhead.set", json!({"seconds": 1.0})),
        ("playhead.start", json!({})),
        ("playhead.end", json!({})),
        // Home and End have no Source form: with Source focused they still move the sequence's playhead
        ("playhead.start", json!({"monitor": "source"})),
        ("playhead.selectedClipStart", json!({})),
        ("playhead.selectedClipEnd", json!({})),
        ("sequence.goToNextGap", json!({})),
        ("sequence.goToPrevGap", json!({})),
        ("sequence.goToNextGapInTrack", json!({})),
        ("sequence.goToPrevGapInTrack", json!({})),
        ("sequence.reverseMatchFrame", json!({})),
        ("captions.goTo", json!({})),
        ("captions.next", json!({})),
        ("captions.previous", json!({})),
        ("graphics.selectNextGraphic", json!({})),
        ("graphics.selectPreviousGraphic", json!({})),
        ("markers.goNext", json!({})),
        ("markers.goPrev", json!({})),
        ("markers.goToIn", json!({})),
        ("audio.voiceover.sync", json!({})),
    ];
    let mut not_refused = Vec::new();
    for (command, params) in commands {
        let mut take = Spoken::start();
        take.speak(4);
        let ctx = egui::Context::default();
        let refused = crate::menus::invoke(&mut take.app, &ctx, command, params);
        take.speak(2);
        assert!(take.app.playback.playing && (take.app.playback.speed - 1.0).abs() < 1e-9, "{command}: the take runs on");
        // the message, not just any error: a command that does not exist or cannot run fails too
        if refused.as_ref().err().map(String::as_str) != Some(FilmcraftApp::take_running_refusal()) {
            not_refused.push((command, refused));
        }
        take.assert_all_placed(6, command);
    }
    assert!(not_refused.is_empty(), "{not_refused:?}");
}

/// With the Source monitor focused, a marker command aimed at the sequence still moves the sequence's playhead.
#[test]
fn a_marker_key_aimed_at_the_sequence_is_refused_with_source_focused() {
    let mut take = Spoken::start();
    take.speak(4);
    take.app.ui.focused = crate::PanelKind::Source;
    let before = take.app.session.playhead();
    for command in ["markers.goNext", "markers.goPrev", "markers.goToIn", "markers.goToOut"] {
        let refused = crate::menus::invoke(&mut take.app, &egui::Context::default(), command, json!({"target": "program"}));
        assert_eq!(refused.err().as_deref(), Some(FilmcraftApp::take_running_refusal()), "{command}");
    }
    assert_eq!(take.app.session.playhead(), before);
    take.speak(2);
    take.assert_all_placed(6, "a Program marker key");
}

/// A panel that asks for playback itself, and the automation's `ui.playback`, leave a running take alone too.
#[test]
fn asking_for_playback_during_a_voice_over_take_keeps_what_was_said() {
    let mut take = Spoken::start();
    take.speak(4);
    take.app.play(2.0);
    let ctx = egui::Context::default();
    let (request, reply) = crate::control::ControlRequest::new("ui.playback", json!({"action": "play", "speed": 2.0}));
    let craft::automation::Reply::Done(answer) = crate::control::handle(&mut take.app, &ctx, &request) else { panic!("ui.playback gave no reply") };
    assert_eq!(answer["ok"], false, "{answer}");
    drop(reply);
    take.speak(2);
    take.assert_all_placed(6, "play");
}

/// The keys that end a take still do: Play/Stop, a step and the source monitor's transport place what was said.
#[test]
fn a_key_that_stops_a_voice_over_take_places_it() {
    for (command, params) in [("playback.toggle", json!({})), ("playhead.stepForward", json!({})), ("playback.forward", json!({"monitor": "source"}))] {
        let mut take = Spoken::start();
        let items: Vec<u64> = take.app.session.project.items.keys().map(|id| id.0).collect();
        assert!(items.into_iter().any(|item| take.app.session.execute("source.open", json!({"item": item, "focus": false})).is_ok()), "premise: a Source clip");
        take.speak(4);
        let ctx = egui::Context::default();
        let _ = crate::menus::invoke(&mut take.app, &ctx, command, params);
        assert!(!take.app.session.voiceover.recording(), "{command}: {}", take.app.ui.status);
        take.assert_all_placed(4, command);
    }
}

/// Loop goes back to the start at the end of the marked range, which would capture the take anew.
#[test]
fn loop_does_not_start_a_voice_over_take_over() {
    let mut take = Spoken::start();
    take.app.session.execute("markers.markOut", json!({"seconds": 2.0})).unwrap();
    take.app.playback.looping = true;
    take.speak(5);
    take.assert_all_placed(5, "loop");
}

/// A stopped take that waits for its track to be unlocked has nothing left to capture, so playback is free again.
#[test]
fn a_take_that_waits_to_be_placed_leaves_playback_free() {
    let mut take = Spoken::start();
    take.speak(2);
    let track = take.app.session.voiceover.rec.as_ref().unwrap().track.0;
    take.app.session.execute("timeline.setTrack", json!({"track": track, "locked": true})).unwrap();
    take.app.stop();
    assert!(take.app.session.voiceover.recording(), "the premise: the take waits");
    take.app.play(1.0);
    take.app.play(2.0);
    assert!(take.app.playback.playing && (take.app.playback.speed - 2.0).abs() < 1e-9, "{}", take.app.ui.status);
}

/// A panel that panics turns the transport off: the take is placed then, or the next play would start it over.
#[test]
fn a_panic_during_a_voice_over_take_keeps_what_was_said() {
    let mut take = Spoken::start();
    take.speak(4);
    crate::control_holds::inject_panic(&mut take.app);
    let ctx = egui::Context::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut output = ctx.run_ui(egui::RawInput { time: Some(take.now), ..Default::default() }, |ui| {
        eframe::App::logic(&mut take.app, ui.ctx(), &mut frame);
        eframe::App::ui(&mut take.app, ui, &mut frame);
    });
    output.textures_delta.clear();
    assert!(take.app.ui_error.is_some(), "premise: the panel panicked");
    take.app.play(1.0);
    take.speak(1);
    take.assert_all_placed(4, "panic");
}

/// Automation can end a take and start another while playback runs on. A panel that panics then leaves the new take
/// for an explicit stop: the time the clock had in the first take would end it before its record point, as empty.
#[test]
fn a_panic_leaves_a_take_started_by_automation_recording() {
    let mut take = Spoken::start();
    take.speak(2);
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut take.app, &ctx, "audio.voiceover.stop", json!({})).unwrap();
    crate::menus::invoke(&mut take.app, &ctx, "audio.voiceover.start", json!({"seconds": 10.0})).unwrap();
    assert!(take.app.take_running(), "premise: the new take records while playback runs on");
    take.speak(1);
    crate::control_holds::inject_panic(&mut take.app);
    let mut frame = eframe::Frame::_new_kittest();
    let mut output = ctx.run_ui(egui::RawInput { time: Some(take.now), ..Default::default() }, |ui| {
        eframe::App::logic(&mut take.app, ui.ctx(), &mut frame);
        eframe::App::ui(&mut take.app, ui, &mut frame);
    });
    output.textures_delta.clear();
    assert!(take.app.ui_error.is_some(), "premise: the panel panicked");
    assert!(take.app.session.voiceover.capturing(), "the new take was ended: {}", take.app.ui.status);
}

/// A second, empty sequence with its playhead at the start, not shown when the take begins: its id.
fn add_other_sequence(session: &mut Session) -> u64 {
    let shown = session.state.active_sequence.unwrap();
    session.execute("file.newSequence", json!({"name": "Other"})).unwrap();
    let other = session.state.active_sequence.unwrap();
    session.set_playhead(Tick::ZERO);
    session.execute("sequence.open", json!({"item": shown.0})).unwrap();
    other.0
}

/// A panel that panics places the take where the recording had got to, not where another sequence's playhead stands:
/// whether that sequence was opened in the very frame of the panic or some passes before it.
#[test]
fn a_panic_with_another_sequence_shown_keeps_what_was_said() {
    for same_frame in [true, false] {
        let mut other = 0;
        let mut take = Spoken::start_with(|session| other = add_other_sequence(session));
        let recorded = take.app.session.state.active_sequence.unwrap().0;
        take.speak(4);
        let open = CommandRef { id: "sequence.open".into(), params: json!({"item": other}) };
        let spoken = if same_frame {
            take.app.native_menu = Some(NativeMenu::new(Box::new(Clicked(Some(open)))));
            4
        } else {
            take.app.session.execute(&open.id, open.params).unwrap();
            take.speak(2);
            6
        };
        crate::control_holds::inject_panic(&mut take.app);
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let mut output = ctx.run_ui(egui::RawInput { time: Some(take.now), ..Default::default() }, |ui| {
            eframe::App::logic(&mut take.app, ui.ctx(), &mut frame);
            eframe::App::ui(&mut take.app, ui, &mut frame);
        });
        output.textures_delta.clear();
        assert!(take.app.ui_error.is_some(), "premise: the panel panicked");
        assert_eq!(take.app.session.state.active_sequence.map(|s| s.0), Some(other), "premise: the other sequence is shown");
        take.app.session.execute("sequence.open", json!({"item": recorded})).unwrap();
        take.assert_all_placed(spoken, if same_frame { "opened in the same frame" } else { "opened before" });
    }
}

/// A native menu backend with one item clicked.
struct Clicked(Option<CommandRef>);

impl Backend for Clicked {
    fn sync(&mut self, _: &MenuBar) {}
    fn drain(&mut self) -> Vec<Event> {
        self.0.take().map(Event::Click).into_iter().collect()
    }
    fn attach(&mut self, _: Dispatch) {}
}

/// A native menu's click runs inside the UI pass, before the panels are drawn. A command there that leaves the playhead
/// past the punch-out point, such as a paste, must not end the take.
#[test]
fn a_native_menu_command_does_not_punch_a_running_take_out() {
    let mut take = Spoken::start_with(|session| {
        session.execute("markers.markIn", json!({"seconds": 0.0})).unwrap();
        session.execute("markers.markOut", json!({"seconds": 4.5})).unwrap();
        session.execute("audio.voiceover.settings", json!({"postrollSeconds": 0.0})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks.iter().flat_map(|t| &t.items).find(|i| i.duration.seconds() > 1.0).unwrap().id;
        session.state.selection = vec![clip];
        session.execute("edit.copy", json!({})).unwrap();
    });
    take.speak(4);
    let before = take.app.session.playhead();
    let clips = |app: &FilmcraftApp| {
        let sequence = app.session.active_sequence().unwrap();
        sequence.video_tracks.iter().chain(&sequence.audio_tracks).flat_map(|t| &t.items).map(|clip| (clip.start, clip.duration)).collect::<Vec<_>>()
    };
    let unpasted = clips(&take.app);
    take.app.native_menu = Some(NativeMenu::new(Box::new(Clicked(Some(CommandRef::new("edit.paste"))))));
    take.frame();
    assert_ne!(clips(&take.app), unpasted, "premise: the menu's Paste ran: {}", take.app.ui.status);
    assert_eq!(take.app.session.playhead(), before, "{}", take.app.ui.status);
    // the next logic pass is where the punch-out check reads the playhead
    take.frame();
    assert!(take.app.session.voiceover.capturing(), "{}", take.app.ui.status);
    take.assert_all_placed(4, "native paste");
}

/// A panel panic in the same frame as a menu click that shows the sequence `other`, so that its own playhead stands
/// there and not the clock's time.
fn open_and_panic(take: &mut Spoken, other: u64) {
    let open = CommandRef { id: "sequence.open".into(), params: json!({"item": other}) };
    take.app.native_menu = Some(NativeMenu::new(Box::new(Clicked(Some(open)))));
    crate::control_holds::inject_panic(&mut take.app);
    let ctx = egui::Context::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut output = ctx.run_ui(egui::RawInput { time: Some(take.now), ..Default::default() }, |ui| {
        eframe::App::logic(&mut take.app, ui.ctx(), &mut frame);
        eframe::App::ui(&mut take.app, ui, &mut frame);
    });
    output.textures_delta.clear();
    assert!(take.app.ui_error.is_some(), "premise: the panel panicked");
    assert_eq!(take.app.session.state.active_sequence.map(|s| s.0), Some(other), "premise: the other sequence is shown");
}

/// The mixer pass of the take ends with the take, not at the playhead of the sequence that happens to be shown.
#[test]
fn a_panic_with_another_sequence_shown_ends_the_mixer_pass_with_the_take() {
    let mut other = 0;
    let mut take = Spoken::start_with(|session| {
        session.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Write"})).unwrap();
        other = add_other_sequence(session);
        let shown = session.state.active_sequence.unwrap();
        session.execute("sequence.open", json!({"item": other})).unwrap();
        session.set_playhead(Tick::from_seconds_f64(100.0));
        session.execute("sequence.open", json!({"item": shown.0})).unwrap();
    });
    let recorded = take.app.session.state.active_sequence.unwrap();
    take.speak(4);
    assert!(take.app.session.mixrec.active(), "premise: the pass records");
    open_and_panic(&mut take, other);
    let sequence = take.app.session.project.sequence(recorded).unwrap();
    let keys = sequence.audio_tracks[0].lane_keyframes(filmcraft_project::mixer::LANE_VOLUME);
    assert!(!keys.is_empty(), "premise: the pass wrote its lane");
    assert!(keys.iter().all(|k| k.time < Tick::from_seconds_f64(10.0)), "automation reaches past the take: {keys:?}");
}

/// A take that could not be placed at its own end is not placed at another sequence's playhead instead, and the next
/// Play does not start its capture over.
#[test]
fn a_take_a_panic_could_not_place_is_kept() {
    let mut other = 0;
    let mut take = Spoken::start_with(|session| other = add_other_sequence(session));
    let recorded = take.app.session.state.active_sequence.unwrap().0;
    take.speak(4);
    // more channels than the input buffer takes: stopping at the take's end fails
    let channels = std::mem::replace(&mut take.app.session.voiceover.rec.as_mut().unwrap().format.channels, u16::MAX);
    open_and_panic(&mut take, other);
    assert!(take.app.session.voiceover.capturing(), "the take is gone: {}", take.app.ui.status);
    take.app.session.voiceover.rec.as_mut().unwrap().format.channels = channels;
    take.app.session.execute("sequence.open", json!({"item": recorded})).unwrap();
    take.app.play(1.0);
    take.app.end_preroll(take.now);
    take.assert_all_placed(4, "held");
}
