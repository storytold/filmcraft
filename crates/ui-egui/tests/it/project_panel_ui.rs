//! Headless UI tests of the M12.7 Project panel and Media Browser: List view (columns, sorting,
//! resizing, inline rename), Icon view (hover scrub sets In / Out, thumbnail size), Freeform view
//! (dragging places a card, stacks), the panel menu and Metadata Display… dialog, view presets,
//! bins opened in place / in a tab / in a window, and the Media Browser (navigation, Favorites,
//! Edit Columns…, import, drag to the Project panel, Open In Source Monitor).
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write
//! `project-*.png` / `media-browser-*.png`.

#![allow(dead_code)]

use std::sync::mpsc::channel;

use crate::support::{Drive, Launch, builder, current_crumb, demo_footage, demo_session, disclosure_click, driver, f32x4, snapshot_dir, with_snapshots};
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_engine::project_panel::{FREEFORM_POS, FREEFORM_STACK, ViewMode};
use filmcraft_project::{BinEntry, ItemId};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::panels::project::ProjectKey;
use serde_json::{Value, json};

driver!(Driver);

#[derive(Default)]
struct MenuBackend(std::rc::Rc<std::cell::RefCell<Vec<craft::menu::Event>>>);

impl craft::menu::Backend for MenuBackend {
    fn sync(&mut self, _bar: &craft::menu::MenuBar) {}
    fn drain(&mut self) -> Vec<craft::menu::Event> {
        std::mem::take(&mut *self.0.borrow_mut())
    }
    fn attach(&mut self, _dispatch: craft::menu::Dispatch) {}
}

fn install_menu(d: &mut Driver) -> std::rc::Rc<std::cell::RefCell<Vec<craft::menu::Event>>> {
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    d.app().native_menu = Some(craft::menu::NativeMenu::new(Box::new(MenuBackend(events.clone()))));
    d.frames(2);
    events
}

fn menu_click(d: &mut Driver, events: &std::rc::Rc<std::cell::RefCell<Vec<craft::menu::Event>>>, command: &str) {
    events.borrow_mut().push(craft::menu::Event::Click(craft::menu::CommandRef::new(command)));
    d.frames(2);
}

impl Driver {
    fn with(session: Session) -> Self {
        Self::open(session, with_snapshots(builder()))
    }
    fn demo() -> Self {
        let session = demo_session();
        Self::with(session)
    }

    fn rect(&mut self, id: &str) -> [f32; 4] {
        f32x4(self.expect_rect(id))
    }

    fn label(&mut self, id: &str) -> String {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        v.as_array().unwrap().iter().find(|e| e["id"] == json!(id)).and_then(|e| e["label"].as_str().map(str::to_string)).unwrap_or_default()
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(2);
    }

    /// The demo's Footage bin and its media items.
    fn footage(&mut self) -> (u64, Vec<u64>) {
        demo_footage(self.app())
    }

    fn snapshot(&mut self, name: &str, prefix: Option<&str>) {
        let Some(dir) = snapshot_dir() else { return };
        let crop = prefix.map(|p| self.rect(p));
        self.frames(2);
        let img = match self.harness.render() {
            Ok(i) => i,
            Err(e) => {
                eprintln!("snapshot {name} skipped: {e}");
                return;
            }
        };
        let ppp = img.width() as f32 / 1600.0;
        let img = match crop {
            Some([x, y, w, h]) => {
                let (x0, y0) = ((x * ppp).max(0.0) as u32, (y * ppp).max(0.0) as u32);
                let (x1, y1) = ((((x + w) * ppp) as u32).min(img.width()), (((y + h) * ppp) as u32).min(img.height()));
                image::imageops::crop_imm(&img, x0, y0, x1 - x0, y1 - y0).to_image()
            }
            None => img,
        };
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.png"));
        img.save(&path).unwrap();
        eprintln!("snapshot: {}", path.display());
    }
}

/// The demo project with the Project panel maximized (room for the List view's columns).
fn project_driver() -> Driver {
    maximize_project(Driver::demo())
}

/// [`project_driver`] with frames `dt` seconds long (1/60 for a real double-click, which needs its two clicks closer
/// together than the usual frames allow).
fn project_driver_at(dt: f32) -> Driver {
    maximize_project(Driver::open(demo_session(), with_snapshots(builder().with_step_dt(dt))))
}

/// `d` with its Project panel focused and maximized.
fn maximize_project(mut d: Driver) -> Driver {
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    d
}

/// Double-click a bin (synthetic input runs one event per frame, too slow for a double-click, so
/// this sends what the double-click does: open as Settings ▸ General ▸ Bins says).
fn double_click_bin(d: &mut Driver, bin: u64, alt: bool) {
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "alt": alt}}));
    d.frames(3);
}

/// Clicks the disclosure triangle of bin `bin`'s List view row.
fn twirl(d: &mut Driver, bin: u64) {
    let key = format!("project.bin.{bin}");
    let at = disclosure_click(&d.harness, &key).unwrap_or_else(|| panic!("{key} shows a disclosure"));
    d.ok("ui.click", at);
}

/// The key of the List view's header cell over the saved column `column`, which goes by its saved name.
fn header_key(column: &str) -> String {
    format!("project.list.header.{column}")
}

fn bin_expanded(d: &Driver, bin: u64) -> Option<bool> {
    let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT)?;
    let node = tree.find_key(&format!("project.bin.{bin}")).into_iter().next()?;
    tree.expanded_of(node)
}

#[test]
fn list_view_columns_sort_resize_and_rename() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (bin, items) = d.footage();
    d.frames(2);
    // expand the Footage bin
    twirl(&mut d, bin);
    d.wait_for(&format!("project.item.{}", items[0]));
    assert_eq!(bin_expanded(&d, bin), Some(true));
    for c in ["Name", "Frame Rate", "Media Start", "Media Duration"] {
        assert!(d.has(&header_key(c)), "{c} header");
    }
    let y = |d: &mut Driver, i: u64| d.rect(&format!("project.item.{i}"))[1];
    // Name ascending: rows ordered by name
    let mut by_name: Vec<(String, u64)> = items.iter().map(|i| (d.app().session.project.item(ItemId(*i)).unwrap().name.to_lowercase(), *i)).collect();
    by_name.sort();
    let (first, last) = (by_name[0].1, by_name.last().unwrap().1);
    assert!(y(&mut d, first) < y(&mut d, last));
    d.snapshot("project-list", Some("panel.Project"));
    // clicking the Name header reverses the order
    d.click(&header_key("Name"));
    assert!(d.app().session.prefs.project_panel.view.sort.descending);
    d.frames(2);
    assert!(y(&mut d, first) > y(&mut d, last));
    // inline rename: Rename, type, Enter (one undo step)
    d.exec("project.select", json!({"items": [items[0]]}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.rename"}));
    d.frames(3);
    {
        // the row's rename editor: a text field that holds the keyboard
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
        assert_eq!(tree.role_of(tree.focused_key()), Some(craft::ui::runtime::access::Role::TEXT_INPUT), "the name field is shown");
    }
    d.ok("ui.type", json!({"text": "Hero shot"}));
    d.frames(2);
    d.key("Enter");
    d.frames(2);
    assert_eq!(d.app().session.project.item(ItemId(items[0])).unwrap().name, "Hero shot");
    assert!(d.app().ui.project_panel.rename.is_none());
    d.exec("edit.undo", json!({}));
    assert_ne!(d.app().session.project.item(ItemId(items[0])).unwrap().name, "Hero shot");
}

#[test]
fn keyboard_bin_menu_queues_the_bin_and_returns_focus() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let folder = "Clips for review";
    let bin = d.exec("file.newBin", json!({"name": folder}))["bin"].as_u64().unwrap();
    let clip = d.exec("file.newBarsAndTone", json!({"bin": bin, "width": 64, "height": 36, "seconds": 0.25}))["item"].clone();
    // a picture-only item cannot go to an audio preset: the status names it
    let matte = d.exec("file.newColorMatte", json!({"bin": bin, "name": "Silent matte", "width": 64, "height": 36, "seconds": 0.25}))["item"].clone();
    d.ok("ui.set", json!({"export": {"location": "batch-review", "preset": "Waveform Audio 48 kHz 16-bit"}}));
    d.frames(3);

    let row = d.harness.get_by_role_and_label(egui::Role::TreeItem, folder);
    assert_eq!(row.accesskit_node().role(), egui::Role::TreeItem);
    row.focus();
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::TreeItem, folder).is_focused());

    d.harness.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F10);
    d.frames(3);
    assert!(d.harness.get_by_label("Send to Export Queue").is_focused());
    d.harness.key_press(egui::Key::Escape);
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::TreeItem, folder).is_focused());
    assert_eq!(d.exec("export.queue.list", json!({}))["items"], json!([]));

    d.harness.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F10);
    d.frames(3);
    d.harness.key_press(egui::Key::Enter);
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::TreeItem, folder).is_focused());
    let queue = d.exec("export.queue.list", json!({}));
    let items = queue["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["sourceItem"], clip);
    assert_eq!(items[0]["preset"], "Waveform Audio 48 kHz 16-bit");
    let path = std::path::Path::new(items[0]["path"].as_str().unwrap());
    assert!(path.parent().unwrap().ends_with("batch-review"));
    let status = d.label("status.text");
    let matte_name = d.app().session.project.item(ItemId(matte.as_u64().unwrap())).unwrap().name.clone();
    assert!(status.starts_with('1') && status.contains(&format!("{matte_name} (")), "{status}");

    let reply = d.call("ui.menu.invoke", json!({"id": "projectPanel.queueBin", "params": {"bin": "renders"}}));
    assert_eq!(reply["ok"], json!(false), "{reply}");
    assert!(reply["error"].as_str().unwrap_or_default().contains("bin must be a Project bin id"), "{reply}");
}

#[test]
fn icon_view_hover_scrub_sets_in_and_out() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "icon"}));
    let (bin, items) = d.footage();
    // open the Footage bin in place (Settings ▸ Bins ▸ Double-click: Open in place)
    d.click(&format!("project.bin.{bin}"));
    double_click_bin(&mut d, bin, false);
    assert_eq!(current_crumb(&d.harness, "project.breadcrumb").as_deref(), Some("Footage"));
    let card = format!("project.item.{}", items[0]);
    d.wait_for(&card);
    d.ok("ui.set", json!({"focused": "Project"}));
    // hover a quarter in, press I; three quarters in, press O
    d.ok("ui.move", json!({"id": card, "fx": 0.25, "fy": 0.5}));
    d.frames(2);
    let h = d.app().ui.project_panel.hover.expect("hover scrub");
    assert_eq!(h.item, items[0]);
    d.key("I");
    d.ok("ui.move", json!({"id": card, "fx": 0.75, "fy": 0.5}));
    d.frames(2);
    d.key("O");
    let it = d.app().session.project.item(ItemId(items[0])).unwrap().clone();
    let m = it.as_media().unwrap();
    let (i, o) = (m.mark_in.expect("In set"), m.mark_out.expect("Out set"));
    let dur = it.duration().0 as f64;
    assert!((i.0 as f64 / dur - 0.25).abs() < 0.05, "In at {}", i.0 as f64 / dur);
    assert!((o.0 as f64 / dur - 0.75).abs() < 0.05, "Out at {}", o.0 as f64 / dur);
    d.frames(2);
    assert!(d.has(&card), "the marked card remains visible");
    // the scrub ends when the pointer leaves the card: its time no longer stands for the card
    d.ok("ui.move", json!({"id": "project.breadcrumb", "fx": 0.5, "fy": 0.5}));
    d.frames(5);
    assert_eq!(d.app().ui.project_panel.hover, None, "a scrub that ended leaves no hovered time");
    // the sequence's marks are untouched
    assert!(d.app().session.active_sequence().unwrap().mark_in.is_none());
    d.snapshot("project-icon", Some("panel.Project"));
    // Hover Scrub off: no hover, I marks the sequence again
    d.key("Shift+H");
    assert!(!d.app().session.prefs.project_panel.hover_scrub);
    d.ok("ui.move", json!({"id": card, "fx": 0.5, "fy": 0.5}));
    d.frames(4);
    d.key("I");
    assert!(d.app().session.active_sequence().unwrap().mark_in.is_some());
    d.click("project.up");
    assert_ne!(current_crumb(&d.harness, "project.breadcrumb").as_deref(), Some("Footage"));
}

/// Hover scrub lands on a frame of the media: over a subclip of the whole movie, on the frame the
/// movie's own scrub lands on at the same place, a subclip having no frames of its own.
#[test]
fn hover_scrub_over_a_subclip_lands_on_the_frames_of_its_movie() {
    let (session, bars, subclip) = crate::support::bars_and_subclip((1920, 1080), (0, 100), true);
    let project = &session.project;
    assert_ne!(project.item_rate(bars), filmcraft_time::FrameRate::default(), "the movie carries a rate of its own");
    assert_eq!(project.item(subclip).unwrap().duration(), project.item(bars).unwrap().duration(), "the subclip spans the movie");
    for fraction in [0.0, 0.13, 0.5, 0.77, 1.0] {
        let time = |item| filmcraft_ui_egui::panels::project_views::hover_time(project, item, fraction);
        assert_eq!(time(subclip), time(bars), "{fraction} across");
    }
}

/// Drag with the middle button from `from` to `to`, a frame per step.
fn middle_drag(d: &mut Driver, from: egui::Pos2, to: egui::Pos2) {
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Middle, pressed, modifiers: egui::Modifiers::NONE };
    let send = |d: &mut Driver, e| {
        d.harness.input_mut().events.push(e);
        d.frames(1);
    };
    send(d, egui::Event::PointerMoved(from));
    send(d, button(from, true));
    for k in 1..=8 {
        send(d, egui::Event::PointerMoved(from.lerp(to, k as f32 / 8.0)));
    }
    send(d, button(to, false));
    d.frames(2);
}

/// The id `ui.inspect` lists for the open dialog keyed `key`: the name `ui.dialog.*` takes.
fn keyed_dialog(d: &mut Driver, key: &str) -> String {
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    let found = dialogs.as_array().and_then(|all| all.iter().find(|dialog| dialog["key"] == key)).and_then(|dialog| dialog["id"].as_str());
    found.map(str::to_owned).unwrap_or_else(|| panic!("no open dialog keyed {key}: {dialogs}"))
}

/// Press the check box of the Metadata Display field row `row`: the table's first column, a square as tall as the
/// row at its leading edge (a press on the row's name selects the row, it does not check it).
fn press_field_check(d: &mut Driver, row: &str) {
    let r = d.rect(row);
    let (x, y) = (r[0] + r[3] / 2.0, r[1] + r[3] / 2.0);
    d.ok("ui.click", json!({"x": x, "y": y}));
    d.frames(2);
}

#[test]
fn metadata_display_dialog_and_view_presets() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (bin, _) = d.footage();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.frames(2);
    // the panel menu lists Premiere's items
    d.click("panel.menu.Project");
    for id in [
        "project.menu.closeProject",
        "project.menu.newBin",
        "project.menu.newSearchBin",
        "project.menu.rename",
        "project.menu.automateToSequence",
        "project.menu.view.List",
        "project.menu.view.Freeform",
        "project.menu.previewArea",
        "project.menu.hoverScrub",
        "project.menu.fontSize",
        "project.menu.refreshSortOrder",
        "project.menu.metadataDisplay",
        "project.menu.saveViewPresetAs",
        "project.menu.restoreViewPreset",
        "project.menu.freeformOptions",
    ] {
        assert!(d.has(id), "{id}");
    }
    d.click("project.menu.metadataDisplay");
    d.frames(4);
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|dialogs| !dialogs.is_empty()));
    press_field_check(&mut d, "projectDialog.field.Label");
    // fields further down: narrow the list with the search box
    d.click("projectDialog.filter");
    d.ok("ui.type", json!({"text": "usage"}));
    d.frames(2);
    press_field_check(&mut d, "projectDialog.field.Video Usage");
    d.click("projectDialog.filter");
    d.key("Cmd+A");
    d.ok("ui.type", json!({"text": "tape"}));
    d.frames(2);
    press_field_check(&mut d, "projectDialog.field.Tape Name");
    d.click("projectDialog.filter");
    d.key("Cmd+A");
    d.ok("ui.type", json!({"text": "Review Tag"}));
    d.frames(2);
    d.click("projectDialog.addProperty");
    // move Label up next to Name: its ▲ is disabled once Label is second, as Name stays first
    for _ in 0..16 {
        let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
        let columns =
            dialogs.as_array().and_then(|all| all.iter().find(|dialog| dialog["key"] == "projectDialog")).map(|dialog| dialog["fields"]["columns"].clone());
        let at = columns.as_ref().and_then(|c| c.as_array()).and_then(|c| c.iter().position(|name| name == "Label"));
        if at.is_none_or(|at| at <= 1) {
            break;
        }
        d.click("projectDialog.up.Label");
    }
    d.snapshot("project-metadata-display", None);
    let dialog = keyed_dialog(&mut d, "projectDialog");
    d.ok("ui.dialog.confirm", json!({"dialog": dialog}));
    let cols: Vec<String> = d.app().session.prefs.project_panel.view.columns.iter().map(|c| c.name.clone()).collect();
    assert_eq!(cols[0], "Name");
    assert_eq!(cols[1], "Label", "{cols:?}");
    assert!(cols.contains(&"Video Usage".to_string()) && !cols.contains(&"Tape Name".to_string()));
    assert!(cols.contains(&"Review Tag".to_string()), "the custom property is added");
    d.frames(2);
    // Label shows beside Name; Video Usage, added last, is far to the right: next's dock gives the
    // Project panel a narrower body than the old dock did, so the list scrolls sideways to it.
    assert!(d.has("project.list.header.Label"));
    let panel = d.rect("panel.Project");
    for _ in 0..40 {
        if d.has("project.list.header.Video Usage") {
            break;
        }
        d.ok("ui.scroll", json!({"x": panel[0] + panel[2] / 2.0, "y": panel[1] + panel[3] / 2.0, "dx": -80.0}));
        d.frames(2);
    }
    assert!(d.has("project.list.header.Video Usage"));

    // Save As New View Preset (named), change the view, restore it from Manage
    d.click("panel.menu.Project");
    d.click("project.menu.saveViewPresetAs");
    let dialog = keyed_dialog(&mut d, "projectDialog");
    d.ok("ui.dialog.set", json!({"dialog": dialog, "field": "name", "value": "Logging"}));
    d.frames(2);
    d.ok("ui.dialog.confirm", json!({"dialog": dialog}));
    assert_eq!(d.app().session.prefs.project_panel.presets[0].as_ref().unwrap().name, "Logging");
    d.exec("project.view.set", json!({"view": "icon", "fontSize": "large"}));
    d.click("panel.menu.Project");
    d.click("project.menu.manageViewPresets");
    // Manage's rows keep production's keys, `projectDialog.preset.<slot>` from 1, its Done button `close`
    assert!(!d.has("projectDialog.row.0"), "a slot row is keyed by its slot, not its position");
    d.click("projectDialog.preset.1");
    d.click("projectDialog.restore");
    assert_eq!(d.app().session.prefs.project_panel.view.mode, ViewMode::List);
    d.click("projectDialog.close");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(Vec::is_empty));
    // Font Size and Preview Area
    d.exec("project.view.set", json!({"fontSize": "extraLarge", "previewArea": true}));
    let first = d.footage().1[0];
    d.exec("project.select", json!({"items": [first]}));
    d.frames(3);
    assert!(d.has("project.previewArea"));
    d.snapshot("project-list-preview-xl", Some("panel.Project"));
}

#[test]
fn bins_open_in_place_in_a_tab_or_in_a_window() {
    use craft_behavior::dock::PanelPlace;
    use filmcraft_ui_egui::dock::PanelKind;

    let mut d = project_driver();
    let (bin, items) = d.footage();
    d.app().session.prefs.general.bins_double_click = "openInPlace".into();
    double_click_bin(&mut d, bin, false);
    d.wait_for(&format!("project.item.{}", items[0]));
    assert_eq!(current_crumb(&d.harness, "project.breadcrumb").as_deref(), Some("Footage"));
    d.click("project.up");

    d.app().session.prefs.general.bins_double_click = "openNewTab".into();
    double_click_bin(&mut d, bin, false);
    let tab = d.app().ui.project_panel.tabs.first().copied().expect("bin tab");
    assert_eq!(d.app().ui.project_panel.active_tab, Some(tab), "the new tab shows");
    assert!(!d.app().ui.dock.panels().into_iter().any(|p| matches!(p, PanelKind::Bin(_))), "a tab opens inside the Project panel, not in the dock");
    // `tab` names the tab by its place in the strip: one past the end is refused and closes nothing
    let refused = d.call("ui.menu.invoke", json!({"id": "projectPanel.closeBinTab", "params": {"tab": 1}}));
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(d.app().ui.project_panel.tabs, [tab]);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.closeBinTab", "params": {"tab": 0}}));
    assert!(d.app().ui.project_panel.tabs.is_empty());
    d.frames(3);
    double_click_bin(&mut d, bin, false);
    assert_eq!(d.app().ui.project_panel.tabs.len(), 1);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.closeBinTab", "params": {}}));
    assert!(d.app().ui.project_panel.tabs.is_empty());
    d.frames(3);

    double_click_bin(&mut d, bin, true);
    let panel = d.app().ui.dock.panels().into_iter().copied().find(|p| matches!(p, PanelKind::Bin(_))).expect("floating bin panel");
    assert!(matches!(d.app().ui.dock.place(&panel), Some(PanelPlace::Floating { .. })));
}

#[test]
fn select_all_takes_only_the_shown_bin() {
    // #456: Cmd+A selected every item in the project, closed bins and other tabs included
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (bin, items) = d.footage();
    assert!(!items.is_empty());
    let sorted = |v: &[ItemId]| {
        let mut v: Vec<u64> = v.iter().map(|i| i.0).collect();
        v.sort();
        v
    };
    let mut footage = items.clone();
    footage.sort();
    // the root with the Footage bin closed: none of its items
    d.frames(2);
    assert_eq!(bin_expanded(&d, bin), Some(false));
    d.key("Cmd+A");
    let sel = d.app().session.state.project_selection.clone();
    assert!(sel.iter().all(|i| !items.contains(&i.0)), "{sel:?}");
    assert!(sel.iter().all(|i| d.app().session.project.root.children.contains(&BinEntry::Item(*i))), "{sel:?}");
    // twirled open in List view, its items are shown and count
    twirl(&mut d, bin);
    d.frames(2);
    assert_eq!(bin_expanded(&d, bin), Some(true));
    d.key("Cmd+A");
    let sel = d.app().session.state.project_selection.clone();
    assert!(items.iter().all(|i| sel.contains(&ItemId(*i))), "{sel:?}");
    d.key("Cmd+Shift+A");
    assert!(d.app().session.state.project_selection.is_empty());
    // the bin opened in its own tab: exactly its items
    twirl(&mut d, bin);
    d.app().session.prefs.general.bins_double_click = "openNewTab".into();
    double_click_bin(&mut d, bin, false);
    let panel = d.app().ui.project_panel.tabs.first().copied().expect("bin tab");
    d.click(&format!("projectBin.{panel}.item.{}", items[0]));
    d.key("Cmd+A");
    assert_eq!(sorted(&d.app().session.state.project_selection), footage);
}

/// With a sequence open, the native macOS menu has Select All enabled and takes Cmd+A (and
/// Cmd+Shift+A) before the window sees the key: with the Project panel focused they still act on
/// its items, not on the Timeline's clips (#1752).
#[test]
fn native_menu_select_all_acts_on_the_focused_project_panel() {
    let mut d = Driver::demo();
    assert!(d.app().session.active_sequence().is_some());
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.exec("project.view.set", json!({"view": "list"}));
    let (bin, shown) = d.footage();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.frames(2);
    let clip = d.app().session.active_sequence().and_then(|q| q.all_tracks().find_map(|t| t.items.first().map(|i| i.id))).unwrap();
    d.exec("timeline.select", json!({"clips": [clip.0]}));
    let timeline = d.app().session.state.selection.clone();
    assert!(shown.len() > 1, "{shown:?}");
    let item = shown[0];
    d.wait_for(&format!("project.item.{item}"));
    d.click(&format!("project.item.{item}"));
    assert_eq!(d.app().ui.focused, filmcraft_ui_egui::dock::PanelKind::Project);
    assert_eq!(selection(&mut d), vec![item]);
    let events = install_menu(&mut d);
    menu_click(&mut d, &events, "edit.selectAll");
    assert_eq!(selection(&mut d), sorted(shown), "Select All selects the panel's items");
    assert_eq!(d.app().session.state.selection, timeline, "and leaves the timeline selection alone");
    menu_click(&mut d, &events, "edit.deselectAll");
    assert!(selection(&mut d).is_empty(), "Deselect All clears the panel's selection");
    assert_eq!(d.app().session.state.selection, timeline, "and leaves the timeline selection alone");
}

/// Select All while typing in the Project panel's search selects the typed text, not the clips: on
/// macOS the native menu takes Cmd+A before the field sees the key and sent Edit ▸ Select All,
/// which selected every clip on the timeline. Typing after it replaces the search.
#[test]
fn select_all_in_the_search_box_selects_its_text() {
    let mut d = project_driver();
    d.click("project.search");
    d.ok("ui.type", json!({"text": "comedy manager"}));
    d.frames(2);
    let (timeline, items) = (d.app().session.state.selection.clone(), d.app().session.state.project_selection.clone());
    let events = install_menu(&mut d);
    menu_click(&mut d, &events, "edit.selectAll");
    assert_eq!(d.app().session.state.selection, timeline, "the timeline selection is left alone");
    assert_eq!(d.app().session.state.project_selection, items, "and so are the Project panel's items");
    d.ok("ui.type", json!({"text": "club"}));
    d.frames(2);
    let search = |d: &Driver| {
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
        let node = tree.find_key("project.search").into_iter().next().expect("search field");
        tree.value_of(node).unwrap_or_default().to_owned()
    };
    assert_eq!(search(&d), "club", "the typed text replaced the selected search");
    // the same from the control channel, which runs after the field has been laid out
    d.ok("ui.menu.invoke", json!({"id": "edit.selectAll"}));
    d.frames(2);
    assert_eq!(d.app().session.state.selection, timeline);
    d.ok("ui.type", json!({"text": "stool"}));
    d.frames(2);
    assert_eq!(search(&d), "stool");
}

#[test]
fn a_dragged_bin_nests_in_another_and_back_out() {
    // #456: a bin stayed wherever it was created; dragging it onto another bin did nothing
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let outer = d.exec("file.newBin", json!({"name": "Outer"}))["bin"].as_u64().unwrap();
    let inner = d.exec("file.newBin", json!({"name": "Inner"}))["bin"].as_u64().unwrap();
    d.frames(3);
    let parent =
        |d: &mut Driver, b: u64| filmcraft_ui_egui::panels::project::parent_bin(&d.app().session.project.root, filmcraft_project::BinId(b)).map(|p| p.0);
    let root = d.app().session.project.root.id.0;
    let drag = |d: &mut Driver, from: [f32; 4], to: (f32, f32)| {
        let start = (from[0] + 80.0, from[1] + from[3] / 2.0);
        d.ok("ui.drag", json!({"from": {"x": start.0, "y": start.1}, "to": {"x": to.0, "y": to.1}, "steps": 12}));
        d.frames(3);
    };
    // onto the Outer row: Inner nests in it
    let (from, to) = (d.rect(&format!("project.bin.{inner}")), d.rect(&format!("project.bin.{outer}")));
    drag(&mut d, from, (to[0] + 80.0, to[1] + to[3] / 2.0));
    assert_eq!(parent(&mut d, inner), Some(outer));
    // a bin never goes into itself
    twirl(&mut d, outer);
    d.frames(3);
    assert_eq!(bin_expanded(&d, outer), Some(true));
    let (from, to) = (d.rect(&format!("project.bin.{outer}")), d.rect(&format!("project.bin.{inner}")));
    drag(&mut d, from, (to[0] + 80.0, to[1] + to[3] / 2.0));
    assert_eq!(parent(&mut d, outer), Some(root));
    assert_eq!(parent(&mut d, inner), Some(outer));
    // onto empty space: back to the bin the view shows
    let from = d.rect(&format!("project.bin.{inner}"));
    let collection = d.rect("project.list");
    let last_bottom = d
        .ids("project.bin.")
        .into_iter()
        .chain(d.ids("project.item."))
        .filter(|id| id.matches('.').count() == 2)
        .map(|id| {
            let row = d.rect(&id);
            row[1] + row[3]
        })
        .fold(collection[1], f32::max);
    let to = (collection[0] + collection[2] / 2.0, (last_bottom + collection[1] + collection[3]) / 2.0);
    assert!(to.1 > last_bottom && to.1 < collection[1] + collection[3], "empty space below the rows");
    drag(&mut d, from, to);
    assert_eq!(parent(&mut d, inner), Some(root));
}

#[test]
fn new_bin_asks_for_its_name() {
    // #456: New Bin opens the name field of the new bin instead of leaving it "New Bin"
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    d.click("project.button.file.newBin");
    d.frames(2);
    let bin = d.app().ui.project_panel.selected_bin.expect("the new bin is selected");
    {
        // the bin's rename editor: a text field that holds the keyboard
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
        assert_eq!(tree.role_of(tree.focused_key()), Some(craft::ui::runtime::access::Role::TEXT_INPUT), "the name field is shown");
    }
    d.ok("ui.type", json!({"text": "Interviews"}));
    d.key("Enter");
    let name = d.app().session.project.root.find_bin(filmcraft_project::BinId(bin)).unwrap().name.clone();
    assert_eq!(name, "Interviews");
    // with a name (agents) the bin is named directly and nothing is edited
    let r = d.ok("ui.menu.invoke", json!({"id": "file.newBin", "params": {"name": "B-roll"}}));
    assert!(r["bin"].as_u64().is_some(), "{r}");
    assert!(d.app().ui.project_panel.rename.is_none());
}

#[test]
fn new_bin_then_clear_removes_the_bin() {
    // leftover Project item selection must not keep Clear from removing the new bin
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    d.click("project.button.new-item");
    d.wait_for("project.newItem.file.newColorMatte");
    d.click("project.newItem.file.newColorMatte");
    d.click("colorMatte.ok");
    let items0 = d.app().session.project.items.len();
    let bins0 = d.app().session.project.root.children.len();
    assert!(!d.app().session.state.project_selection.is_empty());
    d.click("project.button.file.newBin");
    d.frames(2);
    let bin = d.app().ui.project_panel.selected_bin.expect("the new bin is selected");
    assert!(d.app().session.state.project_selection.is_empty(), "New Bin clears leftover item selection");
    d.click("project.button.project.delete");
    d.frames(2);
    assert!(d.app().session.project.root.find_bin(filmcraft_project::BinId(bin)).is_none(), "Clear removes the new bin");
    assert_eq!(d.app().session.project.root.children.len(), bins0);
    assert_eq!(d.app().session.project.items.len(), items0, "clips already in the project stay");
}

// ---- several bins selected (#4382)

/// Click the element `id` holding `mods` (`{"shift": true}`, `{"command": true}`).
fn click_with(d: &mut Driver, id: &str, mods: Value) {
    d.ok("ui.click", json!({"id": id, "modifiers": mods}));
}

/// Right-click the element `id` and pick `clear` (its menu's Clear) once the menu shows it.
fn menu_clear(d: &mut Driver, id: &str, clear: &str) {
    d.ok("ui.click", json!({"id": id, "button": "right"}));
    d.wait_for(clear);
    d.click(clear);
}

/// Whether each of `bins` shows as selected, as the window's access tree reports its row or card.
fn marked(d: &Driver, bins: &[u64]) -> Vec<bool> {
    let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
    bins.iter().map(|b| tree.find_key(&format!("project.bin.{b}")).first().is_some_and(|node| tree.selected_of(*node) == Some(true))).collect()
}

/// Step frames until exactly the bins `want` says among `bins` are drawn selected.
fn wait_marked(d: &mut Driver, bins: &[u64], want: &[bool]) {
    d.wait_until(&format!("bins {bins:?} drawn selected as {want:?}"), |d| marked(d, bins) == want);
}

/// Whether the bin `bin` is in the project.
fn has_bin(d: &mut Driver, bin: u64) -> bool {
    d.app().session.project.root.find_bin(filmcraft_project::BinId(bin)).is_some()
}

/// The Project panel (frames `dt` seconds long) in `view` with three new bins at the root, shown.
fn three_bins_at(view: &str, dt: f32) -> (Driver, [u64; 3]) {
    let mut d = project_driver_at(dt);
    d.exec("project.view.set", json!({"view": view}));
    let bins = ["Zz cleanup 1", "Zz cleanup 2", "Zz cleanup 3"].map(|n| d.exec("file.newBin", json!({"name": n}))["bin"].as_u64().unwrap());
    for b in bins {
        d.wait_for(&format!("project.bin.{b}"));
    }
    (d, bins)
}

/// [`three_bins_at`] with the usual quarter-second frames.
fn three_bins(view: &str) -> (Driver, [u64; 3]) {
    three_bins_at(view, 0.25)
}

/// Twirl the demo's Footage bin open through its triangle (List view), so its clips show as rows.
fn twirl_footage_open(d: &mut Driver) -> (u64, Vec<u64>) {
    let (footage, items) = d.footage();
    d.wait_for(&format!("project.bin.{footage}"));
    twirl(d, footage);
    d.wait_for(&format!("project.item.{}", items[items.len() - 1]));
    (footage, items)
}

/// Shift-click a range of bins, Ctrl/Cmd-click one out, then Delete: the two still selected go
/// (it used to remove only the bin clicked last), in one undo step that puts them back exactly.
fn range_toggle_delete(view: &str) {
    let (mut d, [a, b, c]) = three_bins(view);
    let items0 = d.app().session.project.items.len();
    d.click(&format!("project.bin.{a}"));
    wait_marked(&mut d, &[a, b, c], &[true, false, false]);
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(a), "a plain click selects the bin alone");
    click_with(&mut d, &format!("project.bin.{c}"), json!({"shift": true}));
    wait_marked(&mut d, &[a, b, c], &[true, true, true]);
    assert_eq!(selection(&mut d), sorted(vec![a, b, c]), "Shift-click selects the range of bins, nothing else");
    click_with(&mut d, &format!("project.bin.{b}"), json!({"command": true}));
    wait_marked(&mut d, &[a, b, c], &[true, false, true]);
    assert_eq!(selection(&mut d), sorted(vec![a, c]), "Ctrl/Cmd-click toggles one out");
    let (before, undo0) = (d.app().session.project.clone(), d.app().session.history.undo.len());
    d.key("Delete");
    d.wait_until("Delete to remove the bins", |d| !has_bin(d, a));
    assert_eq!([a, b, c].map(|x| has_bin(&mut d, x)), [false, true, false], "the selected bins are gone, the other stays");
    assert_eq!(d.app().session.project.items.len(), items0, "no item removed");
    assert_eq!(d.app().session.history.undo.len(), undo0 + 1, "one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project, *before, "one undo puts both back as they were");
}

#[test]
fn several_bins_selected_are_deleted_at_once() {
    range_toggle_delete("list");
}

#[test]
fn several_bin_cards_selected_are_deleted_at_once_in_icon_view() {
    range_toggle_delete("icon");
}

/// Plain-click A, Ctrl/Cmd-click B: both are selected. Ctrl/Cmd-click A again: only B is left, selected alone.
fn cmd_click_adds_to_a_bin_clicked_alone(view: &str) {
    let (mut d, [a, b, c]) = three_bins(view);
    d.click(&format!("project.bin.{a}"));
    wait_marked(&mut d, &[a, b, c], &[true, false, false]);
    click_with(&mut d, &format!("project.bin.{b}"), json!({"command": true}));
    wait_marked(&mut d, &[a, b, c], &[true, true, false]);
    assert_eq!(selection(&mut d), sorted(vec![a, b]), "Ctrl/Cmd-click adds B to A clicked alone");
    assert_eq!(d.app().ui.project_panel.selected_bin, None, "A is in the selection now, not alone");
    click_with(&mut d, &format!("project.bin.{a}"), json!({"command": true}));
    wait_marked(&mut d, &[a, b, c], &[false, true, false]);
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(b), "Ctrl/Cmd-click on A again toggles it off");
    assert!(selection(&mut d).is_empty(), "a bin left alone is selected as a bin clicked alone");
}

#[test]
fn cmd_click_adds_a_bin_to_one_clicked_alone_in_list_view() {
    cmd_click_adds_to_a_bin_clicked_alone("list");
}

#[test]
fn cmd_click_adds_a_bin_card_to_one_clicked_alone_in_icon_view() {
    cmd_click_adds_to_a_bin_clicked_alone("icon");
}

/// A bin (with a clip in it) and a clip elsewhere selected together: Delete clears both in one
/// `project.delete`, so one undo step restores the bin, its contents and the clip exactly.
#[test]
fn a_bin_and_an_item_are_cleared_together_and_one_undo_restores_both() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (_, items) = d.footage();
    let (inside, item) = (items[0], items[1]);
    let bin = d.exec("file.newBin", json!({"name": "Zz box"}))["bin"].as_u64().unwrap();
    d.exec("project.moveToBin", json!({"items": [inside], "bin": bin}));
    twirl_footage_open(&mut d);
    d.click(&format!("project.bin.{bin}"));
    wait_marked(&mut d, &[bin], &[true]);
    click_with(&mut d, &format!("project.item.{item}"), json!({"command": true}));
    d.wait_until("Ctrl/Cmd-click to add the clip", |d| selection(d).contains(&item));
    assert_eq!(selection(&mut d), sorted(vec![bin, item]), "the bin and the clip are selected together");
    wait_marked(&mut d, &[bin], &[true]);
    let (before, undo0) = (d.app().session.project.clone(), d.app().session.history.undo.len());
    d.key("Delete");
    d.wait_until("Delete to remove the bin", |d| !has_bin(d, bin));
    let p = d.app().session.project.clone();
    assert!(p.item(ItemId(inside)).is_none(), "the clip inside the bin goes with it");
    assert!(p.item(ItemId(item)).is_none(), "the selected clip goes");
    assert_eq!(p.items.len(), before.items.len() - 2, "and nothing else");
    assert_eq!(d.app().session.history.undo.len(), undo0 + 1, "one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(*d.app().session.project, *before, "one undo restores the bin, its clip and the other clip");
    assert_eq!(d.app().session.project.root.parent_of(ItemId(inside)), Some(filmcraft_project::BinId(bin)), "the clip is back in its bin");
}

/// Bins A and B selected, C not, and the clip `clip` too when `clip_selected` (List view, Footage
/// twirled open). Returns the driver, [A, B, C] and the clip.
fn menu_setup(clip_selected: bool) -> (Driver, [u64; 3], u64) {
    let (mut d, [a, b, c]) = three_bins("list");
    let (_, items) = twirl_footage_open(&mut d);
    let clip = items[0];
    d.click(&format!("project.bin.{a}"));
    click_with(&mut d, &format!("project.bin.{b}"), json!({"command": true}));
    if clip_selected {
        click_with(&mut d, &format!("project.item.{clip}"), json!({"command": true}));
    }
    d.wait_until("the selection", |d| selection(d).len() == if clip_selected { 3 } else { 2 });
    let want = if clip_selected { vec![a, b, clip] } else { vec![a, b] };
    assert_eq!(selection(&mut d), sorted(want));
    (d, [a, b, c], clip)
}

#[test]
fn clear_on_an_unselected_bin_clears_only_that_bin() {
    let (mut d, [a, b, c], clip) = menu_setup(false);
    menu_clear(&mut d, &format!("project.bin.{c}"), "project.binMenu.clear");
    d.wait_until("Clear to remove the bin", |d| !has_bin(d, c));
    assert_eq!([a, b, c].map(|x| has_bin(&mut d, x)), [true, true, false], "the bins selected before stay");
    assert!(d.app().session.project.item(ItemId(clip)).is_some());
}

#[test]
fn clear_on_a_selected_bin_clears_the_whole_selection() {
    let (mut d, [a, b, c], clip) = menu_setup(true);
    menu_clear(&mut d, &format!("project.bin.{b}"), "project.binMenu.clear");
    d.wait_until("Clear to remove the bins", |d| !has_bin(d, b));
    assert_eq!([a, b, c].map(|x| has_bin(&mut d, x)), [false, false, true], "both selected bins go, the other stays");
    assert!(d.app().session.project.item(ItemId(clip)).is_none(), "and the selected clip");
}

#[test]
fn clear_on_an_unselected_item_clears_only_that_item() {
    let (mut d, [a, b, c], clip) = menu_setup(false);
    menu_clear(&mut d, &format!("project.item.{clip}"), "project.itemMenu.clear");
    d.wait_until("Clear to remove the clip", |d| d.app().session.project.item(ItemId(clip)).is_none());
    assert_eq!([a, b, c].map(|x| has_bin(&mut d, x)), [true, true, true], "the selected bins stay");
}

#[test]
fn clear_on_a_selected_item_clears_the_whole_selection() {
    let (mut d, [a, b, c], clip) = menu_setup(true);
    menu_clear(&mut d, &format!("project.item.{clip}"), "project.itemMenu.clear");
    d.wait_until("Clear to remove the clip", |d| d.app().session.project.item(ItemId(clip)).is_none());
    assert_eq!([a, b, c].map(|x| has_bin(&mut d, x)), [false, false, true], "the selected bins go with it");
}

/// A bin clicked alone in Footage (opened in place, in `view`), with a clip `kept` in it, then
/// `fill` fills the selection with clips (it returns them) and `clear` runs: only those clips go.
/// The bin is no longer selected and stays, with its clip (#4382 review: `selected_bin` is
/// cleared once anything fills the selection).
fn bin_left_out_once_the_selection_fills(view: &str, fill: impl FnOnce(&mut Driver, &[(u64, [f32; 4])]) -> Vec<u64>, clear: impl FnOnce(&mut Driver)) {
    let mut d = project_driver();
    let (footage, items) = d.footage();
    let bin = d.exec("file.newBin", json!({"name": "Keep me", "parent": footage}))["bin"].as_u64().unwrap();
    let kept = items[0];
    d.exec("project.moveToBin", json!({"items": [kept], "bin": bin}));
    let rows = footage_in(&mut d, view);
    d.wait_for(&format!("project.bin.{bin}"));
    d.click(&format!("project.bin.{bin}"));
    wait_marked(&mut d, &[bin], &[true]);
    let filled = fill(&mut d, &rows);
    d.wait_until("the bin no longer drawn selected", |d| marked(d, &[bin]) == [false]);
    assert_eq!(selection(&mut d), sorted(filled.clone()), "the clips alone are selected");
    assert_eq!(d.app().ui.project_panel.selected_bin, None);
    clear(&mut d);
    d.wait_until("the clips cleared", |d| filled.iter().all(|i| d.app().session.project.item(ItemId(*i)).is_none()));
    assert!(has_bin(&mut d, bin), "the bin clicked before stays");
    assert!(d.app().session.project.item(ItemId(kept)).is_some(), "and the clip in it");
}

/// Draw a marquee from the empty space under the last card (Icon view) to that card's middle; returns its item.
fn marquee_last_card(d: &mut Driver, rows: &[(u64, [f32; 4])], shift: bool) -> u64 {
    let (item, card) = *rows.last().expect("a card");
    let footer = d.rect("project.iconSize")[1];
    let (x, middle) = centre(card);
    let from = (x, (card[1] + card[3] + footer) / 2.0);
    assert!(from.1 > card[1] + card[3] + 10.0 && from.1 < footer - 10.0, "empty space under the cards: {card:?}, footer at {footer}");
    marquee(d, from, (x, middle), shift);
    item
}

#[test]
fn an_item_click_after_a_bin_click_leaves_the_bin_out_of_delete() {
    bin_left_out_once_the_selection_fills(
        "list",
        |d, rows| {
            d.click(&format!("project.item.{}", rows[0].0));
            vec![rows[0].0]
        },
        |d| d.key("Delete"),
    );
}

#[test]
fn a_marquee_after_a_bin_click_leaves_the_bin_out_of_clear() {
    bin_left_out_once_the_selection_fills("icon", |d, rows| vec![marquee_last_card(d, rows, false)], |d| d.click("project.button.project.delete"));
}

/// Select the first clip through the control channel; returns it.
fn select_first(d: &mut Driver, rows: &[(u64, [f32; 4])]) -> Vec<u64> {
    d.exec("project.select", json!({"items": [rows[0].0]}));
    vec![rows[0].0]
}

#[test]
fn project_select_after_a_bin_click_leaves_the_bin_out_of_clear() {
    bin_left_out_once_the_selection_fills("list", select_first, |d| d.click("project.button.project.delete"));
}

/// The list keeps the bin clicked last as the row its keys act on: Delete still takes the selection, not that bin.
#[test]
fn project_select_after_a_bin_click_leaves_the_bin_out_of_delete() {
    bin_left_out_once_the_selection_fills("list", select_first, |d| d.key("Delete"));
}

/// A Shift-marquee adds to a bin clicked alone, as a Shift-click does: Delete then takes the bin,
/// its clip and the clip the marquee touched.
#[test]
fn a_shift_marquee_adds_to_a_bin_clicked_alone() {
    let mut d = project_driver();
    let (footage, items) = d.footage();
    let bin = d.exec("file.newBin", json!({"name": "Zz box", "parent": footage}))["bin"].as_u64().unwrap();
    let inside = items[0];
    d.exec("project.moveToBin", json!({"items": [inside], "bin": bin}));
    let rows = footage_in(&mut d, "icon");
    d.wait_for(&format!("project.bin.{bin}"));
    d.click(&format!("project.bin.{bin}"));
    wait_marked(&mut d, &[bin], &[true]);
    let last = marquee_last_card(&mut d, &rows, true);
    d.wait_until("the marquee to add the clip", |d| selection(d).contains(&last));
    assert_eq!(selection(&mut d), sorted(vec![bin, last]), "the bin stays selected beside the clip");
    wait_marked(&mut d, &[bin], &[true]);
    d.key("Delete");
    d.wait_until("Delete to remove the bin", |d| !has_bin(d, bin));
    for i in [inside, last] {
        assert!(d.app().session.project.item(ItemId(i)).is_none(), "{i} cleared");
    }
}

/// #4382 review: a bin clicked alone, then Select All, then Clear from a selected item's menu
/// clears only the selected items: the bin clicked before Select All, and what is in it, stay.
#[test]
fn select_all_after_a_bin_click_keeps_the_bin_out_of_clear() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let bin = d.exec("file.newBin", json!({"name": "Keep me"}))["bin"].as_u64().unwrap();
    let kept = d.footage().1[0];
    d.exec("project.moveToBin", json!({"items": [kept], "bin": bin}));
    // Footage twirled open, so Select All has its clips to select; "Keep me" stays closed
    let (footage, _) = twirl_footage_open(&mut d);
    d.click(&format!("project.bin.{bin}"));
    wait_marked(&mut d, &[bin], &[true]);
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(bin));
    d.key("Cmd+A");
    d.wait_until("Select All", |d| !d.app().session.state.project_selection.is_empty());
    let sel = d.app().session.state.project_selection.clone();
    assert!(![bin, footage, kept].iter().any(|i| sel.contains(&ItemId(*i))), "Select All selects the shown items only: {sel:?}");
    let bins0 = d.app().session.project.root.children.iter().filter(|e| matches!(e, BinEntry::Bin(_))).count();
    menu_clear(&mut d, &format!("project.item.{}", sel[0].0), "project.itemMenu.clear");
    d.wait_until("Clear", |d| d.app().session.project.item(sel[0]).is_none_or(|it| it.as_media().is_some_and(|m| m.offline)));
    let p = d.app().session.project.clone();
    assert!(p.root.find_bin(filmcraft_project::BinId(bin)).is_some(), "the bin stays");
    assert!(p.item(ItemId(kept)).is_some(), "and the clip in it");
    assert_eq!(p.root.children.iter().filter(|e| matches!(e, BinEntry::Bin(_))).count(), bins0, "no bin removed");
    for i in &sel {
        assert!(p.item(*i).is_none_or(|it| it.as_media().is_some_and(|m| m.offline)), "selected item {i:?} cleared");
    }
    assert_eq!(d.app().ui.project_panel.selected_bin, None, "the bin clicked alone is no longer selected");
    assert_eq!(marked(&d, &[bin]), [false], "nor drawn selected");
}

/// A plain click on a bin of a multi-selection selects it alone and leaves it closed; its triangle
/// then twirls it open and leaves it selected.
#[test]
fn a_plain_click_on_a_multi_selected_bin_selects_it_alone_then_its_triangle_twirls_it() {
    let (mut d, [a, b, c]) = three_bins("list");
    d.click(&format!("project.bin.{a}"));
    click_with(&mut d, &format!("project.bin.{b}"), json!({"command": true}));
    wait_marked(&mut d, &[a, b, c], &[true, true, false]);
    d.click(&format!("project.bin.{a}"));
    wait_marked(&mut d, &[a, b, c], &[true, false, false]);
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(a), "A alone");
    assert!(selection(&mut d).is_empty());
    assert_ne!(bin_expanded(&d, a), Some(true), "the click that narrows the selection does not twirl A open");
    twirl(&mut d, a);
    d.wait_until("the triangle to twirl A open", |d| bin_expanded(d, a) == Some(true));
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(a), "A stays selected alone");
}

/// Bins selected together leave the selection when the panel goes to another bin, as a bin selected alone does:
/// Delete never takes bins the panel no longer shows. The clip selected beside them stays selected.
#[test]
fn opening_a_bin_deselects_the_bins_selected_before() {
    let (mut d, [_, _, c], clip) = menu_setup(true);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": c, "how": "inPlace"}}));
    d.frames(2);
    assert_eq!(selection(&mut d), vec![clip]);
    assert_eq!(d.app().ui.project_panel.selected_bin, None);
}

/// Double-click a point as a person does: a pause, then two clicks 1/60 s apart (needs a driver
/// from `project_driver_at(1.0 / 60.0)`).
fn double_click_at(d: &mut Driver, at: egui::Pos2) {
    let push = |d: &mut Driver, e: egui::Event| d.harness.input_mut().events.push(e);
    // a pause first, as a person makes: clicks closer together continue the last gesture
    // (a triple click) instead of starting a double-click
    d.frames(60);
    push(d, egui::Event::PointerMoved(at));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            push(d, egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
            d.frames(1);
        }
    }
    d.frames(3);
}

/// After a multi-select, a double-click on one of the bins opens it (in place, the default) and
/// does not twirl it.
#[test]
fn double_clicking_a_bin_after_a_multi_select_opens_it() {
    let (mut d, [a, b, c]) = three_bins_at("list", 1.0 / 60.0);
    assert_eq!(d.app().session.prefs.general.bins_double_click, "openInPlace");
    d.click(&format!("project.bin.{a}"));
    click_with(&mut d, &format!("project.bin.{b}"), json!({"command": true}));
    wait_marked(&mut d, &[a, b, c], &[true, true, false]);
    // past the Name column, where a double-click renames
    let r = d.rect(&format!("project.bin.{a}"));
    double_click_at(&mut d, egui::pos2(r[0] + r[2] * 0.75, r[1] + r[3] / 2.0));
    let key = ProjectKey::Bin(a);
    d.wait_until("the double-click to open A", |d| d.app().ui.project_panel.main.shown == Some(key));
    assert!(!d.app().ui.project_panel.main.expanded.is_open(&key), "the double-click does not twirl A");
}

/// Freeform shows no bins: Shift-clicks there after a bin click select the cards clicked (its cards
/// have no order a range could follow, so Shift adds), and never the bin.
#[test]
fn shift_click_in_freeform_after_a_bin_click_leaves_the_bin_out() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (footage, items) = d.footage();
    d.wait_for(&format!("project.bin.{footage}"));
    d.click(&format!("project.bin.{footage}"));
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(footage));
    footage_in(&mut d, "freeform");
    assert!(d.ids("project.bin.").is_empty(), "Freeform draws no bin");
    click_with(&mut d, &format!("project.item.{}", items[0]), json!({"shift": true}));
    d.wait_until("the Shift-click", |d| !selection(d).is_empty());
    assert_eq!(selection(&mut d), vec![items[0]], "only the card clicked");
    click_with(&mut d, &format!("project.item.{}", items[2]), json!({"shift": true}));
    d.wait_until("the second Shift-click", |d| selection(d).contains(&items[2]));
    assert_eq!(selection(&mut d), sorted(vec![items[0], items[2]]), "the card joins the one before");
    assert_eq!(d.app().ui.project_panel.selected_bin, None);
}

/// A search hides Icon view's bin cards: a Shift-click on a clip after a bin click leaves the bin
/// out, and a Shift-click after a plain click selects the range from that clip.
#[test]
fn shift_click_in_a_searched_icon_view_after_a_bin_click_leaves_the_bin_out() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "icon"}));
    let (footage, _) = d.footage();
    d.wait_for(&format!("project.bin.{footage}"));
    d.click(&format!("project.bin.{footage}"));
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(footage));
    d.click("project.search");
    d.ok("ui.type", json!({"text": ".mp4"}));
    d.wait_until("the search to hide the bin cards", |d| !d.has(&format!("project.bin.{footage}")));
    // the clips found, in the order shown
    let mut cards: Vec<(u64, [f32; 4])> = d
        .ids("project.item.")
        .iter()
        .filter(|id| id.matches('.').count() == 2)
        .map(|id| (id.rsplit('.').next().and_then(|n| n.parse().ok()).unwrap(), d.rect(id)))
        .collect();
    cards.sort_by(|a, b| (a.1[1], a.1[0]).partial_cmp(&(b.1[1], b.1[0])).unwrap());
    assert!(cards.len() >= 3, "the search finds the .mp4 clips: {cards:?}");
    let (first, third) = (cards[0].0, cards[2].0);
    click_with(&mut d, &format!("project.item.{first}"), json!({"shift": true}));
    d.wait_until("the Shift-click", |d| selection(d).contains(&first));
    assert!(!selection(&mut d).contains(&footage), "the hidden bin is not selected");
    assert_eq!(d.app().ui.project_panel.selected_bin, None);
    d.click(&format!("project.item.{first}"));
    d.wait_until("the plain click", |d| selection(d) == [first]);
    click_with(&mut d, &format!("project.item.{third}"), json!({"shift": true}));
    d.wait_until("the second Shift-click", |d| selection(d).contains(&third));
    assert_eq!(selection(&mut d), sorted(cards[..3].iter().map(|c| c.0).collect()), "the range from that clip, as shown");
}

// ------------------------------------------------------------------------------------ Media Browser

fn media_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("fc-mb-ui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Selects")).unwrap();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9600], 2, 48_000);
    for n in ["a-interview.wav", "b-roll.wav"] {
        std::fs::write(dir.join(n), &wav).unwrap();
    }
    std::fs::write(dir.join("Selects").join("pick.wav"), &wav).unwrap();
    std::fs::write(dir.join("readme.txt"), b"not media").unwrap();
    dir
}

fn scripted_driver(session: Session) -> (Driver, std::sync::Arc<craft::host::ScriptedFiles>) {
    use std::sync::Arc;
    let files = Arc::new(craft::host::ScriptedFiles::held());
    let mut services = filmcraft_ui_egui::framework::HostServices::headless();
    services.files = files.clone();
    let (tx, rx) = channel();
    let app = FilmcraftApp::new(session, &egui::Context::default()).with_control(rx);
    let harness = builder().with_step_dt(1.0 / 60.0).build_eframe(move |cc| {
        filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
        app
    });
    let mut d = Driver { harness, tx };
    d.frames(4);
    (d, files)
}

#[test]
fn file_dialog_import_uses_shown_bin_unless_explicit() {
    use craft::host::{Files, PickKind, Picked};
    let dir = media_dir("import-bin");
    let (mut d, files) = scripted_driver(Session::default());
    let parent = d.exec("file.newBin", json!({"name": "Footage"}))["bin"].as_u64().unwrap();
    let child = d.exec("file.newBin", json!({"name": "Selects", "parent": parent}))["bin"].as_u64().unwrap();
    let root = d.app().session.project.root.id.0;
    let cases =
        [(None, json!({}), root), (Some(child), json!({}), child), (Some(child), json!({"bin": null}), root), (Some(parent), json!({"bin": child}), child)];
    for (index, (shown, params, expected)) in cases.into_iter().enumerate() {
        if let Some(bin) = shown {
            d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
        }
        let path = dir.join(format!("case-{index}.wav"));
        std::fs::copy(dir.join("a-interview.wav"), &path).unwrap();
        let before: Vec<_> = d.app().session.project.items.keys().copied().collect();
        let requests = files.requests().len();
        d.ok("ui.menu.invoke", json!({"id": "file.import", "params": params}));
        d.wait_until("import picker", |_| files.requests().len() > requests);
        let request = files.requests().last().cloned().unwrap();
        assert_eq!(request.kind, PickKind::OpenMany);
        assert_eq!(request.purpose, "import");
        files.answer_next(Picked::Paths(vec![path])).unwrap();
        d.wait_until("imported item", |d| d.app().session.project.items.len() > before.len());
        let item = *d.app().session.project.items.keys().find(|item| !before.contains(item)).unwrap();
        let bin = d.app().session.project.root.find_bin(filmcraft_project::BinId(expected)).unwrap();
        assert!(bin.children.contains(&BinEntry::Item(item)), "expected bin {expected}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn choosing_a_project_in_the_import_dialog_adds_its_sequence_to_the_current_bin() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Reusable.fcproj");
    let mut source = Session::default();
    source.execute("file.newSequence", json!({"name":"Reusable cut"})).unwrap();
    source.execute("file.saveAs", json!({"path":path})).unwrap();

    // the port's picker is the framework's file service: answer File ▸ Import's request with the project
    use craft::host::{Files, Picked};
    let (mut d, files) = scripted_driver(Session::default());
    let bin = d.exec("file.newBin", json!({"name":"Selects"}))["bin"].as_u64().unwrap();
    let name = d.app().session.project.name.clone();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let requests = files.requests().len();
    d.ok("ui.menu.invoke", json!({"id": "file.import", "params": {}}));
    d.wait_until("import picker", |_| files.requests().len() > requests);
    let request = files.requests().last().cloned().unwrap();
    assert!(request.filters.iter().any(|filter| filter.extensions.iter().any(|ext| ext == "fcproj")), "the import picker offers projects");
    files.answer_next(Picked::Paths(vec![path])).unwrap();
    d.wait_until("imported sequence", |d| d.app().session.project.sequences().any(|sequence| sequence.name == "Reusable cut"));
    let app = d.app();
    let sequence = app.session.project.sequences().find(|sequence| sequence.name == "Reusable cut").unwrap().id;
    assert_eq!(app.session.project.root.parent_of(sequence).unwrap().0, bin);
    assert_eq!(app.session.project.name, name);
    assert!(app.session.path.is_none());
}

#[test]
fn media_browser_project_menu_imports_into_the_shown_project_bin() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Reusable.fcproj");
    let mut source = Session::default();
    source.execute("file.newSequence", json!({"name":"Reusable cut"})).unwrap();
    source.execute("file.saveAs", json!({"path":path})).unwrap();
    let mut d = Driver::with(Session::default());
    let bin = d.exec("file.newBin", json!({"name":"Selects"}))["bin"].as_u64().unwrap();
    // the port drives the Project panel through its commands (`ui.set {projectPanel}` is retired)
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.ok("ui.panel.show", json!({"panel":"MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path":dir.path()}));
    d.wait_for("mediaBrowser.entry.Reusable.fcproj");
    d.click("mediaBrowser.entry.Reusable.fcproj");
    d.click("panel.menu.MediaBrowser");
    d.frames(4);
    d.click("mediaBrowser.menu.import");
    let project = &d.app().session.project;
    let sequence = project.sequences().find(|sequence| sequence.name == "Reusable cut").unwrap();
    assert_eq!(project.root.parent_of(sequence.id).unwrap().0, bin);
}

#[test]
fn dragging_a_project_file_from_the_media_browser_leaves_the_project_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Reusable.fcproj");
    let mut source = Session::default();
    source.execute("file.newSequence", json!({"name":"Reusable cut"})).unwrap();
    source.execute("file.saveAs", json!({"path":path})).unwrap();
    let mut d = Driver::with(demo_session());
    d.ok("ui.set", json!({"workspace":"Editing"}));
    d.ok("ui.panel.show", json!({"panel":"MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path":dir.path()}));
    d.wait_for("mediaBrowser.entry.Reusable.fcproj");
    let before = d.app().session.project.items.len();
    let entry = d.rect("mediaBrowser.entry.Reusable.fcproj");
    let timeline = d.rect("panel.Timeline");
    d.ok(
        "ui.drag",
        json!({
            "from":{"x":entry[0] + 40.0,"y":entry[1] + entry[3] / 2.0},
            "to":{"x":timeline[0] + timeline[2] * 0.6,"y":timeline[1] + timeline[3] * 0.75},
            "steps":20
        }),
    );
    d.frames(6);
    assert_eq!(d.app().session.project.items.len(), before);
}

#[test]
fn media_browser_navigation_import_and_columns() {
    let dir = media_dir("nav");
    let d0 = dir.to_string_lossy().to_string();
    let mut d = Driver::with(crate::support::in_browser_dir(Session::default(), &dir));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.exec("mediaBrowser.navigate", json!({"path": d0}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.a-interview.wav");
    assert!(d.has("mediaBrowser.entry.Selects") && !d.has("mediaBrowser.entry.readme.txt"));
    for id in [
        "mediaBrowser.back",
        "mediaBrowser.forward",
        "mediaBrowser.up",
        "mediaBrowser.path",
        "mediaBrowser.fileTypes",
        "mediaBrowser.ingest",
        "mediaBrowser.importAsImageSequence",
        "mediaBrowser.tree.localDrives",
    ] {
        assert!(d.has(id), "{id}");
    }
    // double-click a folder, then Back / Forward
    // type a directory into the path field
    d.click("mediaBrowser.path");
    d.key("Cmd+A");
    d.ok("ui.type", json!({"text": format!("{d0}/Selects")}));
    d.key("Enter");
    d.wait_for("mediaBrowser.entry.pick.wav");
    d.click("mediaBrowser.back");
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    d.click("mediaBrowser.forward");
    d.wait_for("mediaBrowser.entry.pick.wav");
    d.click("mediaBrowser.up");
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    // Favorites and Recent Directories in the tree
    d.click("panel.menu.MediaBrowser");
    d.click("mediaBrowser.menu.favorite");
    assert_eq!(d.app().session.prefs.media_browser.favorites, std::slice::from_ref(&d0));
    d.frames(2);
    let fav_name = dir.file_name().unwrap().to_string_lossy().to_string();
    assert!(d.has(&format!("mediaBrowser.tree.favorites.{fav_name}")));
    assert!(d.has("mediaBrowser.tree.recent"));
    // select two files and Import from the panel menu
    d.click("mediaBrowser.entry.a-interview.wav");
    // a click with modifiers goes to a point: the entry's middle
    let r = d.rect("mediaBrowser.entry.b-roll.wav");
    d.ok("ui.click", json!({"x": r[0] + r[2] / 2.0, "y": r[1] + r[3] / 2.0, "command": true}));
    d.frames(2);
    assert_eq!(d.app().session.browser.selection.len(), 2);
    // two files selected of the three rows: the Selects folder counts too
    assert!(d.label("mediaBrowser.count").starts_with("2 of 3"));
    d.snapshot("media-browser-list", Some("panel.MediaBrowser"));
    d.click("panel.menu.MediaBrowser");
    d.frames(4);
    d.click("mediaBrowser.menu.import");
    assert_eq!(d.app().session.project.items.len(), 2);
    // Shift+O opens the selection in the Source monitor (already imported: no duplicate)
    d.click("mediaBrowser.entry.b-roll.wav");
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.key("Shift+O");
    assert!(d.app().session.state.source_item.is_some());
    assert_eq!(d.app().session.project.items.len(), 2);
    // opening a clip in Source shows Source, so the Media Browser is no longer maximized (#3669)
    assert_ne!(d.app().ui.keys.maximized, Some(filmcraft_ui_egui::dock::PanelKind::MediaBrowser));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(2);
    // Edit Columns…
    d.click("panel.menu.MediaBrowser");
    d.click("mediaBrowser.menu.editColumns");
    d.click("mediaBrowser.columns.Audio Info");
    d.click("mediaBrowser.columns.ok");
    assert!(d.app().session.prefs.media_browser.columns.contains(&"Audio Info".to_string()));
    d.frames(6);
    assert!(d.has("mediaBrowser.header.Audio Info"));
    // thumbnails view and the file-type filter
    d.click("mediaBrowser.view.thumbnails");
    assert_eq!(d.app().session.prefs.media_browser.view, "thumbnails");
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    d.snapshot("media-browser-thumbnails", Some("panel.MediaBrowser"));
    d.exec("mediaBrowser.settings", json!({"fileTypes": "image", "view": "list"}));
    d.frames(3);
    assert!(!d.has("mediaBrowser.entry.b-roll.wav") && d.has("mediaBrowser.entry.Selects"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Media Browser opened on `folder` (whose `last` file shows once it is listed): its count line's numbers, and its
/// words with the numbers taken out.
fn media_browser_count_in(d: &mut Driver, folder: &std::path::Path, last: &str) -> (Vec<usize>, String) {
    d.exec("mediaBrowser.navigate", json!({"path": folder.to_string_lossy()}));
    d.frames(3);
    d.wait_for(&format!("mediaBrowser.entry.{last}"));
    let label = d.label("mediaBrowser.count");
    let numbers = label.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    (numbers, label.chars().filter(|c| !c.is_ascii_digit()).collect())
}

/// One listed file is counted in the singular: the words of the count line for one file differ from those for two.
#[test]
fn media_browser_count_of_one_file_is_singular() {
    let dir = std::env::temp_dir().join(format!("fc-mb-ui-singular-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (one, two) = (dir.join("One"), dir.join("Two"));
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9600], 2, 48_000);
    for (folder, names) in [(&one, &["a-take.wav"][..]), (&two, &["a-take.wav", "b-take.wav"][..])] {
        std::fs::create_dir_all(folder).unwrap();
        for name in names {
            std::fs::write(folder.join(name), &wav).unwrap();
        }
    }
    // the count line's words are English, whatever the host's language
    let mut session = Session::default();
    session.prefs.general.interface_language = "en".into();
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    let (single, single_words) = media_browser_count_in(&mut d, &one, "a-take.wav");
    let (double, double_words) = media_browser_count_in(&mut d, &two, "b-take.wav");
    assert_eq!(single, [1], "nothing selected: one file listed");
    assert_eq!(double, [2], "nothing selected: two files listed");
    assert_ne!(single_words, double_words, "one file is not counted as several: {single_words:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A listed folder can be selected, so it is in the total too.
#[test]
fn media_browser_count_includes_folders() {
    let dir = std::env::temp_dir().join(format!("fc-mb-ui-folders-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Selects")).unwrap();
    std::fs::write(dir.join("a-take.wav"), filmcraft_media::wav::write_wav16(&[0.0; 9600], 2, 48_000)).unwrap();
    let mut session = Session::default();
    session.prefs.general.interface_language = "en".into();
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    let (listed, _) = media_browser_count_in(&mut d, &dir, "a-take.wav");
    assert_eq!(listed, [2], "a folder and a file are listed");
    d.click("mediaBrowser.entry.Selects");
    d.frames(3);
    let label = d.label("mediaBrowser.count");
    let selected: Vec<usize> = label.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    assert_eq!(selected, [1, 2], "the selected folder is one of the two: {label:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn media_browser_column_dragged_past_the_header_is_still_saved() {
    let dir = media_dir("resize-out");
    let prefs_path = dir.join("preferences.json");
    let mut session = Session::default();
    session.prefs_path = Some(prefs_path.clone());
    let mut d = Driver::with(crate::support::in_browser_dir(session, &dir));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.to_string_lossy()}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    // the last column's edge, dragged until it (and its handle) is past the header's right end
    let size = d.rect("mediaBrowser.header.Size");
    let (ex, ey) = (size[0] + size[2] - 1.0, size[1] + size[3] / 2.0);
    let before = filmcraft_engine::autosave::Preferences::load(&prefs_path).media_browser.column_widths.get("Size").copied();
    let from = egui::pos2(ex, ey);
    let to = egui::pos2(ex + 800.0, ey);
    let button = egui::PointerButton::Primary;
    let send = |d: &mut Driver, event| {
        d.harness.input_mut().events.push(event);
        d.frames(1);
    };
    send(&mut d, egui::Event::PointerMoved(from));
    send(&mut d, egui::Event::PointerButton { pos: from, button, pressed: true, modifiers: egui::Modifiers::NONE });
    send(&mut d, egui::Event::PointerMoved(from + egui::vec2(20.0, 0.0)));
    send(&mut d, egui::Event::PointerMoved(to));
    let during = filmcraft_engine::autosave::Preferences::load(&prefs_path).media_browser.column_widths.get("Size").copied();
    assert_eq!(during, before, "the width is saved on release");
    send(&mut d, egui::Event::PointerButton { pos: to, button, pressed: false, modifiers: egui::Modifiers::NONE });
    d.frames(3);
    let on_disk = filmcraft_engine::autosave::Preferences::load(&prefs_path).media_browser.column_widths.get("Size").copied();
    assert!(on_disk.is_some_and(|width| width > before.unwrap_or(size[2])), "the wider column is saved: {before:?} → {on_disk:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn media_browser_drag_imports_into_the_project_panel() {
    let dir = media_dir("drag");
    let session = demo_session();
    let mut d = Driver::with(session);
    // the Editing workspace has Project and Media Browser in one group: put the browser beside it
    d.ok("ui.set", json!({"workspace": "Editing"}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.to_string_lossy()}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    let n0 = d.app().session.project.items.len();
    // clips named after the dragged file (a drop inside a long clip also splits that one)
    let timeline_items = |d: &mut Driver| {
        let sequence = d.app().session.active_sequence().unwrap();
        sequence.video_tracks.iter().chain(&sequence.audio_tracks).flat_map(|track| &track.items).filter(|clip| clip.name == "b-roll.wav").count()
    };
    let clips0 = timeline_items(&mut d);
    // Dropping back on the Media Browser imports nothing.
    let e = d.rect("mediaBrowser.entry.b-roll.wav");
    let from = (e[0] + 40.0, e[1] + e[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + 30.0, "y": from.1 + 60.0}}));
    d.frames(6);
    assert_eq!(d.app().session.project.items.len(), n0, "dropped nowhere");
    assert_eq!(timeline_items(&mut d), clips0, "nothing placed on the Timeline");
    // dropped on the Timeline: imported and placed
    let tl = d.rect("panel.Timeline");
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": tl[0] + tl[2] * 0.6, "y": tl[1] + tl[3] * 0.75}, "steps": 20}));
    d.frames(6);
    assert_eq!(d.app().session.project.items.len(), n0 + 1, "kept after a drop on the Timeline");
    assert_eq!(timeline_items(&mut d), clips0 + 1, "one item placed on the Timeline");
    // dropped on a Project bin (here a bin window, as the Project panel shares the browser's group): imported into
    // the bin it shows, and placed nowhere
    let bin = d.exec("file.newBin", json!({"name": "Drops"}))["bin"].as_u64().unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "newWindow"}}));
    d.frames(4);
    let n = d
        .app()
        .ui
        .dock
        .panels()
        .into_iter()
        .copied()
        .find_map(|p| match p {
            filmcraft_ui_egui::dock::PanelKind::Bin(n) => Some(n),
            _ => None,
        })
        .expect("bin window");
    // the window opens through the Project panel's group: show the browser in it again
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.wait_for("mediaBrowser.entry.a-interview.wav");
    let e = d.rect("mediaBrowser.entry.a-interview.wav");
    let from = (e[0] + 40.0, e[1] + e[3] / 2.0);
    // the window's (empty) bin, under its header
    let window = d.rect(&format!("panel.bin.{n}"));
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": window[0] + window[2] / 2.0, "y": window[1] + window[3] * 0.6}, "steps": 20}));
    d.frames(6);
    let imported = d.app().session.project.items.values().find(|item| item.name == "a-interview.wav").map(|item| item.id);
    let imported = imported.expect("a drop on a Project bin imports the file");
    assert_eq!(d.app().session.project.root.parent_of(imported), Some(filmcraft_project::BinId(bin)), "into the bin it shows");
    assert_eq!(timeline_items(&mut d), clips0 + 1, "nothing more placed on the Timeline");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dragging several selected Media Browser files onto the Timeline (#1360) places every one of
/// them, whether it was already in the project or is imported by the drag.
#[test]
fn media_browser_drag_places_every_selected_file() {
    let dir = media_dir("drag-many");
    let session = demo_session();
    let mut d = Driver::with(session);
    d.ok("ui.set", json!({"workspace": "Editing"}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.to_string_lossy()}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    let listed = d.exec("mediaBrowser.list", json!({}));
    let path = |name: &str| listed["entries"].as_array().unwrap().iter().find(|e| e["name"] == json!(name)).unwrap()["path"].clone();
    let (a, b) = (path("a-interview.wav"), path("b-roll.wav"));
    // one file is already in the project, the other is imported by the drag
    d.exec("mediaBrowser.import", json!({"paths": [a]}));
    d.exec("mediaBrowser.select", json!({"paths": [a, b]}));
    d.frames(2);
    let n0 = d.app().session.project.items.len();
    // clips named after each dragged file (a drop inside a long clip also splits that one)
    let placed = |d: &mut Driver, name: &str| {
        d.app().session.active_sequence().map_or(0, |q| q.video_tracks.iter().chain(&q.audio_tracks).flat_map(|t| &t.items).filter(|i| i.name == name).count())
    };
    assert_eq!((placed(&mut d, "a-interview.wav"), placed(&mut d, "b-roll.wav")), (0, 0));
    let e = d.rect("mediaBrowser.entry.b-roll.wav");
    let tl = d.rect("panel.Timeline");
    d.ok("ui.drag", json!({"from": {"x": e[0] + 40.0, "y": e[1] + e[3] / 2.0}, "to": {"x": tl[0] + tl[2] * 0.6, "y": tl[1] + tl[3] * 0.75}, "steps": 20}));
    d.frames(6);
    assert_eq!(d.app().session.project.items.len(), n0 + 1, "only the new file is imported");
    let status = d.app().ui.status.clone();
    assert_eq!((placed(&mut d, "a-interview.wav"), placed(&mut d, "b-roll.wav")), (1, 1), "both files are placed; status: {status}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dragging one of several selected Project items onto the Timeline places all of them, back to
/// back, as one undo step; an item outside the selection goes alone.
#[test]
fn dragging_a_selection_to_the_timeline_places_every_item() {
    let mut d = Driver::demo();
    let (bin, items) = d.footage();
    assert!(items.len() >= 3);
    d.exec("file.newSequence", json!({"name": "Drop", "video": 2, "audio": 2}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let card = |i: u64| format!("project.item.{i}");
    d.wait_for(&card(items[0]));
    let clips = |d: &mut Driver| d.app().session.active_sequence().map(|q| q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>()).unwrap_or(0);
    let steps = d.app().session.history.undo.len();
    let drop = json!({"id": "timeline.tracks", "fx": 0.3, "fy": 0.1});

    // an item that is not selected: one clip
    d.exec("project.select", json!({"items": [items[2]]}));
    d.ok("ui.drag", json!({"from": {"id": card(items[0])}, "to": drop, "steps": 16}));
    d.frames(4);
    assert_eq!(clips(&mut d), 1, "an unselected item goes alone");
    d.exec("edit.undo", json!({}));

    // two of the selection: both, back to back, in one undo step
    d.exec("project.select", json!({"items": [items[0], items[1]]}));
    d.frames(2);
    d.ok("ui.drag", json!({"from": {"id": card(items[0])}, "to": drop, "steps": 16}));
    d.frames(4);
    assert_eq!(clips(&mut d), 2, "the whole selection is placed");
    let mut v1: Vec<(i64, i64)> =
        d.app().session.active_sequence().unwrap().video_tracks.iter().flat_map(|t| t.items.iter()).map(|i| (i.start.0, i.end().0)).collect();
    v1.sort();
    assert_eq!(v1[0].1, v1[1].0, "back to back");
    assert_eq!(d.app().session.history.undo.len(), steps + 1, "the drag is one undo step");
    d.exec("edit.undo", json!({}));
    assert_eq!(clips(&mut d), 0);
}

/// Background activation imports into the shown bin, including while the Timeline has audio.
fn background_activation_imports(audio_on_timeline: bool) {
    use craft::host::{Files, PickKind, Picked};
    let mut session = demo_session();
    if audio_on_timeline {
        let inter: Vec<f32> = (0..48_000).flat_map(|i| [(i as f32 * 0.0576).sin() * 0.5; 2]).collect();
        let bytes: std::sync::Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&inter, 48_000).into();
        let item = filmcraft_engine::commands::import_bytes(&mut session, "/tone.wav", bytes, None).unwrap();
        session.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    }
    let (mut d, files) = scripted_driver(session);
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.exec("project.view.set", json!({"view": "list"}));
    let bin = d.exec("file.newBin", json!({"name": "Imports"}))["bin"].as_u64().unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.frames(3);
    let before: Vec<_> = d.app().session.project.items.keys().copied().collect();
    let timeline_before = d.app().session.active_sequence().unwrap().clone();
    let rect = d.rect("project.list");
    let at = egui::pos2(rect[0] + rect[2] / 2.0, rect[1] + rect[3] * 0.75);
    d.frames(60);
    d.harness.input_mut().events.push(egui::Event::PointerMoved(at));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            d.frames(1);
        }
    }
    d.wait_until("background import picker", |_| !files.requests().is_empty());
    assert_eq!(files.requests()[0].kind, PickKind::OpenMany);
    let dir = media_dir(if audio_on_timeline { "background-audio" } else { "background" });
    files.answer_next(Picked::Paths(vec![dir.join("a-interview.wav")])).unwrap();
    d.wait_until("background import", |d| d.app().session.project.items.len() > before.len());
    let item = *d.app().session.project.items.keys().find(|item| !before.contains(item)).unwrap();
    assert_eq!(d.app().session.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)));
    assert_eq!(*d.app().session.active_sequence().unwrap(), timeline_before, "import does not place the file on the Timeline");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A bin window's own Import, from its background menu or a double-click on its background, imports into the bin the
/// window shows, not the one the Project panel shows.
#[test]
fn a_bin_windows_own_import_goes_to_its_bin() {
    use craft::host::{Files, Picked};
    let dir = media_dir("window-import");
    let (mut d, files) = scripted_driver(demo_session());
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    let bin = d.exec("file.newBin", json!({"name": "Window Bin"}))["bin"].as_u64().unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "newWindow"}}));
    d.frames(4);
    let n = d
        .app()
        .ui
        .dock
        .panels()
        .into_iter()
        .copied()
        .find_map(|p| match p {
            filmcraft_ui_egui::dock::PanelKind::Bin(n) => Some(n),
            _ => None,
        })
        .expect("bin window");
    let panel = d.rect(&format!("panel.bin.{n}"));
    // the window's empty background, under its (empty) view
    let at = egui::pos2(panel[0] + panel[2] / 2.0, panel[1] + panel[3] * 0.6);
    let import = |d: &mut Driver, name: &str, requests: usize| {
        d.wait_until("import picker", |_| files.requests().len() > requests);
        let path = dir.join(name);
        std::fs::copy(dir.join("a-interview.wav"), &path).unwrap();
        let before = d.app().session.project.items.len();
        files.answer_next(Picked::Paths(vec![path])).unwrap();
        d.wait_until("imported item", |d| d.app().session.project.items.len() > before);
        let item = d.app().session.project.items.values().find(|item| item.name == name).map(|item| item.id).expect("imported");
        assert_eq!(d.app().session.project.root.parent_of(item), Some(filmcraft_project::BinId(bin)), "{name} lands in the window's bin");
    };
    // the background menu's Import…
    let requests = files.requests().len();
    d.ok("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}));
    d.frames(2);
    d.click(&format!("projectBin.{n}.backgroundMenu.import"));
    import(&mut d, "from-menu.wav", requests);
    // a double-click on the background
    let requests = files.requests().len();
    d.harness.input_mut().events.push(egui::Event::PointerMoved(at));
    d.frames(1);
    for _ in 0..2 {
        for pressed in [true, false] {
            d.harness.input_mut().events.push(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            d.frames(1);
        }
    }
    import(&mut d, "from-double-click.wav", requests);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_bin_windows_image_sequence_import_keeps_its_destination() {
    use craft::host::{Files, PickKind, Picked};
    use filmcraft_media::MediaKind;
    use filmcraft_project::BinId;

    let dir = tempfile::tempdir().unwrap();
    // Original numbered PNGs generated by the fixture.
    let frames: Vec<_> = (1..=3)
        .map(|n| {
            let path = dir.path().join(format!("plate_{n:03}.png"));
            image::RgbaImage::from_pixel(16, 9, image::Rgba([n * 40, 0, 0, 255])).save(&path).unwrap();
            path
        })
        .collect();
    let (mut d, files) = scripted_driver(demo_session());
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    let bin = BinId(d.exec("file.newBin", json!({"name": "Window Bin"}))["bin"].as_u64().unwrap());
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.0, "how": "newWindow"}}));
    d.frames(4);
    let n = d
        .app()
        .ui
        .dock
        .panels()
        .into_iter()
        .find_map(|panel| match panel {
            filmcraft_ui_egui::dock::PanelKind::Bin(n) => Some(*n),
            _ => None,
        })
        .expect("bin window");
    let panel = d.rect(&format!("panel.bin.{n}"));
    let at = egui::pos2(panel[0] + panel[2] / 2.0, panel[1] + panel[3] * 0.6);
    let pick = |d: &mut Driver, action: &str| {
        let requests = files.requests().len();
        d.ok("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}));
        d.frames(2);
        d.click(&format!("projectBin.{n}.backgroundMenu.{action}"));
        d.wait_until("import picker", |_| files.requests().len() > requests);
        files.requests().last().unwrap().kind
    };

    let before = d.app().session.project.items.len();
    assert_eq!(pick(&mut d, "importImageSequence"), PickKind::Open);
    files.answer_next(Picked::Cancelled).unwrap();
    d.frames(4);
    assert_eq!(d.app().session.project.items.len(), before);

    assert_eq!(pick(&mut d, "import"), PickKind::OpenMany);
    files.answer_next(Picked::Paths(vec![frames[1].clone()])).unwrap();
    d.wait_until("ordinary still imported", |d| d.app().session.project.items.len() > before);
    let project = &d.app().session.project;
    let [BinEntry::Item(still)] = project.root.find_bin(bin).unwrap().children.as_slice() else { panic!("one still in the originating bin") };
    assert_eq!(project.item(*still).unwrap().as_media().unwrap().info.kind, MediaKind::Still);
    assert_eq!(project.items.len(), before + 1);

    assert_eq!(pick(&mut d, "importImageSequence"), PickKind::Open);
    files.answer_next(Picked::Paths(vec![frames[0].clone()])).unwrap();
    d.wait_until("sequence imported", |d| d.app().session.project.items.len() > before + 1);
    let project = &d.app().session.project;
    let [BinEntry::Item(_), BinEntry::Item(sequence)] = project.root.find_bin(bin).unwrap().children.as_slice() else {
        panic!("the still and one sequence in the originating bin")
    };
    let media = project.item(*sequence).unwrap().as_media().unwrap();
    assert_eq!(media.info.kind, MediaKind::ImageSequence);
    assert_eq!(media.info.duration, media.info.frame_rate().tick_of(frames.len() as i64));
    assert_eq!(project.items.len(), before + 2);
}

/// Freeform View Options ▸ Show Durations off takes the durations off the Freeform cards, and only there.
#[test]
fn freeform_show_durations_applies_to_freeform_cards() {
    let mut d = project_driver();
    let (bin, _) = d.footage();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let texts = |d: &mut Driver| -> Vec<String> {
        d.frames(4);
        crate::support::painted_texts(&d.harness).iter().map(|shape| shape.galley.text().to_owned()).collect()
    };
    let timecode = |t: &String| t.contains(':') || t.contains(';');
    let durations = |all: &[String], other: &[String]| all.iter().filter(|t| timecode(t) && !other.contains(t)).count();
    d.exec("project.view.set", json!({"view": "freeform"}));
    let shown = texts(&mut d);
    d.exec("project.freeform.options", json!({"showDurations": false}));
    let hidden = texts(&mut d);
    assert!(durations(&shown, &hidden) > 0, "the cards' durations go: {shown:?} / {hidden:?}");
    // the Icon view keeps its durations
    d.exec("project.view.set", json!({"view": "icon"}));
    let icon = texts(&mut d);
    assert!(durations(&icon, &hidden) > 0, "the Icon view still shows durations: {icon:?}");
}

// ---- marquee selection (#578)

/// The Footage bin open in place in `view`, with its items' rects (row by row, left to right).
fn footage_in(d: &mut Driver, view: &str) -> Vec<(u64, [f32; 4])> {
    let (bin, items) = d.footage();
    d.exec("project.view.set", json!({"view": view}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.wait_for(&format!("project.item.{}", items[0]));
    let mut rects: Vec<(u64, [f32; 4])> = items.iter().map(|i| (*i, d.rect(&format!("project.item.{i}")))).collect();
    rects.sort_by(|a, b| (a.1[1], a.1[0]).partial_cmp(&(b.1[1], b.1[0])).unwrap());
    rects
}

#[test]
fn project_bin_events_reach_their_commands() {
    background_activation_imports(false);
    background_activation_imports(true);
    zoom_commit_and_cancel();
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    d.click("project.view.Icon");
    assert_eq!(d.app().session.prefs.project_panel.view.mode, ViewMode::Icon);
    d.click("project.sortIcons");
    d.click("project.sortIcons.name");
    assert_eq!(d.app().session.prefs.project_panel.view.icon_sort.column, "Name");
    d.click("project.view.List");
    let (bin, footage) = d.footage();
    d.exec("project.select", json!({"items": [footage[0]]}));
    d.frames(2);
    d.click(&format!("project.bin.{bin}"));
    assert_eq!(d.app().ui.project_panel.selected_bin, Some(bin));
    assert!(d.app().session.state.project_selection.is_empty(), "selecting a bin clears the item selection");

    let items = footage_in(&mut d, "list");
    let item = items[0].0;
    let key = format!("project.item.{item}");
    let selected = |d: &Driver| {
        let tree = craft::ui::runtime::windows::WindowHost::of(&d.harness.ctx).access_tree_view(egui::ViewportId::ROOT).expect("project access tree");
        let nodes = tree.find_key(&key);
        assert_eq!(nodes.len(), 1, "one accessible row for {key}");
        tree.selected_of(nodes[0])
    };

    d.exec("project.select", json!({"items": [item]}));
    d.frames(2);
    assert_eq!(selected(&d), Some(true), "the command selection reaches the row");
    d.exec("project.select", json!({"items": []}));
    d.frames(2);
    assert_eq!(selected(&d), Some(false), "clearing the selection clears the row state");

    let saved_view = d.app().session.prefs.project_panel.view.clone();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "newWindow"}}));
    d.frames(3);
    let panel = d
        .app()
        .ui
        .dock
        .panels()
        .into_iter()
        .copied()
        .find_map(|p| match p {
            filmcraft_ui_egui::dock::PanelKind::Bin(n) => Some(n),
            _ => None,
        })
        .expect("bin panel");
    let prefix = format!("projectBin.{panel}");
    d.click(&format!("{prefix}.view.Icon"));
    d.click(&format!("{prefix}.sortIcons"));
    d.click(&format!("{prefix}.sortIcons.name"));
    assert_eq!(d.app().session.prefs.project_panel.view, saved_view, "the bin panel does not change the main panel's preferences");
    d.wait_for(&format!("{prefix}.item.{item}"));
    assert!(!d.has(&format!("{prefix}.list.header.Name")), "the bin panel shows Icon view");
}

fn zoom_commit_and_cancel() {
    let (session, path) = session_saving_prefs("zoom-cancel", true);
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    let cards = footage_in(&mut d, "icon");
    let (card, card_before) = cards.first().copied().expect("a card");
    let card_key = format!("project.item.{card}");
    let before = d.app().session.prefs.project_panel.view.icon_size;
    let disk_before = std::fs::read(&path).ok();
    let r = d.rect("project.iconSize");
    let from = egui::pos2(r[0] + r[2] * 0.3, r[1] + r[3] / 2.0);
    let to = egui::pos2(r[0] + r[2] * 0.9, from.y);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    let send = |d: &mut Driver, events: Vec<egui::Event>| {
        for event in events {
            d.harness.input_mut().events.push(event);
            d.frames(1);
        }
    };
    send(&mut d, vec![egui::Event::PointerMoved(from), button(from, true), egui::Event::PointerMoved(to)]);
    d.frames(2);
    // the held drag previews the zoom: the cards grow before anything is committed
    let held = d.rect(&card_key);
    assert!(held[2] > card_before[2], "the held drag previews a larger card: {card_before:?} -> {held:?}");
    send(
        &mut d,
        vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }, button(to, false)],
    );
    d.frames(3);
    assert_eq!(d.rect(&card_key)[2], card_before[2], "Escape restores the cards' size");
    assert_eq!(d.app().session.prefs.project_panel.view.icon_size, before, "cancel restores the zoom");
    assert_eq!(std::fs::read(&path).ok(), disk_before, "cancel does not write preferences");
    d.ok("ui.drag", json!({"from": {"x": from.x, "y": from.y}, "to": {"x": to.x, "y": to.y}}));
    d.frames(3);
    let committed = d.app().session.prefs.project_panel.view.icon_size;
    assert!(committed > before);
    assert_eq!(saved_prefs(&path).project_panel.view.icon_size, committed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

fn selection(d: &mut Driver) -> Vec<u64> {
    let mut s: Vec<u64> = d.app().session.state.project_selection.iter().map(|i| i.0).collect();
    s.sort_unstable();
    s
}

fn sorted(mut v: Vec<u64>) -> Vec<u64> {
    v.sort_unstable();
    v
}

fn centre(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
}

fn marquee(d: &mut Driver, from: (f32, f32), to: (f32, f32), shift: bool) {
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": to.0, "y": to.1}, "steps": 12, "modifiers": {"shift": shift}}));
    d.frames(3);
}

/// The Project selection can hold a bin beside items (one id space). Dragging the items still
/// places them: the bin is left out instead of failing the whole drop.
#[test]
fn a_bin_in_the_selection_does_not_stop_the_items_being_placed() {
    let mut d = Driver::demo();
    let (bin, items) = d.footage();
    d.exec("file.newSequence", json!({"name": "Drop", "video": 2, "audio": 2}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.wait_for(&format!("project.item.{}", items[0]));
    d.exec("project.select", json!({"items": [items[0], bin, items[1]]}));
    d.frames(2);
    d.ok("ui.drag", json!({"from": {"id": format!("project.item.{}", items[0])}, "to": {"id": "timeline.tracks", "fx": 0.3, "fy": 0.1}, "steps": 16}));
    d.frames(4);
    let clips = d.app().session.active_sequence().map(|q| q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>()).unwrap_or(0);
    assert_eq!(clips, 2, "status: {}", d.app().ui.status);
}

/// Escape during a Media Browser drag (#580) takes the import back, even over the Timeline.
#[test]
fn escape_takes_back_a_media_browser_drag() {
    let dir = media_dir("drag-escape");
    let session = demo_session();
    let mut d = Driver::with(session);
    d.ok("ui.set", json!({"workspace": "Editing"}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.to_string_lossy()}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.b-roll.wav");
    let (n0, before) = (d.app().session.project.items.len(), d.app().session.project.to_json());
    let e = d.rect("mediaBrowser.entry.b-roll.wav");
    let tl = d.rect("panel.Timeline");
    let (from, to) = (egui::pos2(e[0] + 40.0, e[1] + e[3] / 2.0), egui::pos2(tl[0] + tl[2] * 0.6, tl[1] + tl[3] * 0.75));
    let mut send = |e: egui::Event| {
        d.harness.input_mut().events.push(e);
        d.frames(1);
    };
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    send(egui::Event::PointerMoved(from));
    send(button(from, true));
    for k in 1..=20 {
        send(egui::Event::PointerMoved(from.lerp(to, k as f32 / 20.0)));
        if k == 10 {
            send(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
        }
    }
    send(button(to, false));
    d.frames(6);
    assert_eq!(d.app().session.project.items.len(), n0, "the import was taken back");
    assert_eq!(d.app().session.project.to_json(), before, "nothing was placed on the Timeline");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn metadata_columns_keep_distinct_headers_and_sort_targets() {
    let mut d = project_driver();
    let (bin, items) = d.footage();
    d.exec("metadata.set", json!({"item": items[0], "fields": {"metadata:Name": "Camera name", "metadata:scene": "lower", "metadata:Scene": "upper"}}));
    d.exec("project.view.set", json!({"view": "list"}));
    d.exec("project.columns.set", json!({"columns": ["Name", {"name": "metadata:Name", "width": 190}, "Scene", {"name": "metadata:scene", "width": 180}]}));
    d.frames(3);
    d.click(&format!("project.bin.{bin}.toggle"));
    d.frames(3);
    for c in ["Name", "metadata:Name", "Scene", "metadata:scene"] {
        assert!(d.has(&format!("project.list.header.{c}")), "{c}");
    }
    d.click("project.list.header.metadata:scene");
    assert_eq!(d.app().session.prefs.project_panel.view.sort.column, "metadata:scene");
    d.snapshot("project-metadata-identities", Some("panel.Project"));
}

/// A clip dragged onto the New Item button makes a sequence from it, as File ▸ New ▸ Sequence
/// From Clip does (#2855): named after the clip, with its frame size and rate, the clip on the
/// timeline and the sequence open. One of several selected items brings the whole selection.
#[test]
fn dragging_clips_onto_new_item_makes_a_matching_sequence() {
    let mut d = Driver::demo();
    let (bin, items) = d.footage();
    assert!(items.len() >= 3);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let card = |i: u64| format!("project.item.{i}");
    d.wait_for(&card(items[0]));
    let sequences = |d: &mut Driver| d.app().session.project.items.values().filter(|i| matches!(i.kind, filmcraft_project::ItemKind::Sequence(_))).count();
    let clips = |d: &mut Driver| d.app().session.active_sequence().map(|q| q.video_tracks.iter().map(|t| t.items.len()).sum::<usize>()).unwrap_or(0);
    let drop = json!({"id": "project.button.new-item"});
    // footage that differs from a new sequence's defaults, so matching it shows
    if let Some(filmcraft_project::ItemKind::Media(m)) = std::sync::Arc::make_mut(&mut d.app().session.project).item_mut(ItemId(items[0])).map(|i| &mut i.kind)
        && let Some(v) = m.info.video.as_mut()
    {
        (v.width, v.height, v.frame_rate) = (1280, 720, filmcraft_time::FrameRate::FPS_25);
    }
    let def = filmcraft_project::SequenceSettings::default();
    assert_ne!((def.width, def.height, def.frame_rate), (1280, 720, filmcraft_time::FrameRate::FPS_25));
    let n0 = sequences(&mut d);

    // a drop on another footer button, or a Source Monitor drag, makes nothing
    d.ok("ui.drag", json!({"from": {"id": card(items[0])}, "to": {"id": "project.button.file.newBin"}, "steps": 16}));
    d.frames(4);
    assert_eq!(sequences(&mut d), n0, "New Bin is not a drop target");
    d.exec("source.open", json!({"item": items[0]}));
    d.wait_for("source.drag.both");
    d.ok("ui.drag", json!({"from": {"id": "source.drag.both"}, "to": drop, "steps": 16}));
    d.frames(4);
    assert_eq!(sequences(&mut d), n0, "a Source Monitor drag is not taken");

    // an item that is not selected: a sequence of that clip alone
    d.exec("project.select", json!({"items": [items[2]]}));
    let steps = d.app().session.history.undo.len();
    d.ok("ui.drag", json!({"from": {"id": card(items[0])}, "to": drop, "steps": 16}));
    d.frames(4);
    assert_eq!(sequences(&mut d), n0 + 1, "the drop makes one sequence");
    assert!(!d.has("project.newItem.file.newSequence"), "the drop does not open the New Item menu");
    let app = d.app();
    let clip = app.session.project.item(ItemId(items[0])).unwrap().clone();
    let filmcraft_project::ItemKind::Media(m) = &clip.kind else { panic!("footage is media") };
    let v = m.info.video.clone().expect("footage has video");
    let q = app.session.active_sequence().expect("the new sequence is active");
    let seq = app.session.state.active_sequence.unwrap();
    assert_eq!(app.session.project.item(seq).unwrap().name, clip.name, "named after the clip");
    assert_eq!((q.settings.width, q.settings.height, q.settings.frame_rate), (v.width, v.height, v.frame_rate), "the clip's frame size and rate");
    assert_eq!(q.video_tracks[0].items.first().map(|c| c.item), Some(ItemId(items[0])), "the clip is on the timeline");
    assert_eq!(app.session.history.undo.len(), steps + 1, "one undo step");
    assert_eq!(clips(&mut d), 1, "an unselected item goes alone");

    // two of the selection: both, back to back, in one sequence
    d.exec("project.select", json!({"items": [items[0], items[1]]}));
    d.frames(2);
    d.ok("ui.drag", json!({"from": {"id": card(items[1])}, "to": drop, "steps": 16}));
    d.frames(4);
    assert_eq!(sequences(&mut d), n0 + 2);
    assert_eq!(clips(&mut d), 2, "the whole selection is placed");
}

// ---- a dragged size or width is written to preferences.json on release

/// A session that saves its preferences in a fresh temporary directory, and that file's path.
fn session_saving_prefs(tag: &str, demo: bool) -> (Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("fc-prefs-drag-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut session = Session::default();
    if demo {
        session.execute("file.openDemoProject", json!({})).unwrap();
    }
    session.prefs_path = Some(dir.join("preferences.json"));
    (session, dir.join("preferences.json"))
}

fn saved_prefs(path: &std::path::Path) -> filmcraft_engine::autosave::Preferences {
    filmcraft_engine::autosave::Preferences::load(path)
}

#[test]
fn a_dragged_list_column_width_is_written_to_preferences() {
    let (session, path) = session_saving_prefs("column", true);
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    footage_in(&mut d, "list");
    let width = |p: &filmcraft_engine::autosave::Preferences| p.project_panel.view.columns.iter().find(|c| c.name == "Frame Rate").map(|c| c.width);
    let w0 = width(&d.app().session.prefs).unwrap();
    let r = d.rect("project.list.resize.Frame Rate");
    let (cx, cy) = centre(r);
    d.ok("ui.drag", json!({"from": {"x": cx, "y": cy}, "to": {"x": cx + 60.0, "y": cy}}));
    d.frames(3);
    let w1 = width(&d.app().session.prefs).unwrap();
    assert!(w1 > w0 + 30.0, "{w0} → {w1}");
    assert_eq!(width(&saved_prefs(&path)), Some(w1), "preferences.json");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_dragged_icon_size_is_written_to_preferences() {
    let (session, path) = session_saving_prefs("icon-size", true);
    let mut d = Driver::with(session);
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    footage_in(&mut d, "icon");
    let s0 = d.app().session.prefs.project_panel.view.icon_size;
    let r = d.rect("project.iconSize");
    let y = r[1] + r[3] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": r[0] + r[2] * 0.3, "y": y}, "to": {"x": r[0] + r[2] * 0.9, "y": y}}));
    d.frames(3);
    let s1 = d.app().session.prefs.project_panel.view.icon_size;
    assert!(s1 > s0, "{s0} → {s1}");
    assert_eq!(saved_prefs(&path).project_panel.view.icon_size, s1, "preferences.json");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_dragged_media_browser_thumbnail_size_is_written_to_preferences() {
    let dir = media_dir("thumbnail-size");
    let (session, path) = session_saving_prefs("thumbnail-size", false);
    let mut d = Driver::with(crate::support::in_browser_dir(session, &dir));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.to_string_lossy()}));
    d.exec("mediaBrowser.settings", json!({"view": "thumbnails", "thumbnailSize": 100.0}));
    d.wait_for("mediaBrowser.thumbnailSize");
    let s0 = d.app().session.prefs.media_browser.thumbnail_size;
    let r = d.rect("mediaBrowser.thumbnailSize");
    let y = r[1] + r[3] / 2.0;
    d.ok("ui.drag", json!({"from": {"x": r[0] + r[2] * 0.2, "y": y}, "to": {"x": r[0] + r[2] * 0.9, "y": y}}));
    d.frames(3);
    let s1 = d.app().session.prefs.media_browser.thumbnail_size;
    assert!(s1 > s0, "{s0} → {s1}");
    assert_eq!(saved_prefs(&path).media_browser.thumbnail_size, s1, "preferences.json");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// #3774: the footer's Zoom sizes List view's thumbnails and scales the Freeform canvas, not
/// only Icon view's cards. A List without thumbnails has nothing for it to size, so its rows stay.
#[test]
fn zoom_sizes_list_thumbnails_and_the_freeform_canvas() {
    let mut d = project_driver();
    let items: Vec<u64> = footage_in(&mut d, "list").iter().map(|(i, _)| *i).collect();
    let row = |d: &mut Driver| {
        d.frames(3);
        d.rect(&format!("project.item.{}", items[0]))[3]
    };
    // List without thumbnails: the rows do not change
    let plain = row(&mut d);
    d.exec("project.view.set", json!({"iconSize": 300.0}));
    assert_eq!(row(&mut d), plain, "no thumbnails, nothing to size");
    // List with thumbnails: the row follows the thumbnail size
    d.exec("project.view.set", json!({"thumbnails": true, "iconSize": 110.0}));
    let small = row(&mut d);
    d.exec("project.view.set", json!({"iconSize": 300.0}));
    let big = row(&mut d);
    assert!(small > plain && big > small, "rows {plain} / {small} / {big}");
    // the bigger thumbnail does not cover the name or the next column: the Name column widens
    let name = d.rect(&header_key("Name"));
    let next = d.rect(&header_key("Frame Rate"));
    assert!(next[0] >= name[0] + name[2] - 1.0, "Name {name:?}, Frame Rate {next:?}");
    let saved = d.app().session.prefs.project_panel.view.columns.first().map(|c| c.width);
    assert!(saved.is_some_and(|w| w < name[2]), "the saved width is unchanged: {saved:?}");

    // Freeform: a larger zoom increases both card size and spacing.
    d.exec("project.view.set", json!({"iconSize": 110.0}));
    d.exec("project.freeform.move", json!({"items": [items[0]], "x": 40, "y": 40}));
    d.exec("project.freeform.move", json!({"items": [items[1]], "x": 240, "y": 40}));
    d.exec("project.view.set", json!({"view": "freeform"}));
    let card = |d: &mut Driver, i: u64| {
        d.frames(3);
        let (r, c) = (d.rect(&format!("project.item.{i}")), d.rect("project.freeform"));
        (r[0] - c[0], r[2])
    };
    let ((x0, w0), (x1, _)) = (card(&mut d, items[0]), card(&mut d, items[1]));
    d.exec("project.view.set", json!({"iconSize": 220.0}));
    let ((x0z, w0z), (x1z, _)) = (card(&mut d, items[0]), card(&mut d, items[1]));
    assert!(w0z > w0, "card width {w0} → {w0z}");
    assert!(x1z - x0z > x1 - x0, "spacing {} → {}", x1 - x0, x1z - x0z);
    // A drag at that zoom moves the card on the canvas.
    let r = d.rect(&format!("project.item.{}", items[0]));
    let from = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": from.0 + 100.0, "y": from.1}, "steps": 16}));
    d.frames(4);
    let pos = d.app().session.project.item(ItemId(items[0])).unwrap().metadata.get(FREEFORM_POS).cloned().expect("card placed");
    let (x, y, _) = filmcraft_engine::project_panel::parse_pos(&pos).unwrap();
    assert!(x > 40.0 && (y - 40.0).abs() < 3.0, "moved to {x},{y}");
}

/// pj-B3: a Freeform card drag leaves the selection alone, as production's does (only a click selects): held
/// mid-move and after the release the selection is as it was, and the drag moved the card it started on, not the
/// selected one.
#[test]
fn a_freeform_card_drag_moves_the_card_and_keeps_the_selection() {
    let mut d = project_driver();
    let (bin, items) = d.footage();
    d.exec("project.view.set", json!({"view": "freeform"}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.wait_for(&format!("project.item.{}", items[0]));
    d.frames(3);
    d.exec("project.select", json!({"items": [items[1]]}));
    d.frames(2);
    let place = |d: &mut Driver, i: u64| d.app().session.project.item(ItemId(i)).unwrap().metadata.get(FREEFORM_POS).cloned();
    let before = (place(&mut d, items[0]), place(&mut d, items[1]));
    let r = d.rect(&format!("project.item.{}", items[0]));
    let from = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    let to = (from.0 + 120.0, from.1 + 30.0);
    d.ok("ui.drag", json!({"from": {"x": from.0, "y": from.1}, "to": {"x": to.0, "y": to.1}, "steps": 16, "hold": true}));
    d.frames(2);
    let selected = |d: &mut Driver| d.app().session.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>();
    assert_eq!(selected(&mut d), [items[1]], "mid-move the selection is as it was");
    d.ok("ui.release", json!({"x": to.0, "y": to.1}));
    d.frames(4);
    assert_eq!(selected(&mut d), [items[1]], "after the move too");
    let after = (place(&mut d, items[0]), place(&mut d, items[1]));
    assert_ne!(after.0, before.0, "the dragged card moved");
    assert_eq!(after.1, before.1, "the selected card stayed");
}

/// #3774 review: zoomed in, the Freeform commands get the width the cards are drawn at, so
/// Align to Grid keeps the cards in the rows shown instead of an 800-point layout's.
#[test]
fn a_zoomed_freeform_canvas_aligns_the_cards_it_shows() {
    let mut d = project_driver();
    let (bin, items) = d.footage();
    d.exec("project.view.set", json!({"view": "freeform", "iconSize": 396.0}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.wait_for(&format!("project.item.{}", items[0]));
    d.frames(3);
    let canvas = d.rect("project.freeform");
    let z = 396.0 / 110.0;
    // where each card in view is drawn, on the unscaled canvas: the canvas lays out only the cards it shows
    let mut cards = Vec::new();
    let mut shown = Vec::new();
    for i in &items {
        if let Some(r) = d.element_rect(&format!("project.item.{i}")) {
            cards.push(*i);
            shown.push((((r[0] - f64::from(canvas[0])) / z) as f32, ((r[1] - f64::from(canvas[1])) / z) as f32));
        }
    }
    assert!(shown.len() > 1, "the canvas shows several of the cards: {shown:?}");
    assert!(shown.iter().any(|s| s.1 > shown[0].1 + 1.0), "the zoomed canvas wraps the cards into rows: {shown:?}");
    // the canvas menu, on empty canvas to the right of the cards
    let panel = d.rect("panel.Project");
    d.ok("ui.click", json!({"x": panel[0] + panel[2] - 30.0, "y": canvas[1] + 20.0, "button": "right"}));
    d.frames(2);
    d.click("project.canvasMenu.alignToGrid");
    d.frames(2);
    for (i, (sx, sy)) in cards.iter().zip(&shown) {
        let pos = d.app().session.project.item(ItemId(*i)).unwrap().metadata.get(FREEFORM_POS).cloned().expect("aligned");
        let (x, y, _) = filmcraft_engine::project_panel::parse_pos(&pos).unwrap();
        assert!((x - sx).abs() <= 20.0 && (y - sy).abs() <= 20.0, "item {i}: aligned to {x},{y}, shown at {sx},{sy}");
    }
}

/// #3774 review: a card's menu acts on the selected cards of its own bin. A selection that also
/// holds an item of another bin stacks only this bin's cards (laid out at this canvas's width).
#[test]
fn a_card_menu_stacks_only_the_selected_cards_of_its_bin() {
    let mut d = project_driver();
    let (bin, items) = d.footage();
    let project = d.app().session.project.clone();
    let other =
        project.items.values().map(|i| i.id).find(|i| project.root.parent_of(*i).map(|b| b.0) != Some(bin)).map(|i| i.0).expect("an item outside Footage");
    d.exec("project.view.set", json!({"view": "freeform"}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    let card = format!("project.item.{}", items[0]);
    d.wait_for(&card);
    d.exec("project.select", json!({"items": [other, items[0], items[1]]}));
    d.ok("ui.click", json!({"id": card, "button": "right"}));
    d.frames(2);
    d.click("project.cardMenu.stack");
    let stack = |d: &mut Driver, i: u64| d.app().session.project.item(ItemId(i)).unwrap().metadata.get(FREEFORM_STACK).cloned();
    assert!(stack(&mut d, items[0]).is_some() && stack(&mut d, items[1]).is_some(), "this bin's cards are stacked");
    assert_eq!(stack(&mut d, other), None, "the other bin's item is left alone");
}

/// After a saved arrangement and the canvas menu, a reopened project shows its cards in Freeform view: the reopened
/// project's items are laid out (none of them has a saved place), and the view is not left on the old project's.
#[test]
fn a_reopened_project_shows_its_freeform_cards_after_a_saved_arrangement() {
    let mut d = project_driver();
    let open = |d: &mut Driver| {
        d.exec("file.openDemoProject", json!({"force": true}));
        d.exec("file.newBin", json!({"name": "Stems", "parent": 1}));
        d.exec("file.newBin", json!({"name": "Empty"}));
        d.exec("project.moveToBin", json!({"items": [5, 6, 7, 8, 9, 10], "bin": null}));
        d.frames(2);
    };
    open(&mut d);
    d.exec("project.view.set", json!({"view": "freeform"}));
    d.exec("project.freeform.saveArrangement", json!({"name": "Selects"}));
    d.exec("project.view.set", json!({"view": "freeform"}));
    d.wait_for("project.item.5");
    let canvas = d.rect("project.freeform");
    let panel = d.rect("panel.Project");
    d.ok("ui.click", json!({"x": panel[0] + panel[2] - 30.0, "y": canvas[1] + canvas[3] - 20.0, "button": "right"}));
    d.frames(2);
    assert!(d.has("project.canvasMenu.restoreArrangement"), "the canvas menu is open");
    d.key("Escape");
    d.key("Escape");
    d.exec("project.view.set", json!({"view": "list"}));
    d.exec("project.select", json!({"items": []}));
    d.ok("ui.menu.invoke", json!({"id": "window.restoreWorkspace"}));
    d.frames(2);
    assert!(d.app().ui.dock.contains(&filmcraft_ui_egui::dock::PanelKind::Project), "the restored workspace has the Project panel");
    d.call("ui.menu.invoke", json!({"id": "projectPanel.up"}));
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.frames(2);
    open(&mut d);
    // a name only the reopened project has: its card cannot be one the view kept from the first project
    d.exec("clip.rename", json!({"item": 5, "name": "Reopened Card"}));
    d.exec("project.view.set", json!({"view": "freeform"}));
    d.frames(3);
    let shown: Vec<String> = d.ids("project").into_iter().filter(|id| !id.starts_with("project.menu") && !id.starts_with("projectPanel")).take(40).collect();
    assert!(d.has("project.item.5"), "the reopened project's cards show: {shown:?}");
    let label = d.find_element("project.item.5").and_then(|e| e["label"].as_str().map(str::to_owned)).unwrap_or_default();
    assert!(label.starts_with("Reopened Card"), "the card is the reopened project's: {label}");
}

/// #3774 review: Save Arrangement takes the bin of the canvas it was opened on; an unknown bin
/// is refused instead of saving to the root bin.
#[test]
fn save_arrangement_refuses_an_unknown_bin() {
    let mut d = project_driver();
    let (bin, _) = d.footage();
    for bad in [json!(987_654), json!(-1), json!("footage"), json!(1.5)] {
        let r = d.call("ui.menu.invoke", json!({"id": "projectPanel.saveArrangement", "params": {"bin": bad, "width": 400.0}}));
        assert_eq!(r["ok"], json!(false), "bin {bad}: {r}");
        assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(Vec::is_empty), "no dialog for bin {bad}");
    }
    let root = d.app().session.project.root.id.0;
    let saved = d.exec("project.freeform.arrangements", json!({"bin": root}));
    assert_eq!(saved["arrangements"].as_array().map(Vec::len), Some(0), "nothing saved to the root: {saved}");
    // a bin that exists opens the dialog
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.saveArrangement", "params": {"bin": bin, "width": 400.0}}));
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|dialogs| !dialogs.is_empty()));
}

#[test]
fn new_items_land_in_the_bin_the_panel_shows() {
    // #4093: New Item, File > New and the New Sequence and Color Matte dialogs make their item in
    // the open bin, not the project root
    let mut d = project_driver();
    let (bin, _) = d.footage();
    let root = d.app().session.project.root.id;
    let parent = |d: &mut Driver, id: u64| d.app().session.project.root.parent_of(filmcraft_project::ItemId(id));
    let newest = |d: &mut Driver| d.app().session.project.items.keys().map(|i| i.0).max().unwrap();
    let in_root = |d: &mut Driver| d.app().session.project.root.children.len();
    // at the root: still the root
    d.ok("ui.menu.invoke", json!({"id": "file.newBarsAndTone"}));
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(root), "no bin open");
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.frames(3);
    let root_children = in_root(&mut d);
    // the footer's New Item menu
    d.click("project.button.new-item");
    d.wait_for("project.newItem.file.newBlackVideo");
    d.click("project.newItem.file.newBlackVideo");
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(bin)), "New Item > Black Video");
    // File > New
    d.ok("ui.menu.invoke", json!({"id": "file.newAdjustmentLayer"}));
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(bin)), "File > New > Adjustment Layer");
    // the Color Matte dialog
    d.ok("ui.menu.invoke", json!({"id": "file.newColorMatte"}));
    d.click("colorMatte.ok");
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(bin)), "Color Matte dialog");
    // the New Sequence dialog
    d.ok("ui.menu.invoke", json!({"id": "file.newSequence"}));
    d.frames(10);
    d.click("sequenceSettings.ok");
    let id = d.app().session.state.active_sequence.unwrap().0;
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(bin)), "New Sequence dialog");
    assert_eq!(in_root(&mut d), root_children, "nothing new in the root");
}

/// A bin opened in a new window takes key focus onto the window's tab, its first control, and gives it back to the
/// control that had it when the window closes.
#[test]
fn a_bin_opened_in_a_window_takes_key_focus_and_gives_it_back() {
    let mut d = project_driver();
    let (footage, _) = d.footage();
    d.frames(2);
    // a control of the Project panel has key focus
    d.click("project.search");
    let before = d.ok("ui.inspect", json!({}))["keyboardFocus"]["widgetId"].clone();
    assert!(!before.is_null(), "the search field has key focus");
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": footage, "how": "newWindow"}}));
    d.frames(3);
    let panel = d.app().ui.dock.panels().into_iter().copied().find(|p| matches!(p, filmcraft_ui_egui::dock::PanelKind::Bin(_))).expect("floating bin panel");
    assert!(matches!(d.app().ui.dock.place(&panel), Some(craft_behavior::dock::PanelPlace::Floating { .. })));
    let tab = d.find_element(&format!("panel.tab.{}", panel.id())).expect("the window's tab")["widgetId"].clone();
    assert_eq!(d.ok("ui.inspect", json!({}))["keyboardFocus"]["widgetId"], tab, "the window's tab has key focus");
    let focused = d.harness.query_by(|node| node.is_focused()).expect("a focused control").accesskit_node();
    assert_eq!((focused.label().as_deref(), focused.role()), (Some("Bin: Footage"), egui::accesskit::Role::Tab));
    d.ok("ui.panel.close", json!({"panel": panel.id()}));
    d.frames(3);
    assert_eq!(d.ok("ui.inspect", json!({}))["keyboardFocus"]["widgetId"], before, "the search field has key focus again");
}

#[test]
fn new_items_land_in_the_bin_of_the_panel_they_were_made_in() {
    // #4093: a floating bin panel makes its items in its own bin while the Project panel shows
    // another one; an explicit `bin: null` is the root, not the shown bin
    let mut d = project_driver();
    let (footage, _) = d.footage();
    let other = d.exec("file.newBin", json!({"name": "Other"}))["bin"].as_u64().unwrap();
    let root = d.app().session.project.root.id;
    let parent = |d: &mut Driver, id: u64| d.app().session.project.root.parent_of(filmcraft_project::ItemId(id));
    let newest = |d: &mut Driver| d.app().session.project.items.keys().map(|i| i.0).max().unwrap();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": footage, "how": "newWindow"}}));
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": other, "how": "inPlace"}}));
    d.frames(3);
    let panel = d.app().ui.dock.panels().into_iter().copied().find(|p| matches!(p, filmcraft_ui_egui::dock::PanelKind::Bin(_))).expect("floating bin panel");
    assert!(matches!(d.app().ui.dock.place(&panel), Some(craft_behavior::dock::PanelPlace::Floating { .. })));
    let filmcraft_ui_egui::dock::PanelKind::Bin(number) = panel else { unreachable!() };
    let prefix = format!("projectBin.{number}");
    // the floating panel's New Item menu: a generator, then the Color Matte dialog
    d.click(&format!("{prefix}.button.new-item"));
    d.wait_for(&format!("{prefix}.newItem.file.newBlackVideo"));
    d.click(&format!("{prefix}.newItem.file.newBlackVideo"));
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(footage)), "floating panel > New Item > Black Video");
    d.click(&format!("{prefix}.button.new-item"));
    d.wait_for(&format!("{prefix}.newItem.file.newColorMatte"));
    d.click(&format!("{prefix}.newItem.file.newColorMatte"));
    d.click("colorMatte.ok");
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(footage)), "floating panel > New Item > Color Matte");
    // the New Sequence dialog keeps the bin of the panel it was opened from
    d.click(&format!("{prefix}.button.new-item"));
    d.wait_for(&format!("{prefix}.newItem.file.newSequence"));
    d.click(&format!("{prefix}.newItem.file.newSequence"));
    d.frames(10);
    d.click("sequenceSettings.ok");
    let id = d.app().session.state.active_sequence.unwrap().0;
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(footage)), "floating panel > New Item > Sequence");
    // an explicit null is the root even though the main panel shows a bin
    d.ok("ui.menu.invoke", json!({"id": "file.newBarsAndTone", "params": {"bin": null}}));
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(root), "explicit null bin");
    d.ok("ui.menu.invoke", json!({"id": "file.newBarsAndTone"}));
    let id = newest(&mut d);
    assert_eq!(parent(&mut d, id), Some(filmcraft_project::BinId(other)), "no bin: the shown one");
}

/// A bin window belongs to its project: opening another project, even one numbering a bin the same (the demo opened
/// again), closes it rather than showing the new project's bin.
#[test]
fn a_bin_window_closes_when_its_project_is_replaced() {
    let mut d = project_driver();
    let (footage, _) = d.footage();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": footage, "how": "newWindow"}}));
    d.frames(3);
    let bin_panels = |d: &mut Driver| d.app().ui.dock.panels().into_iter().filter(|p| matches!(p, filmcraft_ui_egui::dock::PanelKind::Bin(_))).count();
    assert_eq!(bin_panels(&mut d), 1, "the premise: a bin window");
    d.exec("file.openDemoProject", json!({}));
    assert!(d.app().session.project.root.find_bin(filmcraft_project::BinId(footage)).is_some(), "the premise: the new project numbers a bin the same");
    d.frames(3);
    assert_eq!(bin_panels(&mut d), 0, "the window of the replaced project's bin closed");
}

/// Saved shortcuts to Move Selection and Extend Selection still move the Project selection through the shown items
/// in display order.
#[test]
fn move_and_extend_selection_step_through_the_shown_items() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view": "list"}));
    let (bin, items) = d.footage();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": "inPlace"}}));
    d.wait_for(&format!("project.item.{}", items[0]));
    let shown: Vec<u64> = {
        let mut rects: Vec<(u64, f32)> = items.iter().map(|i| (*i, d.rect(&format!("project.item.{i}"))[1])).collect();
        rects.sort_by(|a, b| a.1.total_cmp(&b.1));
        rects.into_iter().map(|(i, _)| i).collect()
    };
    assert!(shown.len() >= 3, "the premise: three items in Footage");
    let selection = |d: &mut Driver| d.app().session.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>();
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.moveHome"}));
    assert_eq!(selection(&mut d), [shown[0]]);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.moveDown"}));
    assert_eq!(selection(&mut d), [shown[1]]);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.extendDown"}));
    assert_eq!(selection(&mut d), [shown[1], shown[2]]);
    d.ok("ui.menu.invoke", json!({"id": "projectPanel.moveEnd"}));
    assert_eq!(selection(&mut d), [*shown.last().unwrap()]);
}

/// Another project's panel starts at its top with nothing selected, whatever bin of the one before it was shown,
/// selected or open in a tab: its own bins may have the same numbers.
#[test]
fn a_project_opened_over_another_shows_from_its_top() {
    for how in ["inPlace", "newTab"] {
        let mut d = Driver::demo();
        d.ok("ui.panel.show", json!({"panel": "Project"}));
        let (bin, _) = d.footage();
        d.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin, "how": how}}));
        d.app().ui.project_panel.selected_bin = Some(bin);
        d.frames(2);
        assert_eq!(d.app().import_bin().0, bin, "{how}: the panel shows the bin");
        d.exec("file.openDemoProject", json!({"force": true}));
        d.frames(2);
        let root = d.app().session.project.root.id;
        assert!(d.app().session.project.root.find_bin(filmcraft_engine::project::BinId(bin)).is_some(), "the project has a bin with that number");
        assert_eq!(d.app().import_bin(), root, "{how}");
        assert_eq!(d.app().ui.project_panel.selected_bin, None, "{how}: Delete has no bin to delete");
    }
}

#[test]
fn batch_log_fields_from_project_and_clip_menu() {
    let mut d = project_driver();
    d.exec("project.view.set", json!({"view":"list"}));
    let (bin, items) = d.footage();
    d.frames(2);
    twirl(&mut d, bin);
    let (a, b) = (items[0], items[1]);
    d.wait_for(&format!("project.item.{a}"));
    for (id, take) in [(a, "1"), (b, "2")] {
        d.exec("metadata.set", json!({"item":id,"fields":{"Take":take,"Scene":"old"}}));
    }
    d.exec("project.select", json!({"items":[a,b]}));
    d.frames(3);
    d.ok("ui.click", json!({"id":format!("project.item.{b}"),"button":"right"}));
    d.frames(3);
    d.click("project.itemMenu.editMetadata");
    d.frames(3);
    assert!(d.label("editMetadata.Take").contains("mixed"), "{}", d.label("editMetadata.Take"));
    d.click("editMetadata.Scene");
    d.ok("ui.type", json!({"text":"42A"}));
    d.frames(3);
    d.click("editMetadata.ok");
    let value = |d: &mut Driver, id, key: &str| d.app().session.project.item(ItemId(id)).unwrap().metadata.get(key).cloned();
    for (id, take) in [(a, "1"), (b, "2")] {
        assert_eq!(value(&mut d, id, "Scene").as_deref(), Some("42A"));
        assert_eq!(value(&mut d, id, "Take").as_deref(), Some(take));
    }
    d.exec("edit.undo", json!({}));
    for id in [a, b] {
        assert_eq!(value(&mut d, id, "Scene").as_deref(), Some("old"));
    }
    for cancel in [true, false] {
        d.exec("project.select", json!({"items":[a,b]}));
        d.menu("clip.editMetadata");
        d.click("editMetadata.clearTake");
        if cancel {
            d.key("Escape");
        } else {
            d.click("editMetadata.ok");
        }
        for id in [a, b] {
            assert_eq!(value(&mut d, id, "Take").is_some(), cancel);
        }
    }

    // A stale dialog cannot overwrite a newer edit, even when the target still exists.
    d.exec("project.select", json!({"items":[a,b]}));
    d.menu("clip.editMetadata");
    d.click("editMetadata.Scene");
    d.ok("ui.type", json!({"text":"stale"}));
    d.frames(3);
    d.exec("metadata.set", json!({"item":a,"field":"Scene","value":"new"}));
    d.click("editMetadata.ok");
    assert_eq!(value(&mut d, a, "Scene").as_deref(), Some("new"));
    assert_eq!(value(&mut d, b, "Scene").as_deref(), Some("old"));
    d.key("Escape");
}
