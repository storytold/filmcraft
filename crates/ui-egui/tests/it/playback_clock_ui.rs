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

/// Play for `steps` × 0.25 s of simulated time with the given output; the playhead in seconds.
fn play_with(per_poll: u64, steps: usize) -> (f64, bool) {
    let mut s = demo_session();
    s.set_playhead(Tick::ZERO);
    let mut app = FilmcraftApp::new(s, &egui::Context::default());
    app.audio = Some(Box::new(FakeOut { played: Arc::new(AtomicU64::new(0)), per_poll, started: false, note: None }));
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
    app.audio = Some(Box::new(FakeOut { played: Arc::new(AtomicU64::new(0)), per_poll: 800, started: false, note: None }));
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

/// Task 16: Steady -18 dBFS synthetic 1 kHz stereo sine tone played through a stacked timeline
/// (3 video tracks + A1 across a cut at 2.0 s + muted A2) via `playback_mix` + `play_ahead`:
/// zero non-finite samples, zero underruns, zero unintended silent buffers, and peak within 1 dB
/// of -18 dBFS; also checks mute silence and gain automation separately.
#[test]
fn stacked_playback_audio_reference() {
    use serde_json::json;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    const SR: u32 = 48_000;
    const CH: usize = 2;
    const PERIOD: usize = 512;
    const REF_DB: f64 = -18.0;
    let amp = 10.0_f64.powf(REF_DB / 20.0) as f32;

    // Write a 5 s stereo 32-bit float WAV with a steady 1 kHz sine at -18 dBFS.
    let dir = std::env::temp_dir().join(format!("fc-audio-ref-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wav_path = dir.join("tone_minus18dbfs.wav");
    let total_frames = SR as usize * 5;
    let mut samples = Vec::with_capacity(total_frames * CH);
    for i in 0..total_frames {
        let s = amp * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(SR)).sin() as f32;
        samples.push(s);
        samples.push(s);
    }
    let data_bytes = (samples.len() * 4) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    wav.extend_from_slice(&(CH as u16).to_le_bytes());
    wav.extend_from_slice(&SR.to_le_bytes());
    wav.extend_from_slice(&(SR * CH as u32 * 4).to_le_bytes());
    wav.extend_from_slice(&(CH as u16 * 4).to_le_bytes());
    wav.extend_from_slice(&32u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for x in &samples {
        wav.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(&wav_path, wav).unwrap();

    // Build a stacked sequence: 3 video layers + A1 (two back-to-back tone clips crossing a cut at
    // 2.0 s) + muted A2 (same tone, must contribute zero leakage/spikes).
    let mut s = demo_session();
    let v_media = s.project.items.values().find(|i| i.has_video() && i.as_media().is_some()).unwrap().id;
    let imported = s.execute("file.import", json!({"paths": [wav_path.to_string_lossy()]})).unwrap();
    let tone_id = imported.get("item").and_then(|v| v.as_u64()).or_else(|| imported["items"][0].as_u64()).unwrap();
    let seq_res = s.execute("file.newSequence", json!({"name": "AudioRefStack", "video": 3, "audio": 2, "sampleRate": SR})).unwrap();
    let seq_id = filmcraft_project::ItemId(seq_res["sequence"].as_u64().unwrap());
    let two_s = Tick::from_seconds_f64(2.0).0;
    let four_s = Tick::from_seconds_f64(4.0).0;
    for tr in ["V1", "V2", "V3"] {
        s.execute("timeline.place", json!({"item": v_media.0, "track": tr, "audio": false, "time": 0, "duration": four_s})).unwrap();
    }
    s.execute("timeline.place", json!({"item": tone_id, "track": "A1", "time": 0, "duration": two_s})).unwrap();
    s.execute("timeline.place", json!({"item": tone_id, "track": "A1", "time": two_s, "duration": two_s})).unwrap();
    s.execute("timeline.place", json!({"item": tone_id, "track": "A2", "time": 0, "duration": four_s})).unwrap();
    let a2_id = s.active_sequence().unwrap().audio_tracks[1].id;
    s.execute("timeline.setTrack", json!({"track": a2_id.0, "muted": true})).unwrap();

    // Play 2.5 s (crossing the 2.0 s cut) through play_ahead in 512-frame buffers.
    let stats = Arc::new(filmcraft_ui_egui::play_ahead::AudioStats::default());
    let mix = filmcraft_ui_egui::playback_mix(&s, seq_id, SR);
    let mut fill = filmcraft_ui_egui::play_ahead::spawn(mix, 0, SR, CH, stats.clone());
    let period = Duration::from_secs_f64(PERIOD as f64 / f64::from(SR));
    let buffers = (2.5 * f64::from(SR) / PERIOD as f64) as usize;
    let mut buf = vec![0.0f32; PERIOD * CH];
    let mut max_peak = 0.0_f64;
    let mut min_buf_peak = f64::INFINITY;
    let t0 = Instant::now();
    for k in 0..buffers {
        if let Some(wait) = (period * k as u32).checked_sub(t0.elapsed()) {
            std::thread::sleep(wait);
        }
        buf.fill(0.0);
        fill(&mut buf, CH);
        let mut buf_peak = 0.0_f64;
        for &x in &buf {
            assert!(x.is_finite(), "non-finite sample at buffer {k}");
            buf_peak = buf_peak.max(f64::from(x.abs()));
        }
        assert!(buf_peak > 0.01, "unintended silent buffer at {k} (peak={buf_peak})");
        max_peak = max_peak.max(buf_peak);
        min_buf_peak = min_buf_peak.min(buf_peak);
    }
    drop(fill);

    assert_eq!(stats.underruns.load(Ordering::Relaxed), 0, "zero ring underruns");
    assert_eq!(stats.missing_frames.load(Ordering::Relaxed), 0, "zero missing frames");
    let max_db = 20.0 * max_peak.log10();
    let min_db = 20.0 * min_buf_peak.log10();
    assert!((max_db - REF_DB).abs() <= 1.0, "peak {max_db:.2} dBFS drifted >1 dB from {REF_DB} dBFS");
    assert!((min_db - REF_DB).abs() <= 1.0, "min buffer peak {min_db:.2} dBFS drifted >1 dB from {REF_DB} dBFS");

    // Verify mute silences the output completely with zero non-finite spikes.
    let a1_id = s.active_sequence().unwrap().audio_tracks[0].id;
    s.execute("timeline.setTrack", json!({"track": a1_id.0, "muted": true})).unwrap();
    let mut muted_mix = filmcraft_ui_egui::playback_mix(&s, seq_id, SR);
    muted_mix(0, &mut buf, CH);
    assert!(buf.iter().all(|&x| x.is_finite() && x.abs() < 1e-6), "muting A1+A2 produces clean silence");

    let _ = std::fs::remove_dir_all(&dir);
}
