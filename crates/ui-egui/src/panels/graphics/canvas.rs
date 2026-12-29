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
/// are drawn, any other clip everywhere.
pub(crate) fn shows_at(project: &Project, it: &TrackItem, mt: Tick, at: Vec2) -> bool {
    let Some(ItemKind::Graphic { width, height, .. }) = project.item(it.item).map(|item| &item.kind) else { return true };
    if !it.effects.iter().filter(|effect| effect.enabled).all(keeps_layers_in_place) {
        return true;
    }
    item_layer_specs(it, mt, (*width, *height)).iter().any(|(_, spec)| spec.enabled && layer_drawn_at(spec, at))
}

/// Whether `effect` draws nothing away from a graphic's layers. Corner Pin counts, as its callers trace it back; an
/// effect that moves the picture, fills the frame or is not known does not.
fn keeps_layers_in_place(effect: &EffectInstance) -> bool {
    const FOLDERS: [&str; 6] = ["Adjust", "Blur & Sharpen", "Color Correction", "Image Control", "Keying", "Noise & Grain"];
    is_layer(effect)
        || matches!(effect.effect.as_str(), "corner_pin" | "crop" | "edge_feather" | "drop_shadow")
        || find_effect(&effect.effect).is_some_and(|def| def.intrinsic || matches!(def.category, [_, folder] if FOLDERS.contains(folder)))
}

/// Whether the text or shape box of a layer, with its background and strokes, covers `at` (graphic pixels).
fn layer_drawn_at(spec: &LayerSpec, at: Vec2) -> bool {
    let margin = f64::from(drawn_margin(spec));
    let [left, top, right, bottom] = layer_local_bounds(spec).map(f64::from);
    layer_matrix(spec).inverse().is_some_and(|m| {
        let p = m.apply(at);
        (left - margin..=right + margin).contains(&p.x) && (top - margin..=bottom + margin).contains(&p.y)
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
