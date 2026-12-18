//! Keyboard selection and Open In Source for the Media Browser's selected entry.

use crate::support::{Drive, Launch, builder, driver, in_browser_dir, with_snapshots};
use egui_kittest::kittest::Queryable;
use filmcraft_engine::Session;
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
    let media = dir.path().join("keyboard.wav");
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9_600], 2, 48_000);
    std::fs::write(&media, wav).unwrap();
    let media = media.to_string_lossy().into_owned();

    let mut d = Driver::with(in_browser_dir(Session::default(), dir.path()));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    d.wait_for("mediaBrowser.entry.keyboard.wav");

    let table = d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser");
    table.focus();
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser").is_focused());

    // The first Down can leave the header row. Keep the action itself entirely keyboard-driven.
    for _ in 0..4 {
        if d.app().session.browser.selection.contains(&media) {
            break;
        }
        d.key("ArrowDown");
    }
    assert_eq!(d.app().session.browser.selection.as_slice(), std::slice::from_ref(&media), "the keyboard selects the visible media entry");
    assert!(d.app().session.project.items.is_empty(), "selection alone does not import");

    d.key("Shift+O");
    let item = filmcraft_engine::media_browser::item_for_path(&d.app().session, &media).expect("Open In Source imports the selected media");
    assert_eq!(d.app().session.state.source_item, Some(item), "the keyboard opens the selected media in Source");
    assert_eq!(d.app().session.project.items.len(), 1, "the selected media is imported once");

    d.exec("source.close", json!({}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.ok("ui.set", json!({"focused": "MediaBrowser"}));
    let table = d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser");
    table.focus();
    d.frames(2);
    assert!(d.harness.get_by_role_and_label(egui::Role::Table, "Media Browser").is_focused());
    d.key("Shift+O");
    assert_eq!(d.app().session.state.source_item, Some(item));
    assert_eq!(d.app().session.project.items.len(), 1, "repeating Open In Source reuses the imported item");
}
