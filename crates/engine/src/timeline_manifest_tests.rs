//! `timeline.assemble`: deterministic manifest-driven assembly, note markers, rollback.

use std::path::Path;

use filmcraft_project::TrackKind;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;
use crate::media_test_util::{make_movie, tmp_dir};

/// A 2 s movie (48 frames at 24 fps, with sound), a 1 s wav, and a manifest naming both —
/// the movie twice, the second time trimmed — with notes on the first and third entries.
fn fixture(tag: &str) -> (std::path::PathBuf, Value) {
    let dir = tmp_dir(tag);
    make_movie(&dir.join("a.mp4"), filmcraft_media::DemoScene::Aurora, 64, 36, 48);
    std::fs::write(dir.join("b.wav"), crate::voiceover::write_wav_f32(&vec![0.0; 48_000], 48_000)).unwrap();
    let manifest = json!({
        "version": 1,
        "sequence": {"name": "Assembly", "width": 64, "height": 36, "fps": 24, "video": 1, "audio": 1},
        "clips": [
            {"path": "a.mp4", "narration_text": "Opening wide shot", "director_notes": "Hold two beats"},
            {"path": "b.wav"},
            {"path": "a.mp4", "sourceInSeconds": 0.5, "durationSeconds": 1.0, "director_notes": "Cutaway"}
        ]
    });
    (dir, manifest)
}

/// (kind, track index, clip id, start, end) for every clip of the active sequence.
fn clips(s: &Session) -> Vec<(TrackKind, usize, u64, Tick, Tick)> {
    let q = s.active_sequence().unwrap();
    let mut v = Vec::new();
    for (kind, tracks) in [(TrackKind::Video, &q.video_tracks), (TrackKind::Audio, &q.audio_tracks)] {
        for (i, t) in tracks.iter().enumerate() {
            v.extend(t.items.iter().map(|c| (kind, i, c.id.0, c.start, c.end())));
        }
    }
    v.sort_by_key(|c| (c.3, c.0 == TrackKind::Audio, c.2));
    v
}

fn assemble_path(dir: &Path, manifest: &Value) -> String {
    let path = dir.join("manifest.json");
    std::fs::write(&path, serde_json::to_string(manifest).unwrap()).unwrap();
    path.to_string_lossy().into_owned()
}

/// The same manifest from a fresh project lands clips in the same order, on the same tracks, at
/// the same times, twice: sequential entries append on the per-track cursor (the wav joins the
/// audio cursor at 2 s; the trimmed reprise of the movie follows at the max cursor, 3 s), a
/// repeated path imports once, and notes become markers over exactly their clips.
#[test]
fn manifest_assembly_is_deterministic_and_marks_noted_clips() {
    let (dir, manifest) = fixture("manifest-deterministic");
    let path = assemble_path(&dir, &manifest);

    let mut runs = Vec::new();
    for _ in 0..2 {
        let mut s = Session::default();
        let at = s.playhead();
        let undo = s.history.undo.len();
        let r = s.execute("timeline.assemble", json!({"path": path})).unwrap();
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step for the whole assembly");
        assert_eq!(r["imported"].as_array().unwrap().len(), 2, "each distinct path imported once: {r}");
        assert_eq!(r["placed"].as_array().unwrap().len(), 3, "{r}");
        assert_eq!(r["markers"].as_array().unwrap().len(), 2, "only the noted entries get markers: {r}");
        runs.push(clips(&s));
        assert_eq!(s.undo().as_deref(), Some("Assemble Timeline From Manifest"));
        assert!(s.active_sequence().is_none(), "undo removes the assembled sequence");
        let _ = at;
    }
    assert_eq!(runs[0], runs[1], "same manifest, same starting project, same timeline");

    // Marker placement, checked on a third run left in place.
    let mut s = Session::default();
    s.execute("timeline.assemble", json!({"path": path})).unwrap();
    let inspected = s.execute("sequence.inspect", json!({})).unwrap();
    let markers = inspected["markers"].as_array().unwrap();
    assert_eq!(markers.len(), 2, "{inspected}");
    let sec = Tick::from_seconds_f64(1.0);
    assert_eq!(markers[0]["start"], json!(0), "{markers:?}");
    assert_eq!(markers[0]["duration"], json!(sec.0 * 2), "the marker spans its 2 s clip");
    assert_eq!(markers[0]["name"], json!("#1 a.mp4"));
    let comment0 = markers[0]["comment"].as_str().unwrap();
    assert!(comment0.contains("Narration: Opening wide shot"), "{comment0}");
    assert!(comment0.contains("Director notes: Hold two beats"), "{comment0}");
    assert_eq!(markers[1]["start"], json!(sec.0 * 3), "the reprise sits at the 3 s cursor");
    assert_eq!(markers[1]["duration"], json!(sec.0), "and spans its trimmed 1 s");
    assert!(markers[1]["comment"].as_str().unwrap().contains("Director notes: Cutaway"), "{markers:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A bad entry (here a missing file after a good one) fails the whole assembly: no sequence, no
/// imports, no history entry survive — the edit group rolls back.
#[test]
fn a_failed_entry_rolls_the_whole_assembly_back() {
    let (dir, manifest) = fixture("manifest-rollback");
    let mut manifest = manifest;
    manifest["clips"][1] = json!({"path": "missing.wav"});
    let path = assemble_path(&dir, &manifest);
    let mut s = Session::default();
    let items = s.project.items.len();
    let undo = s.history.undo.len();
    let err = s.execute("timeline.assemble", json!({"path": path})).unwrap_err().to_string();
    assert!(err.contains("entry 2"), "{err}");
    assert_eq!(s.project.items.len(), items, "the good first import was rolled back too");
    assert!(s.active_sequence().is_none());
    assert_eq!(s.history.undo.len(), undo);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The micro-stretch band is inclusive at both ends and dissolves outside it.
#[test]
fn stretch_band_is_95_to_105_percent_inclusive() {
    use crate::timeline_manifest::stretch_ratio;
    assert!(stretch_ratio(Tick(95), Tick(100)).is_some());
    assert!(stretch_ratio(Tick(105), Tick(100)).is_some());
    assert!(stretch_ratio(Tick(96), Tick(100)).is_some());
    assert!(stretch_ratio(Tick(949), Tick(1000)).is_none());
    assert!(stretch_ratio(Tick(1051), Tick(1000)).is_none());
    assert!(stretch_ratio(Tick(100), Tick(0)).is_none());
}

/// `fitSeconds`: within ±5% the clip stretches to fill its slot exactly; outside, it plays
/// natural and the edit into it gets the default 4-frame cross-dissolve (sound included);
/// an explicit `speed` overrides the fit entirely.
#[test]
fn fit_stretches_within_the_band_and_dissolves_outside_it() {
    let (dir, _manifest) = fixture("manifest-fit");
    let manifest = json!({
        "version": 1,
        "sequence": {"name": "Fit", "width": 64, "height": 36, "fps": 24, "video": 1, "audio": 1},
        "clips": [
            {"path": "a.mp4", "durationSeconds": 2.0, "fitSeconds": 2.1},
            {"path": "a.mp4", "durationSeconds": 1.0, "fitSeconds": 2.0},
            {"path": "a.mp4", "durationSeconds": 1.0, "fitSeconds": 1.04, "speed": 1.25}
        ]
    });
    let path = assemble_path(&dir, &manifest);
    let mut s = Session::default();
    let r = s.execute("timeline.assemble", json!({"path": path})).unwrap();
    let placed = r["placed"].as_array().unwrap();

    assert_eq!(placed[0]["fitMode"], json!("stretch"), "{r}");
    let speed = placed[0]["speed"].as_f64().unwrap();
    assert!((0.95..=1.05).contains(&speed), "stretch stays in band: {speed}");
    let rate = s.sequence_rate();
    let fit = rate.snap_nearest(Tick::from_seconds_f64(2.1));
    let stretched = Tick(placed[0]["duration"].as_i64().unwrap());
    assert!((stretched - fit).abs() <= rate.frame_duration(), "stretched clip fills its slot: {stretched:?} vs {fit:?}");

    assert_eq!(placed[1]["fitMode"], json!("dissolve"), "{r}");
    assert_eq!(placed[1]["transitions"].as_array().unwrap().len(), 2, "picture and sound dissolves: {r}");
    assert!(r["transitions"].as_array().unwrap().len() >= 2, "{r}");

    assert_eq!(placed[2]["fitMode"], json!("explicit"), "{r}");
    assert_eq!(placed[2]["speed"], json!(1.25), "{r}");
    let sped = Tick(placed[2]["duration"].as_i64().unwrap());
    assert!(sped < Tick::from_seconds_f64(1.0), "explicit speed shortens the clip, fit ignored: {sped:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A non-media entry is refused as such before `file.import` can dispatch it elsewhere (a
/// preset file would otherwise be persisted into the preset library, past `edit_group`'s reach).
#[test]
fn non_media_entries_are_refused_before_import() {
    let (dir, _m) = fixture("manifest-nonmedia");
    std::fs::write(dir.join("look.prfpset"), "{}").unwrap();
    let manifest = json!({"version": 1, "clips": [{"path": "look.prfpset"}]});
    let mut s = Session::default();
    let err = s.execute("timeline.assemble", json!({"manifest": manifest})).unwrap_err().to_string();
    assert!(err.contains("not a media file"), "{err}");
    assert!(s.project.items.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Speed is applied by the placement itself: shortening a clip with speed 1.25 overwrites only
/// its final 1 s span, leaving the existing clip that starts at 1 s intact (placing at natural
/// speed first would have overwritten it and speed-clamping would have truncated the source).
#[test]
fn sped_up_placement_overwrites_only_its_final_span() {
    let (dir, _m) = fixture("manifest-speed-span");
    let movie = dir.join("a.mp4").to_string_lossy().into_owned();
    let mut s = Session::default();
    let imported = s.execute("file.import", json!({"paths": [movie.clone()]})).unwrap();
    let item = imported["items"][0].as_u64().unwrap();
    s.execute("file.newSequence", json!({"name": "Existing", "width": 64, "height": 36, "fps": 24, "video": 1, "audio": 1})).unwrap();
    for frame in [0_i64, 24] {
        s.execute("timeline.place", json!({"item": item, "track": "V1", "audioTrack": "A1", "frame": frame, "duration": {"seconds": 1.0}})).unwrap();
    }
    let manifest = json!({"version": 1, "clips": [{"path": "a.mp4", "startSeconds": 0.0, "durationSeconds": 1.25, "speed": 1.25}]});
    let path = assemble_path(&dir, &manifest);
    let r = s.execute("timeline.assemble", json!({"path": path})).unwrap();
    assert_eq!(r["placed"][0]["fitMode"], json!("explicit"), "{r}");
    let sec = Tick::from_seconds_f64(1.0);
    assert_eq!(r["placed"][0]["duration"], json!(sec.0), "1.25 s at 1.25x fills 1 s: {r}");
    let placed = clips(&s);
    assert!(placed.iter().any(|c| c.0 == TrackKind::Video && c.3 == sec && c.4 == sec * 2), "the clip at 1 s survived: {placed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A video-only transition type (`dip_to_black`) dissolves the picture and gets no audio
/// transition, instead of failing the assembly on the audio registry lookup.
#[test]
fn video_only_transition_in_gets_no_audio_transition() {
    let (dir, _m) = fixture("manifest-video-transition");
    let manifest = json!({
        "version": 1,
        "sequence": {"name": "T", "width": 64, "height": 36, "fps": 24, "video": 1, "audio": 1},
        "clips": [
            {"path": "a.mp4", "durationSeconds": 1.0},
            {"path": "a.mp4", "durationSeconds": 1.0, "transitionIn": {"type": "dip_to_black", "frames": 4}}
        ]
    });
    let path = assemble_path(&dir, &manifest);
    let mut s = Session::default();
    let r = s.execute("timeline.assemble", json!({"path": path})).unwrap();
    assert_eq!(r["placed"][1]["transitions"].as_array().unwrap().len(), 1, "picture only: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Refused before anything is placed: unknown fields (a typo'd note field must not silently
/// drop the note) and non-positive durations.
#[test]
fn malformed_manifests_are_refused_before_placing_anything() {
    let (_dir, mut manifest) = fixture("manifest-validation");
    let mut s = Session::default();
    manifest["clips"][0]["narraton_text"] = json!("typo");
    let err = s.execute("timeline.assemble", json!({"manifest": manifest})).unwrap_err().to_string();
    assert!(err.contains("manifest"), "{err}");
    assert!(s.active_sequence().is_none() && s.project.items.is_empty(), "nothing was placed");

    let (_d, mut manifest) = fixture("manifest-validation-duration");
    manifest["clips"][0]["durationSeconds"] = json!(0);
    let err = s.execute("timeline.assemble", json!({"manifest": manifest})).unwrap_err().to_string();
    assert!(err.contains("entry 1") && err.contains("durationSeconds"), "{err}");
    assert!(s.active_sequence().is_none() && s.project.items.is_empty(), "nothing was placed");
}
