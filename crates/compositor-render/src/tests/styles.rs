//! Layer Styles pixel tests.

use effectcraft_color::Label;
use effectcraft_keyframe::{Gradient, Keyframe, ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::styles::{self as st, GROUP};
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, MaskMode, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::{Image, NoFootage, RenderOpts, Renderer, render_frame};

const NORMAL: u32 = 0;
const MULTIPLY: u32 = 3;

fn setup() -> (Project, ItemId, Comp) {
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (p, cid, comp)
}

fn solid(p: &mut Project, comp: &Comp, color: [f32; 3], w: u32, h: u32) -> Layer {
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
    build::layer(p, comp, "Solid", LayerSource::Solid { item: sid }, (w, h), None)
}

fn add(p: &mut Project, comp: &Comp, l: &mut Layer, style: &str) {
    let mut next = p.next_id;
    st::add_style(l, &mut Ids(&mut next), style, &comp.global_light, true).unwrap();
    p.next_id = next;
}

fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(&format!("{GROUP}/{path}")).unwrap_or_else(|| panic!("no {path}")).value = v;
}

/// A 40×40 square of `color` centred in a 200×100 comp (x 80..120, y 30..70) over an optional
/// full-frame background.
fn scene(color: [f32; 3], bg: Option<[f32; 3]>, f: impl FnOnce(&mut Project, &Comp, &mut Layer)) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut l = solid(&mut p, &comp, color, 40, 40);
    f(&mut p, &comp, &mut l);
    let mut layers = vec![l];
    if let Some(bg) = bg {
        layers.push(solid(&mut p, &comp, bg, 200, 100));
    }
    p.comp_mut(cid).unwrap().layers = layers.into();
    (p, cid)
}

fn render(p: &Project, cid: ItemId) -> Image {
    render_frame(p, cid, Tick::ZERO, 1.0)
}

fn near(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn drop_shadow_offset_colour_and_opacity() {
    let (p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/size", Value::Scalar(0.0));
        set(l, "dropShadow/distance", Value::Scalar(10.0));
        set(l, "dropShadow/opacity", Value::Scalar(100.0));
        set(l, "dropShadow/blendMode", Value::Enum(NORMAL));
    });
    let img = render(&p, cid);
    // The style's own Angle 120° (Use Global Light is off by default) → the shadow falls down-right by (5, 8.66).
    assert!(near(img.get(123, 75)[0], 0.0, 0.02), "shadow: {:?}", img.get(123, 75));
    assert!(near(img.get(82, 75)[0], 0.5, 0.01), "left of the shadow stays grey");
    assert!(near(img.get(100, 50)[0], 1.0, 0.01), "layer on top");
    assert!(near(img.get(100, 20)[0], 0.5, 0.01), "above the layer");

    // 75 % Multiply (the default mode) over grey: 0.5 × (1 − 0.75).
    let (p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/size", Value::Scalar(0.0));
        set(l, "dropShadow/distance", Value::Scalar(10.0));
        set(l, "dropShadow/color", Value::Color([0.0, 0.0, 0.0, 1.0]));
    });
    let img = render(&p, cid);
    assert!(near(img.get(123, 75)[0], 0.125, 0.02), "{:?}", img.get(123, 75));

    // Coloured shadow on a transparent comp extends the layer's bounds.
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/size", Value::Scalar(0.0));
        set(l, "dropShadow/distance", Value::Scalar(10.0));
        set(l, "dropShadow/opacity", Value::Scalar(50.0));
        set(l, "dropShadow/blendMode", Value::Enum(NORMAL));
        set(l, "dropShadow/color", Value::Color([0.0, 0.0, 1.0, 1.0]));
    });
    let img = render(&p, cid);
    let px = img.straight(123, 75);
    assert!(near(px[3], 0.5, 0.02) && near(px[2], 1.0, 0.01) && px[0] < 0.01, "{px:?}");
}

#[test]
fn soft_shadow_falls_off() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/size", Value::Scalar(10.0));
        set(l, "dropShadow/distance", Value::Scalar(0.0));
        set(l, "dropShadow/opacity", Value::Scalar(100.0));
    });
    let img = render(&p, cid);
    let a1 = img.get(121, 50)[3];
    let a5 = img.get(125, 50)[3];
    let a20 = img.get(140, 50)[3];
    assert!(a1 > a5 && a5 > a20, "{a1} {a5} {a20}");
    assert!(a20 < 0.01);
}

#[test]
fn stroke_positions() {
    let render_stroke = |pos: u32| {
        let (p, cid) = scene([1.0; 3], None, |p, c, l| {
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(4.0));
            set(l, "stroke/position", Value::Enum(pos));
        });
        render(&p, cid)
    };
    let red = |px: [f32; 4]| px[0] > 0.98 && px[1] < 0.02 && px[3] > 0.98;
    let white = |px: [f32; 4]| px[0] > 0.98 && px[1] > 0.98 && px[3] > 0.98;
    // Outside: 4 px ring beyond the right edge (x = 120).
    let o = render_stroke(0);
    assert!(red(o.get(122, 50)) && red(o.get(123, 50)), "{:?}", o.get(122, 50));
    assert!(o.get(126, 50)[3] < 0.01);
    assert!(white(o.get(118, 50)));
    // Inside: the ring is within the layer.
    let i = render_stroke(1);
    assert!(red(i.get(118, 50)) && red(i.get(117, 50)));
    assert!(white(i.get(110, 50)));
    assert!(i.get(122, 50)[3] < 0.01);
    // Centre: 2 px on each side.
    let c = render_stroke(2);
    assert!(red(c.get(119, 50)) && red(c.get(120, 50)) && red(c.get(121, 50)));
    assert!(white(c.get(116, 50)));
    assert!(c.get(124, 50)[3] < 0.01);
}

#[test]
fn stroke_outside_blends_in_its_mode_and_keeps_normal_edges() {
    let ring = |mode: u32, position: u32| {
        let (p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
            set(l, "stroke/position", Value::Enum(position));
            set(l, "stroke/blendMode", Value::Enum(mode));
        });
        render(&p, cid).get(122, 50)
    };
    for position in [0, 2] {
        let (normal, multiply) = (ring(NORMAL, position), ring(MULTIPLY, position));
        assert!(near(normal[0], 1.0, 0.01) && normal[1] < 0.01, "Normal: {normal:?}");
        assert!(near(multiply[0], 0.5, 0.01) && multiply[1] < 0.01 && multiply[2] < 0.01, "Multiply over grey: {multiply:?}");
    }

    let (layer, red, bg) = ([0.2, 0.6, 1.0], [1.0, 0.0, 0.0], [0.25, 0.22, 0.45]);
    let (p, cid) = scene(layer, Some(bg), |p, c, l| {
        let mut next = p.next_id;
        let pts = vec![[0.5, 0.0], [39.5, 0.0], [39.5, 40.0], [0.5, 40.0]];
        let sp = ShapePath { in_tangents: vec![[0.0; 2]; 4], out_tangents: vec![[0.0; 2]; 4], vertices: pts, closed: true, feather: Vec::new() };
        let m = build::mask(&mut Ids(&mut next), "Mask 1", sp, MaskMode::Add, [255, 255, 0]);
        p.next_id = next;
        l.props.group_mut("masks").unwrap().children.push(m.into());
        add(p, c, l, "stroke");
        set(l, "stroke/size", Value::Scalar(4.0));
    });
    let px = render(&p, cid).get(119, 50);
    for ch in 0..3 {
        assert!(near(px[ch], 0.5 * (layer[ch] + red[ch]), 0.01), "half layer, half stroke: {px:?}");
    }
}

#[test]
fn colour_overlay_blend_modes() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "colorOverlay");
        set(l, "colorOverlay/color", Value::Color([0.0, 0.0, 1.0, 1.0]));
        set(l, "colorOverlay/opacity", Value::Scalar(50.0));
    });
    let px = render(&p, cid).get(100, 50);
    assert!(near(px[0], 0.5, 0.01) && near(px[2], 1.0, 0.01), "{px:?}");

    let (p, cid) = scene([0.5, 1.0, 1.0], None, |p, c, l| {
        add(p, c, l, "colorOverlay");
        set(l, "colorOverlay/color", Value::Color([1.0, 0.5, 0.0, 1.0]));
        set(l, "colorOverlay/blendMode", Value::Enum(MULTIPLY));
    });
    let img = render(&p, cid);
    let px = img.get(100, 50);
    assert!(near(px[0], 0.5, 0.01) && near(px[1], 0.5, 0.01) && near(px[2], 0.0, 0.01), "{px:?}");
    // Overlays stay inside the layer.
    assert!(img.get(130, 50)[3] < 0.01);
}

#[test]
fn gradient_overlay_follows_angle() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "gradientOverlay");
    });
    let img = render(&p, cid);
    let top = img.get(100, 31)[0];
    let bottom = img.get(100, 68)[0];
    assert!(top < 0.1 && bottom > 0.9, "{top} {bottom}");
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "gradientOverlay");
        set(l, "gradientOverlay/angle", Value::Scalar(0.0));
        set(l, "gradientOverlay/reverse", Value::Bool(true));
    });
    let img = render(&p, cid);
    assert!(img.get(81, 50)[0] < 0.1 && img.get(118, 50)[0] > 0.9);
}

/// Overlays replace the layer's colour inside its alpha: an anti-aliased edge pixel mixes the
/// background with the overlay colour only, exactly as a layer of that colour would, with no
/// fringe of the layer's own colour (#416).
#[test]
fn overlays_leave_antialiased_edges_clean() {
    let (blue, bg) = ([0.2, 0.533, 1.0], [0.25, 0.22, 0.45]);
    // A mask half a pixel inside the square's left and right sides: in layer space, where the
    // styles run, columns 80 and 119 are half covered.
    let edge = |color: [f32; 3], f: &dyn Fn(&mut Project, &Comp, &mut Layer)| {
        let (p, cid) = scene(color, Some(bg), |p, c, l| {
            let mut next = p.next_id;
            let pts = vec![[0.5, 0.0], [39.5, 0.0], [39.5, 40.0], [0.5, 40.0]];
            let sp = ShapePath { in_tangents: vec![[0.0; 2]; 4], out_tangents: vec![[0.0; 2]; 4], vertices: pts, closed: true, feather: Vec::new() };
            let m = build::mask(&mut Ids(&mut next), "Mask 1", sp, MaskMode::Add, [255, 255, 0]);
            p.next_id = next;
            l.props.group_mut("masks").unwrap().children.push(m.into());
            f(p, c, l);
        });
        let img = render(&p, cid);
        [img.get(80, 50), img.get(119, 50), img.get(100, 50)]
    };
    let plain = edge(blue, &|_, _, _| {});
    assert!(near(plain[0][0], 0.5 * (blue[0] + bg[0]), 0.01), "half covered: {:?}", plain[0]);
    let color = Value::Color([blue[0] as f64, blue[1] as f64, blue[2] as f64, 1.0]);
    let flat =
        Gradient { colors: vec![(0.0, [blue[0], blue[1], blue[2], 1.0]), (1.0, [blue[0], blue[1], blue[2], 1.0])], opacities: vec![(0.0, 1.0), (1.0, 1.0)] };
    let styled: [(&str, Box<dyn Fn(&mut Project, &Comp, &mut Layer)>); 3] = [
        (
            "Color Overlay",
            Box::new(|p, c, l| {
                add(p, c, l, "colorOverlay");
                set(l, "colorOverlay/color", color.clone());
            }),
        ),
        (
            "Gradient Overlay",
            Box::new(|p, c, l| {
                add(p, c, l, "gradientOverlay");
                set(l, "gradientOverlay/colors", Value::Gradient(flat.clone()));
            }),
        ),
        (
            "Stroke (inside)",
            Box::new(|p, c, l| {
                add(p, c, l, "stroke");
                set(l, "stroke/position", Value::Enum(1));
                set(l, "stroke/size", Value::Scalar(25.0));
                set(l, "stroke/color", color.clone());
            }),
        ),
    ];
    for (name, f) in &styled {
        let px = edge([1.0; 3], f.as_ref());
        for (a, b) in px.iter().zip(&plain) {
            for ch in 0..4 {
                assert!(near(a[ch], b[ch], 0.01), "{name}: {a:?} against the plain layer {b:?}");
            }
        }
    }
}

fn bevel_scene(angle: f64) -> Image {
    let (p, cid) = scene([0.5; 3], None, |p, c, l| {
        add(p, c, l, "bevelEmboss");
        set(l, "bevelEmboss/size", Value::Scalar(6.0));
        set(l, "bevelEmboss/useGlobalLight", Value::Bool(true));
        set(l, "blendingOptions/globalLightAngle", Value::Scalar(angle));
    });
    render(&p, cid)
}

#[test]
fn bevel_lights_the_side_facing_the_light() {
    // Light from the upper left (120°): left and top edges brighten, right and bottom darken.
    let img = bevel_scene(120.0);
    let (l, r, t, b, mid) = (img.get(82, 50)[0], img.get(117, 50)[0], img.get(100, 32)[0], img.get(100, 67)[0], img.get(100, 50)[0]);
    assert!(l > 0.6 && t > 0.6, "highlights {l} {t}");
    assert!(r < 0.4 && b < 0.4, "shadows {r} {b}");
    assert!(near(mid, 0.5, 0.02), "flat centre {mid}");
    // Light from the lower right (−60°) swaps them.
    let img = bevel_scene(-60.0);
    assert!(img.get(82, 50)[0] < 0.4 && img.get(117, 50)[0] > 0.6);
}

#[test]
fn global_light_drives_linked_styles() {
    let shadow_at = |use_global: bool| {
        let (p, cid) = scene([1.0; 3], None, |p, c, l| {
            add(p, c, l, "dropShadow");
            set(l, "dropShadow/size", Value::Scalar(0.0));
            set(l, "dropShadow/distance", Value::Scalar(10.0));
            set(l, "dropShadow/opacity", Value::Scalar(100.0));
            set(l, "dropShadow/useGlobalLight", Value::Bool(use_global));
            set(l, "dropShadow/angle", Value::Scalar(90.0));
            set(l, "blendingOptions/globalLightAngle", Value::Scalar(0.0));
        });
        render(&p, cid)
    };
    // Global light at 0° (from the right): shadow to the left.
    let g = shadow_at(true);
    assert!(g.get(75, 50)[3] > 0.98 && g.get(100, 75)[3] < 0.01);
    // Own angle 90° (from above): shadow below.
    let o = shadow_at(false);
    assert!(o.get(100, 75)[3] > 0.98 && o.get(75, 50)[3] < 0.01);
}

#[test]
fn new_styles_follow_their_own_angle() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/size", Value::Scalar(0.0));
        set(l, "dropShadow/distance", Value::Scalar(10.0));
        set(l, "dropShadow/opacity", Value::Scalar(100.0));
        set(l, "dropShadow/angle", Value::Scalar(90.0));
        set(l, "blendingOptions/globalLightAngle", Value::Scalar(0.0));
    });
    let img = render(&p, cid);
    assert!(img.get(100, 75)[3] > 0.98 && img.get(75, 50)[3] < 0.01, "lit from above, not from the right: {:?}", img.get(100, 75));
    let (p, cid) = scene([0.5; 3], None, |p, c, l| {
        add(p, c, l, "bevelEmboss");
        set(l, "bevelEmboss/size", Value::Scalar(6.0));
        set(l, "bevelEmboss/angle", Value::Scalar(-60.0));
    });
    let img = render(&p, cid);
    assert!(img.get(82, 50)[0] < 0.4 && img.get(117, 50)[0] > 0.6, "lit from the lower right: {:?} {:?}", img.get(82, 50), img.get(117, 50));
}

#[test]
fn glows_and_inner_shadow() {
    let (p, cid) = scene([0.0, 0.0, 0.0], None, |p, c, l| {
        add(p, c, l, "outerGlow");
        add(p, c, l, "innerGlow");
        set(l, "outerGlow/opacity", Value::Scalar(100.0));
        set(l, "outerGlow/size", Value::Scalar(8.0));
        set(l, "innerGlow/opacity", Value::Scalar(100.0));
        set(l, "innerGlow/size", Value::Scalar(8.0));
    });
    let img = render(&p, cid);
    let out_near = img.straight(121, 50);
    assert!(out_near[3] > 0.6 && out_near[0] > 0.9 && out_near[2] < 0.9, "glow colour {out_near:?}");
    assert!(img.get(140, 50)[3] < 0.02, "glow fades");
    let edge = img.get(119, 50);
    let centre = img.get(100, 50);
    assert!(edge[0] > 0.6 && centre[0] < 0.05, "inner glow from the edge {edge:?} {centre:?}");

    // Inner glow from the centre instead.
    let (p, cid) = scene([0.0; 3], None, |p, c, l| {
        add(p, c, l, "innerGlow");
        set(l, "innerGlow/source", Value::Enum(0));
        set(l, "innerGlow/opacity", Value::Scalar(100.0));
    });
    let img = render(&p, cid);
    assert!(img.get(100, 50)[0] > 0.9 && img.get(119, 50)[0] < 0.6);

    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "innerShadow");
        set(l, "innerShadow/size", Value::Scalar(0.0));
        set(l, "innerShadow/opacity", Value::Scalar(100.0));
        set(l, "innerShadow/blendMode", Value::Enum(NORMAL));
    });
    let img = render(&p, cid);
    // Light from the upper left: the shadow lines the top-left inside edges.
    assert!(img.get(81, 50)[0] < 0.05 && img.get(100, 32)[0] < 0.05, "{:?}", img.get(81, 50));
    assert!(img.get(117, 50)[0] > 0.95 && img.get(100, 66)[0] > 0.95);
    assert!(img.get(76, 50)[3] < 0.01, "inner shadow stays inside");
}

#[test]
fn satin_shades_inside() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| add(p, c, l, "satin"));
    let img = render(&p, cid);
    let vals: Vec<f32> = (82..118).map(|x| img.get(x, 50)[0]).collect();
    let min = vals.iter().cloned().fold(1.0, f32::min);
    assert!(min < 0.9, "satin darkens somewhere: {min}");
    assert!(img.get(130, 50)[3] < 0.01);
}

#[test]
fn fill_opacity_knockout_and_channels() {
    // Fill 0: the content disappears but the stroke stays.
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "stroke");
        set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(0.0));
    });
    let img = render(&p, cid);
    assert!(img.get(100, 50)[3] < 0.01 && img.get(122, 50)[0] > 0.98);

    // Interior styles ignore Fill Opacity unless blended as a group.
    let overlay = |group: bool| {
        let (p, cid) = scene([1.0; 3], None, |p, c, l| {
            add(p, c, l, "colorOverlay");
            set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(0.0));
            set(l, "blendingOptions/advancedBlending/blendInteriorAsGroup", Value::Bool(group));
        });
        render(&p, cid).get(100, 50)
    };
    assert!(overlay(false)[3] > 0.98 && overlay(true)[3] < 0.01);

    // Knockout with Fill 0 punches through the background.
    let (p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
        add(p, c, l, "stroke");
        set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(0.0));
        set(l, "blendingOptions/advancedBlending/knockout", Value::Enum(2));
    });
    let img = render(&p, cid);
    assert!(img.get(100, 50)[3] < 0.01 && img.get(150, 50)[3] > 0.99);

    // Red channel off: the white layer leaves red from below.
    let (p, cid) = scene([1.0; 3], Some([0.0; 3]), |p, c, l| {
        add(p, c, l, "stroke");
        set(l, "blendingOptions/advancedBlending/red", Value::Bool(false));
    });
    let px = render(&p, cid).get(100, 50);
    assert!(px[0] < 0.01 && px[1] > 0.99 && px[2] > 0.99, "{px:?}");
}

#[test]
fn eye_switch_and_group_switch() {
    let (mut p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "stroke");
    });
    assert!(render(&p, cid).get(122, 50)[3] > 0.98);
    p.comp_mut(cid).unwrap().layers[0].props.group_mut(&format!("{GROUP}/stroke")).unwrap().enabled = false;
    assert!(render(&p, cid).get(122, 50)[3] < 0.01);
    p.comp_mut(cid).unwrap().layers[0].props.group_mut(&format!("{GROUP}/stroke")).unwrap().enabled = true;
    p.comp_mut(cid).unwrap().layers[0].props.group_mut(GROUP).unwrap().enabled = false;
    assert!(render(&p, cid).get(122, 50)[3] < 0.01);
}

#[test]
fn styles_respect_render_scale() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        add(p, c, l, "stroke");
        set(l, "dropShadow/size", Value::Scalar(0.0));
        set(l, "dropShadow/distance", Value::Scalar(20.0));
        set(l, "dropShadow/opacity", Value::Scalar(100.0));
        set(l, "stroke/size", Value::Scalar(4.0));
    });
    let full = render_frame(&p, cid, Tick::ZERO, 1.0);
    let half = render_frame(&p, cid, Tick::ZERO, 0.5);
    // Shadow offset (10, 17.3): at half resolution the shadow sits at half the distance.
    assert!(full.get(125, 85)[3] > 0.98);
    assert!(half.get(62, 42)[3] > 0.98 && half.get(55, 25)[3] > 0.98);
    // Stroke 4 px → 2 px at half.
    assert!(half.get(61, 25)[0] > 0.98 && half.get(61, 25)[1] < 0.05);
    assert!(half.get(64, 25)[3] < 0.01 || half.get(64, 25)[1] < 0.05);
}

#[test]
fn animated_style_properties() {
    let (mut p, cid) = scene([1.0; 3], None, |p, c, l| add(p, c, l, "stroke"));
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    l.props.prop_mut(&format!("{GROUP}/stroke/size")).unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Scalar(2.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(10.0))];
    let a = render_frame(&p, cid, Tick::ZERO, 1.0);
    let b = render_frame(&p, cid, Tick::from_seconds_f64(1.0), 1.0);
    assert!(a.get(126, 50)[3] < 0.01 && b.get(126, 50)[3] > 0.98);
}

fn render_cached(p: &Project, cid: ItemId, cache: &crate::LayerCache) -> Image {
    let mut r = Renderer::new(p, &NoFootage, RenderOpts::default());
    r.cache = Some(cache);
    r.comp_frame(cid, Tick::ZERO)
}

#[test]
fn style_edits_invalidate_the_cache() {
    let (mut p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/useGlobalLight", Value::Bool(true));
        add(p, c, l, "stroke");
    });
    let cache = crate::LayerCache::default();
    let a = render_cached(&p, cid, &cache);
    assert_eq!(a.data, render(&p, cid).data);
    let again = render_cached(&p, cid, &cache);
    assert_eq!(a.data, again.data);
    // Change a style value: the styled layer re-renders, its content (and the background) come
    // from the cache.
    let hits0 = cache.stats().hits;
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    l.props.prop_mut(&format!("{GROUP}/stroke/color")).unwrap().value = Value::Color([0.0, 1.0, 0.0, 1.0]);
    let b = render_cached(&p, cid, &cache);
    assert_eq!(b.data, render(&p, cid).data);
    assert_ne!(a.data, b.data);
    assert!(cache.stats().hits >= hits0 + 2, "content + background reused");
    // Global light change (linked) also invalidates.
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    l.props.prop_mut(&format!("{GROUP}/blendingOptions/globalLightAngle")).unwrap().value = Value::Scalar(0.0);
    let c = render_cached(&p, cid, &cache);
    assert_eq!(c.data, render(&p, cid).data);
    assert_ne!(b.data, c.data);
    // Eye switch off.
    p.comp_mut(cid).unwrap().layers[0].props.group_mut(&format!("{GROUP}/dropShadow")).unwrap().enabled = false;
    let d = render_cached(&p, cid, &cache);
    assert_eq!(d.data, render(&p, cid).data);
    assert_ne!(c.data, d.data);
}

#[test]
fn gradient_glow_uses_gradient() {
    let (p, cid) = scene([0.0; 3], None, |p, c, l| {
        add(p, c, l, "outerGlow");
        set(l, "outerGlow/colorType", Value::Enum(1));
        set(l, "outerGlow/opacity", Value::Scalar(100.0));
        set(
            l,
            "outerGlow/colors",
            Value::Gradient(Gradient { colors: vec![(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])], opacities: vec![(0.0, 1.0), (1.0, 0.0)] }),
        );
    });
    let img = render(&p, cid);
    let px = img.straight(121, 50);
    assert!(px[0] > px[2], "near the edge the glow takes the gradient's start colour {px:?}");
}

/// #1812 (review of #1928): a styled layer rendered by several workers at once shares its body and
/// style passes, as unstyled layers share their buffer.
#[test]
fn workers_styling_a_layer_at_once_share_its_buffers() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        set(l, "dropShadow/useGlobalLight", Value::Bool(true));
        add(p, c, l, "stroke");
    });
    let cache = crate::LayerCache::default();
    let start = std::sync::Barrier::new(8);
    let styled: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
                    r.cache = Some(&cache);
                    let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
                    start.wait();
                    r.styled_layer(&ctx, &p.comp(cid).unwrap().layers[0]).unwrap()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let first = &styled[0];
    assert!(!first.passes.is_empty(), "the drop shadow is a pass");
    for st in &styled {
        assert!(std::sync::Arc::ptr_eq(&st.body, &first.body), "one body");
        assert!(st.passes.iter().zip(&first.passes).all(|(a, b)| std::sync::Arc::ptr_eq(&a.0, &b.0)), "one set of passes");
    }
}

#[test]
fn cached_styled_layers_keep_the_stroke_pass_and_its_mode() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| {
        add(p, c, l, "dropShadow");
        add(p, c, l, "outerGlow");
        add(p, c, l, "stroke");
        set(l, "stroke/blendMode", Value::Enum(MULTIPLY));
    });
    let cache = crate::LayerCache::default();
    let styled = || {
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.cache = Some(&cache);
        let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
        r.styled_layer(&ctx, &p.comp(cid).unwrap().layers[0]).unwrap()
    };
    let (fresh, cached) = (styled(), styled());
    let modes = |st: &crate::StyledLayer| st.passes.iter().map(|(_, b)| b.mode).collect::<Vec<_>>();
    assert_eq!(modes(&fresh), [effectcraft_color::BlendMode::Multiply, effectcraft_color::BlendMode::Screen, effectcraft_color::BlendMode::Multiply]);
    assert_eq!(modes(&cached), modes(&fresh));
    assert!(cached.passes.iter().zip(&fresh.passes).all(|(a, b)| std::sync::Arc::ptr_eq(&a.0, &b.0)), "served from the cache");
}

#[test]
fn a_layer_mode_change_never_serves_a_styled_body_made_for_the_other_mode() {
    use effectcraft_color::BlendMode::{Multiply, Normal};
    for modes in [[Normal, Multiply, Normal], [Multiply, Normal, Multiply]] {
        let (mut p, cid) = scene([1.0; 3], Some([0.5; 3]), |p, c, l| {
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
        });
        let cache = crate::LayerCache::default();
        for mode in modes {
            p.comp_mut(cid).unwrap().layers[0].blend_mode = mode;
            assert_eq!(render_cached(&p, cid, &cache).data, render(&p, cid).data, "{modes:?}, now {mode:?}");
        }
    }
}

#[test]
fn a_normal_stroke_on_a_rotated_scaled_normal_layer_has_no_seam() {
    let (green, red, blue) = ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0]);
    let (p, cid) = scene(green, Some(blue), |p, c, l| {
        l.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(10.0);
        l.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([130.0, 130.0, 100.0]);
        add(p, c, l, "stroke");
        set(l, "stroke/size", Value::Scalar(4.0));
        set(l, "stroke/color", Value::Color(red));
    });
    let img = render(&p, cid);
    let w = img.width as usize;
    let seam: Vec<_> = img.data.iter().enumerate().filter(|(_, px)| px[1].min(px[2]) > 0.02).map(|(i, _)| (i % w, i / w)).collect();
    assert!(seam.is_empty(), "the background shows between layer and stroke at {:?}", &seam[..seam.len().min(5)]);
}

#[test]
fn a_blended_stroke_and_its_layer_cover_together_between_pixels() {
    for (position, fill) in [(0, 1.0), (2, 1.0), (0, 0.6)] {
        let (p, cid) = scene([0.0; 3], Some([1.0; 3]), |p, c, l| {
            l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.0, 0.0]);
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
            set(l, "stroke/position", Value::Enum(position));
            set(l, "stroke/blendMode", Value::Enum(MULTIPLY));
            set(l, "stroke/color", Value::Color([0.0, 0.0, 0.0, 1.0]));
            set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(fill as f64 * 100.0));
        });
        let img = render(&p, cid);
        let content = |x: i64| {
            if x == 80 || x == 120 {
                0.5
            } else if (81..120).contains(&x) {
                1.0
            } else {
                0.0
            }
        };
        let outer = if position == 0 { 6 } else { 3 };
        let seam: Vec<_> = (30..70)
            .flat_map(|y| (81 - outer..120 + outer).map(move |x| (x, y)))
            .filter(|&(x, y)| !near(img.get(x, y)[0], content(x) * (1.0 - fill), 0.02))
            .map(|(x, y)| (x, y, img.get(x, y)[0]))
            .collect();
        assert!(seam.is_empty(), "position {position}, fill {fill}: the backdrop shows through at {:?}", &seam[..seam.len().min(5)]);
    }
}

#[test]
fn a_stroke_and_its_blended_layer_each_blend_with_the_backdrop_between_pixels() {
    use effectcraft_color::BlendMode::{Multiply, Screen};
    const WHITE: [f32; 3] = [1.0; 3];
    const BLACK: [f32; 3] = [0.0; 3];
    const GREY: [f32; 3] = [0.5; 3];
    const RED: [f32; 3] = [1.0, 0.0, 0.0];
    const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
    struct Case {
        name: &'static str,
        layer_mode: effectcraft_color::BlendMode,
        body: [f32; 3],
        stroke: (u32, [f32; 3], f64),
        bg: Option<[f32; 3]>,
        moving: bool,
        expect: [[f32; 3]; 3],
    }
    let case = |name, layer_mode, body, stroke, bg, expect| Case { name, layer_mode, body, stroke, bg, moving: false, expect };
    let cases = [
        case("white Multiply layer, black stroke, white backdrop", Multiply, WHITE, (NORMAL, BLACK, 100.0), Some(WHITE), [BLACK, GREY, WHITE]),
        case("black Screen layer, white stroke, black backdrop", Screen, BLACK, (NORMAL, WHITE, 100.0), Some(BLACK), [WHITE, GREY, BLACK]),
        case("white Multiply layer, half-opaque black stroke", Multiply, WHITE, (NORMAL, BLACK, 50.0), Some(WHITE), [GREY, [0.75; 3], WHITE]),
        case("black Screen layer, black Multiply stroke, grey backdrop", Screen, BLACK, (MULTIPLY, BLACK, 100.0), Some(GREY), [BLACK, [0.25; 3], GREY]),
        case("green Multiply layer, red stroke, white backdrop", Multiply, GREEN, (NORMAL, RED, 100.0), Some(WHITE), [RED, [0.5, 0.5, 0.0], GREEN]),
        case("green Multiply layer, red Multiply stroke, white backdrop", Multiply, GREEN, (MULTIPLY, RED, 100.0), Some(WHITE), [RED, [0.5, 0.5, 0.0], GREEN]),
        case("white Multiply layer, black stroke, no backdrop", Multiply, WHITE, (NORMAL, BLACK, 100.0), None, [BLACK, GREY, WHITE]),
        Case {
            moving: true,
            ..case("white Multiply layer, black stroke, white backdrop, moving", Multiply, WHITE, (NORMAL, BLACK, 100.0), Some(WHITE), [BLACK, GREY, WHITE])
        },
    ];
    for case in cases {
        let (mode, color, opacity) = case.stroke;
        let (mut p, cid) = scene(case.body, case.bg, |p, c, l| {
            l.blend_mode = case.layer_mode;
            if case.moving {
                l.switches.motion_blur = true;
                l.props.prop_mut("transform/position").unwrap().keys = vec![
                    Keyframe::new(Tick::ZERO, Value::Vec3([100.5, 45.0, 0.0])),
                    Keyframe::new(FrameRate::FPS_30.tick_of(1), Value::Vec3([100.5, 55.0, 0.0])),
                ];
            } else {
                l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.0, 0.0]);
            }
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
            set(l, "stroke/blendMode", Value::Enum(mode));
            set(l, "stroke/color", Value::Color([color[0] as f64, color[1] as f64, color[2] as f64, 1.0]));
            set(l, "stroke/opacity", Value::Scalar(opacity));
        });
        if case.moving {
            let comp = p.comp_mut(cid).unwrap();
            comp.enable_motion_blur = true;
            (comp.shutter_angle, comp.shutter_phase) = (360.0, 0.0);
            (comp.motion_blur_samples, comp.motion_blur_adaptive_limit) = (8, 8);
        }
        let img = render(&p, cid);
        let [ring, seam, inside] = case.expect;
        let expected = |x: i64| match x {
            75..=79 | 121..=125 => ring,
            80 | 120 => seam,
            _ => inside,
        };
        let wrong: Vec<_> = (40..60)
            .flat_map(|y| (75..126).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let px = img.get(x, y);
                (0..3).any(|c| !near(px[c], expected(x)[c], 0.02)) || !near(px[3], 1.0, 0.02)
            })
            .map(|(x, y)| (x, y, img.get(x, y)))
            .collect();
        assert!(wrong.is_empty(), "{}: off the expected pixels at {:?}", case.name, &wrong[..wrong.len().min(4)]);
    }
}

#[test]
fn dissolve_and_classic_seams_stay_in_range() {
    use effectcraft_color::BlendMode::{ClassicColorBurn, Dissolve, Normal};
    const DISSOLVE: u32 = 1;
    // (layer mode, body, stroke mode, stroke colour, backdrop, seam range)
    let cases = [
        // A picked Dissolve body covers the seam pixel outright; the black ring beside it
        // must not subtract the backdrop again (an unpicked pixel keeps the ring's share).
        (Dissolve, [0.0; 3], NORMAL, [0.0; 3], [1.0; 3], (-0.02, 0.52)),
        // A picked Dissolve ring is opaque under the body's share, not added to it.
        (Normal, [1.0; 3], DISSOLVE, [1.0; 3], [0.0; 3], (0.48, 1.02)),
        // Classic modes fade by coverage, so adding the ring's change double-counted the
        // backdrop and went below zero at the seam.
        (ClassicColorBurn, [0.0; 3], NORMAL, [0.0; 3], [0.5; 3], (-0.02, 0.02)),
    ];
    for (layer_mode, body, stroke_mode, stroke, bg, (lo, hi)) in cases {
        let (p, cid) = scene(body, Some(bg), |p, c, l| {
            l.blend_mode = layer_mode;
            l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.0, 0.0]);
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
            set(l, "stroke/blendMode", Value::Enum(stroke_mode));
            set(l, "stroke/color", Value::Color([stroke[0], stroke[1], stroke[2], 1.0]));
        });
        let img = render(&p, cid);
        for y in 40..60 {
            for x in [80, 120] {
                let px = img.get(x, y);
                assert!((lo..=hi).contains(&px[0]), "{layer_mode:?} seam ({x}, {y}): {px:?}");
            }
        }
        assert!(img.data.iter().all(|px| px.iter().all(|v| (-0.02..=1.02).contains(v))), "{layer_mode:?}: a pixel left 0..1");
    }
}

#[test]
fn a_moving_dissolve_styled_layer_keeps_its_grain() {
    let (mut p, cid) = scene([0.0; 3], Some([1.0; 3]), |p, c, l| {
        l.blend_mode = effectcraft_color::BlendMode::Dissolve;
        l.switches.motion_blur = true;
        l.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Vec3([90.0, 50.0, 0.0])), Keyframe::new(FrameRate::FPS_30.tick_of(1), Value::Vec3([110.0, 50.0, 0.0]))];
        add(p, c, l, "colorOverlay");
        set(l, "colorOverlay/color", Value::Color([0.0, 0.0, 0.0, 1.0]));
    });
    let comp = p.comp_mut(cid).unwrap();
    comp.enable_motion_blur = true;
    (comp.shutter_angle, comp.shutter_phase) = (360.0, 0.0);
    (comp.motion_blur_samples, comp.motion_blur_adaptive_limit) = (16, 16);
    let img = render(&p, cid);
    // Binary grain: every pixel is the black body or the white backdrop, never the averaged
    // ramp per-sub-sample dissolving would give.
    let ramp: Vec<_> = img.data.iter().enumerate().filter(|(_, px)| px[0] > 0.02 && px[0] < 0.98).map(|(i, px)| (i, *px)).collect();
    assert!(ramp.is_empty(), "dissolve grain averaged into a ramp at {:?}", &ramp[..ramp.len().min(4)]);
    assert!(img.data.iter().any(|px| px[0] < 0.02) && img.data.iter().any(|px| px[0] > 0.98), "both grains present");
}

#[test]
fn a_bevel_blends_over_a_blended_outside_stroke_in_its_own_modes() {
    for style in [0, 2] {
        let render_with = |stroke_mode: u32, bevel: bool| {
            let (p, cid) = scene([0.0, 1.0, 0.0], Some([1.0; 3]), |p, c, l| {
                l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.5, 50.0, 0.0]);
                add(p, c, l, "stroke");
                set(l, "stroke/size", Value::Scalar(6.0));
                set(l, "stroke/blendMode", Value::Enum(stroke_mode));
                set(l, "stroke/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
                if bevel {
                    add(p, c, l, "bevelEmboss");
                    set(l, "bevelEmboss/style", Value::Enum(style));
                    set(l, "bevelEmboss/size", Value::Scalar(8.0));
                    set(l, "bevelEmboss/shadowColor", Value::Color([0.2, 0.6, 1.0, 1.0]));
                    set(l, "bevelEmboss/shadowOpacity", Value::Scalar(100.0));
                    set(l, "bevelEmboss/highlightColor", Value::Color([0.9, 0.3, 0.6, 1.0]));
                    set(l, "bevelEmboss/highlightOpacity", Value::Scalar(100.0));
                }
            });
            render(&p, cid)
        };
        let worst = |a: &Image, b: &Image| {
            a.data
                .iter()
                .zip(&b.data)
                .enumerate()
                .map(|(i, (p, q))| ((0..4).map(|c| (p[c] - q[c]).abs()).fold(0.0, f32::max), i % a.width as usize, i / a.width as usize))
                .fold((0.0, 0, 0), |m, d| if d.0 > m.0 { d } else { m })
        };
        let in_body = render_with(NORMAL, true);
        assert!(worst(&in_body, &render_with(NORMAL, false)).0 > 0.3, "style {style}: the bevel shades the stroke");
        let (diff, x, y) = worst(&render_with(MULTIPLY, true), &in_body);
        assert!(diff < 0.02, "style {style}: a Multiply stroke over white differs from a Normal one by {diff} at ({x}, {y})");
    }
}

#[test]
fn a_stencil_or_silhouette_layer_covers_its_stroke_ring() {
    use effectcraft_color::BlendMode::{SilhouetteAlpha, SilhouetteLuma, StencilAlpha, StencilLuma};
    for layer_mode in [StencilAlpha, StencilLuma, SilhouetteAlpha, SilhouetteLuma] {
        for (stroke_mode, position) in [(NORMAL, 0), (MULTIPLY, 0), (NORMAL, 2), (MULTIPLY, 2)] {
            let (p, cid) = scene([0.0, 1.0, 0.0], Some([0.5; 3]), |p, c, l| {
                l.blend_mode = layer_mode;
                add(p, c, l, "stroke");
                set(l, "stroke/size", Value::Scalar(6.0));
                set(l, "stroke/position", Value::Enum(position));
                set(l, "stroke/blendMode", Value::Enum(stroke_mode));
                set(l, "stroke/color", Value::Color([1.0; 4]));
            });
            let img = render(&p, cid);
            let (ring, away) = (img.get(122, 50), img.get(150, 50));
            let silhouette = matches!(layer_mode, SilhouetteAlpha | SilhouetteLuma);
            let (ring_kept, away_kept) = if silhouette { (0.0, 0.5) } else { (0.5, 0.0) };
            let case = format!("{layer_mode:?}, stroke mode {stroke_mode}, position {position}");
            assert!(near(ring[0], ring_kept, 0.01) && near(ring[3], 2.0 * ring_kept, 0.01), "{case}: ring {ring:?}");
            assert!(near(away[0], away_kept, 0.01) && near(away[3], 2.0 * away_kept, 0.01), "{case}: away {away:?}");
        }
    }
}

#[test]
fn a_moving_styled_layer_blurs_as_the_average_of_its_composited_sub_samples() {
    const SAMPLES: usize = 16;
    for preserve_transparency in [false, true] {
        let (mut p, cid) = scene([0.0, 1.0, 0.0], Some([1.0; 3]), |p, c, l| {
            l.blend_mode = effectcraft_color::BlendMode::Multiply;
            l.preserve_transparency = preserve_transparency;
            l.switches.motion_blur = true;
            l.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Vec3([90.0, 50.0, 0.0])), Keyframe::new(FrameRate::FPS_30.tick_of(1), Value::Vec3([114.0, 50.0, 0.0]))];
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(8.0));
            set(l, "stroke/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
        });
        let comp = p.comp_mut(cid).unwrap();
        comp.enable_motion_blur = true;
        (comp.shutter_angle, comp.shutter_phase) = (360.0, 0.0);
        (comp.motion_blur_samples, comp.motion_blur_adaptive_limit) = (SAMPLES as u32, SAMPLES as u32);
        let frame = p.comp(cid).unwrap().frame_duration().seconds();
        let at = |t: Tick, motion_blur: bool| Renderer::new(&p, &NoFootage, RenderOpts { motion_blur, ..Default::default() }).comp_frame(cid, t);

        let blurred = at(Tick::ZERO, true);
        let mut reference = Image::new(blurred.width, blurred.height);
        for i in 0..SAMPLES {
            let still = at(Tick::from_seconds_f64(i as f64 / (SAMPLES - 1) as f64 * frame), false);
            for (r, s) in reference.data.iter_mut().zip(&still.data) {
                for c in 0..4 {
                    r[c] += s[c] / SAMPLES as f32;
                }
            }
        }
        assert_ne!(blurred.data, at(Tick::ZERO, false).data, "the layer moves within the shutter");
        let (worst, at_px) = blurred
            .data
            .iter()
            .zip(&reference.data)
            .enumerate()
            .map(|(i, (b, r))| ((0..4).map(|c| (b[c] - r[c]).abs()).fold(0.0, f32::max), (i % blurred.width as usize, i / blurred.width as usize)))
            .fold((0.0, (0, 0)), |a, b| if b.0 > a.0 { b } else { a });
        assert!(worst < 2e-3, "preserve transparency {preserve_transparency}: {worst} off the per-sample composite at {at_px:?}");
    }
}

/// A styled layer served from the cache lists the files of the body and passes it was served,
/// not only its content's (#3184): one made of other files (another worker's, or from disk,
/// whose list can't vouch for them) passes that on to the buffers made of it (flattened, in the
/// blending space), which are then not kept on disk as complete.
#[test]
fn a_cached_styled_layer_lists_the_files_of_its_cached_buffers() {
    let (p, cid) = scene([1.0; 3], None, |p, c, l| add(p, c, l, "dropShadow"));
    let layer = &p.comp(cid).unwrap().layers[0];
    let styled = |cache: &crate::LayerCache| {
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.cache = Some(cache);
        let ctx = r.eval_ctx(cid, Tick::ZERO).unwrap();
        r.styled_layer(&ctx, layer).unwrap()
    };
    let first = styled(&crate::LayerCache::default());
    assert!(first.files.is_complete() && !first.passes.is_empty());
    let key = first.key.unwrap();
    // Body and passes kept with a list that can't vouch for them; the content renders again.
    let cache = crate::LayerCache::default();
    let mut unsure = crate::reads::ReadFiles::default();
    unsure.mark_incomplete();
    let unsure = std::sync::Arc::new(unsure);
    cache.insert(key, first.body.clone(), unsure.clone());
    for (i, (b, _)) in first.passes.iter().enumerate() {
        cache.insert(crate::cache::derive(key, i as u64 + 1), b.clone(), unsure.clone());
    }
    let hit = styled(&cache);
    assert!(std::sync::Arc::ptr_eq(&hit.body, &first.body), "the cached body");
    assert!(!hit.files.is_complete(), "{:?}", hit.files);
}
