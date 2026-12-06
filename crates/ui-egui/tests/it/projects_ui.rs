//! Projects uses the desktop controls and native project files under the scripted UI harness.

use egui::{Event, Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_ui_egui::{FilmcraftApp, state::Mode};
use serde_json::json;

use crate::support::{self, Drive, Launch, driver};

driver! { Driver; }

#[test]
fn new_untouched_project_reappears_after_close_and_opens_from_the_library() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("Projects");
    let mut session = Session::default();
    session.project_library.enable(Some(folder.clone()));
    let mut d = Driver::open(session, support::builder());
    d.app().enter_projects(false);
    d.frames(3);
    assert!(!folder.exists(), "opening Projects does not create the default folder");

    d.click("projects.new");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let path = d.app().session.path.clone().unwrap();
    assert!(std::path::Path::new(&path).is_file());
    assert!(!d.app().session.is_dirty());

    d.menu("file.closeProject");
    assert_eq!(d.app().ui.mode, Mode::Projects);
    d.click("projects.library.0");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert_eq!(d.app().session.path.as_deref(), Some(path.as_str()));
}

#[test]
fn search_filter_info_and_view_toggles_work_with_keyboard_navigation() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::default();
    session.project_library.enable(Some(temp.path().to_owned()));
    session.execute("projects.new", json!({"name": "Orchard"})).unwrap();
    session.execute("projects.new", json!({"name": "Meadow"})).unwrap();
    session.execute("file.closeProject", json!({})).unwrap();
    let nested = temp.path().join("Client A");
    std::fs::create_dir(&nested).unwrap();
    let ext = filmcraft_engine::PROJECT_EXTENSION;
    std::fs::copy(temp.path().join(format!("Orchard.{ext}")), nested.join(format!("Orchard.{ext}"))).unwrap();
    let mut app = FilmcraftApp::new(session);
    app.enter_projects(false);
    let mut h = support::build(support::builder(), app);
    h.run_steps(4);

    // Sub-toolbar and footer controls are exposed with proper roles
    let new_buttons: Vec<_> = h.get_all_by_label("New Project").collect();
    assert_eq!(new_buttons.len(), 2, "New Project card and footer button should both be exposed");
    for btn in new_buttons {
        assert_eq!(btn.accesskit_node().role(), egui::Role::Button);
    }
    for label in ["Import", "Export", "Show project info", "Gallery view", "List view", "Search projects"] {
        assert_eq!(h.get_by_label(label).accesskit_node().role(), egui::Role::Button);
    }
    for folder in ["Client A", "Library folder"] {
        let label = format!("Orchard, {folder}, Modified");
        assert_eq!(h.get_by_label_contains(&label).accesskit_node().role(), egui::Role::Button);
    }

    // Toggle info mode and switch to list view and back to grid view
    h.get_by_label("Show project info").click();
    h.run_steps(2);
    h.get_by_label("List view").click();
    h.run_steps(2);
    h.get_by_label("Gallery view").click();
    h.run_steps(2);

    // Open search bar, switch Filter by -> Folder, search "client a", and open matching card via Enter
    h.get_by_label("Search projects").click();
    h.run_steps(3);
    h.get_by_label("Filter by: Name").click();
    h.run_steps(2);
    h.get_by_label("Folder").click();
    h.run_steps(2);

    let search = h.state().auto.find("projects.search").unwrap().widget_id.clone();
    let search_field = h
        .get_all_by_label("Search projects")
        .find(|n| n.accesskit_node().role() == egui::Role::TextInput)
        .expect("search text input should be visible when search bar is open");
    search_field.focus();
    h.run_steps(3);
    assert_eq!(focused(&h), search);
    h.event(Event::Text("client a".into()));
    h.run_steps(3);
    let card_id = h.state().auto.all().iter().find(|row| row.id.starts_with("projects.library.") && row.label == "Orchard").unwrap().widget_id.clone();
    assert!(!h.state().auto.all().iter().any(|row| row.id.starts_with("projects.library.") && row.label == "Meadow"));
    // Move focus to the matching project card and press Enter to open it
    let card_node = h.get_by_label_contains("Orchard, Client A, Modified");
    card_node.focus();
    h.run_steps(2);
    assert_eq!(focused(&h), card_id);
    key(&mut h, Key::Enter);
    assert_eq!(h.state().ui.mode, Mode::Edit);
    assert_eq!(h.state().session.project.name, "Orchard");
    assert_eq!(h.state().session.path.as_deref(), nested.join(format!("Orchard.{ext}")).to_str());
}

#[test]
fn home_keeps_an_edit_after_a_conflict_and_can_save_it_as_another_project() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::default();
    session.project_library.enable(Some(temp.path().join("Projects")));
    session.execute("projects.new", json!({})).unwrap();
    let original = session.path.clone().unwrap();
    let alternate = temp.path().join("Kept Edits.fcproj");
    let chosen = alternate.to_str().unwrap().to_owned();
    let mut d = Driver::open(session, support::builder());
    d.app().hooks.pick_save = Some(Box::new(move |_| Some(chosen.clone())));
    d.exec("file.newBin", json!({"name": "Pending Edit"}));
    let outside_write = b"A different saved version";
    std::fs::write(&original, outside_write).unwrap();

    d.click("header.home");
    assert!(d.has("projectsHome.saveAs"));
    assert!(!d.has("projectsHome.dontSave"));
    assert_eq!(d.app().ui.mode, Mode::Edit);
    d.click("projectsHome.cancel");
    assert!(d.app().session.is_dirty());
    d.click("header.home");
    d.click("projectsHome.saveAs");
    assert_eq!(d.app().ui.mode, Mode::Projects);
    assert!(!d.app().session.is_dirty());
    let saved = std::fs::read_to_string(alternate).unwrap();
    assert!(saved.contains("Pending Edit"));
    assert_eq!(std::fs::read(original).unwrap(), outside_write);
}

#[test]
fn home_saves_pending_edits_before_the_project_is_reopened() {
    let temp = tempfile::tempdir().unwrap();
    let mut session = Session::default();
    session.project_library.enable(Some(temp.path().to_owned()));
    session.execute("projects.new", json!({})).unwrap();
    let mut d = Driver::open(session, support::builder());
    let bin = d.exec("file.newBin", json!({"name": "Saved on Home"}));
    let bin = filmcraft_engine::project::BinId(bin["bin"].as_u64().unwrap());
    assert!(d.app().session.is_dirty());
    d.click("header.home");
    assert_eq!(d.app().ui.mode, Mode::Projects);
    assert!(!d.app().session.is_dirty());
    d.click("projects.library.0");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert_eq!(d.app().session.project.root.find_bin(bin).unwrap().name, "Saved on Home");
}

fn focused(h: &support::AppHarness) -> Option<String> {
    h.ctx.memory(|m| m.focused()).map(|id| format!("{:016x}", id.value()))
}

fn key(h: &mut support::AppHarness, key: Key) {
    for pressed in [true, false] {
        h.event(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(4);
}
