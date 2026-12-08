//! Headless UI tests of the Import page: its starting points and its table of recent projects.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `import-home-*.png` there; without it no GPU is needed.

use std::path::PathBuf;

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use filmcraft_ui_egui::state::Mode;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("import-home-{name}.png"));
    }

    fn home(&mut self) {
        self.exec("mode.import", json!({}));
        self.frames(3);
    }

    /// The names of the access tree's nodes of `role`.
    fn names(&mut self, role: &str) -> Vec<String> {
        let tree = self.ok("ui.accessTree", json!({}));
        tree["nodes"].as_array().into_iter().flatten().filter(|n| n["role"] == role).filter_map(|n| n["name"].as_str().map(str::to_owned)).collect()
    }

    /// Every text the access tree carries: names and values.
    fn texts(&mut self) -> String {
        let tree = self.ok("ui.accessTree", json!({}));
        let nodes = tree["nodes"].as_array().cloned().unwrap_or_default();
        nodes.iter().flat_map(|n| [n["name"].as_str(), n["value"].as_str(), n["description"].as_str()]).flatten().collect::<Vec<_>>().join("\n")
    }

    fn recent(&mut self) -> Vec<String> {
        self.app().session.prefs.general.recent_projects.clone()
    }
}

/// A folder for one test holding the demo project saved as `a.fcproj` and `b.fcproj` (the newest), and a recent
/// entry for `gone.fcproj`, which is not there. The session is left on `b.fcproj`.
fn projects(d: &mut Driver, test: &str) -> (PathBuf, String, String, String) {
    let dir = std::env::temp_dir().join(format!("fc-import-home-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let [a, b, gone] = ["a.fcproj", "b.fcproj", "gone.fcproj"].map(|name| dir.join(name).to_string_lossy().into_owned());
    d.exec("file.saveAs", json!({"path": a}));
    d.exec("file.saveAs", json!({"path": b}));
    d.app().session.prefs.general.recent_projects.push(gone.clone());
    (dir, a, b, gone)
}

#[test]
fn the_import_page_starts_a_new_project_or_the_demo() {
    let mut d = Driver::demo();
    d.home();
    let cards = d.ids("import.file.");
    for id in ["import.file.newProject", "import.file.openDemoProject"] {
        assert!(cards.iter().any(|c| c == id), "{id} in {cards:?}");
    }
    // Importing files, Bars and Tone and the demo footage are for an open project, not starting points.
    for id in ["import.file.import", "import.file.newBarsAndTone", "import.file.importDemoFootage"] {
        assert!(!cards.iter().any(|c| c == id), "{id} is not on the page: {cards:?}");
    }
    // The New Project card is a card named by its visible title, which a keyboard reaches.
    assert!(d.names("ListItem").iter().any(|n| n.starts_with("New Project")), "the card is named by its title");
    // The demo card's picture is the demo's frame: it lands off the UI thread, and is named by the card's title.
    d.wait_until("the demo frame", |d| d.names("Image").iter().any(|n| n.starts_with("Demo project")));
    d.snapshot("cards");
    let before = d.app().session.document_epoch;
    d.click("import.file.newProject");
    d.frames(3);
    let app = d.app();
    assert_ne!(app.session.document_epoch, before, "a new project replaced the demo");
    assert_eq!(app.session.project.sequences().count(), 0, "the new project is empty");
    assert_eq!(app.ui.mode, Mode::Edit, "the editor shows the new project");
}

#[test]
fn with_no_recent_projects_the_page_says_so() {
    let mut d = Driver::demo();
    d.app().session.prefs.general.recent_projects.clear();
    d.home();
    assert!(d.has("import.recent.empty"), "the empty state shows");
    assert!(!d.has("import.recent.0"), "no rows");
}

#[test]
fn recent_projects_list_their_details_and_open_on_a_click() {
    let mut d = Driver::demo();
    let (dir, a, b, gone) = projects(&mut d, "details");
    d.home();
    assert!(!d.has("import.recent.empty"));
    // One row per recent project, named by its file name, newest (the list's first) at the top.
    let rows = d.names("ListItem");
    for name in ["a.fcproj", "b.fcproj", "gone.fcproj"] {
        assert!(rows.iter().any(|r| r.starts_with(name)), "{name} in {rows:?}");
    }
    let tops: Vec<f64> = (0..3).map(|i| d.expect_rect(&format!("import.recent.{i}"))[1]).collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "the rows follow the list's order: {tops:?}");
    // The community links stand in a footer under the list, never over it.
    let last = d.expect_rect("import.recent.2");
    let discord = d.expect_rect("import.link.discord");
    assert!(discord[1] >= last[1] + last[3], "the footer {discord:?} is under the last row {last:?}");
    // The columns: the type, the size, the folder, and a missing file said in words.
    let texts = d.texts();
    assert!(texts.contains("FilmCraft Project"), "the type column: {texts}");
    assert!(texts.contains(&dir.to_string_lossy().into_owned()), "the location column");
    assert!(texts.contains("Missing"), "a missing project is marked in words");
    let size = std::fs::metadata(&a).unwrap().len();
    assert!(texts.contains(&filmcraft_engine::media_browser::format_size(size)), "the size column");
    d.snapshot("recent");
    // A click on a missing project keeps the page and says why; Delete then takes it off the list.
    let at = d.recent().iter().position(|p| *p == gone).unwrap();
    d.click(&format!("import.recent.{at}"));
    d.frames(3);
    assert_eq!(d.app().ui.mode, Mode::Import, "nothing opened");
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert!(!d.recent().contains(&gone), "Delete took it off the list: {:?}", d.recent());
    // A click on a project opens it and shows the editor.
    let at = d.recent().iter().position(|p| *p == a).unwrap();
    d.click(&format!("import.recent.{at}"));
    d.frames(3);
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()));
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_recent_projects_gives_the_page_details_to_automation() {
    let mut d = Driver::demo();
    let (dir, a, _, gone) = projects(&mut d, "automation");
    let listed: Value = d.exec("file.recentProjects", json!({}));
    let projects = listed["projects"].as_array().unwrap();
    let find = |path: &str| projects.iter().find(|p| p["path"] == path).unwrap_or_else(|| panic!("{path} in {projects:?}"));
    assert_eq!(find(&a)["exists"], json!(true));
    assert!(find(&a)["size"].as_u64().is_some_and(|s| s > 0) && find(&a)["modified"].is_u64());
    assert_eq!(find(&gone)["exists"], json!(false));
    let _ = std::fs::remove_dir_all(&dir);
}
