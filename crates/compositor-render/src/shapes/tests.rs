//! Render-level tests for shape-layer path operators and paint items.

use effectcraft_color::Label;
use effectcraft_keyframe::{Gradient, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, PropGroup};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};

use crate::render_frame;

/// A 200×100 comp with one shape layer (origin at the comp centre, 100,50) holding `items` at the
/// top level of its contents.
fn shape_comp(items: impl FnOnce(&mut Ids) -> Vec<PropGroup>) -> (Project, ItemId) {
    shape_comp_sized(200, 100, items)
}

fn shape_comp_sized(w: u32, h: u32, items: impl FnOnce(&mut Ids) -> Vec<PropGroup>) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(w, h, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let mut l = build::layer(&mut p, &comp, "Shape Layer 1", LayerSource::Shape, (w, h), None);
    let mut next = p.next_id;
    let items = items(&mut Ids(&mut next));
    p.next_id = next;
    let contents = l.props.sub_mut("contents").unwrap();
    for i in items {
        contents.children.push(i.into());
    }
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn frame(p: &Project, cid: ItemId) -> Image {
    render_frame(p, cid, Tick::ZERO, 1.0)
}

fn alpha(img: &Image, x: i64, y: i64) -> f32 {
    img.get(x, y)[3]
}

fn coverage(img: &Image) -> f32 {
    img.data.iter().map(|px| px[3]).sum()
}

fn set(g: &mut PropGroup, path: &str, v: Value) {
    g.prop_mut(path).unwrap_or_else(|| panic!("no {path}")).value = v;
}

fn op(ids: &mut Ids, kind: &str, params: &[(&str, Value)]) -> PropGroup {
    let mut g = build::shape_simple_op(ids, kind).unwrap();
    for (k, v) in params {
        set(&mut g, k, v.clone());
    }
    g
}

const RED: [f64; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f64; 4] = [0.0, 1.0, 0.0, 1.0];

#[test]
fn stroke_composite_changes_the_render_with_fixed_contents_order() {
    let draw = |composite: Option<u32>, move_stroke: bool| {
        let (p, cid) = shape_comp_sized(100, 100, |ids| {
            let rect = build::shape_rect(ids, [60.0, 60.0], [0.0; 2], 0.0);
            let fill = build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0]);
            let mut stroke = build::shape_stroke(ids, RED, 16.0);
            if let Some(value) = composite {
                set(&mut stroke, "composite", Value::Enum(value));
            }
            if move_stroke { vec![rect, stroke, fill] } else { vec![rect, fill, stroke] }
        });
        frame(&p, cid)
    };
    let default = draw(None, false);
    let below = draw(Some(0), false);
    let above = draw(Some(1), false);
    assert!(default.data == below.data, "the default remains Below Previous");
    assert!(below.get(24, 50)[2] > 0.99, "Fill covers the inner half of a Below stroke");
    assert!(above.get(24, 50)[0] > 0.99, "Above puts the stroke over the fill: {:?}", above.get(24, 50));
    assert!(above.data == draw(None, true).data, "Composite is the paint-order override, without moving Contents");
    for img in [&below, &above] {
        assert!(img.get(50, 50)[2] > 0.99, "the centre stays filled");
        assert!(img.get(16, 50)[0] > 0.99, "the outer half stays stroked");
    }
}

#[test]
fn composite_is_shared_by_fill_and_gradient_stroke_paint() {
    for gradient in [false, true] {
        let draw = |above: bool, moved: bool| {
            let (p, cid) = shape_comp_sized(100, 100, |ids| {
                let rect = build::shape_rect(ids, [60.0, 60.0], [0.0; 2], 0.0);
                let fill = build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0]);
                let stroke = if gradient {
                    let colors =
                        Gradient { colors: vec![(0.0, RED.map(|v| v as f32)), (1.0, GREEN.map(|v| v as f32))], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
                    build::shape_gradient_stroke(ids, false, [-30.0, 0.0], [30.0, 0.0], colors, 16.0)
                } else {
                    build::shape_stroke(ids, RED, 16.0)
                };
                let (previous, mut paint) = if gradient { (fill, stroke) } else { (stroke, fill) };
                set(&mut paint, "composite", Value::Enum(u32::from(above)));
                if moved { vec![rect, paint, previous] } else { vec![rect, previous, paint] }
            });
            frame(&p, cid)
        };
        let (below, above) = (draw(false, false), draw(true, false));
        assert!(below.data != above.data, "gradient stroke={gradient}: Composite must change the frame");
        assert!(above.data == draw(false, true).data, "the same override applies to the exposed paint property");
    }
}

#[test]
fn composite_does_not_promote_parent_paint_over_a_nested_group() {
    for own_fill in [false, true] {
        let draw = |above: bool| {
            let (p, cid) = shape_comp_sized(100, 100, |ids| {
                let rect = build::shape_rect(ids, if own_fill { [12.0, 12.0] } else { [60.0, 60.0] }, if own_fill { [-26.0, 0.0] } else { [0.0; 2] }, 0.0);
                let fill = build::shape_fill(ids, GREEN);
                let mut items = vec![build::shape_group(ids, "Nested paint", vec![rect, fill])];
                if own_fill {
                    items.push(build::shape_rect(ids, [60.0, 60.0], [0.0; 2], 0.0));
                    items.push(build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0]));
                }
                let mut stroke = build::shape_stroke(ids, RED, 16.0);
                set(&mut stroke, "composite", Value::Enum(u32::from(above)));
                items.push(stroke);
                items
            });
            frame(&p, cid)
        };
        let (below, above) = (draw(false), draw(true));
        assert!(above.get(24, 50)[1] > 0.99, "nested paint retains its stacking position");
        assert_eq!(below.get(24, 50), above.get(24, 50));
        if own_fill {
            assert!(below.get(76, 50)[2] > 0.99 && above.get(76, 50)[0] > 0.99, "only the parent's previous paint is overridden");
        } else {
            assert!(below.data == above.data, "there is no previous paint in the parent group");
        }
    }
}

#[test]
fn stroke_composite_finds_noncontiguous_previous_paint_in_its_group() {
    let draw = |above: bool| {
        let (p, cid) = shape_comp(|ids| {
            let rect = build::shape_rect(ids, [40.0, 40.0], [-40.0, 0.0], 0.0);
            let fill = build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0]);
            let other_rect = build::shape_rect(ids, [20.0, 20.0], [50.0, 0.0], 0.0);
            let other_fill = build::shape_fill(ids, GREEN);
            let group = build::shape_group(ids, "Disjoint nested group", vec![other_rect, other_fill]);
            let mut stroke = build::shape_stroke(ids, RED, 8.0);
            set(&mut stroke, "composite", Value::Enum(u32::from(above)));
            vec![rect, fill, group, stroke]
        });
        frame(&p, cid)
    };
    let (below, above) = (draw(false), draw(true));
    assert!(below.get(42, 50)[2] > 0.99 && above.get(42, 50)[0] > 0.99, "the earlier local Fill remains Previous across a nested group");
    assert_eq!(below.get(150, 50), above.get(150, 50));
    assert!(above.get(150, 50)[1] > 0.99, "the nested group's disjoint interior stays painted");
}

#[test]
fn stroke_composite_changes_paint_inside_and_after_repeaters() {
    let draw = |above: bool, stroke_first: bool, copy_composite: u32| {
        let (p, cid) = shape_comp_sized(100, 100, |ids| {
            let mut items = vec![build::shape_rect(ids, [20.0, 40.0], [-15.0, 0.0], 0.0), build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0])];
            let mut stroke = build::shape_stroke(ids, RED, 8.0);
            set(&mut stroke, "composite", Value::Enum(u32::from(above)));
            let mut repeater = build::shape_repeater(ids, 2.0, [30.0, 0.0]);
            set(&mut repeater, "composite", Value::Enum(copy_composite));
            if stroke_first {
                items.extend([stroke, repeater]);
            } else {
                items.extend([repeater, stroke]);
            }
            items
        });
        frame(&p, cid)
    };
    for copies in [0, 1] {
        for before in [false, true] {
            let (below, above) = (draw(false, before, copies), draw(true, before, copies));
            for x in [27, 57] {
                assert!(below.get(x, 50)[2] > 0.99 && above.get(x, 50)[0] > 0.99, "stroke before repeater={before}, copy Composite={copies}, x={x}");
            }
            assert!(below.data.iter().zip(&above.data).all(|(a, b)| (a[3] - b[3]).abs() < 1e-6), "paint order preserves the repeated geometry");
        }
    }
}

#[test]
fn stroke_composite_preserves_existing_repeater_copy_order() {
    let draw = |copies: u32, stroke_above: bool| {
        let (p, cid) = shape_comp_sized(100, 100, |ids| {
            let rect = build::shape_rect(ids, [40.0, 40.0], [-10.0, 0.0], 0.0);
            let colors = Gradient { colors: vec![(0.0, RED.map(|v| v as f32)), (1.0, GREEN.map(|v| v as f32))], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
            let fill = build::shape_gradient_fill(ids, false, [-30.0, 0.0], [10.0, 0.0], colors);
            let mut stroke = build::shape_stroke(ids, [0.0, 0.0, 1.0, 1.0], 8.0);
            set(&mut stroke, "composite", Value::Enum(u32::from(stroke_above)));
            let mut repeater = build::shape_repeater(ids, 2.0, [20.0, 0.0]);
            set(&mut repeater, "composite", Value::Enum(copies));
            vec![rect, fill, stroke, repeater]
        });
        frame(&p, cid).get(50, 50)
    };
    let first = draw(0, false);
    let second = draw(1, false);
    // This point lies inside both copies, away from either stroke. The shifted
    // gradient makes their order visible independently of Stroke Composite.
    assert!((first[0] - second[0]).abs() > 0.2);
    assert_eq!(first, draw(0, true));
    assert_eq!(second, draw(1, true));
}

#[test]
fn stroke_composite_keeps_group_and_layer_transforms() {
    let draw = |above: bool, moved: bool| {
        let (mut p, cid) = shape_comp_sized(100, 100, |ids| {
            let rect = build::shape_rect(ids, [60.0, 40.0], [0.0; 2], 0.0);
            let fill = build::shape_fill(ids, [0.0, 0.0, 1.0, 1.0]);
            let mut stroke = build::shape_stroke(ids, RED, 12.0);
            set(&mut stroke, "composite", Value::Enum(u32::from(above)));
            let mut group = build::shape_group(ids, "Transformed", if moved { vec![rect, stroke, fill] } else { vec![rect, fill, stroke] });
            set(&mut group, "transform/position", Value::Vec2([12.0, -3.0]));
            set(&mut group, "transform/scale", Value::Vec2([120.0, 80.0]));
            set(&mut group, "transform/rotation", Value::Scalar(19.0));
            vec![group]
        });
        let layer = &mut p.comp_mut(cid).unwrap().layers[0];
        set(&mut layer.props, "transform/position", Value::Vec2([45.0, 55.0]));
        set(&mut layer.props, "transform/rotation", Value::Scalar(-7.0));
        frame(&p, cid)
    };
    let above = draw(true, false);
    assert!(above.data != draw(false, false).data, "Composite changes the transformed paint overlap");
    assert!(above.data == draw(false, true).data, "only stacking changes in the transformed group");
}

#[test]
fn merge_add_feeds_fill_below_and_drops_paint_above() {
    let (p, cid) = shape_comp(|ids| {
        vec![
            build::shape_rect(ids, [40.0, 40.0], [-20.0, 0.0], 0.0),
            build::shape_rect(ids, [40.0, 40.0], [20.0, 0.0], 0.0),
            build::shape_fill(ids, RED),
            op(ids, "merge", &[("mode", Value::Enum(1))]),
            build::shape_fill(ids, GREEN),
        ]
    });
    let img = frame(&p, cid);
    let c = img.get(100, 50);
    assert!(c[1] > 0.99 && c[0] < 0.01, "merged path painted by the fill below only: {c:?}");
    assert!(img.get(65, 50)[1] > 0.99 && img.get(135, 50)[1] > 0.99);
    assert!((coverage(&img) - 80.0 * 40.0).abs() < 20.0, "{}", coverage(&img));
}

/// A shape layer's Contents of two whole groups, each with its own red fill, and a Merge Paths in
/// `mode`, with a green fill below it if `fill`. The rectangles span x 70..110 (on top) and 90..130.
fn merged_groups(mode: u32, fill: bool) -> Image {
    let (p, cid) = shape_comp(|ids| {
        let (r1, f1) = (build::shape_rect(ids, [40.0, 40.0], [-10.0, 0.0], 0.0), build::shape_fill(ids, RED));
        let (r2, f2) = (build::shape_rect(ids, [40.0, 40.0], [10.0, 0.0], 0.0), build::shape_fill(ids, RED));
        let mut items = vec![
            build::shape_group(ids, "Group 1", vec![r1, f1]),
            build::shape_group(ids, "Group 2", vec![r2, f2]),
            op(ids, "merge", &[("mode", Value::Enum(mode))]),
        ];
        if fill {
            items.push(build::shape_fill(ids, GREEN));
        }
        items
    });
    frame(&p, cid)
}

/// #2175: Merge Paths below whole groups merges them. Their paths go into the merge and their own
/// paints stop rendering, so the paint below it alone paints the result, in every mode.
#[test]
fn merge_paths_below_groups_merges_them_in_every_mode() {
    // Mode, area, and whether the top rectangle's own part, the overlap and the other's own part
    // are covered.
    let cases = [
        (0, 60.0 * 40.0, [true, true, true]),
        (1, 60.0 * 40.0, [true, true, true]),
        (2, 20.0 * 40.0, [true, false, false]),
        (3, 20.0 * 40.0, [false, true, false]),
        (4, 40.0 * 40.0, [true, false, true]),
    ];
    for (mode, area, covered) in cases {
        let img = merged_groups(mode, true);
        assert!((coverage(&img) - area).abs() < 20.0, "mode {mode}: {}", coverage(&img));
        for (x, inside) in [80, 100, 120].into_iter().zip(covered) {
            let c = img.get(x, 50);
            assert_eq!(c[3] > 0.99, inside, "mode {mode} at x {x}: {c:?}");
            assert!(c[0] < 0.01, "mode {mode} at x {x}: the groups' red does not render: {c:?}");
        }
    }
}

/// A Merge Paths with no paint below it paints nothing: the paint above it, in the groups too, has
/// gone with its paths into the merge. Add ▸ Merge Paths adds the paint (#2175).
#[test]
fn merge_paths_with_no_paint_below_renders_nothing() {
    assert_eq!(coverage(&merged_groups(0, false)), 0.0);
}

/// #1174, for projects saved before #2175: a Merge Paths below a group that holds the shape and its
/// paint kept the group's paint rendering. Saved that way (Mode alone, no Keep Group Paint), and
/// opened (Keep Group Paint added on), the group rectangle still renders, also with a paint above
/// the merge in its own group, which it drops as it did.
#[test]
fn merge_paths_saved_before_2175_keeps_the_group_paint() {
    for (mode, opened) in [(0u32, false), (1, false), (0, true), (1, true)] {
        let (p, cid) = shape_comp(|ids| {
            let rect = build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0);
            let fill = build::shape_fill(ids, RED);
            let mut contents = ids.group("contents", "Contents");
            contents.children.push(build::shape_group(ids, "Group 1", vec![rect, fill]).into());
            contents.children.push(build::shape_rect(ids, [20.0, 20.0], [60.0, 0.0], 0.0).into());
            contents.children.push(build::shape_fill(ids, GREEN).into());
            let mut merge = op(ids, "merge", &[("mode", Value::Enum(mode))]);
            merge.children.retain(|c| c.match_id() != build::MERGE_KEEP_GROUP_PAINT);
            contents.children.push(merge.into());
            if opened {
                assert!(build::upgrade_shape_contents(ids, &mut contents));
                let merge = contents.groups().find(|g| g.match_id == "merge").unwrap();
                assert_eq!(merge.get(build::MERGE_KEEP_GROUP_PAINT).unwrap().value, Value::Bool(true));
                assert!(!build::upgrade_shape_contents(ids, &mut contents), "once");
            }
            contents.groups().cloned().collect()
        });
        let img = frame(&p, cid);
        let c = img.get(100, 50);
        assert!(c[0] > 0.99 && c[1] < 0.01 && c[3] > 0.99, "mode {mode}, opened {opened}: group rectangle must still render, got {c:?}");
        assert!((coverage(&img) - 40.0 * 40.0).abs() < 20.0, "mode {mode}, opened {opened}: {}", coverage(&img));
        assert!(alpha(&img, 160, 50) < 0.01, "mode {mode}, opened {opened}: the Fill above the merge in its own group is dropped");
    }
}

/// A Merge Paths made now isn't upgraded: the saved-project
/// compatibility above leaves new merges alone (#2175).
#[test]
fn a_new_merge_paths_needs_no_upgrade() {
    let mut next = 1;
    let mut ids = Ids(&mut next);
    let merge = build::shape_simple_op(&mut ids, "merge").unwrap();
    let mut contents = ids.group("contents", "Contents").with(merge);
    assert!(!build::upgrade_shape_contents(&mut ids, &mut contents));
}

#[test]
fn merge_subtract_and_intersect() {
    let sub = |mode: u32| {
        let (p, cid) = shape_comp(|ids| {
            vec![
                build::shape_rect(ids, [80.0, 60.0], [0.0, 0.0], 0.0),
                build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0),
                op(ids, "merge", &[("mode", Value::Enum(mode))]),
                build::shape_fill(ids, RED),
            ]
        });
        frame(&p, cid)
    };
    let s = sub(2);
    assert!(alpha(&s, 100, 50) < 0.01, "hole");
    assert!(alpha(&s, 70, 50) > 0.99);
    assert!((coverage(&s) - (80.0 * 60.0 - 400.0)).abs() < 20.0);
    let i = sub(3);
    assert!(alpha(&i, 100, 50) > 0.99);
    assert!(alpha(&i, 70, 50) < 0.01);
    assert!((coverage(&i) - 400.0).abs() < 10.0);
}

#[test]
fn offset_paths_grow_and_shrink_fill() {
    let run = |amount: f64| {
        let (p, cid) = shape_comp(|ids| {
            vec![build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0), op(ids, "offset", &[("amount", Value::Scalar(amount))]), build::shape_fill(ids, RED)]
        });
        frame(&p, cid)
    };
    let g = run(10.0);
    assert!((coverage(&g) - 60.0 * 60.0).abs() < 20.0, "{}", coverage(&g));
    assert!(alpha(&g, 100 + 25, 50) > 0.99);
    let s = run(-10.0);
    assert!((coverage(&s) - 20.0 * 20.0).abs() < 10.0, "{}", coverage(&s));
}

#[test]
fn operators_below_repeater_act_on_copies() {
    let (p, cid) = shape_comp(|ids| {
        let mut rep = build::shape_repeater(ids, 3.0, [30.0, 0.0]);
        set(&mut rep, "transform/position", Value::Vec2([30.0, 0.0]));
        vec![build::shape_rect(ids, [20.0, 20.0], [-30.0, 0.0], 0.0), rep, op(ids, "offset", &[("amount", Value::Scalar(2.0))]), build::shape_fill(ids, RED)]
    });
    let img = frame(&p, cid);
    // Three 24×24 squares (offset by 2) at x = -30, 0, 30.
    for cx in [70, 100, 130] {
        assert!(alpha(&img, cx, 50) > 0.99, "copy at {cx}");
        assert!(alpha(&img, cx + 11, 50) > 0.99, "offset applied to copy at {cx}");
    }
    assert!((coverage(&img) - 3.0 * 24.0 * 24.0).abs() < 30.0, "{}", coverage(&img));
}

/// After Effects 2026 (case 709): a 400 × 200 rectangle with Fill, then a Repeater of 3 copies
/// (Position 150, 60, Rotation 10, Scale 90 / 80, End Opacity 40) gives the copies 100 %, 80 %
/// and 60 % opacity (EffectCraft gave 70 % and 40 %). The points are comp pixels where AE shows
/// only the last copy, only the middle one, and both.
#[test]
fn repeater_copy_opacity_matches_after_effects() {
    let (p, cid) = shape_comp_sized(1920, 1080, |ids| {
        let mut rep = build::shape_repeater(ids, 3.0, [150.0, 60.0]);
        set(&mut rep, "transform/rotation", Value::Scalar(10.0));
        set(&mut rep, "transform/scale", Value::Vec2([90.0, 80.0]));
        set(&mut rep, "transform/endOpacity", Value::Scalar(40.0));
        let items = vec![build::shape_rect(ids, [400.0, 200.0], [0.0, 0.0], 0.0), build::shape_fill(ids, [0.0, 1.0, 0.0, 1.0]), rep];
        vec![build::shape_group(ids, "Group 1", items)]
    });
    let img = frame(&p, cid);
    // AE's green over its red layer, 153, 153, 204, 235 and 255 of 255.
    for (x, y, want) in [(1360, 700, 0.6), (1300, 620, 0.6), (1220, 560, 0.8), (1180, 630, 0.92), (1100, 600, 1.0)] {
        let a = alpha(&img, x, y);
        assert!((a - want).abs() < 2.0 / 255.0, "({x}, {y}): {a} vs AE {want}");
    }
}

#[test]
fn repeater_then_merge_unites_copies() {
    let (p, cid) = shape_comp(|ids| {
        vec![
            build::shape_rect(ids, [20.0, 20.0], [-10.0, 0.0], 0.0),
            build::shape_repeater(ids, 2.0, [10.0, 0.0]),
            op(ids, "merge", &[("mode", Value::Enum(4))]),
            build::shape_fill(ids, RED),
        ]
    });
    let img = frame(&p, cid);
    // Two squares overlapping by 10 px: exclude leaves the two 10×20 ends.
    assert!(alpha(&img, 95, 50) < 0.01);
    assert!(alpha(&img, 85, 50) > 0.99 && alpha(&img, 105, 50) > 0.99);
    assert!((coverage(&img) - 400.0).abs() < 10.0, "{}", coverage(&img));
}

#[test]
fn trim_below_stroke_trims_it() {
    let run = |end: f64| {
        let (p, cid) = shape_comp(|ids| {
            let mut t = build::shape_trim(ids, 0.0, end, 0.0);
            set(&mut t, "end", Value::Scalar(end));
            vec![build::shape_rect(ids, [60.0, 60.0], [0.0, 0.0], 0.0), build::shape_stroke(ids, [1.0; 4], 4.0), t]
        });
        coverage(&frame(&p, cid))
    };
    let full = run(100.0);
    let half = run(50.0);
    assert!(full > 900.0);
    assert!((half / full - 0.5).abs() < 0.05, "{half} / {full}");
}

#[test]
fn trim_individually_vs_simultaneously() {
    let run = |mode: u32| {
        let (p, cid) = shape_comp(|ids| {
            let items = vec![build::shape_rect(ids, [40.0, 40.0], [-40.0, 0.0], 0.0), build::shape_stroke(ids, [1.0; 4], 2.0)];
            let a = build::shape_group(ids, "A", items);
            let items = vec![build::shape_rect(ids, [40.0, 40.0], [40.0, 0.0], 0.0), build::shape_stroke(ids, [1.0; 4], 2.0)];
            let b = build::shape_group(ids, "B", items);
            let mut t = build::shape_trim(ids, 0.0, 50.0, 0.0);
            set(&mut t, "mode", Value::Enum(mode));
            vec![a, b, t]
        });
        let img = frame(&p, cid);
        let left: f32 = (0..100).flat_map(|x| (0..100).map(move |y| (x, y))).map(|(x, y)| alpha(&img, x, y)).sum();
        let right: f32 = (100..200).flat_map(|x| (0..100).map(move |y| (x, y))).map(|(x, y)| alpha(&img, x, y)).sum();
        (left, right)
    };
    let (l, r) = run(0);
    assert!((l - r).abs() < 0.1 * l, "simultaneously: both half drawn {l} {r}");
    let (l, r) = run(1);
    assert!(l > 250.0 && r < 1.0, "individually: first path complete, second not started {l} {r}");
}

#[test]
fn gradient_stroke_paints_gradient_along_stroke() {
    let (p, cid) = shape_comp(|ids| {
        let g = Gradient { colors: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
        vec![build::shape_rect(ids, [60.0, 60.0], [0.0, 0.0], 0.0), build::shape_gradient_stroke(ids, false, [-30.0, 0.0], [30.0, 0.0], g, 6.0)]
    });
    let img = frame(&p, cid);
    let l = img.get(70, 50);
    let r = img.get(130, 50);
    assert!(l[3] > 0.99 && r[3] > 0.99, "{l:?} {r:?}");
    assert!(l[0] < 0.1 && r[0] > 0.9, "{l:?} {r:?}");
    assert!(alpha(&img, 100, 50) < 0.01, "stroke only");
}

#[test]
fn fill_blend_mode_multiply() {
    let (p, cid) = shape_comp(|ids| {
        let mut top = build::shape_fill(ids, [0.5, 0.5, 0.5, 1.0]);
        set(
            &mut top,
            "blend",
            Value::Enum(effectcraft_color::BlendMode::ALL.iter().position(|m| *m == effectcraft_color::BlendMode::Multiply).unwrap() as u32),
        );
        vec![build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0), top, build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0])]
    });
    let c = frame(&p, cid).get(100, 50);
    assert!((c[0] - 0.5).abs() < 0.01 && c[1] < 0.01, "{c:?}");
}

#[test]
fn reversed_path_direction_cuts_hole_under_non_zero() {
    let (p, cid) = shape_comp(|ids| {
        let mut inner = build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0);
        set(&mut inner, "direction", Value::Enum(1));
        vec![build::shape_rect(ids, [60.0, 60.0], [0.0, 0.0], 0.0), inner, op(ids, "merge", &[]), build::shape_fill(ids, RED)]
    });
    let img = frame(&p, cid);
    assert!(alpha(&img, 100, 50) < 0.01);
    assert!(alpha(&img, 75, 50) > 0.99);
}

#[test]
fn round_corners_clip_corner_pixels() {
    let (p, cid) = shape_comp(|ids| {
        vec![build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0), op(ids, "round", &[("radius", Value::Scalar(20.0))]), build::shape_fill(ids, RED)]
    });
    let img = frame(&p, cid);
    assert!(alpha(&img, 81, 31) < 0.01, "corner rounded off");
    assert!(alpha(&img, 100, 50) > 0.99);
    assert!((coverage(&img) - std::f32::consts::PI * 400.0).abs() < 15.0, "{}", coverage(&img));
}

/// Wiggle Paths' Spatial Phase changes the drawn shape; a whole turn draws it as at 0°.
#[test]
fn wiggle_paths_spatial_phase_renders() {
    let render = |phase: f64| {
        let (p, cid) = shape_comp(|ids| {
            vec![
                build::shape_ellipse(ids, [60.0, 60.0], [0.0, 0.0]),
                op(ids, "wiggle", &[("size", Value::Scalar(8.0)), ("correlation", Value::Scalar(0.0)), ("spatialPhase", Value::Scalar(phase))]),
                build::shape_fill(ids, RED),
            ]
        });
        render_frame(&p, cid, Tick::from_seconds_f64(0.5), 1.0).data
    };
    let zero = render(0.0);
    assert!(render(90.0) != zero, "Spatial Phase 90° draws the shape of 0°");
    assert!(render(360.0) == zero, "Spatial Phase 360° draws another shape than 0°");
}

#[test]
fn wiggle_paths_vary_over_time_deterministically() {
    let (p, cid) = shape_comp(|ids| {
        vec![build::shape_ellipse(ids, [60.0, 60.0], [0.0, 0.0]), op(ids, "wiggle", &[("size", Value::Scalar(8.0))]), build::shape_fill(ids, RED)]
    });
    let a = render_frame(&p, cid, Tick::from_seconds_f64(0.5), 1.0);
    let b = render_frame(&p, cid, Tick::from_seconds_f64(0.5), 1.0);
    let c = render_frame(&p, cid, Tick::from_seconds_f64(1.0), 1.0);
    assert_eq!(a.data, b.data);
    assert_ne!(a.data, c.data);
}

/// Alpha-weighted centroid of the pixels in columns `x0..x1`.
fn centroid(img: &Image, x0: i64, x1: i64) -> [f32; 2] {
    let (mut sx, mut sy, mut sa) = (0.0, 0.0, 0.0);
    for x in x0..x1 {
        for y in 0..img.height as i64 {
            let a = alpha(img, x, y);
            sx += a * x as f32;
            sy += a * y as f32;
            sa += a;
        }
    }
    [sx / sa, sy / sa]
}

fn wiggle_transform(ids: &mut Ids, params: &[(&str, Value)]) -> PropGroup {
    op(ids, "wiggler", params)
}

#[test]
fn wiggle_transform_moves_paths_over_time() {
    let run = |position: [f64; 2], t: f64| {
        let (p, cid) = shape_comp(|ids| {
            let w = wiggle_transform(ids, &[("transform/position", Value::Vec2(position))]);
            vec![build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0), w, build::shape_fill(ids, RED)]
        });
        render_frame(&p, cid, Tick::from_seconds_f64(t), 1.0)
    };
    // The defaults wiggle nothing: the square stays centered on pixel 99.5, 49.5.
    let rest = [99.5, 49.5];
    assert_eq!(centroid(&run([0.0, 0.0], 0.37), 0, 200), rest);
    let a = run([15.0, 15.0], 0.37);
    assert_eq!(a.data, run([15.0, 15.0], 0.37).data, "the same time gives the same frame");
    let b = run([15.0, 15.0], 1.21);
    let (ca, cb) = (centroid(&a, 0, 200), centroid(&b, 0, 200));
    assert!(ca != rest && ca != cb, "{ca:?} {cb:?}");
    for c in [ca, cb] {
        assert!((c[0] - rest[0]).abs() <= 15.01 && (c[1] - rest[1]).abs() <= 15.01, "{c:?}");
    }
    // A translation keeps the square's area.
    assert!((coverage(&a) - 400.0).abs() < 1.0, "{}", coverage(&a));
    // The layer cache keys a layer with a Wiggle Transform by time.
    let (p, cid) = shape_comp(|ids| vec![build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0), wiggle_transform(ids, &[]), build::shape_fill(ids, RED)]);
    let comp = p.comp(cid).unwrap();
    let key = |t: f64| crate::cache::layer_key(&crate::eval::EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(t)), &comp.layers[0], 1.0, false, false);
    assert_ne!(key(0.37), key(1.21));
}

#[test]
fn wiggle_transform_scales_and_rotates() {
    let run = |params: &[(&str, Value)]| {
        let (p, cid) = shape_comp(|ids| {
            let w = wiggle_transform(ids, params);
            vec![build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0), w, build::shape_fill(ids, RED)]
        });
        render_frame(&p, cid, Tick::from_seconds_f64(0.37), 1.0)
    };
    let scaled = coverage(&run(&[("transform/scale", Value::Vec2([50.0, 50.0]))]));
    assert!((scaled - 1600.0).abs() > 20.0, "{scaled}");
    let rotated = run(&[("transform/rotation", Value::Scalar(45.0))]);
    assert!((coverage(&rotated) - 1600.0).abs() < 2.0, "{}", coverage(&rotated));
    assert!(alpha(&rotated, 81, 31) < 0.5 || alpha(&rotated, 119, 31) < 0.5, "a corner turned away");
}

/// A gradient above a Wiggle Transform moves with the paths it paints, as under a group transform.
#[test]
fn wiggle_transform_moves_the_gradient_with_the_path() {
    let (p, cid) = shape_comp(|ids| {
        let g = Gradient { colors: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
        vec![
            build::shape_rect(ids, [40.0, 40.0], [0.0, 0.0], 0.0),
            build::shape_gradient_fill(ids, false, [-20.0, 0.0], [20.0, 0.0], g),
            wiggle_transform(ids, &[("transform/position", Value::Vec2([60.0, 0.0]))]),
        ]
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.37), 1.0);
    let cols: Vec<i64> = (0..200).filter(|&x| alpha(&img, x, 50) > 0.99).collect();
    let (l, r) = (cols[0], cols[cols.len() - 1]);
    assert!((l - 80).abs() > 3, "the square moved: {l}");
    let (cl, cr) = (img.get(l, 50), img.get(r, 50));
    assert!(cl[0] < 0.1 && cr[0] > 0.9, "the ramp runs edge to edge: {cl:?} {cr:?}");
}

/// A gradient that paints every copy of a Repeater moves with the copies when they wiggle alike
/// (Correlation 100).
#[test]
fn wiggle_transform_moves_a_gradient_shared_by_repeater_copies() {
    let (p, cid) = shape_comp(|ids| {
        let g = Gradient { colors: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
        vec![
            build::shape_rect(ids, [20.0, 20.0], [-60.0, 0.0], 0.0),
            build::shape_repeater(ids, 3.0, [60.0, 0.0]),
            build::shape_gradient_fill(ids, false, [0.0, -10.0], [0.0, 10.0], g),
            wiggle_transform(ids, &[("correlation", Value::Scalar(100.0)), ("transform/position", Value::Vec2([0.0, 15.0]))]),
        ]
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.9), 1.0);
    for cx in [40, 100, 160] {
        let rows: Vec<i64> = (0..100).filter(|&y| alpha(&img, cx, y) > 0.99).collect();
        let (t, b) = (rows[0], rows[rows.len() - 1]);
        assert!((t - 40).abs() > 3, "copy at {cx} moved: {t}");
        let (ct, cb) = (img.get(cx, t), img.get(cx, b));
        assert!(ct[0] < 0.1 && cb[0] > 0.9, "copy at {cx}: {ct:?} {cb:?}");
    }
}

/// A gradient over copies that wiggle on their own keeps its place: every copy shows the ramp's
/// middle at the group's origin row.
#[test]
fn wiggle_transform_keeps_a_gradient_over_copies_wiggling_apart() {
    let (p, cid) = shape_comp(|ids| {
        let g = Gradient { colors: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
        vec![
            build::shape_rect(ids, [20.0, 40.0], [-60.0, 0.0], 0.0),
            build::shape_repeater(ids, 3.0, [60.0, 0.0]),
            build::shape_gradient_fill(ids, false, [0.0, -20.0], [0.0, 20.0], g),
            wiggle_transform(ids, &[("correlation", Value::Scalar(0.0)), ("transform/position", Value::Vec2([0.0, 15.0]))]),
        ]
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.9), 1.0);
    for cx in [40, 100, 160] {
        let c = img.get(cx, 50);
        assert!(c[3] > 0.99 && (c[0] - 0.5).abs() < 0.05, "copy at {cx}: {c:?}");
    }
}

/// Copies wiggling on their own under one 50 % fill stay one paint: where they overlap, the fill
/// covers them once.
#[test]
fn wiggle_transform_keeps_one_fill_over_overlapping_copies() {
    let (p, cid) = shape_comp(|ids| {
        let mut fill = build::shape_fill(ids, RED);
        set(&mut fill, "opacity", Value::Scalar(50.0));
        vec![
            build::shape_rect(ids, [40.0, 40.0], [-20.0, 0.0], 0.0),
            build::shape_repeater(ids, 3.0, [20.0, 0.0]),
            fill,
            wiggle_transform(ids, &[("correlation", Value::Scalar(0.0)), ("transform/position", Value::Vec2([0.0, 15.0]))]),
        ]
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.9), 1.0);
    let top = img.data.iter().map(|px| px[3]).fold(0.0f32, f32::max);
    assert!((top - 0.5).abs() < 0.01, "{top}");
}

/// A long stack of Repeaters, each cleared by a zero-copy Repeater, still renders the last Repeater's copies.
#[test]
fn long_repeater_stack_with_cleared_copies_renders() {
    let (p, cid) = shape_comp(|ids| {
        let mut items = vec![];
        for _ in 0..70 {
            items.push(build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0));
            items.push(build::shape_repeater(ids, 3.0, [10.0, 0.0]));
            items.push(build::shape_repeater(ids, 0.0, [10.0, 0.0]));
        }
        items.push(build::shape_rect(ids, [20.0, 20.0], [0.0, 0.0], 0.0));
        items.push(build::shape_repeater(ids, 3.0, [30.0, 0.0]));
        items.push(wiggle_transform(ids, &[("correlation", Value::Scalar(0.0)), ("transform/position", Value::Vec2([0.0, 15.0]))]));
        items.push(build::shape_fill(ids, RED));
        items
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.37), 1.0);
    assert!((coverage(&img) - 1200.0).abs() < 2.0, "{}", coverage(&img));
}

/// Copies a Repeater makes above a Wiggle Transform wiggle on their own (Correlation 0) or as one
/// (Correlation 100); with the Wiggle Transform above the Repeater every copy wiggles the same.
#[test]
fn wiggle_transform_and_repeater_order() {
    let offsets = |wiggle_first: bool, correlation: f64| {
        let (p, cid) = shape_comp(|ids| {
            let rect = build::shape_rect(ids, [20.0, 20.0], [-60.0, 0.0], 0.0);
            let rep = build::shape_repeater(ids, 3.0, [60.0, 0.0]);
            let w = wiggle_transform(ids, &[("correlation", Value::Scalar(correlation)), ("transform/position", Value::Vec2([0.0, 15.0]))]);
            let fill = build::shape_fill(ids, RED);
            if wiggle_first { vec![rect, w, rep, fill] } else { vec![rect, rep, w, fill] }
        });
        let img = render_frame(&p, cid, Tick::from_seconds_f64(0.37), 1.0);
        [(0, 70), (70, 130), (130, 200)].map(|(x0, x1)| centroid(&img, x0, x1)[1] - 50.0)
    };
    let own = offsets(false, 0.0);
    assert!((own[0] - own[1]).abs() > 0.5 || (own[1] - own[2]).abs() > 0.5, "copies wiggle on their own: {own:?}");
    // A Repeater inside a group above the Wiggle Transform: its copies still wiggle on their own.
    let (p, cid) = shape_comp(|ids| {
        let inner = vec![build::shape_rect(ids, [20.0, 20.0], [-60.0, 0.0], 0.0), build::shape_repeater(ids, 3.0, [60.0, 0.0]), build::shape_fill(ids, RED)];
        let group = build::shape_group(ids, "Repeated", inner);
        vec![group, wiggle_transform(ids, &[("correlation", Value::Scalar(0.0)), ("transform/position", Value::Vec2([0.0, 15.0]))])]
    });
    let img = render_frame(&p, cid, Tick::from_seconds_f64(0.37), 1.0);
    let nested = [(0, 70), (70, 130), (130, 200)].map(|(x0, x1)| centroid(&img, x0, x1)[1] - 50.0);
    assert!((nested[0] - nested[1]).abs() > 0.5 || (nested[1] - nested[2]).abs() > 0.5, "nested copies: {nested:?}");
    for same in [offsets(false, 100.0), offsets(true, 0.0)] {
        assert!(same[0].abs() > 0.5, "{same:?}");
        assert!((same[0] - same[1]).abs() < 0.05 && (same[1] - same[2]).abs() < 0.05, "copies wiggle as one: {same:?}");
    }
}

#[test]
fn zigzag_and_twist_render() {
    let (p, cid) = shape_comp(|ids| {
        vec![
            build::shape_rect(ids, [60.0, 60.0], [0.0, 0.0], 0.0),
            op(ids, "zigzag", &[("size", Value::Scalar(5.0)), ("ridges", Value::Scalar(4.0))]),
            op(ids, "twist", &[("angle", Value::Scalar(45.0))]),
            build::shape_fill(ids, RED),
        ]
    });
    let img = frame(&p, cid);
    assert!(alpha(&img, 100, 50) > 0.99);
    let cov = coverage(&img);
    assert!(cov > 2000.0 && cov < 4600.0, "{cov}");
}

#[test]
fn repeater_draws_match_per_copy_bounds() {
    // Many small copies spread over a large buffer: each must rasterise correctly in its own
    // sub-rectangle.
    let (p, cid) = shape_comp_sized(400, 400, |ids| {
        let mut rep = build::shape_repeater(ids, 12.0, [0.0, 0.0]);
        set(&mut rep, "transform/rotation", Value::Scalar(30.0));
        let items = vec![build::shape_rect(ids, [10.0, 30.0], [0.0, -150.0], 3.0), build::shape_fill(ids, RED)];
        let g = build::shape_group(ids, "Tick", items);
        vec![g, rep]
    });
    let img = frame(&p, cid);
    for k in 0..12 {
        let a = (k as f64 * 30.0).to_radians();
        let (x, y) = (200.0 + 150.0 * a.sin(), 200.0 - 150.0 * a.cos());
        assert!(alpha(&img, x.round() as i64, y.round() as i64) > 0.99, "copy {k}");
    }
    assert!(alpha(&img, 200, 200) < 0.01);
    let expect = 12.0 * (300.0 - (4.0 - std::f32::consts::PI) * 9.0);
    assert!((coverage(&img) - expect).abs() < 40.0, "{}", coverage(&img));
}

fn line_path(ids: &mut Ids, from: [f64; 2], to: [f64; 2]) -> PropGroup {
    let sp = effectcraft_keyframe::ShapePath {
        vertices: vec![from, to],
        in_tangents: vec![[0.0; 2]; 2],
        out_tangents: vec![[0.0; 2]; 2],
        closed: false,
        feather: Vec::new(),
    };
    build::shape_path(ids, sp)
}

fn column_alpha(img: &Image, x: i64) -> f32 {
    (0..img.height as i64).map(|y| alpha(img, x, y)).sum()
}

#[test]
fn stroke_taper_narrows_the_ends() {
    // A horizontal line from x = 20 to 180 (layer −80…80), 20 px wide, tapered over 40 px at both ends.
    let (p, cid) = shape_comp(|ids| {
        let mut st = build::shape_stroke(ids, RED, 20.0);
        set(&mut st, "taper/startLength", Value::Scalar(40.0));
        set(&mut st, "taper/endLength", Value::Scalar(40.0));
        set(&mut st, "taper/startWidth", Value::Scalar(0.0));
        set(&mut st, "taper/endWidth", Value::Scalar(50.0));
        vec![line_path(ids, [-80.0, 0.0], [80.0, 0.0]), st]
    });
    let img = frame(&p, cid);
    let near_start = column_alpha(&img, 30); // 10 px along → 25 % of 20 px
    let mid = column_alpha(&img, 100);
    let near_end = column_alpha(&img, 169); // 10 px before the end → (50 % + 50 % × 25 %) of 20 px
    assert!((near_start - 5.0).abs() < 1.0, "{near_start}");
    assert!((mid - 20.0).abs() < 0.6, "{mid}");
    assert!((near_end - 12.5).abs() < 1.0, "{near_end}");
}

#[test]
fn stroke_wave_and_multi_dashes() {
    let (p, cid) = shape_comp(|ids| {
        let mut st = build::shape_stroke(ids, RED, 10.0);
        set(&mut st, "wave/amount", Value::Scalar(100.0));
        set(&mut st, "wave/wavelength", Value::Scalar(40.0));
        vec![line_path(ids, [-80.0, 0.0], [80.0, 0.0]), st]
    });
    let img = frame(&p, cid);
    assert!(column_alpha(&img, 40) < 0.5, "trough (20 px along): {}", column_alpha(&img, 40));
    assert!(column_alpha(&img, 60) > 9.0, "crest (40 px along): {}", column_alpha(&img, 60));

    // Dash 20, Gap 10, Dash 2 = 5, Gap 2 = 15: on 0–20, 30–35, 50–70…
    let (p, cid) = shape_comp(|ids| {
        let mut st = build::shape_stroke(ids, RED, 10.0);
        set(&mut st, "dashes/dash", Value::Scalar(20.0));
        set(&mut st, "dashes/gap", Value::Scalar(10.0));
        let d = st.sub_mut("dashes").unwrap();
        d.children.insert(2, ids.prop("gap2", "Gap 2", Value::Scalar(15.0)).into());
        d.children.insert(2, ids.prop("dash2", "Dash 2", Value::Scalar(5.0)).into());
        vec![line_path(ids, [-80.0, 0.0], [80.0, 0.0]), st]
    });
    let img = frame(&p, cid);
    let on = |s: i64| column_alpha(&img, 20 + s) > 9.0;
    assert!(on(10) && !on(25) && on(32) && !on(40) && on(60), "{:?}", (0..80).map(|s| on(s) as u8).collect::<Vec<_>>());
}

#[test]
fn radial_gradient_highlight_moves_the_focal_point() {
    let build_with = |hl: f64| {
        shape_comp_sized(200, 200, move |ids| {
            let mut gf = build::shape_gradient_fill(ids, true, [0.0, 0.0], [80.0, 0.0], Gradient::default());
            set(&mut gf, "highlightLength", Value::Scalar(hl));
            set(&mut gf, "highlightAngle", Value::Scalar(90.0));
            vec![build::shape_rect(ids, [200.0, 200.0], [0.0, 0.0], 0.0), gf]
        })
    };
    let (p0, c0) = build_with(0.0);
    let (p1, c1) = build_with(50.0);
    let (a, b) = (frame(&p0, c0), frame(&p1, c1));
    // Without a highlight the centre is white; a 50 % highlight at 90° (down the +y axis, 90° from
    // the start→end axis) puts the white focus 40 px below the centre and darkens the centre.
    assert!(a.get(100, 100)[0] > 0.98);
    assert!(b.get(100, 140)[0] > 0.97, "focal point: {:?}", b.get(100, 140));
    assert!(b.get(100, 100)[0] < 0.8, "{:?}", b.get(100, 100));
    // The outer circle is unchanged: points just outside it are black in both.
    assert!(a.get(100, 182)[0] < 0.03 && b.get(100, 182)[0] < 0.03 && b.get(100, 17)[0] < 0.03);
}

/// The layer-space buffer `super::render` draws the comp's only shape layer into.
fn shape_buf(p: &Project, cid: ItemId) -> effectcraft_effects::Buf {
    let comp = p.comp(cid).unwrap();
    let ctx = crate::eval::EvalCtx::new(p, cid, comp, Tick::ZERO);
    let layer = &comp.layers[0];
    super::render(&ctx, layer, layer.props.sub("contents").unwrap(), 1.0)
}

#[test]
fn straight_stroke_buffer_is_not_padded_by_the_miter_limit() {
    // A 1080 px wide vertical wipe (a track matte): no joins, so the buffer is the line plus half
    // the width, not 4× (Miter Limit 4) the width on every side (4326×6366, ~440 MB per frame).
    let (p, cid) = shape_comp_sized(1080, 1920, |ids| vec![line_path(ids, [0.0, 1020.0], [0.0, -1020.0]), build::shape_stroke(ids, RED, 1080.0)]);
    let b = shape_buf(&p, cid);
    assert!(b.img.width <= 1090 && b.img.height <= 3130, "{}×{}", b.img.width, b.img.height);
}

#[test]
fn miter_corner_still_fits_its_buffer() {
    // A sharp V with a 20 px miter-joined stroke: the miter tip reaches well past half the width.
    let (p, cid) = shape_comp(|ids| {
        let sp = effectcraft_keyframe::ShapePath {
            vertices: vec![[-40.0, -30.0], [0.0, 20.0], [40.0, -30.0]],
            in_tangents: vec![[0.0; 2]; 3],
            out_tangents: vec![[0.0; 2]; 3],
            closed: false,
            feather: Vec::new(),
        };
        vec![build::shape_path(ids, sp), build::shape_stroke(ids, RED, 20.0)]
    });
    // The miter tip of the V points down from (100, 70): its pixels are drawn, not clipped.
    let img = frame(&p, cid);
    assert!(alpha(&img, 100, 80) > 0.9, "{}", alpha(&img, 100, 80));
    let b = shape_buf(&p, cid);
    assert!(b.img.height as f64 >= 50.0 + 20.0 * 4.0 * 0.5, "{}", b.img.height);
}

#[test]
fn rect_per_corner_roundness_rounds_the_named_corners() {
    let render = |per_corner: bool, radii: [f64; 4], roundness: f64| {
        let (p, cid) = shape_comp_sized(200, 100, move |ids| {
            let mut g = build::shape_rect(ids, [100.0, 100.0], [0.0, 0.0], roundness);
            g.prop_mut("perCorner").unwrap().value = Value::Bool(per_corner);
            for (m, v) in
                [("topLeftRoundness", radii[0]), ("topRightRoundness", radii[1]), ("bottomRightRoundness", radii[2]), ("bottomLeftRoundness", radii[3])]
            {
                g.prop_mut(m).unwrap().value = Value::Scalar(v);
            }
            vec![g, build::shape_fill(ids, RED)]
        });
        frame(&p, cid)
    };
    // Only the top-left corner rounds: its corner pixels fade, the other three stay filled.
    let img = render(true, [30.0, 0.0, 0.0, 0.0], 0.0);
    assert!(alpha(&img, 52, 2) < 0.1, "top-left rounds: {}", alpha(&img, 52, 2));
    for (x, y) in [(148, 2), (148, 98), (52, 98)] {
        assert!(alpha(&img, x, y) > 0.9, "({x},{y}) stays square: {}", alpha(&img, x, y));
    }
    // The checkbox off ignores the four values (the single Roundness still rules).
    let off = render(false, [30.0; 4], 0.0);
    assert!((coverage(&off) - 100.0 * 100.0).abs() < 20.0, "{}", coverage(&off));
    // Four equal per-corner radii render like the same Roundness.
    let per = render(true, [25.0; 4], 0.0);
    let uni = render(false, [0.0; 4], 25.0);
    assert!((coverage(&per) - coverage(&uni)).abs() < 5.0, "{} vs {}", coverage(&per), coverage(&uni));
}
