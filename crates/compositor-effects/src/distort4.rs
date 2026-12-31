//! Distort: Dual Lens Warp, Liquify and Rolling Shutter Repair.
//!
//! * **Dual Lens Warp** — two knots that pull the image toward themselves (positive amount) or
//!   push it away (negative), with a falloff exponent, optional tiling and supersampled
//!   antialiasing.
//! * **Liquify** — brush strokes build a displacement mesh (a grid of layer-space offsets). The
//!   strokes are the effect's data (the hidden `distortionMesh` text, one stroke per line, so it
//!   animates with hold keyframes and is written by the `liquify.stroke` command); replaying
//!   them is deterministic and cached. Tools: warp, turbulence, twirl clockwise / counter-
//!   clockwise, pucker, bloat, shift pixels, reflection, clone, reconstruction and freeze / thaw.
//!   Distortion Percentage scales the mesh and Distortion Mesh Offset moves it.
//! * **Rolling Shutter Repair** — every scanline of a CMOS frame is exposed a little later than
//!   the previous one, so moving content shears. Motion is measured between the neighbouring
//!   frames with pyramidal Lucas–Kanade (`effectcraft-track`) on a grid of points; each pixel is
//!   then resampled from where it was at the frame's mid-exposure time:
//!   `out(p) = in(p + v(p)·rate·(s(p) − ½))`, with `s` the scan position (0…1 along the scan
//!   direction) and `v` the per-frame velocity (Warp: one smooth velocity per scanline band;
//!   Pixel Motion: a dense interpolated field).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::distort::spec;
use crate::util::{hash1, point_in_poly};
use crate::{Buf, EffectCtx, EffectSpec, col, num, p, popup, slider};

// Dual Lens Warp

fn flo_motion(ctx: &EffectCtx, mut b: Buf) -> Buf {
    // Finer Controls: both Amounts act at a tenth of their strength, for precise adjustment.
    let finer = if ctx.params.b("finerControls") { 0.1 } else { 1.0 };
    let knots = [(ctx.params.v2("knot1"), ctx.params.f("amount1") / 100.0 * finer), (ctx.params.v2("knot2"), ctx.params.f("amount2") / 100.0 * finer)];
    if knots.iter().all(|k| k.1 == 0.0) {
        return b;
    }
    let tile = ctx.params.b("tileEdges");
    let ss = match ctx.params.e("antialiasing") {
        0 => 1,
        1 => 2,
        _ => 3,
    };
    let falloff = ctx.params.f("falloff").max(0.01);
    let (lw, lh) = (ctx.layer_size[0].max(1.0), ctx.layer_size[1].max(1.0));
    let radius = (lw * lw + lh * lh).sqrt() * 0.5;
    let src = b.img.clone();
    let (scale, off) = (b.scale, b.offset);
    let map = |lx: f64, ly: f64| -> (f64, f64) {
        let (mut x, mut y) = (lx, ly);
        for (k, a) in knots {
            if a == 0.0 {
                continue;
            }
            let (dx, dy) = (x - k[0], y - k[1]);
            let r = (dx * dx + dy * dy).sqrt() / radius;
            // Weight 1 at the knot, falling off with distance.
            let w = (1.0 - r.min(1.0)).powf(falloff);
            // Pull: sample closer to the knot (content flows out of it); push: farther.
            let s = (1.0 - a.clamp(-4.0, 0.95) * w).max(0.02);
            x = k[0] + dx * s;
            y = k[1] + dy * s;
        }
        (x, y)
    };
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let px = x as f64 + (sx as f64 + 0.5) / ss as f64;
                    let py = y as f64 + (sy as f64 + 0.5) / ss as f64;
                    let (lx, ly) = map((px - off[0]) / scale, (py - off[1]) / scale);
                    let (lx, ly) = if tile { (lx.rem_euclid(lw), ly.rem_euclid(lh)) } else { (lx, ly) };
                    let q = src.sample_bilinear(lx * scale + off[0], ly * scale + off[1]);
                    for c in 0..4 {
                        acc[c] += q[c];
                    }
                }
            }
            let n = (ss * ss) as f32;
            *o = acc.map(|v| v / n);
        }
    });
    b
}

/// Liquify tools (the stroke text uses these names).
pub const LIQUIFY_TOOLS: [&str; 12] = [
    "warp",
    "turbulence",
    "twirlClockwise",
    "twirlCounterclockwise",
    "pucker",
    "bloat",
    "shiftPixels",
    "reflection",
    "clone",
    "reconstruction",
    "freeze",
    "thaw",
];

/// Display labels of [`LIQUIFY_TOOLS`] (the Tool popup), in the same order.
pub const LIQUIFY_TOOL_LABELS: [&str; 12] = [
    "Warp",
    "Turbulence",
    "Twirl Clockwise",
    "Twirl Counterclockwise",
    "Pucker",
    "Bloat",
    "Shift Pixels",
    "Reflection",
    "Clone",
    "Reconstruction",
    "Freeze",
    "Thaw",
];

/// One recorded Liquify stroke.
#[derive(Clone, Debug, PartialEq)]
pub struct LiquifyStroke {
    pub tool: usize,
    /// Brush size (diameter) and pressure (0–100), turbulent jitter (0–100), layer pixels.
    pub size: f64,
    pub pressure: f64,
    pub jitter: f64,
    /// Clone offset (source − destination).
    pub clone_offset: [f64; 2],
    pub points: Vec<[f64; 2]>,
}

impl LiquifyStroke {
    /// Text form: `tool size pressure jitter cloneX cloneY x,y x,y …`.
    pub fn to_line(&self) -> String {
        let mut s = format!("{} {} {} {} {} {}", LIQUIFY_TOOLS[self.tool], self.size, self.pressure, self.jitter, self.clone_offset[0], self.clone_offset[1]);
        for p in &self.points {
            s.push_str(&format!(" {},{}", p[0], p[1]));
        }
        s
    }
    pub fn parse(line: &str) -> Option<LiquifyStroke> {
        let mut it = line.split_whitespace();
        let name = it.next()?;
        let tool = LIQUIFY_TOOLS.iter().position(|t| t.eq_ignore_ascii_case(name))?;
        let mut f = || -> Option<f64> { it.next()?.parse().ok() };
        let (size, pressure, jitter, cx, cy) = (f()?, f()?, f()?, f()?, f()?);
        let points: Vec<[f64; 2]> = it
            .filter_map(|t| {
                let (a, b) = t.split_once(',')?;
                Some([a.parse().ok()?, b.parse().ok()?])
            })
            .collect();
        (!points.is_empty()).then_some(LiquifyStroke { tool, size, pressure, jitter, clone_offset: [cx, cy], points })
    }
}

/// Parse the `distortionMesh` text into strokes (bad lines are skipped).
pub fn parse_strokes(s: &str) -> Vec<LiquifyStroke> {
    s.lines().filter_map(LiquifyStroke::parse).collect()
}

/// Displacement mesh: offsets (layer pixels) at grid nodes spaced `cell` apart; node `(i, j)`
/// sits at layer point `origin + (i, j) * cell`.
#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    pub nx: usize,
    pub ny: usize,
    pub cell: f64,
    /// Layer point of node (0, 0): zero, or the grid line at or past the farthest brush edge
    /// left of / above the layer, so strokes there land too. Always ≤ 0 and a multiple of
    /// `cell`, so nodes keep their layer positions whatever strokes are added.
    pub origin: [f64; 2],
    pub d: Vec<[f64; 2]>,
    pub freeze: Vec<f64>,
}

impl Mesh {
    fn new(origin: [f64; 2], nx: usize, ny: usize, cell: f64) -> Mesh {
        Mesh { nx, ny, cell, origin, d: vec![[0.0; 2]; nx * ny], freeze: vec![0.0; nx * ny] }
    }
    /// Bilinear displacement at a layer point (zero outside the mesh).
    pub fn at(&self, x: f64, y: f64) -> [f64; 2] {
        let fx = (x - self.origin[0]) / self.cell;
        let fy = (y - self.origin[1]) / self.cell;
        if fx < 0.0 || fy < 0.0 || fx > (self.nx - 1) as f64 || fy > (self.ny - 1) as f64 {
            return [0.0; 2];
        }
        let (x0, y0) = ((fx.floor() as usize).min(self.nx - 2), (fy.floor() as usize).min(self.ny - 2));
        let (x1, y1) = ((x0 + 1).min(self.nx - 1), (y0 + 1).min(self.ny - 1));
        let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
        let g = |i: usize, j: usize| self.d[j * self.nx + i];
        let l = |a: [f64; 2], b: [f64; 2], t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        l(l(g(x0, y0), g(x1, y0), tx), l(g(x0, y1), g(x1, y1), tx), ty)
    }
}

/// The most dabs one stroke segment lays (a huge segment spaces them wider than r/4).
const MAX_SEGMENT_DABS: usize = 4096;

/// The farthest any mesh coordinate reaches from the layer origin, layer pixels.
const MAX_MESH_COORD: f64 = 32768.0;
/// The most nodes a mesh has per axis; with the finest cell (2 px) that spans 4096 px.
const MAX_MESH_NODES: usize = 2049;

/// The extra span, layer pixels, an axis may add to the layer on both sides together. One cell is
/// kept back for snapping the origin down onto the grid.
fn axis_extra(layer: f64, cell: f64) -> f64 {
    ((MAX_MESH_NODES - 2) as f64 * cell - layer).max(0.0)
}

/// An axis span `[lo, hi]` as the mesh covers it: clamped to ±`MAX_MESH_COORD`, with `lo` ≤ 0 and
/// `hi` ≥ `layer`.
fn axis_span(layer: f64, lo: f64, hi: f64) -> (f64, f64) {
    (lo.clamp(-MAX_MESH_COORD, 0.0), hi.clamp(layer, MAX_MESH_COORD.max(layer)))
}

/// Whether the span `[lo, hi]` fits the axis budget together with the layer.
fn axis_fits(layer: f64, lo: f64, hi: f64, cell: f64) -> bool {
    let (lo, hi) = axis_span(layer, lo, hi);
    -lo + (hi - layer) <= axis_extra(layer, cell)
}

/// One axis of the mesh domain: `(origin, node count)` covering the layer `[0, layer]` and the
/// brush span `[lo, hi]`, which [`axis_fits`] has admitted (a span past the budget is clamped, so
/// a hostile far point cannot push the layer out of the mesh).
fn mesh_axis(layer: f64, lo: f64, hi: f64, cell: f64) -> (f64, usize) {
    let (lo, hi) = axis_span(layer, lo, hi);
    let origin = (lo / cell).floor() * cell;
    let n = (((hi - origin) / cell).ceil() as usize + 1).clamp(2, MAX_MESH_NODES);
    (origin, n)
}

/// A layer's own size and cell: the cell size comes from the layer alone.
fn layer_grid(w: f64, h: f64) -> ([f64; 2], f64) {
    let size = [w, h].map(|v| if v.is_finite() { v.clamp(1.0, MAX_MESH_COORD) } else { 1.0 });
    let cell = (size[0].max(size[1]) / 128.0).clamp(2.0, 16.0);
    (size, cell)
}

/// The parameter range `[t0, t1]` ⊆ `[0, 1]` of the segment `a`→`b` inside the box `lo`..`hi`
/// (Liang–Barsky), `None` when it misses the box.
fn clip_segment(a: [f64; 2], b: [f64; 2], lo: [f64; 2], hi: [f64; 2]) -> Option<(f64, f64)> {
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for i in 0..2 {
        let d = b[i] - a[i];
        if d == 0.0 {
            if a[i] < lo[i] || a[i] > hi[i] {
                return None;
            }
            continue;
        }
        let (u, v) = ((lo[i] - a[i]) / d, (hi[i] - a[i]) / d);
        let (u, v) = if u < v { (u, v) } else { (v, u) };
        t0 = t0.max(u);
        t1 = t1.min(v);
    }
    (t0 <= t1).then_some((t0, t1))
}

/// One brush dab: its centre, the local motion of the brush (at most r) and its noise seed.
struct Dab {
    at: [f64; 2],
    mv: [f64; 2],
    seed: u32,
}

/// The boxes a segment's dabs are laid in, each as `(lo, hi)` with the brush radius added: where
/// they reach the layer's own nodes, and where they can reach any mesh of the layer.
struct SegmentBoxes {
    layer: ([f64; 2], [f64; 2]),
    most: ([f64; 2], [f64; 2]),
}

/// Seeds of dabs past the layer's own nodes carry this bit, apart from the dabs on the layer.
const OFF_LAYER_SEED: u32 = 1 << 31;

/// Lay the dabs of segment `a`→`b` that reach `mesh` (the mesh's box, with the brush radius).
///
/// Where the brush reaches the layer's own nodes the dabs go every r/4 from where the segment
/// enters that box, at most `MAX_SEGMENT_DABS` of them, as when the mesh was the layer alone.
/// The rest of the dab budget goes to the parts of the segment past the layer but inside the
/// largest mesh the layer can have, spread over their length there. Every position and seed so
/// depends on the layer and the segment, never on how far other strokes widened this mesh, so
/// a stroke added later leaves the earlier strokes as they were; only the dabs inside `mesh`
/// are laid, so a far segment costs no more than its part on the mesh. `seeds` counts the dabs
/// on the layer and past it so far in this stroke.
fn segment_dabs(a: [f64; 2], b: [f64; 2], r: f64, boxes: &SegmentBoxes, mesh: ([f64; 2], [f64; 2]), seeds: &mut [u32; 2], out: &mut Vec<Dab>) {
    let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    if !len.is_finite() {
        return;
    }
    // Dabs every r/4 over the fraction `f` of the segment (at least one).
    let fine = |f: f64| ((len * f / (r * 0.25)).ceil() as usize).max(1);
    let core = clip_segment(a, b, boxes.layer.0, boxes.layer.1);
    let n_core = core.map_or(0, |(t0, t1)| fine(t1 - t0).min(MAX_SEGMENT_DABS));
    // The parts of the segment, in order along it: (from, to, on the layer).
    let parts: Vec<(f64, f64, bool)> = match (clip_segment(a, b, boxes.most.0, boxes.most.1), core) {
        (Some((m0, m1)), Some((c0, c1))) => vec![(m0, c0, false), (c0, c1, true), (c1, m1, false)],
        (Some((m0, m1)), None) => vec![(m0, m1, false)],
        (None, Some((c0, c1))) => vec![(c0, c1, true)],
        (None, None) => vec![],
    };
    // The parts past the layer share what the layer leaves of the budget, by length.
    let off_len: f64 = parts.iter().filter(|p| !p.2 && p.1 > p.0).map(|p| p.1 - p.0).sum();
    let budget = MAX_SEGMENT_DABS - n_core;
    let mut left = budget;
    let parts: Vec<(f64, f64, bool, usize)> = parts
        .into_iter()
        .map(|(s0, s1, on)| {
            let n = if on {
                n_core
            } else if s1 > s0 {
                let n = fine(s1 - s0).min((budget as f64 * (s1 - s0) / off_len).floor() as usize).min(left);
                left -= n;
                n
            } else {
                0
            };
            (s0, s1, on, n)
        })
        .collect();
    let reach = clip_segment(a, b, mesh.0, mesh.1);
    for (s0, s1, on, n) in parts {
        let seed = if on { seeds[0] } else { OFF_LAYER_SEED | seeds[1] };
        seeds[usize::from(!on)] = seeds[usize::from(!on)].wrapping_add(n as u32);
        let Some((u0, u1)) = reach.filter(|_| n > 0) else { continue };
        let pa = [a[0] + (b[0] - a[0]) * s0, a[1] + (b[1] - a[1]) * s0];
        let pb = [a[0] + (b[0] - a[0]) * s1, a[1] + (b[1] - a[1]) * s1];
        let step = [(pb[0] - pa[0]) / n as f64, (pb[1] - pa[1]) / n as f64];
        let sl = len * (s1 - s0) / n as f64;
        let mv = if sl > r { [step[0] * r / sl, step[1] * r / sl] } else { step };
        // The layer's own box lies inside the mesh, so all of its dabs are laid; past the layer
        // only those inside the mesh's box.
        let (k0, k1) = if on || s1 <= s0 {
            (1, n)
        } else {
            let k = |u: f64| (u - s0) / (s1 - s0) * n as f64;
            // A part that ends where the layer's box begins stops short of it: that point is the
            // edge of the box, which the dabs past the layer never reach into.
            let last = if core.is_some_and(|(c0, _)| s1 == c0) { n - 1 } else { n };
            (k(u0).ceil().max(1.0) as usize, k(u1).floor().clamp(0.0, last as f64) as usize)
        };
        for k in k0..=k1 {
            let seed = seed.wrapping_add(k as u32 - 1) | (seed & OFF_LAYER_SEED);
            out.push(Dab { at: [pa[0] + step[0] * k as f64, pa[1] + step[1] * k as f64], mv, seed });
        }
    }
}

/// Replay strokes into a displacement mesh for a `w`×`h` layer. The cell size comes from the
/// layer alone; the mesh covers the layer and the brush of the strokes' points (strokes beyond the
/// layer, e.g. an adjustment layer smaller than the comp it brushes in comp space, still land),
/// within the bounds of [`mesh_axis`]. Points are admitted in replay order: a point that would take
/// an axis past its budget is left out of the domain, so earlier strokes keep their nodes. So are
/// non-finite points. `frozen(x, y)` reports mask-frozen points (Freeze Area Mask).
pub fn build_mesh(strokes: &[LiquifyStroke], w: f64, h: f64, frozen: &(dyn Fn(f64, f64) -> bool + Sync)) -> Mesh {
    let (size, cell) = layer_grid(w, h);
    let (mut lo, mut hi) = ([0.0f64; 2], size);
    for s in strokes {
        let r = (s.size * 0.5).max(1.0);
        for p in &s.points {
            // A point with any non-finite coordinate lays no dab, so it adds nothing on either axis.
            if !p.iter().all(|v| (v - r).is_finite() && (v + r).is_finite()) {
                continue;
            }
            let want = [0, 1].map(|i| (lo[i].min(p[i] - r), hi[i].max(p[i] + r)));
            if (0..2).all(|i| axis_fits(size[i], want[i].0, want[i].1, cell)) {
                for i in 0..2 {
                    (lo[i], hi[i]) = want[i];
                }
            }
        }
    }
    let (ox, nx) = mesh_axis(size[0], lo[0], hi[0], cell);
    let (oy, ny) = mesh_axis(size[1], lo[1], hi[1], cell);
    let origin = [ox, oy];
    // Absolute node index of node (0, 0), so per-node noise keys on the node's layer position.
    let (ix0, iy0) = ((ox / cell).round() as i64, (oy / cell).round() as i64);
    // Clone reads its source on the layer's own nodes (0..=ceil(size / cell) per axis), as it did
    // before the mesh grew past the layer, for a destination node on the layer. A destination
    // node past the layer reads anywhere in the mesh, so a warp painted out there is copied too.
    let layer_nodes = size.map(|v| (v / cell).ceil());
    let clone_src = |x: f64, y: f64, off: [f64; 2], nx: usize, ny: usize| -> usize {
        let (dx, dy) = ((x / cell).round(), (y / cell).round());
        let on_layer = (0.0..=layer_nodes[0]).contains(&dx) && (0.0..=layer_nodes[1]).contains(&dy);
        let node = |v: f64, n: f64| {
            let v = (v / cell).round();
            if on_layer { v.clamp(0.0, n) } else { v }
        };
        let fx = (node(x + off[0], layer_nodes[0]) - ix0 as f64).clamp(0.0, (nx - 1) as f64) as usize;
        let fy = (node(y + off[1], layer_nodes[1]) - iy0 as f64).clamp(0.0, (ny - 1) as f64) as usize;
        fy * nx + fx
    };
    let mut m = Mesh::new(origin, nx, ny, cell);
    for (i, f) in m.freeze.iter_mut().enumerate() {
        let (x, y) = (ox + (i % m.nx) as f64 * cell, oy + (i / m.nx) as f64 * cell);
        if frozen(x, y) {
            *f = 1.0;
        }
    }
    for (si, s) in strokes.iter().enumerate() {
        let r = (s.size * 0.5).max(1.0);
        let pr = (s.pressure / 100.0).clamp(0.0, 1.0);
        let tool = LIQUIFY_TOOLS[s.tool];
        // Where this brush's dabs reach the layer's own nodes, and where they can reach any mesh
        // these strokes' layer can have: both come from the layer alone, so a later stroke that
        // widens the mesh changes neither. The mesh box is where they reach this mesh.
        let reach = |lo: [f64; 2], hi: [f64; 2]| ([lo[0] - r, lo[1] - r], [hi[0] + r, hi[1] + r]);
        let boxes = SegmentBoxes {
            layer: reach([0.0; 2], layer_nodes.map(|n| n * cell)),
            most: reach([0, 1].map(|i| -(axis_extra(size[i], cell) + cell)), [0, 1].map(|i| size[i] + axis_extra(size[i], cell) + cell)),
        };
        let mesh_box = reach(origin, [ox + (m.nx - 1) as f64 * cell, oy + (m.ny - 1) as f64 * cell]);
        // Dabs every r/4 along the stroke (at most MAX_SEGMENT_DABS per segment); each dab knows
        // the local motion of the brush, at most r, and its noise seed.
        let mut dabs: Vec<Dab> = vec![];
        if s.points.len() == 1 && s.points[0].iter().all(|v| v.is_finite()) {
            dabs.push(Dab { at: s.points[0], mv: [0.0; 2], seed: 0 });
        }
        let mut seeds = [0u32; 2];
        for seg in s.points.windows(2) {
            segment_dabs(seg[0], seg[1], r, &boxes, mesh_box, &mut seeds, &mut dabs);
        }
        for Dab { at: c, mv, seed: di } in &dabs {
            let (cx, cy) = (c[0] - ox, c[1] - oy);
            let (gx0, gx1) = (((cx - r) / cell).floor().max(0.0) as usize, (((cx + r) / cell).ceil() as usize).min(m.nx - 1));
            let (gy0, gy1) = (((cy - r) / cell).floor().max(0.0) as usize, (((cy + r) / cell).ceil() as usize).min(m.ny - 1));
            // Only Clone reads the mesh as it was before this dab: gather its source for each
            // footprint node before any write.
            let fw = (gx1 + 1).saturating_sub(gx0);
            let mut prev = Vec::new();
            if tool == "clone" {
                for gy in gy0..=gy1 {
                    for gx in gx0..=gx1 {
                        let (x, y) = (ox + gx as f64 * cell, oy + gy as f64 * cell);
                        prev.push(m.d[clone_src(x, y, s.clone_offset, m.nx, m.ny)]);
                    }
                }
            }
            for gy in gy0..=gy1 {
                for gx in gx0..=gx1 {
                    let (x, y) = (ox + gx as f64 * cell, oy + gy as f64 * cell);
                    let (dx, dy) = (x - c[0], y - c[1]);
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist >= r {
                        continue;
                    }
                    let i = gy * m.nx + gx;
                    // Smooth brush falloff.
                    let fall = {
                        let t = 1.0 - dist / r;
                        t * t * (3.0 - 2.0 * t)
                    };
                    if tool == "freeze" || tool == "thaw" {
                        let v = pr * fall;
                        m.freeze[i] = if tool == "freeze" { m.freeze[i].max(v) } else { (m.freeze[i] - v).max(0.0) };
                        continue;
                    }
                    let w = pr * fall * (1.0 - m.freeze[i]) * 0.5;
                    if w <= 0.0 {
                        continue;
                    }
                    let d = &mut m.d[i];
                    match tool {
                        "warp" => {
                            d[0] -= mv[0] * w * 2.0;
                            d[1] -= mv[1] * w * 2.0;
                        }
                        "turbulence" => {
                            let j = s.jitter / 100.0 * r * 0.1;
                            let seed = (si as u32).wrapping_mul(7919) ^ *di;
                            let (hx, hy) = ((ix0 + gx as i64) as u32, (iy0 + gy as i64) as u32);
                            d[0] += (hash1(hx, hy, seed) as f64 * 2.0 - 1.0) * j * w;
                            d[1] += (hash1(hx, hy, seed ^ 0x55) as f64 * 2.0 - 1.0) * j * w;
                            d[0] -= mv[0] * w;
                            d[1] -= mv[1] * w;
                        }
                        "twirlClockwise" | "twirlCounterclockwise" => {
                            let sgn = if tool == "twirlClockwise" { -1.0 } else { 1.0 };
                            let a = sgn * 0.08 * w;
                            let (sn, cs) = a.sin_cos();
                            d[0] += dx * cs - dy * sn - dx;
                            d[1] += dx * sn + dy * cs - dy;
                        }
                        "pucker" => {
                            d[0] += dx * 0.05 * w;
                            d[1] += dy * 0.05 * w;
                        }
                        "bloat" => {
                            d[0] -= dx * 0.05 * w;
                            d[1] -= dy * 0.05 * w;
                        }
                        "shiftPixels" => {
                            // Perpendicular to the stroke (to its left).
                            d[0] -= mv[1] * w * 2.0;
                            d[1] += mv[0] * w * 2.0;
                        }
                        "reflection" => {
                            // Mirror across the stroke line through the dab.
                            let l = (mv[0] * mv[0] + mv[1] * mv[1]).sqrt();
                            if l > 1e-9 {
                                let n = [-mv[1] / l, mv[0] / l];
                                let k = dx * n[0] + dy * n[1];
                                let tgt = [-2.0 * k * n[0], -2.0 * k * n[1]];
                                d[0] += (tgt[0] - d[0]) * w;
                                d[1] += (tgt[1] - d[1]) * w;
                            }
                        }
                        "clone" => {
                            // Copy the distortion found at the clone source.
                            let src = prev[(gy - gy0) * fw + (gx - gx0)];
                            let tgt = [src[0] + s.clone_offset[0], src[1] + s.clone_offset[1]];
                            d[0] += (tgt[0] - d[0]) * w;
                            d[1] += (tgt[1] - d[1]) * w;
                        }
                        // Reconstruction: relax toward no distortion.
                        _ => {
                            d[0] *= 1.0 - w;
                            d[1] *= 1.0 - w;
                        }
                    }
                }
            }
        }
    }
    m
}

/// The most nodes all cached meshes hold together (24 bytes a node), so a few big layers cannot
/// pin gigabytes.
const MAX_CACHED_TOTAL_NODES: usize = 8 * 1024 * 1024;
/// The most meshes the cache holds.
const MAX_CACHED_MESHES: usize = 33;
// Every mesh fits the node budget, so the cache never has to refuse the current one.
const _: () = assert!(MAX_MESH_NODES * MAX_MESH_NODES <= MAX_CACHED_TOTAL_NODES);

/// Built meshes by key, bounded in count and in total nodes.
#[derive(Default)]
struct MeshCache {
    meshes: HashMap<u64, Arc<Mesh>>,
    nodes: usize,
}

impl MeshCache {
    fn get(&self, key: u64) -> Option<Arc<Mesh>> {
        self.meshes.get(&key).cloned()
    }

    /// Keep `m`. When the cache is full by count, or `m` does not fit beside the meshes it holds
    /// by nodes, it starts again with `m`.
    fn insert(&mut self, key: u64, m: &Arc<Mesh>) {
        let n = m.d.len();
        if let Some(old) = self.meshes.remove(&key) {
            self.nodes -= old.d.len();
        }
        if self.meshes.len() >= MAX_CACHED_MESHES || self.nodes.saturating_add(n) > MAX_CACHED_TOTAL_NODES {
            self.meshes.clear();
            self.nodes = 0;
        }
        self.meshes.insert(key, m.clone());
        self.nodes += n;
    }
}

/// Liquify's displacement mesh for the instance (replayed strokes, cached; also used by the
/// GPU kernels).
pub fn liquify_mesh(ctx: &EffectCtx) -> Arc<Mesh> {
    use std::hash::{Hash, Hasher};
    let text = ctx.params.s("distortionMesh");
    let mask = ctx.params.f("freezeAreaMask").round() as usize;
    let poly = mask.checked_sub(1).and_then(|i| ctx.env.masks.get(i)).cloned();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    ctx.layer_size[0].to_bits().hash(&mut h);
    ctx.layer_size[1].to_bits().hash(&mut h);
    if let Some(p) = &poly {
        for q in &p.points {
            q[0].to_bits().hash(&mut h);
            q[1].to_bits().hash(&mut h);
        }
        p.inverted.hash(&mut h);
    }
    let key = h.finish();
    static CACHE: OnceLock<Mutex<MeshCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(MeshCache::default()));
    if let Some(m) = cache.lock().ok().and_then(|c| c.get(key)) {
        return m;
    }
    let strokes = parse_strokes(text);
    let frozen = |x: f64, y: f64| match &poly {
        Some(p) => point_in_poly(&p.points, x, y) != p.inverted,
        None => false,
    };
    let m = Arc::new(build_mesh(&strokes, ctx.layer_size[0], ctx.layer_size[1], &frozen));
    if let Ok(mut c) = cache.lock() {
        c.insert(key, &m);
    }
    m
}

fn liquify(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pct = ctx.params.f("distortionPercentage") / 100.0;
    let show_freeze = ctx.params.b("viewFreezeAreaMask");
    let show_mesh = ctx.params.b("viewMesh");
    if ctx.params.s("distortionMesh").trim().is_empty() && !show_freeze && !show_mesh {
        return b;
    }
    let mesh = liquify_mesh(ctx);
    let off = ctx.params.v2("distortionMeshOffset");
    let mesh_color = ctx.params.color("meshColor");
    let src = b.img.clone();
    let (scale, o) = (b.scale, b.offset);
    let line_w = 0.6 / scale.max(1e-6);
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let lx = (x as f64 + 0.5 - o[0]) / scale;
            let ly = (y as f64 + 0.5 - o[1]) / scale;
            let d = mesh.at(lx - off[0], ly - off[1]);
            let (sx, sy) = (lx + d[0] * pct, ly + d[1] * pct);
            let mut c = if d == [0.0; 2] { *px } else { src.sample_bilinear(sx * scale + o[0], sy * scale + o[1]) };
            if show_freeze {
                let fx = ((lx - off[0] - mesh.origin[0]) / mesh.cell).round().clamp(0.0, (mesh.nx - 1) as f64) as usize;
                let fy = ((ly - off[1] - mesh.origin[1]) / mesh.cell).round().clamp(0.0, (mesh.ny - 1) as f64) as usize;
                let f = mesh.freeze[fy * mesh.nx + fx] as f32;
                if f > 0.0 {
                    c[0] = c[0] * (1.0 - 0.5 * f) + 0.5 * f;
                    c[3] = c[3].max(0.5 * f);
                }
            }
            if show_mesh {
                // Grid lines every 4 mesh cells, displaced with the mesh.
                let gs = mesh.cell * 4.0;
                let (gx, gy) = ((lx + d[0] * pct - off[0]).rem_euclid(gs), (ly + d[1] * pct - off[1]).rem_euclid(gs));
                if gx < line_w || gy < line_w {
                    c = [mesh_color[0], mesh_color[1], mesh_color[2], 1.0];
                }
            }
            *px = c;
        }
    });
    b
}

// Rolling Shutter Repair

/// Per-pixel velocity field (layer pixels per frame) on a coarse grid, from tracked points.
struct Flow {
    nx: usize,
    ny: usize,
    cell: f64,
    v: Vec<[f64; 2]>,
}

impl Flow {
    fn at(&self, x: f64, y: f64) -> [f64; 2] {
        let fx = (x / self.cell - 0.5).clamp(0.0, (self.nx - 1) as f64);
        let fy = (y / self.cell - 0.5).clamp(0.0, (self.ny - 1) as f64);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.nx - 1), (y0 + 1).min(self.ny - 1));
        let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
        let g = |i: usize, j: usize| self.v[j * self.nx + i];
        let l = |a: [f64; 2], b: [f64; 2], t: f64| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        l(l(g(x0, y0), g(x1, y0), tx), l(g(x0, y1), g(x1, y1), tx), ty)
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Measure motion around the current frame (`cur`) from `prev` to `next` (all in the same
/// buffer grid). `per_row`: Warp method (one velocity per scanline band).
/// `detail` (Pixel Motion Detail, 0..1; 0.2 = the standard grid) scales the number of motion
/// vectors the Pixel Motion method measures: more vectors follow finer local motion.
fn measure(cur: &Image, prev: Option<&Image>, next: Option<&Image>, scale: f64, detailed: bool, per_row: bool, detail: f64) -> Option<Flow> {
    use effectcraft_track::klt::{GrayPyramid, LkOpts, analysis_factor, track};
    let factor = analysis_factor(cur.width, cur.height, if detailed { 640 } else { 320 });
    let pc = GrayPyramid::from_image(cur, [0.0; 2], factor, 4);
    let (w, h) = (pc.width(), pc.height());
    let base = if detailed { 24.0 } else { 12.0 };
    let n = if per_row { base as usize } else { (base * (0.5 + detail.clamp(0.0, 1.0) * 2.5)).round().clamp(4.0, 96.0) as usize };
    let cell_w = w as f64 / n as f64;
    let rows = ((n as f64) * h as f64 / w.max(1) as f64).round().max(2.0) as usize;
    let cell_h = h as f64 / rows as f64;
    let pts: Vec<[f64; 2]> = (0..rows).flat_map(|j| (0..n).map(move |i| [(i as f64 + 0.5) * cell_w, (j as f64 + 0.5) * cell_h])).collect();
    let o = LkOpts { radius: 4, fb_max: 1.0, ..Default::default() };
    let go = |other: Option<&Image>| other.map(|img| track(&pc, &GrayPyramid::from_image(img, [0.0; 2], factor, 4), &pts, None, &o));
    let (tn, tp) = (go(next), go(prev));
    // Velocity in plane pixels per frame.
    let vel: Vec<Option<[f64; 2]>> = (0..pts.len())
        .map(|i| {
            let p = pts[i];
            let fw = tn.as_ref().and_then(|t| t[i]).map(|q| [q[0] - p[0], q[1] - p[1]]);
            let bw = tp.as_ref().and_then(|t| t[i]).map(|q| [p[0] - q[0], p[1] - q[1]]);
            match (fw, bw) {
                (Some(a), Some(b)) => Some([(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]),
                (a, b) => a.or(b),
            }
        })
        .collect();
    let valid: Vec<[f64; 2]> = vel.iter().flatten().copied().collect();
    if valid.is_empty() {
        return None;
    }
    let mut vx: Vec<f64> = valid.iter().map(|v| v[0]).collect();
    let mut vy: Vec<f64> = valid.iter().map(|v| v[1]).collect();
    let global = [median(&mut vx), median(&mut vy)];
    let k = factor as f64 / scale.max(1e-9);
    let mut v = vec![[0.0; 2]; n * rows];
    for j in 0..rows {
        // Row (band) median for Warp; per point (outliers replaced) for Pixel Motion.
        let band: Vec<[f64; 2]> = (0..n).filter_map(|i| vel[j * n + i]).collect();
        let row_med = if band.is_empty() {
            global
        } else {
            let mut a: Vec<f64> = band.iter().map(|v| v[0]).collect();
            let mut b: Vec<f64> = band.iter().map(|v| v[1]).collect();
            [median(&mut a), median(&mut b)]
        };
        for i in 0..n {
            let s = if per_row {
                row_med
            } else {
                match vel[j * n + i] {
                    Some(q) if (q[0] - row_med[0]).abs() + (q[1] - row_med[1]).abs() < 3.0 + 0.5 * (row_med[0].abs() + row_med[1].abs()) => q,
                    _ => row_med,
                }
            };
            v[j * n + i] = [s[0] * k, s[1] * k];
        }
    }
    // Cell size in layer pixels (grid is uniform in plane pixels; assume square plane pixels).
    Some(Flow { nx: n, ny: rows, cell: cell_w * k, v })
}

fn same_grid(nb: Buf, b: &Buf) -> Image {
    if nb.img.width == b.img.width && nb.img.height == b.img.height && nb.offset == b.offset && nb.scale == b.scale {
        return nb.img;
    }
    let k = nb.scale / b.scale.max(1e-9);
    crate::util::gen_image(b.img.width, b.img.height, |x, y| {
        let lx = (x as f64 + 0.5 - b.offset[0]) * k + nb.offset[0];
        let ly = (y as f64 + 0.5 - b.offset[1]) * k + nb.offset[1];
        nb.img.sample_bilinear(lx, ly)
    })
}

fn rolling_shutter(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let rate = ctx.params.f("rollingShutterRate") / 100.0;
    if rate == 0.0 {
        return b;
    }
    let Some(host) = ctx.env.host else { return b };
    let fps = ctx.fps();
    let prev = host.self_at(ctx.time - 1.0 / fps, ctx.env.effect_index).map(|nb| same_grid(nb, &b));
    let next = host.self_at(ctx.time + 1.0 / fps, ctx.env.effect_index).map(|nb| same_grid(nb, &b));
    if prev.is_none() && next.is_none() {
        return b;
    }
    let per_row = ctx.params.e("advanced/method") == 0;
    let Some(flow) = measure(
        &b.img,
        prev.as_ref(),
        next.as_ref(),
        1.0,
        ctx.params.b("advanced/detailedAnalysis"),
        per_row,
        ctx.params.f("advanced/pixelMotionDetail") / 100.0,
    ) else {
        return b;
    };
    let dir = ctx.params.e("scanDirection");
    let src = b.img.clone();
    let (w, h) = (b.img.width as f64, b.img.height as f64);
    b.img.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
            let s = match dir {
                1 => 1.0 - fy / h,
                2 => fx / w,
                3 => 1.0 - fx / w,
                _ => fy / h,
            };
            let tau = rate * (s - 0.5);
            let v = flow.at(fx, fy);
            *px = src.sample_bilinear_clamped(fx + v[0] * tau, fy + v[1] * tau);
        }
    });
    b
}

pub fn specs() -> Vec<EffectSpec> {
    vec![
        spec(
            "ec.distort.ccflomotion",
            "Dual Lens Warp",
            vec![
                p("finerControls", "Finer Controls", Value::Bool(false), ParamUi::Checkbox),
                p("knot1", "Knot 1", Value::Vec2([0.25, 0.5]), ParamUi::Point),
                p("amount1", "Amount 1", num(50.0), slider(-400.0, 100.0, -100.0, 100.0, 1)),
                p("knot2", "Knot 2", Value::Vec2([0.75, 0.5]), ParamUi::Point),
                p("amount2", "Amount 2", num(-50.0), slider(-400.0, 100.0, -100.0, 100.0, 1)),
                p("tileEdges", "Tile Edges", Value::Bool(false), ParamUi::Checkbox),
                p("antialiasing", "Antialiasing", Value::Enum(1), popup(&["Low", "Medium", "High"])),
                p("falloff", "Falloff", num(2.0), slider(0.01, 10.0, 0.1, 5.0, 2)),
            ],
            flo_motion,
        ),
        spec(
            "ec.distort.liquify",
            "Liquify",
            vec![
                p("tool", "Tool", Value::Enum(0), popup(&LIQUIFY_TOOL_LABELS)),
                p("brushSize", "Brush Size", num(64.0), slider(1.0, 600.0, 1.0, 600.0, 0)),
                p("brushPressure", "Brush Pressure", num(50.0), slider(1.0, 100.0, 1.0, 100.0, 0)),
                p("freezeAreaMask", "Freeze Area Mask", num(0.0), ParamUi::Mask),
                p("turbulentJitter", "Turbulent Jitter", num(70.0), slider(1.0, 100.0, 1.0, 100.0, 0)),
                p("cloneOffset", "Clone Offset", Value::Vec2([0.0, 0.0]), ParamUi::Hidden),
                p("reconstructionMode", "Reconstruction Mode", Value::Enum(0), popup(&["Revert", "Displace", "Amplitwist", "Affine"])),
                p("viewFreezeAreaMask", "View Freeze Area Mask", Value::Bool(false), ParamUi::Checkbox),
                p("viewMesh", "View Mesh", Value::Bool(false), ParamUi::Checkbox),
                p("meshSize", "Mesh Size", Value::Enum(1), popup(&["Small", "Medium", "Large"])),
                p("meshColor", "Mesh Color", col(0.5, 0.5, 0.5), ParamUi::Color),
                // The strokes (see `LiquifyStroke`); written by the `liquify.stroke` command.
                p("distortionMesh", "Distortion Mesh", Value::Str(String::new()), ParamUi::Hidden),
                p("distortionMeshOffset", "Distortion Mesh Offset", Value::Vec2([0.0, 0.0]), ParamUi::Point),
                p("distortionPercentage", "Distortion Percentage", num(100.0), slider(0.0, 200.0, 0.0, 200.0, 1)),
                p("distortionDisplayQuality", "Distortion Display Quality", Value::Enum(1), popup(&["Draft", "Smooth"])),
            ],
            liquify,
        ),
        spec(
            "ec.distort.rollingshutterrepair",
            "Rolling Shutter Repair",
            vec![
                p("rollingShutterRate", "Rolling Shutter Rate", num(50.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
                p("scanDirection", "Scan Direction", Value::Enum(0), popup(&["Top → Bottom", "Bottom → Top", "Left → Right", "Right → Left"])),
                p("advanced/method", "Method", Value::Enum(0), popup(&["Warp", "Pixel Motion"])),
                p("advanced/detailedAnalysis", "Detailed Analysis", Value::Bool(false), ParamUi::Checkbox),
                p("advanced/pixelMotionDetail", "Pixel Motion Detail", num(20.0), slider(0.0, 100.0, 0.0, 100.0, 1)),
            ],
            rolling_shutter,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, EffectHost, LayerPixels, run_fx};

    fn grid_img(w: u32, h: u32) -> Image {
        crate::util::gen_image(w, h, |x, y| {
            let v = if x % 8 == 0 || y % 8 == 0 { 1.0 } else { 0.2 };
            [v, v * 0.5, x as f32 / w as f32, 1.0]
        })
    }

    #[test]
    fn flo_motion_pulls_and_pushes() {
        let img = grid_img(64, 64);
        let out = run_fx(
            "ec.distort.ccflomotion",
            &[("knot1", Value::Vec2([32.0, 32.0])), ("amount1", num(80.0)), ("amount2", num(0.0))],
            img.clone(),
            0.0,
            EffectEnv::default(),
        );
        // The knot itself is fixed; pixels near it are magnified (sampled closer to the knot).
        assert!((out.img.get(32, 32)[2] - img.get(32, 32)[2]).abs() < 0.01);
        assert!((out.img.get(40, 32)[2] - img.get(40, 32)[2]).abs() > 0.01);
        assert!(out.img.get(40, 32)[2] < img.get(40, 32)[2]);
        let none = run_fx("ec.distort.ccflomotion", &[("amount1", num(0.0)), ("amount2", num(0.0))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(none.img.data, img.data);
        let again = run_fx(
            "ec.distort.ccflomotion",
            &[("knot1", Value::Vec2([32.0, 32.0])), ("amount1", num(80.0)), ("amount2", num(0.0))],
            img,
            0.0,
            EffectEnv::default(),
        );
        assert_eq!(out.img.data, again.img.data);
    }

    #[test]
    fn liquify_strokes_round_trip_and_warp() {
        let s = LiquifyStroke { tool: 0, size: 30.0, pressure: 80.0, jitter: 70.0, clone_offset: [0.0, 0.0], points: vec![[20.0, 32.0], [40.0, 32.0]] };
        assert_eq!(LiquifyStroke::parse(&s.to_line()), Some(s.clone()));
        assert!(LiquifyStroke::parse("nope 1 2 3 4 5 1,2").is_none());
        let img = grid_img(64, 64);
        let out = run_fx("ec.distort.liquify", &[("distortionMesh", Value::Str(s.to_line()))], img.clone(), 0.0, EffectEnv::default());
        assert_ne!(out.img.data, img.data);
        // Warping to the right: a pixel right of the start now shows content from its left.
        let at = |i: &Image| i.get(36, 32)[2];
        assert!(at(&out.img) < at(&img), "{} vs {}", at(&out.img), at(&img));
        // Far away, untouched.
        assert_eq!(out.img.get(5, 5), img.get(5, 5));
        // Distortion Percentage 0 = identity; deterministic.
        let zero = run_fx(
            "ec.distort.liquify",
            &[("distortionMesh", Value::Str(s.to_line())), ("distortionPercentage", num(0.0))],
            img.clone(),
            0.0,
            EffectEnv::default(),
        );
        assert_eq!(zero.img.data, img.data);
        let again = run_fx("ec.distort.liquify", &[("distortionMesh", Value::Str(s.to_line()))], img.clone(), 0.0, EffectEnv::default());
        assert_eq!(out.img.data, again.img.data);
        // #1194: Distortion Mesh Offset is an exposed, editable control (AE's Distortion ▸
        // Offset) and it moves the mesh: the pattern rendered at x renders at x + offset.
        let shifted = run_fx(
            "ec.distort.liquify",
            &[("distortionMesh", Value::Str(s.to_line())), ("distortionMeshOffset", Value::Vec2([20.0, 0.0]))],
            img.clone(),
            0.0,
            EffectEnv::default(),
        );
        assert_ne!(shifted.img.data, out.img.data, "the offset changes the render");
        // The displaced region's centroid moves right by the offset (the mesh is sampled at
        // layer minus offset), and the row far left of the shifted mesh is back to untouched.
        let centroid = |o: &Image| -> f32 {
            let (mut wsum, mut msum) = (0.0f32, 0.0f32);
            for (i, (p, q)) in o.data.iter().zip(img.data.iter()).enumerate() {
                let d: f32 = (0..4).map(|k| (p[k] - q[k]).abs()).sum();
                wsum += d;
                msum += d * (i % 64) as f32;
            }
            if wsum > 1e-6 { msum / wsum } else { 0.0 }
        };
        let (co, cs) = (centroid(&out.img), centroid(&shifted.img));
        assert!((cs - co - 20.0).abs() < 5.0, "centroids {co} -> {cs}");
        assert_eq!(shifted.img.get(5, 32), img.get(5, 32), "left of the shifted mesh: untouched");
        // Reconstruction undoes the warp; freeze protects.
        let mut rec = s.clone();
        rec.tool = 9;
        rec.pressure = 100.0;
        let lines = format!("{}\n{}\n{}\n{}", s.to_line(), rec.to_line(), rec.to_line(), rec.to_line());
        let m1 = build_mesh(&parse_strokes(&s.to_line()), 64.0, 64.0, &|_, _| false);
        let m2 = build_mesh(&parse_strokes(&lines), 64.0, 64.0, &|_, _| false);
        let mag = |m: &Mesh| m.d.iter().map(|d| d[0].abs() + d[1].abs()).sum::<f64>();
        assert!(mag(&m2) < mag(&m1) * 0.5);
        let frozen = build_mesh(&parse_strokes(&s.to_line()), 64.0, 64.0, &|_, _| true);
        assert_eq!(mag(&frozen), 0.0);
        // Every tool changes (or deliberately keeps) the mesh without NaNs.
        for t in 0..LIQUIFY_TOOLS.len() {
            let st = LiquifyStroke { tool: t, clone_offset: [10.0, 0.0], ..s.clone() };
            let m = build_mesh(&[s.clone(), st], 64.0, 64.0, &|_, _| false);
            assert!(m.d.iter().all(|d| d[0].is_finite() && d[1].is_finite()), "{}", LIQUIFY_TOOLS[t]);
        }
    }

    #[test]
    fn liquify_huge_segment_is_bounded() {
        // A drag far off the layer (or a hostile mesh line) neither lays ~10⁸ dabs nor throws
        // the mesh by the segment's length; a non-finite point is skipped.
        let points = vec![[-1e9, 32.0], [32.0, 32.0], [1e9, 32.0]];
        let s = LiquifyStroke { tool: 0, size: 30.0, pressure: 100.0, jitter: 70.0, clone_offset: [0.0, 0.0], points };
        let bad = LiquifyStroke { points: vec![[32.0, 32.0], [f64::NAN, 32.0], [f64::INFINITY, 0.0]], ..s.clone() };
        let m = build_mesh(&[s.clone(), bad], 64.0, 64.0, &|_, _| false);
        assert!(m.d.iter().any(|d| d[0] != 0.0), "the dab landing on the layer still warps");
        assert!(m.d.iter().all(|d| d[0].is_finite() && d[1].is_finite() && d[0].abs() <= s.size && d[1].abs() <= s.size));
    }

    #[test]
    fn liquify_mesh_covers_strokes_beyond_the_layer() {
        // An adjustment layer smaller than the comp gets comp-space strokes past its own size.
        let layer = [100.0, 50.0];
        let s = LiquifyStroke { tool: 0, size: 64.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[120.0, 90.0], [150.0, 90.0]] };
        let m = build_mesh(std::slice::from_ref(&s), layer[0], layer[1], &|_, _| false);
        let near = m.at(145.0, 90.0);
        assert!(near[0] != 0.0 || near[1] != 0.0, "the stroke warps where it was drawn");
        // A stroke inside the layer keeps the layer's mesh.
        let empty = build_mesh(&[], layer[0], layer[1], &|_, _| false);
        let inside = LiquifyStroke { points: vec![[10.0, 10.0]], size: 4.0, ..s.clone() };
        let mi = build_mesh(&[inside], layer[0], layer[1], &|_, _| false);
        assert_eq!((mi.nx, mi.ny, mi.cell, mi.origin), (empty.nx, empty.ny, empty.cell, empty.origin));
        // Left of and above the layer (offset past the point) lands too.
        let neg = LiquifyStroke { size: 30.0, points: vec![[-50.0, 50.0], [-40.0, 50.0]], ..s.clone() };
        let mn = build_mesh(&[neg], 100.0, 100.0, &|_, _| false);
        let d = mn.at(-45.0, 50.0);
        assert!(d[0] != 0.0 || d[1] != 0.0, "a stroke left of the layer warps where it was drawn");
    }

    #[test]
    fn liquify_remote_stroke_keeps_earlier_strokes() {
        // A far stroke widens the mesh but keeps its cell, so a small earlier stroke survives.
        let small = LiquifyStroke { tool: 0, size: 2.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[99.0, 100.0], [100.0, 100.0]] };
        let remote = LiquifyStroke { size: 64.0, points: vec![[500.0, 300.0], [540.0, 300.0]], ..small.clone() };
        let alone = build_mesh(std::slice::from_ref(&small), 512.0, 512.0, &|_, _| false);
        let both = build_mesh(&[small, remote], 512.0, 512.0, &|_, _| false);
        assert_eq!(both.cell, alone.cell, "the cell follows the layer, not the strokes");
        let d = both.at(100.0, 100.0);
        assert!(d[0] != 0.0 || d[1] != 0.0, "the small stroke still warps");
        assert_eq!(both.at(100.0, 100.0), alone.at(100.0, 100.0));
    }

    #[test]
    fn liquify_clone_source_stays_on_the_layer() {
        // A clone source past the layer edge reads the edge node, as before the mesh grew past
        // the layer, not a node the warp's wider brush added out there.
        let warp = LiquifyStroke { tool: 0, size: 8.0, pressure: 100.0, jitter: 70.0, clone_offset: [0.0, 0.0], points: vec![[60.0, 32.0], [64.0, 32.0]] };
        let tool = LIQUIFY_TOOLS.iter().position(|t| *t == "clone").unwrap();
        let clone = LiquifyStroke { tool, size: 4.0, clone_offset: [100.0, 0.0], points: vec![[10.0, 32.0]], ..warp.clone() };
        let warped = build_mesh(&[warp, clone.clone()], 64.0, 64.0, &|_, _| false);
        let plain = build_mesh(&[clone], 64.0, 64.0, &|_, _| false);
        assert!(warped.at(64.0, 32.0)[0] < 0.0, "the warp moves the layer edge");
        assert!(warped.at(10.0, 32.0)[0] < plain.at(10.0, 32.0)[0], "the clone copies the warped edge");
    }

    #[test]
    fn liquify_clone_outside_the_layer_copies_the_warp_there() {
        // An adjustment layer smaller than the comp: a warp and a clone dab both past its edge. The
        // source is read from the mesh there, not forced onto the layer edge.
        let warp = LiquifyStroke { tool: 0, size: 64.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[900.0, 50.0], [940.0, 50.0]] };
        let tool = LIQUIFY_TOOLS.iter().position(|t| *t == "clone").unwrap();
        let clone = LiquifyStroke { tool, size: 16.0, clone_offset: [-200.0, 0.0], points: vec![[1120.0, 50.0]], ..warp.clone() };
        let both = build_mesh(&[warp, clone.clone()], 200.0, 100.0, &|_, _| false);
        let plain = build_mesh(&[clone], 200.0, 100.0, &|_, _| false);
        // An unwarped source copies only the offset (−200); a warp to the right adds a negative shift.
        let (a, b) = (both.at(1120.0, 50.0)[0], plain.at(1120.0, 50.0)[0]);
        assert!(a < b, "the clone copies the warp painted at the source: {a} vs {b}");
    }

    #[test]
    fn liquify_a_later_far_stroke_keeps_an_earlier_off_layer_stroke() {
        // Strokes at both ends fit the axis budget one by one; a stroke that would not fit with
        // them is left out of the domain, and the earlier ones keep their nodes.
        let layer = [64.0, 64.0];
        let left =
            LiquifyStroke { tool: 0, size: 30.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[-3000.0, 32.0], [-2990.0, 32.0]] };
        let far = LiquifyStroke { points: vec![[1e9, 32.0]], ..left.clone() };
        let alone = build_mesh(std::slice::from_ref(&left), layer[0], layer[1], &|_, _| false);
        let both = build_mesh(&[left, far], layer[0], layer[1], &|_, _| false);
        assert_eq!(alone.origin, both.origin);
        assert_eq!(alone.at(-2995.0, 32.0), both.at(-2995.0, 32.0));
        assert!(alone.at(-2995.0, 32.0)[0] != 0.0);
    }

    #[test]
    fn liquify_long_segment_keeps_its_dabs_on_the_mesh() {
        // A segment far longer than the dab cap allows at r/4 still lays them across the layer.
        let s = LiquifyStroke { tool: 0, size: 2.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[-1e6, 32.0], [1e6, 32.0]] };
        let m = build_mesh(&[s], 64.0, 64.0, &|_, _| false);
        assert_eq!((m.origin, m.nx, m.ny), ([0.0, 0.0], 33, 33), "the far points are not in the domain");
        for i in 1..32 {
            assert!(m.at(i as f64 * 2.0, 32.0)[0] != 0.0, "node {i}");
        }
    }

    #[test]
    fn liquify_cache_keeps_a_big_layers_own_grid_and_bounds_the_rest() {
        let none = |_: f64, _: f64| false;
        // 10000×7000 px: 626×439 = 274,814 nodes.
        let big = Arc::new(build_mesh(&[], 10000.0, 7000.0, &none));
        assert_eq!(big.d.len(), 274_814);
        let mut c = MeshCache::default();
        c.insert(1, &big);
        assert!(Arc::ptr_eq(&c.get(1).unwrap(), &big), "served from the cache");
        // A small layer grown far past its own grid by a stroke outside it is served too.
        let far =
            LiquifyStroke { tool: 0, size: 64.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[4000.0, 4000.0], [4010.0, 4010.0]] };
        let grown = Arc::new(build_mesh(&[far], 64.0, 64.0, &none));
        assert!(grown.d.len() > 512 * 512, "{}", grown.d.len());
        c.insert(2, &grown);
        assert!(Arc::ptr_eq(&c.get(2).unwrap(), &grown), "served from the cache");
        // The largest mesh there can be (a far stroke on every side) fits the budget on its own.
        let most = Arc::new(Mesh::new([0.0; 2], MAX_MESH_NODES, MAX_MESH_NODES, 2.0));
        let mut c = MeshCache::default();
        c.insert(3, &most);
        assert!(Arc::ptr_eq(&c.get(3).unwrap(), &most));
        // The total is bounded: a mesh that does not fit beside the others restarts the cache with it.
        c.insert(4, &most);
        assert!(c.get(3).is_none() && Arc::ptr_eq(&c.get(4).unwrap(), &most));
        assert!(c.nodes <= MAX_CACHED_TOTAL_NODES);
        for k in 0..=MAX_CACHED_TOTAL_NODES / big.d.len() {
            c.insert(100 + k as u64, &big);
            assert!(c.nodes <= MAX_CACHED_TOTAL_NODES);
        }
        assert!(c.meshes.len() <= MAX_CACHED_TOTAL_NODES / big.d.len());
        assert!(c.get(100 + (MAX_CACHED_TOTAL_NODES / big.d.len()) as u64).is_some(), "the current mesh is kept");
    }

    /// The displacement at each of the `w`×`h` layer's own grid nodes, row by row.
    fn layer_nodes_of(m: &Mesh, w: f64, h: f64) -> Vec<[f64; 2]> {
        let (size, cell) = layer_grid(w, h);
        let n = size.map(|v| (v / cell).ceil() as i64);
        let (ix0, iy0) = ((m.origin[0] / cell).round() as i64, (m.origin[1] / cell).round() as i64);
        let mut out = vec![];
        for j in 0..=n[1] {
            for i in 0..=n[0] {
                out.push(m.d[(j - iy0) as usize * m.nx + (i - ix0) as usize]);
            }
        }
        out
    }

    /// A long segment from far left onto a 64×64 layer, then a zero-pressure point that only widens
    /// the mesh to the left: the first stroke's displacement on the layer's nodes stays the same.
    fn assert_domain_growth_keeps_layer_nodes(tool: &str, jitter: f64) {
        let tool = LIQUIFY_TOOLS.iter().position(|t| *t == tool).unwrap();
        let first = LiquifyStroke { tool, size: 2.0, pressure: 100.0, jitter, clone_offset: [0.0, 0.0], points: vec![[-10000.0, 32.0], [64.0, 32.0]] };
        let widen = LiquifyStroke { tool, size: 2.0, pressure: 0.0, jitter, clone_offset: [0.0, 0.0], points: vec![[-4000.0, 32.0]] };
        let alone = build_mesh(std::slice::from_ref(&first), 64.0, 64.0, &|_, _| false);
        let both = build_mesh(&[first, widen], 64.0, 64.0, &|_, _| false);
        assert!(both.origin[0] <= -4000.0 && alone.origin[0] == 0.0, "{:?} {:?}", alone.origin, both.origin);
        let (a, b) = (layer_nodes_of(&alone, 64.0, 64.0), layer_nodes_of(&both, 64.0, 64.0));
        assert!(a.iter().any(|d| d[0] != 0.0), "the first stroke paints the layer");
        for (k, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "{} node {} ({}, {})", LIQUIFY_TOOLS[tool], k, k % 33, k / 33);
        }
    }

    #[test]
    fn liquify_warp_on_the_layer_stays_when_a_later_stroke_widens_the_mesh() {
        assert_domain_growth_keeps_layer_nodes("warp", 0.0);
    }

    #[test]
    fn liquify_turbulence_on_the_layer_stays_when_a_later_stroke_widens_the_mesh() {
        assert_domain_growth_keeps_layer_nodes("turbulence", 70.0);
    }

    #[test]
    fn liquify_earlier_strokes_of_every_tool_stay_when_a_later_stroke_widens_the_mesh() {
        // Several strokes of each tool, some leaving the layer, then a far zero-pressure point:
        // every node of the layer's own grid keeps its displacement.
        for t in 0..LIQUIFY_TOOLS.len() {
            let base = LiquifyStroke { tool: t, size: 6.0, pressure: 90.0, jitter: 70.0, clone_offset: [9.0, -5.0], points: vec![] };
            let strokes = vec![
                LiquifyStroke { tool: 0, points: vec![[-2000.0, 20.0], [40.0, 30.0], [70.0, 50.0]], ..base.clone() },
                LiquifyStroke { points: vec![[5.0, 60.0], [60.0, 2.0], [300.0, -400.0]], ..base.clone() },
                LiquifyStroke { size: 2.0, points: vec![[-1e6, 33.0], [1e6, 31.0]], ..base.clone() },
                LiquifyStroke { points: vec![[30.0, 30.0]], ..base.clone() },
            ];
            let widen = LiquifyStroke { pressure: 0.0, points: vec![[-3000.0, 32.0]], ..base.clone() };
            let alone = build_mesh(&strokes, 64.0, 64.0, &|x, _| x > 50.0);
            let mut more = strokes.clone();
            more.push(widen);
            let wide = build_mesh(&more, 64.0, 64.0, &|x, _| x > 50.0);
            assert!(wide.nx > alone.nx, "{}: the later stroke widens the mesh", LIQUIFY_TOOLS[t]);
            assert_eq!(layer_nodes_of(&alone, 64.0, 64.0), layer_nodes_of(&wide, 64.0, 64.0), "{}", LIQUIFY_TOOLS[t]);
        }
    }

    #[test]
    fn liquify_long_crossing_segment_keeps_its_layer_dabs_and_its_dab_budget() {
        // A segment crossing the whole layer from far off on both sides: on the layer the dabs go
        // every r/4 whatever the mesh, past it they are spread, and the segment never lays more
        // than its budget, whether the mesh is the layer's or the largest the layer can have.
        let r = 1.0;
        let (size, cell) = layer_grid(64.0, 64.0);
        let reach = |lo: [f64; 2], hi: [f64; 2]| ([lo[0] - r, lo[1] - r], [hi[0] + r, hi[1] + r]);
        let boxes = SegmentBoxes {
            layer: reach([0.0; 2], size.map(|v| (v / cell).ceil() * cell)),
            most: reach([0, 1].map(|i| -(axis_extra(size[i], cell) + cell)), [0, 1].map(|i| size[i] + axis_extra(size[i], cell) + cell)),
        };
        let (a, b) = ([-1e6, 32.0], [1e6, 32.0]);
        let lay = |mesh| {
            let mut out = vec![];
            segment_dabs(a, b, r, &boxes, mesh, &mut [0; 2], &mut out);
            out
        };
        let on_layer = lay(boxes.layer);
        let widest = lay(boxes.most);
        assert!(widest.len() <= MAX_SEGMENT_DABS && on_layer.len() <= MAX_SEGMENT_DABS, "{} {}", on_layer.len(), widest.len());
        let in_layer = |d: &&Dab| d.seed & OFF_LAYER_SEED == 0;
        let (l, w): (Vec<_>, Vec<_>) = (on_layer.iter().filter(in_layer).collect(), widest.iter().filter(in_layer).collect());
        assert_eq!(l.len(), w.len());
        for (p, q) in l.iter().zip(&w) {
            assert_eq!((p.at, p.mv, p.seed), (q.at, q.mv, q.seed));
        }
        // At most r/4 apart across the layer's box (-1..65), so the brush leaves no gap.
        assert!(l.windows(2).all(|p| (p[1].at[0] - p[0].at[0]) > 0.0 && (p[1].at[0] - p[0].at[0]) <= r * 0.25 + 1e-6));
        assert!(l[0].at[0] < -1.0 + r * 0.25 && l[l.len() - 1].at[0] > 65.0 - r * 0.25, "{} {}", l[0].at[0], l[l.len() - 1].at[0]);
        assert!(widest.len() > l.len() + 1000, "dabs past the layer too: {}", widest.len());
        // Past the layer they reach the far ends of the largest mesh.
        let xs = widest.iter().map(|d| d.at[0]);
        let (lo, hi) = xs.fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
        assert!(lo < boxes.most.0[0] + 4.0 && hi > boxes.most.1[0] - 4.0, "{lo} {hi}");
    }

    #[test]
    fn liquify_cache_keeps_a_big_layers_mesh_when_a_brush_crosses_its_edge() {
        let none = |_: f64, _: f64| false;
        let (w, h) = (10000.0, 7000.0);
        let mut c = MeshCache::default();
        // A size-64 Warp at x = 9990 reaches x = 10022: two more columns than the layer's 626 (cell 16).
        let edge =
            LiquifyStroke { tool: 0, size: 64.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![[9990.0, 100.0], [9995.0, 100.0]] };
        let m = Arc::new(build_mesh(&[edge], w, h, &none));
        assert_eq!((m.nx, m.ny), (628, 439));
        c.insert(1, &m);
        assert!(Arc::ptr_eq(&c.get(1).unwrap(), &m), "served from the cache");
        // A size-4000 brush past two corners reaches 2000 px (125 nodes) out on each side: still served.
        let wide = LiquifyStroke {
            size: 4000.0,
            points: vec![[-100.0, -100.0], [10100.0, 7100.0]],
            ..LiquifyStroke { tool: 0, size: 1.0, pressure: 100.0, jitter: 0.0, clone_offset: [0.0, 0.0], points: vec![] }
        };
        let g = Arc::new(build_mesh(&[wide], w, h, &none));
        assert!(g.nx > 628 + 100, "{}", g.nx);
        c.insert(2, &g);
        assert!(Arc::ptr_eq(&c.get(2).unwrap(), &g), "served from the cache");
        assert!(c.nodes <= MAX_CACHED_TOTAL_NODES);
    }

    #[test]
    fn liquify_mesh_domain_is_bounded() {
        // Hostile far points on every side keep the node count bounded and the layer covered.
        let layer = [64.0, 48.0];
        let huge = LiquifyStroke {
            tool: 0,
            size: 30.0,
            pressure: 100.0,
            jitter: 0.0,
            clone_offset: [0.0, 0.0],
            points: vec![[1e9, 1e9], [-1e9, -1e9], [f64::NAN, f64::INFINITY], [32.0, 24.0]],
        };
        let m = build_mesh(&[huge], layer[0], layer[1], &|_, _| false);
        assert!(m.nx <= MAX_MESH_NODES && m.ny <= MAX_MESH_NODES, "{}x{}", m.nx, m.ny);
        assert!(m.origin.iter().all(|o| o.is_finite() && *o <= 0.0), "{:?}", m.origin);
        let far = [m.origin[0] + (m.nx - 1) as f64 * m.cell, m.origin[1] + (m.ny - 1) as f64 * m.cell];
        assert!(far[0] >= layer[0] && far[1] >= layer[1], "the layer stays inside: {far:?}");
        assert!(m.d.iter().all(|d| d[0].is_finite() && d[1].is_finite()));
    }

    /// A textured frame panning right at 3 px per frame, captured with a rolling shutter: row
    /// `y` is exposed `(y / h − ½)` frames late (rate 100 %).
    fn texture(x: f64, y: f64) -> f32 {
        let a = ((x * 0.31).sin() * (y * 0.23).cos() + (x * 0.07 + y * 0.11).sin()) as f32;
        0.5 + 0.25 * a
    }
    fn rs_frame(f: f64, shutter: bool) -> Image {
        let (w, h) = (96u32, 64u32);
        crate::util::gen_image(w, h, |x, y| {
            let tau = if shutter { (y as f64 + 0.5) / h as f64 - 0.5 } else { 0.0 };
            let shift = 3.0 * (f + tau);
            let v = texture(x as f64 + 0.5 - shift, y as f64 + 0.5);
            [v, v, v, 1.0]
        })
    }
    struct Pan;
    impl EffectHost for Pan {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn self_at(&self, t: f64, _: usize) -> Option<Buf> {
            Some(Buf { img: rs_frame(t * 24.0, true), offset: [0.0; 2], scale: 1.0 })
        }
    }

    #[test]
    fn rolling_shutter_repair_unskews_a_pan() {
        let host = Pan;
        let env = EffectEnv { host: Some(&host), frame_rate: 24.0, ..Default::default() };
        let t = 5.0 / 24.0;
        let skewed = rs_frame(5.0, true);
        let truth = rs_frame(5.0, false);
        let err = |a: &Image| {
            let mut s = 0.0;
            let mut n = 0.0;
            for y in 4..60 {
                for x in 12..84 {
                    s += (a.get(x, y)[0] - truth.get(x, y)[0]).abs();
                    n += 1.0;
                }
            }
            s / n
        };
        for method in [0u32, 1] {
            let out = run_fx(
                "ec.distort.rollingshutterrepair",
                &[("rollingShutterRate", num(100.0)), ("advanced/method", Value::Enum(method))],
                skewed.clone(),
                t,
                env,
            );
            assert!(err(&out.img) < err(&skewed) * 0.4, "method {method}: {} vs {}", err(&out.img), err(&skewed));
            let again = run_fx(
                "ec.distort.rollingshutterrepair",
                &[("rollingShutterRate", num(100.0)), ("advanced/method", Value::Enum(method))],
                skewed.clone(),
                t,
                env,
            );
            assert_eq!(out.img.data, again.img.data);
        }
        // Pixel Motion Detail changes how many vectors Pixel Motion measures (and still repairs).
        let detail = |d: f64| {
            run_fx(
                "ec.distort.rollingshutterrepair",
                &[("rollingShutterRate", num(100.0)), ("advanced/method", Value::Enum(1)), ("advanced/pixelMotionDetail", num(d))],
                skewed.clone(),
                t,
                env,
            )
            .img
        };
        let (fine, coarse) = (detail(100.0), detail(0.0));
        assert_ne!(fine.data, coarse.data);
        assert!(err(&fine) < err(&skewed) * 0.5 && err(&coarse) < err(&skewed) * 0.5);
        let none = run_fx("ec.distort.rollingshutterrepair", &[], skewed.clone(), t, EffectEnv::default());
        assert_eq!(none.img.data, skewed.data);
    }
}
