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

/// The playback status is a dot at every panel width, not words, and it also tells a play that drops most of its frames.
/// Each status is the dot's accessible name and has a shape of its own, so its colour is not the only signal.
#[test]
fn program_playback_status_is_a_dot_that_also_tells_most_frames_dropping() {
    use crate::support::{Drive as _, Launch as _, painted_texts};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

    /// The circles painted in the dot's place, as (radius, whether it is filled).
    fn circles(d: &Driver, rect: egui::Rect) -> Vec<(f32, bool)> {
        fn walk(shape: &egui::Shape, rect: egui::Rect, out: &mut Vec<(f32, bool)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, rect, out)),
                egui::Shape::Circle(c) if rect.contains(c.center) => out.push((c.radius, c.fill != egui::Color32::TRANSPARENT)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        d.harness.output().shapes.iter().for_each(|s| walk(&s.shape, rect, &mut out));
        out
    }

    let mut d = Driver::demo();
    d.frames(3);
    d.ok("ui.set", json!({"playback": {"hold": true}}));
    for width in [2200.0, 960.0] {
        d.harness.set_size(egui::vec2(width, 900.0));
        let mut shapes = Vec::new();
        d.harness.state_mut().playback.meter.start(1.0);
        // every frame shown, then one frame that never was, then a long run of them
        let shown = [(0..200, true)];
        let one_dropped = [(200..201, false), (201..206, true)];
        let most_dropped = [(206..400, false)];
        for (runs, status) in [(&shown[..], "Playing in time"), (&one_dropped[..], "Dropping frames"), (&most_dropped[..], "Dropping most frames")] {
            for (frames, exact) in runs {
                frames.clone().for_each(|frame| d.harness.state_mut().playback.meter.refresh(frame, *exact));
            }
            d.frames(3);
            let dot = d.harness.query_all(By::new()).find(|n| n.accesskit_node().label().as_deref() == Some(status)).expect(status).rect();
            assert!(dot.width() < dot.height() * 1.5, "{status} takes no room for words: {dot:?}");
            assert!(painted_texts(&d.harness).iter().all(|t| !t.galley.text().contains(status)), "{status} is not written out");
            shapes.push(circles(&d, dot));
        }
        assert!(shapes.iter().all(|s| !s.is_empty()), "every status paints its dot: {shapes:?}");
        assert!(shapes[0] != shapes[1] && shapes[1] != shapes[2] && shapes[0] != shapes[2], "each status has its own shape: {shapes:?}");
    }
}

/// After Stop the dot goes on telling how the sequence's last play went, until its next play starts. Each sequence has
/// its own, and a play stopped before its clock started has nothing to tell.
#[test]
fn program_playback_status_stays_after_stop_for_each_sequence() {
    use crate::support::{Drive as _, Launch as _};
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

    /// The names of the status dots shown.
    fn status(d: &mut Driver) -> Vec<String> {
        d.frames(3);
        let names = ["Playing in time", "Dropping frames", "Dropping most frames", "Last play:"];
        d.harness.query_all(By::new()).filter_map(|n| n.accesskit_node().label()).filter(|l| names.iter().any(|name| l.starts_with(name))).collect()
    }
    /// Count frames of the running play, without stepping the window.
    fn count(d: &mut Driver, frames: std::ops::Range<i64>, exact: bool) {
        frames.for_each(|frame| d.harness.state_mut().playback.meter.refresh(frame, exact));
    }
    fn play(d: &mut Driver) {
        d.harness.state_mut().play(1.0);
    }
    fn stop(d: &mut Driver) {
        d.harness.state_mut().stop();
    }

    let mut d = Driver::demo();
    assert!(status(&mut d).is_empty(), "nothing has played yet");
    let first = d.app().session.state.active_sequence.unwrap().0;

    // stopped before the first picture was up: no frame was dropped, and there is nothing to tell
    play(&mut d);
    count(&mut d, 0..1, false);
    stop(&mut d);
    assert!(status(&mut d).is_empty(), "a play that never started");

    play(&mut d);
    count(&mut d, 0..200, true);
    count(&mut d, 200..201, false);
    count(&mut d, 201..210, true);
    stop(&mut d);
    assert_eq!(status(&mut d), ["Last play: dropped frames"]);

    d.exec("file.newSequence", json!({"name": "Other"}));
    let other = d.app().session.state.active_sequence.unwrap().0;
    assert!(status(&mut d).is_empty(), "the new sequence has not played");
    play(&mut d);
    count(&mut d, 0..100, true);
    stop(&mut d);
    assert_eq!(status(&mut d), ["Last play: in time"]);
    d.exec("sequence.open", json!({"item": first}));
    assert_eq!(status(&mut d), ["Last play: dropped frames"], "the first sequence keeps its own");

    // the next play starts clean, and most of its frames drop
    d.exec("sequence.open", json!({"item": other}));
    play(&mut d);
    assert_eq!(d.app().playback.meter.counts(), (0, 0));
    count(&mut d, 0..100, false);
    // another sequence switched in under the running play: the result of the one that played is kept
    d.exec("sequence.open", json!({"item": first}));
    d.frames(3);
    assert!(d.app().playback.playing, "the play goes on");
    assert!(d.app().playback.meter.counts().1 < 90, "and is counted afresh for the sequence switched in");
    stop(&mut d);
    d.exec("sequence.open", json!({"item": other}));
    assert_eq!(status(&mut d), ["Last play: dropped most frames"]);

    d.exec("sequence.open", json!({"item": first}));
    play(&mut d);
    count(&mut d, 0..100, true);
    stop(&mut d);
    assert_eq!(status(&mut d), ["Last play: in time"]);

    // Export's preview plays the sequence without the Program monitor: the status keeps the last Program play
    d.ok("ui.set", json!({"mode": "export"}));
    play(&mut d);
    d.frames(3);
    count(&mut d, 0..100, false);
    stop(&mut d);
    d.ok("ui.set", json!({"mode": "edit"}));
    assert_eq!(status(&mut d), ["Last play: in time"], "a play that stayed in Export");

    // carried into Edit while it runs, the Program monitor shows it, and it is the sequence's last play
    d.ok("ui.set", json!({"mode": "export"}));
    play(&mut d);
    d.ok("ui.set", json!({"mode": "edit"}));
    d.frames(3);
    assert!(d.app().playback.playing, "the play goes on");
    count(&mut d, 0..100, false);
    stop(&mut d);
    assert_eq!(status(&mut d), ["Last play: dropped most frames"], "a play begun in Export and seen in Edit");

    // another project says nothing of the one before it, whose ids it may share
    d.exec("file.openDemoProject", json!({"force": true}));
    assert!(status(&mut d).is_empty(), "a newly opened project has not played");
}

/// The names of the status dots shown, after the window has drawn.
fn status_dots(d: &mut Driver) -> Vec<String> {
    use crate::support::Drive as _;
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};

    d.frames(3);
    let names = ["Playing in time", "Dropping frames", "Dropping most frames", "Last play:"];
    d.harness.query_all(By::new()).filter_map(|n| n.accesskit_node().label()).filter(|l| names.iter().any(|name| l.starts_with(name))).collect()
}

/// A sequence switched under a running play ends the count of the one before as Stop would: the frame whose picture
/// never came was dropped once the clock ran, and is not counted before that.
#[test]
fn a_sequence_switched_under_a_play_counts_the_frame_it_was_waiting_for() {
    use crate::support::{Drive as _, Launch as _};

    let mut d = Driver::demo();
    d.frames(3);
    let demo = d.app().session.state.active_sequence.unwrap().0;
    d.exec("file.newSequence", json!({"name": "Other"}));
    let other = d.app().session.state.active_sequence.unwrap().0;

    for (clock_runs, frames, expected) in [(false, 1, vec![]), (true, 2, vec!["Last play: dropped frames".to_owned()])] {
        let app = d.harness.state_mut();
        app.play(1.0);
        if clock_runs {
            app.playback.preroll = None;
            app.playback.meter.refresh(0, true);
        }
        app.playback.meter.refresh(frames - 1, false);
        // without stepping the window in between, so the Program monitor counts nothing more for the sequence left
        app.session.execute("sequence.open", json!({"item": demo})).unwrap();
        d.frames(3);
        assert!(d.app().playback.playing, "the play goes on");
        d.harness.state_mut().stop();
        d.exec("sequence.open", json!({"item": other}));
        assert_eq!(status_dots(&mut d), expected, "clock running: {clock_runs}");
    }
}

/// With the multi-camera grid alone in the Program monitor its picture is not up, so nothing measures the play: no dot
/// claims it is in time, and the frames passed meanwhile are not dropped ones once the picture is back.
#[test]
fn program_playback_status_is_not_told_while_the_multicam_preview_is_hidden() {
    use crate::support::{Drive as _, Launch as _};

    let mut d = Driver::demo();
    d.frames(3);
    let demo = d.app().session.state.active_sequence.unwrap().0;
    d.harness.state_mut().play(1.0);
    d.frames(3);
    d.harness.state_mut().stop();
    assert!(!status_dots(&mut d).is_empty(), "the demo sequence has played with its picture up");
    d.exec("file.newSequence", json!({"name": "Other"}));

    d.ok("ui.menu.invoke", json!({"id": "multicam.toggleView"}));
    d.exec("multicam.showPreviewMonitor", json!({"enabled": false}));
    // switched under the play without stepping the window: the empty sequence would end it
    d.harness.state_mut().play(1.0);
    d.harness.state_mut().session.execute("sequence.open", json!({"item": demo})).unwrap();
    assert_eq!(status_dots(&mut d), Vec::<String>::new(), "nothing is measured");
    assert!(d.app().playback.playing, "the play goes on");
    d.harness.state_mut().stop();
    assert_eq!(status_dots(&mut d), Vec::<String>::new(), "its earlier result no longer tells of its last play");
    let stats = d.ok("perf.stats", json!({}));
    assert!(stats["playback"]["health"].is_null(), "no frame was counted: {}", stats["playback"]);

    // hidden part way through: the picture comes back far from the last frame counted
    d.ok("ui.set", json!({"playback": {"hold": true}}));
    d.exec("multicam.showPreviewMonitor", json!({"enabled": true}));
    d.harness.state_mut().play(1.0);
    d.frames(3);
    d.exec("multicam.showPreviewMonitor", json!({"enabled": false}));
    let meter = &mut d.harness.state_mut().playback.meter;
    meter.start(1.0);
    (-500..-495).for_each(|frame| meter.refresh(frame, true));
    assert_eq!(status_dots(&mut d), Vec::<String>::new(), "what was counted before is not how the play goes now");
    let stats = d.ok("perf.stats", json!({}));
    assert!(stats["playback"]["health"].is_null(), "nor does perf.stats tell it: {}", stats["playback"]);
    d.exec("multicam.showPreviewMonitor", json!({"enabled": true}));
    d.frames(3);
    let stats = d.ok("perf.stats", json!({}));
    assert!(stats["playback"]["health"].is_string(), "with the picture up the play is measured again: {}", stats["playback"]);
    let dropped = d.app().playback.meter.counts().1;
    // far fewer than the 495 passed over without a picture; a few drop in this headless window anyway
    assert!(dropped < 200, "frames with no picture to show were not dropped: {dropped}");
}

/// The status slot keeps its width whatever the time field's: a short display format (frames) leaves it as wide as the
/// default one does.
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
/// frames of the paused picture, with `pause` of real time per UI frame (the UI clock advances
/// 1/60 s per frame either way). Returns the UI frames and the real seconds until the clock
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
    for _ in 0..idle_frames {
        std::thread::sleep(pause);
        h.step();
    }
    h.state_mut().play(1.0);
    let t0 = std::time::Instant::now();
    let mut frames = 0;
    while h.state_mut().playback.preroll.is_some() && frames < 120 {
        std::thread::sleep(pause);
        h.step();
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
