//! The Capture workspace's panel: settings reach the engine through commands, and recording from
//! the panel (the synthetic source in headless tests) opens its sequence in the Timeline.

use std::time::Duration;

use crate::support::{Drive, Launch, builder, driver};
use filmcraft_engine::Session;
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

#[test]
fn the_capture_workspace_records_and_opens_the_sequence_in_the_timeline() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    assert_eq!(d.app().ui.workspace, "Capture");
    assert!(d.has("capture.preflight.ready"), "a fresh synthetic capture setup passes preflight");
    for id in [
        "capture.start",
        "capture.settings.720",
        "capture.settings.1080",
        "capture.settings.2160",
        "capture.settings.fps15",
        "capture.settings.fps30",
        "capture.settings.fps60",
        "capture.settings.autoSequence",
        "capture.target.sequence",
        "capture.source",
    ] {
        assert!(d.has(id), "{id} is on screen");
    }
    assert!(d.has("panel.Timeline"), "the timeline sits under the capture panel");

    // the panel's buttons set the engine's capture settings
    d.click("capture.settings.720");
    let s = d.exec("capture.settings", json!({}));
    assert_eq!((s["settings"]["width"].as_u64(), s["settings"]["height"].as_u64()), (Some(1280), Some(720)));
    d.click("capture.settings.fps30");
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["fps"], json!(30));
    d.click("capture.settings.2160");
    let s = d.exec("capture.settings", json!({}));
    assert_eq!((s["settings"]["width"].as_u64(), s["settings"]["height"].as_u64()), (Some(3840), Some(2160)));
    d.click("capture.settings.fps60");
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["fps"], json!(60));
    d.click("capture.settings.1080");
    d.click("capture.settings.fps30");
    d.click("capture.settings.autoSequence");
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["autoSequence"], json!(false));
    d.click("capture.settings.autoSequence");
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["autoSequence"], json!(true));
    // a small, quick synthetic take for the test
    d.exec("capture.settings", json!({"width": 320, "height": 180, "fps": 15, "quality": 60}));
    d.frames(2);

    d.click("capture.start");
    let status = d.exec("capture.status", json!({}));
    assert_eq!(status["recording"], json!(true), "{status}");
    assert!(d.has("capture.pause") && d.has("capture.stop"), "recording shows Pause and Stop");
    assert!(d.has("capture.pipeline"), "recording shows the composition load and dropped-frame indicator");
    assert!(d.has("capture.lockedHint"), "recording explains that settings are locked");
    std::thread::sleep(Duration::from_millis(320));
    d.frames(3);
    d.click("capture.pause");
    let paused = d.exec("capture.status", json!({}));
    assert_eq!(paused["paused"], json!(true));
    let frames = paused["frames"].as_u64().unwrap_or(0);
    std::thread::sleep(Duration::from_millis(160));
    d.click("capture.resume");
    std::thread::sleep(Duration::from_millis(220));
    d.frames(3);
    let resumed = d.exec("capture.status", json!({}));
    assert!(resumed["frames"].as_u64().unwrap_or(0) > frames, "resume captures more frames: {resumed}");
    d.click("capture.stop");
    d.frames(4);
    let stopped = d.exec("capture.status", json!({}));
    assert_eq!(stopped["recording"], json!(false), "{stopped}");
    assert!(d.has("capture.start"), "stopping returns the Start button");
    assert!(d.has("capture.take.filmstrip"), "stopping opens the Take tab for the new recording");
    let seq_id = d.app().session.state.active_sequence.expect("the recording's sequence is active");
    let seq = d.app().session.project.sequence(seq_id).unwrap();
    assert_eq!(seq.video_tracks.len(), 1);
    assert_eq!(seq.video_tracks[0].name, "Screen");
    let clip = &seq.video_tracks[0].items[0];
    assert!(clip.duration.0 > 0, "the recorded clip has a duration");
    assert!(d.has("timeline.track.V1") || d.has("timeline.clip"), "the timeline shows the new sequence");
}

#[test]
fn the_capture_transport_bar_stays_topmost_and_recording_mode_is_compact() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    assert!(d.has("capture.state"), "the state badge is shown");
    assert!(!d.has("capture.elapsed"), "no timer is shown while idle");
    let start_y = d.element("capture.start").expect("Start button")[1];
    let toolbar_y = d.element("capture.preview.zoom.fit").expect("preview toolbar")[1];
    assert!(start_y < toolbar_y, "the transport bar sits above the preview toolbar: {start_y} vs {toolbar_y}");

    d.exec("capture.settings", json!({"width": 320, "height": 180, "fps": 15, "quality": 60, "countdownSeconds": 0}));
    d.frames(2);
    d.click("capture.start");
    d.frames(3);
    assert!(d.has("capture.state") && d.has("capture.elapsed"), "state and the single timer are shown while recording");
    assert!(d.has("capture.scene.active"), "live scene switching stays available while recording");
    assert!(d.has("capture.recordingHint"), "the compact recording panel explains live controls");
    assert!(!d.has("capture.tab.capture") && !d.has("capture.tab.layer"), "setup tabs are hidden while recording");
    assert!(!d.has("capture.preflight.ready"), "preflight is hidden during recording");
    assert!(!d.has("capture.preview.zoom.fit"), "the preview editing toolbar is hidden during recording");
    d.click("capture.stop");
    d.frames(4);
    assert!(d.has("capture.tab.capture") && d.has("capture.tab.take"), "setup and review tabs return after stopping");
    assert!(!d.has("capture.lockedHint"), "the recording-only hint disappears when stopped");
}

#[test]
fn the_capture_panel_can_target_an_existing_timeline_and_track() {
    let mut d = Driver::open(Session::default(), builder());
    let created = d.exec("file.newSequence", json!({"name": "Main Timeline", "width": 640, "height": 360, "fps": 15, "video": 2, "audio": 1}));
    let seq = created["sequence"].as_u64().expect("a new sequence");
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    assert!(d.has("capture.target.sequence"), "the destination timeline selector is on screen");
    d.exec("capture.settings", json!({"targetSequence": seq}));
    d.frames(2);
    assert!(d.has("capture.target.track"), "choosing a timeline shows its video track selector");
    let settings = d.exec("capture.settings", json!({}));
    assert_eq!(settings["settings"]["targetSequence"], json!(seq));
    d.click("capture.settings.autoSequence");
    d.frames(2);
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["autoSequence"], json!(false));
    assert!(!d.has("capture.target.sequence"), "destination choices hide when automatic placement is off");
    d.click("capture.settings.autoSequence");
    d.frames(2);
    assert_eq!(d.exec("capture.settings", json!({}))["settings"]["autoSequence"], json!(true));
    // A timeline that is no longer in the project is reported with a way back to a new timeline.
    d.exec("capture.settings", json!({"targetSequence": 999_999u64}));
    d.frames(2);
    assert!(d.has("capture.target.clear"), "a missing target offers to use a new timeline");
    assert!(d.has("capture.preflight.destination"), "preflight warns about the missing destination timeline");
}

#[test]
fn capture_preflight_warnings_open_the_faulty_setting_and_take_focus() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);

    // A missing destination timeline is a clickable warning that opens Setup and focuses the
    // selector, even when its Timeline placement section was collapsed.
    d.click("capture.section.timeline");
    d.frames(2);
    assert!(!d.has("capture.target.sequence"), "collapsing Timeline placement hides its selector");
    d.exec("capture.settings", json!({"targetSequence": 999_999u64}));
    d.frames(3);
    assert!(d.has("capture.preflight.count"), "a warning count summarises preflight issues");
    d.click("capture.preflight.destination");
    d.frames(20);
    assert!(d.has("capture.target.sequence"), "clicking the warning reopens Timeline placement");
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(focus.as_array().is_some_and(|ids| ids.iter().any(|id| id == "capture.target.sequence")), "the destination timeline selector takes focus: {focus}");

    // An empty scene warning opens the Layer tab and focuses the Add layer picker.
    d.exec("capture.settings", json!({"targetSequence": null, "targetTrack": null}));
    d.frames(2);
    d.click("capture.layer.visible.1");
    d.frames(3);
    d.click("capture.preflight.sceneEmpty");
    d.frames(4);
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(focus.as_array().is_some_and(|ids| ids.iter().any(|id| id == "capture.layer.add")), "the Add layer picker takes focus: {focus}");
    assert!(d.has("capture.layer.add"), "the Layer tab's panel stays available");
}

#[test]
fn capture_preflight_scene_warning_selects_the_layer_and_focuses_its_source() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    let mut scene = d.app().session.capture.active_scene();
    let layer = scene.layers.first_mut().expect("default capture layer");
    let layer_id = layer.id;
    layer.source = filmcraft_engine::capture::LayerSource::Capture { source: "missing:device".into() };
    d.exec("capture.scenes", json!({"scenes": [scene.clone()], "activeScene": scene.id}));
    d.frames(3);
    assert!(d.has("capture.preflight.sceneSource"), "the unavailable layer source is reported");
    d.click("capture.section.layer");
    d.frames(2);
    let target = format!("capture.layer.{layer_id}.source");
    assert!(!d.has(&target), "collapsing Layer hides the layer's source selector");
    d.click("capture.preflight.sceneSource");
    d.frames(20);
    assert!(d.has(&target), "clicking the warning reopens the Layer section");
    let focus = d.ok("ui.inspect", json!({}))["keyboardFocus"]["elementIds"].clone();
    assert!(focus.as_array().is_some_and(|ids| ids.iter().any(|id| id == &target)), "the layer's source selector takes focus: {focus}");
}

#[test]
fn the_capture_panel_edits_scenes_and_layers() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    for id in [
        "capture.scene.add",
        "capture.scene.duplicate",
        "capture.scene.remove",
        "capture.scene.name",
        "capture.layer.add",
        "capture.layer.search",
        "capture.layer.1",
        "capture.layer.visible.1",
    ] {
        assert!(d.has(id), "{id} is on screen");
    }
    // Add a scene from the panel, then hide its screen layer.
    d.click("capture.scene.add");
    d.frames(3);
    assert_eq!(d.app().session.capture.scenes().len(), 2, "the default scene and the new one");
    assert_eq!(d.app().session.capture.active_scene().id, 2);
    d.click("capture.layer.visible.1");
    d.frames(3);
    assert!(!d.app().session.capture.active_scene().layers[0].visible, "the visibility button hides the layer");
    assert!(d.has("capture.preflight.sceneEmpty"), "preflight warns when the active scene has no visible layer");
    // Duplicate and remove a scene.
    d.click("capture.scene.duplicate");
    d.frames(3);
    assert_eq!(d.app().session.capture.scenes().len(), 3);
    d.click("capture.scene.remove");
    d.frames(3);
    assert_eq!(d.app().session.capture.scenes().len(), 2);
    // Add a text layer, select it and check its editing controls.
    let active = d.app().session.capture.active_scene();
    let id = active.layers.iter().map(|l| l.id).max().unwrap_or(0) + 1;
    let mut scenes = d.app().session.capture.scenes();
    if let Some(slot) = scenes.iter_mut().find(|s| s.id == active.id) {
        slot.layers.push(filmcraft_engine::capture::SceneLayer {
            id,
            name: "Title".into(),
            visible: true,
            locked: false,
            source: filmcraft_engine::capture::LayerSource::Text {
                text: "Bonjour".into(),
                size: 0.7,
                color: [255, 255, 255, 255],
                background: None,
                align: 1,
                bold: false,
                shadow: true,
                font: "Inter".into(),
            },
            transform: filmcraft_engine::capture::LayerTransform { x: 0.5, y: 0.5, width: 0.5, height: 0.15, rotation: 0.0 },
            opacity: 1.0,
            crop: None,
        });
    }
    d.exec("capture.scenes", json!({"scenes": scenes, "activeScene": active.id}));
    d.frames(3);
    d.click(&format!("capture.layer.{id}"));
    d.frames(3);
    assert!(d.has(&format!("capture.layer.{id}.name")), "selecting a layer opens the Layer tab");
    d.click("capture.tab.layer");
    d.frames(3);
    for key in ["text", "textColor", "bold", "shadow", "align", "x", "width", "rotation", "opacity"] {
        let expected = format!("capture.layer.{id}.{key}");
        assert!(d.has(&expected), "{expected} is on screen");
    }
}

#[test]
fn the_capture_panel_reorders_layers_and_switches_scenes_live() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);

    // Add a second scene from the UI and switch back and forth.
    d.click("capture.scene.add");
    d.frames(3);
    let scenes = d.app().session.capture.scenes();
    assert_eq!(scenes.len(), 2, "a second scene was added");
    let (first, second) = (scenes[0].id, scenes[1].id);
    assert_eq!(d.app().session.capture.active_scene_id(), second, "the new scene becomes active");

    // Add a camera layer and a text layer through the scene command (the add-layer picker is a
    // Select widget), then exercise the UI controls on them.
    let mut scene = d.app().session.capture.active_scene();
    let base = scene.layers.iter().map(|l| l.id).max().unwrap_or(0);
    scene.layers.push(filmcraft_engine::capture::SceneLayer {
        id: base + 1,
        name: "Camera".into(),
        visible: true,
        locked: false,
        source: filmcraft_engine::capture::LayerSource::Camera { device: "synthetic".into() },
        transform: filmcraft_engine::capture::LayerTransform { x: 0.8, y: 0.2, width: 0.28, height: 0.28, rotation: 0.0 },
        opacity: 1.0,
        crop: None,
    });
    scene.layers.push(filmcraft_engine::capture::SceneLayer {
        id: base + 2,
        name: "Title".into(),
        visible: true,
        locked: false,
        source: filmcraft_engine::capture::LayerSource::Text {
            text: "Bonjour".into(),
            size: 0.7,
            color: [255, 255, 255, 255],
            background: None,
            align: 1,
            bold: false,
            shadow: true,
            font: "Inter".into(),
        },
        transform: filmcraft_engine::capture::LayerTransform { x: 0.5, y: 0.5, width: 0.5, height: 0.15, rotation: 0.0 },
        opacity: 1.0,
        crop: None,
    });
    let first_scene = d.app().session.capture.scenes()[0].clone();
    d.exec("capture.scenes", json!({"scenes": [first_scene, scene.clone()], "activeScene": second}));
    d.frames(3);

    // Reorder from the UI: move the top text layer down, then back up.
    let text_id = base + 2;
    d.click(&format!("capture.layer.down.{text_id}"));
    d.frames(3);
    let ids_after_down: Vec<u64> = d.app().session.capture.active_scene().layers.iter().map(|l| l.id).collect();
    assert_eq!(ids_after_down.last().copied(), Some(base + 1), "text moved below camera: {ids_after_down:?}");
    d.click(&format!("capture.layer.up.{text_id}"));
    d.frames(3);
    let ids_after_up: Vec<u64> = d.app().session.capture.active_scene().layers.iter().map(|l| l.id).collect();
    assert_eq!(ids_after_up.last().copied(), Some(text_id), "text moved back to top: {ids_after_up:?}");

    // Select the text layer and inspect its properties in the Layer tab.
    d.click(&format!("capture.layer.{text_id}"));
    d.frames(3);
    d.click("capture.tab.layer");
    d.frames(3);
    for key in ["text", "textColor", "bold", "shadow", "align", "x", "width", "rotation", "opacity"] {
        let expected = format!("capture.layer.{text_id}.{key}");
        assert!(d.has(&expected), "{expected} is on screen");
    }

    // Toggle camera visibility from the UI.
    let cam_id = base + 1;
    d.click(&format!("capture.layer.visible.{cam_id}"));
    d.frames(3);
    let cam = d.app().session.capture.active_scene().layers.iter().find(|l| l.id == cam_id).unwrap().clone();
    assert!(!cam.visible, "camera layer hidden from the UI");

    // Live scene switch while recording: start a short take, switch scenes, confirm the active
    // scene changes and the take still stops cleanly.
    d.click(&format!("capture.scene.{second}"));
    d.frames(2);
    d.exec("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    d.click("capture.start");
    d.frames(3);
    let status = d.exec("capture.status", json!({}));
    assert_eq!(status["recording"], json!(true), "{status}");
    d.click(&format!("capture.scene.{first}"));
    d.frames(3);
    assert_eq!(d.app().session.capture.active_scene_id(), first, "scene switched live during recording");
    let status = d.exec("capture.status", json!({}));
    assert_eq!(status["recording"], json!(true), "recording kept running after scene switch: {status}");
    d.click("capture.stop");
    d.frames(4);
    let stopped = d.exec("capture.status", json!({}));
    assert_eq!(stopped["recording"], json!(false), "{stopped}");
}

#[test]
fn the_capture_panel_renames_reorders_locks_and_duplicates_in_place() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);

    // Double-clicking a scene name opens its inline rename field.
    d.click("capture.scene.add");
    d.frames(3);
    assert_eq!(d.app().session.capture.scenes().len(), 2);
    let rect = d.expect_rect("capture.scene.1");
    d.ok("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0, "count": 2}));
    d.frames(3);
    assert!(d.has("capture.scene.rename.1"), "double click opens the scene rename field: {:?}", d.elements("capture.scene"));
    d.ok("ui.type", json!({"text": "Intro"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    assert_eq!(d.app().session.capture.scenes()[0].name, "Intro");
    assert!(!d.has("capture.scene.rename.1"), "the field closes after the commit");

    // Drag the first scene handle below the second row.
    d.ok("ui.drag", json!({"from": {"id": "capture.scene.drag.1"}, "to": {"id": "capture.scene.2", "fy": 0.9}, "steps": 12}));
    d.frames(8);
    let ids: Vec<u64> = d.app().session.capture.scenes().iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![2, 1], "scene 1 dropped below scene 2: {ids:?}");

    // Give the active scene three layers, then lock, duplicate, rename and drag them.
    let layers = json!([
        {"id": 1, "name": "Screen", "visible": true, "source": {"type": "capture", "source": "synthetic"}, "transform": {"x": 0.5, "y": 0.5, "width": 1.0, "height": 1.0, "rotation": 0.0}, "opacity": 1.0},
        {"id": 2, "name": "Color", "visible": true, "source": {"type": "color", "rgba": [255, 0, 0, 255]}, "transform": {"x": 0.5, "y": 0.5, "width": 0.2, "height": 0.2, "rotation": 0.0}, "opacity": 1.0},
        {"id": 3, "name": "Title", "visible": true, "source": {"type": "text", "text": "Bonjour"}, "transform": {"x": 0.5, "y": 0.5, "width": 0.4, "height": 0.15, "rotation": 0.0}, "opacity": 1.0}
    ]);
    d.exec("capture.scenes", json!({"scenes": [{"id": 1, "name": "Solo", "background": [0, 0, 0, 255], "layers": layers}], "activeScene": 1}));
    d.frames(4);
    for key in [
        "capture.layer.1",
        "capture.layer.visible.1",
        "capture.layer.lock.1",
        "capture.layer.up.1",
        "capture.layer.down.1",
        "capture.layer.duplicate.1",
        "capture.layer.remove.1",
        "capture.layer.drag.1",
    ] {
        assert!(d.has(key), "{key} is on screen");
    }
    d.click("capture.layer.lock.2");
    d.frames(3);
    assert!(d.app().session.capture.active_scene().layers.iter().find(|l| l.id == 2).unwrap().locked, "the lock icon locks the layer");
    d.click("capture.layer.duplicate.3");
    d.frames(3);
    let active = d.app().session.capture.active_scene();
    assert_eq!(active.layers.len(), 4, "duplicate adds a copy above the layer");
    assert!(active.layers.iter().any(|l| l.name == "Title copy"), "the copy is named after its source");

    let rect = d.expect_rect("capture.layer.3");
    d.ok("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0, "count": 2}));
    d.frames(3);
    assert!(d.has("capture.layer.rename.3"), "double click opens the layer rename field: {:?}", d.elements("capture.layer"));
    d.ok("ui.type", json!({"text": "Hello"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    assert_eq!(d.app().session.capture.active_scene().layers.iter().find(|l| l.id == 3).unwrap().name, "Hello");

    // Display order is top first (4, 3, 2, 1); drag layer 3 below layer 1.
    d.ok("ui.drag", json!({"from": {"id": "capture.layer.drag.3"}, "to": {"id": "capture.layer.1", "fy": 0.9}, "steps": 12}));
    d.frames(8);
    let layers: Vec<u64> = d.app().session.capture.active_scene().layers.iter().map(|l| l.id).collect();
    assert_eq!(layers, vec![3, 1, 2, 4], "layer 3 moved to the front of the bottom-first order: {layers:?}");
}

#[test]
fn the_capture_panel_preview_tools_and_recent_takes_work() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    for key in [
        "capture.preview.zoom.fit",
        "capture.preview.zoom.50",
        "capture.preview.zoom.100",
        "capture.preview.grid",
        "capture.preview.margins",
        "capture.preview.frameWidth",
        "capture.preview.crop",
        "capture.preview.selection",
    ] {
        assert!(d.has(key), "{key} is in the preview toolbar");
    }
    d.click("capture.preview.zoom.50");
    d.click("capture.preview.zoom.100");
    d.frames(2);
    assert!(d.has("capture.preview.panHint"), "zooming shows the pan hint");
    assert!(d.has("capture.preview.resetView"), "zooming offers Reset view");
    d.click("capture.preview.resetView");
    d.frames(2);
    assert!(!d.has("capture.preview.panHint"), "Reset view returns to Fit");
    d.click("capture.preview.grid");
    d.click("capture.preview.margins");
    d.click("capture.preview.frameWidth");
    d.frames(2);
    d.click("capture.preview.crop");
    d.frames(2);
    assert!(d.has("capture.preview.cropReset"), "crop mode offers a reset");
    assert!(d.has("capture.preview.cropHint"), "crop mode explains the handles");
    d.click("capture.preview.cropReset");
    d.frames(2);
    d.click("capture.preview.crop");
    d.frames(2);
    assert!(!d.has("capture.preview.cropReset"), "leaving crop mode hides the reset");
    d.click("capture.preview.zoom.fit");
    d.frames(2);

    // Record a short synthetic take, then reuse its settings and reopen its sequence from Recent takes.
    d.exec("capture.settings", json!({"width": 320, "height": 180, "fps": 15, "quality": 60}));
    d.frames(2);
    d.click("capture.start");
    std::thread::sleep(Duration::from_millis(260));
    d.frames(3);
    d.click("capture.stop");
    d.frames(5);
    for key in ["capture.take.0.open", "capture.take.0.reveal", "capture.take.0.reuse"] {
        assert!(d.has(key), "Recent takes offers {key}");
    }
    let recorded = d.app().session.capture.last.clone().expect("the take is remembered");
    let seq = recorded.sequence.expect("the take opened a sequence");
    d.exec("capture.settings", json!({"width": 1280, "height": 720, "fps": 30}));
    d.frames(2);
    d.click("capture.take.0.reuse");
    d.frames(3);
    let settings = d.app().session.capture.settings.clone();
    assert_eq!((settings.width, settings.height, settings.fps), (320, 180, 15), "reuse restores the take's settings");

    let created = d.exec("file.newSequence", json!({"name": "Other", "width": 640, "height": 360, "fps": 15}));
    let other = created["sequence"].as_u64().expect("a new sequence");
    d.exec("sequence.open", json!({"item": other}));
    d.frames(3);
    assert_eq!(d.app().session.state.active_sequence, Some(filmcraft_project::ItemId(other)));
    d.click("capture.take.0.open");
    d.frames(5);
    assert_eq!(d.app().session.state.active_sequence, Some(filmcraft_project::ItemId(seq)), "Open sequence activates the take's sequence");
}

#[test]
fn capture_panel_switches_tabs_and_edits_countdown_and_audio() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    for id in ["capture.tab.layer", "capture.tab.audio", "capture.tab.capture", "capture.tab.advanced", "capture.tab.cursor"] {
        assert!(d.has(id), "{id} is on screen");
    }
    for id in [
        "capture.settings.countdown0",
        "capture.settings.countdown3",
        "capture.settings.countdown5",
        "capture.camera",
        "capture.scene.active",
        "capture.destination",
    ] {
        assert!(d.has(id), "{id} is on the Capture tab");
    }
    let settings = |d: &mut Driver| d.exec("capture.settings", json!({}))["settings"].clone();
    d.click("capture.settings.countdown3");
    assert_eq!(settings(&mut d)["countdownSeconds"], json!(3));
    d.click("capture.settings.countdown0");
    assert_eq!(settings(&mut d)["countdownSeconds"], json!(0));

    // Audio tab: microphone and system audio.
    d.click("capture.tab.audio");
    d.frames(3);
    for id in ["capture.audio.microphone.none", "capture.audio.microphone.synthetic.microphone", "capture.audio.system"] {
        assert!(d.has(id), "{id} is on the Audio tab");
    }
    d.click("capture.audio.microphone.synthetic.microphone");
    assert_eq!(settings(&mut d)["microphone"], json!("synthetic"));
    d.click("capture.audio.system");
    assert_eq!(settings(&mut d)["systemAudio"], json!(true));
}

#[test]
fn capture_panel_edits_camera_settings() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    let settings = |d: &mut Driver| d.exec("capture.settings", json!({}))["settings"].clone();
    // Capture tab: the camera settings.
    d.click("capture.tab.capture");
    d.frames(2);
    d.click("capture.camera");
    d.frames(3);
    assert_eq!(settings(&mut d)["camera"], json!(true));
    assert!(d.has("capture.camera.device.synthetic"), "the test camera is listed");
    assert!(d.has("capture.camera.corner") && d.has("capture.camera.size"));
    d.click("capture.camera.corner");
    assert_eq!(settings(&mut d)["cameraCorner"], json!("topLeft"));
    d.click("capture.camera.size");
    assert_eq!(settings(&mut d)["cameraSize"], json!(33.0));
    assert!(d.has("capture.camera.quality"));
    d.click("capture.camera.quality");
    assert_eq!(settings(&mut d)["cameraQuality"], json!(90));
}

#[test]
fn capture_panel_edits_cursor_zoom_encoding_and_assist_settings() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    let settings = |d: &mut Driver| d.exec("capture.settings", json!({}))["settings"].clone();
    // Advanced tab: cursor effects, encoding and assisted edit.
    d.click("capture.tab.advanced");
    d.frames(3);
    for id in [
        "capture.effects.cursorVisible",
        "capture.effects.cursorScale",
        "capture.effects.clickHighlight",
        "capture.effects.keystrokeCallouts",
        "capture.effects.keystrokeShortcutsOnly",
        "capture.effects.keystrokeStyle",
        "capture.effects.keystrokePosition",
        "capture.effects.keystrokeSize",
        "capture.effects.keystrokeOpacity",
        "capture.effects.zoomMode",
        "capture.settings.codec.auto",
        "capture.settings.codec.h264",
        "capture.settings.hardware",
        "capture.settings.gpuCompositing",
        "capture.settings.bitrate",
        "capture.assist.cutPauses",
        "capture.assist.cutSilences",
        "capture.assist.captions",
        "capture.assist.vertical",
        "capture.assist.chapters",
        "capture.assist.denoise",
        "capture.assist.normalize",
    ] {
        assert!(d.has(id), "{id} is on the Advanced tab");
    }
    d.click("capture.effects.keystrokeCallouts");
    assert_eq!(settings(&mut d)["keystrokeCallouts"], json!(true));
    d.click("capture.effects.keystrokeShortcutsOnly");
    assert_eq!(settings(&mut d)["keystrokeShortcutsOnly"], json!(true));
    d.click("capture.effects.keystrokeStyle");
    assert_eq!(settings(&mut d)["keystrokeStyle"], json!(1));
    d.click("capture.effects.keystrokePosition");
    assert_eq!(settings(&mut d)["keystrokePosition"], json!(1));
    d.click("capture.effects.zoomMode");
    assert_eq!(settings(&mut d)["zoomMode"], json!("click"));
    assert!(d.has("capture.effects.zoomFactor"), "the zoom factor appears once zoom is on");
    d.click("capture.effects.zoomMode");
    assert_eq!(settings(&mut d)["zoomMode"], json!("follow"));
    assert!(d.has("capture.effects.zoomFactor"), "follow zoom keeps the factor control");
    d.click("capture.effects.zoomMode");
    assert_eq!(settings(&mut d)["zoomMode"], json!("action"));
    assert!(d.has("capture.effects.zoomActionKeys"), "action zoom offers keystroke triggers");
    d.click("capture.effects.zoomMode");
    assert_eq!(settings(&mut d)["zoomMode"], json!("off"));
    assert!(!d.has("capture.effects.zoomFactor"), "the factor hides again when zoom is off");
    d.click("capture.effects.cursorSmoothing");
    assert!(settings(&mut d)["cursorSmoothing"].as_f64().unwrap() > 0.0);
    d.click("capture.effects.cursorIdleHide");
    assert!(settings(&mut d)["cursorIdleHide"].as_f64().unwrap() > 0.0);
    d.click("capture.settings.codec.h264");
    assert_eq!(settings(&mut d)["codec"], json!("h264"));
    assert_eq!(settings(&mut d)["bitrateKbps"], json!(12_000));
    d.click("capture.settings.bitrate");
    assert_eq!(settings(&mut d)["bitrateKbps"], json!(20_000));
    d.click("capture.settings.codec.mjpeg");
    d.frames(2);
    assert!(d.has("capture.settings.quality"), "MJPEG exposes JPEG quality instead of bitrate");
    d.click("capture.settings.quality");
    assert_eq!(settings(&mut d)["quality"], json!(90));
    d.click("capture.assist.denoise");
    assert_eq!(settings(&mut d)["assistDenoise"], json!(true));
    assert!(d.has("capture.assist.denoiseAmount") && d.has("capture.assist.denoiseOn"));
    d.click("capture.assist.denoiseOn");
    assert_eq!(settings(&mut d)["assistDenoiseOn"], json!("system"));
    d.click("capture.assist.normalize");
    assert_eq!(settings(&mut d)["assistNormalize"], json!(true));
    d.click("capture.assist.captions");
    assert_eq!(settings(&mut d)["assistCaptions"], json!(true));
    d.click("capture.assist.vertical");
    assert_eq!(settings(&mut d)["assistVertical"], json!(true));
    d.click("capture.assist.chapters");
    assert_eq!(settings(&mut d)["assistChapters"], json!(true));
}

#[test]
fn capture_cursor_tab_edits_cursor_effects_and_shows_markers() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.exec("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60, "keystrokeCallouts": true}));
    d.exec("capture.start", json!({}));
    std::thread::sleep(Duration::from_millis(900));
    let stopped = d.exec("capture.stop", json!({}));
    let clip = stopped["clip"].as_u64().expect("capture opens a sequence with a Screen clip");
    d.frames(3);
    d.click("capture.tab.cursor");
    d.frames(4);
    for id in [
        "capture.cursor.strip",
        "capture.cursor.zoomMode",
        "capture.cursor.zoomActionKeys",
        "capture.cursor.smooth",
        "capture.cursor.idleHide",
        "capture.cursor.zoom.add",
    ] {
        assert!(d.has(id), "{id} is on the Cursor tab");
    }
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    let key_time = track["keys"].as_array().unwrap().first().expect("synthetic key press")["time"].as_i64().unwrap();
    assert!(d.has(&format!("capture.cursor.marker.key.{key_time}")), "the key marker is on the cursor strip");

    d.click("capture.cursor.smooth");
    d.frames(2);
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    assert!(track["params"]["cursor_smoothing"].as_f64().unwrap() > 0.0, "{track}");
    d.click("capture.cursor.idleHide");
    d.frames(2);
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    assert!(track["params"]["cursor_idle_hide"].as_f64().unwrap() > 0.0, "{track}");
    d.click("capture.cursor.zoomActionKeys");
    d.frames(2);
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    assert_eq!(track["params"]["zoom_action_keys"], json!(true), "{track}");
    d.click("capture.cursor.zoomMode");
    d.frames(2);
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    assert_eq!(track["params"]["zoom_mode"], json!("click"), "{track}");

    d.exec("playhead.set", json!({"seconds": 0.2}));
    d.frames(2);
    d.click("capture.cursor.zoom.add");
    d.frames(3);
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    let zooms = track["zooms"].as_array().unwrap();
    assert_eq!(zooms.len(), 1, "{track}");
    assert_eq!(track["params"]["zoom_mode"], json!("manual"), "{track}");
    let zoom_time = zooms[0]["time"].as_i64().unwrap();
    assert!(d.has(&format!("capture.cursor.marker.zoom.{zoom_time}")), "the manual zoom marker is on the cursor strip");
}

#[test]
fn capture_take_tab_edits_overlays_and_presets() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    // Capture presets: save the current settings, apply and remove it.
    d.click("capture.section.presets");
    d.frames(3);
    for id in ["capture.presets", "capture.preset.name", "capture.preset.save", "capture.preset.apply", "capture.preset.remove"] {
        assert!(d.has(id), "{id} is on the Capture presets section");
    }
    d.click("capture.preset.save");
    d.frames(3);
    let presets = d.exec("capture.presets", json!({}));
    assert_eq!(presets["presets"].as_array().unwrap().len(), 1, "{presets}");
    assert_eq!(presets["presets"][0]["name"], json!("Preset 1"));
    d.click("capture.preset.apply");
    d.frames(2);
    d.click("capture.preset.remove");
    d.frames(3);
    assert_eq!(d.exec("capture.presets", json!({}))["presets"].as_array().unwrap().len(), 0);

    // Record a small take and review it in the Take tab.
    d.exec("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    d.exec("capture.start", json!({}));
    std::thread::sleep(Duration::from_millis(900));
    let stopped = d.exec("capture.stop", json!({}));
    let clip = stopped["clip"].as_u64().expect("capture opens a sequence clip");
    d.frames(3);
    d.click("capture.tab.take");
    d.frames(4);
    for id in [
        "capture.take.filmstrip",
        "capture.take.frame.0",
        "capture.take.preview",
        "capture.overlay.add.privacy",
        "capture.overlay.add.spotlight",
        "capture.frame.add",
        "capture.annotation.add.arrow",
        "capture.annotation.add.step",
        "capture.take.in",
        "capture.take.out",
        "capture.take.trim.apply",
        "capture.exportGif",
        "capture.thumbnail",
        "capture.thumbnail.setPoster",
        "capture.review.section.trim",
        "capture.review.section.overlays",
        "capture.review.section.layout",
        "capture.review.section.audio",
    ] {
        assert!(d.has(id), "{id} is on the Take tab");
    }
    assert!(!d.has("capture.layout.apply.side-by-side"), "Layout templates starts collapsed");
    d.click("capture.review.section.layout");
    d.frames(3);
    for id in ["capture.layout.apply.side-by-side", "capture.layout.save"] {
        assert!(d.has(id), "{id} is in the Layout templates section");
    }
    assert!(!d.has("capture.audio.denoise"), "Retouch audio starts collapsed");
    d.click("capture.review.section.audio");
    d.frames(3);
    for id in ["capture.audio.denoise", "capture.audio.normalize", "capture.audio.duckMusic"] {
        assert!(d.has(id), "{id} is in the Retouch audio section");
    }
    let track = d.exec("capture.cursor.track", json!({"clip": clip}));
    let start = track["start"].as_i64().unwrap();
    d.click("capture.take.frame.4");
    d.frames(2);
    assert!(d.app().session.playhead().0 > start, "clicking the filmstrip moves the playhead");

    d.click("capture.overlay.add.privacy");
    d.frames(3);
    let list = d.exec("capture.overlay.list", json!({"clip": clip}));
    let overlays = list["overlays"].as_array().unwrap();
    assert_eq!(overlays.len(), 1, "{list}");
    let privacy = overlays[0]["effect"].as_u64().unwrap() as usize;
    assert!(d.has(&format!("capture.overlay.item.{privacy}")));
    assert!(d.has(&format!("capture.overlay.box.{privacy}")));
    assert!(d.has("capture.overlay.style"));
    d.click("capture.overlay.style");
    d.frames(2);
    let list = d.exec("capture.overlay.list", json!({"clip": clip}));
    assert_eq!(list["overlays"][0]["style"], json!(1), "the style toggle switches blur to mosaic");

    d.click("capture.overlay.add.spotlight");
    d.frames(3);
    let list = d.exec("capture.overlay.list", json!({"clip": clip}));
    let overlays = list["overlays"].as_array().unwrap();
    assert_eq!(overlays.len(), 2, "{list}");
    let spot = overlays[1]["effect"].as_u64().unwrap() as usize;
    d.click(&format!("capture.overlay.item.{spot}"));
    d.frames(2);
    assert!(d.has("capture.overlay.dim"));
    d.click("capture.overlay.remove");
    d.frames(3);
    assert_eq!(d.exec("capture.overlay.list", json!({"clip": clip}))["overlays"].as_array().unwrap().len(), 1);

    d.click("capture.annotation.add.arrow");
    d.frames(3);
    let annotations = d.exec("capture.annotation.list", json!({"clip": clip}));
    let anns = annotations["annotations"].as_array().unwrap();
    assert_eq!(anns.len(), 1, "{annotations}");
    assert_eq!(anns[0]["kind"], json!("arrow"));
    let id = anns[0]["id"].as_u64().unwrap();
    assert!(d.has(&format!("capture.annotation.item.{id}")));
    assert!(d.has("capture.annotation.start") && d.has("capture.annotation.duration"));
    d.click("capture.frame.add");
    d.frames(3);
    let active = d.app().session.state.active_sequence.unwrap();
    let frames = d.app().session.project.sequence(active).unwrap().video_tracks[0].items[0].effects.iter().filter(|e| e.effect == "capture_frame").count();
    assert_eq!(frames, 1, "the rounded frame button adds Capture Frame");
}

#[test]
fn cursor_tab_empty_state_links_to_capture_settings() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    d.click("capture.tab.cursor");
    d.frames(3);
    assert!(d.has("capture.cursor.empty.advanced"), "the empty Cursor tab links to Cursor effects settings");
    assert!(d.has("capture.cursor.empty.capture"), "the empty Cursor tab links back to Capture settings");
    d.click("capture.cursor.empty.advanced");
    d.frames(3);
    assert!(d.has("capture.settings.gpuCompositing"), "the link opens the Advanced tab");
}

#[test]
fn capture_scene_triggers_accept_application_and_window_title() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    d.click("capture.tab.layer");
    d.frames(3);
    let scene = d.app().session.capture.active_scene().id;
    let title_key = format!("capture.scene.{scene}.trigger.windowTitle");
    assert!(d.has(&title_key), "the trigger editor offers a window title field");
    d.click(&title_key);
    d.ok("ui.type", json!({"text": "Editor"}));
    d.click(&format!("capture.scene.{scene}.trigger.add"));
    d.frames(3);
    let scene = d.app().session.capture.active_scene();
    assert!(
        scene.triggers.iter().any(|t| t.window_title_contains.as_deref() == Some("Editor") && t.app.is_none()),
        "the window-title trigger was added: {:?}",
        scene.triggers
    );
}

#[test]
fn capture_setup_sections_are_collapsible_in_a_logical_order() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    let order = [
        "capture.section.source",
        "capture.section.output",
        "capture.section.audio",
        "capture.section.camera",
        "capture.section.timeline",
        "capture.section.layer",
        "capture.section.cursorEffects",
        "capture.section.encoding",
        "capture.section.assist",
        "capture.section.shortcuts",
        "capture.section.presets",
    ];
    let mut previous = f64::MIN;
    for key in order {
        let rect = d.expect_rect(key);
        assert!(rect[1] > previous, "{key} sits below the previous section: {rect:?}");
        previous = rect[1];
    }
    assert!(d.has("capture.source"), "Source & region starts open");
    assert!(d.has("capture.settings.countdown0"), "Output starts open");
    assert!(d.has("capture.camera"), "Camera starts open");
    assert!(d.has("capture.target.sequence"), "Timeline placement starts open");
    assert!(!d.has("capture.settings.gpuCompositing"), "Encoding starts collapsed");
    assert!(!d.has("capture.presets"), "Capture presets starts collapsed");

    // A section collapses and expands from its header.
    d.click("capture.section.output");
    d.frames(3);
    assert!(!d.has("capture.settings.countdown0"), "collapsing Output hides its controls");
    d.click("capture.section.output");
    d.frames(3);
    assert!(d.has("capture.settings.countdown0"), "expanding Output shows its controls again");

    // The Setup shortcuts open the matching sections; Advanced opens cursor, encoding, assist and shortcuts.
    d.click("capture.tab.advanced");
    d.frames(4);
    for id in ["capture.effects.cursorVisible", "capture.settings.gpuCompositing", "capture.assist.captions", "capture.shortcuts.start"] {
        assert!(d.has(id), "{id} is shown after opening the Advanced group");
    }
    d.click("capture.section.presets");
    d.frames(3);
    assert!(d.has("capture.presets"), "the presets section opens from its header");
}

#[test]
fn capture_review_keeps_the_filmstrip_preview_and_actions_fixed() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.exec("capture.settings", json!({"width": 160, "height": 90, "fps": 15, "quality": 60}));
    d.exec("capture.start", json!({}));
    std::thread::sleep(Duration::from_millis(600));
    d.exec("capture.stop", json!({}));
    d.frames(4);
    // Scrolling the Setup list must not leave the Review accordions scrolled past their fixed header.
    d.click("capture.tab.advanced");
    d.frames(20);
    d.click("capture.tab.take");
    d.frames(4);
    let filmstrip = d.expect_rect("capture.take.filmstrip")[1];
    let preview = d.expect_rect("capture.take.preview")[1];
    let actions_bottom = d.expect_rect("capture.take.trim.apply")[1] + d.expect_rect("capture.take.trim.apply")[3];
    let trim_header = d.expect_rect("capture.review.section.trim")[1];
    assert!(
        trim_header >= actions_bottom - 1.0,
        "Review starts at the top of its own scroll area below the fixed actions: header {trim_header}, actions bottom {actions_bottom}"
    );
    for id in ["capture.take.trim.apply", "capture.exportGif", "capture.thumbnail", "capture.thumbnail.setPoster"] {
        assert!(d.has(id), "the fixed action bar offers {id}");
    }
    assert!(d.has("capture.take.in") && d.has("capture.overlay.add.privacy"), "Trim & take and Overlays & annotations start open");
    assert!(!d.has("capture.layout.save") && !d.has("capture.audio.denoise"), "Layout and Audio start collapsed");

    d.click("capture.review.section.layout");
    d.frames(3);
    assert!(d.has("capture.layout.save"), "the layout accordion opens");
    let after_filmstrip = d.expect_rect("capture.take.filmstrip")[1];
    let after_preview = d.expect_rect("capture.take.preview")[1];
    assert!((after_filmstrip - filmstrip).abs() < 1.0, "the filmstrip stays fixed while the accordions scroll: {filmstrip} vs {after_filmstrip}");
    assert!((after_preview - preview).abs() < 1.0, "the preview stays fixed while the accordions scroll: {preview} vs {after_preview}");

    d.click("capture.review.section.audio");
    d.frames(3);
    assert!(d.has("capture.audio.denoise"), "the audio accordion opens");
    // Collapsing the trim accordion hides its fields but keeps the fixed Apply trim action.
    d.click("capture.review.section.trim");
    d.frames(3);
    assert!(!d.has("capture.take.in"), "collapsing Trim & take hides its fields");
    assert!(d.has("capture.take.trim.apply"), "Apply trim stays in the fixed action bar");
}

#[test]
fn capture_panel_columns_resize_collapse_and_remember() {
    let mut session = Session::default();
    session.prefs.capture.panel.left_width = 300.0;
    session.prefs.capture.panel.inspector_width = 380.0;
    let mut d = Driver::open(session, builder());
    d.ok("ui.set", json!({"workspace": "Capture"}));
    d.frames(4);
    for id in ["capture.left.toggle", "capture.inspector.toggle", "capture.left.splitter", "capture.inspector.splitter"] {
        assert!(d.has(id), "{id} is on screen");
    }
    let state = d.ok("ui.inspect", json!({}));
    assert_eq!(state["ui"]["capture"]["leftWidth"], json!(300.0), "the saved left width is restored");
    assert_eq!(state["ui"]["capture"]["inspectorWidth"], json!(380.0), "the saved inspector width is restored");

    // Dragging the left splitter moves the boundary and saves the width.
    let splitter = d.expect_rect("capture.left.splitter");
    let (x, y) = (splitter[0] + splitter[2] / 2.0, splitter[1] + splitter[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + 100.0, "y": y}, "steps": 8}));
    d.frames(4);
    let moved = d.expect_rect("capture.left.splitter");
    assert!(moved[0] > splitter[0] + 50.0, "the left splitter followed the drag: {} -> {}", splitter[0], moved[0]);
    let state = d.ok("ui.inspect", json!({}));
    let width = state["ui"]["capture"]["leftWidth"].as_f64().expect("left width");
    assert!(width > 350.0, "the dragged left width is remembered: {width}");
    let panel = d.exec("capture.panel", json!({}));
    assert_eq!(panel["leftWidth"].as_f64().unwrap() as f32, width as f32, "the width is saved in preferences");

    // Dragging the inspector splitter left widens the inspector.
    let splitter = d.expect_rect("capture.inspector.splitter");
    let (x, y) = (splitter[0] + splitter[2] / 2.0, splitter[1] + splitter[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x - 80.0, "y": y}, "steps": 8}));
    d.frames(4);
    let state = d.ok("ui.inspect", json!({}));
    assert!(state["ui"]["capture"]["inspectorWidth"].as_f64().unwrap() > 400.0, "the inspector width grew: {state}");

    // Collapsing the left column hides it and its splitter, and the toggle reopens it.
    d.click("capture.left.toggle");
    d.frames(3);
    assert!(!d.has("capture.left.splitter"), "the left splitter hides when the left column is collapsed");
    assert!(!d.has("capture.scene.add"), "the scenes panel hides when the left column is collapsed");
    assert_eq!(d.exec("capture.panel", json!({}))["leftCollapsed"], json!(true));
    d.click("capture.left.toggle");
    d.frames(3);
    assert!(d.has("capture.left.splitter"), "the left column reopens");

    // Collapsing the inspector hides the tabs, keeps the toggle reachable, and reopens them.
    d.click("capture.inspector.toggle");
    d.frames(3);
    assert!(!d.has("capture.tab.capture"), "the inspector tabs hide when the inspector is collapsed");
    assert!(d.has("capture.inspector.toggle"), "the toggle stays reachable to reopen the inspector");
    assert_eq!(d.exec("capture.panel", json!({}))["inspectorCollapsed"], json!(true));
    d.click("capture.inspector.toggle");
    d.frames(3);
    assert!(d.has("capture.tab.capture"), "the inspector reopens");
}
