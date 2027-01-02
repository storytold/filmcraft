//! Headless UI tests of the Home page: its starting points, its table of recent projects, and the header and menus
//! while no project is open.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write
//! `home-*.png` there; without it no GPU is needed.

use std::path::PathBuf;

use crate::support::{Drive, Launch, builder, demo_session, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::Preferences;
use filmcraft_ui_egui::state::Mode;
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("home-{name}.png"));
    }

    fn home(&mut self) {
        self.exec("mode.home", json!({}));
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

    /// Rests the pointer on the element `id`.
    fn hover(&mut self, id: &str) {
        self.ok("ui.move", json!({"id": id}));
        self.frames(2);
    }

    /// Double-clicks the middle of `rect`, with a few frames between the clicks, as a hand's come.
    fn double_click(&mut self, [x, y, w, h]: [f64; 4]) {
        let pos = egui::pos2((x + w / 2.0) as f32, (y + h / 2.0) as f32);
        for _ in 0..2 {
            for pressed in [true, false] {
                let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
                self.harness.input_mut().events.push(egui::Event::PointerButton { pos, button, pressed, modifiers });
                self.frames(1);
            }
            self.frames(3);
        }
    }

    /// Opens the context menu of the element `id` with a secondary click.
    fn right_click(&mut self, id: &str) {
        self.ok("ui.click", json!({"id": id, "button": "right"}));
        self.frames(3);
    }

    /// Whether Close Project's Save Project prompt is open.
    fn close_prompt(&mut self) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|ds| ds.iter().any(|d| d["key"] == "closeProject"))
    }

    fn confirm(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(3);
    }

    /// What the cells of the access tree's row (`ListItem`) named `name` say.
    fn row_cells(&mut self, name: &str) -> Vec<String> {
        let tree = self.ok("ui.accessTree", json!({}));
        let nodes = tree["nodes"].as_array().cloned().unwrap_or_default();
        let children = nodes.iter().find(|n| n["role"] == "ListItem" && n["name"] == name).map(|n| n["children"].clone()).unwrap_or_default();
        let ids: Vec<&Value> = children.as_array().into_iter().flatten().collect();
        nodes.iter().filter(|n| ids.contains(&&n["id"])).filter_map(|n| n["name"].as_str().map(str::to_owned)).collect()
    }

    /// Gives the keyboard focus to the access node named `name` with `role`.
    fn focus_node(&mut self, role: &str, name: &str) {
        let tree = self.ok("ui.accessTree", json!({}));
        let id = tree["nodes"].as_array().into_iter().flatten().find(|n| n["role"] == role && n["name"] == name).map(|n| n["id"].to_string());
        self.ok("ui.focus", json!({"id": id.expect("the node is there")}));
        self.frames(2);
    }

    fn label(&mut self, id: &str) -> String {
        self.find_element(id).and_then(|e| e["label"].as_str().map(str::to_owned)).unwrap_or_default()
    }

    /// Home is in the no-project state.
    fn assert_no_project(&mut self) {
        assert!(!self.app().project_open(), "no project open");
        assert_eq!(self.app().ui.mode, Mode::Home);
        assert_eq!(self.app().document_title(), "FilmCraft");
        assert!(self.header_disabled().contains(&"header.mode.edit"), "the tabs wait for a project");
        assert_eq!(self.menu_enabled("file.save"), Some(false), "the project's commands wait for one");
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
fn home_starts_a_new_project_or_the_demo() {
    let mut d = Driver::demo();
    d.home();
    let cards = d.ids("home.file.");
    for id in ["home.file.newProject", "home.file.openDemoProject"] {
        assert!(cards.iter().any(|c| c == id), "{id} in {cards:?}");
    }
    // Importing files, Bars and Tone and the demo footage are for an open project, not starting points.
    for id in ["home.file.import", "home.file.newBarsAndTone", "home.file.importDemoFootage"] {
        assert!(!cards.iter().any(|c| c == id), "{id} is not on the page: {cards:?}");
    }
    // New Project leads the sidebar: a button named by its visible title, which a keyboard reaches.
    assert!(d.names("Button").iter().any(|n| n.starts_with("New Project")), "the button is named by its title");
    // The demo card's picture is the demo's frame: it lands off the UI thread, and is named by the card's title.
    d.wait_until("the demo frame", |d| d.names("Image").iter().any(|n| n.starts_with("Demo project")));
    d.snapshot("cards");
    let (before, dir) = (d.app().session.document_epoch, tempfile::tempdir().unwrap());
    d.app().session.prefs.general.new_project_folder = dir.path().to_string_lossy().into_owned();
    d.click("home.file.newProject");
    d.click("newProject.create");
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
    assert!(d.has("home.recent.empty"), "the empty state shows");
    assert!(!d.has("home.recent.0"), "no rows");
}

#[test]
fn recent_projects_list_their_details_and_open_on_a_click() {
    let mut d = Driver::demo();
    crate::support::allow_host_error_text(&d.harness.ctx);
    let (dir, a, b, gone) = projects(&mut d, "details");
    d.home();
    assert!(!d.has("home.recent.empty"));
    // One row per recent project, named by its file name, newest (the list's first) at the top.
    let rows = d.names("ListItem");
    for name in ["a.fcproj", "b.fcproj", "gone.fcproj"] {
        assert!(rows.iter().any(|r| r.starts_with(name)), "{name} in {rows:?}");
    }
    let tops: Vec<f64> = (0..3).map(|i| d.expect_rect(&format!("home.recent.{i}"))[1]).collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "the rows follow the list's order: {tops:?}");
    // The community links stand at the sidebar's foot, never over the list.
    let last = d.expect_rect("home.recent.2");
    let discord = d.expect_rect("home.link.discord");
    assert!(discord[1] >= last[1] + last[3], "the footer {discord:?} is under the last row {last:?}");
    // The columns: the type, the size, the folder, and a missing file said in words. The files' details are read off
    // the UI thread, so they land a few passes after the names.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !d.texts().contains("Missing") && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        d.frames(1);
    }
    let texts = d.texts();
    assert!(texts.contains("FilmCraft Project"), "the type column: {texts}");
    assert!(texts.contains(&dir.to_string_lossy().into_owned()), "the location column");
    assert!(texts.contains("Missing"), "a missing project is marked in words");
    let size = std::fs::metadata(&a).unwrap().len();
    assert!(texts.contains(&filmcraft_engine::media_browser::format_size(size)), "the size column");
    d.snapshot("recent");
    // A click on a missing project keeps the page and says why; Delete then takes it off the list.
    let at = d.recent().iter().position(|p| *p == gone).unwrap();
    d.click(&format!("home.recent.{at}"));
    d.frames(3);
    assert_eq!(d.app().ui.mode, Mode::Home, "nothing opened");
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert!(!d.recent().contains(&gone), "Delete took it off the list: {:?}", d.recent());
    // A click on a project opens it and shows the editor.
    let at = d.recent().iter().position(|p| *p == a).unwrap();
    d.click(&format!("home.recent.{at}"));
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

/// The header's controls that are there.
const HEADER: [&str; 12] = [
    "header.home",
    "header.mode.import",
    "header.mode.edit",
    "header.mode.export",
    "header.discord",
    "header.workspaceName",
    "header.appearance",
    "header.quickExport",
    "header.notifications",
    "header.search",
    "header.volume",
    "header.fullscreen",
];

impl Driver {
    fn header(&mut self) -> Vec<&'static str> {
        HEADER.into_iter().filter(|id| self.has(id)).collect()
    }

    /// The header's controls that are there and disabled.
    fn header_disabled(&mut self) -> Vec<&'static str> {
        HEADER.into_iter().filter(|id| self.find_element(id).is_some_and(|e| e["enabled"] == json!(false))).collect()
    }

    /// Whether the menu bar's item for `id` (with no parameters) is enabled; `None` when no menu holds it.
    fn menu_enabled(&mut self, id: &str) -> Option<bool> {
        let menus = self.ok("ui.menu.list", json!({}));
        let rows = menus.as_array().cloned().unwrap_or_default();
        rows.iter().find(|row| row["id"] == id && row.get("params").is_none_or(Value::is_null)).and_then(|row| row["enabled"].as_bool())
    }
}

#[test]
fn with_no_project_open_home_has_the_app_s_header_and_project_commands_wait_for_a_project() {
    let mut d = Driver::demo();
    d.app().session.prefs.general.recent_projects = vec![std::env::temp_dir().join("fc-home-recent.fcproj").to_string_lossy().into_owned()];
    // Closing the project leaves no project open, on Home.
    d.exec("file.closeProject", json!({"force": true}));
    d.frames(3);
    assert_eq!(d.app().ui.mode, Mode::Home, "Close Project shows Home");
    assert!(!d.app().project_open());
    // The header keeps its controls; those that act on a project are disabled and say so. Progress waits for a job.
    let all_but_progress: Vec<_> = HEADER.into_iter().filter(|id| *id != "header.notifications").collect();
    assert_eq!(d.header(), all_but_progress, "the header's controls are all there");
    assert_eq!(
        d.header_disabled(),
        ["header.mode.import", "header.mode.edit", "header.mode.export", "header.quickExport", "header.search", "header.volume"],
        "what needs a project is disabled"
    );
    d.click("header.mode.edit");
    assert_eq!(d.app().ui.mode, Mode::Home, "a disabled tab keeps Home");
    d.click("header.search");
    assert_eq!(d.app().ui.mode, Mode::Home, "Search waits for a project");
    assert_eq!(d.app().document_title(), "FilmCraft", "the window names the app, not the empty project");
    let status = d.find_element("status.text").and_then(|e| e["label"].as_str().map(str::to_owned)).unwrap_or_default();
    assert!(!status.contains("marquee"), "no timeline hint: {status}");
    // The menus' project commands are off; starting or opening one, and the app's settings, are on.
    for id in ["file.save", "file.saveAs", "mode.export", "file.newSequence", "file.closeProject"] {
        assert_eq!(d.menu_enabled(id), Some(false), "{id} waits for a project");
    }
    for id in ["file.newProject", "file.open", "file.import"] {
        assert_eq!(d.menu_enabled(id), Some(true), "{id} runs with no project open");
    }
    // File ▸ Open Recent still reopens a project.
    assert_eq!(d.menu_enabled("file.openRecent.0"), Some(true), "Open Recent runs with no project open");
    // A shortcut or menu click that still names one is answered, not run on the empty project.
    assert!(d.call("ui.menu.invoke", json!({"id": "file.newSequence"})).get("error").is_some(), "no sequence in no project");
    assert_eq!(d.app().session.project.sequences().count(), 0);
    // A project opening brings the editor and its header back.
    let dir = tempfile::tempdir().unwrap();
    d.app().session.prefs.general.new_project_folder = dir.path().to_string_lossy().into_owned();
    d.click("home.file.newProject");
    assert!(!d.app().project_open(), "the window asks first");
    d.click("newProject.create");
    d.frames(3);
    assert!(d.app().project_open());
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let header = d.header();
    for id in ["header.mode.import", "header.mode.edit", "header.discord", "header.workspaceName", "header.quickExport", "header.search"] {
        assert!(header.contains(&id), "{id} is back: {header:?}");
    }
    assert_ne!(d.app().document_title(), "FilmCraft");
}

#[test]
fn home_with_a_project_open_keeps_the_way_back_to_it() {
    let mut d = Driver::demo();
    d.click("header.home");
    assert_eq!(d.app().ui.mode, Mode::Home);
    let header = d.header();
    assert!(header.contains(&"header.mode.edit"), "the mode tabs go back to the project: {header:?}");
    assert!(d.header_disabled().is_empty(), "with a project open every control works");
    assert!(d.app().session.project.sequences().count() > 0, "the project stays open");
    d.click("header.mode.edit");
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

#[test]
fn the_import_tab_adds_media_to_the_open_project() {
    let mut d = Driver::demo();
    d.click("header.mode.import");
    assert_eq!(d.app().ui.mode, Mode::Import);
    let cards = d.ids("import.file.");
    for id in ["import.file.import", "import.file.importDemoFootage", "import.file.newBarsAndTone"] {
        assert!(cards.iter().any(|c| c == id), "{id} in {cards:?}");
    }
    assert!(!d.has("home.file.newProject"), "starting a project is Home's");
    // A source adds to the open project, then the editor shows it.
    let (epoch, before) = (d.app().session.document_epoch, d.app().session.project.items.len());
    d.click("import.file.newBarsAndTone");
    assert_eq!(d.app().session.document_epoch, epoch, "the same project");
    assert!(d.app().session.project.items.len() > before, "Bars and Tone joined it");
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

#[test]
fn the_open_demo_s_card_goes_back_into_it_or_closes_it() {
    let mut d = Driver::demo();
    d.exec("file.newBin", json!({"name": "Kept"}));
    let epoch = d.app().session.document_epoch;
    d.home();
    assert!(d.label("home.file.openDemoProject").contains("Open now"), "the card says it is the open one");
    assert!(!d.label("home.file.newProject").contains("open"));
    // A click goes back into the project as it stands, not a fresh demo.
    d.click("home.file.openDemoProject");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert_eq!(d.app().session.document_epoch, epoch, "not opened again");
    assert!(d.app().session.is_dirty(), "its change is kept");
    d.home();
    // The Close box shows over the open project's card only.
    d.hover("home.file.newProject");
    assert!(!d.has("home.close"), "New Project has no Close");
    d.hover("home.file.openDemoProject");
    assert!(d.has("home.close"), "the open project's card has Close on hover");
    // Unsaved changes ask first, as File ▸ Close Project does; Cancel keeps the project open.
    d.click("home.close");
    assert!(d.close_prompt(), "Save Project asks");
    d.confirm("cancel");
    assert!(!d.close_prompt());
    assert!(d.app().project_open() && d.app().session.is_dirty());
    assert_eq!((d.app().session.document_epoch, d.app().ui.mode), (epoch, Mode::Home));
    // From the keyboard: on the focused card, its Close box shows and Shift+F10 opens its menu with Close.
    d.focus_node("ListBox", "Start a project");
    d.ok("ui.key", json!({"key": "ArrowRight"}));
    d.frames(2);
    assert!(d.has("home.close"), "a focused card shows Close, so Tab reaches it");
    d.ok("ui.key", json!({"key": "Shift+F10"}));
    d.frames(3);
    assert!(d.has("home.cardMenu.close"), "the card's menu from the keyboard");
    d.click("home.cardMenu.close");
    assert!(d.close_prompt());
    d.confirm("dontSave");
    d.assert_no_project();
    // The card is a starting point again: no mark, no Close, no menu.
    assert!(!d.label("home.file.openDemoProject").contains("Open now"));
    d.hover("home.file.openDemoProject");
    assert!(!d.has("home.close"));
    d.right_click("home.file.openDemoProject");
    assert!(!d.has("home.cardMenu.close"));
}

const DEMO_CARD: &str = "home.file.openDemoProject";
const HIDE_DEMO: &str = "home.hideDemoProject";

/// The app started over the preferences file `prefs` with no project open, on Home.
fn launch_on(prefs: &std::path::Path) -> Driver {
    let mut session = Session::default();
    session.prefs = Preferences::load(prefs);
    session.prefs_path = Some(prefs.to_path_buf());
    let mut d = Driver::open(session, with_snapshots(builder()));
    d.app().show_home_without_project();
    d.frames(3);
    d
}

#[test]
fn the_demo_card_s_trash_can_hides_it_for_good() {
    let dir = std::env::temp_dir().join(format!("fc-home-hide-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let prefs = dir.join("preferences.json");
    // Preferences saved before the trash can: the card shows, and the trash can on that card only.
    std::fs::write(&prefs, r#"{"version": 2, "general": {"showEventIndicator": false}}"#).unwrap();
    let mut d = launch_on(&prefs);
    assert!(d.app().session.prefs.general.recent_projects.is_empty() && !d.app().session.prefs.general.show_event_indicator);
    assert!(d.has(DEMO_CARD));
    d.hover("home.file.newProject");
    assert!(!d.has(HIDE_DEMO), "New Project has no trash can");
    d.hover(DEMO_CARD);
    assert!(d.has(HIDE_DEMO), "the demo's card has one on hover");
    d.snapshot("hide-demo-hover");
    // A click hides the card and opens nothing.
    let epoch = d.app().session.document_epoch;
    d.click(HIDE_DEMO);
    d.frames(3);
    assert!(!d.has(DEMO_CARD) && !d.has(HIDE_DEMO), "the card is gone");
    d.assert_no_project();
    assert_eq!(d.app().session.document_epoch, epoch, "the demo didn't open");
    assert!(d.has("home.file.newProject") && d.has("home.file.open") && d.has("home.recent.empty"), "the rest of the page stays");
    d.snapshot("hide-demo-hidden");
    // And in the next launch.
    drop(d);
    let mut d = launch_on(&prefs);
    assert!(!d.app().session.prefs.general.show_event_indicator, "the premise: the saved preferences");
    assert!(d.has("home.file.newProject") && !d.has(DEMO_CARD), "still hidden after a restart");
    // Only the card is hidden: File ▸ New ▸ Demo Project still opens the demo.
    assert_eq!(d.menu_enabled("file.openDemoProject"), Some(true));
    d.menu("file.openDemoProject");
    d.frames(3);
    assert!(d.app().session.demo_open());
    d.home();
    assert!(!d.has(DEMO_CARD), "hidden with the demo open too");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_open_demo_s_card_is_hidden_from_the_keyboard_beside_its_close_box() {
    let mut d = Driver::open(demo_session(), with_snapshots(builder().with_step_dt(1.0 / 60.0)));
    d.home();
    // Off the card, so only focus shows its boxes.
    d.hover("home.file.newProject");
    d.focus_node("ListBox", "Start a project");
    for _ in 0..4 {
        if d.has(HIDE_DEMO) {
            break;
        }
        d.ok("ui.key", json!({"key": "ArrowRight"}));
        d.frames(2);
    }
    assert!(d.has(HIDE_DEMO) && d.has("home.close"), "the focused card shows both boxes");
    let (hide, close) = (d.expect_rect(HIDE_DEMO), d.expect_rect("home.close"));
    assert!(hide[0] + hide[2] <= close[0], "the trash can {hide:?} is clear of the Close box {close:?}");
    let focused = |d: &Driver, name: &str| d.harness.query_all_by_label(name).any(|node| node.accesskit_node().is_focused());
    let press = |d: &mut Driver, key: &str| {
        d.ok("ui.key", json!({"key": key}));
        d.frames(2);
    };
    press(&mut d, "Tab");
    assert!(focused(&d, "Hide Demo Project"), "Tab goes from the card to its trash can");
    press(&mut d, "Tab");
    assert!(focused(&d, "Close Demo project"), "then to its Close box");
    press(&mut d, "Shift+Tab");
    assert!(focused(&d, "Hide Demo Project"), "and back");
    d.snapshot("hide-demo-open");
    let epoch = d.app().session.document_epoch;
    press(&mut d, "Enter");
    d.frames(2);
    assert!(!d.has(DEMO_CARD), "Enter hides the card");
    assert!(d.texts().contains("Demo project hidden for this session only"), "and says so, with no preferences file to keep it in");
    assert!(d.app().project_open() && d.app().session.demo_open(), "the demo stays open");
    assert_eq!((d.app().session.document_epoch, d.app().ui.mode), (epoch, Mode::Home));
    assert!(focused(&d, "Open Project…"), "the keyboard's place moves to the card before it");
}

#[test]
fn a_double_click_on_the_demo_card_s_close_box_only_closes_it() {
    let mut d = Driver::open(demo_session(), builder().with_step_dt(1.0 / 60.0));
    d.home();
    d.hover(DEMO_CARD);
    let rect = d.expect_rect("home.close");
    // The trash can takes the Close box's place once the demo closes: the second click lands on it.
    d.double_click(rect);
    d.assert_no_project();
    assert!(d.has(DEMO_CARD), "the card stays");
    let trash = d.expect_rect(HIDE_DEMO);
    assert!((trash[0] - rect[0]).abs() < 1.0, "the premise: the trash can {trash:?} is where the Close box {rect:?} was");
}

#[test]
fn the_open_project_s_recent_row_closes_it_and_stays_listed() {
    use egui_kittest::kittest::{Queryable as _, by};
    let mut d = Driver::demo();
    let (dir, a, b, _) = projects(&mut d, "closeRow");
    d.home();
    let recent = d.recent();
    let [open_row, other_row] = [&b, &a].map(|path| format!("home.recent.{}", recent.iter().position(|p| p == path).unwrap()));
    assert!(d.row_cells("b.fcproj").iter().any(|c| c == "Open"), "the row says it is the open one: {:?}", d.row_cells("b.fcproj"));
    assert!(!d.row_cells("a.fcproj").iter().any(|c| c == "Open"));
    // "Open" stands in the date's place, not over it, and the date is in its tip. The files' details are read off the UI
    // thread, so they land a few passes after the names.
    let size = filmcraft_engine::media_browser::format_size(std::fs::metadata(&a).unwrap().len());
    d.wait_until("the files' details", |d| d.row_cells("a.fcproj").contains(&size));
    assert_eq!(d.row_cells("b.fcproj").len(), d.row_cells("a.fcproj").len(), "one text to a column: {:?}", d.row_cells("b.fcproj"));
    let dated = |tip: String| tip.strip_prefix("This project is open. Saved: ").is_some_and(|date| !date.is_empty());
    let tips = d.harness.query_all(by().predicate(move |node| node.description().is_some_and(dated))).count();
    assert_eq!(tips, 1, "the open row's tip has the date");
    d.snapshot("open-row");
    // A click goes back into it without opening its file again.
    let epoch = d.app().session.document_epoch;
    d.click(&open_row);
    assert_eq!((d.app().ui.mode, d.app().session.document_epoch), (Mode::Edit, epoch));
    d.home();
    d.hover(&other_row);
    assert!(!d.has("home.recent.close"), "another project's row has no Close");
    d.right_click(&other_row);
    assert!(!d.has("home.recentMenu.close"));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    // From the keyboard, the pointer still off it: up from the other row, which the menu was opened on.
    d.focus_node("Table", "Recent Projects");
    d.ok("ui.key", json!({"key": "ArrowUp"}));
    d.frames(2);
    assert!(d.has("home.recent.close"), "the open project's row has Close at the keyboard's place");
    d.hover(&open_row);
    assert!(d.has("home.recent.close"), "the open project's row has Close on hover");
    // Saved, it closes with no prompt, and stays on the list to open again.
    d.right_click(&open_row);
    d.click("home.recentMenu.close");
    assert!(!d.close_prompt());
    d.assert_no_project();
    assert!(d.recent().contains(&b), "still listed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recent_row_s_minus_sign_takes_the_project_off_the_list() {
    let mut d = Driver::open(demo_session(), with_snapshots(builder().with_step_dt(1.0 / 60.0)));
    let (dir, a, b, gone) = projects(&mut d, "removeRow");
    // A project that exists and opens, in the slot that comes under the pointer when `a` is gone: opening it would
    // be seen.
    let next = dir.join("next.fcproj").to_string_lossy().into_owned();
    std::fs::copy(&a, &next).unwrap();
    d.app().session.prefs.general.recent_projects.insert(2, next.clone());
    d.home();
    assert_eq!(d.recent(), [b.clone(), a.clone(), next.clone(), gone.clone()], "the premise: the open project first");
    let epoch = d.app().session.document_epoch;
    // On hover, a row's own box only; the open project's is Close.
    d.hover("home.recent.0");
    assert!(d.has("home.recent.close") && d.ids("home.recentRemove.").is_empty());
    d.hover("home.recent.1");
    assert_eq!(d.ids("home.recentRemove."), ["home.recentRemove.1"]);
    assert!(!d.has("home.recent.close"));
    d.snapshot("recent-remove");
    // It takes the project off the list, opens nothing and leaves the file. The next row comes under the pointer: a
    // double-click doesn't take that one too.
    let rect = d.expect_rect("home.recentRemove.1");
    d.double_click(rect);
    assert_eq!(d.recent(), [b.clone(), next.clone(), gone.clone()]);
    assert_eq!((d.app().session.document_epoch, d.app().ui.mode), (epoch, Mode::Home), "nothing opened");
    assert!(std::path::Path::new(&a).exists(), "the file stays");
    // On to the keyboard with `gone` the second row.
    d.app().session.prefs.general.recent_projects.retain(|p| *p != next);
    // From the keyboard, the pointer off the list.
    d.hover("home.file.newProject");
    d.focus_node("Table", "Recent Projects");
    for _ in 0..3 {
        if d.has("home.recentRemove.1") {
            break;
        }
        d.ok("ui.key", json!({"key": "ArrowDown"}));
        d.frames(2);
    }
    let on_box = |d: &Driver| {
        let mut named = d.harness.query_all_by_label("Remove gone.fcproj from Recent Files");
        named.any(|node| node.accesskit_node().is_focused())
    };
    // Past the column headings.
    for _ in 0..3 {
        if on_box(&d) {
            break;
        }
        d.ok("ui.key", json!({"key": "Tab"}));
        d.frames(2);
    }
    assert!(on_box(&d), "Tab goes from the row to its box");
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.recent(), [b]);
    assert!(d.texts().contains("gone.fcproj removed from Recent Files"), "it says so");
    assert!(d.has("home.recent.close"), "the keyboard's place moves to the row before it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn with_no_project_open_a_bin_makes_a_project_and_text_fields_keep_their_edit_commands() {
    let mut d = Driver::demo();
    d.exec("file.closeProject", json!({"force": true}));
    d.frames(3);
    assert!(!d.app().project_open());
    // A Settings text field takes Select All and Copy; the project's commands still wait for a project.
    d.menu("app.settings.labels");
    d.click("settings.labels.colors.rose.color");
    d.frames(2);
    d.click("settings.color.picker.hex");
    for id in ["edit.selectAll", "edit.copy"] {
        let reply = d.call("ui.menu.invoke", json!({"id": id}));
        assert!(reply.get("error").is_none(), "{id} reaches the focused field: {reply}");
    }
    d.click("settings.color.cancel");
    d.click("settings.cancel");
    d.frames(2);
    assert!(!d.app().project_open(), "the field's commands leave no project open");
    // An automation client's bin (no media, no sequence) makes the empty project a project, and the editor shows it.
    d.exec("file.newBin", json!({"name": "Selects"}));
    d.frames(2);
    assert!(d.app().project_open());
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

/// Tab goes from the sidebar's buttons to the page, the Demo card first, and reaches the community links at the
/// sidebar's foot only after the page.
#[test]
fn tab_goes_from_the_sidebar_buttons_to_the_page_before_the_community_links() {
    let mut d = Driver::demo();
    d.home();
    d.snapshot("home-tab-order");
    d.focus_node("Button", "Open Project…");
    let links = ["Join us on Discord", "ArtCraft Website", "FilmCraft on getartcraft.com", "FilmCraft on GitHub"];
    let focused = |d: &Driver, name: &str| d.harness.query_all_by_label(name).any(|node| node.accesskit_node().is_focused());
    let mut order = Vec::new();
    for _ in 0..12 {
        d.ok("ui.key", json!({"key": "Tab"}));
        d.frames(2);
        let on_link = links.iter().position(|link| focused(&d, link));
        let on_page = d
            .harness
            .query_all(egui_kittest::kittest::by().predicate(|node| node.is_focused()))
            .any(|node| node.accesskit_node().label().is_some_and(|label| label.contains("Demo project") || label.contains("Start a project")));
        order.push((on_page, on_link));
    }
    let demo = order.iter().position(|(on_page, _)| *on_page).expect("Tab reaches the Demo card");
    let first_link = order.iter().position(|(_, on_link)| on_link.is_some()).expect("Tab reaches the community links");
    assert!(demo < first_link, "the Demo card ({demo}) comes before the first community link ({first_link}): {order:?}");
}

/// In a window too short for the sidebar's buttons and the community links together, the links never cover New Project
/// or Open Project…, which stay whole and take a pointer press; in a tall one the links stand under them.
#[test]
fn the_community_links_never_cover_the_sidebar_buttons() {
    for height in [200.0, 360.0, 900.0] {
        let mut d = Driver::open(demo_session(), with_snapshots(builder().with_size(egui::vec2(1280.0, height))));
        d.home();
        d.frames(3);
        let buttons: Vec<[f64; 4]> = ["home.file.newProject", "home.file.open"]
            .iter()
            .map(|id| crate::support::rect_of(&d.find_element(id).unwrap_or_else(|| panic!("{id} at height {height}"))))
            .collect();
        let bottom = buttons.iter().map(|r| r[1] + r[3]).fold(f64::MIN, f64::max);
        for link in ["home.link.discord", "home.link.website", "home.link.appPage", "home.link.github"] {
            if let Some(element) = d.find_element(link) {
                let r = crate::support::rect_of(&element);
                assert!(r[1] >= bottom, "at height {height} {link} {r:?} stands under the buttons, which end at {bottom}");
            } else {
                assert!(height < 900.0, "a tall window shows {link}");
            }
        }
        // Pointer presses at each button's centre, so a link or anything else drawn over it would take the press.
        let files = std::sync::Arc::new(craft::host::ScriptedFiles::held());
        craft::host::Host::try_of_ctx(&d.harness.ctx).expect("host installed").with_files(files.clone()).install(&d.harness.ctx);
        d.ok("ui.click", json!({"id": "home.file.open", "fx": 0.5, "fy": 0.5}));
        d.frames(3);
        assert_eq!(files.open(), 1, "at height {height} Open Project… asks for a file");
        files.answer(craft::host::Picked::Cancelled);
        d.frames(3);
        assert!(d.find_element("newProject.create").is_none(), "at height {height} the New Project dialog starts closed");
        d.ok("ui.click", json!({"id": "home.file.newProject", "fx": 0.5, "fy": 0.5}));
        d.frames(3);
        assert!(d.find_element("newProject.create").is_some(), "at height {height} New Project opens its dialog");
    }
}
