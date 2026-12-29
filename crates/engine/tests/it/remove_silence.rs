//! `audio.removeSilence`: what a preview finds, what applying it does to the timeline, and what it refuses.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use filmcraft_engine::Session;
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

const RATE: usize = 48_000;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("filmcraft-it-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A stereo WAV of alternating stretches, in seconds, beginning with a tone: `[2, 1, 3]` is 2 s of tone, 1 s of
/// silence and 3 s of tone.
fn write_wav(path: &Path, stretches: &[usize]) -> String {
    let mut samples = Vec::new();
    for (n, seconds) in stretches.iter().enumerate() {
        for i in 0..seconds * RATE {
            let tone = 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin();
            samples.extend([if n % 2 == 0 { tone } else { 0.0 }; 2]);
        }
    }
    std::fs::write(path, filmcraft_engine::previews::write_wav_f32(&samples, RATE as u32)).unwrap();
    path.to_string_lossy().into_owned()
}

/// A sequence with the recording on A1 and a matte of the same length on V1.
fn session(dir: &TempDir, stretches: &[usize]) -> Session {
    let mut s = Session::default();
    let wav = write_wav(&dir.0.join("speech.wav"), stretches);
    s.execute("file.newSequence", json!({"fps": 25, "video": 1, "audio": 1, "width": 16, "height": 16})).unwrap();
    let sound = s.execute("file.import", json!({"paths": [wav]})).unwrap()["items"][0].clone();
    s.execute("timeline.place", json!({"item": sound, "audioTrack": "A1", "frame": 0})).unwrap();
    let length: usize = stretches.iter().sum();
    s.execute("file.newColorMatte", json!({"name": "Picture", "color": "#336699", "width": 16, "height": 16, "seconds": length})).unwrap();
    let matte = s.project.items.iter().find(|(_, i)| i.name == "Picture").map(|(id, _)| id.0).unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V1", "frame": 0})).unwrap();
    s
}

fn secs(n: usize) -> Tick {
    Tick::from_units(n as i64, 1)
}

fn ranges(r: &Value) -> Vec<TimeRange> {
    let tick = |v: &Value| Tick(v.as_i64().unwrap());
    r["ranges"].as_array().unwrap().iter().map(|r| TimeRange::new(tick(&r["start"]), tick(&r["duration"]))).collect()
}

fn preview(s: &mut Session, p: Value) -> Vec<TimeRange> {
    ranges(&s.execute("audio.removeSilence", p.clone()).unwrap_or_else(|e| panic!("{p}: {e}")))
}

/// Where the last clip of V1 and of A1 ends.
fn ends(s: &Session) -> [Tick; 2] {
    let q = s.active_sequence().unwrap();
    [&q.video_tracks[0], &q.audio_tracks[0]].map(|t| t.items.iter().map(|i| i.end()).max().unwrap_or(Tick::ZERO))
}

#[test]
fn a_preview_reports_the_quiet_stretch_and_leaves_the_project_alone() {
    let dir = TempDir::new("silence-preview");
    let mut s = session(&dir, &[2, 3, 2]);
    let (project, undo) = (s.project.clone(), s.history.undo.len());

    let found = preview(&mut s, json!({}));
    let tighter = preview(&mut s, json!({"paddingSeconds": 1.0}));

    let ([cut], [padded]) = (found.as_slice(), tighter.as_slice()) else { panic!("one gap: {found:?} {tighter:?}") };
    assert!(cut.start >= secs(2) && cut.end() <= secs(5), "the cut stays inside the silence: {cut:?}");
    assert!(cut.duration > secs(2), "most of the silence goes: {cut:?}");
    assert!(padded.start > cut.start && padded.end() < cut.end(), "padding keeps more of the silence on both sides");
    assert!(preview(&mut s, json!({"minSeconds": 4})).is_empty(), "a pause shorter than the minimum stays");
    assert_eq!(*s.project, *project);
    assert_eq!(s.history.undo.len(), undo);
}

#[test]
fn applying_ripples_picture_and_sound_together_in_one_undo_step() {
    let dir = TempDir::new("silence-apply");
    let mut s = session(&dir, &[1, 2, 1, 2, 1]);
    let (project, undo, before) = (s.project.clone(), s.history.undo.len(), ends(&s));
    let found = preview(&mut s, json!({}));
    assert_eq!(found.len(), 2, "{found:?}");

    s.execute("audio.removeSilence", json!({"preview": false})).unwrap();

    let removed = found.iter().fold(Tick::ZERO, |sum, r| sum + r.duration);
    assert_eq!(ends(&s), before.map(|end| end - removed), "V1 and A1 lose exactly what the preview showed");
    assert_eq!(s.history.undo.len(), undo + 1, "both cuts are one undo step");
    s.undo();
    assert_eq!(s.project.sequence(s.state.active_sequence.unwrap()), project.sequence(s.state.active_sequence.unwrap()));
}

/// Audio is read in 10 s chunks: a silence that crosses, starts at or ends at the boundary is still one cut.
#[test]
fn silence_around_a_chunk_boundary_is_one_cut() {
    for stretches in [[8, 4, 2], [10, 3, 2], [7, 3, 4]] {
        let dir = TempDir::new("silence-chunk");
        let mut s = session(&dir, &stretches);
        let [tone, silence, _] = stretches;
        let found = preview(&mut s, json!({}));
        let [cut] = found.as_slice() else { panic!("{stretches:?}: {found:?}") };
        assert!(cut.start >= secs(tone) && cut.end() <= secs(tone + silence), "{stretches:?}: {cut:?}");
        assert!(cut.duration > secs(silence - 1), "{stretches:?}: {cut:?}");
    }
}

#[test]
fn an_all_silent_clip_is_cut_and_a_clip_without_silence_is_left_alone() {
    let dir = TempDir::new("silence-all");
    let mut s = session(&dir, &[0, 12]);
    let before = ends(&s);
    let found = preview(&mut s, json!({}));
    let [cut] = found.as_slice() else { panic!("{found:?}") };
    assert!(cut.start >= Tick::ZERO && cut.end() <= secs(12) && cut.duration > secs(11), "{cut:?}");
    s.execute("audio.removeSilence", json!({"preview": false})).unwrap();
    assert_eq!(ends(&s), before.map(|end| end - cut.duration), "only the padding is left");

    let dir = TempDir::new("silence-none");
    let mut s = session(&dir, &[12]);
    let (project, undo) = (s.project.clone(), s.history.undo.len());
    let r = s.execute("audio.removeSilence", json!({"preview": false})).unwrap();
    assert_eq!(r["removed"], 0, "{r}");
    assert_eq!(*s.project, *project);
    assert_eq!(s.history.undo.len(), undo, "nothing to cut adds no undo step");
}

#[test]
fn hostile_parameters_are_refused_without_an_edit() {
    let dir = TempDir::new("silence-hostile");
    let mut s = session(&dir, &[1, 2, 1]);
    let (project, undo) = (s.project.clone(), s.history.undo.len());
    let mut bad = vec![
        json!({"preview": "false"}),
        json!({"preview": null}),
        json!({"preview": false, "usePreview": 1}),
        json!({"preview": false, "usePreview": true}),
        json!({"track": -1}),
        json!({"track": u64::MAX}),
        json!({"track": ""}),
        json!({"track": {"id": 1}}),
        json!({"track": null}),
    ];
    for key in ["thresholdDb", "minSeconds", "paddingSeconds"] {
        for value in [json!(f64::MAX), json!(f64::MIN), json!(u64::MAX), json!(i64::MIN), json!("1"), json!([]), json!(null)] {
            bad.push(json!({ key: value }));
        }
    }
    for p in bad {
        assert!(s.execute("audio.removeSilence", p.clone()).is_err(), "{p}");
        let mut apply = p.clone();
        if p.get("preview").is_none() {
            apply["preview"] = json!(false);
            assert!(s.execute("audio.silencePreviewStart", p.clone()).is_err(), "{p}");
        }
        assert!(s.execute("audio.removeSilence", apply.clone()).is_err(), "{apply}");
    }
    assert_eq!(*s.project, *project);
    assert_eq!(s.history.undo.len(), undo);

    // the ends of the accepted ranges keep every cut on the timeline
    let end = ends(&s)[1];
    for p in [
        json!({"thresholdDb": 0, "minSeconds": 0, "paddingSeconds": 0}),
        json!({"thresholdDb": -120, "minSeconds": 0, "paddingSeconds": 0}),
        json!({"thresholdDb": 0, "minSeconds": 60, "paddingSeconds": 10}),
    ] {
        let found = preview(&mut s, p.clone());
        assert!(found.iter().all(|r| r.start >= Tick::ZERO && r.duration > Tick::ZERO && r.end() <= end), "{p}: {found:?}");
    }
}

/// A background preview answers to the settings in effect, however they are written.
#[test]
fn a_preview_is_polled_and_applied_with_equivalent_parameters() {
    let dir = TempDir::new("silence-equivalent");
    let mut s = session(&dir, &[1, 2, 1]);
    let track = s.active_sequence().unwrap().audio_tracks[0].id.0;
    let before = ends(&s);
    let spelled_out = json!({"track": track.to_string(), "thresholdDb": -40, "minSeconds": 0.7, "paddingSeconds": 0.12});

    s.execute("audio.silencePreviewStart", json!({})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while s.execute("audio.silencePreviewPoll", spelled_out.clone()).unwrap()["pending"] == true {
        assert!(Instant::now() < deadline, "the preview never finished");
        std::thread::sleep(Duration::from_millis(5));
    }
    s.execute("audio.removeSilence", json!({"track": track, "thresholdDb": -40.0, "preview": false, "usePreview": true})).unwrap();
    assert!(ends(&s)[1] < before[1]);

    s.undo();
    s.execute("audio.silencePreviewStart", json!({})).unwrap();
    let other = json!({"thresholdDb": -50, "preview": false, "usePreview": true});
    assert!(s.execute("audio.removeSilence", other).is_err(), "a preview made with other settings is not applied");
    assert_eq!(ends(&s), before);
}
