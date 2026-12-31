//! #4368: the Simulation controls added to match After Effects' Effect Controls (Particle
//! Emitter 3D / 2D, Snowfall, Rainfall, Liquid Particles, Water Ripples, Particle Playground,
//! Card Dance, Starfield, Surface Fibers): their place in the property tree, how saved projects
//! meet them, and what each does to the render.

use effectcraft_project::build::Ids;
use effectcraft_project::{Node, ParamUi, PropGroup};

use super::*;
use crate::{EffectEnv, EffectHost, LayerPixels, col, num, run_fx};

/// The controls each effect gained, by spec id.
const ADDED: &[(&str, &[&str])] = &[
    (
        "ec.sim.ccparticleworld",
        &[
            "physics/floor/floorPosition",
            "physics/floor/particleVisibility",
            "physics/floor/renderAnimation",
            "physics/floor/floorAction",
            "physics/floor/bounciness",
            "physics/floor/randomBounciness",
            "physics/floor/bounceSpread",
            "particle/texture/scatter",
            "particle/texture/textureTime",
            "particle/texture/alignToDirection",
            "particle/rotation/speed",
            "particle/rotation/initial",
            "particle/rotation/initialVariation",
            "particle/rotation/speedVariation",
            "particle/rotationAxis",
            "particle/opacityMap",
            "particle/colorMap",
            "particle/customColorMap/colorAtBirth",
            "particle/customColorMap/colorAt25",
            "particle/customColorMap/colorAt50",
            "particle/customColorMap/colorAt75",
            "particle/customColorMap/colorAtDeath",
            "particle/volumeShade",
            "extras/depthCue/type",
            "extras/depthCue/distance",
            "extras/depthCue/fogColor",
            "extras/lightDirection/lightX",
            "extras/lightDirection/lightY",
            "extras/lightDirection/lightZ",
            "extras/holdParticleRelease",
            "extras/compositeWithOriginal",
        ],
    ),
    (
        "ec.sim.ccsnowfall",
        &[
            "wiggle/stochasticWiggle",
            "wiggle/flakeFlatness",
            "backgroundIllumination/influence",
            "backgroundIllumination/spreadWidth",
            "backgroundIllumination/spreadHeight",
            "extras/groundLevel",
            "extras/embedDepth",
        ],
    ),
    ("ec.sim.ccmrmercury", &["influenceMap", "light/using", "light/lightType", "light/lightPosition", "shading/materialOpacity"]),
    (
        "ec.sim.ccrainfall",
        &["backgroundReflection/influence", "backgroundReflection/spreadWidth", "backgroundReflection/spreadHeight", "extras/groundLevel", "extras/embedDepth"],
    ),
    ("ec.sim.ccdrizzle", &["light/using", "light/lightType", "light/lightPosition", "shading/metal"]),
    ("ec.sim.ccparticlesystems2", &["particle/opacityMap", "particle/sourceAlphaInheritance", "particle/colorMap"]),
    (
        "ec.sim.particleplayground",
        &[
            "repel/repeller/particlesFrom",
            "repel/repeller/selectionMap",
            "repel/repeller/characters",
            "repel/repeller/olderYoungerThan",
            "repel/repeller/ageFeather",
        ],
    ),
    ("ec.sim.carddance", &["rotationOrder", "transformationOrder"]),
    ("ec.sim.ccstarburst", &["shading"]),
    ("ec.sim.cchair", &["hairfallMap/mapProperty"]),
];

/// The visible controls of effect `id` as (twirl-down path of display names, name), in order.
fn shown(id: &str) -> Vec<String> {
    let spec = crate::find(id).unwrap_or_else(|| panic!("{id}"));
    spec.params.iter().filter(|p| !matches!(p.ui, ParamUi::Hidden)).map(|p| p.name.to_string()).collect()
}

/// Whether `want` appears in `have` in order (other entries may come between).
fn in_order(have: &[String], want: &[&str]) -> bool {
    let mut it = have.iter();
    want.iter().all(|w| it.any(|h| h == w))
}

/// After Effects' Effect Controls order (#4368's tables, groups left out) is kept.
#[test]
fn added_controls_sit_where_after_effects_shows_them() {
    let cases: &[(&str, &[&str])] = &[
        (
            "ec.sim.ccparticleworld",
            &[
                "Birth Rate",
                "Longevity (sec)",
                "Position X",
                "Position Y",
                "Position Z",
                "Radius X",
                "Radius Y",
                "Radius Z",
                "Animation",
                "Velocity",
                "Inherit Velocity %",
                "Gravity",
                "Resistance",
                "Extra",
                "Extra Angle",
                "Floor Position",
                "Particle Visibility",
                "Render Animation",
                "Floor Action",
                "Bounciness",
                "Random Bounciness",
                "Bounce Spread",
                "Axis X",
                "Axis Y",
                "Axis Z",
                "Gravity X",
                "Gravity Y",
                "Gravity Z",
                "Particle Type",
                "Texture Layer",
                "Scatter",
                "Texture Time",
                "Align To Direction",
                "Rotation Speed (°/s)",
                "Initial Rotation",
                "Rotation Axis",
                "Birth Size",
                "Death Size",
                "Size Variation",
                "Max Opacity",
                "Opacity Map",
                "Color Map",
                "Birth Color",
                "Death Color",
                "Color At Birth",
                "Color At 25%",
                "Color At 50%",
                "Color At 75%",
                "Color At Death",
                "Volume Shade (approx.)",
                "Transfer Mode",
                "Distance",
                "Rotation X",
                "Rotation Y",
                "Rotation Z",
                "FOV",
                "Type",
                "Distance",
                "Fog Color",
                "Light X",
                "Light Y",
                "Light Z",
                "Hold Particle Release",
                "Composite With Original",
                "Random Seed",
            ],
        ),
        (
            "ec.sim.ccsnowfall",
            &[
                "Flakes",
                "Size",
                "Variation % (Size)",
                "Scene Depth",
                "Speed",
                "Variation % (Speed)",
                "Wind",
                "Variation % (Wind)",
                "Spread",
                "Amount",
                "Variation % (Amount)",
                "Frequency",
                "Variation % (Frequency)",
                "Stochastic Wiggle",
                "Flake Flatness %",
                "Color",
                "Opacity",
                "Influence %",
                "Spread Width",
                "Spread Height",
                "Transfer Mode",
                "Composite With Original",
                "Offset",
                "Ground Level %",
                "Embed Depth %",
                "Random Seed",
            ],
        ),
        (
            "ec.sim.ccrainfall",
            &[
                "Drops",
                "Size",
                "Scene Depth",
                "Speed",
                "Wind",
                "Variation % (Wind)",
                "Spread",
                "Color",
                "Opacity",
                "Influence %",
                "Spread Width",
                "Spread Height",
                "Transfer Mode",
                "Composite With Original",
                "Appearance",
                "Offset",
                "Ground Level %",
                "Embed Depth %",
                "Random Seed",
            ],
        ),
        (
            "ec.sim.ccmrmercury",
            &[
                "Radius X",
                "Radius Y",
                "Producer",
                "Direction",
                "Velocity",
                "Birth Rate",
                "Longevity (sec)",
                "Gravity",
                "Resistance",
                "Extra",
                "Animation",
                "Blob Influence",
                "Influence Map",
                "Blob Birth Size",
                "Blob Death Size",
                "Using",
                "Light Intensity",
                "Light Color",
                "Light Type",
                "Light Height",
                "Light Position",
                "Light Direction",
                "Ambient",
                "Diffuse",
                "Specular",
                "Roughness",
                "Metal",
                "Material Opacity",
            ],
        ),
        (
            "ec.sim.ccdrizzle",
            &[
                "Drip Rate",
                "Longevity (sec)",
                "Rippling",
                "Displacement",
                "Ripple Height",
                "Spreading",
                "Using",
                "Light Intensity",
                "Light Color",
                "Light Type",
                "Light Height",
                "Light Position",
                "Light Direction",
                "Ambient",
                "Diffuse",
                "Specular",
                "Roughness",
                "Metal",
            ],
        ),
        (
            "ec.sim.ccparticlesystems2",
            &[
                "Birth Rate",
                "Longevity (sec)",
                "Position",
                "Radius X",
                "Radius Y",
                "Animation",
                "Velocity",
                "Inherit Velocity %",
                "Gravity",
                "Resistance",
                "Direction",
                "Extra",
                "Particle Type",
                "Birth Size",
                "Death Size",
                "Size Variation",
                "Opacity Map",
                "Max Opacity",
                "Source Alpha Inheritance",
                "Color Map",
                "Birth Color",
                "Death Color",
                "Transfer Mode",
                "Random Seed",
            ],
        ),
        (
            "ec.sim.particleplayground",
            &[
                "Force",
                "Force Radius",
                "Particles From",
                "Selection Map",
                "Characters",
                "Older/Younger than",
                "Age Feather",
                "Particles From",
                "Selection Map",
                "Characters",
                "Older/Younger than",
                "Age Feather",
                "Boundary",
            ],
        ),
        (
            "ec.sim.carddance",
            &["Rows & Columns", "Rows", "Columns", "Back Layer", "Gradient Layer 1", "Gradient Layer 2", "Rotation Order", "Transformation Order", "Source"],
        ),
        ("ec.sim.ccstarburst", &["Grid Spacing", "Size", "Shading", "Scatter", "Speed", "Phase", "Blend w. Original"]),
        ("ec.sim.cchair", &["Map Strength", "Map Layer", "Map Property", "Map Softness", "Add Noise"]),
    ];
    for (id, want) in cases {
        assert!(in_order(&shown(id), want), "{id}: {:?}", shown(id));
    }
    // The new twirl-downs carry After Effects' names.
    let spec = crate::find("ec.sim.ccparticleworld").unwrap();
    let mut next = 1;
    let g = crate::instantiate(spec, &mut Ids(&mut next), "Particle Emitter 3D", [100.0, 50.0]);
    let extras = g.sub("extras").unwrap();
    assert_eq!(extras.sub("depthCue").map(|s| s.name.as_str()), Some("Depth Cue"));
    assert_eq!(g.sub("particle").and_then(|p| p.sub("texture")).map(|s| s.name.as_str()), Some("Texture"));
}

/// Remove the property at spec id `id` from `g`, and the twirl-downs left empty.
fn remove(g: &mut PropGroup, id: &str) {
    match id.split_once('/') {
        None => g.children.retain(|c| !matches!(c, Node::Prop(p) if p.match_id == id)),
        Some((first, rest)) => {
            if let Some(sub) = g.sub_mut(first) {
                remove(sub, rest);
                if sub.children.is_empty() {
                    g.children.retain(|c| !matches!(c, Node::Group(s) if s.match_id == first));
                }
            }
        }
    }
}

fn find_prop<'a>(g: &'a PropGroup, id: &str) -> Option<&'a effectcraft_project::Property> {
    match id.split_once('/') {
        None => g.get(id),
        Some((first, rest)) => find_prop(g.sub(first)?, rest),
    }
}

/// A project saved before the new controls opens with them at their defaults and its own
/// values kept.
#[test]
fn saved_instances_gain_the_new_controls_at_their_defaults() {
    for (id, added) in ADDED {
        let spec = crate::find(id).unwrap();
        let mut next = 1;
        let mut g = crate::instantiate(spec, &mut Ids(&mut next), spec.name, [100.0, 50.0]);
        for a in *added {
            remove(&mut g, a);
            assert!(find_prop(&g, a).is_none(), "{id}: {a}");
        }
        // A value the user set survives the upgrade.
        let kept = spec.params.iter().find(|p| matches!(p.ui, ParamUi::Slider { .. }) && !added.contains(&p.id)).unwrap();
        let set = |g: &mut PropGroup| {
            let mut at = g;
            let mut parts: Vec<&str> = kept.id.split('/').collect();
            let leaf = parts.pop().unwrap();
            for p in parts {
                at = at.sub_mut(p).unwrap();
            }
            at.get_mut(leaf).unwrap().value = Value::Scalar(7.0);
        };
        set(&mut g);
        assert!(crate::migrate::upgrade_instance(spec, &mut g, &mut Ids(&mut next), [100.0, 50.0]), "{id}");
        for a in *added {
            let ps = spec.params.iter().find(|p| p.id == *a).unwrap();
            assert_eq!(find_prop(&g, a).map(|p| p.value.clone()), Some(crate::default_value(ps, [100.0, 50.0])), "{id}: {a}");
        }
        assert_eq!(find_prop(&g, kept.id).map(|p| p.value.clone()), Some(Value::Scalar(7.0)), "{id}");
    }
}

/// The defaults of the new controls draw what the effects drew before them (as do parameter
/// sets that lack them): the golden images in `tests/it/sim_golden.rs` pin that look.
#[test]
fn the_new_controls_default_to_the_old_look() {
    let times = [0.4, 1.3];
    for (id, added) in ADDED {
        let spec = crate::find(id).unwrap();
        let img = ramp(40, 40);
        let size = [40.0, 40.0];
        let full = crate::Params { values: spec.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, size))).collect() };
        let mut old = full.clone();
        for a in *added {
            old.values.remove(*a);
        }
        for t in times {
            let draw = |pr: &crate::Params| {
                let ctx = EffectCtx { params: pr, time: t, layer_size: size, seed: 3, adjustment: false, env: EffectEnv::default() };
                crate::apply(spec, &ctx, Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }).img
            };
            assert_eq!(draw(&full), draw(&old), "{id} at {t}");
        }
    }
}

/// Controls the GPU kernels do not draw send the effect to the CPU when changed.
#[test]
fn gpu_runs_only_what_it_draws() {
    let ok = |id: &str, vals: &[(&str, Value)]| {
        let spec = crate::find(id).unwrap();
        let mut pr = crate::Params { values: spec.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, [40.0, 40.0]))).collect() };
        for (k, v) in vals {
            pr.values.insert(k.to_string(), v.clone());
        }
        let ctx = EffectCtx { params: &pr, time: 1.0, layer_size: [40.0, 40.0], seed: 1, adjustment: false, env: EffectEnv::default() };
        crate::catalog::gpu_supported(id, &ctx)
    };
    for (id, ctl, v) in [
        ("ec.sim.ccsnowfall", "backgroundIllumination/influence", num(50.0)),
        ("ec.sim.ccrainfall", "backgroundReflection/influence", num(50.0)),
        ("ec.sim.ccdrizzle", "shading/metal", num(50.0)),
        ("ec.sim.ccdrizzle", "light/lightType", Value::Enum(1)),
        ("ec.sim.ccmrmercury", "shading/materialOpacity", num(50.0)),
        ("ec.sim.ccmrmercury", "light/using", Value::Enum(1)),
        ("ec.sim.ccparticlesystems2", "particle/sourceAlphaInheritance", Value::Bool(true)),
        ("ec.sim.ccparticlesystems2", "particle/colorMap", Value::Enum(1)),
    ] {
        assert!(ok(id, &[]), "{id}");
        assert!(!ok(id, &[(ctl, v)]), "{id}: {ctl}");
    }
    // Drawn into the shared sprite plans: the GPU keeps them.
    assert!(ok("ec.sim.ccsnowfall", &[("extras/groundLevel", num(50.0)), ("wiggle/flakeFlatness", num(80.0))]));
    assert!(ok("ec.sim.ccparticleworld", &[("particle/opacityMap", Value::Enum(1)), ("extras/compositeWithOriginal", Value::Bool(true))]));
    // Ground Level / Embed Depth alone, Background Influence left at its default: the GPU keeps
    // them (they shape the shared sprite plan: `ground_reaches_the_plan_the_gpu_draws`).
    for id in ["ec.sim.ccrainfall", "ec.sim.ccsnowfall"] {
        assert!(ok(id, &[("extras/groundLevel", num(50.0))]), "{id}: ground level");
        assert!(ok(id, &[("extras/groundLevel", num(40.0)), ("extras/embedDepth", num(60.0))]), "{id}: embed depth");
    }
}

/// The GPU raster draws `sprite_plan` as is, so the ground must already be in the plan: with
/// Ground Level and Embed Depth set (Background Influence at its default) no drop or flake of the
/// plan reaches below the floor, while without a ground some do.
#[test]
fn ground_reaches_the_plan_the_gpu_draws() {
    let lh = 40.0f32;
    for (id, n) in [("ec.sim.ccrainfall", "drops"), ("ec.sim.ccsnowfall", "flakes")] {
        let spec = crate::find(id).unwrap();
        let plan = |vals: &[(&str, Value)]| {
            let mut pr = crate::Params { values: spec.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, [40.0, 40.0]))).collect() };
            pr.values.insert(n.to_string(), num(3000.0));
            for (k, v) in vals {
                pr.values.insert(k.to_string(), v.clone());
            }
            let ctx = EffectCtx { params: &pr, time: 1.0, layer_size: [40.0, 40.0], seed: 1, adjustment: false, env: EffectEnv::default() };
            assert!(crate::catalog::gpu_supported(id, &ctx), "{id} {vals:?}: on the GPU");
            let b = Buf { img: Image::new(0, 0), offset: [0.0; 2], scale: 1.0 };
            crate::sprite_plan(id, &ctx, &b).unwrap()
        };
        // How low a visible sprite reaches (layer px: the buffer is the layer at scale 1): a
        // streak's lower end, a flake's centre (the ground fades flakes by their centre, so a
        // soft flake's rim may overlap it by its radius, as on the CPU).
        let lowest = |p: &SpritePlan| {
            p.sprites
                .iter()
                .filter(|s| s.c[3] > 1e-5)
                .map(|s| match s.shape {
                    Shape::Line { dy, .. } => s.y.max(s.y + dy),
                    _ => s.y,
                })
                .fold(f32::MIN, f32::max)
        };
        assert!(lowest(&plan(&[])) > lh * 0.75, "{id}: falls past the middle without a ground");
        let ground = lh * 0.5;
        let landed = plan(&[("extras/groundLevel", num(50.0))]);
        assert!(!landed.sprites.is_empty(), "{id}: still falling above the ground");
        assert!(lowest(&landed) <= ground + 1e-3, "{id}: below the ground: {}", lowest(&landed));
        // Embed Depth 100 %: sinks by at most a quarter of the layer.
        let sunk = plan(&[("extras/groundLevel", num(50.0)), ("extras/embedDepth", num(100.0))]);
        assert!(lowest(&sunk) > ground, "{id}: embedded below the ground");
        assert!(lowest(&sunk) <= ground + lh * 0.25 + 1e-3, "{id}: sunk too far: {}", lowest(&sunk));
    }
}

/// Particle Emitter 3D's Grid & Guides is deferred until the Composition panel draws its
/// overlay: no control is offered that would do nothing, and the Producer group stays first.
#[test]
fn grid_and_guides_are_deferred_until_the_viewer_draws_them() {
    let spec = crate::find("ec.sim.ccparticleworld").unwrap();
    assert!(spec.params.iter().all(|p| !p.id.starts_with("gridGuides/")), "Grid & Guides params are exposed");
    let mut next = 1;
    let g = crate::instantiate(spec, &mut Ids(&mut next), "Particle Emitter 3D", [100.0, 50.0]);
    assert!(g.sub("gridGuides").is_none());
    let first_group = g.children.iter().find_map(|c| match c {
        Node::Group(s) => Some(s.match_id.as_str()),
        _ => None,
    });
    assert_eq!(first_group, Some("producer"));
}

fn ramp(w: u32, hh: u32) -> Image {
    let mut img = Image::new(w, hh);
    for y in 0..hh {
        for x in 0..w {
            img.set(x, y, [x as f32 / w as f32, y as f32 / hh as f32, 0.4, 1.0]);
        }
    }
    img
}

fn grey(w: u32, hh: u32) -> Image {
    Image::filled(w, hh, [0.2, 0.2, 0.2, 1.0])
}

fn run(id: &str, vals: &[(&str, Value)], img: Image, t: f64) -> Image {
    run_fx(id, vals, img, t, EffectEnv::default()).img
}

fn diff(a: &Image, b: &Image) -> f32 {
    a.data.iter().zip(&b.data).map(|(p, q)| (0..4).map(|k| (p[k] - q[k]).abs()).sum::<f32>()).sum()
}

/// How much `img` differs from `base` in rows `y0..y1`.
fn diff_rows(img: &Image, base: &Image, y0: u32, y1: u32) -> f32 {
    let mut d = 0.0;
    for y in y0..y1 {
        for x in 0..img.width {
            d += (0..4).map(|k| (img.get(x as i64, y as i64)[k] - base.get(x as i64, y as i64)[k]).abs()).sum::<f32>();
        }
    }
    d
}

fn alpha_sum(img: &Image) -> f32 {
    img.data.iter().map(|p| p[3]).sum()
}

fn rgb_sum(img: &Image) -> f32 {
    img.data.iter().map(|p| p[0] + p[1] + p[2]).sum()
}

// ------------------------------------------------------------------ Rainfall / Snowfall

#[test]
fn rain_and_snow_stop_at_the_ground() {
    for (id, n) in [("ec.sim.ccrainfall", "drops"), ("ec.sim.ccsnowfall", "flakes")] {
        let base = [(n, num(3000.0)), ("opacity", num(100.0)), ("color", col(1.0, 1.0, 1.0)), ("extras/appearance", Value::Enum(1))];
        let vals: Vec<_> = base.iter().filter(|(k, _)| id == "ec.sim.ccrainfall" || *k != "extras/appearance").cloned().collect();
        let g = grey(40, 40);
        let free = run(id, &vals, g.clone(), 1.0);
        let mut ground = vals.clone();
        ground.push(("extras/groundLevel", num(50.0)));
        let landed = run(id, &ground, g.clone(), 1.0);
        assert!(diff_rows(&free, &g, 24, 40) > 1.0, "{id}: falls past the middle without a ground");
        assert!(diff_rows(&landed, &g, 24, 40) < diff_rows(&free, &g, 24, 40) * 0.05, "{id}: nothing below the ground");
        assert!(diff_rows(&landed, &g, 0, 18) > 1.0, "{id}: still falling above it");
        ground.push(("extras/embedDepth", num(100.0)));
        let sunk = run(id, &ground, g.clone(), 1.0);
        assert!(diff_rows(&sunk, &g, 21, 28) > diff_rows(&landed, &g, 21, 28), "{id}: embedded below the ground");
    }
}

#[test]
fn background_shows_in_rain_and_snow() {
    let red = Image::filled(40, 40, [0.8, 0.0, 0.0, 1.0]);
    let drops = |infl: f64| {
        let v = [
            ("drops", num(2000.0)),
            ("opacity", num(100.0)),
            ("color", col(1.0, 1.0, 1.0)),
            ("extras/appearance", Value::Enum(1)),
            ("compositeWithOriginal", Value::Bool(false)),
            ("backgroundReflection/influence", num(infl)),
        ];
        run("ec.sim.ccrainfall", &v, red.clone(), 1.0)
    };
    let (plain, reflecting) = (drops(0.0), drops(100.0));
    let green = |img: &Image| img.data.iter().map(|p| p[1]).sum::<f32>();
    // White drops reflecting a red layer lose their green.
    assert!(green(&reflecting) < green(&plain) * 0.2, "{} {}", green(&reflecting), green(&plain));
    let dark = Image::filled(40, 40, [0.1, 0.1, 0.1, 1.0]);
    let flakes = |infl: f64| {
        let v = [("flakes", num(2000.0)), ("compositeWithOriginal", Value::Bool(false)), ("backgroundIllumination/influence", num(infl))];
        run("ec.sim.ccsnowfall", &v, dark.clone(), 1.0)
    };
    // Snow over a dark layer is lit less.
    assert!(rgb_sum(&flakes(100.0)) < rgb_sum(&flakes(0.0)) * 0.5);
}

#[test]
fn snow_wiggle_and_flatness_change_the_flakes() {
    let v = [("flakes", num(400.0)), ("size", num(8.0)), ("wiggle/wiggleAmount", num(6.0))];
    let g = grey(40, 40);
    let base = run("ec.sim.ccsnowfall", &v, g.clone(), 1.0);
    let mut sto = v.to_vec();
    sto.push(("wiggle/stochasticWiggle", Value::Bool(true)));
    assert!(diff(&run("ec.sim.ccsnowfall", &sto, g.clone(), 1.0), &base) > 1.0);
    let mut flat = v.to_vec();
    flat.push(("wiggle/flakeFlatness", num(100.0)));
    let flat = run("ec.sim.ccsnowfall", &flat, g.clone(), 1.0);
    assert!(diff(&flat, &base) > 1.0);
    // Flat flakes edge-on cover less.
    assert!(diff(&flat, &g) < diff(&base, &g) * 1.5);
}

// ------------------------------------------------------------------ Water Ripples / Liquid Particles

#[test]
fn ripples_metal_and_light_type_change_the_shading() {
    let v = [("shading/specular", num(150.0)), ("shading/diffuse", num(60.0))];
    let base = run("ec.sim.ccdrizzle", &v, ramp(48, 48), 0.6);
    let with = |extra: (&'static str, Value)| {
        let mut w = v.to_vec();
        w.push(extra);
        run("ec.sim.ccdrizzle", &w, ramp(48, 48), 0.6)
    };
    assert!(diff(&with(("shading/metal", num(100.0))), &base) > 0.05);
    assert!(diff(&with(("light/lightType", Value::Enum(1))), &base) > 0.05);
    // Comp Lights with no light in the composition: the ripples displace, unlit.
    let unlit = with(("light/using", Value::Enum(1)));
    assert!(diff(&unlit, &base) > 0.05);
    assert!(diff(&unlit, &ramp(48, 48)) > 0.01, "still rippled");
}

#[test]
fn liquid_material_opacity_and_influence_map() {
    let v = [("birthRate", num(4.0)), ("velocity", num(0.5))];
    let blank = Image::new(48, 48);
    let base = run("ec.sim.ccmrmercury", &v, blank.clone(), 1.5);
    assert!(alpha_sum(&base) > 1.0);
    let mut half = v.to_vec();
    half.push(("shading/materialOpacity", num(50.0)));
    let half = run("ec.sim.ccmrmercury", &half, blank.clone(), 1.5);
    assert!((alpha_sum(&half) - alpha_sum(&base) * 0.5).abs() < alpha_sum(&base) * 0.02);
    // Blobs that start small (Blob In) or shrink away (Blob Out) cover less than constant ones.
    for map in [1, 2] {
        let mut m = v.to_vec();
        m.push(("influenceMap", Value::Enum(map)));
        assert!(alpha_sum(&run("ec.sim.ccmrmercury", &m, blank.clone(), 1.5)) < alpha_sum(&base), "{map}");
    }
    let mut point = v.to_vec();
    point.push(("light/lightType", Value::Enum(1)));
    assert!(diff(&run("ec.sim.ccmrmercury", &point, blank.clone(), 1.5), &base) > 0.05);
}

// ------------------------------------------------------------------ Particle Emitter 2D

#[test]
fn emitter_2d_opacity_map_alpha_and_origin_colour() {
    let v = [("birthRate", num(3.0)), ("particle/particleType", Value::Enum(2)), ("longevity", num(2.0))];
    let blank = Image::new(40, 40);
    let base = run("ec.sim.ccparticlesystems2", &v, blank.clone(), 1.5);
    let with = |extra: &[(&'static str, Value)], img: Image| {
        let mut w = v.to_vec();
        w.extend_from_slice(extra);
        run("ec.sim.ccparticlesystems2", &w, img, 1.5)
    };
    assert!(alpha_sum(&with(&[("particle/opacityMap", Value::Enum(1))], blank.clone())) > alpha_sum(&base));
    assert!(diff(&with(&[("particle/opacityMap", Value::Enum(2))], blank.clone()), &with(&[("particle/opacityMap", Value::Enum(3))], blank.clone())) > 0.5);
    // Over a clear layer, particles inheriting its alpha vanish.
    assert!(alpha_sum(&with(&[("particle/sourceAlphaInheritance", Value::Bool(true))], blank.clone())) < 1e-3);
    // Origin Constant: the colour under the producer (blue) all their life.
    let blue = Image::filled(40, 40, [0.0, 0.0, 1.0, 1.0]);
    let o = with(&[("particle/colorMap", Value::Enum(2))], blue);
    let (r, b) = o.data.iter().fold((0.0, 0.0), |(r, b), p| (r + p[0], b + p[2]));
    assert!(b > 1.0 && r < b * 0.01, "{r} {b}");
}

// ------------------------------------------------------------------ Particle Emitter 3D

fn pw(extra: &[(&'static str, Value)]) -> Vec<(&'static str, Value)> {
    let mut v = vec![
        ("birthRate", num(2.0)),
        ("longevity", num(3.0)),
        ("physics/velocity", num(0.6)),
        ("physics/gravity", num(1.5)),
        ("particle/particleType", Value::Enum(2)),
        ("particle/birthSize", num(0.2)),
        ("particle/deathSize", num(0.2)),
    ];
    v.extend_from_slice(extra);
    v
}

fn pw_run(extra: &[(&'static str, Value)], img: Image, t: f64) -> Image {
    run("ec.sim.ccparticleworld", &pw(extra), img, t)
}

/// The live particles of Particle Emitter 3D with these settings at `t`.
fn pw_parts(extra: &[(&'static str, Value)], t: f64) -> Vec<crate::psim::SimParticle> {
    let spec = crate::find("ec.sim.ccparticleworld").unwrap();
    let mut pr = crate::Params { values: spec.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, [48.0, 48.0]))).collect() };
    for (k, v) in pw(extra) {
        pr.values.insert(k.to_string(), v);
    }
    let ctx = EffectCtx { params: &pr, time: t, layer_size: [48.0, 48.0], seed: 5, adjustment: false, env: EffectEnv::default() };
    particle_state("ec.sim.ccparticleworld", &ctx).unwrap()
}

#[test]
fn emitter_3d_floor_bounces_and_sticks() {
    let floor = 0.15f32;
    let free = pw_parts(&[], 2.0);
    assert!(free.iter().any(|q| q.p[1] > floor + 0.3), "particles fall past the floor without one");
    for action in [1, 2] {
        let parts = pw_parts(&[("physics/floor/floorAction", Value::Enum(action)), ("physics/floor/floorPosition", num(floor as f64))], 2.0);
        assert!(!parts.is_empty());
        assert!(parts.iter().all(|q| q.p[1] <= floor + 1e-4), "action {action}: {:?}", parts.iter().map(|q| q.p[1]).fold(f32::MIN, f32::max));
    }
    // Bounced particles come back up; stuck ones stay on the floor.
    let bounced = pw_parts(
        &[("physics/floor/floorAction", Value::Enum(1)), ("physics/floor/floorPosition", num(floor as f64)), ("physics/floor/bounciness", num(100.0))],
        2.0,
    );
    assert!(bounced.iter().any(|q| q.v[1] < -0.1));
    let stuck = pw_parts(&[("physics/floor/floorAction", Value::Enum(2)), ("physics/floor/floorPosition", num(floor as f64))], 2.0);
    assert!(stuck.iter().filter(|q| (q.p[1] - floor).abs() < 1e-4).all(|q| q.v == [0.0; 3]));
    // Render Animation off: the floor does nothing.
    let off = pw_parts(
        &[
            ("physics/floor/floorAction", Value::Enum(2)),
            ("physics/floor/floorPosition", num(floor as f64)),
            ("physics/floor/renderAnimation", Value::Bool(false)),
        ],
        2.0,
    );
    assert!(off.iter().any(|q| q.p[1] > floor + 0.3));
}

#[test]
fn emitter_3d_floor_visibility_hides_particles() {
    let blank = Image::new(48, 48);
    let all = pw_run(&[("physics/floor/floorPosition", num(0.0))], blank.clone(), 2.0);
    let above = pw_run(&[("physics/floor/floorPosition", num(0.0)), ("physics/floor/particleVisibility", Value::Enum(1))], blank.clone(), 2.0);
    let below = pw_run(&[("physics/floor/floorPosition", num(0.0)), ("physics/floor/particleVisibility", Value::Enum(2))], blank.clone(), 2.0);
    assert!(alpha_sum(&above) < alpha_sum(&all) && alpha_sum(&below) < alpha_sum(&all));
    assert!(alpha_sum(&above) > 0.0 && alpha_sum(&below) > 0.0);
}

#[test]
fn emitter_3d_hold_particle_release_waits_for_the_producer_to_move() {
    assert!(!pw_parts(&[], 1.0).is_empty());
    assert!(pw_parts(&[("extras/holdParticleRelease", Value::Bool(true))], 1.0).is_empty(), "a still producer releases nothing");
    let mut rates = vec![60.0; 4];
    super::engine::hold_release(&mut rates, &[[0.0; 3], [0.0; 3], [0.1, 0.0, 0.0], [0.1, 0.0, 0.0]]);
    assert_eq!(rates, [0.0, 0.0, 60.0, 0.0]);
}

#[test]
fn emitter_3d_look_controls_change_the_particles() {
    let blank = Image::new(48, 48);
    let base = pw_run(&[], blank.clone(), 1.5);
    assert!(alpha_sum(&base) > 1.0);
    // Composite With Original keeps the layer under the particles.
    let g = grey(48, 48);
    let comp = pw_run(&[("extras/compositeWithOriginal", Value::Bool(true))], g.clone(), 1.5);
    assert!(comp.data.iter().all(|p| p[3] > 0.99), "the layer stays");
    assert!(pw_run(&[], g.clone(), 1.5).data.iter().any(|p| p[3] < 0.01), "replaced without it");
    // Depth Cue Fade thins particles beyond Distance; Fog turns them towards the fog colour.
    let faded = pw_run(&[("extras/depthCue/type", Value::Enum(1)), ("extras/depthCue/distance", num(0.5))], blank.clone(), 1.5);
    assert!(alpha_sum(&faded) < alpha_sum(&base) * 0.5);
    let fog = pw_run(
        &[("extras/depthCue/type", Value::Enum(2)), ("extras/depthCue/distance", num(0.5)), ("extras/depthCue/fogColor", col(0.0, 0.0, 1.0))],
        blank.clone(),
        1.5,
    );
    let blue = |img: &Image| img.data.iter().map(|p| p[2]).sum::<f32>();
    assert!(blue(&fog) > blue(&base) + 1.0);
    // Volume Shade darkens the side away from the light.
    assert!(rgb_sum(&pw_run(&[("particle/volumeShade", num(100.0))], blank.clone(), 1.5)) < rgb_sum(&base) * 0.95);
    // Custom Color Map: blue all the way.
    let blue_map = [
        ("particle/colorMap", Value::Enum(1)),
        ("particle/customColorMap/colorAtBirth", col(0.0, 0.0, 1.0)),
        ("particle/customColorMap/colorAt25", col(0.0, 0.0, 1.0)),
        ("particle/customColorMap/colorAt50", col(0.0, 0.0, 1.0)),
        ("particle/customColorMap/colorAt75", col(0.0, 0.0, 1.0)),
        ("particle/customColorMap/colorAtDeath", col(0.0, 0.0, 1.0)),
    ];
    let custom = pw_run(&blue_map, blank.clone(), 1.5);
    assert!(blue(&custom) > 1.0 && custom.data.iter().map(|p| p[0]).sum::<f32>() < 1e-3);
    // Opacity Map Constant shows more than the default fades.
    assert!(alpha_sum(&pw_run(&[("particle/opacityMap", Value::Enum(1))], blank.clone(), 1.5)) > alpha_sum(&base));
}

#[test]
fn emitter_3d_rotation_controls_turn_square_particles() {
    let blank = Image::new(48, 48);
    let sq = |extra: &[(&'static str, Value)]| {
        let mut v = vec![("particle/particleType", Value::Enum(7)), ("particle/birthSize", num(0.6)), ("particle/deathSize", num(0.6))];
        v.extend_from_slice(extra);
        pw_run(&v, blank.clone(), 1.5)
    };
    let base = sq(&[]);
    for extra in [
        ("particle/rotation/speed", num(0.0)),
        ("particle/rotation/initialVariation", num(0.0)),
        ("particle/rotationAxis", Value::Enum(1)),
        ("particle/texture/alignToDirection", Value::Bool(true)),
    ] {
        assert!(diff(&sq(std::slice::from_ref(&extra)), &base) > 0.5, "{extra:?}");
    }
    // Turning about X narrows the squares.
    assert!(alpha_sum(&sq(&[("particle/rotationAxis", Value::Enum(1))])) < alpha_sum(&base));
}

/// A host whose every layer is `img` (now and at any other time).
struct Tex(Image);
impl EffectHost for Tex {
    fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
        let s = [self.0.width as f64, self.0.height as f64];
        Some(LayerPixels { buf: Buf { img: self.0.clone(), offset: [0.0; 2], scale: 1.0 }, size: s })
    }
    fn layer_at(&self, id: u64, _: f64, me: bool) -> Option<LayerPixels> {
        self.layer(id, me)
    }
    fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
        None
    }
}

#[test]
fn emitter_3d_texture_scatter_and_birth_time() {
    let mut tex = Image::new(8, 8);
    for y in 0..8 {
        for x in 0..8 {
            tex.set(x, y, if x < 4 { [0.0, 1.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] });
        }
    }
    let host = Tex(tex);
    let draw = |extra: &[(&'static str, Value)]| {
        let mut v = vec![
            ("particle/particleType", Value::Enum(8)),
            (super::particle_fx::PW_TEXTURE_LAYER, Value::Layer(Some(1))),
            ("particle/birthSize", num(1.0)),
            ("particle/deathSize", num(1.0)),
        ];
        v.extend(pw(&[]).into_iter().filter(|(k, _)| !k.starts_with("particle/")));
        v.extend_from_slice(extra);
        run_fx("ec.sim.ccparticleworld", &v, Image::new(48, 48), 1.5, EffectEnv { host: Some(&host), ..Default::default() }).img
    };
    let base = draw(&[]);
    assert!(alpha_sum(&base) > 1.0);
    assert!(diff(&draw(&[("particle/texture/scatter", num(100.0))]), &base) > 0.5);
    // The texture is the same at every time here, so birth-time frames draw the same.
    assert!(diff(&draw(&[("particle/texture/textureTime", Value::Enum(1))]), &base) < 1e-3);
}

// ------------------------------------------------------------------ Starfield, Card Dance, Particle Playground, Surface Fibers

#[test]
fn starfield_shading_lights_the_stars() {
    let v = [("gridSpacing", num(8.0)), ("size", num(200.0))];
    let flat = run("ec.sim.ccstarburst", &v, ramp(40, 40), 0.5);
    let mut lit = v.to_vec();
    lit.push(("shading", num(100.0)));
    let lit = run("ec.sim.ccstarburst", &lit, ramp(40, 40), 0.5);
    assert!(diff(&flat, &lit) > 0.5);
    assert!((alpha_sum(&flat) - alpha_sum(&lit)).abs() < alpha_sum(&flat) * 0.01, "same coverage, different shading");
}

#[test]
fn card_dance_rotation_and_transformation_order() {
    let v = [
        ("rows", num(2.0)),
        ("columns", num(2.0)),
        ("xRotation/xRotOffset", num(40.0)),
        ("yRotation/yRotOffset", num(50.0)),
        ("zRotation/zRotOffset", num(30.0)),
        ("xPosition/xPosOffset", num(0.4)),
    ];
    let base = run("ec.sim.carddance", &v, ramp(48, 48), 0.0);
    let with = |k: &'static str, e: u32| {
        let mut w = v.to_vec();
        w.push((k, Value::Enum(e)));
        run("ec.sim.carddance", &w, ramp(48, 48), 0.0)
    };
    assert!(diff(&with("rotationOrder", 5), &base) > 1.0);
    // Moving before rotating swings the cards around their home positions.
    assert!(diff(&with("transformationOrder", 5), &base) > 1.0);
    // Rotate, Position, Scale: scaling last changes nothing while the scale is 1.
    assert!(diff(&with("transformationOrder", 2), &base) < 1e-2);
}

#[test]
fn playground_repeller_chooses_who_pushes() {
    let v = [
        ("cannon/particlesPerSecond", num(200.0)),
        ("cannon/directionRandomSpread", num(5.0)),
        ("cannon/velocityRandomSpread", num(0.0)),
        ("repel/repelForce", num(20.0)),
        ("repel/repelForceRadius", num(12.0)),
    ];
    let blank = Image::new(60, 60);
    let pushed = run("ec.sim.particleplayground", &v, blank.clone(), 1.0);
    let mut none = v.to_vec();
    none[3] = ("repel/repelForce", num(0.0));
    let still = run("ec.sim.particleplayground", &none, blank.clone(), 1.0);
    assert!(diff(&pushed, &still) > 0.5, "repel moves the particles");
    // Only Layer Exploder particles repel, and there are none: nothing is pushed.
    let mut exploder_only = v.to_vec();
    exploder_only.push(("repel/repeller/particlesFrom", Value::Enum(3)));
    assert!(diff(&run("ec.sim.particleplayground", &exploder_only, blank.clone(), 1.0), &still) < 1e-3);
    // Every particle comes from the cannon, so choosing Cannon repels exactly as the default.
    let mut cannon_only = v.to_vec();
    cannon_only.push(("repel/repeller/particlesFrom", Value::Enum(1)));
    assert!(diff(&run("ec.sim.particleplayground", &cannon_only, blank.clone(), 1.0), &pushed) < 1e-3, "matching particles repel");
    // Only particles older than half a second repel: the younger ones are pushed by them alone,
    // which is neither everybody's push nor none.
    let mut older = v.to_vec();
    older.push(("repel/repeller/olderYoungerThan", num(0.5)));
    let some = run("ec.sim.particleplayground", &older, blank.clone(), 1.0);
    assert!(diff(&some, &still) > 0.5, "the older particles repel");
    assert!(diff(&some, &pushed) > 0.5, "the younger ones do not");
}

#[test]
fn hair_map_property_picks_what_the_map_scales() {
    // The map: dark left half, bright right half.
    let mut map = Image::new(40, 40);
    for y in 0..40 {
        for x in 0..40 {
            let v = if x < 20 { 0.0 } else { 1.0 };
            map.set(x, y, [v, v, v, 1.0]);
        }
    }
    let host = Tex(map);
    let img = Image::filled(40, 40, [0.5, 0.4, 0.3, 1.0]);
    let draw = |prop: u32| {
        let v = [
            ("length", num(10.0)),
            ("density", num(300.0)),
            ("hairfallMap/mapStrength", num(100.0)),
            ("hairfallMap/mapLayer", Value::Layer(Some(1))),
            ("hairfallMap/mapProperty", Value::Enum(prop)),
        ];
        run_fx("ec.sim.cchair", &v, img.clone(), 0.0, EffectEnv { host: Some(&host), ..Default::default() }).img
    };
    let (length, thickness, density) = (draw(0), draw(1), draw(2));
    assert!(diff(&length, &thickness) > 0.5 && diff(&length, &density) > 0.5 && diff(&thickness, &density) > 0.5);
}
