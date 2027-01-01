//! Files dropped from the OS straight onto a folder in the Project panel.

use std::path::{Path, PathBuf};

use filmcraft_project::{BinEntry, BinId};
use serde_json::json;

use crate::support::{Drive, Launch, builder, demo_session, egui_rect};

crate::support::driver!(Driver);

/// A file the OS dropped on the window, as the native integration hands it to egui.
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

fn fixtures() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/ui-egui/bin-drop");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A small generated PNG still.
fn still(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 140, 220, 255])).save(&path).unwrap();
    path
}

impl Driver {
    /// The demo project with an empty folder "Shots" at the top of the Project panel.
    fn with_bin() -> (Self, BinId) {
        let mut session = demo_session();
        let made = session.execute("file.newBin", json!({"name": "Shots"})).unwrap();
        let bin = BinId(made["bin"].as_u64().unwrap());
        let mut d = Self::open(session, builder());
        d.exec("project.view.set", json!({"view": "list"}));
        d.frames(3);
        (d, bin)
    }

    fn drop_on(&mut self, id: &str, path: &Path) {
        let at = egui_rect(self.expect_rect(id)).center();
        self.harness.input_mut().events.push(egui::Event::PointerMoved(at));
        self.frames(1);
        self.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(path.to_path_buf())));
        self.frames(1);
        self.harness.input_mut().dropped_files.clear();
        self.frames(3);
    }

    /// The names in `bin`, a folder marked with a slash.
    fn names(&mut self, bin: BinId) -> Vec<String> {
        let project = &self.app().session.project;
        let Some(bin) = project.root.find_bin(bin) else { return Vec::new() };
        bin.children
            .iter()
            .filter_map(|child| match child {
                BinEntry::Item(id) => project.item(*id).map(|item| item.name.clone()),
                BinEntry::Bin(inner) => Some(format!("{}/", inner.name)),
            })
            .collect()
    }

    fn top(&mut self) -> Vec<String> {
        let root = self.app().session.project.root.id;
        self.names(root)
    }
}

#[test]
fn a_file_dropped_on_a_folder_lands_in_it() {
    let (mut d, bin) = Driver::with_bin();
    let top = d.top();
    let file = still(&fixtures(), "onto-folder.png");
    d.drop_on(&format!("project.bin.{}", bin.0), &file);
    assert_eq!(d.names(bin), ["onto-folder.png"], "{}", d.app().ui.status);
    assert_eq!(d.top(), top, "the top of the project is as it was");

    d.exec("edit.undo", json!({}));
    assert!(d.names(bin).is_empty(), "one undo takes the drop back");
}

thread_local! {
    /// Where the stand-in OS says the pointer is on the screen.
    static SCREEN_POINTER: std::cell::Cell<Option<egui::Pos2>> = const { std::cell::Cell::new(None) };
}

fn stand_in_os_pointer() -> Option<egui::Pos2> {
    SCREEN_POINTER.with(std::cell::Cell::get)
}

/// A file dragged in from another app on macOS: the OS says files hover and then drop, but sends no pointer motion
/// while they are held, so the pointer the window knows is where it was before (here, over the Timeline). Only the OS,
/// asked, knows the file is over the folder: the file lands in that folder, not in the folder that is open.
#[test]
fn a_file_held_over_a_folder_lands_in_it_with_no_pointer_motion_from_the_os() {
    let (mut d, bin) = Driver::with_bin();
    let top = d.top();
    let file = still(&fixtures(), "held-over-folder.png");
    let window = egui::Rect::from_min_size(egui::pos2(300.0, 120.0), egui::vec2(1600.0, 1000.0));
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().inner_rect = Some(window);
    d.app().os_pointer = stand_in_os_pointer;
    let row = egui_rect(d.expect_rect(&format!("project.bin.{}", bin.0))).center();
    let elsewhere = egui_rect(d.expect_rect("panel.tab.Timeline")).center();
    d.harness.input_mut().events.push(egui::Event::PointerMoved(elsewhere));
    d.frames(2);
    // the drag comes in: the OS knows the pointer is over the folder's row, the window does not
    SCREEN_POINTER.with(|at| at.set(Some(row + window.min.to_vec2())));
    d.harness.input_mut().hovered_files.push(egui::HoveredFile { path: Some(file.clone()), mime: String::new() });
    d.frames(3);
    d.harness.input_mut().hovered_files.clear();
    d.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(file.clone())));
    d.frames(1);
    d.harness.input_mut().dropped_files.clear();
    d.frames(3);
    assert_eq!(d.names(bin), ["held-over-folder.png"], "{}", d.app().ui.status);
    assert_eq!(d.top(), top, "the open folder (the top of the project) is as it was");
}

#[test]
fn a_folder_dropped_on_a_folder_becomes_a_folder_inside_it() {
    let (mut d, bin) = Driver::with_bin();
    let top = d.top();
    let folder = fixtures().join("Takes");
    still(&folder, "take.png");
    d.drop_on(&format!("project.bin.{}", bin.0), &folder);
    assert_eq!(d.names(bin), ["Takes/"], "{}", d.app().ui.status);
    assert_eq!(d.top(), top);
    assert_eq!(d.app().ui.project_panel.main.shown, Some(filmcraft_ui_egui::panels::project::ProjectKey::Bin(bin.0)), "the folder it was dropped on opens");
    assert!(d.app().session.state.project_selection.is_empty(), "nothing out of sight is selected");
}

#[test]
fn a_file_dropped_on_a_folder_in_the_icon_view_lands_in_it() {
    let (mut d, bin) = Driver::with_bin();
    d.exec("project.view.set", json!({"view": "icon"}));
    d.frames(3);
    let file = still(&fixtures(), "onto-icon.png");
    d.drop_on(&format!("project.bin.{}", bin.0), &file);
    assert_eq!(d.names(bin), ["onto-icon.png"], "{}", d.app().ui.status);
}

/// Files resting on a closed folder leave it closed: a slow drag does not open folders on its way.
#[test]
fn files_held_over_a_closed_folder_leave_it_closed() {
    let (mut d, bin) = Driver::with_bin();
    let inner = d.app().session.execute("file.newBin", json!({"name": "Inside", "parent": bin.0})).unwrap();
    let row = format!("project.bin.{}", inner["bin"].as_u64().unwrap());
    // a new folder opens its parent: close it as the user would
    if d.has(&row) {
        let parent = d.expect_rect(&format!("project.bin.{}", bin.0));
        let at = egui::pos2(parent[0] as f32 + 12.0, (parent[1] + parent[3] / 2.0) as f32);
        d.ok("ui.click", json!({"x": at.x, "y": at.y}));
        d.frames(3);
    }
    assert!(!d.has(&row), "premise: the folder is closed");
    let at = egui_rect(d.expect_rect(&format!("project.bin.{}", bin.0))).center();
    d.harness.input_mut().events.push(egui::Event::PointerMoved(at));
    d.harness.input_mut().hovered_files.push(egui::HoveredFile { path: Some(fixtures().join("held.png")), ..Default::default() });
    d.frames(1);
    assert!(!d.has(&row), "not at once");
    d.frames(90);
    assert!(!d.has(&row), "nor after files rest on it: the folder opens only once they drop");
    d.harness.input_mut().hovered_files.clear();
    d.frames(2);
}

/// Files held over a folder outline that folder's row as the Project panel shows it: the outline stays inside the
/// panel's rows and clear of the scroll bar, though the row runs on under the columns scrolled out of sight.
#[test]
fn files_held_over_a_folder_outline_its_row_inside_the_panel_and_clear_of_the_scroll_bar() {
    let mut session = demo_session();
    // first by name, so its row is in sight
    let shots = BinId(session.execute("file.newBin", json!({"name": "A Shots"})).unwrap()["bin"].as_u64().unwrap());
    // folders enough that the rows scroll, so the scroll bar shows
    for n in 0..30 {
        session.execute("file.newBin", json!({"name": format!("More {n:02}")})).unwrap();
    }
    let mut d = Driver::open(session, builder());
    d.exec("project.view.set", json!({"view": "list"}));
    d.frames(3);
    let list = egui_rect(d.expect_rect("project.list"));
    let row = egui_rect(d.expect_rect(&format!("project.bin.{}", shots.0)));
    d.harness.input_mut().events.push(egui::Event::PointerMoved(row.center()));
    d.harness.input_mut().hovered_files.push(egui::HoveredFile { path: Some(still(&fixtures(), "outline.png")), mime: String::new() });
    d.frames(2);
    let ctx = d.harness.ctx.clone();
    let mark = craft::ui::runtime::drag::mark(&ctx);
    let Some(craft::ui::contract::DropMark::Into(mark)) = mark else { panic!("the folder under the files is outlined: {mark:?}") };
    assert!(mark.contains(row.center()), "the outline is the folder's row: {mark:?} {row:?}");
    assert!(list.contains_rect(mark), "the outline stays inside the panel's rows: {mark:?} in {list:?}");
    // the floating scroll bar sits along the end of the rows: at least a few points wide
    assert!(mark.max.x <= list.max.x - 4.0, "the outline stays clear of the scroll bar: {mark:?} in {list:?}");
    d.harness.input_mut().hovered_files.clear();
    d.frames(2);
}

/// A file dropped on a folder opens that folder with the file selected, so the file is in sight.
#[test]
fn a_file_dropped_on_a_folder_opens_it_with_the_file_selected() {
    use filmcraft_ui_egui::panels::project::ProjectKey;
    let (mut d, bin) = Driver::with_bin();
    assert_eq!(d.app().ui.project_panel.main.shown, None, "premise: the top of the project shows");
    let file = still(&fixtures().join("opens"), "opens.png");
    d.drop_on(&format!("project.bin.{}", bin.0), &file);
    assert_eq!(d.names(bin), ["opens.png"], "premise: {}", d.app().ui.status);
    let new = d.app().session.project.items.iter().find(|(_, item)| item.name == "opens.png").map(|(id, _)| *id).expect("the file came in");
    assert_eq!(d.app().ui.project_panel.main.shown, Some(ProjectKey::Bin(bin.0)), "the folder it was dropped on opens");
    assert_eq!(d.app().session.state.project_selection, vec![new], "with the file selected");
}
