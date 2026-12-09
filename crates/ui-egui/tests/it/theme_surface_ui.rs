//! The shared dock and FilmCraft panel body paint the same surface in each theme.
//!
//! Production pins the craft suite's surfaces to its own palette (#5395) so a pane and its body
//! don't show a card inside a card. The port's panels draw with the framework's tokens under
//! FilmCraft's themes, so there is nothing to pin; the behaviour, one surface from the dock frame
//! to the body, is what this guards.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use egui::{Color32, Rect, Shape};
use serde_json::json;

driver!(Driver);

fn rectangles<'a>(shape: &'a Shape, clip: Rect, out: &mut Vec<(&'a egui::epaint::RectShape, Rect)>) {
    match shape {
        Shape::Rect(rect) => out.push((rect, clip)),
        Shape::Vec(shapes) => shapes.iter().for_each(|shape| rectangles(shape, clip, out)),
        _ => {}
    }
}

/// The fill of the dock frame behind the Info panel (the smallest filled rectangle that holds the
/// body and reaches the header above it) and of the innermost filled rectangle painted behind the
/// body. `panel.Info` is the group showing the panel, header included; its lower half is body.
fn painted_surfaces(d: &mut Driver) -> (Color32, Color32) {
    let group = d.element("panel.Info").expect("the group showing the Info panel");
    let group = Rect::from_min_size(egui::pos2(group[0], group[1]), egui::vec2(group[2], group[3]));
    let body = Rect::from_min_max(egui::pos2(group.min.x + 4.0, group.center().y), group.max - egui::vec2(4.0, 4.0));
    let mut rects = Vec::new();
    for shape in &d.harness.output().shapes {
        rectangles(&shape.shape, shape.clip_rect, &mut rects);
    }
    let behind = |r: &egui::epaint::RectShape, clip: &Rect| {
        r.fill != Color32::TRANSPARENT && r.rect.expand(0.5).contains_rect(body) && clip.expand(0.5).contains(body.center())
    };
    let (index, (inner, _)) = rects
        .iter()
        .enumerate()
        .filter(|(_, (r, clip))| behind(r, clip))
        .min_by(|(_, (a, _)), (_, (b, _))| a.rect.area().total_cmp(&b.rect.area()))
        .expect("a surface is painted behind the panel body");
    let frame = rects[..=index]
        .iter()
        // the dock frame reaches the header at the group's top
        .filter(|(r, clip)| behind(r, clip) && r.rect.top() <= group.top() + 0.5)
        .min_by(|(a, _), (b, _)| a.rect.area().total_cmp(&b.rect.area()))
        .expect("the dock painted a frame behind the panel and its header");
    (frame.0.fill, inner.fill)
}

#[test]
fn dock_and_panel_body_paint_matching_surfaces_in_both_modes() {
    let mut d = Driver::open(demo_session(), builder());
    d.frames(4);
    d.ok("ui.panel.show", json!({"panel": "Info"}));
    for theme in ["dark", "light"] {
        d.ok("ui.set", json!({"theme": theme}));
        d.frames(4);
        let (frame, body) = painted_surfaces(&mut d);
        assert_eq!(frame, body, "{theme}: dock frame and panel body should meet without a contrasting card");
    }
}
