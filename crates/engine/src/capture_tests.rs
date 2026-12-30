//! Screen capture commands: the synthetic recorder's movie, the sequence it opens, pause/resume,
//! discard and settings validation.

use std::time::Duration;

use serde_json::{Value, json};

use crate::Session;

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("filmcraft-capture-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn start(s: &mut Session, dir: &std::path::Path, extra: Value) -> Value {
    let mut p = json!({"source": "synthetic", "width": 320, "height": 180, "fps": 15, "quality": 60, "dir": dir.to_string_lossy()});
    if let (Some(a), Some(b)) = (p.as_object_mut(), extra.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
    s.execute("capture.start", p).unwrap()
}

#[test]
fn synthetic_capture_records_a_movie_and_opens_a_sequence() {
    let d = dir("record");
    let mut s = Session::default();
    let started = start(&mut s, &d, json!({}));
    assert_eq!(started["recording"], json!(true));
    assert!(started["sources"].as_array().unwrap().iter().any(|v| v["id"] == "synthetic"), "the synthetic source is listed");
    assert_eq!(started["audio"], json!(false), "audio is not claimed yet");

    // starting a second capture is refused while one runs
    assert!(s.execute("capture.start", json!({"source": "synthetic"})).is_err());

    std::thread::sleep(Duration::from_millis(420));
    let status = s.execute("capture.status", json!({})).unwrap();
    let frames = status["frames"].as_u64().unwrap();
    assert!(frames >= 2, "frames were captured: {status}");
    assert_eq!(status["pipeline"], json!("cpu"), "headless sessions use the CPU compositor: {status}");
    assert_eq!(status["droppedFrames"], json!(0), "a synthetic take at 15 fps drops no target frame: {status}");
    assert!(status["frameMs"].as_f64().is_some_and(|ms| ms > 0.0), "frame load is reported: {status}");
    assert!(status["overload"].is_boolean(), "overload is reported: {status}");

    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["recording"], json!(false));
    assert_eq!(stopped["placed"], json!(true));
    let path = stopped["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).exists(), "the movie was written: {path}");
    assert_eq!(stopped["width"], json!(320));
    assert_eq!(stopped["height"], json!(180));

    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let item_id = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    assert_eq!(s.state.active_sequence, Some(seq_id), "the recording's sequence opens");
    assert!(s.state.open_sequences.contains(&seq_id));
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks.len(), 1);
    assert_eq!(seq.video_tracks[0].name, "Screen");
    assert_eq!(seq.video_tracks[0].items.len(), 1, "one clip on the screen track");
    let clip = &seq.video_tracks[0].items[0];
    assert_eq!(clip.item, item_id);
    assert_eq!(clip.start, filmcraft_time::Tick::ZERO);
    assert!(clip.duration > filmcraft_time::Tick::ZERO, "the clip lasts the recording");
    let media = s.project.item(item_id).unwrap().as_media().unwrap().clone();
    assert!(!media.offline, "the movie imports");
    assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((320, 180)));
    let undo = s.execute("history.list", json!({})).unwrap();
    assert_eq!(undo["undo"].as_array().map(Vec::len), Some(1), "stop imports and opens the sequence as one undoable step: {undo}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pause_holds_the_frame_count_and_discard_keeps_no_movie_or_sequence() {
    let d = dir("pause");
    let mut s = Session::default();
    start(&mut s, &d, json!({}));
    std::thread::sleep(Duration::from_millis(250));
    s.execute("capture.pause", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    let paused = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(paused["paused"], json!(true));
    let frames = paused["frames"].as_u64().unwrap();
    std::thread::sleep(Duration::from_millis(220));
    let still = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(still["frames"].as_u64().unwrap(), frames, "no frames are recorded while paused");
    s.execute("capture.resume", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(220));
    let resumed = s.execute("capture.status", json!({})).unwrap();
    assert!(resumed["frames"].as_u64().unwrap() > frames, "resume continues");
    let discarded = s.execute("capture.stop", json!({"discard": true})).unwrap();
    assert_eq!(discarded["placed"], json!(false));
    assert!(!std::path::Path::new(discarded["path"].as_str().unwrap()).exists(), "discard removes the file");
    assert!(s.state.active_sequence.is_none(), "no sequence was opened");

    // without automatic sequences, stop imports the movie only
    start(&mut s, &d, json!({"autoSequence": false}));
    std::thread::sleep(Duration::from_millis(220));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["placed"], json!(true));
    assert_eq!(stopped["sequence"], Value::Null);
    assert!(s.project.item(filmcraft_project::ItemId(stopped["item"].as_u64().unwrap())).is_some());
    assert!(s.state.active_sequence.is_none());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn settings_are_clamped_and_mask_commands_refuse_bad_values() {
    let mut s = Session::default();
    let r = s.execute("capture.settings", json!({"width": 99999, "height": 1, "fps": 500, "quality": 0, "autoSequence": false})).unwrap();
    assert_eq!(r["settings"]["width"], json!(3840));
    assert_eq!(r["settings"]["height"], json!(16));
    assert_eq!(r["settings"]["fps"], json!(60));
    assert_eq!(r["settings"]["quality"], json!(1));
    assert_eq!(r["settings"]["autoSequence"], json!(false));
    assert!(s.execute("capture.settings", json!({"fps": "fast"})).is_err());
    assert!(s.execute("capture.settings", json!({"zoomMode": "bogus"})).is_err(), "unknown zoom modes are refused");
    assert_eq!(s.execute("capture.settings", json!({"zoomMode": "action"})).unwrap()["settings"]["zoomMode"], json!("action"));
    let clamped = s
        .execute(
            "capture.settings",
            json!({"cursorSmoothing": 9.0, "cursorIdleHide": -2.0, "zoomActionKeys": true, "keystrokeStyle": 1, "keystrokePosition": 2, "keystrokeSize": 99.0, "keystrokeOpacity": -5.0, "keystrokeShortcutsOnly": true}),
        )
        .unwrap();
    assert_eq!(clamped["settings"]["cursorSmoothing"], json!(1.0));
    assert_eq!(clamped["settings"]["cursorIdleHide"], json!(0.0));
    assert_eq!(clamped["settings"]["zoomActionKeys"], json!(true));
    assert_eq!(clamped["settings"]["keystrokeStyle"], json!(1));
    assert_eq!(clamped["settings"]["keystrokePosition"], json!(2));
    assert_eq!(clamped["settings"]["keystrokeSize"], json!(2.5));
    assert_eq!(clamped["settings"]["keystrokeOpacity"], json!(0.0));
    assert_eq!(clamped["settings"]["keystrokeShortcutsOnly"], json!(true));
    assert!(s.execute("capture.settings", json!({"keystrokeStyle": 9})).is_err());
    assert_eq!(s.execute("capture.settings", json!({"zoomMode": "follow"})).unwrap()["settings"]["zoomMode"], json!("follow"));
    assert!(s.execute("capture.stop", json!({})).is_err(), "nothing is recording");
    assert_eq!(s.execute("capture.sources", json!({})).unwrap()["sources"][0]["kind"], json!("test"));
}

#[test]
fn synthetic_audio_is_muxed_into_the_movie_and_placed_on_linked_tracks() {
    let d = dir("audio");
    let mut s = Session::default();
    start(&mut s, &d, json!({"microphone": "synthetic", "systemAudio": true, "micGain": 1.0, "systemGain": 0.5}));
    std::thread::sleep(Duration::from_millis(420));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["audio"], json!(true), "{status}");
    assert_eq!(status["audioTracks"], json!(["microphone", "system"]), "{status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["audio"], json!(true), "{stopped}");
    assert_eq!(stopped["audioTracks"], json!(["microphone", "system"]), "{stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.audio_tracks.len(), 2, "a track per captured audio source");
    assert_eq!(seq.audio_tracks[0].name, "Capture Audio");
    assert_eq!(seq.audio_tracks[1].name, "System Audio");
    for (i, track) in seq.audio_tracks.iter().enumerate() {
        assert_eq!(track.items.len(), 1, "one audio clip per track");
        assert_eq!(track.items[0].audio_stream, i);
        assert!(track.items[0].link.is_some(), "linked to the screen clip");
        assert_eq!(track.items[0].duration, seq.video_tracks[0].items[0].duration);
    }
    let item = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    let media = s.project.item(item).unwrap().as_media().unwrap();
    assert_eq!(media.info.audio_streams.len(), 2, "the movie has both audio streams");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn countdown_holds_the_capture_and_can_be_cancelled() {
    let d = dir("countdown");
    let mut s = Session::default();
    start(&mut s, &d, json!({"countdownSeconds": 10}));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["phase"], json!("countdown"), "{status}");
    assert!(status["countdown"].as_u64().unwrap() >= 1, "{status}");
    assert_eq!(status["frames"], json!(0), "nothing is captured during the countdown");
    std::thread::sleep(Duration::from_millis(180));
    assert_eq!(s.execute("capture.status", json!({})).unwrap()["frames"], json!(0));
    assert!(s.execute("capture.pause", json!({})).is_err(), "pause is refused while counting down");
    let cancelled = s.execute("capture.stop", json!({"discard": true})).unwrap();
    assert_eq!(cancelled["placed"], json!(false));
    assert!(!std::path::Path::new(cancelled["path"].as_str().unwrap()).exists());

    start(&mut s, &d, json!({"countdownSeconds": 1}));
    assert_eq!(s.execute("capture.status", json!({})).unwrap()["phase"], json!("countdown"));
    std::thread::sleep(Duration::from_millis(1200));
    let running = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(running["phase"], json!("recording"), "{running}");
    assert!(running["frames"].as_u64().unwrap() >= 1, "{running}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["placed"], json!(true));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_region_crops_the_synthetic_frame_before_scaling() {
    let d = dir("region");
    let mut s = Session::default();
    start(&mut s, &d, json!({"region": {"x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0}}));
    std::thread::sleep(Duration::from_millis(260));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!((status["width"].as_u64(), status["height"].as_u64()), (Some(160), Some(180)), "half-width region keeps its aspect: {status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["width"], json!(160));
    assert_eq!(stopped["height"], json!(180));
    let bad = s.execute("capture.settings", json!({"region": {"x": 0.0}}));
    assert!(bad.is_err(), "an incomplete region is refused");
    let r = s.execute("capture.settings", json!({"region": null})).unwrap();
    assert_eq!(r["settings"]["region"], Value::Null);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_shortcuts_are_validated_and_persisted_in_preferences() {
    let mut s = Session::default();
    let r = s
        .execute(
            "capture.shortcuts",
            json!({
                "start": "Cmd+Shift+9", "pauseResume": "Cmd+Shift+8", "stop": "Cmd+Shift+7", "discard": "Cmd+Shift+6",
                "nextScene": "Cmd+Shift+5", "previousScene": "Cmd+Shift+4"
            }),
        )
        .unwrap();
    assert_eq!(r["shortcuts"]["start"], json!("Cmd+Shift+9"));
    assert_eq!(r["shortcuts"]["pauseResume"], json!("Cmd+Shift+8"));
    assert_eq!(r["shortcuts"]["nextScene"], json!("Cmd+Shift+5"));
    assert_eq!(r["shortcuts"]["previousScene"], json!("Cmd+Shift+4"));
    assert_eq!(s.prefs.capture.shortcuts.stop, "Cmd+Shift+7");
    assert_eq!(s.prefs.capture.shortcuts.next_scene, "Cmd+Shift+5");
    // two actions may not share one chord
    assert!(s.execute("capture.shortcuts", json!({"stop": "Cmd+Shift+9"})).is_err());
    // an unknown key is refused and leaves the saved set alone
    assert!(s.execute("capture.shortcuts", json!({"discard": "Cmd+NotAKey"})).is_err());
    assert_eq!(s.prefs.capture.shortcuts.discard, "Cmd+Shift+6");
    // empty turns one off
    let r = s.execute("capture.shortcuts", json!({"discard": ""})).unwrap();
    assert_eq!(r["shortcuts"]["discard"], json!(""));
    let got = s.execute("capture.shortcuts.get", json!({})).unwrap();
    assert_eq!(got["shortcuts"]["start"], json!("Cmd+Shift+9"));
    // round-trips through the preferences JSON
    let text = serde_json::to_string(&s.prefs).unwrap();
    let back: crate::autosave::Preferences = serde_json::from_str(&text).unwrap();
    assert_eq!(back.capture, s.prefs.capture);
}

#[test]
fn cursor_effects_record_events_and_camera_adds_a_second_track() {
    let d = dir("cursor-camera");
    let mut s = Session::default();
    start(
        &mut s,
        &d,
        json!({
            "width": 160, "height": 90, "fps": 15, "quality": 60,
            "cursorVisible": true, "clickHighlight": true, "zoomMode": "click", "zoomFactor": 2.0,
            "keystrokeCallouts": true, "camera": true, "cameraDevice": "synthetic"
        }),
    );
    std::thread::sleep(Duration::from_millis(1350));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["camera"], json!(true), "{status}");
    assert_eq!(status["events"], json!(true), "{status}");
    assert!(status["eventCount"].as_u64().unwrap() >= 1, "{status}");
    assert!(status["keystrokes"].as_u64().unwrap() >= 1, "synthetic keys are recorded: {status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["camera"], json!(true), "{stopped}");
    assert!(stopped["events"].as_u64().unwrap() >= 1, "{stopped}");
    assert!(stopped["keystrokes"].as_u64().unwrap() >= 1, "{stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks.len(), 2, "screen and camera tracks");
    assert_eq!(seq.video_tracks[0].name, "Screen");
    assert_eq!(seq.video_tracks[1].name, "Camera");
    assert_eq!(seq.video_tracks[1].items.len(), 1, "the camera movie is on V2");
    let cam = &seq.video_tracks[1].items[0];
    let motion = cam.effects.iter().find(|e| e.effect == "motion").expect("camera has its Motion effect");
    assert!(motion.param("scale").is_some_and(|p| matches!(p.value, filmcraft_project::ParamValue::Float(v) if v < 50.0)), "the camera bubble is scaled down");
    let item = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    assert!(s.project.item(item).is_some());
    let effects_path = stopped["take"]["effectsPath"].as_str().expect("events sidecar recorded");
    let sidecar: Value = serde_json::from_slice(&std::fs::read(effects_path).unwrap()).unwrap();
    let events = sidecar["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["kind"] == "down"), "a click was recorded: {sidecar}");
    let recorded_keys = sidecar["keyEvents"].as_array().unwrap();
    assert!(!recorded_keys.is_empty() && recorded_keys[0]["text"].is_string(), "keystrokes are saved in the sidecar: {sidecar}");
    // The Screen clip carries an editable Cursor Effects effect with the recorded events.
    let screen_clip_id = seq.video_tracks[0].items[0].id.0;
    let cursor_fx = seq.video_tracks[0].items[0].effect("cursor_effects").expect("editable Cursor Effects on the Screen clip");
    assert_eq!(cursor_fx.f64_at("zoom_factor", filmcraft_time::Tick::ZERO), 2.0);
    assert_eq!(cursor_fx.param("zoom_mode").unwrap().value, filmcraft_project::ParamValue::Choice(1));
    assert_eq!(cursor_fx.param("keystroke_callouts").unwrap().value, filmcraft_project::ParamValue::Bool(true));
    let stored = cursor_fx.cursor.as_deref().expect("events stored on the effect").events().expect("packed events decode");
    assert!(stored.iter().any(|e| e.kind == "down"), "the clip's stored events include the click");
    assert_eq!(stored.len(), events.len(), "the clip carries every recorded event");
    let stored_keys = cursor_fx.cursor.as_deref().unwrap().key_events().expect("packed keys decode");
    assert_eq!(stored_keys.len(), recorded_keys.len(), "the clip carries every recorded keystroke");
    // After the take, the cursor settings are ordinary effect parameters and stay editable.
    s.execute("effects.setParam", json!({"clip": screen_clip_id, "effect": "cursor_effects", "param": "cursor_visible", "value": false})).unwrap();
    let changed = s.project.sequence(seq_id).unwrap().video_tracks[0].items[0].effect("cursor_effects").unwrap();
    assert_eq!(changed.param("cursor_visible").unwrap().value, filmcraft_project::ParamValue::Bool(false));
    assert!(changed.cursor.is_some(), "editing a parameter keeps the recorded events");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cursor_track_commands_edit_events_keys_and_manual_zooms() {
    let d = dir("cursor-edit");
    let mut s = Session::default();
    start(
        &mut s,
        &d,
        json!({
            "width": 160, "height": 90, "fps": 15, "quality": 60,
            "cursorVisible": true, "keystrokeCallouts": true, "zoomMode": "action",
            "zoomActionKeys": true, "cursorSmoothing": 0.2, "cursorIdleHide": 1.5
        }),
    );
    std::thread::sleep(Duration::from_millis(950));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let clip = filmcraft_project::Project::sequence_clip_ids(s.project.sequence(seq_id).unwrap())[0];
    // The capture settings become editable Cursor Effects parameters.
    let initial = s.execute("capture.cursor.track", json!({"clip": clip.0})).unwrap();
    assert_eq!(initial["params"]["zoom_mode"], json!("action"));
    assert_eq!(initial["params"]["zoom_action_keys"], json!(true));
    assert!((initial["params"]["cursor_smoothing"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    assert!((initial["params"]["cursor_idle_hide"].as_f64().unwrap() - 1.5).abs() < 1e-6);
    let events = initial["events"].as_array().unwrap();
    assert!(!events.is_empty(), "pointer events are listed: {initial}");
    let keys = initial["keys"].as_array().unwrap();
    assert!(!keys.is_empty(), "key events are listed: {initial}");
    let duration = initial["duration"].as_i64().unwrap();
    assert!(duration > 0);

    // Smoothing and idle hiding edit the effect on the clip.
    s.execute("capture.cursor.smooth", json!({"clip": clip.0, "amount": 0.35})).unwrap();
    s.execute("capture.cursor.idleHide", json!({"clip": clip.0, "seconds": 0.8})).unwrap();
    assert!(s.execute("capture.cursor.smooth", json!({"clip": clip.0, "amount": 2.0})).is_err(), "out-of-range smoothing is refused");

    // Manual zooms can be added, moved and removed; adding one switches to manual mode.
    let added = s.execute("capture.cursor.zoom.add", json!({"clip": clip.0, "at": 0.2, "x": 0.4, "y": 0.6, "factor": 2.0, "duration": 0.5})).unwrap();
    assert_eq!(added["zooms"], json!(1));
    assert_eq!(added["zoom_mode"], json!("manual"));
    s.execute("capture.cursor.zoom.add", json!({"clip": clip.0, "at": 0.5, "factor": 1.5, "duration": 0.4})).unwrap();
    let moved = s.execute("capture.cursor.move", json!({"clip": clip.0, "kind": "zoom", "from": 0.2, "to": 0.3})).unwrap();
    assert_eq!(moved["moved"], json!(true), "{moved}");
    let track = s.execute("capture.cursor.track", json!({"clip": clip.0})).unwrap();
    let zooms = track["zooms"].as_array().unwrap();
    assert_eq!(zooms.len(), 2);
    assert!((zooms[0]["x"].as_f64().unwrap() - 0.4).abs() < 1e-5 && (zooms[0]["duration"].as_f64().unwrap() - 0.5).abs() < 1e-5);
    let removed = s.execute("capture.cursor.zoom.remove", json!({"clip": clip.0, "at": 0.3})).unwrap();
    assert_eq!(removed["zooms"], json!(1));
    let removed = s.execute("capture.cursor.zoom.remove", json!({"clip": clip.0, "at": 0.5})).unwrap();
    assert_eq!(removed["zooms"], json!(0));
    let track = s.execute("capture.cursor.track", json!({"clip": clip.0})).unwrap();
    assert_eq!(track["params"]["zoom_mode"], json!("off"), "removing the last manual zoom returns to off");

    // Removing a pointer move at its exact time leaves keys untouched, and undo restores it.
    let track = s.execute("capture.cursor.track", json!({"clip": clip.0})).unwrap();
    let move_event = track["events"].as_array().unwrap().iter().find(|e| e["kind"] == "move").cloned().expect("a move event");
    let at = move_event["time"].as_i64().unwrap() as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    let before_keys = track["keys"].as_array().unwrap().len();
    let removed = s.execute("capture.cursor.remove", json!({"clip": clip.0, "at": at, "kinds": ["move"]})).unwrap();
    assert_eq!(removed["removed"], json!(1), "{removed}");
    assert_eq!(removed["keys"], json!(before_keys), "removing pointer events keeps keys");
    s.execute("edit.undo", json!({})).unwrap();
    let restored = s.execute("capture.cursor.track", json!({"clip": clip.0})).unwrap();
    assert_eq!(restored["events"].as_array().unwrap().len(), track["events"].as_array().unwrap().len(), "undo restores the removed event");
    assert!(s.execute("capture.cursor.remove", json!({"clip": clip.0, "kinds": ["bogus"]})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_overlay_and_trim_commands_edit_the_take() {
    let d = dir("overlay-trim");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "microphone": "synthetic", "camera": true, "cameraDevice": "synthetic"}));
    std::thread::sleep(Duration::from_millis(900));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let clip = stopped["clip"].as_u64().unwrap();
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let initial = s.execute("capture.overlay.list", json!({"clip": clip})).unwrap();
    assert_eq!(initial["overlays"].as_array().unwrap().len(), 0);
    let added = s.execute("capture.overlay.add", json!({"clip": clip, "kind": "privacy"})).unwrap();
    let effect = added["effect"].as_u64().unwrap();
    assert_eq!(added["id"], json!("capture_privacy"), "{added}");
    let set = s
        .execute("capture.overlay.set", json!({"clip": clip, "effect": effect, "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.4, "style": 1, "strength": 20.0}))
        .unwrap();
    assert!((set["x"].as_f64().unwrap() - 0.1).abs() < 1e-6 && set["style"] == json!(1), "{:?}", set);
    let spotlight = s.execute("capture.overlay.add", json!({"clip": clip, "kind": "spotlight"})).unwrap();
    let list = s.execute("capture.overlay.list", json!({"clip": clip})).unwrap();
    assert_eq!(list["overlays"].as_array().unwrap().len(), 2);
    let removed = s.execute("capture.overlay.remove", json!({"clip": clip, "effect": spotlight["effect"]})).unwrap();
    assert_eq!(removed["removed"], json!(true));
    assert!(s.execute("capture.overlay.set", json!({"clip": clip, "effect": effect, "width": 5.0})).is_err());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.execute("capture.overlay.list", json!({"clip": clip})).unwrap()["overlays"].as_array().unwrap().len(), 2, "undo restores the removed overlay");

    // Preview helper renders the sequence frame at a clip-local time.
    let (w, h, rgba) = crate::capture::preview_take_rgba8(&s, filmcraft_project::ClipId(clip), filmcraft_time::Tick::ZERO, 160, 90).unwrap();
    assert_eq!((w, h), (160, 90));
    assert_eq!(rgba.len(), (w * h * 4) as usize);

    let seq = s.project.sequence(seq_id).unwrap();
    let old_duration = seq.video_tracks[0].items[0].duration.0;
    assert_eq!(seq.video_tracks.len(), 2, "screen and camera tracks");
    assert_eq!(seq.audio_tracks.len(), 1);
    let trimmed = s.execute("capture.take.trim", json!({"clip": clip, "inSeconds": 0.1, "outSeconds": 0.5, "ripple": true})).unwrap();
    assert!(trimmed["removed"].as_i64().unwrap() > 0, "{trimmed}");
    let seq = s.project.sequence(seq_id).unwrap();
    let new_duration = seq.video_tracks[0].items[0].duration.0;
    assert!(new_duration < old_duration, "the clip got shorter");
    assert_eq!(seq.video_tracks[1].items[0].duration.0, new_duration, "the camera clip trims with the screen clip");
    assert_eq!(seq.audio_tracks[0].items[0].duration.0, new_duration, "linked audio trims with the screen clip");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.sequence(seq_id).unwrap().video_tracks[0].items[0].duration.0, old_duration, "undo restores the trimmed take");
    assert!(s.execute("capture.take.trim", json!({"clip": clip, "inSeconds": 0.9, "outSeconds": 0.1})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_presets_save_apply_remove_and_persist() {
    let d = dir("presets");
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    s.execute("capture.settings", json!({"width": 1920, "height": 1080, "fps": 30, "codec": "h264"})).unwrap();
    let saved = s.execute("capture.preset.save", json!({"name": "Tutorial"})).unwrap();
    let id = saved["preset"]["id"].as_u64().unwrap();
    assert_eq!(s.execute("capture.presets", json!({})).unwrap()["presets"].as_array().unwrap().len(), 1);
    assert!(s.execute("capture.preset.save", json!({"name": "tutorial"})).is_err(), "duplicate names are refused");
    assert!(s.execute("capture.preset.save", json!({"name": "   "})).is_err(), "blank names are refused");
    s.execute("capture.settings", json!({"width": 320, "height": 180, "fps": 15})).unwrap();
    let applied = s.execute("capture.preset.apply", json!({"id": id})).unwrap();
    assert_eq!(applied["settings"]["width"], json!(1920));
    assert_eq!(s.capture.settings.width, 1920, "apply updates the current capture settings");
    assert_eq!(s.capture.settings.codec, "h264");
    let second = s.execute("capture.preset.save", json!({"name": "Quick"})).unwrap();
    let second_id = second["preset"]["id"].as_u64().unwrap();
    assert_ne!(second_id, id);
    s.execute("capture.preset.remove", json!({"id": second_id})).unwrap();
    assert!(s.execute("capture.preset.apply", json!({"id": second_id})).is_err());
    s.shutdown();
    let mut back = Session::default();
    back.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    let presets = back.execute("capture.presets", json!({})).unwrap();
    let list = presets["presets"].as_array().unwrap();
    assert_eq!(list.len(), 1, "the saved preset survives a restart");
    assert_eq!(list[0]["name"], json!("Tutorial"));
    assert_eq!(list[0]["settings"]["width"], json!(1920));
    back.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn markers_placed_during_a_take_become_sequence_markers() {
    let d = dir("markers");
    let mut s = Session::default();
    assert!(s.execute("capture.marker", json!({})).is_err(), "marker is refused when not recording");
    s.execute("capture.shortcuts", json!({"marker": "Cmd+Shift+M"})).unwrap();
    assert_eq!(s.execute("capture.shortcuts.get", json!({})).unwrap()["shortcuts"]["marker"], json!("Cmd+Shift+M"));
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(260));
    let first = s.execute("capture.marker", json!({"label": "Intro"})).unwrap();
    assert_eq!(first["queued"], json!(true), "{first}");
    std::thread::sleep(Duration::from_millis(360));
    s.execute("capture.marker", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(260));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["markers"].as_u64().unwrap(), 2, "{stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.markers.len(), 2, "the take markers become sequence markers");
    assert_eq!(seq.markers[0].name, "Intro");
    assert_eq!(seq.markers[1].name, "Mark 2");
    assert!(seq.markers[1].start > seq.markers[0].start, "markers keep their order in time");
    assert!(s.execute("capture.marker", json!({})).is_err(), "marker is refused after stop");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(
        s.project.sequence(seq_id).is_none() || s.project.sequence(seq_id).unwrap().markers.iter().all(|m| m.name != "Intro"),
        "undo removes the captured markers with the import"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn annotation_commands_add_edit_and_remove_timed_annotations() {
    let d = dir("annotations");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(800));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let clip = stopped["clip"].as_u64().unwrap();
    assert_eq!(s.execute("capture.annotation.list", json!({"clip": clip})).unwrap()["annotations"].as_array().unwrap().len(), 0);
    let added = s
        .execute("capture.annotation.add", json!({"clip": clip, "kind": "arrow", "start": 0.1, "duration": 0.5, "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.2, "color": [1.0, 0.2, 0.1, 1.0]}))
        .unwrap();
    let id = added["id"].as_u64().unwrap();
    assert_eq!(added["kind"], json!("arrow"), "{added}");
    assert!((added["x"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    let step = s.execute("capture.annotation.add", json!({"clip": clip, "kind": "step", "start": 0.3, "duration": 1.0})).unwrap();
    assert_eq!(step["text"], json!("1"), "steps are numbered automatically");
    assert_eq!(s.execute("capture.annotation.list", json!({"clip": clip})).unwrap()["annotations"].as_array().unwrap().len(), 2);
    let edited = s.execute("capture.annotation.set", json!({"clip": clip, "id": id, "text": "Look", "duration": 0.8, "x": 0.2})).unwrap();
    assert_eq!(edited["text"], json!("Look"));
    assert!((edited["duration"].as_i64().unwrap() as f64 / filmcraft_time::TICKS_PER_SECOND as f64 - 0.8).abs() < 0.01);
    assert!(s.execute("capture.annotation.add", json!({"clip": clip, "kind": "bogus"})).is_err());
    assert!(s.execute("capture.annotation.add", json!({"clip": clip, "kind": "text", "text": "x".repeat(600)})).is_err());
    let removed = s.execute("capture.annotation.remove", json!({"clip": clip, "id": step["id"]})).unwrap();
    assert_eq!(removed["remaining"], json!(1));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(
        s.execute("capture.annotation.list", json!({"clip": clip})).unwrap()["annotations"].as_array().unwrap().len(),
        2,
        "undo restores the removed annotation"
    );
    let preview = crate::capture::preview_take_rgba8(&s, filmcraft_project::ClipId(clip), filmcraft_time::Tick::ZERO, 160, 90).unwrap();
    assert_eq!(preview.2.len(), (preview.0 * preview.1 * 4) as usize);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn pause_detection_removes_static_idle_stretches_and_keeps_the_edges() {
    let mut s = Session::default();
    let created = s.execute("file.newSequence", json!({"name": "Paused", "width": 320, "height": 180, "fps": 24})).unwrap();
    let seq = created["sequence"].as_u64().unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#2020C0", "seconds": 3})).unwrap();
    let item = matte["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    s.execute("capture.settings", json!({"assistCutPauses": true, "assistPauseSeconds": 0.6})).unwrap();
    let detected = s.execute("sequence.detectPauses", json!({"minSeconds": 0.5, "keepSeconds": 0.2, "motionThreshold": 0.02})).unwrap();
    assert!(!detected["ranges"].as_array().unwrap().is_empty(), "a static silent matte has pauses: {detected}");
    assert!(detected["seconds"].as_f64().unwrap() > 1.0, "{detected}");
    let end_of = |s: &Session| {
        let q = s.project.sequence(filmcraft_project::ItemId(seq)).unwrap();
        q.video_tracks.iter().chain(&q.audio_tracks).map(|t| t.end()).max().unwrap_or(filmcraft_time::Tick::ZERO).0
    };
    let before = end_of(&s);
    let removed = s.execute("sequence.removePauses", json!({"minSeconds": 0.5, "keepSeconds": 0.2})).unwrap();
    assert!(removed["removed"].as_u64().unwrap() >= 1, "{removed}");
    assert!(removed["ticks"].as_i64().unwrap() > 0);
    let after = end_of(&s);
    assert!(after < before && after > 0, "the sequence keeps its edges ({before} -> {after})");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(end_of(&s), before, "undo restores the pauses");
    let assisted = s.execute("capture.assist", json!({})).unwrap();
    assert!(assisted["assisted"].get("cutPauses").is_some(), "assist reports the pause step: {assisted}");
    assert!(assisted["assisted"]["cutPauses"]["removed"].as_u64().unwrap() >= 1, "{assisted}");
    s.execute("edit.undo", json!({})).unwrap();
    let _ = matte;
}

#[test]
fn capture_appends_to_the_chosen_track_of_an_existing_timeline() {
    let d = dir("existing-target");
    let mut s = Session::default();
    let rate = filmcraft_time::FrameRate::new(15, 1);
    let seq_settings = filmcraft_project::SequenceSettings { width: 640, height: 360, frame_rate: rate, ..Default::default() };
    let (seq, existing_end) = s
        .edit("Set Up Existing Timeline", |pr, _| -> crate::Result<_> {
            let seq = pr.new_sequence("Existing Timeline", seq_settings, 2, 1, None);
            let graphic =
                pr.add_item("Existing picture", filmcraft_project::Label::Blue, filmcraft_project::ItemKind::Graphic { width: 640, height: 360, rate }, None);
            let existing = pr
                .make_track_item(
                    graphic,
                    filmcraft_project::TrackKind::Video,
                    filmcraft_time::Tick::ZERO,
                    filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, rate.tick_of(10)),
                    rate,
                )
                .unwrap();
            let existing_end = existing.end();
            pr.sequence_mut(seq).unwrap().video_tracks[0].items.push(existing);
            Ok((seq, existing_end))
        })
        .unwrap();
    let seq_now = s.project.sequence(seq).unwrap();
    let target_track = seq_now.video_tracks[1].id.0;
    let audio_track_id = seq_now.audio_tracks[0].id.0;

    // A missing target timeline is refused before the capture starts.
    let bad = s.execute("capture.start", json!({"source": "synthetic", "dir": d.to_string_lossy(), "targetSequence": 999_999u64})).unwrap_err();
    assert!(bad.to_string().contains("target timeline"), "{bad}");
    // A video track of another kind of id is refused too.
    let bad_track = s
        .execute("capture.start", json!({"source": "synthetic", "dir": d.to_string_lossy(), "targetSequence": seq.0, "targetTrack": audio_track_id}))
        .unwrap_err();
    assert!(bad_track.to_string().contains("not a video track"), "{bad_track}");

    start(
        &mut s,
        &d,
        json!({
            "width": 640, "height": 360, "fps": 15, "quality": 60,
            "targetSequence": seq.0, "targetTrack": target_track,
            "microphone": "synthetic", "camera": true, "cameraDevice": "synthetic"
        }),
    );
    std::thread::sleep(Duration::from_millis(360));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["appended"], json!(true), "{stopped}");
    assert_eq!(stopped["sequence"], json!(seq.0), "the recording goes into the existing timeline");
    assert_eq!(stopped["assisted"], Value::Null, "assisted edits never rewrite an existing timeline");
    assert_eq!(s.project.sequences().count(), 1, "no new timeline was created");
    let q = s.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks.len(), 3, "the camera gets a new track above V2");
    assert_eq!(q.video_tracks[0].items.len(), 1, "V1 is untouched");
    let screen_clip = &q.video_tracks[1].items[0];
    assert_eq!(screen_clip.start, existing_end, "the recording is appended at the end of the timeline");
    assert!(screen_clip.effect("cursor_effects").is_some(), "cursor effects stay editable on the appended clip");
    assert_eq!(q.video_tracks[2].items.len(), 1, "the synthetic camera goes on V3");
    assert_eq!(q.video_tracks[2].items[0].start, screen_clip.start);
    assert_eq!(q.audio_tracks.len(), 1, "the existing Audio 1 is reused");
    assert_eq!(q.audio_tracks[0].id.0, audio_track_id);
    assert_eq!(q.audio_tracks[0].items.len(), 1, "microphone audio appended");
    assert_eq!(q.audio_tracks[0].items[0].start, screen_clip.start);
    assert_eq!(s.state.active_sequence, Some(seq), "the target timeline opens");
    assert_eq!(s.playhead(), screen_clip.start, "the playhead moves to the new clip");
    // Undo removes the appended clips and the added camera track in one step.
    s.execute("edit.undo", json!({})).unwrap();
    let q = s.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks.len(), 2, "the added camera track is undone too");
    assert_eq!(q.video_tracks[0].items.len(), 1);
    assert!(q.video_tracks[1].items.is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_scenes_are_validated_persisted_and_expose_the_default_scene() {
    let d = dir("scene-prefs");
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    s.execute("capture.settings", json!({"region": {"x": 0.1, "y": 0.2, "width": 0.5, "height": 0.6}})).unwrap();
    let default = s.execute("capture.scenes", json!({})).unwrap();
    assert_eq!(default["usingDefaultScene"], json!(true));
    assert_eq!(default["activeScene"], json!(1));
    let scenes = default["scenes"].as_array().unwrap();
    assert_eq!(scenes.len(), 1);
    assert_eq!(scenes[0]["id"], json!(1));
    assert_eq!(scenes[0]["layers"][0]["source"]["type"], json!("capture"));
    assert_eq!(scenes[0]["layers"][0]["source"]["source"], json!("synthetic"));
    assert_eq!(scenes[0]["layers"][0]["crop"]["width"], json!(0.5));

    let scene = json!({
        "id": 7, "name": "Tutorial", "background": [0, 0, 0, 255],
        "layers": [
            {"id": 1, "name": "Screen", "source": {"type": "capture", "source": "synthetic"}, "opacity": 1.0},
            {"id": 2, "name": "Logo", "source": {"type": "color", "rgba": [255, 0, 0, 255]},
             "transform": {"x": 0.8, "y": 0.8, "width": 0.25, "height": 0.25, "rotation": 15.0}, "opacity": 0.5}
        ]
    });
    let set = s.execute("capture.scenes", json!({"scenes": [scene], "activeScene": 7})).unwrap();
    assert_eq!(set["activeScene"], json!(7));
    assert_eq!(set["usingDefaultScene"], json!(false));
    assert_eq!(set["scenes"][0]["name"], json!("Tutorial"));
    assert_eq!(s.prefs.capture.scenes.len(), 1);
    assert_eq!(s.prefs.capture.active_scene, Some(7));
    // Duplicate scene ids, duplicate layer ids and an unknown active scene are refused.
    assert!(s.execute("capture.scenes", json!({"scenes": [scene, scene]})).is_err());
    let mut bad_layers = scene.clone();
    bad_layers["layers"][1]["id"] = json!(1);
    assert!(s.execute("capture.scenes", json!({"scenes": [bad_layers]})).is_err());
    assert!(s.execute("capture.scenes", json!({"activeScene": 99})).is_err());
    assert_eq!(s.prefs.capture.scenes.len(), 1, "a refused change leaves the saved scenes alone");
    // An empty list returns to the implicit default scene.
    let cleared = s.execute("capture.scenes", json!({"scenes": [], "activeScene": null})).unwrap();
    assert_eq!(cleared["usingDefaultScene"], json!(true));
    assert_eq!(cleared["activeScene"], json!(1));
    // Persist a custom scene across a restart.
    s.execute("capture.scenes", json!({"scenes": [scene], "activeScene": 7})).unwrap();
    s.shutdown();
    let mut back = Session::default();
    back.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    assert_eq!(back.capture.scenes.len(), 1);
    assert_eq!(back.capture.active_scene, Some(7));
    assert_eq!(back.capture.active_scene().name, "Tutorial");
    back.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_scene_composes_screen_colour_and_camera_layers_into_the_recorded_picture() {
    let d = dir("scene-record");
    let mut s = Session::default();
    let scene = json!({
        "id": 7, "name": "Tutorial", "background": [0, 0, 0, 255],
        "layers": [
            {"id": 1, "name": "Screen", "source": {"type": "capture", "source": "synthetic"},
             "transform": {"x": 0.5, "y": 0.5, "width": 1.0, "height": 1.0, "rotation": 0.0}, "opacity": 1.0},
            {"id": 2, "name": "Band", "source": {"type": "color", "rgba": [255, 0, 0, 255]},
             "transform": {"x": 0.25, "y": 0.5, "width": 0.5, "height": 1.0, "rotation": 0.0}, "opacity": 1.0},
            {"id": 3, "name": "Camera", "source": {"type": "camera", "device": "synthetic"},
             "transform": {"x": 0.82, "y": 0.24, "width": 0.25, "height": 0.30, "rotation": 0.0}, "opacity": 1.0}
        ]
    });
    s.execute("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60})).unwrap();
    s.execute("capture.scenes", json!({"scenes": [scene], "activeScene": 7})).unwrap();
    let pixel = |f: &crate::capture::Frame, x: u32, y: u32| -> [u8; 4] {
        let i = ((y as usize) * f.width as usize + x as usize) * 4;
        [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
    };
    // The idle preview is composed too: red band on the left half, synthetic screen elsewhere,
    // and the synthetic camera picture in its rectangle near the top right.
    let preview = s.capture.preview(160, 90).unwrap();
    assert_eq!((preview.width, preview.height), (160, 90));
    assert_eq!(pixel(&preview, 20, 45), [255, 0, 0, 255], "left half is the red colour layer");
    assert_ne!(pixel(&preview, 100, 70), [255, 0, 0, 255], "right side shows the screen layer");
    let cam = pixel(&preview, 131, 19);
    assert!(cam[0] > 150 && cam[1] > 100 && cam[2] < 190, "camera layer is visible where it was placed: {cam:?}");

    // Recording uses the same composed picture; its live preview frame shows the composition.
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(360));
    let live = s.capture.preview(160, 90).unwrap();
    assert_eq!(pixel(&live, 20, 45), [255, 0, 0, 255], "the recorded frames contain the composed colour layer");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!((stopped["width"].as_u64(), stopped["height"].as_u64()), (Some(160), Some(90)));
    assert_eq!(stopped["placed"], json!(true), "{stopped}");
    // The camera layer was composited into the movie, so no separate camera movie/track is made.
    assert_eq!(stopped["camera"], json!(false), "{stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks.len(), 1, "only the screen track: the camera is part of the picture");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_text_layer_is_rendered_into_the_scene_preview() {
    let mut s = Session::default();
    s.execute("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60})).unwrap();
    let scene = json!({
        "id": 9, "name": "Title", "background": [0, 0, 0, 255],
        "layers": [
            {"id": 1, "name": "Title", "source": {"type": "text", "text": "HELLO", "align": 1},
             "transform": {"x": 0.5, "y": 0.5, "width": 0.8, "height": 0.35, "rotation": 0.0}, "opacity": 1.0}
        ]
    });
    s.execute("capture.scenes", json!({"scenes": [scene], "activeScene": 9})).unwrap();
    let frame = s.capture.preview(160, 90).unwrap();
    assert_eq!((frame.width, frame.height), (160, 90));
    let bright = frame.rgba.as_chunks::<4>().0.iter().filter(|p| p[0] > 180 && p[1] > 180 && p[2] > 180).count();
    assert!(bright > 20, "white default text pixels are drawn on the black background: {bright}");
    let dark = frame.rgba.as_chunks::<4>().0.iter().filter(|p| p[0] < 30 && p[1] < 30 && p[2] < 30).count();
    assert!(dark > 100, "the rest of the box stays background: {dark}");
}

#[test]
fn scenes_switch_live_during_recording_and_refuse_edits() {
    let d = dir("scene-live");
    let mut s = Session::default();
    let red = json!({
        "id": 7, "name": "Red", "background": [0, 0, 0, 255],
        "layers": [{"id": 1, "name": "Red", "source": {"type": "color", "rgba": [255, 0, 0, 255]}, "opacity": 1.0}]
    });
    let blue = json!({
        "id": 8, "name": "Blue", "background": [0, 0, 0, 255],
        "layers": [{"id": 1, "name": "Blue", "source": {"type": "color", "rgba": [0, 0, 255, 255]}, "opacity": 1.0}]
    });
    s.execute("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60})).unwrap();
    s.execute("capture.scenes", json!({"scenes": [red, blue], "activeScene": 7})).unwrap();
    let centre = |f: &crate::capture::Frame| {
        let i = (45 * 160 + 80) * 4;
        [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
    };
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(300));
    let first = s.capture.preview(160, 90).unwrap();
    assert_eq!(centre(&first), [255, 0, 0, 255], "recording starts on the red scene");
    let edit = s.execute("capture.scenes", json!({"scenes": []}));
    assert!(edit.is_err());
    let switched = s.execute("capture.scene.activate", json!({"scene": 8})).unwrap();
    assert_eq!(switched["activeScene"], json!(8));
    std::thread::sleep(Duration::from_millis(300));
    let second = s.capture.preview(160, 90).unwrap();
    assert_eq!(centre(&second), [0, 0, 255, 255], "the live picture follows the new active scene");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["placed"], json!(true));
    let next = s.execute("capture.scene.activate", json!({"delta": 1})).unwrap();
    assert_eq!(next["activeScene"], json!(7));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn segment_rotation_keeps_complete_files_and_places_every_segment_in_order() {
    let d = dir("segments");
    let mut s = Session::default();
    start(&mut s, &d, json!({"segmentSeconds": 0.3, "microphone": "synthetic"}));
    std::thread::sleep(Duration::from_millis(900));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let count = stopped["segments"].as_u64().unwrap();
    assert!(count >= 2, "the take rotated into several segments: {stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    for clip in &s.project.sequence(seq_id).unwrap().video_tracks[0].items {
        let fx = clip.effect("cursor_effects").expect("each segment's clip carries its own editable cursor events");
        let events = fx.cursor.as_deref().expect("cursor track").events().expect("packed events decode");
        assert!(!events.is_empty(), "segment events are not empty");
        let first = events.iter().map(|e| e.time).min().unwrap();
        assert!(first < filmcraft_time::Tick::from_seconds_f64(0.2).0, "segment events are rebased to the start of their movie: {first}");
    }
    let path = stopped["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).exists(), "first segment exists");
    assert!(!std::path::Path::new(&format!("{path}.take.json")).exists(), "a finished take removes its recovery manifest");
    let seq = s.project.sequence(seq_id).unwrap();
    let clips = &seq.video_tracks[0].items;
    assert_eq!(clips.len() as u64, count, "one screen clip per segment");
    for pair in clips.windows(2) {
        assert_eq!(pair[1].start, pair[0].end(), "segments meet end to end with no gap");
    }
    assert_eq!(seq.audio_tracks.len(), 1);
    assert_eq!(seq.audio_tracks[0].items.len() as u64, count, "one audio clip per segment");
    for (i, _clip) in clips.iter().enumerate() {
        if i > 0 {
            assert!(std::path::Path::new(&format!("{}-{}.mov", path.trim_end_matches(".mov"), i + 1)).exists(), "segment {} exists", i + 1);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_interrupted_take_is_listed_and_recovered_from_its_manifest() {
    let d = dir("crash-src");
    let rec = dir("crash-recover");
    let mut s = Session::default();
    start(&mut s, &d, json!({"segmentSeconds": 0.25, "microphone": "synthetic"}));
    std::thread::sleep(Duration::from_millis(850));
    let status = s.execute("capture.status", json!({})).unwrap();
    let base = status["path"].as_str().unwrap().to_string();
    let manifest_path = format!("{base}.take.json");
    let manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest written while recording")).unwrap();
    let segments = manifest["segments"].as_array().cloned().unwrap_or_default();
    assert!(!segments.is_empty(), "at least one segment completed before the crash: {manifest}");
    // Copy the completed segments and write a manifest in another folder, then discard the live take.
    let mut copied = Vec::new();
    for (i, seg) in segments.iter().enumerate() {
        let src = seg["path"].as_str().unwrap();
        let dst = rec.join(format!("Recovered {}.mov", i + 1));
        std::fs::copy(src, &dst).unwrap();
        let mut seg2 = seg.clone();
        seg2["path"] = json!(dst.to_string_lossy());
        if let Some(cam) = seg["cameraPath"].as_str() {
            let cam_dst = rec.join(format!("Recovered camera {}.mov", i + 1));
            std::fs::copy(cam, &cam_dst).unwrap();
            seg2["cameraPath"] = json!(cam_dst.to_string_lossy());
        }
        copied.push(seg2);
    }
    // A truncated trailing segment is listed but unreadable: recovery skips it.
    let truncated = rec.join("Truncated.mov");
    std::fs::write(&truncated, b"not a movie").unwrap();
    copied.push(json!({"path": truncated.to_string_lossy(), "frames": 5, "width": 320, "height": 180, "duration": 1, "audio": false, "camera": false}));
    let mut doc = manifest.clone();
    doc["segments"] = json!(copied);
    let crashed_manifest = rec.join("Recovered.mov.take.json");
    std::fs::write(&crashed_manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
    s.execute("capture.stop", json!({"discard": true})).unwrap();

    let listed = s.execute("capture.recoveries", json!({"dir": rec.to_string_lossy()})).unwrap();
    let recs = listed["recoveries"].as_array().unwrap();
    assert_eq!(recs.len(), 1, "one interrupted take is found: {listed}");
    assert_eq!(recs[0]["segments"], json!(segments.len() + 1), "the truncated trailing segment is listed but skipped on recover");
    assert_eq!(recs[0]["audio"], json!(true));
    let recovered = s.execute("capture.recover", json!({"manifest": crashed_manifest.to_string_lossy()})).unwrap();
    assert_eq!(recovered["recovered"], json!(true), "{recovered}");
    let seq_id = filmcraft_project::ItemId(recovered["sequence"].as_u64().unwrap());
    assert_eq!(s.state.active_sequence, Some(seq_id), "the recovered sequence opens");
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks[0].items.len(), segments.len(), "valid segments are placed and the truncated one is skipped");
    assert_eq!(seq.audio_tracks.len(), 1);
    assert!(!crashed_manifest.exists(), "the recovered manifest is cleared");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&rec);
}

#[test]
fn an_unfinished_trailing_segment_is_rebuilt_from_its_recovery_log() {
    for (name, extra) in [("mjpeg", json!({})), ("h264", json!({"codec": "h264", "hardwareEncoding": false}))] {
        let d = dir(&format!("partial-src-{name}"));
        let rec = dir(&format!("partial-recover-{name}"));
        let mut s = Session::default();
        let mut settings = json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "segmentSeconds": 0, "microphone": "synthetic"});
        if let (Some(a), Some(b)) = (settings.as_object_mut(), extra.as_object()) {
            for (k, v) in b {
                a.insert(k.clone(), v.clone());
            }
        }
        start(&mut s, &d, settings);
        std::thread::sleep(Duration::from_millis(900));
        let status = s.execute("capture.status", json!({})).unwrap();
        let base = status["path"].as_str().unwrap().to_string();
        let manifest_path = format!("{base}.take.json");
        let manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest with the active partial segment")).unwrap();
        let partial = manifest["partial"].clone();
        assert!(!partial.is_null(), "{name}: the open segment is listed in the manifest: {manifest}");
        let src_movie = partial["path"].as_str().unwrap().to_string();
        let src_log = partial["log"].as_str().unwrap().to_string();
        let bytes = std::fs::read(&src_movie).expect("movie bytes flushed while recording");
        // Keep most of the movie, cutting the tail mid-sample like a crash during a write.
        let keep = bytes.len() * 5 / 6;
        assert!(keep > 16, "{name}: enough movie bytes were written");
        let dst_movie = rec.join(format!("Interrupted {name}.mov"));
        std::fs::write(&dst_movie, &bytes[..keep]).unwrap();
        let dst_log = rec.join(format!("Interrupted {name}.mov.partial"));
        std::fs::copy(&src_log, &dst_log).unwrap();
        let mut doc = manifest.clone();
        doc["segments"] = json!([]);
        doc["partial"]["path"] = json!(dst_movie.to_string_lossy());
        doc["partial"]["log"] = json!(dst_log.to_string_lossy());
        if let Some(cam_log) = partial["cameraLog"].as_str() {
            let dst = rec.join(format!("Interrupted {name} camera.partial"));
            std::fs::copy(cam_log, &dst).unwrap();
            doc["partial"]["cameraLog"] = json!(dst.to_string_lossy());
        }
        let crashed_manifest = rec.join(format!("Interrupted {name}.mov.take.json"));
        std::fs::write(&crashed_manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
        s.execute("capture.stop", json!({"discard": true})).unwrap();
        assert!(
            std::fs::read_dir(&d).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".partial")),
            "{name}: a normal close removes the recovery journal"
        );

        let listed = s.execute("capture.recoveries", json!({"dir": rec.to_string_lossy()})).unwrap();
        let recs = listed["recoveries"].as_array().unwrap();
        assert_eq!(recs.len(), 1, "{name}: one interrupted take is found: {listed}");
        assert_eq!(recs[0]["segments"], json!(0), "{name}: no segment had closed yet");
        assert_eq!(recs[0]["partial"], json!(true), "{name}: the open segment is recoverable: {listed}");
        assert!(recs[0]["partialFrames"].as_u64().unwrap() >= 1, "{name}: {listed}");
        let recovered = s.execute("capture.recover", json!({"manifest": crashed_manifest.to_string_lossy()})).unwrap();
        assert_eq!(recovered["recovered"], json!(true), "{name}: {recovered}");
        assert_eq!(recovered["partial"], json!(true), "{name}: the salvaged segment is reported: {recovered}");
        let seq_id = filmcraft_project::ItemId(recovered["sequence"].as_u64().unwrap());
        let seq = s.project.sequence(seq_id).unwrap();
        assert_eq!(seq.video_tracks[0].items.len(), 1, "{name}: the rebuilt segment is on the Screen track");
        let clip = &seq.video_tracks[0].items[0];
        assert!(clip.duration > filmcraft_time::Tick::ZERO, "{name}: the rebuilt clip has a duration");
        assert!(!crashed_manifest.exists(), "{name}: the recovered manifest is cleared");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&rec);
    }
}

#[test]
fn explicit_software_h264_records_and_reports_its_encoder() {
    let d = dir("h264");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "codec": "h264", "hardwareEncoding": false, "microphone": "synthetic"}));
    std::thread::sleep(Duration::from_millis(420));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["codec"], json!("h264"), "{status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["codec"], json!("h264"), "{stopped}");
    assert_eq!(stopped["hardware"], json!(false), "{stopped}");
    let item = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    let media = s.project.item(item).unwrap().as_media().unwrap();
    assert!(!media.offline, "the H.264 movie imports");
    assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((160, 90)));
    let secs = media.info.duration.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    assert!((0.3..1.5).contains(&secs), "the encoded movie follows the wall clock with its microphone track, not frames/fps: {secs:.3}s");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn auto_codec_falls_back_to_mjpeg_with_a_reason_when_no_hardware_is_registered() {
    let d = dir("auto-fallback");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(250));
    let status = s.execute("capture.status", json!({})).unwrap();
    // in the engine test process no hardware encoder factory is registered by the desktop host
    assert_eq!(status["codec"], json!("mjpeg"), "{status}");
    assert!(status["fallbackReason"].as_str().is_some_and(|r| r.contains("Motion JPEG")), "{status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(stopped["codec"], json!("mjpeg"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn silence_detection_finds_gaps_and_removes_them() {
    let rate = 48_000u32;
    let mut samples = Vec::new();
    let tone = |samples: &mut Vec<f32>, secs: f64| {
        for i in 0..(secs * f64::from(rate)) as usize {
            samples.push(0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(rate)).sin() as f32);
        }
    };
    tone(&mut samples, 0.6);
    samples.extend(std::iter::repeat_n(0.0f32, (0.8 * f64::from(rate)) as usize));
    tone(&mut samples, 0.6);
    let wav = filmcraft_export::write_wav(&samples, 1, rate, filmcraft_export::SampleFormat::Float32).unwrap();
    let mut s = Session::default();
    let item = crate::commands::import_bytes(&mut s, "/gap.wav", wav.into(), None).unwrap();
    s.execute("file.newSequence", json!({"name": "Silence", "fromItem": item.0})).unwrap();
    let detected = s.execute("sequence.detectSilence", json!({"minSeconds": 0.4, "thresholdDb": -40.0, "keepSeconds": 0.0})).unwrap();
    assert_eq!(detected["ranges"].as_array().map(Vec::len), Some(1), "{detected}");
    let secs = detected["seconds"].as_f64().unwrap();
    assert!((0.6..=0.85).contains(&secs), "about 0.8 s of silence found: {detected}");
    let seq_id = s.state.active_sequence.unwrap();
    let before_len: i64 = s.project.sequence(seq_id).unwrap().audio_tracks[0].items.iter().map(|i| i.duration.0).sum();
    let removed = s.execute("sequence.removeSilence", json!({"minSeconds": 0.4, "thresholdDb": -40.0, "keepSeconds": 0.0})).unwrap();
    assert_eq!(removed["removed"], json!(1), "{removed}");
    let after = &s.project.sequence(seq_id).unwrap().audio_tracks[0].items;
    let after_len: i64 = after.iter().map(|i| i.duration.0).sum();
    assert!(after_len < before_len, "the silence was cut: {before_len} -> {after_len}");
}

#[test]
fn assisted_edit_creates_captions_vertical_sequence_and_chapters() {
    use craft_asr::transcribe::FixedTranscriber;
    use filmcraft_project::{Transcript, Word};
    let d = dir("assist");
    let mut s = Session::default();
    let t = Transcript {
        language: "en".into(),
        source: "fixed".into(),
        speakers: vec![],
        words: vec![Word {
            text: "Hello".into(),
            start: filmcraft_time::Tick::ZERO,
            end: filmcraft_time::Tick::from_seconds_f64(0.4),
            speaker: None,
            confidence: 1.0,
        }],
    };
    s.transcriber = Some(std::sync::Arc::new(FixedTranscriber { transcript: crate::transcript::to_asr(t), id: "fixed".into() }));
    start(
        &mut s,
        &d,
        json!({
            "width": 160, "height": 90, "fps": 15, "quality": 60,
            "microphone": "synthetic",
            "assistCaptions": true, "assistCaptionStyle": "pop", "assistHighlightColor": "#ffcc00",
            "assistVertical": true, "assistVerticalWidth": 360, "assistVerticalHeight": 640,
            "assistChapters": true
        }),
    );
    std::thread::sleep(Duration::from_millis(650));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let assisted = &stopped["assisted"];
    assert_eq!(assisted["captions"]["done"], json!(true), "{assisted}");
    assert_eq!(assisted["vertical"]["done"], json!(true), "{assisted}");
    assert_eq!(assisted["chapters"]["done"], json!(true), "{assisted}");
    let original = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let orig = s.project.sequence(original).unwrap();
    assert!(!orig.caption_tracks.is_empty(), "a caption track was created");
    let style = &orig.caption_tracks[0].style;
    assert_eq!(style.animation, filmcraft_project::CaptionAnimation::Pop);
    assert!(style.highlight.is_some(), "the highlight colour was applied");
    assert!(!orig.markers.is_empty(), "chapter markers were added");
    let vertical_id = filmcraft_project::ItemId(assisted["vertical"]["sequence"].as_u64().unwrap());
    let vertical = s.project.sequence(vertical_id).unwrap();
    assert_eq!((vertical.settings.width, vertical.settings.height), (360, 640));
    assert_eq!(s.state.active_sequence, Some(vertical_id), "the vertical sequence opens");
    let motion = vertical.video_tracks[0].items[0].effects.iter().find(|e| e.effect == "motion").unwrap();
    assert!(motion.param("scale").is_some_and(|p| matches!(p.value, filmcraft_project::ParamValue::Float(v) if v > 150.0)));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn camera_bubble_uses_the_chosen_size_and_corner() {
    let d = dir("camera-bubble");
    let mut s = Session::default();
    start(
        &mut s,
        &d,
        json!({
            "width": 640, "height": 360, "fps": 15, "quality": 60, "camera": true, "cameraDevice": "synthetic",
            "cameraWidth": 320, "cameraHeight": 180, "cameraQuality": 60,
            "cameraSize": 33, "cameraCorner": "bottomLeft"
        }),
    );
    std::thread::sleep(Duration::from_millis(280));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    let cam = &seq.video_tracks[1].items[0];
    let motion = cam.effects.iter().find(|e| e.effect == "motion").expect("camera has its Motion effect");
    let scale = motion
        .param("scale")
        .and_then(|p| match p.value {
            filmcraft_project::ParamValue::Float(v) => Some(v),
            _ => None,
        })
        .expect("Motion scale");
    let expected_scale = f64::from(640u32) * 0.33 / 320.0 * 100.0;
    assert!((scale - expected_scale).abs() < 0.2, "camera bubble 33% of 640 px wide from a 320 px camera: scale {scale}, expected {expected_scale}");
    let pos = motion
        .param("position")
        .and_then(|p| match p.value {
            filmcraft_project::ParamValue::Vec2(v) => Some((v.x, v.y)),
            _ => None,
        })
        .expect("Motion position");
    assert!(pos.0 < 640.0 * 0.35 && pos.1 > 360.0 * 0.65, "the bubble sits in the bottom-left corner: {pos:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn recent_takes_keep_their_settings_for_reuse() {
    let d = dir("recent-takes");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 55}));
    std::thread::sleep(Duration::from_millis(240));
    let first = s.execute("capture.stop", json!({})).unwrap();
    start(&mut s, &d, json!({"width": 320, "height": 180, "fps": 30, "quality": 70}));
    std::thread::sleep(Duration::from_millis(240));
    let second = s.execute("capture.stop", json!({})).unwrap();
    let status = s.execute("capture.status", json!({})).unwrap();
    let recent = status["recent"].as_array().expect("recent takes are listed");
    assert_eq!(recent.len(), 2, "both takes are remembered: {status}");
    assert_eq!(recent[0]["path"], second["path"], "newest take first");
    assert_eq!(recent[1]["path"], first["path"]);
    assert_eq!(recent[0]["settings"]["width"], json!(320));
    assert_eq!(recent[0]["settings"]["fps"], json!(30));
    assert_eq!(status["last"]["settings"]["quality"], json!(70), "the last take carries its settings too");
    assert_eq!(recent[0]["sequence"], second["sequence"], "recent takes name the sequence they opened");

    // Reusing an older take's settings restores what that take was recorded with.
    let reused = recent[1]["settings"].clone();
    s.execute("capture.settings", reused).unwrap();
    let settings = s.execute("capture.status", json!({})).unwrap()["settings"].clone();
    assert_eq!((settings["width"].as_u64(), settings["height"].as_u64()), (Some(160), Some(90)));
    assert_eq!((settings["fps"].as_u64(), settings["quality"].as_u64()), (Some(15), Some(55)));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_settings_and_shortcuts_survive_a_restart() {
    let d = dir("prefs-restart");
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    s.execute(
        "capture.settings",
        json!({
            "width": 1920, "height": 1080, "fps": 60, "quality": 70, "codec": "hevc", "hardwareEncoding": false,
            "bitrateKbps": 25000, "camera": true, "cameraDevice": "synthetic", "cameraCorner": "bottomLeft", "cameraSize": 33,
            "cameraWidth": 640, "cameraHeight": 360, "cameraQuality": 60,
            "countdownSeconds": 3, "micGain": 1.5, "systemAudio": true, "systemGain": 0.5,
            "cursorScale": 2.0, "zoomMode": "follow", "zoomFactor": 2.5, "zoomActionKeys": true,
            "cursorSmoothing": 0.3, "cursorIdleHide": 1.2, "keystrokeCallouts": true,
            "targetSequence": 42, "targetTrack": 7,
            "region": {"x": 0.1, "y": 0.2, "width": 0.5, "height": 0.5},
            "assistCaptions": true, "assistCutSilences": true, "assistSilenceSeconds": 0.8, "segmentSeconds": 12
        }),
    )
    .unwrap();
    // Saving shortcuts must keep the settings saved in the same preferences section.
    s.execute("capture.shortcuts", json!({"start": "Cmd+Shift+9"})).unwrap();
    assert_eq!(s.prefs.capture.settings.width, 1920);
    s.shutdown();

    let mut back = Session::default();
    back.start_autosave(crate::autosave::AutosaveConfig::new(d.clone())).unwrap();
    let r = &back.capture.settings;
    assert_eq!((r.width, r.height, r.fps, r.quality), (1920, 1080, 60, 70), "resolution, cadence and quality come back");
    assert_eq!((r.codec.as_str(), r.hardware_encoding, r.bitrate_kbps), ("hevc", false, 25000));
    assert_eq!((r.camera, r.camera_device.as_str(), r.camera_corner.as_str(), r.camera_size), (true, "synthetic", "bottomLeft", 33.0));
    assert_eq!((r.camera_width, r.camera_height, r.camera_quality), (640, 360, 60));
    assert_eq!((r.countdown_seconds, r.mic_gain, r.system_audio, r.system_gain), (3, 1.5, true, 0.5));
    assert_eq!((r.cursor_scale, r.zoom_mode.as_str(), r.zoom_factor), (2.0, "follow", 2.5));
    assert!(r.keystroke_callouts, "the keystroke callout setting survives a restart");
    assert!(r.zoom_action_keys && (r.cursor_smoothing - 0.3).abs() < 1e-6 && (r.cursor_idle_hide - 1.2).abs() < 1e-6);
    assert_eq!((r.target_sequence, r.target_track), (Some(42), Some(7)), "the target timeline and track come back");
    let region = r.region.expect("region remembered");
    assert!((region.x - 0.1).abs() < 0.001 && (region.width - 0.5).abs() < 0.001);
    assert!(r.assist_captions && r.assist_cut_silences && (r.assist_silence_seconds - 0.8).abs() < 0.001);
    assert_eq!(r.segment_seconds, 12.0);
    assert_eq!(back.prefs.capture.shortcuts.start, "Cmd+Shift+9", "the shortcuts survive too");
    back.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn audio_cleanup_adds_denoise_and_normalizes_in_one_undo_step() {
    let d = dir("audio-cleanup");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "microphone": "synthetic"}));
    std::thread::sleep(Duration::from_millis(650));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let clip = stopped["clip"].as_u64().unwrap();
    let seq_id = s.state.active_sequence.unwrap();
    let audio_before: Vec<(u64, f64)> =
        s.project.sequence(seq_id).unwrap().audio_tracks.iter().flat_map(|t| t.items.iter().map(|i| (i.id.0, i.gain_db))).collect();
    assert!(!audio_before.is_empty(), "the synthetic microphone produced an audio clip");
    let cleaned = s.execute("capture.audio.cleanup", json!({"clip": clip, "denoise": 55, "normalize": true, "target": -18.0})).unwrap();
    assert!(cleaned["changed"].as_u64().unwrap() >= 1, "{cleaned}");
    let seq = s.project.sequence(seq_id).unwrap();
    let audio_clip = seq.audio_tracks.iter().flat_map(|t| &t.items).next().expect("audio clip");
    let denoise = audio_clip.effect("denoise").expect("DeNoise effect added to the capture audio");
    assert_eq!(denoise.f64_at("amount", filmcraft_time::Tick::ZERO), 55.0);
    assert_ne!(audio_clip.gain_db, audio_before[0].1, "normalize changed the clip gain");
    s.execute("edit.undo", json!({})).unwrap();
    let seq = s.project.sequence(seq_id).unwrap();
    let audio_clip = seq.audio_tracks.iter().flat_map(|t| &t.items).next().unwrap();
    assert!(audio_clip.effect("denoise").is_none(), "undo removes the cleanup effects");
    assert_eq!(audio_clip.gain_db, audio_before[0].1, "undo restores the gain");

    s.execute("capture.settings", json!({"assistDenoise": true, "assistDenoiseAmount": 30, "assistNormalize": true})).unwrap();
    let assisted = s.execute("capture.assist", json!({})).unwrap();
    assert_eq!(assisted["assisted"]["cleanup"]["done"], json!(true), "{assisted}");
    let seq = s.project.sequence(seq_id).unwrap();
    let audio_clip = seq.audio_tracks.iter().flat_map(|t| &t.items).next().unwrap();
    assert_eq!(audio_clip.effect("denoise").unwrap().f64_at("amount", filmcraft_time::Tick::ZERO), 30.0);
    assert!(s.execute("capture.audio.duckMusic", json!({"clip": clip})).is_err(), "no music clip exists to duck");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn layouts_apply_resize_place_and_undo_a_capture_sequence() {
    let d = dir("layouts");
    let mut s = Session::default();
    start(
        &mut s,
        &d,
        json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "camera": true, "cameraDevice": "synthetic", "cameraWidth": 64, "cameraHeight": 48}),
    );
    std::thread::sleep(Duration::from_millis(600));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let listed = s.execute("capture.layouts", json!({})).unwrap();
    let ids: Vec<String> = listed["layouts"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str().map(str::to_string)).collect();
    for id in ["screen-camera-corner", "side-by-side", "vertical-camera", "clean-full-screen"] {
        assert!(ids.iter().any(|x| x == id), "built-in layout {id} is listed: {listed}");
    }
    let applied = s.execute("capture.layout.apply", json!({"layout": "side-by-side"})).unwrap();
    assert_eq!((applied["width"].as_u64(), applied["height"].as_u64()), (Some(1920), Some(1080)), "{applied}");
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!((seq.settings.width, seq.settings.height), (1920, 1080));
    let screen = &seq.video_tracks[0].items[0];
    let motion = screen.effect("motion").expect("screen Motion placed by the layout");
    assert!(motion.f64_at("scale", filmcraft_time::Tick::ZERO) < 80.0, "the screen is not full-frame in side-by-side");
    assert!(screen.effect("capture_frame").is_some(), "rounded corners add Capture Frame");
    let camera = seq.video_tracks.iter().find(|t| t.name == "Camera").and_then(|t| t.items.first()).expect("camera clip");
    assert!(camera.enabled && camera.effect("capture_frame").is_some());
    s.execute("capture.layout.apply", json!({"layout": "clean-full-screen"})).unwrap();
    let seq = s.project.sequence(seq_id).unwrap();
    assert!(!seq.video_tracks.iter().find(|t| t.name == "Camera").unwrap().items[0].enabled, "clean full screen hides the camera");
    s.execute("edit.undo", json!({})).unwrap();
    let seq = s.project.sequence(seq_id).unwrap();
    assert!(seq.video_tracks.iter().find(|t| t.name == "Camera").unwrap().items[0].enabled, "undo restores the side-by-side layout");
    let saved = s.execute("capture.layout.save", json!({"name": "My Review Layout"})).unwrap();
    let saved_id = saved["layout"]["id"].as_str().unwrap().to_string();
    assert!(saved_id.starts_with("user:"), "{saved}");
    assert_eq!(s.execute("capture.layouts", json!({})).unwrap()["layouts"].as_array().unwrap().len(), 5);
    s.execute("capture.layout.remove", json!({"id": saved_id})).unwrap();
    assert_eq!(s.execute("capture.layouts", json!({})).unwrap()["layouts"].as_array().unwrap().len(), 4);
    assert!(s.execute("capture.layout.remove", json!({"id": "side-by-side"})).is_err(), "built-in layouts cannot be removed");
    assert!(s.execute("capture.layout.apply", json!({"layout": "missing"})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_gif_export_and_thumbnail_write_files_and_validate_bounds() {
    let d = dir("gif-thumb");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(700));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let clip = stopped["clip"].as_u64().unwrap();
    let thumb_path = d.join("thumb.png");
    let thumb = s
        .execute("capture.thumbnail", json!({"clip": clip, "timeSeconds": 0.1, "width": 80, "path": thumb_path.to_string_lossy(), "setAsPoster": true}))
        .unwrap();
    assert_eq!(thumb["width"], json!(80), "{thumb}");
    assert!(thumb["height"].as_u64().unwrap() > 0);
    assert!(std::fs::metadata(&thumb_path).unwrap().len() > 20);
    assert_eq!(std::fs::read(&thumb_path).unwrap()[..4], [0x89, b'P', b'N', b'G']);
    let media = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    assert!(s.project.item(media).unwrap().metadata.contains_key("Poster Frame"), "setAsPoster sets the media poster frame");
    let gif_path = d.join("out.gif");
    let gif = s
        .execute(
            "capture.exportGif",
            json!({"clip": clip, "inSeconds": 0.0, "outSeconds": 0.4, "fps": 10, "width": 160, "height": 90, "path": gif_path.to_string_lossy(), "wait": true}),
        )
        .unwrap();
    assert_eq!(gif["width"], json!(160));
    assert_eq!(gif["fps"], json!(10.0));
    assert!(gif_path.exists(), "the GIF was written: {gif}");
    let bytes = std::fs::read(&gif_path).unwrap();
    assert!(bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a"), "a decodable GIF header: {:?}", &bytes[..bytes.len().min(6)]);
    assert!(s.execute("capture.exportGif", json!({"clip": clip, "inSeconds": 0.5, "outSeconds": 0.2})).is_err());
    assert!(s.execute("capture.exportGif", json!({"clip": clip, "inSeconds": -1.0})).is_err());
    assert!(s.execute("capture.exportGif", json!({"clip": clip, "width": 4})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn camera_matte_sidecar_is_recorded_and_applied_to_the_camera_clip() {
    use crate::capture::{CameraMatteBackend, SyntheticMatte};
    let d = dir("camera-matte");
    let mut s = Session::default();
    // Without an installed backend the start is refused with a clear reason.
    let refused = s.execute(
        "capture.start",
        json!({"source": "synthetic", "width": 160, "height": 90, "fps": 15, "quality": 60, "dir": d.to_string_lossy(), "camera": true, "cameraDevice": "synthetic", "cameraMatte": "remove"}),
    );
    assert!(refused.unwrap_err().to_string().contains("camera matte"));
    s.capture.install_matte_backend(std::sync::Arc::new(SyntheticMatte));
    assert!(s.capture.matte_availability().is_ok());
    assert_eq!(s.capture.matte_availability(), Ok(()));
    let _ = <SyntheticMatte as CameraMatteBackend>::available(&SyntheticMatte);
    start(
        &mut s,
        &d,
        json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "camera": true, "cameraDevice": "synthetic", "cameraWidth": 64, "cameraHeight": 48, "cameraMatte": "remove"}),
    );
    std::thread::sleep(Duration::from_millis(550));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["matteAvailable"], json!(true));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let cam_path = stopped["take"]["camera"].as_str().or(stopped["camera"].as_str()).expect("camera movie path").to_string();
    let matte_path = format!("{cam_path}.matte");
    let bytes = std::fs::read(&matte_path).expect("the camera matte sidecar is written beside the camera movie");
    assert_eq!(&bytes[0..4], b"FCMT");
    assert_eq!(bytes[4], 1);
    assert!(bytes.len() > 17, "at least one matte frame was written");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    let cam_clip = seq.video_tracks.iter().find(|t| t.name == "Camera").and_then(|t| t.items.first()).expect("camera clip");
    let fx = cam_clip.effect("camera_background").expect("the camera clip gets Camera Background");
    assert_eq!(fx.param("mode").unwrap().value, filmcraft_project::ParamValue::Choice(1));
    let cam_clip_id = cam_clip.id.0;
    let updated = s.execute("capture.camera.matte", json!({"clip": cam_clip_id, "mode": "blur", "blur": 20.0, "feather": 10.0})).unwrap();
    assert_eq!(updated["mode"], json!(0));
    s.execute("edit.undo", json!({})).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

struct ActiveAppBackend {
    app: std::sync::Arc<std::sync::Mutex<Option<crate::capture::ActiveApp>>>,
}

impl crate::capture::CaptureBackend for ActiveAppBackend {
    fn sources(&self) -> Vec<crate::capture::SourceInfo> {
        Vec::new()
    }
    fn grab(&self, _source: &str, max_width: u32, max_height: u32) -> std::result::Result<crate::capture::Frame, String> {
        Ok(crate::capture::Frame { width: max_width, height: max_height, rgba: [20u8, 40, 60, 255].repeat((max_width * max_height) as usize) })
    }
    fn active_app(&self) -> Option<crate::capture::ActiveApp> {
        self.app.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

#[test]
fn active_application_triggers_switch_scenes_live_and_are_validated() {
    let d = dir("scene-triggers");
    let mut s = Session::default();
    let app = std::sync::Arc::new(std::sync::Mutex::new(Some(crate::capture::ActiveApp {
        id: "com.example.one".into(),
        name: "One".into(),
        window_title: Some("Viewer".into()),
    })));
    s.capture.install_backend(std::sync::Arc::new(ActiveAppBackend { app: app.clone() }));
    let scenes = json!([
        {"id": 1, "name": "One", "background": [255, 0, 0, 255], "layers": [{"id": 1, "name": "Red", "source": {"type": "color", "rgba": [255, 0, 0, 255]}}], "triggers": [{"app": "com.example.one", "windowTitleContains": "Viewer"}]},
        {"id": 2, "name": "Two", "background": [0, 0, 255, 255], "layers": [{"id": 1, "name": "Blue", "source": {"type": "color", "rgba": [0, 0, 255, 255]}}], "triggers": [{"windowTitleContains": "Editor"}]}
    ]);
    s.execute("capture.scenes", json!({"scenes": scenes, "activeScene": 1})).unwrap();
    assert!(s.execute("capture.scenes", json!({"scenes": [{"id": 1, "triggers": [{}]}]})).is_err(), "an empty trigger is refused");
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    std::thread::sleep(Duration::from_millis(420));
    assert_eq!(s.execute("capture.status", json!({})).unwrap()["activeScene"], json!(1));
    // Editing triggers (the scenes) is refused while recording.
    assert!(s.execute("capture.scenes", json!({"scenes": scenes})).is_err());
    // A window title change inside the same application re-evaluates title triggers.
    *app.lock().unwrap() = Some(crate::capture::ActiveApp { id: "com.example.one".into(), name: "One".into(), window_title: Some("Editor".into()) });
    std::thread::sleep(Duration::from_millis(650));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["activeScene"], json!(2), "a title-only trigger fires for the same application: {status}");
    assert!(status["sceneReason"].as_str().is_some_and(|r| r.contains("Editor")), "{status}");
    // The manual switch stays while the same application and title remain in front.
    s.execute("capture.scene.activate", json!({"scene": 1})).unwrap();
    std::thread::sleep(Duration::from_millis(420));
    assert_eq!(s.execute("capture.status", json!({})).unwrap()["activeScene"], json!(1));
    *app.lock().unwrap() = Some(crate::capture::ActiveApp { id: "com.example.two".into(), name: "Two".into(), window_title: Some("Editor".into()) });
    std::thread::sleep(Duration::from_millis(650));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["activeScene"], json!(2), "the matching scene switch reaches the recorder: {status}");
    assert!(status["sceneReason"].as_str().is_some_and(|r| r.contains("Two")), "{status}");
    // The manual switch stays until the next active app change.
    s.execute("capture.scene.activate", json!({"scene": 1})).unwrap();
    std::thread::sleep(Duration::from_millis(420));
    assert_eq!(s.execute("capture.status", json!({})).unwrap()["activeScene"], json!(1));
    s.execute("capture.stop", json!({"discard": true})).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn recovery_inspect_reports_segments_and_selective_recover_keeps_only_chosen_ones() {
    let d = dir("recovery-inspect");
    let rec = dir("recovery-inspect-recover");
    let mut s = Session::default();
    start(&mut s, &d, json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "segmentSeconds": 0.25}));
    std::thread::sleep(Duration::from_millis(900));
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let first = stopped["path"].as_str().unwrap().to_string();
    let first_abs = std::path::Path::new(&first).to_path_buf();
    let second = first_abs.with_file_name("Capture 1-2.mov");
    assert!(first_abs.exists() && second.exists(), "segment rotation wrote two movies");
    let manifest = rec.join("Interrupted.mov.take.json");
    let doc = json!({
        "version": 1,
        "active": true,
        "base": rec.join("Interrupted.mov").to_string_lossy(),
        "settings": {"width": 160, "height": 90, "fps": 15},
        "audioKinds": [],
        "segments": [
            {"path": first, "frames": 4, "width": 160, "height": 90, "duration": 200_000_000, "audio": false, "camera": false},
            {"path": second.to_string_lossy(), "frames": 4, "width": 160, "height": 90, "duration": 200_000_000, "audio": false, "camera": false},
            {"path": rec.join("Missing.mov").to_string_lossy(), "frames": 3, "width": 160, "height": 90, "duration": 150_000_000, "audio": false, "camera": false}
        ],
        "cursorEvents": [], "keyEvents": [], "markers": [],
        "partial": {"index": 4, "path": rec.join("Open.mov").to_string_lossy(), "log": rec.join("Open.mov.partial").to_string_lossy()}
    });
    std::fs::write(&manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
    let inspected = s.execute("capture.recovery.inspect", json!({"manifest": manifest.to_string_lossy()})).unwrap();
    let segs = inspected["segments"].as_array().unwrap();
    assert_eq!(segs.len(), 4, "two complete segments, one missing and the partial: {inspected}");
    assert_eq!(segs[0]["kind"], json!("complete"));
    assert_eq!(segs[1]["kind"], json!("complete"));
    assert_eq!(segs[2]["kind"], json!("unreadable"));
    assert!(segs[2]["reason"].as_str().is_some());
    assert_eq!(segs[3]["kind"], json!("unreadable"), "the partial has no journal here: {inspected}");
    assert!(manifest.exists(), "inspect is read-only");
    assert!(s.execute("capture.recovery.inspect", json!({"manifest": rec.join("missing.take.json").to_string_lossy()})).is_err());
    let corrupt = rec.join("Corrupt.take.json");
    std::fs::write(&corrupt, b"{not json").unwrap();
    assert!(s.execute("capture.recovery.inspect", json!({"manifest": corrupt.to_string_lossy()})).is_err());
    assert!(s.execute("capture.recover", json!({"manifest": manifest.to_string_lossy(), "segments": [9]})).is_err());
    // Recover only the second complete segment; the first and missing ones are skipped.
    let recovered = s.execute("capture.recover", json!({"manifest": manifest.to_string_lossy(), "segments": [1], "partial": false})).unwrap();
    let seq_id = filmcraft_project::ItemId(recovered["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks[0].items.len(), 1, "only the selected segment is placed");
    assert!(seq.video_tracks[0].items[0].duration > filmcraft_time::Tick::ZERO);
    assert!(!manifest.exists());
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&rec);
}

/// A capture backend that lists one real-looking display and returns a solid green frame, so
/// the recorder selects the GPU scene path and can still fall back to the CPU compositor.
struct GreenScreen;

impl crate::capture::CaptureBackend for GreenScreen {
    fn sources(&self) -> Vec<crate::capture::SourceInfo> {
        vec![crate::capture::SourceInfo { id: "screen:1".into(), kind: "screen".into(), name: "Test display".into(), detail: "160 × 90".into() }]
    }

    fn grab(&self, _source: &str, max_width: u32, max_height: u32) -> std::result::Result<crate::capture::Frame, String> {
        Ok(crate::capture::Frame { width: max_width, height: max_height, rgba: [0u8, 200, 0, 255].repeat((max_width * max_height) as usize) })
    }
}

/// A host GPU pipeline fake backed by the engine's software H.264 encoder so the recorded movie
/// is a real decodable file. `fail_at` makes one frame fail (runtime GPU error).
struct FakeGpu {
    fail_at: Option<u64>,
    fail_flush: bool,
    starts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

struct FakeGpuSession {
    encoder: Box<dyn filmcraft_export::VideoEncoder>,
    width: u32,
    height: u32,
    fail_at: Option<u64>,
    fail_flush: bool,
    rgba: Vec<u8>,
}

impl crate::capture::GpuCaptureBackend for FakeGpu {
    fn start(&self, spec: crate::capture::GpuCaptureSpec) -> std::result::Result<Box<dyn crate::capture::GpuCaptureSession>, String> {
        self.starts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let export = filmcraft_export::ExportSettings {
            format: filmcraft_export::Format::H264,
            hardware_encoding: filmcraft_export::HardwareEncoding::Off,
            ..Default::default()
        };
        let rate = filmcraft_time::FrameRate::new(i64::from(spec.fps.max(1)), 1);
        let encoder = filmcraft_export::open_encoder(filmcraft_export::Format::H264, spec.width, spec.height, rate, &export)
            .ok_or_else(|| "no H.264 encoder for the fake GPU session".to_string())?
            .map_err(|e| e.to_string())?;
        let rgba = [0u8, 0, 255, 255].repeat((spec.width * spec.height) as usize);
        Ok(Box::new(FakeGpuSession { encoder, width: spec.width, height: spec.height, fail_at: self.fail_at, fail_flush: self.fail_flush, rgba }))
    }
}

impl crate::capture::GpuCaptureSession for FakeGpuSession {
    fn encode_scene(&mut self, _scene: &crate::capture::CaptureScene, index: u64, want_preview: bool) -> std::result::Result<crate::capture::GpuFrame, String> {
        if self.fail_at == Some(index) {
            return Err("simulated GPU composition failure".into());
        }
        let packets = self
            .encoder
            .encode(&filmcraft_export::EncoderFrame { width: self.width, height: self.height, rgba: &self.rgba, hdr: None, index })
            .map_err(|e| e.to_string())?;
        let preview = want_preview.then(|| crate::capture::Frame { width: self.width, height: self.height, rgba: self.rgba.clone() });
        Ok(crate::capture::GpuFrame {
            packets: packets.into_iter().map(|p| crate::capture::GpuPacket { data: p.data, key: p.key }).collect(),
            sample_entry: self.encoder.sample_entry(),
            timescale: self.encoder.timescale(),
            preview,
        })
    }

    fn flush(&mut self) -> std::result::Result<Vec<crate::capture::GpuPacket>, String> {
        if self.fail_flush {
            return Err("simulated GPU flush failure".into());
        }
        let packets = self.encoder.flush().map_err(|e| e.to_string())?;
        Ok(packets.into_iter().map(|p| crate::capture::GpuPacket { data: p.data, key: p.key }).collect())
    }

    fn hardware(&self) -> bool {
        true
    }

    fn encoder_name(&self) -> &str {
        "Fake GPU"
    }

    fn codec(&self) -> &str {
        "h264"
    }
}

fn fake_gpu(fail_at: Option<u64>, fail_flush: bool) -> (FakeGpu, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    (FakeGpu { fail_at, fail_flush, starts: starts.clone() }, starts)
}

fn install_fake_gpu(s: &mut Session, backend: FakeGpu) {
    s.capture.install_backend(std::sync::Arc::new(GreenScreen));
    s.capture.install_gpu_backend(std::sync::Arc::new(backend));
}

fn centre(frame: &crate::capture::Frame) -> [u8; 4] {
    let i = ((frame.height / 2) * frame.width + frame.width / 2) as usize * 4;
    [frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2], frame.rgba[i + 3]]
}

#[test]
fn gpu_capture_writes_a_decodable_encoded_movie_and_reports_the_pipeline() {
    let d = dir("gpu-record");
    let mut s = Session::default();
    let (gpu, starts) = fake_gpu(None, false);
    install_fake_gpu(&mut s, gpu);
    start(
        &mut s,
        &d,
        json!({
            "source": "screen:1", "width": 160, "height": 90, "fps": 15, "quality": 60,
            "codec": "h264", "hardwareEncoding": true
        }),
    );
    std::thread::sleep(Duration::from_millis(520));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["pipeline"], json!("gpu"), "the fake GPU pipeline is selected: {status}");
    assert!(status["pipelineReason"].is_null(), "no fallback reason on the GPU path: {status}");
    assert_eq!(status["codec"], json!("h264"), "{status}");
    assert_eq!(status["hardware"], json!(true), "{status}");
    assert!(status["frames"].as_u64().unwrap() >= 2, "frames were encoded: {status}");
    assert_eq!(status["droppedFrames"], json!(0), "a 15 fps take drops no frame: {status}");
    assert!(status["frameMs"].as_f64().is_some_and(|ms| ms > 0.0), "load is measured: {status}");
    assert!(status["overload"].is_boolean(), "{status}");
    let live = s.capture.preview(160, 90).unwrap();
    let c = centre(&live);
    assert!(c[2] > 180 && c[0] < 60 && c[1] < 60, "the GPU preview shows the blue scene: {c:?}");

    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed), 1, "one GPU session for the single segment");
    assert_eq!(stopped["placed"], json!(true), "{stopped}");
    assert_eq!(stopped["codec"], json!("h264"), "{stopped}");
    assert_eq!(stopped["hardware"], json!(true), "{stopped}");
    let path = stopped["path"].as_str().unwrap();
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.windows(4).any(|w| w == b"avc1"), "the movie's sample entry is H.264 (avc1): {stopped}");
    let item = filmcraft_project::ItemId(stopped["item"].as_u64().unwrap());
    let media = s.project.item(item).unwrap().as_media().unwrap();
    assert!(!media.offline, "the GPU-encoded movie imports: {media:?}");
    let video = media.info.video.as_ref().expect("video stream");
    assert_eq!((video.width, video.height), (160, 90));
    assert!(video.codec.contains("264"), "the imported stream reports H.264: {video:?}");
    let seconds = media.info.duration.0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
    assert!((0.3..1.5).contains(&seconds), "duration follows the recorded wall clock: {seconds:.3}s");

    s.execute("playhead.set", json!({"time": s.playhead().0})).unwrap();
    let frame = s.render_program_at(1.0, s.playhead()).expect("the GPU-encoded movie decodes for rendering");
    let i = (45 * frame.w + 80) * 4;
    assert!(frame.px[i + 2] > frame.px[i] + 0.2 && frame.px[i + 2] > frame.px[i + 1] + 0.2, "decoded picture is blue: {:?}", &frame.px[i..i + 4]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_runtime_gpu_failure_finalizes_the_segment_and_continues_on_the_cpu_compositor() {
    let d = dir("gpu-fallback");
    let mut s = Session::default();
    let (gpu, starts) = fake_gpu(Some(2), true);
    install_fake_gpu(&mut s, gpu);
    start(
        &mut s,
        &d,
        json!({
            "source": "screen:1", "width": 160, "height": 90, "fps": 15, "quality": 60,
            "codec": "h264", "hardwareEncoding": true
        }),
    );
    std::thread::sleep(Duration::from_millis(900));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["pipeline"], json!("cpu"), "the take continues on the CPU path: {status}");
    let reason = status["pipelineReason"].as_str().unwrap_or("");
    assert!(reason.contains("GPU capture failed") && reason.contains("simulated GPU composition failure"), "{status}");
    assert!(status["frames"].as_u64().unwrap() >= 4, "frames keep coming after the fallback: {status}");
    let live = s.capture.preview(160, 90).unwrap();
    let c = centre(&live);
    assert!(c[1] > 140 && c[0] < 80 && c[2] < 80, "the preview now shows the CPU-composited green screen: {c:?}");

    let stopped = s.execute("capture.stop", json!({})).unwrap();
    assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed), 1, "the failed GPU pipeline is not restarted mid-take");
    assert_eq!(stopped["placed"], json!(true), "{stopped}");
    let segments = stopped["segments"].as_u64().unwrap();
    assert!(segments >= 2, "the GPU frames are kept in their own segment before the CPU one: {stopped}");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    let clips = &seq.video_tracks[0].items;
    assert_eq!(clips.len() as u64, segments, "every finalized segment is placed on the timeline");
    let base = stopped["path"].as_str().unwrap().trim_end_matches(".mov").to_string();
    for i in 0..segments {
        let path = if i == 0 { stopped["path"].as_str().unwrap().to_string() } else { format!("{base}-{}.mov", i + 1) };
        assert!(std::path::Path::new(&path).exists(), "segment {} exists: {path}", i + 1);
        let media = s.project.item(clips[i as usize].item).unwrap().as_media().unwrap();
        assert!(!media.offline, "segment {} imports cleanly: {media:?}", i + 1);
        assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((160, 90)));
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn segment_rotation_starts_a_fresh_gpu_session_for_each_segment() {
    let d = dir("gpu-segments");
    let mut s = Session::default();
    let (gpu, starts) = fake_gpu(None, false);
    install_fake_gpu(&mut s, gpu);
    start(
        &mut s,
        &d,
        json!({
            "source": "screen:1", "width": 160, "height": 90, "fps": 15, "quality": 60,
            "codec": "h264", "hardwareEncoding": true, "segmentSeconds": 0.25
        }),
    );
    std::thread::sleep(Duration::from_millis(950));
    let status = s.execute("capture.status", json!({})).unwrap();
    assert_eq!(status["pipeline"], json!("gpu"), "rotation stays on the GPU path: {status}");
    let stopped = s.execute("capture.stop", json!({})).unwrap();
    let segments = stopped["segments"].as_u64().unwrap();
    assert!(segments >= 2, "the take rotated into several segments: {stopped}");
    assert_eq!(starts.load(std::sync::atomic::Ordering::Relaxed) as u64, segments, "each segment gets its own GPU compositor and encoder session");
    let seq_id = filmcraft_project::ItemId(stopped["sequence"].as_u64().unwrap());
    let seq = s.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks[0].items.len() as u64, segments, "every segment is placed");
    for clip in &seq.video_tracks[0].items {
        let media = s.project.item(clip.item).unwrap().as_media().unwrap();
        assert!(!media.offline, "rotated segment imports: {media:?}");
        assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((160, 90)));
    }
    let _ = std::fs::remove_dir_all(&d);
}
