//! Frame plans for the GPU compositor.
//!
//! [`plan_frame`] resolves what is visible at a time into a list of layers the GPU can draw
//! directly: a decoded source frame (YUV planes or RGBA), the matrix from source pixels to output
//! pixels, an opacity and a blend mode (all 27 of [`Blend`] are composited by the GPU). A media
//! clip or tightly cropped graphic whose effects can run on the GPU ([`crate::gpufx`]) carries
//! them as a [`LayerFx`]: their parameters evaluated at the frame's time, run by the GPU on the
//! clip's working image before Motion places it, in the CPU's order (effects → Motion → Opacity /
//! blend). Anything the shaders don't cover yet — other standard effects, masks, adjustment
//! layers other than [`PlanStep::Adjust`]'s, nested sequences, transitions other than dissolves,
//! dips and Push — is rendered on the CPU for that layer (or the whole frame) and handed over as a
//! pre-composited image, so the GPU path is always exact with respect to the CPU reference.
//!
//! A Push transition is planned as ordered [`PlanStep`] operations on isolated clip inputs: each
//! side is drawn into its own image, the two are pushed together, and the result is composited (Normal) over
//! the canvas of the lower tracks, which is preserved for the blends above it. An adjustment layer
//! is a [`PlanStep::Adjust`] on the canvas of the tracks below it. [`execute_cpu`] runs the same
//! steps on the CPU and is the reference.

use std::sync::Arc;

use filmcraft_frame::VideoFrame;
use filmcraft_geom::Affine;
use filmcraft_media::{FrameRequest, SharedSource};
use filmcraft_project::{ItemId, ItemKind, Project, Sequence, TrackItem};
use filmcraft_time::Tick;

use crate::gpufx::FxOp;
use crate::{Blend, RenderOptions, SourceProvider, motion_matrix, output_size};

/// A GPU frame plan retains every resolved source frame. Nested sequences may share the same
/// child sequence many times, so recursion depth alone does not bound this expansion.
const MAX_PLAN_LAYERS: usize = 4096;

/// One layer for the GPU, bottom to top.
#[derive(Clone)]
pub struct PlanLayer {
    pub frame: Arc<VideoFrame>,
    /// Maps frame pixels (0..w, 0..h) to output pixels — or, with [`fx`](Self::fx), working-image
    /// pixels (0..fx.size).
    pub matrix: Affine,
    pub opacity: f32,
    /// How the layer combines with what is under it ([`crate::blend::composite`]).
    pub blend: Blend,
    /// Standard effects to run on the frame before it is placed (None: draw the frame directly).
    pub fx: Option<Arc<LayerFx>>,
    /// Colour management of a Y'CbCr frame that needs more than the default decode (HDR, BT.2020,
    /// P3 media on a Rec. 709 sequence; [`crate::colorman::gpu_input`]): run on the GPU as on the
    /// CPU. None: the default decode.
    pub input: Option<Arc<filmcraft_color::InputTransform>>,
}

/// The GPU effect stage of a layer: the frame is decoded into a working image of `size` (the
/// frame box-decimated by `decimation`, as the CPU decodes it, then turned clockwise by `turns`
/// quarter turns), `ops` run on it in order, and the result is placed with the layer's matrix,
/// opacity and blend mode.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerFx {
    pub size: (u32, u32),
    pub decimation: u32,
    /// The container's display rotation, left to this stage (see [`MediaSource::video_frame_unturned`]).
    ///
    /// [`MediaSource::video_frame_unturned`]: filmcraft_media::MediaSource::video_frame_unturned
    pub turns: u8,
    pub ops: Vec<FxOp>,
}

impl PlanLayer {
    /// A layer drawing `frame` directly.
    pub fn new(frame: Arc<VideoFrame>, matrix: Affine, opacity: f32, blend: Blend) -> Self {
        Self { frame, matrix, opacity, blend, fx: None, input: None }
    }

    /// Size of the picture the matrix places: the working image with effects, else the frame.
    pub fn size(&self) -> (u32, u32) {
        match &self.fx {
            Some(fx) => fx.size,
            None => (self.frame.width, self.frame.height),
        }
    }
}

#[derive(Clone)]
pub enum FramePlan {
    /// Draw these layers over black.
    Layers { width: usize, height: usize, layers: Vec<PlanLayer> },
    /// Ordered layer runs and two-input operations; each step composites onto the same canvas.
    Composite { width: usize, height: usize, steps: Vec<PlanStep> },
    /// The CPU produced the final image (fallback).
    Image(crate::Image),
}

#[derive(Clone)]
pub enum PlanStep {
    Layers(Vec<PlanLayer>),
    /// Inputs are isolated clip canvases; the transition result composites over lower tracks.
    Transition {
        inputs: [Vec<PlanLayer>; 2],
        effect: filmcraft_project::EffectInstance,
        progress: f32,
        scale: f32,
        blend: Blend,
    },
    /// An adjustment layer: `ops` run on the whole canvas of the tracks below, and the result
    /// replaces it (full frame, opacity 100 %, Normal, no masks: anything else plans the frame on
    /// the CPU).
    Adjust {
        ops: Vec<FxOp>,
    },
}

/// What the device that composites a plan can run. [`plan_frame`] plans a frame with a step the
/// device can't run as one CPU image, on the thread that plans it, instead of leaving the
/// compositor to fall back to the CPU while it draws (the UI thread for a monitor, a renderer slot
/// for an export). The monitor and the export can composite on different GPUs, so each passes its
/// own; a cache of plans keys them by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceCaps {
    /// Texture limit for adjustment layers and graphic clip effects, 0 without an effect stage.
    pub adjust_side: u32,
    pub resident_nv12: bool,
}

impl DeviceCaps {
    /// A device without an effect stage: a frame with an adjustment layer plans on the CPU.
    pub const NONE: Self = Self { adjust_side: 0, resident_nv12: false };
    /// A device that runs every step ([`execute_cpu`] does).
    pub const ALL: Self = Self { adjust_side: u32::MAX, resident_nv12: false };

    /// Whether a `w`×`h` adjustment or graphic fits the device effect stage.
    pub fn adjusts(self, w: usize, h: usize) -> bool {
        w.max(h) <= self.adjust_side as usize
    }
}

#[derive(Default)]
struct PlanStack {
    steps: Vec<PlanStep>,
    exhausted: bool,
    /// Something at this time only the CPU renderer draws (an adjustment layer the GPU can't run):
    /// the whole frame goes to it, as when `exhausted`.
    cpu_only: bool,
    /// Layers held in `steps`, kept as they are pushed so the cap check stays O(1).
    layers: usize,
}

impl PlanStack {
    fn layer_count(&self) -> usize {
        self.layers
    }

    fn push(&mut self, layer: PlanLayer) {
        if self.exhausted {
            return;
        }
        if self.layer_count() >= MAX_PLAN_LAYERS {
            self.exhausted = true;
            return;
        }
        if let Some(PlanStep::Layers(layers)) = self.steps.last_mut() {
            layers.push(layer);
        } else {
            self.steps.push(PlanStep::Layers(vec![layer]));
        }
        self.layers = self.layers.saturating_add(1);
    }

    fn push_transition(&mut self, inputs: [Vec<PlanLayer>; 2], effect: filmcraft_project::EffectInstance, progress: f32, scale: f32, blend: Blend) {
        let added: usize = inputs.iter().map(Vec::len).sum();
        if self.exhausted || self.layer_count().saturating_add(added) > MAX_PLAN_LAYERS {
            self.exhausted = true;
            return;
        }
        self.layers = self.layers.saturating_add(added);
        self.steps.push(PlanStep::Transition { inputs, effect, progress, scale, blend });
    }

    fn push_adjust(&mut self, ops: Vec<FxOp>) {
        if self.exhausted || ops.is_empty() {
            return;
        }
        self.steps.push(PlanStep::Adjust { ops });
    }

    fn into_layers(self, width: usize, height: usize) -> Option<Vec<PlanLayer>> {
        if self.exhausted || self.cpu_only {
            return None;
        }
        match self.finish(width, height) {
            FramePlan::Layers { layers, .. } => Some(layers),
            plan => Some(vec![PlanLayer::new(cpu_frame(execute_cpu(&plan)), Affine::IDENTITY, 1.0, Blend::Normal)]),
        }
    }

    fn finish(mut self, width: usize, height: usize) -> FramePlan {
        if self.steps.len() <= 1 && self.steps.first().is_none_or(|s| matches!(s, PlanStep::Layers(_))) {
            let layers = match self.steps.pop() {
                Some(PlanStep::Layers(layers)) => layers,
                _ => Vec::new(),
            };
            FramePlan::Layers { width, height, layers }
        } else {
            FramePlan::Composite { width, height, steps: self.steps }
        }
    }
}

impl FramePlan {
    /// Source storage retained by the plan, before GPU preparation.
    pub fn source_bytes(&self) -> usize {
        let layers = |ls: &[PlanLayer]| ls.iter().map(|l| l.frame.byte_size()).sum::<usize>();
        match self {
            Self::Image(img) => img.px.len() * size_of::<f32>(),
            Self::Layers { layers: ls, .. } => layers(ls),
            Self::Composite { steps, .. } => steps
                .iter()
                .map(|s| match s {
                    PlanStep::Layers(ls) => layers(ls),
                    PlanStep::Transition { inputs, .. } => inputs.iter().map(|ls| layers(ls)).sum(),
                    PlanStep::Adjust { .. } => 0,
                })
                .sum(),
        }
    }

    /// Largest output/source texture side required by the plan.
    pub fn max_side(&self) -> usize {
        let layer_side = |ls: &[PlanLayer]| ls.iter().map(|l| l.frame.width.max(l.frame.height) as usize).max().unwrap_or(0);
        match self {
            Self::Image(img) => img.w.max(img.h),
            Self::Layers { width, height, layers } => (*width).max(*height).max(layer_side(layers)),
            Self::Composite { width, height, steps } => steps
                .iter()
                .map(|s| match s {
                    PlanStep::Layers(ls) => layer_side(ls),
                    PlanStep::Transition { inputs, .. } => inputs.iter().map(|ls| layer_side(ls)).max().unwrap_or(0),
                    PlanStep::Adjust { .. } => 0,
                })
                .fold((*width).max(*height), usize::max),
        }
    }
}

fn cpu_frame(img: crate::Image) -> Arc<VideoFrame> {
    Arc::new(VideoFrame::rgba_f32(img.w as u32, img.h as u32, img.px))
}

fn simple_transition(id: &str) -> bool {
    matches!(id, "cross_dissolve" | "dip_to_black" | "dip_to_white")
}

/// Transitions the GPU compositor draws from two isolated clip textures.
pub fn gpu_transition(id: &str) -> bool {
    matches!(id, "push" | "halftone_wipe")
}

/// Unmasked GPU effects in clip order. A graphic also needs every operation to support
/// a tight crop. Return None if any enabled effect needs the CPU.
fn gpu_chain(item: &TrackItem, opts: RenderOptions) -> Option<Vec<&filmcraft_project::EffectInstance>> {
    if item.has_opacity_masks() {
        return None;
    }
    if !opts.effects {
        return Some(Vec::new());
    }
    let mut chain = Vec::new();
    for e in item.effects.iter().filter(|e| e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e)) {
        if !e.enabled {
            continue;
        }
        let masked = e.masks.iter().any(|m| m.mode != filmcraft_project::MaskMode::None);
        if masked || !crate::gpufx::GPU_EFFECTS.contains(&e.effect.as_str()) {
            return None;
        }
        chain.push(e);
    }
    Some(chain)
}

/// Plan the frame at timeline `t` for a device that runs `caps`.
pub fn plan_frame(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, caps: DeviceCaps, sources: &dyn SourceProvider) -> FramePlan {
    let Some(seq) = project.sequence(seq_id) else { return FramePlan::Image(crate::Image::new(1, 1)) };
    let (w, h) = output_size(seq, opts.scale);
    if whole_frame_on_cpu(project, seq, t, opts.scale, caps) {
        return FramePlan::Image(crate::render_sequence(project, seq_id, t, opts, sources));
    }
    let mut layers = PlanStack::default();
    // A caller already batching views (interactive playback) owns those waits.
    let pending = (caps.resident_nv12 && !filmcraft_media::cancel::draft() && !filmcraft_frame::deferring_nv12_views() && rayon::current_num_threads() > 1)
        .then(PendingView::default);
    push_tracks(Scene { project, seq, t, opts, caps, sources, nest: 0, pending: pending.as_ref() }, &mut layers);
    if layers.exhausted || layers.cpu_only {
        return FramePlan::Image(crate::render_sequence(project, seq_id, t, opts, sources));
    }
    if opts.captions {
        for o in crate::caption_overlays(seq, t, w, h) {
            layers.push(PlanLayer::new(
                Arc::new(VideoFrame::rgba_f32(o.w as u32, o.h as u32, o.px)),
                Affine::translate(o.x as f64, o.y as f64),
                1.0,
                Blend::Normal,
            ));
        }
    }
    if layers.exhausted {
        return FramePlan::Image(crate::render_sequence(project, seq_id, t, opts, sources));
    }
    if let Some(view) = pending.and_then(|pending| pending.0.take()) {
        PendingView::resolve(view);
    }
    layers.finish(w, h)
}

/// Whether [`plan_frame`] hands the frame at `t` back as one CPU image ([`FramePlan::Image`]) for
/// a device that runs `caps`. A GPU renderer gains nothing on such a frame, so a caller with only a
/// few of them (the export's pool) can render it on the CPU without taking one.
pub fn is_cpu_frame(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, caps: DeviceCaps) -> bool {
    project.sequence(seq_id).is_none_or(|seq| whole_frame_on_cpu(project, seq, t, opts.scale, caps))
}

/// The frames [`plan_frame`] does not plan: an HDR / wide-gamut sequence composites and converts
/// on the CPU, and so does a frame with an adjustment layer the device (`caps`) can't run or a
/// complex transition anywhere at `t` (whole-frame fallback).
fn whole_frame_on_cpu(project: &Project, seq: &Sequence, t: Tick, scale: f32, caps: DeviceCaps) -> bool {
    !seq.settings.color.is_plain() || !layered_at(project, seq, t, scale, caps)
}

fn is_adjustment(project: &Project, it: &TrackItem) -> bool {
    project.item(it.item).is_some_and(|p| matches!(p.kind, ItemKind::AdjustmentLayer { .. }))
}

/// The ops of an adjustment layer that can be a [`PlanStep::Adjust`] at `t` and render `scale` on
/// a device that runs `caps`: the device adjusts a frame of this size, and the layer is opaque,
/// Normal, unmasked, covering the whole frame, with every enabled standard effect unmasked and
/// evaluating to an op the GPU runs (at the frame's size, as `adjustment_layer` applies them on the
/// CPU). None sends the frame to the CPU. [`layered_at`] and [`push_adjustment`] both ask this, so
/// [`is_cpu_frame`] knows which frames plan as one CPU image.
fn adjustment_ops(project: &Project, seq: &Sequence, it: &TrackItem, t: Tick, scale: f32, caps: DeviceCaps) -> Option<Vec<FxOp>> {
    let mt = it.effect_time_at(t);
    let (op, bl) = crate::opacity_blend(it, mt);
    let (w, h) = output_size(seq, scale);
    if !caps.adjusts(w, h)
        || op < 1.0 - 1e-6
        || bl != Blend::Normal
        || it.has_opacity_masks()
        || !crate::adjustment_covers_output(seq, it, project, mt, scale, w, h)
    {
        return None;
    }
    let cx = crate::effects::FxCtx {
        t: mt,
        px_scale: scale,
        mask_scale: scale,
        seconds: (t - it.start).seconds(),
        timecode: "",
        clip_name: &it.name,
        project: Some(project),
        env: None,
        frame_rate: seq.settings.frame_rate.as_f64(),
        working: seq.settings.color.working,
    };
    it.effects
        .iter()
        .filter(|e| e.enabled && e.def().is_some_and(|d| !d.intrinsic))
        .map(|e| {
            let gpu = e.masks.iter().all(|m| m.mode == filmcraft_project::MaskMode::None) && crate::gpufx::GPU_EFFECTS.contains(&e.effect.as_str());
            if gpu { FxOp::eval(e, &cx, w, h).filter(FxOp::gpu_ok) } else { None }
        })
        .collect()
}

/// Whether the frame of `seq` at `t` and render `scale` can be planned as layers for a device that
/// runs `caps`: no adjustment layer it can't run ([`adjustment_ops`]) and no transition the
/// compositor cannot mix itself is showing (a transition into or out of an adjustment layer counts,
/// also on the side of the cut where the other clip is).
pub(crate) fn layered_at(project: &Project, seq: &Sequence, t: Tick, scale: f32, caps: DeviceCaps) -> bool {
    let adjustment = |it: &TrackItem| is_adjustment(project, it);
    for tr in &seq.video_tracks {
        if !tr.enabled {
            continue;
        }
        if let Some(trn) = tr.transitions.iter().find(|x| x.range().contains(t)) {
            if !simple_transition(&trn.effect.effect) && !gpu_transition(&trn.effect.effect) {
                return false;
            }
            if [trn.from, trn.to].into_iter().flatten().filter_map(|c| tr.item(c)).any(adjustment) {
                return false;
            }
        }
        if let Some(it) = tr.item_at(t)
            && it.enabled
            && adjustment(it)
            && adjustment_ops(project, seq, it, t, scale, caps).is_none()
        {
            return false;
        }
    }
    true
}

/// Plan the adjustment layer `item` of `seq` at `t` as a [`PlanStep::Adjust`]. One
/// [`adjustment_ops`] declines sends the frame to the CPU ([`layered_at`] has declined the frame
/// already then).
fn push_adjustment(sc: Scene, item: &TrackItem, out: &mut PlanStack) {
    match adjustment_ops(sc.project, sc.seq, item, sc.t, sc.opts.scale, sc.caps) {
        Some(ops) => out.push_adjust(ops),
        None => out.cpu_only = true,
    }
}

/// Only discard the background for a decoded, fully covering picture.
/// Exact power-of-two reductions also cover the CPU reference's bilinear
/// edges. Keep the background on fractional placement or a failed import.
fn hides_background(layer: &PlanLayer, w: usize, h: usize, caps: DeviceCaps) -> bool {
    let (fw, fh) = (layer.frame.width as usize, layer.frame.height as usize);
    let factor = fw / w;
    if layer.fx.is_some()
        || layer.blend != Blend::Normal
        || layer.opacity != 1.0
        || !factor.is_power_of_two()
        || w.checked_mul(factor) != Some(fw)
        || h.checked_mul(factor) != Some(fh)
    {
        return false;
    }
    let scale = 1.0 / factor as f64;
    if layer.matrix != Affine::scale(scale, scale) {
        return false;
    }
    match &layer.frame.data {
        filmcraft_frame::PixelData::Nv12(surface) => caps.resident_nv12 && filmcraft_frame::with_resident_nv12(true, || surface.has_gpu_views()),
        _ => crate::complete_opaque_yuv(&layer.frame),
    }
}

/// Push the visible tracks of the scene's sequence at its time, bottom track first
/// (the sequence must be [`layered_at`] that time).
fn push_tracks(sc: Scene, layers: &mut PlanStack) {
    let Scene { project, seq, t, opts, .. } = sc;
    let (w, h) = output_size(seq, opts.scale);
    // Resolve possible covers from the top. Keep each result (including
    // missing frames) for its normal draw position so a probe never causes a
    // second fetch. Nested scenes have their own cutoff and keep the global
    // plan budget. Transitions and adjustments are still evaluated in order.
    let mut resolved = Vec::new();
    let mut first = 0;
    for (index, item) in crate::cover_candidates(project, seq, t, opts).take(MAX_PLAN_LAYERS.saturating_sub(layers.layer_count())) {
        let mt = item.effect_time_at(t);
        // The coverage decision needs confirmed views before it can skip any tracks.
        let layer = plan_leaf(Scene { pending: None, ..sc }, item, mt, 1.0, Blend::Normal, 1.0);
        let covers = layer.as_ref().is_some_and(|layer| hides_background(layer, w, h, sc.caps));
        resolved.push((index, layer));
        if covers {
            first = index;
            break;
        }
    }
    for (index, tr) in seq.video_tracks.iter().enumerate().skip(first) {
        if layers.exhausted {
            return;
        }
        if !tr.enabled {
            continue;
        }
        if resolved.last().is_some_and(|(i, _)| *i == index) {
            if let Some((_, Some(layer))) = resolved.pop() {
                layers.push(layer);
            }
            continue;
        }
        if let Some(trn) = tr.transitions.iter().find(|x| x.range().contains(t)) {
            // These dissolves are symmetric: Reverse (play B→A backwards) renders the same frames.
            let p = trn.progress(t) as f32;
            let a = trn.from.and_then(|id| tr.item(id)).filter(|i| i.enabled);
            let b = trn.to.and_then(|id| tr.item(id)).filter(|i| i.enabled);
            match trn.effect.effect.as_str() {
                id if gpu_transition(id) => {
                    let mut inputs = [Vec::new(), Vec::new()];
                    let mut present = [None, None];
                    for ((slot, present_side), item) in inputs.iter_mut().zip(&mut present).zip([a, b]) {
                        if let Some(item) = item {
                            let mut input = PlanStack::default();
                            if push_item(sc, item, 1.0, Some(Blend::Normal), &mut input) {
                                *present_side = Some(item);
                            }
                            let Some(input_layers) = input.into_layers(w, h) else {
                                layers.exhausted = true;
                                return;
                            };
                            *slot = input_layers;
                        }
                    }
                    // A one-sided Halftone Wipe retains the visible clip's blend over lower tracks.
                    let blend = if id == "halftone_wipe" {
                        match present {
                            [Some(item), None] | [None, Some(item)] => crate::opacity_blend(item, item.effect_time_at(t)).1,
                            _ => Blend::Normal,
                        }
                    } else {
                        Blend::Normal
                    };
                    let progress = if trn.reverse {
                        inputs.swap(0, 1);
                        1.0 - p
                    } else {
                        p
                    };
                    layers.push_transition(inputs, trn.effect.clone(), progress, opts.scale, blend);
                }
                "dip_to_black" | "dip_to_white" => {
                    let col = if trn.effect.effect == "dip_to_black" { [0.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
                    layers.push(PlanLayer::new(Arc::new(VideoFrame::rgba_f32(1, 1, col.to_vec())), Affine::scale(w as f64, h as f64), 1.0, Blend::Normal));
                    let (it, k) = if p < 0.5 { (a, 1.0 - p * 2.0) } else { (b, (p - 0.5) * 2.0) };
                    if let Some(it) = it {
                        push_item(sc, it, k, Some(Blend::Normal), layers);
                    }
                }
                _ => {
                    // cross dissolve: A at full, B over it at p (premultiplied over == linear mix when A is opaque)
                    if let Some(it) = a {
                        push_item(sc, it, 1.0 - if b.is_none() { p } else { 0.0 }, Some(Blend::Normal), layers);
                    }
                    if let Some(it) = b {
                        push_item(sc, it, p, Some(Blend::Normal), layers);
                    }
                }
            }
            continue;
        }
        let Some(item) = tr.item_at(t) else { continue };
        if !item.enabled {
            continue;
        }
        if is_adjustment(project, item) {
            if opts.effects {
                push_adjustment(sc, item, layers);
            }
            continue;
        }
        push_item(sc, item, 1.0, None, layers);
    }
}

/// Whether a nested sequence can be drawn by pushing its own layers into the plan of the sequence
/// it is in, instead of being rendered to an image on the CPU first. Compositing its layers one
/// by one over what is below gives the same picture as compositing them together first only when
/// they all blend Normal, and the frame must be one that plans as layers in the same colour
/// pipeline. An adjustment layer inside it would adjust the outer tracks below too, so it keeps
/// the nested sequence on the CPU.
fn nest_is_plain(project: &Project, seq: &Sequence, nested: &Sequence, ft: Tick, scale: f32, caps: DeviceCaps) -> bool {
    nested.settings.color == seq.settings.color
        && (nested.settings.width, nested.settings.height) == (seq.settings.width, seq.settings.height)
        && layered_at(project, nested, ft, scale, caps)
        && !nested.video_tracks.iter().any(|tr| tr.enabled && tr.item_at(ft).is_some_and(|i| i.enabled && is_adjustment(project, i)))
        && !nested.video_tracks.iter().any(|tr| tr.enabled && tr.transitions.iter().any(|t| t.range().contains(ft) && !simple_transition(&t.effect.effect)))
        && nested.video_tracks.iter().filter(|tr| tr.enabled).all(|tr| {
            tr.transitions.iter().any(|x| x.range().contains(ft))
                || tr.item_at(ft).filter(|i| i.enabled).is_none_or(|i| crate::opacity_blend(i, i.effect_time_at(ft)).1 == Blend::Normal)
        })
}

/// One visible input can wait for its producer while the next is decoded.
/// The helper only sees the previous surface, after the source released its
/// decoder lock. It never requests a frame or takes another renderer.
#[derive(Default)]
struct PendingView(std::cell::Cell<Option<Arc<dyn filmcraft_frame::Nv12Surface>>>);

impl PendingView {
    fn resolve(view: Arc<dyn filmcraft_frame::Nv12Surface>) {
        if !filmcraft_media::cancel::cancelled() {
            filmcraft_frame::with_resident_nv12(true, || {
                let _ = view.textures();
            });
        }
    }

    fn decode<T>(&self, read: impl FnOnce() -> T) -> T {
        let decode = || filmcraft_frame::with_deferred_nv12_views(read);
        let Some(previous) = self.0.take() else { return decode() };
        let context = filmcraft_media::cancel::Context::current();
        rayon::in_place_scope(|scope| {
            scope.spawn(move |_| context.run(|| Self::resolve(previous)));
            decode()
        })
    }
}

/// What a layer is pushed against: the sequence at time `t`, how it is rendered, what the
/// compositing device runs and how many nests were followed to reach it.
#[derive(Clone, Copy)]
struct Scene<'a> {
    project: &'a Project,
    seq: &'a Sequence,
    t: Tick,
    opts: RenderOptions,
    caps: DeviceCaps,
    sources: &'a dyn SourceProvider,
    nest: u32,
    pending: Option<&'a PendingView>,
}

/// Push the layer(s) of `item` and report whether it has a clip image. A wholly transparent
/// Graphic or nested sequence can have an image without contributing any planned layers.
/// `blend` overrides the clip's mode when drawing it in isolation for a transition.
fn push_item(sc: Scene, item: &TrackItem, extra_opacity: f32, blend: Option<Blend>, out: &mut PlanStack) -> bool {
    let Scene { project, seq, t, opts, caps, nest, .. } = sc;
    if out.exhausted {
        return false;
    }
    // frame time (`ft`) vs. effect time (`mt`): they differ inside a frame hold without Hold Filters
    let ft = item.source_time_at(t);
    let mt = item.effect_time_at(t);
    let (op, own) = crate::opacity_blend(item, mt);
    let bl = blend.unwrap_or(own);
    // A multi-camera clip that only shows its angle (no effects, untransformed, same frame size)
    // draws the angle's clip directly: no CPU pass over the nested sequence.
    if let Some(ItemKind::Sequence(nested)) = project.item(item.item).map(|p| &p.kind)
        && nest < crate::MAX_NEST_DEPTH
        && let Some(angle) = item.multicam_angle(nested)
        && !(opts.effects && item.has_standard_effects())
        && !item.has_opacity_masks()
        && (nested.settings.width, nested.settings.height) == (seq.settings.width, seq.settings.height)
        && near_identity(&motion_matrix(seq, item, (nested.settings.width, nested.settings.height), Some(nested.settings.par), mt))
        && let Some(tr) = nested.angle_video_track_index(angle).and_then(|i| nested.video_tracks.get(i))
        && !tr.transitions.iter().any(|x| x.range().contains(ft))
        && tr.item_at(ft).is_none_or(|i| crate::opacity_blend(i, i.effect_time_at(ft)).1 != Blend::Dissolve)
    {
        // Inside the nested sequence the angle's clip is composited onto an empty canvas, where
        // every mode but Dissolve is Normal; the multicam clip's own mode then applies to it.
        if let Some(inner) = tr.item_at(ft).filter(|i| i.enabled) {
            push_item(Scene { seq: nested, t: ft, nest: nest + 1, ..sc }, inner, extra_opacity * op, Some(bl), out);
        }
        return true;
    }
    // A nested sequence that is only shown (no effects, untransformed, fully opaque, blending
    // Normal) contributes its own layers: the compositor draws them like the clips of this
    // sequence, with no CPU pass over the nested sequence. Its captions are part of its picture.
    if let Some(ItemKind::Sequence(nested)) = project.item(item.item).map(|p| &p.kind)
        && nest < crate::MAX_NEST_DEPTH
        && item.multicam_angle(nested).is_none()
        && !(opts.effects && item.has_standard_effects())
        && !item.has_opacity_masks()
        && bl == Blend::Normal
        && extra_opacity * op >= 1.0 - 1e-6
        && near_identity(&motion_matrix(seq, item, (nested.settings.width, nested.settings.height), Some(nested.settings.par), mt))
        && nest_is_plain(project, seq, nested, ft, opts.scale, caps)
    {
        push_tracks(Scene { seq: nested, t: ft, nest: nest + 1, ..sc }, out);
        if out.exhausted {
            return true;
        }
        let (w, h) = output_size(nested, opts.scale);
        for o in crate::caption_overlays(nested, ft, w, h) {
            out.push(PlanLayer::new(
                Arc::new(VideoFrame::rgba_f32(o.w as u32, o.h as u32, o.px)),
                Affine::translate(o.x as f64, o.y as f64),
                1.0,
                Blend::Normal,
            ));
        }
        return true;
    }
    // Graphic clips without standard effects: the layers are rasterised (cached) into one tight
    // image the GPU places as a layer.
    if !(opts.effects && item.has_standard_effects() || item.has_opacity_masks())
        && project.item(item.item).is_some_and(|p| matches!(p.kind, ItemKind::Graphic { .. }))
    {
        let Some(size) = crate::source_size(project, item.item) else { return false };
        let (w, h) = output_size(seq, opts.scale);
        let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion_matrix(seq, item, size, None, mt));
        if let Some((img, x, y)) = crate::graphic_clip::render_graphic_tight(item, mt, size, &m, w, h) {
            out.push(PlanLayer::new(cpu_frame(img), Affine::translate(x as f64, y as f64), op * extra_opacity, bl));
        }
        return true;
    }
    let Some(layer) = plan_leaf(sc, item, mt, op, bl, extra_opacity) else { return false };
    if let Some(pending) = sc.pending
        && let filmcraft_frame::PixelData::Nv12(surface) = &layer.frame.data
    {
        pending.0.set(Some(surface.clone()));
    }
    out.push(layer);
    true
}

fn layer_ops(
    sc: Scene,
    item: &TrackItem,
    mt: Tick,
    chain: &[&filmcraft_project::EffectInstance],
    (lw, lh): (usize, usize),
    px_scale: f32,
) -> Option<Vec<FxOp>> {
    let Scene { project, seq, t, .. } = sc;
    let cx = crate::effects::FxCtx {
        t: mt,
        // as the CPU path: effect sizes are capped, mask outlines use the true ratio
        px_scale: px_scale.min(crate::MAX_EFFECT_PX_SCALE),
        mask_scale: px_scale,
        seconds: (t - item.start).seconds(),
        timecode: "",
        clip_name: &item.name,
        project: Some(project),
        env: None,
        frame_rate: seq.settings.frame_rate.as_f64(),
        working: seq.settings.color.working,
    };
    chain.iter().map(|e| FxOp::eval(e, &cx, lw, lh).filter(FxOp::gpu_ok)).collect()
}

/// The crop must leave transparent pixels transparent. Only accept point operations that
/// preserve alpha and finite box passes. Keep a clear texel beyond their combined support
/// for bilinear sampling. The actual canvas boundary still uses the effect's edge mode.
fn graphic_padding(ops: &[FxOp]) -> Option<(i32, i32)> {
    let mut pad = (1i32, 1i32);
    for op in ops {
        match op {
            FxOp::BrightnessContrast { .. }
            | FxOp::ProcAmp { .. }
            | FxOp::Tint { .. }
            | FxOp::BlackWhite
            | FxOp::ColorBalance { .. }
            | FxOp::ThreeWay { .. }
            | FxOp::LeaveColor { .. }
            | FxOp::ChangeToColor { .. }
            | FxOp::ColorPass { .. }
            | FxOp::Gamma { .. }
            | FxOp::Levels { .. }
            | FxOp::Posterize { .. } => {}
            FxOp::Gaussian { rx, ry, .. } => {
                for &r in rx {
                    pad.0 = pad.0.checked_add_unsigned(r)?;
                }
                for &r in ry {
                    pad.1 = pad.1.checked_add_unsigned(r)?;
                }
            }
            _ => return None,
        }
    }
    Some(pad)
}

fn graphic_effect_layer(sc: Scene, item: &TrackItem, mt: Tick, opacity: f32, blend: Blend) -> Option<PlanLayer> {
    let Scene { project, seq, opts, caps, .. } = sc;
    let chain = gpu_chain(item, opts)?;
    if chain.is_empty() || caps.adjust_side == 0 {
        return None;
    }
    let size = crate::source_size(project, item.item)?;
    let motion = motion_matrix(seq, item, size, None, mt);
    let want = crate::source_scale(&motion, opts.scale);
    let (w, h) = crate::graphic_raster_size(size, want);
    if w.checked_mul(h)? > crate::Image::MAX_PIXELS {
        return None;
    }
    // Effect sizes and placement use the full raster width even when only a small rectangle
    // of that raster is uploaded. Evaluate animated parameters before choosing the crop.
    let px_scale = w as f32 / size.0.max(1) as f32;
    let ops = layer_ops(sc, item, mt, &chain, (w, h), px_scale)?;
    let pad = graphic_padding(&ops)?;
    let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion).then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
    // Strong minification enables a different sampling filter on the compositor.
    if ![m.a, m.b, m.c, m.d, m.e, m.f].into_iter().all(f64::is_finite) || m.a.hypot(m.b).min(m.c.hypot(m.d)) < 0.8 {
        return None;
    }
    let raster = Affine::scale(want as f64, want as f64);
    let (img, x, y) = crate::graphic_clip::render_graphic_padded(item, mt, size, &raster, (w, h), pad)?;
    if img.w == 0 || img.h == 0 || !caps.adjusts(img.w, img.h) {
        return None;
    }
    // At a real source edge the GPU clamps texels while the CPU samples transparent
    // outside. Only a pixel-aligned translation is unambiguous when such an edge is hit.
    let at_edge = x == 0 || y == 0 || x as usize + img.w == w || y as usize + img.h == h;
    if at_edge && !near_identity(&Affine { e: m.e - m.e.round(), f: m.f - m.f.round(), ..m }) {
        return None;
    }
    let matrix = m.then_apply(&Affine::translate(x as f64, y as f64));
    let fx = LayerFx { size: (img.w as u32, img.h as u32), decimation: 1, turns: 0, ops };
    Some(PlanLayer { fx: Some(Arc::new(fx)), ..PlanLayer::new(cpu_frame(img), matrix, opacity, blend) })
}

fn plan_leaf(sc: Scene, item: &TrackItem, mt: Tick, op: f32, bl: Blend, extra_opacity: f32) -> Option<PlanLayer> {
    let Scene { project, seq, t, opts, caps, sources, .. } = sc;
    let kind = &project.item(item.item)?.kind;
    if matches!(kind, ItemKind::Graphic { .. })
        && let Some(layer) = graphic_effect_layer(sc, item, mt, op * extra_opacity, bl)
    {
        return Some(layer);
    }
    if matches!(kind, ItemKind::Media(_) | ItemKind::Subclip { .. })
        && let Some(chain) = gpu_chain(item, opts)
    {
        let src = sources.source(item.item)?;
        // Blending and optical flow need both CPU pictures. Avoid importing
        // a resident first picture only to discard it and request it again.
        if crate::media_interpolation(item, t, &src, seq.settings.frame_rate).is_some() {
            return cpu_leaf(sc, item, bl, extra_opacity);
        }
        let size = crate::source_size(project, item.item)?;
        let motion = motion_matrix(seq, item, size, crate::source_par(project, item.item), mt);
        let want = crate::source_scale(&motion, opts.scale);
        let time = crate::video_source_time(item, t, src.info().frame_rate());
        // The GPU turns the frame as decoded, the container's display rotation folded into the
        // layer's matrix or its effect stage: turning a 4K frame on the CPU is too slow to play (#3467).
        let resident = caps.resident_nv12 && !filmcraft_media::cancel::draft();
        let request = FrameRequest { time, scale: want };
        let read = || filmcraft_frame::with_resident_nv12(resident, || src.video_frame_unturned(request));
        let (frame, turns) = match sc.pending {
            Some(_) if filmcraft_media::cancel::cancelled() => return None,
            Some(pending) => pending.decode(read),
            None => read(),
        }
        .ok()?;
        let frame = recoverable(frame, &src, request, turns);
        let upright = |f: &VideoFrame| if turns % 2 == 1 { (f.height, f.width) } else { (f.width, f.height) };
        let cs = crate::colorman::source_space(project, item.item, &frame);
        // HDR and wide-gamut media on a Rec. 709 sequence is converted on the GPU too (#965); log
        // media and other pipelines are converted on the CPU (below).
        let pipe = &seq.settings.color;
        let managed = crate::colorman::needs_management(pipe, cs, &frame);
        let input = if managed { crate::colorman::gpu_input(project, item.item, pipe, cs, &frame) } else { None };
        let plain = input.is_some() || !managed;
        if plain && !chain.is_empty() {
            // GPU effect stage: the working image the CPU would decode (`base_layer`), the
            // effects evaluated for it, placed as `item_layer` places it
            let (fw, fh) = upright(&frame);
            let n = crate::decimation(fw as f32, size.0 as f32 * want);
            let (lw, lh) = ((fw as usize / n).max(1), (fh as usize / n).max(1));
            let px_scale = lw as f32 / size.0.max(1) as f32;
            if let Some(ops) = layer_ops(sc, item, mt, &chain, (lw, lh), px_scale) {
                let m = Affine::scale(opts.scale as f64, opts.scale as f64)
                    .then_apply(&motion)
                    .then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
                let fx = LayerFx { size: (lw as u32, lh as u32), decimation: n as u32, turns, ops };
                return Some(PlanLayer { frame, matrix: m, opacity: op * extra_opacity, blend: bl, fx: Some(Arc::new(fx)), input });
            }
        } else if plain {
            // Draft playback at reduced resolution: hand over planes box-filtered to the size
            // drawn instead of the full picture (a quarter at 1/2, a sixteenth at 1/4 of the
            // upload and sampling). The mean is taken over Y'CbCr codes, not linear light as
            // the shader's supersampling does, so this stays limited to the opt-in draft mode.
            let n = if filmcraft_media::cancel::draft() { crate::decimation(upright(&frame).0 as f32, size.0 as f32 * want) } else { 1 };
            let frame = match frame.box_decimated(n) {
                Some(small) => Arc::new(small),
                None => frame,
            };
            let px_scale = upright(&frame).0 as f64 / size.0.max(1) as f64;
            let m = Affine::scale(opts.scale as f64, opts.scale as f64)
                .then_apply(&motion)
                .then_apply(&Affine::scale(1.0 / px_scale, 1.0 / px_scale))
                .then_apply(&quarter_turns(turns, frame.width as f64, frame.height as f64));
            return Some(PlanLayer { input, ..PlanLayer::new(frame, m, op * extra_opacity, bl) });
        }
    }
    cpu_leaf(sc, item, bl, extra_opacity)
}

/// Draw the CPU-rendered canvas as a single layer on the GPU.
fn cpu_leaf(sc: Scene, item: &TrackItem, bl: Blend, extra_opacity: f32) -> Option<PlanLayer> {
    let Scene { project, seq, t, opts, sources, .. } = sc;
    let tc = filmcraft_time::format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, filmcraft_time::TimeDisplay::Timecode, 48_000);
    let (img, opacity, _) = crate::item_layer(project, seq, item, t, opts, sources, &tc)?;
    Some(PlanLayer::new(cpu_frame(img), Affine::IDENTITY, opacity * extra_opacity, bl))
}

/// `frame`, a device-resident picture that a CPU consumer (effects or colour management the GPU
/// does not run, a plan composited on the CPU) may have to read back: when the device cannot give
/// it up, the picture is decoded again on the CPU, as `src` returns it for `request`, instead of
/// turning transparent.
pub(crate) fn recoverable(frame: Arc<VideoFrame>, src: &SharedSource, request: FrameRequest, turns: u8) -> Arc<VideoFrame> {
    if !matches!(frame.data, filmcraft_frame::PixelData::Nv12(_)) {
        return frame;
    }
    let src = src.clone();
    Arc::new(VideoFrame::clone(&frame).with_cpu_recovery(move |cause| {
        log::warn!("Downloading the NVDEC picture failed, decoding it again on the CPU: {cause}");
        let (cpu, cpu_turns) = filmcraft_frame::with_resident_nv12(false, || src.video_frame_unturned(request)).map_err(|e| e.to_string())?;
        // The device picture is as decoded, `turns` still to apply; a source may hand the CPU picture over already upright (4:2:0 planes turn back exactly)
        let back = match (cpu_turns, turns) {
            (have, want) if have == want => 0,
            (0, want) => (4 - want % 4) % 4,
            _ => {
                log::warn!("The CPU decode turns the picture differently than the device picture");
                return Err("the CPU decode turns the picture differently".into());
            }
        };
        Ok(VideoFrame::clone(&cpu).rotated(back))
    }))
}

/// Maps a `w`×`h` frame's pixels to the frame turned clockwise by `q` quarter turns, as
/// [`VideoFrame::rotated`] turns it.
pub fn quarter_turns(q: u8, w: f64, h: f64) -> Affine {
    match q % 4 {
        1 => Affine { a: 0.0, b: 1.0, c: -1.0, d: 0.0, e: h, f: 0.0 },
        2 => Affine { a: -1.0, b: 0.0, c: 0.0, d: -1.0, e: w, f: h },
        3 => Affine { a: 0.0, b: -1.0, c: 1.0, d: 0.0, e: 0.0, f: w },
        _ => Affine::IDENTITY,
    }
}

fn near_identity(m: &Affine) -> bool {
    (m.a - 1.0).abs() < 1e-9 && (m.d - 1.0).abs() < 1e-9 && m.b.abs() < 1e-9 && m.c.abs() < 1e-9 && m.e.abs() < 1e-6 && m.f.abs() < 1e-6
}

/// A layer's working image with its effects applied, on the CPU (the reference for the GPU
/// effect stage).
pub fn effect_image(frame: &VideoFrame, fx: &LayerFx) -> crate::Image {
    effect_image_with(frame, fx, None)
}

/// [`effect_image`] of a colour-managed layer ([`PlanLayer::input`]).
pub fn effect_image_with(frame: &VideoFrame, fx: &LayerFx, input: Option<&filmcraft_color::InputTransform>) -> crate::Image {
    let mut img = turned(linear_image(frame, fx.decimation.max(1) as usize, input), fx.turns);
    for op in &fx.ops {
        op.apply(&mut img);
    }
    img
}

/// Execute a plan on the CPU (reference for the GPU compositor).
pub fn execute_cpu(plan: &FramePlan) -> crate::Image {
    match plan {
        FramePlan::Image(img) => img.clone(),
        FramePlan::Composite { width, height, steps } => {
            let mut canvas = crate::Image::new(*width, *height);
            for step in steps {
                match step {
                    PlanStep::Layers(layers) => execute_layers(&mut canvas, layers),
                    PlanStep::Transition { inputs, effect, progress, scale, blend } => {
                        let [a, b] = inputs.each_ref().map(|layers| {
                            let mut input = crate::Image::new(*width, *height);
                            execute_layers(&mut input, layers);
                            input
                        });
                        let mixed = crate::transitions::apply_scaled(effect, &a, &b, *progress, *scale);
                        crate::blend::composite(&mut canvas, &mixed, 1.0, *blend);
                    }
                    PlanStep::Adjust { ops } => {
                        for op in ops {
                            op.apply(&mut canvas);
                        }
                    }
                }
            }
            canvas
        }
        FramePlan::Layers { width, height, layers } => {
            let mut canvas = crate::Image::new(*width, *height);
            execute_layers(&mut canvas, layers);
            canvas
        }
    }
}

/// A layer's frame (box-decimated by `n`) as a linear working image: the default decode, or
/// `input`'s table and pixel stage as `colorman::decode` runs them.
fn linear_image(frame: &VideoFrame, n: usize, input: Option<&filmcraft_color::InputTransform>) -> crate::Image {
    let (w, h, px) = frame.to_linear_f32_decimated_with(n, input.map(|t| &t.table));
    let mut img = crate::Image { w, h, px };
    if let Some(t) = input.filter(|t| t.has_pixel_stage()) {
        img.map_rgb(|c, _, _| t.apply(c));
    }
    img
}

/// `img` turned clockwise by `q` quarter turns, as [`VideoFrame::rotated`] turns a frame.
fn turned(img: crate::Image, q: u8) -> crate::Image {
    if q.is_multiple_of(4) {
        return img;
    }
    let (w, h) = (img.w, img.h);
    let (ow, oh) = if q % 2 == 1 { (h, w) } else { (w, h) };
    let mut px = vec![0.0; img.px.len()];
    for (i, p) in img.px.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        let (ox, oy) = match q % 4 {
            1 => (h - 1 - y, x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (y, w - 1 - x),
        };
        px[(oy * ow + ox) * 4..][..4].copy_from_slice(p);
    }
    crate::Image { w: ow, h: oh, px }
}

fn execute_layers(canvas: &mut crate::Image, layers: &[PlanLayer]) {
    let (width, height) = (canvas.w, canvas.h);
    for l in layers {
        let src = match &l.fx {
            Some(fx) => effect_image_with(&l.frame, fx, l.input.as_deref()),
            None => linear_image(&l.frame, 1, l.input.as_deref()),
        };
        let placed = if l.matrix == Affine::scale(width as f64, height as f64) && src.w == 1 && src.h == 1 {
            crate::Image::filled(width, height, src.get(0, 0))
        } else {
            src.transformed(width, height, &l.matrix)
        };
        crate::blend::composite(canvas, &placed, l.opacity, l.blend);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphic_clip_blur_chain_keeps_its_halo_and_falls_back_as_a_unit() {
        use filmcraft_geom::Vec2;
        use filmcraft_project::{Label, Mask, MaskPath, ParamValue, SequenceSettings, TrackKind, find_effect, graphic::new_shape_layer};
        use filmcraft_time::{FrameRate, TimeRange};

        let mut p = Project::new("Graphic");
        let rate = FrameRate::FPS_30;
        let (width, height) = (320, 180);
        let seq = p.new_sequence("Test", SequenceSettings { width, height, frame_rate: rate, ..Default::default() }, 1, 0, None);
        let g = p.add_item("Shape", Label::Rose, ItemKind::Graphic { width, height, rate }, None);
        let mut clip = p.make_track_item(g, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(30)), rate).unwrap();
        clip.effects.push(new_shape_layer(0, Vec2::new(192.0, 86.0), Vec2::new(48.0, 32.0), vec![]));
        clip.effect_mut("motion").unwrap().param_mut("position").unwrap().value = ParamValue::Vec2(Vec2::new(154.5, 91.25));
        for (id, key, value) in [("gaussian_blur", "blurriness", 10.0), ("brightness_contrast", "brightness", 25.0), ("gaussian_blur", "blurriness", 14.0)] {
            let mut effect = find_effect(id).unwrap().instance();
            effect.param_mut(key).unwrap().value = ParamValue::Float(value);
            clip.effects.push(effect);
        }
        let opts = RenderOptions { scale: 0.5, ..Default::default() };
        let check = |p: &Project, caps: DeviceCaps, gpu: bool| {
            let plan = plan_frame(p, seq, Tick::ZERO, opts, caps, &|_| None);
            let FramePlan::Layers { layers, .. } = &plan else { panic!("expected a layer plan") };
            let [layer] = layers.as_slice() else { panic!("expected one graphic") };
            assert_eq!(layer.fx.is_some(), gpu);
            let reference = crate::render_sequence(p, seq, Tick::ZERO, opts, &|_| None);
            let got = execute_cpu(&plan);
            assert_eq!((got.w, got.h), (reference.w, reference.h));
            assert!(reference.px.as_chunks::<4>().0.iter().any(|p| p[3] > 0.1));
            assert!(got.px.iter().zip(&reference.px).all(|(a, b)| (a - b).abs() < 0.0001), "changed a pixel when planning the effect chain");
        };
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(clip);
        check(&p, DeviceCaps::ALL, true);
        check(&p, DeviceCaps::NONE, false);
        check(&p, DeviceCaps { adjust_side: 16, ..DeviceCaps::ALL }, false);
        // A vignette needs the original frame coordinates. Never run just the eligible prefix.
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects.push(find_effect("vignette").unwrap().instance());
        check(&p, DeviceCaps::ALL, false);
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects.pop();
        let mask = Mask::new("left", MaskPath::rect(0.0, 0.0, 192.0, 180.0));
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].effect_mut("brightness_contrast").unwrap().masks.push(mask);
        check(&p, DeviceCaps::ALL, false);
    }

    #[test]
    fn quarter_turns_place_a_frame_as_rotated_turns_it() {
        // 3×2 frame, every pixel distinct
        let px: Vec<f32> = (0..6).flat_map(|i| [i as f32 / 8.0, 0.0, 0.0, 1.0]).collect();
        let frame = VideoFrame::rgba_f32(3, 2, px);
        for q in 0..4u8 {
            let upright = Arc::new(frame.rotated(q));
            let (w, h) = (upright.width as usize, upright.height as usize);
            let want = execute_cpu(&FramePlan::Layers { width: w, height: h, layers: vec![PlanLayer::new(upright, Affine::IDENTITY, 1.0, Blend::Normal)] });
            let m = quarter_turns(q, 3.0, 2.0);
            let got = execute_cpu(&FramePlan::Layers { width: w, height: h, layers: vec![PlanLayer::new(Arc::new(frame.clone()), m, 1.0, Blend::Normal)] });
            assert_eq!(got.px, want.px, "q = {q}");
            // the effect stage's turn of a working image too
            let img = turned(crate::Image { w: 3, h: 2, px: (0..24).map(|i| i as f32).collect() }, q);
            let frame24 = VideoFrame::rgba_f32(3, 2, (0..24).map(|i| i as f32).collect()).rotated(q);
            let filmcraft_frame::PixelData::RgbaF32(px) = &frame24.data else { panic!("rgba f32") };
            assert_eq!((img.w as u32, img.h as u32, &img.px[..]), (frame24.width, frame24.height, &px[..]), "q = {q}");
        }
    }

    #[test]
    fn flattening_an_operation_preserves_its_picture() {
        let frame = Arc::new(VideoFrame::rgba_f32(1, 1, vec![0.25, 0.0, 0.0, 0.5]));
        let steps = vec![PlanStep::Transition {
            inputs: [vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)], vec![]],
            effect: filmcraft_project::find_effect("push").unwrap().instance(),
            progress: 0.0,
            scale: 1.0,
            blend: Blend::Normal,
        }];
        let expected = execute_cpu(&FramePlan::Composite { width: 1, height: 1, steps: steps.clone() });
        let layers = PlanStack { steps, exhausted: false, cpu_only: false, layers: 1 }.into_layers(1, 1).unwrap();
        let got = execute_cpu(&FramePlan::Layers { width: 1, height: 1, layers });
        assert_eq!(got.px, expected.px);
        assert!(got.px.iter().any(|v| *v != 0.0));
    }

    #[test]
    fn layer_plan_has_a_global_budget() {
        let frame = Arc::new(VideoFrame::rgba_f32(1, 1, vec![0.0; 4]));
        let mut stack = PlanStack::default();
        for _ in 0..=MAX_PLAN_LAYERS {
            stack.push(PlanLayer::new(frame.clone(), Affine::IDENTITY, 1.0, Blend::Normal));
        }
        assert!(stack.exhausted);
        assert_eq!(stack.layer_count(), MAX_PLAN_LAYERS);
    }
}
