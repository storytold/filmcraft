//! The mouse's Back and Forward buttons: through the folders of the panel they are over.

use egui::PointerButton::{self, Extra1, Extra2};
use filmcraft_project::BinId;
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::json;

use crate::support::{Drive, Launch, current_crumb, driver};

driver!(Driver);

impl Driver {
    fn middle(&mut self, over: &str) -> egui::Pos2 {
        let [x, y, w, h] = self.element(over).unwrap_or_else(|| panic!("no {over}"));
        egui::pos2(x + w / 2.0, y + h / 2.0)
    }

    /// A press and release of `button` at `pos`.
    fn press(&mut self, pos: egui::Pos2, button: PointerButton) {
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        self.frames(2);
        for pressed in [true, false] {
            self.harness.input_mut().events.push(egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() });
            self.frames(2);
        }
        self.frames(3);
    }

    /// A press and release of `button` over the middle of the element `over`.
    fn side(&mut self, over: &str, button: PointerButton) {
        let pos = self.middle(over);
        self.press(pos, button);
    }

    /// The folder the panel with the automation prefix `panel` shows.
    fn crumb(&mut self, panel: &str) -> String {
        let name = current_crumb(&self.harness, &format!("{panel}.breadcrumb")).unwrap_or_else(|| panic!("no breadcrumb in {panel}"));
        // a bin panel's first crumb is its whole path
        name.rsplit(" / ").next().unwrap_or_default().to_owned()
    }

    fn bin(&mut self, name: &str, parent: Option<u64>) -> u64 {
        let id = self.exec("file.newBin", json!({"name": name, "parent": parent}))["bin"].as_u64().unwrap();
        self.frames(2);
        id
    }

    fn escape(&mut self) {
        self.ok("ui.key", json!({"key": "Escape"}));
        self.frames(4);
    }

    /// Opens `bin` in the panel in focus.
    fn open(&mut self, bin: u64, how: &str) {
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": how}}));
        self.frames(4);
    }
}

fn demo() -> Driver {
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.frames(2);
    d
}

#[test]
fn back_and_forward_walk_the_folders_opened_in_the_project_panel() {
    let mut d = demo();
    let outer = d.bin("Outer", None);
    let inner = d.bin("Inner", Some(outer));
    let top = d.crumb("project");
    d.open(outer, "inPlace");
    d.open(inner, "inPlace");
    assert_eq!(d.crumb("project"), "Inner");

    d.side("panel.Project", Extra1);
    assert_eq!(d.crumb("project"), "Outer");
    d.side("panel.Project", Extra1);
    assert_eq!(d.crumb("project"), top);
    // nothing earlier: the button does nothing
    d.side("panel.Project", Extra1);
    assert_eq!(d.crumb("project"), top);
    d.side("panel.Project", Extra2);
    assert_eq!(d.crumb("project"), "Outer");
    d.side("panel.Project", Extra2);
    assert_eq!(d.crumb("project"), "Inner");
    d.side("panel.Project", Extra2);
    assert_eq!(d.crumb("project"), "Inner");

    // opening a folder after going back drops the way forward
    d.side("panel.Project", Extra1);
    let other = d.bin("Other", Some(outer));
    d.open(other, "inPlace");
    d.side("panel.Project", Extra2);
    assert_eq!(d.crumb("project"), "Other");
    d.side("panel.Project", Extra1);
    assert_eq!(d.crumb("project"), "Outer");
}

#[test]
fn back_skips_a_deleted_bin_and_starts_afresh_in_another_project() {
    let mut d = demo();
    d.exec("file.newProject", json!({"name": "Old", "force": true}));
    d.frames(3);
    let first = d.bin("First", None);
    let second = d.bin("Second", None);
    let third = d.bin("Third", None);
    for bin in [first, second, third] {
        d.open(bin, "inPlace");
    }
    d.exec("project.delete", json!({"items": [second]}));
    d.frames(3);
    d.side("panel.Project", Extra1);
    assert_eq!(d.crumb("project"), "First");

    // the new project numbers its bins as this one did: the folders of this one must not come back
    d.exec("file.newProject", json!({"name": "Fresh", "force": true}));
    d.frames(3);
    let fresh: Vec<u64> = (0..6).map(|n| d.bin(&format!("Fresh {n}"), None)).collect();
    assert!(fresh.contains(&first), "premise: an old id is in use again: {fresh:?}, {first}");
    let top = d.crumb("project");
    for button in [Extra1, Extra2] {
        d.side("panel.Project", button);
        assert_eq!(d.crumb("project"), top);
    }
}

#[test]
fn each_bin_window_walks_its_own_folders() {
    let mut d = demo();
    let left = d.bin("Left", None);
    let left_inner = d.bin("Left inner", Some(left));
    let right = d.bin("Right", None);
    let right_inner = d.bin("Right inner", Some(right));
    // a window on `bin`, showing `inner` inside it
    let window = |d: &mut Driver, bin: u64, inner: u64| {
        let bins = |d: &mut Driver| -> Vec<u32> { d.app().ui.project_panel.bins.keys().copied().collect() };
        let before = bins(d);
        d.app().ui.focused = PanelKind::Project;
        d.open(bin, "newWindow");
        let n = bins(d).into_iter().find(|n| !before.contains(n)).expect("a new bin window");
        d.app().ui.focused = PanelKind::Bin(n);
        d.open(inner, "inPlace");
        assert_eq!(d.crumb(&format!("projectBin.{n}")), d.app().session.project.root.find_bin(BinId(inner)).unwrap().name);
        n
    };
    let a = window(&mut d, left, left_inner);
    let b = window(&mut d, right, right_inner);
    // side by side, so that neither lies over the other
    for (n, x) in [(a, 20.0), (b, 520.0)] {
        d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": PanelKind::Bin(n).id(), "rect": [x, 80.0, 420.0, 360.0]}}));
    }
    d.frames(6);
    let (a_key, b_key) = (format!("projectBin.{a}"), format!("projectBin.{b}"));

    d.side(&format!("panel.{}", PanelKind::Bin(a).id()), Extra1);
    assert_eq!((d.crumb(&a_key), d.crumb(&b_key)), ("Left".into(), "Right inner".into()));
    // at the bin the window opened on there is nothing earlier
    d.side(&format!("panel.{}", PanelKind::Bin(a).id()), Extra1);
    assert_eq!(d.crumb(&a_key), "Left");
    d.side(&format!("panel.{}", PanelKind::Bin(b).id()), Extra1);
    assert_eq!((d.crumb(&a_key), d.crumb(&b_key)), ("Left".into(), "Right".into()));
    d.side(&format!("panel.{}", PanelKind::Bin(a).id()), Extra2);
    assert_eq!((d.crumb(&a_key), d.crumb(&b_key)), ("Left inner".into(), "Right".into()));
}

#[test]
fn a_floating_project_panel_walks_and_a_menu_or_dialog_over_it_keeps_the_press() {
    let mut d = demo();
    d.ok("ui.menu.invoke", json!({"id": "window.floatPanel", "params": {"panel": "Project", "rect": [200.0, 100.0, 600.0, 500.0]}}));
    d.frames(4);
    let selects = d.bin("Selects", None);
    d.open(selects, "inPlace");
    d.side("panel.Project", Extra1);
    assert_ne!(d.crumb("project"), "Selects");
    d.side("panel.Project", Extra2);
    assert_eq!(d.crumb("project"), "Selects");

    // the empty bin's context menu, and a press on it
    let at = d.middle("panel.Project");
    d.ok("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}));
    d.frames(3);
    let on_menu = d.middle("project.backgroundMenu.import");
    d.press(on_menu, Extra1);
    assert_eq!(d.crumb("project"), "Selects");
    d.escape();

    d.ok("ui.menu.invoke", json!({"id": "app.keyboardShortcuts"}));
    d.frames(6);
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty(), "premise: a modal dialog is up");
    d.press(at, Extra1);
    // the panel's breadcrumb is out of the access tree while the dialog is up: close it to read the folder
    d.escape();
    assert_eq!(d.crumb("project"), "Selects");
}

#[test]
fn back_and_forward_walk_the_media_browsers_folders_only_over_it() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("Selects");
    std::fs::create_dir(&sub).unwrap();
    let mut d = Driver::demo();
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.path()}));
    d.exec("mediaBrowser.navigate", json!({"path": sub}));
    d.frames(3);
    let at = |d: &mut Driver| std::path::PathBuf::from(filmcraft_engine::media_browser::current_dir(&d.app().session));

    // over the Timeline the buttons do nothing
    d.side("panel.Timeline", Extra1);
    assert_eq!(at(&mut d), sub);
    d.side("panel.MediaBrowser", Extra1);
    assert_eq!(at(&mut d), dir.path());
    d.side("panel.MediaBrowser", Extra2);
    assert_eq!(at(&mut d), sub);
}
