//! Playback clock: the audio device drives the playhead while it plays, and a device that opens
//! but never consumes samples (seen on Linux with ALSA, #136) must not freeze playback.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::support::demo_session;
use filmcraft_engine::Session;
use filmcraft_time::Tick;
use filmcraft_ui_egui::{AudioOut, FilmcraftApp};
use serde_json::json;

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

/// Drive the transport by a fixed number of 48 kHz samples per poll. A slow UI pass
/// must not consume the rest of a short clip before the test sends its next input.
pub(super) fn stepped_audio(per_poll: u64) -> Box<dyn AudioOut> {
    Box::new(FakeOut { played: Arc::new(AtomicU64::new(0)), per_poll, started: false, note: None })
}

/// Play for `steps` × 0.25 s of simulated time with the given output; the playhead in seconds.
fn play_with(per_poll: u64, steps: usize) -> (f64, bool) {
    let mut s = demo_session();
    s.set_playhead(Tick::ZERO);
    let mut app = FilmcraftApp::new(s, &egui::Context::default());
    app.audio = Some(stepped_audio(per_poll));
    let mut h = crate::support::harness().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(0.25).build_eframe(move |cc| {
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

/// A playback hold set over automation shows in the Program monitor as playback does: its
/// playing badge appears and its Play-Stop toggle shows pressed, and the hold being taken
/// away takes both with it.
#[test]
fn a_playback_hold_shows_the_program_monitor_playing() {
    use crate::support::{Drive as _, Launch as _};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    use serde_json::json;
    fn badge(d: &Driver) -> bool {
        d.harness.query_all(By::new()).any(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Playing in time") || l.starts_with("Dropping frames")))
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

/// Playback status belongs beside the timecode even when the monitor changes size.
#[test]
fn program_playback_status_stays_below_the_picture() {
    use crate::support::{Drive as _, Launch as _};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

    let mut d = Driver::demo();
    d.frames(3);
    d.ok("ui.set", json!({"playback": {"hold": true}}));
    for width in [2200.0, 960.0] {
        d.harness.set_size(egui::vec2(width, 900.0));
        for (dropped, status) in [(0, "Playing in time"), (1, "Dropping frames")] {
            d.harness.state_mut().playback.meter.dropped = dropped;
            d.frames(3);
            let [_, y, _, h] = d.element("program.picture").unwrap();
            let [x, _, w, _] = d.element("panel.Program").unwrap();
            let [left, top, field_width, height] = d.element("program.timecode").unwrap();
            let badge = d.harness.query_all(By::new()).find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with(status))).expect(status);
            let badge = badge.rect();
            assert!(badge.top() >= y + h, "{status} at {badge:?} covers the picture ending at {}", y + h);
            assert!((top..=top + height).contains(&badge.center().y));
            assert!(badge.left() >= left + field_width && badge.right() <= x + w);
        }
    }
}

/// The status slot is as wide as the status words need, whatever the time field's width: a short display format
/// (frames) leaves the slot as wide as the default one does, so the words are not cut.
#[test]
fn program_playback_status_slot_does_not_follow_the_time_field() {
    use crate::support::{Drive as _, Launch as _};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

    let mut d = Driver::demo();
    d.frames(3);
    d.ok("ui.set", json!({"playback": {"hold": true}}));
    d.harness.set_size(egui::vec2(2200.0, 900.0));
    d.harness.state_mut().playback.meter.dropped = 1;
    let mut widths = Vec::new();
    for display in ["timecode", "frames"] {
        d.exec("sequence.settings", json!({"videoDisplay": display}));
        d.frames(3);
        let badge = d.harness.query_all(By::new()).find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("Dropping frames"))).expect(display);
        widths.push(badge.rect().width());
    }
    assert!((widths[0] - widths[1]).abs() < 0.5, "the slot follows the time field: {widths:?}");
}

/// Control: a device that plays keeps driving the clock (0.1 s of audio per poll).
#[test]
fn a_playing_audio_device_drives_the_clock() {
    let (t, audio_clock) = play_with(4_800, 8);
    assert!(t > 0.2, "{t:.2} s");
    assert!(audio_clock);
}

/// A 1080p25 long-GOP H.264 clip with AAC sound (one keyframe in 250 frames), made with ffmpeg.
/// `None` only when ffmpeg is not installed; any other fixture failure fails the test.
fn long_gop_clip() -> Option<std::path::PathBuf> {
    let dir = filmcraft_testkit::fixtures_dir("ui-egui");
    let path = dir.join("play-start-1080p.mp4");
    if !path.exists() {
        let tmp = filmcraft_testkit::temp_path(&path);
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=25:duration=12"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=12"])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-g", "250", "-bf", "2", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&tmp)
            .status();
        match status {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("running ffmpeg: {e}"),
            Ok(s) if !s.success() => panic!("ffmpeg could not make the fixture: {s}"),
            Ok(_) => {}
        }
        filmcraft_testkit::fixtures::publish(&tmp, &path).unwrap_or_else(|e| panic!("publishing the fixture: {e}"));
    }
    Some(path)
}

/// Play on the long-GOP clip from the middle of its group of pictures, after `idle_frames` UI
/// frames of the paused picture, with `pause` of real time before each UI frame (each frame's time
/// is the real time, as in a window). Returns the UI frames and the real seconds until the clock
/// started, and whether the first frames were ready then (not a timeout); `None` without ffmpeg.
fn play_start(idle_frames: usize, pause: std::time::Duration) -> Option<(usize, f64, bool)> {
    let clip = long_gop_clip()?;
    let mut s = Session::default();
    s.execute("prefs.set", json!({"key": "playback.startWaitSeconds", "value": 0.1})).unwrap();
    let r = s.execute("file.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let item = r["items"][0].as_u64().unwrap();
    s.execute("file.newSequenceFromClip", json!({"items": [item]})).unwrap();
    s.set_playhead(Tick::from_seconds_f64(6.0));
    let mut app = FilmcraftApp::new(s, &egui::Context::default());
    app.audio = Some(stepped_audio(800));
    let mut h = crate::support::harness().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(1.0 / 60.0).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    let (opened, opened_at) = (std::time::Instant::now(), h.ctx.input(|i| i.time));
    let frame = |h: &mut crate::support::AppHarness| {
        std::thread::sleep(pause);
        h.input_mut().time = Some(opened_at + opened.elapsed().as_secs_f64());
        h.step();
    };
    for _ in 0..idle_frames {
        frame(&mut h);
    }
    h.state_mut().play(1.0);
    let t0 = std::time::Instant::now();
    let mut frames = 0;
    while h.state_mut().playback.preroll.is_some() && frames < 120 {
        frame(&mut h);
        frames += 1;
    }
    let ready = h.state_mut().playback.preroll_ready;
    Some((frames, t0.elapsed().as_secs_f64(), ready))
}

/// #3600, wall clock: real seconds from Play to the clock starting on the long-GOP clip. Depends
/// on decode speed and machine load, so it is a timing run (docs/testing.md §5): `cargo test
/// --release -p filmcraft-ui-egui --test it play_start_wait -- --ignored --nocapture` on an idle
/// machine. About 0.15 s on an Apple-silicon Mac; it was 0.53 s right after a seek.
#[test]
#[ignore = "wall-clock timing: run on an idle machine (docs/testing.md §5)"]
fn play_start_wait_in_real_time() {
    let frame = std::time::Duration::from_millis(16);
    let (Some((warm_frames, warm, warm_ready)), Some((cold_frames, cold, cold_ready))) = (play_start(90, frame), play_start(3, frame)) else {
        eprintln!("SKIPPED (play_start_wait_in_real_time): ffmpeg not installed");
        return;
    };
    eprintln!("Play waited {warm:.3} s after the picture settled, {cold:.3} s right after the seek");
    assert!(warm < 0.2, "Play waited {warm:.2} s with the picture settled");
    assert!(cold < 0.25, "Play waited {cold:.2} s right after the seek");
    // and it did wait for frames, or they were ready: a cap of 0 would start the clock on the first UI frame
    // (the frames being ready sooner ends the wait sooner, which is fine)
    assert!(
        (warm_ready || warm_frames >= 4) && (cold_ready || cold_frames >= 4),
        "Play started the clock early without the frames ready: {warm_frames} / {cold_frames} UI frames"
    );
}
