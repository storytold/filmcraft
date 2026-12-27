//! The Program monitor's 360 view tool: when the selected clip is a 360 recording showing its
//! Flat view, the Program picture *is* the camera's view, so a drag on the picture turns the
//! virtual camera instead of panning the canvas, and the wheel over the picture zooms the
//! camera's field of view. The tool holds the gesture's state between passes (it has no access
//! to the app); the monitor polls [`drive`] after every canvas pass, and its writes go through
//! [`crate::value_edit::run`] so one gesture — drag or wheel — is one undo step, Escape takes it
//! back, and the transform handles stand aside while the tool holds the picture.

use craft::behavior::{CancelReason, EditEvent, GestureId, Mixed, WheelPhase, kurbo::Rect};
use craft::ui::canvas::{CanvasSpace, CanvasTool, ToolAction, ToolContext, ToolPath, ToolPointer};
use craft::ui::primitives::Draw;
use filmcraft_project::ClipId;
use filmcraft_project::insta360::{FOV_MAX, FOV_MIN, PITCH_LIMIT};
use serde_json::json;

use crate::FilmcraftApp;
use crate::panels::monitor::{Which, runtime, runtime_mut};
use crate::panels::reframe;

/// The merge key of a 360 view gesture: the engine appends it to its own `360View:{clip}` key,
/// so one drag (or one wheel gesture) is one undo step.
const MERGE: &str = "view360";

/// The picture drag tool. Every press is a new gesture: it anchors at the press and, while the
/// drag runs, holds the delta from the anchor; the monitor polls the state after every pass
/// ([`drive`]) and turns it into the camera's writes.
#[derive(Clone, Debug, Default)]
pub(crate) struct View360Tool {
    /// The anchor of the gesture in progress, on screen.
    start: Option<egui::Pos2>,
    /// The delta of the drag in progress, in screen points.
    dragging: Option<egui::Vec2>,
    /// The final delta of the released gesture, taken by [`drive`] once.
    finished: Option<egui::Vec2>,
    /// Why the gesture was cancelled, for [`drive`] to revert with.
    cancelled: Option<CancelReason>,
    /// The id of the gesture this tool last held; every press numbers a new one.
    id: u64,
    /// The view's angles when the gesture began — yaw, pitch and the field of view — captured on
    /// its first drag sample, so the drag maps the screen onto the angles it started from.
    base: Option<(f64, f64, f64)>,
    /// Whether the gesture's first write ran (a `Begin` went out): only then is there an undo mark
    /// to commit or revert.
    began: bool,
}

impl CanvasTool for View360Tool {
    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        // every press is a new gesture: the previous one is gone, whatever state it left
        self.start = None;
        self.dragging = None;
        self.finished = None;
        self.cancelled = None;
        self.base = None;
        self.began = false;
        self.id += 1;
        let inside = cx.space().is_some_and(|space| {
            let at = space.view.to_doc(pointer.pos);
            space.document().is_some_and(|doc| (0.0..doc.width).contains(&at.x) && (0.0..doc.height).contains(&at.y))
        });
        if inside {
            self.start = Some(pointer.pos);
            ToolAction::Claimed
        } else {
            ToolAction::Ignored
        }
    }

    fn drag(&mut self, pointer: &ToolPointer, _: &mut ToolContext<'_>) {
        if let Some(start) = self.start {
            self.dragging = Some(pointer.pos - start);
        }
    }

    fn release(&mut self, _: &ToolPointer, _: &mut ToolContext<'_>) {
        if let Some(delta) = self.dragging.take() {
            self.finished = Some(delta);
        }
        self.start = None;
    }

    fn cancel(&mut self, reason: CancelReason, _: &mut ToolContext<'_>) {
        // a cancelled gesture keeps its writes' mark so `drive` can revert to the anchor
        self.dragging = None;
        self.start = None;
        self.cancelled = Some(reason);
    }

    fn paint(&self, _: &Draw<'_>, _: &ToolContext<'_>) {}

    fn command_form(&self) -> ToolPath {
        ToolPath::Command("clip.360View")
    }
}

/// The selected clip the tool acts on: a 360 one whose view is one a drag turns — Flat, the
/// tiny planet or the crystal ball, every mode but the equirect one, where the Program picture
/// *is* the sphere rather than the camera's aim. None for any other selection.
pub(crate) fn target(app: &mut FilmcraftApp) -> Option<ClipId> {
    let clip = reframe::target_360(app)?;
    let Ok(info) = app.session.execute("clip.360Info", json!({"clip": clip.0})) else { return None };
    reframe::View::of(&info).aims().then_some(clip)
}

/// The gesture state machine, polled after every Program monitor pass with the clip it turns and
/// the picture's width on screen. A drag turns the camera: dragging moves the world with the
/// pointer, so a drag to the right pans the camera left, and the degrees per screen point are the
/// field of view over the picture's width. The gesture's first write opens its undo step
/// ([`MERGE`]); the release commits it; Escape reverts to the anchor.
pub(crate) fn drive(app: &mut FilmcraftApp, which: Which, clip: ClipId, width: f32) {
    enum Ev {
        Idle,
        Drag(egui::Vec2),
        Finish(egui::Vec2),
        Cancel(CancelReason),
    }
    let (ev, id, began) = {
        let tool = &mut runtime_mut(app, which).view360_tool;
        let id = GestureId::new(tool.id);
        let began = tool.began;
        let ev = if let Some(f) = tool.finished.take() {
            Ev::Finish(f)
        } else if let Some(d) = tool.dragging {
            Ev::Drag(d)
        } else if let Some(r) = tool.cancelled.take() {
            Ev::Cancel(r)
        } else {
            tool.base = None;
            tool.began = false;
            Ev::Idle
        };
        (ev, id, began)
    };
    let (delta, finishing) = match ev {
        Ev::Idle => return,
        Ev::Cancel(reason) => {
            crate::value_edit::track(app, &EditEvent::<()>::cancel(id, reason, None));
            return;
        }
        Ev::Drag(d) => (d, false),
        Ev::Finish(f) => (f, true),
    };
    if !began && delta.length() < 0.5 {
        // a press that never became a drag: nothing was written, nothing to commit or revert
        return;
    }
    // the angles the gesture started from, captured on its first meaningful sample
    let base = match runtime(app, which).view360_tool.base {
        Some(base) => base,
        None => {
            let Ok(info) = app.session.execute("clip.360Info", json!({"clip": clip.0})) else { return };
            let view = reframe::View::of(&info);
            let base = (view.yaw, view.pitch, view.fov);
            runtime_mut(app, which).view360_tool.base = Some(base);
            base
        }
    };
    let deg_per_px = base.2 / f64::from(width.max(1.0));
    let yaw = base.0 - f64::from(delta.x) * deg_per_px;
    let pitch = (base.1 + f64::from(delta.y) * deg_per_px).clamp(-f64::from(PITCH_LIMIT), f64::from(PITCH_LIMIT));
    let event = if began { EditEvent::update(id, ()) } else { EditEvent::begin(id, Mixed::Same(()), tl!("360 view").into(), None) };
    let params = json!({"clip": clip.0, "yaw": yaw, "pitch": pitch});
    if let Err(err) = crate::value_edit::run(app, &event, "clip.360View", params, MERGE) {
        app.ui.status = err;
        return;
    }
    runtime_mut(app, which).view360_tool.began = true;
    if finishing {
        // the commit only ends the gesture: the mark goes, the writes stay one undo step
        crate::value_edit::track(app, &EditEvent::<()>::commit(id, Mixed::Same(()), ()));
    }
}

/// Ends whatever gesture the tool still holds when the picture stops being a 360 clip's Flat view
/// (the mode toggled, the selection changed): a begun gesture commits — its writes stay, one undo
/// step — and the state goes. Cheap when the tool holds nothing.
pub(crate) fn end(app: &mut FilmcraftApp, which: Which) {
    let tool = &mut runtime_mut(app, which).view360_tool;
    if tool.began || tool.dragging.is_some() || tool.finished.is_some() || tool.cancelled.is_some() {
        // the id goes with the gesture: the mark it opened stands under it
        let id = GestureId::new(tool.id);
        *tool = View360Tool::default();
        crate::value_edit::track(app, &EditEvent::<()>::commit(id, Mixed::Same(()), ()));
    }
}

/// The canvas's wheel share over the 360 picture: a share that started inside the document
/// zooms the camera's field of view (claimed here, so the canvas keeps nothing of it); one
/// outside belongs to the canvas — a fitted picture's scrolling room. Alt + wheel never
/// arrives here: under the monitor's Scroll scheme it stays the canvas's own zoom.
pub(crate) fn wheel(app: &mut FilmcraftApp, ui: &egui::Ui, clip: ClipId, space: &CanvasSpace, doc: Rect) {
    let Some(wheel) = space.wheel() else { return };
    if wheel.scroll.y == 0.0 {
        return;
    }
    let inside = wheel.at.is_none_or(|at| {
        let point = space.view.to_doc(at);
        doc.x0 <= point.x && point.x < doc.x1 && doc.y0 <= point.y && point.y < doc.y1
    });
    if inside && space.claim_wheel(ui.ctx(), wheel.scroll) {
        zoom_fov(app, clip, wheel.scroll.y, wheel.phase == WheelPhase::Start);
    }
}

/// The wheel share over the picture zooms the camera's field of view, composing with the view it
/// holds; the body claims the share, so the canvas keeps nothing of the gesture. One wheel
/// gesture is one undo step: `begin` on its first share opens the step, the rest merge into it.
pub(crate) fn zoom_fov(app: &mut FilmcraftApp, clip: ClipId, scroll_y: f32, begin: bool) {
    let Ok(info) = app.session.execute("clip.360Info", json!({"clip": clip.0})) else { return };
    let fov = reframe::View::of(&info).fov;
    let fov = (fov * (-f64::from(scroll_y) * 0.002).exp()).clamp(f64::from(FOV_MIN), f64::from(FOV_MAX));
    reframe::command(app, "clip.360View", json!({"clip": clip.0, "fov": fov, "merge": true, "begin": begin}));
}
