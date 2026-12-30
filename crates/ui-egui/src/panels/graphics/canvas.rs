use filmcraft_render::graphic_clip::item_layer_specs;
use filmcraft_render::{RenderOptions, render_clip};

use super::{
    Affine, ClipId, FilmcraftApp, ItemKind, LayerView, Pos2, Rect, TrackItem, Vec2, eval_layer, layer_indices, layer_local_bounds, layer_matrix, pos2,
    selected_graphic,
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

/// Whether `at` (graphic pixels) is in the text or shape box of a visible layer of the graphic clip `it`, gaps included.
pub(crate) fn layer_box_at(app: &FilmcraftApp, it: &TrackItem, size: (u32, u32), at: Vec2) -> bool {
    let layers = item_layer_specs(it, it.effect_time_at(app.session.playhead()), size);
    layers.iter().filter(|(_, spec)| spec.enabled).any(|(_, spec)| {
        let [left, top, right, bottom] = layer_local_bounds(spec).map(f64::from);
        let inside = |p: Vec2| (left..=right).contains(&p.x) && (top..=bottom).contains(&p.y);
        layer_matrix(spec).inverse().is_some_and(|m| inside(m.apply(at)))
    })
}

/// Whether the rendered clip `it` shows something at the document point `p` or close to it. Strokes, shadows, slanted
/// letters and effects reach out of a layer's box, move it or fill the frame, so only the picture tells.
pub(crate) fn rendered_near(app: &FilmcraftApp, it: &TrackItem, p: Vec2) -> bool {
    // One step of an 8-bit alpha: a faint layer still shows.
    const VISIBLE_ALPHA: f32 = 1.0 / 255.0;
    let (Some(seq), Some(seq_id)) = (app.session.active_sequence(), app.session.state.active_sequence) else { return false };
    // Echo holds up to 31 pictures at once.
    let has_echo = it.effects.iter().any(|effect| effect.enabled && effect.effect == "echo");
    let height = if has_echo { 180.0 } else { 540.0 };
    // Wide enough for the gaps in and between letters.
    let reach = f64::from(height) / 60.0;
    let scale = (height / seq.settings.height.max(1) as f32).min(1.0);
    let sources = app.session.media.provider(app.session.project.clone(), app.session.services.clone());
    let options = RenderOptions { scale, ..Default::default() };
    let Some(picture) = render_clip(&app.session.project, seq_id, it.id, app.session.playhead(), options, &sources) else { return false };
    let center = p * f64::from(scale);
    let pixels = |middle: f64, len: usize| (middle - reach).max(0.0) as usize..((middle + reach).max(0.0) as usize).min(len);
    pixels(center.y, picture.h).any(|y| pixels(center.x, picture.w).any(|x| picture.get(x, y)[3] >= VISIBLE_ALPHA))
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
