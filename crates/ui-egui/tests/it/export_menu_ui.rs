//! Headless UI tests of File ▸ Export from the menus (#382): a menu entry carries no parameters, so
//! the entries whose command needs a `path` ask the host's save panel for it, and Media… opens the
//! Export mode like ⌘M, instead of failing with a missing `path`.

use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, demo_session, driver, start};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use egui_kittest::kittest::Queryable as _;
use filmcraft_engine::Session;
use filmcraft_ui_egui::state::Mode;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

/// What the save panel was asked: filter label, extensions, suggested name.
type Asked = Arc<ScriptedFiles>;

driver! { Driver { files: Asked, save_to: Option<std::path::PathBuf> } }

impl Driver {
    /// `save_to: None` is a cancelled save panel.
    fn new(session: Session, save_to: Option<std::path::PathBuf>, asked: Asked) -> Self {
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let host_files = asked.clone();
        let mut builder = crate::support::harness().with_size(egui::vec2(1600.0, 980.0)).with_max_steps(10_000);
        if std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR").is_some() {
            builder = builder.wgpu();
        }
        let harness = builder.build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        let mut d = start(Driver { harness, tx, files: asked, save_to });
        // The menu path assertions use English labels on every host.
        d.ok("ui.menu.invoke", json!({"id": "app.language.english"}));
        d
    }

    fn answer_save(&mut self) {
        // The app hands a queued pick to the host at the start of the next frame.
        self.frames(2);
        let request = self.files.requests().last().cloned().expect("save requested");
        let answer = match &self.save_to {
            Some(dir) => Picked::Saved { path: dir.join(request.file_name.unwrap()), file_type: None },
            None => Picked::Cancelled,
        };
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

/// The demo project (sequences, clips) with one clip selected in the Project panel.
fn session() -> Session {
    let mut s = demo_session();
    let clip = s.project.items.iter().find(|(_, it)| it.name.ends_with(".mp4")).map(|(id, _)| id.0).unwrap();
    s.execute("project.select", json!({"items": [clip]})).unwrap();
    s
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-export-menu-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Every File ▸ Export entry whose command needs a path, and the extension it saves.
const SAVED: [(&str, &str); 6] = [
    ("file.exportEdl", "edl"),
    ("file.exportFcp7Xml", "xml"),
    ("file.exportFcpxml", "fcpxml"),
    ("file.exportOtio", "otio"),
    ("file.exportAle", "ale"),
    ("file.exportSelectionProject", "fcproj"),
];

#[test]
fn file_export_entries_ask_for_the_destination() {
    let dir = tmp("save");
    let asked = Arc::new(ScriptedFiles::held());
    let mut d = Driver::new(session(), Some(dir.clone()), asked.clone());
    let menu = d.ok("ui.menu.list", json!({}));
    for (id, ext) in SAVED {
        let entry = menu.as_array().unwrap().iter().find(|i| i["id"] == id).unwrap_or_else(|| panic!("{id} missing from the menus"));
        assert_eq!(entry["path"], json!(["File", "Export"]), "{id}");
        let r = d.ok("ui.menu.invoke", json!({"id": id}));
        d.frames(2);
        let request = asked.requests().last().cloned().unwrap_or_else(|| panic!("{id} did not ask where to save"));
        let suggested = request.file_name.unwrap();
        assert_eq!(request.filters[0].extensions, [ext], "{id}");
        assert!(suggested.ends_with(&format!(".{ext}")) && suggested.len() > ext.len() + 1, "{id}: {suggested}");
        d.answer_save();
        let written = dir.join(&suggested);
        assert!(written.metadata().is_ok_and(|m| m.len() > 0), "{id} wrote nothing at {} ({r})", written.display());
    }
    assert_eq!(asked.requests().len(), SAVED.len());
}

#[test]
fn cancelling_the_save_panel_writes_nothing_and_reports_no_error() {
    let asked = Arc::new(ScriptedFiles::held());
    let mut d = Driver::new(session(), None, asked.clone());
    for (id, _) in SAVED {
        assert_eq!(d.ok("ui.menu.invoke", json!({"id": id}))["dialog"], "open", "{id}");
        d.answer_save();
    }
    assert_eq!(asked.requests().len(), SAVED.len());
    assert!(!d.harness.state().ui.status.contains("path"), "{}", d.harness.state().ui.status);
}

#[test]
fn file_export_entries_need_an_open_sequence() {
    let mut d = Driver::new(Session::default(), Some(tmp("noseq")), Arc::new(ScriptedFiles::held()));
    for id in ["file.exportMedia", "file.exportEdl", "file.exportFcp7Xml", "file.exportFcpxml", "file.exportOtio"] {
        assert_eq!(d.call("ui.menu.invoke", json!({"id": id}))["ok"], json!(false), "{id}");
        assert_eq!(d.harness.state().ui.mode, Mode::Edit, "{id}");
    }
}

#[test]
fn marker_csv_menu_exports_sequence_review_notes() {
    let dir = tmp("markers");
    let asked = Arc::new(ScriptedFiles::held());
    let mut s = session();
    s.execute("markers.clearAll", json!({"target":"program"})).unwrap();
    s.execute("markers.add", json!({"target":"program", "frame":24, "name":"Review, 日本語", "comment":"Change \"this\"\nNext line"})).unwrap();
    let before = s.project.clone();
    let undo = s.history.undo.len();
    let mut d = Driver::new(s, Some(dir.clone()), asked.clone());
    let menu = d.ok("ui.menu.list", json!({}));
    let entry = menu.as_array().unwrap().iter().find(|i| i["id"] == "markers.exportCsv").unwrap();
    assert_eq!(entry["path"], json!(["Markers"]));
    assert_eq!(entry["enabled"], true);
    // macOS shows the menus in the system menu bar, not in the window
    let in_window = !cfg!(target_os = "macos");
    if in_window {
        d.ok("ui.click", json!({"id":"menu.Markers"}));
        d.frames(3);
        let elements = d.ok("ui.elements", json!({"prefix":"menu.markers.exportCsv"}));
        assert!(!elements.as_array().unwrap().is_empty(), "the menu command has an automation id");
    }
    if let Some(dir) = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        d.harness.render().unwrap().save(dir.join("marker-csv-menu.png")).unwrap();
    }
    if in_window {
        d.ok("ui.click", json!({"id":"menu.markers.exportCsv"}));
    } else {
        d.ok("ui.menu.invoke", json!({"id":"markers.exportCsv"}));
    }
    d.frames(3);
    let request = asked.requests().last().cloned().unwrap();
    let suggested = request.file_name.unwrap();
    assert_eq!(request.filters[0].name, "Marker report (CSV)");
    assert_eq!(request.filters[0].extensions, ["csv"]);
    assert!(suggested.ends_with(".csv"));
    d.answer_save();
    let bytes = std::fs::read(dir.join(suggested)).unwrap();
    let csv = String::from_utf8(bytes).unwrap();
    assert!(csv.contains("\"Review, 日本語\",\"Change \"\"this\"\"\nNext line\""));
    assert_eq!(csv.matches("\"Review, 日本語\"").count(), 1);
    assert_eq!(*d.harness.state().session.project, *before);
    assert_eq!(d.harness.state().session.history.undo.len(), undo);
    assert!(d.harness.state().ui.status.starts_with("Exported "));
    let direct = dir.join("direct, 字幕.csv");
    d.ok("engine.execute", json!({"command":"markers.exportCsv", "params":{"path":direct.to_string_lossy()}}));
    assert_eq!(std::fs::read(direct).unwrap(), csv.as_bytes());
    assert_eq!(asked.requests().len(), 1);
}

#[test]
fn chapter_marker_menu_saves_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let asked = Arc::new(ScriptedFiles::held());
    let mut s = session();
    s.execute("markers.clearAll", json!({"target":"program"})).unwrap();
    s.execute("markers.add", json!({"target":"program", "frame":0, "name":"Introduction"})).unwrap();
    let mut d = Driver::new(s, Some(dir.path().to_path_buf()), asked.clone());

    d.app().ui.show_status_bar = false;
    let menu = d.ok("ui.menu.list", json!({}));
    let entry = menu.as_array().unwrap().iter().find(|i| i["id"] == "markers.exportChapters").unwrap();
    assert_eq!(entry["path"], json!(["Markers"]));
    assert_eq!(entry["enabled"], true);
    d.ok("ui.menu.invoke", json!({"id":"markers.exportChapters"}));
    d.frames(3);

    let suggested = asked.requests().last().unwrap().file_name.clone().unwrap();
    assert!(suggested.ends_with(".txt"), "{suggested}");
    d.answer_save();
    assert_eq!(std::fs::read_to_string(dir.path().join(suggested)).unwrap(), "00:00 Introduction\n");
    assert!(d.app().ui.status.contains("YouTube"));
    d.frames(2);
    assert!(!d.app().ui.show_status_bar);
    assert!(d.harness.get_by_label_contains("YouTube needs").rect().is_positive());
}

#[test]
fn marker_csv_save_cancel_and_disabled_menu_leave_the_session_alone() {
    let asked = Arc::new(ScriptedFiles::held());
    let mut d = Driver::new(session(), None, asked.clone());
    let before = d.harness.state().session.project.clone();
    assert_eq!(d.ok("ui.menu.invoke", json!({"id":"markers.exportCsv"}))["dialog"], "open");
    d.answer_save();
    assert_eq!(*d.harness.state().session.project, *before);
    assert_eq!(asked.requests().len(), 1);
    let asked = Arc::new(ScriptedFiles::held());
    let mut d = Driver::new(Session::default(), None, asked.clone());
    assert_eq!(d.call("ui.menu.invoke", json!({"id":"markers.exportCsv"}))["ok"], false);
    assert!(asked.requests().is_empty(), "disabled exports must not open a save dialog");
}
