//! Monitor view options (the View menu and the monitors' wrench menus): Playback / Paused
//! Resolution, High Quality Playback, Display Mode (Composite Video, Alpha, Red, Green, Blue,
//! Multi-Camera, Audio Waveform, Comparison View, Video and Audio Waveform Split), Magnification
//! (Fit, 10%…1600%, a pinch or Cmd/Ctrl+wheel zooming about the pointer; scroll bars, the wheel,
//! a middle-button or Hand-tool drag panning a magnified picture),
//! rulers, guides (dragged out of the rulers, Add
//! Guide…, Clear Guides, Lock Guides, templates saved in the user preferences), Snap in Program
//! Monitor (graphic drags snap to guides, the frame edges and center) and Transparency Grid (a
//! checkerboard behind the picture shows its transparent areas).
//!
//! Everything is [`MonitorView`] state (serde: `ui.inspect`, `ui.set {"program": {…}}`) changed
//! through the `view.*` UI commands, which `route` handles for `menus::invoke`. Commands act on
//! `params.monitor` ("program" / "source"), else on the focused monitor (Program by default).
//!
//! Automation ids: `<monitor>.zoom`, `<monitor>.zoom.<fit|10|…|1600>`,
//! `<monitor>.scroll.horizontal`, `<monitor>.scroll.vertical`,
//! `<monitor>.settings.<command suffix>` (wrench menu, e.g. `program.settings.display.alpha`),
//! `<monitor>.ruler.top`, `<monitor>.ruler.left`, `<monitor>.guide.<n>`,
//! `program.compare.<prev|next|set>`, `source.waveform`, and in the dialogs `guides.add.*`,
//! `guides.save.*`, `guides.manage.*`, `monitorFullScreen.*`.

use std::sync::{Arc, Mutex, PoisonError};

use craft::ui::contract::Bind;
use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::runtime::env::Label;
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::frames::Rgba;
use crate::panels::command_forms::{self, Accepted, FormOwner};
use crate::panels::monitor::Which;
use crate::state::{CenterGridPattern, DisplayMode, Guide, MonitorChoice, MonitorView, PlaybackRes};

/// Magnification levels (View ▸ Magnification and the monitor zoom menu).
pub const ZOOMS: [(&str, f32); 10] =
    [("10", 0.1), ("25", 0.25), ("50", 0.5), ("75", 0.75), ("100", 1.0), ("150", 1.5), ("200", 2.0), ("400", 4.0), ("800", 8.0), ("1600", 16.0)];

/// Magnification rungs and ceiling for monitor canvases (10%–1600%), while keeping Fit able to
/// shrink large frames (4K/8K) into small monitors.
pub(crate) const ZOOM_SCHEME: craft::behavior::ZoomScheme = craft::behavior::ZoomScheme::new(
    &[0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0, 8.0, 16.0],
    craft::behavior::ZoomFloor::shorter_side_within(2.0, 0.001, 0.1),
    16.0,
);

/// A usable magnification: `None` for Fit, else a finite factor within the zoom menu's 10%–1600%
/// (`ui.set` can put anything in the state).
pub fn sane_zoom(zoom: Option<f32>) -> Option<f32> {
    let (lo, hi) = (ZOOMS[0].1, ZOOMS[ZOOMS.len() - 1].1);
    zoom.filter(|z| z.is_finite() && *z > 0.0).map(|z| z.clamp(lo, hi))
}

/// Finite pan offset in points, resetting any non-finite component to the centre.
pub(crate) fn finite_pan(pan: [f32; 2]) -> egui::Vec2 {
    egui::vec2(if pan[0].is_finite() { pan[0] } else { 0.0 }, if pan[1].is_finite() { pan[1] } else { 0.0 })
}

/// The magnification a zoom gesture taking `before` to `next` lands on within the zoom menu's
/// 10%–1600% range, or `None` when clamping would move the picture the opposite way (an 8K frame
/// fitted below 10% zoomed out, or a tiny frame fitted above 1600% zoomed in).
pub(crate) fn clamp_gesture_zoom(before: f64, next: f64) -> Option<f64> {
    if !before.is_finite() || !next.is_finite() || next <= 0.0 {
        return None;
    }
    let (lo, hi) = (f64::from(ZOOMS[0].1), f64::from(ZOOMS[ZOOMS.len() - 1].1));
    let clamped = next.clamp(lo, hi);
    ((clamped - before) * (next - before) > 0.0).then_some(clamped)
}

/// The screen point a zoom gesture held still: the one showing the same document point before (`before_center` at
/// `before_zoom`) and `after` (at `after_zoom`). It is the pointer for a wheel or pinch zoom, and the middle of the
/// view for a zoom without one. Always inside the view.
pub(crate) fn gesture_anchor(
    before_center: craft::behavior::kurbo::Point,
    before_zoom: f64,
    after: &craft::behavior::CanvasView,
    after_zoom: f64,
) -> egui::Pos2 {
    let middle = after.rect.center();
    let offset = after.map_vec(after.center - before_center) * (before_zoom / (after_zoom - before_zoom)) as f32;
    if offset.x.is_finite() && offset.y.is_finite() { after.rect.clamp(middle + offset) } else { middle }
}
pub(crate) const RES_NAMES: [(&str, PlaybackRes); 6] = [
    ("auto", PlaybackRes::Auto),
    ("full", PlaybackRes::Full),
    ("half", PlaybackRes::Half),
    ("quarter", PlaybackRes::Quarter),
    ("eighth", PlaybackRes::Eighth),
    ("sixteenth", PlaybackRes::Sixteenth),
];

/// CPU Preview modes by their stable automation keys (`view.cpuPreview.<key>`).
pub(crate) const CPU_PREVIEW_NAMES: [(&str, craft_preview_policy::Mode); 3] = [
    ("adaptive", craft_preview_policy::Mode::Adaptive),
    ("performance", craft_preview_policy::Mode::Performance),
    ("accuracy", craft_preview_policy::Mode::Accuracy),
];

/// The CPU Preview mode a name picks: its automation key, its label or its variant name, in any case.
pub(crate) fn cpu_preview_named(name: &str) -> Option<craft_preview_policy::Mode> {
    CPU_PREVIEW_NAMES
        .iter()
        .find(|(key, mode)| key.eq_ignore_ascii_case(name) || mode.label().eq_ignore_ascii_case(name) || format!("{mode:?}").eq_ignore_ascii_case(name))
        .map(|(_, mode)| *mode)
}

const DISPLAY_NAMES: [(&str, DisplayMode); 8] = [
    ("composite", DisplayMode::Composite),
    ("alpha", DisplayMode::Alpha),
    ("red", DisplayMode::Red),
    ("green", DisplayMode::Green),
    ("blue", DisplayMode::Blue),
    ("audioWaveform", DisplayMode::AudioWaveform),
    ("comparison", DisplayMode::Comparison),
    ("videoAndWaveform", DisplayMode::VideoAndWaveform),
];

/// Golden-ratio section lines: 1 − φ and 1/φ (about 0.382 and 0.618).
const GOLDEN_LOW: f32 = 0.381_966_02;
const GOLDEN_HIGH: f32 = 0.618_034;

/// The Centering Grid patterns in menu order: key, pattern.
pub(crate) const CENTER_GRID_NAMES: [(&str, CenterGridPattern); 4] = [
    ("thirds", CenterGridPattern::Thirds),
    ("cross", CenterGridPattern::Cross),
    ("goldenRatio", CenterGridPattern::GoldenRatio),
    ("diagonals", CenterGridPattern::Diagonals),
];

pub fn prefix(w: Which) -> &'static str {
    if w == Which::Program { "program" } else { "source" }
}
pub fn view(app: &FilmcraftApp, w: Which) -> &MonitorView {
    if w == Which::Program { &app.ui.program } else { &app.ui.source }
}

pub fn view_mut(app: &mut FilmcraftApp, w: Which) -> &mut MonitorView {
    if w == Which::Program { &mut app.ui.program } else { &mut app.ui.source }
}

/// Whether this view sends its picture to the GPU compositor, even if the plan later renders on the CPU.
pub(crate) fn uses_gpu_compositor(app: &FilmcraftApp, which: Which, view: &MonitorView) -> bool {
    which == Which::Program
        && app.gpu.is_some()
        && !view.display_mode().is_some_and(DisplayMode::is_channel)
        && !view.transparency_grid
        && !crate::panels::menu_commands::software_renderer(app)
}

/// Auto adapts on the CPU monitor path. A GPU-bound picture requests Full.
pub(crate) fn compositor_resolution(requested: PlaybackRes, use_gpu: bool) -> PlaybackRes {
    if use_gpu && requested == PlaybackRes::Auto { PlaybackRes::Full } else { requested }
}

/// Name the requested option and disclose its fixed resolution on the GPU.
pub(crate) fn resolution_choice_label(requested: PlaybackRes, use_gpu: bool) -> &'static str {
    if compositor_resolution(requested, use_gpu) != requested { tl!("Auto (Full on GPU)") } else { crate::i18n::t(requested.label()) }
}

/// Convert the monitor's guides to canvas guides in their existing order.
pub(crate) fn canvas_guides(guides: &[Guide]) -> Vec<craft::ui::canvas::Guide> {
    guides
        .iter()
        .enumerate()
        .map(|(index, guide)| {
            let along = if guide.vertical { craft::behavior::Axis::Y } else { craft::behavior::Axis::X };
            craft::ui::canvas::Guide::new(craft::ui::canvas::GuideKey::new(index as u64), along, guide.position)
        })
        .collect()
}

/// Convert canvas guides back to the monitor's saved representation.
pub(crate) fn app_guides(guides: &[craft::ui::canvas::Guide]) -> Vec<Guide> {
    guides.iter().map(|guide| Guide { vertical: guide.along == craft::behavior::Axis::Y, position: guide.position }).collect()
}

/// The monitor a `view.*` command acts on: `params.monitor`, else the focused monitor.
pub(crate) fn which_of(app: &FilmcraftApp, params: &Value) -> Which {
    match params.get("monitor").and_then(Value::as_str) {
        Some("source") => Which::Source,
        Some("program") => Which::Program,
        _ if app.ui.focused == PanelKind::Source => Which::Source,
        _ => Which::Program,
    }
}

fn toggled(cur: bool, params: &Value) -> bool {
    params.get("enabled").and_then(Value::as_bool).unwrap_or(!cur)
}

/// Frame size of a monitor's picture (sequence or source item), if it shows video.
pub(crate) fn frame_size(app: &FilmcraftApp, w: Which) -> Option<(u32, u32)> {
    match w {
        Which::Program => app.session.active_sequence().map(|q| (q.settings.width, q.settings.height)),
        // a subclip shows the picture of the media its chain of subclips ends in
        Which::Source => app.session.project.source_size(app.session.state.source_item?),
    }
}

/// Width over height of one pixel of a monitor's picture: the active sequence's pixel aspect
/// ratio (Program) or the Source item's (Interpret Footage first). Monitors show the picture at
/// its display aspect, so a 1440 x 1080 frame with 4:3 pixels is drawn 16:9.
pub fn pixel_aspect(app: &FilmcraftApp, w: Which) -> f64 {
    let par = match w {
        Which::Program => app.session.active_sequence().map(|q| q.settings.par),
        Which::Source => app.session.state.source_item.and_then(|i| app.session.project.source_par(i)),
    };
    par.map_or(1.0, filmcraft_project::par_ratio)
}

/// Handle a `view.*` command (None for other ids).
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let rest = id.strip_prefix("view.")?;
    let w = which_of(app, params);
    let pfx = prefix(w);
    if let Some(name) = rest.strip_prefix("cpuPreview.") {
        let (_, mode) = CPU_PREVIEW_NAMES.iter().find(|(key, _)| *key == name)?;
        view_mut(app, w).cpu_preview = *mode;
        ctx.request_repaint();
        return Some(Ok(json!({"monitor": pfx, "cpuPreview": name})));
    }
    if let Some(r) = rest.strip_prefix("playbackRes.") {
        let (_, res) = RES_NAMES.iter().find(|(n, _)| *n == r)?;
        view_mut(app, w).res = *res;
        return Some(Ok(json!({"monitor": pfx, "playbackRes": res.label()})));
    }
    if let Some(r) = rest.strip_prefix("pausedRes.") {
        let (_, res) = RES_NAMES.iter().find(|(n, _)| *n == r)?;
        view_mut(app, w).paused_res = *res;
        return Some(Ok(json!({"monitor": pfx, "pausedRes": res.label()})));
    }
    if let Some(d) = rest.strip_prefix("display.") {
        return Some(set_display(app, w, d));
    }
    if let Some(z) = rest.strip_prefix("magnification.") {
        let zoom = if z == "fit" { None } else { Some(ZOOMS.iter().find(|(n, _)| *n == z)?.1) };
        let v = view_mut(app, w);
        v.zoom = zoom;
        v.pan = [0.0, 0.0];
        return Some(Ok(json!({"monitor": pfx, "zoom": zoom})));
    }
    if let Some(pattern) = rest.strip_prefix("centerGrid.") {
        let (_, pattern) = CENTER_GRID_NAMES.iter().find(|(key, _)| *key == pattern)?;
        let v = view_mut(app, w);
        v.center_grid = true;
        v.center_grid_pattern = *pattern;
        return Some(Ok(json!({"monitor": pfx, "centerGrid": true, "pattern": pattern.label()})));
    }
    let r = match rest {
        "highQualityPlayback" => {
            let v = view_mut(app, w);
            v.high_quality = toggled(v.high_quality, params);
            Ok(json!({"monitor": pfx, "highQuality": v.high_quality}))
        }
        "safeMargins" => {
            let v = view_mut(app, w);
            v.safe_margins = toggled(v.safe_margins, params);
            Ok(json!({"monitor": pfx, "safeMargins": v.safe_margins}))
        }
        "transparencyGrid" => {
            let v = view_mut(app, w);
            v.transparency_grid = toggled(v.transparency_grid, params);
            Ok(json!({"monitor": pfx, "transparencyGrid": v.transparency_grid}))
        }
        "showRulers" => {
            let v = view_mut(app, w);
            v.show_rulers = toggled(v.show_rulers, params);
            Ok(json!({"monitor": pfx, "showRulers": v.show_rulers}))
        }
        "showGuides" => {
            let v = view_mut(app, w);
            v.show_guides = toggled(v.show_guides, params);
            Ok(json!({"monitor": pfx, "showGuides": v.show_guides}))
        }
        "showTransportControls" => {
            let v = view_mut(app, w);
            v.show_transport = toggled(v.show_transport, params);
            Ok(json!({"monitor": pfx, "showTransportControls": v.show_transport}))
        }
        "lockGuides" => {
            let v = view_mut(app, w);
            v.lock_guides = toggled(v.lock_guides, params);
            Ok(json!({"monitor": pfx, "lockGuides": v.lock_guides}))
        }
        "snapInProgramMonitor" => {
            let v = &mut app.ui.program;
            v.snap = toggled(v.snap, params);
            Ok(json!({"snap": v.snap}))
        }
        "clearGuides" => {
            let v = view_mut(app, w);
            let n = v.guides.len();
            v.guides.clear();
            Ok(json!({"monitor": pfx, "cleared": n}))
        }
        "addGuide" => match params.get("position").and_then(Value::as_f64) {
            Some(pos) => {
                let vertical = params.get("orientation").and_then(Value::as_str) != Some("horizontal");
                let v = view_mut(app, w);
                v.guides.push(Guide { vertical, position: pos });
                v.show_guides = true;
                Ok(json!({"monitor": pfx, "guides": v.guides.len()}))
            }
            None => {
                open_new_guide(app, ctx, w);
                Ok(json!({"dialog": "addGuide"}))
            }
        },
        "guideTemplates.save" => match params.get("name").and_then(Value::as_str) {
            Some(name) => save_template(app, w, name),
            None => {
                if view(app, w).guides.is_empty() {
                    return Some(Err("there are no guides to save".into()));
                }
                open_save_guide(app, ctx, w)
            }
        },
        "guideTemplates.manage" => {
            open_manage_guides(app, ctx, w);
            Ok(json!({"dialog": "manageGuides", "templates": app.session.prefs.guides.templates.iter().map(|t| t.name.clone()).collect::<Vec<_>>()}))
        }
        "guideTemplates.apply" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            match app.session.prefs.guides.templates.iter().find(|t| t.name == name) {
                Some(t) => {
                    let g = t.guides.clone();
                    let v = view_mut(app, w);
                    v.guides = g;
                    v.show_guides = true;
                    Ok(json!({"monitor": pfx, "guides": v.guides.len()}))
                }
                None => Err(format!("no guide template `{name}`")),
            }
        }
        "guideTemplates.delete" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let mut next = app.session.prefs.clone();
            let before = next.guides.templates.len();
            next.guides.templates.retain(|t| t.name != name);
            if next.guides.templates.len() == before {
                Err(format!("no guide template `{name}`"))
            } else {
                app.session.set_prefs(next).map(|_| json!({"deleted": name})).map_err(|e| format!("saving preferences: {e}"))
            }
        }
        "centerGrid" => {
            let v = view_mut(app, w);
            v.center_grid = toggled(v.center_grid, params);
            Ok(json!({"monitor": pfx, "centerGrid": v.center_grid}))
        }
        "compare.setReference" => {
            let t = params
                .get("time")
                .and_then(Value::as_i64)
                .map(Tick)
                .or_else(|| params.get("seconds").and_then(Value::as_f64).map(Tick::from_seconds_f64))
                .unwrap_or_else(|| app.session.playhead());
            app.ui.program.compare_ref = Some(t.0);
            Ok(json!({"reference": t.0}))
        }
        _ => return None,
    };
    Some(r)
}

fn set_display(app: &mut FilmcraftApp, w: Which, d: &str) -> Result<Value, String> {
    if d == "multicam" {
        app.ui.program.multicam = true;
        return Ok(json!({"monitor": "program", "display": "multicam"}));
    }
    let (_, mode) = DISPLAY_NAMES.iter().find(|(n, _)| *n == d).ok_or_else(|| format!("unknown display mode `{d}`"))?;
    // Audio Waveform and the split view are Source Monitor modes, Comparison is a Program mode.
    let w = match mode {
        DisplayMode::AudioWaveform | DisplayMode::VideoAndWaveform => Which::Source,
        DisplayMode::Comparison => Which::Program,
        _ => w,
    };
    let ph = app.session.playhead();
    let v = view_mut(app, w);
    v.display = *mode;
    if w == Which::Program {
        v.multicam = false;
    }
    if *mode == DisplayMode::Comparison && v.compare_ref.is_none() {
        v.compare_ref = Some(ph.0);
    }
    Ok(json!({"monitor": prefix(w), "display": d}))
}

fn save_template(app: &mut FilmcraftApp, w: Which, name: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the template needs a name".into());
    }
    let guides = view(app, w).guides.clone();
    let mut next = app.session.prefs.clone();
    next.guides.templates.retain(|t| t.name != name);
    next.guides.templates.push(filmcraft_engine::autosave::GuideTemplate { name: name.to_string(), guides });
    app.session.set_prefs(next).map_err(|e| format!("saving preferences: {e}"))?;
    Ok(json!({"saved": name}))
}

fn open_new_guide(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which) {
    use craft::ui::patterns::form_dialogs::{GuideColoring, GuideUnits, HostedNewGuideDialog, NewGuideDialog, NewGuideValues};
    let (width, height) = frame_size(app, which).unwrap_or((1920, 1080));
    let units = GuideUnits::new(craft::ui::runtime::env::UnitKind::Pixels, f64::from(width), f64::from(height), 72.0);
    let values = NewGuideValues::new(craft::behavior::Axis::Y, f64::from(width) / 2.0, Default::default());
    let dialog = HostedNewGuideDialog::new(values, move |v| {
        NewGuideDialog::new(units, v).title(tl!("Add Guide")).coloring(GuideColoring::Preference).automation_key("guides.add")
    });
    app.ui.guide_dialog = Some(which);
    super::dialogs::host(ctx).with(|host| host.open(dialog));
}

struct SaveGuidesOwner(Which);

impl super::command_forms::FormOwner for SaveGuidesOwner {
    fn accept(&mut self, app: &mut FilmcraftApp, _: &egui::Context, result: &craft::ui::patterns::form_dialogs::ParamResult) -> super::command_forms::Accepted {
        match save_template(app, self.0, result.fields.text("name").unwrap_or("")) {
            Ok(_) => super::command_forms::Accepted::Close,
            Err(error) => super::command_forms::Accepted::Refused(error),
        }
    }
}

fn open_save_guide(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which) -> Result<Value, String> {
    use craft::ui::contract::Bind;
    use craft::ui::patterns::form_dialogs::{DialogFields, HostedParamDialog, Param, ParamDialog, ParamKind};
    let fields = DialogFields::from_pairs([("name", tl!("Guides").to_string())]);
    let form = HostedParamDialog::new(ctx, "guides.save", fields, |fields| {
        ParamDialog::new("guides.save", tl!("Save Guides as Template"), vec![Param::new("name", tl!("Name"), ParamKind::text(""))]).values(Bind::bound(fields))
    });
    super::command_forms::open(app, ctx, form, Box::new(SaveGuidesOwner(which)))
}

fn guide_entries(app: &FilmcraftApp) -> Vec<craft::ui::patterns::form_dialogs::ListManagerEntry> {
    app.session
        .prefs
        .guides
        .templates
        .iter()
        // Keyed by name, which the template commands act on and the list keeps unique: a row names its template
        // even after another command changed the list under the open dialog.
        .map(|template| craft::ui::patterns::form_dialogs::ListManagerEntry::new(template.name.clone(), template.name.clone()))
        .collect()
}

fn open_manage_guides(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which) {
    use craft::ui::patterns::form_dialogs::{HostedListManager, ListManagerAction, ListManagerLayout, ListManagerWords};
    let words = ListManagerWords::default();
    let mut apply = ListManagerAction::run(&words).keeps_open();
    apply.id = "apply".into();
    apply.label = tl!("Apply").into();
    // Production's: the templates' list, Apply, Delete and Close in one row under it.
    let dialog = HostedListManager::new("guides.manage", tl!("Manage Guides"), tl!("Name"), vec![apply, ListManagerAction::delete(&words)])
        .automation_key("guides.manage")
        .layout(ListManagerLayout::Stacked)
        .empty(tl!("No saved guide templates."))
        .entries(guide_entries(app))
        .cancel_label(tl!("Close"));
    app.ui.guide_dialog = Some(which);
    super::dialogs::host(ctx).with(|host| host.open(dialog));
}

/// Route answers from the monitor's hosted guide dialogs.
pub(crate) fn poll_guides(app: &mut FilmcraftApp, ctx: &egui::Context) {
    use craft::ui::dialog::dialog_id;
    use craft::ui::patterns::form_dialogs::{HostedListManager, HostedNewGuideDialog};
    let Some(which) = app.ui.guide_dialog else { return };
    let host = super::dialogs::host(ctx);
    let new_id = dialog_id("guides.newGuide");
    let manage_id = dialog_id("guides.manage");
    let guide = host.with(|h| h.take_by_id::<HostedNewGuideDialog>(new_id));
    let choice = host.with(|h| h.get_mut_by_id::<HostedListManager>(manage_id).and_then(HostedListManager::take_choice));
    let _ = host.with(|h| h.take_by_id::<HostedListManager>(manage_id));
    if let Some(guide) = guide.and_then(|r| r.ok()) {
        let orientation = if guide.along == craft::behavior::Axis::Y { "vertical" } else { "horizontal" };
        if let Some(Err(error)) = route(app, ctx, "view.addGuide", &json!({"monitor": prefix(which), "orientation": orientation, "position": guide.position})) {
            app.ui.status = error;
        }
    }
    if let Some(choice) = choice {
        let name = choice.entry.filter(|name| app.session.prefs.guides.templates.iter().any(|t| t.name == *name));
        if let Some(name) = name {
            let id = match choice.action.as_str() {
                "apply" => Some("view.guideTemplates.apply"),
                "delete" => Some("view.guideTemplates.delete"),
                _ => None,
            };
            if let Some(id) = id {
                match route(app, ctx, id, &json!({"monitor": prefix(which), "name": name})) {
                    Some(Err(error)) => app.ui.status = error,
                    Some(Ok(_)) if choice.action == "apply" => host.with(|h| h.close_by_id(manage_id)),
                    _ => {}
                }
                if choice.action == "delete" {
                    let entries = guide_entries(app);
                    host.with(|h| {
                        if let Some(dialog) = h.get_mut_by_id::<HostedListManager>(manage_id) {
                            dialog.set_entries(entries);
                            dialog.set_name("");
                        }
                    });
                }
            }
        }
    }
    let open = host.with(|h| h.get_by_id::<HostedNewGuideDialog>(new_id).is_some() || h.get_by_id::<HostedListManager>(manage_id).is_some());
    if !open {
        app.ui.guide_dialog = None;
    }
}

/// Menu checkmark state of a `view.*` command (None = not a toggle / radio item).
pub fn checked(app: &FilmcraftApp, id: &str) -> Option<bool> {
    let rest = id.strip_prefix("view.")?;
    let w = which_of(app, &Value::Null);
    let v = view(app, w);
    if let Some(r) = rest.strip_prefix("cpuPreview.") {
        return CPU_PREVIEW_NAMES.iter().find(|(n, _)| *n == r).map(|(_, x)| *x == v.cpu_preview);
    }
    if let Some(r) = rest.strip_prefix("playbackRes.") {
        return RES_NAMES.iter().find(|(n, _)| *n == r).map(|(_, x)| *x == v.res);
    }
    if let Some(r) = rest.strip_prefix("pausedRes.") {
        return RES_NAMES.iter().find(|(n, _)| *n == r).map(|(_, x)| *x == v.paused_res);
    }
    if let Some(d) = rest.strip_prefix("display.") {
        if d == "multicam" {
            return Some(app.ui.program.multicam);
        }
        let (_, mode) = DISPLAY_NAMES.iter().find(|(n, _)| *n == d)?;
        let v = match mode {
            DisplayMode::AudioWaveform | DisplayMode::VideoAndWaveform => &app.ui.source,
            DisplayMode::Comparison => &app.ui.program,
            _ => v,
        };
        return Some(v.display_mode() == Some(*mode));
    }
    if let Some(z) = rest.strip_prefix("magnification.") {
        return Some(if z == "fit" { v.zoom.is_none() } else { ZOOMS.iter().find(|(n, _)| *n == z).is_some_and(|(_, f)| v.zoom == Some(*f)) });
    }
    if let Some(pattern) = rest.strip_prefix("centerGrid.") {
        return CENTER_GRID_NAMES.iter().find(|(key, _)| *key == pattern).map(|(_, pattern)| v.center_grid && v.center_grid_pattern == *pattern);
    }
    match rest {
        "highQualityPlayback" => Some(v.high_quality),
        "safeMargins" => Some(v.safe_margins),
        "centerGrid" => Some(v.center_grid),
        "transparencyGrid" => Some(v.transparency_grid),
        "showRulers" => Some(v.show_rulers),
        "showGuides" => Some(v.show_guides),
        "showTransportControls" => Some(v.show_transport),
        "lockGuides" => Some(v.lock_guides),
        "snapInProgramMonitor" => Some(app.ui.program.snap),
        "fullScreenProgram" => Some(app.ui.fullscreen_program),
        _ => None,
    }
}

/// Menu enablement of a `view.*` command.
pub fn enabled(app: &FilmcraftApp, id: &str) -> bool {
    let v = view(app, which_of(app, &Value::Null));
    match id {
        "view.lockGuides" | "view.clearGuides" | "view.guideTemplates.save" => !v.guides.is_empty(),
        _ => true,
    }
}

/// A channel of a frame as grayscale (Alpha, Red, Green, Blue display modes). The frame's color
/// is already premultiplied (the picture over black), so transparent areas are black in the
/// color channels.
pub fn channel_view(img: &Rgba, mode: DisplayMode) -> Rgba {
    let mut px = Vec::with_capacity(img.px.len());
    for p in img.px.as_chunks::<4>().0 {
        let v = match mode {
            DisplayMode::Alpha => p[3],
            DisplayMode::Red => p[0],
            DisplayMode::Green => p[1],
            DisplayMode::Blue => p[2],
            _ => {
                px.extend_from_slice(p);
                continue;
            }
        };
        px.extend_from_slice(&[v, v, v, 255]);
    }
    Rgba { w: img.w, h: img.h, px }
}

/// The Centering Grid's lines over `pic` for `pattern`, the centre cross last. Empty when the
/// picture has no area (an empty or infinite rect must not reach the painter).
pub fn center_grid_lines(pic: egui::Rect, pattern: CenterGridPattern) -> Vec<[egui::Pos2; 2]> {
    if !pic.is_positive() || !pic.min.is_finite() || !pic.max.is_finite() {
        return Vec::new();
    }
    let (x0, y0, w, h) = (pic.left(), pic.top(), pic.width(), pic.height());
    let (x1, y1) = (pic.right(), pic.bottom());
    let (cx, cy) = (pic.center().x, pic.center().y);
    let mut lines = match pattern {
        CenterGridPattern::Thirds => vec![
            [egui::pos2(x0 + w / 3.0, y0), egui::pos2(x0 + w / 3.0, y1)],
            [egui::pos2(x0 + 2.0 * w / 3.0, y0), egui::pos2(x0 + 2.0 * w / 3.0, y1)],
            [egui::pos2(x0, y0 + h / 3.0), egui::pos2(x1, y0 + h / 3.0)],
            [egui::pos2(x0, y0 + 2.0 * h / 3.0), egui::pos2(x1, y0 + 2.0 * h / 3.0)],
        ],
        CenterGridPattern::GoldenRatio => vec![
            [egui::pos2(x0 + w * GOLDEN_LOW, y0), egui::pos2(x0 + w * GOLDEN_LOW, y1)],
            [egui::pos2(x0 + w * GOLDEN_HIGH, y0), egui::pos2(x0 + w * GOLDEN_HIGH, y1)],
            [egui::pos2(x0, y0 + h * GOLDEN_LOW), egui::pos2(x1, y0 + h * GOLDEN_LOW)],
            [egui::pos2(x0, y0 + h * GOLDEN_HIGH), egui::pos2(x1, y0 + h * GOLDEN_HIGH)],
        ],
        CenterGridPattern::Diagonals => vec![[egui::pos2(x0, y0), egui::pos2(x1, y1)], [egui::pos2(x1, y0), egui::pos2(x0, y1)]],
        CenterGridPattern::Cross => Vec::new(),
    };
    lines.push([egui::pos2(cx, y0), egui::pos2(cx, y1)]);
    lines.push([egui::pos2(x0, cy), egui::pos2(x1, cy)]);
    lines
}

/// Paint the Centering Grid `pattern` over the picture `pic`.
pub fn center_grid(p: &egui::Painter, pic: egui::Rect, pattern: CenterGridPattern) {
    let cp = p.with_clip_rect(pic);
    for line in center_grid_lines(pic, pattern) {
        cp.line_segment(line, egui::Stroke::new(1.0, egui::Color32::from_white_alpha(100)));
    }
}

/// The displays Full Screen on Monitor's form offers.
struct Displays {
    /// The option id of the first one. Displays listed again get new ids, so a choice from an older list fits none of them.
    first: usize,
    list: Vec<MonitorChoice>,
}

impl Displays {
    fn options(&self) -> Vec<(String, Label)> {
        let label = |display: &MonitorChoice| {
            let name = if display.name.is_empty() { tlf!("Monitor {n}", n = display.index + 1) } else { display.name.clone() };
            if display.primary {
                tlf!("{name} — {width} × {height} (Primary)", name, width = display.width, height = display.height)
            } else {
                tlf!("{name} — {width} × {height}", name, width = display.width, height = display.height)
            }
        };
        self.list.iter().enumerate().map(|(at, display)| ((self.first + at).to_string(), label(display).into())).collect()
    }

    fn chosen(&self, option: &str) -> Option<&MonitorChoice> {
        self.list.get(option.parse::<usize>().ok()?.checked_sub(self.first)?)
    }

    fn relist(&mut self, list: Vec<MonitorChoice>) {
        self.first += self.list.len();
        self.list = list;
    }
}

/// Opens the form that asks which of `displays` Full Screen on Monitor uses for the Source (else the Program) Monitor.
pub(crate) fn choose_display(app: &mut FilmcraftApp, ctx: &egui::Context, source: bool, displays: Vec<MonitorChoice>) -> Result<Value, String> {
    let primary = displays.iter().position(|display| display.primary).unwrap_or(0);
    let mut fields = DialogFields::new();
    fields.set("display", primary.to_string());
    let displays = Arc::new(Mutex::new(Displays { first: 0, list: displays }));
    let owner = ChooseDisplay { source, displays: displays.clone() };
    let form = HostedParamDialog::new(ctx, "monitorFullScreen", fields, move |fields| {
        let options = displays.lock().unwrap_or_else(PoisonError::into_inner).options();
        let rows = vec![
            Param::read_only_text("note", "", tl!("Choose the display for the full screen preview.")).full_width(),
            Param::new("display", tl!("Display"), ParamKind::radio(options, None)).stacked_options(),
        ];
        ParamDialog::new("monitorFullScreen", tl!("Full Screen on Monitor"), rows)
            .ok_label(tl!("Full Screen").into())
            .values(Bind::bound(fields))
            .shaped(command_forms::width(command_forms::CLIP_DIALOG))
    });
    command_forms::open(app, ctx, form, Box::new(owner))
}

struct ChooseDisplay {
    source: bool,
    displays: Arc<Mutex<Displays>>,
}

impl FormOwner for ChooseDisplay {
    fn accept(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context, result: &ParamResult) -> Accepted {
        use crate::panels::keyboard::{ChooseError, choose_monitor_fullscreen};
        let mut displays = self.displays.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(display) = result.fields.text("display").and_then(|option| displays.chosen(option)).cloned() else {
            return Accepted::Refused(tl!("Choose a display").into());
        };
        match choose_monitor_fullscreen(app, ctx, self.source, &display) {
            Ok(_) => Accepted::Close,
            Err(ChooseError::Changed(list)) => {
                displays.relist(list);
                Accepted::Refused(tl!("The connected displays changed. Choose again.").into())
            }
            Err(ChooseError::Failed(error)) => Accepted::Refused(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_discloses_full_only_on_the_gpu_compositor_path() {
        crate::i18n::in_english(|| {
            assert_eq!(resolution_choice_label(PlaybackRes::Auto, true), "Auto (Full on GPU)");
            assert_eq!(resolution_choice_label(PlaybackRes::Auto, false), "Auto");
        });
        assert_eq!(compositor_resolution(PlaybackRes::Auto, true), PlaybackRes::Full);
        assert_eq!(compositor_resolution(PlaybackRes::Auto, false), PlaybackRes::Auto);
        for manual in PlaybackRes::ALL.into_iter().filter(|res| *res != PlaybackRes::Auto) {
            assert_eq!(compositor_resolution(manual, true), manual);
            assert_eq!(compositor_resolution(manual, false), manual);
        }
    }

    #[test]
    fn sane_zoom_clamps_to_menu_range_and_drops_hostile_values() {
        assert_eq!(sane_zoom(None), None);
        assert_eq!(sane_zoom(Some(f32::NAN)), None);
        assert_eq!(sane_zoom(Some(f32::INFINITY)), None);
        assert_eq!(sane_zoom(Some(0.0)), None);
        assert_eq!(sane_zoom(Some(-2.0)), None);
        assert_eq!(sane_zoom(Some(0.01)), Some(0.1));
        assert_eq!(sane_zoom(Some(999.0)), Some(16.0));
        assert_eq!(sane_zoom(Some(1.5)), Some(1.5));
    }

    #[test]
    fn a_zoom_gesture_never_moves_the_picture_the_other_way() {
        // within range: stays at the requested zoom
        assert!(clamp_gesture_zoom(1.0, 1.1).is_some_and(|z| (z - 1.1).abs() < 1e-6));
        assert!(clamp_gesture_zoom(1.0, 0.9).is_some_and(|z| (z - 0.9).abs() < 1e-6));
        // an 8K frame fitted at 5%: zooming out would clamp up to 10%, so nothing changes;
        // zooming in still works
        assert_eq!(clamp_gesture_zoom(0.05, 0.045), None);
        assert!(clamp_gesture_zoom(0.05, 0.055).is_some_and(|z| (z - 0.1).abs() < 1e-6));
        // a tiny frame fitted at 3000%: zooming in would clamp down to 1600%
        assert_eq!(clamp_gesture_zoom(30.0, 33.0), None);
        assert!(clamp_gesture_zoom(30.0, 27.0).is_some_and(|z| (z - 16.0).abs() < 1e-6));
        // already at a limit: no change
        assert_eq!(clamp_gesture_zoom(16.0, 17.6), None);
        assert_eq!(clamp_gesture_zoom(0.1, 0.09), None);
    }

    /// A zoom the 10% floor enlarges further goes on about the pointer, so the point under it stays put.
    #[test]
    fn a_clamped_zoom_gesture_keeps_the_point_under_the_pointer() {
        use craft::behavior::CanvasView;
        use craft::behavior::canvas::zoom;
        use craft::behavior::kurbo::Point;

        let rect = egui::Rect::from_min_size(egui::pos2(40.0, 20.0), egui::vec2(400.0, 240.0));
        let pointer = egui::pos2(110.0, 200.0);
        for aspect in [1.0, 1.5] {
            let before = CanvasView::new(rect, Point::new(3840.0, 2160.0), 0.05).aspect(aspect);
            let under = before.to_doc(pointer);
            let mut view = before;
            zoom::about(&mut view, pointer, 0.055, false, 1.0);
            let anchor = gesture_anchor(before.center, 0.05, &view, 0.055);
            assert!(anchor.distance(pointer) < 0.1, "{anchor:?}");
            zoom::about(&mut view, anchor, 0.1, false, 1.0);
            assert!(under.distance(view.to_doc(pointer)) < 5.0, "half a screen point at most");
        }
        // no zoom to work the point out from: the middle
        let still = CanvasView::new(rect, Point::new(10.0, 10.0), 1.0);
        assert_eq!(gesture_anchor(still.center, 1.0, &still, 1.0), rect.center());
    }

    #[test]
    fn finite_pan_resets_non_finite_components() {
        assert_eq!(finite_pan([12.0, -4.0]), egui::vec2(12.0, -4.0));
        assert_eq!(finite_pan([f32::NAN, f32::INFINITY]), egui::Vec2::ZERO);
        assert_eq!(finite_pan([f32::NEG_INFINITY, 8.0]), egui::vec2(0.0, 8.0));
    }
}
