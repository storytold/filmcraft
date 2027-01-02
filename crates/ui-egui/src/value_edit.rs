//! Value gestures as undo steps: one gesture is one undo step, however many updates it sends.

use craft::behavior::{EditEvent, GestureId};
use filmcraft_engine::UndoMark;
use serde_json::Value;

use crate::FilmcraftApp;

/// A begun gesture: the state before it, and what [`run`] last ran for it, for each `param` (an EQ node sets its
/// frequency and gain in one gesture).
pub(crate) struct EditMark {
    undo: UndoMark,
    ran: Vec<Ran>,
}

/// The last command the engine took, else one it refused, with its parameters and the merge key, which names what it
/// edits.
struct Ran {
    command: String,
    merge_key: String,
    params: Value,
    refused: bool,
}

impl Ran {
    /// Whether this ran `command` on what `merge_key` names, for the `param` that `params` name.
    fn is_of(&self, command: &str, merge_key: &str, params: &Value) -> bool {
        self.command == command && self.merge_key == merge_key && self.params.get("param") == params.get("param")
    }
}

/// Whether the running gesture `id` edits what `command`, `merge_key` and `params` name, and set it last to another
/// value, or to none because the engine refused.
pub(crate) fn is_new(app: &FilmcraftApp, id: GestureId, command: &str, params: &Value, merge_key: &str) -> bool {
    app.edit_marks.get(&id).is_some_and(|mark| mark.ran.iter().any(|ran| ran.is_of(command, merge_key, params) && (ran.refused || ran.params != *params)))
}

/// Runs one edit event of a value gesture through `command`. Begin records `session.undo_mark()`
/// and runs the command with `begin: true, merge: merge_key`; Update runs it with
/// `merge: merge_key`; Commit forgets the mark; Cancel (Escape) reverts to the mark with no undo
/// step. A `Set` is a step of its own: the command runs once, unmerged. So is a Commit whose
/// gesture this never began (a caller that passes on only the committed value, as a text field
/// submitted with Enter): its value is the edit. A begun gesture's commit ends it, and runs the command in the same
/// undo step when its value is new: the events of a pass hold no Update beside the Commit that follows it.
///
/// `params` carries no `merge` or `begin` key; the gesture owns both.
pub(crate) fn run<V>(app: &mut FilmcraftApp, event: &EditEvent<V>, command: &str, params: Value, merge_key: &str) -> Result<Value, String> {
    let commit_only = matches!(event, EditEvent::Commit { id, .. } if !app.edit_marks.contains_key(id));
    let new_value = matches!(event, EditEvent::Commit { id, .. } if is_new(app, *id, command, &params, merge_key));
    // the step a refused begin did not start is started by the first command the engine takes
    let begun = |id| app.edit_marks.get(id).is_none_or(|mark| mark.ran.is_empty() || mark.ran.iter().any(|ran| !ran.refused));
    let unbegun = matches!(event, EditEvent::Update { id, .. } | EditEvent::Commit { id, .. } if !begun(id));
    track(app, event);
    let (merge, begin) = match event {
        EditEvent::Begin { .. } => (true, true),
        EditEvent::Update { .. } => (true, unbegun),
        EditEvent::Set { .. } => (false, false),
        EditEvent::Commit { .. } if commit_only => (false, false),
        EditEvent::Commit { .. } if new_value => (true, unbegun),
        _ => return Ok(Value::Null),
    };
    let ran = Ran { command: command.to_owned(), merge_key: merge_key.to_owned(), params: params.clone(), refused: false };
    let Value::Object(mut params) = params else {
        return Err(format!("{command}: the parameters must be an object"));
    };
    if merge {
        params.insert("merge".into(), Value::from(merge_key));
        params.insert("begin".into(), Value::from(begin));
    }
    let result = app.session.execute(command, Value::Object(params)).map_err(|e| e.to_string());
    if let EditEvent::Begin { id, .. } | EditEvent::Update { id, .. } = event
        && let Some(mark) = app.edit_marks.get_mut(id)
    {
        // a refused value leaves the one the engine took last
        let refused = result.is_err();
        if !refused || !mark.ran.iter().any(|last| last.is_of(command, merge_key, &ran.params)) {
            mark.ran.retain(|last| !last.is_of(command, merge_key, &ran.params));
            mark.ran.push(Ran { refused, ..ran });
        }
    }
    result
}

/// Records the undo mark of a gesture without running a command: Begin records the mark under
/// the gesture id, Commit forgets it, Cancel reverts to it. `run` is built on it.
///
/// A cancel because the document moved under the gesture (an undo, a change by the app) only
/// forgets the mark: a revert would take that change back too.
pub(crate) fn track<V>(app: &mut FilmcraftApp, event: &EditEvent<V>) {
    match event {
        EditEvent::Begin { id, .. } => {
            let mark = app.session.undo_mark();
            app.edit_marks.insert(*id, EditMark { undo: mark, ran: Vec::new() });
        }
        EditEvent::Commit { id, .. } => {
            app.edit_marks.remove(id);
        }
        EditEvent::Cancel { id, reason, .. } => {
            if let Some(mark) = app.edit_marks.remove(id)
                && !reason.document_moved()
            {
                app.session.revert_to(mark.undo);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use craft::behavior::{CancelReason, GestureId, Mixed};
    use serde_json::json;

    use super::*;

    fn begin(id: u64) -> EditEvent<f64> {
        EditEvent::begin(GestureId::new(id), Mixed::Same(100.0), "Opacity".into(), None)
    }

    fn update(id: u64, value: f64) -> EditEvent<f64> {
        EditEvent::update(GestureId::new(id), value)
    }

    fn commit(id: u64, after: f64) -> EditEvent<f64> {
        EditEvent::commit(GestureId::new(id), Mixed::Same(100.0), after)
    }

    /// The first clip of the demo project and the opacity it holds.
    fn demo() -> (FilmcraftApp, u64) {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let clip = session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
        (FilmcraftApp::new(session, &egui::Context::default()), clip)
    }

    fn opacity(app: &FilmcraftApp, clip: u64) -> f64 {
        let sequence = app.session.active_sequence().unwrap();
        let item = sequence.find_item(filmcraft_project::ClipId(clip)).unwrap().1;
        item.effects.iter().find(|e| e.effect == "opacity").unwrap().params["opacity"].value.as_f64().unwrap()
    }

    fn set(app: &mut FilmcraftApp, clip: u64, event: &EditEvent<f64>, value: f64, merge_key: &str) {
        let params = json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": value});
        run(app, event, "effects.setParam", params, merge_key).unwrap();
    }

    /// A commit that comes alone (a text field passes on only its submitted value) is the edit, one undo step; the
    /// commit of a gesture that began runs nothing more.
    #[test]
    fn a_commit_without_its_begin_is_the_edit() {
        let (mut app, clip) = demo();
        let base = app.session.history.undo.len();
        set(&mut app, clip, &commit(7, 42.0), 42.0, "opacity");
        assert_eq!(opacity(&app, clip), 42.0);
        assert_eq!(app.session.history.undo.len(), base + 1);
        set(&mut app, clip, &begin(8), 30.0, "opacity");
        set(&mut app, clip, &commit(8, 30.0), 30.0, "opacity");
        assert_eq!(app.session.history.undo.len(), base + 2, "a begun gesture's commit adds no second step");
    }

    /// A text field that takes its last character in the pass that ends it reports only the commit: its value is
    /// applied, in the gesture's own undo step.
    #[test]
    fn a_commit_with_a_new_value_applies_it_in_the_gestures_step() {
        let (mut app, clip) = demo();
        let base = app.session.history.undo.len();
        set(&mut app, clip, &begin(1), 90.0, "opacity");
        set(&mut app, clip, &update(1, 70.0), 70.0, "opacity");
        set(&mut app, clip, &commit(1, 42.0), 42.0, "opacity");
        assert_eq!(opacity(&app, clip), 42.0);
        assert_eq!(app.session.history.undo.len(), base + 1);
        assert!(app.edit_marks.is_empty());
    }

    /// A gesture that sets two parameters, as an EQ node does, ends without running either again when neither is new.
    #[test]
    fn a_commit_is_compared_with_its_own_parameter() {
        let (mut app, clip) = demo();
        let position = |app: &mut FilmcraftApp, event: &EditEvent<f64>, param: &str, value: f64| {
            let params = json!({"clip": clip, "effect": "motion", "param": param, "value": value});
            run(app, event, "effects.setParam", params, "node").unwrap()
        };
        for event in [begin(1), update(1, 50.0)] {
            position(&mut app, &event, "scale", 50.0);
            position(&mut app, &update(1, 20.0), "rotation", 20.0);
        }
        assert_eq!(position(&mut app, &commit(1, 50.0), "scale", 50.0), Value::Null, "the scale is not new");
    }

    /// A begin the engine refused still names what the gesture edits: the value it is let go at is set, as the
    /// gesture's own undo step, also when the step before it has the same merge key.
    #[test]
    fn a_commit_after_a_refused_begin_sets_its_value() {
        let (mut app, clip) = demo();
        set(&mut app, clip, &begin(1), 90.0, "opacity");
        set(&mut app, clip, &commit(1, 90.0), 90.0, "opacity");
        let base = app.session.history.undo.len();
        let refused = json!({"clip": clip, "effect": "none", "param": "opacity", "value": 50.0});
        assert!(run(&mut app, &begin(2), "effects.setParam", refused, "opacity").is_err());
        set(&mut app, clip, &commit(2, 42.0), 42.0, "opacity");
        assert_eq!(opacity(&app, clip), 42.0);
        assert_eq!(app.session.history.undo.len(), base + 1, "the value joined the step of another gesture");
        assert!(app.edit_marks.is_empty());
    }

    /// The commit of a gesture on one clip writes nothing to another: the Clip Mixer's strip is on the clip under the
    /// playhead, which can be the next one by the time the fader is let go.
    #[test]
    fn a_commit_does_not_reach_another_clip() {
        let (mut app, clip) = demo();
        let next = app.session.active_sequence().unwrap().video_tracks[0].items[1].id.0;
        let before = opacity(&app, next);
        set(&mut app, clip, &begin(1), 90.0, &format!("opacity:{clip}"));
        set(&mut app, next, &commit(1, 42.0), 42.0, &format!("opacity:{next}"));
        assert_eq!(opacity(&app, next), before);
        assert!(app.edit_marks.is_empty());
    }

    /// A value the engine refused is not one the gesture has set: its commit tries the value again.
    #[test]
    fn a_commit_tries_a_refused_value_again() {
        let (mut app, clip) = demo();
        set(&mut app, clip, &begin(1), 90.0, "opacity");
        let refused = json!({"clip": clip, "effect": "none", "param": "opacity", "value": 50.0});
        assert!(run(&mut app, &update(1, 50.0), "effects.setParam", refused.clone(), "opacity").is_err());
        assert!(run(&mut app, &commit(1, 50.0), "effects.setParam", refused, "opacity").is_err(), "the commit was dropped");
        assert_eq!(opacity(&app, clip), 90.0);
    }

    /// An undo step per gesture, not per update: the engine merges by key, and only the gesture's
    /// begin starts a new step, so two gestures under one key stay two steps. A paused value
    /// (idle passes between updates) and a second parameter under the same key stay in the step.
    /// Escape takes back everything since the begin and leaves no step.
    #[test]
    fn each_gesture_is_its_own_undo_step() {
        let (mut app, clip) = demo();
        let start = opacity(&app, clip);
        let steps = |app: &FilmcraftApp| app.session.history.undo.len();
        let base = steps(&app);

        // two gestures under one merge key: two steps
        set(&mut app, clip, &begin(1), 90.0, "opacity");
        set(&mut app, clip, &update(1, 70.0), 70.0, "opacity");
        set(&mut app, clip, &update(1, 70.0), 70.0, "opacity"); // the value pauses: an idle pass sends it again
        track(&mut app, &commit(1, 70.0));
        assert_eq!(steps(&app), base + 1, "one gesture, one step");
        set(&mut app, clip, &begin(2), 50.0, "opacity");
        set(&mut app, clip, &update(2, 40.0), 40.0, "opacity");
        track(&mut app, &commit(2, 40.0));
        assert_eq!(steps(&app), base + 2, "the second gesture is its own step");
        assert!(app.edit_marks.is_empty(), "a commit forgets its mark");

        // several parameters of one gesture under one key: still one step
        let before = steps(&app);
        set(&mut app, clip, &begin(3), 30.0, "opacity");
        let position = json!({"clip": clip, "effect": "motion", "param": "position", "value": [530.0, 330.0]});
        run(&mut app, &update(3, 20.0), "effects.setParam", position, "opacity").unwrap();
        track(&mut app, &commit(3, 20.0));
        assert_eq!(steps(&app), before + 1);

        // Escape: back to the mark, no step
        let before = steps(&app);
        let held = opacity(&app, clip);
        set(&mut app, clip, &begin(4), 10.0, "opacity");
        set(&mut app, clip, &update(4, 5.0), 5.0, "opacity");
        assert_ne!(opacity(&app, clip), held);
        track(&mut app, &EditEvent::<f64>::cancel(GestureId::new(4), CancelReason::Escape, Some(Mixed::Same(100.0))));
        assert_eq!(opacity(&app, clip), held, "Escape restores the value at the begin");
        assert_eq!(steps(&app), before, "and leaves no undo step");
        assert_ne!(held, start, "the earlier gestures stay");
        assert!(app.edit_marks.is_empty());

        // a cancel because the document moved under the gesture keeps the document as it is
        set(&mut app, clip, &begin(5), 90.0, "opacity");
        let moved = opacity(&app, clip);
        track(&mut app, &EditEvent::<f64>::cancel(GestureId::new(5), CancelReason::HostChanged, None));
        assert_eq!(opacity(&app, clip), moved, "a document move is not taken back");
        assert!(app.edit_marks.is_empty());
    }
}
