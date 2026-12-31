//! Controls added for #4368 (the smaller effects' missing properties): each is present in the
//! After Effects order, changes the render when moved off its default, and (for the ones that
//! extend an older effect) leaves old projects' output unchanged at its default.

use crate::{Buf, EffectCtx, Params, Value};
use effectcraft_raster::Image;

fn image(w: u32, h: u32) -> Image {
    crate::util::gen_image(w, h, |x, y| {
        let inside = (x as i32 - w as i32 / 2).abs() < w as i32 / 4 && (y as i32 - h as i32 / 2).abs() < h as i32 / 4;
        let a = if inside { 1.0 } else { 0.35 };
        [(x as f32 / w as f32) * a, (y as f32 / h as f32) * a, (((x * 7 + y * 3) % 11) as f32 / 11.0) * a, a]
    })
}

fn render(name: &str, set: &[(&str, Value)], time: f64) -> Image {
    let s = crate::lookup(name).unwrap_or_else(|| panic!("no effect {name}"));
    let im = image(48, 40);
    let ls = [im.width as f64, im.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, ls))).collect() };
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{name} has no parameter {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let ctx = EffectCtx { params: &params, time, layer_size: ls, seed: 3, adjustment: false, env: Default::default() };
    crate::apply(s, &ctx, Buf { img: im, offset: [0.0, 0.0], scale: 1.0 }).img
}

fn differs(a: &Image, b: &Image) -> bool {
    a.width != b.width || a.height != b.height || a.data.iter().zip(&b.data).any(|(x, y)| x.iter().zip(y).any(|(p, q)| (p - q).abs() > 1e-4))
}

fn n(v: f64) -> Value {
    Value::Scalar(v)
}

/// Settings that make an effect's output sensitive to the control under test.
fn base_for(name: &str) -> Vec<(&'static str, Value)> {
    match name {
        "Two-Point Bend" => vec![("bend", n(60.0))],
        "Slant" => vec![("slant", n(30.0))],
        "Cylinder Wrap" | "Sphere Wrap" => vec![("rotationX", n(30.0)), ("rotationY", n(40.0)), ("rotationZ", n(50.0))],
        "Kaleidoscope" => vec![("center", Value::Vec2([10.0, 12.0]))],
        "Edge Tile Repeat" => vec![("expandRight", n(20.0)), ("expandLeft", n(20.0))],
        "Hexagonal Tiles" => vec![("radius", n(8.0)), ("smearing", n(60.0))],
        "Convolution Kernel" => vec![("k1", n(1.0))],
        "Strobe Light" => vec![("strobeDuration", n(0.3)), ("strobePeriod", n(0.5)), ("randomStrobeProbability", n(50.0))],
        "Block Reveal" => vec![("completion", n(50.0))],
        _ => vec![],
    }
}

#[test]
fn new_controls_change_the_render() {
    let cases: Vec<(&str, &str, Value)> = vec![
        ("Bulge", "antialiasing", Value::Enum(1)),
        ("Wave Warp", "antialiasing", Value::Enum(1)),
        ("Turbulent Displace", "antialiasing", Value::Enum(1)),
        ("Page Curl", "controls", Value::Enum(1)),
        ("Two-Point Bend", "distort", Value::Enum(1)),
        ("Slant", "setColor", Value::Bool(true)),
        ("Directional Smear", "tipType", Value::Enum(1)),
        ("Light Rays", "direction", Value::Enum(1)),
        ("Light Rays", "allowBrightening", Value::Bool(false)),
        ("Paint Beads", "wobbleWidth", n(8.0)),
        ("Paint Beads", "light/lightIntensity", n(10.0)),
        ("Paint Beads", "shading/metal", n(100.0)),
        ("Cylinder Wrap", "positionZ", n(200.0)),
        ("Cylinder Wrap", "rotationOrder", Value::Enum(5)),
        ("Sphere Wrap", "rotationOrder", Value::Enum(5)),
        ("Environment Map", "horizontalPan", n(60.0)),
        ("Cross Blur", "repeatEdge", Value::Bool(true)),
        ("Radial Blur", "randomSeed", n(7.0)),
        ("Kaleidoscope", "floatingCenter", Value::Bool(true)),
        ("Edge Tile Repeat", "blendBorders", n(100.0)),
        ("Plastic Shading", "dust", n(80.0)),
        ("Convolution Kernel", "blendWithOriginal", n(50.0)),
        ("Color Neutralizer", "view", Value::Enum(1)),
        ("Dual Lens Warp", "finerControls", Value::Bool(true)),
        ("Paint Bucket", "invertFill", Value::Bool(true)),
        ("Strobe Light", "randomSeed", n(5.0)),
        ("Block Reveal", "scans", n(3.0)),
        ("Plastic Shading", "ambientLightColor", Value::Color([1.0, 0.0, 0.0, 1.0])),
    ];
    let mut failed = Vec::new();
    for (name, param, v) in cases {
        let base = base_for(name);
        let mut changed = base.clone();
        changed.push((param, v));
        if crate::lookup(name).is_none_or(|s| !s.params.iter().any(|p| p.id == param)) {
            failed.push(format!("{name}/{param} missing"));
            continue;
        }
        let (a, b) = (render(name, &base, 0.37), render(name, &changed, 0.37));
        if !differs(&a, &b) {
            failed.push(format!("{name}/{param}"));
        }
    }
    assert!(failed.is_empty(), "controls with no effect on the render: {failed:?}");
}

#[test]
fn card_wipe_new_jitter_speeds_follow_their_axis() {
    let base = [("completion", n(50.0)), ("positionJitter/yJitterAmount", n(3.0)), ("positionJitter/zJitterAmount", n(3.0))];
    let mut slow = base.to_vec();
    slow.push(("positionJitter/yJitterSpeed", n(0.0)));
    let (a, b) = (render("Card Wipe", &base, 0.4), render("Card Wipe", &slow, 0.4));
    assert!(differs(&a, &b));
}

#[test]
fn defaults_keep_old_output() {
    for (name, param, v) in
        [("Bulge", "antialiasing", Value::Enum(0)), ("Radial Blur", "randomSeed", n(0.0)), ("Hexagonal Tiles", "lockCenterTile", Value::Bool(false))]
    {
        let a = render(name, &[], 0.2);
        let b = render(name, &[(param, v)], 0.2);
        assert!(!differs(&a, &b), "{name}/{param}");
    }
}

// ---- Deferred review findings ----

fn opaque(w: u32, h: u32, f: impl Fn(usize, usize) -> [f32; 3] + Sync) -> Image {
    crate::util::gen_image(w, h, |x, y| {
        let c = f(x, y);
        [c[0], c[1], c[2], 1.0]
    })
}

fn fx(id: &str, vals: &[(&str, Value)], img: Image) -> Image {
    crate::run_fx(id, vals, img, 0.0, crate::EffectEnv::default()).img
}

/// Page Curl's corner drag puts the dragged corner on Fold Position whatever the curl radius:
/// with the page flat behind the curl and with the corner still on the curl.
#[test]
fn page_curl_corner_drag_lands_the_corner_on_the_point_for_any_radius() {
    let page = opaque(48, 40, |x, y| if x < 4 && y < 4 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] });
    let target = (30.0, 25.0);
    for radius in [0.5, 4.0, 15.0] {
        let out = fx(
            "ec.distort.ccpageturn",
            &[("controls", Value::Enum(1)), ("foldPosition", Value::Vec2([target.0, target.1])), ("foldRadius", n(radius))],
            page.clone(),
        );
        let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
        for y in 0..out.height {
            for x in 0..out.width {
                let p = out.get(x as i64, y as i64);
                let w = (p[0] - p[2] - 0.3).max(0.0) as f64;
                sx += w * (x as f64 + 0.5);
                sy += w * (y as f64 + 0.5);
                sw += w;
            }
        }
        assert!(sw > 0.0, "radius {radius}: the corner is not visible");
        let (cx, cy) = (sx / sw, sy / sw);
        assert!((cx - target.0).hypot(cy - target.1) < 4.0, "radius {radius}: corner at ({cx:.1}, {cy:.1})");
    }
}

/// Page Curl with the dragged corner still on its corner: the page is flat, so Render > Back
/// Page shows nothing and the other render modes show the page unchanged.
#[test]
fn page_curl_corner_not_moved_shows_no_back_page() {
    let page = image(48, 40);
    let set = |render: u32| [("controls", Value::Enum(1)), ("foldPosition", Value::Vec2([0.0, 0.0])), ("render", Value::Enum(render))];
    let back = fx("ec.distort.ccpageturn", &set(1), page.clone());
    assert!(back.data.iter().all(|p| p[3] == 0.0), "Back Page of a flat page is empty");
    for render in [0, 2] {
        assert!(!differs(&fx("ec.distort.ccpageturn", &set(render), page.clone()), &page), "render {render}");
    }
}

/// Edge Tile Repeat's Blend Borders blends with what the neighbouring tile really shows: with
/// Unfold every border is already a mirror seam, so blending changes nothing.
#[test]
fn edge_tile_blend_borders_follows_the_neighbouring_tiles_flip() {
    let src = opaque(48, 40, |x, y| [x as f32 / 48.0, y as f32 / 40.0, ((x * 7 + y * 3) % 11) as f32 / 11.0]);
    let base = [("expandRight", n(30.0)), ("expandLeft", n(30.0)), ("expandDown", n(25.0)), ("expandUp", n(25.0)), ("tiling", Value::Enum(1))];
    let mut blended = base.to_vec();
    blended.push(("blendBorders", n(100.0)));
    let (a, b) = (fx("ec.stylize.ccrepetile", &base, src.clone()), fx("ec.stylize.ccrepetile", &blended, src));
    assert!(!differs(&a, &b), "Unfold borders are seamless, Blend Borders must leave them alone");
}

/// Plastic Shading's Ambient Light Color colours only the ambient term: a highlight keeps its
/// colour, and the ambient share of the lighting is what changes.
#[test]
fn plastic_ambient_light_color_tints_only_the_ambient_term() {
    let grey = [0.4f32, 0.4, 0.4];
    let src = opaque(16, 12, |_, _| grey);
    let base = [("height", n(0.0)), ("lightHeight", n(100.0)), ("ambient", n(100.0)), ("diffuse", n(0.0)), ("specular", n(100.0))];
    let mut red = base.to_vec();
    red.push(("ambientLightColor", Value::Color([1.0, 0.0, 0.0, 1.0])));
    let (a, b) = (fx("ec.stylize.ccplastic", &base, src.clone()), fx("ec.stylize.ccplastic", &red, src));
    let (pa, pb) = (a.get(8, 6), b.get(8, 6));
    // Flat surface, no diffuse: the lighting is all ambient, so removing green and blue from the
    // ambient light removes the surface's own green and blue but keeps the highlight's.
    assert!((pa[0] - pb[0]).abs() < 1e-4, "red unchanged: {pa:?} vs {pb:?}");
    for i in [1, 2] {
        assert!(pb[i] > 0.1, "the highlight keeps its colour: {pb:?}");
        assert!((pa[i] - grey[i] - pb[i]).abs() < 1e-4, "only the ambient term goes: {pa:?} vs {pb:?}");
    }
}

/// Hexagonal Tiles' Lock Center Tile keeps the tile grid in place (centred on the layer) while
/// Center moves the picture inside the tiles; off, the grid follows Center.
#[test]
fn hexagonal_tiles_lock_center_tile_keeps_the_grid_still() {
    let src = opaque(48, 40, |x, y| [x as f32 / 48.0, y as f32 / 40.0, ((x * 7 + y * 3) % 11) as f32 / 11.0]);
    let set = |lock: bool, center: [f64; 2]| [("radius", n(8.0)), ("center", Value::Vec2(center)), ("lockCenterTile", Value::Bool(lock))];
    let locked = fx("ec.stylize.cchextile", &set(true, [18.0, 15.0]), src.clone());
    let free = fx("ec.stylize.cchextile", &set(false, [18.0, 15.0]), src.clone());
    // Locked: the tile at the layer's centre shows the picture around Center.
    let want = src.get(18, 15);
    assert!(locked.get(24, 20).iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4), "{:?} vs {want:?}", locked.get(24, 20));
    // Free: the tile around Center shows it in place.
    assert!(free.get(18, 15).iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4));
    assert!(differs(&locked, &free));
    // With Center at the layer's centre both agree.
    assert!(!differs(&fx("ec.stylize.cchextile", &set(true, [24.0, 20.0]), src.clone()), &fx("ec.stylize.cchextile", &set(false, [24.0, 20.0]), src)));
}

/// Plastic Shading with no ambient and no diffuse light: Ambient Light Color has no ambient
/// term to colour, so it changes nothing.
#[test]
fn plastic_ambient_light_color_without_ambient_light_changes_nothing() {
    let src = opaque(16, 12, |_, _| [0.4, 0.4, 0.4]);
    let base = [("height", n(0.0)), ("ambient", n(0.0)), ("diffuse", n(0.0)), ("specular", n(0.0))];
    let mut red = base.to_vec();
    red.push(("ambientLightColor", Value::Color([1.0, 0.0, 0.0, 1.0])));
    let (a, b) = (fx("ec.stylize.ccplastic", &base, src.clone()), fx("ec.stylize.ccplastic", &red, src));
    assert!(!differs(&a, &b), "{:?} vs {:?}", a.get(8, 6), b.get(8, 6));
}

/// Plastic Shading lit by a coloured light: Ambient Light Color recolours the ambient light as
/// it was lit, so channels the light colour already removed stay at zero (never negative).
#[test]
fn plastic_ambient_light_color_follows_the_light_colour() {
    let src = opaque(16, 12, |_, _| [0.4, 0.4, 0.4]);
    let base = [
        ("height", n(0.0)),
        ("lightColor", Value::Color([1.0, 0.0, 0.0, 1.0])),
        ("lightIntensity", n(100.0)),
        ("ambient", n(100.0)),
        ("diffuse", n(100.0)),
        ("specular", n(0.0)),
    ];
    let mut red = base.to_vec();
    red.push(("ambientLightColor", Value::Color([1.0, 0.0, 0.0, 1.0])));
    let (a, b) = (fx("ec.stylize.ccplastic", &base, src.clone()), fx("ec.stylize.ccplastic", &red, src));
    let (pa, pb) = (a.get(8, 6), b.get(8, 6));
    assert!((pa[0] - pb[0]).abs() < 1e-4, "red unchanged: {pa:?} vs {pb:?}");
    for i in [1, 2] {
        assert!(pb[i].abs() < 1e-4 && pa[i].abs() < 1e-4, "no green or blue to remove: {pa:?} vs {pb:?}");
    }
}

/// Render effect `id` on `img` placed in a buffer padded by `pad` transparent pixels per side
/// (as an earlier effect that grows the bounds leaves it), for a layer of `img`'s size.
fn padded(id: &str, set: &[(&str, Value)], img: &Image, pad: u32) -> Image {
    let s = crate::find(id).unwrap_or_else(|| panic!("no effect {id}"));
    let ls = [img.width as f64, img.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, ls))).collect() };
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{id} has no parameter {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let big = crate::util::gen_image(img.width + 2 * pad, img.height + 2 * pad, |x, y| {
        let (x, y) = (x as i64 - pad as i64, y as i64 - pad as i64);
        if x < 0 || y < 0 || x >= img.width as i64 || y >= img.height as i64 { [0.0; 4] } else { img.get(x, y) }
    });
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: ls, seed: 3, adjustment: false, env: Default::default() };
    crate::apply(s, &ctx, Buf { img: big, offset: [pad as f64; 2], scale: 1.0 }).img
}

/// Paint Beads' point light sits at Light Height above the layer: padding the buffer (an
/// earlier effect growing the bounds) leaves the lighting of the layer's pixels unchanged.
#[test]
fn paint_beads_point_light_height_follows_the_layer_not_the_buffer() {
    let src = opaque(48, 40, |x, y| [x as f32 / 48.0, y as f32 / 40.0, 0.5]);
    let set = [("strokeWidth", n(40.0)), ("light/lightType", Value::Enum(1)), ("light/lightPosition", Value::Vec2([10.0, 8.0]))];
    let (flat, pad) = (padded("ec.generate.ccgluegun", &set, &src, 0), padded("ec.generate.ccgluegun", &set, &src, 24));
    for (x, y) in [(24, 20), (18, 14), (30, 26)] {
        let (a, b) = (flat.get(x, y), pad.get(x + 24, y + 24));
        assert!(a.iter().zip(b).all(|(p, q)| (p - q).abs() < 1e-4), "({x}, {y}): {a:?} vs {b:?}");
    }
}

/// Radial Blur Zoom with a Random Seed at a large Amount: no sample crosses the centre, so a
/// pixel right of the centre only sees the picture right of it.
#[test]
fn radial_blur_seeded_zoom_never_samples_past_the_centre() {
    let src = opaque(64, 40, |x, _| if x < 16 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] });
    let set = [("type", Value::Enum(1)), ("amount", n(1000.0)), ("center", Value::Vec2([32.5, 20.5])), ("randomSeed", n(7.0))];
    let out = fx("ec.blur.radial", &set, src);
    for x in 33..64 {
        let p = out.get(x, 20);
        assert!(p[0] < 1e-4, "({x}, 20) mixes in the far side: {p:?}");
    }
}

/// Bulge with Pin All Edges at High antialiasing: the pinned edge rows stay exactly as they are
/// at Low (the sub-samples beside a pinned pixel centre are displaced, the pixel is not).
#[test]
fn bulge_high_antialiasing_keeps_pinned_edges() {
    let src = opaque(40, 40, |x, y| [x as f32 / 40.0, y as f32 / 40.0, ((x * 7 + y * 3) % 11) as f32 / 11.0]);
    let set = |aa: u32| {
        [
            ("center", Value::Vec2([20.0, 20.0])),
            ("hradius", n(40.0)),
            ("vradius", n(40.0)),
            ("height", n(2.0)),
            ("pinAllEdges", Value::Bool(true)),
            ("antialiasing", Value::Enum(aa)),
        ]
    };
    let (low, high) = (fx("ec.distort.bulge", &set(0), src.clone()), fx("ec.distort.bulge", &set(1), src.clone()));
    for i in 0..40 {
        for (x, y) in [(i, 0), (i, 39), (0, i), (39, i)] {
            assert_eq!(high.get(x, y), low.get(x, y), "({x}, {y})");
            assert_eq!(high.get(x, y), src.get(x, y), "({x}, {y}) is pinned");
        }
    }
    assert!(differs(&low, &high), "High still antialiases the rest");
}

/// Plastic Shading with no ambient light and strong diffuse light: Ambient Light Color has
/// nothing to tint, so even lighting that goes below zero passes through unchanged.
#[test]
fn plastic_ambient_light_color_leaves_diffuse_only_lighting_alone() {
    let light = crate::BumpLight {
        intensity: 2.0,
        color: [1.0; 3],
        point: false,
        pos: (0.0, 0.0),
        dir: [0.0, 0.0, 1.0],
        height: 0.0,
        ambient: 0.0,
        diffuse: 1.0,
        specular: 0.0,
        shininess: 20.0,
        metal: 0.0,
    };
    // A normal tilted away from the light (n . l ~ 0.447): diffuse lighting 1 + (0.447 - 1) * 2 < 0.
    let n = [0.894f32, 0.0, 0.447];
    let l = [0.0f32, 0.0, 1.0];
    let c = [0.5f32; 3];
    let plain = light.shade_ambient(c, n, l, None);
    assert!(plain[0] < 0.0, "the setup lights below zero: {plain:?}");
    assert_eq!(light.shade_ambient(c, n, l, Some([1.0, 0.0, 0.0])), plain);
}

/// Plastic Shading at Light Intensity 0 is unlit: Ambient Light Color, even black, changes
/// nothing (the tint scales with the light's intensity, as the light colour does).
#[test]
fn plastic_ambient_light_color_follows_the_light_intensity() {
    let src = opaque(16, 12, |_, _| [0.4, 0.5, 0.6]);
    let base = [("height", n(0.0)), ("lightIntensity", n(0.0)), ("ambient", n(100.0)), ("diffuse", n(0.0)), ("specular", n(0.0))];
    let mut black = base.to_vec();
    black.push(("ambientLightColor", Value::Color([0.0, 0.0, 0.0, 1.0])));
    let (a, b) = (fx("ec.stylize.ccplastic", &base, src.clone()), fx("ec.stylize.ccplastic", &black, src.clone()));
    assert!(!differs(&a, &b), "{:?} vs {:?}", a.get(8, 6), b.get(8, 6));
    assert!(!differs(&a, &src), "unlit: the layer as it is");
}

/// Two-Point Bend's Preserve Length is CPU-only: the catalog keeps it off the GPU kernel.
#[test]
fn two_point_bend_preserve_length_is_not_gpu_supported() {
    let s = crate::find("ec.distort.ccbendit").unwrap();
    let ls = [48.0, 40.0];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, ls))).collect() };
    params.values.insert("bend".into(), n(60.0));
    let ctx = |p: &Params| {
        crate::catalog::gpu_supported(
            "ec.distort.ccbendit",
            &EffectCtx { params: p, time: 0.0, layer_size: ls, seed: 0, adjustment: false, env: Default::default() },
        )
    };
    assert!(ctx(&params));
    params.values.insert("distort".into(), Value::Enum(1));
    assert!(!ctx(&params));
}
