//! The EffectCraft compositor (CPU reference path).
//!
//! `Renderer::comp_frame` renders a composition at a time:
//! bottom-to-top over visible layers → **source** (solid, footage, text, shapes, precomp) →
//! **masks** → **effects** → **transform** (2D affine or 3D projective through the active camera,
//! with motion blur sub-samples) → **track matte** → **blend** with the layer's mode and opacity.
//! Adjustment layers run their effects on everything below, limited by their own bounds/masks.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod audio;
pub mod auto;
pub mod cache;
pub mod color;
pub mod disk_cache;
use color::Region;
pub mod eval;
pub mod masks;
pub mod memory;
pub mod passes;
pub mod reads;
pub mod shapes;
pub mod styles;
pub mod text;
pub mod three_d;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use auto::{AutoKey, AutoPick, AutoTicket};
pub use cache::{CacheStats, LayerCache, LayerStore, PrefetchStore};
use effectcraft_color::BlendMode;
use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels, Params};
use effectcraft_geom::{Mat3, Mat4, vec2};
use effectcraft_project::{Comp, Footage, FootageKind, FrameBlend, GroupKind, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, Quality, Sampling};
pub use effectcraft_raster::Image;
use effectcraft_raster::{WarpOpts, composite_warp_changed};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
pub use eval::{EvalCtx, ExprHost, effect_bounds, source_effect_bounds, source_size};
use rayon::prelude::*;

mod accel;
mod footage;
mod footage_view;
mod frames;
mod fx_host;
mod layers;
mod opts;
mod pipeline;

pub use accel::{Accelerator, Backend, FrameMemory, FxStep, FxTarget};
pub use footage::{
    CancellableFootage, FloatCurve, FootageSource, LocalizeConfig, LocalizeReport, NoFootage, RenderRead, continuously_rasterised, is_vector_footage,
    missing_item_problem, vector_fit,
};
pub use footage_view::FootageView;
pub use frames::{
    adaptive_samples, blend_frames, cineon_frame, content_bounds, extended_region, field_frame, footage_analysis_frame, frame_position, frame_size,
    interpret_pixels, kurbo_path, mix_window, render_frame, roi_inside,
};
#[cfg(test)]
use fx_host::FxHost;
use fx_host::MAX_FX_DEPTH;
pub(crate) use fx_host::comp_scene;
pub use fx_host::essential_overrides;
pub use layers::{Placement, StyledLayer, StyledPlacement};
pub(crate) use opts::Collapse3d;
pub use opts::{LayerTiming, RenderOpts};
use opts::{MAX_THROUGH, Through};
pub use pipeline::{Collapsed, FootagePicture, MediaOverride, PropertyOverride};

/// The deepest nested comp whose precomp layers still collapse their transformations: a layer
/// with Collapse Transformations in a comp nested deeper than this is rendered flattened.
pub const MAX_COLLAPSE_DEPTH: usize = 12;

pub struct Renderer<'a> {
    frame_lookup: Option<&'a eval::FrameLookup<'a>>,
    /// First failed vector draw with no usable fallback, or required movie (footage, movie
    /// proxy or composition proxy) that gave no frame, shared by the frames and nested
    /// renderers of a strict export. Preview leaves this unset.
    pub vector_failure: Option<&'a std::sync::OnceLock<String>>,
    pub project: &'a Project,
    cycle_checks: Option<&'a pipeline::CycleChecks>,
    pub footage: &'a dyn FootageSource,
    pub expr: Option<&'a dyn ExprHost>,
    pub opts: RenderOpts,
    /// Processed-layer cache shared across frames (see [`cache`]). `None` renders everything.
    pub cache: Option<&'a LayerCache>,
    /// Where the source files this render reads are noted (see [`reads`]): the frame's own,
    /// from the footage source and from the buffers the layer cache serves. `None` records
    /// nothing for the frame (buffers kept in the layer cache still record theirs).
    pub reads: Option<&'a reads::ReadLog>,
    /// Warn once about a stale Object Matte in this frame or across one export job.
    pub object_matte_warning: Option<&'a std::sync::Once>,
    /// Optional per-layer timing sink (`frame --bench` / perf readouts).
    pub profile: Option<&'a std::sync::Mutex<Vec<LayerTiming>>>,
    /// GPU backend used when [`RenderOpts::backend`] asks for it.
    pub accel: Option<&'a dyn Accelerator>,
    /// Current nesting depth (precomp recursion guard).
    depth: usize,
    /// The project's colour pipeline (bit depth, working space, linear blending).
    pub(crate) pipe: color::Pipe,
    /// Collapsed precomp being drawn into its parent: nested comp pixels → parent comp pixels
    /// (before the output scale).
    outer: Option<Mat3>,
    /// Opacity of the collapsed precomp layers this comp is drawn through.
    opacity_mul: f32,
    /// Collapsed precomp: nested 3D layers join the parent's 3D space.
    pub(crate) collapse3d: Option<Collapse3d<'a>>,
    /// Switches inherited from where this comp is rendered (see
    /// [`RenderOpts::nested_switches`]; `None` at the top level or with that option off): the
    /// worst quality of the precomp layers above, and the containing comp's effective Enable
    /// Motion Blur switch, which this comp follows instead of its own.
    pub(crate) inherited: Option<(Quality, bool)>,
    /// Classic 3D depth of field is left to an accelerator ([`three_d::Plane3d::dof`]).
    pub(crate) defer_dof: bool,
    /// This renderer draws into the top-level frame's canvas (the top comp, or a collapsed
    /// precomp drawn straight into it): the region of interest's offset applies.
    top: bool,
    /// The collapsed precomp layers this comp is drawn through, outermost first: motion blur
    /// re-evaluates their transforms at each sub-sample (see [`Renderer::buf_matrix_at`]).
    through: [Option<Through<'a>>; MAX_THROUGH],
    /// More collapsed levels than [`MAX_THROUGH`]: their motion is not blurred.
    through_lost: bool,
    /// Layer-space consumers must not use the viewport raster optimization.
    pub(crate) whole_raster: bool,
    /// Original masked source of one correlated child/outer shutter sample. Only this layer may use it.
    paired_effect_source: Option<(ItemId, u64, Tick, &'a Buf)>,
}

#[cfg(test)]
mod tests;
