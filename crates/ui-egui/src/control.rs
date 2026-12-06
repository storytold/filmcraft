//! Programmatic control of the running app (agents, tests, MCP bridge).
//!
//! Transport-agnostic: a transport thread (TCP in the desktop app) sends [`ControlRequest`]s; the
//! UI thread handles them between frames and replies with `{"ok":…, "result"|"error":…}`.
//!
//! Methods:
//! - `engine.execute {command, params}` / `ui.menu.invoke {id}`: run any engine or UI command
//! - `engine.commands`: list engine commands; `ui.menu.list`: menu tree with enablement
//! - `ui.inspect`: UI state + every registered widget (`elements`: id, label, rect)
//! - `ui.elements {prefix?}`: registered widgets (optionally filtered by id prefix)
//! - `ui.set {tool?, workspace?, mode?, theme?, focused?, playbackRes?, timeline?:{pps,scroll}}`
//! - `ui.panel.show {panel}` / `ui.panel.close {panel}`
//! - `ui.set {tts: {voice, pitch, pace, text…}}`: patch the Text to Speech panel draft
//! - `ui.click {id | x,y, button?, count?, modifiers?}` / `ui.move {x,y}` / `ui.scroll {x,y,dx,dy}`
//! - `ui.drag {from:{id|x,y}, to:{id|x,y}, steps?, modifiers?}`: synthetic press-move-release
//! - `ui.key {key, command?, shift?, alt?, ctrl?}` / `ui.type {text}`
//! - `ui.timeline.hit {x, y, modifiers?}`: what the timeline shows at a point (track, clip, edge,
//!   time) and `kind`, the trim a press of the current tool with `modifiers` starts there
//! - `ui.timeline.locate {clip, edge?}`: screen point of a clip body/edge (for drags)
//! - `ui.playback {action: play|stop|toggle, speed?}`
//! - `ui.screenshot {path?, panel?}`: PNG of the window (or one panel)
//! - `ui.resize {width, height}` / `ui.focus` / `app.quit`

use std::sync::mpsc::Sender;

use serde_json::{Value, json};

const MAX_CLICK_COUNT: u64 = 10;
const MAX_DRAG_STEPS: u64 = 1_024;
/// Synthetic input is consumed a step per frame; bound what a client can queue ahead of that.
const MAX_SYNTHETIC_EVENTS: usize = 16_384;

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

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::state::{Mode, PlaybackRes, ThumbnailMode, Tool};

/// Prefix marking errors that may resolve after another frame.
pub const RETRY: &str = "\u{1}";

pub struct ControlRequest {
    pub method: String,
    pub params: Value,
    pub reply: Sender<Value>,
}

impl ControlRequest {
    pub fn new(method: impl Into<String>, params: Value) -> (Self, std::sync::mpsc::Receiver<Value>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { method: method.into(), params, reply: tx }, rx)
    }
}

/// The control listener the app was asked to start (`--control`, `FILMCRAFT_CONTROL_PORT`):
/// `error` is why it is not listening (a bad `FILMCRAFT_CONTROL_TOKEN`, or a port another
/// program already bound). A bind failure is otherwise invisible to an agent (it sees only a
/// port that never answers), so `ui.inspect` reports it under `control` (#3313).
#[derive(Clone, Debug)]
pub struct ControlStatus {
    pub port: u16,
    pub error: Option<String>,
}

pub enum Outcome {
    Done(Value),
    /// Try again on a later frame (e.g. the element is not on screen yet).
    Retry(String),
    /// Reply once queued synthetic input has been processed.
    AfterInput,
    Screenshot {
        path: Option<String>,
        /// Resolved to fresh geometry at issue time, not here.
        crop: Option<crate::capture::CropTarget>,
    },
}

fn ok(v: Value) -> Outcome {
    Outcome::Done(json!({"ok": true, "result": v}))
}
fn err(e: impl std::fmt::Display) -> Outcome {
    Outcome::Done(json!({"ok": false, "error": e.to_string()}))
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

/// Resolve a point from `{id}` (element centre) or `{x, y}`.
fn point(app: &FilmcraftApp, p: &Value) -> Result<egui::Pos2, String> {
    if let Some(id) = p.get("id").and_then(Value::as_str) {
        let e = app.auto.find(id).ok_or_else(|| format!("{RETRY}no element `{id}` (see ui.elements)"))?;
        let fx = p.get("fx").and_then(Value::as_f64).unwrap_or(0.5) as f32;
        let fy = p.get("fy").and_then(Value::as_f64).unwrap_or(0.5) as f32;
        return Ok(egui::pos2(e.rect[0] + e.rect[2] * fx, e.rect[1] + e.rect[3] * fy));
    }
    let x = p.get("x").and_then(Value::as_f64).ok_or("need `id` or `x`,`y`")?;
    let y = p.get("y").and_then(Value::as_f64).ok_or("need `y`")?;
    Ok(egui::pos2(x as f32, y as f32))
}

fn handle_ui_set(app: &mut FilmcraftApp, ctx: &egui::Context, p: &Value) -> Outcome {
    if let Err(e) = validate_timeline_patch(p) {
        return err(e);
    }
    let next_timeline_settings = match timeline_settings_patch(app, p) {
        Ok(settings) => settings,
        Err(e) => return err(e),
    };
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    // Text to Speech panel draft (voice, pitch, pace, text…), merged into the current one
    if let Some(patch) = p.get("tts") {
        let mut cur = serde_json::to_value(&app.ui.tts).unwrap_or_default();
        merge(&mut cur, patch);
        match serde_json::from_value(cur) {
            Ok(d) => app.ui.tts = d,
            Err(e) => return err(format!("bad `tts`: {e}")),
        }
    }
    if let Some(t) = s("tool") {
        match Tool::from_name(t) {
            Some(t) => app.ui.tool = t,
            None => return err(format!("unknown tool `{t}`")),
        }
    }
    if let Some(w) = s("workspace") {
        match crate::dock::find(&app.workspaces, w) {
            Some(w) => app.set_workspace(&w),
            None => return err(format!("unknown workspace `{w}`")),
        }
    }
    if let Some(m) = s("mode") {
        let mode = match m.to_ascii_lowercase().as_str() {
            "import" => Mode::Import,
            "export" => Mode::Export,
            _ => Mode::Edit,
        };
        app.set_mode(mode);
    }
    if let Some(th) = s("theme") {
        match crate::theme::ThemeKind::from_name(th) {
            Some(k) => crate::panels::settings::set_theme(app, ctx, k),
            None => return err("unknown theme (dark, medium, light)"),
        }
    }
    // the open Settings dialog: page and draft values (`{"page": id, "values": {key: value}}`)
    if let Some(st) = p.get("settings")
        && let Err(e) = crate::panels::settings::patch(app, st)
    {
        return err(e);
    }
    if let Some(f) = s("focused").and_then(PanelKind::from_name) {
        app.ui.focused = f;
    }
    if let Some(r) = s("playbackRes") {
        app.ui.program.res =
            PlaybackRes::ALL.into_iter().find(|x| x.label().eq_ignore_ascii_case(r) || format!("{x:?}").eq_ignore_ascii_case(r)).unwrap_or(app.ui.program.res);
    }
    let timeline = p.get("timeline");
    let explicit_view =
        timeline.is_some_and(|tl| ["pps", "scroll", "videoTrackHeight", "audioTrackHeight"].iter().any(|key| tl.get(*key).and_then(Value::as_f64).is_some()));
    let explicit_zoom_or_scroll = timeline.is_some_and(|tl| ["pps", "scroll"].iter().any(|key| tl.get(*key).and_then(Value::as_f64).is_some()));
    if explicit_view {
        app.prepare_timeline_view_for_control_edit();
    }
    if let Err(e) = set_timeline(app, p) {
        return err(e);
    }
    if explicit_view {
        app.explicit_timeline_view_edit(app.ui.timeline.fit_pending && !explicit_zoom_or_scroll);
    }
    if let Some(settings) = next_timeline_settings
        && settings != app.session.state.timeline_ui
    {
        app.session.state.timeline_ui = settings;
        app.session.project_view_changed();
    }
    if let Some(q) = s("effectsSearch") {
        app.ui.effects_search = q.to_string();
    }
    // Effect Controls keyframe selection (`[{clip, effect, param, mask?, time}]`), replaced;
    // references to missing keyframes are dropped by the panel
    if let Some(v) = p.get("keyframeSelection") {
        match serde_json::from_value(v.clone()) {
            Ok(sel) => app.ui.keyframe_selection = sel,
            Err(e) => return err(format!("`keyframeSelection`: {e}")),
        }
    }
    if let Some(v) = p.get("safeMargins").and_then(Value::as_bool) {
        app.ui.program.safe_margins = v;
    }
    // Monitor view state (serde fields of `MonitorView`), merged into the current state.
    if let Err(e) = set_monitor_views(app, p) {
        return err(e);
    }
    // Export mode state (`panels::export_mode::ExportUi`), deep-merged; `"preset": name`
    // applies that preset's settings first
    if let Some(patch) = p.get("export").filter(|v| v.is_object()) {
        if let Some(name) = patch.get("preset").and_then(Value::as_str)
            && name != crate::panels::export_mode::CUSTOM
            && !crate::panels::export_mode::apply_preset(app, name)
        {
            return err(format!("no export preset named `{name}`"));
        }
        let mut cur = serde_json::to_value(&app.ui.export).unwrap_or_default();
        merge(&mut cur, patch);
        match serde_json::from_value(cur) {
            Ok(e) => app.ui.export = e,
            Err(e) => return err(format!("`export`: {e}")),
        }
    }
    // panel settings (`panels::panel_state`): {"scopes": {...}, "timecode": {...}, …}, merged
    if let Some(patch) = p.get("panels") {
        let mut cur = serde_json::to_value(&app.ui.panels).unwrap_or_default();
        merge(&mut cur, patch);
        match serde_json::from_value(cur) {
            Ok(v) => app.ui.panels = v,
            Err(e) => return err(format!("`panels`: {e}")),
        }
    }
    // Project panel / Media Browser view state (`panels::project`, `panels::media_browser`), merged
    if let Err(e) = set_panel_views(app, p) {
        return err(e);
    }
    // Essential Graphics ▸ Browse and the template / font dialogs (`panels::graphics_templates`), merged
    if let Some(patch) = p.get("gfxTemplates") {
        let mut cur = serde_json::to_value(&app.ui.gfx_templates).unwrap_or_default();
        merge(&mut cur, patch);
        match serde_json::from_value(cur) {
            Ok(v) => app.ui.gfx_templates = v,
            Err(e) => return err(format!("`gfxTemplates`: {e}")),
        }
    }
    // the Type tool's text editing state: {"clip", "layer", "caret", "anchor"} (byte offsets) or null
    if let Some(v) = p.get("gfxEdit")
        && let Err(e) = set_gfx_edit(app, v)
    {
        return err(e);
    }
    // fields of the open Edit / Clip / File dialog (`panels::clip_dialogs`)
    if let Some(m) = p.get("clipDialog").and_then(Value::as_object) {
        let Some(d) = app.ui.clip_dialog.as_mut() else { return err("no clip dialog is open") };
        for (k, v) in m {
            d.params[k.as_str()] = v.clone();
        }
    }
    // fields of the open M3.11 menu dialog (`panels::menu_dialogs`)
    if let Some(m) = p.get("menuDialog").and_then(Value::as_object) {
        let Some(d) = app.ui.extras.dialog.as_mut() else { return err("no menu dialog is open") };
        for (k, v) in m {
            d.params[k.as_str()] = v.clone();
        }
    }
    ok(Value::Null)
}

/// The `timeline` part of a `ui.set` payload: playback zoom and scroll, fit, track heights
/// and the thumbnail mode.
fn set_timeline(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let Some(tl) = p.get("timeline") else { return Ok(()) };
    validate_timeline_patch(p)?;
    let thumbnails = match tl.get("thumbnails").and_then(Value::as_str) {
        Some(m) if m.eq_ignore_ascii_case("off") => Some(None),
        Some(m) => Some(Some(ThumbnailMode::from_name(m).ok_or_else(|| format!("unknown thumbnail mode `{m}` (off, head, headAndTail, continuous)"))?)),
        None => None,
    };
    if let Some(v) = tl.get("pps").and_then(Value::as_f64) {
        app.ui.timeline.target_pps = v;
    }
    if let Some(v) = tl.get("scroll").and_then(Value::as_f64) {
        app.ui.timeline.target_scroll = v;
    }
    if tl.get("fit").and_then(Value::as_bool) == Some(true) {
        app.ui.timeline.fit_pending = true;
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
    // Show Video Thumbnails: "off" or a mode ("head", "headAndTail", "continuous")
    if let Some(mode) = thumbnails {
        if let Some(mode) = mode {
            app.ui.timeline.show_thumbnails = true;
            app.ui.timeline.thumbnail_mode = mode;
        } else {
            app.ui.timeline.show_thumbnails = false;
        }
    }
    Ok(())
}

fn validate_timeline_patch(p: &Value) -> Result<(), String> {
    let Some(tl) = p.get("timeline") else { return Ok(()) };
    // Validate every fallible field before changing either Timeline state section.
    for field in ["videoTrackHeight", "audioTrackHeight"] {
        if let Some(value) = tl.get(field).and_then(Value::as_f64)
            && (!value.is_finite() || !(8.0..=600.0).contains(&value))
        {
            return Err(format!("timeline.{field} must be a finite number between 8 and 600"));
        }
    }
    let thumbnails = match tl.get("thumbnails").and_then(Value::as_str) {
        Some(m) if m.eq_ignore_ascii_case("off") => Some(None),
        Some(m) => Some(Some(ThumbnailMode::from_name(m).ok_or_else(|| format!("unknown thumbnail mode `{m}` (off, head, headAndTail, continuous)"))?)),
        None => None,
    };
    let _ = thumbnails;
    Ok(())
}

fn timeline_settings_patch(app: &FilmcraftApp, p: &Value) -> Result<Option<filmcraft_project::TimelineUiSettings>, String> {
    let Some(settings) = p.get("timelineSettings") else { return Ok(None) };
    let Some(max_zoom) = settings.get("maxZoomLevel") else {
        return Err("timelineSettings.maxZoomLevel is required".into());
    };
    let max_zoom = max_zoom.as_f64().ok_or("timelineSettings.maxZoomLevel must be a number")?;
    if !max_zoom.is_finite() || !(0.05..=3.0).contains(&max_zoom) {
        return Err("timelineSettings.maxZoomLevel must be between 0.05 and 3 seconds".into());
    }
    let mut updated = app.session.state.timeline_ui.clone();
    updated.max_zoom_seconds = max_zoom;
    updated.max_zoom_custom = true;
    updated.max_zoom_last_custom = max_zoom;
    Ok(Some(updated.checked()))
}

/// The `gfxEdit` part of a `ui.set` payload: which layer the Type tool edits. Resolves that
/// layer's identity from the document and refreshes the IME target when it changes.
fn set_gfx_edit(app: &mut FilmcraftApp, v: &Value) -> Result<(), String> {
    match serde_json::from_value::<Option<crate::state::GfxEdit>>(v.clone()) {
        Ok(mut e) => {
            // An explicit `ui.set.gfxEdit {clip, layer}` names the layer currently at
            // that index. Resolve its identity from the document instead of inheriting
            // a stale uid/fingerprint from a previous edit session: after a reorder,
            // delete or undo the requested index may now hold a different layer.
            if let Some(new) = e.as_mut() {
                match crate::panels::graphics::current_layer_identity(&app.session, new.clip, new.layer) {
                    Some((uid, fingerprint)) => {
                        new.uid = uid;
                        new.fingerprint = fingerprint;
                    }
                    None => {
                        new.uid = 0;
                        new.fingerprint = 0;
                    }
                }
            }
            let changed = match (&app.ui.gfx_edit, &e) {
                (None, None) => false,
                (Some(old), Some(new)) => {
                    // A stable uid is the owner key. The compact fingerprint only
                    // decides identity for a uid-less layer, and zero there means
                    // "the requested index" rather than a different owner.
                    old.clip != new.clip
                        || old.layer != new.layer
                        || old.uid != new.uid
                        || (new.uid == 0 && old.fingerprint != 0 && old.fingerprint != new.fingerprint)
                }
                _ => true,
            };
            if changed {
                app.restart_ime_target();
            } else if let (Some(old), Some(new)) = (&app.ui.gfx_edit, &e)
                && (old.caret, old.anchor) != (new.caret, new.anchor)
            {
                // Caret is not part of the stable owner. Only a known composition
                // becomes stale; commit-only input without one remains eligible.
                app.invalidate_ime_composition();
            }
            app.ui.gfx_edit = e;
            Ok(())
        }
        Err(e) => Err(format!("`gfxEdit`: {e}")),
    }
}

/// The `program` / `source` parts of a `ui.set` payload: serde fields of `MonitorView`,
/// merged into the current state.
fn set_monitor_views(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    // Monitor view state (serde fields of `MonitorView`), merged into the current state.
    for k in ["program", "source"] {
        let Some(patch) = p.get(k).and_then(Value::as_object) else { continue };
        let mv = if k == "program" { &mut app.ui.program } else { &mut app.ui.source };
        let mut cur = serde_json::to_value(&*mv).unwrap_or_default();
        if let Some(o) = cur.as_object_mut() {
            for (f, v) in patch {
                o.insert(f.clone(), v.clone());
            }
        }
        match serde_json::from_value(cur) {
            Ok(m) => *mv = m,
            Err(e) => return Err(format!("`{k}`: {e}")),
        }
    }
    Ok(())
}

/// The `projectPanel` / `mediaBrowser` parts of a `ui.set` payload: each panel's view state,
/// merged.
fn set_panel_views(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    // Project panel / Media Browser view state (`panels::project`, `panels::media_browser`), merged
    for (k, which) in [("projectPanel", 0), ("mediaBrowser", 1)] {
        let Some(patch) = p.get(k) else { continue };
        let mut cur = if which == 0 { serde_json::to_value(&app.ui.project_panel) } else { serde_json::to_value(&app.ui.media_browser) }.unwrap_or_default();
        merge(&mut cur, patch);
        let r = if which == 0 {
            serde_json::from_value(cur).map(|v| app.ui.project_panel = v)
        } else {
            serde_json::from_value(cur).map(|v| app.ui.media_browser = v)
        };
        if let Err(e) = r {
            return Err(format!("`{k}`: {e}"));
        }
    }
    Ok(())
}

fn handle_synthetic_input(app: &mut FilmcraftApp, p: &Value, method: &str) -> Outcome {
    let s = |key: &str| p.get(key).and_then(Value::as_str);
    match method {
        "ui.click" | "ui.move" => {
            let pos = match point(app, p) {
                Ok(p) => p,
                Err(e) if e.starts_with(RETRY) => return Outcome::Retry(e.trim_start_matches(RETRY).to_string()),
                Err(e) => return err(e),
            };
            // validate before queuing anything, so a refused count leaves no modifier held
            let count = if method == "ui.click" {
                match bounded_repetitions(p, "count", 1, 0, MAX_CLICK_COUNT) {
                    Ok(count) => count,
                    Err(error) => return err(error),
                }
            } else {
                0
            };
            let m = modifiers(p);
            app.synthetic.push(egui::Event::ModifiersChanged(m));
            app.synthetic.push(egui::Event::PointerMoved(pos));
            if method == "ui.click" {
                let button = match s("button") {
                    Some("right") => egui::PointerButton::Secondary,
                    Some("middle") => egui::PointerButton::Middle,
                    _ => egui::PointerButton::Primary,
                };
                for _ in 0..count {
                    app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: true, modifiers: m });
                    app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: false, modifiers: m });
                }
            }
            app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            Outcome::AfterInput
        }
        "ui.drag" => {
            let (Some(from), Some(to)) = (p.get("from"), p.get("to")) else { return err("need `from` and `to`") };
            let (a, b) = match (point(app, from), point(app, to)) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) | (_, Err(e)) if e.starts_with(RETRY) => return Outcome::Retry(e.trim_start_matches(RETRY).to_string()),
                (Err(e), _) | (_, Err(e)) => return err(e),
            };
            let steps = match bounded_repetitions(p, "steps", 12, 2, MAX_DRAG_STEPS) {
                Ok(steps) => steps,
                Err(error) => return err(error),
            };
            let m = modifiers(p);
            app.synthetic.push(egui::Event::ModifiersChanged(m));
            app.synthetic.push(egui::Event::PointerMoved(a));
            app.synthetic.push(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
            for i in 1..=steps {
                let f = i as f32 / steps as f32;
                app.synthetic.push(egui::Event::PointerMoved(a + (b - a) * f));
            }
            app.synthetic.push(egui::Event::PointerButton { pos: b, button: egui::PointerButton::Primary, pressed: false, modifiers: m });
            app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            Outcome::AfterInput
        }
        "ui.scroll" => {
            let pos = match point(app, p) {
                Ok(p) => p,
                Err(e) => return err(e),
            };
            let dx = p.get("dx").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let dy = p.get("dy").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            app.synthetic.push(egui::Event::ModifiersChanged(modifiers(p)));
            app.synthetic.push(egui::Event::PointerMoved(pos));
            app.synthetic.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                source: egui::MouseWheelSource::Wheel,
                delta: egui::vec2(dx, dy),
                modifiers: modifiers(p),
                phase: egui::TouchPhase::Move,
            });
            app.synthetic.push(egui::Event::PointerButton {
                pos: egui::pos2(-100.0, -100.0),
                button: egui::PointerButton::Extra1,
                pressed: false,
                modifiers: Default::default(),
            });
            app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            Outcome::AfterInput
        }
        "ui.key" => {
            let Some(name) = s("key") else { return err("missing `key`") };
            let Some((m, key)) = crate::menus::parse_shortcut(name) else { return err(format!("unknown key `{name}`")) };
            let m = as_pressed(m | modifiers(p));
            app.synthetic.push(egui::Event::ModifiersChanged(m));
            app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: m });
            app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: m });
            app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            Outcome::AfterInput
        }
        "ui.type" => {
            let Some(text) = s("text") else { return err("missing `text`") };
            app.synthetic.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            app.synthetic.push(egui::Event::Text(text.to_string()));
            app.synthetic.push(egui::Event::Key { key: egui::Key::F35, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() });
            Outcome::AfterInput
        }
        _ => err("unsupported synthetic input"),
    }
}

/// Execute one control request. Synthetic input is capped by `MAX_SYNTHETIC_EVENTS` before queueing, screenshot crops stay symbolic until capture, and
/// `gfxEdit` layer identity is resolved from the document.
pub fn handle(app: &mut FilmcraftApp, ctx: &egui::Context, req: &ControlRequest) -> Outcome {
    let p = &req.params;
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    if matches!(req.method.as_str(), "ui.click" | "ui.move" | "ui.drag" | "ui.scroll" | "ui.key" | "ui.type") && app.synthetic.len() >= MAX_SYNTHETIC_EVENTS {
        return err("too many synthetic input events are queued; wait for the current input to be processed");
    }
    match req.method.as_str() {
        "engine.execute" | "ui.menu.invoke" => {
            let Some(id) = s("command").or(s("id")) else { return err("missing `command`") };
            let params = p.get("params").cloned().unwrap_or(json!({}));
            let invoke = if req.method == "engine.execute" { crate::menus::invoke_command } else { crate::menus::invoke };
            // `engine.execute` never opens a parameter dialog (#1540); `ui.menu.invoke` is the menu
            app.engine_call = req.method == "engine.execute";
            let r = invoke(app, ctx, id, params);
            app.engine_call = false;
            match r {
                Ok(v) => ok(v),
                Err(e) => err(e),
            }
        }
        "engine.commands" => match app.session.execute("command.list", json!({})) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        },
        "ui.menu.list" => ok(serde_json::to_value(crate::menus::menu_items_with_focus(app, ctx)).unwrap_or_default()),
        "ui.inspect" => ok(inspect(app, ctx)),
        "ui.docking" => {
            let hits = crate::dock_ui::hit_rects(ctx);
            ok(json!({"layout": app.ui.dock, "focused": app.ui.focused, "maximized": app.ui.keys.maximized, "hitRects": hits}))
        }
        "perf.stats" => ok(crate::perf::stats(app)),
        "ui.elements" => {
            if app.timeline_still < 2 {
                // rects of timeline elements are still moving (e.g. the fit after opening a sequence)
                return Outcome::Retry("the timeline is still zooming".into());
            }
            let prefix = s("prefix").unwrap_or("");
            ok(serde_json::to_value(app.auto.query(prefix)).unwrap_or_default())
        }
        "ui.set" => handle_ui_set(app, ctx, p),
        "ui.panel.show" | "ui.panel.close" => {
            let Some(panel) = s("panel").and_then(PanelKind::from_name) else { return err("unknown `panel`") };
            if req.method == "ui.panel.show" {
                app.show_panel(panel);
            } else {
                if let Err(error) = app.apply_dock(craft_behavior::dock::Action::close(panel)) {
                    return err(&error);
                }
            }
            ok(Value::Null)
        }
        "ui.click" | "ui.move" | "ui.drag" | "ui.scroll" | "ui.key" | "ui.type" => handle_synthetic_input(app, p, req.method.as_str()),

        "ui.timeline.hit" => {
            let pos = match point(app, p) {
                Ok(p) => p,
                Err(e) => return err(e),
            };
            ok(crate::panels::timeline::hit_json(app, pos, modifiers(p)))
        }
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
        "ui.screenshot" => {
            // Keep the target symbolic: the crop must come from the layout that is actually
            // captured, not from whatever the registry held when this control request arrived.
            let crop = if let Some(panel) = s("panel") {
                let Some(pk) = PanelKind::from_name(panel) else { return err(format!("unknown panel `{panel}`")) };
                Some(crate::capture::CropTarget::Element(format!("panel.{}", pk.id())))
            } else {
                s("id").map(|id| crate::capture::CropTarget::Element(id.to_string()))
            };
            // Bring the window on screen so a frame is presented, without taking keyboard focus.
            app.raise_for_control(ctx);
            Outcome::Screenshot { path: s("path").map(str::to_string), crop }
        }
        "ui.resize" => {
            let w = p.get("width").and_then(Value::as_f64).unwrap_or(1600.0) as f32;
            let h = p.get("height").and_then(Value::as_f64).unwrap_or(1000.0) as f32;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w, h)));
            ok(Value::Null)
        }
        "ui.focus" => {
            if p.is_null() || p.as_object().is_some_and(|object| object.is_empty()) {
                // Existing explicit request: activate the app and take OS keyboard focus.
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                return ok(Value::Null);
            }
            let Some(object) = p.as_object().filter(|object| object.len() == 1 && object.contains_key("id")) else {
                return err("ui.focus expects {} or {id: string}");
            };
            let Some(id) = object.get("id").and_then(Value::as_str) else { return err("ui.focus needs a string `id`") };
            let Some(element) = app.auto.find(id) else { return err(format!("no element `{id}` (see ui.elements)")) };
            let Some(widget_id) = element.response_id else { return err(format!("element `{id}` has no focusable widget")) };
            let Some(response) = ctx.read_response(widget_id) else { return err(format!("widget `{id}` is not present")) };
            if !response.enabled()
                || !response.sense.is_focusable()
                || !response.interact_rect.is_finite()
                || !response.interact_rect.is_positive()
                || !response.interact_rect.intersects(ctx.content_rect())
            {
                return err(format!("widget `{id}` is not enabled, visible and focusable"));
            }
            // A widget target never activates the native window. The next ui.inspect reports
            // actual focus ownership separately from this request acknowledgement.
            response.request_focus();
            ok(json!({"focusRequested": id, "widgetId": format!("{:016x}", widget_id.value())}))
        }
        "app.quit" => {
            // scripted quits don't wait on the save prompt; unsaved changes stay in the recovery journal
            app.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ok(Value::Null)
        }
        m => err(format!("unknown method `{m}`")),
    }
}

/// Merge `patch` into `v` (objects recursively; other values replace).
fn merge(v: &mut Value, patch: &Value) {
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

/// Read-only JSON snapshot; focus and element counts come from the current accepted registry pass.
pub fn inspect(app: &FilmcraftApp, ctx: &egui::Context) -> Value {
    let size = ctx.content_rect().size();
    let pointer_hover_pos = ctx.input(|input| input.pointer.hover_pos());
    let pointer_press_origin = ctx.input(|input| input.pointer.press_origin());
    let (primary_down, shift_down) = ctx.input(|input| (input.pointer.primary_down(), input.modifiers.shift));
    let keyboard_focus = ctx.memory(|memory| memory.focused()).map(|id| {
        let elements: Vec<_> = app.auto.all().iter().filter(|element| element.response_id == Some(id)).collect();
        json!({
            "widgetId": format!("{:016x}", id.value()),
            "elementIds": elements.iter().map(|element| element.id.as_str()).collect::<Vec<_>>(),
            "label": elements.first().map(|element| element.label.as_str()),
            "active": ctx.read_response(id).is_some_and(|response| response.has_focus()),
        })
    });
    // Agents in the open window: where the link stands (`port`, `launchFlags`, `error`), the suite's
    // `AI-MCP` flag and whether the launcher's switch lets agents in now.
    #[cfg(not(target_arch = "wasm32"))]
    let agents = {
        let mut v = serde_json::to_value(app.agents.status()).unwrap_or(Value::Null);
        v["mcpFlag"] = json!(app.agents.mcp_flag());
        v["allowed"] = json!(app.agents.allowed());
        v
    };
    #[cfg(target_arch = "wasm32")]
    let agents = Value::Null;
    json!({
        "window": [size.x, size.y],
        "pixelsPerPoint": ctx.pixels_per_point(),
        "fps": app.fps,
        "keyboardFocus": keyboard_focus,
        "input": {"mode": if app.control_input_only { "controlOnly" } else { "interactive" },
            "nativeWindowFocused": app.native_window_focused, "effectiveWindowFocused": ctx.input(|input| input.focused),
            "primaryButtonDown": primary_down, "shiftDown": shift_down},
        "pointerHoverPos": pointer_hover_pos.map(|p| [p.x, p.y]),
        "pointerPressOrigin": pointer_press_origin.map(|p| [p.x, p.y]),
        "timelineSliderDrag": {
            "zoomBar": matches!(app.tl.drag, Some(crate::panels::timeline::Drag::ZoomBar { .. })),
            "trackSlider": app.tl.track_slider_dragging},
        "control": app.control_status.as_ref().map(|c| json!({"port": c.port, "listening": c.error.is_none(), "error": c.error})),
        "agents": agents,
        "ui": app.ui,
        "sourcePlayback": {"playing": app.source_playback.clock.playing, "audioClock": app.source_playback.clock.audio_clock, "playhead": app.session.state.source_playhead.0},
        "playback": {"playing": app.playback.playing, "speed": app.playback.speed, "loop": app.playback.looping, "audioClock": app.playback.audio_clock, "dropped": app.playback.meter.counts().1, "shown": app.playback.meter.counts().0, "preroll": app.playback.preroll.is_some()},
        "playhead": app.session.playhead().0,
        "activeSequence": app.session.state.active_sequence.map(|i| i.0),
        "selection": app.session.state.selection.iter().map(|c| c.0).collect::<Vec<_>>(),
        "elements": app.auto.all().len(),
        "dialog": app.dialog.map(|d| format!("{d:?}")),
    })
}

/// Save a screenshot (optionally cropped to a rect in points) as PNG; returns the reply JSON.
pub fn save_screenshot(ctx: &egui::Context, image: &egui::ColorImage, path: Option<&str>, crop: Option<[f32; 4]>) -> Value {
    save_screenshot_with_ppp(image, path, crop, ctx.pixels_per_point())
}

/// Intersect a crop rectangle in points with the captured image, converting through `ppp`.
///
/// Negative origins are clipped to the image rather than saturated while keeping the requested
/// width, which would shift the captured region. A crop that does not overlap the image (or has a
/// non-finite or non-positive size) is refused instead of returning a zero-sized or wrong image.
fn crop_pixels(size: [usize; 2], crop: Option<[f32; 4]>, ppp: f32) -> Result<(usize, usize, usize, usize), String> {
    let [w, h] = size;
    let Some([x, y, cw, ch]) = crop else { return Ok((0, 0, w, h)) };
    if !(x.is_finite() && y.is_finite() && cw.is_finite() && ch.is_finite()) || cw <= 0.0 || ch <= 0.0 {
        return Err("screenshot crop must be a finite rectangle with positive width and height".into());
    }
    let ppp = f64::from(ppp);
    let clamp = |v: f64, max: usize| v.max(0.0).min(max as f64);
    let x0 = clamp(f64::from(x) * ppp, w).floor() as usize;
    let y0 = clamp(f64::from(y) * ppp, h).floor() as usize;
    let x1 = clamp((f64::from(x) + f64::from(cw)) * ppp, w).ceil() as usize;
    let y1 = clamp((f64::from(y) + f64::from(ch)) * ppp, h).ceil() as usize;
    let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    if cw == 0 || ch == 0 {
        return Err("screenshot crop does not intersect the image".into());
    }
    Ok((x0, y0, cw, ch))
}

/// Save a screenshot whose scale was captured with the request. Hidden logic ticks must not read
/// `Context::pixels_per_point()` for an image produced from a different UI pass.
pub fn save_screenshot_with_ppp(image: &egui::ColorImage, path: Option<&str>, crop: Option<[f32; 4]>, ppp: f32) -> Value {
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let (x0, y0, cw, ch) = match crop_pixels(image.size, crop, ppp) {
        Ok(rect) => rect,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let [w, _] = image.size;
    let Some(capacity) = cw.checked_mul(ch).and_then(|pixels| pixels.checked_mul(std::mem::size_of::<egui::Color32>())) else {
        return json!({"ok": false, "error": "screenshot crop size overflows the image buffer"});
    };
    let mut rgba = Vec::with_capacity(capacity);
    for y in y0..y0 + ch {
        for x in x0..x0 + cw {
            let c = image.pixels[y * w + x];
            rgba.extend_from_slice(&[c.r(), c.g(), c.b(), 255]);
        }
    }
    if cfg!(target_arch = "wasm32") {
        // No filesystem on the web: the PNG comes back in the reply.
        return match encode_png(&rgba, cw as u32, ch as u32) {
            Ok(png) => json!({"ok": true, "result": {"pngBase64": base64(&png), "width": cw, "height": ch}}),
            Err(e) => json!({"ok": false, "error": e}),
        };
    }
    let path = match path {
        Some(p) => p.to_string(),
        None => match filmcraft_engine::private_temp_dir() {
            Ok(d) => d.join("filmcraft-screenshot.png").to_string_lossy().to_string(),
            Err(e) => return json!({"ok": false, "error": format!("no private temporary folder: {e}")}),
        },
    };
    match encode_png(&rgba, cw as u32, ch as u32) {
        Ok(png) => match std::fs::write(&path, png) {
            Ok(()) => json!({"ok": true, "result": {"path": path, "width": cw, "height": ch}}),
            Err(e) => json!({"ok": false, "error": e.to_string()}),
        },
        Err(e) => json!({"ok": false, "error": e}),
    }
}

/// Standard base64 (RFC 4648, with padding).
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(A[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Minimal PNG encoder (stored deflate blocks, no compression dependency).
pub fn encode_png(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    fn chunk(out: &mut Vec<u8>, ty: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = Vec::with_capacity(4 + data.len());
        c.extend_from_slice(ty);
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc(&c).to_be_bytes());
    }
    fn crc(d: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in d {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    let row = (w as usize)
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(1))
        .and_then(|bytes| bytes.checked_mul(h as usize))
        .ok_or_else(|| "PNG size overflows the image buffer".to_string())?;
    let mut raw = Vec::with_capacity(row);
    for y in 0..h as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * w as usize * 4..(y + 1) * w as usize * 4]);
    }
    // zlib stream with stored blocks
    let mut z = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(last as u8);
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

#[cfg(test)]
mod input_bounds_tests {
    use super::*;

    /// Create an empty editor session for inspecting queued synthetic input without a window.
    fn app() -> FilmcraftApp {
        FilmcraftApp::new(filmcraft_engine::Session::default())
    }

    /// Dispatch a control request and fail the test if hostile parameters cause a panic.
    fn request(app: &mut FilmcraftApp, method: &str, params: Value) -> Outcome {
        let (req, _) = ControlRequest::new(method, params);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(app, &egui::Context::default(), &req)))
            .expect("hostile control parameters must not panic")
    }

    #[test]
    fn height_only_control_patch_inherits_the_active_sequence_view_before_first_sync() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        let stored =
            filmcraft_engine::project::SequenceView { pps: 91.0, scroll: 27.0, v_scroll: 11.0, a_scroll: 13.0, video_track_h: 60.0, audio_track_h: 70.0 };
        app.session.state.timeline_views.insert(active, stored);

        let result = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 84.0}}));
        assert!(matches!(result, Outcome::Done(_)));
        let saved = app.session.state.timeline_views.get(&active).copied().unwrap();
        assert_eq!((saved.pps, saved.scroll, saved.v_scroll, saved.a_scroll), (91.0, 27.0, 11.0, 13.0));
        assert_eq!((saved.video_track_h, saved.audio_track_h), (84.0, 70.0));
    }

    #[test]
    fn control_view_patch_keeps_edits_in_a_buffer_owned_by_the_active_document() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        app.timeline_view_of = Some(active);
        app.timeline_view_document_epoch = app.session.document_epoch;
        app.ui.timeline.target_pps = 123.0;
        app.ui.timeline.target_scroll = 45.0;

        app.prepare_timeline_view_for_control_edit();
        assert_eq!((app.ui.timeline.target_pps, app.ui.timeline.target_scroll), (123.0, 45.0));
    }

    #[test]
    fn partial_zoom_patch_after_sequence_switch_uses_the_new_sequence_baseline() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        app.ui.timeline.target_pps = 200.0;
        app.ui.timeline.target_scroll = 120.0;
        app.sync_timeline_view();
        app.session.execute("file.newSequence", json!({"name": "Unfitted"})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        app.sync_timeline_view();
        assert!(app.ui.timeline.fit_pending);
        assert_eq!((app.ui.timeline.target_pps, app.ui.timeline.target_scroll), (40.0, 0.0));

        let result = request(&mut app, "ui.set", json!({"timeline": {"pps": 37.0}}));
        assert!(matches!(result, Outcome::Done(_)));
        let stored = app.session.state.timeline_views.get(&active).copied().unwrap();
        assert_eq!((stored.pps, stored.scroll), (37.0, 0.0));

        let result = request(&mut app, "ui.set", json!({"timeline": {"pps": 49.0, "scroll": 11.0}}));
        assert!(matches!(result, Outcome::Done(_)));
        let stored = app.session.state.timeline_views.get(&active).copied().unwrap();
        assert_eq!((stored.pps, stored.scroll), (49.0, 11.0));
    }

    #[test]
    fn partial_view_patch_before_sequence_sync_inherits_the_new_active_sequence() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let first = app.session.state.active_sequence.unwrap();
        app.timeline_view_of = Some(first);
        app.timeline_view_document_epoch = app.session.document_epoch;
        app.ui.timeline.target_pps = 200.0;
        app.ui.timeline.target_scroll = 120.0;
        app.ui.timeline.video_track_h = 40.0;
        app.session.execute("file.newSequence", json!({"name": "Second"})).unwrap();
        let second = app.session.state.active_sequence.unwrap();
        let stored =
            filmcraft_engine::project::SequenceView { pps: 91.0, scroll: 27.0, v_scroll: 8.0, a_scroll: 9.0, video_track_h: 60.0, audio_track_h: 70.0 };
        app.session.state.timeline_views.insert(second, stored);

        let result = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 84.0}}));
        assert!(matches!(result, Outcome::Done(_)));
        let saved = app.session.state.timeline_views.get(&second).copied().unwrap();
        assert_eq!((saved.pps, saved.scroll, saved.v_scroll, saved.a_scroll), (91.0, 27.0, 8.0, 9.0));
        assert_eq!((saved.video_track_h, saved.audio_track_h), (84.0, 70.0));
    }

    /// `ui.inspect` reports the control listener's state, so an agent sees a bind failure the
    /// status bar showed only in passing (#3313).
    #[test]
    fn inspect_reports_the_control_listener() {
        let mut a = app();
        assert_eq!(inspect(&a, &egui::Context::default())["control"], Value::Null);
        a.control_status = Some(ControlStatus { port: 9886, error: None });
        assert_eq!(inspect(&a, &egui::Context::default())["control"], json!({"port": 9886, "listening": true, "error": null}));
        a.control_status = Some(ControlStatus { port: 9886, error: Some("port in use".into()) });
        assert_eq!(inspect(&a, &egui::Context::default())["control"], json!({"port": 9886, "listening": false, "error": "port in use"}));
    }

    /// Require an immediate error naming `field`, with all previously queued input unchanged.
    fn assert_rejected(app: &mut FilmcraftApp, method: &str, params: Value, field: &str) {
        let before = app.synthetic.clone();
        let Outcome::Done(reply) = request(app, method, params) else { panic!("invalid input must return an error immediately") };
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains(field), "{reply}");
        assert_eq!(app.synthetic, before, "rejection must not queue partial input or change existing input");
    }

    /// Check the first rejected click count without allocating an enormous event queue.
    #[test]
    fn click_count_above_limit_is_rejected() {
        // A small boundary value reproduces the missing guard without exhausting memory.
        assert_rejected(&mut app(), "ui.click", json!({"x": 10, "y": 20, "count": 11}), "count");
    }

    /// Check that one step above the drag limit returns an error before queuing input.
    #[test]
    fn drag_steps_above_limit_are_rejected() {
        assert_rejected(&mut app(), "ui.drag", json!({"from": {"x": 0, "y": 0}, "to": {"x": 10, "y": 20}, "steps": 1025}), "steps");
    }

    /// Reject extreme counts and malformed types while preserving pending and subsequent input.
    #[test]
    fn hostile_counts_and_steps_leave_pending_input_unchanged() {
        let mut app = app();
        app.synthetic.push(egui::Event::PointerGone);
        for value in [json!(u32::MAX), json!(u64::MAX), json!(-1), json!(1.5), json!("2"), json!(true), json!([]), json!({})] {
            assert_rejected(&mut app, "ui.click", json!({"x": 10, "y": 20, "count": value}), "count");
            assert_rejected(&mut app, "ui.drag", json!({"from": {"x": 0, "y": 0}, "to": {"x": 10, "y": 20}, "steps": value}), "steps");
        }
        // A rejected request must not prevent subsequent valid input.
        assert!(matches!(request(&mut app, "ui.click", json!({"x": 10, "y": 20})), Outcome::AfterInput));
    }

    /// Verify missing/null defaults, accepted click bounds, button pairs and modifier resets.
    #[test]
    fn valid_click_counts_preserve_button_pairs_and_modifiers() {
        let mut app = app();
        let pos = egui::pos2(10.0, 20.0);
        let modifiers = egui::Modifiers { shift: true, ..Default::default() };
        for (value, count) in [(None, 1), (Some(Value::Null), 1), (Some(json!(0)), 0), (Some(json!(1)), 1), (Some(json!(2)), 2), (Some(json!(10)), 10)] {
            app.synthetic.clear();
            let mut params = json!({"x": 10, "y": 20, "button": "right", "modifiers": {"shift": true}});
            if let Some(v) = value {
                params["count"] = v;
            }
            assert!(matches!(request(&mut app, "ui.click", params), Outcome::AfterInput));
            let mut expected = vec![egui::Event::ModifiersChanged(modifiers), egui::Event::PointerMoved(pos)];
            for _ in 0..count {
                for pressed in [true, false] {
                    expected.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers });
                }
            }
            expected.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            assert_eq!(app.synthetic, expected);
        }
        app.synthetic.clear();
        assert!(matches!(request(&mut app, "ui.move", json!({"x": 10, "y": 20, "count": u64::MAX})), Outcome::AfterInput));
        assert_eq!(app.synthetic.len(), 3, "ui.move does not use count");
    }

    #[test]
    fn invalid_thumbnail_mode_does_not_partially_apply_timeline_settings() {
        let mut app = app();
        let before = (
            app.ui.timeline.target_pps,
            app.ui.timeline.target_scroll,
            app.ui.timeline.video_track_h,
            app.ui.timeline.show_thumbnails,
            app.ui.timeline.thumbnail_mode,
        );
        let result = set_timeline(
            &mut app,
            &json!({"timeline": {
                "pps": 123.0,
                "scroll": 7.0,
                "videoTrackHeight": 55.0,
                "thumbnails": "not-a-mode"
            }}),
        );
        assert!(result.is_err());
        assert_eq!(
            (
                app.ui.timeline.target_pps,
                app.ui.timeline.target_scroll,
                app.ui.timeline.video_track_h,
                app.ui.timeline.show_thumbnails,
                app.ui.timeline.thumbnail_mode,
            ),
            before,
            "invalid mode must reject the entire Timeline update"
        );
    }

    #[test]
    fn invalid_track_height_is_field_specific_and_does_not_partially_apply_timeline_settings() {
        let mut app = app();
        let before = (app.ui.timeline.target_pps, app.ui.timeline.audio_track_h);
        let result = set_timeline(&mut app, &json!({"timeline": {"pps": 123.0, "audioTrackHeight": 601.0}}));
        assert_eq!(result.unwrap_err(), "timeline.audioTrackHeight must be a finite number between 8 and 600");
        assert_eq!((app.ui.timeline.target_pps, app.ui.timeline.audio_track_h), before);
    }

    #[test]
    fn timeline_geometry_and_project_settings_validate_before_either_is_applied() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let before_height = app.ui.timeline.video_track_h;
        let before_zoom = app.session.state.timeline_ui.max_zoom_seconds;
        let before_epoch = app.session.view_epoch;

        let Outcome::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 64.0}, "timelineSettings": {"maxZoomLevel": 3.1}}))
        else {
            panic!("an invalid combined patch should return an error")
        };
        assert_eq!(reply["ok"], false);
        assert_eq!(app.ui.timeline.video_track_h, before_height);
        assert_eq!(app.session.state.timeline_ui.max_zoom_seconds, before_zoom);
        assert_eq!(app.session.view_epoch, before_epoch);

        let Outcome::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 64.0}, "timelineSettings": {"maxZoomLevel": 2.0}}))
        else {
            panic!("a valid combined patch should be acknowledged")
        };
        assert_eq!(reply["ok"], true);
        assert_eq!(app.ui.timeline.video_track_h, 64.0);
        assert_eq!(app.session.state.timeline_ui.max_zoom_seconds, 2.0);
        assert_ne!(app.session.view_epoch, before_epoch, "both sections use the normal persistence path");
    }

    #[test]
    fn explicit_timeline_settings_are_saved_before_the_control_reply() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        app.ui.timeline.fit_pending = true;
        let Outcome::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 64.0}})) else {
            panic!("a valid Timeline view update should be acknowledged")
        };
        assert_eq!(reply["ok"], true);
        assert!(app.session.state.timeline_pending_fits.contains(&active), "track height must not cancel the pending fit");
        assert_eq!(app.session.state.timeline_views.get(&active).map(|view| view.video_track_h), Some(64.0));
        assert_ne!(app.session.view_epoch, app.session.saved_view_epoch, "the acknowledged view must be marked unsaved");

        let Outcome::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"pps": 120.0, "scroll": 3.5}})) else {
            panic!("explicit zoom and scroll should be acknowledged")
        };
        assert_eq!(reply["ok"], true);
        assert!(!app.session.state.timeline_pending_fits.contains(&active));
        let view = app.session.state.timeline_views.get(&active).unwrap();
        assert_eq!((view.pps, view.scroll), (120.0, 3.5));
    }

    #[test]
    fn cancelling_a_pending_fit_with_its_stored_geometry_is_saved_once() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        let view = filmcraft_engine::project::SequenceView { pps: 40.0, scroll: 0.0, v_scroll: 0.0, a_scroll: 0.0, video_track_h: 60.0, audio_track_h: 56.0 };
        app.session.state.timeline_views.insert(active, view);
        app.session.state.timeline_pending_fits.insert(active);
        app.ui.timeline.fit_pending = true;
        let saved_epoch = app.session.saved_view_epoch;

        let Outcome::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"pps": 40.0, "scroll": 0.0}})) else {
            panic!("an explicit request to keep the current zoom should be acknowledged")
        };
        assert_eq!(reply["ok"], true);
        assert!(!app.session.state.timeline_pending_fits.contains(&active), "the fit policy is cleared even though geometry is unchanged");
        assert_ne!(app.session.view_epoch, saved_epoch, "clearing the fit policy is a saved view change");
        let changed_epoch = app.session.view_epoch;

        request(&mut app, "ui.set", json!({"timeline": {"pps": 40.0, "scroll": 0.0}}));
        assert_eq!(app.session.view_epoch, changed_epoch, "repeating the same view and fit policy stays clean");
    }

    /// Verify missing/null defaults and accepted drag bounds retain endpoints and button release.
    #[test]
    fn valid_drag_steps_preserve_defaults_endpoints_and_release() {
        let mut app = app();
        for (value, steps) in [(None, 12), (Some(Value::Null), 12), (Some(json!(0)), 2), (Some(json!(1)), 2), (Some(json!(2)), 2), (Some(json!(1024)), 1024)] {
            app.synthetic.clear();
            let mut params = json!({"from": {"x": 0, "y": 0}, "to": {"x": 10, "y": 20}, "modifiers": {"shift": true}});
            if let Some(v) = value {
                params["steps"] = v;
            }
            assert!(matches!(request(&mut app, "ui.drag", params), Outcome::AfterInput));
            assert_eq!(app.synthetic.len(), steps + 5);
            let modifiers = egui::Modifiers { shift: true, ..Default::default() };
            assert_eq!(app.synthetic[0], egui::Event::ModifiersChanged(modifiers));
            assert_eq!(app.synthetic[1], egui::Event::PointerMoved(egui::pos2(0.0, 0.0)));
            assert_eq!(
                app.synthetic[2],
                egui::Event::PointerButton { pos: egui::pos2(0.0, 0.0), button: egui::PointerButton::Primary, pressed: true, modifiers }
            );
            assert_eq!(app.synthetic[steps + 2], egui::Event::PointerMoved(egui::pos2(10.0, 20.0)));
            assert_eq!(
                app.synthetic[steps + 3],
                egui::Event::PointerButton { pos: egui::pos2(10.0, 20.0), button: egui::PointerButton::Primary, pressed: false, modifiers }
            );
            assert_eq!(app.synthetic[steps + 4], egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        }
    }
}

#[cfg(test)]
mod base64_tests {
    use serde_json::json;

    #[test]
    fn rfc4648_vectors() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(super::base64(i.as_bytes()), o);
        }
    }

    /// Negative and overhanging panel origins clip to the visible image without shifting the requested region, at any scale.
    #[test]
    fn screenshot_crop_clips_negative_panel_origin() {
        // A panel starting two points left of / one point above the window: only the visible
        // 2×3 pixels are captured, not the requested 4×4 starting at (0, 0).
        assert_eq!(super::crop_pixels([8, 8], Some([-2.0, -1.0, 4.0, 4.0]), 1.0).unwrap(), (0, 0, 2, 3));
        // The same crop at 2× scale clips the same logical region to the pixel grid.
        assert_eq!(super::crop_pixels([16, 16], Some([-2.0, -1.0, 4.0, 4.0]), 2.0).unwrap(), (0, 0, 4, 6));
        // Partly outside on the right/bottom uses the visible remainder.
        assert_eq!(super::crop_pixels([8, 8], Some([6.0, 5.0, 4.0, 4.0]), 1.0).unwrap(), (6, 5, 2, 3));
    }

    /// Crops with no overlap or a non-finite/non-positive size are refused, never rendered as a zero-sized image.
    #[test]
    fn screenshot_crop_outside_the_image_is_refused() {
        for crop in [[-8.0, -8.0, 4.0, 4.0], [8.0, 0.0, 4.0, 4.0], [0.0, 9.0, 4.0, 4.0]] {
            let err = super::crop_pixels([8, 8], Some(crop), 1.0).expect_err("a crop outside the image must be refused");
            assert!(err.contains("does not intersect"), "{err}");
        }
        for crop in [[0.0, 0.0, 0.0, 4.0], [0.0, 0.0, -4.0, 4.0], [f32::NAN, 0.0, 4.0, 4.0], [0.0, 0.0, f32::INFINITY, 4.0]] {
            let err = super::crop_pixels([8, 8], Some(crop), 1.0).expect_err("an invalid crop must be refused");
            assert!(err.contains("finite rectangle"), "{err}");
        }
    }

    #[test]
    fn synthetic_event_repetition_is_bounded() {
        assert_eq!(super::bounded_repetitions(&json!({}), "count", 1, 0, super::MAX_CLICK_COUNT).unwrap(), 1);
        assert_eq!(super::bounded_repetitions(&json!({"steps": 1}), "steps", 12, 2, super::MAX_DRAG_STEPS).unwrap(), 2);
        assert!(super::bounded_repetitions(&json!({"count": u64::MAX}), "count", 1, 0, super::MAX_CLICK_COUNT).is_err());
        assert!(super::bounded_repetitions(&json!({"steps": "many"}), "steps", 12, 2, super::MAX_DRAG_STEPS).is_err());
    }
}
