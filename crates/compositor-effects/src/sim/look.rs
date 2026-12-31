//! How the CC particle systems' particles look over their life, shared by Particle Emitter 3D and
//! 2D: Opacity Map, Color Map (with Particle Emitter 3D's Custom Color Map) and the rotation of
//! the rotating particle types (Rotation Axis, Align To Direction; the spin itself, Initial and
//! Random Rotation and Rotation Speed, is Particle Emitter 3D's own).
//!
//! Every default reproduces how the particles looked before these controls existed, so saved
//! projects render unchanged.

use super::common::h;

/// Particle ▸ Opacity Map: opacity over the particle's life. The first is the quick fade in and
/// gentler fade out the particles always had.
pub(crate) const OPACITY_MAPS: [&str; 4] = ["Fade In and Out", "Constant", "Fade In", "Fade Out"];
/// Particle Emitter 3D's Particle ▸ Color Map: Birth Color to Death Color, or the five Custom
/// Color Map colours spread evenly over the life.
pub(crate) const COLOR_MAPS_PW: [&str; 2] = ["Birth to Death", "Custom"];
/// Particle Emitter 2D's Particle ▸ Color Map; "Origin" is the layer's colour under the
/// producer.
pub(crate) const COLOR_MAPS_PS2: [&str; 3] = ["Birth to Death", "Origin to Death", "Origin Constant"];
/// Particle ▸ Rotation Axis. Particles are drawn flat, so turning about X or Y shows as the
/// particle narrowing and widening (an approximation: it shrinks evenly).
pub(crate) const ROTATION_AXES: [&str; 4] = ["Z Axis", "X Axis", "Y Axis", "Random Axis"];
/// Particle ▸ Texture ▸ Texture Time: the texture layer's frame at the current time, or at the
/// time each particle was born.
pub(crate) const TEXTURE_TIMES: [&str; 2] = ["Current", "Birth"];

/// Opacity (0..1) at life fraction `u` (0 birth, 1 death) for Opacity Map option `map`.
pub(super) fn opacity_at(map: u32, u: f32) -> f32 {
    match map {
        1 => 1.0,
        2 => u,
        3 => 1.0 - u,
        _ => (u * 20.0).min(1.0) * ((1.0 - u) * 5.0).min(1.0),
    }
}

/// The Custom Color Map's colour at life fraction `u`: its five colours at 0, 25, 50, 75 and
/// 100 % of the life, blended linearly between.
pub(super) fn custom_color_at(stops: &[[f32; 4]; 5], u: f32) -> [f32; 3] {
    let x = (if u.is_finite() { u } else { 0.0 }).clamp(0.0, 1.0) * 4.0;
    let i = (x.floor() as usize).min(3);
    let f = x - i as f32;
    let (a, b) = (stops.get(i).copied().unwrap_or([1.0; 4]), stops.get(i + 1).copied().unwrap_or([1.0; 4]));
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
}

/// The custom colour map's colours of a Particle Emitter 3D instance.
pub(super) fn custom_stops(pr: &crate::Params) -> [[f32; 4]; 5] {
    ["colorAtBirth", "colorAt25", "colorAt50", "colorAt75", "colorAtDeath"].map(|id| pr.color(&format!("particle/customColorMap/{id}")))
}

/// The rotation controls of a particle system that change how a spinning sprite is drawn
/// (Particle Emitter 3D's Rotation Axis and Align To Direction).
#[derive(Clone, Copy, Debug)]
pub(super) struct Spin {
    axis: u32,
    align: bool,
}

impl Spin {
    /// Particle Emitter 3D's Rotation Axis and Texture ▸ Align To Direction.
    pub(super) fn from(pr: &crate::Params) -> Spin {
        Spin { axis: pr.e("particle/rotationAxis"), align: pr.b("particle/texture/alignToDirection") }
    }

    /// The spin particles always had (Particle Emitter 2D).
    pub(super) const DEFAULT: Spin = Spin { axis: 0, align: false };

    /// The in-plane angle (radians) of particle `id` at `age` seconds moving at screen velocity
    /// `v` with the default spin (2 radians per second from any starting angle), and the factor
    /// its size is drawn at.
    pub(super) fn at(&self, id: u32, age: f32, v: [f32; 2]) -> (f32, f32) {
        self.orient(id, (id % 628) as f32 * 0.01, age * 2.0, v)
    }

    /// The in-plane angle (radians) of particle `id` that starts at `start` and has turned by
    /// `turn` radians, moving at screen velocity `v`, and the factor its size is drawn at
    /// (turning about X or Y narrows it).
    pub(super) fn orient(&self, id: u32, start: f32, turn: f32, v: [f32; 2]) -> (f32, f32) {
        let axis = match self.axis {
            3 => (h(id, 21, 0x5eed) * 3.0) as u32 % 3,
            a => a,
        };
        if self.align {
            let a = if v[0] == 0.0 && v[1] == 0.0 { 0.0 } else { v[1].atan2(v[0]) };
            return (a, 1.0);
        }
        match axis {
            // About X or Y: the angle in the picture stays, the particle narrows to its edge.
            1 | 2 => (start, turn.cos().abs().max(0.1)),
            _ => (start + turn, 1.0),
        }
    }
}
