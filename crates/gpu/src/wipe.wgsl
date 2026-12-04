// A straight wipe (Linear Wipe, Soft Wipe) as the CPU's `field_wipe` runs it: at each pixel
// centre the signed distance d = x·dir.x + y·dir.y − thr picks A, the border colour or B through
// two smoothsteps of half-width `soft`; A and B are read at the pixel, as the CPU reads them.
struct Params {
    // w, h, progress, soft
    image: vec4<f32>,
    // dir.x, dir.y, thr, border
    field: vec4<f32>,
    border_color: vec4<f32>,
}
@group(0) @binding(0) var a: texture_2d<f32>;
@group(0) @binding(1) var b: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array<vec2<f32>, 3>(vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0));
    return vec4(p[i],0.0,1.0);
}

// The CPU's smoothstep: a step when the edges meet (WGSL leaves that case undefined).
fn step_smooth(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        if x < e0 { return 0.0; }
        return 1.0;
    }
    let t = clamp((x-e0)/(e1-e0),0.0,1.0);
    return t*t*(3.0-2.0*t);
}

@fragment
fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let px = vec2<i32>(at.xy);
    let va = textureLoad(a,px,0);
    let vb = textureLoad(b,px,0);
    let p = params.image.z;
    if p <= 0.0 { return va; }
    if p >= 1.0 { return vb; }
    let s = params.image.w;
    let border = params.field.w;
    let d = at.x*params.field.x + at.y*params.field.y - params.field.z;
    let kb = 1.0 - step_smooth(-s,s,d);
    var ko = kb;
    if border > 0.0 { ko = 1.0 - step_smooth(border-s,border+s,d); }
    ko = max(ko,kb);
    return va*(1.0-ko) + params.border_color*(ko-kb) + vb*kb;
}
