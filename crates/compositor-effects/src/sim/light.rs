//! The Light group shared by Liquid Particles and Water Ripples: Using (the effect's own light
//! or the composition's), Light Type (distant or point), Light Position.

use super::common::fd;
use super::{Buf, EffectCtx};

/// Light ▸ Using.
pub(crate) const LIGHT_USING: [&str; 2] = ["Effect Light", "Comp Lights"];
/// Light ▸ Light Type (of the effect's own light).
pub(crate) const LIGHT_TYPES: [&str; 2] = ["Distant Light", "Point Light"];

/// Where a surface lit by Liquid Particles / Water Ripples sees its light from. Vectors are in
/// buffer pixels with z towards the viewer (the surface is the z = 0 plane).
#[derive(Clone, Copy, Debug)]
pub(super) enum SimLight {
    /// The same unit direction towards the light everywhere.
    Distant([f32; 3]),
    /// A light at this point.
    Point([f32; 3]),
    /// Nothing lights the surface (Comp Lights with no light in the composition).
    Unlit,
}

impl SimLight {
    /// The light of an instance and its colour. `distant` is the effect's own distant light
    /// direction (each effect reads Light Direction its own way); Light Height lifts the point
    /// light off the layer by up to the layer's larger side.
    pub(super) fn from(ctx: &EffectCtx, b: &Buf, distant: [f32; 3]) -> (SimLight, [f32; 3]) {
        let pr = ctx.params;
        let lc = pr.color("light/lightColor");
        let color = [lc[0], lc[1], lc[2]];
        let s = b.scale;
        if pr.e("light/using") == 1 {
            return match ctx.env.host.and_then(|h| h.comp_scene()).and_then(|sc| sc.light) {
                Some(l) if l.kind == 0 => {
                    let d = [-l.dir[0] as f32, -l.dir[1] as f32, l.dir[2] as f32];
                    (SimLight::Distant(norm(d)), l.color)
                }
                Some(l) if l.kind == 1 => {
                    let p = [(l.pos[0] * s + b.offset[0]) as f32, (l.pos[1] * s + b.offset[1]) as f32, (-l.pos[2] * s) as f32];
                    (if p.iter().all(|v| v.is_finite()) { SimLight::Point(p) } else { SimLight::Unlit }, l.color)
                }
                _ => (SimLight::Unlit, color),
            };
        }
        if pr.e("light/lightType") == 1 {
            let [lw, lh] = ctx.layer_size;
            let at = pr.get("light/lightPosition").map(|v| v.as_vec2()).unwrap_or([lw * 0.25, lh * 0.25]);
            let (x, y) = b.to_px(at);
            let z = fd(pr, "light/lightHeight", 50.0) / 100.0 * lw.max(lh) * s;
            let p = [x as f32, y as f32, z as f32];
            if p.iter().all(|v| v.is_finite()) {
                return (SimLight::Point(p), color);
            }
        }
        (SimLight::Distant(distant), color)
    }

    /// The unit direction towards the light from buffer pixel (`x`, `y`) on the surface; `None`
    /// when unlit.
    pub(super) fn towards(&self, x: f32, y: f32) -> Option<[f32; 3]> {
        match *self {
            SimLight::Distant(d) => Some(d),
            SimLight::Point(p) => Some(norm([p[0] - x, p[1] - y, p[2]])),
            SimLight::Unlit => None,
        }
    }
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-9 && l.is_finite() { [v[0] / l, v[1] / l, v[2] / l] } else { [0.0, 0.0, 1.0] }
}
