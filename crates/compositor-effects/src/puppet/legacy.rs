//! The first Puppet solve and drawing, kept so rigs saved with it look the same when opened.
//!
//! Instances saved before the Solver Version parameter existed (see [`super::SOLVER_ORIGINAL`] and
//! `migrate::legacy_default`) render here: each moving pin holds its nearest mesh vertex, Mesh
//! Rotation Refinement gives up to 10 extra rigid-fit rounds (`refinement / 10`), the
//! two-step solve of Igarashi et al. fits rigid triangles, and the deformed triangles are drawn
//! straight with 2×2 coverage samples per pixel. New instances use the current solve.

use effectcraft_keyframe::Value;
use effectcraft_raster::Image;
use rayon::prelude::*;

use super::arap::{self, EdgeTarget, Handles, Sparse};
use super::{Mesh, Pin, PinKind, bary, depths, mesh_for, nearest, parse, starch_weights};
use crate::{Buf, EffectCtx, Params};

/// Extra rigid-fit rounds for the Mesh Rotation Refinement parameter.
pub(super) fn rounds(params: &Params) -> usize {
    (params.get("refinement").map(Value::as_f64).unwrap_or(20.0) / 10.0).round().clamp(0.0, 10.0) as usize
}

/// Solve the deformation of `mesh` for `pins`, each moving pin holding its nearest vertex.
pub(super) fn solve(mesh: &Mesh, pins: &[Pin], refine: usize) -> Vec<[f64; 2]> {
    let mut h = Handles::default();
    let mut adj: Vec<Vec<usize>> = vec![vec![]; mesh.verts.len()];
    for t in &mesh.tris {
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            if !adj[a].contains(&b) {
                adj[a].push(b);
            }
            if !adj[b].contains(&a) {
                adj[b].push(a);
            }
        }
    }
    let mut used = std::collections::HashSet::new();
    for p in pins {
        let Some(v) = nearest(&mesh.verts, p.rest) else { continue };
        let r = mesh.verts[v];
        if p.kind.moves() && used.insert(v) {
            h.fixed.push((v, [p.position[0] + r[0] - p.rest[0], p.position[1] + r[1] - p.rest[1]]));
        }
        if matches!(p.kind, PinKind::Advanced | PinKind::Bend) {
            let (s, c) = p.rotation.to_radians().sin_cos();
            for &j in &adj[v] {
                let e = [mesh.verts[j][0] - r[0], mesh.verts[j][1] - r[1]];
                let vec = [p.scale * (e[0] * c - e[1] * s), p.scale * (e[0] * s + e[1] * c)];
                h.edges.push(EdgeTarget { i: v, j, vec, weight: 10.0 });
            }
        }
    }
    if h.fixed.is_empty() && h.edges.is_empty() {
        return mesh.verts.clone();
    }
    let w = starch_weights(mesh, pins);
    deform(&mesh.verts, &mesh.tris, &w, &h, refine)
}

const REG: f64 = 1e-9;

/// Deform a mesh: `rest` vertices, CCW `tris` with per-triangle `weights` (1 = normal, larger =
/// stiffer), constraints (`h.points` unused), and `refine` extra rigid-fit iterations.
///
/// 1. **Similarity step.** Each triangle edge `(i, j)` expresses the third vertex `k` in the edge's
///    local frame; minimising the error of that relation over every triangle, with the pinned
///    vertices fixed, gives a deformation that is locally a similarity.
/// 2. **Scale-adjustment step.** Each triangle of the result is fitted with a rigid copy of its
///    rest shape ([`fit_rigid`]), and the positions minimise the difference between every
///    triangle's edge vectors and its fitted ones; extra rounds repeat this on its own result.
fn deform(rest: &[[f64; 2]], tris: &[[usize; 3]], weights: &[f64], h: &Handles, refine: usize) -> Vec<[f64; 2]> {
    let n = rest.len();
    if n == 0 {
        return vec![];
    }
    // Initial guess: rest translated by the mean handle displacement.
    let mut t = [0.0, 0.0];
    for (i, p) in &h.fixed {
        t[0] += p[0] - rest[*i][0];
        t[1] += p[1] - rest[*i][1];
    }
    if !h.fixed.is_empty() {
        t[0] /= h.fixed.len() as f64;
        t[1] /= h.fixed.len() as f64;
    }
    let x0: Vec<[f64; 2]> = rest.iter().map(|p| [p[0] + t[0], p[1] + t[1]]).collect();
    // One pin and no edge targets: every rotation and scale about the pin costs nothing, and the
    // regulariser that picks the translation is too weak to stop CG turning round-off into a
    // visible rotation (#313). The translation is the exact solution.
    if h.fixed.len() == 1 && h.edges.is_empty() {
        return x0;
    }
    let mut fixed = vec![false; n];
    for (i, _) in &h.fixed {
        fixed[*i] = true;
    }
    let w = |k: usize| weights.get(k).copied().unwrap_or(1.0);
    let scale2 = arap::mean_edge2(rest, tris).max(1e-12);

    // Step 1: similarity-invariant energy over 2n unknowns (x0, y0, x1, y1, …).
    let (mut a, mut b) = arap::similarity_system(rest, tris, weights, &h.edges);
    let reg = REG * scale2.recip().min(1.0);
    for i in 0..n {
        for c in 0..2 {
            a.add(2 * i + c, 2 * i + c, reg);
            b[2 * i + c] += reg * x0[i][c];
        }
    }
    let mut x: Vec<f64> = x0.iter().flat_map(|p| [p[0], p[1]]).collect();
    for (i, p) in &h.fixed {
        x[2 * i] = p[0];
        x[2 * i + 1] = p[1];
    }
    let free2: Vec<bool> = (0..2 * n).map(|k| !fixed[k / 2]).collect();
    arap::solve(&a, &b, &mut x, &free2);
    let mut cur: Vec<[f64; 2]> = (0..n).map(|i| [x[2 * i], x[2 * i + 1]]).collect();

    // Step 2: fit rigid triangles, then match edge vectors (x and y separately).
    let mut l = Sparse::new(n);
    for (k, t) in tris.iter().enumerate() {
        let wk = w(k);
        for (i, j) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            l.add(i, i, wk);
            l.add(j, j, wk);
            l.add(i, j, -wk);
            l.add(j, i, -wk);
        }
    }
    for e in &h.edges {
        l.add(e.i, e.i, e.weight);
        l.add(e.j, e.j, e.weight);
        l.add(e.i, e.j, -e.weight);
        l.add(e.j, e.i, -e.weight);
    }
    for i in 0..n {
        l.add(i, i, reg);
    }
    let free1: Vec<bool> = (0..n).map(|i| !fixed[i]).collect();
    for _ in 0..=refine {
        let mut bx = vec![0.0; n];
        let mut by = vec![0.0; n];
        for (k, t) in tris.iter().enumerate() {
            let wk = w(k);
            let f = fit_rigid([rest[t[0]], rest[t[1]], rest[t[2]]], [cur[t[0]], cur[t[1]], cur[t[2]]]);
            for (a2, b2) in [(0, 1), (1, 2), (2, 0)] {
                let (i, j) = (t[a2], t[b2]);
                let d = [f[b2][0] - f[a2][0], f[b2][1] - f[a2][1]];
                bx[j] += wk * d[0];
                bx[i] -= wk * d[0];
                by[j] += wk * d[1];
                by[i] -= wk * d[1];
            }
        }
        for e in &h.edges {
            bx[e.j] += e.weight * e.vec[0];
            bx[e.i] -= e.weight * e.vec[0];
            by[e.j] += e.weight * e.vec[1];
            by[e.i] -= e.weight * e.vec[1];
        }
        for i in 0..n {
            bx[i] += reg * x0[i][0];
            by[i] += reg * x0[i][1];
        }
        let mut xs: Vec<f64> = cur.iter().map(|p| p[0]).collect();
        let mut ys: Vec<f64> = cur.iter().map(|p| p[1]).collect();
        for (i, p) in &h.fixed {
            xs[*i] = p[0];
            ys[*i] = p[1];
        }
        arap::solve(&l, &bx, &mut xs, &free1);
        arap::solve(&l, &by, &mut ys, &free1);
        cur = (0..n).map(|i| [xs[i], ys[i]]).collect();
    }
    cur
}

/// Best rigid copy of triangle `rest` over triangle `cur` (rotation about the centroids).
fn fit_rigid(rest: [[f64; 2]; 3], cur: [[f64; 2]; 3]) -> [[f64; 2]; 3] {
    let cr = [(rest[0][0] + rest[1][0] + rest[2][0]) / 3.0, (rest[0][1] + rest[1][1] + rest[2][1]) / 3.0];
    let cc = [(cur[0][0] + cur[1][0] + cur[2][0]) / 3.0, (cur[0][1] + cur[1][1] + cur[2][1]) / 3.0];
    let (mut sd, mut sc) = (0.0, 0.0);
    for k in 0..3 {
        let p = [rest[k][0] - cr[0], rest[k][1] - cr[1]];
        let q = [cur[k][0] - cc[0], cur[k][1] - cc[1]];
        sd += p[0] * q[0] + p[1] * q[1];
        sc += p[0] * q[1] - p[1] * q[0];
    }
    let ang = sc.atan2(sd);
    let (s, c) = ang.sin_cos();
    let mut out = [[0.0; 2]; 3];
    for k in 0..3 {
        let p = [rest[k][0] - cr[0], rest[k][1] - cr[1]];
        out[k] = [cc[0] + p[0] * c - p[1] * s, cc[1] + p[0] * s + p[1] * c];
    }
    out
}

/// Draw the Puppet effect's meshes as the first version did.
pub(super) fn render(ctx: &EffectCtx, buf: Buf) -> Buf {
    let meshes = parse(ctx.params);
    if meshes.is_empty() {
        return buf;
    }
    let refine = rounds(ctx.params);
    // Triangles of every mesh in pixel space: (rest px, deformed px, depth).
    let mut tris: Vec<([[f64; 2]; 3], [[f64; 2]; 3], f64)> = vec![];
    let px = |q: [f64; 2]| [q[0] * buf.scale + buf.offset[0], q[1] * buf.scale + buf.offset[1]];
    for m in &meshes {
        let mesh = mesh_for(&buf, m);
        if mesh.tris.is_empty() {
            continue;
        }
        let def = solve(&mesh, &m.pins, refine);
        let dep = depths(&mesh, &m.pins);
        for (k, t) in mesh.tris.iter().enumerate() {
            let (Some(a), Some(b), Some(c), Some(d)) = (def.get(t[0]), def.get(t[1]), def.get(t[2]), dep.get(k)) else { continue };
            let d3 = [px(*a), px(*b), px(*c)];
            // A pin position that isn't a number draws nothing.
            if d3.iter().flatten().any(|x| !x.is_finite()) {
                continue;
            }
            let r = [px(mesh.verts[t[0]]), px(mesh.verts[t[1]]), px(mesh.verts[t[2]])];
            tris.push((r, d3, *d));
        }
    }
    if tris.is_empty() {
        return buf;
    }
    // Stable sort: back to front.
    tris.sort_by(|a, b| a.2.total_cmp(&b.2));
    rasterize(&buf, &tris)
}

/// Texture-map `buf` through triangles (rest px → deformed px), back to front.
fn rasterize(buf: &Buf, tris: &[([[f64; 2]; 3], [[f64; 2]; 3], f64)]) -> Buf {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (_, d, _) in tris {
        for p in d {
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
    }
    let ox = (x0.floor() as i64).saturating_sub(1);
    let oy = (y0.floor() as i64).saturating_sub(1);
    let w = (x1.ceil() as i64).saturating_add(1).saturating_sub(ox).clamp(1, 16384) as u32;
    let h = (y1.ceil() as i64).saturating_add(1).saturating_sub(oy).clamp(1, 16384) as u32;
    let mut out = Image::new(w, h);
    // Triangle y-ranges for row bucketing.
    let ranges: Vec<(f64, f64)> = tris.iter().map(|(_, d, _)| (d[0][1].min(d[1][1]).min(d[2][1]), d[0][1].max(d[1][1]).max(d[2][1]))).collect();
    const SUB: [[f64; 2]; 4] = [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]];
    out.rows_mut().for_each(|(row, line)| {
        let y = oy.saturating_add(row as i64) as f64;
        let n = line.len();
        let mut cover = vec![0u8; n];
        let mut center: Vec<Option<usize>> = vec![None; n];
        let mut any: Vec<Option<usize>> = vec![None; n];
        for (k, ((_, d, _), (ya, yb))) in tris.iter().zip(&ranges).enumerate() {
            if *yb < y || *ya > y + 1.0 {
                continue;
            }
            let xa = ((d[0][0].min(d[1][0]).min(d[2][0]).floor() as i64).saturating_sub(ox).max(0) as usize).min(n);
            let xb = ((d[0][0].max(d[1][0]).max(d[2][0]).ceil() as i64).saturating_sub(ox).saturating_add(1).max(0) as usize).min(n);
            for (i, ((cv, ce), an)) in cover.iter_mut().zip(center.iter_mut()).zip(any.iter_mut()).enumerate().take(xb).skip(xa) {
                let x = ox.saturating_add(i as i64) as f64;
                for (s, o) in SUB.iter().enumerate() {
                    if let Some(l) = bary(d[0], d[1], d[2], [x + o[0], y + o[1]])
                        && l.iter().all(|v| *v >= -1e-9)
                    {
                        *cv |= 1 << s;
                        *an = Some(k);
                    }
                }
                if let Some(l) = bary(d[0], d[1], d[2], [x + 0.5, y + 0.5])
                    && l.iter().all(|v| *v >= -1e-9)
                {
                    *ce = Some(k);
                }
            }
        }
        for (i, px) in line.iter_mut().enumerate() {
            let (Some(cv), Some(ce), Some(an)) = (cover.get(i), center.get(i), any.get(i)) else { continue };
            let c = cv.count_ones();
            let Some(k) = ce.or(*an) else { continue };
            if c == 0 && ce.is_none() {
                continue;
            }
            let Some((r, d, _)) = tris.get(k) else { continue };
            let p = [ox.saturating_add(i as i64) as f64 + 0.5, y + 0.5];
            let Some(l) = bary(d[0], d[1], d[2], p) else { continue };
            let src = [l[0] * r[0][0] + l[1] * r[1][0] + l[2] * r[2][0], l[0] * r[0][1] + l[1] * r[1][1] + l[2] * r[2][1]];
            let s = buf.img.sample_bilinear(src[0], src[1]);
            let cov = if ce.is_some() && c == 4 { 1.0 } else { c.max(1) as f32 / 4.0 };
            *px = [s[0] * cov, s[1] * cov, s[2] * cov, s[3] * cov];
        }
    });
    Buf { img: out, offset: [buf.offset[0] - ox as f64, buf.offset[1] - oy as f64], scale: buf.scale }
}
