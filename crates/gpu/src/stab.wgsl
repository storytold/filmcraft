// GPU stages of the Warp Stabilizer analysis: the analysis-frame prefilter (`smooth_gray` of
// `filmcraft_render::vfx`) and the ECC-like refinement of a step (`refine_similarity` of
// `filmcraft_render::track`). The CPU functions are the reference: the passes below mirror them
// step by step, one op per dispatch (`u.dims.z`).
//
// Refinement runs its whole Gauss–Newton loop on the GPU, for a whole block of pairs at once
// (stage C, §7.18–7.19 of the plan): OP_REFINE accumulates the 21 partial sums per workgroup
// over `pairs × groups` workgroups, OP_SOLVE (one workgroup per pair, one thread working) sums
// the partials, solves the 4×4 system and updates the pair's state. Frames A and B of a pair sit
// in the block's frame buffer at offsets from the pair table bound as `out` (binding 5, unused
// by these ops). State per pair, 16 words:
//   0 tx, 1 ty, 2 angle, 3 ln scale, 4 status (0 = running, 1 = converged, 2 = failed → the
//   caller falls back to the CPU result), 5–8 the initial ax, ay, angle, ln scale (the guards of
//   `refine_similarity` are checked against them).

struct U {
    dims: vec4<u32>, // width, height, op, refine point count
    p0: vec4<f32>,   // box: (radius, -, -, -); refine/solve: (centre x, centre y, groups per pair, pair count)
    p1: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> src: array<f32>;
@group(0) @binding(2) var<storage, read> src2: array<f32>;
@group(0) @binding(3) var<storage, read> src3: array<f32>;
@group(0) @binding(4) var<storage, read> pts: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read_write> out: array<f32>;
@group(0) @binding(6) var<storage, read_write> partials: array<f32>;
@group(0) @binding(7) var<storage, read_write> state: array<f32>;

const OP_BINOM_H: u32 = 1u;
const OP_BINOM_V: u32 = 2u;
const OP_BOX_H: u32 = 3u;
const OP_BOX_V: u32 = 4u;
const OP_BOX_H_SQ: u32 = 5u;
const OP_COMBINE: u32 = 6u;
const OP_REFINE: u32 = 7u;
const OP_SOLVE: u32 = 8u;
/// Luma and the sRGB curve of `gray_of` (track.rs / temporal.rs): the analysis frame arrives as
/// RGBA f32, the prefilter wants the gray (D2, §7.21 of the plan).
const OP_LUMA: u32 = 9u;

const WG: u32 = 128u;
// Refinement: partial-sum slots per workgroup — gradient (4), normal equations (16, row-major),
// point count (1).
const ACC: u32 = 21u;
/// Words of one pair's refinement state (see the header).
const RSTATE: u32 = 16u;
// Cauchy scale of the luma residual, as in track.rs.
const REFINE_C: f32 = 0.06;

const K1: f32 = 1.0 / 16.0;
const K4: f32 = 4.0 / 16.0;
const K6: f32 = 6.0 / 16.0;
const GAIN: f32 = 45.0 / 255.0;
const EPS: f32 = 6.0 / 255.0;
const OFFSET: f32 = 128.0 / 255.0;

// One row of 21 accumulators per lane; with WG = 128 that is 10.75 KB of workgroup memory (the
// default limit is 16 KB).
var<workgroup> red: array<f32, 2688>;

// `Gray::at` of track.rs: clamped.
fn at_src(x: i32, y: i32) -> f32 {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    return src[u32(clamp(y, 0, h - 1)) * u.dims.x + u32(clamp(x, 0, w - 1))];
}

// Horizontal / vertical 5-tap binomial low-pass (replicated borders).
fn binom_h_at(x: i32, y: i32) -> f32 {
    return K1 * at_src(x - 2, y) + K4 * at_src(x - 1, y) + K6 * at_src(x, y) + K4 * at_src(x + 1, y) + K1 * at_src(x + 2, y);
}

fn binom_v_at(x: i32, y: i32) -> f32 {
    return K1 * at_src(x, y - 2) + K4 * at_src(x, y - 1) + K6 * at_src(x, y) + K4 * at_src(x, y + 1) + K1 * at_src(x, y + 2);
}

// Box mean along x over 2r+1 samples (replicated borders), optionally of the squares.
fn box_h_at(x: i32, y: i32, r: i32, square: bool) -> f32 {
    var s = 0.0;
    for (var k = -r; k <= r; k = k + 1) {
        let v = at_src(x + k, y);
        s = s + select(v, v * v, square);
    }
    return s / f32(2 * r + 1);
}

fn box_v_at(x: i32, y: i32, r: i32) -> f32 {
    var s = 0.0;
    for (var k = -r; k <= r; k = k + 1) {
        s = s + at_src(x, y + k);
    }
    return s / f32(2 * r + 1);
}

// ---- refinement: the frames of the block in `src`, a pair's frames at its `rtab` bases

fn b_at(base: u32, x: i32, y: i32) -> f32 {
    let w = i32(u.dims.x);
    let h = i32(u.dims.y);
    return src[base + u32(clamp(y, 0, h - 1)) * u.dims.x + u32(clamp(x, 0, w - 1))];
}

// `Gray::sample`: bilinear at continuous coordinates (pixel centres at integers), clamped.
fn b_sample(base: u32, x: f32, y: f32) -> f32 {
    let xf = floor(x);
    let yf = floor(y);
    let fx = x - xf;
    let fy = y - yf;
    let x0 = i32(xf);
    let y0 = i32(yf);
    let a = b_at(base, x0, y0);
    let b = b_at(base, x0 + 1, y0);
    let c = b_at(base, x0, y0 + 1);
    let d = b_at(base, x0 + 1, y0 + 1);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    return top + (bot - top) * fy;
}

// One point of the grid: Gauss–Newton row for (tx, ty, angle, ln scale) with a Cauchy weight on
// the luma residual, accumulated into `acc`; the workgroup sums `acc` into `partials`.
// `gid` is the thread's global (1-D) invocation index, `lid` its index in the workgroup.
fn refine_block(gid: u32, lid: u32) {
    let npts = u.dims.w;
    let gpp = u32(u.p0.z);
    if (gpp == 0u || gid >= gpp * WG * u32(u.p0.w)) {
        return;
    }
    let pair = gid / (gpp * WG);
    let i = gid % (gpp * WG);
    let group = i / WG;
    let sb = pair * RSTATE;
    if (state[sb + 4u] != 0.0) {
        return;
    }
    // `out` (binding 5, unused by the refinement ops) carries the pair table here
    let abase = bitcast<u32>(out[4u * pair]);
    let bbase = bitcast<u32>(out[4u * pair + 1u]);
    // Scalars, not `array<f32, 21>` with dynamic indices: a dynamically indexed private array
    // lives in local memory (scratch) and every accumulation pays for it; the normal equations
    // are symmetric, so ten products plus four gradient terms cover them.
    var g0 = 0.0;
    var g1 = 0.0;
    var g2 = 0.0;
    var g3 = 0.0;
    var h00 = 0.0;
    var h01 = 0.0;
    var h02 = 0.0;
    var h03 = 0.0;
    var h11 = 0.0;
    var h12 = 0.0;
    var h13 = 0.0;
    var h22 = 0.0;
    var h23 = 0.0;
    var h33 = 0.0;
    var cnt = 0.0;
    if (i < npts) {
        let w = i32(u.dims.x);
        let h = i32(u.dims.y);
        let pt = pts[i];
        let px = i32(pt.x);
        let py = i32(pt.y);
        let av = src[abase + u32(py) * u.dims.x + u32(px)];
        let cx = u.p0.x;
        let cy = u.p0.y;
        let tx = state[sb + 0u];
        let ty = state[sb + 1u];
        let th = state[sb + 2u];
        let phi = state[sb + 3u];
        let s = exp(phi);
        let sn = sin(th);
        let cs = cos(th);
        let ra = s * cs;
        let rb = s * sn;
        let ux = pt.x - cx;
        let uy = pt.y - cy;
        let vx = ra * ux - rb * uy;
        let vy = rb * ux + ra * uy;
        let qx = cx + vx + tx;
        let qy = cy + vy + ty;
        if (qx >= 2.0 && qy >= 2.0 && qx <= f32(w - 3) && qy <= f32(h - 3)) {
            let r = b_sample(bbase, qx, qy) - av;
            let j0 = 0.5 * (b_sample(bbase, qx + 1.0, qy) - b_sample(bbase, qx - 1.0, qy));
            let j1 = 0.5 * (b_sample(bbase, qx, qy + 1.0) - b_sample(bbase, qx, qy - 1.0));
            let j2 = -j0 * vy + j1 * vx;
            let j3 = j0 * vx + j1 * vy;
            let ur = r / REFINE_C;
            let wt = 1.0 / (1.0 + ur * ur);
            let wr = wt * r;
            g0 = g0 + wr * j0;
            g1 = g1 + wr * j1;
            g2 = g2 + wr * j2;
            g3 = g3 + wr * j3;
            h00 = h00 + wt * j0 * j0;
            h01 = h01 + wt * j0 * j1;
            h02 = h02 + wt * j0 * j2;
            h03 = h03 + wt * j0 * j3;
            h11 = h11 + wt * j1 * j1;
            h12 = h12 + wt * j1 * j2;
            h13 = h13 + wt * j1 * j3;
            h22 = h22 + wt * j2 * j2;
            h23 = h23 + wt * j2 * j3;
            h33 = h33 + wt * j3 * j3;
            cnt = cnt + 1.0;
        }
    }
    // Workgroup sum: every lane drops its 21 accumulators into workgroup memory, then lane k
    // (k < 21) sums column k across the 128 lanes — one barrier, no tree.
    let base = lid * ACC;
    red[base + 0u] = g0;
    red[base + 1u] = g1;
    red[base + 2u] = g2;
    red[base + 3u] = g3;
    red[base + 4u] = h00;
    red[base + 5u] = h01;
    red[base + 6u] = h02;
    red[base + 7u] = h03;
    red[base + 8u] = h01;
    red[base + 9u] = h11;
    red[base + 10u] = h12;
    red[base + 11u] = h13;
    red[base + 12u] = h02;
    red[base + 13u] = h12;
    red[base + 14u] = h22;
    red[base + 15u] = h23;
    red[base + 16u] = h03;
    red[base + 17u] = h13;
    red[base + 18u] = h23;
    red[base + 19u] = h33;
    red[base + 20u] = cnt;
    workgroupBarrier();
    if (lid < ACC) {
        var s = 0.0;
        for (var i2 = 0u; i2 < WG; i2 = i2 + 1u) {
            s = s + red[i2 * ACC + lid];
        }
        partials[(pair * gpp + group) * ACC + lid] = s;
    }
}

// Solve one Gauss–Newton step on a single thread: sum the workgroup partials, solve the 4×4
// normal equations (columns scaled to unit diagonal first, so the f32 elimination holds the
// range of the four parameters: translations in pixels, angle and ln scale), apply the guards of
// `refine_similarity` and write the new state. Status 1 stops the loop, 2 tells the caller to
// keep the CPU result.
fn solve_block(gid: u32, lid: u32) {
    if (lid != 0u) {
        return;
    }
    let pair = gid / WG;
    if (pair >= u32(u.p0.w)) {
        return;
    }
    let sb = pair * RSTATE;
    if (state[sb + 4u] != 0.0) {
        return;
    }
    let ng = u32(u.p0.z);
    var hm: array<f32, 16>;
    var gv: array<f32, 4>;
    var used = 0.0;
    for (var g = 0u; g < ng; g = g + 1u) {
        let base = (pair * ng + g) * ACC;
        for (var k = 0u; k < 4u; k = k + 1u) {
            gv[k] = gv[k] + partials[base + k];
        }
        for (var k = 0u; k < 16u; k = k + 1u) {
            hm[k] = hm[k] + partials[base + 4u + k];
        }
        used = used + partials[base + 20u];
    }
    if (used < 100.0) {
        state[sb + 4u] = 2.0;
        return;
    }
    var sc: array<f32, 4>;
    for (var i = 0u; i < 4u; i = i + 1u) {
        sc[i] = sqrt(max(hm[i * 4u + i], 1e-30));
    }
    var m: array<f32, 16>;
    for (var i = 0u; i < 4u; i = i + 1u) {
        for (var j = 0u; j < 4u; j = j + 1u) {
            m[i * 4u + j] = hm[i * 4u + j] / (sc[i] * sc[j]);
        }
    }
    var x: array<f32, 4>;
    for (var i = 0u; i < 4u; i = i + 1u) {
        x[i] = -gv[i] / sc[i];
    }
    for (var c = 0u; c < 4u; c = c + 1u) {
        var piv = c;
        var best = abs(m[c * 4u + c]);
        for (var r = c + 1u; r < 4u; r = r + 1u) {
            let v = abs(m[r * 4u + c]);
            if (v > best) {
                best = v;
                piv = r;
            }
        }
        if (best < 1e-9) {
            state[sb + 4u] = 2.0;
            return;
        }
        if (piv != c) {
            for (var k = 0u; k < 4u; k = k + 1u) {
                let t = m[c * 4u + k];
                m[c * 4u + k] = m[piv * 4u + k];
                m[piv * 4u + k] = t;
            }
            let t = x[c];
            x[c] = x[piv];
            x[piv] = t;
        }
        let diag = m[c * 4u + c];
        for (var r = c + 1u; r < 4u; r = r + 1u) {
            let f = m[r * 4u + c] / diag;
            for (var k = c; k < 4u; k = k + 1u) {
                m[r * 4u + k] = m[r * 4u + k] - f * m[c * 4u + k];
            }
            x[r] = x[r] - f * x[c];
        }
    }
    // Back substitution on the scaled system gives y = sc * d; unscale only when storing d.
    var y: array<f32, 4>;
    for (var ii = 0u; ii < 4u; ii = ii + 1u) {
        let i = 3u - ii;
        var s = x[i];
        for (var k = i + 1u; k < 4u; k = k + 1u) {
            s = s - m[i * 4u + k] * y[k];
        }
        y[i] = s / m[i * 4u + i];
    }
    var d: array<f32, 4>;
    for (var i = 0u; i < 4u; i = i + 1u) {
        d[i] = y[i] / sc[i];
    }
    let tx = state[sb + 0u] + d[0];
    let ty = state[sb + 1u] + d[1];
    let th = state[sb + 2u] + d[2];
    let ph = state[sb + 3u] + d[3];
    if (tx != tx || ty != ty || th != th || ph != ph) {
        state[sb + 4u] = 2.0;
        return;
    }
    if (abs(th - state[sb + 7u]) > 0.03 || abs(ph - state[sb + 8u]) > 0.02) {
        state[sb + 4u] = 2.0;
        return;
    }
    let dx = tx - state[sb + 5u];
    let dy = ty - state[sb + 6u];
    if (sqrt(dx * dx + dy * dy) > 6.0) {
        state[sb + 4u] = 2.0;
        return;
    }
    state[sb + 0u] = tx;
    state[sb + 1u] = ty;
    state[sb + 2u] = th;
    state[sb + 3u] = ph;
    if (abs(d[0]) + abs(d[1]) < 1e-4 && abs(d[2]) < 1e-6 && abs(d[3]) < 1e-6) {
        state[sb + 4u] = 1.0;
    }
}

@compute @workgroup_size(128, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(local_invocation_id) lid3: vec3<u32>) {
    // (`local_invocation_index` is not used: on Intel's Vulkan driver it reads 0 in every thread;
    // `local_invocation_id.x` is what works — `workgroup_size` is 1-D, so the two are the same).
    let lid = lid3.x;
    let op = u.dims.z;
    if (op == OP_REFINE) {
        refine_block(gid.x, lid);
        return;
    }
    if (op == OP_SOLVE) {
        solve_block(gid.x, lid);
        return;
    }
    let n = u.dims.x * u.dims.y;
    let i = gid.x;
    if (i >= n) {
        return;
    }
    let x = i32(i % u.dims.x);
    let y = i32(i / u.dims.x);
    switch (op) {
        case OP_BINOM_H: {
            out[i] = binom_h_at(x, y);
        }
        case OP_BINOM_V: {
            out[i] = binom_v_at(x, y);
        }
        case OP_BOX_H: {
            out[i] = box_h_at(x, y, i32(u.p0.x), false);
        }
        case OP_BOX_H_SQ: {
            out[i] = box_h_at(x, y, i32(u.p0.x), true);
        }
        case OP_BOX_V: {
            out[i] = box_v_at(x, y, i32(u.p0.x));
        }
        case OP_COMBINE: {
            let bl = src[i];
            let m = src2[i];
            let m2 = src3[i];
            let variance = max(m2 - m * m, 0.0);
            out[i] = clamp(OFFSET + GAIN * (bl - m) / (sqrt(variance) + EPS), 0.0, 1.0);
        }
        case OP_LUMA: {
            // `gray_of`: Rec.709 luma weights, clamped, then the sRGB transfer of the linear value
            let r = src[4u * i];
            let g = src[4u * i + 1u];
            let b = src[4u * i + 2u];
            let l = clamp(0.2126 * r + 0.7152 * g + 0.0722 * b, 0.0, 1.0);
            out[i] = select(1.055 * pow(l, 1.0 / 2.4) - 0.055, l * 12.92, l <= 0.0031308);
        }
        default: {}
    }
}
