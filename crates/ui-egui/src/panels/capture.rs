//! The Capture workspace's panel: recording sources, a live screen preview and the record
//! controls, with the capture settings beside them.
//!
//! Everything that changes the session goes through the engine's `capture.*` commands. The
//! preview reads the source through `filmcraft_platform::screen_capture` (the engine's capture
//! thread reads it too while recording); on systems or permissions where no frame is available it
//! says so instead of showing a blank picture. Audio, the webcam and the cursor effects are named
//! as coming in later slices, not offered as switches that do nothing.
//!
//! Automation ids: `capture.source`, `capture.start`, `capture.pause`, `capture.resume`,
//! `capture.stop`, `capture.discard`, `capture.cancel`, `capture.settings.720`,
//! `capture.settings.1080`, `capture.settings.fps15`, `capture.settings.fps30`,
//! `capture.settings.autoSequence`, `capture.target.sequence`, `capture.target.track`,
//! `capture.target.clear`, `capture.target.clearTrack`, `capture.settings.countdown0|3|5`,
//! `capture.audio.microphone`, `capture.audio.system`, `capture.audio.micGain`,
//! `capture.audio.systemGain`, `capture.audio.meter.microphone|system`,
//! `capture.settings.codec.<codec>`, `capture.settings.hardware`, `capture.settings.bitrate`,
//! `capture.settings.quality`, `capture.camera.quality`, `capture.region`, `capture.region.reset`,
//! `capture.state`, `capture.countdown`, `capture.recordingHint`,
//! `capture.scene.<id>`, `capture.scene.add`, `capture.scene.duplicate`, `capture.scene.remove`,
//! `capture.layer.add`, `capture.layer.<id>`, `capture.layer.visible.<id>`, `capture.layer.up.<id>`,
//! `capture.layer.down.<id>`, `capture.layer.remove.<id>`, `capture.elapsed`, `capture.error`,
//! `capture.tab.capture|layer|audio|advanced|take|cursor`,
//! `capture.section.source|output|audio|camera|timeline|layer|cursorEffects|encoding|assist|shortcuts|presets`,
//! `capture.review.section.trim|overlays|layout|audio`,
//! `capture.left.toggle`, `capture.inspector.toggle`,
//! `capture.left.splitter`, `capture.inspector.splitter`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use craft::behavior::{DropOperation, EditEvent, EditPolicy, IconId};
use craft::theme::ControlSize;
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, IconButton, Link};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, DragPreview, Entry, Pad, Props as _, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Divider, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::primitives::{IconSpec, Wrap, paint_icon};
use craft::ui::runtime::drag::{DropMark, DropTarget, DropZone, zone_target};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::FocusRequest;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::sections::Section;
use craft::ui::style::{GlyphRole, SurfaceKind, TypeRole};
use craft::ui::text::TextField;
use egui::{Color32, ColorImage, Pos2, Rect, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use filmcraft_engine::capture::{CaptureScene, LayerSource, LayerTransform, Region, SceneLayer};

use crate::FilmcraftApp;

/// The Capture panel's remembered layout: column widths in points (0 uses the default share) and
/// whether the scenes/layers column or the inspector is collapsed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CaptureUi {
    pub left_width: f32,
    pub inspector_width: f32,
    pub left_collapsed: bool,
    pub inspector_collapsed: bool,
}

impl CaptureUi {
    pub fn from_prefs(panel: &filmcraft_engine::capture::CapturePanelPrefs) -> Self {
        let width = |w: f32| if w.is_finite() { w.clamp(0.0, 4096.0) } else { 0.0 };
        Self {
            left_width: width(panel.left_width),
            inspector_width: width(panel.inspector_width),
            left_collapsed: panel.left_collapsed,
            inspector_collapsed: panel.inspector_collapsed,
        }
    }

    pub fn to_prefs(&self) -> filmcraft_engine::capture::CapturePanelPrefs {
        filmcraft_engine::capture::CapturePanelPrefs {
            left_width: self.left_width,
            inspector_width: self.inspector_width,
            left_collapsed: self.left_collapsed,
            inspector_collapsed: self.inspector_collapsed,
        }
    }
}

/// The preview picture's cache, kept on the UI thread: the last texture, when it was grabbed,
/// the last reason no picture could be grabbed and the region-selection drag.
#[derive(Default)]
struct Preview {
    texture: Option<TextureHandle>,
    size: [usize; 2],
    at: Option<Instant>,
    failed: Option<String>,
    selecting: bool,
    drag_start: Option<Pos2>,
    drag_now: Option<Pos2>,
}

#[derive(Default)]
struct Recoveries {
    at: Option<Instant>,
    items: Vec<Value>,
    expanded: Option<String>,
    inspected: std::collections::HashMap<String, Value>,
    selected: std::collections::HashMap<String, std::collections::BTreeSet<usize>>,
    confirm_discard: Option<String>,
}

#[derive(Default)]
struct TriggerUi {
    app: String,
    window_title: String,
}

#[derive(Default)]
struct LayoutUi {
    name: String,
}

#[derive(Clone)]
struct CursorDrag {
    clip: u64,
    kind: String,
    from: i64,
    current: i64,
}

#[derive(Default)]
struct CursorUi {
    track_key: Option<(u64, u64)>,
    track: Option<Value>,
    selected: Option<(String, i64)>,
    drag: Option<CursorDrag>,
}

#[derive(Default)]
struct PresetUi {
    name: String,
    selected: Option<u64>,
}

#[derive(Clone)]
struct OverlayDrag {
    clip: u64,
    effect: usize,
    start: Pos2,
    box0: [f32; 4],
    current: [f32; 4],
    resizing: bool,
}

#[derive(Default)]
struct TakeUi {
    synced: Option<(u64, i64)>,
    trim_in: f32,
    trim_out: f32,
    selected_overlay: Option<usize>,
    selected_annotation: Option<u64>,
    drag: Option<OverlayDrag>,
    preview_key: Option<(u64, u64, i64, u32, u32)>,
    preview: Option<TextureHandle>,
    preview_size: [usize; 2],
    preview_failed: Option<String>,
}

/// How the preview scales its picture: fitted into the panel, 50% or 100% of its pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewZoom {
    Fit,
    Half,
    Full,
}

/// The width of the layer frames drawn over the preview.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameWidth {
    Thin,
    Normal,
    Thick,
}

impl FrameWidth {
    fn stroke(self) -> f32 {
        match self {
            FrameWidth::Thin => 1.0,
            FrameWidth::Normal => 2.0,
            FrameWidth::Thick => 3.0,
        }
    }

    fn next(self) -> Self {
        match self {
            FrameWidth::Thin => FrameWidth::Normal,
            FrameWidth::Normal => FrameWidth::Thick,
            FrameWidth::Thick => FrameWidth::Thin,
        }
    }

    fn label(self) -> String {
        match self {
            FrameWidth::Thin => tl!("Frame width: Thin").to_string(),
            FrameWidth::Normal => tl!("Frame width: Normal").to_string(),
            FrameWidth::Thick => tl!("Frame width: Thick").to_string(),
        }
    }
}

struct PreviewUi {
    zoom: PreviewZoom,
    grid: bool,
    margins: bool,
    frame_width: FrameWidth,
    pan: egui::Vec2,
    panning: Option<(Pos2, egui::Vec2)>,
}

impl Default for PreviewUi {
    fn default() -> Self {
        Self { zoom: PreviewZoom::Fit, grid: false, margins: false, frame_width: FrameWidth::Normal, pan: egui::Vec2::ZERO, panning: None }
    }
}

thread_local! {
    static PREVIEW: RefCell<Preview> = RefCell::new(Preview::default());
    static PREVIEW_UI: RefCell<PreviewUi> = RefCell::new(PreviewUi::default());
    static RECOVERIES: RefCell<Recoveries> = RefCell::new(Recoveries::default());
    static TRIGGER_UI: RefCell<TriggerUi> = RefCell::new(TriggerUi::default());
    static LAYOUT_UI: RefCell<LayoutUi> = RefCell::new(LayoutUi::default());
    static CURSOR_UI: RefCell<CursorUi> = RefCell::new(CursorUi::default());
    static PRESET_UI: RefCell<PresetUi> = RefCell::new(PresetUi::default());
    static TAKE_UI: RefCell<TakeUi> = RefCell::new(TakeUi::default());
    /// Automation key of the setting a preflight warning asked to focus, and the UI pass it was
    /// asked in (it may live in the left panel, drawn before the warning in the same pass).
    static PENDING_FOCUS: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
    /// Automation key of the inspector section a Setup shortcut asked to scroll to, and its pass.
    static PENDING_SCROLL: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
}

/// How many UI passes a preflight focus request stays live: opening a collapsed section animates, so
/// its control may only exist (and take focus) a few passes after the warning was clicked.
const FOCUS_PASSES: u64 = 24;

/// Whether `key` has a pending preflight focus in the current pass. The request repeats for a few
/// passes while the section finishes opening, until focus lands.
fn take_focus(ui: &Ui, key: &str) -> bool {
    let pass = ui.ctx().cumulative_pass_nr();
    PENDING_FOCUS.with(|cell| {
        let pending = cell.borrow();
        pending.as_ref().is_some_and(|(wanted, at)| wanted == key && pass >= *at && pass <= at.saturating_add(FOCUS_PASSES))
    })
}

fn queue_focus(ui: &Ui, key: String) {
    PENDING_FOCUS.with(|cell| *cell.borrow_mut() = Some((key, ui.ctx().cumulative_pass_nr())));
    ui.ctx().request_repaint();
}

fn take_scroll(ui: &Ui, key: &str) -> bool {
    let pass = ui.ctx().cumulative_pass_nr();
    PENDING_SCROLL.with(|cell| {
        let pending = cell.borrow();
        pending.as_ref().is_some_and(|(wanted, at)| wanted == key && pass >= *at && pass <= at.saturating_add(FOCUS_PASSES))
    })
}

fn queue_scroll(ui: &Ui, key: &str) {
    PENDING_SCROLL.with(|cell| *cell.borrow_mut() = Some((key.to_string(), ui.ctx().cumulative_pass_nr())));
    ui.ctx().request_repaint();
}

fn clear_stale_focus(ui: &Ui) {
    let pass = ui.ctx().cumulative_pass_nr();
    PENDING_FOCUS.with(|cell| {
        let mut pending = cell.borrow_mut();
        if pending.as_ref().is_some_and(|(_, at)| pass > at.saturating_add(FOCUS_PASSES)) {
            *pending = None;
        }
    });
    PENDING_SCROLL.with(|cell| {
        let mut pending = cell.borrow_mut();
        if pending.as_ref().is_some_and(|(_, at)| pass > at.saturating_add(FOCUS_PASSES)) {
            *pending = None;
        }
    });
}

/// How often the preview is refreshed while the Capture panel is shown.
const PREVIEW_EVERY: Duration = Duration::from_millis(100);
/// The preview's largest width in points; the display's aspect is kept.
const PREVIEW_WIDTH: u32 = 640;

fn run(app: &mut FilmcraftApp, command: &str, params: Value) -> Option<Value> {
    match app.session.execute(command, params) {
        Ok(v) => Some(v),
        Err(e) => {
            app.ui.status = e.to_string();
            None
        }
    }
}

fn egui_color(c: craft::theme::Rgba) -> Color32 {
    let [r, g, b, a] = c.0;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// `00:01:42` from a wall-clock duration in seconds (pauses and countdown excluded).
fn timer_from_seconds(secs: f64) -> String {
    let secs = secs.max(0.0).floor() as u64;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn next_gain(g: f32) -> f32 {
    let steps = [0.0f32, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
    steps.iter().copied().find(|s| *s > g + 0.001).unwrap_or(0.0)
}

/// Minimum width of the scenes/layers column and the inspector, and of the preview between them.
const CAPTURE_LEFT_MIN: f32 = 160.0;
const CAPTURE_RIGHT_MIN: f32 = 260.0;
const CAPTURE_CENTER_MIN: f32 = 320.0;
/// Width of the draggable splitter target on each side of a column boundary.
const CAPTURE_SPLITTER_HIT: f32 = 8.0;

/// The widths of the Capture panel's columns for the available width, clamped so the preview keeps
/// room and the two side columns stay usable on narrow windows.
struct CaptureColumns {
    left: f32,
    right: f32,
    min_left: f32,
    min_right: f32,
    min_center: f32,
}

fn capture_columns(total: f32, layout: &CaptureUi) -> CaptureColumns {
    let total = total.max(1.0);
    let min_left = CAPTURE_LEFT_MIN.min(total * 0.25);
    let min_right = CAPTURE_RIGHT_MIN.min(total * 0.35);
    let min_center = CAPTURE_CENTER_MIN.min(total * 0.4);
    let left_open = !layout.left_collapsed;
    let right_open = !layout.inspector_collapsed;
    let mut left = if left_open { if layout.left_width > 0.0 { layout.left_width } else { total * 0.25 } } else { 0.0 };
    let mut right = if right_open { if layout.inspector_width > 0.0 { layout.inspector_width } else { (total - left).max(0.0) * 0.33 } } else { 0.0 };
    if left_open {
        let max_left = if right_open { (total - min_right - min_center).max(min_left) } else { (total - min_center).max(min_left) };
        left = left.clamp(min_left, max_left);
    }
    if right_open {
        let max_right = if left_open { (total - left - min_center).max(min_right) } else { (total - min_center).max(min_right) };
        right = right.clamp(min_right, max_right);
    }
    if left_open && right_open && left + right > total - min_center {
        let excess = left + right - (total - min_center).max(0.0);
        let cut_right = excess.min((right - min_right).max(0.0));
        right -= cut_right;
        left = (left - (excess - cut_right)).max(min_left);
    }
    CaptureColumns { left: left.min(total), right: right.min(total), min_left, min_right, min_center }
}

fn persist_capture_panel(app: &mut FilmcraftApp) {
    let panel = app.ui.capture.to_prefs();
    let _ = run(
        app,
        "capture.panel",
        json!({
            "leftWidth": panel.left_width,
            "inspectorWidth": panel.inspector_width,
            "leftCollapsed": panel.left_collapsed,
            "inspectorCollapsed": panel.inspector_collapsed,
        }),
    );
}

fn capture_panel_toggle(ui: &mut Ui, automation_key: &str, label: String, icon: &'static str) -> bool {
    IconButton::new(IconSpec::svg(IconId::new(icon)))
        .label(label.clone())
        .tooltip(label)
        .glyphs(GlyphRole::Tool)
        .size(ControlSize::Sm)
        .automation_key(automation_key)
        .show(ui)
        .clicked()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureSplitter {
    Left,
    Inspector,
}

/// Handles a draggable boundary between two Capture columns (drag, double-click to reset, or arrow
/// keys when focused). Returns whether the layout changed in a way worth saving.
fn capture_splitter(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect, x: f32, side: CaptureSplitter, columns: &CaptureColumns) -> bool {
    let hit = Rect::from_min_max(pos2(x - CAPTURE_SPLITTER_HIT * 0.5, rect.min.y), pos2(x + CAPTURE_SPLITTER_HIT * 0.5, rect.max.y));
    let (key, label) = match side {
        CaptureSplitter::Left => ("capture.left.splitter", tl!("Resize scenes and layers")),
        CaptureSplitter::Inspector => ("capture.inspector.splitter", tl!("Resize inspector")),
    };
    let id = ui.make_persistent_id(("capture.splitter", key));
    let resp = ui.interact(hit, id, Sense::click_and_drag());
    crate::automation::access_widget(&resp, key, label);
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let active = resp.hovered() || resp.dragged() || resp.has_focus();
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let color = if active { egui_color(tokens.color.accent.solid) } else { egui_color(tokens.color.line.divider) };
    ui.painter().vline(x, rect.y_range(), egui::Stroke::new(if active { 2.0 } else { 1.0 }, color));
    let total = rect.width();
    let mut persist = false;
    let left_open = !app.ui.capture.left_collapsed;
    let right_open = !app.ui.capture.inspector_collapsed;
    let left_now = columns.left;
    let right_now = columns.right;
    if resp.double_clicked() {
        match side {
            CaptureSplitter::Left => app.ui.capture.left_width = 0.0,
            CaptureSplitter::Inspector => app.ui.capture.inspector_width = 0.0,
        }
        persist = true;
    } else if resp.dragged()
        && let Some(pointer) = resp.interact_pointer_pos()
    {
        let next = match side {
            CaptureSplitter::Left => {
                let max = if right_open {
                    (total - right_now - columns.min_center).max(columns.min_left)
                } else {
                    (total - columns.min_center).max(columns.min_left)
                };
                (pointer.x - rect.min.x).clamp(columns.min_left, max)
            }
            CaptureSplitter::Inspector => {
                let max = if left_open {
                    (total - left_now - columns.min_center).max(columns.min_right)
                } else {
                    (total - columns.min_center).max(columns.min_right)
                };
                (rect.max.x - pointer.x).clamp(columns.min_right, max)
            }
        };
        match side {
            CaptureSplitter::Left => app.ui.capture.left_width = next,
            CaptureSplitter::Inspector => app.ui.capture.inspector_width = next,
        }
    }
    if resp.drag_stopped() {
        persist = true;
    }
    if resp.has_focus() && !resp.dragged() {
        let step = if ui.input(|i| i.modifiers.shift) { 32.0 } else { 8.0 };
        let left_key = ui.input(|i| i.key_pressed(egui::Key::ArrowLeft));
        let right_key = ui.input(|i| i.key_pressed(egui::Key::ArrowRight));
        if ui.input(|i| i.key_pressed(egui::Key::Home)) {
            match side {
                CaptureSplitter::Left => app.ui.capture.left_width = 0.0,
                CaptureSplitter::Inspector => app.ui.capture.inspector_width = 0.0,
            }
            persist = true;
        } else if left_key || right_key {
            let direction = if right_key { 1.0 } else { -1.0 };
            match side {
                CaptureSplitter::Left => {
                    let max = if right_open {
                        (total - right_now - columns.min_center).max(columns.min_left)
                    } else {
                        (total - columns.min_center).max(columns.min_left)
                    };
                    app.ui.capture.left_width = (left_now + direction * step).clamp(columns.min_left, max);
                }
                CaptureSplitter::Inspector => {
                    let max = if left_open {
                        (total - left_now - columns.min_center).max(columns.min_right)
                    } else {
                        (total - columns.min_center).max(columns.min_right)
                    };
                    app.ui.capture.inspector_width = (right_now - direction * step).clamp(columns.min_right, max);
                }
            }
            persist = true;
        }
    }
    persist
}

pub fn show(app: &mut FilmcraftApp, ui: &mut Ui, rect: Rect) {
    // Keep the preview, timer and countdown live while the Capture panel is visible.
    ui.ctx().request_repaint_after(Duration::from_millis(100));
    let status = app.session.capture.status_value();
    let recording = status["recording"].as_bool().unwrap_or(false);
    let phase = status["phase"].as_str().unwrap_or("idle").to_string();
    let countdown = status["countdown"].as_u64().unwrap_or(0) as u32;
    let paused = status["paused"].as_bool().unwrap_or(false);
    let error = status["error"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let last_path = status["last"]["path"].as_str().map(str::to_string);
    let last_frames = status["last"]["frames"].as_u64().unwrap_or(0);
    let levels = status["levels"].clone();
    clear_stale_focus(ui);
    let settings = app.session.capture.settings.clone();
    let active_scene = app.session.capture.active_scene();

    let columns = capture_columns(rect.width(), &app.ui.capture);
    let left_w = columns.left;
    let right_w = columns.right;
    let left = Rect::from_min_max(rect.min, pos2(rect.min.x + left_w, rect.max.y));
    let right = Rect::from_min_max(pos2(rect.max.x - right_w, rect.min.y), rect.max);
    let center = Rect::from_min_max(pos2(rect.min.x + left_w, rect.min.y), pos2(rect.max.x - right_w, rect.max.y));
    let border = egui_color(Env::of(ui).tokens.tokens().color.line.divider);
    if left_w > 0.0 {
        ui.painter().vline(left.max.x, rect.y_range(), egui::Stroke::new(1.0, border));
    }
    if right_w > 0.0 {
        ui.painter().vline(right.min.x, rect.y_range(), egui::Stroke::new(1.0, border));
    }
    let mut panel_changed = false;

    if left_w > 0.0 {
        Stack::new().fill().pad(Pad::Regular).show_at(ui, left, |ui, _| {
            egui::ScrollArea::vertical().id_salt("capture.left").auto_shrink([false, false]).show(ui, |ui| {
                left_panel(app, ui, &status);
            });
        });
    }

    Stack::new().fill().pad(Pad::Regular).show_at(ui, center, |ui, _| {
        Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                let left_label = if app.ui.capture.left_collapsed { tl!("Show scenes and layers") } else { tl!("Hide scenes and layers") }.to_string();
                let left_icon = if app.ui.capture.left_collapsed { "chevron_right" } else { "chevron_left" };
                if capture_panel_toggle(ui, "capture.left.toggle", left_label, left_icon) {
                    app.ui.capture.left_collapsed = !app.ui.capture.left_collapsed;
                    panel_changed = true;
                }
                Text::new(tl!("Capture preview")).role(TypeRole::Heading).show(ui);
            });
            Row::new().show(ui, |ui, _| {
                if recording {
                    let (badge, tone) = if phase == "countdown" {
                        (tlf!("Starting in {seconds}…", seconds = countdown), Tone::Warn)
                    } else if paused {
                        (tl!("Paused").to_string(), Tone::Warn)
                    } else {
                        (tl!("Recording").to_string(), Tone::Bad)
                    };
                    Text::new(badge).role(TypeRole::Heading).tone(tone).automation_key("capture.state").show(ui);
                } else {
                    Text::new(tl!("Ready")).shade(Shade::Muted).automation_key("capture.state").show(ui);
                }
                let inspector_label = if app.ui.capture.inspector_collapsed { tl!("Show inspector") } else { tl!("Hide inspector") }.to_string();
                let inspector_icon = if app.ui.capture.inspector_collapsed { "chevron_left" } else { "chevron_right" };
                if capture_panel_toggle(ui, "capture.inspector.toggle", inspector_label, inspector_icon) {
                    app.ui.capture.inspector_collapsed = !app.ui.capture.inspector_collapsed;
                    panel_changed = true;
                }
            });
        });
        Stack::new().surface(SurfaceKind::Panel).pad(Pad::Control).fill_width().show(ui, |ui, _| {
            transport_bar(app, ui, &status);
        });
        Divider::horizontal().show(ui);
        session_summary(app, ui, &status, &settings, &levels);
        if !recording {
            preview_toolbar(app, ui, &active_scene, recording);
        }
        match preview(ui, recording, &app.session.capture, &settings, &active_scene) {
            Some(PreviewEdit::Region(region)) => {
                if app.session.capture.scenes.is_empty() {
                    run(app, "capture.settings", json!({"region": region}));
                } else {
                    let mut updated = active_scene.clone();
                    if let Some(layer) = updated.layers.iter_mut().rev().find(|l| matches!(l.source, LayerSource::Capture { .. })) {
                        layer.crop = Some(region);
                    }
                    apply_scene_update(app, updated);
                }
            }
            Some(PreviewEdit::Scene(updated)) => apply_scene_update(app, updated),
            None => {}
        }
        if let Some(error) = error.as_deref() {
            Text::new(tlf!("Capture failed: {error}", error = error)).tone(Tone::Bad).automation_key("capture.error").show(ui);
        } else if !recording && let Some(path) = last_path.as_deref() {
            let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
            let last_duration = status["last"]["duration"].as_i64().unwrap_or(0) as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
            let secs = if last_duration > 0.0 { last_duration } else { last_frames as f64 / f64::from(settings.fps.max(1)) };
            Text::new(tlf!("Last take: {name} · {seconds} s", name = name, seconds = format!("{:.1}", secs))).shade(Shade::Muted).show(ui);
        }
    });

    if right_w > 0.0 {
        Stack::new().fill().pad(Pad::Regular).show_at(ui, right, |ui, _| {
            if recording {
                recording_panel(app, ui);
                return;
            }
            inspector_tabs(app, ui);
            Divider::horizontal().show(ui);
            let tab = INSPECTOR_TAB.with(|c| *c.borrow());
            match tab {
                InspectorTab::Setup => {
                    egui::ScrollArea::vertical().id_salt("capture.setup").auto_shrink([false, false]).show(ui, |ui| {
                        setup_inspector(app, ui, &settings, recording, &levels);
                    });
                }
                InspectorTab::Take => take_tab(app, ui, recording),
                InspectorTab::Cursor => {
                    egui::ScrollArea::vertical().id_salt("capture.cursor").auto_shrink([false, false]).show(ui, |ui| {
                        cursor_tab(app, ui, recording);
                    });
                }
            }
        });
    }

    if left_w > 0.0 && capture_splitter(app, ui, rect, left.max.x, CaptureSplitter::Left, &columns) {
        panel_changed = true;
    }
    if right_w > 0.0 && capture_splitter(app, ui, rect, right.min.x, CaptureSplitter::Inspector, &columns) {
        panel_changed = true;
    }
    if panel_changed {
        persist_capture_panel(app);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Setup,
    Take,
    Cursor,
}

/// The collapsible sections of the Setup inspector, in the order they are shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupSection {
    Source,
    Output,
    Audio,
    Camera,
    Timeline,
    Layer,
    CursorEffects,
    Encoding,
    Assist,
    Shortcuts,
    Presets,
}

impl SetupSection {
    fn key(self) -> &'static str {
        match self {
            SetupSection::Source => "capture.section.source",
            SetupSection::Output => "capture.section.output",
            SetupSection::Audio => "capture.section.audio",
            SetupSection::Camera => "capture.section.camera",
            SetupSection::Timeline => "capture.section.timeline",
            SetupSection::Layer => "capture.section.layer",
            SetupSection::CursorEffects => "capture.section.cursorEffects",
            SetupSection::Encoding => "capture.section.encoding",
            SetupSection::Assist => "capture.section.assist",
            SetupSection::Shortcuts => "capture.section.shortcuts",
            SetupSection::Presets => "capture.section.presets",
        }
    }

    /// The core setup sections start open; the advanced ones and presets start collapsed so the
    /// common settings stay short, and open from their header or a Setup shortcut.
    fn default_open(self) -> bool {
        matches!(self, SetupSection::Source | SetupSection::Output | SetupSection::Audio | SetupSection::Camera | SetupSection::Timeline | SetupSection::Layer)
    }

    fn group(self) -> SetupGroup {
        match self {
            SetupSection::Source | SetupSection::Output | SetupSection::Camera | SetupSection::Timeline => SetupGroup::Capture,
            SetupSection::Layer => SetupGroup::Layer,
            SetupSection::Audio => SetupGroup::Audio,
            SetupSection::CursorEffects | SetupSection::Encoding | SetupSection::Assist | SetupSection::Shortcuts => SetupGroup::Advanced,
            SetupSection::Presets => SetupGroup::Capture,
        }
    }
}

/// The Setup shortcut buttons keep the old tab automation keys while opening the matching
/// sections in the single Setup list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupGroup {
    Capture,
    Layer,
    Audio,
    Advanced,
}

impl SetupGroup {
    fn sections(self) -> &'static [SetupSection] {
        match self {
            SetupGroup::Capture => &[SetupSection::Source, SetupSection::Output, SetupSection::Camera, SetupSection::Timeline],
            SetupGroup::Layer => &[SetupSection::Layer],
            SetupGroup::Audio => &[SetupSection::Audio],
            SetupGroup::Advanced => &[SetupSection::CursorEffects, SetupSection::Encoding, SetupSection::Assist, SetupSection::Shortcuts],
        }
    }

    fn first(self) -> SetupSection {
        self.sections()[0]
    }
}

thread_local! {
    static INSPECTOR_TAB: RefCell<InspectorTab> = const { RefCell::new(InspectorTab::Setup) };
    static SETUP_GROUP: RefCell<SetupGroup> = const { RefCell::new(SetupGroup::Capture) };
}

fn capture_section_open(app: &FilmcraftApp, key: &str, default_open: bool) -> bool {
    if app.ui.expanded_fx.iter().any(|k| k == key) {
        true
    } else if app.ui.collapsed_fx.iter().any(|k| k == key) {
        false
    } else {
        default_open
    }
}

fn sync_capture_section(app: &mut FilmcraftApp, key: &str, open: bool, default_open: bool) {
    if open == default_open {
        app.ui.expanded_fx.retain(|k| k != key);
        app.ui.collapsed_fx.retain(|k| k != key);
    } else if open {
        app.ui.collapsed_fx.retain(|k| k != key);
        if !app.ui.expanded_fx.iter().any(|k| k == key) {
            app.ui.expanded_fx.push(key.to_string());
        }
    } else {
        app.ui.expanded_fx.retain(|k| k != key);
        if !app.ui.collapsed_fx.iter().any(|k| k == key) {
            app.ui.collapsed_fx.push(key.to_string());
        }
    }
}

fn open_setup_section(app: &mut FilmcraftApp, section: SetupSection) {
    let key = section.key();
    app.ui.collapsed_fx.retain(|k| k != key);
    if section.default_open() {
        app.ui.expanded_fx.retain(|k| k != key);
    } else if !app.ui.expanded_fx.iter().any(|k| k == key) {
        app.ui.expanded_fx.push(key.to_string());
    }
}

fn capture_section(app: &mut FilmcraftApp, ui: &mut Ui, section: SetupSection, title: String, body: impl FnOnce(&mut FilmcraftApp, &mut Ui)) {
    let key = section.key();
    let default_open = section.default_open();
    let mut open = capture_section_open(app, key, default_open);
    let before = open;
    let mut body = Some(body);
    let out = Section::new(title).automation_key(key).open(Bind::bound(&mut open)).show(ui, |ui, _| {
        if let Some(body) = body.take() {
            body(app, ui);
        }
    });
    sync_capture_section(app, key, open, default_open);
    if open != before {
        SETUP_GROUP.with(|c| *c.borrow_mut() = section.group());
    }
    if take_scroll(ui, key) {
        out.response.scroll_to_me(Some(egui::Align::Min));
    }
}

fn open_setup_group(app: &mut FilmcraftApp, ui: &Ui, group: SetupGroup) {
    INSPECTOR_TAB.with(|c| *c.borrow_mut() = InspectorTab::Setup);
    SETUP_GROUP.with(|c| *c.borrow_mut() = group);
    for section in group.sections() {
        open_setup_section(app, *section);
    }
    queue_scroll(ui, group.first().key());
}

fn inspector_tabs(app: &mut FilmcraftApp, ui: &mut Ui) {
    let current = INSPECTOR_TAB.with(|c| *c.borrow());
    let active_group = SETUP_GROUP.with(|c| *c.borrow());
    let mut switch_group: Option<SetupGroup> = None;
    let mut switch_tab: Option<InspectorTab> = None;
    Text::new(tl!("Setup")).shade(Shade::Muted).show(ui);
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        for (group, label, key) in [
            (SetupGroup::Capture, tl!("Capture"), "capture.tab.capture"),
            (SetupGroup::Layer, tl!("Layer"), "capture.tab.layer"),
            (SetupGroup::Audio, tl!("Audio"), "capture.tab.audio"),
            (SetupGroup::Advanced, tl!("Advanced"), "capture.tab.advanced"),
        ] {
            let active = current == InspectorTab::Setup && active_group == group;
            if Button::new(label)
                .variant(if active { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                switch_group = Some(group);
            }
        }
    });
    Divider::horizontal().show(ui);
    Text::new(tl!("Review")).shade(Shade::Muted).show(ui);
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        for (tab, label, key) in [(InspectorTab::Take, tl!("Take"), "capture.tab.take"), (InspectorTab::Cursor, tl!("Cursor"), "capture.tab.cursor")] {
            let active = current == tab;
            if Button::new(label)
                .variant(if active { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                switch_tab = Some(tab);
            }
        }
    });
    if let Some(group) = switch_group {
        open_setup_group(app, ui, group);
    } else if let Some(tab) = switch_tab {
        INSPECTOR_TAB.with(|c| *c.borrow_mut() = tab);
    }
}

fn compact_meter(ui: &mut Ui, label: &str, peak: f32) {
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let peak = peak.clamp(0.0, 1.0);
    Row::new().show(ui, |ui, _| {
        Text::new(format!("{label} {:>3}%", (peak * 100.0).round() as i32)).shade(Shade::Muted).show(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(64.0, 8.0), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 2.0, egui_color(tokens.color.surface.sunken));
        if peak > 0.0 {
            let filled = Rect::from_min_size(rect.min, vec2(rect.width() * peak, rect.height()));
            let color = if peak > 0.85 { tokens.color.status.warn.solid } else { tokens.color.accent.solid };
            painter.rect_filled(filled, 2.0, egui_color(color));
        }
        painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, egui_color(tokens.color.line.frame)), egui::StrokeKind::Inside);
    });
}

struct PreflightWarning {
    code: &'static str,
    message: String,
    section: SetupSection,
    focus: String,
    layer: Option<u64>,
}

fn capture_preflight_warnings(app: &FilmcraftApp, status: &Value, settings: &filmcraft_engine::capture::Settings) -> Vec<PreflightWarning> {
    let mut out = Vec::new();
    let ids = |key: &str| -> Vec<String> {
        status[key].as_array().map(|a| a.iter().filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default()
    };
    let source_ids = ids("sources");
    let camera_ids = ids("cameraSources");
    let audio_ids = ids("audioSources");
    let scene = app.session.capture.active_scene();
    let warning = |code, message, section, focus: String, layer| PreflightWarning { code, message, section, focus, layer };
    if !settings.source.is_empty() && settings.source != "synthetic" && !source_ids.iter().any(|id| id == &settings.source) {
        out.push(warning(
            "source",
            tlf!("Capture source unavailable: {source}", source = settings.source),
            SetupSection::Source,
            "capture.source".into(),
            None,
        ));
    }
    if source_ids.is_empty() {
        out.push(warning("source", tl!("No capture source is available.").to_string(), SetupSection::Source, "capture.source".into(), None));
    }
    for layer in scene.layers.iter().filter(|l| l.visible && l.opacity > 0.0) {
        match &layer.source {
            LayerSource::Capture { source } if !source.is_empty() && !source_ids.iter().any(|id| id == source) => {
                out.push(warning(
                    "sceneSource",
                    tlf!("Layer {name}: capture source unavailable ({source})", name = layer.name, source = source),
                    SetupSection::Layer,
                    format!("capture.layer.{}.source", layer.id),
                    Some(layer.id),
                ));
            }
            LayerSource::Camera { device } if !device.is_empty() && !camera_ids.iter().any(|id| id == device) => {
                out.push(warning(
                    "sceneCamera",
                    tlf!("Layer {name}: camera unavailable ({device})", name = layer.name, device = device),
                    SetupSection::Layer,
                    format!("capture.layer.{}.camera", layer.id),
                    Some(layer.id),
                ));
            }
            _ => {}
        }
    }
    if !scene.layers.iter().any(|l| l.visible && l.opacity > 0.0) {
        out.push(warning("sceneEmpty", tl!("The active scene has no visible layer.").to_string(), SetupSection::Layer, "capture.layer.add".into(), None));
    }
    if !settings.microphone.is_empty() && settings.microphone != "synthetic" && settings.microphone != "default" {
        let wanted = format!("synthetic:{}", settings.microphone);
        if !audio_ids.iter().any(|id| id == &settings.microphone || id == &wanted) {
            let first_mic = status["audioSources"]
                .as_array()
                .and_then(|all| all.iter().find(|s| s["kind"] == json!("microphone") && s["available"].as_bool().unwrap_or(true)))
                .and_then(|s| s["id"].as_str());
            let focus =
                first_mic.map(|id| format!("capture.audio.microphone.{}", id.replace(':', "."))).unwrap_or_else(|| "capture.audio.microphone.none".into());
            out.push(warning("microphone", tlf!("Microphone unavailable: {device}", device = settings.microphone), SetupSection::Audio, focus, None));
        }
    }
    if settings.system_audio
        && let Some(src) = status["audioSources"].as_array().and_then(|a| a.iter().find(|s| s["kind"] == json!("system")))
        && !src["available"].as_bool().unwrap_or(true)
    {
        let reason = src["reason"].as_str().unwrap_or("system audio capture is not available");
        out.push(warning("systemAudio", tlf!("System audio unavailable: {reason}", reason = reason), SetupSection::Audio, "capture.audio.system".into(), None));
    }
    let scene_camera = scene.layers.iter().find(|l| matches!(l.source, LayerSource::Camera { .. }));
    if matches!(settings.camera_matte.as_str(), "blur" | "remove") {
        if !settings.camera {
            out.push(warning(
                "cameraMatte",
                tl!("Camera background applies only to the separate Camera track, not scene camera layers.").to_string(),
                SetupSection::Camera,
                "capture.camera".into(),
                None,
            ));
        } else if let Some(layer) = scene_camera {
            out.push(warning(
                "cameraMatte",
                tl!("Camera background applies only to the separate Camera track, not scene camera layers.").to_string(),
                SetupSection::Layer,
                format!("capture.layer.{}.camera", layer.id),
                Some(layer.id),
            ));
        } else if !status["matteAvailable"].as_bool().unwrap_or(false) {
            let reason = status["matteReason"].as_str().unwrap_or("the person matte backend is unavailable");
            out.push(warning(
                "cameraMatte",
                tlf!("Camera background unavailable: {reason}", reason = reason),
                SetupSection::Camera,
                "capture.camera".into(),
                None,
            ));
        }
    }
    if settings.camera && scene_camera.is_none() {
        let device = if settings.camera_device.is_empty() && settings.source == "synthetic" { "synthetic".to_string() } else { settings.camera_device.clone() };
        if !device.is_empty() && device != "synthetic" && !camera_ids.iter().any(|id| id == &device) {
            out.push(warning("camera", tlf!("Camera unavailable: {device}", device = device), SetupSection::Camera, "capture.camera".into(), None));
        }
    }
    if settings.auto_sequence
        && let Some(seq_id) = settings.target_sequence
    {
        let timeline = app.session.project.sequence(filmcraft_project::ItemId(seq_id));
        match timeline {
            None => out.push(warning(
                "destination",
                tlf!("Destination timeline #{id} is missing.", id = seq_id),
                SetupSection::Timeline,
                "capture.target.sequence".into(),
                None,
            )),
            Some(seq) if seq.video_tracks.is_empty() => {
                out.push(warning(
                    "destination",
                    tlf!("Destination timeline #{id} has no video track.", id = seq_id),
                    SetupSection::Timeline,
                    "capture.target.sequence".into(),
                    None,
                ));
            }
            Some(seq) if settings.target_track.is_some_and(|id| !seq.video_tracks.iter().any(|t| t.id.0 == id)) => {
                out.push(warning(
                    "destination",
                    tlf!("Destination track #{track} is not in timeline #{id}.", track = settings.target_track.unwrap_or(0), id = seq_id),
                    SetupSection::Timeline,
                    "capture.target.clearTrack".into(),
                    None,
                ));
            }
            _ => {}
        }
    }
    out
}

fn active_scene_selector(app: &mut FilmcraftApp, ui: &mut Ui) {
    let scenes = app.session.capture.scenes();
    let active_id = app.session.capture.active_scene_id();
    let entries: Vec<_> = scenes.iter().map(|scene| Entry::new(scene.id, scene.name.clone())).collect();
    Text::new(tl!("Active scene")).shade(Shade::Muted).show(ui);
    if let Some(pick) = Select::new(tl!("Active scene"), Bind::given(active_id), &entries)
        .enabled(scenes.len() > 1)
        .automation_key("capture.scene.active")
        .show(ui)
        .value()
        .copied()
        && pick != active_id
    {
        run(app, "capture.scene.activate", json!({"scene": pick}));
    }
}

fn recording_panel(app: &mut FilmcraftApp, ui: &mut Ui) {
    Text::new(tl!("Recording")).role(TypeRole::Heading).show(ui);
    Text::new(tl!("Recording in progress: settings are locked until the take stops.")).shade(Shade::Muted).automation_key("capture.lockedHint").show(ui);
    Text::new(tl!("Pause, Mark or Stop from the transport bar; switch scenes here or from the Scenes list."))
        .shade(Shade::Muted)
        .automation_key("capture.recordingHint")
        .show(ui);
    Divider::horizontal().show(ui);
    active_scene_selector(app, ui);
}

fn session_summary(app: &mut FilmcraftApp, ui: &mut Ui, status: &Value, settings: &filmcraft_engine::capture::Settings, levels: &Value) {
    let recording = status["recording"].as_bool().unwrap_or(false);
    let phase = status["phase"].as_str().unwrap_or("idle");
    let countdown = status["countdown"].as_u64().unwrap_or(0) as u32;
    let codec = match settings.codec.as_str() {
        "h264" => "H.264",
        "hevc" => "HEVC",
        "mjpeg" => "MJPEG",
        _ => "Auto",
    };
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        if !recording {
            active_scene_selector(app, ui);
        }
        let destination = if !settings.auto_sequence {
            tl!("Import only").to_string()
        } else if let Some(seq) = settings.target_sequence {
            app.session.project.item(filmcraft_project::ItemId(seq)).map(|item| item.name.clone()).unwrap_or_else(|| tlf!("Timeline #{id}", id = seq))
        } else {
            tl!("New timeline").to_string()
        };
        Text::new(tlf!(
            "{width}×{height} · {fps} fps · {codec} → {destination}",
            width = settings.width,
            height = settings.height,
            fps = settings.fps,
            codec = codec,
            destination = destination,
        ))
        .shade(Shade::Muted)
        .automation_key("capture.destination")
        .show(ui);
        if recording && phase == "countdown" {
            Text::new(tlf!("Capture starts in {seconds} s", seconds = countdown)).tone(Tone::Warn).automation_key("capture.countdown").show(ui);
        }
    });
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        compact_meter(ui, tl!("Mic"), pk_for_source("microphone", levels));
        compact_meter(ui, tl!("System"), pk_for_source("system", levels));
        if recording && phase != "countdown" {
            let dropped = status["droppedFrames"].as_u64().unwrap_or(0);
            let overload = status["overload"].as_bool().unwrap_or(false);
            let frame_ms = status["frameMs"].as_f64().unwrap_or(0.0);
            let pipeline = match status["pipeline"].as_str().unwrap_or("cpu") {
                "gpu" => tl!("GPU"),
                _ => tl!("CPU"),
            };
            Text::new(tlf!("{pipeline} · {ms} ms/frame", pipeline = pipeline, ms = format!("{:.1}", frame_ms)))
                .shade(Shade::Muted)
                .automation_key("capture.pipeline")
                .show(ui);
            if dropped > 0 || overload {
                let message = if dropped > 0 {
                    tlf!("Overload · {frames} dropped frame(s)", frames = dropped)
                } else {
                    tl!("Overload: frame time above budget").to_string()
                };
                Text::new(message).tone(Tone::Bad).automation_key("capture.overload").show(ui);
            }
            if let Some(reason) = status["pipelineReason"].as_str().filter(|s| !s.is_empty()) {
                Text::new(tlf!("Pipeline fallback: {reason}", reason = reason)).tone(Tone::Warn).automation_key("capture.pipelineReason").show(ui);
            }
            if let Some(reason) = status["sceneReason"].as_str().filter(|s| !s.is_empty()) {
                Text::new(tlf!("Scene reason: {reason}", reason = reason)).shade(Shade::Muted).automation_key("capture.sceneReason").show(ui);
            }
        }
    });
    if !recording {
        let warnings = capture_preflight_warnings(app, status, settings);
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            Text::new(tl!("Preflight")).shade(Shade::Muted).show(ui);
            if warnings.is_empty() {
                Text::new(tl!("Ready to record")).tone(Tone::Good).automation_key("capture.preflight.ready").show(ui);
            } else {
                Text::new(tlf!("{count} check(s) need attention", count = warnings.len())).tone(Tone::Warn).automation_key("capture.preflight.count").show(ui);
                for warning in &warnings {
                    let clicked = Link::new(tlf!("Warning: {message}", message = warning.message))
                        .wrap(Wrap::Wrap)
                        .tone(Tone::Warn)
                        .tooltip(tl!("Open the setting to fix this warning"))
                        .automation_key(format!("capture.preflight.{}", warning.code))
                        .show(ui)
                        .clicked();
                    if clicked {
                        INSPECTOR_TAB.with(|c| *c.borrow_mut() = InspectorTab::Setup);
                        SETUP_GROUP.with(|c| *c.borrow_mut() = warning.section.group());
                        open_setup_section(app, warning.section);
                        if let Some(layer) = warning.layer {
                            SCENE_UI.with(|c| c.borrow_mut().selected_layer = Some(layer));
                        }
                        queue_scroll(ui, warning.section.key());
                        queue_focus(ui, warning.focus.clone());
                    }
                }
            }
        });
    }
}

fn transport_bar(app: &mut FilmcraftApp, ui: &mut Ui, status: &Value) {
    let recording = status["recording"].as_bool().unwrap_or(false);
    let phase = status["phase"].as_str().unwrap_or("idle");
    let paused = status["paused"].as_bool().unwrap_or(false);
    let frames = status["frames"].as_u64().unwrap_or(0);
    let fps = status["fps"].as_u64().unwrap_or(15) as u32;
    let elapsed_seconds = status["elapsedSeconds"].as_f64().unwrap_or_else(|| frames as f64 / f64::from(fps.max(1)));
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        if !recording {
            if Button::new(tl!("Start recording")).variant(craft::theme::Variant::PRIMARY).automation_key("capture.start").show(ui).clicked() {
                run(app, "capture.start", json!({}));
            }
        } else if phase == "countdown" {
            if Button::new(tl!("Cancel")).variant(craft::theme::Variant::DANGER).automation_key("capture.cancel").show(ui).clicked() {
                let _ = run(app, "capture.stop", json!({"discard": true}));
            }
        } else {
            if paused {
                if Button::new(tl!("Resume")).variant(craft::theme::Variant::PRIMARY).automation_key("capture.resume").show(ui).clicked() {
                    run(app, "capture.resume", json!({}));
                }
            } else if Button::new(tl!("Pause")).automation_key("capture.pause").show(ui).clicked() {
                run(app, "capture.pause", json!({}));
            }
            if Button::new(tl!("Stop")).variant(craft::theme::Variant::DANGER).automation_key("capture.stop").show(ui).clicked()
                && let Some(v) = run(app, "capture.stop", json!({}))
            {
                let frames = v["frames"].as_u64().unwrap_or(0);
                let secs = v["duration"].as_i64().unwrap_or(0) as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
                app.ui.status = tlf!("Capture saved: {seconds} s, {frames} frames", seconds = format!("{:.1}", secs), frames = frames);
                INSPECTOR_TAB.with(|c| *c.borrow_mut() = InspectorTab::Take);
            }
            if Button::new(tl!("Discard")).variant(craft::theme::Variant::GHOST).automation_key("capture.discard").show(ui).clicked() {
                let _ = run(app, "capture.stop", json!({"discard": true}));
            }
            if Button::new(tl!("Mark")).enabled(!paused).automation_key("capture.marker").show(ui).clicked() {
                let _ = run(app, "capture.marker", json!({}));
            }
            let marks = status["markers"].as_u64().unwrap_or(0);
            if marks > 0 {
                Text::new(tlf!("{count} marks", count = marks)).shade(Shade::Muted).automation_key("capture.markerCount").show(ui);
            }
        }
        if recording && phase != "countdown" {
            let tone = if paused { Tone::Warn } else { Tone::Bad };
            Text::new(timer_from_seconds(elapsed_seconds)).role(TypeRole::Heading).tone(tone).automation_key("capture.elapsed").show(ui);
        }
    });
}

fn setup_inspector(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool, levels: &Value) {
    capture_section(app, ui, SetupSection::Source, tl!("Source & region").to_string(), |app, ui| {
        source_region_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Output, tl!("Output").to_string(), |app, ui| {
        output_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Audio, tl!("Audio").to_string(), |app, ui| {
        audio_section(app, ui, recording, levels);
    });
    capture_section(app, ui, SetupSection::Camera, tl!("Camera").to_string(), |app, ui| {
        camera_panel(app, ui);
    });
    capture_section(app, ui, SetupSection::Timeline, tl!("Timeline placement").to_string(), |app, ui| {
        timeline_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Layer, tl!("Layer").to_string(), |app, ui| {
        layer_section(app, ui, recording);
    });
    capture_section(app, ui, SetupSection::CursorEffects, tl!("Cursor effects").to_string(), |app, ui| {
        cursor_settings_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Encoding, tl!("Encoding").to_string(), |app, ui| {
        encoding_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Assist, tl!("Assisted edit").to_string(), |app, ui| {
        assist_section(app, ui, settings, recording);
    });
    capture_section(app, ui, SetupSection::Shortcuts, tl!("Recording shortcuts").to_string(), |app, ui| {
        shortcuts_panel(app, ui);
    });
    capture_section(app, ui, SetupSection::Presets, tl!("Capture presets").to_string(), |app, ui| {
        preset_section(app, ui, recording);
    });
}

fn source_region_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    Text::new(tl!("Capture source")).shade(Shade::Muted).show(ui);
    let all_sources = app.session.capture.sources();
    let has_real = all_sources.iter().any(|s| s.kind != "test");
    let sources: Vec<_> = all_sources.into_iter().filter(|s| !has_real || s.kind != "test").collect();
    let effective_source = if settings.source.is_empty() {
        sources.iter().find(|s| s.kind == "screen").map(|s| s.id.clone()).unwrap_or_else(|| "synthetic".into())
    } else {
        settings.source.clone()
    };
    let entries: Vec<_> = sources.iter().map(|s| Entry::new(s.id.clone(), format!("{} — {}", s.name, s.detail))).collect();
    let listed = sources.iter().any(|s| s.id == effective_source);
    let placeholder = if listed { tl!("Select a source").to_string() } else { tlf!("Source not available: {source}", source = effective_source) };
    let focus = take_focus(ui, "capture.source");
    let mut select = Select::new(tl!("Capture source"), Bind::given(effective_source.clone()), &entries)
        .placeholder(placeholder)
        .sizing(Sizing::FillWidth)
        .enabled(!recording)
        .automation_key("capture.source");
    if focus {
        select = select.request_focus(FocusRequest::Take);
    }
    let out = select.show(ui);
    if focus {
        out.response.scroll_to_me(Some(egui::Align::Center));
    }
    if let Some(pick) = out.value().cloned()
        && pick != effective_source
    {
        run(app, "capture.settings", json!({"source": pick}));
    }
    Divider::horizontal().show(ui);
    Text::new(tl!("Region")).shade(Shade::Muted).show(ui);
    Row::new().show(ui, |ui, _| {
        let selecting = PREVIEW.with(|c| c.borrow().selecting);
        let label = if selecting { tl!("Cancel region") } else { tl!("Select region") };
        if Button::new(label)
            .variant(if selecting { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
            .enabled(!recording)
            .automation_key("capture.region")
            .show(ui)
            .clicked()
        {
            PREVIEW.with(|c| {
                let mut p = c.borrow_mut();
                p.selecting = !p.selecting;
                p.drag_start = None;
                p.drag_now = None;
            });
        }
        if Button::new(tl!("Full screen")).enabled(!recording && settings.region.is_some()).automation_key("capture.region.reset").show(ui).clicked() {
            run(app, "capture.settings", json!({"region": null}));
            PREVIEW.with(|c| c.borrow_mut().selecting = false);
        }
    });
}

fn output_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    Text::new(tl!("Resolution")).shade(Shade::Muted).show(ui);
    Row::new().show(ui, |ui, _| {
        for (label, w, h, key) in [
            ("720p", 1280u32, 720u32, "capture.settings.720"),
            ("1080p", 1920u32, 1080u32, "capture.settings.1080"),
            ("4K", 3840u32, 2160u32, "capture.settings.2160"),
        ] {
            let selected = settings.width == w && settings.height == h;
            if Button::new(label)
                .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .enabled(!recording)
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                run(app, "capture.settings", json!({"width": w, "height": h}));
            }
        }
    });
    Text::new(tl!("Frame rate")).shade(Shade::Muted).show(ui);
    Row::new().show(ui, |ui, _| {
        for (label, rate, key) in
            [("15 fps", 15u32, "capture.settings.fps15"), ("30 fps", 30u32, "capture.settings.fps30"), ("60 fps", 60u32, "capture.settings.fps60")]
        {
            let selected = settings.fps == rate;
            if Button::new(label)
                .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .enabled(!recording)
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                run(app, "capture.settings", json!({"fps": rate}));
            }
        }
    });
    Text::new(tl!("Countdown")).shade(Shade::Muted).show(ui);
    Row::new().show(ui, |ui, _| {
        for (label, secs, key) in
            [("Off", 0u32, "capture.settings.countdown0"), ("3 s", 3u32, "capture.settings.countdown3"), ("5 s", 5u32, "capture.settings.countdown5")]
        {
            let selected = settings.countdown_seconds == secs;
            if Button::new(label)
                .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .enabled(!recording)
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                run(app, "capture.settings", json!({"countdownSeconds": secs}));
            }
        }
    });
}

fn timeline_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    let mut auto = settings.auto_sequence;
    let changed = Checkbox::new(Bind::bound(&mut auto))
        .label(tl!("Add the recording to a timeline automatically"))
        .enabled(!recording)
        .automation_key("capture.settings.autoSequence")
        .show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"autoSequence": auto}));
    }
    if settings.auto_sequence {
        destination_panel(app, ui, recording);
    }
}

fn preset_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    if PRESET_UI.with(|c| c.borrow().name.is_empty()) {
        PRESET_UI.with(|c| c.borrow_mut().name = "Preset 1".to_string());
    }
    let name = PRESET_UI.with(|c| c.borrow().name.clone());
    if let Some(value) = text_input(ui, tl!("Preset name"), "capture.preset.name".into(), &name, !recording) {
        PRESET_UI.with(|c| c.borrow_mut().name = value);
    }
    let presets = run(app, "capture.presets", json!({})).and_then(|v| v.get("presets").cloned()).unwrap_or_else(|| json!([]));
    let list = presets.as_array().cloned().unwrap_or_default();
    let selected = PRESET_UI.with(|c| c.borrow().selected).filter(|id| list.iter().any(|p| p["id"].as_u64() == Some(*id)));
    let entries: Vec<_> = list.iter().filter_map(|p| Some(Entry::new(p["id"].as_u64()?, p["name"].as_str()?.to_string()))).collect();
    let placeholder = if entries.is_empty() { tl!("No saved preset").to_string() } else { tl!("Choose a preset").to_string() };
    if let Some(pick) = Select::new(tl!("Capture preset"), Bind::given(selected.unwrap_or(0)), &entries)
        .placeholder(placeholder)
        .sizing(Sizing::FillWidth)
        .automation_key("capture.presets")
        .show(ui)
        .value()
        .copied()
        && Some(pick) != selected
    {
        PRESET_UI.with(|c| c.borrow_mut().selected = Some(pick));
    }
    let selected = PRESET_UI.with(|c| c.borrow().selected).filter(|id| list.iter().any(|p| p["id"].as_u64() == Some(*id)));
    Row::new().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Save preset")).enabled(!recording).automation_key("capture.preset.save").show(ui).clicked() {
            let name = PRESET_UI.with(|c| c.borrow().name.clone());
            if let Some(v) = run(app, "capture.preset.save", json!({"name": name})) {
                let id = v["preset"]["id"].as_u64();
                PRESET_UI.with(|c| {
                    let mut st = c.borrow_mut();
                    st.selected = id;
                    st.name = "Preset 1".to_string();
                });
            }
        }
        if Button::new(tl!("Apply preset")).enabled(selected.is_some() && !recording).automation_key("capture.preset.apply").show(ui).clicked()
            && let Some(id) = selected
        {
            let _ = run(app, "capture.preset.apply", json!({"id": id}));
        }
        if Button::new(tl!("Remove preset")).enabled(selected.is_some() && !recording).automation_key("capture.preset.remove").show(ui).clicked()
            && let Some(id) = selected
        {
            let _ = run(app, "capture.preset.remove", json!({"id": id}));
            PRESET_UI.with(|c| c.borrow_mut().selected = None);
        }
    });
}

fn take_clip_ui(app: &FilmcraftApp) -> Option<filmcraft_project::ClipId> {
    let seq = app.session.state.active_sequence.and_then(|id| app.session.project.sequence(id))?;
    if let Some(&clip) = app.session.state.selection.first()
        && seq.find_item(clip).is_some()
    {
        return Some(clip);
    }
    if let Some(clip) = app.session.capture.last.as_ref().and_then(|t| t.clip).map(filmcraft_project::ClipId)
        && seq.find_item(clip).is_some()
    {
        return Some(clip);
    }
    seq.video_tracks.iter().flat_map(|t| &t.items).find(|it| it.effect("cursor_effects").is_some()).map(|it| it.id)
}

fn overlay_params(e: &filmcraft_project::EffectInstance) -> [f32; 4] {
    [
        e.f64_at("x", filmcraft_time::Tick::ZERO) as f32,
        e.f64_at("y", filmcraft_time::Tick::ZERO) as f32,
        e.f64_at("width", filmcraft_time::Tick::ZERO) as f32,
        e.f64_at("height", filmcraft_time::Tick::ZERO) as f32,
    ]
}

fn take_preview(app: &FilmcraftApp, ui: &mut Ui, clip: filmcraft_project::ClipId, local_ticks: i64) -> Rect {
    let key = (app.session.revision, clip.0, local_ticks, 480, 270);
    if TAKE_UI.with(|c| c.borrow().preview_key != Some(key)) {
        let result = filmcraft_engine::capture::preview_take_rgba8(&app.session, clip, filmcraft_time::Tick(local_ticks), 480, 270);
        let ctx = ui.ctx().clone();
        TAKE_UI.with(|c| {
            let mut st = c.borrow_mut();
            match result {
                Ok((w, h, rgba)) => {
                    let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    match st.preview.as_mut() {
                        Some(tex) => tex.set(image, TextureOptions::LINEAR),
                        None => st.preview = Some(ctx.load_texture("capture-take-preview", image, TextureOptions::LINEAR)),
                    }
                    st.preview_size = [w as usize, h as usize];
                    st.preview_failed = None;
                }
                Err(error) => {
                    st.preview_failed = Some(error.to_string());
                    st.preview = None;
                    st.preview_size = [0, 0];
                }
            }
            st.preview_key = Some(key);
        });
    }
    let (texture, size, failed) = TAKE_UI.with(|c| {
        let st = c.borrow();
        (st.preview.clone(), st.preview_size, st.preview_failed.clone())
    });
    let width = ui.available_width().max(120.0);
    let aspect = if size[0] > 0 && size[1] > 0 { size[0] as f32 / size[1] as f32 } else { 16.0 / 9.0 };
    let height = (width / aspect).clamp(60.0, 180.0);
    let (alloc, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let painter = ui.painter_at(alloc);
    painter.rect_filled(alloc, 3.0, egui_color(tokens.color.surface.sunken));
    let image_size = vec2(width.min(height * aspect), (width.min(height * aspect)) / aspect);
    let image_rect = Rect::from_center_size(alloc.center(), image_size);
    if let Some(tex) = texture {
        painter.image(tex.id(), image_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else if let Some(err) = failed {
        painter.text(image_rect.center(), egui::Align2::CENTER_CENTER, err, egui::FontId::proportional(11.0), egui_color(tokens.color.text.muted));
    } else {
        painter.text(
            image_rect.center(),
            egui::Align2::CENTER_CENTER,
            tl!("Preparing the preview…"),
            egui::FontId::proportional(11.0),
            egui_color(tokens.color.text.muted),
        );
    }
    crate::automation::access_region(ui, "capture.take.preview", image_rect, tl!("Take preview"));
    image_rect
}

fn take_filmstrip(
    app: &mut FilmcraftApp,
    ui: &mut Ui,
    clip: filmcraft_project::ClipId,
    item: filmcraft_project::ItemId,
    start: i64,
    duration: i64,
    local_ticks: i64,
) -> Option<i64> {
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
    crate::automation::access_region(ui, "capture.take.filmstrip", rect, tl!("Take filmstrip"));
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let bg = egui_color(tokens.color.surface.sunken);
    let border = egui_color(tokens.color.line.frame);
    let accent = egui_color(tokens.color.accent.solid);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, bg);
    let slots = 8usize;
    let slot_w = (rect.width() / slots as f32).max(1.0);
    let item_state =
        app.session.project.sequence(app.session.state.active_sequence?).and_then(|seq| seq.find_item(clip)).map(|(_, it)| (it.source_in, it.speed));
    let (source_in, speed) = item_state.unwrap_or((filmcraft_time::Tick::ZERO, 1.0));
    let mut seek = None;
    for i in 0..slots {
        let local = if slots > 1 { duration * i as i64 / (slots - 1) as i64 } else { 0 };
        let media_time = if (speed - 1.0).abs() < 1e-9 {
            filmcraft_time::Tick(source_in.0 + local)
        } else {
            filmcraft_time::Tick(source_in.0 + (local as f64 * speed).round() as i64)
        };
        let thumb = app.thumbnail(ui.ctx(), item, media_time, 64);
        let slot = Rect::from_min_max(pos2(rect.min.x + i as f32 * slot_w, rect.min.y), pos2(rect.min.x + (i + 1) as f32 * slot_w, rect.max.y));
        let inner = slot.shrink(1.0);
        if let Some((id, size)) = thumb {
            let aspect = (size.x / size.y.max(1.0)).max(0.1);
            let fit_w = inner.height() * aspect;
            let (w, h) = if fit_w <= inner.width() { (fit_w, inner.height()) } else { (inner.width(), inner.width() / aspect) };
            let pic = Rect::from_center_size(inner.center(), vec2(w, h));
            painter.image(id, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        let active = (local - local_ticks).abs() <= duration / (slots as i64 * 2).max(1);
        painter.rect_stroke(inner, 2.0, egui::Stroke::new(if active { 2.0 } else { 1.0 }, if active { accent } else { border }), egui::StrokeKind::Inside);
        let id = ui.make_persistent_id(("capture-take-frame", clip.0, i));
        let resp = ui.interact(inner, id, Sense::click());
        crate::automation::access_widget(&resp, &format!("capture.take.frame.{i}"), &tlf!("Take frame {index}", index = i + 1));
        if resp.clicked() {
            seek = Some(start + local);
        }
    }
    if duration > 0 {
        let x = rect.min.x + (local_ticks.clamp(0, duration) as f32 / duration as f32) * rect.width();
        painter.line_segment([pos2(x, rect.min.y), pos2(x, rect.max.y)], egui::Stroke::new(1.5, Color32::WHITE));
        painter.add(egui::Shape::convex_polygon(
            vec![pos2(x - 4.0, rect.min.y), pos2(x + 4.0, rect.min.y), pos2(x, rect.min.y + 6.0)],
            Color32::WHITE,
            egui::Stroke::NONE,
        ));
    }
    seek
}

fn take_overlay_controls(
    ui: &mut Ui,
    clip: filmcraft_project::ClipId,
    overlays: &[(usize, filmcraft_project::EffectInstance)],
    recording: bool,
) -> Option<(&'static str, Value)> {
    let mut pending: Option<(&'static str, Value)> = None;
    Row::new().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Add privacy blur")).enabled(!recording).automation_key("capture.overlay.add.privacy").show(ui).clicked() {
            pending = Some(("capture.overlay.add", json!({"clip": clip.0, "kind": "privacy"})));
        }
        if Button::new(tl!("Add spotlight")).enabled(!recording).automation_key("capture.overlay.add.spotlight").show(ui).clicked() {
            pending = Some(("capture.overlay.add", json!({"clip": clip.0, "kind": "spotlight"})));
        }
        if Button::new(tl!("Rounded frame")).enabled(!recording).automation_key("capture.frame.add").show(ui).clicked() {
            pending = Some(("effects.apply", json!({"clips": [clip.0], "effect": "capture_frame"})));
        }
    });
    if overlays.is_empty() {
        Text::new(tl!("No privacy blur or spotlight overlay on this take.")).shade(Shade::Muted).show(ui);
        return pending;
    }
    let selected = TAKE_UI.with(|c| c.borrow().selected_overlay).filter(|idx| overlays.iter().any(|(i, _)| i == idx));
    let selected = selected.or_else(|| overlays.first().map(|(i, _)| *i));
    TAKE_UI.with(|c| c.borrow_mut().selected_overlay = selected);
    for (idx, effect) in overlays {
        let label =
            if effect.effect == "capture_privacy" { tlf!("Privacy blur #{index}", index = idx + 1) } else { tlf!("Spotlight #{index}", index = idx + 1) };
        if Button::new(label)
            .variant(if selected == Some(*idx) { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
            .automation_key(format!("capture.overlay.item.{idx}"))
            .show(ui)
            .clicked()
        {
            TAKE_UI.with(|c| c.borrow_mut().selected_overlay = Some(*idx));
        }
    }
    if let Some(idx) = selected
        && let Some((_, effect)) = overlays.iter().find(|(i, _)| *i == idx)
    {
        let params = overlay_params(effect);
        Row::new().wrap(true).show(ui, |ui, _| {
            for (key, value, label) in
                [("x", params[0], tl!("X")), ("y", params[1], tl!("Y")), ("width", params[2], tl!("Width")), ("height", params[3], tl!("Height"))]
            {
                if let Some(v) = number_input(ui, label, format!("capture.overlay.{key}"), value, 100.0, !recording) {
                    pending = Some(("capture.overlay.set", json!({"clip": clip.0, "effect": idx, key: v})));
                }
            }
        });
        if effect.effect == "capture_privacy" {
            let mosaic = matches!(effect.param("style").map(|p| &p.value), Some(filmcraft_project::ParamValue::Choice(1)));
            if Button::new(if mosaic { tl!("Privacy style: Mosaic") } else { tl!("Privacy style: Blur") })
                .enabled(!recording)
                .automation_key("capture.overlay.style")
                .show(ui)
                .clicked()
            {
                pending = Some(("capture.overlay.set", json!({"clip": clip.0, "effect": idx, "style": if mosaic { 0 } else { 1 }})));
            }
            let strength = effect.f64_at("strength", filmcraft_time::Tick::ZERO) as f32;
            if let Some(v) = number_input(ui, tl!("Strength"), "capture.overlay.strength".into(), strength, 1.0, !recording) {
                pending = Some(("capture.overlay.set", json!({"clip": clip.0, "effect": idx, "strength": v})));
            }
        } else {
            let dim = effect.f64_at("dim", filmcraft_time::Tick::ZERO) as f32;
            if let Some(v) = number_input(ui, tl!("Dim"), "capture.overlay.dim".into(), dim, 1.0, !recording) {
                pending = Some(("capture.overlay.set", json!({"clip": clip.0, "effect": idx, "dim": v})));
            }
        }
        if Button::new(tl!("Remove overlay")).enabled(!recording).automation_key("capture.overlay.remove").show(ui).clicked() {
            pending = Some(("capture.overlay.remove", json!({"clip": clip.0, "effect": idx})));
            TAKE_UI.with(|c| c.borrow_mut().selected_overlay = None);
        }
    }
    pending
}

fn take_annotation_controls(app: &mut FilmcraftApp, ui: &mut Ui, clip: filmcraft_project::ClipId, recording: bool) -> Option<(&'static str, Value)> {
    let list = run(app, "capture.annotation.list", json!({"clip": clip.0})).and_then(|v| v.get("annotations").cloned()).unwrap_or_else(|| json!([]));
    let items = list.as_array().cloned().unwrap_or_default();
    let mut pending = None;
    Text::new(tl!("Annotations")).shade(Shade::Muted).show(ui);
    Row::new().wrap(true).show(ui, |ui, _| {
        for (label, kind, key) in [
            (tl!("Arrow"), "arrow", "capture.annotation.add.arrow"),
            (tl!("Box"), "box", "capture.annotation.add.box"),
            (tl!("Ellipse"), "ellipse", "capture.annotation.add.ellipse"),
            (tl!("Text"), "text", "capture.annotation.add.text"),
            (tl!("Step"), "step", "capture.annotation.add.step"),
        ] {
            if Button::new(label).enabled(!recording).automation_key(key).show(ui).clicked() {
                pending = Some(("capture.annotation.add", json!({"clip": clip.0, "kind": kind})));
            }
        }
    });
    if items.is_empty() {
        Text::new(tl!("No timed annotations on this take.")).shade(Shade::Muted).show(ui);
        return pending;
    }
    let selected = TAKE_UI.with(|c| c.borrow().selected_annotation).filter(|id| items.iter().any(|a| a["id"].as_u64() == Some(*id)));
    let selected = selected.or_else(|| items.first().and_then(|a| a["id"].as_u64()));
    TAKE_UI.with(|c| c.borrow_mut().selected_annotation = selected);
    for ann in &items {
        let Some(id) = ann["id"].as_u64() else { continue };
        let kind = ann["kind"].as_str().unwrap_or("");
        let label = tlf!("#{id} · {kind}", id = id, kind = kind);
        if Button::new(label)
            .variant(if selected == Some(id) { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
            .automation_key(format!("capture.annotation.item.{id}"))
            .show(ui)
            .clicked()
        {
            TAKE_UI.with(|c| c.borrow_mut().selected_annotation = Some(id));
        }
    }
    if let Some(id) = selected
        && let Some(ann) = items.iter().find(|a| a["id"].as_u64() == Some(id))
    {
        let start = ann["start"].as_i64().unwrap_or(0) as f32 / filmcraft_time::TICKS_PER_SECOND as f32;
        let duration = ann["duration"].as_i64().unwrap_or(0) as f32 / filmcraft_time::TICKS_PER_SECOND as f32;
        Row::new().wrap(true).show(ui, |ui, _| {
            if let Some(v) = number_input(ui, tl!("Annotation start (s)"), "capture.annotation.start".into(), start, 1.0, !recording) {
                pending = Some(("capture.annotation.set", json!({"clip": clip.0, "id": id, "start": v})));
            }
            if let Some(v) = number_input(ui, tl!("Annotation duration (s)"), "capture.annotation.duration".into(), duration, 1.0, !recording) {
                pending = Some(("capture.annotation.set", json!({"clip": clip.0, "id": id, "duration": v.max(0.05)})));
            }
        });
        let text = ann["text"].as_str().unwrap_or("");
        if let Some(v) = text_input(ui, tl!("Annotation text"), "capture.annotation.text".into(), text, !recording) {
            pending = Some(("capture.annotation.set", json!({"clip": clip.0, "id": id, "text": v})));
        }
        if Button::new(tl!("Remove annotation")).enabled(!recording).automation_key("capture.annotation.remove").show(ui).clicked() {
            pending = Some(("capture.annotation.remove", json!({"clip": clip.0, "id": id})));
            TAKE_UI.with(|c| c.borrow_mut().selected_annotation = None);
        }
    }
    pending
}

fn take_tab(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let Some(clip) = take_clip_ui(app) else {
        Text::new(tl!("Take review")).role(TypeRole::Heading).show(ui);
        Text::new(tl!("Record a take or select a clip to review it here.")).shade(Shade::Muted).show(ui);
        return;
    };
    let Some(seq) = app.session.state.active_sequence.and_then(|id| app.session.project.sequence(id)) else {
        return;
    };
    let Some((_, it)) = seq.find_item(clip) else {
        return;
    };
    let item = it.item;
    let clip_start = it.start.0;
    let duration = it.duration.0.max(1);
    Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
        Text::new(tl!("Take review")).role(TypeRole::Heading).show(ui);
        Text::new(tlf!("{seconds} s", seconds = format!("{:.2}", duration as f64 / filmcraft_time::TICKS_PER_SECOND as f64)))
            .shade(Shade::Muted)
            .automation_key("capture.take.duration")
            .show(ui);
    });
    let effects = it.effects.clone();
    let overlays: Vec<(usize, filmcraft_project::EffectInstance)> =
        effects.into_iter().enumerate().filter(|(_, e)| matches!(e.effect.as_str(), "capture_privacy" | "capture_spotlight")).collect();
    let current_key = (clip.0, duration);
    if TAKE_UI.with(|c| c.borrow().synced != Some(current_key)) {
        TAKE_UI.with(|c| {
            let mut st = c.borrow_mut();
            st.synced = Some(current_key);
            st.trim_in = 0.0;
            st.trim_out = (duration as f64 / filmcraft_time::TICKS_PER_SECOND as f64) as f32;
        });
    }
    let local_ticks = (app.session.playhead().0 - clip_start).clamp(0, duration);
    let mut pending: Option<(&'static str, Value)> = None;

    let mut pending_playhead = take_filmstrip(app, ui, clip, item, clip_start, duration, local_ticks);
    Divider::horizontal().show(ui);

    // Preview with overlay handles
    let image_rect = take_preview(app, ui, clip, local_ticks);
    let selected = TAKE_UI.with(|c| c.borrow().selected_overlay).filter(|idx| overlays.iter().any(|(i, _)| i == idx));
    let selected = selected.or_else(|| overlays.first().map(|(i, _)| *i));
    TAKE_UI.with(|c| c.borrow_mut().selected_overlay = selected);
    for (idx, effect) in &overlays {
        let base =
            TAKE_UI.with(|c| c.borrow().drag.clone()).filter(|d| d.clip == clip.0 && d.effect == *idx).map_or_else(|| overlay_params(effect), |d| d.current);
        let box_rect = Rect::from_min_max(
            pos2(image_rect.min.x + base[0] * image_rect.width(), image_rect.min.y + base[1] * image_rect.height()),
            pos2(image_rect.min.x + (base[0] + base[2]) * image_rect.width(), image_rect.min.y + (base[1] + base[3]) * image_rect.height()),
        );
        let is_selected = selected == Some(*idx);
        let env = Env::of(ui);
        let tokens = env.tokens.tokens();
        let outline = if is_selected { egui_color(tokens.color.accent.solid) } else { egui_color(tokens.color.line.frame) };
        let painter = ui.painter_at(image_rect.expand(8.0));
        painter.rect_stroke(box_rect, 2.0, egui::Stroke::new(if is_selected { 2.0 } else { 1.0 }, outline), egui::StrokeKind::Inside);
        if is_selected {
            let handle = Rect::from_center_size(box_rect.right_bottom(), vec2(10.0, 10.0));
            painter.rect_filled(handle, 2.0, outline);
            painter.rect_stroke(handle, 2.0, egui::Stroke::new(1.0, Color32::BLACK), egui::StrokeKind::Inside);
            let id = ui.make_persistent_id(("capture-overlay-box", clip.0, *idx));
            let resp = ui.interact(box_rect.expand(20.0), id, Sense::click_and_drag());
            let br = box_rect.right_bottom();
            if resp.drag_started()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let resizing = (p.x - br.x).abs() <= 14.0 && (p.y - br.y).abs() <= 14.0;
                let box0 = overlay_params(effect);
                TAKE_UI.with(|c| {
                    c.borrow_mut().drag = Some(OverlayDrag { clip: clip.0, effect: *idx, start: p, box0, current: box0, resizing });
                });
            }
            if resp.dragged()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let drag = TAKE_UI.with(|c| c.borrow().drag.clone());
                if let Some(drag) = drag
                    && drag.clip == clip.0
                    && drag.effect == *idx
                {
                    let dx = (p.x - drag.start.x) / image_rect.width().max(1.0);
                    let dy = (p.y - drag.start.y) / image_rect.height().max(1.0);
                    let mut cur = drag.box0;
                    if drag.resizing {
                        cur[2] = (drag.box0[2] + dx).clamp(0.02, 1.0 - drag.box0[0]);
                        cur[3] = (drag.box0[3] + dy).clamp(0.02, 1.0 - drag.box0[1]);
                    } else {
                        cur[0] = (drag.box0[0] + dx).clamp(0.0, 1.0 - drag.box0[2]);
                        cur[1] = (drag.box0[1] + dy).clamp(0.0, 1.0 - drag.box0[3]);
                    }
                    TAKE_UI.with(|c| {
                        if let Some(state) = c.borrow_mut().drag.as_mut() {
                            state.current = cur;
                        }
                    });
                }
            }
            if resp.drag_stopped() {
                let drag = TAKE_UI.with(|c| c.borrow_mut().drag.take());
                if let Some(drag) = drag
                    && drag.clip == clip.0
                    && drag.effect == *idx
                {
                    let b = drag.current;
                    pending = Some(("capture.overlay.set", json!({"clip": clip.0, "effect": idx, "x": b[0], "y": b[1], "width": b[2], "height": b[3]})));
                }
            }
        }
        crate::automation::access_region(
            ui,
            &format!("capture.overlay.box.{idx}"),
            box_rect.expand(4.0),
            if effect.effect == "capture_privacy" { tl!("Privacy region") } else { tl!("Spotlight region") },
        );
    }

    Divider::horizontal().show(ui);
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Apply trim"))
            .variant(craft::theme::Variant::PRIMARY)
            .enabled(!recording)
            .automation_key("capture.take.trim.apply")
            .show(ui)
            .clicked()
        {
            let (a, b) = TAKE_UI.with(|c| (c.borrow().trim_in, c.borrow().trim_out));
            pending = Some(("capture.take.trim", json!({"clip": clip.0, "inSeconds": a, "outSeconds": b, "ripple": true})));
        }
        if Button::new(tl!("Export GIF")).automation_key("capture.exportGif").show(ui).clicked() {
            pending = Some(("capture.exportGif", json!({"clip": clip.0})));
        }
        if Button::new(tl!("Save thumbnail")).automation_key("capture.thumbnail").show(ui).clicked() {
            pending = Some(("capture.thumbnail", json!({"clip": clip.0})));
        }
        if Button::new(tl!("Set poster thumbnail")).automation_key("capture.thumbnail.setPoster").show(ui).clicked() {
            pending = Some(("capture.thumbnail", json!({"clip": clip.0, "setAsPoster": true})));
        }
    });
    Divider::horizontal().show(ui);
    egui::ScrollArea::vertical().id_salt("capture.take").auto_shrink([false, false]).show(ui, |ui| {
        review_section(app, ui, "capture.review.section.trim", tl!("Trim & take").to_string(), true, |_app, ui| {
            let trim_in = TAKE_UI.with(|c| c.borrow().trim_in);
            let trim_out = TAKE_UI.with(|c| c.borrow().trim_out);
            if let Some(v) = number_input(ui, tl!("Trim in (s)"), "capture.take.in".into(), trim_in, 1.0, !recording) {
                TAKE_UI.with(|c| c.borrow_mut().trim_in = v.max(0.0));
            }
            if let Some(v) = number_input(ui, tl!("Trim out (s)"), "capture.take.out".into(), trim_out, 1.0, !recording) {
                TAKE_UI.with(|c| c.borrow_mut().trim_out = v.max(0.0));
            }
            if Button::new(tl!("Reset trim fields")).automation_key("capture.take.trim.reset").show(ui).clicked() {
                TAKE_UI.with(|c| {
                    let mut st = c.borrow_mut();
                    st.trim_in = 0.0;
                    st.trim_out = (duration as f64 / filmcraft_time::TICKS_PER_SECOND as f64) as f32;
                });
            }
        });
        review_section(app, ui, "capture.review.section.overlays", tl!("Overlays & annotations").to_string(), true, |app, ui| {
            Text::new(tl!("Overlays")).shade(Shade::Muted).show(ui);
            if let Some(cmd) = take_overlay_controls(ui, clip, &overlays, recording) {
                pending = Some(cmd);
            }
            Divider::horizontal().show(ui);
            if let Some(cmd) = take_annotation_controls(app, ui, clip, recording) {
                pending = Some(cmd);
            }
        });
        review_section(app, ui, "capture.review.section.layout", tl!("Layout templates").to_string(), false, |app, ui| {
            take_layout_section(app, ui, recording);
        });
        review_section(app, ui, "capture.review.section.audio", tl!("Retouch audio").to_string(), false, |_app, ui| {
            Row::new().wrap(true).show(ui, |ui, _| {
                if Button::new(tl!("Reduce noise")).enabled(!recording).automation_key("capture.audio.denoise").show(ui).clicked() {
                    pending = Some(("capture.audio.cleanup", json!({"clip": clip.0, "denoise": 40})));
                }
                if Button::new(tl!("Normalize levels")).enabled(!recording).automation_key("capture.audio.normalize").show(ui).clicked() {
                    pending = Some(("capture.audio.cleanup", json!({"clip": clip.0, "normalize": true})));
                }
                if Button::new(tl!("Duck music under capture")).enabled(!recording).automation_key("capture.audio.duckMusic").show(ui).clicked() {
                    pending = Some(("capture.audio.duckMusic", json!({"clip": clip.0})));
                }
            });
        });
        Text::new(tl!("All edits are undoable and render the same in the monitor and exports.")).shade(Shade::Muted).show(ui);
    });

    if let Some(playhead) = pending_playhead.take() {
        let _ = run(app, "playhead.set", json!({"time": playhead}));
        let _ = run(app, "timeline.select", json!({"clips": [clip.0]}));
    }
    if let Some((cmd, params)) = pending {
        let _ = run(app, cmd, params);
    }
}

fn review_section(app: &mut FilmcraftApp, ui: &mut Ui, key: &str, title: String, default_open: bool, body: impl FnOnce(&mut FilmcraftApp, &mut Ui)) {
    let mut open = capture_section_open(app, key, default_open);
    let mut body = Some(body);
    Section::new(title).automation_key(key).open(Bind::bound(&mut open)).show(ui, |ui, _| {
        if let Some(body) = body.take() {
            body(app, ui);
        }
    });
    sync_capture_section(app, key, open, default_open);
}

fn take_layout_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let list = run(app, "capture.layouts", json!({})).and_then(|v| v.get("layouts").cloned()).unwrap_or_else(|| json!([]));
    let items = list.as_array().cloned().unwrap_or_default();
    let name = LAYOUT_UI.with(|c| c.borrow().name.clone());
    if let Some(v) = text_input(ui, tl!("Layout name"), "capture.layout.name".into(), if name.is_empty() { "My layout" } else { &name }, !recording) {
        LAYOUT_UI.with(|c| c.borrow_mut().name = v);
    }
    let mut pending: Option<(&'static str, Value)> = None;
    Row::new().wrap(true).show(ui, |ui, _| {
        if Button::new(tl!("Save layout")).enabled(!recording).automation_key("capture.layout.save").show(ui).clicked() {
            let name = LAYOUT_UI.with(|c| c.borrow().name.clone());
            pending = Some(("capture.layout.save", json!({"name": if name.trim().is_empty() { "My layout".into() } else { name }})));
        }
        for layout in &items {
            let id = layout["id"].as_str().unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let label = layout["name"].as_str().unwrap_or(&id).to_string();
            if Button::new(label).size(ControlSize::Sm).enabled(!recording).automation_key(format!("capture.layout.apply.{id}")).show(ui).clicked() {
                pending = Some(("capture.layout.apply", json!({"layout": id})));
            }
            if !layout["builtIn"].as_bool().unwrap_or(false)
                && Button::new(tl!("Remove")).size(ControlSize::Sm).enabled(!recording).automation_key(format!("capture.layout.remove.{id}")).show(ui).clicked()
            {
                pending = Some(("capture.layout.remove", json!({"id": id})));
            }
        }
    });
    if let Some((cmd, params)) = pending {
        let _ = run(app, cmd, params);
    }
}

fn next_step(current: f64, steps: &[f64]) -> f64 {
    steps.iter().copied().find(|s| *s > current + 0.0005).unwrap_or(steps[0])
}

fn cursor_clip_id(app: &FilmcraftApp) -> Option<filmcraft_project::ClipId> {
    let seq = app.session.state.active_sequence.and_then(|id| app.session.project.sequence(id));
    let seq = seq?;
    let has_cursor = |clip: filmcraft_project::ClipId| seq.find_item(clip).is_some_and(|(_, it)| it.effect("cursor_effects").is_some());
    if let Some(clip) = app.session.state.selection.iter().copied().find(|c| has_cursor(*c)) {
        return Some(clip);
    }
    if let Some(clip) = app.session.capture.last.as_ref().and_then(|t| t.clip).map(filmcraft_project::ClipId)
        && has_cursor(clip)
    {
        return Some(clip);
    }
    seq.video_tracks.iter().flat_map(|t| &t.items).find(|it| it.effect("cursor_effects").is_some()).map(|it| it.id)
}

fn cursor_tab(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    Text::new(tl!("Cursor track")).role(TypeRole::Heading).show(ui);
    let Some(clip) = cursor_clip_id(app) else {
        Text::new(tl!("Record a take or select a clip with Cursor Effects to edit its cursor track.")).shade(Shade::Muted).show(ui);
        Row::new().wrap(true).show(ui, |ui, _| {
            if Button::new(tl!("Cursor effects settings")).automation_key("capture.cursor.empty.advanced").show(ui).clicked() {
                open_setup_group(app, ui, SetupGroup::Advanced);
            }
            if Button::new(tl!("Capture settings")).automation_key("capture.cursor.empty.capture").show(ui).clicked() {
                open_setup_group(app, ui, SetupGroup::Capture);
            }
        });
        return;
    };
    let key = (app.session.revision, clip.0);
    if CURSOR_UI.with(|c| c.borrow().track_key != Some(key)) {
        let loaded = run(app, "capture.cursor.track", json!({"clip": clip.0}));
        CURSOR_UI.with(|c| {
            let mut state = c.borrow_mut();
            state.track_key = Some(key);
            state.track = loaded;
        });
    }
    let track = CURSOR_UI.with(|c| c.borrow().track.clone());
    let Some(track) = track else {
        Text::new(tl!("Select a clip with Cursor Effects.")).shade(Shade::Muted).show(ui);
        return;
    };
    let params = &track["params"];
    let duration = track["duration"].as_i64().unwrap_or(1).max(1);
    let clip_start = track["start"].as_i64().unwrap_or(0);
    let event_count = track["events"].as_array().map_or(0, Vec::len);
    let key_count = track["keys"].as_array().map_or(0, Vec::len);
    let zoom_count = track["zooms"].as_array().map_or(0, Vec::len);
    Text::new(tlf!("{events} pointer events · {keys} keys · {zooms} manual zooms", events = event_count, keys = key_count, zooms = zoom_count))
        .shade(Shade::Muted)
        .show(ui);

    let mut pending: Option<(&'static str, Value)> = None;
    let mut pending_playhead: Option<i64> = None;

    // Cursor strip
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
    crate::automation::access_region(ui, "capture.cursor.strip", rect, tl!("Cursor track"));
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let bg = egui_color(tokens.color.surface.sunken);
    let line = egui_color(tokens.color.line.frame);
    let accent = egui_color(tokens.color.accent.solid);
    let warn = egui_color(tokens.color.status.warn.solid);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, bg);
    let inner_left = rect.min.x + 6.0;
    let inner_width = (rect.width() - 12.0).max(1.0);
    let mid_y = rect.center().y;
    painter.line_segment([pos2(inner_left, mid_y), pos2(inner_left + inner_width, mid_y)], egui::Stroke::new(1.0, line));
    let x_of = |ticks: i64| inner_left + (ticks.max(0) as f32 / duration as f32).clamp(0.0, 1.0) * inner_width;
    let local_playhead = (app.session.playhead().0 - clip_start).clamp(0, duration);
    painter.line_segment(
        [pos2(x_of(local_playhead), rect.min.y + 4.0), pos2(x_of(local_playhead), rect.max.y - 4.0)],
        egui::Stroke::new(1.0, Color32::from_white_alpha(130)),
    );
    let drag_now = CURSOR_UI.with(|c| c.borrow().drag.clone());
    let selected = CURSOR_UI.with(|c| c.borrow().selected.clone());
    let mut markers: Vec<(String, i64)> = Vec::new();
    if let Some(events) = track["events"].as_array() {
        for ev in events {
            let kind = ev["kind"].as_str().unwrap_or("move");
            if kind == "move" {
                continue;
            }
            if let Some(time) = ev["time"].as_i64() {
                markers.push((kind.to_string(), time));
            }
        }
    }
    if let Some(keys) = track["keys"].as_array() {
        for key in keys {
            if let Some(time) = key["time"].as_i64() {
                markers.push(("key".to_string(), time));
            }
        }
    }
    if let Some(zooms) = track["zooms"].as_array() {
        for zoom in zooms {
            if let Some(time) = zoom["time"].as_i64() {
                markers.push(("zoom".to_string(), time));
            }
        }
    }
    for (idx, (kind, time)) in markers.iter().enumerate() {
        let shown_time = drag_now.as_ref().filter(|d| d.clip == clip.0 && d.kind == *kind && d.from == *time).map_or(*time, |d| d.current);
        let x = x_of(shown_time);
        let y = match kind.as_str() {
            "zoom" => mid_y + 10.0,
            "key" => mid_y - 10.0,
            _ => mid_y,
        };
        let size = if kind == "zoom" { vec2(10.0, 10.0) } else { vec2(9.0, 14.0) };
        let marker_rect = Rect::from_center_size(pos2(x, y), size);
        let is_selected = selected.as_ref().is_some_and(|(k, t)| k == kind && *t == *time);
        let color = if is_selected {
            Color32::WHITE
        } else {
            match kind.as_str() {
                "zoom" => warn,
                "key" => accent,
                "drag" => warn,
                "up" => line,
                _ => accent,
            }
        };
        if kind == "zoom" {
            let pts = vec![pos2(x, marker_rect.min.y), pos2(marker_rect.max.x, y), pos2(x, marker_rect.max.y), pos2(marker_rect.min.x, y)];
            painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::new(1.0, line)));
        } else {
            painter.rect_filled(marker_rect, 2.0, color);
            painter.rect_stroke(marker_rect, 2.0, egui::Stroke::new(1.0, line), egui::StrokeKind::Inside);
        }
        let id = ui.make_persistent_id(("capture-cursor-marker", clip.0, idx, kind.as_str(), *time));
        let resp = ui.interact(marker_rect.expand(5.0), id, Sense::click_and_drag());
        crate::automation::access_widget(&resp, &format!("capture.cursor.marker.{kind}.{time}"), &tlf!("Cursor marker {kind}", kind = kind.as_str()));
        if resp.clicked() {
            CURSOR_UI.with(|c| c.borrow_mut().selected = Some((kind.clone(), *time)));
            pending_playhead = Some(clip_start + *time);
        }
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let frac = ((p.x - inner_left) / inner_width).clamp(0.0, 1.0);
            let current = (f64::from(frac) * duration as f64).round() as i64;
            CURSOR_UI.with(|c| {
                c.borrow_mut().drag = Some(CursorDrag { clip: clip.0, kind: kind.clone(), from: *time, current });
            });
        }
        if resp.drag_stopped()
            && let Some(drag) = CURSOR_UI.with(|c| c.borrow_mut().drag.take())
            && drag.kind == *kind
            && drag.from == *time
        {
            pending = Some((
                "capture.cursor.move",
                json!({
                    "clip": clip.0,
                    "kind": kind,
                    "from": drag.from as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
                    "to": drag.current as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
                }),
            ));
        }
    }

    Row::new().wrap(true).show(ui, |ui, _| {
        if let Some((kind, time)) = CURSOR_UI.with(|c| c.borrow().selected.clone())
            && Button::new(tl!("Remove selected marker")).automation_key("capture.cursor.marker.remove").show(ui).clicked()
        {
            pending = Some((
                "capture.cursor.remove",
                json!({
                    "clip": clip.0,
                    "at": time as f64 / filmcraft_time::TICKS_PER_SECOND as f64,
                    "kinds": [kind],
                }),
            ));
            CURSOR_UI.with(|c| c.borrow_mut().selected = None);
        }
        if Button::new(tl!("Add zoom at playhead")).automation_key("capture.cursor.zoom.add").show(ui).clicked() {
            let local = (app.session.playhead().0 - clip_start).clamp(0, duration);
            let at = local as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
            pending = Some(("capture.cursor.zoom.add", json!({"clip": clip.0, "at": at})));
        }
    });

    Divider::horizontal().show(ui);
    let mode = params["zoom_mode"].as_str().unwrap_or("off");
    let mode_idx = params["zoom_mode_index"].as_u64().unwrap_or(0) as u32;
    let mode_label = match mode {
        "click" => tl!("Zoom: On click"),
        "follow" => tl!("Zoom: Follow cursor"),
        "action" => tl!("Zoom: On action"),
        "manual" => tl!("Zoom: Manual zooms"),
        _ => tl!("Zoom: Off"),
    };
    if Button::new(mode_label)
        .variant(if mode == "off" { craft::theme::Variant::GHOST } else { craft::theme::Variant::PRIMARY })
        .enabled(!recording)
        .automation_key("capture.cursor.zoomMode")
        .show(ui)
        .clicked()
    {
        let next = (mode_idx + 1) % 5;
        pending = Some(("effects.setParam", json!({"clip": clip.0, "effect": "cursor_effects", "param": "zoom_mode", "value": next})));
    }
    let action_keys = params["zoom_action_keys"].as_bool().unwrap_or(false);
    if Button::new(if action_keys { tl!("Include keystrokes: On") } else { tl!("Include keystrokes: Off") })
        .variant(if action_keys { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(!recording)
        .automation_key("capture.cursor.zoomActionKeys")
        .show(ui)
        .clicked()
    {
        pending = Some(("effects.setParam", json!({"clip": clip.0, "effect": "cursor_effects", "param": "zoom_action_keys", "value": !action_keys})));
    }
    let smoothing = params["cursor_smoothing"].as_f64().unwrap_or(0.0);
    if Button::new(tlf!("Smooth cursor {seconds}s", seconds = format!("{:.2}", smoothing)))
        .enabled(!recording)
        .automation_key("capture.cursor.smooth")
        .show(ui)
        .clicked()
    {
        let next = next_step(smoothing, &[0.0, 0.1, 0.2, 0.35, 0.5]);
        pending = Some(("capture.cursor.smooth", json!({"clip": clip.0, "amount": next})));
    }
    let idle = params["cursor_idle_hide"].as_f64().unwrap_or(0.0);
    if Button::new(tlf!("Hide idle cursor {seconds}s", seconds = format!("{:.1}", idle)))
        .enabled(!recording)
        .automation_key("capture.cursor.idleHide")
        .show(ui)
        .clicked()
    {
        let next = next_step(idle, &[0.0, 0.5, 1.0, 2.0]);
        pending = Some(("capture.cursor.idleHide", json!({"clip": clip.0, "seconds": next})));
    }
    Text::new(tl!("Cursor edits are undoable and stay editable after recording.")).shade(Shade::Muted).show(ui);

    if let Some(playhead) = pending_playhead {
        run(app, "playhead.set", json!({"time": playhead}));
    }
    if let Some((cmd, params)) = pending {
        let _ = run(app, cmd, params);
    }
}

fn cursor_settings_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    let mut cursor = settings.cursor_visible;
    let changed = Checkbox::new(Bind::bound(&mut cursor)).label(tl!("Show cursor")).automation_key("capture.effects.cursorVisible").show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"cursorVisible": cursor}));
    }
    if Button::new(tlf!("Cursor size {percent}%", percent = (settings.cursor_scale * 100.0).round() as i32))
        .enabled(!recording)
        .automation_key("capture.effects.cursorScale")
        .show(ui)
        .clicked()
    {
        let next = match settings.cursor_scale {
            x if x < 0.75 => 1.0,
            x if x < 1.25 => 1.5,
            x if x < 1.75 => 2.0,
            x if x < 2.5 => 3.0,
            x if x < 3.5 => 4.0,
            _ => 0.5,
        };
        run(app, "capture.settings", json!({"cursorScale": next}));
    }
    let mut clicks = settings.click_highlight;
    let changed = Checkbox::new(Bind::bound(&mut clicks)).label(tl!("Highlight clicks")).automation_key("capture.effects.clickHighlight").show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"clickHighlight": clicks}));
    }
    let mut keystrokes = settings.keystroke_callouts;
    let changed =
        Checkbox::new(Bind::bound(&mut keystrokes)).label(tl!("Show keystroke callouts")).automation_key("capture.effects.keystrokeCallouts").show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"keystrokeCallouts": keystrokes}));
    }
    let mut shortcuts_only = settings.keystroke_shortcuts_only;
    let changed = Checkbox::new(Bind::bound(&mut shortcuts_only))
        .label(tl!("Shortcuts only"))
        .enabled(!recording)
        .automation_key("capture.effects.keystrokeShortcutsOnly")
        .show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"keystrokeShortcutsOnly": shortcuts_only}));
    }
    let style_label = match settings.keystroke_style {
        1 => tl!("Keystroke style: Pill"),
        2 => tl!("Keystroke style: Text"),
        _ => tl!("Keystroke style: Box"),
    };
    if Button::new(style_label).enabled(!recording).automation_key("capture.effects.keystrokeStyle").show(ui).clicked() {
        run(app, "capture.settings", json!({"keystrokeStyle": (settings.keystroke_style + 1) % 3}));
    }
    let position_label = match settings.keystroke_position {
        1 => tl!("Keystroke position: Bottom left"),
        2 => tl!("Keystroke position: Bottom right"),
        3 => tl!("Keystroke position: Top left"),
        4 => tl!("Keystroke position: Top right"),
        _ => tl!("Keystroke position: Bottom centre"),
    };
    if Button::new(position_label).enabled(!recording).automation_key("capture.effects.keystrokePosition").show(ui).clicked() {
        run(app, "capture.settings", json!({"keystrokePosition": (settings.keystroke_position + 1) % 5}));
    }
    if Button::new(tlf!("Keystroke size {size}x", size = format!("{:.2}", settings.keystroke_size)))
        .enabled(!recording)
        .automation_key("capture.effects.keystrokeSize")
        .show(ui)
        .clicked()
    {
        let next = next_step(f64::from(settings.keystroke_size), &[0.75, 1.0, 1.25, 1.5, 2.0]);
        run(app, "capture.settings", json!({"keystrokeSize": next}));
    }
    if Button::new(tlf!("Keystroke opacity {percent}%", percent = settings.keystroke_opacity.round() as i32))
        .enabled(!recording)
        .automation_key("capture.effects.keystrokeOpacity")
        .show(ui)
        .clicked()
    {
        let next = next_step(f64::from(settings.keystroke_opacity), &[50.0, 80.0, 100.0]);
        run(app, "capture.settings", json!({"keystrokeOpacity": next}));
    }
    let zoom_on = settings.zoom_mode != "off";
    let zoom_label = match settings.zoom_mode.as_str() {
        "click" => tl!("Zoom on click: On"),
        "follow" => tl!("Follow cursor: On"),
        "action" => tl!("Zoom on action: On"),
        _ => tl!("Zoom on click: Off"),
    };
    if Button::new(zoom_label)
        .variant(if zoom_on { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(!recording)
        .automation_key("capture.effects.zoomMode")
        .show(ui)
        .clicked()
    {
        let next = match settings.zoom_mode.as_str() {
            "off" => "click",
            "click" => "follow",
            "follow" => "action",
            _ => "off",
        };
        run(app, "capture.settings", json!({"zoomMode": next}));
    }
    if settings.zoom_mode == "action" {
        let mut action_keys = settings.zoom_action_keys;
        let changed = Checkbox::new(Bind::bound(&mut action_keys))
            .label(tl!("Include keystrokes"))
            .enabled(!recording)
            .automation_key("capture.effects.zoomActionKeys")
            .show(ui);
        if changed.value().is_some() {
            run(app, "capture.settings", json!({"zoomActionKeys": action_keys}));
        }
    }
    if Button::new(tlf!("Cursor smoothing {seconds}s", seconds = format!("{:.2}", settings.cursor_smoothing)))
        .enabled(!recording)
        .automation_key("capture.effects.cursorSmoothing")
        .show(ui)
        .clicked()
    {
        let next = next_step(f64::from(settings.cursor_smoothing), &[0.0, 0.1, 0.2, 0.35, 0.5]);
        run(app, "capture.settings", json!({"cursorSmoothing": next}));
    }
    if Button::new(tlf!("Hide idle cursor {seconds}s", seconds = format!("{:.1}", settings.cursor_idle_hide)))
        .enabled(!recording)
        .automation_key("capture.effects.cursorIdleHide")
        .show(ui)
        .clicked()
    {
        let next = next_step(f64::from(settings.cursor_idle_hide), &[0.0, 0.5, 1.0, 2.0]);
        run(app, "capture.settings", json!({"cursorIdleHide": next}));
    }
    if zoom_on
        && Button::new(tlf!("Zoom {factor}x", factor = format!("{:.1}", settings.zoom_factor)))
            .enabled(!recording)
            .automation_key("capture.effects.zoomFactor")
            .show(ui)
            .clicked()
    {
        let next = if settings.zoom_factor < 1.45 {
            1.8
        } else if settings.zoom_factor < 2.45 {
            2.5
        } else if settings.zoom_factor < 3.45 {
            4.0
        } else {
            1.25
        };
        run(app, "capture.settings", json!({"zoomFactor": next}));
    }
}

fn encoding_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    Row::new().show(ui, |ui, _| {
        for (label, codec) in [("Auto", "auto"), ("H.264", "h264"), ("HEVC", "hevc"), ("MJPEG", "mjpeg")] {
            let selected = settings.codec == codec;
            if Button::new(label)
                .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .enabled(!recording)
                .automation_key(format!("capture.settings.codec.{codec}"))
                .show(ui)
                .clicked()
            {
                run(app, "capture.settings", json!({"codec": codec}));
            }
        }
    });
    let mut hardware = settings.hardware_encoding;
    let changed = Checkbox::new(Bind::bound(&mut hardware)).label(tl!("Hardware encoding")).automation_key("capture.settings.hardware").show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"hardwareEncoding": hardware}));
    }
    let mut gpu = settings.gpu_compositing;
    let changed = Checkbox::new(Bind::bound(&mut gpu))
        .label(tl!("GPU composition and zero-copy encoding"))
        .enabled(!recording)
        .automation_key("capture.settings.gpuCompositing")
        .show(ui);
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"gpuCompositing": gpu}));
    }
    Text::new(tl!("Used on macOS when the host supports it; CPU composition stays the fallback.")).shade(Shade::Muted).show(ui);
    if settings.codec == "mjpeg" {
        if Button::new(tlf!("JPEG quality {percent}%", percent = settings.quality))
            .enabled(!recording)
            .automation_key("capture.settings.quality")
            .show(ui)
            .clicked()
        {
            let next = [50u8, 70, 80, 90, 95, 100].into_iter().find(|q| *q > settings.quality).unwrap_or(50);
            run(app, "capture.settings", json!({"quality": next}));
        }
    } else if Button::new(tlf!("Bitrate {mbps} Mb/s", mbps = (settings.bitrate_kbps + 500) / 1000))
        .enabled(!recording)
        .automation_key("capture.settings.bitrate")
        .show(ui)
        .clicked()
    {
        let next = [6_000u32, 12_000, 20_000, 40_000, 80_000, 120_000].into_iter().find(|b| *b > settings.bitrate_kbps).unwrap_or(6_000);
        run(app, "capture.settings", json!({"bitrateKbps": next}));
    }
}

fn assist_section(app: &mut FilmcraftApp, ui: &mut Ui, settings: &filmcraft_engine::capture::Settings, recording: bool) {
    for (field, key) in [
        ("assistCutPauses", "capture.assist.cutPauses"),
        ("assistCutSilences", "capture.assist.cutSilences"),
        ("assistCaptions", "capture.assist.captions"),
        ("assistVertical", "capture.assist.vertical"),
        ("assistChapters", "capture.assist.chapters"),
    ] {
        let mut on = match field {
            "assistCutPauses" => settings.assist_cut_pauses,
            "assistCutSilences" => settings.assist_cut_silences,
            "assistCaptions" => settings.assist_captions,
            "assistVertical" => settings.assist_vertical,
            _ => settings.assist_chapters,
        };
        let translated = match field {
            "assistCutPauses" => tl!("Cut pauses"),
            "assistCutSilences" => tl!("Cut silences"),
            "assistCaptions" => tl!("Automatic captions"),
            "assistVertical" => tl!("Vertical reframe"),
            _ => tl!("Chapters"),
        };
        let changed = Checkbox::new(Bind::bound(&mut on)).label(translated).enabled(!recording).automation_key(key).show(ui);
        if changed.value().is_some() {
            run(app, "capture.settings", json!({field: on}));
        }
        if field == "assistCutPauses"
            && on
            && Button::new(tlf!("Cut pauses longer than {seconds}s", seconds = format!("{:.1}", settings.assist_pause_seconds)))
                .enabled(!recording)
                .automation_key("capture.assist.pauseSeconds")
                .show(ui)
                .clicked()
        {
            let next = next_step(settings.assist_pause_seconds, &[0.5, 1.0, 1.5, 2.0, 3.0, 5.0]);
            run(app, "capture.settings", json!({"assistPauseSeconds": next}));
        }
    }
    Text::new(tl!("Audio cleanup")).shade(Shade::Muted).show(ui);
    for (field, key, label, value) in [
        ("assistDenoise", "capture.assist.denoise", tl!("Reduce microphone noise"), settings.assist_denoise),
        ("assistNormalize", "capture.assist.normalize", tl!("Normalize captured audio levels"), settings.assist_normalize),
    ] {
        let mut on = value;
        let changed = Checkbox::new(Bind::bound(&mut on)).label(label).enabled(!recording).automation_key(key).show(ui);
        if changed.value().is_some() {
            run(app, "capture.settings", json!({field: on}));
        }
    }
    if settings.assist_denoise {
        if Button::new(tlf!("Noise reduction {amount}%", amount = settings.assist_denoise_amount.round() as i32))
            .enabled(!recording)
            .automation_key("capture.assist.denoiseAmount")
            .show(ui)
            .clicked()
        {
            let next = next_step(settings.assist_denoise_amount, &[20.0, 40.0, 60.0, 80.0]);
            run(app, "capture.settings", json!({"assistDenoiseAmount": next}));
        }
        let on_label = match settings.assist_denoise_on.as_str() {
            "system" => tl!("Clean: system audio"),
            "both" => tl!("Clean: microphone and system"),
            _ => tl!("Clean: microphone"),
        };
        if Button::new(on_label).enabled(!recording).automation_key("capture.assist.denoiseOn").show(ui).clicked() {
            let next = match settings.assist_denoise_on.as_str() {
                "microphone" => "system",
                "system" => "both",
                _ => "microphone",
            };
            run(app, "capture.settings", json!({"assistDenoiseOn": next}));
        }
    }
}

fn layer_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let scenes = app.session.capture.scenes();
    let active_id = app.session.capture.active_scene_id();
    let scene = scenes.iter().find(|s| s.id == active_id).cloned().unwrap_or_default();
    let selected = ensure_scene_ui(&scene);
    if let Some(layer_id) = selected {
        layer_properties_section(app, ui, &scene, layer_id, recording);
    } else {
        Text::new(tl!("Select a layer in the scene to edit its properties.")).shade(Shade::Muted).show(ui);
    }
    Divider::horizontal().show(ui);
    trigger_section(app, ui, &scene, recording);
}

fn trigger_section(app: &mut FilmcraftApp, ui: &mut Ui, scene: &CaptureScene, recording: bool) {
    Text::new(tl!("Automatic triggers")).shade(Shade::Muted).show(ui);
    Text::new(tl!("Switch to this scene while recording when the application in front matches.")).shade(Shade::Muted).show(ui);
    let mut updated = scene.clone();
    let mut changed = false;
    for (i, trigger) in scene.triggers.iter().enumerate() {
        Row::new().fill_width().show(ui, |ui, _| {
            let label = match (trigger.app.as_deref(), trigger.window_title_contains.as_deref()) {
                (Some(app), Some(title)) => tlf!("{app} · title contains “{title}”", app = app, title = title),
                (Some(app), None) => app.to_string(),
                (None, Some(title)) => tlf!("Window title contains “{title}”", title = title),
                (None, None) => String::new(),
            };
            Text::new(label).automation_key(format!("capture.scene.{}.trigger.{}", scene.id, i)).show(ui);
            if Button::new(tl!("Remove"))
                .size(ControlSize::Sm)
                .enabled(!recording)
                .automation_key(format!("capture.scene.{}.trigger.remove.{}", scene.id, i))
                .show(ui)
                .clicked()
            {
                updated.triggers.remove(i);
                changed = true;
            }
        });
    }
    let mut app_name = TRIGGER_UI.with(|c| c.borrow().app.clone());
    Text::new(tl!("Application name or bundle id")).shade(Shade::Muted).show(ui);
    let out = TextField::new(tl!("Application name or bundle id"), Bind::bound(&mut app_name))
        .enabled(!recording)
        .automation_key(format!("capture.scene.{}.trigger.app", scene.id))
        .show(ui);
    for event in &out.events {
        if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
            app_name = value.clone();
        }
    }
    TRIGGER_UI.with(|c| c.borrow_mut().app = app_name.clone());
    let mut window_title = TRIGGER_UI.with(|c| c.borrow().window_title.clone());
    Text::new(tl!("Window title contains")).shade(Shade::Muted).show(ui);
    let out = TextField::new(tl!("Window title contains"), Bind::bound(&mut window_title))
        .enabled(!recording)
        .automation_key(format!("capture.scene.{}.trigger.windowTitle", scene.id))
        .show(ui);
    for event in &out.events {
        if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
            window_title = value.clone();
        }
    }
    TRIGGER_UI.with(|c| c.borrow_mut().window_title = window_title.clone());
    let has_condition = !app_name.trim().is_empty() || !window_title.trim().is_empty();
    if Button::new(tl!("Add trigger"))
        .enabled(!recording && scene.triggers.len() < 8 && has_condition)
        .automation_key(format!("capture.scene.{}.trigger.add", scene.id))
        .show(ui)
        .clicked()
    {
        let app = app_name.trim();
        let title = window_title.trim();
        if !app.is_empty() || !title.is_empty() {
            updated.triggers.push(filmcraft_engine::capture::SceneTrigger {
                app: (!app.is_empty()).then(|| app.to_string()),
                window_title_contains: (!title.is_empty()).then(|| title.to_string()),
            });
            changed = true;
            TRIGGER_UI.with(|c| {
                let mut state = c.borrow_mut();
                state.app.clear();
                state.window_title.clear();
            });
        }
    }
    if changed {
        apply_scene_update(app, updated);
    }
}

struct TimelineChoice {
    id: u64,
    name: String,
    tracks: Vec<(u64, String)>,
}

fn capture_timelines(app: &FilmcraftApp) -> Vec<TimelineChoice> {
    let mut list: Vec<TimelineChoice> = app
        .session
        .project
        .items
        .iter()
        .filter_map(|(id, item)| {
            let filmcraft_project::ItemKind::Sequence(seq) = &item.kind else {
                return None;
            };
            let tracks = seq
                .video_tracks
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let label = if t.name.is_empty() { format!("V{}", i + 1) } else { format!("V{} — {}", i + 1, t.name) };
                    (t.id.0, label)
                })
                .collect();
            Some(TimelineChoice { id: id.0, name: item.name.clone(), tracks })
        })
        .collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    list
}

fn destination_panel(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let settings = app.session.capture.settings.clone();
    let timelines = capture_timelines(app);
    Text::new(tl!("Destination")).shade(Shade::Muted).show(ui);
    let current = settings.target_sequence.unwrap_or(0);
    let mut entries = vec![Entry::new(0u64, tl!("New timeline").to_string())];
    for timeline in &timelines {
        entries.push(Entry::new(timeline.id, timeline.name.clone()));
    }
    let missing = current != 0 && !timelines.iter().any(|t| t.id == current);
    let placeholder = if missing { tlf!("Missing timeline #{id}", id = current) } else { tl!("New timeline").to_string() };
    let focus = take_focus(ui, "capture.target.sequence");
    let mut select =
        Select::new(tl!("Timeline"), Bind::given(current), &entries).placeholder(placeholder).enabled(!recording).automation_key("capture.target.sequence");
    if focus {
        select = select.request_focus(FocusRequest::Take);
    }
    let out = select.show(ui);
    if focus {
        out.response.scroll_to_me(Some(egui::Align::Center));
    }
    let picked = out.value().copied();
    if let Some(pick) = picked
        && pick != current
    {
        let (sequence, track) = if pick == 0 {
            (None, None)
        } else {
            let first = timelines.iter().find(|t| t.id == pick).and_then(|t| t.tracks.first().map(|(id, _)| *id));
            (Some(pick), first)
        };
        run(app, "capture.settings", json!({"targetSequence": sequence, "targetTrack": track}));
    }
    if let Some(seq_id) = settings.target_sequence {
        match timelines.iter().find(|t| t.id == seq_id) {
            Some(timeline) => {
                if timeline.tracks.is_empty() {
                    Text::new(tl!("This timeline has no video track.")).tone(Tone::Warn).show(ui);
                } else {
                    let current_track = settings.target_track.filter(|id| timeline.tracks.iter().any(|(t, _)| t == id)).unwrap_or(timeline.tracks[0].0);
                    let track_entries: Vec<_> = timeline.tracks.iter().map(|(id, label)| Entry::new(*id, label.clone())).collect();
                    if let Some(pick) = Select::new(tl!("Video track"), Bind::given(current_track), &track_entries)
                        .enabled(!recording)
                        .automation_key("capture.target.track")
                        .show(ui)
                        .value()
                        .copied()
                        && pick != current_track
                    {
                        run(app, "capture.settings", json!({"targetTrack": pick}));
                    }
                    Text::new(tl!("Recordings are appended at the end of the timeline; the camera goes on the track above.")).shade(Shade::Muted).show(ui);
                    Text::new(tl!("Assisted edit runs only when a new timeline is created.")).shade(Shade::Muted).show(ui);
                    if let Some(stale) = settings.target_track.filter(|id| !timeline.tracks.iter().any(|(t, _)| t == id)) {
                        Text::new(tlf!("Track #{id} is not in this timeline.", id = stale)).tone(Tone::Warn).show(ui);
                        let focus = take_focus(ui, "capture.target.clearTrack");
                        let mut button = Button::new(tl!("Use the first video track")).enabled(!recording).automation_key("capture.target.clearTrack");
                        if focus {
                            button = button.request_focus(FocusRequest::Take);
                        }
                        let out = button.show(ui);
                        if focus {
                            out.response.scroll_to_me(Some(egui::Align::Center));
                        }
                        if out.clicked()
                            && let Some(first) = timeline.tracks.first()
                        {
                            run(app, "capture.settings", json!({"targetTrack": first.0}));
                        }
                    }
                }
            }
            None => {
                Text::new(tlf!("Timeline #{id} is not in this project.", id = seq_id)).tone(Tone::Warn).show(ui);
                if Button::new(tl!("Use a new timeline")).enabled(!recording).automation_key("capture.target.clear").show(ui).clicked() {
                    run(app, "capture.settings", json!({"targetSequence": null, "targetTrack": null}));
                }
            }
        }
    } else {
        Text::new(tl!("A new timeline is created with a Screen track, audio tracks and, when enabled, a Camera track.")).shade(Shade::Muted).show(ui);
    }
}

fn level_meter(ui: &mut Ui, label: &str, kind: &str, peak: f32) {
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let percent = (peak.clamp(0.0, 1.0) * 100.0).round() as i32;
    Text::new(tlf!("{label} {percent}%", label = label, percent = percent)).shade(Shade::Muted).automation_key(format!("capture.audio.meter.{kind}")).show(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().max(40.0), 8.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, egui_color(tokens.color.surface.sunken));
    let color = if peak > 0.85 { tokens.color.status.warn.solid } else { tokens.color.accent.solid };
    if peak > 0.0 {
        let filled = Rect::from_min_size(rect.min, vec2(rect.width() * peak.clamp(0.0, 1.0), rect.height()));
        painter.rect_filled(filled, 2.0, egui_color(color));
    }
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, egui_color(tokens.color.line.frame)), egui::StrokeKind::Inside);
}

fn pk_for_source(kind: &str, value: &Value) -> f32 {
    let peak =
        value[kind].as_array().and_then(|a| a.iter().filter_map(Value::as_f64).fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))).unwrap_or(0.0);
    peak as f32
}

fn audio_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool, levels: &Value) {
    let settings = app.session.capture.settings.clone();
    let all_audio = app.session.capture.audio_sources();
    let has_real_mic = all_audio.iter().any(|s| s.kind == "microphone" && !s.id.starts_with("synthetic"));
    let mics: Vec<_> = all_audio.iter().filter(|s| s.kind == "microphone" && (!has_real_mic || !s.id.starts_with("synthetic"))).collect();
    let system_note = all_audio.iter().find(|s| s.kind == "system").and_then(|s| s.reason.clone());
    Text::new(tl!("Microphone")).shade(Shade::Muted).show(ui);
    let no_mic = settings.microphone.is_empty();
    let focus = take_focus(ui, "capture.audio.microphone.none");
    let mut button = Button::new(tl!("No microphone"))
        .variant(if no_mic { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(!recording)
        .automation_key("capture.audio.microphone.none");
    if focus {
        button = button.request_focus(FocusRequest::Take);
    }
    let out = button.show(ui);
    if focus {
        out.response.scroll_to_me(Some(egui::Align::Center));
    }
    if out.clicked() {
        run(app, "capture.settings", json!({"microphone": ""}));
    }
    for mic in &mics {
        let selected = settings.microphone == mic.id || (mic.id == "synthetic:microphone" && settings.microphone == "synthetic");
        let label = format!("{} — {}", mic.name, mic.detail);
        let key = format!("capture.audio.microphone.{}", mic.id.replace(':', "."));
        let focus = take_focus(ui, &key);
        let mut button = Button::new(label)
            .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
            .enabled(!recording && mic.available)
            .automation_key(key);
        if focus {
            button = button.request_focus(FocusRequest::Take);
        }
        let out = button.show(ui);
        if focus {
            out.response.scroll_to_me(Some(egui::Align::Center));
        }
        if out.clicked() {
            let value = if mic.id.starts_with("synthetic") { "synthetic".to_string() } else { mic.id.clone() };
            run(app, "capture.settings", json!({"microphone": value}));
        }
    }
    if !settings.microphone.is_empty() {
        let gain = settings.mic_gain;
        if Button::new(tlf!("Mic gain {percent}%", percent = (gain * 100.0).round() as i32))
            .enabled(!recording)
            .automation_key("capture.audio.micGain")
            .show(ui)
            .clicked()
        {
            run(app, "capture.settings", json!({"micGain": next_gain(gain)}));
        }
    }
    let mut system = settings.system_audio;
    let focus = take_focus(ui, "capture.audio.system");
    let mut checkbox = Checkbox::new(Bind::bound(&mut system)).label(tl!("System audio")).automation_key("capture.audio.system");
    if focus {
        checkbox = checkbox.request_focus(FocusRequest::Take);
    }
    let changed = checkbox.show(ui);
    if focus {
        changed.response.scroll_to_me(Some(egui::Align::Center));
    }
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"systemAudio": system}));
    }
    if let Some(note) = &system_note {
        Text::new(note.clone()).shade(Shade::Muted).show(ui);
    }
    if settings.system_audio {
        let gain = settings.system_gain;
        if Button::new(tlf!("System gain {percent}%", percent = (gain * 100.0).round() as i32))
            .enabled(!recording)
            .automation_key("capture.audio.systemGain")
            .show(ui)
            .clicked()
        {
            run(app, "capture.settings", json!({"systemGain": next_gain(gain)}));
        }
    }
    Text::new(tl!("Levels")).shade(Shade::Muted).show(ui);
    level_meter(ui, tl!("Mic level"), "microphone", pk_for_source("microphone", levels));
    level_meter(ui, tl!("System level"), "system", pk_for_source("system", levels));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerDragKind {
    Move,
    Resize { sx: i8, sy: i8 },
    Rotate,
    Crop { sx: i8, sy: i8 },
}

#[derive(Clone)]
struct LayerDrag {
    layer_id: u64,
    kind: LayerDragKind,
    start_transform: LayerTransform,
    start_pointer: Pos2,
    current: LayerTransform,
    start_crop: Region,
    current_crop: Region,
    moved: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowClick {
    Scene(u64),
    Layer(u64),
}

#[derive(Clone, Copy)]
struct ClickStamp {
    target: RowClick,
    frame: u64,
}

/// A double click on a scene or layer name, whether the click count is reported by the pointer or
/// two clicks land on the same row within a dozen frames (as automation clicks may be spaced out).
fn row_click_double(target: RowClick, frame: u64) -> bool {
    SCENE_UI.with(|cell| {
        let mut state = cell.borrow_mut();
        let double = state.last_row_click.is_some_and(|stamp| stamp.target == target && stamp.frame < frame && frame - stamp.frame <= 12);
        if !state.last_row_click.is_some_and(|stamp| stamp.target == target && stamp.frame == frame) {
            state.last_row_click = Some(ClickStamp { target, frame });
        }
        double
    })
}

#[derive(Default)]
struct SceneUi {
    selected_scene: Option<u64>,
    selected_layer: Option<u64>,
    hovered_layer: Option<u64>,
    layer_filter: String,
    drag: Option<LayerDrag>,
    guides: Vec<(bool, f32)>,
    crop_layer: Option<u64>,
    renaming_scene: Option<u64>,
    renaming_layer: Option<u64>,
    rename_focus: bool,
    last_row_click: Option<ClickStamp>,
}

thread_local! {
    static SCENE_UI: RefCell<SceneUi> = RefCell::new(SceneUi::default());
}

/// Keeps the selected scene and layer valid and resets transient preview edits when the scene changes.
fn ensure_scene_ui(scene: &CaptureScene) -> Option<u64> {
    SCENE_UI.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.selected_scene != Some(scene.id) {
            state.selected_scene = Some(scene.id);
            state.selected_layer = scene.layers.last().map(|l| l.id);
            state.drag = None;
            state.guides.clear();
            state.crop_layer = None;
            state.renaming_layer = None;
            if state.renaming_scene.is_some_and(|id| id != scene.id) {
                state.renaming_scene = None;
                state.rename_focus = false;
            }
        }
        if state.selected_layer.is_some_and(|id| !scene.layers.iter().any(|l| l.id == id)) {
            state.selected_layer = scene.layers.last().map(|l| l.id);
        }
        if state.crop_layer.is_some_and(|id| Some(id) != state.selected_layer) {
            state.crop_layer = None;
        }
        if state.renaming_layer.is_some_and(|id| !scene.layers.iter().any(|l| l.id == id)) {
            state.renaming_layer = None;
            state.rename_focus = false;
        }
        state.selected_layer
    })
}

enum PreviewEdit {
    Region(Region),
    Scene(CaptureScene),
}

fn apply_scene_update(app: &mut FilmcraftApp, updated: CaptureScene) {
    let active = updated.id;
    let mut scenes = app.session.capture.scenes();
    if let Some(slot) = scenes.iter_mut().find(|s| s.id == active) {
        *slot = updated;
    } else {
        scenes.push(updated);
    }
    run(app, "capture.scenes", json!({"scenes": scenes, "activeScene": active}));
}

fn next_scene_id(scenes: &[CaptureScene]) -> u64 {
    scenes.iter().map(|s| s.id).max().unwrap_or(1).saturating_add(1)
}

fn next_layer_id(scene: &CaptureScene) -> u64 {
    scene.layers.iter().map(|l| l.id).max().unwrap_or(0).saturating_add(1)
}

fn unique_scene_name(scenes: &[CaptureScene], base: &str) -> String {
    if !scenes.iter().any(|s| s.name == base) {
        return base.to_string();
    }
    (2..10_000).map(|n| format!("{base} {n}")).find(|name| !scenes.iter().any(|s| s.name == *name)).unwrap_or_else(|| base.to_string())
}

fn unique_layer_name(scene: &CaptureScene, base: &str) -> String {
    if !scene.layers.iter().any(|l| l.name == base) {
        return base.to_string();
    }
    (2..10_000).map(|n| format!("{base} {n}")).find(|name| !scene.layers.iter().any(|l| l.name == *name)).unwrap_or_else(|| base.to_string())
}

fn parse_number(text: &str) -> Option<f32> {
    text.trim().trim_end_matches(['%', '°']).trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite())
}

fn number_input(ui: &mut Ui, label: &str, key: String, value: f32, scale: f32, enabled: bool) -> Option<f32> {
    if !label.is_empty() {
        Text::new(label.to_string()).shade(Shade::Muted).show(ui);
    }
    let shown = format!("{:.1}", value * scale);
    let out = TextField::new(label.to_string(), Bind::given(shown).policy(EditPolicy::OnCommit)).enabled(enabled).automation_key(key).show(ui);
    out.events.committed().and_then(|t| parse_number(t)).map(|v| v / scale)
}

fn text_input(ui: &mut Ui, label: &str, key: String, value: &str, enabled: bool) -> Option<String> {
    if !label.is_empty() {
        Text::new(label.to_string()).shade(Shade::Muted).show(ui);
    }
    let out = TextField::new(label.to_string(), Bind::given(value.to_string()).policy(EditPolicy::OnCommit)).enabled(enabled).automation_key(key).show(ui);
    out.events.committed().map(|s| s.to_string())
}

fn rgba_hex(c: [u8; 4]) -> String {
    if c[3] == 255 { format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]) } else { format!("#{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3]) }
}

fn parse_rgba(text: &str) -> Option<[u8; 4]> {
    let s = text.trim().trim_start_matches('#');
    if !s.is_ascii() || !(s.len() == 6 || s.len() == 8) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?, if s.len() == 8 { byte(6)? } else { 255 }])
}

fn color_input(ui: &mut Ui, label: &str, key: String, color: [u8; 4], enabled: bool) -> Option<[u8; 4]> {
    if !label.is_empty() {
        Text::new(label.to_string()).shade(Shade::Muted).show(ui);
    }
    let out = TextField::new(label.to_string(), Bind::given(rgba_hex(color)).policy(EditPolicy::OnCommit)).enabled(enabled).automation_key(key).show(ui);
    out.events.committed().and_then(|s| parse_rgba(s))
}

#[derive(Clone, Debug)]
struct SceneRowDrag {
    id: u64,
}

#[derive(Clone, Debug)]
struct LayerRowDrag {
    id: u64,
}

struct SceneDropTarget {
    rects: Vec<(u64, Rect)>,
    list: Rect,
    allowed: bool,
}

struct SceneReorder {
    from_id: u64,
    to_slot: usize,
}

impl DropTarget<SceneRowDrag> for SceneDropTarget {
    type Drop = SceneReorder;

    fn accept(&self, payload: &SceneRowDrag, at: Pos2, _op: DropOperation) -> Option<SceneReorder> {
        if !self.allowed || !self.list.contains(at) || !self.rects.iter().any(|(id, _)| *id == payload.id) {
            return None;
        }
        let mut slot = self.rects.len();
        for (i, (_, rect)) in self.rects.iter().enumerate() {
            if at.y < rect.center().y {
                slot = i;
                break;
            }
        }
        Some(SceneReorder { from_id: payload.id, to_slot: slot })
    }

    fn mark(&self, drop: &SceneReorder) -> DropMark {
        let y = insertion_y(&self.rects, self.list, drop.to_slot);
        DropMark::line(pos2(self.list.min.x, y), pos2(self.list.max.x, y))
    }
}

struct LayerDropTarget {
    rects: Vec<(u64, Rect)>,
    list: Rect,
    allowed: bool,
}

struct LayerReorder {
    from_id: u64,
    to_slot: usize,
}

impl DropTarget<LayerRowDrag> for LayerDropTarget {
    type Drop = LayerReorder;

    fn accept(&self, payload: &LayerRowDrag, at: Pos2, _op: DropOperation) -> Option<LayerReorder> {
        if !self.allowed || !self.list.contains(at) || !self.rects.iter().any(|(id, _)| *id == payload.id) {
            return None;
        }
        let mut slot = self.rects.len();
        for (i, (_, rect)) in self.rects.iter().enumerate() {
            if at.y < rect.center().y {
                slot = i;
                break;
            }
        }
        Some(LayerReorder { from_id: payload.id, to_slot: slot })
    }

    fn mark(&self, drop: &LayerReorder) -> DropMark {
        let y = insertion_y(&self.rects, self.list, drop.to_slot);
        DropMark::line(pos2(self.list.min.x, y), pos2(self.list.max.x, y))
    }
}

fn insertion_y(rects: &[(u64, Rect)], list: Rect, slot: usize) -> f32 {
    if rects.is_empty() {
        return list.center().y;
    }
    if slot == 0 {
        rects[0].1.min.y
    } else if slot >= rects.len() {
        rects[rects.len() - 1].1.max.y
    } else {
        (rects[slot - 1].1.max.y + rects[slot].1.min.y) * 0.5
    }
}

fn reorder_ids(order: &[u64], from: u64, slot: usize) -> Vec<u64> {
    let mut ids = order.to_vec();
    let Some(pos) = ids.iter().position(|id| *id == from) else {
        return ids;
    };
    let id = ids.remove(pos);
    let insert = if slot > pos { slot - 1 } else { slot }.min(ids.len());
    ids.insert(insert, id);
    ids
}

fn scene_thumbnail(ui: &mut Ui, scene: &CaptureScene) {
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let (rect, _) = ui.allocate_exact_size(vec2(38.0, 24.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let [r, g, b, a] = scene.background;
    let bg = Color32::from_rgba_unmultiplied(r, g, b, a.max(180));
    painter.rect_filled(rect, 2.0, bg);
    for layer in &scene.layers {
        if !layer.visible || layer.opacity <= 0.0 {
            continue;
        }
        let t = layer.transform;
        let center = pos2(rect.min.x + t.x * rect.width(), rect.min.y + t.y * rect.height());
        let size = vec2((t.width * rect.width()).max(1.0), (t.height * rect.height()).max(1.0));
        let r = Rect::from_center_size(center, size).intersect(rect);
        if r.width() <= 0.0 || r.height() <= 0.0 {
            continue;
        }
        let color = match &layer.source {
            LayerSource::Capture { .. } => egui_color(tokens.color.accent.solid).gamma_multiply(0.85 * layer.opacity),
            LayerSource::Camera { .. } => egui_color(tokens.color.status.warn.solid).gamma_multiply(0.85 * layer.opacity),
            LayerSource::Color { rgba } => Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], ((u16::from(rgba[3]) * 220) / 255) as u8),
            LayerSource::Text { color, .. } => Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 220).gamma_multiply(layer.opacity),
        };
        painter.rect_filled(r, 1.0, color);
    }
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, egui_color(tokens.color.line.frame)), egui::StrokeKind::Inside);
}

fn scenes_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let scenes = app.session.capture.scenes();
    let active_id = app.session.capture.active_scene_id();
    let active_scene = scenes.iter().find(|s| s.id == active_id).cloned().unwrap_or_default();
    Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
        Text::new(tl!("Scenes")).role(TypeRole::Heading).show(ui);
        Text::new(if scenes.len() == 1 { tl!("1 scene").to_string() } else { tlf!("{count} scenes", count = scenes.len()) }).shade(Shade::Muted).show(ui);
    });
    Text::new(tl!("Double-click a name to rename · drag to reorder")).shade(Shade::Muted).show(ui);
    Row::new().show(ui, |ui, _| {
        if IconButton::new(IconSpec::svg(IconId::new("plus")))
            .label(tl!("Add scene"))
            .tooltip(tl!("Add scene"))
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .enabled(!recording)
            .automation_key("capture.scene.add")
            .show(ui)
            .clicked()
        {
            let id = next_scene_id(&scenes);
            let mut next = app.session.capture.default_scene();
            next.id = id;
            next.name = unique_scene_name(&scenes, &format!("Scene {}", scenes.len() + 1));
            let mut list = scenes.clone();
            list.push(next);
            run(app, "capture.scenes", json!({"scenes": list, "activeScene": id}));
            return;
        }
        if IconButton::new(IconSpec::svg(IconId::new("copy")))
            .label(tl!("Duplicate scene"))
            .tooltip(tl!("Duplicate scene"))
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .enabled(!recording)
            .automation_key("capture.scene.duplicate")
            .show(ui)
            .clicked()
        {
            let id = next_scene_id(&scenes);
            let mut next = active_scene.clone();
            next.id = id;
            next.name = unique_scene_name(&scenes, &format!("{} copy", active_scene.name));
            let mut list = scenes.clone();
            list.push(next);
            run(app, "capture.scenes", json!({"scenes": list, "activeScene": id}));
            return;
        }
        if IconButton::new(IconSpec::svg(IconId::new("trash")))
            .label(tl!("Delete scene"))
            .tooltip(tl!("Delete scene"))
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .enabled(!recording)
            .automation_key("capture.scene.remove")
            .show(ui)
            .clicked()
        {
            if scenes.len() > 1
                && let Some(idx) = scenes.iter().position(|s| s.id == active_id)
            {
                let mut list = scenes.clone();
                list.remove(idx);
                let next = list[idx.min(list.len() - 1)].id;
                run(app, "capture.scenes", json!({"scenes": list, "activeScene": next}));
            } else {
                run(app, "capture.scenes", json!({"scenes": [], "activeScene": null}));
            }
        }
    });
    let mut rects: Vec<(u64, Rect)> = Vec::new();
    let mut activate: Option<u64> = None;
    let mut start_rename: Option<u64> = None;
    let mut commit_rename: Option<(u64, String)> = None;
    let mut end_rename = false;
    for scene in &scenes {
        let selected = scene.id == active_id;
        let renaming = SCENE_UI.with(|c| c.borrow().renaming_scene == Some(scene.id));
        let rename_focus = SCENE_UI.with(|c| c.borrow().rename_focus);
        let row = Row::new().fill_width().show(ui, |ui, _| {
            IconButton::new(IconSpec::svg(IconId::new("move")))
                .label(tl!("Drag to reorder scene"))
                .tooltip(tl!("Drag to reorder scene"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording)
                .automation_key(format!("capture.scene.drag.{}", scene.id))
                .drag_source(SceneRowDrag { id: scene.id }, DragPreview::Badge(scene.name.clone().into()))
                .show(ui);
            scene_thumbnail(ui, scene);
            if renaming {
                let field = TextField::new(tl!("Scene name"), Bind::given(scene.name.clone()).policy(EditPolicy::OnCommit))
                    .select_on_focus()
                    .submits()
                    .sizing(Sizing::FillWidth)
                    .enabled(!recording)
                    .automation_key(format!("capture.scene.rename.{}", scene.id));
                let field = if rename_focus { field.request_focus(FocusRequest::Take) } else { field };
                let out = field.show(ui);
                if out.response.has_focus() {
                    SCENE_UI.with(|c| c.borrow_mut().rename_focus = false);
                }
                if let Some(text) = out.events.committed() {
                    commit_rename = Some((scene.id, text.to_string()));
                } else if out.escaped || (!rename_focus && out.text_lost_focus) {
                    end_rename = true;
                }
            } else {
                let out = Button::new(scene.name.clone())
                    .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .size(ControlSize::Sm)
                    .sizing(Sizing::FillWidth)
                    .automation_key(format!("capture.scene.{}", scene.id))
                    .show(ui);
                let clicks = out.clicks;
                let clicked = out.clicked();
                let double = clicks >= 2
                    || (clicked
                        && (ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary))
                            || row_click_double(RowClick::Scene(scene.id), ui.ctx().cumulative_frame_nr())));
                if double {
                    if !selected {
                        activate = Some(scene.id);
                    }
                    start_rename = Some(scene.id);
                } else if clicked && !selected {
                    activate = Some(scene.id);
                }
            }
        });
        rects.push((scene.id, row.output.rect));
    }
    if let Some(id) = activate {
        run(app, "capture.scene.activate", json!({"scene": id}));
    }
    if let Some(id) = start_rename {
        SCENE_UI.with(|c| {
            let mut state = c.borrow_mut();
            state.renaming_scene = Some(id);
            state.rename_focus = true;
        });
    }
    if end_rename {
        SCENE_UI.with(|c| c.borrow_mut().renaming_scene = None);
    }
    if let Some((id, name)) = commit_rename {
        SCENE_UI.with(|c| c.borrow_mut().renaming_scene = None);
        let name = name.trim();
        if !name.is_empty()
            && let Some(scene) = scenes.iter().find(|s| s.id == id)
            && scene.name != name
        {
            let mut updated = scene.clone();
            updated.name = name.to_string();
            if id != active_id {
                let mut list = scenes.clone();
                if let Some(slot) = list.iter_mut().find(|s| s.id == id) {
                    *slot = updated;
                }
                run(app, "capture.scenes", json!({"scenes": list, "activeScene": active_id}));
            } else {
                apply_scene_update(app, updated);
            }
        }
    }
    if !rects.is_empty() {
        let list = rects.iter().fold(Rect::NOTHING, |acc, (_, r)| acc.union(*r));
        let target = SceneDropTarget { rects: rects.clone(), list, allowed: !recording };
        if let Some(drop) = zone_target::<SceneRowDrag, _>(ui, ui.scope_id().with("capture-scene-drop"), DropZone::new(ui.layer_id(), list), &target) {
            let ids: Vec<u64> = scenes.iter().map(|s| s.id).collect();
            let next_ids = reorder_ids(&ids, drop.from_id, drop.to_slot);
            if next_ids != ids {
                let list: Vec<CaptureScene> = next_ids.iter().filter_map(|id| scenes.iter().find(|s| s.id == *id).cloned()).collect();
                run(app, "capture.scenes", json!({"scenes": list, "activeScene": active_id}));
                return;
            }
        }
    }
    if recording {
        Text::new(tl!("Switching the active scene works while recording; stop to edit scenes and layers.")).shade(Shade::Muted).show(ui);
    }
    if let Some(name) = text_input(ui, tl!("Scene name"), "capture.scene.name".into(), &active_scene.name, !recording) {
        let name = name.trim();
        if !name.is_empty() && name != active_scene.name {
            let mut updated = active_scene.clone();
            updated.name = name.to_string();
            apply_scene_update(app, updated);
        }
    }
}

fn layer_thumbnail(ui: &mut Ui, layer: &SceneLayer) {
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let (rect, _) = ui.allocate_exact_size(vec2(36.0, 22.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, egui_color(tokens.color.surface.sunken));
    match &layer.source {
        LayerSource::Color { rgba } => {
            let inner = rect.shrink(3.0);
            painter.rect_filled(inner, 1.0, Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]));
        }
        LayerSource::Capture { .. } | LayerSource::Camera { .. } | LayerSource::Text { .. } => {
            let icon = match &layer.source {
                LayerSource::Capture { .. } => "film",
                LayerSource::Camera { .. } => "video_camera",
                _ => "text",
            };
            let glyph = Rect::from_center_size(rect.center(), vec2(14.0, 14.0));
            paint_icon(&painter, &env.tokens, env.direction, glyph, &IconSpec::svg(IconId::new(icon)));
        }
    }
    if !layer.visible {
        painter.rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(0, 0, 0, 120));
    }
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, egui_color(tokens.color.line.frame)), egui::StrokeKind::Inside);
}

fn new_layer(kind: &str, scene: &CaptureScene, capture_source: String, camera_device: String) -> SceneLayer {
    let id = next_layer_id(scene);
    let (base_name, source, transform) = match kind {
        "capture" => (tl!("Screen"), LayerSource::Capture { source: capture_source }, LayerTransform::full()),
        "camera" => (tl!("Camera"), LayerSource::Camera { device: camera_device }, LayerTransform { x: 0.8, y: 0.2, width: 0.28, height: 0.28, rotation: 0.0 }),
        "color" => {
            (tl!("Color"), LayerSource::Color { rgba: [255, 255, 255, 255] }, LayerTransform { x: 0.5, y: 0.5, width: 0.25, height: 0.25, rotation: 0.0 })
        }
        _ => (
            tl!("Text"),
            LayerSource::Text {
                text: "Text".into(),
                size: 0.7,
                color: [255, 255, 255, 255],
                background: None,
                align: 1,
                bold: false,
                shadow: true,
                font: "Inter".into(),
            },
            LayerTransform { x: 0.5, y: 0.5, width: 0.45, height: 0.15, rotation: 0.0 },
        ),
    };
    SceneLayer { id, name: unique_layer_name(scene, base_name), visible: true, locked: false, source, transform, opacity: 1.0, crop: None }
}

fn edit_capture_source(app: &FilmcraftApp, ui: &mut Ui, layer: &mut SceneLayer, layer_id: u64, enabled: bool) -> bool {
    let mut changed = false;
    let LayerSource::Capture { source } = &mut layer.source else {
        return false;
    };
    let sources = app.session.capture.sources();
    let entries: Vec<_> = sources.iter().map(|s| Entry::new(s.id.clone(), format!("{} — {}", s.name, s.detail))).collect();
    let current = source.clone();
    Text::new(tl!("Capture source")).shade(Shade::Muted).show(ui);
    let key = format!("capture.layer.{layer_id}.source");
    let focus = take_focus(ui, &key);
    let mut select = Select::new(tl!("Capture source"), Bind::given(current.clone()), &entries).sizing(Sizing::FillWidth).enabled(enabled).automation_key(key);
    if focus {
        select = select.request_focus(FocusRequest::Take);
    }
    let out = select.show(ui);
    if focus {
        out.response.scroll_to_me(Some(egui::Align::Center));
    }
    if let Some(pick) = out.value().cloned()
        && pick != current
    {
        *source = pick;
        changed = true;
    }
    let crop = layer.crop.unwrap_or(Region { x: 0.0, y: 0.0, width: 1.0, height: 1.0 });
    Text::new(tlf!(
        "Crop: {x}% left, {y}% top, {w}% × {h}%",
        x = format!("{:.0}", crop.x * 100.0),
        y = format!("{:.0}", crop.y * 100.0),
        w = format!("{:.0}", crop.width * 100.0),
        h = format!("{:.0}", crop.height * 100.0)
    ))
    .shade(Shade::Muted)
    .automation_key(format!("capture.layer.{layer_id}.crop"))
    .show(ui);
    Text::new(tl!("Use the crop handles in the preview toolbar to trim this capture layer.")).shade(Shade::Muted).show(ui);
    changed
}

fn edit_camera_source(app: &FilmcraftApp, ui: &mut Ui, source: &mut LayerSource, layer_id: u64, enabled: bool) -> bool {
    let LayerSource::Camera { device } = source else {
        return false;
    };
    let cameras = app.session.capture.camera_sources();
    let mut entries = vec![Entry::new(String::new(), tl!("Default camera").to_string())];
    entries.extend(cameras.iter().map(|c| Entry::new(c.id.clone(), format!("{} — {}", c.name, c.detail))));
    let current = device.clone();
    Text::new(tl!("Camera")).shade(Shade::Muted).show(ui);
    let key = format!("capture.layer.{layer_id}.camera");
    let focus = take_focus(ui, &key);
    let mut select = Select::new(tl!("Camera"), Bind::given(current.clone()), &entries).sizing(Sizing::FillWidth).enabled(enabled).automation_key(key);
    if focus {
        select = select.request_focus(FocusRequest::Take);
    }
    let out = select.show(ui);
    if focus {
        out.response.scroll_to_me(Some(egui::Align::Center));
    }
    if let Some(pick) = out.value().cloned()
        && pick != current
    {
        *device = pick;
        return true;
    }
    false
}

fn edit_text_properties(ui: &mut Ui, layer_id: u64, source: &mut LayerSource, enabled: bool) -> bool {
    let LayerSource::Text { text, size, color, background, align, bold, shadow, font } = source else {
        return false;
    };
    let mut changed = false;
    Text::new(tl!("Text")).shade(Shade::Muted).show(ui);
    let out = TextField::new(tl!("Text"), Bind::given(text.clone()).policy(EditPolicy::OnCommit))
        .lines(2)
        .max_lines(4)
        .enabled(enabled)
        .automation_key(format!("capture.layer.{layer_id}.text"))
        .show(ui);
    if let Some(value) = out.events.committed()
        && value.as_str() != text.as_str()
    {
        *text = value.clone();
        changed = true;
    }
    if let Some(value) = color_input(ui, tl!("Text color"), format!("capture.layer.{layer_id}.textColor"), *color, enabled) {
        *color = value;
        changed = true;
    }
    let bg = text_input(ui, tl!("Background"), format!("capture.layer.{layer_id}.background"), &background.map(rgba_hex).unwrap_or_default(), enabled);
    if let Some(value) = bg {
        if value.trim().is_empty() {
            if background.is_some() {
                *background = None;
                changed = true;
            }
        } else if let Some(c) = parse_rgba(&value)
            && *background != Some(c)
        {
            *background = Some(c);
            changed = true;
        }
    }
    if let Some(value) = text_input(ui, tl!("Font"), format!("capture.layer.{layer_id}.font"), font, enabled) {
        let value = value.trim();
        if !value.is_empty() && value != font {
            *font = value.to_string();
            changed = true;
        }
    }
    if let Some(value) = number_input(ui, tl!("Text size (%)"), format!("capture.layer.{layer_id}.textSize"), *size, 100.0, enabled) {
        *size = value;
        changed = true;
    }
    if Button::new(if *bold { tl!("Bold: On") } else { tl!("Bold: Off") })
        .variant(if *bold { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(enabled)
        .automation_key(format!("capture.layer.{layer_id}.bold"))
        .show(ui)
        .clicked()
    {
        *bold = !*bold;
        changed = true;
    }
    if Button::new(if *shadow { tl!("Shadow: On") } else { tl!("Shadow: Off") })
        .variant(if *shadow { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(enabled)
        .automation_key(format!("capture.layer.{layer_id}.shadow"))
        .show(ui)
        .clicked()
    {
        *shadow = !*shadow;
        changed = true;
    }
    let align_label = match *align {
        0 => tl!("Align: Left"),
        2 => tl!("Align: Right"),
        _ => tl!("Align: Center"),
    };
    if Button::new(align_label).enabled(enabled).automation_key(format!("capture.layer.{layer_id}.align")).show(ui).clicked() {
        *align = (*align + 1) % 3;
        changed = true;
    }
    changed
}

fn edit_layer_source(app: &FilmcraftApp, ui: &mut Ui, layer: &mut SceneLayer, layer_id: u64, enabled: bool) -> bool {
    match &mut layer.source {
        LayerSource::Capture { .. } => edit_capture_source(app, ui, layer, layer_id, enabled),
        LayerSource::Camera { .. } => edit_camera_source(app, ui, &mut layer.source, layer_id, enabled),
        LayerSource::Color { rgba } => {
            if let Some(c) = color_input(ui, tl!("Color"), format!("capture.layer.{layer_id}.color"), *rgba, enabled) {
                *rgba = c;
                true
            } else {
                false
            }
        }
        LayerSource::Text { .. } => edit_text_properties(ui, layer_id, &mut layer.source, enabled),
    }
}

fn layer_properties_section(app: &mut FilmcraftApp, ui: &mut Ui, scene: &CaptureScene, layer_id: u64, recording: bool) {
    let Some(idx) = scene.layers.iter().position(|l| l.id == layer_id) else {
        return;
    };
    Text::new(tl!("Layer properties")).shade(Shade::Muted).show(ui);
    let mut layer = scene.layers[idx].clone();
    let mut changed = false;
    let enabled = !recording && !layer.locked;
    if layer.locked {
        Text::new(tl!("This layer is locked. Unlock it in the layer list to edit it.")).shade(Shade::Muted).show(ui);
    }
    if let Some(name) = text_input(ui, tl!("Layer name"), format!("capture.layer.{layer_id}.name"), &layer.name, enabled) {
        let name = name.trim();
        if !name.is_empty() && name != layer.name {
            layer.name = name.to_string();
            changed = true;
        }
    }
    if edit_layer_source(app, ui, &mut layer, layer_id, enabled) {
        changed = true;
    }
    for (label, key, value, scale, field) in [
        ("X (%)", "x", layer.transform.x, 100.0f32, 0u8),
        ("Y (%)", "y", layer.transform.y, 100.0, 1),
        ("Width (%)", "width", layer.transform.width, 100.0, 2),
        ("Height (%)", "height", layer.transform.height, 100.0, 3),
        ("Rotation (°)", "rotation", layer.transform.rotation, 1.0, 4),
        ("Opacity (%)", "opacity", layer.opacity, 100.0, 5),
    ] {
        if let Some(v) = number_input(ui, label, format!("capture.layer.{layer_id}.{key}"), value, scale, enabled) {
            match field {
                0 => layer.transform.x = v,
                1 => layer.transform.y = v,
                2 => layer.transform.width = v,
                3 => layer.transform.height = v,
                4 => layer.transform.rotation = v,
                _ => layer.opacity = v,
            }
            changed = true;
        }
    }
    if changed {
        let mut updated = scene.clone();
        updated.layers[idx] = layer;
        apply_scene_update(app, updated);
    }
}

enum LayerAction {
    Select(u64),
    ToggleVisible(usize),
    ToggleLock(usize),
    Up(usize),
    Down(usize),
    Duplicate(usize),
    Remove(usize),
}

fn layers_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool) {
    let scenes = app.session.capture.scenes();
    let active_id = app.session.capture.active_scene_id();
    let scene = scenes.iter().find(|s| s.id == active_id).cloned().unwrap_or_default();
    let selected = ensure_scene_ui(&scene);
    Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
        Text::new(tl!("Layers")).role(TypeRole::Heading).show(ui);
        Text::new(if scene.layers.len() == 1 { tl!("1 layer").to_string() } else { tlf!("{count} layers", count = scene.layers.len()) })
            .shade(Shade::Muted)
            .show(ui);
    });
    let mut query = SCENE_UI.with(|c| c.borrow().layer_filter.clone());
    let out = TextField::new(tl!("Filter layers"), Bind::bound(&mut query))
        .placeholder(tl!("Name or source"))
        .size(ControlSize::Sm)
        .sizing(Sizing::FillWidth)
        .automation_key("capture.layer.search")
        .show(ui);
    for event in &out.events {
        if let EditEvent::Update { value, .. } | EditEvent::Set { after: value, .. } | EditEvent::Commit { after: value, .. } = event {
            query = value.clone();
        }
    }
    SCENE_UI.with(|c| c.borrow_mut().layer_filter = query.clone());
    let needle = query.trim().to_lowercase();
    let mut rects: Vec<(u64, Rect)> = Vec::new();
    let mut action: Option<LayerAction> = None;
    let mut start_rename: Option<u64> = None;
    let mut commit_rename: Option<(u64, String)> = None;
    let mut end_rename = false;
    for idx in (0..scene.layers.len()).rev() {
        let layer = &scene.layers[idx];
        if !needle.is_empty() {
            let name = layer.name.to_lowercase();
            let kind = match &layer.source {
                LayerSource::Capture { .. } => "capture",
                LayerSource::Camera { .. } => "camera",
                LayerSource::Color { .. } => "color",
                LayerSource::Text { .. } => "text",
            };
            if !name.contains(&needle) && !kind.contains(&needle) {
                continue;
            }
        }
        let is_selected = selected == Some(layer.id);
        let renaming = SCENE_UI.with(|c| c.borrow().renaming_layer == Some(layer.id));
        let rename_focus = SCENE_UI.with(|c| c.borrow().rename_focus);
        let row = Row::new().fill_width().show(ui, |ui, _| {
            IconButton::new(IconSpec::svg(IconId::new("move")))
                .label(tl!("Drag to reorder layer"))
                .tooltip(tl!("Drag to reorder layer"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording && !layer.locked && needle.is_empty())
                .automation_key(format!("capture.layer.drag.{}", layer.id))
                .drag_source(LayerRowDrag { id: layer.id }, DragPreview::Badge(layer.name.clone().into()))
                .show(ui);
            layer_thumbnail(ui, layer);
            if renaming {
                let field = TextField::new(tl!("Layer name"), Bind::given(layer.name.clone()).policy(EditPolicy::OnCommit))
                    .select_on_focus()
                    .submits()
                    .sizing(Sizing::FillWidth)
                    .size(ControlSize::Sm)
                    .enabled(!recording)
                    .automation_key(format!("capture.layer.rename.{}", layer.id));
                let field = if rename_focus { field.request_focus(FocusRequest::Take) } else { field };
                let out = field.show(ui);
                if out.response.has_focus() {
                    SCENE_UI.with(|c| c.borrow_mut().rename_focus = false);
                }
                if let Some(text) = out.events.committed() {
                    commit_rename = Some((layer.id, text.to_string()));
                } else if out.escaped || (!rename_focus && out.text_lost_focus) {
                    end_rename = true;
                }
            } else {
                let out = Button::new(layer.name.clone())
                    .variant(if is_selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                    .size(ControlSize::Sm)
                    .sizing(Sizing::FillWidth)
                    .automation_key(format!("capture.layer.{}", layer.id))
                    .show(ui);
                let clicks = out.clicks;
                let clicked = out.clicked();
                let double = clicks >= 2
                    || (clicked
                        && (ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary))
                            || row_click_double(RowClick::Layer(layer.id), ui.ctx().cumulative_frame_nr())));
                if double {
                    action = Some(LayerAction::Select(layer.id));
                    start_rename = Some(layer.id);
                } else if clicked {
                    action = Some(LayerAction::Select(layer.id));
                }
            }
            let visible_label = if layer.visible { tl!("Hide layer") } else { tl!("Show layer") };
            if IconButton::new(IconSpec::svg(IconId::new(if layer.visible { "eye" } else { "eye_off" })))
                .label(visible_label)
                .tooltip(visible_label)
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .selected(layer.visible)
                .enabled(!recording)
                .automation_key(format!("capture.layer.visible.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::ToggleVisible(idx));
            }
            let lock_label = if layer.locked { tl!("Unlock layer") } else { tl!("Lock layer") };
            if IconButton::new(IconSpec::svg(IconId::new(if layer.locked { "lock_filled" } else { "lock_open" })))
                .label(lock_label)
                .tooltip(lock_label)
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .selected(layer.locked)
                .enabled(!recording)
                .automation_key(format!("capture.layer.lock.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::ToggleLock(idx));
            }
            let can_up = idx + 1 < scene.layers.len();
            let can_down = idx > 0;
            if IconButton::new(IconSpec::svg(IconId::new("arrow_up")))
                .label(tl!("Move layer up"))
                .tooltip(tl!("Move layer up"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording && !layer.locked && can_up)
                .automation_key(format!("capture.layer.up.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::Up(idx));
            }
            if IconButton::new(IconSpec::svg(IconId::new("arrow_down")))
                .label(tl!("Move layer down"))
                .tooltip(tl!("Move layer down"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording && !layer.locked && can_down)
                .automation_key(format!("capture.layer.down.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::Down(idx));
            }
            if IconButton::new(IconSpec::svg(IconId::new("copy")))
                .label(tl!("Duplicate layer"))
                .tooltip(tl!("Duplicate layer"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording && !layer.locked)
                .automation_key(format!("capture.layer.duplicate.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::Duplicate(idx));
            }
            if IconButton::new(IconSpec::svg(IconId::new("trash")))
                .label(tl!("Remove layer"))
                .tooltip(tl!("Remove layer"))
                .glyphs(GlyphRole::Tool)
                .size(ControlSize::Sm)
                .enabled(!recording && !layer.locked)
                .automation_key(format!("capture.layer.remove.{}", layer.id))
                .show(ui)
                .clicked()
            {
                action = Some(LayerAction::Remove(idx));
            }
        });
        rects.push((layer.id, row.output.rect));
    }
    let hovered = ui.ctx().pointer_hover_pos().and_then(|p| rects.iter().find(|(_, r)| r.contains(p)).map(|(id, _)| *id));
    SCENE_UI.with(|c| c.borrow_mut().hovered_layer = hovered);
    if rects.is_empty() {
        let message = if scene.layers.is_empty() { tl!("Add a layer to build the scene.") } else { tl!("No layers match the filter.") };
        Text::new(message).shade(Shade::Muted).show(ui);
    }
    if let Some(id) = start_rename {
        SCENE_UI.with(|c| {
            let mut state = c.borrow_mut();
            state.renaming_layer = Some(id);
            state.selected_layer = Some(id);
            state.rename_focus = true;
        });
    }
    if end_rename {
        SCENE_UI.with(|c| c.borrow_mut().renaming_layer = None);
    }
    if let Some((id, name)) = commit_rename {
        SCENE_UI.with(|c| c.borrow_mut().renaming_layer = None);
        let name = name.trim();
        if !name.is_empty()
            && let Some(layer) = scene.layers.iter().find(|l| l.id == id)
            && layer.name != name
        {
            let mut updated = scene.clone();
            if let Some(slot) = updated.layers.iter_mut().find(|l| l.id == id) {
                slot.name = name.to_string();
            }
            apply_scene_update(app, updated);
            return;
        }
    }
    if let Some(action) = action {
        match action {
            LayerAction::Select(id) => {
                SCENE_UI.with(|cell| cell.borrow_mut().selected_layer = Some(id));
                if !recording {
                    INSPECTOR_TAB.with(|c| *c.borrow_mut() = InspectorTab::Setup);
                    SETUP_GROUP.with(|c| *c.borrow_mut() = SetupGroup::Layer);
                    open_setup_section(app, SetupSection::Layer);
                    queue_scroll(ui, SetupSection::Layer.key());
                }
            }
            LayerAction::ToggleVisible(idx) => {
                let mut updated = scene.clone();
                updated.layers[idx].visible = !updated.layers[idx].visible;
                apply_scene_update(app, updated);
            }
            LayerAction::ToggleLock(idx) => {
                let mut updated = scene.clone();
                updated.layers[idx].locked = !updated.layers[idx].locked;
                let id = updated.layers[idx].id;
                if updated.layers[idx].locked {
                    SCENE_UI.with(|cell| {
                        let mut state = cell.borrow_mut();
                        if state.crop_layer == Some(id) {
                            state.crop_layer = None;
                        }
                        if state.selected_layer == Some(id) {
                            state.drag = None;
                        }
                    });
                }
                apply_scene_update(app, updated);
            }
            LayerAction::Up(idx) => {
                if idx + 1 < scene.layers.len() && !scene.layers[idx].locked {
                    let mut updated = scene.clone();
                    updated.layers.swap(idx, idx + 1);
                    apply_scene_update(app, updated);
                }
            }
            LayerAction::Down(idx) => {
                if idx > 0 && !scene.layers[idx].locked {
                    let mut updated = scene.clone();
                    updated.layers.swap(idx, idx - 1);
                    apply_scene_update(app, updated);
                }
            }
            LayerAction::Duplicate(idx) => {
                let mut updated = scene.clone();
                let mut dup = updated.layers[idx].clone();
                dup.id = next_layer_id(&scene);
                dup.name = unique_layer_name(&scene, &format!("{} copy", scene.layers[idx].name));
                dup.locked = false;
                let new_id = dup.id;
                updated.layers.insert(idx + 1, dup);
                SCENE_UI.with(|cell| cell.borrow_mut().selected_layer = Some(new_id));
                apply_scene_update(app, updated);
            }
            LayerAction::Remove(idx) => {
                let mut updated = scene.clone();
                let removed_id = scene.layers[idx].id;
                updated.layers.remove(idx);
                if selected == Some(removed_id) {
                    SCENE_UI.with(|cell| cell.borrow_mut().selected_layer = updated.layers.last().map(|l| l.id));
                }
                apply_scene_update(app, updated);
            }
        }
        return;
    }
    if !rects.is_empty() {
        let list = rects.iter().fold(Rect::NOTHING, |acc, (_, r)| acc.union(*r));
        let target = LayerDropTarget { rects: rects.clone(), list, allowed: !recording && needle.is_empty() };
        if let Some(drop) = zone_target::<LayerRowDrag, _>(ui, ui.scope_id().with("capture-layer-drop"), DropZone::new(ui.layer_id(), list), &target) {
            let display_ids: Vec<u64> = scene.layers.iter().rev().map(|l| l.id).collect();
            let next_display = reorder_ids(&display_ids, drop.from_id, drop.to_slot);
            if next_display != display_ids {
                let mut updated = scene.clone();
                updated.layers = next_display.iter().rev().filter_map(|id| scene.layers.iter().find(|l| l.id == *id).cloned()).collect();
                apply_scene_update(app, updated);
                return;
            }
        }
    }
    let capture_source = scene
        .layers
        .iter()
        .rev()
        .find_map(|l| if let LayerSource::Capture { source } = &l.source { Some(source.clone()) } else { None })
        .unwrap_or_else(|| "synthetic".into());
    let camera_device = app.session.capture.settings.camera_device.clone();
    let add_entries = vec![
        Entry::new("capture".to_string(), tl!("Screen or window").to_string()),
        Entry::new("camera".to_string(), tl!("Camera").to_string()),
        Entry::new("color".to_string(), tl!("Color").to_string()),
        Entry::new("text".to_string(), tl!("Text").to_string()),
    ];
    let focus = take_focus(ui, "capture.layer.add");
    let mut add_select = Select::new(tl!("Add layer"), Bind::given(String::new()), &add_entries)
        .placeholder(tl!("Add layer"))
        .sizing(Sizing::FillWidth)
        .enabled(!recording)
        .automation_key("capture.layer.add");
    if focus {
        add_select = add_select.request_focus(FocusRequest::Take);
    }
    let add_out = add_select.show(ui);
    if focus {
        add_out.response.scroll_to_me(Some(egui::Align::Center));
    }
    let add_kind = add_out.value().cloned();
    if let Some(kind) = add_kind {
        let layer = new_layer(&kind, &scene, capture_source, camera_device);
        let id = layer.id;
        let mut updated = scene.clone();
        updated.layers.push(layer);
        SCENE_UI.with(|cell| {
            let mut state = cell.borrow_mut();
            state.selected_layer = Some(id);
            state.crop_layer = None;
        });
        apply_scene_update(app, updated);
    }
}

fn left_panel(app: &mut FilmcraftApp, ui: &mut Ui, status: &Value) {
    let recording = app.session.capture.recording();
    scenes_section(app, ui, recording);
    Divider::horizontal().show(ui);
    layers_section(app, ui, recording);
    Divider::horizontal().show(ui);
    recent_takes_section(app, ui, recording, status);
}

enum TakeAction {
    OpenSequence(u64),
    Reveal(String),
    ReuseSettings(Value),
}

fn recent_takes_section(app: &mut FilmcraftApp, ui: &mut Ui, recording: bool, status: &Value) {
    let due = RECOVERIES.with(|c| c.borrow().at.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)));
    if due {
        let items = app.session.execute("capture.recoveries", json!({})).ok().and_then(|v| v["recoveries"].as_array().cloned()).unwrap_or_default();
        RECOVERIES.with(|c| {
            let mut c = c.borrow_mut();
            c.at = Some(Instant::now());
            c.items = items;
        });
    }
    let recoveries = RECOVERIES.with(|c| c.borrow().items.clone());
    Text::new(tl!("Recent takes")).role(TypeRole::Heading).show(ui);
    let mut recover_action: Option<(String, Value)> = None;
    let mut discard_action: Option<String> = None;
    let mut refresh = false;
    for (i, item) in recoveries.iter().enumerate() {
        let manifest = item["manifest"].as_str().unwrap_or("").to_string();
        let seconds = item["seconds"].as_f64().unwrap_or(0.0);
        let segments = item["segments"].as_u64().unwrap_or(0);
        let expanded = RECOVERIES.with(|c| c.borrow().expanded.as_deref() == Some(manifest.as_str()));
        Stack::new().fill_width().show(ui, |ui, _| {
            Text::new(tlf!("Interrupted capture: {seconds} s, {segments} segment(s)", seconds = format!("{:.1}", seconds), segments = segments))
                .tone(Tone::Warn)
                .show(ui);
            if expanded {
                let inspection = RECOVERIES.with(|c| c.borrow().inspected.get(&manifest).cloned());
                let segments_list = inspection.as_ref().and_then(|v| v["segments"].as_array()).cloned().unwrap_or_default();
                let selected = RECOVERIES.with(|c| c.borrow().selected.get(&manifest).cloned().unwrap_or_default());
                for seg in &segments_list {
                    let idx = seg["index"].as_u64().unwrap_or(0) as usize;
                    let kind = seg["kind"].as_str().unwrap_or("");
                    let path = seg["path"].as_str().unwrap_or("");
                    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
                    let frames = seg["frames"].as_u64().unwrap_or(0);
                    let reason = seg["reason"].as_str().unwrap_or("");
                    let badge = match kind {
                        "complete" => tl!("Complete").to_string(),
                        "partial" => tl!("Recovered partial").to_string(),
                        _ => tl!("Unreadable").to_string(),
                    };
                    let checked = selected.contains(&idx);
                    let enabled = seg["recoverable"].as_bool().unwrap_or(false) && !recording;
                    let mut on = checked;
                    let changed = Checkbox::new(Bind::bound(&mut on))
                        .label(tlf!("{name} · {frames} frames · {badge}", name = name, frames = frames, badge = badge))
                        .enabled(enabled)
                        .automation_key(format!("capture.recovery.segment.{idx}.toggle"))
                        .show(ui);
                    crate::automation::access_region(
                        ui,
                        &format!("capture.recovery.segment.{idx}"),
                        ui.min_rect(),
                        &tlf!("Segment {idx} {badge}", idx = idx, badge = badge),
                    );
                    if changed.value().is_some() {
                        RECOVERIES.with(|c| {
                            let mut state = c.borrow_mut();
                            let set = state.selected.entry(manifest.clone()).or_default();
                            if on {
                                set.insert(idx);
                            } else {
                                set.remove(&idx);
                            }
                        });
                    }
                    if !reason.is_empty() {
                        Text::new(tlf!("Reason: {reason}", reason = reason)).shade(Shade::Muted).show(ui);
                    }
                }
            }
            Row::new().wrap(true).show(ui, |ui, _| {
                let inspect_key = if i == 0 { "capture.recovery.inspect".to_string() } else { format!("capture.recovery.inspect.{i}") };
                if Button::new(if expanded { tl!("Hide segments") } else { tl!("Inspect") })
                    .size(ControlSize::Sm)
                    .automation_key(inspect_key)
                    .show(ui)
                    .clicked()
                {
                    if expanded {
                        RECOVERIES.with(|c| c.borrow_mut().expanded = None);
                    } else {
                        let inspected = run(app, "capture.recovery.inspect", json!({"manifest": manifest}));
                        if let Some(doc) = inspected {
                            let defaults: std::collections::BTreeSet<usize> = doc["segments"]
                                .as_array()
                                .map(|list| {
                                    list.iter()
                                        .filter(|s| s["recoverable"].as_bool() == Some(true))
                                        .filter_map(|s| s["index"].as_u64().map(|n| n as usize))
                                        .collect()
                                })
                                .unwrap_or_default();
                            RECOVERIES.with(|c| {
                                let mut state = c.borrow_mut();
                                state.expanded = Some(manifest.clone());
                                state.inspected.insert(manifest.clone(), doc);
                                state.selected.insert(manifest.clone(), defaults);
                            });
                        }
                    }
                }
                if Button::new(tl!("Recover selected"))
                    .variant(craft::theme::Variant::PRIMARY)
                    .size(ControlSize::Sm)
                    .enabled(!recording)
                    .automation_key(format!("capture.recovery.{i}.recover"))
                    .show(ui)
                    .clicked()
                {
                    let sel = RECOVERIES.with(|c| c.borrow().selected.get(&manifest).cloned().unwrap_or_default());
                    let doc = RECOVERIES.with(|c| c.borrow().inspected.get(&manifest).cloned());
                    let mut params = json!({"manifest": manifest});
                    if let Some(doc) = doc
                        && doc["segments"].as_array().is_some()
                    {
                        let complete_max = doc["completeSegments"].as_u64().unwrap_or(0) as usize;
                        let chosen: Vec<usize> = sel.iter().copied().filter(|idx| *idx < complete_max).collect();
                        params["segments"] = json!(chosen);
                        params["partial"] = json!(sel.iter().any(|idx| *idx >= complete_max));
                    }
                    recover_action = Some((manifest.clone(), params));
                }
                if Button::new(tl!("Discard"))
                    .variant(craft::theme::Variant::GHOST)
                    .size(ControlSize::Sm)
                    .enabled(!recording)
                    .automation_key(format!("capture.recovery.{i}.discard"))
                    .show(ui)
                    .clicked()
                {
                    RECOVERIES.with(|c| c.borrow_mut().confirm_discard = Some(manifest.clone()));
                }
            });
            let confirming = RECOVERIES.with(|c| c.borrow().confirm_discard.as_deref() == Some(manifest.as_str()));
            if confirming {
                Row::new().wrap(true).show(ui, |ui, _| {
                    Text::new(tl!("Discard this interrupted capture and its files?")).tone(Tone::Warn).show(ui);
                    if Button::new(tl!("Confirm discard"))
                        .variant(craft::theme::Variant::DANGER)
                        .size(ControlSize::Sm)
                        .enabled(!recording)
                        .automation_key("capture.recovery.confirm")
                        .show(ui)
                        .clicked()
                    {
                        discard_action = Some(manifest.clone());
                        RECOVERIES.with(|c| c.borrow_mut().confirm_discard = None);
                    }
                });
            }
        });
    }
    if let Some((_, params)) = recover_action {
        if let Some(v) = run(app, "capture.recover", params) {
            let seq = v["sequence"].as_u64().unwrap_or(0);
            let count = v["segments"].as_u64().unwrap_or(0);
            app.ui.status = tlf!("Capture recovered: {count} segment(s) into sequence {seq}", count = count, seq = seq);
        }
        refresh = true;
    }
    if let Some(manifest) = discard_action {
        let _ = run(app, "capture.recover", json!({"manifest": manifest, "discard": true}));
        refresh = true;
    }
    if refresh {
        RECOVERIES.with(|c| {
            let mut c = c.borrow_mut();
            c.at = None;
            c.items.clear();
            c.expanded = None;
            c.inspected.clear();
            c.selected.clear();
        });
    }
    let recent: Vec<Value> = match status["recent"].as_array() {
        Some(list) if !list.is_empty() => list.clone(),
        _ => status["last"].as_object().map(|_| vec![status["last"].clone()]).unwrap_or_default(),
    };
    if recent.is_empty() && recoveries.is_empty() {
        Text::new(tl!("No takes yet. Start a recording to see it here.")).shade(Shade::Muted).show(ui);
        return;
    }
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let well = egui_color(tokens.color.surface.sunken);
    let border = egui_color(tokens.color.line.frame);
    let mut action: Option<TakeAction> = None;
    for (i, take) in recent.iter().enumerate() {
        let path = take["path"].as_str().unwrap_or("").to_string();
        let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
        let frames = take["frames"].as_u64().unwrap_or(0);
        let fps = take["fps"].as_u64().unwrap_or(30).max(1);
        let width = take["width"].as_u64().unwrap_or(0);
        let height = take["height"].as_u64().unwrap_or(0);
        let duration_ticks = take["duration"].as_i64().unwrap_or(0) as f64 / filmcraft_time::TICKS_PER_SECOND as f64;
        let secs = if duration_ticks > 0.0 { duration_ticks } else { frames as f64 / fps as f64 };
        let meta = tlf!("{seconds} s · {width}×{height} · {fps} fps", seconds = format!("{:.1}", secs), width = width, height = height, fps = fps);
        let thumbnail = take["item"].as_u64().and_then(|item| app.thumbnail(ui.ctx(), filmcraft_project::ItemId(item), filmcraft_time::Tick::ZERO, 96));
        Stack::new().fill_width().show(ui, |ui, _| {
            Row::new().fill_width().show(ui, |ui, _| {
                let (rect, _) = ui.allocate_exact_size(vec2(64.0, 36.0), Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 2.0, well);
                if let Some((id, size)) = thumbnail {
                    let aspect = (size.x / size.y.max(1.0)).max(0.1);
                    let fit_w = rect.height() * aspect;
                    let (w, h) = if fit_w <= rect.width() { (fit_w, rect.height()) } else { (rect.width(), rect.width() / aspect) };
                    let picture = Rect::from_center_size(rect.center(), vec2(w, h));
                    painter.image(id, picture, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                } else {
                    let glyph = Rect::from_center_size(rect.center(), vec2(18.0, 18.0));
                    paint_icon(&painter, &env.tokens, env.direction, glyph, &IconSpec::svg(IconId::new("film")));
                }
                painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
                Stack::new().fill_width().show(ui, |ui, _| {
                    Text::new(name.clone()).show(ui);
                    Text::new(meta.clone()).shade(Shade::Muted).show(ui);
                });
            });
            Row::new().wrap(true).show(ui, |ui, _| {
                let has_sequence = take["sequence"].as_u64().is_some();
                if IconButton::new(IconSpec::svg(IconId::new("open")))
                    .label(tl!("Open sequence"))
                    .tooltip(tl!("Open sequence"))
                    .glyphs(GlyphRole::Tool)
                    .size(ControlSize::Sm)
                    .enabled(has_sequence && !recording)
                    .automation_key(format!("capture.take.{i}.open"))
                    .show(ui)
                    .clicked()
                    && let Some(seq) = take["sequence"].as_u64()
                {
                    action = Some(TakeAction::OpenSequence(seq));
                }
                if IconButton::new(IconSpec::svg(IconId::new("folder_open")))
                    .label(tl!("Reveal in Finder"))
                    .tooltip(tl!("Reveal in Finder"))
                    .glyphs(GlyphRole::Tool)
                    .size(ControlSize::Sm)
                    .enabled(!path.is_empty())
                    .automation_key(format!("capture.take.{i}.reveal"))
                    .show(ui)
                    .clicked()
                {
                    action = Some(TakeAction::Reveal(path.clone()));
                }
                let reuse_label = tl!("Reuse settings");
                if IconButton::new(IconSpec::svg(IconId::new("refresh")))
                    .label(reuse_label)
                    .tooltip(reuse_label)
                    .glyphs(GlyphRole::Tool)
                    .size(ControlSize::Sm)
                    .enabled(take["settings"].is_object() && !recording)
                    .automation_key(format!("capture.take.{i}.reuse"))
                    .show(ui)
                    .clicked()
                {
                    action = Some(TakeAction::ReuseSettings(take["settings"].clone()));
                }
            });
        });
    }
    if let Some(action) = action {
        match action {
            TakeAction::OpenSequence(seq) => {
                if run(app, "sequence.open", json!({"item": seq})).is_some() {
                    app.ui.status = tlf!("Opened sequence #{seq}", seq = seq);
                }
            }
            TakeAction::Reveal(path) => request_open(ui.ctx(), OpenRequest::Reveal(PathBuf::from(path))),
            TakeAction::ReuseSettings(settings) => {
                if run(app, "capture.settings", settings).is_some() {
                    app.ui.status = tl!("Capture settings reused from the take").to_string();
                }
            }
        }
    }
}

fn shortcuts_panel(app: &mut FilmcraftApp, ui: &mut Ui) {
    let shortcuts = app.session.prefs.capture.shortcuts.clone();
    let rows = [
        (tl!("Start"), "capture.shortcuts.start", "start", shortcuts.start.clone()),
        (tl!("Pause / Resume"), "capture.shortcuts.pauseResume", "pauseResume", shortcuts.pause_resume.clone()),
        (tl!("Stop"), "capture.shortcuts.stop", "stop", shortcuts.stop.clone()),
        (tl!("Discard"), "capture.shortcuts.discard", "discard", shortcuts.discard.clone()),
        (tl!("Next scene"), "capture.shortcuts.nextScene", "nextScene", shortcuts.next_scene.clone()),
        (tl!("Previous scene"), "capture.shortcuts.previousScene", "previousScene", shortcuts.previous_scene.clone()),
        (tl!("Mark"), "capture.shortcuts.marker", "marker", shortcuts.marker.clone()),
    ];
    for (label, key, param, value) in rows {
        let out = TextField::new(label, Bind::given(value.clone()).policy(EditPolicy::OnCommit)).automation_key(key).show(ui);
        if let Some(text) = out.events.committed() {
            let text = text.trim();
            if text != value.trim() {
                run(app, "capture.shortcuts", json!({param: text}));
            }
        }
    }
    Text::new(tl!("Chords like Cmd+Shift+9; leave a field empty to turn it off.")).shade(Shade::Muted).show(ui);
}

fn camera_panel(app: &mut FilmcraftApp, ui: &mut Ui) {
    let settings = app.session.capture.settings.clone();
    let camera_sources = app.session.capture.camera_sources();
    let recording = app.session.capture.recording();
    let mut camera = settings.camera;
    let focus = take_focus(ui, "capture.camera");
    let mut checkbox = Checkbox::new(Bind::bound(&mut camera)).label(tl!("Record camera")).automation_key("capture.camera");
    if focus {
        checkbox = checkbox.request_focus(FocusRequest::Take);
    }
    let changed = checkbox.show(ui);
    if focus {
        changed.response.scroll_to_me(Some(egui::Align::Center));
    }
    if changed.value().is_some() {
        run(app, "capture.settings", json!({"camera": camera}));
    }
    if !settings.camera {
        return;
    }
    for cam in &camera_sources {
        let selected = settings.camera_device == cam.id || (settings.camera_device.is_empty() && cam.id == "synthetic");
        let key = format!("capture.camera.device.{}", cam.id.replace(':', "."));
        if Button::new(format!("{} — {}", cam.name, cam.detail))
            .variant(if selected { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
            .enabled(!recording)
            .automation_key(key)
            .show(ui)
            .clicked()
        {
            run(app, "capture.settings", json!({"cameraDevice": cam.id}));
        }
    }
    let corner_label = match settings.camera_corner.as_str() {
        "topLeft" => tl!("Camera corner: top left"),
        "bottomRight" => tl!("Camera corner: bottom right"),
        "bottomLeft" => tl!("Camera corner: bottom left"),
        _ => tl!("Camera corner: top right"),
    };
    if Button::new(corner_label).enabled(!recording).automation_key("capture.camera.corner").show(ui).clicked() {
        let next = match settings.camera_corner.as_str() {
            "topRight" => "topLeft",
            "topLeft" => "bottomLeft",
            "bottomLeft" => "bottomRight",
            _ => "topRight",
        };
        run(app, "capture.settings", json!({"cameraCorner": next}));
    }
    if Button::new(tlf!("Camera size {percent}%", percent = settings.camera_size.round() as i32))
        .enabled(!recording)
        .automation_key("capture.camera.size")
        .show(ui)
        .clicked()
    {
        let next = match settings.camera_size.round() as i32 {
            n if n < 20 => 24.0,
            n if n < 30 => 33.0,
            n if n < 40 => 40.0,
            _ => 15.0,
        };
        run(app, "capture.settings", json!({"cameraSize": next}));
    }
    if Button::new(tlf!("Camera quality {percent}%", percent = settings.camera_quality))
        .enabled(!recording)
        .automation_key("capture.camera.quality")
        .show(ui)
        .clicked()
    {
        let next = [60u8, 70, 80, 90, 95].into_iter().find(|q| *q > settings.camera_quality).unwrap_or(60);
        run(app, "capture.settings", json!({"cameraQuality": next}));
    }
    // Camera background (person matte): unavailable when the host has no segmentation backend.
    let matte_ok = app.session.capture.matte_availability();
    let matte_label = match settings.camera_matte.as_str() {
        "blur" => tl!("Camera background: Blur"),
        "remove" => tl!("Camera background: Replace"),
        _ => tl!("Camera background: Off"),
    };
    if Button::new(matte_label).enabled(!recording && matte_ok.is_ok()).automation_key("capture.camera.matte").show(ui).clicked() {
        let next = match settings.camera_matte.as_str() {
            "off" => "blur",
            "blur" => "remove",
            _ => "off",
        };
        if let Err(e) = run(app, "capture.settings", json!({"cameraMatte": next})).ok_or_else(|| "camera matte unavailable".to_string()) {
            app.ui.status = e;
        }
    }
    if matte_ok.is_ok() && settings.camera_matte != "off" {
        if Button::new(tlf!("Camera matte blur {strength}", strength = settings.camera_matte_blur.round() as i32))
            .enabled(!recording)
            .automation_key("capture.camera.matteBlur")
            .show(ui)
            .clicked()
        {
            let next = next_step(f64::from(settings.camera_matte_blur), &[15.0, 30.0, 50.0, 80.0]);
            run(app, "capture.settings", json!({"cameraMatteBlur": next}));
        }
        let colors = [[0.06f64, 0.08, 0.12, 1.0], [0.1, 0.35, 0.65, 1.0], [0.12, 0.5, 0.3, 1.0], [0.7, 0.15, 0.2, 1.0]];
        if Button::new(tl!("Camera matte color")).enabled(!recording).automation_key("capture.camera.matteColor").show(ui).clicked() {
            let cur = settings.camera_matte_background;
            let idx = colors.iter().position(|c| (c[0] as f32 - cur[0]).abs() < 0.02 && (c[1] as f32 - cur[1]).abs() < 0.02).unwrap_or(0);
            run(app, "capture.settings", json!({"cameraMatteBackground": colors[(idx + 1) % colors.len()]}));
        }
    }
    if let Err(reason) = matte_ok {
        Text::new(tlf!("Camera background unavailable: {reason}", reason = reason)).shade(Shade::Muted).automation_key("capture.camera.matteReason").show(ui);
    }
}

fn layer_center(t: &LayerTransform, content: Rect) -> Pos2 {
    pos2(content.min.x + t.x * content.width(), content.min.y + t.y * content.height())
}

fn layer_corners(t: &LayerTransform, content: Rect) -> [Pos2; 4] {
    let c = layer_center(t, content);
    let hw = t.width * content.width() * 0.5;
    let hh = t.height * content.height() * 0.5;
    let (sin, cos) = t.rotation.to_radians().sin_cos();
    [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)].map(|(lx, ly)| pos2(c.x + lx * cos - ly * sin, c.y + lx * sin + ly * cos))
}

fn layer_hit(t: &LayerTransform, p: Pos2, content: Rect) -> bool {
    let c = layer_center(t, content);
    let rx = p.x - c.x;
    let ry = p.y - c.y;
    let (sin, cos) = t.rotation.to_radians().sin_cos();
    let lx = rx * cos + ry * sin;
    let ly = -rx * sin + ry * cos;
    let u = lx / (t.width * content.width()) + 0.5;
    let v = ly / (t.height * content.height()) + 0.5;
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
}

fn rotate_handle(corners: &[Pos2; 4], content: Rect) -> Pos2 {
    let center = pos2((corners[0].x + corners[2].x) * 0.5, (corners[0].y + corners[2].y) * 0.5);
    let top = pos2((corners[0].x + corners[1].x) * 0.5, (corners[0].y + corners[1].y) * 0.5);
    let dir = (top - center).normalized();
    let len = (content.height() * 0.06).max(16.0);
    top + dir * len
}

fn snap_axes(scene: &CaptureScene, exclude: u64) -> (Vec<f32>, Vec<f32>) {
    let mut xs = vec![0.0, 0.5, 1.0];
    let mut ys = vec![0.0, 0.5, 1.0];
    for layer in &scene.layers {
        if !layer.visible || layer.opacity <= 0.0 || layer.id == exclude {
            continue;
        }
        let t = layer.transform;
        let hw = t.width * 0.5;
        let hh = t.height * 0.5;
        xs.extend([t.x - hw, t.x, t.x + hw]);
        ys.extend([t.y - hh, t.y, t.y + hh]);
    }
    (xs, ys)
}

fn closest_snap(value: f32, targets: &[f32], threshold: f32) -> Option<(f32, f32)> {
    targets.iter().map(|&target| (target - value, target)).filter(|(diff, _)| diff.abs() <= threshold).min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
}

fn snap_move_transform(raw: LayerTransform, scene: &CaptureScene, layer_id: u64, content: Rect, threshold_px: f32) -> (LayerTransform, Vec<(bool, f32)>) {
    let mut t = raw;
    let mut guides = Vec::new();
    let (xs, ys) = snap_axes(scene, layer_id);
    let thx = threshold_px / content.width().max(1.0);
    let thy = threshold_px / content.height().max(1.0);
    let mut best_x: Option<(f32, f32)> = None;
    for own in [t.x - t.width * 0.5, t.x, t.x + t.width * 0.5] {
        if let Some((diff, target)) = closest_snap(own, &xs, thx)
            && best_x.is_none_or(|(bd, _)| diff.abs() < bd.abs())
        {
            best_x = Some((diff, target));
        }
    }
    if let Some((diff, target)) = best_x {
        t.x += diff;
        guides.push((true, target));
    }
    let mut best_y: Option<(f32, f32)> = None;
    for own in [t.y - t.height * 0.5, t.y, t.y + t.height * 0.5] {
        if let Some((diff, target)) = closest_snap(own, &ys, thy)
            && best_y.is_none_or(|(bd, _)| diff.abs() < bd.abs())
        {
            best_y = Some((diff, target));
        }
    }
    if let Some((diff, target)) = best_y {
        t.y += diff;
        guides.push((false, target));
    }
    (t, guides)
}

fn snap_resize_transform(
    start: &LayerTransform,
    mut t: LayerTransform,
    sx: i8,
    sy: i8,
    scene: &CaptureScene,
    layer_id: u64,
    content: Rect,
) -> (LayerTransform, Vec<(bool, f32)>) {
    let threshold_px = 8.0f32;
    let rotation = start.rotation.rem_euclid(360.0);
    if rotation.min(360.0 - rotation) > 0.01 {
        return (t, Vec::new());
    }
    let mut guides = Vec::new();
    let (xs, ys) = snap_axes(scene, layer_id);
    let thx = threshold_px / content.width().max(1.0);
    let thy = threshold_px / content.height().max(1.0);
    let fixed_x = if sx > 0 { start.x - start.width * 0.5 } else { start.x + start.width * 0.5 };
    let edge_x = if sx > 0 { t.x + t.width * 0.5 } else { t.x - t.width * 0.5 };
    if let Some((diff, target)) = closest_snap(edge_x, &xs, thx) {
        let edge = edge_x + diff;
        let width = if sx > 0 { edge - fixed_x } else { fixed_x - edge };
        if width >= 0.02 {
            t.width = width;
            t.x = (fixed_x + edge) * 0.5;
            guides.push((true, target));
        }
    }
    let fixed_y = if sy > 0 { start.y - start.height * 0.5 } else { start.y + start.height * 0.5 };
    let edge_y = if sy > 0 { t.y + t.height * 0.5 } else { t.y - t.height * 0.5 };
    if let Some((diff, target)) = closest_snap(edge_y, &ys, thy) {
        let edge = edge_y + diff;
        let height = if sy > 0 { edge - fixed_y } else { fixed_y - edge };
        if height >= 0.02 {
            t.height = height;
            t.y = (fixed_y + edge) * 0.5;
            guides.push((false, target));
        }
    }
    (t, guides)
}

fn drag_transform(drag: &LayerDrag, pointer: Pos2, scene: &CaptureScene, content: Rect) -> (LayerTransform, Option<Region>, Vec<(bool, f32)>) {
    let start = drag.start_transform;
    match drag.kind {
        LayerDragKind::Move => {
            let dx = (pointer.x - drag.start_pointer.x) / content.width().max(1.0);
            let dy = (pointer.y - drag.start_pointer.y) / content.height().max(1.0);
            let raw = LayerTransform { x: start.x + dx, y: start.y + dy, ..start };
            let (t, guides) = snap_move_transform(raw, scene, drag.layer_id, content, 8.0);
            (t, None, guides)
        }
        LayerDragKind::Resize { sx, sy } => {
            let dx = pointer.x - drag.start_pointer.x;
            let dy = pointer.y - drag.start_pointer.y;
            let (sin, cos) = start.rotation.to_radians().sin_cos();
            let local_dx = dx * cos + dy * sin;
            let local_dy = -dx * sin + dy * cos;
            let sx_f = f32::from(sx);
            let sy_f = f32::from(sy);
            let width = (start.width + sx_f * local_dx / content.width().max(1.0)).clamp(0.02, 16.0);
            let height = (start.height + sy_f * local_dy / content.height().max(1.0)).clamp(0.02, 16.0);
            let half_x = sx_f * (width - start.width) * 0.5 * content.width();
            let half_y = sy_f * (height - start.height) * 0.5 * content.height();
            let wx = half_x * cos - half_y * sin;
            let wy = half_x * sin + half_y * cos;
            let raw = LayerTransform {
                x: start.x + wx / content.width().max(1.0),
                y: start.y + wy / content.height().max(1.0),
                width,
                height,
                rotation: start.rotation,
            };
            let (t, guides) = snap_resize_transform(&start, raw, sx, sy, scene, drag.layer_id, content);
            (t, None, guides)
        }
        LayerDragKind::Rotate => {
            let c = layer_center(&start, content);
            let a0 = (drag.start_pointer.y - c.y).atan2(drag.start_pointer.x - c.x);
            let a1 = (pointer.y - c.y).atan2(pointer.x - c.x);
            let mut rotation = start.rotation + (a1 - a0).to_degrees();
            rotation = rotation.rem_euclid(360.0);
            let snapped = (rotation / 15.0).round() * 15.0;
            if (rotation - snapped).abs() <= 5.0 {
                rotation = snapped.rem_euclid(360.0);
            }
            (LayerTransform { rotation, ..start }, None, Vec::new())
        }
        LayerDragKind::Crop { sx, sy } => {
            let dx = pointer.x - drag.start_pointer.x;
            let dy = pointer.y - drag.start_pointer.y;
            let (sin, cos) = start.rotation.to_radians().sin_cos();
            let local_dx = dx * cos + dy * sin;
            let local_dy = -dx * sin + dy * cos;
            let lx = local_dx / (start.width * content.width()).max(1.0);
            let ly = local_dy / (start.height * content.height()).max(1.0);
            let c = drag.start_crop;
            let mut x0 = c.x;
            let mut x1 = c.x + c.width;
            let mut y0 = c.y;
            let mut y1 = c.y + c.height;
            let min_size = 0.02f32;
            if sx < 0 {
                x0 = (c.x + lx * c.width).clamp(0.0, x1 - min_size);
            } else if sx > 0 {
                x1 = (c.x + c.width + lx * c.width).clamp(x0 + min_size, 1.0);
            }
            if sy < 0 {
                y0 = (c.y + ly * c.height).clamp(0.0, y1 - min_size);
            } else if sy > 0 {
                y1 = (c.y + c.height + ly * c.height).clamp(y0 + min_size, 1.0);
            }
            let crop = Region { x: x0, y: y0, width: (x1 - x0).max(min_size), height: (y1 - y0).max(min_size) };
            (start, Some(crop), Vec::new())
        }
    }
}

fn crop_handle_points(corners: &[Pos2; 4]) -> [(i8, i8, Pos2); 8] {
    let mid = |a: Pos2, b: Pos2| pos2((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
    [
        (-1, -1, corners[0]),
        (1, -1, corners[1]),
        (1, 1, corners[2]),
        (-1, 1, corners[3]),
        (0, -1, mid(corners[0], corners[1])),
        (1, 0, mid(corners[1], corners[2])),
        (0, 1, mid(corners[2], corners[3])),
        (-1, 0, mid(corners[3], corners[0])),
    ]
}

fn begin_layer_drag(scene: &CaptureScene, content: Rect, p: Pos2, selected_id: Option<u64>) -> Option<(u64, LayerTransform, LayerDragKind)> {
    let crop_layer = SCENE_UI.with(|cell| cell.borrow().crop_layer);
    if let Some(sel_id) = selected_id
        && let Some(sel) = scene.layers.iter().find(|l| l.id == sel_id)
    {
        let corners = layer_corners(&sel.transform, content);
        if sel.locked {
            if layer_hit(&sel.transform, p, content) {
                return None;
            }
        } else if crop_layer == Some(sel.id) && matches!(sel.source, LayerSource::Capture { .. }) {
            for (sx, sy, at) in crop_handle_points(&corners) {
                if p.distance(at) <= 12.0 {
                    return Some((sel.id, sel.transform, LayerDragKind::Crop { sx, sy }));
                }
            }
            return None;
        } else {
            let rot = rotate_handle(&corners, content);
            if p.distance(rot) <= 12.0 {
                return Some((sel.id, sel.transform, LayerDragKind::Rotate));
            }
            for (i, corner) in corners.iter().enumerate() {
                if p.distance(*corner) <= 11.0 {
                    let (sx, sy) = match i {
                        0 => (-1, -1),
                        1 => (1, -1),
                        2 => (1, 1),
                        _ => (-1, 1),
                    };
                    return Some((sel.id, sel.transform, LayerDragKind::Resize { sx, sy }));
                }
            }
            if layer_hit(&sel.transform, p, content) {
                return Some((sel.id, sel.transform, LayerDragKind::Move));
            }
        }
    }
    scene.layers.iter().rev().find(|l| !l.locked && l.visible && l.opacity > 0.0 && layer_hit(&l.transform, p, content)).map(|l| {
        SCENE_UI.with(|cell| cell.borrow_mut().selected_layer = Some(l.id));
        (l.id, l.transform, LayerDragKind::Move)
    })
}

fn update_layer_drag(response: &egui::Response, content: Rect, scene: &CaptureScene, working: &mut CaptureScene) -> bool {
    let active_drag = SCENE_UI.with(|cell| cell.borrow().drag.clone());
    let Some(mut drag) = active_drag else {
        return false;
    };
    let mut finished = false;
    if (response.dragged() || response.drag_stopped())
        && let Some(p) = response.interact_pointer_pos()
    {
        let (transform, crop, guides) = drag_transform(&drag, p, scene, content);
        drag.current = transform;
        if let Some(crop) = crop {
            drag.current_crop = crop;
        }
        drag.moved = true;
        if let Some(layer) = working.layers.iter_mut().find(|l| l.id == drag.layer_id) {
            if matches!(drag.kind, LayerDragKind::Crop { .. }) {
                layer.crop = Some(drag.current_crop);
            } else {
                layer.transform = transform;
            }
        }
        SCENE_UI.with(|cell| {
            let mut state = cell.borrow_mut();
            state.drag = Some(drag.clone());
            state.guides = guides;
        });
    }
    if response.drag_stopped() {
        finished = drag.moved;
        SCENE_UI.with(|cell| {
            let mut state = cell.borrow_mut();
            state.drag = None;
            state.guides.clear();
        });
    }
    finished
}

#[derive(Clone, Copy)]
struct OverlayStyle {
    muted: Color32,
    accent: Color32,
    border: Color32,
    frame_stroke: f32,
}

fn draw_scene_overlay(painter: &egui::Painter, viewport: Rect, content: Rect, scene: &CaptureScene, style: &OverlayStyle) {
    let OverlayStyle { muted, accent, border, frame_stroke } = *style;
    let (selected_now, hovered_now, drag_now, guides, crop_layer) = SCENE_UI.with(|cell| {
        let state = cell.borrow();
        (state.selected_layer, state.hovered_layer, state.drag.clone(), state.guides.clone(), state.crop_layer)
    });
    let quiet_stroke = (frame_stroke * 0.5).max(1.0);
    for layer in &scene.layers {
        if !layer.visible || layer.opacity <= 0.0 || selected_now == Some(layer.id) {
            continue;
        }
        let t = drag_now.as_ref().filter(|d| d.layer_id == layer.id).map_or(layer.transform, |d| d.current);
        let corners = layer_corners(&t, content);
        for i in 0..4 {
            painter.line_segment(
                [corners[i], corners[(i + 1) % 4]],
                egui::Stroke::new(quiet_stroke, Color32::from_rgba_unmultiplied(muted.r(), muted.g(), muted.b(), 110)),
            );
        }
    }
    if let Some(hover_id) = hovered_now.filter(|id| Some(*id) != selected_now)
        && let Some(layer) = scene.layers.iter().find(|l| l.id == hover_id && l.visible && l.opacity > 0.0)
    {
        let t = drag_now.as_ref().filter(|d| d.layer_id == layer.id).map_or(layer.transform, |d| d.current);
        let corners = layer_corners(&t, content);
        let hover_stroke = (frame_stroke * 0.8).max(1.5);
        for i in 0..4 {
            painter.line_segment(
                [corners[i], corners[(i + 1) % 4]],
                egui::Stroke::new(hover_stroke, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 190)),
            );
        }
    }
    if let Some(sel_id) = selected_now
        && let Some(sel) = scene.layers.iter().find(|l| l.id == sel_id)
    {
        let t = drag_now.as_ref().filter(|d| d.layer_id == sel.id).map_or(sel.transform, |d| d.current);
        let corners = layer_corners(&t, content);
        let outline = if sel.locked { muted } else { accent };
        for i in 0..4 {
            painter.line_segment([corners[i], corners[(i + 1) % 4]], egui::Stroke::new(frame_stroke, outline));
        }
        if !sel.locked {
            if crop_layer == Some(sel.id) && matches!(sel.source, LayerSource::Capture { .. }) {
                for (_, _, at) in crop_handle_points(&corners) {
                    let r = Rect::from_center_size(at, vec2(9.0, 9.0));
                    painter.rect_filled(r, 1.0, accent);
                    painter.rect_stroke(r, 1.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
                }
            } else {
                let rot = rotate_handle(&corners, content);
                let top = pos2((corners[0].x + corners[1].x) * 0.5, (corners[0].y + corners[1].y) * 0.5);
                painter.line_segment([top, rot], egui::Stroke::new(1.5, accent));
                painter.circle_filled(rot, 5.0, accent);
                painter.circle_stroke(rot, 5.0, egui::Stroke::new(1.0, border));
                for corner in corners {
                    let r = Rect::from_center_size(corner, vec2(8.0, 8.0));
                    painter.rect_filled(r, 1.0, accent);
                    painter.rect_stroke(r, 1.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
                }
            }
        }
    }
    for (vertical, pos) in guides {
        if vertical {
            let x = content.min.x + pos * content.width();
            painter.line_segment([pos2(x, content.min.y), pos2(x, content.max.y)], egui::Stroke::new(1.0, accent));
        } else {
            let y = content.min.y + pos * content.height();
            painter.line_segment([pos2(content.min.x, y), pos2(content.max.x, y)], egui::Stroke::new(1.0, accent));
        }
    }
    if let Some(drag) = drag_now.filter(|d| d.moved) {
        let text = match drag.kind {
            LayerDragKind::Crop { .. } => {
                let c = drag.current_crop;
                tlf!(
                    "Crop  X {x}% · Y {y}% · {w}% × {h}%",
                    x = format!("{:.1}", c.x * 100.0),
                    y = format!("{:.1}", c.y * 100.0),
                    w = format!("{:.1}", c.width * 100.0),
                    h = format!("{:.1}", c.height * 100.0)
                )
                .to_string()
            }
            _ => {
                let t = drag.current;
                let head = tlf!(
                    "X {x}% · Y {y}% · {w}% × {h}%",
                    x = format!("{:.1}", t.x * 100.0),
                    y = format!("{:.1}", t.y * 100.0),
                    w = format!("{:.1}", t.width * 100.0),
                    h = format!("{:.1}", t.height * 100.0)
                );
                if t.rotation.rem_euclid(360.0).abs() > 0.05 && matches!(drag.kind, LayerDragKind::Rotate) {
                    format!("{head} · {:.0}°", t.rotation)
                } else {
                    head.to_string()
                }
            }
        };
        let hud_fg = Color32::WHITE;
        let font = egui::FontId::proportional(11.0);
        let galley = painter.layout_no_wrap(text, font, hud_fg);
        let size = galley.size() + vec2(10.0, 6.0);
        let bounds = Rect::from_points(&layer_corners(&drag.current, content));
        let mut pos = pos2(bounds.min.x, bounds.min.y - size.y - 4.0);
        pos.x = pos.x.clamp(viewport.min.x + 4.0, (viewport.max.x - size.x - 4.0).max(viewport.min.x + 4.0));
        pos.y = pos.y.clamp(viewport.min.y + 4.0, (viewport.max.y - size.y - 4.0).max(viewport.min.y + 4.0));
        let hud = Rect::from_min_size(pos, size);
        painter.rect_filled(hud, 3.0, Color32::from_rgba_unmultiplied(16, 16, 16, 215));
        painter.rect_stroke(hud, 3.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
        painter.galley(hud.min + vec2(5.0, 3.0), galley, hud_fg);
    }
}

fn preview_toolbar(app: &mut FilmcraftApp, ui: &mut Ui, scene: &CaptureScene, recording: bool) {
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        SCENE_UI.with(|c| {
            let mut state = c.borrow_mut();
            state.crop_layer = None;
            state.drag = None;
            state.guides.clear();
        });
        PREVIEW.with(|c| {
            let mut cache = c.borrow_mut();
            cache.selecting = false;
            cache.drag_start = None;
            cache.drag_now = None;
        });
    }
    let selected = ensure_scene_ui(scene);
    let selected_layer = selected.and_then(|id| scene.layers.iter().find(|l| l.id == id));
    let can_crop = !recording && selected_layer.is_some_and(|l| matches!(l.source, LayerSource::Capture { .. }) && !l.locked);
    let crop_on = SCENE_UI.with(|c| c.borrow().crop_layer.is_some());
    let (zoom, grid, margins, frame_width, pan) = PREVIEW_UI.with(|c| {
        let state = c.borrow();
        (state.zoom, state.grid, state.margins, state.frame_width, state.pan)
    });
    let mut reset_crop = false;
    let mut reset_view = false;
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        for (value, label, key) in [
            (PreviewZoom::Fit, tl!("Fit"), "capture.preview.zoom.fit"),
            (PreviewZoom::Half, tl!("50%"), "capture.preview.zoom.50"),
            (PreviewZoom::Full, tl!("100%"), "capture.preview.zoom.100"),
        ] {
            if Button::new(label)
                .size(ControlSize::Sm)
                .variant(if zoom == value { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key(key)
                .show(ui)
                .clicked()
            {
                PREVIEW_UI.with(|c| {
                    let mut state = c.borrow_mut();
                    if state.zoom != value {
                        state.zoom = value;
                        state.pan = egui::Vec2::ZERO;
                        state.panning = None;
                    }
                });
            }
        }
        if IconButton::new(IconSpec::svg(IconId::new("grid")))
            .label(tl!("Grid"))
            .tooltip(tl!("Show the thirds grid"))
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .selected(grid)
            .automation_key("capture.preview.grid")
            .show(ui)
            .clicked()
        {
            PREVIEW_UI.with(|c| c.borrow_mut().grid = !grid);
        }
        if IconButton::new(IconSpec::svg(IconId::new("frame_corners")))
            .label(tl!("Safe margins"))
            .tooltip(tl!("Show safe margins"))
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .selected(margins)
            .automation_key("capture.preview.margins")
            .show(ui)
            .clicked()
        {
            PREVIEW_UI.with(|c| c.borrow_mut().margins = !margins);
        }
        let frame_label = frame_width.label();
        if IconButton::new(IconSpec::svg(IconId::new("bounding_box")))
            .label(frame_label.clone())
            .tooltip(frame_label.clone())
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .automation_key("capture.preview.frameWidth")
            .show(ui)
            .clicked()
        {
            PREVIEW_UI.with(|c| c.borrow_mut().frame_width = frame_width.next());
        }
        let crop_label = if crop_on { tl!("Exit crop") } else { tl!("Crop layer") };
        if IconButton::new(IconSpec::svg(IconId::new("crop")))
            .label(crop_label)
            .tooltip(crop_label)
            .glyphs(GlyphRole::Tool)
            .size(ControlSize::Sm)
            .selected(crop_on)
            .enabled(can_crop)
            .automation_key("capture.preview.crop")
            .show(ui)
            .clicked()
        {
            SCENE_UI.with(|c| {
                let mut state = c.borrow_mut();
                state.crop_layer = if state.crop_layer == selected { None } else { selected };
                state.drag = None;
                state.guides.clear();
            });
        }
        if crop_on
            && can_crop
            && Button::new(tl!("Reset crop"))
                .variant(craft::theme::Variant::GHOST)
                .size(ControlSize::Sm)
                .automation_key("capture.preview.cropReset")
                .show(ui)
                .clicked()
        {
            reset_crop = true;
        }
        if (zoom != PreviewZoom::Fit || pan != egui::Vec2::ZERO)
            && Button::new(tl!("Reset view"))
                .variant(craft::theme::Variant::GHOST)
                .size(ControlSize::Sm)
                .automation_key("capture.preview.resetView")
                .show(ui)
                .clicked()
        {
            reset_view = true;
        }
        let mut has_hint = false;
        if let Some(layer) = selected_layer {
            let label = if layer.locked { tlf!("Selected: {name} · locked", name = layer.name) } else { tlf!("Selected: {name}", name = layer.name) };
            Text::new(label).shade(Shade::Muted).automation_key("capture.preview.selection").show(ui);
            has_hint = true;
        }
        if zoom != PreviewZoom::Fit {
            if has_hint {
                Text::new("·").shade(Shade::Muted).show(ui);
            }
            Text::new(tl!("Drag empty canvas to pan")).shade(Shade::Muted).automation_key("capture.preview.panHint").show(ui);
            has_hint = true;
        }
        if crop_on && can_crop {
            if has_hint {
                Text::new("·").shade(Shade::Muted).show(ui);
            }
            Text::new(tl!("Crop mode: drag a handle; Reset crop restores the whole source"))
                .shade(Shade::Muted)
                .automation_key("capture.preview.cropHint")
                .show(ui);
        }
    });
    if reset_view {
        PREVIEW_UI.with(|c| {
            let mut state = c.borrow_mut();
            state.zoom = PreviewZoom::Fit;
            state.pan = egui::Vec2::ZERO;
            state.panning = None;
        });
    }
    if reset_crop
        && let Some(id) = selected
        && scene.layers.iter().find(|l| l.id == id).is_some_and(|l| l.crop.is_some())
    {
        let mut updated = scene.clone();
        if let Some(layer) = updated.layers.iter_mut().find(|l| l.id == id) {
            layer.crop = None;
        }
        apply_scene_update(app, updated);
    }
}

fn layer_cursor(scene: &CaptureScene, content: Rect, p: Pos2, selected_id: Option<u64>, crop_layer: Option<u64>, zoomed: bool) -> egui::CursorIcon {
    if let Some(sel_id) = selected_id
        && let Some(sel) = scene.layers.iter().find(|l| l.id == sel_id)
    {
        let corners = layer_corners(&sel.transform, content);
        if sel.locked {
            if layer_hit(&sel.transform, p, content) {
                return egui::CursorIcon::Default;
            }
        } else if crop_layer == Some(sel.id) && matches!(sel.source, LayerSource::Capture { .. }) {
            for (_, _, at) in crop_handle_points(&corners) {
                if p.distance(at) <= 12.0 {
                    return egui::CursorIcon::Crosshair;
                }
            }
            if layer_hit(&sel.transform, p, content) {
                return egui::CursorIcon::Crosshair;
            }
            return if zoomed { egui::CursorIcon::Grab } else { egui::CursorIcon::Default };
        } else {
            let rot = rotate_handle(&corners, content);
            if p.distance(rot) <= 12.0 {
                return egui::CursorIcon::Crosshair;
            }
            for (i, corner) in corners.iter().enumerate() {
                if p.distance(*corner) <= 11.0 {
                    return if i % 2 == 0 { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::ResizeNeSw };
                }
            }
            if layer_hit(&sel.transform, p, content) {
                return egui::CursorIcon::Move;
            }
        }
    }
    if scene.layers.iter().rev().any(|l| !l.locked && l.visible && l.opacity > 0.0 && layer_hit(&l.transform, p, content)) {
        return egui::CursorIcon::Move;
    }
    if zoomed && crop_layer.is_none() { egui::CursorIcon::Grab } else { egui::CursorIcon::Default }
}

struct PreviewPointer<'a> {
    inner: Rect,
    content: Rect,
    scene: &'a CaptureScene,
    selected_id: Option<u64>,
    crop_layer: Option<u64>,
    zoom: PreviewZoom,
    recording: bool,
}

fn preview_pointer_feedback(ui: &mut Ui, response: &egui::Response, pointer: PreviewPointer<'_>) {
    let PreviewPointer { inner, content, scene, selected_id, crop_layer, zoom, recording } = pointer;
    let crop_active = crop_layer.is_some();
    let max_pan = vec2(inner.width() * 0.5, inner.height() * 0.5);
    if response.dragged()
        && let Some((start, start_pan)) = PREVIEW_UI.with(|c| c.borrow().panning)
        && let Some(p) = response.interact_pointer_pos()
    {
        PREVIEW_UI.with(|c| {
            let mut state = c.borrow_mut();
            let next = start_pan + (p - start);
            state.pan = vec2(next.x.clamp(-max_pan.x, max_pan.x), next.y.clamp(-max_pan.y, max_pan.y));
        });
    }
    if response.drag_stopped() {
        PREVIEW_UI.with(|c| c.borrow_mut().panning = None);
    }
    if zoom != PreviewZoom::Fit && !crop_active && response.hovered() && !response.dragged() {
        let scroll = ui.input(|i| i.smooth_scroll_delta);
        if scroll != egui::Vec2::ZERO {
            PREVIEW_UI.with(|c| {
                let mut state = c.borrow_mut();
                let next = state.pan + scroll;
                state.pan = vec2(next.x.clamp(-max_pan.x, max_pan.x), next.y.clamp(-max_pan.y, max_pan.y));
            });
        }
    }
    if !recording {
        let panning = PREVIEW_UI.with(|c| c.borrow().panning.is_some());
        let cursor = if panning {
            egui::CursorIcon::Grabbing
        } else if let Some(p) = response.hover_pos() {
            layer_cursor(scene, content, p, selected_id, crop_layer, zoom != PreviewZoom::Fit)
        } else {
            egui::CursorIcon::Default
        };
        ui.ctx().set_cursor_icon(cursor);
    }
}

/// The live picture of the source or active scene, refreshed at most every [`PREVIEW_EVERY`].
/// Returns a newly dragged region or an edited scene after a layer drag.
fn preview(
    ui: &mut Ui,
    recording: bool,
    capture: &filmcraft_engine::capture::Capture,
    settings: &filmcraft_engine::capture::Settings,
    scene: &CaptureScene,
) -> Option<PreviewEdit> {
    let env = Env::of(ui);
    let tokens = env.tokens.tokens();
    let (well, border) = (egui_color(tokens.color.surface.sunken), egui_color(tokens.color.line.frame));
    let accent = egui_color(tokens.color.accent.solid);
    let muted = egui_color(tokens.color.text.muted);
    let width = ui.available_width().max(120.0);
    let room = (ui.available_height() - 78.0).max(90.0);
    let height = (width * 9.0 / 16.0).min(room).max(90.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, well);

    let selecting = PREVIEW.with(|c| c.borrow().selecting);
    let (texture, size, failed) = PREVIEW.with(|cell| {
        let mut cache = cell.borrow_mut();
        let due = cache.at.is_none_or(|at| at.elapsed() >= PREVIEW_EVERY);
        if due {
            cache.at = Some(Instant::now());
            let _ = recording;
            match capture.preview(PREVIEW_WIDTH, 360) {
                Ok(frame) => {
                    cache.size = [frame.width as usize, frame.height as usize];
                    let image = ColorImage::from_rgba_unmultiplied(cache.size, &frame.rgba);
                    match cache.texture.as_mut() {
                        Some(tex) => tex.set(image, TextureOptions::LINEAR),
                        None => cache.texture = Some(ui.ctx().load_texture("capture-preview", image, TextureOptions::LINEAR)),
                    }
                    cache.failed = None;
                }
                Err(e) => {
                    cache.failed = Some(e);
                    cache.texture = None;
                }
            }
        }
        (cache.texture.as_ref().map(|t| t.id()), cache.size, cache.failed.clone())
    });

    let (zoom, grid, margins, frame_width, pan) = PREVIEW_UI.with(|c| {
        let state = c.borrow();
        (state.zoom, state.grid, state.margins, state.frame_width, state.pan)
    });
    let pan = if zoom == PreviewZoom::Fit { egui::Vec2::ZERO } else { pan };
    let inner = rect.shrink(12.0);
    let frame_size = if size[0] > 0 && size[1] > 0 { vec2(size[0] as f32, size[1] as f32) } else { vec2(16.0, 9.0) };
    let fit_scale = (inner.width() / frame_size.x).min(inner.height() / frame_size.y).max(0.01);
    let scale = match zoom {
        PreviewZoom::Fit => fit_scale,
        PreviewZoom::Half => 0.5,
        PreviewZoom::Full => 1.0,
    };
    let content = Rect::from_center_size(inner.center() + pan, frame_size * scale);
    if let Some(id) = texture {
        painter.image(id, content, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else if failed.is_some() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            tl!("No screen picture yet: allow Screen Recording in System Settings."),
            egui::FontId::proportional(12.0),
            muted,
        );
    } else {
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, tl!("Preparing the preview…"), egui::FontId::proportional(12.0), muted);
    }

    if grid && content.width() > 0.0 && content.height() > 0.0 {
        let grid_color = Color32::from_rgba_unmultiplied(255, 255, 255, 90);
        for i in 1..3 {
            let fx = i as f32 / 3.0;
            let x = content.min.x + content.width() * fx;
            painter.line_segment([pos2(x, content.min.y), pos2(x, content.max.y)], egui::Stroke::new(1.0, grid_color));
            let y = content.min.y + content.height() * fx;
            painter.line_segment([pos2(content.min.x, y), pos2(content.max.x, y)], egui::Stroke::new(1.0, grid_color));
        }
    }
    if margins && content.width() > 0.0 && content.height() > 0.0 {
        for (inset, alpha) in [(0.05f32, 130u8), (0.10f32, 80u8)] {
            let r = Rect::from_min_max(
                pos2(content.min.x + content.width() * inset, content.min.y + content.height() * inset),
                pos2(content.max.x - content.width() * inset, content.max.y - content.height() * inset),
            );
            painter.rect_stroke(
                r,
                0.0,
                egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha)),
                egui::StrokeKind::Inside,
            );
        }
    }

    let mut edit = None;
    // The current region outline (dimmed outside is drawn as four translucent bands).
    if let Some(region) = settings.region.filter(|_| !selecting) {
        let r = Rect::from_min_size(
            content.min + vec2(region.x * content.width(), region.y * content.height()),
            vec2(region.width * content.width(), region.height * content.height()),
        );
        painter.rect_stroke(r, 2.0, egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
    }
    if selecting {
        let visible = content.intersect(rect);
        let bounds = if visible.width() > 0.0 && visible.height() > 0.0 { visible } else { content };
        let clamp = |p: Pos2| pos2(p.x.clamp(bounds.min.x, bounds.max.x), p.y.clamp(bounds.min.y, bounds.max.y));
        if response.drag_started() {
            let p = response.interact_pointer_pos().map(clamp);
            PREVIEW.with(|c| {
                let mut cache = c.borrow_mut();
                cache.drag_start = p;
                cache.drag_now = p;
            });
        }
        if response.dragged() {
            let p = response.interact_pointer_pos().map(clamp);
            PREVIEW.with(|c| c.borrow_mut().drag_now = p);
        }
        let (start, now) = PREVIEW.with(|c| {
            let cache = c.borrow();
            (cache.drag_start, cache.drag_now)
        });
        if let (Some(a), Some(b)) = (start, now) {
            let r = Rect::from_two_pos(a, b);
            painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 40));
            painter.rect_stroke(r, 0.0, egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
            if response.drag_stopped() {
                let rel = |p: Pos2| pos2((p.x - content.min.x) / content.width().max(1.0), (p.y - content.min.y) / content.height().max(1.0));
                let (ra, rb) = (rel(a), rel(b));
                let x = ra.x.min(rb.x).clamp(0.0, 1.0);
                let y = ra.y.min(rb.y).clamp(0.0, 1.0);
                let w = (ra.x - rb.x).abs();
                let h = (ra.y - rb.y).abs();
                if w >= 0.02 && h >= 0.02 {
                    edit = Some(PreviewEdit::Region(Region { x, y, width: w.min(1.0 - x), height: h.min(1.0 - y) }));
                }
                PREVIEW.with(|c| {
                    let mut cache = c.borrow_mut();
                    cache.selecting = false;
                    cache.drag_start = None;
                    cache.drag_now = None;
                });
            }
        }
    } else if texture.is_some() {
        let selected_id = ensure_scene_ui(scene);
        let mut working_scene = scene.clone();
        let crop_layer = SCENE_UI.with(|c| c.borrow().crop_layer);
        let crop_active = crop_layer.is_some();
        if !recording
            && response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let hit = scene.layers.iter().rev().find(|l| l.visible && l.opacity > 0.0 && layer_hit(&l.transform, p, content)).map(|l| l.id);
            SCENE_UI.with(|cell| cell.borrow_mut().selected_layer = hit);
        }
        if !recording
            && response.drag_started()
            && let Some(p) = response.interact_pointer_pos()
        {
            if let Some((layer_id, start_transform, kind)) = begin_layer_drag(scene, content, p, selected_id) {
                let start_crop =
                    scene.layers.iter().find(|l| l.id == layer_id).and_then(|l| l.crop).unwrap_or(Region { x: 0.0, y: 0.0, width: 1.0, height: 1.0 });
                let drag = LayerDrag {
                    layer_id,
                    kind,
                    start_transform,
                    start_pointer: p,
                    current: start_transform,
                    start_crop,
                    current_crop: start_crop,
                    moved: false,
                };
                SCENE_UI.with(|cell| cell.borrow_mut().drag = Some(drag));
            } else if zoom != PreviewZoom::Fit && !crop_active {
                let start_pan = PREVIEW_UI.with(|c| c.borrow().pan);
                PREVIEW_UI.with(|c| c.borrow_mut().panning = Some((p, start_pan)));
            }
        }
        preview_pointer_feedback(ui, &response, PreviewPointer { inner, content, scene, selected_id, crop_layer, zoom, recording });
        if update_layer_drag(&response, content, scene, &mut working_scene) {
            edit = Some(PreviewEdit::Scene(working_scene));
        }
        let style = OverlayStyle { muted, accent, border, frame_stroke: frame_width.stroke() };
        draw_scene_overlay(&painter, rect, content, scene, &style);
    }
    painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
    edit
}

#[cfg(test)]
mod scene_edit_tests {
    use super::*;

    #[test]
    fn colors_and_numbers_parse_for_layer_fields() {
        assert_eq!(parse_rgba("#FF8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_rgba("11223344"), Some([0x11, 0x22, 0x33, 0x44]));
        assert_eq!(parse_rgba("bad"), None);
        assert_eq!(parse_number(" 25,5 % "), Some(25.5));
        assert_eq!(parse_number("nope"), None);
    }

    #[test]
    fn magnetism_snaps_a_moved_layer_to_the_canvas_and_other_layers() {
        let scene = CaptureScene {
            id: 1,
            name: "S".into(),
            background: [0, 0, 0, 255],
            triggers: Vec::new(),
            layers: vec![
                SceneLayer {
                    id: 1,
                    name: "Other".into(),
                    visible: true,
                    locked: false,
                    source: LayerSource::Color { rgba: [255, 0, 0, 255] },
                    transform: LayerTransform { x: 0.25, y: 0.5, width: 0.5, height: 1.0, rotation: 0.0 },
                    opacity: 1.0,
                    crop: None,
                },
                SceneLayer { id: 2, ..Default::default() },
            ],
        };
        let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let raw = LayerTransform { x: 0.497, y: 0.3, width: 0.2, height: 0.2, rotation: 0.0 };
        let (snapped, guides) = snap_move_transform(raw, &scene, 2, content, 8.0);
        assert!((snapped.x - 0.5).abs() < 1e-6, "centre snaps to the canvas centre: {}", snapped.x);
        assert!(guides.iter().any(|(vertical, p)| *vertical && (*p - 0.5).abs() < 1e-6));
        // Far from every target the layer moves freely.
        let raw = LayerTransform { x: 0.42, y: 0.33, width: 0.2, height: 0.2, rotation: 0.0 };
        let (free, guides) = snap_move_transform(raw, &scene, 2, content, 8.0);
        assert_eq!(free, raw);
        assert!(guides.is_empty());
    }

    #[test]
    fn crop_drag_trims_and_clamps_within_the_source() {
        let scene = CaptureScene::default();
        let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let full = Region { x: 0.0, y: 0.0, width: 1.0, height: 1.0 };
        let make = |kind: LayerDragKind| LayerDrag {
            layer_id: 1,
            kind,
            start_transform: LayerTransform::full(),
            start_pointer: pos2(100.0, 100.0),
            current: LayerTransform::full(),
            start_crop: full,
            current_crop: full,
            moved: false,
        };
        // Dragging the right and bottom crop handles inward hides a quarter of the source on each side.
        let (_, crop, _) = drag_transform(&make(LayerDragKind::Crop { sx: 1, sy: 1 }), pos2(-60.0, 10.0), &scene, content);
        let crop = crop.expect("a crop edit");
        assert!((crop.width - 0.75).abs() < 1e-4 && (crop.height - 0.75).abs() < 1e-4, "trimmed crop: {crop:?}");
        assert!(crop.x.abs() < 1e-6 && crop.y.abs() < 1e-6, "the opposite edges stay put: {crop:?}");
        // Dragging a left/top crop handle past the source edge grows the crop but stays inside it.
        let start = Region { x: 0.2, y: 0.2, width: 0.5, height: 0.5 };
        let mut drag = make(LayerDragKind::Crop { sx: -1, sy: -1 });
        drag.start_crop = start;
        drag.current_crop = start;
        drag.start_pointer = pos2(100.0, 100.0);
        let (_, crop, _) = drag_transform(&drag, pos2(100.0 - 600.0, 100.0 - 400.0), &scene, content);
        let crop = crop.expect("a crop edit");
        assert!(crop.x.abs() < 1e-6 && crop.y.abs() < 1e-6, "the crop stops at the source origin: {crop:?}");
        assert!((crop.x + crop.width - 0.7).abs() < 1e-4 && (crop.y + crop.height - 0.7).abs() < 1e-4, "the far edges stay put: {crop:?}");
    }
}
