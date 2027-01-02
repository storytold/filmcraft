//! Sequence evaluation and the CPU reference compositor.
//!
//! [`render_sequence`] turns (project, sequence, time, scale) into a premultiplied linear-light
//! image. Tracks composite bottom (V1) to top. Per item: fetch the source frame at the mapped media
//! time (already reduced for low-resolution playback), run standard effects, then the fixed effects
//! (Motion → Opacity/blend), then composite. Transitions combine outgoing/incoming layers.
//!
//! The same code renders monitors, thumbnails and exports, and is the oracle for the GPU path.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod audio;
pub mod audio_fx;
pub mod blend;
pub mod color_match;
pub mod colorman;
pub mod deinterlace;
pub mod effects;
mod exact;
pub mod flow;
pub mod gpufx;
pub mod graphic_clip;
pub mod graphics;
pub mod image;
pub mod lumetri_cube;
pub mod lumetri_presets;
pub mod luts;
pub mod mask;
pub mod mixer;
pub mod multicam;
pub mod offline;
pub mod plan;
pub mod preview;
pub mod remix;
pub mod scene;
mod stretch;
pub mod track;
pub mod transitions;
pub mod vfx;

use std::sync::Arc;

use filmcraft_frame::{PixelData, VideoFrame, pool};
use filmcraft_geom::{Affine, Vec2};
use filmcraft_media::{FrameRequest, SharedSource};
use filmcraft_project::{ClipId, ItemId, ItemKind, ParamValue, Project, Sequence, TrackItem};
use filmcraft_time::{Tick, TimeDisplay, format_time};

pub use blend::Blend;
pub use exact::ExactSources;
pub use image::Image;

/// Resolves project items to media sources (the engine owns the media pool).
pub trait SourceProvider: Sync {
    fn source(&self, item: ItemId) -> Option<SharedSource>;
    /// The item's source at full resolution, never a proxy: what a stage that works on the real
    /// rows (deinterlacing) reads. Providers with no proxies need not override it.
    fn full_res_source(&self, item: ItemId) -> Option<SharedSource> {
        self.source(item)
    }
    /// The item's current proxy alone, when one is available: the fallback for a staged read that
    /// failed. Providers with no proxies need not override it.
    fn proxy_source(&self, item: ItemId) -> Option<SharedSource> {
        let _ = item;
        None
    }
    /// The full-resolution original behind an already-bypassed proxy, for a proxy read that cannot
    /// supply the requested frame (it may itself be the unreadable slate).
    fn bypassed_original(&self, item: ItemId) -> Option<SharedSource> {
        self.full_res_source(item)
    }
    /// What a clip that a deinterlacing stage works on is read from (see [`StageSource`]). Providers
    /// without proxies need not override it.
    fn stage_source(&self, item: ItemId) -> Option<StageSource> {
        self.full_res_source(item).map(StageSource::Original)
    }
    /// The staged source together with the media binding it was read under.
    fn stage_source_bound(&self, item: ItemId) -> Option<(StageSource, Option<StageBinding>)> {
        self.stage_source(item).map(|source| (source, None))
    }
    /// Note that `item`'s staged frame used its proxy without the stage.
    fn stage_fallback(&self, _item: ItemId, _binding: StageBinding, _reason: StageFallback) {}
    /// Note that `item`'s staged frame is the original again.
    fn stage_original(&self, _item: ItemId, _binding: StageBinding) {}
}

/// The media file and generation a staged source was read from, and the timeline clip it was
/// read for (so one clip's proxy fallback does not clear another clip's on the same media).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageBinding {
    pub root: ItemId,
    pub generation: u64,
    pub clip: Option<ClipId>,
}

/// What a clip whose frames a deinterlacing stage works on is read from.
pub enum StageSource {
    /// The original at full resolution: the stage runs.
    Original(SharedSource),
    /// The original can't be read and the monitors show its proxy instead, as it is: the stage is
    /// bypassed (a proxy's fields are gone).
    Bypassed(SharedSource),
}

/// Why a staged read showed a proxy instead of the stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageFallback {
    /// The proxy is the settled picture while the original is missing or damaged.
    Bypass,
    /// The staged read failed and the proxy is a recovery to retry once the original can be read.
    Read,
    /// The staged read failed and the original frame (or its slate) was kept: retry, but do not
    /// report the proxy as supplying the picture.
    Retry,
}

impl<F: Fn(ItemId) -> Option<SharedSource> + Sync> SourceProvider for F {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self(item)
    }
}

/// How many nested sequences deep the picture and the sound are followed. Deeper nests draw
/// nothing and are silent, which also ends a sequence that contains itself (only a damaged project
/// has one: the editor refuses the edit).
pub const MAX_NEST_DEPTH: u32 = 8;

/// Largest factor effect sizes (blur radii, median windows…) are scaled up by for a layer decoded
/// larger than its stored media size. Real layers are decoded at or below the source size.
pub(crate) const MAX_EFFECT_PX_SCALE: f32 = 16.0;

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Output scale relative to the sequence frame size (1.0 = full, 0.5 = ½ resolution…).
    pub scale: f32,
    /// Skip standard effects (fast scrubbing / "Toggle Effects" off).
    pub effects: bool,
    /// Nesting depth guard (see [`MAX_NEST_DEPTH`]).
    pub depth: u32,
    /// Draw the sequence's visible caption tracks over the picture (Program monitor, burn-in on
    /// export). Never applies to nested sequences.
    pub captions: bool,
    /// Return the image in the sequence's working space (HDR exports, scopes) instead of
    /// converting it for an SDR monitor. Only matters for HDR / wide-gamut sequences.
    pub working_output: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self { scale: 1.0, effects: true, depth: 0, captions: false, working_output: false }
    }
}

/// Output size for a sequence at a scale.
///
/// A non-finite or non-positive scale is invalid and falls back to 1.0 rather than being cast to a
/// zero pixel count (which would silently collapse the frame to 1x1).
pub fn output_size(seq: &Sequence, scale: f32) -> (usize, usize) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (((seq.settings.width as f32 * scale).round() as usize).max(1), ((seq.settings.height as f32 * scale).round() as usize).max(1))
}

/// [`render_sequence`] as the monitor shows it: sRGB RGBA8 over black, with the alpha in the fourth
/// byte ([`Image::over_black_with_alpha_rgba8`]). A frame that is one opaque 8-bit video picture as
/// it is (one clip, placed as it is, no effects, no colour management, no captions) goes straight
/// to those bytes ([`VideoFrame::to_opaque_srgb8`]), without the float picture in between.
pub fn render_sequence_rgba8(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> (usize, usize, Vec<u8>) {
    let Some(seq) = project.sequence(seq_id) else { return (1, 1, Image::new(1, 1).over_black_with_alpha_rgba8()) };
    monitor_bytes(seq_canvas(project, seq, t, opts, sources, None))
}

/// Like [`render_sequence_rgba8`] for an interactive frame worker. A cancelled
/// decode can leave an empty or partial canvas. Do not allocate a full-size
/// float image or convert that canvas into pixels the worker would discard.
pub fn try_monitor_rgba8(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Option<(usize, usize, Vec<u8>)> {
    if filmcraft_media::cancel::cancelled() {
        return None;
    }
    let Some(seq) = project.sequence(seq_id) else { return Some((1, 1, Image::new(1, 1).over_black_with_alpha_rgba8())) };
    let canvas = seq_canvas(project, seq, t, opts, sources, None);
    (!filmcraft_media::cancel::cancelled()).then(|| monitor_bytes(canvas))
}

fn monitor_bytes(canvas: Canvas) -> (usize, usize, Vec<u8>) {
    if let Some(px) = canvas.frame.as_ref().and_then(|(f, n)| f.to_opaque_srgb8(*n)) {
        return (canvas.w, canvas.h, px);
    }
    let img = canvas.into_image();
    (img.w, img.h, img.over_black_with_alpha_rgba8())
}

/// Render sequence `seq_id` at timeline time `t`.
pub fn render_sequence(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Image {
    let Some(seq) = project.sequence(seq_id) else { return Image::new(1, 1) };
    render_seq(project, seq, t, opts, sources)
}

fn render_seq(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Image {
    render_seq_tracks(project, seq, t, opts, sources, None)
}

/// The frame being composited. It stays unallocated until a layer has to be mixed into it: an
/// opaque bottom layer simply becomes the canvas, which saves a zero-filled image (33 MB at 1080p)
/// and the pass that mixes the layer over it. An opaque video frame stays unconverted (`frame`)
/// until something needs its pixels, so a frame that is that picture alone can go to the monitor
/// without its float image ([`render_sequence_rgba8`]).
struct Canvas {
    img: Option<Image>,
    /// The frame and its decimation.
    frame: Option<(Arc<VideoFrame>, usize)>,
    w: usize,
    h: usize,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self { img: None, frame: None, w, h }
    }
    fn is_empty(&self) -> bool {
        self.img.is_none() && self.frame.is_none()
    }
    /// The image, transparent black when nothing was drawn yet.
    fn get(&mut self) -> &mut Image {
        if let Some((f, n)) = self.frame.take() {
            self.img = Some(frame_image(&f, n));
        }
        let (w, h) = (self.w, self.h);
        self.img.get_or_insert_with(|| Image::new(w, h))
    }
    fn set(&mut self, img: Image) {
        self.frame = None;
        self.img = Some(img);
    }
    /// Take an opaque frame whose `n`×`n` decimation is the canvas size as the canvas, converted
    /// only when needed.
    fn set_frame(&mut self, frame: Arc<VideoFrame>, n: usize) {
        self.img = None;
        self.frame = Some((frame, n));
    }
    /// A copy of the current image.
    fn snapshot(&self) -> Image {
        match &self.frame {
            Some((f, n)) => frame_image(f, *n),
            None => self.img.clone().unwrap_or_else(|| Image::new(self.w, self.h)),
        }
    }
    fn into_image(self) -> Image {
        let (w, h) = (self.w, self.h);
        match self.frame {
            Some((f, n)) => frame_image(&f, n),
            None => self.img.unwrap_or_else(|| Image::new(w, h)),
        }
    }
}

/// The linear image of a frame after `n`×`n` decimation.
fn frame_image(frame: &VideoFrame, n: usize) -> Image {
    let (w, h, px) = frame.to_linear_f32_decimated(n);
    Image { w, h, px }
}

/// What one clip adds to the frame.
pub(crate) enum Layer {
    /// An image the size of the output.
    Full {
        image: Image,
        opacity: f32,
        blend: Blend,
        /// Every pixel has alpha exactly 1.
        opaque: bool,
    },
    /// The only part of the layer that is not transparent: a rectangle with its top-left corner at
    /// (`x`, `y`) of the output (the rest of the layer has alpha 0, which mixes nothing in).
    Region { image: Image, x: usize, y: usize, opacity: f32, blend: Blend },
    /// An opaque 8-bit video frame that is the size of the output after `n`×`n` decimation, not
    /// converted yet.
    Frame { frame: Arc<VideoFrame>, n: usize, opacity: f32, blend: Blend },
}

impl Layer {
    /// The layer as an image the size of the output, with its opacity and blend mode.
    fn into_full(self, w: usize, h: usize) -> (Image, f32, Blend) {
        match self {
            Layer::Full { image, opacity, blend, .. } => (image, opacity, blend),
            Layer::Frame { frame, n, opacity, blend } => (frame_image(&frame, n), opacity, blend),
            Layer::Region { image, x, y, opacity, blend } => {
                let mut full = Image::new(w, h);
                // the part of the rectangle that lies inside the output
                let cols = image.w.min(w.saturating_sub(x));
                for ry in 0..image.h.min(h.saturating_sub(y)) {
                    let (from, to) = (ry * image.w * 4, ((y + ry) * w + x) * 4);
                    if let (Some(src), Some(dst)) = (image.px.get(from..from + cols * 4), full.px.get_mut(to..to + cols * 4)) {
                        dst.copy_from_slice(src);
                    }
                }
                (full, opacity, blend)
            }
        }
    }
}

/// Render a sequence, or only its video track `only` (a multi-camera angle; drawn even when the
/// track's output is off).
pub(crate) fn render_seq_tracks(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider, only: Option<usize>) -> Image {
    seq_canvas(project, seq, t, opts, sources, only).into_image()
}

/// [`render_seq_tracks`] before its frame is converted to an image.
fn seq_canvas(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider, only: Option<usize>) -> Canvas {
    let (w, h) = output_size(seq, opts.scale);
    let mut canvas = Canvas::new(w, h);
    if opts.depth > MAX_NEST_DEPTH {
        return canvas;
    }
    let tc = format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    for (ti, track) in seq.video_tracks.iter().enumerate() {
        // A cancelled frame job (playback moved on) stops here; its result is discarded.
        if filmcraft_media::cancel::cancelled() {
            return canvas;
        }
        if only.is_some_and(|o| o != ti) || (!track.enabled && only.is_none()) {
            continue;
        }
        // transition covering t?
        if let Some(tr) = track.transitions.iter().find(|tr| tr.range().contains(t)) {
            let a = tr.from.and_then(|id| track.item(id)).filter(|i| i.enabled);
            let b = tr.to.and_then(|id| track.item(id)).filter(|i| i.enabled);
            // An adjustment layer has no picture of its own: in a transition it is the frame below
            // with its effects, so a dissolve fades the effects in or out.
            let layer = |i: &TrackItem, below: &Image| -> Option<(Image, Blend)> {
                if is_adjustment(project, i) {
                    return opts.effects.then(|| adjustment_layer(project, seq, i, t, opts, &tc, below));
                }
                item_layer(project, seq, i, t, opts, sources, &tc).map(|(img, op, bl)| (with_opacity(img, op), bl))
            };
            let below = canvas.snapshot();
            let la = a.and_then(|i| layer(i, &below));
            let lb = b.and_then(|i| layer(i, &below));
            // a fade from or to nothing keeps the one layer's blend mode (an adjustment layer in
            // Multiply ends the fade as it carries on); between two layers they mix normally
            let bl = match (&la, &lb) {
                (Some((_, x)), None) | (None, Some((_, x))) => *x,
                _ => Blend::Normal,
            };
            let la = la.map(|l| l.0).unwrap_or_else(|| Image::new(w, h));
            let lb = lb.map(|l| l.0).unwrap_or_else(|| Image::new(w, h));
            let mixed = transitions::apply_timed(tr, &la, &lb, t, seq.settings.frame_rate.frame_duration(), opts.scale);
            blend::composite(canvas.get(), &mixed, 1.0, bl);
            continue;
        }
        let Some(item) = track.item_at(t) else { continue };
        if !item.enabled {
            continue;
        }
        if is_adjustment(project, item) {
            if !opts.effects {
                continue;
            }
            let below = canvas.snapshot();
            let (adj, bl) = adjustment_layer(project, seq, item, t, opts, &tc, &below);
            if bl == Blend::Normal {
                // The adjusted picture already replaces the original (see `adjustment_layer`).
                canvas.set(adj);
            } else {
                let mut out = below;
                blend::composite(&mut out, &adj, 1.0, bl);
                canvas.set(out);
            }
            continue;
        }
        match item_layer_ex(project, seq, item, t, opts, sources, LayerWant { tc: &tc, allow_region: true }) {
            Some(Layer::Full { image, opacity, blend: bl, opaque }) => {
                if canvas.is_empty() && opaque && opacity == 1.0 && bl == Blend::Normal && (image.w, image.h) == (w, h) {
                    // mixing an opaque layer over transparent black gives the layer itself
                    canvas.set(image);
                } else {
                    blend::composite(canvas.get(), &image, opacity, bl);
                    pool::recycle_f32(image.px);
                }
            }
            Some(Layer::Region { image, x, y, opacity, blend: bl }) => {
                blend::composite_at(canvas.get(), &image, x, y, opacity, bl);
                pool::recycle_f32(image.px);
            }
            Some(Layer::Frame { frame, n, opacity, blend: bl }) => {
                if canvas.is_empty() && opacity == 1.0 && bl == Blend::Normal && frame.decimated_size(n) == (w, h) {
                    canvas.set_frame(frame, n);
                } else {
                    let image = frame_image(&frame, n);
                    blend::composite(canvas.get(), &image, opacity, bl);
                    pool::recycle_f32(image.px);
                }
            }
            None => {}
        }
    }
    if opts.depth == 0 && !opts.working_output && !colorman::display_is_identity(&seq.settings.color) {
        colorman::to_display(canvas.get(), &seq.settings.color);
    }
    // (a nested sequence's captions are part of its picture: see `base_layer`)
    if opts.captions {
        for o in caption_overlays(seq, t, w, h) {
            o.composite_onto(&mut canvas.get().px, w, h);
        }
    }
    canvas
}

fn is_adjustment(project: &Project, item: &TrackItem) -> bool {
    project.item(item.item).is_some_and(|pi| matches!(pi.kind, ItemKind::AdjustmentLayer { .. }))
}

/// An adjustment layer as a layer over `below` (the composite of the tracks under it): `below`
/// with the layer's effects, faded by its opacity and opacity masks and limited to its
/// (Motion-transformed) frame, and the blend mode it mixes with.
fn adjustment_layer(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, opts: RenderOptions, tc: &str, below: &Image) -> (Image, Blend) {
    let (w, h) = (below.w, below.h);
    let mt = item.effect_time_at(t);
    let mut adj = below.clone();
    let cx = effects::FxCtx {
        t: mt,
        px_scale: opts.scale,
        mask_scale: opts.scale,
        seconds: (t - item.start).seconds(),
        timecode: tc,
        clip_name: &item.name,
        project: Some(project),
        env: None,
        frame_rate: seq.settings.frame_rate.as_f64(),
        working: seq.settings.color.working,
    };
    let ss = &seq.settings;
    for e in item.effects.iter().filter(|e| e.def().is_some_and(|d| !d.intrinsic)) {
        // no `env` here: a burn-in's Feet + Frames / Frames format comes as the sequence time in
        // the `timecode` string
        match vfx::film_time_format(e) {
            Some(display) => {
                let own = format_time(t, ss.frame_rate, ss.drop_frame, display, ss.sample_rate as i64);
                mask::apply_effect(&mut adj, e, &effects::FxCtx { timecode: &own, ..cx });
            }
            None => mask::apply_effect(&mut adj, e, &cx),
        }
    }
    let (op, bl) = opacity_blend(item, mt);
    // Adjustment layer opacity (and opacity masks, in sequence pixels) weigh adjusted against original.
    let mut weight = Image::filled(w, h, [op; 4]);
    mask::apply_opacity_masks(&mut weight, item, mt, opts.scale);
    // Motion moves / scales the adjustment layer's frame: it only applies inside it.
    if let Some(region) = adjustment_region(seq, item, project, mt, opts.scale, w, h) {
        let cov: Vec<f32> = region.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
        mask::scale_by(&mut weight, &cov);
    }
    let cov: Vec<f32> = weight.px.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
    if bl == Blend::Normal {
        // The adjusted picture replaces the original instead of being drawn over it: what
        // Transform or Basic 3D leave empty shows nothing of the untransformed picture (#1524).
        mask::mix(&mut adj, below, &cov);
    } else {
        mask::scale_by(&mut adj, &cov);
    }
    (adj, bl)
}

/// Coverage of an adjustment layer's (Motion-transformed) frame in output pixels, or `None` when
/// it covers the whole output.
fn adjustment_region(seq: &Sequence, item: &TrackItem, project: &Project, mt: Tick, scale: f32, w: usize, h: usize) -> Option<Image> {
    let (fw, fh, m) = adjustment_frame(seq, item, project, mt, scale);
    if covers_output(fw, fh, &m, w, h) {
        return None;
    }
    Some(Image::filled(fw, fh, [1.0; 4]).transformed(w, h, &m))
}

/// Whether an adjustment layer's (Motion-transformed) frame covers the whole `w`×`h` output
/// ([`adjustment_region`] is `None`), without building its coverage.
pub(crate) fn adjustment_covers_output(seq: &Sequence, item: &TrackItem, project: &Project, mt: Tick, scale: f32, w: usize, h: usize) -> bool {
    let (fw, fh, m) = adjustment_frame(seq, item, project, mt, scale);
    covers_output(fw, fh, &m, w, h)
}

/// An adjustment layer's frame size at `scale` and its Motion map into output pixels.
fn adjustment_frame(seq: &Sequence, item: &TrackItem, project: &Project, mt: Tick, scale: f32) -> (usize, usize, Affine) {
    let size = source_size(project, item.item).unwrap_or((seq.settings.width, seq.settings.height));
    let motion = motion_matrix(seq, item, size, source_par(project, item.item), mt);
    let s = scale as f64;
    let (fw, fh) = (((size.0 as f64 * s).round() as usize).max(1), ((size.1 as f64 * s).round() as usize).max(1));
    let m = Affine::scale(s, s).then_apply(&motion).then_apply(&Affine::scale(1.0 / s, 1.0 / s));
    (fw, fh, m)
}

fn covers_output(fw: usize, fh: usize, m: &Affine, w: usize, h: usize) -> bool {
    fw == w && fh == h && (m.a - 1.0).abs() < 1e-9 && (m.d - 1.0).abs() < 1e-9 && m.b.abs() < 1e-12 && m.c.abs() < 1e-12 && m.e.abs() < 1e-9 && m.f.abs() < 1e-9
}

/// Rendered captions of the visible caption tracks at `t` for a `w`×`h` output.
pub fn caption_overlays(seq: &Sequence, t: Tick, w: usize, h: usize) -> Vec<filmcraft_captions::burn::Overlay> {
    if seq.caption_tracks.is_empty() {
        return Vec::new();
    }
    filmcraft_captions::burn::sequence_overlays(seq, t, w, h)
}

fn with_opacity(mut img: Image, op: f32) -> Image {
    img.scale_alpha(op);
    img
}

pub(crate) fn opacity_blend(item: &TrackItem, mt: Tick) -> (f32, Blend) {
    match item.effect("opacity") {
        Some(e) if e.enabled => {
            let op = (e.f64_at("opacity", mt) / 100.0).clamp(0.0, 1.0) as f32;
            let bl = match e.param("blend").map(|p| &p.value) {
                Some(ParamValue::Choice(c)) => Blend::from_index(*c),
                _ => Blend::Normal,
            };
            (op, bl)
        }
        _ => (1.0, Blend::Normal),
    }
}

/// Size of an item's source at full resolution.
pub fn source_size(project: &Project, item: ItemId) -> Option<(u32, u32)> {
    project.source_size(item)
}

/// Pixel aspect ratio of an item's source, for [`motion_matrix`]: Interpret Footage's override,
/// else the media's; `None` for items drawn in sequence pixels (graphics, adjustment layers).
pub fn source_par(project: &Project, item: ItemId) -> Option<(u32, u32)> {
    project.source_par(item)
}

/// The Motion transform of an item at media time `mt`, mapping full-res source pixels to
/// full-res sequence pixels.
///
/// `src` is the source's size in its own (storage) pixels and `src_par` their pixel aspect ratio
/// (`None`: the sequence's, for graphics and adjustment layers). Motion works in square display
/// units, as Premiere's does: the Anchor Point is in source pixels and the Position in sequence
/// pixels, but Scale and Rotation see the picture at its display aspect, so a 1440 x 1080 clip with
/// 4:3 pixels covers a 1920 x 1080 square-pixel frame at 100 %, and a square-pixel clip in a 4:3
/// sequence is narrowed to its display width. Scale to Frame Size fits the display size too.
pub fn motion_matrix(seq: &Sequence, item: &TrackItem, src: (u32, u32), src_par: Option<(u32, u32)>, mt: Tick) -> Affine {
    let (sw, sh) = (seq.settings.width as f64, seq.settings.height as f64);
    let seq_par = filmcraft_project::sane_par(seq.settings.par);
    let src_par = src_par.map_or(seq_par, filmcraft_project::sane_par);
    let (p, q) = (filmcraft_project::par_ratio(src_par), filmcraft_project::par_ratio(seq_par));
    let mut pos = Vec2::new(sw / 2.0, sh / 2.0);
    let mut anchor = Vec2::new(src.0 as f64 / 2.0, src.1 as f64 / 2.0);
    let mut scale = Vec2::new(1.0, 1.0);
    let mut rot = 0.0;
    if let Some(m) = item.effect("motion").filter(|m| m.enabled) {
        let p = m.vec2_at("position", mt);
        if !p.x.is_nan() && m.param("position").is_some() {
            pos = p;
        }
        let a = m.vec2_at("anchor", mt);
        if !a.x.is_nan() && m.param("anchor").is_some() {
            anchor = a;
        }
        let s = m.f64_at("scale", mt) / 100.0;
        let uniform = m.param("uniform_scale").and_then(|p| p.value.as_bool()).unwrap_or(true);
        let swid = if uniform { s } else { m.f64_at("scale_width", mt) / 100.0 };
        scale = Vec2::new(swid, s);
        rot = m.f64_at("rotation", mt);
    }
    if item.scale_to_frame {
        // the display size fitted in the frame's display size
        let fit = (sw * q / (src.0.max(1) as f64 * p)).min(sh / src.1.max(1) as f64);
        scale = scale * fit;
    }
    // source px → (× p) display units → Scale, Rotation → (÷ q) sequence px. Without rotation the
    // two stretches merge into one horizontal factor, exactly 1 when the ratios are the same.
    if rot == 0.0 {
        let r = if src_par == seq_par { 1.0 } else { p / q };
        return Affine::motion(pos, Vec2::new(scale.x * r, scale.y), rot, anchor);
    }
    Affine::translate(pos.x, pos.y).then_apply(&Affine::scale(1.0 / q, 1.0)).then_apply(&Affine::motion(
        Vec2::ZERO,
        Vec2::new(scale.x * p, scale.y),
        rot,
        anchor,
    ))
}

/// Where a render with effects places the clip's own pixels: [`motion_matrix`], with Auto Reframe's
/// cover on the sequence's aspect ([`reframe_cover`]). Source pixels to sequence pixels. Overlays
/// drawn on those pixels (mask outlines, Corner Pin's corners) and clicks on the picture use it;
/// Motion's own box keeps [`motion_matrix`]. An adjustment layer's frame renders through Motion
/// alone, with no cover.
pub fn layer_matrix(project: &Project, seq: &Sequence, item: &TrackItem, src: (u32, u32), src_par: Option<(u32, u32)>, mt: Tick) -> Affine {
    let motion = motion_matrix(seq, item, src, src_par, mt);
    if is_adjustment(project, item) { motion } else { reframe_cover(seq, item, src, motion) }
}

/// The placement of a clip whose Auto Reframe follows the sequence's aspect
/// ([`vfx::reframes_to_sequence`]), for rendering with effects: `motion` ([`motion_matrix`]) scaled
/// up about the source's centre, just enough for the picture to cover the whole frame and never
/// below Motion's own scale. The effect puts the subject at that centre, so it lands where
/// Position puts it, as after Fill Frame. Every frame corner is mapped back into the source, so
/// Rotation, Position, a non-uniform Scale and pixel aspects are all counted. The effect then picks
/// the window that shows. Other clips, and a frame centre off the picture, keep `motion`.
pub(crate) fn reframe_cover(seq: &Sequence, item: &TrackItem, src: (u32, u32), motion: Affine) -> Affine {
    if !vfx::reframes_to_sequence(item) {
        return motion;
    }
    let Some(inv) = motion.inverse() else { return motion };
    let (sw, sh) = (seq.settings.width as f64, seq.settings.height as f64);
    let (w, h) = (src.0 as f64, src.1 as f64);
    let c = inv.apply(Vec2::new(sw / 2.0, sh / 2.0));
    if !(c.x > 0.0 && c.x < w && c.y > 0.0 && c.y < h) {
        return motion;
    }
    // scaled by k about the centre m, a corner mapped back to q lands at m + (q − m) / k: inside
    // the source when k is at least the share of the half width (or height) it needs
    let m = Vec2::new(w / 2.0, h / 2.0);
    let mut k: f64 = 1.0;
    for corner in [Vec2::new(0.0, 0.0), Vec2::new(sw, 0.0), Vec2::new(0.0, sh), Vec2::new(sw, sh)] {
        let q = inv.apply(corner);
        k = k.max((q.x - m.x).abs() / m.x).max((q.y - m.y).abs() / m.y);
    }
    if !k.is_finite() || k <= 1.0 {
        return motion;
    }
    motion.then_apply(&Affine::translate(m.x, m.y).then_apply(&Affine::scale(k, k)).then_apply(&Affine::translate(-m.x, -m.y)))
}

/// Render one track item's layer at timeline time `t` into a canvas-sized image.
/// Returns (layer, opacity, blend).
pub(crate) fn item_layer(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    tc: &str,
) -> Option<(Image, f32, Blend)> {
    let (w, h) = output_size(seq, opts.scale);
    item_layer_ex(project, seq, item, t, opts, sources, LayerWant { tc, allow_region: false }).map(|l| l.into_full(w, h))
}

/// Whether a placement matrix leaves the layer exactly where it is.
fn identity_placement(m: &Affine) -> bool {
    (m.a - 1.0).abs() < 1e-9 && (m.d - 1.0).abs() < 1e-9 && m.b == 0.0 && m.c == 0.0 && m.e.abs() < 1e-9 && m.f.abs() < 1e-9
}

/// What [`item_layer_ex`] is asked for: the timecode to burn in and whether it may answer with
/// only the non-transparent rectangle of the layer.
#[derive(Clone, Copy)]
pub(crate) struct LayerWant<'a> {
    pub tc: &'a str,
    pub allow_region: bool,
}

/// A frame already fetched by the GPU planner, passed to the CPU fallback so it is not read and
/// reconstructed again.
pub(crate) struct Prefetched<'a> {
    pub src: &'a SharedSource,
    pub frame: &'a Arc<VideoFrame>,
    pub stage: Option<&'a deinterlace::Stage>,
    pub turns: u8,
}

/// Shared inputs of the layer rendering entry points.
#[derive(Clone, Copy)]
pub(crate) struct LayerCtx<'a> {
    pub project: &'a Project,
    pub seq: &'a Sequence,
    pub item: &'a TrackItem,
    pub t: Tick,
    pub opts: RenderOptions,
    pub sources: &'a dyn SourceProvider,
}

/// [`item_layer`] with a frame the caller already fetched.
pub(crate) fn item_layer_prefetched(ctx: LayerCtx<'_>, tc: &str, prefetched: Prefetched<'_>) -> Option<(Image, f32, Blend)> {
    let (w, h) = output_size(ctx.seq, ctx.opts.scale);
    item_layer_inner(ctx, LayerWant { tc, allow_region: false }, Some(prefetched)).map(|l| l.into_full(w, h))
}

/// [`item_layer`], which may also hand back only the non-transparent rectangle of a layer
/// (`allow_region`): for a clip of plain media (no effects, no masks, no speed blending, no colour
/// management, placed as it is) whose frame carries an alpha plane, only the part where alpha is not
/// zero is converted and mixed, the rest of the layer being transparent anyway; and a frame
/// without alpha is known to be opaque.
pub(crate) fn item_layer_ex(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    want: LayerWant<'_>,
) -> Option<Layer> {
    item_layer_inner(LayerCtx { project, seq, item, t, opts, sources }, want, None)
}

fn item_layer_inner(ctx: LayerCtx<'_>, want: LayerWant<'_>, prefetched: Option<Prefetched<'_>>) -> Option<Layer> {
    let LayerCtx { project, seq, item, t, opts, sources } = ctx;
    let LayerWant { tc, allow_region } = want;
    let (w, h) = output_size(seq, opts.scale);
    // `mt`: where effects and Motion/Opacity are evaluated (differs from the shown frame's media
    // time inside a frame hold without Hold Filters).
    let mt = item.effect_time_at(t);
    let src_size = source_size(project, item.item)?;
    let motion = motion_matrix(seq, item, src_size, source_par(project, item.item), mt);
    let motion = if opts.effects { reframe_cover(seq, item, src_size, motion) } else { motion };
    // How many output pixels one source pixel covers → request a reduced frame when possible.
    let lin = ((motion.a * motion.a + motion.b * motion.b).sqrt()).max((motion.c * motion.c + motion.d * motion.d).sqrt());
    let want = (lin * opts.scale as f64).clamp(1.0 / 64.0, 1.0) as f32;
    let pi = project.item(item.item)?;
    if matches!(pi.kind, ItemKind::Graphic { .. }) && !(item.has_opacity_masks() || opts.effects && item.has_standard_effects()) {
        // vectors straight to the output: no resampling, crisp at any Motion scale
        let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion);
        let mut canvas = Image::new(w, h);
        graphic_clip::render_graphic(item, mt, src_size, &m, &mut canvas);
        let (op, bl) = opacity_blend(item, mt);
        return Some(Layer::Full { image: canvas, opacity: op, blend: bl, opaque: false });
    }
    // plain media: nothing but the frame itself reaches the output (Deinterlace runs in the source
    // fetch, not as an image effect here, and must not disable the direct-frame path)
    let image_effects =
        item.effects.iter().any(|e| e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e) && e.effect != deinterlace::EFFECT_ID);
    let plain_media = matches!(pi.kind, ItemKind::Media(_) | ItemKind::Subclip { .. })
        && !(opts.effects && image_effects)
        && !item.effect("opacity").is_some_and(|e| e.enabled && !e.masks.is_empty());
    let mut fetched = None;
    if let Some(p) = prefetched {
        let frame = if p.turns % 4 == 0 { p.frame.clone() } else { Arc::new(p.frame.rotated(p.turns)) };
        let n = decimation(frame.width as f32, src_size.0 as f32 * want);
        fetched = Some((p.src.clone(), frame, n, p.stage.copied(), None));
    }
    if allow_region && plain_media {
        let (src, frame, n, stage, partner) = media_frame(project, seq, item, t, sources, want, src_size)?;
        let (lw, lh) = frame.decimated_size(n);
        let px_scale = lw as f32 / src_size.0.max(1) as f32;
        let m =
            Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion).then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
        if (lw, lh) == (w, h) && identity_placement(&m) && media_interpolation(item, t, &src, seq.settings.frame_rate).is_none() {
            let cs = colorman::source_space(project, item.item, &frame);
            if !colorman::needs_management(&seq.settings.color, cs, &frame) {
                let (op, bl) = opacity_blend(item, mt);
                return Some(plain_layer(&frame, n, op, bl));
            }
        }
        // anything else takes the general path below, with the frame already fetched
        fetched = Some((src, frame, n, stage, partner));
    }
    let mut layer = match fetched {
        Some((_, frame, n, _, partner)) => {
            media_image(project, seq, item, MediaFrame { frame: &frame, n, partner: partner.as_ref().map(|(f, w)| (f.as_ref(), *w)) })
        }
        None => base_layer(project, seq, item, t, opts, sources, want)?,
    };
    let px_scale = layer.w as f32 / src_size.0.max(1) as f32;
    // layer px → source px → sequence px → output px
    let m = Affine::scale(opts.scale as f64, opts.scale as f64).then_apply(&motion).then_apply(&Affine::scale(1.0 / px_scale as f64, 1.0 / px_scale as f64));
    // Effect sizes scale with the picture actually decoded over the width the project stored for the
    // media; a stored width far off the file's (a damaged or crafted project) must not blow them up.
    let mask_scale = px_scale;
    let px_scale = px_scale.min(MAX_EFFECT_PX_SCALE);
    if opts.effects {
        let env = vfx::ItemEnv { project, seq, item, t, opts, sources, want, layer_size: (layer.w, layer.h), layer_to_output: m, tc };
        let cx = effects::FxCtx {
            t: mt,
            px_scale,
            mask_scale,
            seconds: (t - item.start).seconds(),
            timecode: tc,
            clip_name: &item.name,
            project: Some(project),
            env: Some(&env),
            frame_rate: seq.settings.frame_rate.as_f64(),
            working: seq.settings.color.working,
        };
        for e in item.effects.iter().filter(|e| e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e)) {
            if filmcraft_media::cancel::cancelled() {
                return None;
            }
            mask::apply_effect(&mut layer, e, &cx);
        }
    }
    mask::apply_opacity_masks(&mut layer, item, mt, mask_scale);
    let placed = if layer.w == w && layer.h == h && identity_placement(&m) { layer } else { layer.transformed(w, h, &m) };
    let (op, bl) = opacity_blend(item, mt);
    Some(Layer::Full { image: placed, opacity: op, blend: bl, opaque: false })
}

/// The layer of a plain media frame (see [`item_layer_ex`]): only the part with alpha when the frame
/// has an alpha plane, the whole picture otherwise (opaque when it has no alpha at all, or when its
/// alpha is opaque everywhere).
fn plain_layer(frame: &Arc<VideoFrame>, n: usize, opacity: f32, blend: Blend) -> Layer {
    match frame.alpha_region(n) {
        Some(r) => {
            let (r, px) = frame.to_linear_f32_region(n, None, r);
            // An RGB PNG or a JPEG decodes to RGBA8 with alpha 255 everywhere: the whole picture,
            // every pixel opaque. Like a frame with no alpha, it becomes the canvas when it is the
            // bottom layer, instead of being mixed over a zero-filled one (another 33 MB a frame at
            // 1080p, for every frame an export renders at once).
            let (w, h) = frame.decimated_size(n);
            if (r.x, r.y, r.w, r.h) == (0, 0, w, h) && px.as_chunks::<4>().0.iter().all(|p| p[3] == 1.0) {
                return Layer::Full { image: Image { w: r.w, h: r.h, px }, opacity, blend, opaque: true };
            }
            Layer::Region { image: Image { w: r.w, h: r.h, px }, x: r.x, y: r.y, opacity, blend }
        }
        None if matches!(frame.data, PixelData::Yuv8 { alpha: None, .. }) => Layer::Frame { frame: Arc::clone(frame), n, opacity, blend },
        None => {
            let (w, h, px) = frame.to_linear_f32_decimated(n);
            let opaque = matches!(frame.data, PixelData::Yuv8 { alpha: None, .. } | PixelData::Yuv16 { alpha: None, .. });
            Layer::Full { image: Image { w, h, px }, opacity, blend, opaque }
        }
    }
}

/// The rate that decides Field Rate for a clip: stills keep the project timebase, movies prefer
/// the opened source's rate (a replaced file at the same path can have another rate).
fn source_rate(project: &Project, item: &TrackItem, src: Option<&SharedSource>) -> Option<filmcraft_time::FrameRate> {
    let (_, media, _) = project.resolve_media(item.item)?;
    if media.info.kind == filmcraft_media::MediaKind::Still {
        return Some(media.info.frame_rate());
    }
    src.map(|s| s.info().frame_rate()).or_else(|| Some(media.info.frame_rate()))
}

/// The deinterlacing stage of a media clip at timeline `t` (its Deinterlace effect or Field Options),
/// whatever `RenderOptions::effects` says: it belongs to the source frame, as the analyses see it.
fn source_stage(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, src: &SharedSource) -> Option<deinterlace::Stage> {
    let rate = source_rate(project, item, Some(src)).unwrap_or_else(|| src.info().frame_rate());
    deinterlace::stage_for(project, item, t, rate, seq.settings.frame_rate)
}

/// The source a clip's frames come from and the stage that runs on them (`None`: none, or bypassed).
/// The stage is decided from the source the provider gives (a proxy's information is the original's);
/// one that runs reads the original at full resolution, a proxy having half the rows and its fields
/// gone. With the original missing the monitors show the proxy as it is, without the stage.
pub(crate) fn clip_source(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    sources: &dyn SourceProvider,
) -> Option<(SharedSource, Option<deinterlace::Stage>, Option<StageBinding>, bool)> {
    if let Some(rate) = source_rate(project, item, None) {
        if deinterlace::stage_for(project, item, t, rate, seq.settings.frame_rate).is_some() {
            let with_clip = |binding: Option<StageBinding>| binding.map(|b| StageBinding { clip: Some(item.id), ..b });
            return match sources.stage_source_bound(item.item)? {
                (StageSource::Original(original), binding) => {
                    let rate = source_rate(project, item, Some(&original)).unwrap_or(rate);
                    Some((original, deinterlace::stage_for(project, item, t, rate, seq.settings.frame_rate), with_clip(binding), false))
                }
                (StageSource::Bypassed(proxy), binding) => Some((proxy, None, with_clip(binding), true)),
            };
        }
        return sources.source(item.item).map(|src| (src, None, None, false));
    }
    let src = sources.source(item.item)?;
    let Some(stage) = source_stage(project, seq, item, t, &src) else { return Some((src, None, None, false)) };
    let with_clip = |binding: Option<StageBinding>| binding.map(|b| StageBinding { clip: Some(item.id), ..b });
    match sources.stage_source_bound(item.item)? {
        (StageSource::Original(original), binding) => Some((original, Some(stage), with_clip(binding), false)),
        (StageSource::Bypassed(proxy), binding) => Some((proxy, None, with_clip(binding), true)),
    }
}

/// A media clip's source frame at timeline `t` (at `want` of its size, or full size when the clip is
/// deinterlaced), with the source and the stage that made it, the decimation to convert it with,
/// and the interpolation partner frame when one was read.
type SourceFrame = (SharedSource, Arc<VideoFrame>, usize, Option<deinterlace::Stage>, Option<(Arc<VideoFrame>, f32)>);

/// A frame read together with whether it is the unreadable slate rather than decoded pixels.
fn fetch_with_slate(src: &SharedSource, time: Tick, want: f32, stage: Option<&deinterlace::Stage>) -> (filmcraft_media::Result<Arc<VideoFrame>>, bool) {
    filmcraft_media::slate::clear();
    let r = deinterlace::fetch(src, time, want, stage);
    let slate = filmcraft_media::slate::take();
    (r, slate)
}

/// Read the frame at `t` and, when the clip interpolates, its partner from `src`: both with `stage`
/// when it is given. A partner that cannot be read or has another size is left out.
fn fetch_frames(
    item: &TrackItem,
    t: Tick,
    src: &SharedSource,
    stage: Option<&deinterlace::Stage>,
    want: f32,
    seq_rate: filmcraft_time::FrameRate,
) -> Option<(Arc<VideoFrame>, Option<(Arc<VideoFrame>, f32)>)> {
    let time = video_source_time(item, t, src.info().frame_rate());
    let first = deinterlace::fetch(src, time, want, stage).ok()?;
    let partner = media_interpolation(item, t, src, seq_rate).and_then(|(next_time, wgt)| {
        let second = deinterlace::fetch(src, next_time, want, stage).ok()?;
        (second.width == first.width && second.height == first.height).then_some((second, wgt))
    });
    Some((first, partner))
}

fn media_frame(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    sources: &dyn SourceProvider,
    want: f32,
    src_size: (u32, u32),
) -> Option<SourceFrame> {
    let (src, stage, binding, started_bypassed) = clip_source(project, seq, item, t, sources)?;
    let seq_rate = seq.settings.frame_rate;
    let wants_pair = media_interpolation(item, t, &src, seq_rate).is_some();
    let mut chosen_src = src;
    let mut chosen_stage = stage;
    let mut fallback: Option<StageFallback> = None;
    let mut retained_slate = false;
    let first_time = video_source_time(item, t, chosen_src.info().frame_rate());
    let (first, first_slate) = fetch_with_slate(&chosen_src, first_time, want, chosen_stage.as_ref());
    // A proxy selected before the read (the original was damaged or unavailable) is settled bypass output.
    if started_bypassed && first.is_ok() && !first_slate {
        fallback = Some(StageFallback::Bypass);
    }
    // Read the original behind a bypassed proxy, running the stage on its recovered rate. A slate only
    // means the original is unreadable too: keep that outcome without reporting original recovery.
    let fetch_recovered =
        |sources: &dyn SourceProvider| -> Option<(SharedSource, Option<deinterlace::Stage>, Arc<VideoFrame>, Option<(Arc<VideoFrame>, f32)>, bool)> {
            let original = sources.bypassed_original(item.item)?;
            let original_stage = source_stage(project, seq, item, t, &original);
            let original_time = video_source_time(item, t, original.info().frame_rate());
            let (first, slate) = fetch_with_slate(&original, original_time, want, original_stage.as_ref());
            if slate {
                return first.ok().map(|frame| (original, None, frame, None, true));
            }
            let frame = first.ok()?;
            let partner = if wants_pair {
                media_interpolation(item, t, &original, seq_rate).and_then(|(next_time, wgt)| {
                    let (second, second_slate) = fetch_with_slate(&original, next_time, want, original_stage.as_ref());
                    if second_slate {
                        return None;
                    }
                    let second = second.ok()?;
                    (second.width == frame.width && second.height == frame.height).then_some((second, wgt))
                })
            } else {
                None
            };
            Some((original, original_stage, frame, partner, false))
        };
    let (frame, partner) = match first {
        Ok(frame) if started_bypassed => {
            if !first_slate {
                let partner = if wants_pair {
                    media_interpolation(item, t, &chosen_src, seq_rate).and_then(|(next_time, wgt)| {
                        let second = deinterlace::fetch(&chosen_src, next_time, want, None).ok()?;
                        (second.width == frame.width && second.height == frame.height).then_some((second, wgt))
                    })
                } else {
                    None
                };
                if wants_pair && partner.is_none() {
                    fallback = Some(StageFallback::Retry);
                }
                (frame, partner)
            } else if let Some((original, original_stage, original_frame, original_partner, slate)) = fetch_recovered(sources) {
                if slate {
                    // The original only supplied a slate too: keep the proxy slate without reporting
                    // original recovery, and do not settle it as a readable bypass.
                    fallback = Some(StageFallback::Retry);
                    retained_slate = true;
                    (frame, None)
                } else {
                    chosen_src = original;
                    chosen_stage = original_stage;
                    fallback = None;
                    (original_frame, original_partner)
                }
            } else {
                // The proxy returned a slate and the original cannot be read: retain the slate,
                // but do not settle it as a readable bypass.
                fallback = Some(StageFallback::Retry);
                retained_slate = true;
                (frame, None)
            }
        }
        Ok(frame) => {
            let bypass_proxy = if chosen_stage.is_some() {
                match sources.stage_source(item.item) {
                    Some(StageSource::Bypassed(proxy)) => Some(proxy),
                    _ => None,
                }
            } else {
                None
            };
            // A monitor source reports a damaged original's slate as a successful frame: distinguish
            // it by the read's outcome, then try the proxy when available.
            if chosen_stage.is_some() && (first_slate || bypass_proxy.is_some()) {
                let proxy = bypass_proxy.or_else(|| if first_slate { sources.proxy_source(item.item) } else { None });
                if let Some(proxy) = proxy
                    && let Some((proxy_frame, proxy_partner)) = fetch_frames(item, t, &proxy, None, want, seq_rate)
                {
                    chosen_src = proxy;
                    chosen_stage = None;
                    fallback = Some(if first_slate { StageFallback::Read } else { StageFallback::Bypass });
                    (proxy_frame, proxy_partner)
                } else {
                    // The proxy cannot be read: keep the slate (or the frame) instead of dropping
                    // the layer, and never report the slate as original recovery.
                    retained_slate = true;
                    if first_slate {
                        fallback = Some(StageFallback::Retry);
                    }
                    (frame, None)
                }
            } else {
                let (partner, partner_slate, partner_failed) = if wants_pair {
                    media_interpolation(item, t, &chosen_src, seq_rate)
                        .map(|(next_time, wgt)| {
                            let (second, slate) = fetch_with_slate(&chosen_src, next_time, want, chosen_stage.as_ref());
                            match second {
                                Ok(second) if second.width == frame.width && second.height == frame.height => (Some((second, wgt)), slate, false),
                                Ok(_) => (None, slate, false),
                                Err(_) => (None, false, !filmcraft_media::pending::is_set()),
                            }
                        })
                        .unwrap_or((None, false, false))
                } else {
                    (None, false, false)
                };
                // The partner read can cross the damage threshold and return a slate, or fail to
                // decode: recheck the bypass and try both proxy frames without the stage.
                let damaged_now =
                    partner_slate || partner_failed || (chosen_stage.is_some() && matches!(sources.stage_source(item.item), Some(StageSource::Bypassed(_))));
                if damaged_now
                    && chosen_stage.is_some()
                    && wants_pair
                    && let Some(proxy) = sources.proxy_source(item.item)
                    && let Some((proxy_frame, Some(proxy_partner))) = fetch_frames(item, t, &proxy, None, want, seq_rate)
                {
                    // Either staged frame of the pair failed: use both frames from the proxy without
                    // the stage.
                    chosen_src = proxy;
                    chosen_stage = None;
                    fallback = Some(if partner_slate || partner_failed { StageFallback::Read } else { StageFallback::Bypass });
                    (proxy_frame, Some(proxy_partner))
                } else if damaged_now {
                    // Keep the first original frame, but never report the damaged pair as final.
                    retained_slate = true;
                    if partner_slate || partner_failed {
                        fallback = Some(StageFallback::Retry);
                    }
                    (frame, None)
                } else {
                    (frame, partner)
                }
            }
        }
        // The original opened but a frame could not be read or decoded: with proxies on, show the
        // proxy as it is (without the stage) instead of losing the picture altogether.
        Err(_) if started_bypassed => {
            let (original, original_stage, frame, partner, slate) = fetch_recovered(sources)?;
            chosen_src = original;
            if slate {
                chosen_stage = None;
                fallback = Some(StageFallback::Retry);
                retained_slate = true;
            } else {
                chosen_stage = original_stage;
                fallback = None;
            }
            (frame, partner)
        }
        Err(_) if chosen_stage.is_some() => {
            let proxy = sources.proxy_source(item.item)?;
            let (frame, partner) = fetch_frames(item, t, &proxy, None, want, seq_rate)?;
            chosen_src = proxy;
            chosen_stage = None;
            fallback = Some(StageFallback::Read);
            (frame, partner)
        }
        Err(_) => return None,
    };
    // A frame thrown away by cancellation must not report the staged output as recovered.
    if filmcraft_media::cancel::cancelled() {
        return None;
    }
    if !filmcraft_media::pending::is_set()
        && let Some(binding) = binding
    {
        if let Some(reason) = fallback {
            sources.stage_fallback(item.item, binding, reason);
        } else if chosen_stage.is_some() && !retained_slate {
            sources.stage_original(item.item, binding);
        }
    }
    let n = decimation(frame.width as f32, src_size.0 as f32 * want);
    Some((chosen_src, frame, n, chosen_stage, partner))
}

/// The media time to ask a source for the video frame a clip shows at timeline `t`. A reversed
/// clip's source time is the instant just before its mirrored position; readers that round the
/// request to the nearest unit of a coarse timescale (MP4) land on the next frame from there,
/// showing one frame past the clip's source range and never its In (#318). Snapped down to the
/// start of the `media_rate` frame that contains it, every reader shows that frame.
pub(crate) fn video_source_time(item: &TrackItem, t: Tick, media_rate: filmcraft_time::FrameRate) -> Tick {
    let ft = item.source_time_at(t);
    if !item.reverse || item.frame_hold.is_some() || media_rate.frame_duration().0 <= 0 {
        return ft;
    }
    media_rate.tick_of(media_rate.frame_at(ft)).clamp(item.source_in.min(ft), ft)
}

/// A decoded media frame with its decode index and the partner of an interpolated pair.
#[derive(Clone, Copy)]
struct MediaFrame<'a> {
    frame: &'a VideoFrame,
    n: usize,
    partner: Option<(&'a VideoFrame, f32)>,
}

/// The linear image of a media clip's `frame`, colour managed, and blended (or, with Optical Flow,
/// motion interpolated) with its partner frame when the clip asks for it.
fn media_image(project: &Project, seq: &Sequence, item: &TrackItem, mf: MediaFrame<'_>) -> Image {
    let MediaFrame { frame, n, partner } = mf;
    let img = colorman::decode(project, item.item, frame, n, &seq.settings.color);
    match partner {
        Some((f2, wgt)) => {
            let b = colorman::decode(project, item.item, f2, n, &seq.settings.color);
            if item.time_interpolation == filmcraft_project::TimeInterpolation::OpticalFlow { flow::interpolate(&img, &b, wgt) } else { img.lerp(&b, wgt) }
        }
        None => img,
    }
}

/// A track item's picture at timeline `t` before any effect (decoded, colour managed, frame
/// blended; nested sequences rendered; graphics rasterised), at `want` of its source size.
pub(crate) fn base_layer(
    project: &Project,
    seq: &Sequence,
    item: &TrackItem,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
    want: f32,
) -> Option<Image> {
    // `ft`: the media time of the frame shown
    let ft = item.source_time_at(t);
    let mt = item.effect_time_at(t);
    let src_size = source_size(project, item.item)?;
    let pi = project.item(item.item)?;
    Some(match &pi.kind {
        ItemKind::Media(_) | ItemKind::Subclip { .. } => {
            let (_, frame, n, _, partner) = media_frame(project, seq, item, t, sources, want, src_size)?;
            media_image(project, seq, item, MediaFrame { frame: &frame, n, partner: partner.as_ref().map(|(f, w)| (f.as_ref(), *w)) })
        }
        ItemKind::Sequence(nested) => {
            let sub = RenderOptions { scale: want, effects: opts.effects, depth: opts.depth + 1, captions: false, working_output: true };
            match item.multicam_angle(nested) {
                // a multi-camera clip shows its angle's track only (nothing for an audio-only angle)
                Some(angle) => match nested.angle_video_track_index(angle) {
                    Some(ti) => render_seq_tracks(project, nested, ft, sub, sources, Some(ti)),
                    None => {
                        let (nw, nh) = output_size(nested, want);
                        Image::new(nw, nh)
                    }
                },
                // A nested sequence shows its captions wherever it is nested, as part of its
                // picture (Premiere does the same), whether or not the outer sequence shows its own.
                None => render_seq(project, nested, ft, RenderOptions { captions: true, ..sub }, sources),
            }
        }
        ItemKind::AdjustmentLayer { .. } => return None,
        ItemKind::Script(_) => return None,
        ItemKind::Graphic { .. } => {
            // standard effects work on the graphic at source resolution, then Motion places it
            let (gw, gh) = (((src_size.0 as f32 * want).ceil() as usize).max(1), ((src_size.1 as f32 * want).ceil() as usize).max(1));
            let mut img = Image::new(gw, gh);
            graphic_clip::render_graphic(item, mt, src_size, &Affine::scale(want as f64, want as f64), &mut img);
            img
        }
    })
}

/// The layer of one clip at timeline `t` with its effects applied, on a canvas the size of the
/// sequence output (transparent elsewhere), before opacity and blending. Used by Apply Match.
pub fn render_clip(
    project: &Project,
    seq_id: ItemId,
    clip: filmcraft_project::ClipId,
    t: Tick,
    opts: RenderOptions,
    sources: &dyn SourceProvider,
) -> Option<Image> {
    let seq = project.sequence(seq_id)?;
    let (_, item) = seq.find_item(clip)?;
    let tc = format_time(t, seq.settings.frame_rate, seq.settings.drop_frame, TimeDisplay::Timecode, seq.settings.sample_rate as i64);
    item_layer(project, seq, item, t, opts, sources, &tc).map(|(img, _, _)| img)
}

/// Frame Blending / Optical Flow on a speed-changed clip, or on media whose frame rate differs from
/// the sequence's (24 fps on 29.97 at 100 %): the later source frame to mix in and its weight
/// (0..1) at timeline `t`, or None when the exact media time falls on a source frame (or the clip
/// plays at 100 % at the sequence's rate, is frame-held, or uses Frame Sampling), or when the later
/// frame lies past the clip's source out. Frame Blending cross-fades the two frames; Optical Flow
/// synthesises the in-between frame from their motion ([`flow`]).
pub fn interpolation_blend(item: &TrackItem, t: Tick, src_rate: filmcraft_time::FrameRate, seq_rate: filmcraft_time::FrameRate) -> Option<(Tick, f32)> {
    if item.time_interpolation == filmcraft_project::TimeInterpolation::FrameSampling || item.frame_hold.is_some() {
        return None;
    }
    if (item.speed.abs() - 1.0).abs() < 1e-9 && src_rate.frame_duration() == seq_rate.frame_duration() {
        return None;
    }
    let mt = item.source_time_at(t);
    if src_rate.frame_duration().0 <= 0 {
        return None;
    }
    // position in source frames from the media origin
    let f = src_rate.frame_at(mt);
    let f0 = src_rate.tick_of(f);
    let frac = (mt - f0).0 as f64 / (src_rate.tick_of(f + 1) - f0).0.max(1) as f64;
    if frac <= 1e-6 {
        return None;
    }
    // the later frame must be part of the clip: from its source out on, the media was trimmed
    // away. A reversed clip starts just before its source out and a forward one can end there;
    // both show their last frame alone.
    let next = src_rate.tick_of(f + 1);
    if next >= item.source_out() {
        return None;
    }
    // the mix depends only on the media position, so reversed clips blend the same pair
    Some((next, frac.clamp(0.0, 1.0) as f32))
}

/// [`interpolation_blend`] for a clip showing `src`. A still image has one picture (it reports
/// 29.97 fps whatever the sequence), so it never needs an in-between frame.
pub(crate) fn media_interpolation(item: &TrackItem, t: Tick, src: &SharedSource, seq_rate: filmcraft_time::FrameRate) -> Option<(Tick, f32)> {
    if src.info().kind == filmcraft_media::MediaKind::Still {
        return None;
    }
    interpolation_blend(item, t, src.info().frame_rate(), seq_rate)
}

/// Largest power-of-two box decimation that keeps at least `target_w` pixels of width.
pub(crate) fn decimation(have_w: f32, target_w: f32) -> usize {
    let mut n = 1usize;
    while n < 16 && have_w / (n as f32 * 2.0) >= target_w.max(1.0) {
        n *= 2;
    }
    n
}

/// Render a single project item (e.g. for the Source monitor) at media time `t`.
pub fn render_item(project: &Project, item: ItemId, t: Tick, scale: f32, sources: &dyn SourceProvider) -> Option<Image> {
    let pi = project.item(item)?;
    match &pi.kind {
        ItemKind::Sequence(s) => Some(render_seq(project, s, t, RenderOptions { scale, ..Default::default() }, sources)),
        _ => {
            let src = sources.source(item)?;
            let f = src.video_frame(FrameRequest { time: t, scale }).ok()?;
            let full_w = src.info().video.as_ref().map_or(f.width, |v| v.width) as f32;
            let n = decimation(f.width as f32, full_w * scale);
            // the Source monitor shows media as SDR Rec. 709 (log/HDR tone mapped per its colour space)
            Some(colorman::decode(project, item, &f, n, &filmcraft_color::ColorPipeline::REC709))
        }
    }
}

/// A shared, clonable source map for tests and simple hosts.
#[derive(Default, Clone)]
pub struct SourceMap(pub std::collections::HashMap<ItemId, SharedSource>);

impl SourceProvider for SourceMap {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.get(&item).cloned()
    }
}

pub fn arc_source(s: impl filmcraft_media::MediaSource + 'static) -> SharedSource {
    Arc::new(s)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod deinterlace_tests;

#[cfg(test)]
mod lumetri_hdr_tests;

#[cfg(test)]
#[path = "adjustment_tests.rs"]
mod adjustment_tests;

#[cfg(test)]
#[path = "mixer_tests.rs"]
mod mixer_tests;

#[cfg(test)]
mod nest_tests;

#[cfg(test)]
#[path = "preview_tests.rs"]
mod preview_tests;

#[cfg(test)]
#[path = "region_tests.rs"]
mod region_tests;

#[cfg(test)]
#[path = "par_tests.rs"]
mod par_tests;

#[cfg(test)]
mod monitor_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn cancelled_monitor_frames_have_no_bytes_and_retries_match_the_reference() {
        let mut project = Project::new("Monitor");
        let settings = filmcraft_project::SequenceSettings { width: 64, height: 36, ..Default::default() };
        let seq = project.new_sequence("Test", settings, 1, 1, None);
        let sources = SourceMap::default();
        let opts = RenderOptions::default();
        let expected = render_sequence_rgba8(&project, seq, Tick::ZERO, opts, &sources);
        let cancel = Arc::new(AtomicBool::new(true));
        let render = || filmcraft_media::cancel::with_cancel(&cancel, || try_monitor_rgba8(&project, seq, Tick::ZERO, opts, &sources));
        assert!(render().is_none());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(render(), Some(expected));
    }
}
