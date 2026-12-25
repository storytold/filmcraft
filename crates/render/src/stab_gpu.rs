//! Hook through which the graphics crate lends its device to the stabilizer analysis.
//!
//! Two stages of the analysis are pixel-dense work that runs on the GPU when a backend is
//! installed: the prefilter of the analysis frames ([`crate::vfx::smooth_gray`]) and the
//! photometric (ECC-like) refinement of each step ([`crate::track::refine_similarity`]). Both CPU
//! functions stay the reference and the fallback — without an installed backend (a test, the wasm
//! build, a machine without an adapter) the analysis runs exactly as before. Binaries that set up
//! a graphics device install the backend with [`install`]; `FILMCRAFT_STAB_GPU=0` turns the GPU
//! stages off for an A/B.

use std::sync::OnceLock;

use filmcraft_geom::{Affine, Vec2};

use crate::Image;
use crate::track::{Gray, Prepared};

/// The GPU implementations, as plain function pointers: the state (device, pipelines, buffers)
/// lives in the installing crate behind its own lazily created static.
pub struct StabGpu {
    /// `smooth_gray` on the GPU; `None` when the frame could not be put through (falls back).
    pub smooth_gray: fn(&Gray) -> Option<Gray>,
    /// The prefilter straight from the RGBA frame of the colour decode: luma + sRGB curve, then
    /// the seven prefilter passes on the device (D2, §7.21 of the plan). `None` when the stage is
    /// left on the CPU (`FILMCRAFT_STAB_GPU=0`/`=prefilter`); returning `None` falls back to
    /// `smooth_gray(&gray_of(frame))`.
    pub smooth_rgba: Option<fn(&Image) -> Option<Gray>>,
    /// `refine_similarity` on the GPU; `None` when the refinement cannot be trusted (the caller
    /// then runs the CPU refinement, exactly as when it returns `None` itself) — or when this
    /// stage is left on the CPU on purpose (`FILMCRAFT_STAB_GPU=prefilter`: with sixteen pair
    /// workers on one queue the GPU refinement waits longer than the CPU one takes, §7.10).
    pub refine_similarity: Option<fn(&Gray, &Gray, &[Vec2], Affine) -> Option<Affine>>,
    /// `track::features` (Shi–Tomasi corners of the frame inside the mask) on the GPU; `None`
    /// when this stage is left on the CPU (`FILMCRAFT_STAB_GPU=0` or `=prefilter`) — the hook
    /// itself is `None` when no backend is installed. Returning `None` from the call falls back
    /// to the CPU `features` for that pair.
    pub features: Option<fn(&Gray, &[Vec2], usize, f32) -> Option<Vec<[f32; 2]>>>,
    /// `track::track_pairs_cpu` (pyramidal LK forward and backward of the features, with the
    /// forward–backward check) on the GPU; `None` when this stage is left on the CPU
    /// (`FILMCRAFT_STAB_GPU=0` or `=prefilter`). Returning `None` falls back to the CPU function
    /// for that pair.
    pub lk_pairs: Option<fn(&Prepared, &Prepared, &[[f32; 2]]) -> Option<Vec<(Vec2, Vec2)>>>,
    /// The prefilter of one analysis frame into a resident GPU slot (D2, §11.4): the frame goes
    /// up as gray (6.5 MB), the seven prefilter passes run on the device into the slot the block
    /// stages read, and nothing comes back. Returns the slot id; `None` falls back to uploading
    /// the prepared gray frames per block.
    pub resident_frame: Option<fn(&Gray) -> Option<u64>>,
    /// The gray level of a resident frame (for the CPU fallbacks — a pair the batch refused, the
    /// dump; normally never called: the analysis keeps no CPU copy of a resident frame).
    pub resident_gray: Option<fn(u64) -> Option<Gray>>,
    /// The LK of a whole block of pairs in one submission: the base frames that take part (each
    /// distinct frame once), the pairs as indices into them, the features of each pair. `None`
    /// when this stage is left on the CPU; returning `None` sends the block down the per-pair
    /// path (`track::track_step`).
    pub lk_block: Option<LkBlockFn>,
    /// Features of a block of pairs in one submission: the same frames and pair indices as
    /// `lk_block` (one block token shared by the stages: the frames go up once, the first stage
    /// that runs uploads them), the mask, the feature count and the spacing. Per pair the picked
    /// points. `None` sends the block down the per-pair path.
    pub features_block: Option<FeaturesBlockFn>,
    /// Refinement of a block of pairs in one submission: frames and pair indices as above, the
    /// mask, and the initial affine of each pair (the fit). Per pair the refined similarity, or
    /// `None` when that pair's refinement cannot be trusted.
    pub refine_block: Option<RefineBlockFn>,
    /// Drops every resident-frame handle the backend handed out (called when a resident
    /// analysis ends, so its grids become evictable and the id metadata does not grow forever).
    pub release_resident: Option<fn()>,
    /// Whether a resident frame id is still usable (its grid exists and the backend is not
    /// latched `FAILED`), without downloading its pixels.
    pub resident_live: Option<fn(u64) -> bool>,
}

/// A frame of a block as the GPU stages see it: resident in the backend's frame buffer (the
/// analysis keeps its frames there, D2, §11.4 of the plan), or a plain gray frame to upload
/// (tests, a machine without the resident path).
pub enum BlockFrame<'a> {
    Gray(&'a Gray),
    Resident(u64),
}

/// See [`StabGpu::lk_block`]: per pair, the (start, tracked) matches that passed the
/// forward–backward check.
pub type LkBlockFn = fn(u64, &[BlockFrame<'_>], &[(usize, usize)], &[&[[f32; 2]]]) -> Option<Vec<Vec<(Vec2, Vec2)>>>;
/// See [`StabGpu::features_block`].
pub type FeaturesBlockFn = fn(u64, &[BlockFrame<'_>], &[(usize, usize)], &[Vec2], usize, f32) -> Option<Vec<Vec<[f32; 2]>>>;
/// See [`StabGpu::refine_block`].
pub type RefineBlockFn = fn(u64, &[BlockFrame<'_>], &[(usize, usize)], &[Vec2], &[Affine]) -> Option<Vec<Option<Affine>>>;

static INSTALLED: OnceLock<StabGpu> = OnceLock::new();

/// Install the backend; false when one was already installed (the first call wins).
pub fn install(gpu: StabGpu) -> bool {
    INSTALLED.set(gpu).is_ok()
}

/// Whether the GPU stages run: on unless `FILMCRAFT_STAB_GPU=0` (which keeps the whole analysis
/// on the CPU — the reference path and the A/B baseline).
fn switch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("FILMCRAFT_STAB_GPU").map_or(true, |v| v != "0"))
}

/// The installed backend, unless `FILMCRAFT_STAB_GPU=0` or none was installed.
pub fn get() -> Option<&'static StabGpu> {
    if !switch_on() {
        return None;
    }
    INSTALLED.get()
}
