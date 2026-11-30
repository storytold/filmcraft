//! Playback clock: the audio device drives the playhead while it plays, and a device that opens
//! but never consumes samples (seen on Linux with ALSA, #136) must not freeze playback.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::support::demo_session;
use egui_kittest::Harness;
use filmcraft_time::Tick;
use filmcraft_ui_egui::{AudioOut, FilmcraftApp};

/// An output whose stream opens, then plays `per_poll` frames each time the clock is read
/// (0 = a stalled device that never calls back).
struct FakeOut {
    played: Arc<AtomicU64>,
    per_poll: u64,
    started: bool,
    note: Option<String>,
}

impl AudioOut for FakeOut {
    fn start(&mut self, _fill: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
        self.played.store(0, Ordering::SeqCst);
        self.started = true;
        Ok(48_000)
    }
    fn stop(&mut self) {
        self.started = false;
    }
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn played_frames(&self) -> Option<u64> {
        self.started.then(|| self.played.fetch_add(self.per_poll, Ordering::SeqCst) + self.per_poll)
    }
    fn note(&self) -> Option<String> {
        self.note.clone()
    }
}

/// Play for `steps` × 0.25 s of simulated time with the given output; the playhead in seconds.
fn play_with(per_poll: u64, steps: usize) -> (f64, bool) {
    let mut s = demo_session();
    s.set_playhead(Tick::ZERO);
    let mut app = FilmcraftApp::new(s, &egui::Context::default());
    app.audio = Some(Box::new(FakeOut { played: Arc::new(AtomicU64::new(0)), per_poll, started: false, note: None }));
    let mut h = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(0.25).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    h.state_mut().play(1.0);
    for _ in 0..steps {
        h.step();
    }
    let app = h.state_mut();
    (app.session.playhead().seconds(), app.playback.audio_clock)
}

/// #136: the stream opened, the device never asked for samples, the audio clock stayed at 0 and
/// the playhead never moved. After a short grace period playback falls back to the wall clock.
#[test]
fn a_stalled_audio_device_does_not_freeze_playback() {
    let (t, audio_clock) = play_with(0, 16);
    assert!(t > 1.5, "the playhead should move with the wall clock, it is at {t:.2} s");
    assert!(!audio_clock, "the stalled device no longer drives the clock");
}

crate::support::driver!(Driver);

/// q747: a playback hold set over automation shows in the Program monitor as playback does: its
/// playing badge appears and its Play-Stop toggle shows pressed (q750), and the hold being taken
/// away takes both with it.
#[test]
fn a_playback_hold_shows_the_program_monitor_playing() {
    use crate::support::{Drive as _, Launch as _};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    use serde_json::json;
    fn badge(d: &Driver) -> bool {
        d.harness
            .query_all(By::new())
            .any(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Playing in time") || l.starts_with("Dropping frames")))
    }
    fn play_pressed(d: &Driver) -> bool {
        let play = d.harness.get(By::new().predicate(|n| n.author_id() == Some("program.transport.playback.toggle")));
        play.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
    }
    let mut d = Driver::demo();
    d.frames(3);
    assert!(!badge(&d), "a stopped Program monitor shows no playing badge");
    assert!(!play_pressed(&d), "nor a pressed Play-Stop");
    d.ok("ui.set", json!({"playback": {"hold": true}}));
    d.frames(3);
    assert!(!d.app().playback.playing, "the hold plays nothing");
    assert!(badge(&d), "the held Program monitor shows as playing");
    assert!(play_pressed(&d), "and its Play-Stop toggle pressed");
    d.ok("ui.set", json!({"playback": null}));
    d.frames(3);
    assert!(!badge(&d), "the badge goes with the hold");
    assert!(!play_pressed(&d), "and Play-Stop is released");
}

/// Control: a device that plays keeps driving the clock (0.1 s of audio per poll).
#[test]
fn a_playing_audio_device_drives_the_clock() {
    let (t, audio_clock) = play_with(4_800, 8);
    assert!(t > 0.2, "{t:.2} s");
    assert!(audio_clock);
}
