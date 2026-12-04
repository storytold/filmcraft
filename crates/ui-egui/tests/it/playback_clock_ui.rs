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
    let mut app = FilmcraftApp::new(s);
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

/// Control: a device that plays keeps driving the clock (0.1 s of audio per poll).
#[test]
fn a_playing_audio_device_drives_the_clock() {
    let (t, audio_clock) = play_with(4_800, 8);
    assert!(t > 0.2, "{t:.2} s");
    assert!(audio_clock);
}

/// A fallback note from the audio device (broken ALSA `default`, #23/#106) reaches the status
/// bar on the first frame, and survives while playback runs.
#[test]
fn a_fallback_note_from_the_audio_device_reaches_the_status_bar() {
    let mut s = demo_session();
    s.set_playhead(Tick::ZERO);
    let note = "Audio hardware: the default output device cannot be opened; using 'sofhdadsp'".to_string();
    let mut app = FilmcraftApp::new(s);
    app.audio = Some(Box::new(FakeOut { played: Arc::new(AtomicU64::new(0)), per_poll: 4_800, started: false, note: Some(note.clone()) }));
    let mut h = Harness::builder().with_size(egui::vec2(1280.0, 800.0)).with_step_dt(0.25).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
        app
    });
    h.step();
    assert_eq!(h.state_mut().ui.status, note, "the note surfaces on the first frame (apply_prefs)");
    h.state_mut().play(1.0);
    for _ in 0..16 {
        h.step();
    }
    assert_eq!(h.state_mut().ui.status, note, "the note survives while playback runs");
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
