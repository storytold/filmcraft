// FilmCraft GPU compositor.
// Layers are drawn as transformed quads; the fragment shader samples the source (YUV planes or
// RGBA) with manual bilinear filtering (textureLoad, so any float format works) and N×N
// supersampling over the pixel footprint when minifying, converts to linear light, premultiplies
// and scales by opacity. Normal layers blend into the Rgba16Float accumulator with fixed-function
// premultiplied "over"; Dissolve does too (each pixel is either dropped or drawn opaque). The other
// blend modes (`fs_blend`) read the accumulator under the layer from a copy (`backdrop`) and write
// the composited result, with the math of `filmcraft_render::blend::composite`.

struct U {
    m0: vec4<f32>,   // a b c d
    m1: vec4<f32>,   // e f out_w out_h
    src: vec4<f32>,  // src_w src_h chroma_w chroma_h
    p0: vec4<f32>,   // opacity, kind (0 rgba8 srgb straight, 1 rgba16f premul linear, 2 yuv), taps, transfer (0 srgb, 1 linear, 2 pq, 3 hlg)
    p1: vec4<f32>,   // y_off y_scale c_off c_scale (code units)
    p2: vec4<f32>,   // kr kb code_scale footprint
    p3: vec4<f32>,   // blend mode, alpha-plane scale (0: none), effect-source integer decimation, effect-source quarter turns
    // Colour management of HDR / wide-gamut Y'CbCr (`filmcraft_color::InputTransform`, #965):
    q0: vec4<f32>,   // on, curve (0 sdr, 1 linear, 2 pq, 3 hlg), HLG OOTF scale (0: none), reference white cd/m²
    q1: vec4<f32>,   // HLG OOTF luma weights, gamut matrix on
    q2: vec4<f32>,   // gamut matrix row 0, tone mapping (0 off, 1 BT.2390, 2 BT.2446 A)
    q3: vec4<f32>,   // gamut matrix row 1, tone-mapping source peak cd/m²
    q4: vec4<f32>,   // gamut matrix row 2, tone-mapping target peak cd/m²
    q5: vec4<f32>,   // desaturation luma weights, desaturation on
    q6: vec4<f32>,   // HLG OOTF exponent (system gamma − 1), unused
    q7: vec4<f32>,   // log decode table: lo, hi, entries, camera-gamut compression on
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex0: texture_2d<f32>;
@group(0) @binding(2) var tex1: texture_2d<f32>;
@group(0) @binding(3) var tex2: texture_2d<f32>;
// The accumulator under the layer (blend modes other than Normal / Dissolve only).
@group(0) @binding(4) var backdrop: texture_2d<f32>;
// The alpha plane of a Y'CbCr source (ProRes 4444, ...); a dummy texture when `u.p3.y` is 0.
@group(0) @binding(5) var tex3: texture_2d<f32>;
// A log source's decode table (`filmcraft_color::GpuCurve::Lut`), `u.q7.z` entries in rows of
// `LUT_ROW`: the same numbers `DecodeTable::lookup` interpolates, so the shader needs no log curve
// formula of its own.
@group(0) @binding(6) var lut_tex: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) sp: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var corners = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    let c = corners[vi];
    let s = c * u.src.xy;
    let o = vec2(u.m0.x * s.x + u.m0.z * s.y + u.m1.x, u.m0.y * s.x + u.m0.w * s.y + u.m1.y);
    var out: VOut;
    out.pos = vec4(o.x / u.m1.z * 2.0 - 1.0, 1.0 - o.y / u.m1.w * 2.0, 0.0, 1.0);
    out.sp = s;
    return out;
}

fn load4(t: texture_2d<f32>, p: vec2<f32>) -> vec4<f32> {
    let d = vec2<i32>(textureDimensions(t));
    var q = p - 0.5;
    let rq = round(q);
    if abs(q.x - rq.x) < 1e-4 { q.x = rq.x; }
    if abs(q.y - rq.y) < 1e-4 { q.y = rq.y; }
    let i = vec2<i32>(floor(q));
    let f = q - floor(q);
    let a = textureLoad(t, clamp(i, vec2(0), d - 1), 0);
    let b = textureLoad(t, clamp(i + vec2(1, 0), vec2(0), d - 1), 0);
    let cc = textureLoad(t, clamp(i + vec2(0, 1), vec2(0), d - 1), 0);
    let dd = textureLoad(t, clamp(i + vec2(1, 1), vec2(0), d - 1), 0);
    return mix(mix(a, b, f.x), mix(cc, dd, f.x), f.y);
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let lo = v / 12.92;
    let hi = pow((max(v, vec3(0.0)) + 0.055) / 1.055, vec3(2.4));
    return select(hi, lo, v <= vec3(0.04045));
}

fn pq_eotf(e: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(max(e, vec3(0.0)), vec3(1.0 / m2));
    return pow(max(p - c1, vec3(0.0)) / (c2 - c3 * p), vec3(1.0 / m1)) * 100.0;
}

fn hlg_inv(e: vec3<f32>) -> vec3<f32> {
    let a = 0.17883277; let b = 0.28466892; let c = 0.55991073;
    let lo = e * e / 3.0;
    let hi = (exp((e - c) / a) + b) / 12.0;
    return select(hi, lo, e <= vec3(0.5));
}

fn to_linear(v: vec3<f32>) -> vec3<f32> {
    let t = u32(u.p0.w);
    if t == 1u { return v; }
    if t == 2u { return pq_eotf(v); }
    if t == 3u { return hlg_inv(v); }
    return srgb_to_linear(clamp(v, vec3(0.0), vec3(1.0)));
}

// ---- colour management (`filmcraft_color::transform`), for `u.q0.x` = 1

// SMPTE ST 2084 on a 0..1 scale (1 = 10 000 cd/m²) and back.
fn pq1(e: f32) -> f32 {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(max(e, 0.0), 1.0 / m2);
    return pow(max(p - c1, 0.0) / (c2 - c3 * p), 1.0 / m1);
}
fn pq1_inv(y: f32) -> f32 {
    let m1 = 0.1593017578125; let m2 = 78.84375; let c1 = 0.8359375; let c2 = 18.8515625; let c3 = 18.6875;
    let p = pow(clamp(y, 0.0, 1.0), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

// ITU-R BT.2390 EETF (`bt2390_eetf`), source peak s to target peak d, in cd/m².
fn eetf(nits: f32, s: f32, d: f32) -> f32 {
    if d >= s || nits <= 0.0 { return clamp(nits, 0.0, max(s, d)); }
    let smax = pq1_inv(s / 10000.0);
    let e1 = min(pq1_inv(nits / 10000.0) / smax, 1.0);
    let max_lum = pq1_inv(d / 10000.0) / smax;
    let ks = 1.5 * max_lum - 0.5;
    var e2 = e1;
    if e1 >= ks {
        let t = (e1 - ks) / (1.0 - ks);
        let t2 = t * t; let t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks + (t3 - 2.0 * t2 + t) * (1.0 - ks) + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    return pq1(e2 * smax) * 10000.0;
}

// BT.2446-1 (03/2021) §4.1 tables 2–3: BT.2020 1000-nit display light (203 nits = 1)
// to relative SDR linear light (100-nit peak = 1), before the gamut matrix.
fn bt2446a(rgb: vec3<f32>, white: f32) -> vec3<f32> {
    let c = pow(clamp(rgb * (white / 1000.0), vec3(0.0), vec3(1.0)), vec3(1.0 / 2.4));
    let y = dot(vec3(0.2627, 0.6780, 0.0593), c);
    if y <= 0.0 { return vec3(0.0); }
    let yp = log(1.0 + 12.259798 * y) / 2.5847368;
    var yc = 0.5 * yp + 0.5;
    if yp <= 0.7399 { yc = 1.0770 * yp; }
    else if yp < 0.9909 { yc = -1.1510 * yp * yp + 2.7811 * yp - 0.6302; }
    let sdr = (exp(yc * 1.7399323) - 1.0) / 4.696958;
    let scale = sdr / (1.1 * y);
    let cb = scale * (c.b - y) / 1.8814;
    let cr = scale * (c.r - y) / 1.4746;
    let luma = sdr - max(0.1 * cr, 0.0);
    let r = luma + 1.4746 * cr;
    let b = luma + 1.8814 * cb;
    let g = (luma - 0.2627 * r - 0.0593 * b) / 0.6780;
    return pow(max(vec3(r, g, b), vec3(0.0)), vec3(2.4));
}

// `DecodeTable::lookup`: the table's domain (`q7.xy`) mapped to 0..entries-1 and interpolated.
fn lut_lookup(v: f32) -> f32 {
    let entries = u32(u.q7.z);
    if entries < 2u { return v; }
    let n = f32(entries - 1u);
    let p = clamp((v - u.q7.x) / max(u.q7.y - u.q7.x, 1e-9), 0.0, 1.0) * n;
    let i = min(u32(p), entries - 2u);
    let f = p - f32(i);
    return mix(lut_entry(i), lut_entry(i + 1u), f);
}

// Entry `i` of the decode table (`GpuCompositor::lut_texture` lays it out in rows of `LUT_ROW`).
const LUT_ROW: u32 = 256u;
fn lut_entry(i: u32) -> f32 {
    return textureLoad(lut_tex, vec2<i32>(i32(i % LUT_ROW), i32(i / LUT_ROW)), 0).r;
}

// `gamut_compress` (crates/color): a camera gamut's out-of-gamut colour softened towards the
// achromatic axis, in-gamut colour untouched.
fn compress_channel(v: f32, ach: f32, s: f32) -> f32 {
    let th = 0.8;
    let d = (ach - v) / ach;
    if d < th { return v; }
    let x = (d - th) / s;
    let dc = th + s * x / pow(1.0 + pow(x, 1.2), 1.0 / 1.2);
    return ach - dc * ach;
}

fn gamut_compress(c: vec3<f32>) -> vec3<f32> {
    let ach = max(max(c.r, c.g), c.b);
    if ach <= 1e-9 { return max(c, vec3(0.0)); }
    let s = (1.25 - 0.8) / pow(pow((1.25 - 0.8) / (1.0 - 0.8), 1.2) - 1.0, 1.0 / 1.2);
    return vec3(compress_channel(c.r, ach, s), compress_channel(c.g, ach, s), compress_channel(c.b, ach, s));
}

// Signal → working linear: `InputTransform::convert` (curve, HLG OOTF, BT.2446 A, gamut matrix,
// BT.2390 tone mapping, gamut compression, desaturation into the working gamut). The CPU's decode
// tables clamp the signal to 0..1; a log curve is one of those tables (`lut_lookup`).
fn managed(rgb: vec3<f32>) -> vec3<f32> {
    let curve = u32(u.q0.y);
    let white = u.q0.w;
    // The CPU clamps inside each decode table: 0..1 for the curves it evaluates with a table of
    // its own, and the log table's own domain (`q7.xy`, -0.1..1.1) for the one sampled here.
    var v = clamp(rgb, vec3(0.0), vec3(1.0));
    if curve == 4u { v = clamp(rgb, vec3(u.q7.x), vec3(u.q7.y)); }
    var c = v;
    if curve == 0u { c = srgb_to_linear(v); }
    if curve == 2u { c = vec3(pq1(v.r), pq1(v.g), pq1(v.b)) * (10000.0 / white); }
    if curve == 3u { c = hlg_inv(v); }
    if curve == 4u { c = vec3(lut_lookup(v.r), lut_lookup(v.g), lut_lookup(v.b)); }
    // HLG OOTF (BT.2100): exponent γ−1 is 0.2 for the 1000-nit reference display,
    // ≈ −0.154 when the OOTF itself lands on the 100-nit SDR display (HlgSdr::Ootf).
    if u.q0.z > 0.0 {
        let ys = max(dot(u.q1.xyz, c), 0.0);
        var g = 0.0;
        if ys > 0.0 { g = u.q0.z * pow(ys, u.q6.x); }
        c = c * g;
    }
    if u.q2.w > 1.5 { c = bt2446a(c, white); }
    if u.q1.w > 0.5 {
        c = vec3(dot(u.q2.xyz, c), dot(u.q3.xyz, c), dot(u.q4.xyz, c));
    }
    if u.q2.w > 0.5 && u.q2.w < 1.5 {
        let m = max(max(c.r, c.g), c.b);
        if m > 0.0 {
            let nits = m * white;
            var k = 1.0;
            if nits >= u.q3.w {
                k = u.q4.w / white / m;
            } else if nits > 1e-6 {
                k = eetf(nits, u.q3.w, u.q4.w) / nits;
            }
            c = c * k;
        }
    }
    if u.q7.w > 0.5 { c = gamut_compress(c); }
    if u.q5.w > 0.5 {
        let mn = min(min(c.r, c.g), c.b);
        if mn < 0.0 {
            let y = dot(u.q5.xyz, c);
            if y <= 0.0 {
                c = vec3(0.0);
            } else {
                c = max(y + (c - y) * (y / (y - mn)), vec3(0.0));
            }
        }
    }
    return c;
}

// One linear premultiplied sample at source position p.
fn sample(p: vec2<f32>) -> vec4<f32> {
    let kind = u32(u.p0.y);
    if kind == 0u {
        // rgba8 sRGB texture: loads are already linear, straight alpha
        let c = load4(tex0, p);
        return vec4(c.rgb * c.a, c.a);
    }
    if kind == 1u {
        return load4(tex0, p);
    }
    let cs = u.p2.z;
    let yc = load4(tex0, p).r * cs;
    let cp = p * u.src.zw / u.src.xy;
    let chroma = load4(tex1, cp);
    let cb = chroma.r * cs;
    var cr = chroma.g * cs;
    if kind == 2u {
        cr = load4(tex2, cp).r * cs;
    }
    let y = (yc - u.p1.x) / u.p1.y;
    let b = (cb - u.p1.z) / u.p1.w;
    let r = (cr - u.p1.z) / u.p1.w;
    let kr = u.p2.x; let kb = u.p2.y; let kg = 1.0 - kr - kb;
    let R = y + 2.0 * (1.0 - kr) * r;
    let B = y + 2.0 * (1.0 - kb) * b;
    let G = (y - kr * R - kb * B) / kg;
    // straight alpha from the alpha plane (full resolution, like luma), premultiplied here
    var a = 1.0;
    if u.p3.y > 0.0 {
        a = clamp(load4(tex3, p).r * u.p3.y, 0.0, 1.0);
    }
    var lin = to_linear(vec3(R, G, B));
    if u.q0.x > 0.5 { lin = managed(vec3(R, G, B)); }
    return vec4(lin * a, a);
}

// The layer's premultiplied linear colour at this pixel, opacity applied.
fn layer_color(sp: vec2<f32>) -> vec4<f32> {
    let n = max(u32(u.p0.z), 1u);
    let fp = u.p2.w;
    var acc = vec4(0.0);
    for (var j = 0u; j < n; j++) {
        for (var i = 0u; i < n; i++) {
            let off = (vec2(f32(i), f32(j)) + 0.5) / f32(n) - 0.5;
            acc += sample(sp + off * fp);
        }
    }
    return acc / f32(n * n) * u.p0.x;
}

// ---- Dissolve: the CPU's 64-bit pixel hash (`blend::hash2`), on 32-bit halves (lo, hi).

// Full 64-bit product of two u32.
fn mul32(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 0xffffu; let a1 = a >> 16u; let b0 = b & 0xffffu; let b1 = b >> 16u;
    let p00 = a0 * b0; let p01 = a0 * b1; let p10 = a1 * b0; let p11 = a1 * b1;
    let mid = (p00 >> 16u) + (p01 & 0xffffu) + (p10 & 0xffffu);
    return vec2((mid << 16u) | (p00 & 0xffffu), p11 + (p01 >> 16u) + (p10 >> 16u) + (mid >> 16u));
}

// Wrapping 64-bit multiply.
fn mul64(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let p = mul32(a.x, b.x);
    return vec2(p.x, p.y + a.x * b.y + a.y * b.x);
}

// 64-bit shift right by 0 < n < 32.
fn shr64(a: vec2<u32>, n: u32) -> vec2<u32> {
    return vec2((a.x >> n) | (a.y << (32u - n)), a.y >> n);
}

fn hash2(x: u32, y: u32) -> f32 {
    var h = mul64(vec2(x, 0u), vec2(0x7F4A7C15u, 0x9E3779B9u)) ^ mul64(vec2(y, 0u), vec2(0x27D4EB4Fu, 0xC2B2AE3Du));
    h = h ^ shr64(h, 31u);
    h = mul64(h, vec2(0x1CE4E5B9u, 0xBF58476Du));
    h = h ^ shr64(h, 29u);
    return f32(h.y >> 8u) / 16777216.0;
}

// Normal and Dissolve (fixed-function premultiplied "over").
@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let c = layer_color(in.sp);
    if u32(u.p3.x) == 1u {
        // Dissolve: keep the pixel with probability alpha, then draw it opaque.
        let sa = c.a;
        if hash2(u32(in.pos.x), u32(in.pos.y)) >= sa {
            discard;
        }
        return vec4(c.rgb / sa, 1.0);
    }
    return c;
}

// ---- the other blend modes: W3C Compositing and Blending formulas on straight, sRGB-encoded
// colour, exactly as `filmcraft_render::blend` (no recursion in WGSL, so helpers are split out).

fn screen(b: f32, s: f32) -> f32 { return b + s - b * s; }

fn color_burn(b: f32, s: f32) -> f32 {
    if b >= 1.0 { return 1.0; }
    if s <= 0.0 { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn color_dodge(b: f32, s: f32) -> f32 {
    if b <= 0.0 { return 0.0; }
    if s >= 1.0 { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}

fn hard_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { return b * 2.0 * s; }
    return screen(b, 2.0 * s - 1.0);
}

fn vivid_light(b: f32, s: f32) -> f32 {
    if s <= 0.5 { return color_burn(b, 2.0 * s); }
    return color_dodge(b, 2.0 * s - 1.0);
}

fn sep(mode: u32, b: f32, s: f32) -> f32 {
    switch mode {
        case 2u: { return min(b, s); }                       // Darken
        case 3u: { return b * s; }                           // Multiply
        case 4u: { return color_burn(b, s); }
        case 5u: { return max(b + s - 1.0, 0.0); }           // Linear Burn
        case 7u: { return max(b, s); }                       // Lighten
        case 8u: { return screen(b, s); }
        case 9u: { return color_dodge(b, s); }
        case 10u: { return min(b + s, 1.0); }                // Linear Dodge (Add)
        case 12u: { return hard_light(s, b); }               // Overlay
        case 13u: {                                          // Soft Light
            if s <= 0.5 { return b - (1.0 - 2.0 * s) * b * (1.0 - b); }
            var d = sqrt(b);
            if b <= 0.25 { d = ((16.0 * b - 12.0) * b + 4.0) * b; }
            return b + (2.0 * s - 1.0) * (d - b);
        }
        case 14u: { return hard_light(b, s); }
        case 15u: { return vivid_light(b, s); }
        case 16u: { return clamp(b + 2.0 * s - 1.0, 0.0, 1.0); } // Linear Light
        case 17u: {                                          // Pin Light
            if s <= 0.5 { return min(b, 2.0 * s); }
            return max(b, 2.0 * s - 1.0);
        }
        case 18u: { return select(0.0, 1.0, vivid_light(b, s) >= 0.5); } // Hard Mix
        case 19u: { return abs(b - s); }                     // Difference
        case 20u: { return b + s - 2.0 * b * s; }            // Exclusion
        case 21u: { return max(b - s, 0.0); }                // Subtract
        case 22u: {                                          // Divide
            if s <= 0.0 { return 1.0; }
            return min(b / s, 1.0);
        }
        default: { return s; }
    }
}

fn lum(c: vec3<f32>) -> f32 { return 0.3 * c.r + 0.59 * c.g + 0.11 * c.b; }

fn clip_color(c: vec3<f32>) -> vec3<f32> {
    let l = lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    var o = c;
    if n < 0.0 { o = l + (o - l) * l / max(l - n, 1e-6); }
    if x > 1.0 { o = l + (o - l) * (1.0 - l) / max(x - l, 1e-6); }
    return o;
}

fn set_lum(c: vec3<f32>, l: f32) -> vec3<f32> { return clip_color(c + (l - lum(c))); }

fn sat(c: vec3<f32>) -> f32 { return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b); }

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if mx - mn <= 1e-6 { return vec3(0.0); }
    return (c - mn) * s / (mx - mn);
}

fn blend_rgb(mode: u32, b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
    switch mode {
        case 23u: { return set_lum(set_sat(s, sat(b)), lum(b)); } // Hue
        case 24u: { return set_lum(set_sat(b, sat(s)), lum(b)); } // Saturation
        case 25u: { return set_lum(s, lum(b)); }                  // Color
        case 26u: { return set_lum(b, lum(s)); }                  // Luminosity
        case 6u: { return select(b, s, lum(s) < lum(b)); }        // Darker Color
        case 11u: { return select(b, s, lum(s) > lum(b)); }       // Lighter Color
        default: { return vec3(sep(mode, b.r, s.r), sep(mode, b.g, s.g), sep(mode, b.b, s.b)); }
    }
}

fn linear_to_srgb(v: vec3<f32>) -> vec3<f32> {
    let hi = 1.055 * pow(max(v, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055;
    return select(hi, v * 12.92, v <= vec3(0.0031308));
}

// Effect sources are axis-aligned integer-decimated working images. Raster-interpolated source
// coordinates can mix adjacent texels at a nominal pixel center, inventing alpha near zero.
// Keep the regular transformed/minified layer path unchanged; only this source draw uses its
// exact working-pixel position and the host's integer decimation.
// The working image may be the source turned clockwise by `u.p3.w` quarter turns (display
// rotation): its pixel is found on the source's decimated grid, as the CPU turns it after decimating.
@fragment
fn fs_fx_source(in: VOut) -> @location(0) vec4<f32> {
    let p = in.pos.xy;
    let size = u.m1.zw;
    var s = p;
    switch u32(u.p3.w) {
        case 1u: { s = vec2(p.y, size.x - p.x); }
        case 2u: { s = size - p; }
        case 3u: { s = vec2(size.y - p.y, p.x); }
        default: {}
    }
    return layer_color(s * u.p3.z);
}

// Blend modes that need the destination: written without fixed-function blending.
@fragment
fn fs_blend(in: VOut) -> @location(0) vec4<f32> {
    let sp = layer_color(in.sp);
    let sa = sp.a;
    if sa <= 0.0 {
        discard;
    }
    let d = textureLoad(backdrop, vec2<i32>(in.pos.xy), 0);
    let da = d.a;
    if da <= 0.0 {
        return sp + d * (1.0 - sa);
    }
    let cs = linear_to_srgb(sp.rgb / sa);
    let cb = linear_to_srgb(d.rgb / da);
    let mixed = srgb_to_linear(clamp(blend_rgb(u32(u.p3.x), cb, cs), vec3(0.0), vec3(1.0)));
    return vec4(sp.rgb * (1.0 - da) + d.rgb * (1.0 - sa) + sa * da * mixed, sa + da - sa * da);
}

// ---- final pass: accumulator (linear premul) over black → sRGB target

@group(0) @binding(0) var accum: texture_2d<f32>;

// The resolve pass's display transform (`filmcraft_color::OutputTransform`, #965): the sequence's
// working linear → monitor. Same stages as `OutputTransform::apply`, in the same order: tone
// mapping (from an HDR working space), the working → target gamut matrix, then desaturation
// into the target gamut. `a.x` is 0 for a plain sequence (the accumulator is already monitor
// space) and the sRGB encode below is the whole transform.
struct O {
    a: vec4<f32>,   // on, target curve (0 sdr), tone mapping (0 off, 1 BT.2390, 2 BT.2446 A, 3 HLG display), matrix on
    b: vec4<f32>,   // desaturation on, tone source peak cd/m² (HLG: scale), target peak cd/m² (HLG: exponent), reference white cd/m²
    m0: vec4<f32>,  // matrix row 0, desaturation luma weight 0
    m1: vec4<f32>,  // matrix row 1, desaturation luma weight 1
    m2: vec4<f32>,  // matrix row 2, desaturation luma weight 2
};

@group(0) @binding(1) var<uniform> disp: O;

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

// Working linear → monitor linear.
fn display(rgb: vec3<f32>) -> vec3<f32> {
    if disp.a.x < 0.5 { return rgb; }
    var c = rgb;
    if disp.a.z > 2.5 {
        // `hlg_display_to_sdr`: the reference display's inverse OOTF, then the SDR display's OOTF
        let l = c * disp.b.y;
        let y = dot(vec3(0.2627, 0.6780, 0.0593), l);
        if y > 0.0 { c = l * pow(y, disp.b.z); } else { c = vec3(0.0); }
    } else if disp.a.z > 1.5 {
        c = bt2446a(c, disp.b.w);
    } else if disp.a.z > 0.5 {
        // `ToneMap::apply`: one scale from max(R,G,B), the EETF sampled in the PQ domain
        let m = max(max(c.r, c.g), c.b);
        if m > 0.0 {
            let nits = m * disp.b.w;
            var k = 1.0;
            if nits >= disp.b.y {
                // above the source peak: clip to the target peak
                k = disp.b.z / disp.b.w / m;
            } else if nits > 1e-6 {
                k = eetf(nits, disp.b.y, disp.b.z) / nits;
            }
            c = c * k;
        }
    }
    if disp.a.w > 0.5 { c = vec3(dot(disp.m0.xyz, c), dot(disp.m1.xyz, c), dot(disp.m2.xyz, c)); }
    if disp.b.x > 0.5 {
        // `desaturate_into_gamut`: out-of-gamut colours towards their luminance, in-gamut exactly
        let mn = min(min(c.r, c.g), c.b);
        if mn < 0.0 {
            let y = dot(vec3(disp.m0.w, disp.m1.w, disp.m2.w), c);
            if y <= 0.0 {
                c = vec3(0.0);
            } else {
                c = max(y + (c - y) * (y / (y - mn)), vec3(0.0));
            }
        }
    }
    return c;
}

@fragment
fn fs_full(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = textureLoad(accum, vec2<i32>(pos.xy), 0);
    // `Image::map_rgb`: the transform takes straight colour, as tone mapping is not linear
    var rgb = p.rgb;
    if disp.a.x > 0.5 && p.a > 1e-6 { rgb = display(p.rgb / p.a) * p.a; }
    let c = clamp(rgb, vec3(0.0), vec3(1.0));
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
    return vec4(select(hi, lo, c <= vec3(0.0031308)), 1.0);
}
