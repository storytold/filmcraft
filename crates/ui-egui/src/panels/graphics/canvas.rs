use super::{
    Affine, ClipId, FilmcraftApp, ItemKind, LayerView, Pos2, Rect, Vec2, eval_layer, layer_indices, layer_local_bounds, layer_matrix, pos2, selected_graphic,
};
use filmcraft_render::graphic_clip::{graphic_time_in_span, responsive_through_span};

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
        let layer_time = graphic_time_in_span(it, mt, responsive_through_span(seq, it)).0;
        let idx = layer_indices(&it.effects);
        for (li, &ei) in idx.iter().enumerate().rev() {
            if let Some(spec) = eval_layer(&it.effects[ei], layer_time, size).filter(|s| s.enabled) {
                let local = layer_local_bounds(&spec);
                out.push(LayerView { clip: it.id, layer: li, to_screen: base.then_apply(&layer_matrix(&spec)), canvas_to_screen: base, spec, local });
            }
        }
    }
    out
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
mod tests {
    use super::*;
    use filmcraft_engine::Session;
    use filmcraft_project::{Interpolation, Keyframe, ParamValue};
    use filmcraft_render::graphic_clip::item_layer_specs;
    use filmcraft_time::Tick;
    use serde_json::json;

    #[test]
    fn responsive_overlay_matches_render_before_a_cut_and_after_joining() {
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"fps": 25, "width": 320, "height": 180, "video": 1, "audio": 0})).unwrap();
        let clip = session.execute("graphics.newShape", json!({"shape": "rectangle", "seconds": 4, "time": 0})).unwrap()["clip"].as_u64().unwrap();
        let rate = session.sequence_rate();
        let seq_id = session.state.active_sequence.unwrap();
        let seq = std::sync::Arc::make_mut(&mut session.project).sequence_mut(seq_id).unwrap();
        let item = seq.find_item_mut(ClipId(clip)).unwrap().1;
        let index = layer_indices(&item.effects)[0];
        let layer = &mut item.effects[index];
        let mut off = Keyframe::new(Tick::ZERO, ParamValue::Bool(false));
        off.interp = Interpolation::Hold;
        layer.params.get_mut("uniform_scale").unwrap().keyframes = vec![off, Keyframe::new(rate.tick_of(50), ParamValue::Bool(true))];
        layer.params.get_mut("scale_width").unwrap().value = ParamValue::Float(50.0);

        session.execute("graphics.setResponsiveTime", json!({"clip": clip, "introFrames": 25, "outroFrames": 25})).unwrap();
        session.execute("timeline.trim", json!({"clip": clip, "edge": "out", "mode": "regular", "deltaFrames": -25})).unwrap();

        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let frame = (320, 180);
        let picture = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 180.0));
        let playhead = rate.tick_of(40);
        let check_overlay = |app: &mut FilmcraftApp| {
            app.session.set_playhead(playhead);
            let seq = app.session.active_sequence().unwrap();
            let item = seq.video_tracks[0].item_at(playhead).unwrap();
            let media_time = item.source_time_at(playhead);
            assert!(responsive_through_span(seq, item).is_none());
            let rendered = &item_layer_specs(item, media_time, frame)[0].1;
            let raw = eval_layer(&item.effects[index], media_time, frame).unwrap();
            assert!(rendered.transform.scale.x > raw.transform.scale.x, "the raw clock must produce a narrower layer");

            let overlay = &visible_layers(app, picture, frame)[0];
            let expected = overlay.canvas_to_screen.then_apply(&layer_matrix(rendered));
            let [left, top, right, bottom] = layer_local_bounds(rendered);
            let expected_quad = [(left, top), (right, top), (right, bottom), (left, bottom)].map(|(x, y)| sp(&expected, x, y));
            assert_eq!(overlay.quad(), expected_quad);
        };

        check_overlay(&mut app);
        app.session.execute("timeline.razor", json!({"clip": clip, "time": rate.tick_of(30).0})).unwrap();
        app.session.execute("sequence.joinThroughEdits", json!({"all": true})).unwrap();
        check_overlay(&mut app);
    }
}
