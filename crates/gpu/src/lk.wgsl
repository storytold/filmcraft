// Pyramidal Lucas–Kanade of the stabilizer analysis on the GPU (stages B and C of the plan,
// §11.2): `track::lk` for a block of pairs at once, every feature forward and backward, with the
// forward–backward check of `track::track_pairs_cpu`. One workgroup per feature: the 15×15 window
// (225 lanes of the 256 in the group) is the parallel unit; the template and its gradients stay
// in workgroup memory for the iterations, the shifts `d` and `v` live in workgroup variables
// updated by lane 0.
//
// One submission runs the whole block: the pyramids of the block's distinct frames sit in one
// buffer (`pa`, built on the GPU by `pyr.wgsl` from the uploaded base levels), the pairs are
// described by a table (`tab`), and the grid is `pairs × pts_stride` workgroups: workgroup `w`
// serves pair `w / stride`, feature `w % stride` (slots past the pair's count return at once).
// That is what removes the per-pair transfer of stage B: 17.4 MB of two packed pyramids per
// pair against one upload of 6.5 MB per distinct frame (§7.17 of the plan).
//
// WGSL requires every workgroupBarrier in uniform control flow, so no loop breaks on a value
// read from workgroup memory: the 30 iterations are always dispatched and lane 0 latches
// convergence (the CPU loop breaks once ex² + ey² < 1e-6; here later iterations leave `v`
// untouched, which is the same result). The backward pass is always run too — its result is only
// used when the forward pass was valid.
//
// Buffers:
//   pa  (binding 1) — all frames' pyramids, each frame at its own base offset (f32 words)
//   tab (binding 3) — vec4<f32> entries of u32 bit patterns: [0..levels) level table
//                     (offset within a frame, width, height, 0), then one entry per pair
//                     (frame A base, frame B base, points base, feature count)
//   pts (binding 4) — vec2<f32> per feature, pair `p` at p·stride
//   out (binding 5) — four f32 per feature slot: (q.x, q.y, forward–backward error, valid 1/0)

struct U {
    dims: vec4<u32>, // frame width, frame height, points stride, pyramid level count
    p0: vec4<f32>, // pair count (bits), 0, 0, 0
    p1: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read> pa: array<f32>;
@group(0) @binding(2) var<storage, read> pb: array<f32>;
@group(0) @binding(3) var<storage, read> tab: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> pts: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read_write> out: array<f32>;
@group(0) @binding(6) var<storage, read_write> scratch: array<f32>;
@group(0) @binding(7) var<storage, read_write> state: array<f32>;

const NWIN: u32 = 225u; // (2·WIN + 1)², WIN = 7
const MAX_ITERS: u32 = 30u;

// Per-window-point template and gradients of the current level.
var<workgroup> wtpl: array<f32, 225>;
var<workgroup> wgx: array<f32, 225>;
var<workgroup> wgy: array<f32, 225>;
// Reduction scratch (three sums at once: gxx/gxy/gyy at setup, bx/by per iteration).
var<workgroup> sha: array<f32, 256>;
var<workgroup> shb: array<f32, 256>;
var<workgroup> shc: array<f32, 256>;
// The iteration state, shared through workgroup variables so every lane sees the same values.
var<workgroup> wd: vec2<f32>;
var<workgroup> wv: vec2<f32>;
var<workgroup> wdet: vec2<f32>; // (gxx, gxy)
var<workgroup> wdet2: vec2<f32>; // (gyy, det)
var<workgroup> wok: u32;

// `Gray::sample` of track.rs on level `lvl` of the frame at `base` in `pa`.
fn samp(base: u32, lvl: i32, x: f32, y: f32) -> f32 {
    let L = tab[u32(lvl)];
    let off = base + bitcast<u32>(L.x);
    let w = i32(bitcast<u32>(L.y));
    let h = i32(bitcast<u32>(L.z));
    let xf = floor(x);
    let yf = floor(y);
    let fx = x - xf;
    let fy = y - yf;
    let x0 = i32(xf);
    let y0 = i32(yf);
    let cax = u32(clamp(x0, 0, w - 1));
    let cbx = u32(clamp(x0 + 1, 0, w - 1));
    let cay = u32(clamp(y0, 0, h - 1));
    let cby = u32(clamp(y0 + 1, 0, h - 1));
    let wu = u32(w);
    let a = pa[off + cay * wu + cax];
    let b = pa[off + cay * wu + cbx];
    let c = pa[off + cby * wu + cax];
    let d = pa[off + cby * wu + cbx];
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    return top + (bot - top) * fy;
}

// Workgroup sum of sha and shb (and shc when `three`) into lane 0: a binary tree over the 256
// entries (measured faster than a two-step sum or a serial pass by lane 0, §7.17).
fn reduce(lid: u32, three: bool) {
    var st = 128u;
    loop {
        if (st == 0u) {
            break;
        }
        if (lid < st) {
            sha[lid] = sha[lid] + sha[lid + st];
            shb[lid] = shb[lid] + shb[lid + st];
            if (three) {
                shc[lid] = shc[lid] + shc[lid + st];
            }
        }
        workgroupBarrier();
        st = st / 2u;
    }
}

// One `track::lk` call: from `start` on the source frame (`sbase`) to the target (`dbase`).
// Returns the tracked point; `wok` (1/0) says whether the gradient determinator was usable.
fn lk_dir(lid: u32, start: vec2<f32>, sbase: u32, dbase: u32) -> vec2<f32> {
    if (lid == 0u) {
        wd = vec2<f32>(0.0, 0.0);
        wok = 1u;
    }
    workgroupBarrier();
    let nlev = i32(u.dims.w);
    var lvl = nlev - 1;
    loop {
        if (lvl < 0) {
            break;
        }
        let s = f32(1u << u32(lvl));
        let px = start.x / s;
        let py = start.y / s;
        var wx = 0;
        var wy = 0;
        if (lid < NWIN) {
            wx = i32(lid % 15u) - 7;
            wy = i32(lid / 15u) - 7;
        }
        // Template and gradient matrix over the window: ix/iy central differences of the bilinear
        // samples, template at the window point (as track::lk).
        var va = 0.0;
        var vb = 0.0;
        var vc = 0.0;
        if (lid < NWIN) {
            let x = px + f32(wx);
            let y = py + f32(wy);
            let ix = (samp(sbase, lvl, x + 1.0, y) - samp(sbase, lvl, x - 1.0, y)) * 0.5;
            let iy = (samp(sbase, lvl, x, y + 1.0) - samp(sbase, lvl, x, y - 1.0)) * 0.5;
            va = ix * ix;
            vb = ix * iy;
            vc = iy * iy;
            wtpl[lid] = samp(sbase, lvl, x, y);
            wgx[lid] = ix;
            wgy[lid] = iy;
        }
        sha[lid] = va;
        shb[lid] = vb;
        shc[lid] = vc;
        workgroupBarrier();
        reduce(lid, true);
        var conv = false;
        var bad = false;
        if (lid == 0u) {
            let gxx = sha[0];
            let gxy = shb[0];
            let gyy = shc[0];
            let det = gxx * gyy - gxy * gxy;
            if (det < 1e-7) {
                wok = 0u;
                bad = true;
            }
            wdet = vec2<f32>(gxx, gxy);
            wdet2 = vec2<f32>(gyy, det);
            wv = vec2<f32>(0.0, 0.0);
        }
        workgroupBarrier();
        var it = 0u;
        loop {
            if (it >= MAX_ITERS) {
                break;
            }
            var bxv = 0.0;
            var byv = 0.0;
            if (lid < NWIN) {
                let x = px + f32(wx) + wd.x + wv.x;
                let y = py + f32(wy) + wd.y + wv.y;
                // the template comes from the source frame, the intensities from the target
                // frame, as track::lk: `tpl` from `a`, `b.sample` in the loop
                let diff = wtpl[lid] - samp(dbase, lvl, x, y);
                bxv = diff * wgx[lid];
                byv = diff * wgy[lid];
            }
            sha[lid] = bxv;
            shb[lid] = byv;
            workgroupBarrier();
            reduce(lid, false);
            if (lid == 0u) {
                if (!conv && !bad) {
                    let gxx = wdet.x;
                    let gxy = wdet.y;
                    let gyy = wdet2.x;
                    let det = wdet2.y;
                    let bx = sha[0];
                    let by = shb[0];
                    let ex = (gyy * bx - gxy * by) / det;
                    let ey = (gxx * by - gxy * bx) / det;
                    wv = wv + vec2<f32>(ex, ey);
                    if (ex * ex + ey * ey < 1e-6) {
                        conv = true;
                    }
                }
            }
            workgroupBarrier();
            it = it + 1u;
        }
        if (lid == 0u) {
            wd = wd + wv;
            if (lvl > 0) {
                wd = wd * 2.0;
            }
        }
        workgroupBarrier();
        lvl = lvl - 1;
    }
    return start + wd;
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(workgroup_id) wid: vec3<u32>, @builtin(local_invocation_id) lid3: vec3<u32>) {
    let lid = lid3.x;
    let stride = u.dims.z;
    let pair = wid.x / stride;
    let i = wid.x % stride;
    if (pair >= bitcast<u32>(u.p0.x)) {
        return;
    }
    let P = tab[u.dims.w + pair];
    let npts = bitcast<u32>(P.w);
    if (i >= npts) {
        return;
    }
    let slot = bitcast<u32>(P.z) + i;
    let abase = bitcast<u32>(P.x);
    let bbase = bitcast<u32>(P.y);
    let p = pts[slot];
    let fw = f32(u.dims.x);
    let fh = f32(u.dims.y);
    let q = lk_dir(lid, p, abase, bbase);
    let wok1 = wok;
    let inb = q.x >= 0.0 && q.x < fw && q.y >= 0.0 && q.y < fh;
    let okf = wok1 == 1u && inb;
    // Everyone has captured the forward result before the backward call resets wd / wok.
    workgroupBarrier();
    // Always run the backward pass (uniform control flow); use it only when forward was valid.
    let back = lk_dir(lid, q, bbase, abase);
    let wok2 = wok;
    let inb2 = back.x >= 0.0 && back.x < fw && back.y >= 0.0 && back.y < fh;
    var ok = 0.0;
    var fb = 0.0;
    if (okf && wok2 == 1u && inb2) {
        let dx = back.x - p.x;
        let dy = back.y - p.y;
        fb = sqrt(dx * dx + dy * dy);
        if (fb < 0.5) {
            ok = 1.0;
        }
    }
    if (lid == 0u) {
        out[4u * slot + 0u] = q.x;
        out[4u * slot + 1u] = q.y;
        out[4u * slot + 2u] = fb;
        out[4u * slot + 3u] = ok;
    }
}
