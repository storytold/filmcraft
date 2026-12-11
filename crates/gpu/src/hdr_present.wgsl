// FilmCraft HDR monitor presenter: samples a linear premultiplied Rgba16Float frame,
// applies an optional 3x3 working->scRGB gamut matrix and smooth highlight roll-off
// matching `filmcraft_color::roll_off_hdr`, and draws into an HDR render target
// (e.g. egui's Rgba16Float offscreen surface).
//
// Uses only Shader Model 5.0 / WGSL core constructs so it compiles cleanly on
// Windows DX12 FXC, DX12 DXC, Vulkan, Metal, and WebGPU.

struct Params {
    // Rows 0..2 of the 3x3 gamut matrix in `.xyz`; `m0.w` carries display headroom
    // (<= 0.0 disables highlight roll-off; >= 1.0 rolls off above the knee).
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    // Unclipped target rectangle in physical target pixels: [min_x, min_y, width, height].
    rect: vec4<f32>,
    // `flags.x != 0u` composites over black with output alpha = 1.0 (required for
    // Windows DX12 DirectComposition PreMultiplied swapchains); `0u` preserves
    // premultiplied alpha for the transparency grid overlay.
    // `flags.y != 0u` applies SDR per-channel clipping (`clamp(c, 0.0, 1.0)`) instead
    // of HDR hue-preserving highlight roll-off (`roll_off_hdr`).
    flags: vec4<u32>,
};

@group(0) @binding(0) var source_tex: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
@group(0) @binding(2) var<uniform> params: Params;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vi & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn sanitize_channel(v: f32) -> f32 {
    let bits = bitcast<u32>(v);
    if (bits & 0x7f800000u) == 0x7f800000u {
        return 0.0;
    }
    if abs(v) > 65504.0 {
        return 0.0;
    }
    return v;
}

fn roll_off_hdr(c: vec3<f32>, headroom: f32) -> vec3<f32> {
    if headroom <= 0.0 {
        return c;
    }
    let m = max(max(c.r, c.g), c.b);
    if m <= 0.0 {
        return c;
    }
    let k = min(max(headroom * 0.8, 1.0), headroom);
    if m <= k {
        return c;
    }
    var m_out = headroom;
    if headroom > k {
        let t = (m - k) / (headroom - k);
        m_out = k + (headroom - k) * (t / (1.0 + t));
    }
    return c * (m_out / m);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = (pos.xy - params.rect.xy) / max(params.rect.zw, vec2<f32>(1.0));
    let sampled = textureSampleLevel(source_tex, source_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    var c = vec3<f32>(
        sanitize_channel(sampled.r),
        sanitize_channel(sampled.g),
        sanitize_channel(sampled.b),
    );
    let a = clamp(sanitize_channel(sampled.a), 0.0, 1.0);
    c = vec3<f32>(
        dot(params.m0.xyz, c),
        dot(params.m1.xyz, c),
        dot(params.m2.xyz, c),
    );
    if params.flags.y != 0u {
        c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        c = roll_off_hdr(c, params.m0.w);
    }
    if params.flags.x != 0u {
        return vec4<f32>(c, 1.0);
    }
    return vec4<f32>(c, a);
}
