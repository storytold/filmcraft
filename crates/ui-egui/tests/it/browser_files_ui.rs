//! Headless UI tests of the file pickers against a browser's file service: it picks no save path
//! and answers open picks by reference, so saves write into the app's file table and picked
//! projects and relink files go through the window intake, as dropped files do.

use std::collections::BTreeMap;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use crate::support::{Drive, builder, driver, start};
use craft::host::{FileHandle, ScriptedFiles, Wake};
use craft::platform::open::{FileIntake, Intake};
use craft::window::system::NoWindows;
use filmcraft_engine::{Services, Session};
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

driver! { Driver { files: Arc<ScriptedFiles>, intake: FileIntake } }

/// The app's file table: what the session writes stays in memory, as on the web.
#[derive(Default)]
struct Table(Mutex<BTreeMap<String, Vec<u8>>>);

impl Services for Table {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.0.lock().unwrap().get(path).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.lock().unwrap().insert(path.into(), data.to_vec());
        Ok(())
    }
}

impl Driver {
    fn new(table: Arc<Table>) -> Self {
        let mut session = Session::new(table);
        session.execute("file.newSequence", json!({"name": "Mix", "audio": 2, "video": 1})).unwrap();
        let (tx, rx) = channel();
        let (intake, sender) = FileIntake::new(Wake::new(|| {}));
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx).with_intake(sender);
        let files = Arc::new(ScriptedFiles::held().in_browser());
        let host_files = files.clone();
        let harness = builder().build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files, intake })
    }

    /// Answers the open pick with one browser-held file, and returns what reached the intake.
    fn answer_with_handle(&mut self, name: &str, key: u64) -> Vec<craft::platform::open::DroppedFile> {
        assert!(self.files.answer_handles(vec![FileHandle { name: name.into(), size: 1, key }]).is_some(), "a pick is open");
        for _ in 0..10 {
            self.frames(1);
            if !self.app().pending_pick() {
                break;
            }
        }
        self.intake
            .take()
            .into_iter()
            .flat_map(|event| match event {
                Intake::Dropped { files } => files,
                _ => Vec::new(),
            })
            .collect()
    }
}

/// File ▸ Save As and a menu export write into the file table under the suggested name, with no save
/// pick (the browser's would answer "unavailable" and nothing would be written).
#[test]
fn browser_saves_write_into_the_file_table() {
    let table = Arc::new(Table::default());
    let mut d = Driver::new(table.clone());
    d.ok("ui.menu.invoke", json!({"id": "file.saveAs"}));
    d.frames(2);
    let name = d.app().session.project.name.clone();
    let project = format!("/projects/{name}.fcproj");
    assert_eq!(d.app().session.path.as_deref(), Some(project.as_str()));
    assert!(table.read_file(&project).is_ok(), "the project is in the file table");
    d.ok("ui.menu.invoke", json!({"id": "file.exportOtio"}));
    d.frames(2);
    assert!(table.read_file("/exports/Mix.otio").is_ok(), "{:?}", table.0.lock().unwrap().keys().collect::<Vec<_>>());
    assert!(d.files.requests().is_empty(), "no save pick: {:?}", d.files.requests());
}

/// File ▸ Open and the relink pickers answered by reference reach the window intake, which opens
/// the project or relinks the file with the pending hint.
#[test]
fn picked_browser_files_reach_the_intake() {
    let mut d = Driver::new(Arc::new(Table::default()));
    d.ok("ui.menu.invoke", json!({"id": "file.open"}));
    d.frames(2);
    let dropped = d.answer_with_handle("Cut.fcproj", 7);
    assert_eq!(dropped.iter().map(|f| f.handle.as_ref().map(|h| h.key)).collect::<Vec<_>>(), [Some(7)]);
    assert_eq!(d.app().take_pending_import(7), None, "a picked project opens, it is not imported");

    let item = d.app().session.state.active_sequence.unwrap();
    d.app().session.state.project_selection = vec![item];
    d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"}));
    d.frames(2);
    let dropped = d.answer_with_handle("proxy.mov", 8);
    assert_eq!(dropped.iter().map(|f| f.handle.as_ref().map(|h| h.key)).collect::<Vec<_>>(), [Some(8)]);
    assert_eq!(d.app().pending_relink(), None, "the pick is answered");
    assert_eq!(d.app().take_relink_pick(7), None, "only the file that answered relinks");
    let hint = d.app().take_relink_pick(8);
    assert_eq!(hint.map(|(command, params)| (command, params["item"].as_u64())), Some(("media.attachProxies".to_string(), Some(item.0))));
}
