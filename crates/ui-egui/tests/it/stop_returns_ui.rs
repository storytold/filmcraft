//! Settings ▸ Playback ▸ "Stop returns the playhead to where playback started" and the alternate
//! Play/Stop key (`playback.toggleOther`, Ctrl+Shift+Space): the stop goes where the setting says,
//! and the alternate key does the opposite, for both monitors; the setting is also in the
//! monitors' and the Timeline's settings menus.

use std::sync::mpsc::{Sender, channel};

use egui_kittest::Harness;
use filmcraft_engine::Session;
use filmcraft_time::Tick;
use filmcraft_ui_egui::control::ControlRequest;
use filmcraft_ui_egui::{FilmcraftApp, menus};
use serde_json::{Value, json};

type H = Harness<'static, FilmcraftApp>;

fn harness(returns: bool) -> H {
    let mut session = Session::default();
    session.execute("file.openDemoProject", json!({})).unwrap();
    session.execute("source.open", json!({"item": 5})).unwrap();
    session.execute("prefs.set", json!({"key": "playback.stopReturnsToStart", "value": returns})).unwrap();
    let mut h = Harness::builder().with_step_dt(0.25).with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        FilmcraftApp::new(session)
    });
    h.step();
    // opening the clip focused the Source monitor; a command without a `monitor` acts on the
    // focused one, and the tests mean the Program monitor by it
    h.state_mut().ui.focused = filmcraft_ui_egui::dock::PanelKind::Program;
    h
}

fn invoke(h: &mut H, id: &str, params: Value) {
    let ctx = h.ctx.clone();
    menus::invoke(h.state_mut(), &ctx, id, params).unwrap();
}

/// Play the Program monitor from 2 s until it has moved on, stop it with `stop`, and return where
/// it began and where it ended up.
fn program_run(returns: bool, stop: &str) -> (Tick, Tick) {
    let mut h = harness(returns);
    h.state_mut().session.set_playhead(Tick::from_seconds_f64(2.0));
    let start = h.state().session.playhead();
    invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
    for _ in 0..80 {
        h.step();
        if h.state().session.playhead() > start + Tick::from_seconds_f64(0.5) {
            break;
        }
    }
    assert!(h.state().playback.playing && h.state().session.playhead() > start, "playback moved on from {start:?}");
    invoke(&mut h, stop, json!({"monitor": "program"}));
    h.step();
    assert!(!h.state().playback.playing);
    (start, h.state().session.playhead())
}

/// The same for the Source monitor, with its own playhead.
fn source_run(returns: bool, stop: &str) -> (Tick, Tick) {
    let mut h = harness(returns);
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds": 2})).unwrap();
    let start = h.state().session.state.source_playhead;
    invoke(&mut h, "playback.toggle", json!({"monitor": "source"}));
    for _ in 0..80 {
        h.step();
        if h.state().session.state.source_playhead > start + Tick::from_seconds_f64(0.5) {
            break;
        }
    }
    assert!(h.state().source_playback.clock.playing, "the Source monitor plays");
    invoke(&mut h, stop, json!({"monitor": "source"}));
    h.step();
    assert!(!h.state().source_playback.clock.playing);
    (start, h.state().session.state.source_playhead)
}

#[test]
fn off_space_and_k_stay_and_the_alternate_key_returns_to_the_start() {
    for run in [program_run, source_run] {
        for stop in ["playback.toggle", "playback.stop"] {
            let (start, end) = run(false, stop);
            assert!(end > start, "{stop} stays where playback got to: {start:?} to {end:?}");
        }
        let (start, end) = run(false, "playback.toggleOther");
        assert_eq!(end, start, "the alternate key goes back to where playback began");
    }
}

#[test]
fn on_space_and_k_return_to_the_start_and_the_alternate_key_stays() {
    for run in [program_run, source_run] {
        for stop in ["playback.toggle", "playback.stop"] {
            let (start, end) = run(true, stop);
            assert_eq!(end, start, "{stop} goes back to where playback began");
        }
        let (start, end) = run(true, "playback.toggleOther");
        assert!(end > start, "the alternate key stays where playback got to: {start:?} to {end:?}");
    }
}

/// Playing faster (L again) or looping does not move where a stop goes back to.
#[test]
fn a_speed_change_keeps_the_start_position() {
    let mut h = harness(false);
    h.state_mut().session.set_playhead(Tick::from_seconds_f64(2.0));
    let start = h.state().session.playhead();
    invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
    for _ in 0..40 {
        h.step();
    }
    invoke(&mut h, "playback.forward", json!({"monitor": "program"}));
    for _ in 0..20 {
        h.step();
    }
    assert!(h.state().session.playhead() > start);
    invoke(&mut h, "playback.toggleOther", json!({}));
    h.step();
    assert_eq!(h.state().session.playhead(), start);
}

/// Running into the end of the sequence stops where the setting says: Space would have.
#[test]
fn the_end_of_the_sequence_stops_where_the_setting_says() {
    for returns in [false, true] {
        let mut h = harness(returns);
        let duration = h.state().session.active_sequence().unwrap().duration();
        h.state_mut().session.set_playhead(duration - Tick::from_seconds_f64(1.0));
        let start = h.state().session.playhead();
        invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
        for _ in 0..80 {
            h.step();
            if !h.state().playback.playing {
                break;
            }
        }
        assert!(!h.state().playback.playing, "playback ran out at the end");
        let end = h.state().session.playhead();
        if returns {
            assert_eq!(end, start, "back where it began");
        } else {
            assert!(end > start, "at the end: {start:?} to {end:?}");
        }
    }
}

/// Play In to Out started during playback is a new start: a stop goes back to the In point, not to
/// where the earlier run began.
#[test]
fn play_in_to_out_during_playback_returns_to_the_in_point() {
    let mut h = harness(false);
    h.state_mut().session.set_playhead(Tick::from_seconds_f64(2.0));
    h.state_mut().session.execute("markers.markIn", json!({"frame": 120, "target": "program"})).unwrap();
    let mark_in = h.state().session.active_sequence().unwrap().mark_in.unwrap();
    invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
    for _ in 0..8 {
        h.step();
    }
    invoke(&mut h, "playback.inToOut", json!({"monitor": "program"}));
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().playback.playing && h.state().session.playhead() > mark_in);
    invoke(&mut h, "playback.toggleOther", json!({"monitor": "program"}));
    h.step();
    assert_eq!(h.state().session.playhead(), mark_in);
}

/// Play from the Source's last frame starts over from its first: that is where a stop goes back to.
#[test]
fn source_play_from_the_end_returns_to_where_it_started_over() {
    let mut h = harness(false);
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds": 100000})).unwrap();
    let end = h.state().session.state.source_playhead;
    invoke(&mut h, "playback.toggle", json!({"monitor": "source"}));
    let first = h.state().session.state.source_playhead;
    assert!(first < end, "it started over: {first:?} from {end:?}");
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().source_playback.clock.playing && h.state().session.state.source_playhead > first);
    invoke(&mut h, "playback.toggleOther", json!({"monitor": "source"}));
    h.step();
    assert_eq!(h.state().session.state.source_playhead, first);
}

/// Another clip opened in the Source monitor during playback: a stop that returns does not carry the
/// first clip's start position over to it.
#[test]
fn a_source_stop_after_opening_another_clip_stays_on_that_clip() {
    let mut h = harness(true);
    h.state_mut().session.execute("source.setPlayhead", json!({"seconds": 2})).unwrap();
    invoke(&mut h, "playback.toggle", json!({"monitor": "source"}));
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().source_playback.clock.playing, "the Source monitor plays");
    let other = h.state().session.project.items.values().find(|i| i.id.0 != 5 && matches!(i.kind, filmcraft_project::ItemKind::Media(_))).map(|i| i.id.0);
    h.state_mut().session.execute("source.open", json!({"item": other.expect("another clip")})).unwrap();
    let opened = h.state().session.state.source_playhead;
    invoke(&mut h, "playback.toggle", json!({"monitor": "source"}));
    h.step();
    assert!(!h.state().source_playback.clock.playing);
    assert_eq!(h.state().session.state.source_playhead, opened, "the stop stays where the clip just opened was");
}

/// Opening another sequence during playback does not stop it; the stop then stays where playback
/// got to instead of jumping to a tick of the sequence it began in.
#[test]
fn a_stop_after_switching_sequence_does_not_jump_to_the_other_sequences_start() {
    let mut h = harness(true);
    let demo = h.state().session.state.active_sequence.unwrap();
    invoke(&mut h, "file.newSequence", json!({"width": 64, "height": 36}));
    let other = h.state().session.state.active_sequence.unwrap();
    h.state_mut().session.execute("timeline.place", json!({"item": 5, "videoTrack": "V1", "seconds": 0.0})).unwrap();
    invoke(&mut h, "sequence.open", json!({"item": demo.0}));
    h.state_mut().session.set_playhead(Tick::from_seconds_f64(2.0));
    invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
    h.step();
    invoke(&mut h, "sequence.open", json!({"item": other.0}));
    for _ in 0..8 {
        h.step();
    }
    assert!(h.state().playback.playing, "switching sequence does not stop playback");
    let at = h.state().session.playhead();
    invoke(&mut h, "playback.toggle", json!({"monitor": "program"}));
    assert_eq!(h.state().session.playhead(), at, "the stop stays where it is in the new sequence");
}

/// With edit points selected the Program monitor is the Trim Monitor, and the alternate Play/Stop
/// key plays around the edit like Space does.
#[test]
fn the_alternate_key_plays_around_the_edit_in_trim_mode() {
    let mut h = harness(true);
    let clip = h.state().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    h.state_mut().session.execute("trim.selectEditPoint", json!({"clip": clip, "edge": "out", "kind": "roll"})).unwrap();
    h.step();
    invoke(&mut h, "playback.toggleOther", json!({}));
    h.step();
    assert!(!h.state().playback.playing, "no ordinary Program playback starts");
    assert!(h.state().session.trim_play.around.is_some(), "it loops around the edit");
    invoke(&mut h, "playback.toggleOther", json!({"monitor": "program"}));
    assert!(h.state().session.trim_play.around.is_none(), "and a second press ends it");
}

#[test]
fn the_toggle_command_switches_the_setting() {
    let mut h = harness(false);
    invoke(&mut h, "playback.toggleStopReturn", json!({}));
    assert!(h.state().session.prefs.playback.stop_returns_to_start);
    invoke(&mut h, "playback.toggleStopReturn", json!({}));
    assert!(!h.state().session.prefs.playback.stop_returns_to_start);
}

struct Driver {
    harness: H,
    tx: Sender<ControlRequest>,
}

impl Driver {
    fn demo() -> Self {
        let mut session = Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.execute("source.open", json!({"item": 5})).unwrap();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session).with_control(rx);
        let harness = Harness::builder().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000).build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            app
        });
        let mut d = Driver { harness, tx };
        d.frames(4);
        d
    }
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            let ctx = self.harness.ctx.clone();
            let mut raw = std::mem::take(self.harness.input_mut());
            eframe::App::raw_input_hook(self.harness.state_mut(), &ctx, &mut raw);
            *self.harness.input_mut() = raw;
            self.harness.step();
        }
    }
    fn ok(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = ControlRequest::new(method, params.clone());
        self.tx.send(req).unwrap();
        for _ in 0..600 {
            self.frames(1);
            if let Ok(v) = reply.try_recv() {
                assert_eq!(v["ok"], true, "{method} {params}: {v}");
                return v["result"].clone();
            }
        }
        panic!("no reply to {method} {params}");
    }
    fn on(&mut self) -> bool {
        self.harness.state().session.prefs.playback.stop_returns_to_start
    }
}

/// The checkbox is in the Program Monitor's, the Source Monitor's and the Timeline's settings menu,
/// and each switches the one setting.
#[test]
fn the_settings_menus_carry_the_checkbox() {
    let mut d = Driver::demo();
    assert!(!d.on(), "off by default");
    for (button, checkbox) in [
        ("program.settings", "program.settings.stopReturnsToStart"),
        ("source.settings", "source.settings.stopReturnsToStart"),
        ("timeline.toggle.settings", "timeline.settings.stopReturnsToStart"),
    ] {
        let before = d.on();
        d.ok("ui.click", json!({"id": button}));
        d.frames(2);
        d.ok("ui.click", json!({"id": checkbox}));
        d.frames(2);
        assert_eq!(d.on(), !before, "{checkbox} switches the setting");
    }
}

/// The Export preview's range can move while it plays: a stop that returns lands inside the range it
/// has now, not on a start position the range left behind.
#[test]
fn an_export_preview_stop_returns_inside_the_range_it_has_now() {
    for stop in ["end", "command"] {
        let mut h = harness(true);
        let rate = h.state().session.sequence_rate();
        h.state_mut().session.execute("markers.markIn", json!({"frame": 10, "target": "program"})).unwrap();
        h.state_mut().session.execute("markers.markOut", json!({"frame": 60, "target": "program"})).unwrap();
        invoke(&mut h, "mode.export", json!({}));
        h.step();
        h.state_mut().ui.export.range = "inOut".into();
        h.state_mut().session.set_playhead(rate.tick_of(10));
        h.state_mut().play(1.0);
        for _ in 0..80 {
            h.step();
            if rate.frame_at(h.state().session.playhead()) > 25 {
                break;
            }
        }
        assert!(h.state().playback.playing && rate.frame_at(h.state().session.playhead()) > 25, "the preview plays past frame 25");
        h.state_mut().session.execute("markers.markIn", json!({"frame": 20, "target": "program"})).unwrap();
        // the marks moved: the page takes them on its next frame, and the range picked stays In/Out
        if stop == "command" {
            invoke(&mut h, "playback.stop", json!({"monitor": "program"}));
        }
        for _ in 0..80 {
            h.step();
            if !h.state().playback.playing {
                break;
            }
        }
        assert!(!h.state().playback.playing, "{stop}: the preview stopped");
        assert_eq!(rate.frame_at(h.state().session.playhead()), 20, "{stop}: the range's first frame, not frame 10 before it");
    }
}

/// An Export preview begun on the sequence's last frame, with a range that runs on past it, goes back
/// to that frame and not to the range's start.
#[test]
fn an_export_preview_from_the_last_frame_returns_to_it() {
    let mut h = harness(true);
    let (rate, dur) = (h.state().session.sequence_rate(), h.state().session.active_sequence().unwrap().duration());
    let last = rate.frame_at(dur - rate.frame_duration());
    invoke(&mut h, "mode.export", json!({}));
    h.step();
    let export = &mut h.state_mut().ui.export;
    export.range = "custom".into();
    (export.custom_start, export.custom_end) = (1.0, dur.seconds() + 5.0);
    h.state_mut().session.set_playhead(rate.tick_of(last));
    invoke(&mut h, "playback.toggle", json!({}));
    assert!(h.state().playback.playing);
    for _ in 0..80 {
        h.step();
        if rate.frame_at(h.state().session.playhead()) > last {
            break;
        }
    }
    assert!(h.state().playback.playing && rate.frame_at(h.state().session.playhead()) > last, "the preview plays past the sequence's end");
    invoke(&mut h, "playback.stop", json!({"monitor": "program"}));
    assert_eq!(rate.frame_at(h.state().session.playhead()), last);
}

/// Reverting to the saved project during playback brings the same item ids back in another
/// document: a stop that returns leaves its playheads where they are.
#[test]
fn a_stop_after_a_revert_does_not_jump_to_the_replaced_projects_start() {
    let dir = std::env::temp_dir().join(format!("fc-stop-returns-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for monitor in ["program", "source"] {
        let mut h = harness(true);
        let path = dir.join(format!("{monitor}.fcproj"));
        h.state_mut().session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
        h.state_mut().session.set_playhead(Tick::from_seconds_f64(2.0));
        h.state_mut().session.execute("source.setPlayhead", json!({"seconds": 2})).unwrap();
        invoke(&mut h, "playback.toggle", json!({"monitor": monitor}));
        h.step();
        let s = &mut h.state_mut().session;
        let sequence = s.state.active_sequence;
        s.execute("file.revert", json!({})).unwrap();
        s.execute("source.open", json!({"item": 5})).unwrap();
        assert_eq!(s.state.active_sequence, sequence, "the same sequence id, in another document");
        let playing = |h: &H| if monitor == "source" { h.state().source_playback.clock.playing } else { h.state().playback.playing };
        let playhead = |h: &H| if monitor == "source" { h.state().session.state.source_playhead } else { h.state().session.playhead() };
        assert!(playing(&h), "{monitor}: a revert does not stop playback");
        let at = playhead(&h);
        assert_ne!(at, Tick::from_seconds_f64(2.0));
        invoke(&mut h, "playback.toggle", json!({"monitor": monitor}));
        assert!(!playing(&h));
        assert_eq!(playhead(&h), at, "{monitor}: the stop stays where it is in the reverted project");
    }
}
