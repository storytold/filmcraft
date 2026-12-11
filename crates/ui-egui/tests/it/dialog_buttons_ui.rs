//! The crash-recovery offer: every session in one list, with Discard, Not Now and Recover.

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::support::{Drive, Launch, builder, demo_session, driver};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use serde_json::json;

driver!(Driver);

impl Driver {
    fn new(session: Session) -> Self {
        Self::open(session, builder())
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fc-dialog-buttons-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn demo() -> Session {
    demo_session()
}

/// A session in `data` crashes with unsaved edits and leaves its journal behind.
fn crash_in(data: &Path) {
    let mut crashed = demo();
    let mut cfg = AutosaveConfig::new(data);
    cfg.journal_debounce = Duration::from_millis(20);
    crashed.start_autosave(cfg).unwrap();
    crashed.execute("sequence.addEdit", json!({"seconds": 1.5})).unwrap();
    let t0 = Instant::now();
    loop {
        crashed.poll_persistence();
        if crashed.persistence.as_ref().unwrap().status.journaled_revision == crashed.revision {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out waiting for the journal");
        std::thread::sleep(Duration::from_millis(10));
    }
    crashed.persistence.take().unwrap().simulate_crash();
}

/// The next launch in `data`: the engine's own scan finds the sessions that crashed there.
fn launch_in(data: &Path) -> Session {
    let mut next = Session::default();
    next.start_autosave(AutosaveConfig::new(data)).unwrap();
    next
}

impl Driver {
    fn candidate_ids(&mut self) -> Vec<String> {
        self.app().session.recovery_candidates().iter().map(|candidate| candidate.id.clone()).collect()
    }

    /// The rows of the offer's session list: the radios shown (the Project panel's view switches are hidden).
    fn session_rows(&self) -> usize {
        use egui_kittest::kittest::NodeT as _;
        self.harness.query_all_by_role(Role::RadioButton).filter(|row| !row.accesskit_node().is_hidden()).count()
    }

    /// The open dialogs' `ui.inspect` rows.
    fn dialogs(&mut self) -> Vec<serde_json::Value> {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().cloned().unwrap_or_default()
    }
}

/// The offer lists every crashed session in one dialog: Discard drops the chosen session and lists the rest, Not Now
/// closes the offer and keeps every session, and File ▸ Recover Unsaved Changes lists them again.
#[test]
fn recovery_lists_every_session_and_not_now_keeps_them() {
    let data = temp_dir("list");
    for _ in 0..3 {
        crash_in(&data);
    }
    let mut d = Driver::new(launch_in(&data));
    d.frames(3);
    let ids = d.candidate_ids();
    assert_eq!(ids.len(), 3);
    assert_eq!(d.session_rows(), ids.len(), "one row per session");
    // the chosen row is the one Discard drops; the offer stays open on the others
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "document", "value": ids[1]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "discard"}));
    d.frames(3);
    assert_eq!(d.candidate_ids(), [ids[0].clone(), ids[2].clone()]);
    assert_eq!(d.dialogs().len(), 1, "the offer lists the sessions left");
    assert_eq!(d.session_rows(), 2);
    // Not Now keeps them all
    d.harness.get_by_role_and_label(Role::Button, "Not Now").click();
    d.frames(3);
    assert!(d.dialogs().is_empty());
    assert_eq!(d.candidate_ids().len(), 2);
    // the menu offers them again, and Recover takes the chosen one
    d.menu("file.recover");
    assert_eq!(d.dialogs().len(), 1);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "document", "value": ids[2]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "recover"}));
    d.frames(3);
    assert_eq!(d.candidate_ids(), [ids[0].clone()]);
    assert!(d.dialogs().is_empty(), "Recover closes the offer");
    drop(d);
    let _ = std::fs::remove_dir_all(&data);
}

/// The offer's answer acts on the session chosen in the list as it was offered, even when another command removed an
/// earlier session while the offer was open.
#[test]
fn recovery_discards_the_session_chosen_in_the_offered_list() {
    let data = temp_dir("offered");
    for _ in 0..3 {
        crash_in(&data);
    }
    let mut d = Driver::new(launch_in(&data));
    d.frames(3);
    let ids = d.candidate_ids();
    assert_eq!(ids.len(), 3);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "document", "value": ids[1]}));
    // the first session goes through another path while the offer is open
    d.exec("file.discardRecovery", json!({"id": ids[0]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "discard"}));
    d.frames(3);
    assert_eq!(d.candidate_ids(), [ids[2].clone()], "the chosen session is discarded and the other one kept");
    drop(d);
    let _ = std::fs::remove_dir_all(&data);
}
