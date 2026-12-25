// Pyramid levels of the analysis frames on the GPU: `Gray::down` of `track.rs` as two ops, the
// 5-tap binomial horizontally into a scratch frame (`OP_H`) and then vertically with every
// second sample (`OP_VSUB`), so a level is built from the uploaded base frame inside the block
// instead of being computed and uploaded on the CPU (the plan's stage C, §11.2: a frame goes up
// once, its 6.5 MB base, and the pyramid lives on the GPU next to it).
//
// Buffers: src (binding 1) — the frame buffer (or the scratch frame), out (binding 5) — where
// the pass writes. Integer offsets ride in the uniform as f32 bit patterns (a frame's area in
// the block buffer can exceed what an f32 holds exactly).

struct U {
    dims: vec4<u32>, // source width, source height, op (1 = OP_H, 2 = OP_VSUB), destination width
    p0: vec4<f32>, // source offset in f32 words (bits), destination height, 0, 0
    p1: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> src: array<f32>;
@group(0) @binding(5) var<storage, read_write> out: array<f32>;

const K: array<f32, 5> = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);

@compute @workgroup_size(128, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let sw = i32(u.dims.x);
    let sh = i32(u.dims.y);
    let op = u.dims.z;
    let dw = i32(u.dims.w);
    let dh = i32(u.p0.y);
    let soff = bitcast<u32>(u.p0.x);
    let x = i32(gid.x % u.dims.w);
    let y = i32(gid.x / u.dims.w);
    if (y >= dh || sw <= 0 || sh <= 0) {
        return;
    }
    var s = 0.0;
    if (op == 1u) {
        // horizontal: same size out, clamped x (Gray::at)
        let cx = clamp(x, 0, sw - 1);
        for (var i = 0; i < 5; i = i + 1) {
            s = s + K[i] * src[soff + u32(y * sw + clamp(cx + i - 2, 0, sw - 1))];
        }
    } else {
        // vertical of the horizontal pass, taken at even columns and rows (2x, 2y)
        let cx = clamp(2 * x, 0, sw - 1);
        for (var i = 0; i < 5; i = i + 1) {
            s = s + K[i] * src[soff + u32(clamp(2 * y + i - 2, 0, sh - 1) * sw + cx)];
        }
    }
    out[u32(y * dw + x)] = s;
}
