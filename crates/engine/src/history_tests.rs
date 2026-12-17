//! The History panel menu: `history.deleteRedoable` (Delete Redoable Actions) forgets the steps
//! Redo would bring back, and `history.clear` (Clear History) forgets every step. Neither one
//! changes the project or its unsaved state.

use serde_json::json;

use crate::Session;

/// The demo project with three labeled edits, then two of them undone.
fn three_edits_two_undone() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    for name in ["A", "B", "C"] {
        s.execute("file.newBin", json!({"name": name})).unwrap();
    }
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s
}

#[test]
fn delete_redoable_actions_forgets_the_undone_steps_only() {
    let mut s = three_edits_two_undone();
    let before = s.execute("history.list", json!({})).unwrap();
    assert_eq!(before["redo"].as_array().unwrap().len(), 2, "{before}");
    let project = s.project.clone();
    let dirty = s.is_dirty();

    let r = s.execute("history.deleteRedoable", json!({})).unwrap();
    assert_eq!(r, json!({"deleted": 2}));
    let after = s.execute("history.list", json!({})).unwrap();
    assert_eq!(after["undo"], before["undo"], "the steps Undo takes back stay");
    assert_eq!(after["redo"], json!([]));
    assert_eq!(*s.project, *project, "the project does not change");
    assert_eq!(s.is_dirty(), dirty);
    assert!(s.execute("edit.redo", json!({})).is_err(), "nothing is left to redo");
    // Undo still takes back the step before
    s.execute("edit.undo", json!({})).unwrap();
    // with nothing to redo the command is disabled
    s.history.redo.clear();
    assert!(s.execute("history.deleteRedoable", json!({})).is_err());
}

#[test]
fn clear_history_forgets_every_step_and_keeps_the_project() {
    let mut s = three_edits_two_undone();
    let undo = s.history.undo.len();
    assert!(undo > 0);
    let project = s.project.clone();
    let dirty = s.is_dirty();

    let r = s.execute("history.clear", json!({})).unwrap();
    assert_eq!(r, json!({"deleted": undo + 2}));
    assert_eq!(s.execute("history.list", json!({})).unwrap(), json!({"undo": [], "redo": []}));
    assert_eq!(*s.project, *project, "the project does not change");
    assert_eq!(s.is_dirty(), dirty);
    assert!(s.execute("edit.undo", json!({})).is_err());
    assert!(s.execute("history.clear", json!({})).is_err(), "an empty history has nothing to clear");

    // a new edit starts a new history and can be undone
    s.execute("file.newBin", json!({"name": "D"})).unwrap();
    assert_eq!(s.history.undo.len(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *project);
}

/// The command ids stored with the undo and redo steps, oldest first.
fn origins(s: &Session) -> (Vec<Option<&str>>, Vec<Option<&str>>) {
    (s.history.undo.iter().map(|h| h.2.as_deref()).collect(), s.history.redo.iter().map(|h| h.2.as_deref()).collect())
}

/// Rename the project's root bin: an undoable edit made without a command.
fn rename(s: &mut Session, name: &str) -> crate::Result<()> {
    s.edit("Rename", |p, _| {
        p.root.name = name.to_string();
        Ok(())
    })
}

/// Each undo step keeps the id of the command that made it (the History panel draws its icon),
/// through undo and redo, the history limit, merged and grouped steps. An edit made outside a
/// command has none.
#[test]
fn undo_steps_keep_the_command_that_made_them() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.history.clear();
    s.execute("file.newBin", json!({"name": "A"})).unwrap();
    s.execute("markers.add", json!({})).unwrap();
    assert_eq!(origins(&s), (vec![Some("file.newBin"), Some("markers.add")], vec![]));

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(origins(&s), (vec![Some("file.newBin")], vec![Some("markers.add")]), "undo keeps the command");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(origins(&s), (vec![Some("file.newBin"), Some("markers.add")], vec![]), "redo keeps the command");

    rename(&mut s, "Direct").unwrap();
    assert_eq!(origins(&s).0.last(), Some(&None), "an edit outside a command has no command");
    assert_eq!(s.command_origin, None, "the command is forgotten when it ends");

    s.history.limit = 3;
    s.execute("file.newBin", json!({"name": "B"})).unwrap();
    assert_eq!(origins(&s).0, vec![Some("markers.add"), None, Some("file.newBin")], "the oldest step goes, the rest keep theirs");

    s.command_origin = Some("test.merged".into());
    for name in ["M1", "M2"] {
        s.edit_merged("Merged", "merge-key", |p, _| {
            p.root.name = name.to_string();
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(origins(&s).0.last(), Some(&Some("test.merged")), "a merged step keeps its command");

    s.command_origin = Some("test.group".into());
    let steps = s.history.undo.len();
    s.edit_group("Group", |s| {
        rename(s, "G1")?;
        rename(s, "G2")
    })
    .unwrap();
    s.command_origin = None;
    assert_eq!(s.history.undo.len(), steps, "the group is one step and the limit drops the oldest");
    assert_eq!(origins(&s).0.last(), Some(&Some("test.group")), "a grouped step keeps its command");
    assert_eq!(s.history.undo.last().map(|h| h.0.as_str()), Some("Group"));
}

/// `one_undo_step` holds one copy of the project however many edits it makes, also with groups
/// inside it, and keeps what was done when part of it panics.
#[test]
fn one_undo_step_keeps_only_the_project_from_before_it() {
    let mut s = Session::default();
    s.history.limit = 2;
    for name in ["Older", "Newer"] {
        rename(&mut s, name).unwrap();
    }
    s.one_undo_step("Many", |s| {
        for n in 0..5 {
            rename(s, &format!("G{n}")).unwrap();
            s.edit_group("Group", |s| {
                rename(s, "in a group")?;
                rename(s, "in a group too")
            })
            .unwrap();
            s.edit_group::<()>("Fails", |s| {
                rename(s, "rolled back")?;
                Err(crate::EngineError::NoSequence)
            })
            .unwrap_err();
            assert_eq!(s.project.root.name, "in a group too");
            s.one_undo_step("Inner", |s| rename(s, "inner")).unwrap();
            assert_eq!(s.history.undo.len(), 3);
        }
    });
    let steps = |s: &Session| -> Vec<(String, String)> { s.history.undo.iter().map(|h| (h.0.clone(), h.1.root.name.clone())).collect() };
    let step = |label: &str, before: &str| (label.to_string(), before.to_string());
    assert_eq!(steps(&s), [step("Rename", "Older"), step("Many", "Newer")]);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.one_undo_step("Panics", |s| {
            rename(s, "kept").unwrap();
            panic!("a bad file");
        })
    }));
    assert!(panicked.is_err());
    assert_eq!(s.project.root.name, "kept");
    assert_eq!(steps(&s), [step("Many", "Newer"), step("Panics", "inner")]);
    rename(&mut s, "Next").unwrap();
    assert_eq!(steps(&s), [step("Panics", "inner"), step("Rename", "kept")], "edits are steps of their own again");
}

#[test]
fn history_commands_ignore_unexpected_parameters() {
    for p in [json!(null), json!([1, 2]), json!({"deleted": -1}), json!("x")] {
        let mut s = three_edits_two_undone();
        let undo = s.history.undo.len();
        assert_eq!(s.execute("history.deleteRedoable", p.clone()).unwrap(), json!({"deleted": 2}), "{p}");
        assert_eq!(s.history.undo.len(), undo, "{p}");
        assert_eq!(s.execute("history.clear", p.clone()).unwrap(), json!({"deleted": undo}), "{p}");
        assert_eq!(s.execute("history.list", json!({})).unwrap(), json!({"undo": [], "redo": []}), "{p}");
    }
}

/// The labels of the undo and redo steps, oldest first.
fn labels(s: &Session) -> (Vec<String>, Vec<String>) {
    (s.history.undo.iter().map(|h| h.0.clone()).collect(), s.history.redo.iter().map(|h| h.0.clone()).collect())
}

/// Reset Effect and Toggle Effect refuse an `index` that is past the clip's effects or is not a
/// whole number of 0 or more (`-1`, `0.5`, `"bad"`, beyond 64 bits) with a parameter error, instead of
/// editing the first effect: the project and both undo and redo stay as they were, and Redo still
/// replays the steps it held. The first and the last effect are still edited.
#[test]
fn an_effect_index_the_clip_does_not_have_is_refused_and_keeps_redo() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    s.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 73})).unwrap();
    for name in ["A", "B"] {
        s.execute("file.newBin", json!({"name": name})).unwrap();
    }
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let n = s.active_sequence().unwrap().video_tracks[0].items[0].effects.len();
    assert!(n > 0, "the demo clip has effects");
    let (before, project) = (labels(&s), s.project.clone());
    assert_eq!(before.1.len(), 2, "two steps wait for Redo");

    for cmd in ["effects.reset", "effects.toggleEnabled"] {
        for index in [json!(n), json!(n + 90), json!(-1), json!(0.5), json!("bad"), json!(true), json!(1e20)] {
            match s.execute(cmd, json!({"clip": clip, "index": index})) {
                Err(crate::EngineError::BadParams { msg, .. }) => {
                    if let Some(i) = index.as_u64() {
                        assert!(msg.contains(&format!("no effect {i}")), "{cmd} {index}: {msg}");
                    }
                }
                other => panic!("{cmd} {index}: expected BadParams, got {other:?}"),
            }
            assert_eq!(labels(&s), before, "{cmd} {index}");
            assert_eq!(*s.project, *project, "{cmd} {index}");
        }
    }
    s.execute("edit.redo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(s.history.redo.len(), 0, "Redo replayed both pending steps");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(*s.project, *project);

    for cmd in ["effects.reset", "effects.toggleEnabled"] {
        for index in [0, n - 1] {
            let (undo, project) = (s.history.undo.len(), s.project.clone());
            s.execute(cmd, json!({"clip": clip, "index": index})).unwrap_or_else(|e| panic!("{cmd} {index}: {e}"));
            assert_eq!(s.history.undo.len(), undo + 1, "{cmd} {index} adds a step");
            if cmd == "effects.toggleEnabled" {
                assert_ne!(*s.project, *project, "{cmd} {index} edits the effect");
            }
        }
    }
}
