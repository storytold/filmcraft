//! Headless UI tests of Export mode (M6.5): the settings column and summary, the Preset Manager
//! (search, favourites, save, apply), the export queue panel (send, reorder, cancel, start, retry),
//! the Export button and the header's Quick Export popup.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `export-*.png` there; without it no GPU is needed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, save_snapshot, start, with_snapshots};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::{Value, json};

driver! {
    Driver {
        dir: PathBuf,
        files: Arc<ScriptedFiles>,
    };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new(name: &str) -> Self {
        Self::on(name, builder())
    }

    /// [`Driver::new`] in a harness with settings of its own.
    fn on(name: &str, harness: egui_kittest::HarnessBuilder<FilmcraftApp>) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/export-tests").join(format!("ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let mut s = demo_session();
        s.export_presets.set_dir(&dir.join("data"));
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let harness = with_snapshots(harness).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, dir, files })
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

    fn answer_pick(&mut self, answer: Picked) {
        assert!(self.files.answer(answer).is_some());
        for _ in 0..10 {
            self.frames(1);
            if self.files.open() == 0 && !self.app().pending_pick() {
                return;
            }
        }
        panic!("save continuation did not finish");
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
fn export_offers_to_burn_captions_that_would_be_omitted() {
    let mut d = Driver::new("caption-omission");
    let track = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": track, "seconds": 3, "durationSeconds": 1, "text": "Title in range"}));
    let folder = d.path("");
    d.ok("ui.set", json!({"mode": "export", "export": {"location": folder, "fileName": "captioned"}}));
    d.frames(3);
    let warning = "export.captions.warning";
    assert!(d.has(warning));

    d.ok("ui.set", json!({"export": {"range":"custom","customStart":0.0,"customEnd":2.0}}));
    d.frames(3);
    assert!(!d.has(warning), "the cue is outside the export range");
    d.ok("ui.set", json!({"export": {"customStart":2.5,"customEnd":3.5,"settings":{"captionSidecar":"srt"}}}));
    d.frames(3);
    assert!(!d.has(warning), "the preset is exporting a caption sidecar");

    d.exec("captions.setTrack", json!({"track":track,"enabled":false}));
    d.ok("ui.set", json!({"export": {"settings":{"captionSidecar":null}}}));
    d.frames(3);
    assert!(!d.has(warning), "the cue is on a hidden track");
    d.exec("captions.setTrack", json!({"track":track,"enabled":true}));
    d.frames(3);
    assert!(d.has(warning));
    assert!(!d.app().ui.export.settings.burn_captions, "the warning leaves the omission choice alone");
    let notice_id = d.harness.get_by_label("Captions in this range will be omitted.").accesskit_node().id();
    let burn = "Burn Captions Into Video";
    d.harness.get_by_role_and_label(egui::Role::Button, burn).focus();
    d.frames(3);
    assert!(d.harness.get_by_role_and_label(egui::Role::Button, burn).is_focused());
    d.harness.key_press(egui::Key::Enter);
    d.frames(3);
    assert!(!d.has(warning));
    assert!(d.harness.get_by_role_and_label(egui::Role::Button, "Send to Queue").is_focused(), "focus stays with the export controls");
    let notice = d.harness.get_by_label("Caption burning is enabled.").accesskit_node();
    assert_eq!(notice.id(), notice_id, "the existing live region announces the setting change");
    assert_eq!(notice.live(), egui::accesskit::Live::Polite);
    d.harness.key_press(egui::Key::Enter);
    d.frames(3);
    let queued = &d.app().session.export_queue.items[0].settings;
    assert!(queued.burn_captions, "the action reaches the queued video export");
    assert!(queued.caption_sidecar.is_none());
}

#[test]
fn caption_notices_follow_the_text_that_export_keeps() {
    let mut d = Driver::new("caption-notices");
    let warning = "export.captions.warning";
    let burning = "Caption burning is enabled.";
    d.ok("ui.set", json!({"mode": "export", "export": {"range":"custom","customStart":2.5,"customEnd":3.5,"settings":{"burnCaptions":true}}}));
    d.frames(3);
    assert!(d.harness.query_by_label(burning).is_none(), "no captions, so burning has nothing to report");

    // New tracks are inserted on top, so the track created last is the sidecar's.
    let second = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    let first = d.exec("captions.newTrack", json!({"format": "Subtitle"}))["track"].as_u64().unwrap();
    d.exec("captions.add", json!({"track": second, "seconds": 3, "durationSeconds": 1, "text": "Second track"}));
    d.frames(3);
    assert!(d.harness.query_by_label(burning).is_some(), "burning draws the second track");

    d.ok("ui.set", json!({"export": {"settings":{"burnCaptions":false,"captionSidecar":"srt"}}}));
    d.frames(3);
    assert!(d.has(warning), "the sidecar holds only the first track");
    let burn = "Burn Captions Into Video";
    d.harness.get_by_role_and_label(egui::Role::Button, burn).focus();
    d.frames(3);
    d.harness.key_press(egui::Key::Enter);
    d.frames(3);
    let settings = &d.app().ui.export.settings;
    assert!(settings.burn_captions && settings.caption_sidecar.is_none(), "burning replaces the sidecar, as the Captions menu does");
    d.ok("ui.set", json!({"export": {"settings":{"burnCaptions":false,"captionSidecar":"srt"}}}));
    d.frames(3);
    d.exec("captions.add", json!({"track": first, "seconds": 3, "durationSeconds": 1, "text": "First track"}));
    d.exec("captions.setTrack", json!({"track": second, "enabled": false}));
    d.frames(3);
    assert!(!d.has(warning), "the only visible text is in the sidecar");
}

#[test]
fn export_mode_settings_and_summary() {
    let mut d = Driver::new("settings");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(4);
    // the default preset and the file name from the sequence
    let st = d.ok("ui.inspect", json!({}))["ui"]["export"].clone();
    assert_eq!(st["preset"], filmcraft_engine::export::presets::DEFAULT_PRESET);
    assert!(!st["fileName"].as_str().unwrap().is_empty());
    // a 4K preset shows in the summary
    d.ok("ui.set", json!({"export": {"preset": "YouTube 2160p 4K Ultra HD"}}));
    d.frames(3);
    let sum = d.ok("ui.elements", json!({"prefix": "export.summary.video"}))[0]["label"].as_str().unwrap().to_string();
    let (width, height) = d.app().ui.export.settings.frame_size.unwrap();
    assert!(sum.contains(&width.to_string()) && sum.contains(&height.to_string()), "{sum}");
    // editing a setting turns the preset into Custom
    d.click("export.video.maxQuality");
    assert_eq!(d.app().ui.export.preset, "Custom");
    assert!(d.app().ui.export.settings.max_render_quality);
    d.snapshot("export-mode");
}

thread_local! {
    /// Whether this test thread has a hardware H.264 encoder that takes constant QP.
    static H264_CQP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[test]
fn a_control_change_that_takes_constant_qp_away_leaves_a_mode_the_export_takes() {
    use filmcraft_engine::export::{BitrateMode, Format, H264Profile, HardwareEncoding};
    H264_CQP.with(|on| on.set(true));
    filmcraft_engine::export::register_cqp_probe(Format::H264, || H264_CQP.with(std::cell::Cell::get));
    let mut d = Driver::new("cqp");
    d.ok("ui.set", json!({"mode": "export"}));
    for control in ["export.video.maxQuality", "export.video.hardwareEncoding", "export.video.intraOnly"] {
        let s = &mut d.app().ui.export.settings;
        s.format = Format::H264;
        s.h264_profile = H264Profile::High;
        s.h264_intra_only = false;
        s.hardware_encoding = HardwareEncoding::Auto;
        s.bitrate_mode = BitrateMode::Cqp;
        d.frames(4);
        d.click(control);
        let mode = d.app().ui.export.settings.bitrate_mode;
        if control == "export.video.maxQuality" {
            assert_eq!(mode, BitrateMode::Cqp, "a change that keeps constant QP on offer keeps it");
        } else {
            assert_ne!(mode, BitrateMode::Cqp, "{control} takes constant QP away");
            assert!(d.app().ui.export.settings.validate().is_ok(), "{control}: {:?}", d.app().ui.export.settings.validate());
        }
    }
}

#[test]
fn a_format_shows_its_own_video_and_audio_rows() {
    let mut d = Driver::new("format-rows");
    for (format, shown, hidden) in [
        ("gif", &["export.video.alpha"][..], &["export.section.audio", "export.video.profile"][..]),
        ("h264", &["export.video.profile", "export.video.level", "export.video.hardwareEncoding", "export.audio.sampleRate"][..], &["export.video.alpha"][..]),
        (
            "hevc",
            &["export.video.bitrateMode", "export.audio.sampleRate"][..],
            &["export.video.profile", "export.video.level", "export.video.hardwareEncoding"][..],
        ),
        ("wav", &["export.audio.sampleRate", "export.audio.bits"][..], &["export.video.alpha", "export.video.profile"][..]),
    ] {
        d.ok("ui.set", json!({"mode":"export", "export":{"settings":{"format":format}}}));
        d.frames(4);
        for id in shown {
            assert!(d.has(id), "{format}: missing {id}");
        }
        for id in hidden {
            assert!(!d.has(id), "{format}: unexpected {id}");
        }
        if format == "gif" {
            assert!(!d.app().ui.export.settings.keeps_alpha());
            d.click("export.video.alpha");
            assert!(d.app().ui.export.settings.keeps_alpha());
            assert!(d.has("export.video.alpha.hint"));
            d.click("export.video.alpha");
            assert!(!d.app().ui.export.settings.keeps_alpha());
        }
        if format == "hevc" && !filmcraft_engine::export::available(filmcraft_engine::export::Format::Hevc) {
            let why = d.find_element("export.format.unavailable").unwrap()["label"].as_str().unwrap().to_owned();
            assert!(why.contains("H.265") && why.contains("H.264"), "{why}");
        }
    }
}

#[test]
fn uncompressed_export_keeps_audio_toggle_and_shows_metadata() {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT as _, Queryable as _};

    let mut d = Driver::new("uncompressed-settings");
    d.ok("ui.set", json!({"mode":"export", "export":{"settings":{"format":"uncompressed"}}}));
    d.frames(4);
    assert!(d.has("export.video.uncompressedPixelFormat"));
    assert!(d.app().ui.export.settings.include_audio);
    d.click("export.audio.include");
    assert!(!d.app().ui.export.settings.include_audio);
    let checkbox = d.harness.get_by_role_and_label(Role::CheckBox, "Export Audio");
    assert_eq!(checkbox.accesskit_node().toggled(), Some(Toggled::False));
    d.click("export.audio.include");
    assert!(d.app().ui.export.settings.include_audio);
    d.click("export.section.metadata");
    assert!(d.has("export.metadata.title"));
    d.snapshot("export-uncompressed");
}

#[test]
fn preset_manager_search_favourite_save_apply() {
    let mut d = Driver::new("manager");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.click("export.preset.more");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "presetManager"));
    // a `ui.set` of other export fields leaves the open manager working: its Save and OK below still apply
    d.ok("ui.set", json!({"export": {"fileName": "patched"}}));
    d.frames(2);
    assert_eq!(d.app().ui.export.file_name, "patched");
    // favourite with the star, on the row the browser's search brings into view
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "query", "value": "ProRes 422 LT"}));
    d.frames(3);
    d.click("presetManager.item.Apple ProRes 422 LT.mark");
    assert!(d.app().session.export_presets.is_favorite("Apple ProRes 422 LT"));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "query", "value": ""}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "favoritesOnly", "value": true}));
    d.frames(3);
    assert!(d.has("presetManager.item.Apple ProRes 422 LT"));
    assert!(!d.has("presetManager.item.Apple ProRes 422 HQ"));
    d.snapshot("export-preset-manager");
    // save the current settings as a user preset
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "favoritesOnly", "value": false}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "saveName", "value": "My Review"}));
    d.frames(2);
    d.click("presetManager.save");
    assert!(d.app().session.export_presets.find("My Review").is_some());
    assert!(d.dir.join("data/export-presets.json").exists(), "persisted in the data directory");
    // select + OK applies
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "selected", "value": "Apple ProRes 422 LT"}));
    d.frames(2);
    d.click("presetManager.ok");
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "presetManager"), "closed on OK");
    assert_eq!(d.app().ui.export.preset, "Apple ProRes 422 LT");
    assert_eq!(d.app().ui.export.settings.format, filmcraft_engine::export::Format::ProRes);
    assert_eq!(d.app().ui.export.settings.prores_profile, "lt");
    // delete the user preset through the manager
    d.click("export.preset.more");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "selected", "value": "My Review"}));
    d.frames(2);
    d.click("presetManager.delete");
    assert!(d.app().session.export_presets.find("My Review").is_none());
    d.click("presetManager.cancel");
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "presetManager"));
}

/// Retry from a row shows the engine's warning: a typed version number replaces a file made at its name since.
#[test]
fn queue_panel_retry_says_what_it_replaces() {
    let mut d = Driver::new("queue-retry-warning");
    d.ok("ui.set", json!({"mode": "export"}));
    // a GIF of this length is still encoding when the status line is read
    let p = json!({"format": "gif", "path": d.path("clip.gif"), "versionNumber": 3, "range": "custom", "startSeconds": 0, "endSeconds": 30, "scale": 0.125});
    let id = d.exec("export.queue.add", p)["added"][0].as_u64().unwrap();
    d.exec("export.queue.cancel", json!({"id": id}));
    std::fs::write(d.path("clip_r3.gif"), b"made meanwhile").unwrap();
    d.frames(2);
    d.click(&format!("export.queue.item.{id}.retry"));
    let status = d.app().ui.status.clone();
    assert!(status.contains("clip_r3.gif"), "{status}");
    d.exec("export.queue.cancel", json!({"wait": true}));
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
fn export_panels_follow_the_preference_until_each_folder_is_chosen() {
    let mut d = Driver::new("default-output-folder");
    d.ok("ui.set", json!({"mode": "export", "export": {"fileName": "delivery"}}));
    d.frames(3);
    let fallback = d.app().ui.export.location.clone();
    let first = d.path("first renders");
    // The General page measures every language's own name, which only craft-fonts' CJK faces draw here; without them
    // let those glyphs draw as boxes instead of panicking on them.
    if !filmcraft_text::fonts::CRAFT_FONTS.iter().any(|font| font.scripts.contains(&"Jpan")) {
        d.harness.ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
    }
    d.menu("app.settings.general");
    assert!(d.has("settings.general.defaultOutputFolder"), "the Default Output Folder row is on the General page");
    d.click("settings.general.defaultOutputFolder.browse");
    d.answer_pick(Picked::Paths(vec![PathBuf::from(&first)]));
    assert_eq!(d.app().ui.export.location, fallback, "Preferences still holds a draft");
    d.click("settings.ok");
    assert_eq!(PathBuf::from(&d.app().ui.export.location), PathBuf::from(&first));
    d.click("export.sendToQueue");
    let queued = d.queue();
    assert_eq!(Path::new(queued[0]["path"].as_str().unwrap()).parent(), Some(Path::new(&first)));

    d.click("header.quickExport");
    d.ok("ui.set", json!({"export": {"quickPath": "teaser", "quickPreset": "Waveform Audio 48 kHz 16-bit"}}));
    d.frames(2);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), Path::new(&first).join("teaser.wav"));
    let second = d.path("second renders");
    let key = "general.defaultOutputFolder";
    d.exec("prefs.set", json!({"key": key, "value": second}));
    d.frames(3);
    assert_eq!(PathBuf::from(&d.app().ui.export.location), PathBuf::from(&second));
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), Path::new(&second).join("teaser.wav"));

    let explicit = d.path("chosen");
    let quick = Path::new(&explicit).join("trailer.wav");
    d.ok("ui.set", json!({"export": {"location": explicit, "quickPath": quick}}));
    d.exec("prefs.set", json!({"key": key, "value": ""}));
    d.frames(3);
    assert_eq!(PathBuf::from(&d.app().ui.export.location), PathBuf::from(&explicit));
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), quick);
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
    assert!(d.has("quickExport.path"));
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
    assert!(!d.has("quickExport.path"), "closes on Export");
    d.wait_until("quick export", |d| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed)));
    assert!(Path::new(&quick).exists(), "{quick}");
    assert_eq!(d.app().session.export_queue.quick_preset.as_deref(), Some("Match Source – Adaptive Low Bitrate"));
}

/// A preset favourited after Quick Export was opened and closed is in its list when it opens again, as the popup is
/// closed both by the app's state and by Escape.
#[test]
fn quick_export_lists_a_preset_favourited_after_it_was_opened() {
    let mut d = Driver::new("quick-favourite");
    let favourite = "quickExport.preset.Apple ProRes 422 LT";
    d.click("header.quickExport");
    assert!(d.has("quickExport.path"), "the popup opened");
    assert!(!d.has(favourite), "a preset not yet favourited is not offered");
    d.ok("ui.set", json!({"export": {"quickOpen": false}}));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert!(!d.has("quickExport.path"), "the popup closed");
    d.exec("export.presets.favorite", json!({"name": "Apple ProRes 422 LT", "favorite": true}));
    d.click("header.quickExport");
    assert!(d.has("quickExport.path"), "the popup opened again");
    assert!(d.has(favourite), "the favourite is offered: {:?}", d.ids("quickExport.preset"));
    d.click("quickExport.close");
    d.exec("export.presets.favorite", json!({"name": "Apple ProRes 422 LT", "favorite": false}));
    d.click("header.quickExport");
    assert!(!d.has(favourite), "an unfavourited preset leaves the list");
}

#[test]
fn quick_export_file_name_can_be_typed_and_the_folder_link_opens_the_save_dialog() {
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
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), start);
    d.ok("ui.type", json!({"text": "renamed"}));
    d.frames(2);
    let typed = PathBuf::from(&d.app().ui.export.quick_path);
    assert_eq!(typed, start.parent().unwrap().join("renamed.wav"));
    // the folder link asks the save dialog, seeded with the whole path; cancelling changes nothing
    d.click("quickExport.location");
    let request = d.files.requests().last().cloned().expect("save requested");
    assert_eq!(request.file_name.as_deref(), typed.file_name().and_then(|n| n.to_str()));
    assert_eq!(request.directory.as_deref(), typed.parent());
    assert_eq!(request.suggested_extension.as_deref(), Some("wav"));
    assert!(request.filters.iter().any(|f| f.extensions.iter().any(|e| e == "wav")));
    d.answer_pick(Picked::Cancelled);
    assert_eq!(PathBuf::from(&d.app().ui.export.quick_path), typed);
    assert!(d.has("quickExport.path"), "the popup stays open");
    // a chosen path is applied and shown; another format's extension follows the preset
    d.click("quickExport.location");
    let selected = d.dir.join("picked.mp4");
    d.answer_pick(Picked::Saved { path: selected, file_type: None });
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
    assert!(!d.app().ui.export.file_name.is_empty(), "the sequence refills the empty name");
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
    let open_sizes = |d: &mut Driver| {
        if !d.has("export.audio.bits.option.0") {
            d.click("export.audio.bits");
        }
    };
    // a greyed-out size is reported disabled, and a click on it reaches the list, which refuses it
    let click_greyed = |d: &mut Driver, id: &str| {
        let found = d.ok("ui.elements", json!({"prefix": id}));
        let entry = found.as_array().and_then(|els| els.iter().find(|e| e["id"] == id)).cloned();
        assert_eq!(entry.as_ref().map(|e| e["enabled"].clone()), Some(json!(false)), "{id} is greyed out: {found}");
        d.click(id);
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
    click_greyed(&mut d, "export.audio.bits.option.3");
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
    click_greyed(&mut d, "export.audio.bits.option.3");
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
    // A press on the picture, which takes no click, leaves Space to the transport.
    let picture = d.element_rect("export.preview").expect("the preview picture");
    d.ok("ui.click", json!({"x": picture[0] + picture[2] / 2.0, "y": picture[1] + picture[3] / 2.0}));
    d.frames(2);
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
fn export_button_locks_and_cancels_during_active_export() {
    let mut d = Driver::new("lock_test");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 24-bit", "location": loc, "fileName": "lock_test", "range": "custom", "customStart": 0.0, "customEnd": 20.0}}));
    d.frames(2);
    let prog = std::sync::Arc::new(filmcraft_export::Progress::default());
    let res = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut job = filmcraft_engine::Job::new(999, "Export lock_test.wav".into(), filmcraft_engine::JobKind::Export);
    job.progress = prog.clone();
    job.result = res.clone();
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

/// #4040: while the queue encodes, the settings, the range and Send to Queue stay usable, so more
/// ranges can be queued; Export waits for the queue. An Export still locks them all (#2670).
#[test]
fn more_can_be_queued_while_the_queue_encodes() {
    use filmcraft_engine::export_tools::QueueStatus;
    use filmcraft_engine::{Job, JobKind};
    let mut d = Driver::new("queue-busy");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    let set = |d: &mut Driver, name: &str, start: f64| {
        d.ok(
            "ui.set",
            json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": name, "range": "custom", "customStart": start, "customEnd": start + 0.25}}),
        );
        d.frames(2);
    };
    set(&mut d, "first", 0.0);
    d.click("export.sendToQueue");
    assert_eq!(d.queue().len(), 1, "the first range is queued");
    // the queue encodes its first item
    d.app().session.jobs.push(Job::new(901, "Queue: first".into(), JobKind::Queue));
    {
        let q = &mut d.app().session.export_queue;
        q.running = true;
        q.items[0].status = QueueStatus::Encoding;
        q.items[0].job = Some(901);
    }
    d.frames(3);
    assert!(d.app().session.export_queue.is_active());
    // a new range and name go to the queue as a second item
    set(&mut d, "second", 1.0);
    d.click("export.sendToQueue");
    let items = d.queue();
    assert_eq!(items.len(), 2, "Send to Queue works while the queue encodes: {items:?}");
    assert_eq!(items[1]["status"], "ready");
    assert!(items[1]["path"].as_str().unwrap().contains("second"), "{}", items[1]);
    assert_eq!(items[0]["status"], "encoding", "the encoding item is untouched");
    // Export waits for the queue
    let jobs = d.app().session.jobs.len();
    d.click("export.button");
    assert_eq!(d.app().session.jobs.len(), jobs, "Export does not start next to the queue");
    // an Export locks Send to Queue
    d.app().session.jobs.push(Job::new(902, "Export third.wav".into(), JobKind::Export));
    d.frames(2);
    set(&mut d, "third", 2.0);
    d.click("export.sendToQueue");
    assert_eq!(d.queue().len(), 2, "nothing is queued while an Export runs");
}

/// A queue item encoding at 25 %, its job doing 50 units a second with 750 left: the status bar
/// shows the percentage and the time left, and the item's row shows the same time left.
#[test]
fn the_status_bar_and_the_queue_show_the_time_left() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use filmcraft_engine::export_tools::QueueStatus;
    use filmcraft_engine::{Job, JobKind};
    let mut d = Driver::new("eta");
    d.ok("ui.set", json!({"mode": "export"}));
    d.frames(3);
    d.exec(
        "export.queue.add",
        json!({"preset": "Waveform Audio 48 kHz 16-bit", "path": d.path("eta.wav"), "range": "custom", "startSeconds": 0.0, "endSeconds": 0.25}),
    );
    let job = Job::new(900, "Exporting".into(), JobKind::Queue);
    job.progress.total.store(1000, Ordering::Relaxed);
    // Readings from the near future: the app reads the real clock, which is then behind them.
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
    let item = d.queue().into_iter().next().unwrap();
    assert_eq!(item["status"], "encoding");
    let eta = item["etaSeconds"].as_f64().unwrap_or_else(|| panic!("the encoding item has a time left: {item}"));
    assert!((eta - 15.0).abs() < 0.5, "750 units left at 50 a second: {item}");
    let bar = d.ok("ui.elements", json!({"prefix": "status.job.progress"}));
    let bar = bar.as_array().and_then(|bars| bars.first()).cloned().unwrap_or_default();
    assert!(bar["value"].as_str().is_some_and(|value| value.contains("25")), "the status bar's job shows its percentage: {bar}");
    // The status bar writes the time left as the interface's clock of the job's estimate, a part second as a whole one.
    let clock = filmcraft_ui_egui::i18n::I18N.format().clock(Duration::from_secs(eta.ceil() as u64));
    use egui_kittest::kittest::{By, Queryable as _};
    let shown = d.harness.query_all(By::new().predicate(|a| a.label().is_some_and(|text| text.contains(clock.as_str())))).count();
    assert!(shown > 0, "the status bar shows the time left {clock:?}");
    // The queue's narrow column keeps the item's time left: it is the status, "Encoding 25% · 15 s left".
    let seconds = (eta.ceil() as u64).to_string();
    let says = |text: &str| text.contains("Encoding 25") && text.contains(" left") && text.contains(seconds.as_str());
    let status = d.harness.query_all(By::new().predicate(|a| [a.label(), a.value(), a.description()].into_iter().flatten().any(|text| says(&text)))).count();
    assert!(status > 0, "the queue item's status keeps its time left ({seconds} s)");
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

/// Whether the Version Number check box (the Export page's, or Quick Export's) is ticked, as a
/// screen reader is told.
fn version_number_ticked(d: &Driver) -> bool {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT as _, Queryable as _};
    d.harness.get_by_role_and_label(Role::CheckBox, "Version Number").accesskit_node().toggled() == Some(Toggled::True)
}

/// With Version Number on, the page asks the engine for the file's name about once a second. While the page's range
/// cannot be exported (a custom range that ends before it starts) it does not ask: every ask would be an error in the
/// session's log, one more each second, without the user doing anything.
#[test]
fn version_number_with_a_range_that_cannot_be_exported_fills_no_log() {
    let mut d = Driver::new("version-bad-range");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok(
        "ui.set",
        json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip", "range": "custom", "customStart": 2.0, "customEnd": 1.0}}),
    );
    d.exec("prefs.set", json!({"key": "media.exportVersionNumber", "value": true}));
    d.frames(3);
    assert!(version_number_ticked(&d), "premise: Version Number is on");
    let errors = |d: &mut Driver| d.app().session.log.entries.iter().filter(|entry| format!("{entry:?}").contains("export.resolve")).count();
    let at_first = errors(&mut d);
    // long enough for several asks
    let started = std::time::Instant::now();
    d.wait_until("a few seconds of the page", |d| {
        d.frames(10);
        started.elapsed().as_secs_f64() > 2.5
    });
    assert_eq!(errors(&mut d), at_first, "the log got no export.resolve entries while the page was open");
    assert_eq!(at_first, 0, "and none when the page opened: {:?}", d.app().session.log.entries);
}

/// Version Number on the Export page: the check box under File Name puts the next free version
/// ending into the name the Summary shows, and the name follows the files in the folder and the
/// queue. A typed number is used for one export. The Media setting ticks the box while the page's
/// own switch is untouched. Both controls are reached and used by keyboard and have their names.
#[test]
fn version_number_toggle_names_the_export() {
    use egui_kittest::kittest::{NodeT as _, Queryable as _};

    let mut d = Driver::new("version-number");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok(
        "ui.set",
        json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip", "range": "custom", "customStart": 0.0, "customEnd": 0.25}}),
    );
    d.frames(3);
    // paths, not strings: on Windows the page writes `\` where the test folder has `/`
    let output = |d: &mut Driver| PathBuf::from(d.find_element("export.summary.output").unwrap()["label"].as_str().unwrap());
    let plain = PathBuf::from(d.path("clip.wav"));
    let version = |n: u32| plain.with_file_name(format!("clip_r{n}.wav"));
    // off: the name as it was typed, and no number to type
    assert_eq!(output(&mut d), plain);
    assert!(!version_number_ticked(&d));
    assert!(!d.has("export.versionNumber.number"));
    // the Media setting ticks the box while the page's own switch is untouched
    d.exec("prefs.set", json!({"key": "media.exportVersionNumber", "value": true}));
    d.frames(2);
    assert!(version_number_ticked(&d), "the setting switches it on");
    assert_eq!(output(&mut d), version(1));
    d.exec("prefs.set", json!({"key": "media.exportVersionNumber", "value": false}));
    d.frames(2);
    assert!(!version_number_ticked(&d));
    assert_eq!(output(&mut d), plain);
    // on: the next free version, and the number field says which
    d.click("export.versionNumber");
    assert!(version_number_ticked(&d));
    assert_eq!(d.app().ui.export.version_number, Some(true));
    assert_eq!(output(&mut d), version(1));
    let number = d.find_element("export.versionNumber.number").expect("the number field");
    assert!(number["label"].as_str().is_some_and(|name| name.starts_with("Version Number")), "{number}");
    assert!(number["value"].as_str().is_some_and(|value| value.contains('1')), "the automatic number is shown: {number}");
    assert!(d.find_element("export.versionNumber").is_some_and(|check| check["label"].as_str().is_some_and(|name| name.starts_with("Version Number"))));
    // the name follows the folder: that file appears, the next export is one higher
    std::fs::write(version(1), b"earlier").unwrap();
    d.wait_until("the next free version", |d| output(d) == version(2));
    d.snapshot("export-version-number");
    // Send to Queue queues that name, and the page moves on: the queue holds it now
    d.click("export.sendToQueue");
    let queued = d.queue();
    assert_eq!((queued.len(), queued[0]["path"].as_str().map(PathBuf::from)), (1, Some(version(2))), "{queued:?}");
    d.wait_until("the version after the queued one", |d| output(d) == version(3));
    // a typed number names the file, for one export
    d.click("export.versionNumber.number");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "7"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(2);
    assert_eq!(d.app().ui.export.version_typed, Some(7));
    assert_eq!(output(&mut d), version(7));
    d.click("export.button");
    d.wait_until("the export", |d| {
        std::fs::metadata(version(7)).is_ok_and(|m| m.len() > 44)
            && d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed))
    });
    assert!(d.app().ui.status.contains("clip_r7.wav"), "the status names the file: {}", d.app().ui.status);
    assert_eq!(d.app().ui.export.version_typed, None, "a typed number is used once");
    d.wait_until("the next free version after the typed one", |d| output(d) == version(8));
    assert_eq!(std::fs::read(version(1)).unwrap(), b"earlier", "no export wrote over the file that was there");
    assert!(!plain.exists());
    // by keyboard: Tab goes from File Name to the check box and on to the number; Space switches
    let focused = |d: &Driver, check_box: bool| {
        d.harness.query_all_by_label_contains("Version Number").any(|node| {
            let node = node.accesskit_node();
            node.is_focused() && (node.role() == egui::accesskit::Role::CheckBox) == check_box
        })
    };
    let press = |d: &mut Driver, key: &str| {
        d.ok("ui.key", json!({"key": key}));
        d.frames(2);
    };
    d.click("export.fileName");
    press(&mut d, "Tab");
    assert!(focused(&d, true), "Tab goes from File Name to the Version Number check box");
    press(&mut d, "Tab");
    assert!(focused(&d, false), "and on to its number");
    press(&mut d, "Shift+Tab");
    press(&mut d, "Space");
    assert!(!version_number_ticked(&d), "Space switches it off");
    assert_eq!(output(&mut d), plain);
    assert!(!d.has("export.versionNumber.number"));
    assert!(focused(&d, true), "the check box keeps the focus when the name above it changes");
    // an image sequence numbers its own files: the box is greyed and the page says why
    press(&mut d, "Space");
    d.ok("ui.set", json!({"export": {"preset": "PNG Sequence"}}));
    d.frames(3);
    let check = d.find_element("export.versionNumber").unwrap();
    assert_eq!(check["enabled"], false, "{check}");
    assert!(d.has("export.versionNumber.reason"));
    assert!(output(&mut d).ends_with("clip.png"), "{:?}", output(&mut d));
}

/// A typed version number is used for one Send to Queue: a second one takes the next free number, as the queue refuses
/// a number it holds.
#[test]
fn a_typed_version_number_is_used_for_one_send_to_queue() {
    let mut d = Driver::new("version-typed-queue");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip"}}));
    d.click("export.versionNumber");
    d.app().ui.export.version_typed = Some(5);
    d.frames(2);
    d.click("export.sendToQueue");
    assert_eq!(d.app().ui.export.version_typed, None);
    d.click("export.sendToQueue");
    let numbers: Vec<Option<u64>> = d.queue().iter().map(|item| item["versionNumber"].as_u64()).collect();
    assert_eq!((numbers.len(), numbers[0]), (2, Some(5)), "{numbers:?}");
    assert!(numbers[1].is_some() && numbers[1] != numbers[0], "{numbers:?}");
}

/// Escape in the number takes back what was typed: an automatic number is automatic again, and a typed one is the one
/// from before the edit.
#[test]
fn escape_in_the_version_number_restores_it() {
    let mut d = Driver::new("version-escape");
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip"}}));
    d.click("export.versionNumber");
    let output = |d: &mut Driver| PathBuf::from(d.find_element("export.summary.output").unwrap()["label"].as_str().unwrap());
    for before in [None, Some(5)] {
        d.app().ui.export.version_typed = before;
        d.frames(2);
        let named = output(&mut d);
        d.click("export.versionNumber.number");
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.ok("ui.type", json!({"text": "7"}));
        d.frames(2);
        assert_eq!(d.app().ui.export.version_typed, Some(7), "premise: a number is used while it is typed");
        d.ok("ui.key", json!({"key": "Escape"}));
        d.frames(2);
        assert_eq!(d.app().ui.export.version_typed, before);
        assert_eq!(output(&mut d), named);
    }
}

/// A number that is being typed when the page goes away stays typed when the page is back at once: the field forgets
/// the typing run, which is not an Escape.
#[test]
fn a_typed_version_number_stays_when_the_page_goes_away_during_typing() {
    // short frames: the field is remembered for half a second after it was last shown
    let mut d = Driver::on("version-page-left", builder().with_step_dt(1.0 / 60.0));
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip"}}));
    d.click("export.versionNumber");
    d.click("export.versionNumber.number");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "7"}));
    assert_eq!(d.app().ui.export.version_typed, Some(7), "premise: a number is used while it is typed");
    d.app().ui.mode = filmcraft_ui_egui::state::Mode::Edit;
    d.frames(1);
    assert!(!d.has("export.versionNumber.number"), "premise: the field is gone");
    d.app().ui.mode = filmcraft_ui_egui::state::Mode::Export;
    d.frames(3);
    assert!(d.has("export.versionNumber.number"), "premise: the field is back");
    assert_eq!(d.app().ui.export.version_typed, Some(7));
}

/// Whether a polite live region of the frame says `text`.
fn announced(d: &Driver, text: &str) -> bool {
    use egui_kittest::kittest::{By, NodeT as _, Queryable as _};
    let live = By::new().predicate(|node| node.live() == egui::accesskit::Live::Polite);
    d.harness.query_all(live).any(|region| {
        let mut nodes = vec![region];
        while let Some(node) = nodes.pop() {
            if node.accesskit_node().label().is_some_and(|label| label.contains(text)) {
                return true;
            }
            nodes.extend(node.children());
        }
        false
    })
}

/// A name that is too long with its version ending cannot be exported: the page gives the engine's reason under the
/// box, says it to a screen reader once, and names no file as the output. Without the box the plain name is back.
#[test]
fn a_refused_version_number_is_said_on_the_page() {
    use egui_kittest::kittest::Queryable as _;

    let mut d = Driver::on("version-refused", builder().with_step_dt(1.0 / 60.0));
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    let name = "n".repeat(250);
    d.ok("ui.set", json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": name}}));
    d.frames(2);
    let output = |d: &mut Driver| d.find_element("export.summary.output").unwrap()["label"].as_str().unwrap().to_string();
    assert!(output(&mut d).contains(&name) && !d.has("export.versionNumber.refused"), "premise: the plain name fits");
    let button_x = |d: &mut Driver| d.find_element("export.button").and_then(|button| button["rect"][0].as_f64());
    let plain_x = button_x(&mut d);
    assert!(plain_x.is_some());
    d.app().ui.export.version_number = Some(true);
    d.frames(2);
    let refused = d.find_element("export.versionNumber.refused").expect("the reason")["label"].as_str().unwrap().to_string();
    assert!(refused.contains("too long") && !refused.contains("export.resolve"), "{refused}");
    assert!(announced(&d, "too long"), "the reason is announced");
    assert!(!output(&mut d).contains(&name), "no file is named: {}", output(&mut d));
    assert_eq!(d.harness.query_all_by_label_contains("Will save as").count(), 0);
    d.snapshot("export-version-number-refused");
    assert_eq!(button_x(&mut d), plain_x, "the long name in the reason keeps the page's columns");
    d.frames(60);
    assert!(d.has("export.versionNumber.refused") && !announced(&d, "too long"), "it is announced once");
    d.app().ui.export.version_number = Some(false);
    d.frames(2);
    assert!(output(&mut d).contains(&name) && !d.has("export.versionNumber.refused"));
    // as do the name the export gets and the one it replaces, when they are long and fit
    let name = "n".repeat(240);
    std::fs::write(d.path(&format!("{name}_r7.wav")), b"earlier").unwrap();
    let export = &mut d.app().ui.export;
    (export.file_name, export.version_number, export.version_typed) = (name, Some(true), Some(7));
    d.frames(2);
    assert!(d.has("export.versionNumber.warning"));
    d.snapshot("export-version-number-long");
    assert_eq!(button_x(&mut d), plain_x, "the long name in the warning keeps the page's columns");
}

/// The page's warning under a typed version number names the file that is replaced: here only the caption file.
#[test]
fn a_typed_version_number_warns_of_the_caption_file_it_replaces() {
    let mut d = Driver::new("version-caption-file");
    d.exec("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello"}));
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok(
        "ui.set",
        json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip", "range": "custom", "customStart": 0.0, "customEnd": 0.25}}),
    );
    std::fs::write(d.path("clip_r7.srt"), b"earlier").unwrap();
    d.click("export.versionNumber");
    let export = &mut d.app().ui.export;
    export.version_typed = Some(7);
    export.settings.caption_sidecar = Some("srt".into());
    d.wait_until("the warning", |d| d.has("export.versionNumber.warning"));
    let warning = d.find_element("export.versionNumber.warning").unwrap()["label"].as_str().unwrap().to_string();
    assert!(warning.contains("clip_r7.srt") && !warning.contains("clip_r7.wav"), "{warning}");
}

/// The warning follows the settings that decide which files are written, although the file's own name stays the same:
/// it is there as soon as the caption file is asked for, not when the folder is looked at again.
#[test]
fn the_version_number_warning_follows_the_caption_file_setting_at_once() {
    let mut d = Driver::on("version-caption-setting", builder().with_step_dt(1.0 / 60.0));
    d.exec("captions.add", json!({"seconds": 0.0, "durationSeconds": 0.2, "text": "Hello"}));
    d.ok("ui.set", json!({"mode": "export"}));
    let loc = d.dir.to_string_lossy().to_string();
    d.ok(
        "ui.set",
        json!({"export": {"preset": "Waveform Audio 48 kHz 16-bit", "location": loc, "fileName": "clip", "range": "custom", "customStart": 0.0, "customEnd": 0.25}}),
    );
    for number in [7, 8] {
        std::fs::write(d.path(&format!("clip_r{number}.srt")), b"earlier").unwrap();
    }
    d.click("export.versionNumber");
    // a number not asked about before, so the page has a new answer: the frames below are far less than the second it
    // keeps one
    for number in [7, 8] {
        d.app().ui.export.settings.caption_sidecar = None;
        d.app().ui.export.version_typed = Some(number);
        d.frames(2);
        assert!(!d.has("export.versionNumber.warning"), "premise: no caption file is written");
        d.app().ui.export.settings.caption_sidecar = Some("srt".into());
        d.frames(2);
        assert!(d.has("export.versionNumber.warning"), "the caption file clip_r{number}.srt is replaced");
        assert!(announced(&d, &format!("clip_r{number}.srt")), "and a screen reader is told");
    }
}

/// Quick Export follows the Media setting: its Version Number box starts ticked and the export
/// takes the next free version of the name. Unticked, one export goes without; the next time the
/// popover opens the box is as the setting says again.
#[test]
fn quick_export_follows_the_version_number_setting() {
    let mut d = Driver::new("quick-version");
    d.exec("markers.markIn", json!({"seconds": 0.0}));
    d.exec("markers.markOut", json!({"seconds": 0.2}));
    let finished = |d: &mut Driver| d.app().session.jobs.iter().all(|j| j.progress.finished.load(std::sync::atomic::Ordering::Relaxed));
    let open = |d: &mut Driver| {
        d.click("header.quickExport");
        d.ok("ui.set", json!({"export": {"quickPreset": "Waveform Audio 48 kHz 16-bit", "quickPath": d.path("quick.wav")}}));
        d.frames(2);
    };
    // the setting is off: the box is there, unticked, and the export writes the plain name
    open(&mut d);
    assert!(!version_number_ticked(&d));
    d.click("quickExport.close");
    d.exec("prefs.set", json!({"key": "media.exportVersionNumber", "value": true}));
    open(&mut d);
    assert!(version_number_ticked(&d), "the box starts as the setting says");
    d.snapshot("export-quick-version-number");
    d.click("quickExport.go");
    d.wait_until("quick export", finished);
    assert!(Path::new(&d.path("quick_r1.wav")).exists() && !Path::new(&d.path("quick.wav")).exists(), "{}", d.app().ui.status);
    assert!(d.app().ui.status.contains("quick_r1.wav"), "the status names the file: {}", d.app().ui.status);
    // one export without
    open(&mut d);
    d.click("quickExport.versionNumber");
    assert!(!version_number_ticked(&d));
    d.click("quickExport.go");
    d.wait_until("quick export", finished);
    assert!(Path::new(&d.path("quick.wav")).exists(), "{}", d.app().ui.status);
    assert!(!Path::new(&d.path("quick_r2.wav")).exists());
    open(&mut d);
    assert!(version_number_ticked(&d), "and the box is back as the setting says");
}
