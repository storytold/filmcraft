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
//! - `ui.set {tool?, workspace?, mode?, theme?, focused?, playbackRes?, timeline?:{pps,scroll}, …}`;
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
use craft::automation::synthetic::{Click, Move, Release};
use craft::ui::runtime::windows::WindowHost;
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

/// The nodes of `tree` keyed `key`. The Timeline widget keeps a zoom bar and a vertical bar of its own, clipped away
/// under the Timeline sliders that replace them, whose keys the sliders reuse: of several nodes a key names, those
/// with an area are the ones on screen.
fn shown_nodes(tree: &craft::ui::runtime::egui::access::AccessTree, key: &str) -> Vec<craft::ui::runtime::egui::access::NodeKey> {
    let all = tree.find_key(key);
    if let Some(ours) = crate::automation::published_node(key)
        && let Some(node) = all.iter().copied().find(|node| node.raw() == ours)
    {
        return vec![node];
    }
    let shown: Vec<_> = all.iter().copied().filter(|node| tree.bounds_of(*node).is_some_and(|r| r.width() > 0.0 && r.height() > 0.0)).collect();
    if shown.is_empty() { all } else { shown }
}

/// A click on an id the app published (a painted slider, which has no access action) as a pointer click at the middle
/// of its rect, or at the fraction `fx`, `fy` of it.
fn pointer_click(ctx: &egui::Context, p: &Value) -> Option<Value> {
    let key = p.get("id")?.as_str()?;
    crate::automation::published_node(key)?;
    let rect = keyed_rect(ctx, key).ok()?;
    let fraction = |name: &str| p.get(name).and_then(Value::as_f64).unwrap_or(0.5) as f32;
    let at = rect.min + rect.size() * egui::vec2(fraction("fx"), fraction("fy"));
    let mut out = p.as_object()?.clone();
    for field in ["id", "fx", "fy"] {
        out.remove(field);
    }
    out.insert("x".into(), json!(at.x));
    out.insert("y".into(), json!(at.y));
    Some(Value::Object(out))
}

/// `p` with each automation key (`id`) that names several nodes replaced by the id of the one on screen.
fn single_ids(ctx: &egui::Context, p: &Value) -> Value {
    fn walk(tree: &craft::ui::runtime::egui::access::AccessTree, value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (name, inner) in map.iter_mut() {
                    if name == "id"
                        && let Value::String(text) = inner
                        && text.parse::<u64>().is_err()
                        && tree.find_key(text).len() > 1
                        && let [one] = shown_nodes(tree, text).as_slice()
                    {
                        *inner = Value::String(one.raw().to_string());
                    } else {
                        walk(tree, inner);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| walk(tree, item)),
            _ => {}
        }
    }
    let Some(tree) = WindowHost::of(ctx).access_tree_view(ViewportId::ROOT) else { return p.clone() };
    let mut out = p.clone();
    walk(&tree, &mut out);
    out
}

/// The screen rect of the one node the window's access tree (of the last presented frame) reports
/// with automation key `key`.
fn keyed_rect(ctx: &egui::Context, key: &str) -> Result<egui::Rect, String> {
    let tree = WindowHost::of(ctx).access_tree_view(ViewportId::ROOT).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
    rect_in(&tree, key)
}

/// The rect of the one node of `tree` keyed `key`.
fn rect_in(tree: &craft::ui::runtime::egui::access::AccessTree, key: &str) -> Result<egui::Rect, String> {
    match shown_nodes(tree, key).as_slice() {
        [one] => tree
            .bounds_of(*one)
            .filter(|r| r.is_finite() && r.width() > 0.0 && r.height() > 0.0)
            .ok_or_else(|| format!("element `{key}` has no place on the screen")),
        [] => Err(format!("no element `{key}` (see ui.elements)")),
        many => Err(format!("{} elements are keyed `{key}`", many.len())),
    }
}

/// The window that shows the one node keyed `key`, and its rect in that window's coordinates: the main window's,
/// else a floating panel's own OS window (as `ui.elements` reports it with `window`).
fn keyed_place(app: &FilmcraftApp, ctx: &egui::Context, key: &str) -> Result<(ViewportId, egui::Rect), String> {
    let host = WindowHost::of(ctx);
    let main = host.access_tree_view(ViewportId::ROOT).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
    if !main.find_key(key).is_empty() {
        return rect_in(&main, key).map(|rect| (ViewportId::ROOT, rect));
    }
    for (_, viewport) in &app.dock_windows {
        if let Some(tree) = host.access_tree_view(*viewport)
            && !tree.find_key(key).is_empty()
        {
            return rect_in(&tree, key).map(|rect| (*viewport, rect));
        }
    }
    Err(format!("no element `{key}` (see ui.elements)"))
}

/// Resolve a point from `{id, fx?, fy?}` (a fraction of the keyed element's rect, its centre by
/// default) or `{x, y}`.
fn point(ctx: &egui::Context, p: &Value) -> Result<egui::Pos2, String> {
    if let Some(id) = p.get("id").and_then(Value::as_str) {
        let rect = keyed_rect(ctx, id)?;
        let fraction = |k: &str| p.get(k).and_then(Value::as_f64).unwrap_or(0.5) as f32;
        return Ok(egui::pos2(rect.min.x + rect.width() * fraction("fx"), rect.min.y + rect.height() * fraction("fy")));
    }
    let x = p.get("x").and_then(Value::as_f64).ok_or("need `id` or `x`,`y`")?;
    let y = p.get("y").and_then(Value::as_f64).ok_or("need `y`")?;
    Ok(egui::pos2(x as f32, y as f32))
}

/// `ui.drag`: a press at `from` held through `steps` moves that end at `to`, the release there,
/// and then the drag's modifiers let go. Every step is validated before any is queued, so a
/// refused drag leaves nothing half-queued; the window host hands the steps to the following
/// passes one each, as a real drag arrives.
fn drag(ctx: &egui::Context, p: &Value) -> Result<(), String> {
    let (Some(from), Some(to)) = (p.get("from"), p.get("to")) else { return Err("need `from` and `to`".into()) };
    let (a, b) = (point(ctx, from)?, point(ctx, to)?);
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
    let moves = (1..=steps)
        .map(|i| {
            // The last step lands on `to` exactly, not where the interpolation rounds to.
            let pos = if i == steps { b } else { a + (b - a) * (i as f32 / steps as f32) };
            Move::from_params(&at(pos, &[]))
        })
        .collect::<Result<Vec<_>, _>>()?;
    // `hold: true` leaves the press down at `to`, mid-drag (a drop target's preview); `ui.release` ends it.
    let hold = match p.get("hold") {
        None => false,
        Some(v) => v.as_bool().ok_or("`hold` must be a boolean")?,
    };
    let release = Release::from_params(&json!({"button": "left", "x": b.x, "y": b.y}))?;
    // A move with no modifiers is how injected input lets held modifiers go while it keeps any
    // key another request holds; a drag without modifiers needs none.
    let let_go = if press.mods.is_none() { None } else { Some(Move::from_params(&json!({"x": b.x, "y": b.y}))?) };
    let host = WindowHost::of(ctx);
    press.inject(&host, ViewportId::ROOT, &no_document)?;
    for step in &moves {
        step.inject(&host, ViewportId::ROOT, &no_document)?;
    }
    if hold {
        return Ok(());
    }
    release.inject(&host, ViewportId::ROOT, &no_document)?;
    if let Some(step) = let_go {
        step.inject(&host, ViewportId::ROOT, &no_document)?;
    }
    Ok(())
}

/// `ui.scroll`: `ui.wheel` at the point `{id}` or `{x, y}` names, with `dx`, `dy` and the
/// request's modifiers.
fn scroll(ctx: &egui::Context, p: &Value) -> Result<(), String> {
    let pos = point(ctx, p)?;
    let mut fields = modifier_fields(p);
    fields.insert("x".into(), json!(pos.x));
    fields.insert("y".into(), json!(pos.y));
    for k in ["dx", "dy"] {
        if let Some(v) = p.get(k) {
            fields.insert(k.into(), v.clone());
        }
    }
    let host = WindowHost::of(ctx);
    craft::automation::synthetic::input_method("ui.wheel", &Value::Object(fields), &host, ViewportId::ROOT, &no_document)
        .unwrap_or_else(|| Err("no wheel input".into()))
}

/// `ui.elements {prefix?}`: every node the access trees report whose automation key starts with
/// `prefix`, in tree order: `{id: key, widgetId, rect: [x, y, w, h] | null, label}` (`widgetId` the
/// node's id as `ui.focus`, `ui.click` and `ui.inspect` name it, decimal), the main window's
/// first, then those of each floating window in its own OS window, which also carry `window`
/// (`n` in `panel.float.<n>`) and a rect in that window's coordinates.
fn elements(app: &FilmcraftApp, ctx: &egui::Context, prefix: &str) -> Result<Value, String> {
    let host = WindowHost::of(ctx);
    let main = host.access_tree_view(ViewportId::ROOT).ok_or_else(|| craft::automation::access::NO_TREE.to_owned())?;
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
            if tree.find_key(key).len() > 1 && !shown_nodes(tree, key).contains(&node) {
                continue;
            }
            let rect = tree.bounds_of(node).map(|r| [r.min.x, r.min.y, r.width(), r.height()]);
            let enabled = !tree.is_disabled_key(node);
            let mut row = json!({"id": key, "widgetId": node.raw().to_string(), "rect": rect, "label": tree.name_of(node), "value": tree.value_of(node), "enabled": enabled, "selected": tree.selected_of(node)});
            if let Some(window) = window {
                row["window"] = json!(window);
            }
            rows.push(row);
        }
    };
    add(&main, None);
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
/// main window), or the region of the panel (`panel`) or keyed element (`id`) the request names, in the window that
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
    let mut viewport = ViewportId::ROOT;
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
    if let Some(r) = s("playbackRes") {
        app.ui.program.res =
            PlaybackRes::ALL.into_iter().find(|x| x.label().eq_ignore_ascii_case(r) || format!("{x:?}").eq_ignore_ascii_case(r)).unwrap_or(app.ui.program.res);
    }
    app.sync_timeline_view();
    let timeline = p.get("timeline");
    let explicit_view =
        timeline.is_some_and(|tl| ["pps", "scroll", "videoTrackHeight", "audioTrackHeight"].iter().any(|key| tl.get(*key).and_then(Value::as_f64).is_some()));
    let explicit_zoom_or_scroll = timeline.is_some_and(|tl| ["pps", "scroll"].iter().any(|key| tl.get(*key).and_then(Value::as_f64).is_some()));
    // Validate both Timeline sections before changing either, so a rejected patch leaves no half-applied view.
    validate_timeline_patch(p)?;
    validate_timeline_settings_patch(p)?;
    if explicit_view {
        app.prepare_timeline_view_for_control_edit();
    }
    set_timeline(app, p)?;
    set_timeline_settings(app, ctx, p)?;
    if explicit_view {
        app.explicit_timeline_view_edit(app.ui.timeline.fit_requested && !explicit_zoom_or_scroll);
    }
    if let Some(q) = s("effectsSearch") {
        app.ui.effects_search = q.to_string();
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

/// Check every fallible `timeline` field before any state changes. A bad thumbnail name must not leave the
/// other requested view fields applied without their persistence notification.
fn validate_timeline_patch(p: &Value) -> Result<(), String> {
    let Some(tl) = p.get("timeline") else { return Ok(()) };
    for field in ["videoTrackHeight", "audioTrackHeight"] {
        if let Some(value) = tl.get(field).and_then(Value::as_f64)
            && (!value.is_finite() || !(8.0..=600.0).contains(&value))
        {
            return Err(format!("timeline.{field} must be a finite number between 8 and 600"));
        }
    }
    if let Some(m) = tl.get("thumbnails").and_then(Value::as_str)
        && !["off", "head", "headandtail", "continuous"].contains(&m.to_ascii_lowercase().as_str())
    {
        return Err(format!("unknown thumbnail mode `{m}` (off, head, headAndTail, continuous)"));
    }
    Ok(())
}

/// The `timeline` part of a `ui.set` payload: zoom and scroll, fit, track heights, clip names, the
/// waveforms and the thumbnail mode.
fn set_timeline(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let Some(tl) = p.get("timeline") else { return Ok(()) };
    validate_timeline_patch(p)?;
    let previous_position_indicator = app.session.state.timeline_ui.show_position_indicator;
    if let Some(v) = tl.get("pps").and_then(Value::as_f64) {
        app.ui.timeline.time.points_per_second = v.clamp(craft::timeline::TimeView::MIN_ZOOM, craft::timeline::TimeView::MAX_ZOOM);
    }
    if let Some(v) = tl.get("scroll").and_then(Value::as_f64) {
        app.ui.timeline.time.start = filmcraft_time::Tick::from_seconds_f64(v);
    }
    if tl.get("pps").is_some() || tl.get("scroll").is_some() {
        app.ui.timeline.snap_from_time();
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
        } else {
            app.ui.timeline.show_thumbnails = false;
        }
    }
    if let Some(show) = tl.get("positionIndicator").and_then(Value::as_bool) {
        app.session.state.timeline_ui.show_position_indicator = show;
    }
    if app.session.state.timeline_ui.show_position_indicator != previous_position_indicator {
        app.session.project_view_changed();
    }
    Ok(())
}

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TimelineSettingsPatch {
    #[serde(rename = "smoothAnimations")]
    smooth_animations: Option<bool>,
    #[serde(rename = "maxZoomLevel")]
    max_zoom_level: Option<f64>,
    #[serde(rename = "zoomBarHidden")]
    zoom_bar_hidden: Option<bool>,
}

/// Read and check the `timelineSettings` part of a `ui.set` payload before any state changes.
fn validate_timeline_settings_patch(p: &Value) -> Result<Option<TimelineSettingsPatch>, String> {
    let Some(value) = p.get("timelineSettings") else { return Ok(None) };
    let patch: TimelineSettingsPatch = serde_json::from_value(value.clone()).map_err(|e| format!("timelineSettings: {e}"))?;
    if let Some(seconds) = patch.max_zoom_level
        && (!seconds.is_finite() || !(0.05..=3.0).contains(&seconds))
    {
        return Err("timelineSettings.maxZoomLevel must be a finite number between 0.05 and 3 seconds".into());
    }
    Ok(Some(patch))
}

/// Apply project-scoped Timeline settings that automation can also change through the controls.
fn set_timeline_settings(app: &mut FilmcraftApp, ctx: &egui::Context, p: &Value) -> Result<(), String> {
    let Some(patch) = validate_timeline_settings_patch(p)? else { return Ok(()) };

    let before = app.session.state.timeline_ui.clone();
    if let Some(smooth) = patch.smooth_animations {
        app.session.state.timeline_ui.smooth_animations = smooth;
    }
    if let Some(seconds) = patch.max_zoom_level {
        app.session.state.timeline_ui.max_zoom_seconds = seconds;
        app.session.state.timeline_ui.max_zoom_last_custom = seconds;
        app.session.state.timeline_ui.max_zoom_custom = true;
    }
    let hidden_changed = patch.zoom_bar_hidden.is_some_and(|hidden| hidden != before.zoom_bar_hidden);
    if let Some(hidden) = patch.zoom_bar_hidden {
        crate::panels::timeline::set_zoombar_hidden(app, ctx, hidden);
    }
    if app.session.state.timeline_ui != before && !hidden_changed {
        app.session.project_view_changed();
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
fn framework_method(ctx: &egui::Context, method: &str, p: &Value) -> Option<Reply> {
    let host = WindowHost::of(ctx);
    let chord = if method == "ui.key" { chord_request(p) } else { None };
    let p = chord.as_ref().unwrap_or(p);
    let pointed = (method == "ui.click").then(|| pointer_click(ctx, p)).flatten();
    let p = &single_ids(ctx, pointed.as_ref().unwrap_or(p));
    if let Some(queued) = craft::automation::synthetic::input_method(method, p, &host, ViewportId::ROOT, &no_document) {
        return Some(match queued {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        });
    }
    if method == craft::automation::protocol::ACCESS_TREE_METHOD {
        return Some(Reply::access_tree());
    }
    if let Some(result) = craft::automation::access::access_method(method, p, &host, ViewportId::ROOT) {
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
        "ui.drag" => match drag(ctx, p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.scroll" => match scroll(ctx, p) {
            Ok(()) => Reply::AfterInput,
            Err(e) => err(e),
        },
        "ui.timeline.hit" => match point(ctx, p) {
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
        m => framework_method(ctx, m, p).unwrap_or_else(|| err(format!("unknown method `{m}`"))),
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

/// The focused node of the window's access tree (of the last presented frame): `widgetId` is the
/// node's id as `ui.inspect` and `ui.focus` name it (decimal), `elementIds` its automation key
/// (none when it has no key), `label` its name and `active` is true while a node has focus; `null`
/// when nothing has focus.
fn keyboard_focus(ctx: &egui::Context) -> Value {
    let Some(tree) = WindowHost::of(ctx).access_tree_view(ViewportId::ROOT) else { return Value::Null };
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
    let pointer_hover_pos = ctx.input(|input| input.pointer.hover_pos());
    let pointer_press_origin = ctx.input(|input| input.pointer.press_origin());
    let (primary_down, shift_down) = ctx.input(|input| (input.pointer.primary_down(), input.modifiers.shift));
    json!({
        "window": [size.x, size.y],
        "pixelsPerPoint": ctx.pixels_per_point(),
        "fps": app.fps,
        "keyboardFocus": keyboard_focus(ctx),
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
        "ui": ui,
        "timelineSettings": {
            "smoothAnimations": app.session.state.timeline_ui.smooth_animations,
            "maxZoomLevel": app.session.state.timeline_ui.max_zoom_seconds,
            "zoomBarHidden": app.session.state.timeline_ui.zoom_bar_hidden,
            "show_position_indicator": app.session.state.timeline_ui.show_position_indicator,
        },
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
mod timeline_settings_tests {
    use super::*;

    /// An empty editor session for the Timeline settings requests, without a window.
    fn app() -> FilmcraftApp {
        FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default())
    }

    /// Dispatch a control request and fail the test if hostile parameters cause a panic.
    fn request(app: &mut FilmcraftApp, method: &str, params: Value) -> Reply {
        let (req, _) = ControlRequest::new(method, params);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(app, &egui::Context::default(), &req)))
            .expect("hostile control parameters must not panic")
    }

    /// Require an immediate error naming `field`, with all previously queued input unchanged.
    fn assert_rejected(app: &mut FilmcraftApp, method: &str, params: Value, field: &str) {
        let Reply::Done(reply) = request(app, method, params) else { panic!("the request should be answered immediately") };
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains(field), "{reply}");
    }

    #[test]
    fn height_only_control_patch_inherits_the_active_sequence_view_before_first_sync() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        let stored =
            filmcraft_engine::project::SequenceView { pps: 91.0, scroll: 27.0, v_scroll: 11.0, a_scroll: 13.0, video_track_h: 60.0, audio_track_h: 70.0 };
        app.session.state.timeline_views.insert(active, stored);

        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 84.0}})) else { panic!("answered at once") };
        assert_eq!(reply["ok"], true, "{reply}");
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
        assert!(app.ui.timeline.fit_requested);
        assert_eq!((app.ui.timeline.target_pps, app.ui.timeline.target_scroll), (40.0, 0.0));

        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"pps": 37.0}})) else { panic!("answered at once") };
        assert_eq!(reply["ok"], true, "{reply}");
        let stored = app.session.state.timeline_views.get(&active).copied().unwrap();
        assert_eq!((stored.pps, stored.scroll), (37.0, 0.0));

        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"pps": 49.0, "scroll": 11.0}})) else { panic!("answered at once") };
        assert_eq!(reply["ok"], true, "{reply}");
        let stored = app.session.state.timeline_views.get(&active).copied().unwrap();
        assert_eq!((stored.pps, stored.scroll), (49.0, 11.0));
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
    fn explicit_timeline_settings_are_saved_before_the_control_reply() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let active = app.session.state.active_sequence.unwrap();
        app.ui.timeline.fit_requested = true;
        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 64.0}})) else {
            panic!("the request should be answered immediately")
        };
        assert_eq!(reply["ok"], true);
        assert!(app.session.state.timeline_pending_fits.contains(&active), "track height must not cancel the pending fit");
        assert_eq!(app.session.state.timeline_views.get(&active).map(|view| view.video_track_h), Some(64.0));
        assert_ne!(app.session.view_epoch, app.session.saved_view_epoch, "the acknowledged view must be marked unsaved");

        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"pps": 120.0, "scroll": 3.5}})) else {
            panic!("the request should be answered immediately")
        };
        assert_eq!(reply["ok"], true);
        assert!(!app.session.state.timeline_pending_fits.contains(&active));
        let view = app.session.state.timeline_views.get(&active).unwrap();
        assert_eq!((view.pps, view.scroll), (120.0, 3.5));
    }

    #[test]
    fn ui_set_height_only_patch_keeps_the_new_sequence_view() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let first = session.state.active_sequence.unwrap();
        let second = filmcraft_project::ItemId(session.execute("file.newSequence", json!({"name": "Second"})).unwrap()["sequence"].as_u64().unwrap());
        let first_view =
            filmcraft_engine::project::SequenceView { pps: 91.0, scroll: 27.0, v_scroll: 1.0, a_scroll: 2.0, video_track_h: 60.0, audio_track_h: 61.0 };
        let second_view =
            filmcraft_engine::project::SequenceView { pps: 160.0, scroll: 6.0, v_scroll: 3.0, a_scroll: 4.0, video_track_h: 80.0, audio_track_h: 81.0 };
        session.state.timeline_views.insert(first, first_view);
        session.state.timeline_views.insert(second, second_view);
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.sync_timeline_view();
        assert_eq!(app.ui.timeline.target_pps, second_view.pps, "the displayed Timeline starts on the second sequence");
        app.session.execute("sequence.open", json!({"item": first.0})).unwrap();

        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"videoTrackHeight": 64.0}})) else {
            panic!("the request should be answered immediately")
        };
        assert_eq!(reply["ok"], true);
        let stored = app.session.state.timeline_views.get(&first).copied().expect("the active sequence view remains stored");
        assert_eq!((stored.pps, stored.scroll, stored.video_track_h), (first_view.pps, first_view.scroll, 64.0));
    }

    #[test]
    fn project_timeline_settings_can_be_set_and_read_back() {
        let mut app = app();
        let Reply::Done(reply) =
            request(&mut app, "ui.set", json!({"timelineSettings": {"smoothAnimations": true, "maxZoomLevel": 0.8, "zoomBarHidden": true}}))
        else {
            panic!("the request should be answered immediately")
        };
        assert_eq!(reply["ok"], true);
        let snapshot = inspect(&app, &egui::Context::default());
        assert_eq!(
            snapshot["timelineSettings"],
            json!({"smoothAnimations": true, "maxZoomLevel": 0.8, "zoomBarHidden": true, "show_position_indicator": true}),
            "inspection reports the project settings that automation changed"
        );
        assert_ne!(app.session.view_epoch, app.session.saved_view_epoch, "a changed project setting is marked unsaved");
    }

    #[test]
    fn position_indicator_uses_the_serialized_project_view_readback_name() {
        let mut app = app();
        app.session.execute("file.openDemoProject", json!({})).unwrap();
        let before_epoch = app.session.view_epoch;
        let requested = !app.session.state.timeline_ui.show_position_indicator;
        let Reply::Done(reply) = request(&mut app, "ui.set", json!({"timeline": {"positionIndicator": requested}})) else {
            panic!("the request should be answered immediately")
        };

        assert_eq!(reply["ok"], true);
        assert_eq!(app.session.state.timeline_ui.show_position_indicator, requested);
        assert_eq!(inspect(&app, &egui::Context::default())["timelineSettings"]["show_position_indicator"], requested);
        assert_eq!(app.session.view_epoch, before_epoch + 1, "the project-scoped setting is marked unsaved");
    }

    #[test]
    fn invalid_project_timeline_setting_is_rejected_without_partial_changes() {
        let mut app = app();
        let before = app.session.state.timeline_ui.clone();
        let epoch = app.session.view_epoch;
        assert_rejected(
            &mut app,
            "ui.set",
            json!({"timelineSettings": {"smoothAnimations": true, "maxZoomLevel": 3.1, "zoomBarHidden": true}}),
            "maxZoomLevel",
        );
        assert_eq!(app.session.state.timeline_ui, before);
        assert_eq!(app.session.view_epoch, epoch);
    }
}
