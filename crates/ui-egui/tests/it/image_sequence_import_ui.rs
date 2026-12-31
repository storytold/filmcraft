//! Headless UI tests of what an image sequence import reports on the status line, from File ▸ Import
//! Image Sequence… (the host's open panel answers) and from the Media Browser.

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

driver! {
    Driver { files: Arc<ScriptedFiles> }
}

impl Driver {
    fn new(session: Session) -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = builder().build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files })
    }

    /// The status line, emptied for the next import.
    fn take_status(&mut self) -> String {
        std::mem::take(&mut self.app().ui.status)
    }
}

/// Ingest leaves image sequences out: each way to import one says so on the status line.
#[test]
fn an_image_sequence_ingest_left_out_is_on_the_status_line() {
    let dir = tempfile::tempdir().unwrap();
    let frames: Vec<_> = (1..=3)
        .map(|n| {
            let p = dir.path().join(format!("plate_{n:03}.png"));
            image::RgbaImage::from_pixel(16, 9, image::Rgba([n as u8 * 40, 0, 0, 255])).save(&p).unwrap();
            p
        })
        .collect();
    let first = frames[0].to_string_lossy().into_owned();
    let mut s = Session::default();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": dir.path().join("Ingest").to_string_lossy()})).unwrap();
    let mut d = Driver::new(s);

    d.take_status();
    d.ok("ui.menu.invoke", json!({"id": "file.importImageSequence"}));
    d.frames(2);
    assert!(d.files.answer(Picked::Paths(vec![frames[0].clone()])).is_some(), "the open panel was asked");
    d.frames(3);
    assert_eq!(d.app().session.project.items.len(), 1, "imported");
    let status = d.take_status();
    assert!(status.contains("plate_001.png was not copied"), "File menu: {status:?}");

    for id in ["file.importFromMediaBrowser", "mediaBrowser.import"] {
        d.exec("mediaBrowser.select", json!({"paths": [first]}));
        d.take_status();
        d.ok("ui.menu.invoke", json!({"id": id, "params": {"imageSequence": true}}));
        d.frames(2);
        let status = d.take_status();
        assert!(status.contains("plate_001.png was not copied"), "{id}: {status:?}");
    }
}
