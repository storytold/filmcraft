//! Keyboard selection and Open In Source for the Media Browser's selected entry.

use crate::support::{Drive, Launch, builder, driver, in_browser_dir, with_snapshots};
use egui_kittest::kittest::Queryable;
use filmcraft_engine::Session;
use filmcraft_ui_egui::dock::PanelKind;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn with(session: Session) -> Self {
        Self::open(session, with_snapshots(builder()))
    }

    fn key(&mut self, key: &str) {
        self.ok("ui.key", json!({"key": key}));
        self.frames(2);
    }
}

#[test]
fn media_browser_keyboard_selection_opens_and_imports_once() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.wav");
    let media = dir.path().join("second.wav");
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9_600], 2, 48_000);
    std::fs::write(&first, &wav).unwrap();
    std::fs::write(&media, wav).unwrap();
    let first = first.to_string_lossy().into_owned();
    let media = media.to_string_lossy().into_owned();

    let mut d = Driver::with(in_browser_dir(Session::default(), dir.path()));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.first.wav");
    d.wait_for("mediaBrowser.entry.second.wav");

    d.harness.get_by_role_and_label(egui::Role::List, "Folders").focus();
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::List, "Folders").is_focused(), "the folder collection starts the browser's Tab sequence");
    for _ in 0..4 {
        if d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser").is_focused() {
            break;
        }
        d.key("Tab");
        assert_eq!(d.app().ui.focused, PanelKind::MediaBrowser, "Tab stays in the Media Browser");
    }
    let table_focused = d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser").is_focused();
    assert!(table_focused, "Tab moves from folders to the file table: {}", d.ok("ui.inspect", json!({}))["keyboardFocus"]);

    // The first Down can leave the header row. Establish the first file as the lead,
    // then require another real Down to change the selected path.
    for _ in 0..4 {
        if d.app().session.browser.selection.as_slice() == std::slice::from_ref(&first) {
            break;
        }
        d.key("ArrowDown");
    }
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&first), "the first file is the navigation starting point");
    d.key("ArrowDown");
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&media), "Down changes selection to the second file");
    assert!(d.app().session.project.items.is_empty(), "selection alone does not import");

    d.key("Shift+O");
    let item = filmcraft_engine::media_browser::item_for_path(&d.app().session, &media).expect("Open In Source imports the selected media");
    assert_eq!(d.app().session.state.source_item, Some(item), "the keyboard opens the selected media in Source");
    assert_eq!(d.app().session.project.items.len(), 1, "the selected media is imported once");
    assert!(filmcraft_engine::media_browser::item_for_path(&d.app().session, &first).is_none(), "the first file is not imported");
    d.wait_for("panel.Source");
    assert_eq!(d.app().ui.focused, PanelKind::Source, "the first shortcut brings Source forward");

    // Shift+O has a different job in Source. Establish the command's destination
    // first, then require the keyboard to reach it without reopening the item.
    let source_start = d.app().session.state.source_playhead;
    d.exec("markers.goToOut", json!({"target": "source"}));
    let source_out = d.app().session.state.source_playhead;
    assert!(source_out > source_start, "the fixture has a later Source Out frame");
    d.exec("source.setPlayhead", json!({"time": source_start.0}));
    assert_eq!(d.app().session.state.source_playhead, source_start);
    let program_before = d.app().session.playhead();
    d.key("Shift+O");
    assert_eq!(d.app().session.state.source_playhead, source_out, "Shift+O still goes to Out in Source");
    assert_eq!(d.app().session.playhead(), program_before, "the Source shortcut does not move the program playhead");
    assert_eq!(d.app().session.state.source_item, Some(item));
    assert_eq!(d.app().session.project.items.len(), 1);

    d.click("panel.menu.Source");
    d.wait_for("panel.menu.Source.closeClip");
    d.click("panel.menu.Source.closeClip");
    assert!(d.app().session.state.source_item.is_none(), "the Source menu closed the clip");
    assert_eq!(d.app().ui.focused, PanelKind::Source, "Source still owns the panel shortcut context");
    d.key("Shift+O");
    assert!(d.app().session.state.source_item.is_none(), "the Media Browser shortcut does not reopen the clip from Source");

    d.key("Shift+8");
    d.wait_for("panel.MediaBrowser");
    assert_eq!(d.app().ui.focused, PanelKind::MediaBrowser, "Shift+8 returns to the Media Browser");
    assert!(d.app().ui.keys.maximized.is_none(), "returning from Source restores the normal dock layout");
    // Reopen by the documented chord sequence, without requesting control focus again.
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&media), "the browser keeps the selected file");
    assert!(d.app().session.state.source_item.is_none(), "the repeat shortcut must open a clip in an empty Source monitor");
    d.key("Shift+O");
    d.wait_for("panel.Source");
    assert_eq!(d.app().ui.focused, PanelKind::Source, "reopening brings the Source panel forward again");
    assert_eq!(d.app().session.state.source_item, Some(item));
    assert_eq!(d.app().session.project.items.len(), 1, "repeating Open In Source reuses the imported item");
}

#[test]
fn media_browser_thumbnail_keyboard_selection_opens_only_the_focused_file() {
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("first.wav");
    let chosen = dir.path().join("second.wav");
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9_600], 2, 48_000);
    std::fs::write(&other, wav).unwrap();
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 9_600], 2, 48_000);
    std::fs::write(&chosen, wav).unwrap();
    let other = other.to_string_lossy().into_owned();
    let chosen = chosen.to_string_lossy().into_owned();

    let mut d = Driver::with(in_browser_dir(Session::default(), dir.path()));
    d.exec("mediaBrowser.settings", json!({"view": "thumbnails", "thumbnailSize": 80}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.first.wav");
    d.wait_for("mediaBrowser.entry.second.wav");

    d.harness.get_by_role_and_label(egui::Role::ListBox, "Media Browser").focus();
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::ListBox, "Media Browser").is_focused());
    // Home and End address the first and last tile even when the grid wraps onto another row.
    d.key("End");
    d.key("Home");
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&other), "Home selects the first thumbnail");
    d.key("End");
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&chosen), "End selects the other thumbnail");
    assert!(d.app().session.project.items.is_empty(), "changing the thumbnail selection does not import it");
    assert!(d.app().session.state.source_item.is_none());

    d.key("Shift+O");
    let session = &d.app().session;
    let item = filmcraft_engine::media_browser::item_for_path(session, &chosen).expect("Open In Source imports the selected thumbnail");
    assert_eq!(session.state.source_item, Some(item));
    assert!(filmcraft_engine::media_browser::item_for_path(session, &other).is_none(), "the other thumbnail was not imported");
    assert_eq!(session.project.items.len(), 1);
}
