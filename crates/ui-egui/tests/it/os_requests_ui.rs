//! What the OS asks of the app from outside: files opened while FilmCraft runs (macOS: a Finder
//! double-click, Open With, a drop on the Dock icon) and the Dock's Quit.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, demo_session, driver, start};
use craft::host::{Picked, ScriptedFiles, Wake};
use craft::platform::open::{FileIntake, IntakeSender};
use filmcraft_engine::Session;
use filmcraft_engine::project::BinEntry;
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::panels::project::ProjectKey;
use filmcraft_ui_egui::state::Mode;
use serde_json::json;

driver! {
    Driver { os: IntakeSender, files: Arc<ScriptedFiles> };
}

impl Driver {
    fn new(session: Session) -> Self {
        Self::with(session, FilmcraftApp::with_control)
    }

    fn with(session: Session, control: fn(FilmcraftApp, std::sync::mpsc::Receiver<filmcraft_ui_egui::control::ControlRequest>) -> FilmcraftApp) -> Self {
        let (intake, os) = FileIntake::new(Wake::new(|| {}));
        let (tx, rx) = channel();
        let app = control(FilmcraftApp::new(session, &egui::Context::default()), rx).with_os_requests(Rc::new(intake));
        let files = Arc::new(ScriptedFiles::held());
        let mut services = filmcraft_ui_egui::framework::HostServices::headless();
        services.files = files.clone();
        let harness = builder().build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
            app
        });
        start(Self { harness, tx, os, files })
    }

    /// The OS asks to open `paths`; the next frame handles it.
    fn os_open(&mut self, paths: &[&Path]) {
        self.os.open(paths.iter().map(PathBuf::from).collect());
        self.frames(1);
    }

    /// The app sent `cmd` to the window in the last frame.
    fn sent(&self, cmd: &egui::ViewportCommand) -> bool {
        self.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(cmd))
    }

    /// Whether the save prompt named `key` is open.
    fn prompt(&mut self, key: &str) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|ds| ds.iter().any(|d| d["key"] == key))
    }

    fn answer(&mut self, choice: &str) {
        self.choose(choice);
        assert!(!self.prompt("openProject"));
    }

    /// Answer the prompt with `choice`, which another prompt may follow.
    fn choose(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(3);
    }

    /// Make an unsaved change: a bin named `Unsaved`.
    fn edit(&mut self) {
        self.exec("file.newBin", json!({"name": "Unsaved"}));
        assert!(self.app().session.is_dirty());
    }

    fn path(&mut self) -> Option<PathBuf> {
        self.app().session.path.as_ref().map(PathBuf::from)
    }

    fn has_item(&mut self, name: &str) -> bool {
        self.app().session.project.items.values().any(|item| item.name.starts_with(name))
    }

    fn has_unsaved_bin(&mut self) -> bool {
        self.app().session.project.root.children.iter().any(|entry| matches!(entry, BinEntry::Bin(bin) if bin.name == "Unsaved"))
    }
}

/// A folder holding `Harbour Cut.fcproj` (the demo project), `Broken.fcproj` (which no one can open) and `Room Tone.wav`.
fn files() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (cut, broken, wav) = (dir.path().join("Harbour Cut.fcproj"), dir.path().join("Broken.fcproj"), dir.path().join("Room Tone.wav"));
    demo_session().execute("file.saveAs", json!({"path": cut.to_string_lossy()})).unwrap();
    std::fs::write(&broken, b"not a project").unwrap();
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.0; 4800], 1, 48_000)).unwrap();
    (dir, cut, broken, wav)
}

#[test]
fn a_project_and_media_opened_from_the_os_open_from_home_and_bring_the_window_forward() {
    let (_dir, cut, _, wav) = files();
    let mut d = Driver::new(Session::default());
    d.app().show_home_without_project();
    d.frames(1);
    d.os_open(&[&wav, &cut]);
    assert!(d.sent(&egui::ViewportCommand::Focus), "the window comes forward");
    assert_eq!(d.path(), Some(cut));
    assert!(d.has_item("Room Tone"), "the media is imported into the project opened with it");
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

#[test]
fn media_opened_from_the_os_is_imported_into_the_open_project() {
    let (_dir, _, _, wav) = files();
    let mut d = Driver::new(demo_session());
    let items = d.app().session.project.items.len();
    d.os_open(&[&wav]);
    assert!(d.has_item("Room Tone"));
    assert_eq!(d.app().session.project.items.len(), items + 1, "beside what was there");
}

/// The open project's file, opened again, only brings the window forward: nothing is asked or read again.
#[test]
fn the_open_project_opened_again_from_the_os_keeps_its_unsaved_changes() {
    let (_dir, cut, _, _) = files();
    let mut d = Driver::new(demo_session());
    d.os_open(&[&cut]);
    d.edit();
    d.app().ui.mode = Mode::Home;
    d.os_open(&[&cut]);
    assert!(d.sent(&egui::ViewportCommand::Focus));
    assert!(!d.prompt("openProject"));
    assert!(d.has_unsaved_bin() && d.app().session.is_dirty());
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

#[test]
fn a_project_opened_from_the_os_asks_before_it_replaces_unsaved_changes() {
    let (dir, cut, _, wav) = files();
    let mine = dir.path().join("Mine.fcproj");
    let mut d = Driver::new(demo_session());
    d.exec("file.saveAs", json!({"path": mine.to_string_lossy()}));
    d.edit();
    // Cancel keeps the project and its changes.
    d.os_open(&[&cut, &wav]);
    assert!(d.sent(&egui::ViewportCommand::Focus), "the window comes forward to ask");
    d.frames(2);
    assert!(d.prompt("openProject"));
    assert_eq!(d.path(), Some(mine.clone()), "nothing opens before the answer");
    d.answer("cancel");
    assert_eq!(d.path(), Some(mine.clone()));
    assert!(d.has_unsaved_bin() && d.app().session.is_dirty() && !d.has_item("Room Tone"));
    // Save writes them, then opens the project with its media.
    d.os_open(&[&cut, &wav]);
    d.frames(2);
    d.answer("save");
    assert_eq!(d.path(), Some(cut.clone()));
    assert!(d.has_item("Room Tone") && !d.has_unsaved_bin());
    // Don't Save drops the import just made.
    d.os_open(&[&mine]);
    d.frames(2);
    d.answer("dontSave");
    assert_eq!(d.path(), Some(mine));
    assert!(d.has_unsaved_bin(), "Save wrote the change");
}

/// A file dialog's answer is for the project it was opened over: a project opened from the OS meanwhile waits for it,
/// so a Save As never writes the wrong one.
#[test]
fn a_project_opened_from_the_os_waits_for_an_open_file_dialog() {
    let (dir, cut, _, _) = files();
    let mut d = Driver::new(demo_session());
    d.exec("file.newBin", json!({"name": "Unsaved"}));
    d.menu("file.saveAs");
    d.os_open(&[&cut]);
    d.frames(3);
    assert!(!d.prompt("openProject"));
    assert_eq!(d.path(), None, "nothing opens under the dialog");
    let mine = dir.path().join("Mine.fcproj");
    assert!(d.files.answer(Picked::Saved { path: mine.clone(), file_type: None }).is_some(), "the dialog was open");
    d.frames(3);
    assert_eq!(d.path(), Some(cut));
    let saved = std::fs::read_to_string(mine).unwrap();
    assert!(saved.contains("Unsaved"), "Save As wrote the project it was chosen for");
}

/// A project that can't be opened leaves the open one as it was: its unsaved changes stay, whatever the prompt's answer,
/// and the media that came along is not imported into it.
#[test]
fn a_project_from_the_os_that_fails_to_open_keeps_the_open_project() {
    let (dir, _, broken, wav) = files();
    let missing = dir.path().join("Gone.fcproj");
    for bad in [&broken, &missing] {
        let mut d = Driver::new(demo_session());
        crate::support::allow_host_error_text(&d.harness.ctx);
        d.os_open(&[bad, &wav]);
        assert_eq!(d.path(), None);
        assert!(!d.app().ui.status.is_empty(), "the status line says why");
        assert!(!d.has_item("Room Tone"));

        d.app().ui.status.clear();
        d.edit();
        d.os_open(&[bad, &wav]);
        d.frames(2);
        d.answer("dontSave");
        assert_eq!(d.path(), None);
        assert!(d.has_unsaved_bin() && d.app().session.is_dirty(), "the unsaved changes are still there");
        assert!(!d.app().ui.status.is_empty(), "the status line says why");
        assert!(!d.has_item("Room Tone"));
    }
}

/// A take whose input failed ends in a file of its own, and the project the OS asked for still opens.
#[test]
fn a_project_opened_from_the_os_opens_after_the_take_of_a_failed_input() {
    let (dir, cut, _, _) = files();
    let takes = dir.path().join("takes");
    std::fs::write(&takes, b"not a directory").unwrap();
    let mut d = Driver::new(demo_session());
    crate::support::allow_host_error_text(&d.harness.ctx);
    d.app().session.voiceover.input = Some(Box::new(crate::voiceover_ui::FailedInput));
    d.exec("file.projectSettings.scratchDisks", json!({"captured": takes.to_string_lossy()}));
    d.exec("file.saveAs", json!({"path": dir.path().join("current.fcproj").to_string_lossy()}));
    d.exec("audio.voiceover.start", json!({"track": "A1", "time": 0, "preroll": 0}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    d.frames(2);
    assert!(d.app().session.voiceover.recording(), "the take is kept while it can't be written");
    std::fs::remove_file(&takes).unwrap();
    d.os_open(&[&cut]);
    d.frames(3);
    assert_eq!(d.path(), Some(cut), "{}", d.app().ui.status);
    assert_eq!(std::fs::read_dir(&takes).unwrap().count(), 1, "the take is in a file");
}

/// One request at a time: files opened from the OS while the save prompt is open wait for its answer, so nothing that
/// was asked for is lost. So do those that come in the same pass.
#[test]
fn files_opened_from_the_os_wait_for_the_save_prompt() {
    let (dir, cut, _, wav) = files();
    let next = dir.path().join("Next.fcproj");
    std::fs::copy(&cut, &next).unwrap();
    for (together, first) in [(false, "dontSave"), (true, "dontSave"), (false, "cancel")] {
        let mut d = Driver::new(demo_session());
        d.edit();
        d.os.open(vec![cut.clone(), wav.clone()]);
        if !together {
            d.frames(3);
            assert!(d.prompt("openProject"));
        }
        d.os_open(&[&next]);
        assert!(d.sent(&egui::ViewportCommand::Focus), "the window comes forward to show the prompt");
        d.frames(3);
        assert_eq!(d.path(), None, "nothing opens before the answer");
        d.choose(first);
        if first == "cancel" {
            assert_eq!(d.path(), None);
            assert!(d.has_unsaved_bin() && !d.has_item("Room Tone"));
        } else {
            assert_eq!(d.path(), Some(cut.clone()), "the first project opens");
            assert!(d.has_item("Room Tone"), "with its media");
        }
        // which is unsaved, so the second one asks too
        assert!(d.prompt("openProject"));
        d.answer("dontSave");
        assert_eq!(d.path(), Some(next.clone()));
        assert!(!d.has_item("Room Tone") && !d.has_unsaved_bin());
    }
}

/// Media opened from the OS with a project, or right after it, goes to the top of that project, even when a bin of the
/// one that was open showed and has the number of one of its own.
#[test]
fn media_opened_from_the_os_with_a_project_goes_to_the_top_of_that_project() {
    let (dir, cut, _, wav) = files();
    let next = dir.path().join("Next.fcproj");
    std::fs::copy(&cut, &next).unwrap();
    for (unsaved, with_it) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut d = Driver::new(Session::default());
        d.os_open(&[&cut]);
        let bin = d.app().session.project.root.children.iter().find_map(|entry| if let BinEntry::Bin(bin) = entry { Some(bin.id) } else { None });
        d.app().ui.project_panel.main.shown = Some(ProjectKey::Bin(bin.expect("the project has a bin").0));
        assert_eq!(Some(d.app().import_bin()), bin, "its panel shows a bin");
        if unsaved {
            d.edit();
        }
        if with_it {
            d.os_open(&[&next, &wav]);
        } else {
            d.os.open(vec![next.clone()]);
            d.os_open(&[&wav]);
        }
        d.frames(2);
        if unsaved {
            d.answer("dontSave");
        }
        assert_eq!(d.path(), Some(next.clone()));
        let project = &d.app().session.project;
        let top = project
            .root
            .children
            .iter()
            .any(|entry| matches!(entry, BinEntry::Item(id) if project.item(*id).is_some_and(|item| item.name.starts_with("Room Tone"))));
        assert!(top, "unsaved: {unsaved}, with it: {with_it}");
    }
}

#[test]
fn quit_from_the_os_asks_about_unsaved_changes() {
    let mut d = Driver::new(demo_session());
    d.edit();
    d.os.quit();
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::Close), "the window is asked to close");
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    assert!(d.prompt("quit"));
    assert!(!d.app().quit_confirmed);
}

/// A file that comes with Quit waits for what Quit asks, and opens if the app stays.
#[test]
fn a_project_from_the_os_waits_for_the_question_quit_asks() {
    let (_dir, cut, _, _) = files();
    let mut d = Driver::new(demo_session());
    d.edit();
    d.os.quit();
    d.os_open(&[&cut]);
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(3);
    assert!(d.prompt("quit") && !d.prompt("openProject"));
    d.choose("cancel");
    assert!(d.prompt("openProject"));
    d.answer("dontSave");
    assert_eq!(d.path(), Some(cut));
}

/// Files that come with Quit wait for what it asks in a frame laid out more than once too, and never open once the app
/// is quitting.
#[test]
fn files_from_the_os_wait_for_quit_in_a_frame_laid_out_twice() {
    let (_dir, _, _, wav) = files();
    for (choice, opens) in [("cancel", true), ("dontSave", false)] {
        let mut d = Driver::new(demo_session());
        d.edit();
        let passes = Arc::new(AtomicUsize::new(0));
        let counted = passes.clone();
        d.harness.ctx.on_end_pass(
            "lay out twice",
            Arc::new(move |ctx| {
                counted.fetch_add(1, Ordering::Relaxed);
                if ctx.current_pass_index() == 0 {
                    ctx.request_discard("test");
                }
            }),
        );
        let frame = d.harness.ctx.cumulative_frame_nr();
        d.os.quit();
        d.os_open(&[&wav]);
        let frames = d.harness.ctx.cumulative_frame_nr() - frame;
        assert_eq!(passes.load(Ordering::Relaxed) as u64, 2 * frames, "each frame is laid out twice");
        assert!(!d.has_item("Room Tone"), "nothing is imported before Quit asks");
        d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        d.frames(3);
        assert!(d.prompt("quit") && !d.has_item("Room Tone"));
        d.choose(choice);
        assert_eq!(d.app().quit_confirmed, !opens);
        assert_eq!(d.has_item("Room Tone"), opens, "{choice}");
    }
}

/// A window that takes control input only takes no files from outside, and still quits.
#[test]
fn a_control_only_window_ignores_files_from_the_os_but_quits() {
    let (_dir, cut, _, _) = files();
    let mut d = Driver::with(demo_session(), FilmcraftApp::with_control_input_only);
    d.os_open(&[&cut]);
    assert!(!d.sent(&egui::ViewportCommand::Focus));
    assert_eq!(d.path(), None);
    d.os.quit();
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::Close));
}
