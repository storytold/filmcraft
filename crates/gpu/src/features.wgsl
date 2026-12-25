// Shi–Tomasi corners of the stabilizer analysis on the GPU (stage A of the plan, §11.2; batched
// over a block of pairs since stage C, §7.19): the structure-tensor response of `track::features`
// over the mask's bounding box, its maximum, and the 3×3 non-maximum suppression into a compact
// candidate list. The CPU sorts the candidates and picks the points (`track::pick_features`), so
// the result follows the CPU reference.
//
// One submission serves every pair of the block: the frames sit in the block's frame buffer
// (`src`, binding 1, level 0 of each frame), and the table (`src2`, binding 2) gives each pair its
// source offset, response offset, candidate offset and state slot. Grid: dispatch
// `(ceil(bw·bh/128), pairs)`: `gid.x` is the thread within the pair, `gid.y` the pair.
//
// Passes, one dispatch each (`u.dims.z`):
//   OP_TENSOR (1): resp[resp_off + i] = λmin of the 7×7 gradient tensor at the pixel (0 outside the
//                  mask: inside the polygon `pts` and at least 3 px from its edge), and the pair's
//                  maximum into state[2·pair] as the bits of the non-negative f32 (atomicMax on
//                  the bits keeps the order).
//   OP_NMS    (2): cells above 1 % of the pair's maximum, not strictly beaten by any of their
//                  eight neighbours and not on the bounding box border are appended to the pair's
//                  part of `cand` as four f32 words (value, x, y, 0); state[2·pair + 1] counts
//                  them (atomicAdd).

struct U {
    dims: vec4<u32>, // frame width, frame height, op, candidate capacity per pair
    p0: vec4<f32>,   // bbox origin x, y (pixels), bbox width, bbox height
    p1: vec4<f32>,   // polygon vertex count, total thread count of a pair, pair count, -
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> src: array<f32>;
@group(0) @binding(2) var<storage, read> tab: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> src3: array<f32>;
@group(0) @binding(4) var<storage, read> pts: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read_write> out: array<f32>;
@group(0) @binding(6) var<storage, read_write> cand: array<f32>;
@group(0) @binding(7) var<storage, read_write> state: array<atomic<u32>>;

const OP_TENSOR: u32 = 1u;
const OP_NMS: u32 = 2u;

// Radius of the structure-tensor window (7×7), and the distance from the mask edge below which
// a pixel is not considered (track.rs: `r = 3`).
const TENSOR_R: i32 = 3;
const MASK_R: f32 = 3.0;

// `Gray::at` of track.rs: clamped, on the frame at `base`.
fn frame_at(base: u32, x: i32, y: i32) -> f32 {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    return src[base + u32(clamp(y, 0, h - 1)) * u.dims.x + u32(clamp(x, 0, w - 1))];
}

// `Gray::grad`: central difference.
fn grad_at(base: u32, x: i32, y: i32) -> vec2<f32> {
    return vec2<f32>((frame_at(base, x + 1, y) - frame_at(base, x - 1, y)) * 0.5, (frame_at(base, x, y + 1) - frame_at(base, x, y - 1)) * 0.5);
}

// `point_in` of track.rs: winding number.
fn point_in_poly(px: f32, py: f32, n: u32) -> bool {
    var winding: i32 = 0;
    for (var i = 0u; i < n; i = i + 1u) {
        let a = pts[i];
        let b = pts[(i + 1u) % n];
        if (((a.y <= py) != (b.y <= py)) && (a.x + (b.x - a.x) * (py - a.y) / (b.y - a.y) < px)) {
            winding = winding + select(-1, 1, b.y > a.y);
        }
    }
    return winding != 0;
}

// `dist_to_poly` of track.rs.
fn dist_to_poly(px: f32, py: f32, n: u32) -> f32 {
    var best = 3.4e38;
    for (var i = 0u; i < n; i = i + 1u) {
        let a = pts[i];
        let b = pts[(i + 1u) % n];
        let d = b - a;
        let l2 = d.x * d.x + d.y * d.y;
        var t = 0.0;
        if (l2 > 0.0) {
            t = clamp(((px - a.x) * d.x + (py - a.y) * d.y) / l2, 0.0, 1.0);
        }
        let ex = px - (a.x + d.x * t);
        let ey = py - (a.y + d.y * t);
        best = min(best, sqrt(ex * ex + ey * ey));
    }
    return best;
}

// The structure-tensor response of `features` at pixel (x, y) of the frame at `base`.
fn response_at(base: u32, x: i32, y: i32) -> f32 {
    let px = f32(x);
    let py = f32(y);
    let n = u32(u.p1.x);
    if (!point_in_poly(px, py, n) || dist_to_poly(px, py, n) < MASK_R) {
        return 0.0;
    }
    var a = 0.0;
    var b = 0.0;
    var c = 0.0;
    for (var dy = -TENSOR_R; dy <= TENSOR_R; dy = dy + 1) {
        for (var dx = -TENSOR_R; dx <= TENSOR_R; dx = dx + 1) {
            let g = grad_at(base, x + dx, y + dy);
            a = a + g.x * g.x;
            b = b + g.x * g.y;
            c = c + g.y * g.y;
        }
    }
    let tr = (a + c) * 0.5;
    return tr - sqrt((a - c) * (a - c) * 0.25 + b * b);
}

@compute @workgroup_size(128, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let bw = u32(u.p0.z);
    let bh = u32(u.p0.w);
    let per = bw * bh;
    // the grid is `x` = thread within the pair (dispatch x = ceil(per/128) workgroups), `y` = pair:
    // one dimension would exceed the 65535 workgroup limit of a dispatch on a 6K analysis grid
    let pair = gid.y;
    let i = gid.x;
    if (pair >= u32(u.p1.z) || i >= per) {
        return;
    }
    let x0 = i32(u.p0.x);
    let y0 = i32(u.p0.y);
    let xx = i32(i % bw);
    let yy = i32(i / bw);
    let P = tab[pair];
    let src_off = bitcast<u32>(P.x);
    let resp_off = bitcast<u32>(P.y);
    let cand_off = bitcast<u32>(P.z);
    let s0 = 4u * pair;
    if (u.dims.z == OP_TENSOR) {
        let v = response_at(src_off, x0 + xx, y0 + yy);
        out[resp_off + i] = v;
        if (v > 0.0) {
            atomicMax(&state[s0], bitcast<u32>(v));
        }
        return;
    }
    // OP_NMS: the pair's maximum is in state[2·pair], the candidates go to its part of `cand`.
    let best = bitcast<f32>(atomicLoad(&state[s0]));
    if (best <= 1e-9) {
        return;
    }
    let thr = best * 0.01;
    let v = out[resp_off + i];
    if (v < thr) {
        return;
    }
    if (xx <= 0 || yy <= 0 || xx >= i32(bw) - 1 || yy >= i32(bh) - 1) {
        return;
    }
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            if (out[resp_off + u32(yy + dy) * bw + u32(xx + dx)] > v) {
                return;
            }
        }
    }
    let k = atomicAdd(&state[s0 + 1u], 1u);
    if (k < u.dims.w) {
        cand[cand_off + 4u * k + 0u] = v;
        cand[cand_off + 4u * k + 1u] = f32(x0 + xx);
        cand[cand_off + 4u * k + 2u] = f32(y0 + yy);
        cand[cand_off + 4u * k + 3u] = 0.0;
    }
}
