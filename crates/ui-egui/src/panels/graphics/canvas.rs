use filmcraft_project::graphic::{StrokeStyle, is_layer};
use filmcraft_project::{Project, find_effect};
use filmcraft_render::graphic_clip::item_layer_specs;

use super::{
    Affine, ClipId, EffectInstance, FilmcraftApp, ItemKind, LayerSpec, LayerView, Pos2, Rect, Tick, TrackItem, Vec2, eval_layer, layer_indices,
    layer_local_bounds, layer_matrix, pos2, selected_graphic,
};

pub(super) fn sp(a: &Affine, x: f32, y: f32) -> Pos2 {
    let v = a.apply(Vec2::new(x as f64, y as f64));
    pos2(v.x as f32, v.y as f32)
}

pub(super) fn screen_scale(a: &Affine) -> f32 {
    (a.a * a.d - a.b * a.c).abs().sqrt() as f32
}

/// Sequence pixels → screen points on the monitor picture `pic`. The picture shows the frame at its
/// display aspect, so with non-square sequence pixels the two axes scale differently.
fn frame_to_screen(pic: Rect, frame: (u32, u32)) -> Affine {
    let (kx, ky) = (pic.width() as f64 / frame.0.max(1) as f64, pic.height() as f64 / frame.1.max(1) as f64);
    Affine::translate(pic.min.x as f64, pic.min.y as f64).then_apply(&Affine::scale(kx, ky))
}

/// Layers of the graphic clips visible at the playhead, front-most first, mapped onto `pic`. A
/// layer whose visibility is off is not in the picture, so it has no box and cannot be clicked
/// either.
pub fn visible_layers(app: &FilmcraftApp, pic: Rect, frame: (u32, u32)) -> Vec<LayerView> {
    let Some(seq) = app.session.active_sequence() else { return Vec::new() };
    let t = app.session.playhead();
    let screen = frame_to_screen(pic, frame);
    let mut out = Vec::new();
    for tr in seq.video_tracks.iter().rev() {
        if !tr.enabled {
            continue;
        }
        let Some(it) = tr.item_at(t) else { continue };
        if !it.enabled {
            continue;
        }
        let Some(ItemKind::Graphic { width, height, .. }) = app.session.project.item(it.item).map(|p| &p.kind) else { continue };
        let size = (*width, *height);
        let mt = it.source_time_at(t);
        let base = screen.then_apply(&filmcraft_render::motion_matrix(seq, it, size, None, mt));
        let idx = layer_indices(&it.effects);
        for (li, &ei) in idx.iter().enumerate().rev() {
            if let Some(spec) = eval_layer(&it.effects[ei], mt, size).filter(|s| s.enabled) {
                let local = layer_local_bounds(&spec);
                out.push(LayerView { clip: it.id, layer: li, to_screen: base.then_apply(&layer_matrix(&spec)), canvas_to_screen: base, spec, local });
            }
        }
    }
    out
}

/// Whether clip `it` has a picture at `at` (its own pixels) at media time `mt`: a graphic only where its visible layers
/// and their shadows are drawn, any other clip everywhere.
pub(crate) fn shows_at(project: &Project, it: &TrackItem, mt: Tick, at: Vec2) -> bool {
    let Some(ItemKind::Graphic { width, height, .. }) = project.item(it.item).map(|item| &item.kind) else { return true };
    let Some(copies) = layer_copies(it, mt) else { return true };
    let layers = item_layer_specs(it, mt, (*width, *height));
    copies.iter().any(|copy| layers.iter().any(|(_, spec)| spec.enabled && layer_drawn_at(spec, at - copy.offset, copy.blur)))
}

/// Where the effects of a graphic draw its layers.
#[derive(Clone, Copy, Default)]
struct LayerCopy {
    /// From the layers' own place.
    offset: Vec2,
    /// How far soft edges still reach clearly past the layers.
    blur: f64,
}

/// The layers of a graphic and their Drop Shadows. `None` when an effect draws anywhere else. Corner Pin counts as keeping
/// the layers in place, as the callers trace it back, but a shadow of the pinned picture does not.
fn layer_copies(it: &TrackItem, mt: Tick) -> Option<Vec<LayerCopy>> {
    const MAX_COPIES: usize = 64;
    let mut copies = vec![LayerCopy::default()];
    let mut pinned = false;
    for effect in it.effects.iter().filter(|effect| effect.enabled) {
        pinned |= effect.effect == "corner_pin";
        if effect.effect == "drop_shadow" && !pinned {
            cast_shadow(&mut copies, effect, mt);
        } else if !keeps_layers_in_place(effect, mt) {
            return None;
        }
        if copies.len() > MAX_COPIES {
            return None;
        }
    }
    Some(copies)
}

/// Adds the Drop Shadow of each copy. Shadow Only leaves the shadows alone, except outside a mask of the effect.
fn cast_shadow(copies: &mut Vec<LayerCopy>, effect: &EffectInstance, mt: Tick) {
    let (sin, cos) = effect.f64_at("direction", mt).to_radians().sin_cos();
    let offset = Vec2::new(sin, -cos) * effect.f64_at("distance", mt);
    // The renderer's sigma: past it, less than a sixth of the shadow is left.
    let blur = effect.f64_at("softness", mt) / 2.0;
    let visible = effect.f64_at("opacity", mt) > 0.0;
    let shadows: Vec<_> = copies.iter().filter(|_| visible).map(|copy| LayerCopy { offset: copy.offset + offset, blur: copy.blur + blur }).collect();
    if is_on(effect, "only", mt) && effect.masks.is_empty() {
        copies.clear();
    }
    copies.extend(shadows);
}

fn is_on(effect: &EffectInstance, param: &str, mt: Tick) -> bool {
    effect.param(param).and_then(|p| p.value_at(mt).as_bool()).unwrap_or(false)
}

/// Whether `effect`, with its settings at `mt`, draws nothing away from a graphic's layers. An effect that moves the
/// picture, fills the frame or is not known does not.
fn keeps_layers_in_place(effect: &EffectInstance, mt: Tick) -> bool {
    const FOLDERS: [&str; 6] = ["Adjust", "Blur & Sharpen", "Color Correction", "Image Control", "Keying", "Noise & Grain"];
    const ALPHA_CHANNEL: f64 = 4.0;
    match effect.effect.as_str() {
        // Outside a mask of its own, Corner Pin leaves the picture where it was.
        "corner_pin" => effect.masks.is_empty(),
        "edge_feather" => true,
        "crop" => !is_on(effect, "zoom", mt),
        "focus_blur" => !is_on(effect, "show", mt),
        "invert" => effect.param("channel").is_none_or(|p| p.value_at(mt).as_f64() != Some(ALPHA_CHANNEL)),
        "alpha_adjust" => !["ignore", "invert", "mask_only"].iter().any(|param| is_on(effect, param, mt)),
        "rounded_crop" => effect.f64_at("border", mt) <= 0.0,
        id => is_layer(effect) || find_effect(id).is_some_and(|def| def.intrinsic || matches!(def.category, [_, folder] if FOLDERS.contains(folder))),
    }
}

/// Whether the text or shape box of a layer, with its background and strokes, or its shadow covers `at`, or
/// comes as close as `reach` (both in graphic pixels).
fn layer_drawn_at(spec: &LayerSpec, at: Vec2, reach: f64) -> bool {
    let matrix = layer_matrix(spec);
    let margin = drawn_margin(spec) + reach as f32 / screen_scale(&matrix).max(f32::EPSILON);
    let [left, top, right, bottom] = layer_local_bounds(spec).map(f64::from);
    let covers = |p: Vec2, margin: f32| {
        let margin = f64::from(margin);
        (left - margin..=right + margin).contains(&p.x) && (top - margin..=bottom + margin).contains(&p.y)
    };
    matrix.inverse().is_some_and(|m| {
        let p = m.apply(at);
        // The outer half of a shadow's blur is too faint to click.
        let on_shadow = spec.appearance.shadow.as_ref().filter(|shadow| shadow.color[3] > 0.0).is_some_and(|shadow| {
            let offset = Vec2::new(f64::from(shadow.offset.0), f64::from(shadow.offset.1));
            covers(p - offset, margin + shadow.size + shadow.blur / 2.0)
        });
        covers(p, margin) || on_shadow
    })
}

/// How far a layer's background or its widest stroke reaches past its box, in layer pixels.
fn drawn_margin(spec: &LayerSpec) -> f32 {
    let background = spec.appearance.background.map_or(0.0, |(_, padding, _)| padding);
    let styles = spec.appearance.strokes.iter().flat_map(|stroke| std::iter::once(&stroke.style).chain(&stroke.runs));
    styles.filter(|style| style.active()).map(stroke_reach).fold(background.max(0.0), f32::max)
}

/// How far a stroke reaches outside the outline: a centre one by half its width, an inner one not at all.
fn stroke_reach(style: &StrokeStyle) -> f32 {
    match style.kind {
        1 => style.width / 2.0,
        2 => 0.0,
        _ => style.width,
    }
}

/// Screen → graphic-canvas mapping for new layers: the selected graphic clip under the playhead
/// (its Motion applies), else the sequence frame.
pub(super) fn canvas_target(app: &FilmcraftApp, pic: Rect, frame: (u32, u32)) -> (Option<ClipId>, Affine) {
    let screen = frame_to_screen(pic, frame);
    let t = app.session.playhead();
    if let Some((c, it)) = selected_graphic(app)
        && it.range().contains(t)
        && let Some(seq) = app.session.active_sequence()
        && let Some(ItemKind::Graphic { width, height, .. }) = app.session.project.item(it.item).map(|p| &p.kind)
    {
        let m = screen.then_apply(&filmcraft_render::motion_matrix(seq, &it, (*width, *height), None, it.source_time_at(t)));
        return (Some(c), m);
    }
    (None, screen)
}

pub(super) fn to_canvas(m: &Affine, p: Pos2) -> Vec2 {
    m.inverse().map(|i| i.apply(Vec2::new(p.x as f64, p.y as f64))).unwrap_or_default()
}

/// A screen offset in the units `m` maps to the screen (its translation left out).
pub(crate) fn unscale(m: &Affine, off: egui::Vec2) -> Vec2 {
    Affine { e: 0.0, f: 0.0, ..*m }.inverse().map(|i| i.apply(Vec2::new(off.x as f64, off.y as f64))).unwrap_or_default()
}

#[cfg(test)]
mod layer_copies_tests;
