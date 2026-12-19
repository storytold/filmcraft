//! `engine.execute` with `expect` (#6800): the open window runs the command only if its project is
//! in the state the caller saw, and answers `{result, state}`.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

driver!(Driver);

#[test]
fn engine_execute_with_expect_runs_only_on_the_state_the_caller_saw() {
    let (tx, rx) = channel();
    let app = FilmcraftApp::new(demo_session(), &egui::Context::default()).with_control(rx);
    let mut d = start(Driver { harness: build(builder(), app), tx });
    let state = |d: &mut Driver| d.ok("engine.execute", json!({"command": "project.state", "params": {}}))["state"].as_str().unwrap().to_string();
    let seen = state(&mut d);

    let r = d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "Agent"}, "expect": seen}));
    assert!(r["result"]["bin"].is_u64(), "{r}");
    assert_eq!(r["state"], json!(state(&mut d)), "the reply carries the state the command left");

    // the person edits in the window; the caller still holds the state from its own reply
    let held = r["state"].as_str().unwrap().to_string();
    d.app().session.execute("file.newBin", json!({"name": "Person"})).unwrap();
    let (project, current) = (d.app().session.project.clone(), state(&mut d));
    for method in ["engine.execute", "ui.menu.invoke"] {
        let r = d.call(method, json!({"command": "file.newBin", "params": {"name": "Late"}, "expect": held}));
        assert_eq!(r["ok"], json!(false), "{r}");
        assert!(r["error"].as_str().is_some_and(|m| m.contains(&current)), "the refusal names the current state: {r}");
    }
    // an `expect` that is no state string is refused, not run as an unguarded command
    let r = d.call("engine.execute", json!({"command": "file.newBin", "params": {"name": "Late"}, "expect": 7}));
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(std::sync::Arc::ptr_eq(&d.app().session.project, &project), "a refused command changes nothing");

    // an expectation ends with its request: the next unguarded command runs
    let r = d.ok("engine.execute", json!({"command": "file.newBin", "params": {"name": "After"}}));
    assert!(r["bin"].is_u64(), "an unguarded reply is the command's own value: {r}");
}
