//! Preferences, auto-save ring and crash recovery through the command interface.

use super::*;
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !f() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn start(s: &mut Session, data: &std::path::Path) {
    let mut cfg = autosave::AutosaveConfig::new(data);
    cfg.journal_debounce = std::time::Duration::from_millis(20);
    s.start_autosave(cfg).unwrap();
}

fn journaled(s: &mut Session) -> u64 {
    s.poll_persistence();
    s.persistence.as_ref().unwrap().status.journaled_revision
}

fn discard_fixture(tag: &str) -> (Session, std::path::PathBuf) {
    let d = temp_dir(tag);
    let mut s = Session::default();
    start(&mut s, &d);
    let candidates = ["first", "second", "third"]
        .into_iter()
        .map(|id| {
            let dir = d.join(id);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("snapshot.fcproj"), b"retained snapshot").unwrap();
            autosave::RecoveryCandidate { id: id.into(), dir, meta: Default::default() }
        })
        .collect();
    s.persistence.as_mut().unwrap().candidates = candidates;
    (s, d)
}

fn block_discard(dir: &std::path::Path) {
    // An ordinary file cannot be removed as a directory, on Windows or Unix.
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::write(dir, b"occupied directory path").unwrap();
}

fn recovery_ids(s: &mut Session) -> Vec<String> {
    s.execute("file.recoveryList", json!({})).unwrap().as_array().unwrap().iter().map(|v| v["id"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn discard_failure_preserves_candidates_and_allows_retry() {
    let (mut s, d) = discard_fixture("discard-first-error");
    block_discard(&d.join("first"));
    assert!(s.execute("file.discardRecovery", json!({"all": true})).is_err());
    assert_eq!(recovery_ids(&mut s), ["first", "second", "third"]);
    assert!(s.is_enabled("file.discardRecovery"));
    assert!(d.join("second/snapshot.fcproj").exists());
    assert!(d.join("third/snapshot.fcproj").exists());
    std::fs::remove_file(d.join("first")).unwrap();
    std::fs::create_dir(d.join("first")).unwrap();
    assert_eq!(s.execute("file.discardRecovery", json!({"all": true})).unwrap()["discarded"], 3);
    assert!(recovery_ids(&mut s).is_empty());
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn discard_failure_keeps_only_not_yet_deleted_candidates() {
    let (mut s, d) = discard_fixture("discard-second-error");
    block_discard(&d.join("second"));
    assert!(s.execute("file.discardRecovery", json!({"all": true})).is_err());
    assert_eq!(recovery_ids(&mut s), ["second", "third"]);
    assert!(!d.join("first").exists());
    assert!(d.join("third/snapshot.fcproj").exists());
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn discard_selected_failure_keeps_unselected_candidates() {
    let (mut s, d) = discard_fixture("discard-selected-error");
    block_discard(&d.join("second"));
    assert!(s.execute("file.discardRecovery", json!({"id": "second"})).is_err());
    assert_eq!(recovery_ids(&mut s), ["first", "second", "third"]);
    assert!(d.join("first/snapshot.fcproj").exists());
    assert!(d.join("third/snapshot.fcproj").exists());
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn discard_default_failure_does_not_select_another_candidate() {
    let (mut s, d) = discard_fixture("discard-default-error");
    block_discard(&d.join("first"));
    let error = s.execute("file.discardRecovery", json!({})).unwrap_err().to_string();
    assert!(error.contains("first"), "{error}");
    assert_eq!(recovery_ids(&mut s), ["first", "second", "third"]);
    assert!(d.join("second/snapshot.fcproj").exists());
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn discard_selection_and_unknown_id_preserve_other_candidates() {
    let (mut s, d) = discard_fixture("discard-selection");
    assert!(s.execute("file.discardRecovery", json!({"id": "unknown"})).is_err());
    assert_eq!(recovery_ids(&mut s), ["first", "second", "third"]);
    assert_eq!(s.execute("file.discardRecovery", json!({"id": "second"})).unwrap()["discarded"], 1);
    assert_eq!(recovery_ids(&mut s), ["first", "third"]);
    assert!(!d.join("second").exists());
    assert_eq!(s.execute("file.discardRecovery", json!({})).unwrap()["discarded"], 1);
    assert_eq!(recovery_ids(&mut s), ["third"]);
    assert!(!d.join("first").exists());
    assert!(d.join("third/snapshot.fcproj").exists());
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn preferences_get_set_and_persist() {
    let d = temp_dir("prefs");
    let mut s = Session::default();
    start(&mut s, &d);
    assert_eq!(s.execute("prefs.get", json!({"key": "autoSave.intervalMinutes"})).unwrap(), json!(5));
    assert_eq!(s.execute("prefs.get", json!({"key": "autoSave.maxVersions"})).unwrap(), json!(20));
    s.execute("prefs.set", json!({"key": "autoSave.intervalMinutes", "value": 12.0})).unwrap();
    s.execute("prefs.set", json!({"values": {"autoSave.maxVersions": 5000, "autoSave.saveCurrentProject": true}})).unwrap();
    assert_eq!(s.prefs.auto_save.interval_minutes, 12);
    assert_eq!(s.prefs.auto_save.max_versions, 1000, "clamped");
    assert!(s.execute("prefs.set", json!({"key": "autoSave.nope", "value": 1})).is_err());
    assert!(s.execute("prefs.set", json!({"key": "autoSave.enabled", "value": "yes"})).is_err());
    let keys = s.execute("prefs.get", json!({})).unwrap()["keys"].clone();
    assert!(keys.as_array().unwrap().iter().any(|k| k == "autoSave.recoveryJournal"));
    s.shutdown();
    let mut t = Session::default();
    start(&mut t, &d);
    assert_eq!(t.prefs.auto_save.interval_minutes, 12);
    assert!(t.prefs.auto_save.save_current_project);
    t.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn crash_recovery_end_to_end() {
    let d = temp_dir("recover");
    let proj = d.join("film.fcproj").to_string_lossy().to_string();
    // Session A: saved project, then unsaved edits, then a crash.
    let mut a = demo();
    start(&mut a, &d);
    a.execute("file.saveAs", json!({"path": proj})).unwrap();
    a.execute("sequence.addEdit", json!({"seconds": 1.5})).unwrap();
    a.execute("sequence.addEdit", json!({"seconds": 2.5})).unwrap();
    let rev = a.revision;
    wait_for("journal", || journaled(&mut a) == rev);
    let st = a.execute("file.autoSaveStatus", json!({})).unwrap();
    assert!(st["status"]["lastBytes"].as_u64().unwrap() > 1000, "{st}");
    let edited = (*a.project).clone();
    // Session B starts while A is alive: A's journal is not stale.
    let mut b = Session::default();
    start(&mut b, &d);
    assert!(b.recovery_candidates().is_empty(), "a live session's journal is never offered");
    b.shutdown();
    a.persistence.take().unwrap().simulate_crash();

    // Session C: next launch.
    let mut c = Session::default();
    start(&mut c, &d);
    assert_eq!(c.recovery_candidates().len(), 1);
    let list = c.execute("file.recoveryList", json!({})).unwrap();
    assert_eq!(list[0]["projectName"], "film", "named after the file it was saved as");
    assert_eq!(list[0]["projectPath"], proj.as_str());
    assert_eq!(list[0]["cleanExit"], false);
    assert_eq!(list[0]["savedAt"].as_str().unwrap().len(), 19);
    c.execute("file.recover", json!({})).unwrap();
    assert_eq!(*c.project, edited);
    assert!(c.is_dirty(), "recovered changes are unsaved");
    assert_eq!(c.path.as_deref(), Some(proj.as_str()));
    assert!(c.recovery_candidates().is_empty());
    assert!(!c.is_enabled("file.recover"));
    // The recovered state is already in C's own journal (a crash now loses nothing).
    assert_eq!(journaled(&mut c), c.revision);
    c.execute("file.save", json!({})).unwrap();
    wait_for("journal cleared", || {
        c.poll_persistence();
        !c.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj").exists()
    });
    let session_dir = c.persistence.as_ref().unwrap().session_dir.clone();
    c.shutdown();
    assert!(!session_dir.exists(), "clean exit with nothing unsaved removes the journal");
    let mut e = Session::default();
    start(&mut e, &d);
    assert!(e.recovery_candidates().is_empty());
    e.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn quitting_with_unsaved_changes_keeps_them_for_next_launch() {
    let d = temp_dir("quitdirty");
    let mut a = demo();
    start(&mut a, &d);
    a.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    a.shutdown();
    let mut b = Session::default();
    start(&mut b, &d);
    let list = b.execute("file.recoveryList", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["cleanExit"], true);
    b.execute("file.discardRecovery", json!({})).unwrap();
    assert!(b.recovery_candidates().is_empty());
    b.shutdown();
    let mut c = Session::default();
    start(&mut c, &d);
    assert!(c.recovery_candidates().is_empty(), "discarded for good");
    c.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// A disabled or unwritable replacement journal must never consume the original recovery copy.
fn recovery_preserves_original(tag: &str, block: Option<&str>, journal_enabled: bool) {
    let d = temp_dir(tag);
    let old_dir = autosave::recovery_root(&d).join("1-1");
    std::fs::create_dir_all(&old_dir).unwrap();
    let project = (*demo().project).clone();
    let bytes = filmcraft_format::encode(&project, false);
    let original = old_dir.join("snapshot.fcproj");
    std::fs::write(&original, &bytes).unwrap();

    let mut s = Session::default();
    let mut cfg = autosave::AutosaveConfig::new(&d);
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    s.execute("prefs.set", json!({"key": "autoSave.recoveryJournal", "value": journal_enabled})).unwrap();
    if let Some(name) = block {
        // A directory where the atomic write needs a file reliably fails on Windows and Unix.
        std::fs::create_dir(s.persistence.as_ref().unwrap().session_dir.join(name)).unwrap();
    }
    let result = s.execute("file.recover", json!({"id": "1-1"}));
    assert!(original.is_file(), "failed replacement must preserve the original snapshot");
    assert_eq!(std::fs::read(&original).unwrap(), bytes);
    assert_eq!(s.recovery_candidates().len(), 1, "the original must remain discoverable");
    assert!(s.persistence.as_ref().unwrap().is_running(), "ordinary journal errors must not mark the worker stopped");
    assert!(result.is_err(), "lack of a confirmed replacement must be reported");
    assert_eq!(*s.project, project, "the recovered project remains open for Save As");
    assert!(s.is_dirty());
    s.shutdown();
    let found = autosave::scan_candidates(&d, None);
    assert!(found.iter().any(|c| c.id == "1-1"), "another launch can still recover the original");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn recovery_keeps_original_when_snapshot_write_fails() {
    recovery_preserves_original("recover-snapshot-fails", Some("snapshot.fcproj"), true);
}

#[test]
fn recovery_keeps_original_when_metadata_write_fails() {
    recovery_preserves_original("recover-meta-fails", Some("session.json"), true);
}

#[test]
fn recovery_keeps_original_when_journal_is_disabled() {
    recovery_preserves_original("recover-journal-disabled", None, false);
}

#[test]
fn recovery_can_retry_after_a_failed_journal_write() {
    let d = temp_dir("recover-retry");
    let old_dir = autosave::recovery_root(&d).join("1-1");
    std::fs::create_dir_all(&old_dir).unwrap();
    let project = (*demo().project).clone();
    std::fs::write(old_dir.join("snapshot.fcproj"), filmcraft_format::encode(&project, false)).unwrap();
    let mut s = Session::default();
    let mut cfg = autosave::AutosaveConfig::new(&d);
    cfg.journal_debounce = std::time::Duration::from_secs(60);
    s.start_autosave(cfg).unwrap();
    let obstruction = s.persistence.as_ref().unwrap().session_dir.join("snapshot.fcproj");
    std::fs::create_dir(&obstruction).unwrap();
    assert!(s.execute("file.recover", json!({"id": "1-1"})).is_err());
    assert!(old_dir.join("snapshot.fcproj").is_file());
    std::fs::remove_dir(&obstruction).unwrap();
    s.execute("file.recover", json!({"id": "1-1"})).unwrap();
    assert!(!old_dir.exists());
    assert!(s.recovery_candidates().is_empty());
    let replacement = std::fs::read(&obstruction).unwrap();
    assert_eq!(filmcraft_format::decode(&replacement).unwrap().project, project);
    assert_eq!(journaled(&mut s), s.revision);
    s.shutdown();
    std::fs::remove_dir_all(&d).unwrap();
}

#[cfg(windows)]
#[test]
fn recovery_cleanup_failure_reports_open_project_and_safe_retry() {
    use std::os::windows::fs::OpenOptionsExt;

    let d = temp_dir("recover-cleanup-failure");
    let old_dir = autosave::recovery_root(&d).join("1-1");
    std::fs::create_dir_all(&old_dir).unwrap();
    let project = filmcraft_project::Project::default();
    let original = old_dir.join("snapshot.fcproj");
    std::fs::write(&original, filmcraft_format::encode(&project, false)).unwrap();
    // Permit the loader's read while denying deletion of this old snapshot.
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&original).unwrap();
    let mut s = Session::default();
    start(&mut s, &d);
    let error = s.execute("file.recover", json!({"id": "1-1"})).unwrap_err().to_string();
    assert_eq!(*s.project, project, "recovery already installed the project");
    assert!(s.is_dirty());
    assert_eq!(recovery_ids(&mut s), ["1-1"], "failed cleanup must keep the candidate listed");
    let replacement = &s.persistence.as_ref().unwrap().session_dir;
    assert!(replacement.join("snapshot.fcproj").is_file());
    assert!(replacement.join("session.json").is_file());
    assert!(error.contains("Recovered project is open") && error.contains("new recovery copy is confirmed"), "{error}");
    assert!(error.contains("candidate remains listed") && error.contains("Save As"), "{error}");
    assert!(error.contains("if the original recovery copy remains intact") && error.contains("unsaved edits"), "{error}");
    drop(held);
    s.shutdown();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn auto_save_ring_rotates_and_can_save_the_project() {
    let d = temp_dir("ring");
    let proj = d.join("ring.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    start(&mut s, &d);
    s.execute("prefs.set", json!({"values": {"autoSave.maxVersions": 2}})).unwrap();
    s.execute("file.saveAs", json!({"path": proj})).unwrap();
    // Nothing unsaved: no auto-save.
    assert!(s.execute("file.autoSaveNow", json!({})).unwrap()["path"].is_null());
    let mut written = Vec::new();
    for i in 0..3 {
        s.execute("sequence.addEdit", json!({"seconds": 1.0 + i as f64})).unwrap();
        let r = s.execute("file.autoSaveNow", json!({})).unwrap();
        written.push(r["path"].as_str().unwrap().to_string());
        // File names have one-second resolution.
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let sep = std::path::MAIN_SEPARATOR;
    assert!(written[0].contains(&format!("{sep}Auto-Save{sep}ring-")), "{}", written[0]);
    let list = s.execute("file.listAutoSaves", json!({})).unwrap();
    let files: Vec<String> = list["files"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(files, vec![written[2].clone(), written[1].clone()], "newest first, oldest pruned");
    let mut t = Session::default();
    t.execute("file.open", json!({"path": written[2]})).unwrap();
    assert_eq!(*t.project, *s.project);
    assert!(s.is_dirty(), "auto-save does not save the project itself by default");
    s.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 5.0})).unwrap();
    s.execute("file.autoSaveNow", json!({})).unwrap();
    wait_for("project saved", || {
        s.poll_persistence();
        !s.is_dirty()
    });
    let mut t = Session::default();
    t.execute("file.open", json!({"path": proj})).unwrap();
    assert_eq!(*t.project, *s.project);
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn scan_keeps_snapshot_when_session_metadata_is_unreadable() {
    // #894: a stale session with a snapshot must not be deleted because session.json is missing
    // or corrupt — the recovered project would vanish from the list and the file would be gone.
    let d = temp_dir("recover-nometa");
    let root = autosave::recovery_root(&d);
    let sess = root.join("123-1");
    std::fs::create_dir_all(&sess).unwrap();
    let snap = filmcraft_format::encode(&filmcraft_project::Project::default(), false);
    std::fs::write(sess.join("snapshot.fcproj"), snap).unwrap();
    std::fs::write(sess.join("session.json"), b"not json {").unwrap();
    let found = autosave::scan_candidates(&d, None);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "123-1");
    assert!(sess.join("snapshot.fcproj").is_file(), "snapshot must survive the scan");
    std::fs::remove_file(sess.join("session.json")).unwrap();
    let found = autosave::scan_candidates(&d, None);
    assert_eq!(found.len(), 1, "missing metadata still lists the snapshot");
    assert!(sess.join("snapshot.fcproj").is_file());
    let _ = std::fs::remove_dir_all(&d);
}

/// The recovery journal holds unsaved projects: on Unix the folders it makes are owner-only, and a
/// data folder that already exists keeps its mode.
#[cfg(unix)]
#[test]
fn recovery_folders_are_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let d = temp_dir("recovery-modes");
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    let before = mode(&d);
    let mut s = demo();
    start(&mut s, &d);
    let session_dir = s.persistence.as_ref().unwrap().session_dir.clone();
    assert_eq!(mode(&autosave::recovery_root(&d)) & 0o077, 0, "the Recovery folder has group or other bits");
    assert_eq!(mode(&session_dir) & 0o077, 0, "the session folder has group or other bits");
    assert_eq!(mode(&d), before, "an existing data folder keeps its mode");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn portable_marker_keeps_data_next_to_the_executable() {
    // #139: a portable install must not write to %APPDATA%.
    let d = temp_dir("portable");
    assert_eq!(autosave::portable_data_dir(&d), None);
    std::fs::create_dir_all(d.join(autosave::PORTABLE_MARKER)).unwrap();
    assert_eq!(autosave::portable_data_dir(&d), None, "a directory is not the marker");
    std::fs::remove_dir_all(d.join(autosave::PORTABLE_MARKER)).unwrap();
    std::fs::write(d.join(autosave::PORTABLE_MARKER), "").unwrap();
    assert_eq!(autosave::portable_data_dir(&d), Some(d.join("data")));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn journal_costs_the_ui_thread_only_a_handoff() {
    // Per change the UI thread pays an Arc clone and a channel send; encoding happens on the worker.
    let d = temp_dir("cost");
    let mut s = demo();
    start(&mut s, &d);
    let t0 = std::time::Instant::now();
    for i in 0..50 {
        s.execute("playhead.set", json!({"seconds": i as f64 * 0.1})).unwrap();
        let _ = s.execute("sequence.addEdit", json!({}));
    }
    let per_cmd = t0.elapsed() / 100;
    let rev = s.revision;
    wait_for("journal", || journaled(&mut s) == rev);
    assert!(per_cmd < std::time::Duration::from_millis(50), "{per_cmd:?}");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// Scratch Disks folders named in a project file are used only when they are inside the project's
/// folder or were chosen on this computer: otherwise auto-saves and previews go to the default
/// location, nothing is written to the named folder, and the user is told.
#[test]
fn project_scratch_folders_outside_the_project_are_not_used() {
    let d = temp_dir("scratch-trust");
    let outside = d.join("elsewhere");
    let show = d.join("show");
    std::fs::create_dir_all(&show).unwrap();
    let proj = show.join("cut.fcproj").to_string_lossy().to_string();
    let mut a = demo();
    let named = outside.to_string_lossy().to_string();
    a.edit("scratch", |p, _| {
        p.settings.scratch.auto_save = Some(named.clone());
        p.settings.scratch.video_previews = Some(named.clone());
        Ok(())
    })
    .unwrap();
    a.execute("file.saveAs", json!({"path": proj})).unwrap();
    let _ = std::fs::remove_dir_all(&outside);

    let mut s = Session::default();
    start(&mut s, &d.join("data"));
    s.execute("file.open", json!({"path": proj})).unwrap();
    assert!(
        s.drain_events().iter().any(|e| matches!(e, crate::Event::Toast { message, .. } if message.contains(&named))),
        "the user is told the folder is not used"
    );
    assert_eq!(crate::project_tools::previews_dir(&s), Some(show.join("FilmCraft Previews").join("cut")));
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let r = s.execute("file.autoSaveNow", json!({})).unwrap();
    let written = std::path::PathBuf::from(r["path"].as_str().unwrap());
    assert!(written.starts_with(show.join("Auto-Save")), "{}", written.display());
    assert!(!outside.exists(), "nothing written to the folder the project names");

    // A folder inside the project's folder is used as is.
    let inner = show.join("Saves").to_string_lossy().to_string();
    s.edit("scratch", |p, _| {
        p.settings.scratch.auto_save = Some(inner.clone());
        Ok(())
    })
    .unwrap();
    s.sync_persistence();
    let r = s.execute("file.autoSaveNow", json!({})).unwrap();
    assert!(std::path::Path::new(r["path"].as_str().unwrap()).starts_with(&inner));

    // Choosing the outside folder in Scratch Disks makes it usable; network shares never are.
    s.execute("file.projectSettings.scratchDisks", json!({"autoSave": named})).unwrap();
    let r = s.execute("file.autoSaveNow", json!({})).unwrap();
    assert!(std::path::Path::new(r["path"].as_str().unwrap()).starts_with(&outside));
    assert!(s.execute("file.projectSettings.scratchDisks", json!({"autoSave": r"\\server\share\saves"})).is_err());
    assert!(crate::project_tools::trusted_scratch(Some(r"\\server\share"), Some(&proj), &[r"\\server\share".into()]).is_none());
    assert!(crate::project_tools::trusted_scratch(Some(&format!("{}/../x", show.display())), Some(&proj), &[]).is_none());
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// The Captured Audio and Video and Audio Previews folders a project names follow the same rule:
/// voice-over takes, pasted images and proxies go next to the project unless the folder is
/// inside the project's folder; folders on another computer are never used.
#[test]
fn project_captured_folder_outside_the_project_is_not_used() {
    let d = temp_dir("scratch-captured");
    let show = d.join("show");
    std::fs::create_dir_all(&show).unwrap();
    let proj = show.join("cut.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": proj})).unwrap();
    let mut named = vec![d.join("elsewhere").to_string_lossy().to_string(), r"\\192.0.2.1\share\cap".to_string(), "file://192.0.2.1/s/cap".to_string()];
    if cfg!(unix) {
        named.push(format!("/{}", show.join("Captured").display()));
    }
    let beside = show.to_string_lossy().to_string();
    for dir in &named {
        s.edit("scratch", |p, _| {
            p.settings.scratch.captured = Some(dir.clone());
            p.settings.scratch.audio_previews = Some(dir.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(crate::voiceover::media_dir(&s, &serde_json::Value::Null, "Captured").unwrap(), beside, "{dir}");
        let paths = crate::project_tools::scratch_paths(&s);
        assert_eq!(paths["captured"]["path"], json!(beside), "{dir}");
        assert_eq!(paths["audioPreviews"]["path"], json!(beside), "{dir}");
    }
    let inner = show.join("Captured").to_string_lossy().to_string();
    s.edit("scratch", |p, _| {
        p.settings.scratch.captured = Some(inner.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(crate::voiceover::media_dir(&s, &serde_json::Value::Null, "Captured").unwrap(), inner);
    assert!(s.execute("file.projectSettings.scratchDisks", json!({"captured": "file://192.0.2.1/s/cap"})).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

/// #3621: the snapshot taken before a project is replaced (on the command's thread) and the auto-save
/// worker can write versions of the same project name in the same second; each keeps its own file.
#[test]
fn concurrent_writers_of_one_name_each_keep_their_version() {
    let dir = temp_dir("publish-concurrent");
    let now = 1_790_000_000;
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let data = vec![n as u8; 64 * 1024];
                let path = filmcraft_format::autosave::write_auto_save(&dir, "Same", now, 0, &data, 100).unwrap();
                (path, data)
            })
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for t in threads {
        let (path, data) = t.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data, "{path:?} holds its writer's bytes");
        assert!(seen.insert(path), "every writer got its own file");
    }
    assert_eq!(filmcraft_format::autosave::list_auto_saves(&dir, "Same").len(), 8);
    let stray: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| !e.file_name().to_string_lossy().ends_with(".fcproj")).collect();
    assert!(stray.is_empty(), "no staging files left: {stray:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Auto Save's "also save the project" does not replace what another window saved there.
#[test]
fn auto_save_leaves_a_project_another_window_saved() {
    let d = temp_dir("auto-two-windows");
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    start(&mut a, &d);
    a.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut b = Session::default();
    b.execute("file.open", json!({"path": path})).unwrap();
    b.execute("sequence.addEdit", json!({"seconds": 2.0})).unwrap();
    b.execute("file.save", json!({})).unwrap();
    let theirs = std::fs::read(&path).unwrap();
    a.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    a.events.clear();
    assert!(a.execute("file.autoSaveNow", json!({})).unwrap()["path"].is_string(), "the auto-save itself is written");
    wait_for("the message", || {
        a.poll_persistence();
        a.events.iter().any(|e| matches!(e, Event::Toast { message, error: true } if message.contains("another window")))
    });
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    assert!(a.is_dirty());
    // told once, until the file changes again
    let told = |a: &mut Session| {
        a.execute("sequence.addEdit", json!({"seconds": 1.5})).ok();
        a.execute("file.newBin", json!({})).unwrap();
        a.events.clear();
        a.execute("file.autoSaveNow", json!({})).unwrap();
        a.persistence.as_ref().unwrap().flush().unwrap(); // the worker is past the auto-save
        a.poll_persistence();
        a.events.iter().filter(|e| matches!(e, Event::Toast { error: true, .. })).count()
    };
    assert_eq!(told(&mut a), 0);
    // a save settles it; the same version put back is told again
    a.execute("file.save", json!({})).unwrap();
    std::fs::write(&path, &theirs).unwrap();
    assert_eq!(told(&mut a), 1);
    // a file too large to read may be another window's too
    let size = filmcraft_format::MAX_PROJECT_BYTES + 1;
    std::fs::File::create(&path).unwrap().set_len(size).unwrap();
    assert_eq!(told(&mut a), 1);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    a.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// The first save after a crash recovery: a file another window saved since is kept, whether or not
/// the journal says what the file held (one an older FilmCraft wrote doesn't); an unchanged file is not.
#[test]
fn the_first_save_after_a_recovery_keeps_what_another_window_saved() {
    for (other_saves, old_journal, keeps) in [(true, false, true), (true, true, true), (false, false, false)] {
        let case = format!("other saves: {other_saves}, old journal: {old_journal}");
        let d = temp_dir("recover-two-windows");
        let path = d.join("film.fcproj").to_string_lossy().into_owned();
        let mut a = demo();
        start(&mut a, &d);
        a.execute("file.saveAs", json!({"path": path})).unwrap();
        a.execute("sequence.addEdit", json!({"seconds": 1.5})).unwrap();
        let rev = a.revision;
        wait_for("journal", || journaled(&mut a) == rev);
        let meta = a.persistence.as_ref().unwrap().session_dir.join("session.json");
        a.persistence.take().unwrap().simulate_crash();
        if old_journal {
            let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
            assert!(v.as_object_mut().unwrap().remove("diskHash").is_some());
            std::fs::write(&meta, v.to_string()).unwrap();
        }
        if other_saves {
            let mut b = Session::default();
            b.execute("file.open", json!({"path": path})).unwrap();
            b.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
            b.execute("file.save", json!({})).unwrap();
        }
        let theirs = std::fs::read(&path).unwrap();
        let mut c = Session::default();
        start(&mut c, &d);
        c.execute("file.recover", json!({})).unwrap();
        let r = c.execute("file.save", json!({})).unwrap();
        assert_eq!(r["keptVersion"].as_str().map(|kept| std::fs::read(kept).unwrap()), keeps.then_some(theirs), "{case}: {r}");
        c.shutdown();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A save can overtake the journal: a crash then leaves an older state in the journal than in the
/// project file. The first save after recovering it keeps the newer work.
#[test]
fn the_first_save_after_recovering_an_older_state_keeps_the_newer_work() {
    let d = temp_dir("recover-older");
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    start(&mut a, &d);
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    a.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
    let (project, revision) = (a.project.clone(), a.revision);
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    a.execute("file.save", json!({})).unwrap();
    let saved = std::fs::read(&path).unwrap();
    let worker = a.persistence.take().unwrap();
    worker.send_dirty(project, a.media.clone(), a.disk_copy.clone(), revision, a.path.clone());
    worker.simulate_crash();
    let mut c = Session::default();
    start(&mut c, &d);
    c.execute("file.recover", json!({})).unwrap();
    let r = c.execute("file.save", json!({})).unwrap();
    assert!(r["keptVersion"].as_str().is_some_and(|kept| std::fs::read(kept).unwrap() == saved), "{r}");
    c.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// An auto-save that was under way for the old path when the project was saved under another name
/// writes nothing there, and the new file stays protected.
#[test]
fn an_auto_save_overtaken_by_save_as_leaves_the_old_file() {
    let d = temp_dir("auto-save-as");
    let [old, new] = ["old.fcproj", "new.fcproj"].map(|n| d.join(n).to_string_lossy().into_owned());
    let mut a = demo();
    start(&mut a, &d);
    a.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
    a.execute("file.saveAs", json!({"path": old})).unwrap();
    a.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let before = (a.project.clone(), a.media.clone(), a.disk_copy.clone(), a.revision, a.path.clone());
    a.execute("file.saveAs", json!({"path": new})).unwrap();
    let mut b = Session::default();
    for path in [&old, &new] {
        b.execute("file.open", json!({"path": path, "force": true})).unwrap();
        b.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
        b.execute("file.save", json!({})).unwrap();
    }
    let theirs = [&old, &new].map(|p| std::fs::read(p).unwrap());
    let (project, media, disk_copy, revision, path) = before;
    let worker = a.persistence.as_ref().unwrap();
    worker.send_dirty(project.clone(), media.clone(), disk_copy.clone(), revision, path.clone());
    worker.auto_save_now().unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), theirs[0]);
    std::fs::remove_file(&old).unwrap();
    worker.send_dirty(project, media, disk_copy, revision, path);
    worker.auto_save_now().unwrap();
    assert!(!std::path::Path::new(&old).exists(), "a file the project left is not made again");
    a.events.clear();
    a.poll_persistence();
    assert!(!a.events.iter().any(|e| matches!(e, Event::Toast { error: true, .. })), "nothing to tell: {:?}", a.events);
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    let r = a.execute("file.save", json!({})).unwrap();
    assert_eq!(std::fs::read(r["keptVersion"].as_str().unwrap_or_else(|| panic!("not kept: {r}"))).unwrap(), theirs[1]);
    a.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

/// An auto-save that was under way with an older state when the project was saved does not write
/// that state over the save.
#[test]
fn an_auto_save_overtaken_by_a_save_leaves_the_newer_work() {
    let d = temp_dir("auto-save-older");
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    start(&mut a, &d);
    a.execute("prefs.set", json!({"key": "autoSave.saveCurrentProject", "value": true})).unwrap();
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    a.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
    let (project, revision) = (a.project.clone(), a.revision);
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    a.execute("file.save", json!({})).unwrap();
    let saved = std::fs::read(&path).unwrap();
    let worker = a.persistence.as_ref().unwrap();
    worker.send_dirty(project, a.media.clone(), a.disk_copy.clone(), revision, a.path.clone());
    worker.auto_save_now().unwrap();
    a.poll_persistence();
    assert!(!a.is_dirty());
    assert!(std::fs::read(&path).unwrap() == saved, "the older state replaced the save");
    // a newer one is still written
    a.execute("file.newBin", json!({"name": "Sound"})).unwrap();
    a.execute("file.autoSaveNow", json!({})).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), saved);
    a.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}
