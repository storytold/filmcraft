use super::canvas::unscale;
use super::text_of;
use super::{LayerContent, LayerView, Value, Vec2, json};
use craft::behavior::geometry::BoxState;
use craft::behavior::kurbo::Point;

/// The `graphics.set` properties that turn the layer's box `before` into `after`, both in the
/// units `v.to_screen` maps the layer to, as Premiere Pro edits a graphic layer through its box:
///
/// - the anchor point moved alone: the anchor and the Position move together, so the layer stays;
/// - the box moved: the Position follows;
/// - point text scales (Scale and Scale Width), the anchor point staying where the box puts it;
/// - a paragraph-text box is resized (its text re-wraps at the same size): its top-left corner is
///   the layer's origin, so when it moves the anchor point is renumbered to stay on the same spot;
///   a box without a height gets one only when a drag changes its height;
/// - a shape's Size follows the box (Scale untouched), the anchor point renumbered so that it and
///   the Position stay where they are;
/// - a path, and any other layer, stretches: Scale and Scale Width, with the Position moved to keep
///   the anchor point where the box puts it.
///
/// No rotation or skew: the box keeps the layer's axes, so in the layer's pixels both boxes are
/// rectangles from corner 0 to corner 2.
pub(super) fn props_for(v: &LayerView, before: &BoxState, after: &BoxState) -> Value {
    let Some(inverse) = v.to_screen.inverse() else { return json!({}) };
    let local = |p: Point| inverse.apply(Vec2::new(p.x, p.y));
    let tr = &v.spec.transform;
    // a move on the view's units, in the graphic canvas's units
    let on_canvas = |from: Vec2, to: Vec2| unscale(&v.canvas_to_screen, egui::vec2((to.x - from.x) as f32, (to.y - from.y) as f32));
    if before.quad == after.quad {
        let (from, to) = (local(before.pivot), local(after.pivot));
        let delta = on_canvas(Vec2::new(before.pivot.x, before.pivot.y), Vec2::new(after.pivot.x, after.pivot.y));
        return json!({
            "anchor": [tr.anchor.x + to.x - from.x, tr.anchor.y + to.y - from.y],
            "position": [tr.position.x + delta.x, tr.position.y + delta.y],
        });
    }
    let (o0, o2, n0, n2) = (local(before.quad[0]), local(before.quad[2]), local(after.quad[0]), local(after.quad[2]));
    let (width, height, new_width, new_height) = (o2.x - o0.x, o2.y - o0.y, n2.x - n0.x, n2.y - n0.y);
    let ratio = |a: f64, b: f64| if b.abs() > f64::EPSILON { a / b } else { 1.0 };
    let (fx, fy) = (ratio(new_width, width), ratio(new_height, height));
    // where the change takes the anchor point, and the Position that keeps it there
    let anchor = Vec2::new(tr.anchor.x, tr.anchor.y);
    let carried = Vec2::new(n0.x + (anchor.x - o0.x) * fx, n0.y + (anchor.y - o0.y) * fy);
    // an anchor the box keeps in place moves by the rounding of the screen's f32 corners only
    let kept = (carried.x - anchor.x).abs() < 1e-3 && (carried.y - anchor.y).abs() < 1e-3;
    let delta = if kept { Vec2::new(0.0, 0.0) } else { on_canvas(v.to_screen.apply(anchor), v.to_screen.apply(carried)) };
    let position = json!([tr.position.x + delta.x, tr.position.y + delta.y]);
    if (fx - 1.0).abs() < 1e-9 && (fy - 1.0).abs() < 1e-9 {
        return json!({"position": position});
    }

    if let Some(text) = text_of(&v.spec) {
        if !is_paragraph(text) {
            let mut props = json!({"scale": tr.scale.y * 100.0 * fy, "scale_width": tr.scale.x * 100.0 * fx, "position": position});
            if (fx - fy).abs() > 1e-6 {
                props["uniform_scale"] = json!(false);
            }
            return props;
        }
        let mut props = json!({
            "box_width": f64::from(text.box_width) + new_width - width,
            "anchor": [tr.anchor.x - (n0.x - o0.x), tr.anchor.y - (n0.y - o0.y)],
        });
        if text.box_height > 0.0 {
            props["box_height"] = json!(f64::from(text.box_height) + new_height - height);
        } else if (new_height - height).abs() > 1e-4 {
            props["box_height"] = json!(new_height);
        }
        return props;
    }

    if let LayerContent::Shape(shape) = &v.spec.content
        && shape.shape != 3
    {
        // the shape is drawn from its Size about the layer's origin, which moves to `origin`
        let origin = (n0.x - o0.x * fx, n0.y - o0.y * fy);
        return json!({
            "size": [f64::from(shape.size.0) * fx, f64::from(shape.size.1) * fy],
            "anchor": [tr.anchor.x - origin.0, tr.anchor.y - origin.1],
        });
    }

    let mut props = json!({"scale": tr.scale.y * 100.0 * fy, "scale_width": tr.scale.x * 100.0 * fx, "position": position});
    if (fx - fy).abs() > 1e-6 {
        props["uniform_scale"] = json!(false);
    }
    props
}

/// Paragraph text: wrapped in a box (vertical text never is).
pub(super) fn is_paragraph(t: &filmcraft_project::graphic::TextProps) -> bool {
    t.box_width > 0.0 && !t.vertical
}
