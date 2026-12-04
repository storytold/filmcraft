//! #4152: `command.batch` (`crate::batch`). Its undo step and rollback are tested through MCP
//! `command_batch {atomic: true}` in filmcraft-automation's integration tests.

use serde_json::{Map, Value, json};

use crate::Session;
use crate::batch::refusal;
use crate::commands::command_specs;

/// Parameter keys that name a file or a folder, or make a command wait for its background job.
const OUTSIDE_KEYS: &[&str] = &["path", "paths", "dir", "folder", "destination", "wait"];

/// Commands with such a key that means something else.
const NOT_OUTSIDE: &[(&str, &str)] = &[
    // the mask's shape
    ("masks.add", "path"),
    ("masks.set", "path"),
    // a folder of the Effects panel
    ("effects.list", "folder"),
    // a folder of the bundled Color Grading presets
    ("lumetri.presets", "folder"),
];

/// A command added later that writes, reads or deletes files or starts a job must be refused in a
/// batch: a rollback can't take a written file or a running job back.
#[test]
fn every_command_that_names_a_file_or_waits_for_a_job_is_refused_in_a_batch() {
    let mut allowed = Vec::new();
    for c in command_specs() {
        for key in OUTSIDE_KEYS {
            if !c.params.contains(&format!("\"{key}\":")) || NOT_OUTSIDE.contains(&(c.id, *key)) {
                continue;
            }
            let params = Value::Object(Map::from_iter([(key.to_string(), json!("x"))]));
            if refusal(c.id, &params).is_none() {
                allowed.push(format!("{} ({key})", c.id));
            }
        }
    }
    assert!(allowed.is_empty(), "list these in crate::batch (or in NOT_OUTSIDE when the key is not a file or a job): {allowed:?}");
}

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

/// A step that fails on purpose: there is no such clip.
fn failing_step() -> Value {
    json!({"id": "timeline.trim", "params": {"clip": 999_999, "edge": "in", "delta": 1}})
}

/// Selection Follows Playhead is a preference: a rolled-back batch puts it back too.
#[test]
fn a_failed_batch_puts_back_a_preference_a_step_changed() {
    let mut s = demo();
    let prefs = s.prefs.clone();
    let on = !prefs.timeline.selection_follows_playhead;
    let steps = json!([{"id": "sequence.selectionFollowsPlayhead", "params": {"on": on}}, failing_step()]);
    assert!(s.execute("command.batch", json!({"steps": steps})).is_err());
    assert!(s.prefs == prefs, "the preference is as it was");
    assert_eq!(s.state.selection_follows_playhead, prefs.timeline.selection_follows_playhead);
}

/// Malformed batches are errors that change nothing, whatever the junk.
#[test]
fn malformed_batches_are_refused_and_change_nothing() {
    let mut s = demo();
    let razor = json!({"id": "timeline.razor", "params": {"seconds": 2.0}});
    let cases = [
        json!(null),
        json!({}),
        json!({"steps": "timeline.razor"}),
        json!({"steps": [razor, 7]}),
        json!({"steps": [razor, {"id": 7}]}),
        json!({"steps": [razor, {"params": {}}]}),
        json!({"steps": [razor, {"id": "timeline.razor", "params": [2.0]}]}),
        json!({"steps": [razor, {"id": "timeline.razor", "param": {"seconds": 3.0}}]}),
        json!({"steps": [razor, {"id": "no.such"}]}),
        json!({"steps": [razor, {"id": "window.panel.Timeline"}]}),
        json!({"steps": [razor, {"id": "command.batch", "params": {"steps": []}}]}),
        json!({"steps": [razor, {"id": "edit.undo"}]}),
        json!({"steps": [razor], "label": 3}),
        json!({"steps": [razor], "label": " "}),
    ];
    for params in cases {
        let (project, undo) = (s.project.clone(), s.history.undo.len());
        assert!(s.execute("command.batch", params.clone()).is_err(), "{params}");
        assert!(*s.project == *project && s.history.undo.len() == undo, "{params} changed the project");
    }
}
