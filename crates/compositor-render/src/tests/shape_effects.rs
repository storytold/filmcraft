//! Original synthetic shape/effect scenes for composition-space effect ordering (#4324).

use effectcraft_keyframe::{Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{ItemId, LayerSource, MaskMode, Project};
use effectcraft_time::{FrameRate, Tick};

use super::setup;
use crate::{Image, LayerCache, NoFootage, RenderOpts, Renderer, render_frame};

fn scene() -> (Project, ItemId) {
    let (mut project, comp_id, comp) = setup();
    let mut layer = build::layer(&mut project, &comp, "Shape", LayerSource::Shape, (comp.width, comp.height), None);
    let mut ids = Ids(&mut project.next_id);
    let rect = build::shape_rect(&mut ids, [60.0, 40.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0; 4]);
    let group = build::shape_group(&mut ids, "Rectangle", vec![rect, fill]);
    layer.props.sub_mut("contents").unwrap().children.push(group.into());
    let spec = effectcraft_effects::find("ec.generate.gradientramp").unwrap();
    let effect = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [comp.width as f64, comp.height as f64]);
    layer.props.sub_mut("effects").unwrap().children.push(effect.into());
    project.comp_mut(comp_id).unwrap().layers.push(layer);
    (project, comp_id)
}

fn same_pixels(actual: &Image, expected: &Image) {
    assert_eq!((actual.width, actual.height), (expected.width, expected.height));
    for (i, (a, b)) in actual.data.iter().zip(&expected.data).enumerate() {
        for channel in 0..4 {
            assert!((a[channel] - b[channel]).abs() < 1e-4, "pixel {i}, channel {channel}: {a:?} != {b:?}");
        }
    }
}

#[test]
fn shape_effect_stays_anchored_to_comp_when_layer_transform_changes() {
    let (mut project, comp_id) = scene();
    let original = render_frame(&project, comp_id, Tick::ZERO, 1.0);
    assert!(original.get(100, 55)[0] > original.get(100, 45)[0], "the ramp must vary across the shape");
    for (position, scale, rotation) in [([110.0, 55.0, 0.0], 100.0, 0.0), ([100.0, 50.0, 0.0], 50.0, 0.0), ([100.0, 50.0, 0.0], 100.0, 45.0)] {
        let layer = &mut project.comp_mut(comp_id).unwrap().layers[0];
        layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3(position);
        layer.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([scale, scale, 100.0]);
        layer.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(rotation);
        let transformed = render_frame(&project, comp_id, Tick::ZERO, 1.0);
        for y in [45, 50, 55] {
            let actual = transformed.get(100, y);
            let expected = original.get(100, y);
            assert!(actual[3] > 0.99 && expected[3] > 0.99, "probe must be inside both shapes");
            assert!((actual[0] - expected[0]).abs() < 1e-4, "comp-space ramp at y={y}: {actual:?} != {expected:?}");
        }
    }
}

#[test]
fn small_shape_effect_input_keeps_a_sparse_composition_buffer() {
    let (project, comp_id) = scene();
    let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = renderer.eval_ctx(comp_id, Tick::ZERO).unwrap();
    let input = renderer.layer_input(&ctx, &ctx.comp.layers[0], 0).unwrap();
    assert!(input.img.width * input.img.height < ctx.comp.width * ctx.comp.height / 2);
    let (x, y) = input.to_px([100.0, 50.0]);
    assert!(input.img.get(x as i64, y as i64)[3] > 0.99, "the sparse buffer uses comp coordinates");
}

#[test]
fn shape_effect_roi_and_cached_transform_match_the_full_render() {
    let (mut project, comp_id) = scene();
    let cache = LayerCache::default();
    let render = |project: &Project, opts| {
        let mut renderer = Renderer::new(project, &NoFootage, opts);
        renderer.cache = Some(&cache);
        renderer.comp_frame(comp_id, Tick::ZERO)
    };
    let _ = render(&project, RenderOpts { scale: 0.5, ..Default::default() });
    project.comp_mut(comp_id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([130.0, 60.0, 0.0]);
    let full = Renderer::new(&project, &NoFootage, RenderOpts { scale: 0.5, ..Default::default() }).comp_frame(comp_id, Tick::ZERO);
    same_pixels(&render(&project, RenderOpts { scale: 0.5, ..Default::default() }), &full);
    let roi = render(&project, RenderOpts { scale: 0.5, roi: Some([40.0, 20.0, 60.0, 40.0]), ..Default::default() });
    for y in 0..roi.height {
        for x in 0..roi.width {
            assert_eq!(roi.get(x as i64, y as i64), full.get(x as i64 + 20, y as i64 + 10));
        }
    }
}

#[test]
fn transformed_shape_masks_opacity_and_cached_pixels_stay_with_the_shape() {
    let (mut project, comp_id) = scene();
    let mut ids = Ids(&mut project.next_id);
    let mask = build::mask(&mut ids, "Left half", ShapePath::rect([-15.0, 0.0], 30.0, 40.0), MaskMode::Add, [255, 0, 0]);
    let layer = &mut project.comp_mut(comp_id).unwrap().layers[0];
    let effectcraft_project::Node::Group(effect) = &mut layer.props.sub_mut("effects").unwrap().children[0] else { panic!("effect group") };
    effect.prop_mut("blend").unwrap().value = Value::Scalar(100.0);
    layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    let comp = project.comp(comp_id).unwrap().clone();
    let mut parent = build::layer(&mut project, &comp, "Parent", LayerSource::Null, (100, 100), None);
    parent.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
    let parent_id = parent.id;
    project.comp_mut(comp_id).unwrap().layers[0].parent = Some(parent_id);
    project.comp_mut(comp_id).unwrap().layers.push(parent);
    let cache = LayerCache::default();
    for (position, parent_x) in [([100.0, 50.0, 0.0], 0.0), ([130.0, 60.0, 0.0], 0.0), ([130.0, 60.0, 0.0], 20.0)] {
        project.comp_mut(comp_id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3(position);
        project.comp_mut(comp_id).unwrap().layer_mut(parent_id).unwrap().props.prop_mut("transform/position").unwrap().value =
            Value::Vec3([parent_x, 0.0, 0.0]);
        let mut renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        renderer.cache = Some(&cache);
        let actual = renderer.comp_frame(comp_id, Tick::ZERO);
        let mut reference = project.clone();
        reference.comp_mut(comp_id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.clear();
        same_pixels(&actual, &render_frame(&reference, comp_id, Tick::ZERO, 1.0));
        assert!(actual.get((position[0] + parent_x) as i64 - 10, position[1] as i64)[3] > 0.4);
        assert!(actual.get((position[0] + parent_x) as i64 + 10, position[1] as i64)[3] < 0.01);
    }
}

#[test]
fn moving_shape_is_blurred_before_its_composition_effect() {
    let (mut project, comp_id) = scene();
    let comp = project.comp_mut(comp_id).unwrap();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = -180.0;
    let layer = &mut comp.layers[0];
    layer.switches.motion_blur = true;
    let effectcraft_project::Node::Group(effect) = &mut layer.props.sub_mut("effects").unwrap().children[0] else { panic!("effect group") };
    effect.prop_mut("blend").unwrap().value = Value::Scalar(100.0);
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([80.0, 50.0, 0.0])), Keyframe::new(FrameRate::FPS_30.tick_of(2), Value::Vec3([120.0, 50.0, 0.0]))];
    let time = FrameRate::FPS_30.tick_of(1);
    let blurred = render_frame(&project, comp_id, time, 1.0);
    let sharp = Renderer::new(&project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() }).comp_frame(comp_id, time);
    assert!(blurred.get(65, 50)[3] > 0.01 && blurred.get(65, 50)[3] < 0.99);
    assert!(sharp.get(65, 50)[3] < 0.01);
}

#[test]
fn shape_effect_keeps_an_animated_masks_motion_blur_off() {
    let (mut project, comp_id) = scene();
    let mut ids = Ids(&mut project.next_id);
    let mut mask = build::mask(&mut ids, "Moving mask", ShapePath::rect([0.0, 0.0], 20.0, 40.0), MaskMode::Add, [255, 0, 0]);
    if let effectcraft_project::GroupKind::Mask { motion_blur, .. } = &mut mask.kind {
        *motion_blur = effectcraft_project::MaskMotionBlur::Off;
    }
    mask.prop_mut("path").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Path(ShapePath::rect([-20.0, 0.0], 20.0, 40.0))),
        Keyframe::new(FrameRate::FPS_30.tick_of(2), Value::Path(ShapePath::rect([20.0, 0.0], 20.0, 40.0))),
    ];
    let comp = project.comp_mut(comp_id).unwrap();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = -180.0;
    let layer = &mut comp.layers[0];
    layer.switches.motion_blur = true;
    layer.props.sub_mut("masks").unwrap().children.push(mask.into());
    let effectcraft_project::Node::Group(effect) = &mut layer.props.sub_mut("effects").unwrap().children[0] else { panic!("effect group") };
    effect.prop_mut("blend").unwrap().value = Value::Scalar(100.0);
    let time = FrameRate::FPS_30.tick_of(1);
    let actual = render_frame(&project, comp_id, time, 1.0);
    let sharp = Renderer::new(&project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() }).comp_frame(comp_id, time);
    same_pixels(&actual, &sharp);
}

fn off_comp_effect(id: &str, x: f64, values: &[(&str, Value)]) -> (Project, ItemId) {
    let (mut project, comp_id) = scene();
    let spec = effectcraft_effects::find(id).unwrap();
    let mut effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut project.next_id), spec.name, [200.0, 100.0]);
    for (path, value) in values {
        effect.prop_mut(path).unwrap().value = value.clone();
    }
    let layer = &mut project.comp_mut(comp_id).unwrap().layers[0];
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 50.0, 0.0]);
    layer.props.sub_mut("effects").unwrap().children = vec![effect.into()];
    (project, comp_id)
}

#[test]
fn shape_effect_keeps_wholly_off_comp_shadow_and_spread() {
    let (project, comp_id) = off_comp_effect(
        "ec.perspective.dropshadow",
        -40.0,
        &[
            ("direction", Value::Scalar(90.0)),
            ("distance", Value::Scalar(80.0)),
            ("opacity", Value::Scalar(100.0)),
            ("softness", Value::Scalar(12.0)),
            ("shadowOnly", Value::Bool(true)),
            ("color", Value::Color([0.2, 0.4, 0.8, 1.0])),
        ],
    );
    let image = render_frame(&project, comp_id, Tick::ZERO, 1.0);
    assert!(image.get(40, 50)[3] > 0.9, "the off-comp source casts its shadow into view: {:?}", image.get(40, 50));
    let halo = image.get(76, 50)[3];
    assert!(halo > 0.01 && halo < 0.9, "soft shadow coverage survives beyond the source edge: {halo}");
}

#[test]
fn shape_effect_keeps_partial_off_comp_pixels_moved_into_view() {
    let (project, comp_id) = off_comp_effect("ec.distort.transform", 10.0, &[("position", Value::Vec2([180.0, 50.0]))]);
    let actual = render_frame(&project, comp_id, Tick::ZERO, 1.0);
    let mut reference = project.clone();
    let layer = &mut reference.comp_mut(comp_id).unwrap().layers[0];
    layer.props.sub_mut("effects").unwrap().children.clear();
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([90.0, 50.0, 0.0]);
    same_pixels(&actual, &render_frame(&reference, comp_id, Tick::ZERO, 1.0));
    assert!(actual.get(70, 50)[3] > 0.99, "pixels that started outside the comp survive the effect");
}

#[test]
fn shape_effect_retains_far_off_comp_source_without_a_comp_union_allocation() {
    for x in [-10_000.0, -1_000_000.0] {
        let (project, comp_id) = off_comp_effect("ec.distort.transform", x, &[]);
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let ctx = renderer.eval_ctx(comp_id, Tick::ZERO).unwrap();
        let input = renderer.layer_input(&ctx, &ctx.comp.layers[0], 0).unwrap();
        assert!(input.img.width * input.img.height < ctx.comp.width * ctx.comp.height / 2, "the distant source remains sparse");
        assert!(input.scale.is_finite() && input.scale > 0.0 && input.offset.iter().all(|v| v.is_finite()));
        let (px, py) = input.to_px([x, 50.0]);
        assert!(px.is_finite() && py.is_finite());
        // At the extreme distance, the bounded scale can make the source subpixel. Check
        // opaque coverage only where the source remains resolvable on the working grid.
        if x == -10_000.0 {
            assert!(input.img.get(px as i64, py as i64)[3] > 0.99, "the bounded buffer retains the off-comp source");
        }
    }
}

#[test]
fn shape_effect_off_comp_input_and_logical_domain_share_the_allocation_budget() {
    let (mut project, comp_id) = off_comp_effect("ec.distort.transform", 5_000.0, &[]);
    project.comp_mut(comp_id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([5_000.0, 5_000.0, 0.0]);
    let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
    let ctx = renderer.eval_ctx(comp_id, Tick::ZERO).unwrap();
    let layer = &ctx.comp.layers[0];
    let input = renderer.layer_input(&ctx, layer, 0).unwrap();
    let (x, y) = input.to_px([5_000.0, 5_000.0]);
    assert!(input.img.get(x as i64, y as i64)[3] > 0.99, "the sparse source remains available");
    // Inspect the cover plan without allocating the large gap to the composition. An effect
    // requiring the logical domain must stay inside the same working-image budget.
    let (_, _, w, h) = effectcraft_effects::cover_plan(input.offset, input.scale, ctx.effect_bounds(layer).0, input.img.width, input.img.height).unwrap_or((
        0,
        0,
        input.img.width,
        input.img.height,
    ));
    assert!(u64::from(w) * u64::from(h) <= 16_777_216, "source/domain cover {w}x{h} exceeds the working budget");
}

fn returning_transform_scene(parented: bool, excursion: f64) -> (Project, ItemId, Tick) {
    let (mut project, comp_id) = scene();
    // Compare the shutter average before output-depth rounding changes its arithmetic.
    project.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let time = FrameRate::FPS_30.tick_of(1);
    let keys = |base: f64| {
        [-0.5, -0.25, 0.0, 0.25, 0.5]
            .into_iter()
            .zip([0.0, excursion, 0.0, -excursion, 0.0])
            .map(|(fraction, x)| Keyframe::new(time + Tick::from_seconds_f64(fraction / 30.0), Value::Vec3([base + x, if parented { 0.0 } else { 50.0 }, 0.0])))
            .collect()
    };
    if parented {
        let comp = project.comp(comp_id).unwrap().clone();
        let mut parent = build::layer(&mut project, &comp, "Parent", LayerSource::Null, (100, 100), None);
        parent.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
        parent.props.prop_mut("transform/position").unwrap().keys = keys(0.0);
        let comp = project.comp_mut(comp_id).unwrap();
        comp.layers[0].parent = Some(parent.id);
        comp.layers.push(parent);
    } else {
        project.comp_mut(comp_id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys = keys(100.0);
    }
    let comp = project.comp_mut(comp_id).unwrap();
    comp.enable_motion_blur = true;
    comp.shutter_angle = 360.0;
    comp.shutter_phase = -180.0;
    comp.motion_blur_samples = 9;
    comp.layers[0].switches.motion_blur = true;
    (project, comp_id, time)
}

fn sharp_shutter_average(project: &Project, comp_id: ItemId, time: Tick) -> Image {
    let comp = project.comp(comp_id).unwrap();
    let mut result = Image::new(comp.width, comp.height);
    let sampler = Renderer::new(project, &NoFootage, RenderOpts::default());
    let ctx = sampler.eval_ctx(comp_id, time).unwrap();
    let times = sampler.effect_source_times(&ctx, &ctx.comp.layers[0]).unwrap();
    // Compare complete sharp renders at the selected times, including the adaptive range.
    // The independent travel/cap regressions below check which samples must be selected.
    assert!(times.len() >= comp.motion_blur_samples as usize);
    let weight = 1.0 / times.len() as f32;
    let renderer = Renderer::new(project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    for at in times {
        let frame = renderer.comp_frame(comp_id, at);
        for (dst, src) in result.data.iter_mut().zip(frame.data) {
            for c in 0..4 {
                dst[c] += src[c] * weight;
            }
        }
    }
    result
}

#[test]
fn returning_shape_and_parent_transforms_keep_their_effect_motion_blur() {
    for parented in [false, true] {
        let (project, comp_id, time) = returning_transform_scene(parented, 40.0);
        let actual = render_frame(&project, comp_id, time, 1.0);
        let expected = sharp_shutter_average(&project, comp_id, time);
        assert!(expected.get(45, 50)[3] > 0.01 && expected.get(45, 50)[3] < 0.99);
        same_pixels(&actual, &expected);
    }
}

#[test]
fn shape_effect_cache_tracks_returning_shutter_paths_with_the_same_center() {
    for parented in [false, true] {
        let (first, comp_id, time) = returning_transform_scene(parented, 20.0);
        let (second, _, _) = returning_transform_scene(parented, 60.0);
        let center_key = |project: &Project| {
            let renderer = Renderer::new(project, &NoFootage, RenderOpts::default());
            let ctx = renderer.eval_ctx(comp_id, time).unwrap();
            crate::cache::layer_key(&ctx, &ctx.comp.layers[0], 1.0, false, true)
        };
        assert!(center_key(&first).is_some());
        assert_eq!(center_key(&first), center_key(&second), "only the shutter path changes, not the center-time content key");
        let cache = LayerCache::default();
        let render = |project: &Project, cached| {
            let mut renderer = Renderer::new(project, &NoFootage, RenderOpts::default());
            if cached {
                renderer.cache = Some(&cache);
            }
            renderer.comp_frame(comp_id, time)
        };
        let old = render(&first, true);
        let expected = render(&second, false);
        assert!(old.get(25, 50)[3] < 0.01 && expected.get(25, 50)[3] > 0.01, "different shutter excursions must change the image");
        same_pixels(&render(&second, true), &expected);
    }
}

/// Original synthetic shape/precomp shutter paths; direction 1 cancels child motion, -1 adds to it.
fn paired_motion_scene(direction: f64) -> (Project, ItemId, Tick) {
    let (mut project, inner_id) = scene();
    let time = FrameRate::FPS_30.tick_of(1);
    let half_frame = Tick::from_seconds_f64(0.5 / 30.0);
    let keys = |start: [f64; 3], end: [f64; 3]| vec![Keyframe::new(time - half_frame, Value::Vec3(start)), Keyframe::new(time + half_frame, Value::Vec3(end))];
    let shutter = |comp: &mut effectcraft_project::Comp| {
        comp.enable_motion_blur = true;
        comp.shutter_angle = 360.0;
        comp.shutter_phase = -180.0;
        comp.motion_blur_samples = 16;
        comp.motion_blur_adaptive_limit = 16;
    };
    let inner = project.comp_mut(inner_id).unwrap();
    shutter(inner);
    let shape = &mut inner.layers[0];
    shape.switches.motion_blur = true;
    shape.props.prop_mut("transform/position").unwrap().keys = keys([80.0, 50.0, 0.0], [120.0, 50.0, 0.0]);
    let mut outer = inner.clone();
    let mut precomp = build::layer(&mut project, &outer, "Counter-moving precomp", LayerSource::Comp { item: inner_id }, (outer.width, outer.height), None);
    precomp.switches.collapse = true;
    precomp.switches.motion_blur = true;
    precomp.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
    precomp.props.prop_mut("transform/position").unwrap().keys = keys([20.0 * direction, 0.0, 0.0], [-20.0 * direction, 0.0, 0.0]);
    outer.layers = vec![precomp].into();
    let outer_id = project.add_item("Counter-motion", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(outer.into()));

    (project, outer_id, time)
}

fn paired_sharp_average(project: &Project, comp_id: ItemId, time: Tick) -> Image {
    let comp = project.comp(comp_id).unwrap();
    let mut expected = Image::new(comp.width, comp.height);
    let sharp = Renderer::new(project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    // Match the fixed shutter, including each time's real effect/placement rasterization.
    for i in 0..16 {
        let at = time + Tick::from_seconds_f64((i as f64 / 15.0 - 0.5) / 30.0);
        let frame = sharp.comp_frame(comp_id, at);
        for (dst, src) in expected.data.iter_mut().zip(frame.data) {
            for channel in 0..4 {
                dst[channel] += src[channel] / 16.0;
            }
        }
    }
    expected
}

/// Equal opposite child/precomp motion must pair at the same time rather than create ghost coverage.
#[test]
fn collapsed_shape_effect_motion_pairs_child_and_outer_shutter_times() {
    let (project, outer_id, time) = paired_motion_scene(1.0);
    let half_frame = Tick::from_seconds_f64(0.5 / 30.0);
    let sharp = Renderer::new(&project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    let before = sharp.comp_frame(outer_id, time - half_frame);
    let after = sharp.comp_frame(outer_id, time + half_frame);
    same_pixels(&before, &after);
    assert!(before.get(100, 50)[3] > 0.99 && before.get(50, 50)[3] < 0.01, "paired shutter endpoints keep the rectangle stationary");
    let actual = render_frame(&project, outer_id, time, 1.0);
    assert!(
        actual.get(100, 50)[3] > 0.99 && actual.get(50, 50)[3] < 0.01,
        "equal opposite motion must not create cross-time ghost coverage: center {:?}, fringe {:?}",
        actual.get(100, 50),
        actual.get(50, 50)
    );
    same_pixels(&actual, &paired_sharp_average(&project, outer_id, time));
}

/// The paired path still blurs real net motion, also when a caller shares the ordinary layer cache.
#[test]
fn collapsed_shape_effect_motion_keeps_non_cancelling_blur_with_a_shared_cache() {
    let cache = LayerCache::default();
    for direction in [-1.0, 1.0, -1.0] {
        let (project, comp_id, time) = paired_motion_scene(direction);
        let expected = paired_sharp_average(&project, comp_id, time);
        let mut renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        renderer.cache = Some(&cache);
        let actual = renderer.comp_frame(comp_id, time);
        if direction < 0.0 {
            let sharp = Renderer::new(&project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() }).comp_frame(comp_id, time);
            assert!(sharp.get(50, 50)[3] < 0.01 && expected.get(50, 50)[3] > 0.05, "the control must need actual motion blur");
            assert!(actual.get(50, 50)[3] > 0.05, "pairing must retain real non-cancelling motion");
        }
        same_pixels(&actual, &expected);
        same_pixels(&renderer.comp_frame(comp_id, time), &expected);
    }
}

/// Original adaptive-density fixture: the child crosses 100 pixels; the parent barely moves, or cancels its
/// geometry while the child crosses a clamped composition-space effect field.
fn paired_density_scene(cancel: bool) -> (Project, ItemId, Tick) {
    let (mut project, comp_id, time) = paired_motion_scene(1.0);
    let LayerSource::Comp { item: inner_id } = project.comp(comp_id).unwrap().layers[0].source else { panic!("precomp fixture") };
    let half = Tick::from_seconds_f64(0.5 / 30.0);
    let keys = |a, b, y| vec![Keyframe::new(time - half, Value::Vec3([a, y, 0.0])), Keyframe::new(time + half, Value::Vec3([b, y, 0.0]))];
    let inner = project.comp_mut(inner_id).unwrap();
    inner.motion_blur_samples = 2;
    inner.motion_blur_adaptive_limit = 128;
    inner.layers[0].props.prop_mut("transform/position").unwrap().keys = keys(50.0, 150.0, 50.0);
    if cancel {
        let effectcraft_project::Node::Group(effect) = &mut inner.layers[0].props.sub_mut("effects").unwrap().children[0] else { panic!("effect fixture") };
        effect.prop_mut("start").unwrap().value = Value::Vec2([70.0, 50.0]);
        effect.prop_mut("end").unwrap().value = Value::Vec2([130.0, 50.0]);
    }
    let outer = project.comp_mut(comp_id).unwrap();
    outer.motion_blur_samples = 2;
    outer.motion_blur_adaptive_limit = 128;
    outer.layers[0].props.prop_mut("transform/position").unwrap().keys = if cancel { keys(50.0, -50.0, 0.0) } else { keys(1.0, 2.0, 0.0) };
    (project, comp_id, time)
}

fn paired_sample_count(project: &Project, comp_id: ItemId, time: Tick) -> usize {
    let renderer = Renderer::new(project, &NoFootage, RenderOpts::default());
    let ctx = renderer.eval_ctx(comp_id, time).unwrap();
    let precomp = &ctx.comp.layers[0];
    let collapsed = renderer.collapsed(&ctx, precomp).unwrap();
    let (nested, at) = renderer.collapse_into(&ctx, precomp, &collapsed, 1.0).unwrap();
    assert!(nested.paired_effect_motion(&at, &at.comp.layers[0]));
    let mut count = 0;
    nested
        .sample_paired_effect_motion(&at, &at.comp.layers[0], |_, _, _| {
            count += 1;
            Some(())
        })
        .unwrap();
    count
}

/// A two-sample preference is a minimum, not permission to omit the fast child's interior trail.
#[test]
fn paired_shape_effect_sampling_covers_fast_child_motion_with_a_slow_parent() {
    let (project, comp_id, time) = paired_density_scene(false);
    let count = paired_sample_count(&project, comp_id, time);
    let actual = render_frame(&project, comp_id, time, 1.0);
    for x in 85..116 {
        assert!(actual.get(x, 50)[3] > 0.3, "{count} paired samples leave a hole at {x}: {:?}", actual.get(x, 50));
    }
    assert!((3..=128).contains(&count), "adaptive sampling must cover child motion within the configured limit: {count}");
    let mut capped = project.clone();
    capped.comp_mut(comp_id).unwrap().motion_blur_adaptive_limit = 16;
    let capped_count = paired_sample_count(&capped, comp_id, time);
    assert_eq!(capped_count, 16, "the existing adaptive cap remains effective");
    let interior = (85..116).map(|x| actual.get(x, 50)[3]).fold(f32::INFINITY, f32::min);
    eprintln!("paired density: samples={count}, interior_min_alpha={interior}, capped_samples={capped_count}");
}

/// Net geometry can stand still while the child traverses a nonlinear composition-space effect field.
/// Counting only the composed matrix would undersample the changing color even though alpha does not move.
#[test]
fn paired_shape_effect_density_keeps_effect_traversal_when_transforms_cancel() {
    let (project, comp_id, time) = paired_density_scene(true);
    let actual = render_frame(&project, comp_id, time, 1.0).get(80, 50);
    let renderer = Renderer::new(&project, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    let mut dense = 0.0;
    for i in 0..128 {
        let at = time + Tick::from_seconds_f64((i as f64 / 127.0 - 0.5) / 30.0);
        dense += renderer.comp_frame(comp_id, at).get(80, 50)[0] / 128.0;
    }
    let half = Tick::from_seconds_f64(0.5 / 30.0);
    let endpoints = (renderer.comp_frame(comp_id, time - half).get(80, 50)[0] + renderer.comp_frame(comp_id, time + half).get(80, 50)[0]) * 0.5;
    assert!((dense - endpoints).abs() > 0.08, "the effect must change materially between endpoint samples: dense {dense}, endpoints {endpoints}");
    eprintln!("paired cancelled traversal: actual={actual:?}, dense={dense}, endpoints={endpoints}");
    assert!(actual[3] > 0.99, "cancelling transforms keep the source opaque");
    assert!((actual[0] - dense).abs() < 0.02, "stationary geometry still needs effect-field samples: {actual:?}, dense {dense}, endpoints {endpoints}");
}

#[test]
fn unpaired_shape_effect_sampling_adapts_to_travel_and_keeps_the_configured_cap() {
    let (mut project, comp_id, time) = returning_transform_scene(false, 40.0);
    let half = Tick::from_seconds_f64(0.5 / 30.0);
    let comp = project.comp_mut(comp_id).unwrap();
    comp.motion_blur_samples = 2;
    comp.motion_blur_adaptive_limit = 128;
    comp.layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(time - half, Value::Vec3([50.0, 50.0, 0.0])), Keyframe::new(time + half, Value::Vec3([150.0, 50.0, 0.0]))];
    let count = |project: &Project| {
        let renderer = Renderer::new(project, &NoFootage, RenderOpts::default());
        let ctx = renderer.eval_ctx(comp_id, time).unwrap();
        renderer.effect_source_times(&ctx, &ctx.comp.layers[0]).unwrap().len()
    };
    assert!((65..=128).contains(&count(&project)), "fast unpaired motion needs the adaptive range beyond 64");
    let actual = render_frame(&project, comp_id, time, 1.0);
    assert!((85..116).all(|x| actual.get(x, 50)[3] > 0.3), "the interior trail must have no endpoint-sampling holes");
    project.comp_mut(comp_id).unwrap().motion_blur_adaptive_limit = 16;
    assert_eq!(count(&project), 16, "the configured adaptive cap is retained");
}

#[test]
fn unpaired_shape_effect_two_sample_preference_detects_returning_motion() {
    for parented in [false, true] {
        let (mut project, comp_id, time) = returning_transform_scene(parented, 40.0);
        let comp = project.comp_mut(comp_id).unwrap();
        comp.motion_blur_samples = 2;
        comp.motion_blur_adaptive_limit = 128;
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let ctx = renderer.eval_ctx(comp_id, time).unwrap();
        let times = renderer.effect_source_times(&ctx, &ctx.comp.layers[0]);
        assert!(times.as_ref().is_some_and(|times| times.len() > 2), "equal shutter endpoints do not make the returning path static");
        assert!(render_frame(&project, comp_id, time, 1.0).get(45, 50)[3] > 0.01, "the excursion leaves a visible trail");
    }
}

#[test]
fn paired_shape_effect_two_sample_preference_detects_returning_child_and_outer() {
    let (mut project, comp_id, time) = paired_motion_scene(1.0);
    let LayerSource::Comp { item: inner_id } = project.comp(comp_id).unwrap().layers[0].source else { panic!("precomp fixture") };
    let keys = |base, excursion, y| {
        [-0.5, -0.25, 0.0, 0.25, 0.5]
            .into_iter()
            .zip([0.0, excursion, 0.0, -excursion, 0.0])
            .map(|(fraction, x)| Keyframe::new(time + Tick::from_seconds_f64(fraction / 30.0), Value::Vec3([base + x, y, 0.0])))
            .collect()
    };
    let inner = project.comp_mut(inner_id).unwrap();
    inner.motion_blur_samples = 2;
    inner.motion_blur_adaptive_limit = 128;
    inner.layers[0].props.prop_mut("transform/position").unwrap().keys = keys(100.0, 40.0, 50.0);
    let outer = project.comp_mut(comp_id).unwrap();
    outer.motion_blur_samples = 2;
    outer.motion_blur_adaptive_limit = 128;
    outer.layers[0].props.prop_mut("transform/position").unwrap().keys = keys(0.0, 10.0, 0.0);
    assert!(paired_sample_count(&project, comp_id, time) > 2, "returning paths still enter the correlated adaptive sampler");
}

#[test]
fn returning_shape_effect_nine_sample_preference_reaches_the_explicit_cap() {
    // Match the returning GPU reference's preferred count, excursions and explicit cap.
    for parented in [false, true] {
        for excursion in [10.0, 27.0] {
            let (mut project, comp_id, time) = returning_transform_scene(parented, excursion);
            project.comp_mut(comp_id).unwrap().motion_blur_adaptive_limit = 16;
            let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
            let ctx = renderer.eval_ctx(comp_id, time).unwrap();
            assert_eq!(renderer.effect_source_times(&ctx, &ctx.comp.layers[0]).unwrap().len(), 16);
        }
    }
}

#[test]
fn cached_shape_effect_motion_builds_the_masked_source_only_on_a_miss() {
    for draft in [false, true] {
        let (mut project, comp_id, time) = returning_transform_scene(false, 40.0);
        let mut ids = Ids(&mut project.next_id);
        let mask = build::mask(&mut ids, "Half shape", ShapePath::rect([-15.0, 0.0], 30.0, 40.0), MaskMode::Add, [255, 0, 0]);
        project.comp_mut(comp_id).unwrap().layers[0].props.sub_mut("masks").unwrap().children.push(mask.into());
        let opts = RenderOpts { draft, ..Default::default() };
        let uncached = Renderer::new(&project, &NoFootage, opts);
        let ctx = uncached.eval_ctx(comp_id, time).unwrap();
        let layer = &ctx.comp.layers[0];
        let expected = uncached.content_buf(&ctx, layer).unwrap();
        let cache = LayerCache::default();
        let mut renderer = Renderer::new(&project, &NoFootage, opts);
        renderer.cache = Some(&cache);
        crate::pipeline::MASKED_SOURCE_BUILDS.with(|count| count.set(0));
        let cold = renderer.content_buf(&ctx, layer).unwrap();
        let cold_builds = crate::pipeline::MASKED_SOURCE_BUILDS.with(|count| count.replace(0));
        let warm = renderer.content_buf(&ctx, layer).unwrap();
        let warm_builds = crate::pipeline::MASKED_SOURCE_BUILDS.with(|count| count.replace(0));
        assert!(std::sync::Arc::ptr_eq(&cold, &warm), "the second request must actually hit the cache");
        assert!(cold.img.data.iter().any(|pixel| pixel[3] > 0.0));
        same_pixels(&cold.img, &expected.img);
        same_pixels(&warm.img, &expected.img);
        assert_eq!((cold.offset, cold.scale), (expected.offset, expected.scale));
        assert_eq!((cold_builds, warm_builds), (1, 0), "draft={draft}: one build on miss, no rasterization to calculate a warm key");
    }
}

#[test]
fn bypassed_shape_effects_keep_collapsed_continuous_rasterization() {
    for layer_switch in [false, true] {
        let (mut project, inner_id) = scene();
        let inner = project.comp_mut(inner_id).unwrap();
        let shape = &mut inner.layers[0];
        shape.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.125, 50.125, 0.0]);
        if layer_switch {
            shape.switches.effects = false;
        } else {
            for group in shape.props.sub_mut("effects").unwrap().children.iter_mut() {
                if let effectcraft_project::Node::Group(group) = group {
                    group.enabled = false;
                }
            }
        }
        let mut outer = project.comp(inner_id).unwrap().clone();
        outer.width *= 4;
        outer.height *= 4;
        let mut precomp = build::layer(&mut project, &outer, "Magnified collapsed shape", LayerSource::Comp { item: inner_id }, (200, 100), None);
        precomp.switches.collapse = true;
        precomp.props.prop_mut("transform/anchor").unwrap().value = Value::Vec3([0.0; 3]);
        precomp.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0; 3]);
        precomp.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([400.0, 400.0, 100.0]);
        outer.layers = vec![precomp].into();
        let outer_id = project.add_item("Magnified", effectcraft_color::Label::Sandstone, None, effectcraft_project::ItemKind::Comp(outer.into()));
        let mut without = project.clone();
        without.comp_mut(inner_id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.clear();
        let actual = render_frame(&project, outer_id, Tick::ZERO, 1.0);
        let expected = render_frame(&without, outer_id, Tick::ZERO, 1.0);
        assert!(expected.data.iter().any(|pixel| pixel[3] > 0.99));
        same_pixels(&actual, &expected);
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let ctx = renderer.eval_ctx(inner_id, Tick::ZERO).unwrap();
        assert_eq!(ctx.effect_bounds(&ctx.comp.layers[0]), ([200.0, 100.0], [0.0; 2]), "bypass must not relocate authored effect points");
        assert_eq!(ctx.effect_to_comp(&ctx.comp.layers[0]), effectcraft_geom::Mat3::IDENTITY, "the authored point mapping stays in composition space");
    }
}

#[test]
fn shape_effect_key_geometry_matches_the_built_motion_blur_window() {
    for animated_size in [false, true] {
        let (mut project, comp_id, time) = returning_transform_scene(false, 5.0);
        let half = Tick::from_seconds_f64(0.5 / 30.0);
        let comp = project.comp_mut(comp_id).unwrap();
        comp.motion_blur_adaptive_limit = 256;
        let shape = &mut comp.layers[0];
        shape.props.prop_mut("transform/rotation").unwrap().keys =
            vec![Keyframe::new(time - half, Value::Scalar(-15.0)), Keyframe::new(time + half, Value::Scalar(15.0))];
        if animated_size {
            let effectcraft_project::Node::Group(group) = &mut shape.props.sub_mut("contents").unwrap().children[0] else { panic!("shape group") };
            let effectcraft_project::Node::Group(rect) = &mut group.sub_mut("contents").unwrap().children[0] else { panic!("rectangle") };
            rect.prop_mut("size").unwrap().keys =
                vec![Keyframe::new(time - half, Value::Vec2([20.0, 18.0])), Keyframe::new(time + half, Value::Vec2([80.0, 42.0]))];
        }
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let ctx = renderer.eval_ctx(comp_id, time).unwrap();
        let layer = &ctx.comp.layers[0];
        let source = renderer.masked_source(&ctx, layer).unwrap();
        let actual = renderer.effect_source_times_with(&ctx, layer, Some(&source)).unwrap();
        crate::pipeline::MASKED_SOURCE_BUILDS.with(|count| count.set(0));
        let planned = renderer.effect_source_times(&ctx, layer).unwrap();
        assert_eq!(planned, actual, "paint geometry and built source must select identical shutter times, animated size={animated_size}");
        assert_eq!(crate::pipeline::MASKED_SOURCE_BUILDS.with(|count| count.replace(0)), 0);
    }
}
