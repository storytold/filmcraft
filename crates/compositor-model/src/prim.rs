//! Parametric primitives (Layer ▸ New ▸ Cube/Sphere/Plane/Torus/Cone/Cylinder), built by
//! `craft-mesh-ops` (storytold/craft-libs).
//!
//! Meshes are built in model space (+Y up, counter-clockwise front faces, like glTF), centred
//! on the origin, in pixels, with normals, UVs (0..1 across each face/around each surface) and
//! tangents.

use craft_mesh_ops::primitives::try_shape;
/// The shapes [`mesh`] builds and their sizes; [`mesh`] says which values it takes.
pub use craft_mesh_ops::primitives::{ShapeKind, ShapeParams};

use crate::{Material, Mesh, Model, Primitive, Result, perr};

/// Most segments around a primitive, and most rings of a sphere or sides of a torus's tube.
pub const MAX_SEGMENTS: usize = 512;

/// The mesh of a primitive. Negative dimensions count as positive, and `segments` and `rings`
/// are clamped to at least 3 (2 for a sphere's rings) and at most [`MAX_SEGMENTS`].
///
/// Errors: a non-finite dimension, and one so large that the mesh overflows `f32`.
pub fn mesh(kind: ShapeKind, p: &ShapeParams) -> Result<Primitive> {
    let least_rings = if kind == ShapeKind::Sphere { 2 } else { 3 };
    if !(p.size.iter().all(|v| v.is_finite()) && p.radius.is_finite() && p.tube.is_finite() && p.height.is_finite()) {
        return Err(perr("primitive: a dimension is not a finite number"));
    }
    let mut p = ShapeParams {
        size: p.size.map(|v| v.abs().max(1e-3)),
        radius: p.radius.abs().max(1e-3),
        tube: p.tube.abs().max(1e-3),
        height: p.height.abs().max(1e-3),
        segments: p.segments.clamp(3, MAX_SEGMENTS),
        rings: p.rings.clamp(least_rings, MAX_SEGMENTS),
    };
    // The craft-libs revision this workspace pins has no best-effort shape options yet:
    // keep the sliders inside the range that builder accepts instead of failing on a zero
    // dimension or a torus tube wider than its ring.
    p.tube = p.tube.min(p.radius * 0.99);
    let m = try_shape(kind, &p).map_err(|e| perr(format!("primitive: {e}")))?;
    let mut out = Primitive {
        positions: m.positions.iter().map(|v| v.to_array()).collect(),
        normals: m.normals.iter().map(|v| v.to_array()).collect(),
        uvs: m.uvs.iter().map(|v| v.to_array()).collect(),
        indices: m.indices,
        material: Some(0),
        ..Primitive::default()
    };
    out.compute_tangents();
    Ok(out)
}

/// A primitive as a model of one mesh, `name`, with one material.
///
/// Errors: those of [`mesh`].
pub fn model(name: &str, kind: ShapeKind, p: &ShapeParams, material: Material) -> Result<Model> {
    let mut material = material;
    if kind == ShapeKind::Plane {
        material.double_sided = true;
    }
    Ok(Model::single(Mesh { name: name.to_string(), primitives: vec![mesh(kind, p)?] }, vec![material]))
}
