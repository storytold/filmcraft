//! Headless UI tests of File ▸ Export ▸ Captions… (#3365): the settings dialog picks the format,
//! the host's save panel is asked with that format first, its extension and name, and
//! `captions.export` writes it. Driven by automation id through the control channel.

use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use crate::support::{Drive, builder, driver, save_snapshot, start, with_snapshots};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_engine::Session;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

driver! {
    Driver {
        files: Arc<ScriptedFiles>,
        save_to: std::path::PathBuf,
        /// The name the user types in the save panel next (else the suggested one is kept).
        typed: Arc<Mutex<Option<String>>>,
    }
}

impl Driver {
    fn new(session: Session, save_to: std::path::PathBuf) -> Self {
        Self::with_files(session, save_to, ScriptedFiles::held())
    }

    fn with_files(session: Session, save_to: std::path::PathBuf, files: ScriptedFiles) -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(files);
        let host_files = files.clone();
        let typed = Arc::<Mutex<Option<String>>>::default();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = with_snapshots(builder()).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files, save_to, typed })
    }

    /// Export WebVTT through the dialog, typing `name` in the save panel.
    fn export_vtt_as(&mut self, name: &str) {
        self.export_as("vtt", name);
    }

    /// Export `format` through the dialog, typing `name` in the save panel.
    fn export_as(&mut self, format: &str, name: &str) {
        *self.typed.lock().unwrap() = Some(name.to_string());
        self.ok("ui.menu.invoke", json!({"id": "captions.export", "params": {"format": format}}));
        self.frames(3);
        self.ok("ui.click", json!({"id": "captionExport.ok"}));
        self.frames(4);
        self.answer_save();
    }

    /// The warnings the dialog lists, from the UI state it shows.
    fn warnings(&mut self) -> Vec<String> {
        let v = self.ok("ui.inspect", json!({}))["ui"]["caption_export_warnings"]["warnings"].clone();
        serde_json::from_value(v).unwrap_or_default()
    }

    /// The automation ids of the warnings dialog on screen.
    fn warning_ids(&mut self) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": "captionExport.warnings"}));
        v.as_array().into_iter().flatten().filter_map(|e| e["id"].as_str()).map(str::to_string).collect()
    }

    fn status(&mut self) -> String {
        self.ok("ui.inspect", json!({}))["ui"]["status"].as_str().unwrap_or_default().to_string()
    }

    fn answer_save(&mut self) {
        let request = self.files.requests().last().cloned().expect("save requested");
        let name = self.typed.lock().unwrap().take().unwrap_or_else(|| request.file_name.unwrap());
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

/// A sequence "Main Edit" with one caption at one second.
fn session() -> Session {
    captioned(Session::default())
}

/// `s` with a sequence "Main Edit" holding one caption at one second.
fn captioned(mut s: Session) -> Session {
    s.execute("file.newSequence", json!({"name": "Main Edit", "audio": 1, "video": 1})).unwrap();
    s.execute("captions.add", json!({"text": "Hello captions", "seconds": 1.0})).unwrap();
    s
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-capx-ui-{name}-{}", std::process::id()));
    // start empty: files a failed run left under a reused process id would change what the tests see
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn caption_export_survives_parameters_that_are_not_an_object() {
    let dir = tmp("hostile");
    let mut d = Driver::new(session(), dir.clone());
    for (i, params) in [json!("oops"), json!([1, 2]), json!(7)].into_iter().enumerate() {
        let name = format!("hostile-{i}.srt");
        *d.typed.lock().unwrap() = Some(name.clone());
        d.ok("ui.menu.invoke", json!({"id": "captions.export", "params": params}));
        d.frames(3);
        d.ok("ui.click", json!({"id": "captionExport.ok"}));
        d.frames(4);
        d.answer_save();
        assert!(dir.join(&name).exists(), "export {i} did not write {name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn caption_export_writes_the_file_the_save_panel_named_and_never_replaces_one_unasked() {
    let dir = tmp("names");
    let mut d = Driver::new(session(), dir.clone());
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();

    // typed without the extension: it is added
    d.export_vtt_as("subs");
    assert!(read("subs.vtt").starts_with("WEBVTT"), "subs.vtt written as WebVTT");
    assert!(!dir.join("subs").exists());

    // typed with another caption format's extension: the file the save panel asked about, in that
    // format, offered first the next time
    d.export_vtt_as("subs.srt");
    let srt = read("subs.srt");
    assert!(srt.starts_with("1\n") && srt.contains(" --> ") && !srt.contains("WEBVTT"), "subs.srt written as SubRip: {srt}");
    assert!(!dir.join("subs.srt.vtt").exists());
    assert!(d.status().contains("as SubRip (SRT)"), "{}", d.status());
    assert_eq!(d.ok("ui.inspect", json!({}))["ui"]["caption_export_format"], "srt");

    // the extension would name a file the save panel never asked about: it is left alone
    std::fs::write(dir.join("keep.vtt"), "precious").unwrap();
    d.export_vtt_as("keep");
    assert_eq!(read("keep.vtt"), "precious", "not overwritten");
    assert!(d.status().contains("keep.vtt already exists"), "{}", d.status());

    // chosen in the save panel by its full name (the panel asked): it is replaced
    d.export_vtt_as("keep.vtt");
    assert!(read("keep.vtt").starts_with("WEBVTT"), "replaced");
    let _ = std::fs::remove_dir_all(dir);
}

/// With two caption tracks the dialog offers a Caption Track menu, so the file is the track chosen and
/// not always the first (#4060).
#[test]
fn caption_export_writes_the_caption_track_chosen_in_the_dialog() {
    let dir = tmp("track");
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Main Edit", "audio": 1, "video": 1})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.add", json!({"track": "C1", "text": "Hello captions", "seconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"track": "C2", "text": "Second track line", "seconds": 1.0})).unwrap();
    let mut d = Driver::new(s, dir.clone());
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();

    // untouched, it starts on the first track
    d.export_vtt_as("first");
    assert!(read("first.vtt").contains("Hello captions"), "{}", read("first.vtt"));

    // the second track chosen in the dialog
    *d.typed.lock().unwrap() = Some("second".into());
    d.ok("ui.menu.invoke", json!({"id": "captions.export", "params": {"format": "vtt"}}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.track"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.track.2"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.ok"}));
    d.frames(4);
    d.answer_save();
    let second = read("second.vtt");
    assert!(second.contains("Second track line") && !second.contains("Hello captions"), "{second}");

    // a track given by the command is the one the menu starts on
    *d.typed.lock().unwrap() = Some("given".into());
    d.ok("ui.menu.invoke", json!({"id": "captions.export", "params": {"format": "vtt", "track": "C2"}}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.ok"}));
    d.frames(4);
    d.answer_save();
    assert!(read("given.vtt").contains("Second track line"));

    // a track that does not exist shows the first one, and OK exports that one
    *d.typed.lock().unwrap() = Some("missing".into());
    d.ok("ui.menu.invoke", json!({"id": "captions.export", "params": {"format": "vtt", "track": "C9"}}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.ok"}));
    d.frames(4);
    d.answer_save();
    assert!(read("missing.vtt").contains("Hello captions"), "{}", d.status());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn caption_export_in_the_browser_writes_where_the_web_host_downloads() {
    let services = Arc::new(crate::support::MemoryServices::default());
    let mut d = Driver::with_files(captioned(Session::new(services.clone())), std::path::PathBuf::new(), ScriptedFiles::held().in_browser());
    d.ok("ui.menu.invoke", json!({"id": "captions.export", "params": {"format": "vtt"}}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "captionExport.ok"}));
    d.frames(4);
    assert!(d.files.requests().is_empty(), "no save panel is asked for a path");
    let vtt = services.file("/exports/Main_Edit.vtt").map(String::from_utf8).and_then(Result::ok);
    assert!(vtt.as_deref().is_some_and(|v| v.starts_with("WEBVTT")), "captions written: {vtt:?}; status {}", d.status());
}

/// An export whose file can't hold every caption as it is lists the export's warnings in a dialog
/// until Close (#4155: EBU STL writes `?` for characters outside ISO/IEC 6937; #4156: SCC cuts a
/// caption to the rows CEA-608 shows). An export with nothing to report shows no dialog.
#[test]
fn caption_export_lists_what_the_file_could_not_hold() {
    let dir = tmp("warnings");
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Main Edit", "fps": 29.97, "audio": 1, "video": 1})).unwrap();
    s.execute("captions.add", json!({"text": "Привет, мир", "seconds": 1.0})).unwrap();
    let rows = (1..=20).map(|i| format!("Row {i}")).collect::<Vec<_>>().join("\n");
    s.execute("captions.add", json!({"text": rows, "seconds": 4.0})).unwrap();
    // what `captions.export` itself reports for each file
    let engine = |s: &mut Session, name: &str| -> Vec<String> {
        let v = s.execute("captions.export", json!({"path": dir.join(format!("engine-{name}")).to_string_lossy()})).unwrap();
        serde_json::from_value(v["warnings"].clone()).unwrap()
    };
    let stl = engine(&mut s, "subs.stl");
    let scc = engine(&mut s, "subs.scc");
    assert!(!stl.is_empty() && !scc.is_empty(), "the captions lose something in both: {stl:?} {scc:?}");
    let mut d = Driver::new(s, dir.clone());

    for (format, name, expected) in [("stl", "subs.stl", &stl), ("scc", "subs.scc", &scc)] {
        d.export_as(format, name);
        assert!(dir.join(name).exists(), "{name} written");
        save_snapshot(&mut d, 3, &format!("caption-export-{format}.png"));
        assert_eq!(&d.warnings(), expected, "{name}: the dialog lists every warning of the export");
        let ids = d.warning_ids();
        assert!(ids.iter().any(|id| id == "captionExport.warnings.close"), "{name}: the dialog is on screen: {ids:?}");
        d.ok("ui.click", json!({"id": "captionExport.warnings.close"}));
        d.frames(3);
        assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "{name}: Close closes it");
    }

    // SubRip holds the text as it is: no dialog
    d.export_as("srt", "subs.srt");
    d.frames(3);
    assert!(dir.join("subs.srt").exists());
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "no warnings, no dialog: {}", d.status());
    let _ = std::fs::remove_dir_all(dir);
}
