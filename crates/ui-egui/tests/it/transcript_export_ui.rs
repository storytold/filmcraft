//! The transcript export form is hosted and its selected format and options reach the export command.

use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, demo_session, driver, start, with_snapshots};
use craft::host::{Picked, ScriptedFiles};
use craft::window::system::NoWindows;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{self, HostServices},
};
use serde_json::json;

driver! { Driver { files: Arc<ScriptedFiles>, directory: std::path::PathBuf } }

impl Driver {
    fn new(session: filmcraft_engine::Session, directory: std::path::PathBuf) -> Self {
        let (tx, rx) = channel();
        let files = Arc::new(ScriptedFiles::held());
        let host_files = files.clone();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = with_snapshots(builder()).build_eframe(move |cc| {
            framework::install_headless_with(&cc.egui_ctx, Arc::new(NoWindows), HostServices { files: host_files, ..HostServices::headless() });
            app
        });
        start(Driver { harness, tx, files, directory })
    }

    /// Opens the settings and accepts them, so that the save panel is up.
    fn ask_where(&mut self) {
        self.ok("ui.menu.invoke", json!({"id":"transcript.export","params":{}}));
        self.frames(4);
        self.ok("ui.dialog.confirm", json!({"dialog":"top"}));
        self.frames(4);
    }

    fn answer_save(&mut self, name: &str) {
        let request = self.files.requests().last().cloned().expect("the form requested a save");
        assert!(self.files.answer(Picked::Saved { path: self.directory.join(name), file_type: None }).is_some());
        for _ in 0..10 {
            self.frames(1);
            if self.files.open() == 0 && !self.app().pending_pick() {
                return;
            }
        }
        panic!("save continuation did not finish: {request:?}");
    }
}

fn session() -> filmcraft_engine::Session {
    let mut session = demo_session();
    let clip = session.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    session
        .execute(
            "transcript.set",
            json!({"item":clip.item.0,"transcript":{"language":"en","words":[
                {"text":"First","start":clip.source_in.0+1000,"end":clip.source_in.0+2000,"speaker":0},
                {"text":"line.","start":clip.source_in.0+3000,"end":clip.source_in.0+4000,"speaker":0}
            ]}}),
        )
        .unwrap();
    session
}

#[test]
fn transcript_export_form_is_accessible_and_ok_exports_its_selected_format_and_options() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().to_path_buf();
    let mut d = Driver::new(session(), directory.clone());
    d.ok("ui.menu.invoke", json!({"id":"transcript.export","params":{}}));
    d.frames(4);
    let elements = d.ok("ui.elements", json!({"prefix":"transcriptExport"}));
    let ids: Vec<&str> = elements.as_array().unwrap().iter().filter_map(|e| e["id"].as_str()).collect();
    for id in ["transcriptExport.format", "transcriptExport.timecodes", "transcriptExport.speakers", "transcriptExport.ok", "transcriptExport.cancel"] {
        assert!(ids.contains(&id), "missing {id}: {elements}");
    }
    d.ok(
        "ui.dialog.set",
        json!({"dialog":"top","fields":[
            {"field":"format","value":"txt"}, {"field":"timecodes","value":true}, {"field":"speakers","value":false}
        ]}),
    );
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(4);
    d.answer_save("selected.txt");
    assert!(d.app().ui.status.contains("selected.txt"), "the status names the file: {}", d.app().ui.status);
    let output = std::fs::read_to_string(directory.join("selected.txt")).unwrap();
    assert!(output.contains("[00:00:00]"), "selected timecode option is exported: {output:?}");
    assert!(output.contains("First line."), "transcript text is exported: {output:?}");
    assert!(!output.contains("Speaker"), "speaker names were disabled: {output:?}");
}

/// The Transcript tab's button opens the settings, which offer the last choices again, and a name that gets the
/// format's extension added leaves a file already there alone, since the save panel only asked about the typed name.
#[test]
fn the_toolbar_button_offers_the_last_choices_and_an_added_extension_replaces_no_file() {
    let directory = tempfile::tempdir().unwrap();
    let mut d = Driver::new(session(), directory.path().to_path_buf());
    d.ok("ui.set", json!({"workspace": "Captions and Graphics"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "text.tab.Transcript"}));
    d.frames(3);
    d.ok("ui.click", json!({"id": "text.transcript.export"}));
    d.frames(4);
    d.ok("ui.dialog.set", json!({"dialog":"top","fields":[{"field":"format","value":"hwpx"}, {"field":"speakers","value":false}]}));
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(4);
    let taken = directory.path().join("script.hwpx");
    std::fs::write(&taken, "mine").unwrap();
    d.answer_save("script");
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "mine", "{}", d.app().ui.status);
    assert!(d.app().ui.status.contains("script.hwpx"), "the status says why: {}", d.app().ui.status);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1, "nothing else was written");

    d.ok("ui.click", json!({"id": "text.transcript.export"}));
    d.frames(4);
    d.ok("ui.dialog.confirm", json!({"dialog":"top"}));
    d.frames(4);
    d.answer_save("second");
    assert!(directory.path().join("second.hwpx").exists(), "the format chosen last is offered again: {}", d.app().ui.status);
}

/// The save panel suggests the name of the sequence it was opened for. An agent can open another meanwhile.
#[test]
fn a_sequence_opened_while_the_save_panel_is_up_is_not_exported_under_the_other_ones_name() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = session();
    let first = session.state.active_sequence.unwrap();
    session.execute("project.select", json!({"items": [first.0]})).unwrap();
    let second = session.execute("edit.duplicate", json!({})).unwrap()["items"][0].clone();
    session.execute("sequence.open", json!({"item": first.0})).unwrap();
    let mut d = Driver::new(session, directory.path().to_path_buf());
    for (open, exported) in [(second, false), (json!(first.0), true)] {
        d.exec("sequence.open", json!({"item": first.0}));
        d.ask_where();
        d.exec("sequence.open", json!({"item": open}));
        assert!(d.app().session.execute("transcript.inspect", json!({})).unwrap()["words"].as_array().is_some_and(|w| !w.is_empty()), "both can be exported");
        d.answer_save("a.docx");
        assert_eq!(directory.path().join("a.docx").exists(), exported, "{}", d.app().ui.status);
    }
}

/// A folder in which another program takes the name just after the app looked.
struct NameTakenMeanwhile;
impl filmcraft_engine::Services for NameTakenMeanwhile {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        filmcraft_engine::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        filmcraft_engine::FsServices.write_file(path, data)
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        filmcraft_engine::FsServices.write_file_new(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        let size = filmcraft_engine::FsServices.file_size(path);
        if path.ends_with("taken.docx") {
            std::fs::write(path, "mine").unwrap();
        }
        size
    }
}

#[test]
fn an_added_extension_replaces_no_file_that_appears_before_the_write() {
    let directory = tempfile::tempdir().unwrap();
    let mut d = Driver::new(session(), directory.path().to_path_buf());
    d.ask_where();
    d.harness.state_mut().session.services = Arc::new(NameTakenMeanwhile);
    d.answer_save("taken");
    assert_eq!(std::fs::read_to_string(directory.path().join("taken.docx")).unwrap(), "mine", "{}", d.app().ui.status);
}

#[test]
fn ui_set_changes_the_choices_the_form_offers_and_keeps_the_others() {
    let mut d = Driver::new(session(), std::path::PathBuf::new());
    d.ok("ui.set", json!({"transcriptExport": {"format": "hwpx", "timecodes": true}}));
    d.ok("ui.set", json!({"transcriptExport": {"speakers": false}}));
    let refused = d.call("ui.set", json!({"transcriptExport": {"format": "pages"}}));
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(d.ok("ui.inspect", json!({}))["ui"]["transcript_export"], json!({"format": "hwpx", "timecodes": true, "speakers": false}));
}
