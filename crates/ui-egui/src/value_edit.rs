//! Value gestures as undo steps: one gesture is one undo step, however many updates it sends.

use craft::behavior::EditEvent;
use filmcraft_engine::UndoMark;
use serde_json::Value;

use crate::FilmcraftApp;

/// A begun gesture: the state before it, and the command and parameters [`run`] last ran for it, for each `param`
/// (an EQ node sets its frequency and gain in one gesture).
pub(crate) struct EditMark {
    undo: UndoMark,
    ran: Vec<(String, Value)>,
}

impl EditMark {
    /// The last run of `command` for the `param` that `params` name.
    fn last_run(&mut self, command: &str, params: &Value) -> Option<&mut Value> {
        self.ran.iter_mut().find(|(ran, with)| ran == command && with.get("param") == params.get("param")).map(|(_, with)| with)
    }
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
    let new_value = match event {
        EditEvent::Commit { id, .. } => app.edit_marks.get_mut(id).and_then(|mark| mark.last_run(command, &params).map(|with| *with != params)),
        _ => None,
    };
    track(app, event);
    let (merge, begin) = match event {
        EditEvent::Begin { .. } => (true, true),
        EditEvent::Update { .. } => (true, false),
        EditEvent::Set { .. } => (false, false),
        EditEvent::Commit { .. } if commit_only => (false, false),
        EditEvent::Commit { .. } if new_value == Some(true) => (true, false),
        _ => return Ok(Value::Null),
    };
    if let EditEvent::Begin { id, .. } | EditEvent::Update { id, .. } = event
        && let Some(mark) = app.edit_marks.get_mut(id)
    {
        match mark.last_run(command, &params) {
            Some(with) => *with = params.clone(),
            None => mark.ran.push((command.to_owned(), params.clone())),
        }
    }
    let Value::Object(mut params) = params else {
        return Err(format!("{command}: the parameters must be an object"));
    };
    if merge {
        params.insert("merge".into(), Value::from(merge_key));
        params.insert("begin".into(), Value::from(begin));
    }
    app.session.execute(command, Value::Object(params)).map_err(|e| e.to_string())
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
