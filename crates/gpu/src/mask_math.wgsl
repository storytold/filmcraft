// Mask coverage maths shared by `mask.wgsl` and `fx.wgsl` (the definition is
// `filmcraft_render::mask`; see its docs). Each shader is this file followed by its own source.

fn falloff(s: f32, feather: f32) -> f32 {
    let w = max(feather, 1.0);
    let u = clamp(s / w + 0.5, 0.0, 1.0);
    let smooth_u = u * u * (3.0 - 2.0 * u);
    return u + (smooth_u - u) * min(feather, 1.0);
}

// MaskMode index: None 0, Add 1, Subtract 2, Intersect 3, Lighten 4, Darken 5, Difference 6.
fn mode_start(mode: u32) -> f32 {
    if (mode == 2u || mode == 3u || mode == 5u) {
        return 1.0;
    }
    return 0.0;
}

fn combine(mode: u32, a: f32, m: f32) -> f32 {
    switch mode {
        case 1u: { return a + m - a * m; }
        case 2u: { return a * (1.0 - m); }
        case 3u: { return a * m; }
        case 4u: { return max(a, m); }
        case 5u: { return min(a, m); }
        case 6u: { return a + m - 2.0 * a * m; }
        default: { return a; }
    }
}

fn seg_dist2(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let d = b - a;
    let q = p - a;
    let l2 = dot(d, d);
    var t = 0.0;
    if (l2 > 0.0) {
        t = clamp(dot(q, d) / l2, 0.0, 1.0);
    }
    let e = q - d * t;
    return dot(e, e);
}

// Distance beyond which a mask's coverage is saturated.
fn mask_band(expansion: f32, feather: f32) -> f32 {
    return abs(expansion) + max(feather, 1.0) * 0.5 + 1.0;
}

// The winding the edge a → c adds for a ray from `p` towards -x.
fn edge_winding(p: vec2<f32>, a: vec2<f32>, c: vec2<f32>) -> i32 {
    if ((a.y <= p.y) != (c.y <= p.y)) {
        let t = (p.y - a.y) / (c.y - a.y);
        if (a.x + (c.x - a.x) * t < p.x) {
            return select(-1, 1, c.y > a.y);
        }
    }
    return 0;
}

// One mask's value from its signed distance (positive inside; `wind` 0: outside).
fn mask_level(wind: i32, d2: f32, expansion: f32, feather: f32, opacity: f32, inverted: bool) -> f32 {
    let d = sqrt(d2);
    let sd = select(-d, d, wind != 0);
    let c = falloff(sd + expansion, feather);
    return opacity * select(c, 1.0 - c, inverted);
}
