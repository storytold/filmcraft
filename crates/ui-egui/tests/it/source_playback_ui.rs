use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::support::demo_session;
use filmcraft_engine::Session;
use filmcraft_time::Tick;
use filmcraft_ui_egui::{AudioOut, FilmcraftApp, dock::PanelKind, menus};
use serde_json::json;

fn app(item: u64) -> FilmcraftApp {
    let mut session = demo_session();
    session.execute("source.open", json!({"item":item})).unwrap();
    FilmcraftApp::new(session, &egui::Context::default())
}

#[test]
fn source_runs_pauses_seeks_and_does_not_edit_the_sequence() {
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app(5)
    });
    h.step();
    let before = h.state().session.project.to_json();
    let program = h.state().session.playhead();
    h.state_mut().play_source().unwrap();
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().session.state.source_playhead > Tick::from_seconds_f64(1.0));
    assert_eq!(h.state().session.playhead(), program);
    assert_eq!(h.state().session.project.to_json(), before);
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds":8})).unwrap();
    h.step();
    h.step();
    assert!(h.state().session.state.source_playhead.seconds() >= 8.0);
    assert!(h.state().session.state.source_playhead.seconds() < 9.0);
    h.state_mut().stop_source();
    let stopped = h.state().session.state.source_playhead;
    h.step();
    h.step();
    assert_eq!(h.state().session.state.source_playhead, stopped);
}

#[test]
fn source_stops_at_end_restarts_and_stops_when_item_changes() {
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app(5)
    });
    h.step();
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds":17.5})).unwrap();
    h.state_mut().play_source().unwrap();
    for _ in 0..8 {
        h.step();
    }
    assert!(!h.state().source_playback.clock.playing);
    assert!(h.state().session.state.source_playhead.seconds() < 18.0);
    h.state_mut().play_source().unwrap();
    assert_eq!(h.state().session.state.source_playhead, Tick::ZERO);
    h.state_mut().session.execute("source.open", json!({"item":6})).unwrap();
    h.step();
    assert!(!h.state().source_playback.clock.playing);
}

#[test]
fn space_targets_the_focused_monitor_and_output_is_exclusive() {
    let mut app = app(5);
    let ctx = egui::Context::default();
    app.ui.focused = PanelKind::Source;
    menus::invoke(&mut app, &ctx, "playback.toggle", json!({})).unwrap();
    assert!(app.source_playback.clock.playing);
    assert!(!app.playback.playing);
    menus::invoke(&mut app, &ctx, "playback.toggle", json!({"monitor":"program"})).unwrap();
    assert!(app.playback.playing);
    assert!(!app.source_playback.clock.playing);
    app.play_source().unwrap();
    assert!(!app.playback.playing);
    menus::invoke(&mut app, &ctx, "playback.stop", json!({})).unwrap();
    assert!(!app.source_playback.clock.playing);
}

type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;
struct Out {
    frames: Arc<AtomicU64>,
    fill: Arc<Mutex<Option<Fill>>>,
    stalled: bool,
}
impl AudioOut for Out {
    fn start(&mut self, fill: Fill) -> Result<u32, String> {
        self.frames.store(0, Ordering::SeqCst);
        *self.fill.lock().unwrap() = Some(fill);
        Ok(48_000)
    }
    fn stop(&mut self) {
        *self.fill.lock().unwrap() = None;
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn played_frames(&self) -> Option<u64> {
        Some(if self.stalled { 0 } else { self.frames.fetch_add(4_800, Ordering::SeqCst) + 4_800 })
    }
}

#[test]
fn audio_source_outputs_sound_and_uses_the_device_clock() {
    let frames = Arc::new(AtomicU64::new(0));
    let fill = Arc::new(Mutex::new(None));
    let mut app = app(11);
    app.audio = Some(Box::new(Out { frames, fill: fill.clone(), stalled: false }));
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().play_source().unwrap();
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().source_playback.clock.audio_clock);
    assert!(h.state().session.state.source_playhead.seconds() > 0.2);
    let mut heard = false;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut buffer = vec![0.0; 960];
        if let Some(f) = fill.lock().unwrap().as_mut() {
            f(&mut buffer, 2);
        }
        heard |= buffer.iter().any(|x| x.abs() > 0.001);
        if heard {
            break;
        }
    }
    assert!(heard, "the audio callback must produce non-silent source samples");
    h.state_mut().stop_source();
}

/// #1789: L-L in the Source monitor plays sound at 2× and 4×, with and without Maintain Pitch While
/// Shuttling, and the device clock moves the playhead at that speed. Backward stays silent.
#[test]
fn source_shuttle_forward_plays_sound() {
    for (speed, maintain) in [(2.0, true), (4.0, false)] {
        let (frames, fill) = (Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(None)));
        let mut app = app(11);
        app.session.prefs.audio.maintain_pitch_shuttling = maintain;
        app.audio = Some(Box::new(Out { frames: frames.clone(), fill: fill.clone(), stalled: false }));
        let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        h.step();
        h.state_mut().shuttle_source(speed).unwrap();
        for _ in 0..4 {
            h.step();
        }
        assert!(h.state().source_playback.clock.playing);
        assert!(h.state().source_playback.clock.audio_clock, "{speed}× plays through the audio device");
        let played = frames.load(Ordering::SeqCst) as f64 / 48_000.0;
        let playhead = h.state().session.state.source_playhead.seconds();
        assert!(played > 0.0 && (playhead - played * speed).abs() < 0.05, "{speed}×: playhead {playhead} s after {played} s of output");
        let mut heard = false;
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let mut buffer = vec![0.0; 960];
            if let Some(f) = fill.lock().unwrap().as_mut() {
                f(&mut buffer, 2);
            }
            heard |= buffer.iter().any(|x| x.abs() > 0.001);
            if heard {
                break;
            }
        }
        assert!(heard, "{speed}× (maintain pitch {maintain}) must produce non-silent source samples");
        h.state_mut().shuttle_source(-1.0).unwrap();
        assert!(h.state().source_playback.clock.playing);
        assert!(!h.state().source_playback.clock.audio_clock && fill.lock().unwrap().is_none(), "backward plays without sound");
        h.state_mut().stop_source();
    }
}

/// A 440 Hz tone open in the Source monitor, with `Out` as the audio device.
fn tone_in_source(maintain_pitch: bool) -> (FilmcraftApp, Arc<Mutex<Option<Fill>>>) {
    let mut session = Session::default();
    let item = filmcraft_engine::demo::add_generator(
        Arc::make_mut(&mut session.project),
        &session.media,
        filmcraft_media::generators::GeneratorSource::new(
            filmcraft_media::Generator::Tone { hz: 440.0, db: -6.0 },
            0,
            0,
            filmcraft_time::FrameRate::FPS_24,
            Tick::from_seconds_f64(30.0),
        ),
        "Tone",
        filmcraft_project::Label::Iris,
        None,
    );
    session.execute("source.open", json!({"item": item.0})).unwrap();
    session.prefs.audio.maintain_pitch_shuttling = maintain_pitch;
    let fill = Arc::new(Mutex::new(None));
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    app.audio = Some(Box::new(Out { frames: Arc::new(AtomicU64::new(0)), fill: fill.clone(), stalled: false }));
    (app, fill)
}

/// The frequency (Hz) of the tone the device is being sent, from the median period of a tenth of a second of sound
/// on the left channel. Fails without a tone. Reads slower than a device would and leaves out the silence played
/// when the mixing thread falls behind, so a busy machine does not change the result.
fn heard_hz(fill: &Mutex<Option<Fill>>) -> f64 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut left: Vec<f32> = Vec::new();
    while left.len() < 4_800 {
        assert!(std::time::Instant::now() < deadline, "only {} sounding samples", left.len());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut buffer = vec![0.0; 960];
        if let Some(f) = fill.lock().unwrap().as_mut() {
            f(&mut buffer, 2);
        }
        let sound: Vec<f32> = buffer.chunks(2).map(|c| c[0]).collect();
        let sounding = sound.iter().rposition(|x| x.abs() > 1e-6).map_or(0, |last| last + 1);
        left.extend(sound.iter().take(sounding));
    }
    let rising: Vec<usize> = left.windows(2).enumerate().filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0).map(|(i, _)| i).collect();
    let mut periods: Vec<usize> = rising.windows(2).map(|w| w[1] - w[0]).collect();
    periods.sort_unstable();
    assert!(periods.len() >= 20, "a tone, not a constant level: {} periods", periods.len());
    48_000.0 / periods[periods.len() / 2] as f64
}

/// Maintain Pitch While Shuttling keeps a 440 Hz tone at 440 Hz at 2×; without it the tone is an octave up.
#[test]
fn source_shuttle_keeps_the_pitch_when_asked() {
    for (maintain, want) in [(true, 440.0), (false, 880.0)] {
        let (mut app, fill) = tone_in_source(maintain);
        app.shuttle_source(2.0).unwrap();
        let hz = heard_hz(&fill);
        assert!((hz / want - 1.0).abs() < 0.03, "maintain pitch {maintain}: {hz} Hz, not {want} Hz");
        app.stop_source();
    }
}

/// Changing Maintain Pitch While Shuttling during Source playback is heard at once, and playback goes on
/// from where it is.
#[test]
fn changing_the_pitch_preference_restarts_the_source_sound_at_the_playhead() {
    let (app, fill) = tone_in_source(true);
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().shuttle_source(2.0).unwrap();
    for _ in 0..8 {
        h.step();
    }
    let before = h.state().session.state.source_playhead.seconds();
    assert!(before > 1.0, "playhead {before} s");
    h.state_mut().session.execute("prefs.set", json!({"key": "audio.maintainPitchShuttling", "value": false})).unwrap();
    // the first frame applies the preference, the second reads the restarted device clock
    h.step();
    h.step();
    assert!(h.state().source_playback.clock.playing && h.state().source_playback.clock.audio_clock);
    let after = h.state().session.state.source_playhead.seconds();
    assert!((before + 0.1..before + 0.6).contains(&after), "playback goes on from {before} s, not {after} s");
    let hz = heard_hz(&fill);
    assert!((hz / 880.0 - 1.0).abs() < 0.03, "the pitch follows the speed now: {hz} Hz");
    h.state_mut().stop_source();
}

#[test]
fn stalled_source_audio_falls_back_to_wall_clock() {
    let mut app = app(11);
    app.audio = Some(Box::new(Out { frames: Arc::new(AtomicU64::new(0)), fill: Arc::new(Mutex::new(None)), stalled: true }));
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().play_source().unwrap();
    for _ in 0..16 {
        h.step();
    }
    assert!(!h.state().source_playback.clock.audio_clock);
    assert!(h.state().session.state.source_playhead.seconds() > 1.5);
    h.state_mut().stop_source();
}

#[test]
fn source_range_playback_stops_at_out_and_loop_restarts_without_program_playback() {
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app(5)
    });
    h.step();
    let rate = filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap().rate;
    let (start, out) = (rate.tick_of(24), rate.tick_of(47));
    h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":start.0,"out":out.0})).unwrap();
    h.state_mut().ui.focused = PanelKind::Source;
    let before = h.state().session.project.to_json();
    let program = h.state().session.playhead();
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, "playback.inToOut", json!({})).unwrap();
    assert_eq!(h.state().session.state.source_playhead, start);
    for _ in 0..10 {
        h.step();
    }
    assert!(!h.state().source_playback.clock.playing);
    assert_eq!(h.state().session.state.source_playhead, out);
    assert!(!h.state().playback.playing);
    assert_eq!(h.state().session.playhead(), program);
    menus::invoke(h.state_mut(), &ctx, "playback.loop", json!({})).unwrap();
    menus::invoke(h.state_mut(), &ctx, "playback.inToOut", json!({})).unwrap();
    for _ in 0..20 {
        h.step();
        assert!(h.state().source_playback.clock.playing);
        let t = h.state().session.state.source_playhead;
        assert!(t >= start && t <= out);
    }
    assert_eq!(h.state().session.project.to_json(), before);
    assert!(!h.state().playback.playing);
    h.state_mut().stop_source();
}
#[test]
fn a_single_frame_source_range_starts_at_the_marked_last_frame() {
    let mut h = crate::support::harness().with_step_dt(0.1).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app(5)
    });
    // Keep the stepped clock ahead of slow first-frame host/font initialization.
    const START: f64 = 10_000.0;
    h.input_mut().time = Some(START);
    h.step();
    let v = filmcraft_engine::clip_ops::source_view(&h.state().session, filmcraft_engine::project::ItemId(5)).unwrap();
    let last = v.rate.snap(v.end - v.rate.frame_duration());
    h.state_mut().session.execute("project.setMarks", json!({"item":5,"in":last.0,"out":last.0})).unwrap();
    h.state_mut().play_source_range(false, false).unwrap();
    assert_eq!(h.state().session.state.source_playhead, last);
    // RawInput::time overrides the harness clock. Advance it explicitly: sleeping with
    // START held fixed freezes now() when the host clock's offset was captured earlier.
    for step in 1..=200 {
        if !h.state().source_playback.clock.playing {
            break;
        }
        h.input_mut().time = Some(START + f64::from(step) * 0.1);
        h.step();
    }
    assert!(!h.state().source_playback.clock.playing);
    assert_eq!(h.state().session.state.source_playhead, last);
}

#[test]
fn j_and_l_shuttle_the_source_both_ways_and_double_the_speed() {
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app(5)
    });
    h.step();
    h.state_mut().ui.focused = PanelKind::Source;
    let before = h.state().session.project.to_json();
    let program = h.state().session.playhead();
    let ctx = h.ctx.clone();
    for speed in [1.0, 2.0, 4.0, 8.0, 8.0] {
        let r = menus::invoke(h.state_mut(), &ctx, "playback.forward", json!({})).unwrap();
        assert_eq!(r["speed"], speed);
    }
    // J while running forward turns around at normal speed, then runs backward to the first frame
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds":2})).unwrap();
    assert_eq!(menus::invoke(h.state_mut(), &ctx, "playback.reverse", json!({})).unwrap()["speed"], -1.0);
    let at = h.state().session.state.source_playhead;
    h.step();
    h.step();
    assert!(h.state().session.state.source_playhead < at, "J plays the Source backward");
    assert!(!h.state().source_playback.clock.audio_clock, "shuttle speeds play without sound");
    assert_eq!(menus::invoke(h.state_mut(), &ctx, "playback.reverse", json!({})).unwrap()["speed"], -2.0);
    for _ in 0..8 {
        h.step();
    }
    assert!(!h.state().source_playback.clock.playing);
    assert_eq!(h.state().session.state.source_playhead, Tick::ZERO);
    assert_eq!(menus::invoke(h.state_mut(), &ctx, "playback.slowForward", json!({})).unwrap()["speed"], 0.25);
    menus::invoke(h.state_mut(), &ctx, "playback.stop", json!({})).unwrap();
    assert!(!h.state().source_playback.clock.playing);
    assert_eq!(h.state().session.playhead(), program);
    assert!(!h.state().playback.playing);
    assert_eq!(h.state().session.project.to_json(), before);
}

/// A Source monitor session of the demo project's active sequence, with `Out` as the audio device.
fn sequence_in_source(prepare: impl FnOnce(&mut Session)) -> (FilmcraftApp, Arc<Mutex<Option<Fill>>>) {
    let mut session = demo_session();
    prepare(&mut session);
    let seq = session.state.active_sequence.expect("a sequence").0;
    session.execute("source.open", json!({"item": seq})).unwrap();
    let fill = Arc::new(Mutex::new(None));
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    app.audio = Some(Box::new(Out { frames: Arc::new(AtomicU64::new(0)), fill: fill.clone(), stalled: false }));
    (app, fill)
}

#[test]
fn a_sequence_with_sound_plays_in_the_source_monitor_through_the_device() {
    let (app, fill) = sequence_in_source(|_| {});
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().play_source().unwrap();
    for _ in 0..4 {
        h.step();
    }
    assert!(h.state().source_playback.clock.playing);
    assert!(h.state().source_playback.clock.audio_clock, "the sequence's sound drives the clock");
    assert!(fill.lock().unwrap().is_some(), "the sequence's sound reaches the output");
    h.state_mut().stop_source();
}

/// #1789: a sequence open in the Source monitor keeps its sound at 2×, as a clip does.
#[test]
fn a_sequence_in_the_source_monitor_keeps_its_sound_at_double_speed() {
    let (mut app, fill) = sequence_in_source(|_| {});
    app.shuttle_source(2.0).unwrap();
    assert!(app.source_playback.clock.audio_clock, "the sequence's sound drives the clock at 2×");
    assert!(fill.lock().unwrap().is_some(), "the sequence's sound reaches the output at 2×");
    app.stop_source();
}

#[test]
fn a_sequence_without_sound_plays_in_the_source_monitor_without_starting_the_output() {
    let (app, fill) = sequence_in_source(|s| {
        s.execute("file.newSequence", json!({"name": "Silent", "width": 1280, "height": 720, "fps": 24})).unwrap();
        let picture = s.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.video.is_some())).expect("a picture item").id.0;
        s.execute("timeline.place", json!({"item": picture, "track": "V1", "time": 0, "insert": false, "audio": false})).unwrap();
    });
    let mut h = crate::support::harness().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().play_source().unwrap();
    for _ in 0..4 {
        h.step();
    }
    assert!(h.state().source_playback.clock.playing);
    assert!(!h.state().source_playback.clock.audio_clock);
    assert!(fill.lock().unwrap().is_none(), "no sound, so no output stream");
    h.state_mut().stop_source();
}
