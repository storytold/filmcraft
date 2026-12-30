//! #7364: a click beside a graphic's layers may only go to the clip below where the renderer draws nothing.

use filmcraft_project::graphic::new_shape_layer;
use filmcraft_project::{EffectDef, EffectKind, Label, Mask, MaskPath, ParamKind, ParamValue, SequenceSettings, TrackKind, effect_defs};
use filmcraft_render::{RenderOptions, SourceMap, render_clip};
use filmcraft_time::{FrameRate, TimeRange};

use super::*;

const RATE: FrameRate = FrameRate::FPS_25;
const FRAME: (u32, u32) = (160, 90);
const CLICK: Tick = Tick(0);

/// A 20 x 20 px square around (30, 30) with `effects`, and the picture the renderer draws of it.
fn square(effects: impl IntoIterator<Item = EffectInstance>) -> (Project, TrackItem, filmcraft_render::Image) {
    let mut project = Project::new("t");
    let settings = SequenceSettings { width: FRAME.0, height: FRAME.1, frame_rate: RATE, ..Default::default() };
    let sequence = project.new_sequence("s", settings, 1, 0, None);
    let graphic = project.add_item("G", Label::Rose, ItemKind::Graphic { width: FRAME.0, height: FRAME.1, rate: RATE }, None);
    let range = TimeRange::new(Tick::ZERO, RATE.tick_of(10));
    let mut clip = project.make_track_item(graphic, TrackKind::Video, Tick::ZERO, range, RATE).unwrap();
    clip.effects.push(new_shape_layer(0, Vec2::new(30.0, 30.0), Vec2::new(20.0, 20.0), vec![]));
    clip.effects.extend(effects);
    project.sequence_mut(sequence).unwrap().video_tracks[0].items.push(clip.clone());
    let picture = render_clip(&project, sequence, clip.id, CLICK, RenderOptions::default(), &SourceMap::default()).unwrap();
    (project, clip, picture)
}

/// The default, each setting at the ends of its range, and all switches and sliders up together.
fn settings_of(def: &'static EffectDef) -> Vec<EffectInstance> {
    let with = |values: &[(&str, ParamValue)]| {
        let mut effect = def.instance();
        for (id, value) in values {
            effect.param_mut(id).unwrap().value = value.clone();
        }
        effect
    };
    let ends = |kind: &ParamKind| match kind {
        ParamKind::Float { min, max, soft_max, .. } => [*min, *soft_max, *max].map(ParamValue::Float).to_vec(),
        ParamKind::Angle => vec![ParamValue::Float(90.0), ParamValue::Float(200.0)],
        ParamKind::Bool => vec![ParamValue::Bool(true), ParamValue::Bool(false)],
        ParamKind::Choice(names) => (0..names.len() as u32).map(ParamValue::Choice).collect(),
        ParamKind::Point => vec![ParamValue::Vec2(Vec2::ZERO), ParamValue::Vec2(Vec2::new(160.0, 90.0))],
        _ => Vec::new(),
    };
    let up: Vec<_> = def
        .params
        .iter()
        .filter_map(|p| match p.kind {
            ParamKind::Float { soft_max, .. } => Some((p.id, ParamValue::Float(soft_max))),
            ParamKind::Bool => Some((p.id, ParamValue::Bool(true))),
            _ => None,
        })
        .collect();
    let singles = def.params.iter().flat_map(|p| ends(&p.kind).into_iter().map(|value| with(&[(p.id, value)])));
    [with(&[]), with(&up)].into_iter().chain(singles).collect()
}

/// Clearly visible pixels only: a blur spreads a faint edge that a click passes through.
fn assert_picture_is_clickable(effects: Vec<EffectInstance>) {
    let (project, clip, picture) = square(effects.clone());
    let layer = item_layer_specs(&clip, CLICK, FRAME);
    assert_eq!(layer.len(), 1);
    for (x, y) in (0..picture.h).flat_map(|y| (0..picture.w).map(move |x| (x, y))) {
        let center = Vec2::new(x as f64 + 0.5, y as f64 + 0.5);
        let near = |by: f64| [-by, by].iter().any(|dx| [-by, by].iter().any(|dy| shows_at(&project, &clip, CLICK, center + Vec2::new(*dx, *dy))));
        if picture.get(x, y)[3] > 0.55 && !near(1.0) {
            let settings: Vec<_> = effects.iter().map(|e| (&e.effect, e.params.iter().map(|(id, p)| (id, &p.value)).collect::<Vec<_>>())).collect();
            panic!("drawn at {x},{y} but not clickable: {settings:?}");
        }
    }
}

#[test]
fn every_pixel_an_effect_draws_can_be_clicked() {
    let mut in_place = 0;
    for def in effect_defs().iter().filter(|def| def.kind == EffectKind::Video && !def.intrinsic && def.category.len() == 2) {
        for effect in settings_of(def) {
            let (_, clip, _) = square([]);
            let mut with = clip.clone();
            with.effects.push(effect.clone());
            if effect.effect != "corner_pin" && layer_copies(&with, CLICK).is_some() {
                in_place += 1;
                assert_picture_is_clickable(vec![effect]);
            }
        }
    }
    assert!(in_place > 200, "{in_place} settings keep the layers in place");
}

#[test]
fn a_click_beside_the_layers_follows_the_settings() {
    let set = |id: &str, values: &[(&str, ParamValue)]| {
        let mut effect = find_effect(id).unwrap().instance();
        for (param, value) in values {
            effect.param_mut(param).unwrap().value = value.clone();
        }
        effect
    };
    let (on, off) = (ParamValue::Bool(true), ParamValue::Bool(false));
    let beside = Vec2::new(120.0, 70.0);
    for (effect, shows) in [
        (set("crop", &[("right", ParamValue::Float(50.0)), ("zoom", off)]), false),
        (set("crop", &[("right", ParamValue::Float(50.0)), ("zoom", on.clone())]), true),
        (set("invert", &[]), false),
        (set("invert", &[("channel", ParamValue::Choice(4))]), true),
        (set("alpha_adjust", &[]), false),
        (set("alpha_adjust", &[("ignore", on.clone())]), true),
        (set("alpha_adjust", &[("invert", on.clone())]), true),
        (set("alpha_adjust", &[("mask_only", on.clone())]), true),
        (set("rounded_crop", &[]), false),
        (set("rounded_crop", &[("border", ParamValue::Float(5.0))]), true),
        (set("focus_blur", &[]), false),
        (set("focus_blur", &[("show", on.clone())]), true),
        (set("horizontal_flip", &[]), true),
    ] {
        let (project, clip, _) = square([effect.clone()]);
        assert_eq!(shows_at(&project, &clip, CLICK, beside), shows, "{} {:?}", effect.effect, effect.params);
    }
}

/// Both kinds of shadow: the Drop Shadow effect, also with Shadow Only, and the one in the layer's Appearance.
#[test]
fn a_shadow_can_be_clicked_where_it_falls() {
    let clickable = |clip: &TrackItem, project: &Project| [30.0, 60.0, 90.0].map(|x| shows_at(project, clip, CLICK, Vec2::new(x, 30.0)));
    let shadow = |only: bool| {
        let mut effect = find_effect("drop_shadow").unwrap().instance();
        for (param, value) in [
            ("direction", ParamValue::Float(90.0)),
            ("distance", ParamValue::Float(60.0)),
            ("opacity", ParamValue::Float(100.0)),
            ("only", ParamValue::Bool(only)),
        ] {
            effect.param_mut(param).unwrap().value = value;
        }
        effect
    };
    for (only, expected) in [(false, [true, false, true]), (true, [false, false, true])] {
        let (project, clip, picture) = square([shadow(only)]);
        assert_eq!(clickable(&clip, &project), expected, "shadow only: {only}");
        assert_eq!([30, 60, 90].map(|x| picture.get(x, 30)[3] > 0.5), expected);
        assert_picture_is_clickable(vec![shadow(only), shadow(false)]);
    }

    let pin = find_effect("corner_pin").unwrap().instance();
    let (project, clip, _) = square([shadow(false), pin.clone()]);
    assert_eq!(clickable(&clip, &project), [true, false, true], "a shadow that is pinned with the square");
    let (project, clip, _) = square([pin, shadow(false)]);
    assert_eq!(clickable(&clip, &project), [true; 3], "a shadow of the pinned square");

    let (project, mut clip, _) = square([]);
    let layer = clip.effects.iter_mut().find(|effect| is_layer(effect)).unwrap();
    for (param, value) in [
        ("shadow", ParamValue::Bool(true)),
        ("shadow_angle", ParamValue::Float(90.0)),
        ("shadow_distance", ParamValue::Float(60.0)),
        ("shadow_blur", ParamValue::Float(0.0)),
    ] {
        layer.param_mut(param).unwrap().value = value;
    }
    assert_eq!(clickable(&clip, &project), [true, false, true]);
    let layer = clip.effects.iter_mut().find(|effect| is_layer(effect)).unwrap();
    layer.param_mut("shadow_opacity").unwrap().value = ParamValue::Float(0.0);
    assert_eq!(clickable(&clip, &project), [true, false, false], "an invisible shadow");
}

/// Two Drop Shadows in a row, with every mix of settings, and a mask that leaves the square itself out.
#[test]
fn stacked_shadows_can_be_clicked_where_they_are_drawn_and_nowhere_else() {
    let shadow = |[direction, distance, softness, opacity]: [f64; 4], only: bool, masked: bool| {
        let mut effect = find_effect("drop_shadow").unwrap().instance();
        for (param, value) in [("direction", direction), ("distance", distance), ("softness", softness), ("opacity", opacity)] {
            effect.param_mut(param).unwrap().value = ParamValue::Float(value);
        }
        effect.param_mut("only").unwrap().value = ParamValue::Bool(only);
        if masked {
            effect.masks.push(Mask::new("Mask 1", MaskPath::rect(45.0, 0.0, 160.0, 90.0)));
        }
        effect
    };
    let mut kinds = Vec::new();
    for look in [[90.0, 60.0, 0.0, 100.0], [90.0, 60.0, 10.0, 100.0], [135.0, 25.0, 20.0, 60.0], [90.0, 60.0, 0.0, 0.0]] {
        kinds.extend([(false, false), (true, false), (true, true)].map(|(only, masked)| shadow(look, only, masked)));
    }
    for first in &kinds {
        for second in &kinds {
            let effects = vec![first.clone(), second.clone()];
            assert_picture_is_clickable(effects.clone());
            if effects.iter().all(|effect| effect.masks.is_empty()) {
                assert_clicks_hit_the_picture(effects);
            }
        }
    }
}

fn assert_clicks_hit_the_picture(effects: Vec<EffectInstance>) {
    let (project, clip, picture) = square(effects);
    for (x, y) in (0..picture.h).flat_map(|y| (0..picture.w).map(move |x| (x, y))) {
        let clickable = shows_at(&project, &clip, CLICK, Vec2::new(x as f64 + 0.5, y as f64 + 0.5));
        assert!(!clickable || picture.get(x, y)[3] > 0.0, "clickable at {x},{y}, where nothing is drawn: {:?}", clip.effects);
    }
}

/// Outside its mask Corner Pin leaves the square in its place, which the callers don't trace back.
#[test]
fn a_masked_corner_pin_reacts_on_the_whole_frame() {
    let mut pin = find_effect("corner_pin").unwrap().instance();
    pin.masks.push(Mask::new("Mask 1", MaskPath::rect(0.0, 0.0, 45.0, 90.0)));
    let (project, clip, _) = square([pin]);
    assert!(shows_at(&project, &clip, CLICK, Vec2::new(120.0, 70.0)));
}
