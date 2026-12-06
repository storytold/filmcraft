//! Headless UI tests of File ▸ Export ▸ AAF… / OMF…: the settings dialogs, driven by automation id
//! through the control channel, export through the host's save panel.

use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, driver, start};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

driver! { Driver { files: Arc<ScriptedFiles>, save_to: std::path::PathBuf } }

impl Driver {
    fn new(session: Session, save_to: std::path::PathBuf) -> Self {
        Self::with_files(session, save_to, ScriptedFiles::held())
    }

    fn with_files(session: Session, save_to: std::path::PathBuf, files: ScriptedFiles) -> Self {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let files = Arc::new(files);
        let host_files = files.clone();
        let harness = builder().build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files, save_to })
    }

    fn answer_save(&mut self, ext: &str) {
        let request = self.files.requests().last().cloned().expect("save requested");
        let name = request.file_name.expect("suggested name");
        assert!(name.ends_with(&format!(".{ext}")), "{name}");
        assert_eq!(request.suggested_extension.as_deref(), Some(ext));
        assert!(request.filters.iter().any(|filter| filter.extensions.iter().any(|e| e == ext)));
        assert!(self.files.answer(Picked::Saved { path: self.save_to.join(name), file_type: None }).is_some());
        for _ in 0..10 {
            self.frames(1);
            if self.files.open() == 0 && !self.app().pending_pick() {
                return;
            }
        }
        panic!("save continuation did not finish");
    }
}

/// A sequence "Mix" with one second of a 440 Hz tone on A1.
fn session() -> Session {
    mix(Session::default())
}

/// `s` with a sequence "Mix" holding one second of a 440 Hz tone on A1.
fn mix(mut s: Session) -> Session {
    s.execute("file.newSequence", json!({"name": "Mix", "audio": 2, "video": 1})).unwrap();
    let inter: Vec<f32> = (0..48_000)
        .flat_map(|i| {
            let x = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
            [x, x]
        })
        .collect();
    let bytes: Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&inter, 48_000).into();
    let item = filmcraft_engine::commands::import_bytes(&mut s, "/tone.wav", bytes, None).unwrap();
    s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    s
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-ix-ui-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn aaf_and_omf_export_dialogs() {
    let dir = tmp("dialogs");
    let mut d = Driver::new(session(), dir.clone());
    let items = d.ok("ui.menu.list", json!({}));
    let menu: Vec<(String, Vec<String>)> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["id"].as_str().unwrap().to_string(), i["path"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()))
        .collect();
    for id in ["file.exportAaf", "file.exportOmf"] {
        let (_, path) = menu.iter().find(|(i, _)| i == id).unwrap_or_else(|| panic!("{id} missing from the menus"));
        assert_eq!(path, &vec!["File".to_string(), "Export".to_string()]);
    }

    // AAF: the dialog lists Premiere's options; OK asks for the file and exports
    let r = d.ok("ui.menu.invoke", json!({"id": "file.exportAaf"}));
    assert_eq!(r["dialog"], "aafExport");
    d.frames(3);
    d.ok("ui.click", json!({"id": "aafExport.bitDepth.24"}));
    d.ok("ui.click", json!({"id": "aafExport.breakoutToMono"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "aafExport.ok"}));
    d.frames(4);
    d.answer_save("aaf");
    let aaf = std::fs::read(dir.join("Mix.aaf")).expect("Mix.aaf written");
    assert!(filmcraft_interchange::aaf::sniff(&aaf));
    let (imp, extracted, _) = filmcraft_interchange::aaf::import(&aaf, &Default::default()).unwrap();
    assert_eq!(extracted.len(), 2, "embedded, broken out to two mono essences");
    let (_, ch, sr, bits) = filmcraft_interchange::wav::parse_wav(&extracted[0].wav).unwrap();
    assert_eq!((ch, sr, bits), (1, 48_000, 24));
    assert_eq!(imp.sequences.len(), 1);

    // OMF: cancel leaves nothing behind; OK with separate AIFF files
    d.ok("ui.menu.invoke", json!({"id": "file.exportOmf"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "omfExport.cancel"}));
    d.frames(3);
    assert!(!dir.join("Mix.omf").exists());
    d.ok("ui.menu.invoke", json!({"id": "file.exportOmf"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "omfExport.audio.separate"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "omfExport.audioFormat.aiff"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "omfExport.ok"}));
    d.frames(4);
    d.answer_save("omf");
    let omf = std::fs::read(dir.join("Mix.omf")).expect("Mix.omf written");
    assert!(filmcraft_interchange::omf::sniff(&omf));
    let audio_dir = dir.join("Mix Audio Files");
    let aifs: Vec<_> = std::fs::read_dir(&audio_dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.path().extension().is_some_and(|x| x == "aif")).collect();
    assert_eq!(aifs.len(), 1, "one trimmed AIFF");

    // with a path the menu command exports directly (agents)
    let p = dir.join("direct.aaf").to_string_lossy().into_owned();
    let v = d.ok("ui.menu.invoke", json!({"id": "file.exportAaf", "params": {"path": p, "audio": "linked"}}));
    assert!(v.get("dialog").is_none(), "{v}");
    assert!(std::path::Path::new(&p).exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn aaf_export_writes_the_sequence_its_settings_opened_for() {
    let dir = tmp("pinned");
    let mut d = Driver::new(session(), dir.clone());
    d.ok("ui.menu.invoke", json!({"id": "file.exportAaf"}));
    d.frames(3);
    // another, empty sequence becomes active while the settings are open
    d.exec("file.newSequence", json!({"name": "Other", "audio": 1, "video": 1}));
    d.ok("ui.click", json!({"id": "aafExport.ok"}));
    d.frames(4);
    d.answer_save("aaf");
    let aaf = std::fs::read(dir.join("Mix.aaf")).expect("Mix.aaf written");
    let (_, extracted, _) = filmcraft_interchange::aaf::import(&aaf, &Default::default()).unwrap();
    assert!(!extracted.is_empty(), "the file holds Mix's tone, not the empty Other");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn aaf_and_omf_export_in_the_browser_write_where_the_web_host_downloads() {
    let services = Arc::new(crate::support::MemoryServices::default());
    let session = mix(Session::new(services.clone()));
    let mut d = Driver::with_files(session, std::path::PathBuf::new(), ScriptedFiles::held().in_browser());
    for (key, file) in [("aafExport", "/exports/Mix.aaf"), ("omfExport", "/exports/Mix.omf")] {
        d.ok("ui.menu.invoke", json!({"id": if key == "aafExport" { "file.exportAaf" } else { "file.exportOmf" }}));
        d.frames(3);
        d.ok("ui.click", json!({"id": format!("{key}.ok")}));
        d.frames(4);
        assert!(d.files.requests().is_empty(), "no save panel is asked for a path");
        let status = d.ok("ui.inspect", json!({}))["ui"]["status"].clone();
        assert!(services.file(file).is_some(), "{file} written; status {status}");
    }
}
