//! #4152: `command.batch` (`crate::batch`). Its undo step and rollback are tested through MCP
//! `command_batch {atomic: true}` in filmcraft-automation's integration tests.

use serde_json::{Map, Value, json};

use crate::Session;
use crate::batch::refusal;
use crate::commands::command_specs;

/// Parameter keys that name a file or a folder, or make a command wait for its background job.
/// `template` takes a template's id, its name, or the path of a template file to read.
const OUTSIDE_KEYS: &[&str] = &["path", "paths", "dir", "folder", "destination", "wait", "template"];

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
            // a value that reads as a file path wherever a key takes either a name or a path
            let params = Value::Object(Map::from_iter([(key.to_string(), json!("folder/file"))]));
            if refusal(c.id, &params).is_none() {
                allowed.push(format!("{} ({key})", c.id));
            }
        }
    }
    assert!(allowed.is_empty(), "list these in crate::batch (or in NOT_OUTSIDE when the key is not a file or a job): {allowed:?}");
}

/// `graphics.template.apply` also takes its template under `id` or `name`, which its parameter doc
/// doesn't list: a template file's path there is read like one under `template`.
#[test]
fn a_template_file_named_under_any_key_the_command_reads_is_refused_in_a_batch() {
    for key in ["template", "id", "name"] {
        let file = Value::Object(Map::from_iter([(key.to_string(), json!("folder/lower third.fcgt"))]));
        assert!(refusal("graphics.template.apply", &file).is_some(), "{file}");
        // a template's id or name stays inside the project
        let name = Value::Object(Map::from_iter([(key.to_string(), json!("Lower Third"))]));
        assert!(refusal("graphics.template.apply", &name).is_none(), "{name}");
    }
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

/// A rolled-back step's message describes a change that is gone, so the Events panel doesn't keep
/// it: the batch's own failure is the only new entry.
#[test]
fn a_failed_batch_leaves_no_events_log_entry_of_its_steps() {
    let mut s = demo();
    let before: Vec<u64> = s.log.entries.iter().map(|e| e.id).collect();
    // Toggle Audio During Scrubbing tells the user what it did
    let steps = json!([{"id": "audio.toggleScrubbing"}, failing_step()]);
    assert!(s.execute("command.batch", json!({"steps": steps})).is_err());
    let new: Vec<_> = s.log.entries.iter().filter(|e| !before.contains(&e.id)).collect();
    assert!(new.iter().all(|e| e.level == crate::panels::Level::Error), "{new:?}");
}

/// While an automation pass records, the mixer keeps what a step sets in its recorder, outside the
/// undo history; a rolled-back batch must not come back when the pass stops and writes it.
#[test]
fn a_failed_batch_during_an_automation_pass_writes_no_automation() {
    let mut s = demo();
    s.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    let project = s.project.clone();
    let second = filmcraft_time::TICKS_PER_SECOND;
    let set = json!({"id": "mixer.setValue", "params": {"strip": "A1", "lane": "volume", "value": -10.0, "time": second}});
    assert!(s.execute("command.batch", json!({"steps": [set, failing_step()]})).is_err());
    s.execute("mixer.recordStop", json!({"time": 5 * second})).unwrap();
    assert!(*s.project == *project, "the pass wrote the rolled-back step's automation");
}

/// Every forward play starts an automation pass. While every track is in Read the pass records
/// nothing, so a batch runs during plain playback: one undo step, and the pass writes nothing when
/// it stops.
#[test]
fn a_batch_runs_during_an_automation_pass_that_records_nothing() {
    let mut s = demo();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    let (before, undo) = (s.project.clone(), s.history.undo.len());
    let second = filmcraft_time::TICKS_PER_SECOND;
    let set = json!({"id": "mixer.setValue", "params": {"strip": "A1", "lane": "volume", "value": -10.0, "time": second}});
    let razor = json!({"id": "timeline.razor", "params": {"seconds": 2.0}});
    s.execute("command.batch", json!({"steps": [set, razor]})).unwrap();
    let batched = s.project.clone();
    assert!(*batched != *before, "the batch edited the project");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step for the batch");
    s.execute("mixer.recordStop", json!({"time": 5 * second})).unwrap();
    assert!(*s.project == *batched, "the pass wrote automation when it stopped");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before, "one undo takes the batch back");
}

/// A pass with a track in Touch records what a step sets: the batch is refused before any step.
#[test]
fn a_batch_is_refused_while_the_automation_pass_can_record() {
    let mut s = demo();
    s.execute("mixer.setStrip", json!({"strip": "A1", "mode": "Touch"})).unwrap();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    let (project, undo) = (s.project.clone(), s.history.undo.len());
    let razor = json!({"id": "timeline.razor", "params": {"seconds": 2.0}});
    let err = s.execute("command.batch", json!({"steps": [razor]})).unwrap_err().to_string();
    assert!(err.contains("nothing ran"), "{err}");
    assert!(*s.project == *project && s.history.undo.len() == undo, "a step ran");
}

/// A step can make a pass that recorded nothing start recording (a track switched to Touch, then
/// its fader moved). The recorder keeps that outside the undo history, so the batch fails at that
/// step, and the pass, stopped later, writes nothing of it.
#[test]
fn a_step_that_makes_the_automation_pass_record_fails_the_batch() {
    let mut s = demo();
    s.execute("mixer.recordStart", json!({"time": 0})).unwrap();
    let (project, undo) = (s.project.clone(), s.history.undo.len());
    let second = filmcraft_time::TICKS_PER_SECOND;
    let touch = json!({"id": "mixer.setStrip", "params": {"strip": "A1", "mode": "Touch"}});
    let set = json!({"id": "mixer.setValue", "params": {"strip": "A1", "lane": "volume", "value": -10.0, "time": second}});
    let err = s.execute("command.batch", json!({"steps": [touch, set]})).unwrap_err().to_string();
    assert!(err.contains("step 2 of 2 (mixer.setValue)"), "{err}");
    assert!(*s.project == *project && s.history.undo.len() == undo, "the batch left a step applied");
    assert!(s.mixrec.gestures.is_empty(), "the recorder kept the rolled-back step's move");
    s.execute("mixer.recordStop", json!({"time": 5 * second})).unwrap();
    assert!(*s.project == *project, "the pass wrote the rolled-back step's automation");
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

/// Typing continued with `graphics.setText`'s `merge` folds into the Edit Text undo step before it.
/// A batch is a step of its own: its first step must not fold into typing made before the batch,
/// so the batch is one undo step named `label`, and one undo takes back the batch and only it.
#[test]
fn a_batch_step_does_not_fold_into_an_undo_step_made_before_the_batch() {
    let label = "Retitle and cut";
    for razor in [false, true] {
        let mut s = demo();
        let clip = s.execute("graphics.newText", json!({"text": ""})).unwrap()["clip"].clone();
        s.execute("graphics.setText", json!({"clip": clip, "layer": 0, "text": "Typed"})).unwrap();
        let (typed, undo) = (s.project.clone(), s.history.undo.len());
        let mut steps = vec![json!({"id": "graphics.setText", "params": {"clip": clip, "layer": 0, "text": "Batched", "merge": true}})];
        if razor {
            steps.push(json!({"id": "timeline.razor", "params": {"seconds": 2.0}}));
        }
        s.execute("command.batch", json!({"steps": steps, "label": label})).unwrap();
        assert!(*s.project != *typed, "the batch edited the project");
        assert_eq!(s.history.undo.len(), undo + 1, "one undo step for the batch ({} steps)", steps.len());
        assert_eq!(s.history.undo.last().map(|u| u.0.as_str()), Some(label), "the batch's undo step has the caller's name");
        s.execute("edit.undo", json!({})).unwrap();
        assert!(*s.project == *typed, "one undo takes the batch back, and only the batch ({} steps)", steps.len());
    }
}

/// The auto-save worker gets the project as it is after the batch, once, and no state from inside
/// it: a timer that fires during a batch must not auto-save, over the project file too with Auto
/// Save's Save Current Project, a step that a later failing step rolls back.
#[test]
fn the_autosave_worker_sees_no_state_from_inside_a_batch() {
    let data = tempfile::tempdir().unwrap();
    let mut s = demo();
    let mut cfg = crate::autosave::AutosaveConfig::new(data.path());
    // the worker writes each snapshot it gets to the recovery journal at once, so the journal's
    // revisions are the snapshots the session sent
    cfg.journal_debounce = std::time::Duration::ZERO;
    s.start_autosave(cfg).unwrap();
    // the revisions journaled since the last call, once the worker has handled all the session sent
    let journaled = |s: &mut Session| -> Vec<u64> {
        let p = s.persistence.as_mut().unwrap();
        p.flush().unwrap();
        p.drain_events()
            .into_iter()
            .filter_map(|e| if let crate::autosave::WorkerEvent::Journaled { revision, .. } = e { Some(revision) } else { None })
            .collect()
    };
    // unsaved changes, so the worker keeps a snapshot after the batch whether it fails or not
    s.execute("timeline.razor", json!({"seconds": 1.0})).unwrap();
    assert_eq!(journaled(&mut s), [s.revision]);
    let razor = |seconds: f64| json!({"id": "timeline.razor", "params": {"seconds": seconds}});

    let project = s.project.clone();
    assert!(s.execute("command.batch", json!({"steps": [razor(2.0), razor(3.0), failing_step()]})).is_err());
    assert!(*s.project == *project);
    assert_eq!(journaled(&mut s), [s.revision], "the worker got the rolled-back project, and none of the steps it took back");

    s.execute("command.batch", json!({"steps": [razor(2.0), razor(3.0)]})).unwrap();
    assert!(*s.project != *project);
    assert_eq!(journaled(&mut s), [s.revision], "the worker got the batch's outcome, once");
}
