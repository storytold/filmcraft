use super::*;
use crate::{EvalCtx, NoFootage, RenderOpts, Renderer};

#[test]
fn stationary_placement_still_follows_a_parent_or_separated_position() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut parent = solid(&mut p, &comp, [1.0; 3], 10, 10);
    let mut child = solid(&mut p, &comp, [1.0; 3], 10, 10);
    child.switches.motion_blur = true;
    let end = Tick::from_seconds_f64(1.0);
    parent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(end, Value::Vec3([180.0, 0.0, 0.0]))];
    let parent_id = parent.id;
    comp.layers.push(parent);
    let mut x = Ids(&mut p.next_id).prop("positionX", "X Position", Value::Scalar(0.0));
    x.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(180.0))];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    let buf = r.layer_source(&ctx, &child).unwrap();
    let samples = |layer: &effectcraft_project::Layer| r.placement(&ctx, layer, &buf).matrices.len();
    crate::layers::WINDOW_MATRICES.set(0);
    assert_eq!(samples(&child), 1);
    assert_eq!(crate::layers::WINDOW_MATRICES.get(), 1, "only the center matrix, no travel probes");
    let overrides = [crate::PropertyOverride {
        layer: child.id,
        prop: child.props.prop("transform/rotation").unwrap().uid,
        value: Value::Scalar(0.0),
        keys: x.keys.clone(),
        font: false,
    }];
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    assert!(r.placement(&instance, &child, &buf).matrices.len() > 1);
    child.parent = Some(parent_id);
    assert!(samples(&child) > 1);
    child.parent = None;
    child.props.sub_mut("transform").unwrap().children.push(x.into());
    assert!(samples(&child) > 1);
}

#[test]
fn shutter_distinguishes_placement_from_animated_or_clock_driven_content() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut shape = build::layer(&mut p, &comp, "shape", LayerSource::Shape, (0, 0), None);
    let mut text = build::layer(&mut p, &comp, "text", LayerSource::Text, (0, 0), None);
    shape.switches.motion_blur = true;
    text.switches.motion_blur = true;
    let keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(90.0))];
    shape.props.prop_mut("transform/rotation").unwrap().keys = keys.clone();
    let mut ids = Ids(&mut p.next_id);
    let mut trim = build::shape_trim(&mut ids, 0.0, 100.0, 0.0);
    trim.prop_mut("end").unwrap().keys = keys;
    let wiggle = build::shape_simple_op(&mut ids, "wiggle").unwrap();
    let selectors = [build::wiggly_selector(&mut ids, "wiggle"), build::expression_selector(&mut ids, "expression")];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    crate::cache::LAYER_KEYS.set(0);
    assert!(r.content_times(&ctx, &shape).is_none());
    assert!(r.content_times(&ctx, &text).is_none());
    assert_eq!(crate::cache::LAYER_KEYS.get(), 0);
    for op in [trim, wiggle] {
        shape.props.sub_mut("contents").unwrap().children = vec![op.into()];
        assert!(r.content_times(&ctx, &shape).is_some());
    }
    for selector in selectors {
        text.props.sub_mut("text").unwrap().children.push(selector.into());
        assert!(r.content_times(&ctx, &text).is_some());
        text.props.sub_mut("text").unwrap().children.pop();
    }
}

#[test]
fn adjacent_box_blurs_share_only_matching_pixels_and_keep_separate_placements() {
    use crate::pipeline::MASKED_SOURCE_BUILDS;
    let (mut p, cid, comp) = setup();
    let mut bottom = solid(&mut p, &comp, [0.2, 0.4, 0.8], 24, 24);
    let mut top = build::layer(&mut p, &comp, "copy", bottom.source.clone(), (24, 24), None);
    for layer in [&mut bottom, &mut top] {
        add_effect(&mut p, layer, "ec.blur.fastbox", [24.0; 2], &[("radius", Value::Scalar(2.25))]);
    }
    top.props.prop_mut("transform/position").unwrap().value = Value::Vec3([40.5, 50.0, 0.0]);
    top.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    let replacement = solid(&mut p, &comp, [1.0; 3], 24, 24);
    p.comp_mut(cid).unwrap().layers.extend([top, bottom]);
    let draw = |p: &Project| {
        let cache = crate::LayerCache::new(0);
        MASKED_SOURCE_BUILDS.set(0);
        let img = render_cached(p, cid, Tick::ZERO, Some(&cache));
        assert_eq!(cache.stats().entries, 0);
        (img, MASKED_SOURCE_BUILDS.get())
    };
    let (shared, builds) = draw(&p);
    assert_eq!(builds, 1);
    assert!(shared.get(40, 50)[3] > 0.0 && shared.get(40, 50)[3] < shared.get(100, 50)[3]);
    // Profiling takes the ordinary per-layer path.
    let profile = Default::default();
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.profile = Some(&profile);
    assert_eq!(shared.data, r.comp_frame(cid, Tick::ZERO).data);
    for (name, value) in
        [("radius", Value::Scalar(2.75)), ("iterations", Value::Scalar(1.0)), ("dimensions", Value::Enum(1)), ("repeatEdge", Value::Bool(true))]
    {
        let mut other = p.clone();
        other.comp_mut(cid).unwrap().layers[0].props.prop_mut(&format!("effects/#1/{name}")).unwrap().value = value;
        let (different, builds) = draw(&other);
        assert_eq!(builds, 2, "{name}");
        assert!(different.data != shared.data, "{name}");
    }
    p.comp_mut(cid).unwrap().layers[0].switches.effects = false;
    assert_eq!(draw(&p).1, 2);
    p.comp_mut(cid).unwrap().layers[0].switches.effects = true;
    p.comp_mut(cid).unwrap().layers[0].source = replacement.source;
    assert_eq!(draw(&p).1, 2);
}

#[test]
fn reused_placement_matches_identity_parent_through_clipping_and_shutter_sampling() {
    for (x, mode, moving) in [(40.0, BlendMode::Normal, false), (40.25, BlendMode::Normal, false), (40.25, BlendMode::Dissolve, true)] {
        let (mut p, cid, comp) = setup();
        p.settings.bit_depth = effectcraft_project::BitDepth::Bpc8;
        let mut layer = solid(&mut p, &comp, [0.33, 0.7, 0.11], 24, 12);
        layer.blend_mode = mode;
        layer.switches.motion_blur = moving;
        let position = layer.props.prop_mut("transform/position").unwrap();
        position.value = Value::Vec3([x, 50.0, 0.0]);
        if moving {
            position.keys = vec![
                Keyframe::new(Tick::ZERO, Value::Vec3([x - 40.0, 50.0, 0.0])),
                Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([x + 40.0, 50.0, 0.0])),
            ];
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(60.0);
        }
        let mut parent = solid(&mut p, &comp, [0.0; 3], comp.width, comp.height);
        parent.switches.video = false;
        let parent_id = parent.id;
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.extend([layer, parent]);
        let draw = |p: &Project| {
            let opts = RenderOpts { motion_blur: true, roi: Some([40.0, 40.0, 24.0, 20.0]), ..Default::default() };
            Renderer::new(p, &NoFootage, opts).comp_frame(cid, Tick::from_seconds_f64(0.5))
        };
        crate::layers::WINDOW_MATRICES.set(0);
        let plain = draw(&p);
        if !moving {
            assert_eq!(crate::layers::WINDOW_MATRICES.get(), 1, "bounds and warp share the same matrix");
        }
        assert!(plain.data.iter().any(|px| px[3] > 0.0));
        p.comp_mut(cid).unwrap().layers[0].parent = Some(parent_id);
        assert_eq!(plain.data, draw(&p).data);
    }
}
