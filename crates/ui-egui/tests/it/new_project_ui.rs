//! Headless UI tests of the New Project window, which Home's New Project card and File ▸ New ▸ Project… open.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::channel;

use crate::support::{Drive, builder, demo_session, driver, save_snapshot, start, with_snapshots};
use craft::host::{Files, Picked, ScriptedFiles};
use filmcraft_engine::{FsServices, Services, Session};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::state::Mode;
use serde_json::{Value, json};

driver! {
    Driver { files: Arc<ScriptedFiles>, dir: tempfile::TempDir };
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    /// The demo project, saved and unchanged, with the window set to open on an empty folder.
    fn demo() -> Self {
        let mut d = Self::with(demo_session());
        let current = d.file("open/current.fcproj");
        std::fs::create_dir_all(current.parent().unwrap()).unwrap();
        std::fs::create_dir_all(d.file("new")).unwrap();
        d.exec("file.saveAs", json!({"path": current}));
        let folder = d.file("new").to_string_lossy().into_owned();
        d.app().session.prefs.general.new_project_folder = folder;
        d
    }

    fn with(session: Session) -> Self {
        let files = Arc::new(ScriptedFiles::held());
        let installed = files.clone();
        let (tx, rx) = channel();
        let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
        let harness = with_snapshots(builder()).build_eframe(move |cc| {
            let mut services = filmcraft_ui_egui::framework::HostServices::headless();
            services.files = installed;
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
            app
        });
        start(Self { harness, tx, files, dir: tempfile::tempdir().unwrap() })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn is_open(&mut self, key: &str) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|open| open.iter().any(|dialog| dialog["key"] == key))
    }

    fn window(&mut self) -> bool {
        self.is_open("newProject")
    }

    fn asks_to_save(&mut self) -> bool {
        self.is_open("newProject.save")
    }

    fn open_window(&mut self) {
        assert_eq!(self.menu("file.newProject")["dialog"], "newProject");
        self.frames(3);
        assert!(self.window());
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(3);
    }

    fn set(&mut self, field: &str, value: &str) {
        self.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": field, "value": value}]}));
        self.frames(3);
    }

    fn create(&mut self) {
        self.click("newProject.create");
        self.frames(2);
    }

    fn confirm(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(4);
    }

    fn field(&mut self, id: &str) -> String {
        let id = format!("newProject.{id}");
        self.find_element(&id).unwrap_or_else(|| panic!("missing {id}"))["value"].as_str().unwrap_or_default().to_owned()
    }

    /// Whether the screen shows `text`.
    fn says(&mut self, text: &str) -> bool {
        fn holds(node: &Value, text: &str) -> bool {
            ["name", "value", "description"].iter().any(|key| node[key].as_str().is_some_and(|shown| shown.contains(text)))
        }
        self.ok("ui.accessTree", json!({}))["nodes"].as_array().unwrap().iter().any(|node| holds(node, text))
    }

    /// The open project's file and how many projects opened before it.
    fn project(&mut self) -> (Option<PathBuf>, u64) {
        let session = &self.app().session;
        (session.path.clone().map(PathBuf::from), session.document_epoch)
    }

    fn change(&mut self) {
        self.exec("file.newBin", json!({"name": "Added"}));
        assert!(self.app().session.is_dirty());
    }
}

/// Whether the project in `file` has the bin `Driver::change` adds.
fn has_the_change(file: &Path) -> bool {
    let mut session = Session::default();
    session.execute("file.open", json!({"path": file})).unwrap();
    session.project.root.children.iter().any(|node| matches!(node, filmcraft_engine::project::BinEntry::Bin(bin) if bin.name == "Added"))
}

fn names_in(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

#[test]
fn home_s_card_creates_a_project_that_is_already_saved() {
    let mut d = Driver::demo();
    let before = d.project();
    d.click("header.home");
    d.click("home.file.newProject");
    assert!(d.window(), "the card opens the window");
    assert_eq!((d.project(), d.app().ui.mode), (before, Mode::Home), "nothing is replaced yet");
    // "Untitled" is selected: typing replaces it, and Enter creates.
    save_snapshot(&mut d, 2, "new-project-home.png");
    assert_eq!(d.field("name"), "Untitled");
    assert_eq!(Path::new(&d.field("location")), d.file("new"));
    d.ok("ui.type", json!({"text": "Trailer"}));
    d.frames(2);
    assert_eq!(d.field("name"), "Trailer");
    d.key("Enter");
    assert!(!d.window());
    let file = d.file("new/Trailer.fcproj");
    assert_eq!((d.project().0, d.app().ui.mode), (Some(file.clone()), Mode::Edit));
    assert!(!d.app().session.is_dirty() && file.exists());
    assert_eq!(d.app().session.project.name, "Trailer");
    assert_eq!(d.app().session.project.sequences().count(), 0, "the new project is empty");
    assert_eq!(d.app().session.prefs.general.recent_projects.first().map(PathBuf::from), Some(file.clone()));
    // Work in it saves to its file with no dialog, and opens again.
    d.change();
    d.menu("file.save");
    assert!(!d.app().session.is_dirty());
    let current = d.file("open/current.fcproj");
    d.exec("file.open", json!({"path": current}));
    d.exec("file.open", json!({"path": file}));
    assert_eq!(d.app().session.project.name, "Trailer");
    assert!(has_the_change(&file));
}

#[test]
fn the_shortcut_opens_the_window_and_escape_closes_it() {
    let mut d = Driver::demo();
    let before = d.project();
    d.key("Cmd+Alt+N");
    assert!(d.window());
    d.key("Escape");
    assert!(!d.window());
    assert_eq!(d.project(), before);
    assert!(names_in(&d.file("new")).is_empty());
    d.open_window();
    d.click("newProject.cancel");
    assert!(!d.window());
    assert_eq!(d.project(), before);
}

#[test]
fn it_never_replaces_a_file() {
    let mut d = Driver::demo();
    let before = d.project();
    let taken = d.file("new/Untitled.fcproj");
    std::fs::write(&taken, b"keep me").unwrap();
    d.open_window();
    assert_eq!(d.field("name"), "Untitled 2", "the suggestion skips the taken name");
    d.set("name", "Untitled");
    d.create();
    assert!(d.window() && d.says("“Untitled.fcproj” already exists in this folder"));
    save_snapshot(&mut d, 2, "new-project-taken.png");
    assert_eq!(d.project(), before);
    assert_eq!(std::fs::read(&taken).unwrap(), b"keep me");
    // Another name goes through.
    d.set("name", "Untitled 3.fcproj");
    d.create();
    assert!(!d.window());
    assert_eq!(d.project().0, Some(d.file("new/Untitled 3.fcproj")));
}

#[test]
fn browse_moves_the_location_and_a_suggested_name_follows() {
    let mut d = Driver::demo();
    let other = d.file("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("Untitled.fcproj"), b"taken").unwrap();
    let browse = |d: &mut Driver, to: &Path| {
        d.click("newProject.location.browse");
        d.files.answer_next(Picked::Paths(vec![to.to_owned()])).unwrap();
        d.frames(4);
    };
    d.open_window();
    assert_eq!(d.field("name"), "Untitled");
    browse(&mut d, &other);
    assert_eq!((PathBuf::from(d.field("location")), d.field("name")), (other.clone(), "Untitled 2".into()));
    // A name the user typed stays.
    d.set("name", "Mine");
    let new = d.file("new");
    browse(&mut d, &new);
    assert_eq!((PathBuf::from(d.field("location")), d.field("name")), (new, "Mine".into()));
    browse(&mut d, &other);
    d.create();
    assert_eq!(d.project().0, Some(other.join("Mine.fcproj")));
    // The next one starts there.
    d.open_window();
    assert_eq!(PathBuf::from(d.field("location")), other);
}

#[test]
fn what_cannot_be_created_says_why_and_keeps_the_project() {
    let mut d = Driver::demo();
    let before = d.project();
    d.change();
    let new = d.file("new").to_string_lossy().into_owned();
    d.open_window();
    // No name.
    for name in ["", "  ", ".fcproj"] {
        d.set("name", name);
        d.create();
        assert!(d.window() && !d.asks_to_save() && d.says("Enter a project name"), "{name:?}");
    }
    // A name no file can have.
    for name in ["A/B", "..\\A", "Why?"] {
        d.set("name", name);
        d.create();
        assert!(d.window() && !d.asks_to_save() && d.says("A project name can't contain"), "{name}");
    }
    d.set("name", "Trailer");
    // No folder.
    let missing = d.file("missing");
    let file = d.file("open/current.fcproj");
    for location in ["", missing.to_str().unwrap(), file.to_str().unwrap(), "new"] {
        d.set("location", location);
        d.create();
        assert!(d.window() && !d.asks_to_save() && d.says("There is no folder at this location"), "{location}");
    }
    assert!(!missing.exists());
    assert_eq!(d.project(), before);
    assert!(d.app().session.is_dirty());
    assert!(names_in(Path::new(&new)).is_empty());
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_says_so_and_keeps_the_project() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut d = Driver::demo();
    let before = d.project();
    let locked = d.file("locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), b"").is_ok() {
        eprintln!("skipped: this user can write to a read-only folder");
        return;
    }
    d.open_window();
    d.set("name", "Trailer");
    d.set("location", locked.to_str().unwrap());
    d.create();
    assert!(d.window() && d.says("Permission denied"));
    assert_eq!(d.project(), before);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    d.set("name", "Trailer 2");
    d.create();
    assert_eq!(d.project().0, Some(locked.join("Trailer 2.fcproj")));
}

#[test]
fn unsaved_changes_are_asked_about_before_anything_is_created() {
    let mut d = Driver::demo();
    let (current, _) = d.project();
    let current = current.unwrap();
    let before = d.project();
    d.change();
    d.open_window();
    d.set("name", "First");
    // Cancel goes back to the window, with what was typed.
    d.create();
    assert!(d.asks_to_save());
    assert!(names_in(&d.file("new")).is_empty(), "nothing is created before an answer");
    d.confirm("cancel");
    assert!(d.window() && !d.asks_to_save());
    assert_eq!((d.project(), d.field("name")), (before.clone(), "First".into()));
    assert!(d.app().session.is_dirty());
    // Don't Save drops the changes.
    let saved = std::fs::read(&current).unwrap();
    d.create();
    d.confirm("dontSave");
    assert!(!d.window() && !d.asks_to_save());
    assert_eq!(d.project().0, Some(d.file("new/First.fcproj")));
    assert!(!d.app().session.is_dirty());
    assert_eq!(std::fs::read(&current).unwrap(), saved, "the file is as it was");
    assert!(!d.app().ui.status.contains("Kept the unsaved changes"), "no word of the copy kept as a precaution");
    // Save writes them first.
    d.exec("file.open", json!({"path": current}));
    d.change();
    d.click("header.home");
    d.click("home.file.newProject");
    d.set("name", "Second");
    d.key("Enter");
    assert!(d.asks_to_save());
    d.confirm("save");
    assert!(!d.window() && !d.asks_to_save());
    assert_eq!((d.project().0, d.app().ui.mode), (Some(d.file("new/Second.fcproj")), Mode::Edit));
    assert!(has_the_change(&current));
}

#[test]
fn a_project_never_saved_is_saved_where_the_user_chooses_first() {
    let mut d = Driver::demo();
    d.app().session.path = None;
    let before = d.project();
    d.change();
    d.open_window();
    d.set("name", "Next");
    d.create();
    d.confirm("save");
    d.files.answer_next(Picked::Cancelled).unwrap();
    d.frames(4);
    assert!(d.asks_to_save(), "a cancelled Save dialog keeps the question");
    assert_eq!(d.project(), before);
    let saved = d.file("open/first.fcproj");
    d.confirm("save");
    d.files.answer_next(Picked::Saved { path: saved.clone(), file_type: None }).unwrap();
    d.frames(5);
    assert!(!d.window() && !d.asks_to_save());
    assert_eq!(d.project().0, Some(d.file("new/Next.fcproj")));
    assert!(has_the_change(&saved));
}

#[test]
fn a_create_that_fails_after_the_question_goes_back_to_the_window() {
    let mut d = Driver::demo();
    let before = d.project();
    d.change();
    d.open_window();
    d.set("name", "Trailer");
    d.create();
    // Another app takes the name while the question is up.
    let file = d.file("new/Trailer.fcproj");
    std::fs::write(&file, b"keep me").unwrap();
    d.confirm("dontSave");
    assert!(d.window() && !d.asks_to_save() && d.says("already exists"));
    assert_eq!(d.project(), before);
    assert!(d.app().session.is_dirty(), "the changes are still there");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    d.set("name", "Trailer 2");
    d.create();
    d.confirm("dontSave");
    assert!(!d.window());
    assert_eq!(d.project().0, Some(d.file("new/Trailer 2.fcproj")));
}

/// A voice-over take in progress that cannot be saved: Cancel goes back to the window with the take kept, Discard take
/// creates the project.
#[test]
fn an_unsaved_take_is_asked_about_before_anything_is_created() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    let blocker = d.file("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    d.exec("file.projectSettings.scratchDisks", json!({"captured": blocker}));
    d.exec("file.save", json!({}));
    d.exec("audio.voiceover.start", json!({"track": "A1", "time": 0, "preroll": 0}));
    d.exec("playhead.set", json!({"seconds": 1.0}));
    let before = d.project();
    d.open_window();
    d.set("name", "Next");
    d.create();
    assert!(d.is_open("voiceover.unsaved"), "{}", d.app().ui.status);
    d.confirm("cancel");
    assert!(d.window() && d.app().session.voiceover.recording());
    assert_eq!(d.project(), before);
    d.create();
    d.confirm("proceed");
    assert!(!d.window() && !d.app().session.voiceover.recording());
    assert_eq!(d.project().0, Some(d.file("new/Next.fcproj")));
}

#[test]
fn a_question_closed_by_a_script_leaves_the_window_usable() {
    let mut d = Driver::demo();
    d.change();
    d.open_window();
    d.set("name", "Trailer");
    d.create();
    assert!(d.asks_to_save());
    d.exec("file.newProject", json!({"name": "Script's", "force": true}));
    d.frames(4);
    assert!(d.window() && !d.asks_to_save());
    d.create();
    assert!(!d.window());
    assert_eq!(d.project().0, Some(d.file("new/Trailer.fcproj")));
}

#[test]
fn a_script_gets_no_window() {
    let mut d = Driver::demo();
    let file = d.file("new/Script.fcproj");
    for params in [json!({}), json!({"name": "Named"}), json!({"path": file})] {
        let (_, epoch) = d.project();
        d.exec("file.newProject", params.clone());
        d.frames(3);
        assert!(!d.window(), "{params}");
        assert_ne!(d.project().1, epoch, "{params}");
    }
    assert_eq!(d.project().0, Some(file));
    // Nor does a menu command given what to create.
    d.ok("ui.menu.invoke", json!({"id": "file.newProject", "params": {"name": "Named"}}));
    d.frames(3);
    assert!(!d.window());
    assert_eq!(d.app().session.project.name, "Named");
}

#[test]
fn the_folder_is_remembered_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let prefs = dir.path().join("preferences.json");
    let session = || {
        let mut session = demo_session();
        session.prefs_path = Some(prefs.clone());
        session
    };
    let mut d = Driver::with(session());
    d.open_window();
    d.set("location", dir.path().to_str().unwrap());
    d.set("name", "Kept");
    d.create();
    assert_eq!(d.project().0, Some(dir.path().join("Kept.fcproj")));
    drop(d);
    let mut reopened = session();
    reopened.prefs = filmcraft_engine::autosave::Preferences::load(&prefs);
    let mut d = Driver::with(reopened);
    d.open_window();
    assert_eq!(Path::new(&d.field("location")), dir.path());
    d.key("Escape");
    // Gone since: the window starts in Documents or the home folder.
    d.app().session.prefs.general.new_project_folder = dir.path().join("gone").to_string_lossy().into_owned();
    d.open_window();
    let shown = d.field("location");
    assert!(Path::new(&shown).is_dir(), "{shown}");
}

/// The disk of a user whose Documents folder isn't in the home folder.
struct DocumentsIn(PathBuf);

impl Services for DocumentsIn {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        FsServices.list_dir(dir)
    }
    fn home_dir(&self) -> Option<String> {
        Some(self.0.join("home").to_string_lossy().into_owned())
    }
    fn documents_dir(&self) -> Option<String> {
        Some(self.0.join("moved").to_string_lossy().into_owned())
    }
}

#[test]
fn the_first_window_starts_in_documents_wherever_that_is() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("home/Documents")).unwrap();
    let mut session = Session::new(Arc::new(DocumentsIn(dir.path().to_owned())));
    session.execute("file.openDemoProject", json!({})).unwrap();
    let mut d = Driver::with(session);
    for expected in ["home", "moved"] {
        std::fs::create_dir_all(dir.path().join(expected)).unwrap();
        d.open_window();
        assert_eq!(Path::new(&d.field("location")), dir.path().join(expected));
        d.key("Escape");
    }
}
