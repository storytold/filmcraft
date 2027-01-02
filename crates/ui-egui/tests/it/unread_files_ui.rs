//! The notice that tells which of the user's preset files could not be read whole.

use std::path::Path;

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_engine::autosave::AutosaveConfig;
use serde_json::json;

driver!(Driver);

fn launch(data: &Path) -> Driver {
    let mut session = demo_session();
    session.start_autosave(AutosaveConfig::new(data)).unwrap();
    Driver::open(session, builder())
}

fn notices(d: &mut Driver) -> usize {
    d.ok("ui.elements", json!({"prefix": "unreadFiles.notice"})).as_array().unwrap().len()
}

/// A damaged file is kept in a copy, and the notice tells it at the start that made the copy, not at the next.
#[test]
fn a_damaged_preset_file_is_told_once() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("export-presets.json"), b"{not json").unwrap();
    let mut d = launch(data.path());
    assert!(notices(&mut d) > 0, "the notice is up");
    d.click("unreadFiles.notice.close");
    d.frames(6);
    assert_eq!(notices(&mut d), 0, "closed, it stays away");
    drop(d);
    assert_eq!(std::fs::read(data.path().join("export-presets.json.unreadable")).unwrap(), b"{not json");
    assert_eq!(notices(&mut launch(data.path())), 0);
}
