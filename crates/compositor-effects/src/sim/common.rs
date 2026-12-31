use super::{EffectSpec, Value, hash1};
pub(crate) use crate::{pct, pt};

pub(crate) fn spec(id: &'static str, name: &'static str, params: Vec<crate::ParamSpec>, render: crate::RenderFn) -> EffectSpec {
    EffectSpec { id, name, category: "Simulation", params, render, gpu: false, float: true }
}

/// Deterministic hash → [0, 1).
#[inline]
pub(crate) fn h(i: u32, k: u32, seed: u32) -> f32 {
    hash1(i, k, seed)
}

/// Signed hash → [-1, 1).
#[inline]
pub(crate) fn hs(i: u32, k: u32, seed: u32) -> f32 {
    hash1(i, k, seed) * 2.0 - 1.0
}

/// Parameter `id` as a finite number, else `d` (missing in a hand-built parameter set, or not
/// finite).
pub(crate) fn fd(pr: &crate::Params, id: &str, d: f64) -> f64 {
    pr.get(id).map(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(d)
}

/// Checkbox `id`, else `d` when missing.
pub(crate) fn bd(pr: &crate::Params, id: &str, d: bool) -> bool {
    pr.get(id).map_or(d, Value::as_bool)
}
