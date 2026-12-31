//! Extruded, bevelled meshes from 2D outlines (Advanced 3D text and shape layers' Geometry
//! Options: Bevel Style, Bevel Depth, Hole Bevel Depth, Extrusion Depth), built by
//! `craft-mesh-ops` (storytold/craft-libs).
//!
//! Input outlines are closed polylines in layer space (x right, y down). The mesh is in layer
//! space too: the front cap lies on the layer plane (z = 0, facing the camera, −z), the back cap
//! at z = depth. Glyph and stroke outlines can cross, touch or fold under a wide bevel, so the
//! best-effort builders are used: they draw such outlines too.

/// The outlines and settings [`extrude`] and [`extrude_surfaces`] take, the surfaces they name and
/// the distance between two stacked paints.
pub use craft_mesh_ops::outline::{BevelStyle, ExtrudeParams, Outline, OutlineSurface, STACK_GAP};
use craft_mesh_ops::outline::{OutlineMesh, extrude_stacked, extrude_surfaces_stacked, group_largest_contours};
/// Most contours grouped into outlines; the smallest are dropped.
pub use craft_mesh_ops::triangulate::MAX_OUTLINE_CONTOURS as MAX_CONTOURS;

use crate::{Primitive, Result, perr};

/// The bevel style at index `i` of the Bevel Style menu; no bevel past its end.
pub fn bevel_style(i: u32) -> BevelStyle {
    BevelStyle::ALL.get(i as usize).copied().unwrap_or_default()
}

/// Group closed contours into outlines by nesting depth (even depth = outer, odd = hole of the
/// innermost containing outer contour). Degenerate contours are dropped, as are the smallest
/// past [`MAX_CONTOURS`] (a kept hole always keeps its larger container).
///
/// Errors: a non-finite point, and input past `craft-mesh-ops`' point, extent and work limits.
pub fn group_contours(contours: &[Vec<[f64; 2]>]) -> Result<Vec<Outline>> {
    let outlines = group_largest_contours(contours).map_err(|e| perr(format!("outlines: {e}")))?;
    if contours.len() > MAX_CONTOURS && outlines.iter().map(|o| 1 + o.holes.len()).sum::<usize>() >= MAX_CONTOURS {
        log::warn!("model: {} contours, grouping the {MAX_CONTOURS} largest", contours.len());
    }
    Ok(outlines)
}

/// The extruded mesh of outlines (one primitive, material 0) at stacking level `level` (0 = bottom
/// paint of the layer): the mesh sits `level ×` [`STACK_GAP`] towards the camera (−z).
///
/// Paint drawn later (a stroke over its fill, an upper shape group) takes a higher level, so
/// coplanar front caps never fight in the depth buffer and the stacking order of the 2D layer is
/// kept.
///
/// Errors: a non-finite outline, a parameter that is not a number, an infinite depth, and a mesh
/// past `craft-mesh-ops`' size limits. Any other parameter counts as the nearest one in range.
pub fn extrude(outlines: &[Outline], p: &ExtrudeParams, level: usize) -> Result<Primitive> {
    let mut p = in_range(p);
    let mut last = None;
    for attempt in 0..9 {
        match extrude_stacked(outlines, &p, level) {
            Ok(m) => return Ok(primitive(m)),
            Err(e) => {
                // The pinned craft-libs builder rejects a bevel wider than a thin stroke or
                // folded outline; narrow it step by step (then drop the bevel) instead of
                // failing the whole glyph/shape layer, as the best-effort builder upstream does.
                let text = e.to_string();
                if !(text.contains("bevel is too wide") || text.contains("turns inside out") || text.contains("band triangle")) {
                    return Err(perr(format!("extrusion: {e}")));
                }
                last = Some(e);
                if attempt < 8 {
                    p.bevel_depth *= 0.5;
                } else {
                    p.bevel = BevelStyle::None;
                    p.bevel_depth = 0.0;
                }
            }
        }
    }
    Err(perr(format!("extrusion: {}", last.map(|e| e.to_string()).unwrap_or_default())))
}

/// [`extrude`] split by the surfaces After Effects colours and shades separately (the Front /
/// Bevel / Side / Back material groups): one primitive (material 0) per [`OutlineSurface`], in
/// [`OutlineSurface::ALL`] order. Together they hold the same triangles as [`extrude`].
pub fn extrude_surfaces(outlines: &[Outline], p: &ExtrudeParams, level: usize) -> Result<[Primitive; 4]> {
    let mut p = in_range(p);
    let mut last = None;
    for attempt in 0..9 {
        match extrude_surfaces_stacked(outlines, &p, level) {
            Ok(m) => return Ok(m.map(primitive)),
            Err(e) => {
                let text = e.to_string();
                if !(text.contains("bevel is too wide") || text.contains("turns inside out") || text.contains("band triangle")) {
                    return Err(perr(format!("extrusion: {e}")));
                }
                last = Some(e);
                if attempt < 8 {
                    p.bevel_depth *= 0.5;
                } else {
                    p.bevel = BevelStyle::None;
                    p.bevel_depth = 0.0;
                }
            }
        }
    }
    Err(perr(format!("extrusion: {}", last.map(|e| e.to_string()).unwrap_or_default())))
}

/// `p` with its depth, bevel and hole bevel brought into the ranges `craft-mesh-ops` accepts. The
/// builder limits each contour's bevel to half the extrusion, a hole's after its share is taken.
/// An infinite bevel is therefore built at that limit.
fn in_range(p: &ExtrudeParams) -> ExtrudeParams {
    let bevel_depth = p.bevel_depth.clamp(0.0, f64::MAX);
    ExtrudeParams { bevel: p.bevel, bevel_depth, hole_bevel: p.hole_bevel.clamp(0.0, 1.0), depth: p.depth.clamp(1e-3, f64::INFINITY) }
}

fn primitive(m: OutlineMesh) -> Primitive {
    Primitive { positions: m.positions, normals: m.normals, uvs: m.uvs, indices: m.indices, material: Some(0), ..Primitive::default() }
}
