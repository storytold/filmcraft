//! Headless UI tests of Export mode (M6.5): the settings column and summary, the Preset Manager
//! (search, favourites, save, apply), the export queue panel (send, reorder, cancel, start, retry),
//! the Export button and the header's Quick Export popup.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `export-*.png` there; without it no GPU is needed.

use std::path::{Path, PathBuf};

use crate::support::{Drive, builder, demo_session, driver, launch, save_snapshot, start, with_snapshots};
use serde_json::{Value, json};

driver! {
    Driver {
        dir: PathBuf,
    };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/export-tests").join(format!("ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let mut s = demo_session();
        s.export_presets.set_dir(&dir.join("data"));
        let (harness, tx) = launch(s, with_snapshots(builder()));
        start(Driver { harness, tx, dir })
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }

    fn queue(&mut self) -> Vec<Value> {
        self.exec("export.queue.list", json!({}))["items"].as_array().unwrap().clone()
    }

    /// Step frames until `done` holds (the app advances the queue and jobs every frame).
    fn wait_until(&mut self, what: &str, done: impl FnMut(&mut Self) -> bool) {
        self.wait_until_for(what, std::time::Duration::from_secs(300), 2, done);
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("{name}.png"));
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn single_frame_in_out_warning_updates_with_range_and_marks() {
    let mut d = Driver::new("single-frame-warning");
    d.exec("markers.markIn", json!({"frame":12}));
    d.exec("markers.markOut", json!({"frame":12}));
    d.ok("ui.set", json!({"mode":"export", "export":{"range":"inOut"}}));
    d.frames(3);
    assert!(d.has("export.range.warning"));
    let duration = d.ok("ui.elements", json!({"prefix":"export.range.duration"}));
    assert!(duration[0]["label"].as_str().unwrap().starts_with("1 frame ("), "{duration}");
    d.snapshot("export-single-frame-warning");
    for range in ["entire", "custom"] {
        d.ok("ui.set", json!({"export":{"range":range,"customStart":0.0,"customEnd":0.04}}));
        d.frames(2);
        assert!(!d.has("export.range.warning"));
    }
    d.ok("ui.set", json!({"export":{"range":"inOut"}}));
    d.exec("markers.markOut", json!({"frame":13}));
    d.frames(2);
    assert!(!d.has("export.range.warning"));
    let duration = d.ok("ui.elements", json!({"prefix":"export.range.duration"}));
    assert!(duration[0]["label"].as_str().unwrap().starts_with("2 frames ("), "{duration}");
}

#[test]
fn export_mode_settings_and_summary() {
    let mut d = Driver::new("settings");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    for id in [
        "export.fileName",
        "export.location",
        "export.preset",
        "export.preset.more",
        "export.format",
        "export.section.video",
        "export.section.audio",
        "export.section.multiplexer",
        "export.video.matchSize",
        "export.video.bitrateMode",
        "export.video.hardwareEncoding",
        "export.video.maxQuality",
        "export.audio.sampleRate",
        "export.range",
        "export.scaling",
        "export.summary",
        "export.estimate",
        "export.sendToQueue",
        "export.button",
        "export.queue.start",
    ] {
        assert!(d.has(id), "{id}");
    }
    // the default preset and the file name from the sequence
    let st = d.ok("ui.inspect", json!({}))["ui"]["export"].clone();
    assert_eq!(st["preset"], filmcraft_engine::export::presets::DEFAULT_PRESET);
    assert!(!st["fileName"].as_str().unwrap().is_empty());
    // a 4K preset shows in the summary
    d.ok("ui.set", json!({"export": {"preset": "YouTube 2160p 4K Ultra HD"}}));
    d.frames(3);
    let sum = d.ok("ui.elements", json!({"prefix": "export.summary"}))[0]["label"].as_str().unwrap().to_string();
    assert!(sum.contains("3840x2160"), "{sum}");
    // editing a setting turns the preset into Custom
    d.click("export.video.maxQuality");
    // collapse Video and Audio so Effects is on screen
    d.click("export.section.video");
    d.click("export.section.audio");
    d.click("export.section.effects");
    assert_eq!(d.app().ui.export.preset, "Custom");
    assert!(d.app().ui.export.settings.max_render_quality);
    // Effects section widgets
    assert!(d.has("export.effects.loudness") && d.has("export.effects.timecodeOverlay"));
    d.click("export.effects.loudness");
    assert!(d.app().ui.export.settings.effects.loudness.enabled);
    assert!(d.has("export.effects.loudness.target"));
    d.snapshot("export-mode");
}

#[test]
fn gif_export_exposes_binary_alpha_option() {
    use filmcraft_engine::export::Format;
    let mut d = Driver::new("gif-alpha");
    d.ok("ui.set", json!({"mode": "export", "export": {"settings": {"format": "gif"}}}));
    d.frames(4);
    assert_eq!(d.app().ui.export.settings.format, Format::Gif);
    assert!(d.has("export.video.alpha"));
    assert!(!d.app().ui.export.settings.alpha);
    d.click("export.video.alpha");
    assert!(d.app().ui.export.settings.keeps_alpha());
    let hint = d.ok("ui.elements", json!({"prefix": "export.video.alpha.hint"}));
    assert!(hint[0]["label"].as_str().unwrap().contains("128"), "{hint}");
    d.snapshot("export-gif-alpha");
    d.click("export.video.alpha");
    assert!(!d.app().ui.export.settings.keeps_alpha());
}

#[test]
fn the_status_bar_and_the_queue_show_the_time_left() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use filmcraft_engine::Job;
    use filmcraft_engine::export_tools::QueueStatus;
    let mut d = Driver::new("eta");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.exec(
        "export.queue.add",
        json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": d.path("eta.wav"), "range": "custom", "startSeconds": 0.0, "endSeconds": 0.25}),
    );
    // a job at 25 %, doing 50 units a second: 750 left, 15 s (readings from the near future, because
    // the app reads the real clock, which is then behind them)
    let job = Job { id: 900, label: "Exporting".into(), progress: Default::default(), result: Default::default() };
    job.progress.total.store(1000, Ordering::Relaxed);
    let t0 = web_time::Instant::now() + Duration::from_secs(60);
    for i in 0..=50u64 {
        job.progress.done.store(i * 5, Ordering::Relaxed);
        job.progress.eta_at(t0 + Duration::from_millis(i * 100));
    }
    d.app().session.jobs.push(job);
    {
        let item = &mut d.app().session.export_queue.items[0];
        item.status = QueueStatus::Encoding;
        item.job = Some(900);
    }
    d.frames(4);
    // the status bar says it next to the percentage, and agents read it from the same label
    let label = d.ok("ui.elements", json!({"prefix": "status.job.progress"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(label, "25% · 15 s left");
    // the queue item has it too
    let item = d.queue().into_iter().next().unwrap();
    assert!((item["etaSeconds"].as_f64().unwrap() - 15.0).abs() < 0.5, "{item}");
    assert_eq!(item["status"], "encoding");
    d.snapshot("export-eta");
}

#[test]
fn h265_shows_the_h264_family_controls_without_the_h264_only_ones() {
    use filmcraft_engine::export::{ExportSettings, Format};
    let mut d = Driver::new("h265");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // H.264, the default: profile, level and the hardware checkbox
    for id in ["export.video.profile", "export.video.level", "export.video.hardwareEncoding", "export.video.bitrateMode"] {
        assert!(d.has(id), "H.264: {id}");
    }
    d.app().ui.export.settings = ExportSettings { format: Format::Hevc, ..Default::default() };
    d.frames(4);
    for id in [
        "export.video.bitrateMode",
        "export.video.target",
        "export.video.max",
        "export.video.keyframeOn",
        "export.section.multiplexer",
        "export.section.audio",
        "export.audio.sampleRate",
    ] {
        assert!(d.has(id), "H.265: {id}");
    }
    // Main is its only profile, the level is the encoder's choice, and hardware is the only encoder
    for id in ["export.video.profile", "export.video.level", "export.video.hardwareEncoding"] {
        assert!(!d.has(id), "H.265 has no {id}");
    }
    let sum = d.ok("ui.elements", json!({"prefix": "export.summary"}))[0]["label"].as_str().unwrap().to_string();
    assert!(sum.contains("HEVC Main") && sum.contains("Target 20.00 Mbps"), "{sum}");
    // headless there is no hardware encoder: H.265 says so where the format is chosen (a preset
    // can still name it), and its entry in the Format list is greyed out with the same reason
    assert!(!filmcraft_engine::export::available(Format::Hevc), "no NVENC / VideoToolbox probe is registered here");
    let why = d.ok("ui.elements", json!({"prefix": "export.format.unavailable"}))[0]["label"].as_str().unwrap().to_string();
    assert!(why.contains("hardware encoder") && why.contains("H.265") && why.contains("H.264 or ProRes"), "{why}");
    d.click("export.format");
    let hevc = Format::ALL.iter().position(|f| *f == Format::Hevc).unwrap();
    let entries = d.ok("ui.elements", json!({"prefix": format!("export.format.option.{hevc}")}));
    assert_eq!(entries[0]["label"], "H.265 (HEVC)", "{entries}");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.snapshot("export-h265");
}

#[test]
fn preset_manager_search_favourite_save_apply() {
    let mut d = Driver::new("manager");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.preset.more");
    assert!(d.app().ui.export.manager.is_some(), "Preset Manager opens");
    for id in ["presetManager.search", "presetManager.favoritesOnly", "presetManager.ok", "presetManager.cancel", "presetManager.import", "presetManager.save"]
    {
        assert!(d.has(id), "{id}");
    }
    // search
    d.ok("ui.set", json!({"export": {"manager": {"query": "prores"}}}));
    d.frames(3);
    assert!(d.has("presetManager.item.Apple ProRes 422 LT"));
    assert!(!d.has("presetManager.item.YouTube 1080p Full HD"), "filtered out");
    // favourite with the star
    d.click("presetManager.favorite.Apple ProRes 422 LT");
    assert!(d.app().session.export_presets.is_favorite("Apple ProRes 422 LT"));
    d.ok("ui.set", json!({"export": {"manager": {"query": "", "favoritesOnly": true}}}));
    d.frames(3);
    assert!(d.has("presetManager.item.Apple ProRes 422 LT"));
    assert!(!d.has("presetManager.item.Apple ProRes 422 HQ"));
    d.snapshot("export-preset-manager");
    // save the current settings as a user preset
    d.ok("ui.set", json!({"export": {"manager": {"favoritesOnly": false, "saveName": "My Review"}}}));
    d.frames(2);
    d.click("presetManager.save");
    assert!(d.app().session.export_presets.find("My Review").is_some());
    assert!(d.dir.join("data/export-presets.json").exists(), "persisted in the data directory");
    // select + OK applies
    d.ok("ui.set", json!({"export": {"manager": {"query": "422 LT"}}}));
    d.frames(2);
    d.click("presetManager.item.Apple ProRes 422 LT");
    d.click("presetManager.ok");
    assert!(d.app().ui.export.manager.is_none(), "closed on OK");
    assert_eq!(d.app().ui.export.preset, "Apple ProRes 422 LT");
    assert_eq!(d.app().ui.export.settings.format, filmcraft_engine::export::Format::ProRes);
    assert_eq!(d.app().ui.export.settings.prores_profile, "lt");
    // delete the user preset through the manager
    d.click("export.preset.more");
    d.ok("ui.set", json!({"export": {"manager": {"selected": "My Review"}}}));
    d.frames(2);
    d.click("presetManager.delete");
    assert!(d.app().session.export_presets.find("My Review").is_none());
    d.click("presetManager.cancel");
    assert!(d.app().ui.export.manager.is_none());
}

#[test]
fn queue_panel_send_reorder_cancel_start_retry() {
    let mut d = Driver::new("queue");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    let set = |d: &mut Driver, name: &str| {
        d.ok(
            "ui.set",
            json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": name, "range": "custom", "customStart": 0.0, "customEnd": 0.25}}),
        );
        d.frames(2);
        d.click("export.sendToQueue");
    };
    set(&mut d, "q1");
    set(&mut d, "q2");
    set(&mut d, "q3");
    let ids: Vec<u64> = d.queue().iter().map(|i| i["id"].as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(d.queue()[0]["preset"], "Waveform Audio 48 kHz 16-bit");
    d.frames(2);
    // reorder: the first one down, the last one up
    d.click(&format!("export.queue.item.{}.down", ids[0]));
    d.click(&format!("export.queue.item.{}.up", ids[2]));
    let order: Vec<u64> = d.queue().iter().map(|i| i["id"].as_u64().unwrap()).collect();
    assert_eq!(order, [ids[1], ids[2], ids[0]]);
    // cancel the second item before starting
    d.click(&format!("export.queue.item.{}.cancel", ids[2]));
    assert_eq!(d.queue().iter().find(|i| i["id"] == ids[2]).unwrap()["status"], "cancelled");
    d.snapshot("export-queue");
    d.click("export.queue.start");
    d.wait_until("the queue", |d| !d.app().session.export_queue.is_active());
    let st: Vec<(u64, String)> = d.queue().iter().map(|i| (i["id"].as_u64().unwrap(), i["status"].as_str().unwrap().to_string())).collect();
    assert_eq!(st, [(ids[1], "done".into()), (ids[2], "cancelled".into()), (ids[0], "done".into())]);
    assert!(Path::new(&d.path("q1.wav")).exists() && Path::new(&d.path("q2.wav")).exists());
    assert!(!Path::new(&d.path("q3.wav")).exists());
    // retry the cancelled one from its row
    d.frames(2);
    d.click(&format!("export.queue.item.{}.retry", ids[2]));
    d.wait_until("the retry", |d| !d.app().session.export_queue.is_active());
    assert_eq!(d.queue().iter().find(|i| i["id"] == ids[2]).unwrap()["status"], "done");
    assert!(Path::new(&d.path("q3.wav")).exists());
    // clear finished
    d.frames(2);
    d.click("export.queue.clear");
    assert!(d.queue().is_empty());
}

#[test]
fn export_button_and_quick_export_popup() {
    let mut d = Driver::new("quick");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 24-bit", "location": loc, "fileName": "button", "range": "custom", "customStart": 0.0, "customEnd": 0.5}}));
    d.frames(2);
    d.click("export.button");
    let out = d.path("button.wav");
    d.wait_until("the export", |_| std::fs::metadata(&out).map(|m| m.len() >= 44 + 24_000 * 6).unwrap_or(false));
    // Quick Export: header button → popup with presets → Export
    d.exec("markers.markIn", json!({"seconds": 0.0}));
    d.exec("markers.markOut", json!({"seconds": 0.2}));
    d.click("header.quickExport");
    assert!(d.app().ui.export.quick_open);
    for id in ["quickExport.path", "quickExport.go", "quickExport.preset.Match Source – Adaptive High Bitrate", "quickExport.preset.YouTube 1080p Full HD"] {
        assert!(d.has(id), "{id}");
    }
    d.snapshot("export-quick");
    d.click("quickExport.preset.Match Source – Adaptive Low Bitrate");
    d.frames(2);
    let quick = d.path("quick.mp4");
    d.ok("ui.set", json!({"export": {"quickPath": quick}}));
    d.frames(2);
    d.click("quickExport.go");
    assert!(!d.app().ui.export.quick_open, "closes on Export");
    d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    assert!(Path::new(&quick).exists(), "{quick}");
    assert_eq!(d.app().session.export_queue.quick_preset.as_deref(), Some("Match Source – Adaptive Low Bitrate"));
    // the popup closes with its Close button too
    d.click("header.quickExport");
    assert!(d.app().ui.export.quick_open);
    d.click("quickExport.close");
    assert!(!d.app().ui.export.quick_open);
}

#[test]
fn quick_export_file_name_can_be_typed_and_the_folder_link_opens_the_save_dialog() {
    use std::sync::{Arc, Mutex};
    let mut d = Driver::new("quick-location");
    d.exec("markers.markIn", json!({"seconds": 0.0}));
    d.exec("markers.markOut", json!({"seconds": 0.2}));
    d.click("header.quickExport");
    d.ok("ui.set", json!({"export": {"quickPreset": "Waveform Audio 48 kHz 16-bit"}}));
    d.frames(2);
    let start = PathBuf::from(&d.app().ui.export.quick_path);
    assert_eq!(start.extension().unwrap(), "wav", "{start:?}");
    // emptying the file name to retype it keeps what is typed instead of refilling the old name
    d.click("quickExport.path");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "renamed"}));
    d.frames(2);
    let typed = PathBuf::from(&d.app().ui.export.quick_path);
    assert_eq!(typed, start.parent().unwrap().join("renamed.wav"));
    // the folder link asks the save dialog, seeded with the whole path; cancelling changes nothing
    let asked: Arc<Mutex<Vec<(Vec<String>, String)>>> = Arc::default();
    let answer: Arc<Mutex<Option<String>>> = Arc::default();
    let (log, reply) = (asked.clone(), answer.clone());
    d.app().hooks.pick_save_as = Some(Box::new(move |_, exts, suggested| {
        log.lock().unwrap().push((exts.iter().map(|e| e.to_string()).collect(), suggested.to_string()));
        reply.lock().unwrap().clone()
    }));
    d.click("quickExport.location");
    assert_eq!(asked.lock().unwrap().clone(), [(vec!["wav".to_string()], typed.to_string_lossy().to_string())]);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), typed);
    assert!(d.app().ui.export.quick_open, "the popup stays open");
    // a chosen path is applied and shown; another format's extension follows the preset
    *answer.lock().unwrap() = Some(d.path("picked.mp4"));
    d.click("quickExport.location");
    let picked = d.path("picked.wav");
    assert_eq!(d.app().ui.export.quick_path, picked);
    let shown = d.ok("ui.elements", json!({"prefix": "quickExport.location"}))[0]["label"].as_str().unwrap().to_string();
    assert_eq!(shown, d.dir.to_string_lossy());
    d.snapshot("export-quick-location");
    d.click("quickExport.go");
    d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    assert!(Path::new(&d.path("picked.wav")).exists(), "{}", d.app().ui.status);
}

#[test]
fn export_mode_file_name_can_be_emptied_and_retyped() {
    let mut d = Driver::new("file-name");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.fileName");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.key", json!({"key": "Backspace"}));
    d.frames(2);
    d.ok("ui.type", json!({"text": "Final"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.file_name, "Final");
}

/// Sample Size lists every size (16, 24, 32 bit and 32 bit float) the way Audio Format lists every
/// codec: what the chosen audio format and container cannot store is shown greyed out and cannot
/// be picked, and a size that stops being available (float after switching to FLAC) becomes
/// 32-bit integer.
#[test]
fn sample_size_lists_every_size_and_greys_out_what_the_format_cannot_store() {
    use filmcraft_engine::export::{AudioCodec, ExportSettings, Format, SampleFormat};
    let mut d = Driver::new("sample-size");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // collapse Video so the Audio section sits under the format
    d.click("export.section.video");
    d.app().ui.export.settings = ExportSettings { format: Format::Wav, ..Default::default() };
    d.frames(4);
    let sizes = ["16 bit", "24 bit", "32 bit", "32 bit float"];
    let open_sizes = |d: &mut Driver| {
        if !d.has("export.audio.bits.option.0") {
            d.click("export.audio.bits");
        }
        for (i, label) in sizes.iter().enumerate() {
            let id = format!("export.audio.bits.option.{i}");
            let e = d.ok("ui.elements", json!({"prefix": id}));
            assert_eq!(e.as_array().and_then(|a| a.iter().find(|e| e["id"] == json!(id))).map(|e| e["label"].clone()), Some(json!(label)), "{id}");
        }
    };

    // WAV: all four; pick 32 bit float
    open_sizes(&mut d);
    d.snapshot("export-sample-size-wav");
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Float32);

    // FLAC: float is greyed out, so the float choice becomes 32-bit integer and clicking float
    // changes nothing
    d.app().ui.export.settings.format = Format::Flac;
    d.frames(4);
    assert_eq!(d.app().ui.export.settings.audio_codec(), AudioCodec::Flac);
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int32);
    open_sizes(&mut d);
    d.snapshot("export-sample-size-flac");
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int32, "32 bit float is not available for FLAC");
    if d.has("export.audio.bits.option.0") {
        d.click("export.audio.bits");
    }
    d.click("export.audio.bits");
    d.click("export.audio.bits.option.1");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Int24);

    // MXF: integer PCM only
    d.app().ui.export.settings = ExportSettings { format: Format::MxfOp1a, ..Default::default() };
    d.frames(4);
    open_sizes(&mut d);
    d.snapshot("export-sample-size-mxf");
    d.click("export.audio.bits.option.3");
    assert!(!d.app().ui.export.settings.audio.float, "32 bit float is not available for MXF");
    if d.has("export.audio.bits.option.0") {
        d.click("export.audio.bits");
    }

    // QuickTime PCM (ProRes): all four again
    d.app().ui.export.settings = ExportSettings { format: Format::ProRes, ..Default::default() };
    d.frames(4);
    open_sizes(&mut d);
    d.click("export.audio.bits.option.3");
    assert_eq!(d.app().ui.export.settings.audio.sample_format(), SampleFormat::Float32);
    d.snapshot("export-sample-size-prores");
}

#[test]
fn export_preview_plays_steps_and_scrubs_without_changing_settings() {
    use filmcraft_ui_egui::dock::PanelKind;
    let mut d = Driver::new("preview");
    // Entering Export picks the Range from the sequence marks (#2749); choose Custom afterwards.
    d.ok("ui.set", json!({"mode":"export"}));
    d.frames(2);
    d.ok("ui.set", json!({"export":{"range":"custom","customStart":2.0,"customEnd":4.0}}));
    d.frames(2);
    assert_eq!(d.app().ui.export.range, "custom");
    let settings = serde_json::to_value(&d.app().ui.export.settings).unwrap();
    let project = serde_json::to_value(&d.app().session.project).unwrap();
    let dirty = d.app().session.is_dirty();
    d.click("export.preview.first");
    let rate = d.app().session.sequence_rate();
    assert_eq!(d.app().session.playhead(), rate.snap(filmcraft_engine::time::Tick::from_seconds_f64(2.0)));
    d.click("export.preview.stepForward");
    assert_eq!(rate.frame_at(d.app().session.playhead()), rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(2.0)) + 1);
    d.click("export.preview.stepBack");
    d.click("export.preview");
    d.app().ui.focused = PanelKind::Source;
    d.ok("ui.key", json!({"key":"Space"}));
    assert!(d.app().playback.playing);
    assert!(!d.app().source_playback.clock.playing);
    d.click("export.preview.toggle");
    assert!(!d.app().playback.playing);
    let elements = d.ok("ui.elements", json!({"prefix":"export.preview.scrub"}));
    let rect = elements[0]["rect"].as_array().unwrap();
    let x = rect[0].as_f64().unwrap();
    let y = rect[1].as_f64().unwrap() + rect[3].as_f64().unwrap() / 2.0;
    let w = rect[2].as_f64().unwrap();
    d.ok("ui.drag", json!({"from":{"x":x+12.0,"y":y},"to":{"x":x+w*0.65,"y":y},"steps":8}));
    assert!(d.app().session.playhead().seconds() > 2.5);
    assert!(d.app().session.playhead().seconds() < 4.0);
    assert!(!d.app().playback.playing);
    d.click("export.preview.last");
    assert_eq!(rate.frame_at(d.app().session.playhead()), rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(4.0) - filmcraft_engine::time::Tick(1)));
    assert_eq!(serde_json::to_value(&d.app().ui.export.settings).unwrap(), settings);
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), project);
    assert_eq!(d.app().session.is_dirty(), dirty);
    d.snapshot("export-preview-controls");
    // Audio-only exports keep navigation and audition available without requesting picture.
    d.app().ui.export.settings.format = filmcraft_engine::export::Format::Wav;
    d.frames(3);
    d.click("export.preview.first");
    assert!(d.has("export.preview.scrub"));
    d.snapshot("export-preview-audio");
}

#[test]
fn export_preview_range_change_stops_at_the_new_start() {
    let mut d = Driver::new("preview-range-change");
    d.ok("ui.set", json!({"mode":"export"}));
    d.ok("ui.set", json!({"export":{"range":"custom","customStart":0.0,"customEnd":10.0}}));
    d.click("export.preview.first");
    d.wait_until("initial preview picture", |d| d.app().texture_key("export-preview").is_some_and(|key| key.frame == 0));
    d.click("export.preview.toggle");
    assert!(d.app().playback.playing);
    let project = serde_json::to_value(&d.app().session.project).unwrap();
    let undo = d.app().session.undo_mark();
    let dirty = d.app().session.is_dirty();
    d.ok("ui.set", json!({"export":{"customStart":8.0,"customEnd":10.0}}));
    d.frames(3);
    assert!(!d.app().playback.playing);
    let rate = d.app().session.sequence_rate();
    assert_eq!(d.app().session.playhead(), rate.snap(filmcraft_engine::time::Tick::from_seconds_f64(8.0)));
    assert_eq!(serde_json::to_value(&d.app().session.project).unwrap(), project);
    assert_eq!(d.app().session.undo_mark(), undo);
    assert_eq!(d.app().session.is_dirty(), dirty);
    let first = rate.frame_at(filmcraft_engine::time::Tick::from_seconds_f64(8.0));
    assert!(d.app().texture_key("export-preview").is_none_or(|key| key.frame >= first));
    d.wait_until("new range preview picture", |d| d.app().texture_key("export-preview").is_some_and(|key| key.frame == first));
    d.snapshot("export-preview-range-change");
}

#[test]
fn frame_rate_offers_the_high_rates_a_sequence_can_have() {
    use filmcraft_time::FrameRate;
    let mut d = Driver::new("frame-rate");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // Match Source off shows the list of rates
    d.click("export.video.matchRate");
    assert!(d.app().ui.export.settings.frame_rate.is_some());
    d.click("export.video.fps");
    for (i, label) in [(11, "119.88"), (12, "120")] {
        let id = format!("export.video.fps.option.{i}");
        let e = d.ok("ui.elements", json!({"prefix": id}));
        assert_eq!(e.as_array().and_then(|a| a.iter().find(|e| e["id"] == json!(id))).map(|e| e["label"].clone()), Some(json!(label)), "{id}");
    }
    d.snapshot("export-frame-rate-list");
    // the last rate is on screen without scrolling: a click on it chooses it
    d.click("export.video.fps.option.12");
    assert_eq!(d.app().ui.export.settings.frame_rate, Some(FrameRate::FPS_120));
    d.click("export.video.fps");
    d.click("export.video.fps.option.11");
    assert_eq!(d.app().ui.export.settings.frame_rate, Some(FrameRate::FPS_119_88));
}

#[test]
fn export_button_locks_and_cancels_during_active_export() {
    let mut d = Driver::new("lock_test");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 24-bit", "location": loc, "fileName": "lock_test", "range": "custom", "customStart": 0.0, "customEnd": 20.0}}));
    d.frames(2);
    let prog = std::sync::Arc::new(filmcraft_export::Progress::default());
    let res = std::sync::Arc::new(std::sync::Mutex::new(None));
    let job = filmcraft_engine::Job { id: 999, label: "Export lock_test.wav".into(), progress: prog.clone(), result: res.clone() };
    d.app().session.jobs.push(job);
    d.frames(2);

    // Record jobs count before clicking cancel
    let jobs_before = d.app().session.jobs.len();
    // Clicking export.button while an export job is running cancels the active job
    d.click("export.button");
    d.frames(2);
    assert!(prog.cancel.load(std::sync::atomic::Ordering::Relaxed), "the running export was cancelled");
    assert_eq!(d.app().session.jobs.len(), jobs_before, "cancelling the active export does not dispatch another job");
}

/// #2749: with In/Out marks on the sequence, Export starts on Source In/Out (as Premiere does);
/// without, on Entire Source. A Range chosen afterwards stays until the marks change.
#[test]
fn the_export_range_follows_the_sequence_marks() {
    let mut d = Driver::new("range-marks");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.range, "entire", "no marks: the whole sequence");
    d.ok("ui.set", json!({"mode": "edit"}));
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    d.exec("markers.markOut", json!({"seconds": 2.0}));
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.range, "inOut", "marks set: their range");
    // chosen by hand (an agent here), it stays
    d.ok("ui.set", json!({"export": {"range": "entire"}}));
    d.frames(3);
    assert_eq!(d.app().ui.export.range, "entire", "a chosen Range stays");
    // the marks move: the Range follows them again
    d.exec("markers.markOut", json!({"seconds": 3.0}));
    d.frames(2);
    assert_eq!(d.app().ui.export.range, "inOut");
}

/// Preferences ▸ General ▸ "Show a progress window while exporting or rendering" (#1192): a window
/// with the running job's bar and a Cancel, closed for that job by its close button.
#[test]
fn a_progress_window_shows_the_running_job_when_the_preference_is_on() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window");
    let job = Job { id: 901, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() };
    d.app().session.export_offline.insert(901, Default::default());
    job.progress.total.store(1000, Ordering::Relaxed);
    job.progress.done.store(250, Ordering::Relaxed);
    d.app().session.jobs.push(job);
    d.frames(4);
    assert!(!d.has("progress.window"), "off by default: only the status bar shows the job");
    d.app().session.prefs.general.show_progress_window = true;
    d.frames(4);
    assert!(d.has("progress.window"), "the window shows the running job");
    assert!(d.has("progress.window.bar") && d.has("progress.window.cancel"));
    // Cancel asks the job to stop and closes the window for it
    d.click("progress.window.cancel");
    assert!(d.app().session.jobs[0].progress.cancel.load(Ordering::Relaxed));
    d.frames(3);
    assert!(!d.has("progress.window"));
}

/// The progress window is offered where the export starts and next to the status bar's bar, not
/// only in Preferences (#1192).
#[test]
fn the_export_window_and_the_status_bar_offer_the_progress_window() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-offer");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    assert!(d.has("export.progressWindow"), "the Export window has the switch");
    let rect = |d: &mut Driver, id: &str| {
        let v = d.ok("ui.elements", json!({"prefix": id}));
        let r = v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).unwrap()["rect"].clone();
        let n = |i: usize| r[i].as_f64().unwrap() as f32;
        egui::Rect::from_min_size(egui::pos2(n(0), n(1)), egui::vec2(n(2), n(3)))
    };
    // in English and in French, one of the longest translations of its label
    for language in ["french", "english"] {
        let (switch, queue, export) = (rect(&mut d, "export.progressWindow"), rect(&mut d, "export.sendToQueue"), rect(&mut d, "export.button"));
        assert!(!switch.intersects(queue) && !switch.intersects(export), "the switch {switch:?} clears the buttons {queue:?} {export:?}");
        d.ok("ui.menu.invoke", json!({"id": format!("app.language.{language}")}));
        d.frames(4);
    }
    assert!(!d.app().session.prefs.general.show_progress_window);
    d.click("export.progressWindow");
    assert!(d.app().session.prefs.general.show_progress_window, "it turns the preference on");
    d.click("export.progressWindow");
    assert!(!d.app().session.prefs.general.show_progress_window, "and off");
    // with the preference off, the status bar's own button opens the window for the running job
    let job = Job { id: 902, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() };
    d.app().session.export_offline.insert(902, Default::default());
    job.progress.total.store(1000, Ordering::Relaxed);
    job.progress.done.store(100, Ordering::Relaxed);
    d.app().session.jobs.push(job);
    d.frames(4);
    assert!(d.has("status.job.window"), "the status bar offers it");
    assert!(!d.has("progress.window"));
    d.click("status.job.window");
    d.frames(2);
    assert!(d.has("progress.window"), "one click opens it");
}

/// The progress window does not depend on the status bar: with the bar hidden the preference
/// still shows it (#1192).
#[test]
fn the_progress_window_also_shows_when_the_status_bar_is_hidden() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-no-status-bar");
    d.app().ui.show_status_bar = false;
    d.app().session.prefs.general.show_progress_window = true;
    let job = Job { id: 903, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() };
    d.app().session.export_offline.insert(903, Default::default());
    job.progress.total.store(1000, Ordering::Relaxed);
    job.progress.done.store(250, Ordering::Relaxed);
    d.app().session.jobs.push(job);
    d.frames(4);
    assert!(d.has("progress.window"), "the window shows the running job without a status bar");
}

/// Only an export or a preview render gets the window and the status bar's button for it, and the
/// window says which job it is (#1192).
#[test]
fn the_progress_window_is_for_exports_and_renders_and_names_the_job() {
    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-kinds");
    d.app().session.prefs.general.show_progress_window = true;
    let job = |id, label: &str| Job { id, label: label.into(), progress: Default::default(), result: Default::default() };
    d.app().session.jobs.push(job(910, "Synthesizing narration"));
    d.frames(4);
    assert!(!d.has("progress.window"), "a narration job gets no window");
    assert!(d.has("status.job.progress") && !d.has("status.job.window"), "nor an offer for one");
    d.app().session.jobs.push(job(911, "Export clip.mp4"));
    d.app().session.export_offline.insert(911, Default::default());
    d.app().session.jobs.push(job(912, "Downloading voice"));
    d.frames(4);
    assert!(d.has("progress.window"), "the export is still windowed under a later narration job");
    let label = d.ok("ui.elements", json!({"prefix": "progress.window"}));
    assert!(label.to_string().contains("Export clip.mp4"), "the window names the job: {label}");
}

/// Closing one job's window keeps it closed when another job's window was closed before it (#1192).
#[test]
fn each_closed_progress_window_stays_closed() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-closed");
    d.app().session.prefs.general.show_progress_window = true;
    let start = |d: &mut Driver, id: u64| {
        let job = Job { id, label: format!("Export {id}.mp4"), progress: Default::default(), result: Default::default() };
        d.app().session.jobs.push(job);
        d.app().session.export_offline.insert(id, Default::default());
        d.frames(4);
    };
    start(&mut d, 920);
    d.click("progress.window.cancel");
    d.frames(3);
    assert!(!d.has("progress.window"));
    start(&mut d, 921);
    assert!(d.has("progress.window"), "a new job opens its own window");
    d.click("progress.window.cancel");
    d.frames(3);
    assert!(!d.has("progress.window"));
    // the second job ends; the first is the running one again but its window stays closed
    d.app().session.jobs[1].progress.finished.store(true, Ordering::Relaxed);
    d.frames(4);
    assert!(!d.has("progress.window"), "the first job's window was closed");
}

/// Closing the window of the newer of two exports closes that one only: the older one's window
/// takes its place (#1192).
#[test]
fn closing_a_newer_jobs_progress_window_leaves_the_older_jobs_window() {
    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-older");
    d.app().session.prefs.general.show_progress_window = true;
    for id in [930, 931] {
        d.app().session.jobs.push(Job { id, label: format!("Export {id}.mp4"), progress: Default::default(), result: Default::default() });
        d.app().session.export_offline.insert(id, Default::default());
    }
    d.frames(4);
    let label = d.ok("ui.elements", json!({"prefix": "progress.window"}));
    assert!(label.to_string().contains("Export 931.mp4"), "the newest job's window: {label}");
    d.click("progress.window.cancel");
    d.frames(3);
    let label = d.ok("ui.elements", json!({"prefix": "progress.window"}));
    assert!(label.to_string().contains("Export 930.mp4"), "the older job keeps its window: {label}");
}

/// With the preference off, a voice download started after an export leaves the export's window
/// one click away in the status bar (#1192).
#[test]
fn the_status_bar_offers_the_export_window_under_a_later_job() {
    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-offer-under");
    let job = |id, label: &str| Job { id, label: label.into(), progress: Default::default(), result: Default::default() };
    d.app().session.jobs.push(job(940, "Export clip.mp4"));
    d.app().session.export_offline.insert(940, Default::default());
    d.app().session.jobs.push(job(941, "Downloading voice"));
    d.frames(4);
    assert!(d.has("status.job.window"), "the status bar offers it");
    assert!(!d.has("progress.window"));
    d.click("status.job.window");
    d.frames(2);
    let label = d.ok("ui.elements", json!({"prefix": "progress.window"}));
    assert!(label.to_string().contains("Export clip.mp4"), "one click opens the export's window: {label}");
}

/// The progress window is moved by its title bar and stays where it is put (#1192).
#[test]
fn the_progress_window_stays_where_it_is_dragged() {
    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-drag");
    d.app().session.prefs.general.show_progress_window = true;
    d.app().session.jobs.push(Job { id: 950, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() });
    d.app().session.export_offline.insert(950, Default::default());
    d.frames(4);
    let [x, y, _, _] = d.expect_rect("progress.window");
    // the title bar, left of the close button
    let from = json!({"x": x + 40.0, "y": y + 10.0});
    d.ok("ui.drag", json!({"from": from, "to": {"x": x + 160.0, "y": y + 90.0}, "steps": 12}));
    d.frames(6);
    let [x1, y1, _, _] = d.expect_rect("progress.window");
    // within the few points the pointer moves before a press becomes a drag
    assert!((x1 - x - 120.0).abs() < 6.0 && (y1 - y - 80.0).abs() < 6.0, "the window moved with the drag: {x},{y} to {x1},{y1}");
    d.frames(10);
    assert_eq!(d.expect_rect("progress.window")[..2], [x1, y1], "and stays there");
}

/// A window asked for from the status bar is for that job only: once it ends, the next job's
/// window waits to be asked for again (#1192).
#[test]
fn a_progress_window_asked_for_ends_with_its_job() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-asked-ends");
    d.app().session.jobs.push(Job { id: 960, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() });
    d.app().session.export_offline.insert(960, Default::default());
    d.frames(4);
    d.click("status.job.window");
    d.frames(2);
    assert!(d.has("progress.window"));
    d.app().session.jobs[0].progress.finished.store(true, Ordering::Relaxed);
    d.frames(4);
    assert_eq!(d.app().ui.progress_window_asked, None, "the request ended with its job");
}

/// Cancelling an export from its progress window leaves a preview render that is still running
/// to play when it is done (#1192).
#[test]
fn cancelling_an_export_from_its_window_keeps_play_after_render() {
    use std::sync::atomic::Ordering;

    use filmcraft_engine::Job;
    let mut d = Driver::new("progress-window-cancel-render");
    d.app().session.prefs.general.show_progress_window = true;
    d.app().session.jobs.push(Job { id: 970, label: "Rendering previews".into(), progress: Default::default(), result: Default::default() });
    d.frames(4);
    d.app().session.jobs.push(Job { id: 971, label: "Export clip.mp4".into(), progress: Default::default(), result: Default::default() });
    d.app().session.export_offline.insert(971, Default::default());
    d.frames(4);
    let label = d.ok("ui.elements", json!({"prefix": "progress.window"}));
    assert!(label.to_string().contains("Export clip.mp4"), "the export's window: {label}");
    d.click("progress.window.cancel");
    assert!(d.app().session.jobs[1].progress.cancel.load(Ordering::Relaxed));
    assert!(!d.app().playback.playing);
    d.app().session.jobs[0].progress.finished.store(true, Ordering::Relaxed);
    d.frames(4);
    assert!(d.app().playback.playing, "the render played when it was done");
}
