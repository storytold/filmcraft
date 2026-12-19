//! Safe zones: the overlay that shows where a player's own interface covers the picture
//! (View ▸ Safe Zones and the monitors' wrench menus).
//!
//! The layouts and their limits live in the engine ([`filmcraft_engine::safe_zones`]); the switch of
//! each monitor, the chosen layout and the strength of the fill are preferences
//! (`guides.safeZone.*`), so they are kept after a restart and never touch the project. The monitor
//! asks for a [`Plan`] before it shows its canvas and paints it over the picture; nothing here is in
//! an export, a rendered frame, the full-screen cinema view or the comparison reference.
//!
//! Automation ids: `<monitor>.safeZone` (the whole overlay), `<monitor>.safeZone.free`,
//! `<monitor>.safeZone.zone.<n>` (each labelled shape, `n` its place in the file),
//! `<monitor>.safeZone.note` (why nothing is drawn).

use std::sync::Arc;

use craft::behavior::CanvasView;
use craft::theme::TypeRole;
use craft::ui::contract::{Politeness, announce};
use craft::ui::primitives::{ContentPainterCx, PaintShape, StrokeWidth, TextRun, Wrap};
use egui::{CornerRadius, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use filmcraft_engine::safe_zones::short;
use filmcraft_engine::safe_zones::{Layout, STRENGTH, ShapeKind};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::monitor::Which;
use crate::panels::monitor_view;
use crate::state::DisplayMode;

/// How far the picture's shape may be from the layout's and still count as the same shape.
const SHAPE_TOLERANCE: f64 = 0.01;
/// Built-in ids start with this; their texts are translated, a file's texts are shown as written.
const BUILT_IN_PREFIX: &str = "filmcraft.";
/// The room a label is laid out in before it is measured against its shape.
const LABEL_ROOM: f32 = 4096.0;
/// The largest corner (points) a plain rectangle is drawn with.
const PLAIN_CORNER: f32 = 255.0;

/// Whether a layout made for the picture shape `aspect` (width, height) fits a frame of `frame`
/// pixels whose pixels are `par` wide.
pub(crate) fn fits(aspect: (u32, u32), frame: (u32, u32), par: f64) -> bool {
    if aspect.0 == 0 || aspect.1 == 0 || frame.0 == 0 || frame.1 == 0 || !par.is_finite() || par <= 0.0 {
        return false;
    }
    let shown = f64::from(frame.0) * par / f64::from(frame.1);
    let wanted = f64::from(aspect.0) / f64::from(aspect.1);
    (shown / wanted - 1.0).abs() <= SHAPE_TOLERANCE
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// `w:h` in lowest terms.
pub(crate) fn aspect_text(aspect: (u32, u32)) -> String {
    let d = gcd(aspect.0, aspect.1).max(1);
    format!("{}:{}", aspect.0 / d, aspect.1 / d)
}

/// The place on screen of the box `[x, y, w, h]` (shares of the picture) in the picture `pic`.
/// `None` when the picture has no area or a number is not finite.
pub(crate) fn place(pic: Rect, area: [f64; 4]) -> Option<Rect> {
    if !pic.is_finite() || pic.width() <= 0.0 || pic.height() <= 0.0 || !area.iter().all(|n| n.is_finite()) {
        return None;
    }
    let [x, y, w, h] = area.map(|n| n as f32);
    let r = Rect::from_min_size(pos2(pic.min.x + x * pic.width(), pic.min.y + y * pic.height()), vec2(w * pic.width(), h * pic.height()));
    let r = r.intersect(pic);
    (r.is_finite() && r.width() >= 0.0 && r.height() >= 0.0).then_some(r)
}

/// A built-in layout's English text in the interface language; a file's text as written (never
/// translated, never run). One `tl!` literal per built-in text, so the catalogue scan finds them.
fn shown(layout: &Layout, text: &str) -> String {
    if !layout.id.starts_with(BUILT_IN_PREFIX) {
        return text.to_owned();
    }
    match text {
        "Vertical Short Video" => tl!("Vertical Short Video").to_owned(),
        "Top bar" => tl!("Top bar").to_owned(),
        "Buttons" => tl!("Buttons").to_owned(),
        "Name and caption" => tl!("Name and caption").to_owned(),
        "Progress bar" => tl!("Progress bar").to_owned(),
        other => other.to_owned(),
    }
}

/// The layout's name as the interface shows it.
pub(crate) fn name(layout: &Layout) -> String {
    shown(layout, &layout.name)
}

/// Whether the overlay is switched on in this monitor.
pub(crate) fn is_on(app: &FilmcraftApp, which: Which) -> bool {
    let prefs = &app.session.prefs.guides.safe_zone;
    if which == Which::Program { prefs.program } else { prefs.source }
}

/// What the overlay of a switched-on monitor can show now.
pub(crate) enum State {
    /// The chosen layout fits the picture: it is drawn.
    Fit(Arc<Layout>),
    /// The picture has another shape: nothing is drawn, the note says why.
    Mismatch(Arc<Layout>, String),
    /// The chosen layout is gone: nothing is drawn, the note says which.
    Missing(String),
    /// The monitor shows no picture now.
    NoPicture(Arc<Layout>, String),
}

impl State {
    fn layout(&self) -> Option<&Arc<Layout>> {
        match self {
            State::Fit(l) | State::Mismatch(l, _) | State::NoPicture(l, _) => Some(l),
            State::Missing(_) => None,
        }
    }

    fn note(&self) -> Option<&str> {
        match self {
            State::Fit(_) => None,
            State::Mismatch(_, n) | State::Missing(n) | State::NoPicture(_, n) => Some(n),
        }
    }
}

/// The frame size of the picture a monitor shows, when it shows one.
fn picture_size(app: &FilmcraftApp, which: Which) -> Option<(u32, u32)> {
    // the Source monitor's Audio Waveform mode shows no picture
    if which == Which::Source && monitor_view::view(app, which).display_mode() == Some(DisplayMode::AudioWaveform) {
        return None;
    }
    // the size the canvas draws the picture at, so a layout is checked against the picture it would cover
    let size = match which {
        Which::Program => monitor_view::frame_size(app, which)?,
        Which::Source => {
            let item = app.session.state.source_item?;
            monitor_view::source_canvas_size(app, filmcraft_engine::clip_ops::source_view(&app.session, item)?.media)
        }
    };
    Some(size).filter(|(w, h)| *w > 0 && *h > 0)
}

/// What the overlay of `which` shows when it is on.
pub(crate) fn state(app: &FilmcraftApp, which: Which) -> State {
    let id = &app.session.prefs.guides.safe_zone.layout;
    let Some(layout) = app.session.safe_zones.find(id) else {
        let id = short(id);
        return State::Missing(tlf!("The safe zone layout “{id}” was not found. Choose another one.", id));
    };
    let Some((width, height)) = picture_size(app, which) else {
        return State::NoPicture(layout, tl!("This monitor shows no picture now.").to_owned());
    };
    if !fits(layout.aspect, (width, height), monitor_view::pixel_aspect(app, which)) {
        let (name, aspect) = (name(&layout), aspect_text(layout.aspect));
        let note = tlf!("“{name}” is made for {aspect} pictures. This picture is {width} × {height}, so it is not drawn.", name, aspect, width, height);
        return State::Mismatch(layout, note);
    }
    State::Fit(layout)
}

/// Say `text` in the status bar, or to a screen reader when the status bar is hidden.
fn say(app: &mut FilmcraftApp, ctx: &egui::Context, text: String) {
    if !app.ui.show_status_bar {
        announce(ctx, text.clone(), Politeness::Polite);
    }
    app.ui.status = text;
}

/// Save a change to the safe zone preferences.
fn save(app: &mut FilmcraftApp, change: impl FnOnce(&mut filmcraft_engine::autosave::SafeZonePrefs)) -> Result<(), String> {
    let mut next = app.session.prefs.clone();
    change(&mut next.guides.safe_zone);
    app.session.set_prefs(next).map_err(|e| format!("saving preferences: {e}"))
}

/// The answer of `view.safeZone` and its neighbours, and what the status bar says about it.
fn answer(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which) -> Value {
    let on = is_on(app, which);
    let state = state(app, which);
    let shown_name = state.layout().map(|l| name(l));
    let mut out = json!({
        "monitor": monitor_view::prefix(which), "safeZone": on, "layout": app.session.prefs.guides.safe_zone.layout,
        "name": shown_name, "fits": matches!(state, State::Fit(_)),
    });
    if let Some(note) = state.note() {
        out["note"] = json!(note);
    }
    let text = match (&state, on) {
        (_, false) => tl!("Safe zones off").to_owned(),
        (State::Fit(_), true) => {
            let name = shown_name.unwrap_or_default();
            tlf!("Safe zones on: {name}", name)
        }
        (State::NoPicture(..), true) => {
            let (name, note) = (shown_name.unwrap_or_default(), state.note().unwrap_or_default().to_owned());
            tlf!("Safe zones on: {name}. {note}", name, note)
        }
        (State::Mismatch(_, note) | State::Missing(note), true) => note.clone(),
    };
    say(app, ctx, text);
    out
}

/// Handle `view.safeZone*` (`rest` is the id after `view.`); None for other ids.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, rest: &str, params: &Value, which: Which) -> Option<Result<Value, String>> {
    let r = match rest {
        "safeZone" => {
            let on = params.get("enabled").and_then(Value::as_bool).unwrap_or(!is_on(app, which));
            save(app, |p| if which == Which::Program { p.program = on } else { p.source = on }).map(|()| answer(app, ctx, which))
        }
        "safeZone.next" => {
            let ids: Vec<String> = app.session.safe_zones.layouts().map(|l| l.id.clone()).collect();
            let current = app.session.prefs.guides.safe_zone.layout.clone();
            let layout = if !is_on(app, which) && ids.contains(&current) {
                current
            } else {
                match ids.iter().position(|id| *id == current) {
                    Some(i) if is_on(app, which) => ids.get((i + 1) % ids.len()).cloned().unwrap_or(current),
                    Some(_) => current,
                    None => ids.first().cloned().unwrap_or(current),
                }
            };
            save(app, |p| {
                p.layout = layout;
                if which == Which::Program { p.program = true } else { p.source = true }
            })
            .map(|()| answer(app, ctx, which))
        }
        "safeZone.choose" => match params.get("layout").and_then(Value::as_str) {
            None => Err("`layout` is needed: the id of a safe zone layout".to_owned()),
            Some(id) if app.session.safe_zones.find(id).is_none() => Err(format!("no safe zone layout `{}`", short(id))),
            Some(id) => {
                let id = id.to_owned();
                save(app, |p| {
                    p.layout = id;
                    if which == Which::Program { p.program = true } else { p.source = true }
                })
                .map(|()| answer(app, ctx, which))
            }
        },
        "safeZone.reload" => app.session.execute("safeZones.reload", json!({})).map_err(|e| e.to_string()).inspect(|list| {
            let (n, m) = app.session.safe_zones.counts();
            let mut text = if m == 0 {
                tlf!("Safe zone layouts loaded: {n}.", n)
            } else {
                tlf!("Safe zone layouts loaded: {n}. Files that could not be read: {m}.", n, m)
            };
            if let Some(note) = list.get("folderNote").and_then(Value::as_str) {
                text = format!("{text} {note}");
            }
            say(app, ctx, text);
        }),
        // a whole number sent as a float (50.0) is one, as the preference itself takes it
        "safeZone.strength" => match params
            .get("percent")
            .and_then(Value::as_f64)
            .filter(|n| n.fract() == 0.0 && (f64::from(*STRENGTH.start())..=f64::from(*STRENGTH.end())).contains(n))
            .map(|n| n as u32)
        {
            None => Err(format!("`percent` must be a whole number from {} to {}", STRENGTH.start(), STRENGTH.end())),
            Some(percent) => save(app, |p| p.strength = percent).map(|()| {
                say(app, ctx, tlf!("Safe zone strength: {percent} %", percent));
                json!({"strength": percent})
            }),
        },
        _ => return None,
    };
    Some(r)
}

/// What the monitor paints for its safe zones, built before its canvas is shown (the paint closure
/// cannot borrow the app).
pub(crate) struct Plan {
    prefix: &'static str,
    name: String,
    what: Paint,
}

enum Paint {
    Layout { layout: Arc<Layout>, labels: Vec<String>, free: String, strength: f32 },
    Note(String),
}

/// The plan of a monitor whose overlay is on and has something to show (a layout or a note).
pub(crate) fn plan(app: &FilmcraftApp, which: Which) -> Option<Plan> {
    if !is_on(app, which) {
        return None;
    }
    let prefix = monitor_view::prefix(which);
    let state = state(app, which);
    let name = state.layout().map(|l| name(l)).unwrap_or_default();
    let what = match state {
        State::Fit(layout) => {
            let labels = layout.shapes.iter().map(|s| if s.label.trim().is_empty() { String::new() } else { shown(&layout, &s.label) }).collect();
            let strength = app.session.prefs.guides.safe_zone.strength.clamp(*STRENGTH.start(), *STRENGTH.end()) as f32 / 100.0;
            Paint::Layout { layout, labels, free: tl!("Free area").to_owned(), strength }
        }
        State::Mismatch(_, note) | State::Missing(note) => Paint::Note(note),
        State::NoPicture(..) => return None,
    };
    Some(Plan { prefix, name, what })
}

/// One painted part for automation: its rect, its id and its label.
pub(crate) type Region = (Rect, String, String);

impl Plan {
    /// Paints the overlay over the picture `pic` inside the picture's paint, and returns the parts
    /// for their access nodes. Nothing is painted outside the picture and the viewer.
    pub(crate) fn paint(&self, cx: &ContentPainterCx<'_>, view: &CanvasView, pic: Rect) -> Vec<Region> {
        if !pic.is_finite() || pic.width() <= 0.0 || pic.height() <= 0.0 {
            return Vec::new();
        }
        let visible = pic.intersect(view.rect);
        if !visible.is_finite() || visible.width() <= 0.0 || visible.height() <= 0.0 {
            return Vec::new();
        }
        let mut regions = vec![(pic, format!("{}.safeZone", self.prefix), tlf!("Safe zones: {name}", name = self.name))];
        cx.clipped(visible, |cx| match &self.what {
            Paint::Layout { layout, labels, free, strength } => regions.extend(self.paint_layout(cx, pic, layout, labels, free, *strength)),
            Paint::Note(note) => regions.extend(self.paint_note(cx, visible, note)),
        });
        regions
    }

    fn paint_layout(&self, cx: &ContentPainterCx<'_>, pic: Rect, layout: &Layout, labels: &[String], free: &str, strength: f32) -> Vec<Region> {
        let style = cx.style_cx();
        let overlay = &style.tokens.color.overlay;
        let (ink, halo) = (style.color(overlay.stroke).egui(), style.color(overlay.halo).egui());
        let fill = halo.gamma_multiply(strength);
        let (under, over) = (Stroke::new(cx.stroke_width(StrokeWidth::Medium), halo), Stroke::new(cx.stroke_width(StrokeWidth::Thin), ink));
        let mut regions = Vec::new();
        // labels are drawn after every outline, so no outline crosses one: (shape's place, label, above a line)
        let mut to_label: Vec<(Rect, &str, bool)> = Vec::new();
        for (n, shape) in layout.shapes.iter().enumerate() {
            let label = labels.get(n).map(String::as_str).unwrap_or_default();
            let place_of = match shape.kind {
                ShapeKind::Rect(a) | ShapeKind::RoundRect { area: a, .. } => {
                    let Some(r) = place(pic, [a.x, a.y, a.w, a.h]) else { continue };
                    let corner = match shape.kind {
                        ShapeKind::RoundRect { radius, .. } => (radius as f32 * pic.width()).min(r.width().min(r.height()) / 2.0).max(0.0),
                        _ => 0.0,
                    };
                    if corner > PLAIN_CORNER {
                        // a plain rectangle's corner ends at 255 points: on a large or zoomed picture the shape is
                        // drawn as its own outline, so it stays the shape its file gives
                        if shape.fill {
                            cx.painter.add(egui::epaint::PathShape::convex_polygon(round_outline(r, corner), fill, Stroke::NONE));
                        }
                        for stroke in [under, over] {
                            // inside the shape, as the plain rectangle's strokes are
                            let inset = stroke.width / 2.0;
                            cx.painter.add(egui::epaint::PathShape::closed_line(round_outline(r.shrink(inset), corner - inset), stroke));
                        }
                    } else {
                        let corner = CornerRadius::from(corner);
                        if shape.fill {
                            cx.painter.rect_filled(r, corner, fill);
                        }
                        cx.painter.rect_stroke(r, corner, under, StrokeKind::Inside);
                        cx.painter.rect_stroke(r, corner, over, StrokeKind::Inside);
                    }
                    r
                }
                ShapeKind::Circle { cx: x, cy: y, r } => {
                    let centre = pos2(pic.min.x + x as f32 * pic.width(), pic.min.y + y as f32 * pic.height());
                    let radius = r as f32 * pic.width();
                    if !centre.is_finite() || !radius.is_finite() || radius <= 0.0 {
                        continue;
                    }
                    if shape.fill {
                        cx.painter.circle_filled(centre, radius, fill);
                    }
                    cx.painter.circle_stroke(centre, radius, under);
                    cx.painter.circle_stroke(centre, radius, over);
                    Rect::from_center_size(centre, vec2(radius * 2.0, radius * 2.0))
                }
                ShapeKind::Line { x1, y1, x2, y2 } => {
                    let at = |x: f64, y: f64| pos2(pic.min.x + x as f32 * pic.width(), pic.min.y + y as f32 * pic.height());
                    let (a, b) = (at(x1, y1), at(x2, y2));
                    if !a.is_finite() || !b.is_finite() {
                        continue;
                    }
                    cx.painter.line_segment([a, b], under);
                    cx.painter.line_segment([a, b], over);
                    // a line's node has the line's thickness, so a reader can find it
                    Rect::from_two_pos(a, b).expand(under.width / 2.0).intersect(pic)
                }
            };
            if !label.is_empty() {
                to_label.push((place_of, label, matches!(shape.kind, ShapeKind::Line { .. })));
                regions.push((place_of, format!("{}.safeZone.zone.{n}", self.prefix), label.to_owned()));
            }
        }
        let a = layout.free;
        if let Some(r) = place(pic, [a.x, a.y, a.w, a.h]) {
            cx.painter.rect_stroke(r, 0.0, under, StrokeKind::Inside);
            cx.painter.rect_stroke(r, 0.0, over, StrokeKind::Inside);
            // the free area's label first: it wins where labels would meet
            to_label.insert(0, (r, free, false));
            regions.push((r, format!("{}.safeZone.free", self.prefix), free.to_owned()));
        }
        let mut taken = Vec::new();
        for (rect, label, line) in to_label {
            label_plate(cx, pic, rect, label, line, &mut taken);
        }
        regions
    }

    /// The note on a plate, centred in the visible part of the picture.
    fn paint_note(&self, cx: &ContentPainterCx<'_>, visible: Rect, note: &str) -> Vec<Region> {
        let style = cx.style_cx();
        let overlay = &style.tokens.color.overlay;
        let pad = style.tokens.space.pad.control;
        let room = (visible.width() - 4.0 * pad).max(pad);
        let plate = cx.with_draw(|draw| {
            let run = TextRun::new(note).role(TypeRole::Caption).wrap(Wrap::Wrap).color(style.color(overlay.stroke));
            let layout = draw.layout(&run, room);
            let size = layout.size();
            let plate = Rect::from_center_size(visible.center(), vec2(size.x + 2.0 * pad, size.y + pad)).intersect(visible);
            draw.fill(&PaintShape::Rect(plate, craft::ui::style::UiTokens::corner(style.tokens.shape.radius.sm)), style.color(overlay.halo));
            draw.galley(pos2(plate.center().x - size.x / 2.0, plate.center().y - size.y / 2.0), &layout);
            plate
        });
        vec![(plate, format!("{}.safeZone.note", self.prefix), note.to_owned())]
    }
}

/// The outline of `rect` with corners of `radius` points, as points in drawing order. For corners larger than
/// [`PLAIN_CORNER`], which a plain rectangle cannot have.
fn round_outline(rect: Rect, radius: f32) -> Vec<Pos2> {
    let radius = radius.min(rect.width().min(rect.height()) / 2.0).max(0.0);
    // a point about every four points of arc: smooth at any size, and never many
    let steps = ((radius * std::f32::consts::FRAC_PI_2 / 4.0).ceil() as usize).clamp(8, 96);
    // each corner's centre and the angle its arc starts at, going round from the top start corner
    let corners = [
        (pos2(rect.min.x + radius, rect.min.y + radius), std::f32::consts::PI),
        (pos2(rect.max.x - radius, rect.min.y + radius), 1.5 * std::f32::consts::PI),
        (pos2(rect.max.x - radius, rect.max.y - radius), 0.0),
        (pos2(rect.min.x + radius, rect.max.y - radius), std::f32::consts::FRAC_PI_2),
    ];
    let mut points = Vec::with_capacity(4 * (steps + 1));
    for (centre, from) in corners {
        for step in 0..=steps {
            let angle = from + std::f32::consts::FRAC_PI_2 * step as f32 / steps as f32;
            points.push(pos2(centre.x + radius * angle.cos(), centre.y + radius * angle.sin()));
        }
    }
    points
}

/// A label on a small halo plate in the top start corner of `rect` (beside a line: above it at its start, or below it
/// and moved in where that would be outside the picture `pic`), at full token strength so it reads the same at any
/// strength; left out when the shape or the picture cannot hold it or when it would cover a plate in `taken` (the
/// plates drawn so far). Its access node keeps it either way.
fn label_plate(cx: &ContentPainterCx<'_>, pic: Rect, rect: Rect, label: &str, line: bool, taken: &mut Vec<Rect>) {
    let style = cx.style_cx();
    let overlay = &style.tokens.color.overlay;
    let pad = style.tokens.space.pad.control / 2.0;
    cx.with_draw(|draw| {
        let run = TextRun::new(label).role(TypeRole::Caption).color(style.color(overlay.stroke));
        let layout = draw.layout(&run, LABEL_ROOM);
        let size = layout.size() + vec2(2.0 * pad, pad);
        let plate = if line {
            // above the line, at its start; nothing is drawn outside the picture, so a line at the top edge has its
            // label below it, and a label that would pass the end edge is moved in
            let above = rect.min.y - size.y - pad;
            let y = if above < pic.min.y { rect.max.y + pad } else { above };
            let x = (rect.min.x + pad).min(pic.max.x - size.x - pad).max(pic.min.x);
            let plate = Rect::from_min_size(Pos2::new(x, y), size);
            if !pic.contains_rect(plate) {
                return;
            }
            plate
        } else {
            if size.x + 2.0 * pad > rect.width() || size.y + 2.0 * pad > rect.height() {
                return;
            }
            Rect::from_min_size(rect.min + vec2(pad, pad), size)
        };
        if taken.iter().any(|other| {
            let both = plate.intersect(*other);
            both.width() > 0.0 && both.height() > 0.0
        }) {
            return;
        }
        taken.push(plate);
        draw.fill(&PaintShape::Rect(plate, craft::ui::style::UiTokens::corner(style.tokens.shape.radius.sm)), style.color(overlay.halo));
        draw.galley(pos2(plate.min.x + pad, plate.min.y + pad / 2.0), &layout);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn a_layout_fits_by_shape_not_by_pixel_count() {
        assert!(fits((9, 16), (1080, 1920), 1.0));
        assert!(fits((9, 16), (2160, 3840), 1.0));
        assert!(fits((1080, 1920), (720, 1280), 1.0), "the aspect need not be in lowest terms");
        assert!(!fits((9, 16), (1920, 1080), 1.0));
        assert!(!fits((9, 16), (1080, 1350), 1.0));
        // the picture's shape counts, not its pixel count: 1440 × 1080 with 4:3 pixels is shown 16:9
        assert!(fits((16, 9), (1440, 1080), 4.0 / 3.0));
        assert!(!fits((16, 9), (1440, 1080), 1.0));
        // nothing fits a monitor without a picture, or a pixel shape that is not a number
        assert!(!fits((9, 16), (0, 0), 1.0) && !fits((9, 16), (1080, 0), 1.0) && !fits((9, 16), (0, 1920), 1.0));
        assert!(!fits((9, 16), (1080, 1920), f64::NAN) && !fits((9, 16), (1080, 1920), 0.0) && !fits((9, 16), (1080, 1920), f64::INFINITY));
    }

    #[test]
    fn an_aspect_is_shown_in_lowest_terms() {
        assert_eq!(aspect_text((1080, 1920)), aspect_text((9, 16)));
        assert_eq!(aspect_text((9, 16)), "9:16");
        assert_eq!(aspect_text((1920, 1080)), "16:9");
        assert_eq!(aspect_text((500, 500)), "1:1");
    }

    #[test]
    fn shapes_keep_their_place_for_any_picture_rectangle() {
        let area = [0.25, 0.1, 0.5, 0.3];
        let small = Rect::from_min_size(pos2(10.0, 20.0), vec2(90.0, 160.0));
        let large = Rect::from_min_size(pos2(-300.0, 55.0), vec2(900.0, 1600.0));
        let (a, b) = (place(small, area).expect("a place in the small picture"), place(large, area).expect("a place in the large picture"));
        for (pic, r) in [(small, a), (large, b)] {
            assert!(pic.contains_rect(r), "{r:?} is inside {pic:?}");
            assert!(r.width() > 0.0 && r.height() > 0.0);
        }
        // the same shares of both pictures: offset and size over the picture's size
        let share = |pic: Rect, r: Rect| {
            [(r.min.x - pic.min.x) / pic.width(), (r.min.y - pic.min.y) / pic.height(), r.width() / pic.width(), r.height() / pic.height()]
        };
        let (sa, sb) = (share(small, a), share(large, b));
        for k in 0..4 {
            assert!((sa[k] - sb[k]).abs() < 1e-4, "{sa:?} and {sb:?}");
            assert!((f64::from(sa[k]) - area[k]).abs() < 1e-4, "{sa:?} is not {area:?}");
        }
        assert!(b.width() > a.width(), "a larger picture gives a larger shape");
        // a picture without area, or one that is not a number, gives nothing to draw
        assert_eq!(place(Rect::from_min_size(pos2(5.0, 5.0), vec2(0.0, 100.0)), area), None);
        assert_eq!(place(Rect::from_min_max(pos2(0.0, 0.0), pos2(f32::NAN, 100.0)), area), None);
        assert_eq!(place(Rect::from_min_max(pos2(0.0, 0.0), pos2(f32::INFINITY, 100.0)), area), None);
        assert_eq!(place(small, [f64::NAN, 0.0, 0.5, 0.5]), None);
    }
}
