//! The tour runtime (spec §7.2): one lesson's steps, the spotlight and card each frame, and
//! completion from executed commands and UI state. The tour only observes: it never runs a
//! command. Revealing a step's target changes UI layout only (open a panel, switch workspace).

use egui::Rect;
use serde_json::Value;

use super::lesson::{Done, Lesson, Reveal, target_matches};
use super::overlay;
use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};

/// Frames a step's target may stay unregistered (after its reveal) before the card offers Skip.
pub(crate) const MISSING_FRAMES: u32 = 30;
/// Seconds idle on a step before its hint shows.
pub(crate) const HINT_AFTER_S: f64 = 20.0;

/// What [`Tour::frame`] did this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TourEvent {
    None,
    /// The step finished (by its completion, Next or Skip) and the next one is showing.
    StepDone,
    /// The last step finished: the lesson is complete.
    LessonDone,
    /// The user left the tour.
    Exited,
}

/// A card button pressed this frame, applied after drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardAction {
    Next,
    Back,
    Skip,
    Exit,
}

/// Where the current step's target was found.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Target {
    pub rect: Rect,
    /// The floating OS window it is drawn in (`Element.window`), `None` for the main window.
    pub window: Option<usize>,
}

pub struct Tour {
    lesson: Lesson,
    step: usize,
    /// The step's reveal was applied (it is tried once per step).
    revealed: bool,
    /// Frames the step's target has been missing.
    missing_frames: u32,
    target: Option<Target>,
    /// Last input time (egui seconds) on this step, for the hint.
    active_at: Option<f64>,
    /// The step whose card took focus and was announced.
    focused_step: Option<(usize, bool)>,
    /// Commands seen since the tour started (from `Session::take_executed`).
    commands_seen: usize,
    /// The step's state check held when the step began, and has not been false since: it must
    /// turn false and true again before it completes the step. `None` until taken.
    stale: Option<bool>,
    /// The workspace and layout the user had before the first reveal, put back when
    /// the tour ends (spec §7.8: nothing a tour changes is kept).
    home: Option<(String, crate::dock::Layout)>,
    /// Card buttons pressed while drawing.
    pub(crate) pressed: Option<CardAction>,
}

impl Tour {
    pub fn start(lesson: &Lesson) -> Tour {
        let mut lesson = lesson.clone();
        // a card written for quiet narration replaces its text when the voice cannot speak
        if lesson.steps.iter().any(|s| s.no_speech_text.is_some()) && !speech() {
            for s in &mut lesson.steps {
                if let Some(t) = s.no_speech_text.take() {
                    s.text = t;
                }
            }
        }
        Tour {
            lesson,
            step: 0,
            revealed: false,
            missing_frames: 0,
            target: None,
            active_at: None,
            focused_step: None,
            commands_seen: 0,
            stale: None,
            home: None,
            pressed: None,
        }
    }

    /// The step shown, from 0.
    pub fn step(&self) -> usize {
        self.step
    }

    pub fn lesson(&self) -> &Lesson {
        &self.lesson
    }

    /// The current step's target rect, when it was found this frame.
    pub fn target_rect(&self) -> Option<Rect> {
        self.target.map(|t| t.rect)
    }

    /// The current step names a target that could not be found or revealed in time.
    pub fn target_missing(&self) -> bool {
        self.missing_frames >= MISSING_FRAMES
    }

    /// Commands the tour has observed running.
    pub fn commands_seen(&self) -> usize {
        self.commands_seen
    }

    /// Go to the previous step.
    pub fn back(&mut self) {
        if self.step > 0 {
            self.go_to(self.step - 1);
        }
    }

    /// Leave the step without completing it.
    pub fn skip(&mut self) -> TourEvent {
        self.advance()
    }

    /// Leave the tour.
    pub fn exit(&mut self) -> TourEvent {
        TourEvent::Exited
    }

    fn go_to(&mut self, step: usize) {
        self.step = step;
        self.revealed = false;
        self.missing_frames = 0;
        self.target = None;
        self.active_at = None;
        self.stale = None;
    }

    /// The tour is over (finished, exited or failed): put back the workspace a reveal replaced.
    pub fn end(&mut self, app: &mut FilmcraftApp) {
        if let Some((name, layout)) = self.home.take() {
            app.show_workspace(&name);
            app.ui.dock = layout;
        }
    }

    /// Where the current step's target was found: `Some(window)` for a floating OS window.
    pub fn target_window(&self) -> Option<Option<usize>> {
        self.target.map(|t| t.window)
    }

    fn advance(&mut self) -> TourEvent {
        if self.step + 1 >= self.lesson.steps.len() {
            return TourEvent::LessonDone;
        }
        self.go_to(self.step + 1);
        TourEvent::StepDone
    }

    /// Run one frame: observe, complete, find the target and draw. Call after the panels have
    /// drawn, so the automation registry holds this frame's elements.
    pub fn frame(&mut self, ctx: &egui::Context, app: &mut FilmcraftApp) -> TourEvent {
        let executed = app.session.take_executed();
        self.commands_seen += executed.len();
        let Some(step) = self.lesson.steps.get(self.step).cloned() else { return TourEvent::LessonDone };
        // a state check completes the step only on a change to true while the step is shown
        let holds = state_holds(&step.done, app);
        let stale = holds && self.stale.unwrap_or(true);
        self.stale = Some(stale);
        if command_seen(&step.done, &executed) || (holds && !stale) {
            return self.advance();
        }
        let first_pass = ctx.current_pass_index() == 0;
        let now = ctx.input(|i| i.time);
        if first_pass && (self.active_at.is_none() || ctx.input(|i| !i.events.is_empty())) {
            self.active_at = Some(now);
        }
        self.target = step.target.as_deref().and_then(|pattern| find(app, pattern));
        if step.target.is_some() && self.target.is_none() {
            if !self.revealed {
                self.revealed = true;
                if let Some(reveal) = &step.reveal {
                    // any reveal (a panel opened, a workspace shown) changes the layout: keep the
                    // one before the first, to put back when the tour ends
                    if self.home.is_none() {
                        self.home = Some((app.ui.workspace.clone(), app.ui.dock.clone()));
                    }
                    apply_reveal(app, reveal);
                    ctx.request_repaint();
                }
            }
            if first_pass {
                self.missing_frames = self.missing_frames.saturating_add(1);
            }
            ctx.request_repaint();
        } else {
            self.missing_frames = 0;
        }
        let idle = now - self.active_at.unwrap_or(now);
        let show_hint = step.hint.is_some() && idle >= HINT_AFTER_S;
        if step.hint.is_some() && !show_hint {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((HINT_AFTER_S - idle).max(0.1)));
        }
        // focus moves when the step changes, and once more when the card switches to Skip
        let focus_key = (self.step, self.target_missing());
        let take_focus = self.focused_step != Some(focus_key);
        self.focused_step = Some(focus_key);
        let card = overlay::Card {
            step: &step,
            index: self.step,
            total: self.lesson.steps.len(),
            target: self.target,
            missing: self.target_missing(),
            manual: accepts_next(&step.done),
            show_hint,
            take_focus,
            focus_card: self.target_missing() || step.done == Done::Next,
        };
        self.pressed = overlay::draw(ctx, app, &card);
        match self.pressed.take() {
            Some(CardAction::Next | CardAction::Skip) => self.skip(),
            Some(CardAction::Back) => {
                self.back();
                TourEvent::None
            }
            Some(CardAction::Exit) => self.exit(),
            None => TourEvent::None,
        }
    }
}

/// Whether the demo narration is real speech. Asked once: the answer synthesizes the script.
fn speech() -> bool {
    static SPEECH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SPEECH.get_or_init(filmcraft_engine::learn_demo::speech_available)
}

/// Whether the step offers Next (it completes manually).
fn accepts_next(done: &Done) -> bool {
    match done {
        Done::Next => true,
        Done::Any(v) => v.iter().any(accepts_next),
        _ => false,
    }
}

/// The target in this frame's elements, else last frame's.
fn find(app: &FilmcraftApp, pattern: &str) -> Option<Target> {
    let auto = &app.auto;
    auto.elements
        .iter()
        .chain(auto.previous.iter())
        .find(|e| target_matches(pattern, &e.id))
        .map(|e| Target { rect: Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])), window: e.window })
}

fn apply_reveal(app: &mut FilmcraftApp, reveal: &Reveal) {
    match reveal {
        Reveal::Panel(name) => match PanelKind::from_name(name) {
            Some(p) => app.show_panel(p),
            None => log::warn!("lesson reveals unknown panel `{name}`"),
        },
        Reveal::Workspace(name) => {
            if app.ui.workspace != *name {
                app.show_workspace(name);
            }
        }
    }
}

/// A command `done` waits for ran since the last frame.
pub(crate) fn command_seen(done: &Done, executed: &[(String, Value)]) -> bool {
    match done {
        Done::Command { id, params } => executed.iter().any(|(ran, got)| ran == id && params.as_ref().is_none_or(|want| subset(want, got))),
        Done::Any(v) => v.iter().any(|d| command_seen(d, executed)),
        _ => false,
    }
}

/// A state check in `done` (tool, workspace, panel, selection, playhead) holds now.
pub(crate) fn state_holds(done: &Done, app: &FilmcraftApp) -> bool {
    match done {
        Done::Next | Done::Command { .. } => false,
        Done::Tool(name) => crate::state::Tool::from_name(name) == Some(app.ui.tool),
        Done::Workspace(name) => app.ui.workspace == *name,
        Done::PanelVisible(name) => PanelKind::from_name(name).is_some_and(|p| app.ui.dock.is_visible(p)),
        Done::SelectionNonEmpty => !app.session.state.selection.is_empty(),
        Done::PlayheadInRange { from, to } => {
            let s = app.session.playhead().0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
            (*from..=*to).contains(&s)
        }
        Done::Any(v) => v.iter().any(|d| state_holds(d, app)),
    }
}

/// `want` is `got`, or (for objects) each of its keys is in `got` with a matching value.
fn subset(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w.iter().all(|(k, v)| g.get(k).is_some_and(|gv| subset(v, gv))),
        _ => want == got,
    }
}
