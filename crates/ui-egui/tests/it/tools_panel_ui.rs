//! Headless UI tests of the Tools panel's width: the built-in workspaces open it as wide as one column of tools, a
//! workspace saved at the old width takes the new one, and a wider panel fits as many tools in a row as it has room for.

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use craft::behavior::dock::{Node, SplitSize};
use craft::behavior::flow::Axis;
use egui::Rect;
use filmcraft_ui_egui::dock::{Layout, PanelKind};
use serde_json::json;
use std::path::Path;

driver!(Driver);

impl Driver {
    /// The demo project with its preferences (and workspaces) in `data`.
    fn launch(data: &Path) -> Self {
        let mut session = demo_session();
        session.prefs_path = Some(data.join("preferences.json"));
        Self::open(session, with_snapshots(builder()))
    }

    /// Docks the Tools panel `width` points wide at the window's left edge, beside the Timeline.
    fn dock_tools(&mut self, width: f32) {
        let tabs = |panel| Node::tabs(vec![panel], 0);
        self.app().ui.dock =
            Layout::new(Some(Node::split(Axis::X, SplitSize::FixedFirst(width), tabs(PanelKind::Tools), tabs(PanelKind::Timeline))), Vec::new());
        self.frames(4);
    }

    fn rect(&mut self, id: &str) -> Rect {
        let [x, y, w, h] = self.expect_rect(id).map(|v| v as f32);
        Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
    }

    /// The tools' buttons in reading order.
    fn buttons(&mut self) -> Vec<Rect> {
        let ids: Vec<String> = self.ids("tools.").into_iter().filter(|id| id.matches('.').count() == 1).collect();
        let mut buttons: Vec<Rect> = ids.iter().map(|id| self.rect(id)).collect();
        buttons.sort_by(|a, b| (a.top(), a.left()).partial_cmp(&(b.top(), b.left())).unwrap());
        assert!(buttons.len() > 2, "the panel shows its tools: {ids:?}");
        buttons
    }
}

/// In the built-in Editing workspace the panel has no more room after its tools than before them.
#[test]
fn the_tools_panel_opens_as_wide_as_its_tools() {
    let mut d = Driver::demo();
    let (panel, buttons) = (d.rect("panel.Tools"), d.buttons());
    let (before, after) = (buttons[0].left() - panel.left(), panel.right() - buttons[0].right());
    assert!(buttons.iter().all(|b| b.left() == buttons[0].left()), "one column: {buttons:?}");
    assert!((before - after).abs() <= 1.0, "{before} pt before the tools and {after} pt after them: {panel:?}, {buttons:?}");
}

/// At any width of the panel, a tool goes to the next row only when it has no room after the last one in the row
/// above, and every tool lies inside the panel.
#[test]
fn a_tool_wraps_only_when_the_row_above_has_no_room_for_it() {
    let mut d = Driver::demo();
    d.dock_tools(400.0);
    let row = d.buttons();
    assert!(row.iter().all(|b| b.top() == row[0].top()), "a wide panel holds the tools in one row: {row:?}");
    let (pitch, gap) = (row[1].left() - row[0].left(), row[1].left() - row[0].right());
    let whole = row[row.len() - 1].right();
    let mut wrapped = 0;
    // From narrower than the whole row to wide enough for it with padding to spare, then around two columns.
    for width in (0..24).map(|step| whole - 4.0 + step as f32 * 0.5).chain((0..24).map(|step| row[1].right() - 4.0 + step as f32 * 0.5)) {
        d.dock_tools(width);
        let buttons = d.buttons();
        assert!(buttons.iter().all(|b| b.right() <= width), "every tool is inside a panel {width} wide: {buttons:?}");
        let end = buttons.iter().filter(|b| b.top() == buttons[0].top()).map(|b| b.right()).fold(0.0, f32::max);
        if buttons.iter().any(|b| b.top() > buttons[0].top()) {
            wrapped += 1;
            assert!(end + pitch + gap > width, "{width} wide: a tool wrapped though the first row, ending at {end}, has room for it");
        }
    }
    assert!(wrapped > 0, "some of the widths are too narrow for one row");
}

/// The Tools panel's width when the app reopens on the preferences it saved with the panel `width` points wide, after
/// `change` is made to them.
fn reopened_width(name: &str, width: f32, change: impl Fn(&mut serde_json::Value)) -> f32 {
    let data = std::env::temp_dir().join(format!("filmcraft-tools-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let mut d = Driver::launch(&data);
    d.dock_tools(width);
    d.app().remember_layout();
    drop(d);
    let file = data.join("workspaces.json");
    let mut prefs: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    change(&mut prefs);
    std::fs::write(&file, serde_json::to_vec(&prefs).unwrap()).unwrap();
    let mut d = Driver::launch(&data);
    let width = d.rect("panel.Tools").width();
    drop(d);
    let _ = std::fs::remove_dir_all(&data);
    width
}

/// A layout saved before the panel was fitted to its tools reopens fitted, once: a width the user set, or set back to
/// the old one since, is theirs.
#[test]
fn a_layout_saved_at_the_old_tools_width_reopens_fitted() {
    // The built-in width until then was 64 points.
    let before = |prefs: &mut serde_json::Value| {
        assert_eq!(prefs.as_object_mut().unwrap().remove("toolsWidthFitted"), Some(json!(true)));
    };
    let fitted = reopened_width("old", 64.0, before);
    let resized = reopened_width("resized", 90.0, before);
    let chosen = reopened_width("chosen", 64.0, |_| {});
    assert!(fitted < chosen, "the old built-in width is fitted to the tools ({fitted}), one chosen since is kept ({chosen})");
    assert!(resized > chosen, "a panel the user resized keeps its width: {resized}");
}
