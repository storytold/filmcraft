//! Headless UI tests of the file pickers against a browser's file service: it picks no save path
//! and answers open picks by reference, so saves write into the app's file table and picked
//! projects and relink files go through the window intake, as dropped files do.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

use crate::support::{Drive, builder, driver, start};
use craft::host::{FileHandle, ScriptedFiles, Wake};
use craft::platform::open::{FileIntake, Intake};
use craft::window::system::NoWindows;
use filmcraft_engine::{Services, Session};
use filmcraft_ui_egui::{
    FilmcraftApp,
    control::ControlRequest,
    framework::{self, HostServices},
    state::Mode,
};
use serde_json::json;

driver! { Driver { files: Arc<ScriptedFiles>, intake: FileIntake } }

/// The app's file table: what the session writes stays in memory, as on the web. The second field refuses writes.
#[derive(Default)]
struct Table(Mutex<BTreeMap<String, Vec<u8>>>, AtomicBool);

impl Services for Table {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.0.lock().unwrap().get(path).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        if self.1.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("no room"));
        }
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

/// Save on the Save Project prompt saves a never-saved project into the file table, as File ▸ Save As does, and what
/// asked goes on once it is saved: a browser's save picker would never answer with a path.
#[test]
fn the_save_prompt_saves_a_never_saved_project_in_a_browser() {
    for command in ["newProject", "openDemoProject", "closeProject"] {
        let table = Arc::new(Table::default());
        let mut d = Driver::new(table.clone());
        assert!(d.app().session.is_dirty() && d.app().session.path.is_none());
        let project = format!("/projects/{}.fcproj", d.app().session.project.name);
        let epoch = d.app().session.document_epoch;
        let start = |d: &mut Driver| {
            if command == "closeProject" {
                d.ok("ui.menu.invoke", json!({"id": "file.closeProject"}));
            } else {
                d.click("header.home");
                d.click(&format!("home.file.{command}"));
            }
            d.frames(3);
            if command == "newProject" {
                // a browser has no folder to choose
                assert!(d.has("newProject.name") && !d.has("newProject.location"));
                d.click("newProject.create");
                d.frames(3);
            }
        };
        let save = |d: &mut Driver| {
            d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "save"}));
            d.frames(3);
        };
        let key = if command == "newProject" { "newProject.save" } else { command };
        let prompt = |d: &mut Driver| d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|ds| ds.iter().any(|d| d["key"] == key));
        // a save that fails keeps the project and the prompt
        table.1.store(true, Ordering::Relaxed);
        start(&mut d);
        assert!(prompt(&mut d), "{command} asks");
        save(&mut d);
        assert!(prompt(&mut d), "{command} asks again");
        assert_eq!(d.app().session.document_epoch, epoch, "{command}");
        assert!(d.app().session.is_dirty());
        // one that succeeds goes on
        table.1.store(false, Ordering::Relaxed);
        let (confirm, _reply) = ControlRequest::new("ui.dialog.confirm", json!({"dialog": "top", "choice": "save"}));
        d.tx.send(confirm).unwrap();
        // the project keeps its file for a pass, when the web app tells a hosting page of it (`saveAs: true`)
        let mut adopted = 0;
        for _ in 0..10 {
            d.frames(1);
            adopted += usize::from(d.app().session.path.as_deref() == Some(project.as_str()));
        }
        assert_eq!(adopted, 1, "{command}");
        assert!(!prompt(&mut d), "{command}");
        assert_ne!(d.app().session.document_epoch, epoch, "{command} goes on");
        assert_eq!(d.app().session.path, None);
        let mode = if command == "closeProject" { Mode::Home } else { Mode::Edit };
        assert_eq!(d.app().ui.mode, mode, "{command}");
        assert!(d.files.requests().is_empty(), "no save pick: {:?}", d.files.requests());
        d.exec("file.open", json!({"path": project}));
        assert!(d.app().session.project.sequences().any(|s| s.name == "Mix"), "{command}: the project was saved");
    }
}

/// File ▸ Import offers every timeline document the importer reads, Premiere projects included.
#[test]
fn import_offers_every_document_the_importer_reads() {
    let mut d = Driver::new(Arc::new(Table::default()));
    d.ok("ui.menu.invoke", json!({"id": "file.import"}));
    d.frames(2);
    let offered = d.files.requests()[0].filters[0].extensions.clone();
    for ext in filmcraft_engine::interchange::EXTENSIONS.into_iter().chain(["fcproj", "srt", "mp4"]) {
        assert!(offered.iter().any(|o| o == ext), "{ext}: {offered:?}");
    }
    assert!(offered.iter().any(|o| o == "prproj"));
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
    assert_eq!(d.app().take_pending_import(7), filmcraft_ui_egui::ImportPick::Dropped, "a picked project opens, it is not imported");

    let item = d.app().session.state.active_sequence.unwrap();
    d.app().session.state.project_selection = vec![item];
    d.ok("ui.menu.invoke", json!({"id": "media.attachProxies"}));
    d.frames(2);
    let dropped = d.answer_with_handle("proxy.mov", 8);
    assert_eq!(dropped.iter().map(|f| f.handle.as_ref().map(|h| h.key)).collect::<Vec<_>>(), [Some(8)]);
    assert_eq!(d.app().pending_relink(), None, "the pick is answered");
    assert_eq!(d.app().take_relink_pick(7), None, "only the file that answered relinks");
    let hint = d.app().take_relink_pick(8);
    assert_eq!(hint.map(|hint| (hint.command, hint.params["item"].as_u64())), Some(("media.attachProxies".to_string(), Some(item.0))));
}
