//! Exercise the desktop import routes with an edit that has an unsupported effect and offline media.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, egui_rect, start};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use egui_kittest::kittest::Queryable as _;
use filmcraft_engine::Session;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

const CLOSE: &str = "timelineImport.details.close";
const RATE: &str = "<rate><timebase>24</timebase><ntsc>FALSE</ntsc></rate>";

driver! {
    Driver { files: Arc<ScriptedFiles> }
}

impl Driver {
    fn new() -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
        let harness = builder().build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files })
    }

    fn choose_files(&mut self, paths: Vec<PathBuf>) {
        self.ok("ui.menu.invoke", json!({"id": "file.import"}));
        self.frames(2);
        assert!(self.files.answer(Picked::Paths(paths)).is_some(), "the File Import picker opened");
    }

    fn drop_file(&mut self, path: &Path) {
        let at = egui_rect(self.element_rect("panel.Timeline").expect("the Timeline panel")).center();
        self.harness.input_mut().events.push(egui::Event::PointerMoved(at));
        self.frames(1);
        self.harness.input_mut().dropped_files.push(Arc::new(OsFile(path.to_path_buf())));
        self.frames(1);
        self.harness.input_mut().dropped_files.clear();
    }
}

#[derive(Debug)]
struct OsFile(PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn xml(name: &str, clip: &str) -> String {
    format!(
        r#"<xmeml version="4"><sequence id="sequence-1">
        <name>{name}</name><duration>24</duration>{RATE}
        <media><video><format><samplecharacteristics>{RATE}<width>1920</width><height>1080</height></samplecharacteristics></format>
        <track>{clip}</track></video></media>
        </sequence></xmeml>"#
    )
}

fn fixture(dir: &Path, base: &str) -> PathBuf {
    let clip = format!(
        r#"<clipitem id="clipitem-1">
        <name>Offline shot</name>{RATE}<start>0</start><end>24</end><in>0</in><out>24</out>
        <file id="file-1"><name>{base}.mov</name><pathurl>media/{base}.mov</pathurl>{RATE}<duration>24</duration>
        <media><video><samplecharacteristics><width>1920</width><height>1080</height></samplecharacteristics></video></media>
        </file>
        <filter><effect><name>Example Glow</name><effectid>exampleGlow</effectid><effecttype>filter</effecttype><mediatype>video</mediatype></effect></filter>
        </clipitem>"#
    );
    let path = dir.join(format!("{base}.xml"));
    std::fs::write(&path, xml(base, &clip)).unwrap();
    path
}

fn check_import(import: impl FnOnce(&mut Driver, &Path)) {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "review-cut");
    let expected = Session::default().execute("file.import", json!({"paths": [&path]})).unwrap();
    let document = &expected["documents"][0];
    let omitted = document["report"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .find(|line| line.contains("Example Glow"))
        .expect("the fixture has an import warning");
    let missing = document["offlineMedia"][0].as_str().expect("the fixture has offline media");

    let mut d = Driver::new();
    import(&mut d, &path);
    d.frames(6);
    assert!(d.app().session.project.sequences().any(|item| item.name == "review-cut"), "the timeline imported");
    assert!(d.element(CLOSE).is_some(), "the timeline import did not show details");
    assert!(d.harness.query_by_label(path.to_string_lossy().as_ref()).is_some(), "the dialog shows the full source path");
    assert!(d.harness.query_by_label(omitted).is_some(), "the dialog lists the omitted effect");
    assert!(d.harness.query_by_label(missing).is_some(), "the dialog lists the missing media path");
    d.ok("ui.click", json!({"id": CLOSE}));
    d.frames(2);
    assert!(d.element(CLOSE).is_none(), "Close dismisses the report");
}

#[test]
fn file_import_shows_timeline_details() {
    check_import(|d, path| d.choose_files(vec![path.to_path_buf()]));
}

#[test]
fn window_drop_shows_timeline_details() {
    check_import(Driver::drop_file);
}

#[test]
fn media_browser_import_shows_timeline_details() {
    check_import(|d, path| {
        d.exec("mediaBrowser.navigate", json!({"path": path.parent().unwrap()}));
        d.exec("mediaBrowser.select", json!({"paths": [path]}));
        d.ok("ui.menu.invoke", json!({"id": "mediaBrowser.import"}));
    });
}

#[test]
fn a_clean_timeline_import_has_no_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clean.xml");
    std::fs::write(&path, xml("Clean cut", "")).unwrap();
    let mut d = Driver::new();
    d.choose_files(vec![path]);
    d.frames(5);
    assert!(d.app().session.project.sequences().any(|item| item.name == "Clean cut"), "the clean timeline imported");
    assert!(d.element(CLOSE).is_none(), "a clean import needs no report");
}
