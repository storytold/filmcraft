//! Value gestures as undo steps: one gesture is one undo step, however many updates it sends.

use craft::behavior::EditEvent;
use serde_json::Value;

use crate::FilmcraftApp;

/// Runs one edit event of a value gesture through `command`. Begin records `session.undo_mark()`
/// and runs the command with `begin: true, merge: merge_key`; Update runs it with
/// `merge: merge_key`; Commit forgets the mark; Cancel (Escape) reverts to the mark with no undo
/// step. A `Set` is a step of its own: the command runs once, unmerged. So is a Commit whose
/// gesture this never began (a caller that passes on only the committed value, as a text field
/// submitted with Enter): its value is the edit, where a begun gesture's commit only ends it.
///
/// `params` carries no `merge` or `begin` key; the gesture owns both.
pub(crate) fn run<V>(app: &mut FilmcraftApp, event: &EditEvent<V>, command: &str, params: Value, merge_key: &str) -> Result<Value, String> {
    let commit_only = matches!(event, EditEvent::Commit { id, .. } if !app.edit_marks.contains_key(id));
    track(app, event);
    let (merge, begin) = match event {
        EditEvent::Begin { .. } => (true, true),
        EditEvent::Update { .. } => (true, false),
        EditEvent::Set { .. } => (false, false),
        EditEvent::Commit { .. } if commit_only => (false, false),
        _ => return Ok(Value::Null),
    };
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
            app.edit_marks.insert(*id, mark);
        }
        EditEvent::Commit { id, .. } => {
            app.edit_marks.remove(id);
        }
        EditEvent::Cancel { id, reason, .. } => {
            if let Some(mark) = app.edit_marks.remove(id)
                && !reason.document_moved()
            {
                app.session.revert_to(mark);
            }
        }
        _ => {}
    }
}

/// One primary press, in the window it began in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Press {
    viewport: egui::ViewportId,
    /// The frame it began in.
    began: u64,
}

/// The latest primary press, kept until the frame after its release: a check box that a drag reaches as the button
/// comes up is set then, and the box the drag began on can follow a frame later.
#[derive(Default)]
pub(crate) struct Presses {
    /// The press and the last frame that belongs to it.
    latest: Option<(Press, u64)>,
}

impl egui::Plugin for Presses {
    fn debug_name(&self) -> &'static str {
        "filmcraft.presses"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let (viewport, frame) = (ctx.viewport_id(), ctx.cumulative_frame_nr());
        let (pressed, down, released) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released()));
        if pressed {
            self.latest = Some((Press { viewport, began: frame }, frame + 1));
        } else if (down || released)
            && let Some((press, last)) = &mut self.latest
            && press.viewport == viewport
        {
            *last = frame + 1;
        }
    }
}

impl Presses {
    fn current(&self, ctx: &egui::Context) -> Option<Press> {
        self.latest.filter(|(press, last)| press.viewport == ctx.viewport_id() && ctx.cumulative_frame_nr() <= *last).map(|(press, _)| press)
    }
}

/// Runs `edit`, the change of a check box. A drag across check boxes sets each with an edit of its own, in whichever
/// panel or command it belongs to: the steps one press makes here are joined into one, unless another edit came between.
pub(crate) fn one_step_per_press(app: &mut FilmcraftApp, ctx: &egui::Context, edit: impl FnOnce(&mut FilmcraftApp)) {
    let before = app.session.undo_mark();
    edit(app);
    if app.session.undo_mark() == before {
        return;
    }
    let press = ctx.plugin_or_default::<Presses>().lock().current(ctx);
    if press.is_some_and(|press| app.press_step == Some((press, before))) {
        app.session.join_since(before);
    }
    app.press_step = press.map(|press| (press, app.session.undo_mark()));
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

    /// The steps check boxes make under one press are one undo step, whichever panel runs first: a panel that changes
    /// nothing on the release frame leaves the press to the one after it, and a first change on that frame begins the
    /// step. The next press, an edit in between and a change without a press keep their own steps.
    #[test]
    fn the_check_boxes_of_one_press_are_one_undo_step() {
        let ctx = egui::Context::default();
        ctx.plugin_or_default::<Presses>();
        let at = egui::pos2(10.0, 10.0);
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let (mut app, clip) = demo();
        let steps = |app: &FilmcraftApp| app.session.history.undo.len();
        // one frame with `events`, in which each panel in turn runs its change, if it has one
        let frame = |app: &mut FilmcraftApp, events: Vec<egui::Event>, panels: &[Option<f64>]| {
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                for value in panels {
                    one_step_per_press(app, ui.ctx(), |app| {
                        if let Some(value) = value {
                            let params = json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": value});
                            app.session.execute("effects.setParam", params).unwrap();
                        }
                    });
                }
            });
            out.textures_delta.clear();
        };
        let start = opacity(&app, clip);
        let base = steps(&app);

        frame(&mut app, vec![egui::Event::PointerMoved(at), button(true)], &[None, None]);
        frame(&mut app, vec![], &[None, Some(90.0)]);
        frame(&mut app, vec![], &[None, None]);
        frame(&mut app, vec![button(false)], &[None, Some(80.0)]);
        frame(&mut app, vec![], &[Some(70.0), None]); // the box the drag began on follows a frame later
        assert_eq!(steps(&app), base + 1, "one press");
        app.session.undo();
        assert_eq!(opacity(&app, clip), start);

        frame(&mut app, vec![button(true)], &[None, None]);
        frame(&mut app, vec![button(false)], &[None, Some(60.0)]);
        frame(&mut app, vec![], &[Some(50.0), None]);
        assert_eq!(steps(&app), base + 1, "the first change is on the release frame");

        frame(&mut app, vec![button(true)], &[None, None]);
        frame(&mut app, vec![button(false)], &[Some(40.0), None]);
        assert_eq!(steps(&app), base + 2, "the next press is its own step");

        frame(&mut app, vec![button(true)], &[Some(30.0), None]);
        app.session.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "rotation", "value": 5.0})).unwrap();
        frame(&mut app, vec![button(false)], &[Some(20.0), None]);
        assert_eq!(steps(&app), base + 5, "an edit in between is not taken into the press");

        for _ in 0..3 {
            frame(&mut app, vec![], &[None, None]);
        }
        frame(&mut app, vec![], &[Some(15.0), None]);
        frame(&mut app, vec![], &[Some(10.0), None]);
        assert_eq!(steps(&app), base + 7, "changes without a press");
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
