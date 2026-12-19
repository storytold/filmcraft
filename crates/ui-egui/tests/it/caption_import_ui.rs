//! Headless UI tests of File ▸ Import ▸ Captions…: the host's open panel picks the file and
//! `captions.import` reads it; what the import skipped or changed is listed in a dialog. Driven by
//! automation id through the control channel.

use std::sync::Arc;
use std::sync::mpsc::channel;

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
    Driver { files: Arc<ScriptedFiles> }
}

impl Driver {
    fn new(session: Session) -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = with_snapshots(builder()).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files })
    }

    /// File ▸ Import ▸ Captions…, answering the open panel with `path`.
    fn import(&mut self, path: &std::path::Path) {
        self.ok("ui.menu.invoke", json!({"id": "captions.import"}));
        self.frames(2);
        assert!(self.files.answer(Picked::Paths(vec![path.to_path_buf()])).is_some(), "the open panel was asked");
        self.frames(3);
    }

    /// The warnings the dialog lists, from the UI state it shows.
    fn warnings(&mut self) -> Vec<String> {
        let v = self.ok("ui.inspect", json!({}))["ui"]["caption_import_warnings"]["warnings"].clone();
        serde_json::from_value(v).unwrap_or_default()
    }

    /// The automation ids of the warnings dialog on screen.
    fn warning_ids(&mut self) -> Vec<String> {
        let v = self.ok("ui.elements", json!({"prefix": "captionImport.warnings"}));
        v.as_array().into_iter().flatten().filter_map(|e| e["id"].as_str()).map(str::to_string).collect()
    }

    fn tracks(&mut self) -> usize {
        self.app().session.active_sequence().map_or(0, |q| q.caption_tracks.len())
    }
}

/// An import that skips part of the file lists the import's warnings in a dialog until Close; an
/// import with nothing to report shows no dialog.
#[test]
fn caption_import_lists_what_it_skipped() {
    let dir = tempfile::tempdir().unwrap();
    // stray text between cues, and a cue that ends before it starts
    let talk = dir.path().join("talk.srt");
    std::fs::write(
        &talk,
        "1\n00:00:01,000 --> 00:00:02,000\nHello\n\nstray note\n\n2\n00:00:04,000 --> 00:00:03,000\nBackwards\n\n3\n00:00:05,000 --> 00:00:06,000\nLast\n",
    )
    .unwrap();
    let clean = dir.path().join("clean.srt");
    std::fs::write(&clean, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let new = || {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Main Edit", "audio": 1, "video": 1})).unwrap();
        s
    };
    // what `captions.import` itself reports for the file
    let v = new().execute("captions.import", json!({"path": talk.to_string_lossy()})).unwrap();
    let expected: Vec<String> = serde_json::from_value(v["warnings"].clone()).unwrap();
    assert!(!expected.is_empty(), "the import skips part of the file: {v}");

    let mut d = Driver::new(new());
    d.import(&talk);
    assert_eq!(d.tracks(), 1, "the file was imported");
    save_snapshot(&mut d, 3, "caption-import-warnings.png");
    assert_eq!(d.warnings(), expected, "the dialog lists every warning of the import");
    let ids = d.warning_ids();
    assert!(ids.iter().any(|id| id == "captionImport.warnings.close"), "the dialog is on screen: {ids:?}");
    d.ok("ui.click", json!({"id": "captionImport.warnings.close"}));
    d.frames(3);
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "Close closes it");

    // a file read as it is: no dialog
    d.import(&clean);
    assert_eq!(d.tracks(), 2, "the second file was imported");
    assert!(d.warning_ids().is_empty() && d.warnings().is_empty(), "no warnings, no dialog");
}
