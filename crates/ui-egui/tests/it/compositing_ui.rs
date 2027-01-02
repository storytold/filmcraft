//! The Compositing workspace: a selected timeline clip becomes a layer composition through the
//! engine's `compositing.*` commands, with layers added, hidden, reordered and removed from the
//! panel.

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
fn the_compositing_workspace_edits_a_clip_as_layers() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert_eq!(d.app().ui.workspace, "Compositing");
    assert!(d.has("panel.Compositing"), "the composition viewer is on screen");
    assert!(d.has("panel.CompositingControls"), "effect controls have their own panel");
    assert!(d.has("panel.CompositingLayers"), "the layer stack has its own panel");
    assert!(d.has("panel.CompositingTimeline"), "the composition timeline is beside the layers");
    assert!(!d.has("panel.Program"), "the editing Program monitor is not needed beside the composition preview");
    assert!(!d.has("panel.Tools") && !d.has("panel.AudioMeters"), "tool rail and audio meters are hidden in the compositing layout");
    assert!(d.has("panel.Project"), "the Project panel stays available on the left");
    assert!(d.has("compositing.ensure"), "an unattached clip offers to enable compositing");
    d.click("compositing.ensure");
    d.frames(4);
    for id in [
        "compositing.preview",
        "compositing.zoom.fit",
        "compositing.zoom.full",
        "compositing.tool.select",
        "compositing.tool.hand",
        "compositing.tool.zoom",
        "compositing.tool.text",
        "compositing.tool.shape",
        "compositing.tool.rotate",
        "compositing.tool.maskrect",
        "compositing.tool.maskellipse",
        "compositing.tool.pen",
        "compositing.view3d",
        "compositing.add.camera",
        "compositing.add.light",
        "compositing.add.null",
        "compositing.view.checker",
        "compositing.view.guides",
        "compositing.view.draft",
        "compositing.playback.back",
        "compositing.playback.play",
        "compositing.playback.forward",
    ] {
        assert!(d.has(id), "{id} is on screen once compositing is enabled");
    }
    let before = d.app().session.playhead();
    d.click("compositing.playback.forward");
    d.frames(2);
    assert!(d.app().session.playhead() > before, "the viewer's step-forward control moves the playhead");
    let status = d.exec("compositing.status", json!({}));
    assert_eq!(status["attached"], json!(true), "{status}");
    assert_eq!(status["layers"].as_array().map(Vec::len), Some(1), "the clip source is the first layer");
    for id in ["compositing.add.solid", "compositing.add.text", "compositing.add.adjustment", "compositing.add.shape", "compositing.remove"] {
        assert!(d.has(id), "{id} is on screen");
    }
    d.click("compositing.add.solid");
    d.frames(3);
    let status = d.exec("compositing.status", json!({}));
    let layers = status["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 2, "a solid is added above the source: {status}");
    let solid = layers[0]["id"].as_u64().unwrap();
    assert_eq!(layers[0]["kind"], json!("solid"));
    assert!(d.has(&format!("compositing.layer.{solid}")), "the new layer row is on screen");
    assert!(d.has("compositing.layer.name"), "the selected layer can be renamed");
    for id in [
        "compositing.layer.blend",
        "compositing.layer.matteKind",
        "compositing.layer.matteLayer",
        "compositing.layer.parent",
        "compositing.layer.inPoint",
        "compositing.layer.outPoint",
        "compositing.layer.startTime",
    ] {
        assert!(d.has(id), "{id} edits the selected layer");
    }
    for id in ["compositing.mask.add.rectangle", "compositing.mask.add.ellipse", "panel.CompositingTimeline"] {
        assert!(d.has(id), "{id} is available in the compositing workspace");
    }
    assert!(d.has("compositing.effect.search") && d.has("compositing.effect.add"), "effects can be added");
    let uid = first_uid(&mut d, solid);
    assert!(d.has(&format!("compositing.prop.{uid}")), "the selected layer's properties are editable");
    // Key opacity at the playhead through the command interface and check it appears on the keyframe strip.
    let opacity_uid = d.exec("compositing.properties", json!({"layer": solid}))["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["path"] == "transform/opacity")
        .and_then(|p| p["uid"].as_u64())
        .expect("opacity uid");
    d.exec("compositing.key.add", json!({"clip": clip.0, "layer": solid, "uid": opacity_uid, "time": 0.0, "value": 100.0}));
    d.frames(4);
    assert!(d.has(&format!("compositing.keyMarker.{opacity_uid}.0")), "the keyframe appears on the keyframe strip");
    check_timeline_interpolation(&mut d, solid, opacity_uid);
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(2);

    d.click("compositing.remove");
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["attached"], json!(false), "removing the document returns the plain clip");
    assert!(d.has("compositing.ensure"));
}

#[test]
fn layer_panel_switches_duplicate_and_remove_layers() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let solid = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().expect("solid layer");
    d.click(&format!("compositing.layer.solo.{solid}"));
    d.frames(2);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["solo"], json!(true), "the solo toggle marks the layer");
    d.click(&format!("compositing.layer.lock.{solid}"));
    d.frames(2);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["locked"], json!(true), "the lock toggle locks the layer");
    d.click(&format!("compositing.layer.duplicate.{solid}"));
    d.frames(3);
    let status = d.exec("compositing.status", json!({}));
    assert_eq!(status["layers"].as_array().map(Vec::len), Some(3), "duplicate adds a copy above the layer: {status}");
    let copy = status["layers"][0]["id"].as_u64().unwrap();
    assert_ne!(copy, solid);
    assert!(status["layers"][0]["name"].as_str().unwrap_or("").ends_with("copy"));
    d.click(&format!("compositing.layer.remove.{copy}"));
    d.frames(3);
    d.click(&format!("compositing.layer.visible.{solid}"));
    d.frames(2);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["visible"], json!(false), "the visibility toggle hides the layer");
    d.click(&format!("compositing.layer.remove.{solid}"));
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"].as_array().map(Vec::len), Some(1), "removing the layer leaves the source");
}

fn check_timeline_interpolation(d: &mut Driver, solid: u64, opacity_uid: u64) {
    assert!(d.has(&format!("compositing.timeline.bar.{solid}")), "the layer bar is on the composition timeline");
    assert!(d.has(&format!("compositing.timeline.key.{opacity_uid}.0")), "the keyframe lane is on the composition timeline");
    d.click(&format!("compositing.timeline.key.{opacity_uid}.0"));
    d.frames(3);
    for id in [
        "compositing.key.interp.linear",
        "compositing.key.interp.hold",
        "compositing.key.interp.ease",
        "compositing.key.curve",
        "compositing.key.inSpeed",
        "compositing.key.inInfluence",
        "compositing.key.outSpeed",
        "compositing.key.outInfluence",
    ] {
        assert!(d.has(id), "{id} edits the selected keyframe interpolation or easing handles");
    }
    d.click("compositing.key.interp.ease");
    d.frames(3);
    let keys = d.exec("compositing.properties", json!({"layer": solid}))["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["uid"] == json!(opacity_uid))
        .unwrap()["keyframes"]
        .clone();
    assert_eq!(keys[0]["eased"], json!(true), "Easy Ease sets the keyframe interpolation: {keys}");
}

fn first_uid(d: &mut Driver, layer: u64) -> u64 {
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    props["properties"].as_array().unwrap().iter().find_map(|p| p["uid"].as_u64()).expect("a property uid")
}

#[test]
fn a_standalone_composition_item_opens_in_the_compositing_workspace() {
    let mut s = Session::default();
    let created = s
        .execute("composition.create", json!({"name": "Title Card", "width": 320, "height": 180, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
        .unwrap();
    let item = created["item"].as_u64().unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert_eq!(d.app().ui.workspace, "Compositing");
    assert!(d.has("panel.Compositing"), "the compositing panel edits the composition item");
    assert!(d.has("compositing.preview"), "the composition preview renders without a clip");
    assert!(d.has("compositing.add.solid") && d.has("compositing.add.text"));
    assert!(!d.has("compositing.ensure"), "a composition item already carries its document");
    let status = d.exec("compositing.status", json!({}));
    assert_eq!(status["composition"], json!(item));
    assert_eq!(status["layers"].as_array().map(Vec::len), Some(1), "the background layer is listed");
    assert!(d.has("composition.duration") && d.has("composition.background"));
    assert!(d.has("compositing.flatten"), "a standalone composition offers Flatten to Media");
    assert!(d.has("composition.settings.open") && d.has("composition.export.open"), "composition settings and export are reachable from the viewer");
    d.click("composition.duration");
    d.frames(2);
    let status = d.exec("compositing.status", json!({}));
    assert!(status["seconds"].as_f64().unwrap() > 2.0, "the duration button extends the composition: {status}");
    d.click("composition.background");
    d.frames(2);
    let status = d.exec("compositing.status", json!({}));
    assert_ne!(status["background"], json!([0, 0, 255, 255]), "the background button changes the canvas colour");
    d.click("compositing.add.solid");
    d.frames(3);
    let status = d.exec("compositing.status", json!({}));
    assert_eq!(status["layers"].as_array().map(Vec::len), Some(2), "a layer is added to the shared composition document: {status}");
    let solid = status["layers"][0]["id"].as_u64().unwrap();
    assert!(d.has(&format!("compositing.layer.{solid}")));
    assert!(d.has("compositing.layer.name"));
    let uid = first_uid(&mut d, solid);
    assert!(d.has(&format!("compositing.prop.{uid}")), "properties of the composition layer are editable");
    // Reloading the workspace with the item active shows the same composition document.
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(2);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"].as_array().map(Vec::len), Some(2));
}

fn wait_for_flatten_job(d: &mut Driver) -> serde_json::Value {
    let start = std::time::Instant::now();
    loop {
        let jobs = d.exec("jobs.list", json!({}));
        let job = jobs.as_array().and_then(|jobs| jobs.last()).expect("a flatten job was started").clone();
        if job["finished"] == json!(true) {
            return job;
        }
        assert!(start.elapsed().as_secs() < 15, "flatten job did not finish: {job}");
        std::thread::sleep(std::time::Duration::from_millis(10));
        d.frames(1);
    }
}

#[test]
fn flatten_button_bakes_a_clip_composition_to_media_in_place() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#FF0000", "seconds": 0.5})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.0})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("compositing.ensure", json!({"clip": clip.0})).unwrap();
    s.execute("compositing.layer.add", json!({"clip": clip.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert!(d.has("compositing.flatten"), "the viewer offers Flatten to Media for a composition clip");
    for id in
        ["compositing.flatten.format", "compositing.flatten.profile", "compositing.flatten.width", "compositing.flatten.height", "compositing.flatten.alpha"]
    {
        assert!(d.has(id), "the flatten options show {id}");
    }
    for id in ["compositing.flatten.start", "compositing.flatten.duration", "compositing.flatten.fps"] {
        assert!(d.has(id), "the flatten options show {id}");
    }
    assert!(!d.has("compositing.flatten.audio"), "clip flatten is video only and hides audio choices");
    d.click("compositing.flatten");
    let job = wait_for_flatten_job(&mut d);
    assert!(job["result"]["error"].is_null(), "{job}");
    assert_eq!(job["flatten"]["clip"], json!(clip.0));
    assert!(!d.app().session.project.compositing.contains_key(&clip), "the clip document is removed");
    let item = d.app().session.active_sequence().unwrap().find_item(clip).unwrap().1.clone();
    let media = d.app().session.project.item(item.item).and_then(|project_item| project_item.as_media()).expect("clip source became media");
    let filmcraft_project::MediaRef::File { path } = &media.media else { panic!("expected rendered media file") };
    let path = path.clone();
    assert!(std::path::Path::new(&path).exists(), "{path}");
    assert!(d.app().ui.status.contains(&format!("{} Flattened", item.name)), "{}", d.app().ui.status);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn flatten_options_choose_h264_and_a_smaller_resolution() {
    let mut s = Session::default();
    let created = s
        .execute("composition.create", json!({"name": "Option Bake", "width": 64, "height": 36, "durationSeconds": 0.25, "fps": 24, "background": "#00FF00"}))
        .unwrap();
    let item = created["item"].as_u64().unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    for id in ["compositing.flatten.start", "compositing.flatten.duration", "compositing.flatten.fps", "compositing.flatten.audio"] {
        assert!(d.has(id), "the flatten options show {id}");
    }
    d.click("compositing.flatten.format");
    d.click("compositing.flatten.format.option.h264");
    d.frames(2);
    d.click("compositing.flatten.width");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "32"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.click("compositing.flatten.height");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "18"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(2);
    d.click("compositing.flatten");
    let job = wait_for_flatten_job(&mut d);
    assert!(job["result"]["error"].is_null(), "{job}");
    assert_eq!(job["flatten"]["format"], json!("h264"));
    assert_eq!(job["flatten"]["width"], json!(32));
    assert_eq!(job["flatten"]["height"], json!(18));
    assert_eq!(job["flatten"]["alpha"], json!(false));
    let project_item = d.app().session.project.item(filmcraft_project::ItemId(item)).expect("flattened item").clone();
    let media = project_item.as_media().expect("composition became media");
    assert_eq!(media.info.video.as_ref().map(|v| (v.width, v.height)), Some((32, 18)));
    let filmcraft_project::MediaRef::File { path } = &media.media else { panic!("expected rendered media file") };
    assert!(path.ends_with(".mp4"), "{path}");
    let path = path.clone();
    assert!(std::path::Path::new(&path).exists(), "{path}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn flatten_options_choose_range_frame_rate_and_audio() {
    let mut s = Session::default();
    let created = s
        .execute(
            "composition.create",
            json!({"name": "Range Options", "width": 64, "height": 36, "durationSeconds": 0.5, "fps": 24, "background": "#00FF00", "audio": true}),
        )
        .unwrap();
    let item = created["item"].as_u64().unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    for (id, value) in [("compositing.flatten.start", "0.125"), ("compositing.flatten.duration", "0.25"), ("compositing.flatten.fps", "12")] {
        d.click(id);
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.ok("ui.type", json!({"text": value}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(1);
    }
    d.click("compositing.flatten.audio");
    d.click("compositing.flatten.audio.option.none");
    d.frames(1);
    d.click("compositing.flatten");
    let job = wait_for_flatten_job(&mut d);
    assert!(job["result"]["error"].is_null(), "{job}");
    assert!((job["flatten"]["rangeStartSeconds"].as_f64().unwrap() - 0.125).abs() < 1e-6, "{job}");
    assert!((job["flatten"]["seconds"].as_f64().unwrap() - 0.25).abs() < 1e-6, "{job}");
    assert!((job["flatten"]["fps"].as_f64().unwrap() - 12.0).abs() < 1e-6, "{job}");
    assert_eq!(job["flatten"]["audio"], json!(false));
    assert_eq!(job["flatten"]["audioTracks"], json!([]));
    let project_item = d.app().session.project.item(filmcraft_project::ItemId(item)).expect("flattened item").clone();
    let media = project_item.as_media().expect("composition became media");
    assert!(media.info.duration >= filmcraft_time::Tick::from_seconds_f64(0.25));
    let filmcraft_project::MediaRef::File { path } = &media.media else { panic!("expected rendered media file") };
    let path = path.clone();
    assert!(std::path::Path::new(&path).exists(), "{path}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn flatten_options_bake_linked_audio_of_a_clip_composition() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
    let outer = s.state.active_sequence.unwrap();
    let matte = s.execute("file.newColorMatte", json!({"width": 64, "height": 36, "color": "#FF0000", "seconds": 1.0})).unwrap()["item"].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": matte, "track": "V1", "seconds": 0.0})).unwrap();
    let wav_path = dir.path().join("tone.wav");
    let samples: Vec<f32> = (0..24_000).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.1).collect();
    std::fs::write(&wav_path, filmcraft_media::wav::write_wav16(&samples, 1, 48_000)).unwrap();
    let audio_item = s.execute("file.import", json!({"paths": [wav_path.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
    s.execute("timeline.place", json!({"item": audio_item, "track": "A1", "seconds": 0.0})).unwrap();
    let (vclip, aclip) = {
        let seq = s.project.sequence(outer).unwrap();
        (seq.video_tracks[0].items[0].id, seq.audio_tracks[0].items[0].id)
    };
    s.execute("timeline.select", json!({"clips": [vclip.0, aclip.0]})).unwrap();
    s.execute("clip.link", json!({"clips": [vclip.0, aclip.0]})).unwrap();
    s.execute("timeline.select", json!({"clips": [vclip.0]})).unwrap();
    s.execute("compositing.ensure", json!({"clip": vclip.0})).unwrap();
    s.execute("compositing.layer.add", json!({"clip": vclip.0, "kind": "solid", "color": [0.0, 0.0, 1.0, 1.0], "size": 0.5})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert!(d.has("compositing.flatten.audio"), "linked audio makes the audio choice available on a clip");
    d.click("compositing.flatten");
    let job = wait_for_flatten_job(&mut d);
    assert!(job["result"]["error"].is_null(), "{job}");
    assert_eq!(job["flatten"]["audio"], json!(true));
    assert_eq!(job["flatten"]["audioTracks"], json!([1]));
    let media_item = filmcraft_project::ItemId(job["flatten"]["media"].as_u64().unwrap());
    let (audio_streams, path) = {
        let project = &d.app().session.project;
        let media = project.item(media_item).and_then(|item| item.as_media()).expect("baked clip media");
        let filmcraft_project::MediaRef::File { path } = &media.media else { panic!("expected rendered media file") };
        (media.info.audio_streams.len(), path.clone())
    };
    assert!(audio_streams > 0, "the baked clip carries its linked audio");
    let linked_item = d.app().session.project.sequence(outer).unwrap().find_item(aclip).unwrap().1.item;
    assert_eq!(linked_item, media_item);
    assert!(std::path::Path::new(&path).exists(), "{path}");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flatten_button_bakes_a_composition_to_media_in_place() {
    let mut s = Session::default();
    let created = s
        .execute("composition.create", json!({"name": "Flat Test", "width": 64, "height": 36, "durationSeconds": 0.25, "fps": 24, "background": "#00FF00"}))
        .unwrap();
    let item = created["item"].as_u64().unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert!(d.has("compositing.flatten"), "the viewer offers Flatten to Media");
    d.click("compositing.flatten");
    let job = wait_for_flatten_job(&mut d);
    assert!(job["result"]["error"].is_null(), "{job}");
    assert_eq!(job["flatten"]["item"], json!(item));
    let project_item = d.app().session.project.item(filmcraft_project::ItemId(item)).expect("the item stays in place").clone();
    let media = project_item.as_media().unwrap_or_else(|| panic!("the composition item became media: {}", d.app().ui.status));
    assert!(d.app().session.project.sequence(filmcraft_project::ItemId(item)).is_none());
    let filmcraft_project::MediaRef::File { path } = &media.media else { panic!("expected rendered media file") };
    let path = path.clone();
    assert!(std::path::Path::new(&path).exists(), "{path}");
    assert!(d.app().ui.status.contains("Flat Test Flattened"), "{}", d.app().ui.status);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn project_panel_new_item_composition_creates_and_opens_a_composition() {
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("project.button.new-item");
    d.wait_for("project.newItem.composition.create");
    d.click("project.newItem.composition.create");
    d.frames(3);
    for id in [
        "composition.name",
        "composition.width",
        "composition.height",
        "composition.durationSeconds",
        "composition.background",
        "composition.audio",
        "composition.ok",
    ] {
        assert!(d.has(id), "{id} is on the New Composition form");
    }
    d.ok(
        "ui.dialog.set",
        json!({"dialog": "top", "fields": [
            {"field": "name", "value": "Carton"},
            {"field": "width", "value": 320},
            {"field": "height", "value": 180},
            {"field": "durationSeconds", "value": 3.0},
            {"field": "audio", "value": true}
        ]}),
    );
    d.click("composition.ok");
    d.frames(5);
    let (id, item) = d.app().session.project.items.values().find(|i| i.name == "Carton").map(|i| (i.id, i.kind.clone())).expect("the new composition item");
    let seq = d.app().session.project.sequence(id).expect("composition is a sequence item");
    assert_eq!((seq.settings.width, seq.settings.height), (320, 180));
    let comp = seq.composition.as_ref().expect("composition document attached");
    assert_eq!(comp.duration, filmcraft_time::Tick::from_seconds_f64(3.0));
    assert_eq!(seq.audio_tracks.len(), 1, "the audio option adds the composition audio track");
    assert!(matches!(item, filmcraft_project::ItemKind::Sequence(_)));
    assert_eq!(d.app().session.state.active_sequence, Some(id), "the new composition opens in its dedicated timeline");
    assert!(d.has("compositing.preview") && d.has("compositing.add.solid"), "the Compositing panel edits the new composition");
    assert_eq!(d.exec("compositing.status", json!({}))["composition"], json!(id.0));
}

#[test]
fn effect_browser_filters_and_adds_effects_to_the_selected_layer() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let status = d.exec("compositing.status", json!({}));
    let solid = status["layers"][0]["id"].as_u64().expect("selected solid");
    assert_eq!(status["layers"][0]["effects"].as_array().map(Vec::len), Some(0));

    // The Composition Effects browser lives in a left tab; activate it, filter by name and add.
    d.ok("ui.panel.show", json!({"panel": "CompositingEffects"}));
    d.frames(3);
    assert!(d.has("compositing.effects.search"), "the effect browser has a search field");
    assert!(d.has("compositing.effects.category"), "the effect browser filters by category");
    assert!(d.has("compositing.effects.target"), "the browser names the layer it adds to");
    d.click("compositing.effects.search");
    d.ok("ui.type", json!({"text": "Gaussian Blur"}));
    d.frames(4);
    let found = d.ids("compositing.effect.item.");
    assert!(found.iter().any(|id| id == "compositing.effect.item.ec.blur.gaussian"), "the browser finds Gaussian Blur: {found:?}");
    d.click("compositing.effect.item.ec.blur.gaussian");
    d.frames(4);
    let status = d.exec("compositing.status", json!({}));
    let effects = status["layers"][0]["effects"].as_array().cloned().unwrap_or_default();
    assert_eq!(effects.len(), 1, "the browser adds the effect to the selected layer: {status}");
    assert_eq!(effects[0]["id"], json!("ec.blur.gaussian"));
    let uid = effects[0]["uid"].as_u64().unwrap();

    // The controls panel shows one section per effect with enable/reset/move/remove actions.
    for id in [
        format!("compositing.effect.{uid}"),
        format!("compositing.effect.enabled.{uid}"),
        format!("compositing.effect.reset.{uid}"),
        format!("compositing.effect.up.{uid}"),
        format!("compositing.effect.down.{uid}"),
        format!("compositing.effect.remove.{uid}"),
    ] {
        assert!(d.has(&id), "{id} is on screen in the effect controls");
    }
    d.click(&format!("compositing.effect.enabled.{uid}"));
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["effects"][0]["enabled"], json!(false), "the enabled switch disables the effect");

    // Key a parameter, then Reset removes its animation and restores defaults.
    let props = d.exec("compositing.properties", json!({"layer": solid}));
    let blur_prop = props["properties"].as_array().unwrap().iter().find(|p| p["effectUid"] == json!(uid)).unwrap();
    let prop_uid = blur_prop["uid"].as_u64().unwrap();
    let default_value = blur_prop["value"].clone();
    d.exec("compositing.prop.set", json!({"clip": clip.0, "layer": solid, "uid": prop_uid, "value": 42.0}));
    d.exec("compositing.key.add", json!({"clip": clip.0, "layer": solid, "uid": prop_uid, "time": 0.0, "value": 42.0}));
    d.frames(3);
    d.click(&format!("compositing.effect.reset.{uid}"));
    d.frames(4);
    let status = d.exec("compositing.status", json!({}));
    assert_eq!(status["layers"][0]["effects"][0]["uid"], json!(uid), "reset keeps the effect instance uid");
    let after = d.exec("compositing.properties", json!({"layer": solid}));
    let reset_prop = after["properties"].as_array().unwrap().iter().find(|p| p["effectUid"] == json!(uid)).unwrap();
    assert_eq!(reset_prop["animated"], json!(false), "reset clears the effect's keyframes");
    assert_ne!(reset_prop["value"], json!(42.0), "reset restores the default value (was {default_value})");
    d.click(&format!("compositing.effect.remove.{uid}"));
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["effects"].as_array().map(Vec::len), Some(0));
}

#[test]
fn masks_are_added_and_edited_in_the_controls_panel() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    d.click("compositing.mask.add.rectangle");
    d.frames(4);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    let masks = d.exec("compositing.mask.list", json!({"layer": layer}));
    let list = masks["masks"].as_array().cloned().unwrap_or_default();
    assert_eq!(list.len(), 1, "the panel adds a rectangle mask: {masks}");
    let uid = list[0]["uid"].as_u64().unwrap();
    assert_eq!(list[0]["vertices"].as_array().map(Vec::len), Some(4));
    for id in [
        format!("compositing.mask.{uid}"),
        format!("compositing.mask.enabled.{uid}"),
        format!("compositing.mask.remove.{uid}"),
        "compositing.mask.mode".to_string(),
        "compositing.mask.inverted".to_string(),
        "compositing.mask.feather.x".to_string(),
        "compositing.mask.vertex.0.x".to_string(),
        "compositing.mask.vertex.0.y".to_string(),
        "compositing.mask.vertex.0.in.x".to_string(),
        "compositing.mask.vertex.0.out.x".to_string(),
        "compositing.mask.feather.add".to_string(),
    ] {
        assert!(d.has(&id), "{id} is on screen for the selected mask");
    }
    d.click("compositing.mask.add.ellipse");
    d.frames(4);
    let count = d.exec("compositing.mask.list", json!({"layer": layer}));
    assert_eq!(count["masks"].as_array().map(Vec::len), Some(2), "the ellipse mask is added");
}

#[test]
fn mask_tangent_handles_drag_on_the_canvas_and_nudge_with_keys() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.exec(
        "compositing.mask.add",
        json!({
            "layer": layer,
            "kind": "path",
            "vertices": [[60.0, 40.0], [160.0, 40.0], [110.0, 140.0]],
            "outTangents": [[0.0, 0.0], [50.0, 30.0], [0.0, 0.0]],
        }),
    );
    d.frames(4);
    let handle_id = "compositing.mask.tangent.1.out";
    assert!(d.has(handle_id), "the selected mask's out tangent handle is exposed on the canvas");
    let rect = d.element(handle_id).expect("tangent handle rect");
    let center = (f64::from(rect[0]) + f64::from(rect[2]) / 2.0, f64::from(rect[1]) + f64::from(rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": center.0, "y": center.1}, "to": {"x": center.0 + 36.0, "y": center.1 + 20.0}, "steps": 6}));
    d.frames(4);
    let mask = |d: &mut Driver| -> serde_json::Value { d.exec("compositing.mask.list", json!({"layer": layer}))["masks"][0].clone() };
    let dragged = mask(&mut d);
    let out = dragged["outTangents"][1].as_array().unwrap();
    assert!(out[0].as_f64().unwrap() > 50.0, "dragging moved the out tangent x: {dragged}");
    assert!(out[1].as_f64().unwrap() > 30.0, "dragging moved the out tangent y: {dragged}");
    assert_eq!(dragged["vertices"][1], json!([160.0, 40.0]), "the vertex stays put while its handle moves");
    let x_before = out[0].as_f64().unwrap();
    let y_before = out[1].as_f64().unwrap();
    d.ok("ui.key", json!({"key": "ArrowRight"}));
    d.frames(4);
    let nudged = mask(&mut d);
    let out = nudged["outTangents"][1].as_array().unwrap();
    assert!(out[0].as_f64().unwrap() > x_before, "ArrowRight nudges the selected tangent handle: {nudged}");
    assert!((out[1].as_f64().unwrap() - y_before).abs() < 1e-6, "the nudge stays on one axis");
}

#[test]
fn mask_feather_handle_drags_radius_and_nudges_with_keys() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.exec(
        "compositing.mask.add",
        json!({
            "layer": layer,
            "kind": "path",
            "vertices": [[60.0, 40.0], [160.0, 40.0], [160.0, 140.0], [60.0, 140.0]],
            "featherPoints": [{"segment": 0, "t": 0.5, "radius": 20.0, "tension": 0.0}],
        }),
    );
    d.frames(4);
    let handle_id = "compositing.mask.feather.0.handle";
    let point_id = "compositing.mask.feather.0.point";
    assert!(d.has(handle_id), "the feather radius handle is exposed on the canvas");
    assert!(d.has(point_id), "the feather path point is exposed on the canvas");
    let rect = d.element(handle_id).expect("feather handle rect");
    let center = (f64::from(rect[0]) + f64::from(rect[2]) / 2.0, f64::from(rect[1]) + f64::from(rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": center.0, "y": center.1}, "to": {"x": center.0, "y": center.1 - 24.0}, "steps": 6}));
    d.frames(4);
    let feather = |d: &mut Driver| -> serde_json::Value { d.exec("compositing.mask.list", json!({"layer": layer}))["masks"][0]["featherPoints"][0].clone() };
    let dragged = feather(&mut d);
    assert!(dragged["radius"].as_f64().unwrap() > 20.0, "dragging the handle widened the feather: {dragged}");
    assert_eq!(dragged["segment"], json!(0));
    assert!((dragged["t"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    let radius_before = dragged["radius"].as_f64().unwrap();
    d.ok("ui.key", json!({"key": "ArrowRight"}));
    d.frames(4);
    let nudged = feather(&mut d);
    assert!(nudged["radius"].as_f64().unwrap() > radius_before, "ArrowRight grows the selected feather radius: {nudged}");
}

#[test]
fn compositing_property_expressions_are_editable_and_cleared() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap().clone();
    let uid = opacity["uid"].as_u64().unwrap();
    let key = format!("compositing.expr.{uid}");
    assert!(d.has(&key), "animatable properties show their expression field");
    d.click(&key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "value + time * 50"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    let edited = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = edited["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
    assert_eq!(opacity["expression"], json!("value + time * 50"));
    d.click(&key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    let cleared = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = cleared["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap();
    assert!(opacity["expression"].is_null(), "an empty expression clears it: {opacity}");
}

#[test]
fn expression_field_completes_and_applies_presets() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap().clone();
    let uid = opacity["uid"].as_u64().unwrap();
    let key = format!("compositing.expr.{uid}");
    assert!(d.has(&key), "animatable properties show their expression field");
    assert!(d.has(&format!("{key}.preset")), "the expression field offers presets");
    d.click(&format!("{key}.preset"));
    d.click(&format!("{key}.preset.option.oscillate"));
    d.frames(4);
    let preset = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = preset["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap();
    assert_eq!(opacity["expression"], json!("value + sin(time * 2) * 10"));
    d.click(&key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "si"}));
    d.frames(3);
    d.ok("ui.key", json!({"key": "Tab"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "value)"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    let completed = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = completed["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap();
    assert_eq!(opacity["expression"], json!("sin(value)"), "completion inserts the function call: {}", d.app().ui.status);
}

#[test]
fn graph_editor_drags_easing_handles_selects_keys_and_copies_them() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.exec("compositing.prop.set", json!({"layer": layer, "path": "transform/opacity", "value": 100.0}));
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let opacity = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap().clone();
    let uid = opacity["uid"].as_u64().unwrap();
    d.exec("compositing.key.add", json!({"layer": layer, "uid": uid, "time": 0.0, "value": 100.0}));
    d.exec("compositing.key.add", json!({"layer": layer, "uid": uid, "time": 0.5, "value": 0.0}));
    d.exec("compositing.key.interp", json!({"layer": layer, "uid": uid, "time": 0.0, "interpolation": "ease"}));
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let times: Vec<i64> = props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["time"].as_i64().unwrap())
        .collect();
    assert_eq!(times.len(), 2);
    assert!(d.has("compositing.graph"), "the graph editor is shown for the active animated property");
    let key0 = format!("compositing.graph.key.{uid}.{}", times[0]);
    let key1 = format!("compositing.graph.key.{uid}.{}", times[1]);
    let handle = format!("compositing.graph.handle.out.{uid}.{}", times[0]);
    assert!(d.has(&key0) && d.has(&key1) && d.has(&handle), "graph keys and Bezier handles are exposed");
    let rect = d.element(&handle).expect("handle rect");
    let center = (f64::from(rect[0]) + f64::from(rect[2]) / 2.0, f64::from(rect[1]) + f64::from(rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": center.0, "y": center.1}, "to": {"x": center.0 + 24.0, "y": center.1 + 18.0}, "steps": 6}));
    d.frames(4);
    let edited = d.exec("compositing.properties", json!({"layer": layer}));
    let key0_after = edited["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"][0].clone();
    let out_ease = &key0_after["outEase"][0];
    assert!(
        out_ease["influence"].as_f64().unwrap() != 1.0 / 3.0 || out_ease["speed"].as_f64().unwrap() != 0.0,
        "dragging the handle changed the ease: {key0_after}"
    );
    d.ok("ui.click", json!({"id": key0}));
    d.ok("ui.click", json!({"id": key1, "shift": true}));
    d.frames(2);
    d.click("compositing.key.copy");
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.frames(2);
    d.click("compositing.key.paste");
    d.frames(4);
    let after = d.exec("compositing.properties", json!({"layer": layer}));
    let keys = after["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["time"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(keys.len(), 4, "two selected keys pasted at the playhead: {keys:?}");
    assert!(keys.contains(&254_016_000_000), "the first copied key pasted at 1 s: {keys:?}");
    assert!(keys.contains(&381_024_000_000), "the second copied key kept its relative offset: {keys:?}");
}

#[test]
fn graph_editor_marquee_moves_and_deletes_selected_keys() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
    d.exec("compositing.prop.set", json!({"layer": layer, "uid": uid, "value": 100.0}));
    d.exec("compositing.key.add", json!({"layer": layer, "uid": uid, "time": 0.0, "value": 100.0}));
    d.exec("compositing.key.add", json!({"layer": layer, "uid": uid, "time": 0.5, "value": 0.0}));
    d.frames(4);
    let graph = d.element("compositing.graph").expect("graph rect");
    let (gx, gy, gw, gh) = (f64::from(graph[0]), f64::from(graph[1]), f64::from(graph[2]), f64::from(graph[3]));
    d.ok("ui.drag", json!({"from": {"x": gx + 4.0, "y": gy + gh - 4.0}, "to": {"x": gx + gw - 24.0, "y": gy + 4.0}, "steps": 8}));
    d.frames(3);
    let before = d.exec("compositing.properties", json!({"layer": layer}));
    let before_times: Vec<i64> = before["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["time"].as_i64().unwrap())
        .collect();
    let key0 = before_times[0];
    let key_id = format!("compositing.graph.key.{uid}.{key0}");
    let key_rect = d.element(&key_id).expect("graph key rect");
    let (kx, ky) = (f64::from(key_rect[0]) + f64::from(key_rect[2]) / 2.0, f64::from(key_rect[1]) + f64::from(key_rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": kx, "y": ky}, "to": {"x": kx + 36.0, "y": ky}, "steps": 6}));
    d.frames(4);
    let moved = d.exec("compositing.properties", json!({"layer": layer}));
    let times: Vec<i64> = moved["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["time"].as_i64().unwrap())
        .collect();
    assert_eq!(times.len(), 2, "both selected keys remain after moving: {times:?}");
    assert!(
        times[0] > before_times[0] && times[1] > before_times[1],
        "the marquee selection moved together: {times:?} before {before_times:?} status {}",
        d.app().ui.status
    );
    assert_eq!(times[1] - times[0], before_times[1] - before_times[0], "the keys kept their spacing: {times:?}");
    d.click("compositing.key.delete");
    d.frames(4);
    let deleted = d.exec("compositing.properties", json!({"layer": layer}));
    let remaining = deleted["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["keyframes"].as_array().unwrap().len();
    assert_eq!(remaining, 0, "the selected keys were deleted together");
}

#[test]
fn compositing_mask_tracking_controls_run_over_the_clip() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 64, "height": 36, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 0.5})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.exec("compositing.mask.add", json!({"layer": layer, "kind": "path", "vertices": [[8.0, 8.0], [40.0, 8.0], [24.0, 28.0]]}));
    d.frames(4);
    for id in [
        "compositing.mask.track.start",
        "compositing.mask.track.end",
        "compositing.mask.track.method",
        "compositing.mask.track",
        "compositing.mask.track.backward",
    ] {
        assert!(d.has(id), "the selected compositing mask shows {id}");
    }
    d.click("compositing.mask.track.method");
    d.click("compositing.mask.track.method.option.positionRotation");
    d.frames(2);
    for (id, value) in [("compositing.mask.track.start", "0"), ("compositing.mask.track.end", "0.1")] {
        d.click(id);
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.ok("ui.type", json!({"text": value}));
        d.ok("ui.key", json!({"key": "Enter"}));
        d.frames(1);
    }
    d.click("compositing.mask.track");
    let job = wait_for_flatten_job(&mut d);
    assert_eq!(job["finished"], json!(true));
    let listed = d.exec("compositing.mask.list", json!({"layer": layer}));
    assert!(listed["masks"][0]["pathKeys"].as_u64().unwrap() >= 1, "the tracked range writes mask path keys: {listed}");
    assert!(d.app().session.compositing_mask_jobs.is_empty(), "the finished tracking job settles");
}

#[test]
fn graph_editor_edits_spatial_tangents_time_remap_markers_and_work_area() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.exec("compositing.key.add", json!({"layer": layer, "path": "transform/position", "time": 0.0, "value": [10.0, 10.0]}));
    d.exec("compositing.key.add", json!({"layer": layer, "path": "transform/position", "time": 0.5, "value": [50.0, 10.0]}));
    d.exec("compositing.key.add", json!({"layer": layer, "path": "transform/position", "time": 1.0, "value": [50.0, 50.0]}));
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let position = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/position").unwrap().clone();
    let pos_uid = position["uid"].as_u64().unwrap();
    assert_eq!(position["spatial"], json!(true));
    assert!(d.has("compositing.graph.path"), "spatial properties show their motion path");
    for id in [
        "compositing.key.autoBezier",
        "compositing.key.continuous",
        "compositing.key.roving",
        "compositing.key.spatialInX",
        "compositing.key.spatialInY",
        "compositing.key.spatialOutX",
        "compositing.key.spatialOutY",
    ] {
        assert!(d.has(id), "the selected spatial keyframe exposes keyboard field {id}");
    }
    d.click("compositing.key.spatialOutX");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "18.5"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    let keyboard = d.exec("compositing.properties", json!({"layer": layer}));
    let key0 = keyboard["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0].clone();
    assert!((key0["spatialOut"][0].as_f64().unwrap() - 18.5).abs() < 1e-6, "the keyboard field edits the spatial tangent: {key0}");
    assert_eq!(key0["spatialAuto"], json!(false));
    d.click("compositing.key.autoBezier");
    d.frames(3);
    d.click("compositing.key.continuous");
    d.frames(3);
    let options = d.exec("compositing.properties", json!({"layer": layer}));
    let key0 = options["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0].clone();
    assert_eq!(key0["autoBezier"], json!(true), "the Auto Bezier checkbox toggles the key option: {key0}");
    assert_eq!(key0["continuous"], json!(true), "the Continuous checkbox toggles the key option: {key0}");
    let spatial_handle = format!("compositing.graph.spatial.out.{pos_uid}.0");
    assert!(d.has(&spatial_handle), "the selected spatial key exposes its tangent handles");
    let rect = d.element(&spatial_handle).expect("spatial handle rect");
    let center = (f64::from(rect[0]) + f64::from(rect[2]) / 2.0, f64::from(rect[1]) + f64::from(rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": center.0, "y": center.1}, "to": {"x": center.0, "y": center.1 + 24.0}, "steps": 6}));
    d.frames(4);
    let edited = d.exec("compositing.properties", json!({"layer": layer}));
    let key0 = edited["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(pos_uid)).unwrap()["keyframes"][0].clone();
    assert_eq!(key0["spatialAuto"], json!(false), "dragging a motion-path handle sets manual tangents: {key0}");
    assert!(key0["spatialOut"][1].as_f64().unwrap().abs() > 0.01, "the dragged tangent gained a vertical component: {key0}");

    assert!(d.has("compositing.timeRemap.enable"), "time remap can be enabled from the keyframe editor");
    d.click("compositing.timeRemap.enable");
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    assert!(props["properties"].as_array().unwrap().iter().any(|p| p["path"] == "timeRemap"));
    d.click("compositing.timeRemap.animate");
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let remap = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "timeRemap").unwrap().clone();
    assert_eq!(remap["animated"], json!(true));
    assert_eq!(remap["keyframes"].as_array().map(Vec::len), Some(2), "animate writes two linear keys: {remap}");
    assert!(d.has("compositing.graph"), "the graph editor shows the animated time remap");
    d.click("compositing.timeRemap.freeze");
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let remap = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "timeRemap").unwrap().clone();
    assert_eq!(remap["animated"], json!(false), "freeze collapses time remap to a held frame: {remap}");
    d.click("compositing.timeRemap.disable");
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    assert!(!props["properties"].as_array().unwrap().iter().any(|p| p["path"] == "timeRemap"));

    d.click("compositing.marker.add");
    d.frames(4);
    let layers = d.exec("compositing.status", json!({}))["layers"].clone();
    let markers = layers.as_array().unwrap().iter().find(|l| l["id"] == json!(layer)).unwrap()["markers"].as_array().unwrap().clone();
    assert_eq!(markers.len(), 1, "the graph editor adds a layer marker at the playhead");
    let marker_id = "compositing.graph.marker.0";
    assert!(d.has(marker_id), "the layer marker is drawn in the graph editor");
    let rect = d.element(marker_id).expect("marker rect");
    let center = (f64::from(rect[0]) + f64::from(rect[2]) / 2.0, f64::from(rect[1]) + f64::from(rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": center.0, "y": center.1}, "to": {"x": center.0 + 42.0, "y": center.1}, "steps": 6}));
    d.frames(4);
    let layers = d.exec("compositing.status", json!({}))["layers"].clone();
    let markers = layers.as_array().unwrap().iter().find(|l| l["id"] == json!(layer)).unwrap()["markers"].as_array().unwrap().clone();
    assert!(markers[0]["time"].as_i64().unwrap() > 0, "dragging moved the marker later: {markers:?}");
    d.click(marker_id);
    d.frames(2);
    d.click("compositing.marker.remove");
    d.frames(4);
    let layers = d.exec("compositing.status", json!({}))["layers"].clone();
    let markers = layers.as_array().unwrap().iter().find(|l| l["id"] == json!(layer)).unwrap()["markers"].as_array().unwrap().clone();
    assert!(markers.is_empty(), "Remove marker deletes the selected layer marker: {markers:?}");
    d.click("compositing.compMarker.add");
    d.frames(4);
    assert!(d.has("compositing.graph.compMarker.0"), "composition markers are drawn separately in the graph editor");
    d.click("compositing.compMarker.remove");
    d.frames(4);
    assert!(!d.has("compositing.graph.compMarker.0"), "Remove comp marker deletes the selected composition marker");

    d.exec("playhead.set", json!({"seconds": 0.25}));
    d.frames(2);
    d.click("compositing.workArea.start");
    d.exec("playhead.set", json!({"seconds": 0.5}));
    d.frames(2);
    d.click("compositing.workArea.end");
    d.frames(4);
    let status = d.exec("compositing.status", json!({}));
    assert!((status["workAreaStartSeconds"].as_f64().unwrap() - 0.25).abs() < 0.01, "{status}");
    assert!((status["workAreaEndSeconds"].as_f64().unwrap() - 0.5).abs() < 0.01, "{status}");
    assert!(d.has("compositing.graph.workArea.start") && d.has("compositing.graph.workArea.end"), "the graph editor exposes work-area handles");
    let end_rect = d.element("compositing.graph.workArea.end").expect("work-area end handle");
    let end_center = (f64::from(end_rect[0]) + f64::from(end_rect[2]) / 2.0, f64::from(end_rect[1]) + f64::from(end_rect[3]) / 2.0);
    d.ok("ui.drag", json!({"from": {"x": end_center.0, "y": end_center.1}, "to": {"x": end_center.0 + 24.0, "y": end_center.1}, "steps": 6}));
    d.frames(4);
    let status = d.exec("compositing.status", json!({}));
    assert!(status["workAreaEndSeconds"].as_f64().unwrap() > 0.5, "dragging the graph work-area handle extends the work area: {status}");
}

#[test]
fn expression_field_validates_live_and_saves_project_presets() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let layer = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    let uid = props["properties"].as_array().unwrap().iter().find(|p| p["path"] == "transform/opacity").unwrap()["uid"].as_u64().unwrap();
    let key = format!("compositing.expr.{uid}");
    let status_key = format!("{key}.status");
    let status_label = |d: &mut Driver| -> String {
        d.elements(&status_key)
            .into_iter()
            .find(|element| element["id"] == json!(status_key))
            .and_then(|element| element["label"].as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    d.click(&key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "value +"}));
    d.frames(3);
    let error = status_label(&mut d).to_lowercase();
    assert!(error.contains("error") || error.contains("erreur"), "typing an invalid expression shows a live error: {error}");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "value + time * 100"}));
    d.frames(3);
    let richer = status_label(&mut d);
    assert!(richer.contains("…") && richer.contains("300"), "the live preview reports the evaluated range over the clip: {richer}");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "value * 2"}));
    d.frames(3);
    let preview = status_label(&mut d);
    assert!(preview.to_lowercase().contains("preview") || preview.to_lowercase().contains("aperçu"), "a valid draft shows a live preview: {preview}");
    assert!(preview.contains("200"), "the preview evaluates the draft against the property: {preview}");
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    assert_eq!(props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["expression"], json!("value * 2"));
    let name_key = format!("{key}.preset.name");
    assert!(d.has(&name_key), "a property with an expression can save a project preset");
    d.click(&name_key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Double"}));
    d.click(&format!("{key}.preset.save"));
    d.frames(4);
    let saved = d.app().session.project.expression_presets.clone();
    assert_eq!(saved.len(), 1, "the preset is stored with the project");
    assert_eq!((saved[0].name.as_str(), saved[0].expression.as_str()), ("Double", "value * 2"));
    let listed = d.exec("compositing.expression.presets", json!({}));
    assert!(listed["custom"].as_array().unwrap().iter().any(|preset| preset["name"] == json!("Double")));
    d.click(&format!("{key}.clear"));
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    assert!(props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["expression"].is_null());
    d.exec("compositing.expressionPreset.add", json!({"layer": layer, "uid": uid, "name": "Second", "expression": "value + 10"}));
    d.frames(4);
    d.click(&format!("{key}.preset"));
    d.click(&format!("{key}.preset.option.custom.0"));
    d.frames(4);
    let props = d.exec("compositing.properties", json!({"layer": layer}));
    assert_eq!(
        props["properties"].as_array().unwrap().iter().find(|p| p["uid"] == json!(uid)).unwrap()["expression"],
        json!("value * 2"),
        "the saved project preset applies from the picker"
    );
    d.click(&name_key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Renamed"}));
    d.click(&format!("{key}.preset.rename"));
    d.frames(4);
    assert_eq!(
        d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(),
        vec!["Renamed", "Second"],
        "Rename preset renames the selected project preset"
    );
    d.click(&format!("{key}.preset.down"));
    d.frames(4);
    assert_eq!(
        d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(),
        vec!["Second", "Renamed"],
        "Preset down reorders the project presets"
    );
    d.click(&format!("{key}.preset.up"));
    d.frames(4);
    assert_eq!(
        d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(),
        vec!["Renamed", "Second"],
        "Preset up reorders the project presets"
    );
    d.click(&format!("{key}.preset.copy"));
    d.frames(2);
    d.click(&format!("{key}.preset.remove"));
    d.frames(4);
    assert_eq!(
        d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(),
        vec!["Second"],
        "Remove preset deletes the selected project preset"
    );
    d.click(&format!("{key}.preset.paste"));
    d.frames(4);
    assert_eq!(
        d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(),
        vec!["Second", "Renamed"],
        "Paste presets imports the copied preset"
    );
    d.click(&name_key);
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "Second"}));
    d.click(&format!("{key}.preset.remove"));
    d.frames(4);
    assert_eq!(d.app().session.project.expression_presets.iter().map(|preset| preset.name.clone()).collect::<Vec<_>>(), vec!["Renamed"]);
}

#[test]
fn composition_settings_dialog_edits_the_open_composition() {
    let mut s = Session::default();
    let created = s
        .execute("composition.create", json!({"name": "Title Card", "width": 320, "height": 180, "durationSeconds": 2.0, "fps": 24, "background": "#0000FF"}))
        .unwrap();
    let item = created["item"].as_u64().unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    assert!(d.has("composition.settings.open"), "the viewer offers Composition Settings");
    d.click("composition.settings.open");
    let field = "compositionSettings.name";
    assert!(d.has(field), "the settings dialog opens");
    for key in [
        "durationSeconds",
        "fps",
        "motionBlur",
        "motionBlurSamples",
        "shutterAngle",
        "workAreaStartSeconds",
        "workAreaEndSeconds",
        "resolution",
        "verticalGuides",
        "horizontalGuides",
    ] {
        assert!(d.has(&format!("compositionSettings.{key}")), "compositionSettings.{key} is on the form");
    }
    d.ok(
        "ui.dialog.set",
        json!({"dialog": "top", "fields": [
            {"field": "name", "value": "Title Card 2"},
            {"field": "durationSeconds", "value": 3.0},
            {"field": "fps", "value": 25.0},
            {"field": "motionBlur", "value": false},
            {"field": "motionBlurSamples", "value": 8},
            {"field": "shutterAngle", "value": 90.0},
            {"field": "workAreaStartSeconds", "value": 0.5},
            {"field": "workAreaEndSeconds", "value": 2.5},
            {"field": "verticalGuides", "value": "10, 20"},
            {"field": "horizontalGuides", "value": "5, 15"}
        ]}),
    );
    d.click("compositionSettings.ok");
    d.frames(5);
    let settings = d.exec("composition.settings", json!({"item": item}))["settings"].clone();
    assert_eq!(settings["durationSeconds"], json!(3.0));
    assert_eq!(settings["fps"], json!(25.0));
    assert_eq!(settings["motionBlur"], json!(false));
    assert_eq!(settings["motionBlurSamples"], json!(8));
    assert_eq!(settings["shutterAngle"], json!(90.0));
    assert_eq!(settings["workAreaStartSeconds"], json!(0.5));
    assert_eq!(settings["workAreaEndSeconds"], json!(2.5));
    assert_eq!(settings["guides"].as_array().map(Vec::len), Some(4));
    assert_eq!(d.app().session.project.item(filmcraft_project::ItemId(item)).unwrap().name, "Title Card 2");
}

#[test]
fn three_d_layers_exposed_controls_and_tracker_panel() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(3);
    let solid = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().unwrap();
    d.click(&format!("compositing.layer.threeD.{solid}"));
    d.frames(3);
    let layer = &d.exec("compositing.status", json!({}))["layers"][0];
    assert_eq!(layer["threeD"], json!(true), "the 3D layer switch enables 3D: {layer}");
    d.click("compositing.add.camera");
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["kind"], json!("camera"));
    d.click("compositing.add.light");
    d.frames(3);
    let light = &d.exec("compositing.status", json!({}))["layers"][0];
    assert_eq!(light["kind"], json!("light"));
    assert_eq!(light["lightKind"], json!("Point"));
    assert!(d.has("compositing.layer.lightKind"), "a selected light offers its light type");
    d.click("compositing.add.null");
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({}))["layers"][0]["kind"], json!("null"));

    d.click(&format!("compositing.layer.{solid}"));
    d.frames(3);
    let opacity_uid = d.exec("compositing.properties", json!({"layer": solid}))["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["path"] == "transform/opacity")
        .and_then(|p| p["uid"].as_u64())
        .expect("opacity uid");
    assert!(d.has(&format!("compositing.expose.{opacity_uid}")), "a property can be exposed");
    d.click(&format!("compositing.expose.{opacity_uid}"));
    d.frames(4);
    let controls = d.exec("compositing.exposed.list", json!({}))["controls"].as_array().cloned().unwrap_or_default();
    assert_eq!(controls.len(), 1, "Expose adds an exposed control: {controls:?}");
    let control_id = controls[0]["id"].as_u64().unwrap();
    for id in [
        format!("compositing.exposed.name.{control_id}"),
        format!("compositing.exposed.value.{control_id}"),
        format!("compositing.exposed.remove.{control_id}"),
    ] {
        assert!(d.has(&id), "{id} edits the exposed control");
    }
    d.click(&format!("compositing.exposed.remove.{control_id}"));
    d.frames(3);
    assert!(d.exec("compositing.exposed.list", json!({}))["controls"].as_array().unwrap().is_empty());

    d.ok("ui.panel.show", json!({"panel": "CompositingTracker"}));
    d.frames(4);
    assert!(d.has("compositing.tracker.kind") && d.has("compositing.tracker.add"), "the Tracker panel is on screen");
    assert!(d.has("compositing.tracker.rotation") && d.has("compositing.tracker.scale"), "rotation and scale tracking can be enabled");
    d.click("compositing.tracker.add");
    d.frames(4);
    let trackers = d.exec("compositing.tracker.list", json!({"layer": solid}))["trackers"].as_array().cloned().unwrap_or_default();
    assert_eq!(trackers.len(), 1, "Add tracker creates a tracker: {trackers:?}");
    let tracker_uid = trackers[0]["uid"].as_u64().unwrap();
    for id in [
        format!("compositing.tracker.{tracker_uid}"),
        "compositing.tracker.target".to_string(),
        "compositing.tracker.track".to_string(),
        "compositing.tracker.apply".to_string(),
        "compositing.tracker.stabilize".to_string(),
    ] {
        assert!(d.has(&id), "{id} is on the Tracker panel");
    }
    d.click("compositing.tracker.stabilize");
    d.frames(4);
    let effects = d.exec("compositing.status", json!({}))["layers"].as_array().unwrap().iter().find(|l| l["id"] == json!(solid)).unwrap()["effects"].clone();
    assert!(effects.as_array().is_some_and(|a| a.iter().any(|e| e["id"] == json!("ec.distort.warpstabilizer"))), "stabilization adds its effect: {effects}");
}

#[test]
fn nested_composition_items_add_as_layers_and_open_from_the_layers_panel() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let main = s.state.active_sequence.expect("main sequence");
    let comp = s.execute("composition.create", json!({"name": "Overlay", "width": 320, "height": 180, "durationSeconds": 2.0, "fps": 24})).unwrap();
    let comp_id = comp["item"].as_u64().expect("composition item");
    s.execute("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 1.0})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("sequence.open", json!({"item": main.0})).unwrap();
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let clip = s.project.sequence(main).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    assert!(d.has("compositing.layer.projectItem"), "project compositions and media can be added as layers");
    let added = d.exec("compositing.layer.add", json!({"clip": clip.0, "kind": "item", "sourceItem": comp_id}));
    assert_eq!(added["kind"], json!("composition"), "{added}");
    assert_eq!(added["sourceItem"], json!(comp_id), "{added}");
    let layer = added["id"].as_u64().expect("nested layer id");
    d.frames(4);
    assert!(d.has(&format!("compositing.layer.open.{layer}")), "the nested layer offers Open source");
    d.click(&format!("compositing.layer.open.{layer}"));
    d.frames(4);
    assert_eq!(d.app().session.state.active_sequence, Some(filmcraft_project::ItemId(comp_id)), "Open source opens the referenced composition timeline");
}

#[test]
fn adding_a_layer_brings_up_and_selects_its_composition_timeline_bar() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 2})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.ok("ui.panel.show", json!({"panel": "Timeline"}));
    d.frames(3);
    assert!(d.has("panel.Timeline"), "the sequence Timeline tab can be active before adding a layer");
    d.click("compositing.add.solid");
    d.frames(4);
    let status = d.exec("compositing.status", json!({}));
    let solid = status["layers"][0]["id"].as_u64().expect("new solid layer");
    assert!(d.has("panel.CompositingTimeline"), "adding a layer brings the Composition Timeline forward");
    assert!(d.has(&format!("compositing.timeline.bar.{solid}")), "the new solid has a bar on the Composition Timeline right away");
}

#[test]
fn composition_timeline_zooms_searches_and_navigates_keyframes() {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width": 320, "height": 180, "fps": 24})).unwrap();
    let matte = s.execute("file.newColorMatte", json!({"color": "#0000FF", "seconds": 3})).unwrap();
    let item = matte["item"].as_u64().expect("color matte item");
    s.execute("timeline.place", json!({"item": item, "track": "V1"})).unwrap();
    let seq = s.state.active_sequence.expect("sequence open");
    let clip = s.project.sequence(seq).unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.click("compositing.ensure");
    d.frames(4);
    d.click("compositing.add.solid");
    d.frames(4);
    let solid = d.exec("compositing.status", json!({}))["layers"][0]["id"].as_u64().expect("solid");
    d.exec("compositing.key.add", json!({"layer": solid, "path": "transform/opacity", "time": 0.5, "value": 100.0}));
    d.exec("compositing.key.add", json!({"layer": solid, "path": "transform/opacity", "time": 1.5, "value": 0.0}));
    d.exec("playhead.set", json!({"seconds": 0.1}));
    d.frames(4);
    for id in [
        "compositing.timeline.zoom.in".to_string(),
        "compositing.timeline.zoom.out".to_string(),
        "compositing.timeline.zoom.fit".to_string(),
        "compositing.timeline.search".to_string(),
        "compositing.timeline.hideShy".to_string(),
        "compositing.timeline.key.prev".to_string(),
        "compositing.timeline.key.next".to_string(),
        format!("compositing.timeline.shy.{solid}"),
        "compositing.layer.stretch".to_string(),
        "compositing.layer.shy".to_string(),
    ] {
        assert!(d.has(&id), "{id} is on the Composition Timeline or Layers panel");
    }
    d.click("compositing.timeline.key.next");
    d.frames(3);
    assert!((d.app().session.playhead().seconds() - 0.5).abs() < 0.05, "Next key moves the playhead to the first key");
    d.click("compositing.timeline.key.next");
    d.frames(3);
    assert!((d.app().session.playhead().seconds() - 1.5).abs() < 0.05, "Next key moves to the following key");
    d.click("compositing.timeline.key.prev");
    d.frames(3);
    assert!((d.app().session.playhead().seconds() - 0.5).abs() < 0.05, "Previous key moves back");
    d.click("compositing.timeline.zoom.in");
    d.frames(3);
    d.click("compositing.timeline.zoom.fit");
    d.frames(3);
    d.click("compositing.timeline.hideShy");
    d.frames(3);
    assert!(d.has(&format!("compositing.timeline.bar.{solid}")), "the timeline stays usable after zoom and shy filtering");
}

#[test]
fn linked_effectcraft_project_shows_its_link_reloads_external_edits_and_unlinks() {
    let dir = std::env::temp_dir().join(format!("filmcraft-ui-linked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut fixture = Session::default();
    let created = fixture.execute("composition.create", json!({"name": "Linked Hero", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24})).unwrap();
    let item = filmcraft_project::ItemId(created["item"].as_u64().unwrap());
    let mut file = fixture.project.sequence(item).unwrap().composition.as_ref().unwrap().document.clone();
    file["savedBy"] = json!("0.12.0");
    file["activeComp"] = json!(1);
    file["openComps"] = json!([1]);
    let path = dir.join("hero.ecproj");
    let path_text = path.to_string_lossy().to_string();
    std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();

    let mut d = Driver::open(Session::default(), builder());
    let opened = d.exec("composition.openEffectCraft", json!({"path": path_text}));
    let comp = opened["item"].as_u64().expect("opened linked composition");
    d.frames(4);
    assert_eq!(d.app().ui.workspace, "Compositing", "opening a linked project shows the Compositing workspace");
    assert!(d.has("compositing.linked"), "the viewer names the linked EffectCraft project");
    assert!(d.has("compositing.linked.path"), "the linked project's path is shown");
    assert!(d.has("compositing.linked.reload") && d.has("compositing.linked.unlink"), "Reload and Unlink are offered");
    assert!(d.has("compositing.linked.render"), "Render linked frame is offered in the linked banner");
    assert_eq!(d.exec("compositing.status", json!({"composition": comp}))["layers"].as_array().map(Vec::len), Some(1));
    let menus = d.ok("ui.menu.list", json!({}));
    let row = menus.as_array().unwrap().iter().find(|m| m["id"] == json!("composition.openEffectCraft")).expect("File menu entry");
    assert_eq!(row["path"].as_array().map(Vec::len), Some(1), "the open EffectCraft command is in a top-level menu: {row}");
    assert!(row["label"].as_str().is_some_and(|l| l.contains("EffectCraft")), "{row}");

    // An external EffectCraft edit changes the file; the app reloads it on its next command.
    let mut external = Session::default();
    external.execute("composition.openEffectCraft", json!({"path": path_text})).unwrap();
    external.execute("compositing.layer.add", json!({"kind": "solid", "color": [0.0, 1.0, 0.0, 1.0], "size": 0.5})).unwrap();
    let status = d.exec("compositing.status", json!({"composition": comp}));
    assert_eq!(status["layers"].as_array().map(Vec::len), Some(2), "the external edit reloads before the next command: {status}");
    let solid = status["layers"][0]["id"].as_u64().expect("reloaded solid layer");
    d.frames(4);
    assert!(d.has(&format!("compositing.layer.{solid}")), "the reloaded layer appears in the Layers panel");

    d.click("compositing.linked.reload");
    d.frames(4);
    assert!(d.has("compositing.linked"), "Reload keeps the composition linked");
    let before_render = d.app().ui.status.clone();
    d.click("compositing.linked.render");
    d.frames(4);
    let after_render = d.app().ui.status.clone();
    assert_ne!(after_render, before_render, "the render outcome is shown: {after_render}");

    d.click("compositing.linked.unlink");
    d.frames(4);
    assert!(!d.has("compositing.linked"), "Unlink removes the linked project banner");
    assert_eq!(d.exec("compositing.status", json!({"composition": comp}))["linked"], json!(null));
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Debug)]
struct DroppedEffectCraftFile(std::path::PathBuf);

impl egui::DroppedFile for DroppedEffectCraftFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn write_effectcraft_fixture(dir: &std::path::Path, name: &str) -> (std::path::PathBuf, String) {
    std::fs::create_dir_all(dir).unwrap();
    let mut fixture = Session::default();
    let created = fixture.execute("composition.create", json!({"name": "Dropped Hero", "width": 64, "height": 36, "durationSeconds": 2.0, "fps": 24})).unwrap();
    let item = filmcraft_project::ItemId(created["item"].as_u64().unwrap());
    let mut file = fixture.project.sequence(item).unwrap().composition.as_ref().unwrap().document.clone();
    file["savedBy"] = json!("0.12.0");
    file["activeComp"] = json!(1);
    file["openComps"] = json!([1]);
    let path = dir.join(name);
    let path_text = path.to_string_lossy().to_string();
    std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
    (path, path_text)
}

#[test]
fn linked_effectcraft_conflict_dialog_offers_reload_and_keep_local_version() {
    let dir = std::env::temp_dir().join(format!("filmcraft-ui-linked-conflict-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (path, path_text) = write_effectcraft_fixture(&dir, "conflict.ecproj");
    let mut d = Driver::open(Session::default(), builder());
    let opened = d.exec("composition.openEffectCraft", json!({"path": path_text}));
    let comp = opened["item"].as_u64().expect("opened composition");
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    d.exec("compositing.layer.add", json!({"kind": "solid", "color": [1.0, 0.0, 0.0, 1.0], "size": 0.5}));
    d.frames(3);
    assert_eq!(d.exec("compositing.status", json!({"composition": comp}))["layers"].as_array().map(Vec::len), Some(2));

    // An unreadable external edit leaves the local composition intact and raises the conflict prompt.
    std::fs::write(&path, "{ not json").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(650));
    d.frames(4);
    let inspect = d.ok("ui.inspect", json!({}));
    assert!(inspect["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "linkedEffectCraftConflict"), "the conflict dialog is open: {inspect}");
    // Reloading the invalid file reports the refusal and leaves the external file untouched.
    d.ok("ui.click", json!({"label": "Reload from File"}));
    d.frames(4);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
    assert!(!d.app().ui.status.is_empty(), "the reload error is shown: {}", d.app().ui.status);
    assert!(d.has("compositing.linked.conflict"), "the linked banner also shows the conflict");
    assert!(d.has("compositing.linked.keepLocal"), "the banner offers Keep FilmCraft Version");

    // Keep FilmCraft Version resolves the conflict by writing the local composition back.
    d.click("compositing.linked.keepLocal");
    d.frames(4);
    let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).expect("a valid EffectCraft project is written");
    assert_eq!(written["activeComp"], json!(1));
    assert_eq!(written["items"]["1"]["kind"]["layers"].as_array().map(Vec::len), Some(2));
    assert!(!d.has("compositing.linked.conflict"));
    assert!(!d.has("compositing.linked.keepLocal"));
    assert_eq!(d.exec("compositing.status", json!({"composition": comp}))["layers"].as_array().map(Vec::len), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dropping_an_effectcraft_project_opens_it_and_records_it_in_recent_menu() {
    let dir = std::env::temp_dir().join(format!("filmcraft-ui-linked-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (path, path_text) = write_effectcraft_fixture(&dir, "dropped.ecproj");
    let mut d = Driver::open(Session::default(), builder());
    d.ok("ui.set", json!({"workspace": "Compositing"}));
    d.frames(4);
    let [x, y, w, h] = d.element("panel.Project").expect("Project panel");
    d.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(x + w / 2.0, y + h / 2.0)));
    d.frames(1);
    d.harness.input_mut().dropped_files.push(std::sync::Arc::new(DroppedEffectCraftFile(path.clone())));
    d.frames(1);
    d.harness.input_mut().dropped_files.clear();
    d.frames(5);
    assert_eq!(d.app().ui.workspace, "Compositing", "the dropped linked composition opens in the Compositing workspace");
    let linked = d.app().session.project.sequences().find_map(|item| {
        let seq = item.as_sequence()?;
        let link = seq.composition.as_deref()?.linked.as_ref()?;
        Some(link.path.clone())
    });
    assert_eq!(linked.as_deref(), Some(path_text.as_str()), "the dropped .ecproj is linked: {}", d.app().ui.status);
    assert!(d.app().ui.status.contains("Opened 1 linked EffectCraft project"), "{}", d.app().ui.status);

    let menus = d.ok("ui.menu.list", json!({}));
    let rows = menus.as_array().unwrap();
    let recent = rows.iter().find(|row| row["id"] == json!("composition.openRecentEffectCraft.0")).expect("recent EffectCraft row");
    assert_eq!(recent["label"], json!("dropped.ecproj"));
    assert!(rows.iter().any(|row| row["id"] == json!("composition.clearRecentEffectCraft")), "Clear Recent EffectCraft Files is listed");
    let before = d.app().session.project.items.len();
    d.menu("composition.openRecentEffectCraft.0");
    d.frames(4);
    assert_eq!(d.app().session.project.items.len(), before + 1, "the recent row opens the linked project again");
    d.menu("composition.clearRecentEffectCraft");
    d.frames(3);
    assert!(d.app().session.prefs.general.recent_effectcraft_projects.is_empty());
    let menus = d.ok("ui.menu.list", json!({}));
    assert!(!menus.as_array().unwrap().iter().any(|row| row["id"] == json!("composition.openRecentEffectCraft.0")), "the recent row is removed after clearing");
    let _ = std::fs::remove_dir_all(&dir);
}
