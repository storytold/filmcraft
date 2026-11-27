//! Crash-recovery offers are processed one session at a time.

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

#[test]
fn recovery_offers_each_session_in_turn_and_discard_all_clears_them() {
    for all in [false, true] {
        let data = temp_dir(if all { "all" } else { "one" });
        crash_in(&data);
        crash_in(&data);
        let mut d = Driver::new(launch_in(&data));
        assert_eq!(d.app().session.recovery_candidates().len(), 2);
        if all {
            d.ok("ui.dialog.set", json!({"dialog": "top", "field": "applyToAll", "value": true}));
        }
        d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "discard"}));
        d.frames(3);
        if all {
            assert!(d.app().session.recovery_candidates().is_empty());
            assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty());
        } else {
            assert_eq!(d.app().session.recovery_candidates().len(), 1);
            assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty());
            d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "recover"}));
            d.frames(3);
            assert!(d.app().session.recovery_candidates().is_empty());
            assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().is_empty());
        }
        drop(d);
        let _ = std::fs::remove_dir_all(&data);
    }
}
