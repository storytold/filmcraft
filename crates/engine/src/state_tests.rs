//! The state token (`Session::state`, `project.state`) and commands that run only on an expected
//! state (`Session::execute_expecting`, #6800).

use std::sync::Arc;

use serde_json::json;

use crate::{EngineError, Session};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn a_command_runs_on_the_expected_state_and_not_on_an_earlier_one() {
    let mut s = demo();
    let seen = s.state();
    assert_eq!(s.execute("project.state", json!({})).unwrap()["state"], json!(seen));
    assert_eq!(s.execute("project.inspect", json!({})).unwrap()["state"], json!(seen));

    s.execute_expecting("file.newBin", json!({"name": "Agent"}), Some(&seen)).unwrap();
    let after = s.state();
    assert_ne!(after, seen, "an edit moves the state");

    // someone else edits; the caller still holds `after`
    s.execute("file.newBin", json!({"name": "Person"})).unwrap();
    let (project, undo, current) = (s.project.clone(), s.history.undo.len(), s.state());
    let e = s.execute_expecting("file.newBin", json!({"name": "Late"}), Some(&after)).unwrap_err();
    assert!(matches!(&e, EngineError::Stale { expected, current: c } if *expected == after && *c == current), "{e}");
    assert!(Arc::ptr_eq(&s.project, &project), "a refused command changes nothing");
    assert_eq!((s.history.undo.len(), s.state()), (undo, current));

    // undo is guarded like any command, so it cannot take back the other caller's step
    assert!(s.execute_expecting("edit.undo", json!({}), Some(&after)).is_err());
    assert!(Arc::ptr_eq(&s.project, &project));
    // a read is refused too, and an expectation never outlives its call
    assert!(s.execute_expecting("project.inspect", json!({}), Some(&after)).is_err());
    assert!(s.execute_expecting("no.such.command", json!({}), Some(&after)).is_err());
    s.execute("file.newBin", json!({"name": "Unguarded"})).unwrap();
}

#[test]
fn the_state_follows_the_projects_content_only() {
    let mut s = demo();
    let start = s.state();
    s.execute("file.newBin", json!({"name": "A"})).unwrap();
    let edited = s.state();
    s.execute("edit.undo", json!({})).unwrap();
    let undone = s.state();
    s.execute("edit.redo", json!({})).unwrap();
    let redone = s.state();
    let all = [&start, &edited, &undone, &redone];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b, "undo and redo are changes: a caller that saw the bin has not seen it gone");
        }
    }

    // what changes the picture or the view, not the project, leaves it alone
    s.bump_view();
    s.state.project_selection.clear();
    let dir = tempfile::tempdir().unwrap();
    s.execute("file.save", json!({"path": dir.path().join("p.fcproj").to_string_lossy()})).unwrap();
    assert!(!s.is_dirty(), "the save happened");
    assert_eq!(s.execute("project.state", json!({})).unwrap()["state"], json!(redone));

    // another document is another state, even at the same revision
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
    assert!(s.check_state(&redone).is_err());
    #[cfg(not(target_arch = "wasm32"))]
    assert_ne!(Session::default().state(), Session::default().state(), "two sessions never share a token");
}

/// The window compares the state itself and then runs a command route, which may edit before it
/// reaches an engine command. That edit is the caller's own: the engine refuses only what a
/// finished job stored in between, not the route's first half.
#[test]
fn a_routes_own_edit_before_its_engine_command_is_not_a_change_by_someone_else() {
    let mut s = demo();
    let seen = s.state();
    s.check_state(&seen).unwrap();
    s.expect_next(Some(seen));
    s.edit("Route", |p, _| {
        p.name.push('!');
        Ok(())
    })
    .unwrap();
    s.execute("file.newBin", json!({"name": "A"})).unwrap();
    // the expectation was for that one command
    s.execute("file.newBin", json!({"name": "B"})).unwrap();
}
