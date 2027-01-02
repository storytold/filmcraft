//! Programmatic control of the running app (agents, tests, MCP bridge): FilmCraft's method table
//! over the framework's control channel.
//!
//! A transport (TCP in the desktop app, a channel in tests) sends [`ControlRequest`]s; the logic
//! pass takes them from the app's `craft::automation::ControlChannel`, runs [`handle`] on each and
//! settles the [`Reply`] (`app/control.rs`): at once, once injected input has been processed, or
//! once a screenshot completes.
//!
//! Methods:
//! - `engine.execute {command, params}` / `ui.menu.invoke {id, params?}`: run any engine or UI command
//! - `engine.commands`: list engine commands; `ui.menu.list`: every menu item
//!   `{id, label, path, shortcut, enabled, checked?, params?}`
//! - `ui.inspect`: UI state, keyboard focus and the open dialogs
//! - `ui.elements {prefix?}`: the keyed nodes of the window's access tree, `{id, rect, label}`
//! - `ui.set {tool?, workspace?, mode?, theme?, focused?, playbackRes?, cpuPreview?, timeline?:{pps,scroll}, …}`;
//!   the hold keys go to `control_holds::set`
//! - `ui.panel.show {panel}` / `ui.panel.close {panel}`, `ui.docking`, `perf.stats`
//! - `ui.click`, `ui.move`, `ui.wheel`, `ui.key`, `ui.release`, `ui.type`, `ui.ime`, `ui.drop`,
//!   `ui.focus`, `ui.capsLock`: injected input (`craft::automation::synthetic`)
//! - `ui.drag {from:{id|x,y}, to:{id|x,y}, steps?, modifiers?}`: a press held through `steps`
//!   moves and released at `to`
//! - `ui.scroll {id | x,y, dx, dy, modifiers?}`: a wheel turn at a point
//! - `ui.find`, `ui.accessTree`, `ui.dialog.set|confirm|cancel`, `ui.window` (desktop)
//! - `ui.timeline.hit {x, y, modifiers?}`: what the timeline shows at a point (track, clip, edge,
//!   time) and `kind`, the trim a press of the current tool with `modifiers` starts there
//! - `ui.timeline.locate {clip, edge?}`: screen point of a clip body/edge (for drags)
//! - `ui.playback {action: play|stop|toggle, speed?}`
//! - `ui.screenshot {path?, panel? | id? | region?}`: PNG of the window (or a part of it)
//! - `ui.pick {files | folder | save | cancel}`, `ui.fileDrag`, `ui.debug.job`, `ui.debug.injectPanic`
//! - `ui.resize {width, height}` (answered once a frame at that size was presented, `app/control.rs`) / `app.quit`

use std::sync::atomic::{AtomicU64, Ordering};

use craft::automation::Reply;
use craft::automation::screenshot::ScreenshotParams;
use craft::automation::synthetic::{At, Click, Move, Release};
use craft::ui::runtime::windows::{Released, WindowHost};
use egui::ViewportId;
use serde_json::{Map, Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::state::{Mode, PlaybackRes, Tool};

/// A control request; the type is the framework's, kept at this path for the transports and the
/// test drivers that build requests.
pub use craft::automation::ControlRequest;

/// Most pointer moves one `ui.drag` may ask for: each is a pass of its own.
const MAX_DRAG_STEPS: u64 = 1_024;

/// The `ui.set` keys that no longer exist, with what a caller uses instead. A request that names
/// one is refused whole, so a stale script learns it instead of seeing a success that set nothing.
const RETIRED_SET_KEYS: [(&str, &str); 3] = [
    ("projectPanel", "drive the Project panel through its `projectPanel.*` commands (`ui.menu.invoke`)"),
    ("clipDialog", "set the open dialog's fields with `ui.dialog.set`"),
    ("menuDialog", "set the open dialog's fields with `ui.dialog.set`"),
];

/// The token of the next `ui.screenshot`: tokens must differ from every pending one, and a
/// process-wide count never repeats.
static NEXT_SCREENSHOT: AtomicU64 = AtomicU64::new(1);

/// Read a pointer repetition count, using `default` when `key` is absent or null.
///
/// Reject non-integer, negative and above-`maximum` values; raise accepted counts to `minimum`.
fn bounded_repetitions(params: &Value, key: &str, default: u64, minimum: u64, maximum: u64) -> Result<u64, String> {
    // The MCP bridge serializes omitted optional counts as null.
    let value = match params.get(key) {
        None | Some(Value::Null) => default,
        Some(value) => value.as_u64().ok_or_else(|| format!("`{key}` must be a non-negative integer"))?,
    };
    if value > maximum {
        return Err(format!("`{key}` must not exceed {maximum}"));
    }
    Ok(value.max(minimum))
}

fn ok(v: Value) -> Reply {
    Reply::from_result(Ok(v))
}

fn err(e: impl std::fmt::Display) -> Reply {
    Reply::from_result(Err(e.to_string()))
}

/// FilmCraft's monitors take screen points: no canvas maps document coordinates, so a request in
/// document coordinates is refused by the framework (`synthetic::NO_DOCUMENT`).
fn no_document(_page: usize, _at: egui::Pos2) -> Option<egui::Pos2> {
    None
}

/// Modifier flags from `{modifiers: {ctrl, command, shift, alt}}` (or the same keys at the top
/// level), as the OS would report them pressed.
fn modifiers(p: &Value) -> egui::Modifiers {
    let m = p.get("modifiers").unwrap_or(p);
    let b = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
    as_pressed(egui::Modifiers { alt: b("alt"), ctrl: b("ctrl"), shift: b("shift"), mac_cmd: cfg!(target_os = "macos") && b("command"), command: b("command") })
}

/// `m` as egui-winit reports a physical press: off macOS Control is the primary modifier, so
/// `ctrl` and `command` are one key and a press of either carries both. A synthetic `Ctrl+Z` then
/// matches a `Cmd+Z` binding exactly as the real key does (#245).
fn as_pressed(mut m: egui::Modifiers) -> egui::Modifiers {
    if !cfg!(target_os = "macos") && (m.ctrl || m.command) {
        m.ctrl = true;
        m.command = true;
    }
    m
}

/// The modifier fields of `p` (`modifiers`, or `shift`, `alt`, `command`, `ctrl` at the top
/// level), copied as they are, for a request the adapter hands on to the framework, whose
/// validator reads them.
fn modifier_fields(p: &Value) -> Map<String, Value> {
    ["modifiers", "shift", "alt", "command", "ctrl"].into_iter().filter_map(|k| p.get(k).map(|v| (k.to_owned(), v.clone()))).collect()
}

/// While Preferences is modal, its own window receives the interaction. The next request after dismissal
/// goes back to the editor, even if the native window is still being torn down.
fn input_window(app: &FilmcraftApp) -> ViewportId {
    app.ui.settings.as_ref().map_or(ViewportId::ROOT, |draft| draft.viewport)
}

/// The host tracks holds per window. A release only queues events where the named input is held.
fn release(app: &FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(), String> {
    let host = WindowHost::of(ctx);
    let window = input_window(app);
    let release = Release::from_params(p)?;
    release.inject(&host, window, &no_document)?;
    if window != ViewportId::ROOT {
        // A named control belongs to Preferences. Never move the editor pointer to its bounds.
        let at = match release.at {
            Some(At::Screen(pos)) => Some(pos),
            _ => None,
        };
        host.inject_release(ViewportId::ROOT, at, release.released);
    }
    Ok(())
}

/// Let the last pass of a closing Preferences window drain its own held input before its id can be reused.
pub(crate) fn close_input(app: &mut FilmcraftApp, host: &WindowHost, window: ViewportId) {
    if app.control_drag.as_ref().is_some_and(|drag| drag.window == window) {
        app.control_drag = None;
        app.control_drag_withdrawn = true;
    }
    host.inject_release(window, None, Released::All);
}

/// The screen rect of the one node the window's access tree (of the last presented frame) reports
/// with automation key `key`.
fn keyed_rect(ctx: &egui::Context, window: ViewportId, key: &str) -> Result<egui::Rect, String> {
    let tree = WindowHost::of(ctx).access_tree_view(window).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
    rect_in(&tree, key)
}

/// The rect of the one node of `tree` keyed `key`.
fn rect_in(tree: &craft::ui::runtime::egui::access::AccessTree, key: &str) -> Result<egui::Rect, String> {
    match tree.find_key(key).as_slice() {
        [one] => tree
            .bounds_of(*one)
            .filter(|r| r.is_finite() && r.width() > 0.0 && r.height() > 0.0)
            .ok_or_else(|| format!("element `{key}` has no place on the screen")),
        [] => Err(format!("no element `{key}` (see ui.elements)")),
        many => Err(format!("{} elements are keyed `{key}`", many.len())),
    }
}

/// The window that shows the one node keyed `key`, and its rect in that window's coordinates: the main window's,
/// Preferences or a floating panel in its own OS window.
fn keyed_place(app: &FilmcraftApp, ctx: &egui::Context, key: &str) -> Result<(ViewportId, egui::Rect), String> {
    let host = WindowHost::of(ctx);
    let main = host.access_tree_view(ViewportId::ROOT).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
    if !main.find_key(key).is_empty() {
        return rect_in(&main, key).map(|rect| (ViewportId::ROOT, rect));
    }
    for viewport in std::iter::once(input_window(app)).filter(|&v| v != ViewportId::ROOT).chain(app.dock_windows.iter().map(|(_, v)| *v)) {
        if let Some(tree) = host.access_tree_view(viewport)
            && !tree.find_key(key).is_empty()
        {
            return rect_in(&tree, key).map(|rect| (viewport, rect));
        }
    }
    Err(format!("no element `{key}` (see ui.elements)"))
}

/// Resolve a point from `{id, fx?, fy?}` (a fraction of the keyed element's rect, its centre by
/// default) or `{x, y}`.
fn point(ctx: &egui::Context, window: ViewportId, p: &Value) -> Result<egui::Pos2, String> {
    if let Some(id) = p.get("id").and_then(Value::as_str) {
        let rect = keyed_rect(ctx, window, id)?;
        let fraction = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(0.5) as f32;
        return Ok(egui::pos2(rect.min.x + rect.width() * fraction("fx"), rect.min.y + rect.height() * fraction("fy")));
    }
    let x = p.get("x").and_then(Value::as_f64).ok_or("need `id` or `x`,`y`")?;
    let y = p.get("y").and_then(Value::as_f64).ok_or("need `y`")?;
    Ok(egui::pos2(x as f32, y as f32))
}

/// `ui.drag`: a press at `from` held through `steps` moves that end at `to`, the release there,
/// and then the drag's modifiers let go. Every step is validated before any is queued, so a
/// refused drag leaves nothing half-queued.
///
/// The steps are not queued all at once: a scrub that holds the pointer (craft-ui
/// `pointer_hold`) puts the system pointer back at the press point after each frame on
/// Windows and X11, and locks it on macOS and Wayland, so absolute positions queued ahead
/// would be read from the press point again each step and overshoot, or be swallowed while
/// locked. Instead [`ControlDrag`] queues one step at a time and, before the next, obeys
/// the viewport's `CursorPosition`/`CursorGrab` commands as a desktop would: the hand moves
/// by each step's increment from wherever the system pointer was put, and while it is locked
/// the step is raw `MouseMoved` motion. The app advances the drag in its control step
/// (`drain_control`) and holds later requests and the reply until it finishes.
fn drag(app: &mut FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(), String> {
    if app.control_drag.is_some() {
        return Err("a ui.drag is already running".into());
    }
    let (Some(from), Some(to)) = (p.get("from"), p.get("to")) else { return Err("need `from` and `to`".into()) };
    let window = input_window(app);
    let (a, b) = (point(ctx, window, from)?, point(ctx, window, to)?);
    let steps = bounded_repetitions(p, "steps", 12, 2, MAX_DRAG_STEPS)?;
    let mods = modifier_fields(p);
    let at = |pos: egui::Pos2, extra: &[(&str, Value)]| {
        let mut fields = mods.clone();
        fields.insert("x".into(), json!(pos.x));
        fields.insert("y".into(), json!(pos.y));
        for (k, v) in extra {
            fields.insert((*k).to_owned(), v.clone());
        }
        Value::Object(fields)
    };
    let press = Click::from_params(&at(a, &[("hold", json!(true))]))?;
    // Validate every move, the release and the modifiers' let-go before queueing the press,
    // as the queued-ahead drag did; the moves themselves are built again as each is queued,
    // from wherever the system pointer then is.
    for i in 1..=steps {
        let pos = if i == steps { b } else { a + (b - a) * (i as f32 / steps as f32) };
        Move::from_params(&at(pos, &[]))?;
    }
    // `hold: true` leaves the press down at `to`, mid-drag (a drop target's preview); `ui.release` ends it.
    let hold = match p.get("hold") {
        None => false,
        Some(v) => v.as_bool().ok_or("`hold` must be a boolean")?,
    };
    Release::from_params(&json!({"button": "left", "x": b.x, "y": b.y}))?;
    if !press.mods.is_none() {
        Move::from_params(&json!({"x": b.x, "y": b.y}))?;
    }
    ensure_drag_observer(ctx);
    take_drag_commands(ctx, window);
    let host = WindowHost::of(ctx);
    press.inject(&host, window, &no_document)?;
    app.control_drag = Some(ControlDrag {
        window,
        from: a,
        to: b,
        steps,
        done: 0,
        mods,
        egui_mods: modifiers(p),
        press_mods_none: press.mods.is_none(),
        hold,
        system_pos: a,
        locked: false,
        arrival: None,
        withdrawn: false,
        cancelled: false,
        phase: DragPhase::Press,
        queued_frame: ctx.cumulative_frame_nr(),
    });
    Ok(())
}

/// Where a [`ControlDrag`] is: the step last queued, whose frame must run before the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragPhase {
    /// The press is queued.
    Press,
    /// A move (injected, or raw motion while locked) is queued.
    Move,
    /// The put-back's arrival move is queued, ahead of the next move.
    Arrival,
    /// The raw release is queued while locked; the injected cleanup still follows.
    ReleaseRaw,
    /// The injected release is queued.
    ReleaseInjected,
    /// The injected release that clears the framework's held button after a raw release.
    ReleaseCleanup,
    /// The modifiers' let-go move is queued.
    LetGo,
}

/// A running `ui.drag`: the hand and the system pointer it moves, obeying the pointer-hold
/// commands each frame issues before queueing the next step (see [`drag`]).
pub(crate) struct ControlDrag {
    window: ViewportId,
    from: egui::Pos2,
    to: egui::Pos2,
    steps: u64,
    /// Moves queued so far.
    done: u64,
    /// The request's modifier fields, carried by every injected move.
    mods: Map<String, Value>,
    /// The same modifiers as egui reports them, for a raw release while locked.
    egui_mods: egui::Modifiers,
    press_mods_none: bool,
    hold: bool,
    /// Where the system pointer is: the press point, moved by the hand, put back or locked
    /// by the hold's commands.
    system_pos: egui::Pos2,
    locked: bool,
    /// A `CursorPosition` the system pointer was moved to, whose arrival move the next
    /// frame must carry before the hand moves again.
    arrival: Option<egui::Pos2>,
    /// A queued step was withdrawn: the drag ends with its cleanup, and its reply
    /// reports the withdrawal rather than success.
    pub(crate) withdrawn: bool,
    /// The control channel went away mid-drag: only the cleanup still runs, and its
    /// reply was already answered with the cancellation.
    cancelled: bool,
    phase: DragPhase,
    /// The frame the current step was queued in; it runs in the next frame and its
    /// commands are known in the one after, so the drag advances two frames on.
    queued_frame: u64,
}

impl ControlDrag {
    /// The point the hand has reached after `done` moves: `to` exactly on the last.
    fn reached(&self, done: u64) -> egui::Pos2 {
        if done >= self.steps { self.to } else { self.from + (self.to - self.from) * (done as f32 / self.steps as f32) }
    }

    /// Obey one frame's pointer commands: a grab locks or frees the system pointer, and a
    /// `CursorPosition` moves it, to be reported as its arrival before the next move.
    fn obey(&mut self, commands: &[egui::ViewportCommand]) {
        for command in commands {
            match command {
                egui::ViewportCommand::CursorGrab(grab) => self.locked = *grab == egui::CursorGrab::Locked,
                egui::ViewportCommand::CursorPosition(to) => {
                    self.system_pos = *to;
                    self.arrival = Some(*to);
                }
                _ => {}
            }
        }
    }

    fn move_params(&self, pos: egui::Pos2) -> Value {
        let mut fields = self.mods.clone();
        fields.insert("x".into(), json!(pos.x));
        fields.insert("y".into(), json!(pos.y));
        Value::Object(fields)
    }

    /// Queue the next step once the current one's frame has run and its commands are in;
    /// `true` while the drag still runs, `false` once it has finished (or was withdrawn).
    pub(crate) fn advance(&mut self, ctx: &egui::Context) -> bool {
        if ctx.cumulative_frame_nr() < self.queued_frame + 2 {
            return true;
        }
        let host = WindowHost::of(ctx);
        if self.window != ViewportId::ROOT && !host.is_open(self.window) {
            self.withdrawn = true;
            return false;
        }
        self.obey(&take_drag_commands(ctx, self.window));
        self.queued_frame = ctx.cumulative_frame_nr();
        if host.take_injected_withdrawn() {
            // The target changed under the queued step: end the drag where it is,
            // letting the button up so no press stays down. The withdrawal is kept
            // for the reply (`control_after_pass`), since consuming the host's flag
            // here would leave `poll_input` reporting success.
            if self.cancelled || self.withdrawn {
                // A second withdrawal during cleanup dropped the queued cleanup
                // step itself: queue it again, or the press (and modifiers) it
                // was letting go stays held with nothing left to release it.
                return match self.phase {
                    DragPhase::ReleaseInjected | DragPhase::ReleaseCleanup => {
                        self.queue_release(&host);
                        true
                    }
                    DragPhase::ReleaseRaw => {
                        self.phase = DragPhase::ReleaseCleanup;
                        self.queue_release(&host);
                        true
                    }
                    DragPhase::LetGo => self.queue_let_go(&host),
                    DragPhase::Press | DragPhase::Move | DragPhase::Arrival => false,
                };
            }
            self.withdrawn = true;
            if self.hold {
                return false;
            }
            if self.phase != DragPhase::ReleaseRaw {
                self.phase = DragPhase::ReleaseInjected;
                self.queue_release(&host);
            }
            return true;
        }
        match self.phase {
            DragPhase::Press | DragPhase::Move | DragPhase::Arrival => self.queue_move(ctx, &host),
            DragPhase::ReleaseRaw => {
                // The raw release already lifted the button where the endless pointer
                // is; the injected one only clears the framework's held button. The
                // cleanup follows the queued release, not the current lock state,
                // which may have changed since the raw release was queued.
                self.phase = DragPhase::ReleaseCleanup;
                self.queue_release(&host);
                true
            }
            DragPhase::ReleaseInjected | DragPhase::ReleaseCleanup => self.queue_let_go(&host),
            DragPhase::LetGo => false,
        }
    }

    /// The control channel went away mid-drag (the agent link stopped or was
    /// replaced): queue the release and modifier cleanup a finished drag would,
    /// instead of discarding the gesture with its press still down, and keep the
    /// drag running until that cleanup has run so the replacement channel's
    /// requests wait for it. An intentional `hold` keeps its press. `true` while
    /// the cleanup still runs.
    pub(crate) fn cancel(&mut self, ctx: &egui::Context) -> bool {
        if self.hold {
            return false;
        }
        self.cancelled = true;
        if matches!(self.phase, DragPhase::Press | DragPhase::Move | DragPhase::Arrival) {
            self.phase = DragPhase::ReleaseInjected;
            self.queued_frame = ctx.cumulative_frame_nr();
            self.queue_release(&WindowHost::of(ctx));
        }
        true
    }

    /// Queue the next move, the release once every move is queued, or finish a `hold` drag.
    fn queue_move(&mut self, ctx: &egui::Context, host: &WindowHost) -> bool {
        if self.done >= self.steps {
            if self.hold {
                return false;
            }
            if self.locked {
                self.phase = DragPhase::ReleaseRaw;
                // An injected release would be read at the press point, where the hold
                // keeps the endless pointer's origin; lift the button where the hand
                // reached, as the system reports a locked pointer's release.
                queue_raw_drag_events(
                    ctx,
                    self.window,
                    vec![egui::Event::PointerButton { pos: self.to, button: egui::PointerButton::Primary, pressed: false, modifiers: self.egui_mods }],
                );
            } else {
                self.phase = DragPhase::ReleaseInjected;
                self.queue_release(host);
            }
            return true;
        }
        if let Some(arrival) = self.arrival.take()
            && !self.locked
        {
            // The put-back arriving, through the injected lane so the hold's rewrite can
            // tell it from the hand's motion; the move itself follows next cycle.
            self.phase = DragPhase::Arrival;
            if let Ok(step) = Move::from_params(&self.move_params(arrival)) {
                let _ = step.inject(host, self.window, &no_document);
            }
            return true;
        }
        self.arrival = None;
        let increment = self.reached(self.done + 1) - self.reached(self.done);
        self.done += 1;
        self.phase = DragPhase::Move;
        if self.locked {
            // A locked pointer reports raw motion only; the endless pointer's place is
            // the hand's, as the hold's rewrite reports it for a real mouse.
            let zoom = ctx.zoom_factor().max(f32::EPSILON);
            queue_raw_drag_events(ctx, self.window, vec![egui::Event::MouseMoved(increment * zoom), egui::Event::PointerMoved(self.reached(self.done))]);
        } else {
            self.system_pos += increment;
            if let Ok(step) = Move::from_params(&self.move_params(self.system_pos)) {
                let _ = step.inject(host, self.window, &no_document);
            }
        }
        true
    }

    /// Queue the button's release where the system pointer is: under a hold the release is
    /// read where the endless pointer reached, and without one that is `to`.
    fn queue_release(&mut self, host: &WindowHost) {
        if let Ok(release) = Release::from_params(&json!({"button": "left", "x": self.system_pos.x, "y": self.system_pos.y})) {
            let _ = release.inject(host, self.window, &no_document);
        }
    }

    /// Queue the modifiers' let-go, or finish when the drag held none.
    fn queue_let_go(&mut self, host: &WindowHost) -> bool {
        if self.press_mods_none {
            return false;
        }
        self.phase = DragPhase::LetGo;
        if let Ok(step) = Move::from_params(&json!({"x": self.system_pos.x, "y": self.system_pos.y})) {
            let _ = step.inject(host, self.window, &no_document);
        }
        true
    }
}

/// The context-data id of the pointer commands [`DragObserver`] recorded.
fn drag_commands_id() -> egui::Id {
    egui::Id::unique("filmcraft.control_drag.commands")
}

/// The context-data id of the raw events a locked drag step delivers next frame.
fn drag_raw_id() -> egui::Id {
    egui::Id::unique("filmcraft.control_drag.raw")
}

/// Take the pointer commands recorded since the last take.
fn take_drag_commands(ctx: &egui::Context, window: ViewportId) -> Vec<egui::ViewportCommand> {
    ctx.data_mut(|data| data.remove_temp::<Vec<egui::ViewportCommand>>(drag_commands_id().with(window)).unwrap_or_default())
}

/// Leave `events` for [`DragObserver`]'s input hook to add to the next frame's input, after
/// the runtime's hook has dropped the window system's input and rewritten the hold's: a
/// locked pointer's raw motion and release, which no injected step can carry.
fn queue_raw_drag_events(ctx: &egui::Context, window: ViewportId, events: Vec<egui::Event>) {
    ctx.data_mut(|data| data.insert_temp(drag_raw_id().with(window), events));
}

/// Records each frame's `CursorPosition`/`CursorGrab` commands for a running drag, and
/// delivers its locked steps. Registered after the runtime, so its output hook sees the
/// commands the frame's pointer hold issued and its input hook runs after the hold's
/// rewrite, which a locked step's endless-pointer place already accounts for.
#[derive(Default)]
struct DragObserver;

impl egui::Plugin for DragObserver {
    fn debug_name(&self) -> &'static str {
        "filmcraft.control_drag"
    }

    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let events = ctx.data_mut(|data| data.remove_temp::<Vec<egui::Event>>(drag_raw_id().with(input.viewport_id)).unwrap_or_default());
        input.events.extend(events);
    }

    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        if ctx.will_discard() {
            return;
        }
        let window = ctx.viewport_id();
        let commands: Vec<egui::ViewportCommand> = output
            .viewport_output
            .get(&window)
            .map(|viewport| {
                viewport
                    .commands
                    .iter()
                    .filter(|command| matches!(command, egui::ViewportCommand::CursorPosition(_) | egui::ViewportCommand::CursorGrab(_)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if commands.is_empty() {
            return;
        }
        ctx.data_mut(|data| {
            let recorded = data.get_temp_mut_or_default::<Vec<egui::ViewportCommand>>(drag_commands_id().with(window));
            recorded.extend(commands);
            // A drag takes the commands every other frame; without one they are dropped
            // in the control step. Cap the record so a window that never runs it again
            // does not grow it without bound.
            if recorded.len() > 128 {
                recorded.drain(..recorded.len() - 128);
            }
        });
    }
}

/// Register [`DragObserver`] on `ctx` once, after the runtime it must follow.
fn ensure_drag_observer(ctx: &egui::Context) {
    if ctx.plugin_opt::<DragObserver>().is_none() {
        ctx.add_plugin(DragObserver);
    }
}

/// `ui.scroll`: `ui.wheel` at the point `{id}` or `{x, y}` names, with `dx`, `dy` and the
/// request's modifiers.
fn scroll(ctx: &egui::Context, window: ViewportId, p: &Value) -> Result<(), String> {
    let pos = point(ctx, window, p)?;
    let mut fields = modifier_fields(p);
    fields.insert("x".into(), json!(pos.x));
    fields.insert("y".into(), json!(pos.y));
    for k in ["dx", "dy"] {
        if let Some(v) = p.get(k) {
            fields.insert(k.into(), v.clone());
        }
    }
    let host = WindowHost::of(ctx);
    craft::automation::synthetic::input_method("ui.wheel", &Value::Object(fields), &host, window, &no_document).unwrap_or_else(|| Err("no wheel input".into()))
}

/// `ui.elements {prefix?}`: every node the access trees report whose automation key starts with
/// `prefix`, in tree order: `{id: key, widgetId, rect: [x, y, w, h] | null, label}` (`widgetId` the
/// node's id as `ui.focus`, `ui.click` and `ui.inspect` name it, decimal). An unmarked rectangle belongs to
/// the window receiving input. Native Preferences is modal, so only its tree is available while it is open.
/// In the editor, floating panels carry `window` (`n` in `panel.float.<n>`) and local coordinates.
fn elements(app: &FilmcraftApp, ctx: &egui::Context, prefix: &str) -> Result<Value, String> {
    let host = WindowHost::of(ctx);
    let window = input_window(app);
    let tree = host.access_tree_view(window).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
    let mut rows = Vec::new();
    let mut add = |tree: &craft::ui::runtime::egui::access::AccessTree, window: Option<usize>| {
        // Reading order: the tree walked from its root, then any node no walk reaches.
        let mut ordered = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut pending: Vec<_> = tree.root_key().into_iter().collect();
        while let Some(node) = pending.pop() {
            if seen.insert(node.raw()) {
                ordered.push(node);
                pending.extend(tree.children_of(node).into_iter().rev());
            }
        }
        let reported = tree.keys();
        let reported_raw: std::collections::HashSet<u64> = reported.iter().map(|node| node.raw()).collect();
        ordered.retain(|node| reported_raw.contains(&node.raw()));
        ordered.extend(reported.into_iter().filter(|node| !seen.contains(&node.raw())));
        for node in ordered {
            let Some(key) = tree.key_of(node).filter(|key| key.starts_with(prefix)) else { continue };
            let rect = tree.bounds_of(node).map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
            let enabled = !tree.is_disabled_key(node);
            let mut row = json!({"id": key, "widgetId": node.raw().to_string(), "rect": rect, "label": tree.name_of(node), "value": tree.value_of(node), "enabled": enabled, "selected": tree.selected_of(node)});
            if let Some(window) = window {
                row["window"] = json!(window);
            }
            rows.push(row);
        }
    };
    add(&tree, None);
    if window != ViewportId::ROOT {
        return Ok(Value::Array(rows));
    }
    for (panel, viewport) in &app.dock_windows {
        let window = app.ui.dock.floating.iter().position(|window| window.contains(panel));
        if let Some(tree) = host.access_tree_view(*viewport) {
            add(&tree, window);
        }
    }
    Ok(Value::Array(rows))
}

/// `ui.menu.list`: every item of the menu bar the window shows (with its keymap and command
/// states, as `menu_model::sync` left it), depth first, with the titles of the menu and submenus
/// above it as `path`, and the hint the item shows on hover as `tooltip` (a Help link's address).
fn menu_list(app: &FilmcraftApp) -> Value {
    let bar: &craft::menu::MenuBar = &app.menu_bar;
    let mut rows = Vec::new();
    for menu in &bar.menus {
        menu_rows(&menu.children, &mut vec![menu.title.clone()], &mut rows);
    }
    Value::Array(rows)
}

fn menu_rows(nodes: &[craft::menu::Node], path: &mut Vec<String>, rows: &mut Vec<Value>) {
    for node in nodes {
        match node {
            craft::menu::Node::Item(item) => {
                let mut row = json!({
                    "id": item.command.id,
                    "label": item.label,
                    "path": path,
                    "shortcut": item.shortcut.as_ref().map(|chord| chord.portable()),
                    "enabled": item.enabled,
                });
                if let Some(checked) = item.kind.checked() {
                    row["checked"] = json!(checked);
                }
                if let Some(tooltip) = &item.tooltip {
                    row["tooltip"] = json!(tooltip);
                }
                // `null` and `{}` are both a command without parameters (`CommandRef`)
                let has_params = match &item.command.params {
                    Value::Null => false,
                    Value::Object(fields) => !fields.is_empty(),
                    _ => true,
                };
                if has_params {
                    row["params"] = item.command.params.clone();
                }
                rows.push(row);
            }
            craft::menu::Node::Submenu { label, children, .. } => {
                path.push(label.clone());
                menu_rows(children, path, rows);
                path.pop();
            }
            _ => {}
        }
    }
}

/// What a `ui.screenshot` captures, and in which window: `path` and `region` as the framework reads them (of the
/// input window), or the region of the panel (`panel`) or keyed element (`id`) the request names, in the window that
/// shows it.
fn screenshot_params(app: &FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(ScreenshotParams, ViewportId), String> {
    let named = match (p.get("panel").and_then(Value::as_str), p.get("id").and_then(Value::as_str)) {
        (Some(_), Some(_)) => return Err("`panel` and `id` exclude each other".into()),
        (Some(panel), None) => {
            let kind = PanelKind::from_name(panel).ok_or_else(|| format!("unknown panel `{panel}`"))?;
            Some(format!("panel.{}", kind.id()))
        }
        (None, Some(id)) => Some(id.to_owned()),
        (None, None) => None,
    };
    let mut rest = p.as_object().cloned().unwrap_or_default();
    rest.remove("panel");
    rest.remove("id");
    let mut params = ScreenshotParams::from_params(&Value::Object(rest))?;
    let mut viewport = input_window(app);
    if let Some(key) = named {
        if params.region.is_some() {
            return Err("`region` and `panel` or `id` exclude each other".into());
        }
        // `Reply::Screenshot` takes a rect, so a named part is placed from the access tree of the frame last
        // presented when the request runs; the framework re-checks it against the window at admission and the
        // capture is issued after the settle passes. A part that moves in between needs a symbolic region there.
        let (shown_in, rect) = keyed_place(app, ctx, &key)?;
        viewport = shown_in;
        params.region = Some(rect);
    }
    Ok((params, viewport))
}

/// The `ui.set` keys this setter writes; the hold keys (`projectName`, `prefsSetError`,
/// `aboutCredits`, `audio`, `recoveryCandidates`, the meter, voice-over, playback and updater
/// stand-ins) are `control_holds::set`'s.
fn handle_ui_set(app: &mut FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(), String> {
    if let Some((key, instead)) = RETIRED_SET_KEYS.iter().find(|(key, _)| p.get(key).is_some()) {
        return Err(format!("`{key}` is no longer a `ui.set` key: {instead}"));
    }
    if p.get("export").and_then(|export| export.get("manager")).is_some() {
        return Err("`export.manager` is no longer a `ui.set` key: the Project Manager is a dialog (`ui.dialog.set`)".into());
    }
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    // Text to Speech panel draft (voice, pitch, pace, text…), merged into the current one
    if let Some(patch) = p.get("tts") {
        let mut cur = serde_json::to_value(&app.ui.tts).unwrap_or_default();
        merge(&mut cur, patch);
        app.ui.tts = serde_json::from_value(cur).map_err(|e| format!("bad `tts`: {e}"))?;
    }
    if let Some(t) = s("tool") {
        let tool = Tool::from_name(t).ok_or_else(|| format!("unknown tool `{t}`"))?;
        crate::panels::graphics::select_tool(app, ctx, tool);
    }
    if let Some(w) = s("workspace") {
        let name = crate::dock::find(&app.workspaces, w).ok_or_else(|| format!("unknown workspace `{w}`"))?;
        app.set_workspace(&name);
    }
    if let Some(m) = s("mode") {
        let mode = match m.to_ascii_lowercase().as_str() {
            "home" => Mode::Home,
            "import" => Mode::Import,
            "export" => Mode::Export,
            _ => Mode::Edit,
        };
        app.set_mode(mode);
    }
    if let Some(th) = s("theme") {
        // The key names a Color Theme as its menu command does (`dark` is Darkest, `medium` is Dark), not by its
        // saved name.
        let saved = crate::appearance::saved_theme_name(th).ok_or_else(|| format!("unknown theme `{th}` (dark, medium, light)"))?;
        crate::panels::settings::set_theme(app, ctx, saved);
    }
    // the open Settings dialog: page and draft values (`{"page": id, "values": {key: value}}`)
    if let Some(st) = p.get("settings") {
        crate::panels::settings::patch(app, st)?;
    }
    // The focused panel's keys are the ones that apply: the dock's next pass moves the key focus into it, as a press
    // in its body would.
    if let Some(f) = s("focused").and_then(PanelKind::from_name) {
        app.ui.focused = f;
        app.dock_focus = Some(f);
    }
    if let Some(name) = s("cpuPreview") {
        app.ui.program.cpu_preview = crate::panels::monitor_view::cpu_preview_named(name).ok_or_else(|| format!("unknown CPU preview mode `{name}`"))?;
    }
    if let Some(r) = s("playbackRes") {
        app.ui.program.res =
            PlaybackRes::ALL.into_iter().find(|x| x.label().eq_ignore_ascii_case(r) || format!("{x:?}").eq_ignore_ascii_case(r)).unwrap_or(app.ui.program.res);
    }
    set_timeline(app, p)?;
    if let Some(q) = s("effectsSearch") {
        app.ui.effects_search = q.to_string();
    }
    // Text ▸ Search: the project-wide transcript query (`ui.inspect` → `ui.project_transcript_query`)
    if let Some(q) = s("projectTranscriptQuery") {
        app.ui.project_transcript_query = q.to_string();
    }
    // Effect Controls keyframe selection (`[{clip, effect, param, mask?, time}]`), replaced;
    // references to missing keyframes are dropped by the panel
    if let Some(v) = p.get("keyframeSelection") {
        app.ui.keyframe_selection = serde_json::from_value(v.clone()).map_err(|e| format!("`keyframeSelection`: {e}"))?;
    }
    if let Some(v) = p.get("safeMargins").and_then(Value::as_bool) {
        app.ui.program.safe_margins = v;
    }
    set_monitor_views(app, p)?;
    // Export mode state (`panels::export_mode::ExportUi`), deep-merged; `"preset": name`
    // applies that preset's settings first
    if let Some(patch) = p.get("export").filter(|v| v.is_object()) {
        if let Some(name) = patch.get("preset").and_then(Value::as_str)
            && name != crate::panels::export_mode::CUSTOM
            && !crate::panels::export_mode::apply_preset(app, name)
        {
            return Err(format!("no export preset named `{name}`"));
        }
        let mut cur = serde_json::to_value(&app.ui.export).unwrap_or_default();
        merge(&mut cur, patch);
        let patched = serde_json::from_value(cur).map_err(|e| format!("`export`: {e}"))?;
        let old = std::mem::replace(&mut app.ui.export, patched);
        app.ui.export.location_uses_default = patch.get("location").is_none() && old.location_uses_default;
        app.ui.export.quick_folder_uses_default = patch.get("quickPath").is_none() && old.quick_folder_uses_default;
        app.ui.export.keep_unserialized(old);
    }
    // panel settings (`panels::panel_state`): {"scopes": {...}, "timecode": {...}, …}, merged
    if let Some(patch) = p.get("panels") {
        let mut cur = serde_json::to_value(&app.ui.panels).unwrap_or_default();
        merge(&mut cur, patch);
        app.ui.panels = serde_json::from_value(cur).map_err(|e| format!("`panels`: {e}"))?;
    }
    set_panel_views(app, p)?;
    // Essential Graphics ▸ Browse and the template / font dialogs (`panels::graphics_templates`), merged
    if let Some(patch) = p.get("gfxTemplates") {
        let mut cur = serde_json::to_value(&app.ui.gfx_templates).unwrap_or_default();
        merge(&mut cur, patch);
        app.ui.gfx_templates = serde_json::from_value(cur).map_err(|e| format!("`gfxTemplates`: {e}"))?;
        // production's key for the search text, which the browser's state now holds as its filter
        if let Some(query) = patch.get("query") {
            let query = query.as_str().ok_or("`gfxTemplates.query`: expected a string")?;
            app.ui.gfx_templates.browser.filter = query.to_owned();
        }
    }
    // the Transcript Export Settings dialog's remembered choices (`panels::transcript_export`), merged
    if let Some(patch) = p.get("transcriptExport") {
        crate::panels::transcript_export::set_from_control(app, patch)?;
    }
    // the Type tool's text session (`panels::graphics::session`)
    if let Some(v) = p.get("gfxEdit") {
        crate::panels::graphics::session::set_from_control(app, v)?;
    }
    set_chrome(app, ctx, p)?;
    // The hold keys go last: a request that one of the app's own keys refuses applies no hold.
    crate::control_holds::set(app, p)
}

/// The window chrome and notices a capture shows: the header, status and menu bars, the status
/// line, the graphics-mode notice and the failed-link notice. These are the app's own state, not
/// holds: what is set is what the window shows until something else changes it.
fn set_chrome(app: &mut FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(), String> {
    for (key, flag) in [("showHeader", &mut app.ui.show_header), ("showStatusBar", &mut app.ui.show_status_bar), ("showMenuBar", &mut app.ui.show_menu_bar)] {
        if let Some(v) = p.get(key) {
            *flag = v.as_bool().ok_or_else(|| format!("`{key}` must be a boolean"))?;
        }
    }
    if let Some(v) = p.get("status") {
        app.ui.status = v.as_str().ok_or("`status` must be a string")?.to_string();
    }
    // `{mode?, resetFails?}` or null: the notice of a fallback graphics mode, whose reset succeeds
    // or fails as asked
    if let Some(v) = p.get("graphicsNotice") {
        let next = match v {
            Value::Null => None,
            v => {
                let mode = v.get("mode").and_then(Value::as_str).unwrap_or("software rendering").to_string();
                let fails = v.get("resetFails").and_then(Value::as_bool).unwrap_or(false);
                let reset: crate::graphics_notice::ResetFn =
                    if fails { std::sync::Arc::new(|| Err("The setting could not be saved.".to_string())) } else { std::sync::Arc::new(|| Ok(())) };
                Some(crate::graphics_notice::GraphicsNotice::new(mode, reset))
            }
        };
        crate::graphics_notice::replace(app, ctx, next);
    }
    if let Some(v) = p.get("failedLink") {
        app.ui.failed_link = serde_json::from_value(v.clone()).map_err(|e| format!("`failedLink`: {e}"))?;
    }
    Ok(())
}

/// The `timeline` part of a `ui.set` payload: zoom and scroll, fit, track heights, clip names, the
/// waveforms and the thumbnail mode.
fn set_timeline(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let Some(tl) = p.get("timeline") else { return Ok(()) };
    if let Some(v) = tl.get("pps").and_then(Value::as_f64) {
        app.ui.timeline.time.points_per_second = v.clamp(craft::timeline::TimeView::MIN_ZOOM, craft::timeline::TimeView::MAX_ZOOM);
    }
    if let Some(v) = tl.get("scroll").and_then(Value::as_f64) {
        app.ui.timeline.time.start = filmcraft_time::Tick::from_seconds_f64(v);
    }
    if tl.get("fit").and_then(Value::as_bool) == Some(true) {
        app.ui.timeline.fit_requested = true;
    }
    if let Some(v) = tl.get("videoTrackHeight").and_then(Value::as_f64) {
        app.ui.timeline.video_track_h = v as f32;
    }
    if let Some(v) = tl.get("audioTrackHeight").and_then(Value::as_f64) {
        app.ui.timeline.audio_track_h = v as f32;
    }
    if let Some(v) = tl.get("showVideoNames").and_then(Value::as_bool) {
        app.ui.timeline.show_video_names = v;
    }
    if let Some(v) = tl.get("showAudioNames").and_then(Value::as_bool) {
        app.ui.timeline.show_audio_names = v;
    }
    if let Some(v) = tl.get("showWaveforms").and_then(Value::as_bool) {
        app.ui.timeline.show_waveforms = v;
    }
    // Show Video Thumbnails: "off" or a mode. The names are the control protocol's; the saved
    // names are the framework enum's own, and its `Off` is `show_thumbnails` here.
    if let Some(m) = tl.get("thumbnails").and_then(Value::as_str) {
        use craft::timeline::ui::ThumbnailMode;
        let mode = match m.to_ascii_lowercase().as_str() {
            "off" => None,
            "head" => Some(ThumbnailMode::Head),
            "headandtail" => Some(ThumbnailMode::HeadAndTail),
            "continuous" => Some(ThumbnailMode::Continuous),
            _ => return Err(format!("unknown thumbnail mode `{m}` (off, head, headAndTail, continuous)")),
        };
        app.ui.timeline.show_thumbnails = mode.is_some();
        if let Some(mode) = mode {
            app.ui.timeline.thumbnail_mode = mode;
        }
    }
    Ok(())
}

/// The `program` / `source` parts of a `ui.set` payload: serde fields of `MonitorView`,
/// merged into the current state.
fn set_monitor_views(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    for k in ["program", "source"] {
        let Some(patch) = p.get(k).and_then(Value::as_object) else { continue };
        let mv = if k == "program" { &mut app.ui.program } else { &mut app.ui.source };
        let mut cur = serde_json::to_value(&*mv).unwrap_or_default();
        if let Some(o) = cur.as_object_mut() {
            for (f, v) in patch {
                o.insert(f.clone(), v.clone());
            }
        }
        *mv = serde_json::from_value(cur).map_err(|e| format!("`{k}`: {e}"))?;
    }
    Ok(())
}

/// The `mediaBrowser` part of a `ui.set` payload: the Media Browser's view state
/// (`panels::media_browser`), merged.
fn set_panel_views(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let Some(patch) = p.get("mediaBrowser") else { return Ok(()) };
    let mut cur = serde_json::to_value(&app.ui.media_browser).unwrap_or_default();
    merge(&mut cur, patch);
    app.ui.media_browser = serde_json::from_value(cur).map_err(|e| format!("`mediaBrowser`: {e}"))?;
    Ok(())
}

/// `ui.key {key: "Cmd+Shift+K"}`: the chord text this protocol documents, as the framework's `key` and
/// modifier flags. Off macOS a `Cmd` or `Ctrl` chord is the physical Ctrl key, which egui-winit reports as
/// `ctrl` and `command` together. `None` for a plain key name or text the framework should judge itself.
fn chord_request(p: &Value) -> Option<Value> {
    let text = p.get("key")?.as_str()?;
    let (mods, key) = match text.strip_suffix("++") {
        Some(head) => (head, "+"),
        None => text.rsplit_once('+')?,
    };
    let mut fields = p.as_object()?.clone();
    for name in mods.split('+') {
        let flags: &[&str] = match name.to_ascii_lowercase().as_str() {
            "ctrl" | "control" if cfg!(target_os = "macos") => &["ctrl"],
            "cmd" | "command" | "meta" | "super" if cfg!(target_os = "macos") => &["command"],
            "cmd" | "command" | "meta" | "super" | "ctrl" | "control" => &["ctrl", "command"],
            "alt" | "opt" | "option" => &["alt"],
            "shift" => &["shift"],
            _ => return None,
        };
        for flag in flags {
            fields.insert((*flag).to_owned(), json!(true));
        }
    }
    fields.insert("key".into(), json!(key));
    Some(Value::Object(fields))
}

/// The framework's own methods: injected input, access-tree lookups, hosted dialogs and the
/// window; `None` for a method none of them has.
fn framework_method(ctx: &egui::Context, window: ViewportId, method: &str, p: &Value) -> Option<Reply> {
    let host = WindowHost::of(ctx);
    let chord = if method == "ui.key" { chord_request(p) } else { None };
    let p = chord.as_ref().unwrap_or(p);
    if let Some(queued) = craft::automation::synthetic::input_method(method, p, &host, window, &no_document) {
        return Some(match queued {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        });
    }
    if method == craft::automation::protocol::ACCESS_TREE_METHOD {
        return Some(Reply::access_tree());
    }
    if let Some(result) = craft::automation::access::access_method(method, p, &host, window) {
        return Some(Reply::from_result(result));
    }
    if let Some(result) = crate::panels::dialogs::host(ctx).with(|dialogs| craft::automation::dialogs::dialog_method(dialogs, ctx, method, p)) {
        return Some(Reply::from_result(result));
    }
    window_method(&host, method, p).map(Reply::from_result)
}

/// `ui.window`: the main window's OS window (desktop only).
#[cfg(not(target_arch = "wasm32"))]
fn window_method(host: &WindowHost, method: &str, p: &Value) -> Option<Result<Value, String>> {
    craft::automation::window::window_method(host, ViewportId::ROOT, method, p)
}

/// A page has no OS window of its own to move or size.
#[cfg(target_arch = "wasm32")]
fn window_method(_host: &WindowHost, _method: &str, _p: &Value) -> Option<Result<Value, String>> {
    None
}

/// Execute one control request: the app's own methods, then the framework's (`framework_method`).
/// Injected input replies once the window has processed it; a screenshot replies once captured.
pub fn handle(app: &mut FilmcraftApp, ctx: &egui::Context, req: &ControlRequest) -> Reply {
    let p = &req.params;
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    match req.method.as_str() {
        "engine.execute" | "ui.menu.invoke" => {
            let Some(id) = s("command").or(s("id")) else { return err("missing `command`") };
            let params = p.get("params").cloned().unwrap_or(json!({}));
            let invoke = if req.method == "engine.execute" { crate::menus::invoke_command } else { crate::menus::invoke };
            // `engine.execute` never opens a parameter dialog (#1540); `ui.menu.invoke` is the menu
            app.engine_call = req.method == "engine.execute";
            let r = invoke(app, ctx, id, params);
            app.engine_call = false;
            Reply::from_result(r)
        }
        "engine.commands" => Reply::from_result(app.session.execute("command.list", json!({})).map_err(|e| e.to_string())),
        "ui.menu.list" => ok(menu_list(app)),
        "ui.inspect" => ok(inspect(app, ctx)),
        "ui.docking" => ok(json!({"layout": app.ui.dock, "focused": app.ui.focused, "maximized": app.ui.keys.maximized})),
        "perf.stats" => ok(crate::perf::stats(app)),
        "ui.elements" => Reply::from_result(elements(app, ctx, s("prefix").unwrap_or(""))),
        "ui.set" => Reply::from_result(handle_ui_set(app, ctx, p).map(|()| Value::Null)),
        "ui.panel.show" | "ui.panel.close" => {
            let Some(panel) = s("panel").and_then(PanelKind::from_name) else { return err("unknown `panel`") };
            if req.method == "ui.panel.show" {
                app.show_panel(panel);
            } else if let Err(error) = app.apply_dock(craft::behavior::dock::Action::close(panel)) {
                return err(error);
            }
            ok(Value::Null)
        }
        "ui.drag" => match drag(app, ctx, p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.release" => match release(app, ctx, p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.scroll" => match scroll(ctx, input_window(app), p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.timeline.hit" | "ui.timeline.locate" if input_window(app) != ViewportId::ROOT => err("the Timeline is unavailable while Preferences is open"),
        "ui.timeline.hit" => match point(ctx, ViewportId::ROOT, p) {
            Ok(pos) => ok(crate::panels::timeline::hit_json(app, ctx, pos, modifiers(p))),
            Err(e) => err(e),
        },
        "ui.timeline.locate" => {
            let Some(c) = p.get("clip").and_then(Value::as_u64) else { return err("need `clip`") };
            match crate::panels::timeline::locate(app, c, s("edge")) {
                Some((x, y)) => ok(json!({"x": x, "y": y})),
                None => err("clip not visible in the timeline"),
            }
        }
        "ui.playback" => {
            match s("action").unwrap_or("toggle") {
                "play" => app.play(p.get("speed").and_then(Value::as_f64).unwrap_or(1.0)),
                "stop" => app.stop(),
                _ => app.toggle_play(1.0),
            }
            ok(json!({"playing": app.playback.playing, "playhead": app.session.playhead().0}))
        }
        "ui.screenshot" => match screenshot_params(app, ctx, p) {
            Ok((params, viewport)) => Reply::screenshot(NEXT_SCREENSHOT.fetch_add(1, Ordering::Relaxed), params, viewport),
            Err(e) => err(e),
        },
        "ui.pick" => match craft::host::Host::try_of_ctx(ctx).and_then(|host| craft::automation::files::pick_method(host.files(), &req.method, p)) {
            Some(result) => Reply::from_result(result),
            None => err("ui.pick: no file service is installed"),
        },
        "ui.fileDrag" => match crate::control_holds::file_drag(&WindowHost::of(ctx), ViewportId::ROOT, p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.debug.job" => Reply::from_result(crate::control_holds::debug_job(app, p)),
        "ui.debug.injectPanic" => {
            crate::control_holds::inject_panic(app);
            ok(Value::Null)
        }
        // `ui.resize` holds its reply until the window has the size, so the app's control step answers it
        // (`FilmcraftApp::start_resize`) and it never reaches this table.
        "app.quit" => {
            // scripted quits don't wait on the save prompt; unsaved changes stay in the recovery journal
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ok(Value::Null)
        }
        m => framework_method(ctx, input_window(app), m, p).unwrap_or_else(|| err(format!("unknown method `{m}`"))),
    }
}

/// Merge `patch` into `v` (objects recursively; other values replace).
pub(crate) fn merge(v: &mut Value, patch: &Value) {
    match (v, patch) {
        (Value::Object(o), Value::Object(p)) => {
            for (k, pv) in p {
                match o.get_mut(k) {
                    Some(cur) => merge(cur, pv),
                    None => {
                        o.insert(k.clone(), pv.clone());
                    }
                }
            }
        }
        (v, p) => *v = p.clone(),
    }
}

/// The focused node of the window's access tree (of the last presented frame): `widgetId` is the
/// node's id as `ui.inspect` and `ui.focus` name it (decimal), `elementIds` its automation key
/// (none when it has no key), `label` its name and `active` is true while a node has focus; `null`
/// when nothing has focus.
fn keyboard_focus(ctx: &egui::Context, window: ViewportId) -> Value {
    let Some(tree) = WindowHost::of(ctx).access_tree_view(window) else { return Value::Null };
    let focus = tree.focused_key();
    if tree.root_key() == Some(focus) || !tree.keys().contains(&focus) {
        return Value::Null;
    }
    json!({
        "active": true,
        "widgetId": focus.raw().to_string(),
        "elementIds": tree.key_of(focus).into_iter().collect::<Vec<_>>(),
        "label": tree.name_of(focus),
    })
}

/// Read-only JSON snapshot of the app: window, focus, input mode, UI state, playback and the
/// open dialogs.
pub fn inspect(app: &FilmcraftApp, ctx: &egui::Context) -> Value {
    let size = ctx.content_rect().size();
    // `host` gives the `WindowDialogs` handle; its `with` lends the `DialogHost` that `inspect` reads.
    let dialogs = crate::panels::dialogs::host(ctx).with(|host| craft::automation::dialogs::inspect(host));
    // Agents in the open window: where the link stands (`port`, `launchFlags`, `error`), the suite's
    // `AI-MCP` flag and whether agents may use the window now (the launcher's switch with the flag,
    // Settings ▸ AI Integrations without it).
    #[cfg(not(target_arch = "wasm32"))]
    let agents = {
        let mut v = serde_json::to_value(app.agents.status()).unwrap_or(Value::Null);
        v["mcpFlag"] = json!(app.agents.mcp_flag());
        v["allowed"] = json!(app.agents.allowed(&app.session.prefs.integrations));
        v
    };
    #[cfg(target_arch = "wasm32")]
    let agents = Value::Null;
    let mut ui = serde_json::to_value(&app.ui).unwrap_or(Value::Null);
    // the text session's offsets go out as UTF-8 bytes, as `ui.set {gfxEdit}` takes them
    if let Some((caret, anchor)) = crate::panels::graphics::session::control_offsets(app)
        && let Some(edit) = ui.get_mut("gfx_edit").and_then(Value::as_object_mut)
    {
        edit.insert("caret".into(), json!(caret));
        edit.insert("anchor".into(), json!(anchor));
    }
    json!({
        "window": [size.x, size.y],
        "pixelsPerPoint": ctx.pixels_per_point(),
        "fps": app.fps,
        "frameNumber": ctx.cumulative_frame_nr(),
        "passNumber": ctx.cumulative_pass_nr(),
        "keyboardFocus": keyboard_focus(ctx, input_window(app)),
        "input": {"mode": if app.control_input_only { "controlOnly" } else { "interactive" },
            "nativeWindowFocused": app.native_window_focused, "effectiveWindowFocused": ctx.input(|input| input.focused)},
        "control": app.control_status.as_ref().map(|c| json!({"port": c.port, "listening": c.error.is_none(), "error": c.error})),
        "agents": agents,
        "ui": ui,
        "sourcePlayback": {"playing": app.source_playback.clock.playing, "audioClock": app.source_playback.clock.audio_clock, "playhead": app.session.state.source_playhead.0},
        "playback": {"playing": app.playback.playing, "speed": app.playback.speed, "loop": app.playback.looping, "audioClock": app.playback.audio_clock, "dropped": app.playback.meter.counts().1, "shown": app.playback.meter.counts().0, "preroll": app.playback.preroll.is_some()},
        "playhead": app.session.playhead().0,
        "activeSequence": app.session.state.active_sequence.map(|i| i.0),
        "selection": app.session.state.selection.iter().map(|c| c.0).collect::<Vec<_>>(),
        "dialogs": dialogs,
    })
}

#[derive(Clone, Debug)]
pub struct ControlStatus {
    pub port: u16,
    pub error: Option<String>,
}

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[test]
    fn inspect_reports_the_control_listener() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        assert_eq!(inspect(&app, &ctx)["control"], Value::Null);
        app.control_status = Some(ControlStatus { port: 9886, error: None });
        assert_eq!(inspect(&app, &ctx)["control"], json!({"port": 9886, "listening": true, "error": null}));
        app.control_status = Some(ControlStatus { port: 9886, error: Some("port in use".into()) });
        assert_eq!(inspect(&app, &ctx)["control"], json!({"port": 9886, "listening": false, "error": "port in use"}));
    }
}

#[cfg(test)]
mod input_window_tests {
    use super::*;

    #[test]
    fn a_default_screenshot_follows_the_window_that_receives_input() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let shot = json!({"path":"shot.png", "panel":null});
        assert_eq!(screenshot_params(&app, &ctx, &shot).unwrap().1, ViewportId::ROOT);
        crate::panels::settings::open(&mut app, "general").unwrap();
        let child = ViewportId::from_hash_of("preferences");
        app.ui.settings.as_mut().unwrap().viewport = child;
        assert_eq!(screenshot_params(&app, &ctx, &shot).unwrap().1, child);
        assert_eq!(screenshot_params(&app, &ctx, &json!({})).unwrap().1, child);
        app.ui.settings = None;
        assert_eq!(screenshot_params(&app, &ctx, &shot).unwrap().1, ViewportId::ROOT);
    }

    #[test]
    fn a_preferences_drag_stays_in_its_window_after_the_draft_closes() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        crate::panels::settings::open(&mut app, "general").unwrap();
        let child = ViewportId::from_hash_of("preferences");
        app.ui.settings.as_mut().unwrap().viewport = child;
        let params = json!({"from": {"x":10, "y":20}, "to":{"x":50,"y":20}});
        super::drag(&mut app, &ctx, &params).unwrap();
        app.ui.settings = None;
        assert_eq!(input_window(&app), ViewportId::ROOT);
        assert_eq!(app.control_drag.unwrap().window, child);
    }

    fn drag() -> ControlDrag {
        ControlDrag {
            window: ViewportId::ROOT,
            from: egui::pos2(100.0, 50.0),
            to: egui::pos2(220.0, 50.0),
            steps: 12,
            done: 0,
            mods: Map::new(),
            egui_mods: egui::Modifiers::NONE,
            press_mods_none: true,
            hold: false,
            system_pos: egui::pos2(100.0, 50.0),
            locked: false,
            arrival: None,
            withdrawn: false,
            cancelled: false,
            phase: DragPhase::Press,
            queued_frame: 0,
        }
    }

    #[test]
    fn a_drag_reaches_its_target_in_even_steps() {
        let drag = drag();
        assert_eq!(drag.reached(0), drag.from);
        assert_eq!(drag.reached(6), egui::pos2(160.0, 50.0));
        assert_eq!(drag.reached(12), drag.to);
        // Each step's increment is the same, so a hold that reads moves from the press
        // point accumulates the whole drag and no more, whatever the step count.
        let increments: f32 = (0..12).map(|done| (drag.reached(done + 1) - drag.reached(done)).x).sum();
        assert_eq!(increments, 120.0);
    }

    #[test]
    fn pointer_commands_move_and_lock_the_system_pointer() {
        let mut drag = drag();
        drag.system_pos = egui::pos2(110.0, 50.0);
        drag.obey(&[egui::ViewportCommand::CursorPosition(egui::pos2(100.0, 50.0))]);
        assert_eq!(drag.system_pos, egui::pos2(100.0, 50.0));
        assert_eq!(drag.arrival, Some(egui::pos2(100.0, 50.0)));
        assert!(!drag.locked);
        drag.obey(&[egui::ViewportCommand::CursorGrab(egui::CursorGrab::Locked)]);
        assert!(drag.locked);
        drag.obey(&[egui::ViewportCommand::CursorGrab(egui::CursorGrab::None)]);
        assert!(!drag.locked);
    }
}
