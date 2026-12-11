//! Headless UI tests of File ▸ Open Project, File ▸ Open Recent and Home's Recent list with unsaved
//! changes: once the project to open is chosen, the Save Project prompt asks Cancel / Don't Save /
//! Save before it opens. New Project and Demo Project ask it before they replace the project, from Home's cards, from
//! File ▸ New and, for the demo, from the empty Timeline.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, demo_session, driver, start};
use craft::host::{Files, PickKind, Picked, ScriptedFiles};
use filmcraft_engine::project::{ClipId, Label};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::state::Mode;
use serde_json::{Value, json};

driver! {
    Driver { files: Arc<ScriptedFiles> };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn demo() -> Self {
        let files = Arc::new(ScriptedFiles::held());
        let installed = files.clone();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
        let harness = builder().build_eframe(move |cc| {
            let mut services = filmcraft_ui_egui::framework::HostServices::headless();
            services.files = installed;
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
            app
        });
        start(Self { harness, tx, files })
    }

    fn answer(&mut self, picked: Picked) {
        self.files.answer_next(picked).unwrap();
        self.frames(3);
    }

    fn confirm(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(3);
    }

    /// Whether the save prompt named `key` is open.
    fn prompt_keyed(&mut self, key: &str) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|ds| ds.iter().any(|d| d["key"] == key))
    }

    /// Whether the Open Project prompt is open.
    fn prompt(&mut self) -> bool {
        self.prompt_keyed("openProject")
    }
    fn path(&mut self) -> Option<String> {
        self.app().session.path.clone()
    }

    /// Make an unsaved change: the first clip turns yellow. Returns the clip.
    fn edit(&mut self) -> ClipId {
        let c = self.app().session.active_sequence().unwrap().video_tracks[0].items[0].id;
        self.exec("timeline.select", json!({"clips": [c.0]}));
        self.menu("edit.label.yellow");
        assert!(self.app().session.is_dirty());
        c
    }

    /// The label of `clip` in the open project.
    fn label(&mut self, clip: ClipId) -> Label {
        let p = &self.app().session.project;
        p.sequences().filter_map(|i| p.sequence(i.id)).find_map(|q| q.find_item(clip).map(|(_, it)| it.label)).unwrap()
    }

    /// File ▸ Open Project… with the Open dialog answering `path`.
    fn open_project(&mut self, path: &str) -> Value {
        let result = self.menu("file.open");
        self.answer(Picked::Paths(vec![path.into()]));
        result
    }

    /// The accessible label of the recent project row.
    fn recent(&mut self, path: &str) -> String {
        let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy();
        self.ok("ui.accessTree", json!({}))["nodes"]
            .as_array()
            .unwrap()
            .iter()
            // The row, not its thumbnail: both are named after the file.
            .filter(|row| row["role"] == "ListItem")
            .filter_map(|row| row["name"].as_str().map(str::to_owned))
            .find(|label| label.starts_with(name.as_ref()))
            .unwrap()
    }

    fn click_recent(&mut self, label: &str) {
        self.ok("ui.click", json!({"label": label}));
        self.frames(3);
    }
}

/// A folder for one test holding the demo project saved as `current.fcproj` and `other.fcproj`.
/// The session is left on `current.fcproj` with nothing unsaved.
fn projects(d: &mut Driver, test: &str) -> (PathBuf, String, String) {
    let dir = std::env::temp_dir().join(format!("fc-open-project-prompt-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let current = dir.join("current.fcproj").to_string_lossy().into_owned();
    let other = dir.join("other.fcproj").to_string_lossy().into_owned();
    d.exec("file.saveAs", json!({"path": other}));
    d.exec("file.saveAs", json!({"path": current}));
    assert!(!d.app().session.is_dirty());
    (dir, current, other)
}

#[test]
fn open_project_save_saves_the_changes_then_opens_the_chosen_project() {
    let mut d = Driver::demo();
    let (dir, current, other) = projects(&mut d, "save");
    let clip = d.edit();
    d.open_project(&other);
    d.confirm("save");
    assert!(!d.prompt());
    assert_eq!(d.path(), Some(other));
    assert!(!d.app().session.is_dirty());
    // the change was written to the project it was made in
    d.exec("file.open", json!({"path": current}));
    assert_eq!(d.label(clip), Label::Yellow);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_project_failed_save_keeps_the_prompt_and_chosen_project() {
    let mut d = Driver::demo();
    let (dir, _, other) = projects(&mut d, "failedSave");
    let folder = dir.join("current-folder");
    std::fs::create_dir(&folder).unwrap();
    let current = folder.join("current.fcproj").to_string_lossy().into_owned();
    d.exec("file.saveAs", json!({"path": current}));
    let clip = d.edit();
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::write(&folder, b"not a folder").unwrap();

    d.open_project(&other);
    d.confirm("save");
    assert!(d.prompt(), "the prompt stays open after a failed save");
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(dialogs.as_array().unwrap().iter().any(|dialog| dialog["fields"]["reason"].as_str().is_some_and(|reason| !reason.is_empty())));
    assert_eq!(d.path(), Some(current.clone()));
    assert!(d.app().session.is_dirty());
    assert_eq!(d.label(clip), Label::Yellow);
    assert!(d.app().ui.status.contains(&current), "the status shows the save error: {}", d.app().ui.status);
    d.confirm("dontSave");
    assert_eq!(d.path(), Some(other));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn close_project_and_quit_failed_save_keep_the_prompt() {
    for (command, prompt) in [("file.closeProject", "closeProject"), ("app.quit", "quit")] {
        let mut d = Driver::demo();
        let (dir, _, _) = projects(&mut d, prompt);
        let folder = dir.join("current-folder");
        std::fs::create_dir(&folder).unwrap();
        let current = folder.join("current.fcproj").to_string_lossy().into_owned();
        d.exec("file.saveAs", json!({"path": current}));
        let clip = d.edit();
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::write(&folder, b"not a folder").unwrap();

        if command == "app.quit" {
            d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
            d.frames(3);
        } else {
            d.menu(command);
        }
        assert!(d.prompt_keyed(prompt), "{command} shows its save prompt");
        d.confirm("save");
        assert!(d.prompt_keyed(prompt), "{command} keeps its prompt after a failed save");
        assert_eq!(d.path(), Some(current.clone()));
        assert!(d.app().session.is_dirty());
        assert_eq!(d.label(clip), Label::Yellow, "{command} keeps the change");
        assert!(d.app().ui.status.contains(&current), "{command} shows the save error: {}", d.app().ui.status);
        assert!(!d.app().quit_confirmed, "{command} does not confirm a quit");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn home_recent_with_unsaved_changes_asks_first() {
    let mut d = Driver::demo();
    let (dir, current, other) = projects(&mut d, "homeRecent");
    let first = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let clip = d.edit();
    d.click("header.home");
    let label = d.recent(&other);
    d.click_recent(&label);
    assert_eq!(d.path(), Some(current.clone()), "nothing opens before an answer");
    assert_eq!(d.app().ui.mode, Mode::Home, "Home stays while it asks");
    // Cancel: Home stays, with this project and its changes
    d.confirm("cancel");
    assert!(!d.prompt());
    assert_eq!((d.path(), d.app().ui.mode), (Some(current.clone()), Mode::Home));
    assert!(d.app().session.is_dirty());
    d.click_recent(&label);
    assert!(d.prompt());
    d.confirm("dontSave");
    assert!(!d.prompt());
    assert_eq!(d.path(), Some(other));
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert!(!d.app().session.is_dirty());
    // the project the change was made in is as it was saved
    d.exec("file.open", json!({"path": current}));
    assert_eq!(d.label(clip), first.label);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_recent_save_on_a_never_saved_project_switches_to_edit_once_it_opens() {
    let mut d = Driver::demo();
    let (dir, _, other) = projects(&mut d, "homeNeverSaved");
    d.app().session.path = None;
    d.edit();
    let saved = dir.join("saved.fcproj").to_string_lossy().into_owned();
    d.click("header.home");
    let label = d.recent(&other);
    d.click_recent(&label);
    assert_eq!(d.app().ui.mode, Mode::Home);
    d.confirm("save");
    d.answer(Picked::Saved { path: saved.into(), file_type: None });
    assert!(!d.prompt());
    assert_eq!(d.path(), Some(other));
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_project_asks_when_the_open_dialog_answers_in_a_later_frame() {
    let mut d = Driver::demo();
    let (dir, current, other) = projects(&mut d, "runner");
    d.edit();
    assert_eq!(d.menu("file.open"), json!({"dialog": "open"}));
    d.frames(3);
    assert!(!d.prompt());
    assert_eq!(d.path(), Some(current.clone()));
    d.answer(Picked::Paths(vec![other.clone().into()]));
    assert!(d.prompt());
    assert_eq!(d.path(), Some(current));
    d.confirm("dontSave");
    assert_eq!(d.path(), Some(other));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_project_save_waits_for_a_save_dialog_answered_later() {
    let mut d = Driver::demo();
    let (dir, _, other) = projects(&mut d, "saveLater");
    d.app().session.path = None;
    let clip = d.edit();
    let saved = dir.join("saved.fcproj").to_string_lossy().into_owned();
    d.menu("file.open");
    assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Open);
    d.answer(Picked::Paths(vec![other.clone().into()]));
    // the Save dialog is canceled: back to the prompt, nothing opens
    d.confirm("save");
    assert_eq!(d.files.requests().last().unwrap().kind, PickKind::Save);
    d.answer(Picked::Cancelled);
    assert!(d.prompt());
    assert_eq!(d.path(), None);
    // the save fails: the prompt stays, with the reason in the status line
    let blocker = dir.join("not-a-folder");
    std::fs::write(&blocker, b"").unwrap();
    d.confirm("save");
    d.answer(Picked::Saved { path: blocker.join("saved.fcproj"), file_type: None });
    assert!(d.prompt());
    assert!(!d.app().ui.status.is_empty());
    assert_eq!(d.path(), None);
    assert!(d.app().session.is_dirty());
    // the file is picked a few frames later: saved, then the chosen project opens
    d.confirm("save");
    d.frames(3);
    assert_eq!(d.path(), None, "nothing opens before the answer");
    d.answer(Picked::Saved { path: saved.clone().into(), file_type: None });
    assert!(!d.prompt());
    assert_eq!(d.path(), Some(other.clone()));
    assert!(!d.app().session.is_dirty());
    d.exec("file.open", json!({"path": saved}));
    assert_eq!(d.label(clip), Label::Yellow, "the change was saved");
    // a new project changed while the Save dialog is open: the late answer saves and opens nothing
    let late = dir.join("late.fcproj").to_string_lossy().into_owned();
    d.app().session.path = None;
    d.exec("file.newBin", json!({"name": "Late"}));
    assert!(d.app().session.is_dirty());
    d.menu("file.open");
    d.answer(Picked::Paths(vec![other.into()]));
    d.confirm("save");
    d.exec("file.newProject", json!({"name": "New", "force": true}));
    d.exec("file.newBin", json!({"name": "Changed"}));
    d.answer(Picked::Saved { path: late.clone().into(), file_type: None });
    assert!(!std::path::Path::new(&late).exists());
    assert_eq!(d.path(), None);
    assert!(d.app().session.is_dirty());
    assert!(!d.prompt());
    let _ = std::fs::remove_dir_all(&dir);

    // A late save answer finishes the newest prompt of the project it was asked for: the Quit prompt that replaced
    // the Open Project prompt saves, then quits.
    let mut d = Driver::demo();
    let (dir, _, other) = projects(&mut d, "newerPrompt");
    d.app().session.path = None;
    d.edit();
    d.open_project(&other);
    d.confirm("save");
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    assert!(d.prompt_keyed("quit"), "the Quit prompt replaces the Open Project prompt");
    let late = dir.join("superseded.fcproj");
    d.answer(Picked::Saved { path: late.clone(), file_type: None });
    assert!(late.is_file(), "the late answer saves the project");
    assert!(d.app().quit_confirmed, "and finishes the Quit prompt");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_save_prompt_closes_when_a_script_replaces_its_project() {
    let mut d = Driver::demo();
    let (dir, _, other) = projects(&mut d, "replaced");
    // Open Project
    d.edit();
    d.open_project(&other);
    assert!(d.prompt());
    d.exec("file.newProject", json!({"name": "New", "force": true}));
    d.exec("file.newBin", json!({"name": "Changed"}));
    assert!(!d.prompt());
    assert_eq!(d.path(), None);
    assert!(d.app().session.is_dirty(), "the new project's change is kept");
    // Close Project
    d.menu("file.closeProject");
    assert!(d.prompt_keyed("closeProject"));
    d.exec("file.newProject", json!({"name": "New", "force": true}));
    d.exec("file.newBin", json!({"name": "Changed"}));
    assert!(!d.prompt_keyed("closeProject"));
    assert!(d.app().session.is_dirty());
    // Quit
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    assert!(d.prompt_keyed("quit"));
    d.exec("file.newProject", json!({"name": "New", "force": true}));
    d.exec("file.newBin", json!({"name": "Changed"}));
    assert!(!d.prompt_keyed("quit"));
    assert!(!d.app().quit_confirmed);
    assert!(d.app().session.is_dirty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_is_blocked_while_a_save_as_pick_is_pending() {
    let mut d = Driver::demo();
    let (dir, _, _) = projects(&mut d, "blocked");
    d.app().session.path = None;
    d.edit();
    d.menu("file.saveAs");
    d.menu("file.closeProject");
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(dialogs.as_array().unwrap().iter().any(|dialog| dialog["fields"].get("saveBlocked").is_some()));
    let refused = d.call("ui.dialog.set", json!({"dialog": "top", "field": "choice", "value": "save"}));
    assert_eq!(refused["ok"], false);
    d.answer(Picked::Cancelled);
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(dialogs.as_array().unwrap().iter().any(|dialog| dialog["fields"].get("choice").is_some() && dialog["fields"].get("saveBlocked").is_none()));
    d.confirm("save");
    let saved = dir.join("saved.fcproj");
    d.answer(Picked::Saved { path: saved.clone(), file_type: None });
    assert!(saved.exists());
    assert!(!d.prompt_keyed("closeProject"), "the Close Project prompt closes once saved");
    assert_eq!(d.path(), None, "and the project closes");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_open_project_opens_a_file_and_shows_it_in_the_editor() {
    let mut d = Driver::demo();
    let (dir, current, other) = projects(&mut d, "homeOpen");
    d.click("header.home");
    // A cancelled dialog leaves Home and the open project as they were.
    d.click("home.file.open");
    assert_eq!(d.app().ui.mode, Mode::Home, "Home stays while the dialog is open");
    d.answer(Picked::Cancelled);
    assert_eq!((d.path(), d.app().ui.mode), (Some(current.clone()), Mode::Home));
    // With unsaved changes the picked project waits for the save prompt; Cancel keeps this one, on Home.
    d.edit();
    d.click("header.home");
    d.click("home.file.open");
    d.answer(Picked::Paths(vec![other.clone().into()]));
    assert!(d.prompt(), "Save Project asks before the picked file opens");
    d.confirm("cancel");
    assert_eq!((d.path(), d.app().ui.mode), (Some(current.clone()), Mode::Home));
    // Don't Save opens the picked file, and the editor shows it.
    d.click("home.file.open");
    d.answer(Picked::Paths(vec![other.clone().into()]));
    d.confirm("dontSave");
    assert_eq!((d.path(), d.app().ui.mode), (Some(other), Mode::Edit));
    // With no project open, it opens one the same way.
    d.exec("file.closeProject", json!({}));
    assert!(!d.app().project_open());
    d.click("home.file.open");
    d.answer(Picked::Paths(vec![current.clone().into()]));
    assert_eq!((d.path(), d.app().ui.mode), (Some(current), Mode::Edit));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_open_project_follows_a_file_that_opens_after_the_dialog_closes() {
    let mut d = Driver::demo();
    let (dir, current, other) = projects(&mut d, "homeLateOpen");
    d.click("header.home");
    // In the browser the picked file is read after the dialog closes, and opens only then: the editor still shows it.
    d.click("home.file.open");
    d.answer(Picked::Cancelled);
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home, "nothing opened yet");
    d.exec("file.open", json!({"path": other}));
    d.frames(2);
    assert_eq!((d.path(), d.app().ui.mode), (Some(other), Mode::Edit));
    // Once Home has been away, a project that opens later isn't the card's: Home stays.
    d.click("header.home");
    d.click("home.file.open");
    d.answer(Picked::Cancelled);
    d.click("header.mode.edit");
    d.click("header.home");
    d.exec("file.open", json!({"path": current}));
    d.frames(2);
    assert_eq!((d.path(), d.app().ui.mode), (Some(current), Mode::Home));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_s_new_project_and_demo_cards_ask_to_save_first() {
    for command in ["newProject", "openDemoProject"] {
        let card = format!("home.file.{command}");
        let mut d = Driver::demo();
        let (dir, current, _) = projects(&mut d, command);
        let clip = d.edit();
        let epoch = d.app().session.document_epoch;
        d.click("header.home");
        // Cancel keeps the project and the page.
        d.click(&card);
        assert!(d.prompt_keyed(command), "the card asks");
        d.confirm("cancel");
        assert!(!d.prompt_keyed(command));
        assert_eq!((d.app().session.document_epoch, d.app().ui.mode, d.path()), (epoch, Mode::Home, Some(current.clone())));
        assert!(d.app().session.is_dirty());
        assert_eq!(d.label(clip), Label::Yellow);
        // Save writes the change, then the card's project opens in the editor.
        d.click(&card);
        d.confirm("save");
        assert!(!d.prompt_keyed(command));
        assert_ne!(d.app().session.document_epoch, epoch);
        assert_eq!((d.app().ui.mode, d.path()), (Mode::Edit, None));
        assert_eq!(d.app().session.demo_open(), command == "openDemoProject");
        d.exec("file.open", json!({"path": current}));
        assert_eq!(d.label(clip), Label::Yellow, "the change was saved");
        // Don't Save drops it.
        d.exec("file.newBin", json!({"name": "Dropped"}));
        let saved = std::fs::read(&current).unwrap();
        d.click("header.home");
        d.click(&card);
        d.confirm("dontSave");
        assert_eq!((d.app().ui.mode, d.path()), (Mode::Edit, None));
        assert!(!d.app().session.is_dirty());
        assert_eq!(std::fs::read(&current).unwrap(), saved, "the file is as it was");
        assert!(!d.app().ui.status.contains("Kept the unsaved changes"), "no word of the copy kept as a precaution");
        // With nothing to save, nothing asks.
        d.exec("file.open", json!({"path": current}));
        let epoch = d.app().session.document_epoch;
        d.click("header.home");
        d.click(&card);
        assert!(!d.prompt_keyed(command));
        assert_ne!(d.app().session.document_epoch, epoch);
        assert_eq!(d.app().ui.mode, Mode::Edit);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_never_saved_project_is_saved_before_home_starts_a_new_one() {
    let mut d = Driver::demo();
    let (dir, _, _) = projects(&mut d, "newUnsaved");
    d.app().session.path = None;
    let clip = d.edit();
    let epoch = d.app().session.document_epoch;
    d.click("header.home");
    // A cancelled Save dialog keeps the prompt and the project.
    d.click("home.file.newProject");
    d.confirm("save");
    d.answer(Picked::Cancelled);
    assert!(d.prompt_keyed("newProject"));
    assert_eq!((d.app().session.document_epoch, d.app().ui.mode), (epoch, Mode::Home));
    let saved = dir.join("first.fcproj");
    d.confirm("save");
    d.answer(Picked::Saved { path: saved.clone(), file_type: None });
    assert!(!d.prompt_keyed("newProject"));
    assert_eq!((d.path(), d.app().ui.mode), (None, Mode::Edit));
    assert_eq!(d.app().session.project.sequences().count(), 0, "the new project is empty");
    d.exec("file.open", json!({"path": saved.to_string_lossy()}));
    assert_eq!(d.label(clip), Label::Yellow);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_s_don_t_save_goes_on_when_no_copy_of_the_changes_can_be_kept() {
    for command in ["newProject", "openDemoProject"] {
        let mut d = Driver::demo();
        // Never saved, with no auto-save folder: the engine refuses to replace it unless told to discard its changes.
        assert!(d.app().session.path.is_none() && d.app().session.persistence.is_none());
        d.exec("file.newProject", json!({"name": "Unsaved"}));
        d.exec("file.newBin", json!({"name": "Edited"}));
        let epoch = d.app().session.document_epoch;
        let refused = d.app().session.execute(&format!("file.{command}"), json!({})).unwrap_err().to_string();
        assert!(refused.contains("unsaved changes"), "{refused}");
        d.click("header.home");
        d.click(&format!("home.file.{command}"));
        assert!(d.prompt_keyed(command));
        assert_eq!(d.app().session.document_epoch, epoch, "nothing is replaced before an answer");
        d.confirm("dontSave");
        assert!(!d.prompt_keyed(command));
        let status = d.app().ui.status.clone();
        assert_ne!(d.app().session.document_epoch, epoch, "{command}: {status}");
        assert_eq!(d.app().ui.mode, Mode::Edit);
        assert!(!d.app().session.is_dirty());
    }
}

#[test]
fn file_new_asks_to_save_before_it_replaces_the_project() {
    for command in ["newProject", "openDemoProject"] {
        let id = format!("file.{command}");
        let mut d = Driver::demo();
        let (dir, current, _) = projects(&mut d, &format!("fileNew-{command}"));
        let clip = d.edit();
        let epoch = d.app().session.document_epoch;
        // Cancel keeps the project and its change.
        assert_eq!(d.menu(&id)["dialog"], command);
        assert!(d.prompt_keyed(command), "the menu asks");
        assert_eq!(d.app().session.document_epoch, epoch, "nothing is replaced before an answer");
        d.confirm("cancel");
        assert!(!d.prompt_keyed(command));
        assert_eq!((d.app().session.document_epoch, d.path()), (epoch, Some(current.clone())));
        assert!(d.app().session.is_dirty());
        assert_eq!(d.label(clip), Label::Yellow);
        // Save writes the change, then the new project replaces the old one.
        d.menu(&id);
        d.confirm("save");
        assert!(!d.prompt_keyed(command));
        assert_ne!(d.app().session.document_epoch, epoch);
        assert_eq!((d.path(), d.app().session.demo_open()), (None, command == "openDemoProject"));
        d.exec("file.open", json!({"path": current}));
        assert_eq!(d.label(clip), Label::Yellow, "the change was saved");
        // Don't Save drops it.
        d.exec("file.newBin", json!({"name": "Dropped"}));
        let saved = std::fs::read(&current).unwrap();
        d.menu(&id);
        d.confirm("dontSave");
        assert!(d.path().is_none() && !d.app().session.is_dirty());
        assert_eq!(std::fs::read(&current).unwrap(), saved, "the file is as it was");
        // With nothing to save, nothing asks.
        d.exec("file.open", json!({"path": current}));
        let epoch = d.app().session.document_epoch;
        d.menu(&id);
        assert!(!d.prompt_keyed(command));
        assert_ne!(d.app().session.document_epoch, epoch);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn new_project_s_shortcut_asks_to_save() {
    let mut d = Driver::demo();
    d.edit();
    let epoch = d.app().session.document_epoch;
    d.ok("ui.key", json!({"key": "Cmd+Alt+N"}));
    d.frames(3);
    assert!(d.prompt_keyed("newProject"));
    assert_eq!(d.app().session.document_epoch, epoch);
}

#[test]
fn the_empty_timeline_s_demo_button_asks_to_save() {
    let mut d = Driver::demo();
    let (dir, _, _) = projects(&mut d, "emptyTimeline");
    d.exec("file.newProject", json!({"name": "Mine"}));
    // Unsaved work, and no sequence yet.
    d.exec("file.newBin", json!({"name": "Footage"}));
    d.frames(3);
    let epoch = d.app().session.document_epoch;
    d.click("timeline.openDemo");
    assert!(d.prompt_keyed("openDemoProject"));
    d.confirm("cancel");
    assert_eq!((d.app().session.document_epoch, d.app().session.project.name.as_str()), (epoch, "Mine"));
    d.click("timeline.openDemo");
    d.confirm("dontSave");
    assert!(d.app().session.demo_open());
    // With nothing to save, nothing asks.
    d.exec("file.newProject", json!({"name": "Clean"}));
    d.frames(3);
    d.click("timeline.openDemo");
    assert!(!d.prompt_keyed("openDemoProject"));
    assert!(d.app().session.demo_open());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_script_s_new_project_is_not_asked_to_save() {
    for command in ["newProject", "openDemoProject"] {
        for params in [json!({}), json!({"force": true})] {
            let mut d = Driver::demo();
            let (dir, _, _) = projects(&mut d, &format!("script-{command}-{}", params == json!({})));
            d.edit();
            let epoch = d.app().session.document_epoch;
            // The engine keeps a copy next to the project.
            let answer = d.exec(&format!("file.{command}"), params.clone());
            d.frames(3);
            assert!(!d.prompt_keyed(command));
            assert_ne!(d.app().session.document_epoch, epoch);
            assert!(answer["snapshot"].is_string(), "{command}: {answer}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn new_project_s_prompt_closes_when_a_script_replaces_the_project() {
    let mut d = Driver::demo();
    d.edit();
    d.menu("file.newProject");
    assert!(d.prompt_keyed("newProject"));
    d.exec("file.newProject", json!({"name": "Replacement", "force": true}));
    d.exec("file.newBin", json!({"name": "Kept"}));
    d.frames(3);
    assert!(!d.prompt_keyed("newProject"), "it asked about the project that is gone");
    assert!(d.app().session.is_dirty());
    assert_eq!(d.app().session.project.name, "Replacement");
}
