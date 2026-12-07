//! The shared dock and FilmCraft panel body paint the same surface in each theme.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use egui::{Color32, CornerRadius, Rect, Shape};
use filmcraft_ui_egui::theme::{ThemeKind, Tokens, craft_theme};
use serde_json::json;

driver!(Driver);

fn rectangles<'a>(shape: &'a Shape, clip: Rect, out: &mut Vec<(&'a egui::epaint::RectShape, Rect)>) {
    match shape {
        Shape::Rect(rect) => out.push((rect, clip)),
        Shape::Vec(shapes) => shapes.iter().for_each(|shape| rectangles(shape, clip, out)),
        _ => {}
    }
}

/// The two actual painted rectangles: the app body and the smallest containing dock frame
/// painted before it. The automation rectangle comes from the same body callback.
fn painted_surfaces(d: &Driver) -> (Color32, Color32) {
    let body = d.harness.state().auto.find("panel.Info").expect("Info panel body").rect;
    let body = Rect::from_min_size(egui::pos2(body[0], body[1]), egui::vec2(body[2], body[3]));
    let mut rects = Vec::new();
    for shape in &d.harness.output().shapes {
        rectangles(&shape.shape, shape.clip_rect, &mut rects);
    }
    let (index, (painted_body, _)) = rects
        .iter()
        .enumerate()
        .filter(|(_, (r, clip))| {
            r.fill != Color32::TRANSPARENT
                && r.corner_radius == CornerRadius::ZERO
                && r.stroke.is_empty()
                && r.rect.expand(0.5).contains_rect(body)
                && clip.expand(0.5).contains(body.center())
        })
        .min_by(|(_, (a, _)), (_, (b, _))| a.rect.area().total_cmp(&b.rect.area()))
        .expect("the app painted its panel body");
    assert_eq!(painted_body.fill, d.harness.state().tokens.panel_bg, "the body shape uses the app's panel token");
    let frame = rects[..index]
        .iter()
        .filter(|(r, clip)| {
            r.fill != Color32::TRANSPARENT
                && r.rect.expand(0.5).contains_rect(body)
                && clip.expand(0.5).contains(body.center())
                // The dock frame includes the header above the painted body.
                && r.rect.top() < painted_body.rect.top()
                && r.rect.width() >= painted_body.rect.width() - 0.5
                && r.rect.height() >= painted_body.rect.height() - 0.5
        })
        .min_by(|(a, _), (b, _)| a.rect.area().total_cmp(&b.rect.area()))
        .expect("the dock painted a frame behind the body");
    (frame.0.fill, painted_body.fill)
}

#[test]
fn dock_and_panel_body_paint_matching_surfaces_in_both_modes() {
    let mut d = Driver::open(demo_session(), builder());
    d.frames(4);
    d.ok("ui.panel.show", json!({"panel": "Info"}));
    for theme in ["dark", "light"] {
        d.ok("ui.set", json!({"theme": theme}));
        d.frames(4);
        let (frame, body) = painted_surfaces(&d);
        assert_eq!(frame, body, "{theme}: dock frame and panel body should meet without a contrasting card");
    }
}

#[test]
fn theme_pins_follow_accessible_contrast_changes_within_each_kind() {
    use craft_theme::{ColorToken, Rgba};

    for kind in [ThemeKind::Dark, ThemeKind::Light] {
        let standard = Tokens::for_kind(kind);
        let contrast = standard.with_appearance(None, true);
        let before = craft_theme(&standard).expect("a built-in suite theme");
        let after = craft_theme(&contrast).expect("a built-in suite theme");
        for (old, new) in [(&before.pins.dark, &after.pins.dark), (&before.pins.light, &after.pins.light)] {
            let token = ColorToken::TextFaint;
            assert_ne!(old.get(token), new.get(token), "{kind:?}: contrast must update the dock palette");
            assert_eq!(new.get(token), Some(Rgba(contrast.text_faint.to_array())));
        }
    }
}
