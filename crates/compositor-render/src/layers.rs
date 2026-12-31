use rayon::iter::IntoParallelIterator;
use std::cell::RefCell;

use super::frames::adaptive_samples;
use super::opts::{LayerTiming, Through};
use super::{
    Arc, BlendMode, Buf, Comp, EvalCtx, Image, IndexedParallelIterator, IntoParallelRefIterator, IntoParallelRefMutIterator, Layer, LayerSource, Mat3,
    MatteKind, ParallelIterator, ParallelSlice, ParallelSliceMut, Quality, Region, Renderer, Sampling, Tick, WarpOpts, cache, color, composite_warp_changed,
    masks, styles, vec2,
};

#[cfg(test)]
std::thread_local! {
    pub(crate) static WINDOW_MATRICES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Bounded path probes shared by ordinary placement and paired effect-domain travel.
const SHUTTER_PROBES: usize = 8;

/// Source raster geometry, kept separate from its pixels so cache lookup does not draw it.
#[derive(Clone, Copy)]
struct SourceWindow {
    size: [u32; 2],
    offset: [f64; 2],
    scale: f64,
}

impl SourceWindow {
    fn of(buf: &Buf) -> Self {
        Self { size: [buf.img.width, buf.img.height], offset: buf.offset, scale: buf.scale }
    }
}

/// One CPU box blur, valid only within a single draw of an immutable composition.
/// The same solid item and renderer imply the same dimensions, effective raster
/// scale (including the solid pixel cap), bit depth and colour conversions.
#[derive(PartialEq)]
pub(super) struct SolidBlur {
    item: effectcraft_project::ItemId,
    quality: Quality,
    radius: u64,
    iterations: u64,
    dimensions: u32,
    repeat_edge: bool,
}

/// Blend policy for placing a layer, including optional output-depth quantization.
struct PlacementBlend {
    mode: BlendMode,
    opacity: f32,
    quantize: Option<f32>,
}

/// A motion-blur shutter: the comp's, or for a collapsed precomp's layers the outermost
/// containing comp's (they are drawn into its frames).
#[derive(Clone, Copy)]
struct Shutter {
    /// Shutter angle and phase as fractions of a frame.
    angle: f64,
    phase: f64,
    /// Frame duration (seconds).
    frame: f64,
    /// Samples Per Frame and Adaptive Sample Limit.
    samples: u32,
    limit: u32,
}

impl Shutter {
    /// Seconds from the frame time to sub-sample `i` of `n`, spread over the open shutter.
    fn offset(&self, i: usize, n: usize) -> f64 {
        let f = if n > 1 { i as f64 / (n - 1) as f64 } else { 0.0 };
        (self.phase + self.angle * f) * self.frame
    }
}

/// `files` (a content's) with the files of the buffers made of it that the layer cache kept:
/// `files` itself when they are all its own.
fn with_kept_files(files: Arc<crate::reads::ReadFiles>, kept: &[Arc<crate::reads::ReadFiles>]) -> Arc<crate::reads::ReadFiles> {
    if kept.iter().all(|f| Arc::ptr_eq(f, &files)) {
        return files;
    }
    let mut all = (*files).clone();
    kept.iter().for_each(|f| all.extend(f));
    Arc::new(all)
}

impl<'a> Renderer<'a> {
    /// The layer with its styles: exterior passes and body (cached per pass).
    pub(crate) fn styled(&self, ctx: &EvalCtx, layer: &Layer, mut timing: Option<&mut LayerTiming>) -> Option<StyledLayer> {
        let (content, ckey, files) = self.content_buf_timed(ctx, layer, timing.as_deref_mut())?;
        if !styles::active(ctx, layer) {
            return Some(StyledLayer { passes: vec![], body: content.clone(), content, key: ckey, ckey, plain: true, files });
        }
        let modes = styles::pass_blends(ctx, layer);
        let key = ckey.map(|k| cache::styles_key(ctx, layer, k));
        // (a cached body or pass may have been made of other files than the content: another
        // worker's, or one from disk; the styled layer lists the files of every buffer it holds)
        if let Some((body, body_files)) = self.cached(key) {
            let mut kept_files = vec![body_files];
            let passes: Option<Vec<_>> = modes
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    self.cached(key.map(|k| cache::derive(k, i as u64 + 1))).map(|(b, f)| {
                        kept_files.push(f);
                        (b, *m)
                    })
                })
                .collect();
            if let Some(passes) = passes {
                let files = with_kept_files(files, &kept_files);
                return Some(StyledLayer { passes, body, content, key, ckey, plain: false, files });
            }
        }
        let t0 = web_time::Instant::now();
        let size = ctx.source_size(layer);
        let layer_size = if size.0 == 0 { [ctx.comp.width as f64, ctx.comp.height as f64] } else { [size.0 as f64, size.1 as f64] };
        let st = styles::render(ctx, layer, &content, layer_size);
        if let Some(t) = timing {
            t.cached = false;
            t.effects.push(("layerStyles".into(), t0.elapsed().as_secs_f64() * 1e3));
        }
        // The buffers the cache keeps (another worker's, if it kept them first), made of the
        // content's files; the styled layer then lists the files of every buffer it holds.
        let mut kept_files = vec![];
        let (body, f) = self.keep(key, Arc::new(st.body), &files);
        kept_files.push(f);
        let passes: Vec<_> = st
            .passes
            .into_iter()
            .enumerate()
            .map(|(i, (b, m))| {
                let (b, f) = self.keep(key.map(|k| cache::derive(k, i as u64 + 1)), Arc::new(b), &files);
                kept_files.push(f);
                (b, m)
            })
            .collect();
        let files = with_kept_files(files, &kept_files);
        Some(StyledLayer { passes, body, content, key, ckey, plain: false, files })
    }

    /// The styled layer's buffers in the blending space.
    pub(crate) fn styled_to_blend(&self, st: StyledLayer) -> StyledLayer {
        if self.pipe.to_blend().is_none() {
            return st;
        }
        let body = self.to_blend(st.body, st.key, &st.files);
        let content = if st.plain { body.clone() } else { self.to_blend(st.content, st.ckey, &st.files) };
        let passes =
            st.passes.into_iter().enumerate().map(|(i, (b, m))| (self.to_blend(b, st.key.map(|k| cache::derive(k, i as u64 + 1)), &st.files), m)).collect();
        StyledLayer { passes, body, content, ..st }
    }

    pub(crate) fn sampling(&self, layer: &Layer) -> effectcraft_raster::Sampling {
        if self.quality(layer) == Quality::Draft {
            // Draft quality: no interpolation (nearest neighbour), as After Effects' Draft.
            effectcraft_raster::Sampling::Nearest
        } else if self.opts.draft {
            effectcraft_raster::Sampling::Bilinear
        } else if layer.switches.sampling == Sampling::Bicubic {
            effectcraft_raster::Sampling::Bicubic
        } else {
            effectcraft_raster::Sampling::Bilinear
        }
    }

    /// The region of interest of a top-level 2D frame: (x, y) offset of the output in output
    /// pixels and its size. `None` renders the whole comp (no ROI, or a nested comp).
    pub fn roi_offset(&self) -> Option<(f64, f64, u32, u32)> {
        let r = self.opts.roi.filter(|_| self.top)?;
        let s = self.opts.scale;
        if r[2] <= 0.0 || r[3] <= 0.0 {
            return None;
        }
        Some(((r[0] * s).round(), (r[1] * s).round(), ((r[2] * s).round() as u32).max(1), ((r[3] * s).round() as u32).max(1)))
    }

    /// The region of interest's offset in output pixels for 3D projection (0 without one).
    pub(crate) fn out_offset(&self) -> (f64, f64) {
        self.roi_offset().map_or((0.0, 0.0), |(x, y, _, _)| (x, y))
    }

    /// Scaled comp pixel → output pixel: the region of interest's offset.
    fn out_matrix(&self) -> Mat3 {
        match self.roi_offset() {
            Some((x, y, _, _)) => Mat3::translate(vec2(-x, -y)),
            None => Mat3::IDENTITY,
        }
    }

    /// Buffer pixel → output pixel matrix for the layer at the context time.
    fn buf_matrix(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> Mat3 {
        self.window_matrix(ctx, layer, SourceWindow::of(buf))
    }

    fn window_matrix(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> Mat3 {
        #[cfg(test)]
        WINDOW_MATRICES.with(|n| n.set(n.get() + 1));
        let l2c = if ctx.effects_in_comp(layer) { Mat3::IDENTITY } else { self.layer_to_comp(ctx, layer).0 };
        self.place_matrix(self.outer.map_or(l2c, |o| o * l2c), window)
    }

    /// Buffer pixel → output pixel matrix for a layer → (top-level) comp matrix.
    fn place_matrix(&self, l2c: Mat3, window: SourceWindow) -> Mat3 {
        let s = self.opts.scale;
        self.out_matrix()
            * Mat3::scale(vec2(s, s))
            * l2c
            * Mat3::scale(vec2(1.0 / window.scale, 1.0 / window.scale))
            * Mat3::translate(vec2(-window.offset[0], -window.offset[1]))
    }

    /// The collapsed precomp layers this comp is drawn through, outermost first.
    fn links(&self) -> impl Iterator<Item = &Through<'a>> {
        self.through.iter().map_while(Option::as_ref)
    }

    /// The shutter of a layer's motion blur: its comp's, or for a collapsed precomp's layers the
    /// outermost containing comp's.
    fn shutter(&self, ctx: &EvalCtx) -> Shutter {
        let c: &Comp = match self.links().next() {
            Some(l) => l.comp,
            None => ctx.comp,
        };
        Shutter {
            angle: c.shutter_angle / 360.0,
            phase: c.shutter_phase / 360.0,
            frame: c.frame_duration().seconds(),
            samples: c.motion_blur_samples,
            limit: c.motion_blur_adaptive_limit,
        }
    }

    /// Whether a layer moves within the shutter: its own motion blur, or that of a collapsed
    /// precomp layer it is drawn through.
    fn blurred(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.mb_on(ctx, layer) || (!self.through_lost && self.links().any(|l| l.blur))
    }

    /// The collapsed precomps' matrix (nested comp → the frame's comp) and the nested comp's time
    /// `dt` seconds into the outermost comp's shutter: each precomp layer moves if it is motion
    /// blurred, and times map down through each one (stretch, time remapping).
    fn outer_at(&self, ctx: &EvalCtx, dt: f64) -> (Option<Mat3>, Tick) {
        let shift = Tick::from_seconds_f64(dt);
        let mut outer: Option<Mat3> = None;
        let mut t: Option<Tick> = None;
        for l in self.links() {
            let at = EvalCtx { comp_id: l.comp_id, comp: l.comp, time: t.unwrap_or(l.time + shift), ..*ctx };
            let (m, _) = if l.blur { at.layer_to_comp(l.layer) } else { EvalCtx { time: l.time, ..at }.layer_to_comp(l.layer) };
            outer = Some(outer.map_or(m, |o| o * m));
            t = Some(at.nested_time(l.layer));
        }
        (outer, t.unwrap_or(ctx.time + shift))
    }

    /// [`Self::buf_matrix`] for the motion-blur sub-sample `dt` seconds into the shutter: the
    /// layer moves if it is motion blurred, the collapsed precomps above it if theirs are.
    fn buf_matrix_at(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, dt: f64) -> Mat3 {
        self.window_matrix_at(ctx, layer, SourceWindow::of(buf), dt)
    }

    fn window_matrix_at(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow, dt: f64) -> Mat3 {
        if self.through_lost || self.links().next().is_none() {
            return self.window_matrix(&ctx.at(ctx.time + Tick::from_seconds_f64(dt)), layer, window);
        }
        let (outer, t) = self.outer_at(ctx, dt);
        let lctx = if self.mb_on(ctx, layer) { ctx.at(t) } else { *ctx };
        let l2c = if ctx.effects_in_comp(layer) { Mat3::IDENTITY } else { self.layer_to_comp(&lctx, layer).0 };
        self.place_matrix(outer.map_or(l2c, |o| o * l2c), window)
    }

    /// Shape and text content that animates within the shutter (paths, Trim Paths, text
    /// animators…) of a motion-blurred layer: the times its source is drawn at and averaged,
    /// Samples Per Frame of them, as After Effects does for shape layers. `None` when the content
    /// holds still (compared through its cache key, which leaves the transform out).
    pub(crate) fn content_times(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Vec<Tick>> {
        if !matches!(layer.source, LayerSource::Shape | LayerSource::Text) || !self.mb_on(ctx, layer) {
            return None;
        }
        let sh = self.shutter(ctx);
        if sh.angle <= 0.0 || (self.independent_2d(ctx, layer) && cache::static_content(layer)) {
            return None;
        }
        let n = if self.opts.draft { 4 } else { (sh.samples as usize).clamp(2, 64) };
        let times: Vec<Tick> = (0..n).map(|i| self.outer_at(ctx, sh.offset(i, n)).1).collect();
        let key = |t: Tick| cache::layer_key(&ctx.at(t), layer, 1.0, false, false);
        let k0 = key(*times.first()?)?;
        let moves = [times.get(n / 2), times.last()].into_iter().flatten().any(|t| key(*t) != Some(k0));
        moves.then_some(times)
    }

    /// Placement samples for a shape whose transform is baked before composition-space
    /// effects. Probe returning paths independently of the preferred sample count, then use
    /// the ordinary adaptive range without changing source or mask sampling.
    pub(crate) fn effect_source_times(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Vec<Tick>> {
        self.effect_source_times_with(ctx, layer, None)
    }

    pub(crate) fn effect_source_times_with(&self, ctx: &EvalCtx, layer: &Layer, source: Option<&Buf>) -> Option<Vec<Tick>> {
        if self.paired_effect_source_for(ctx, layer).is_some() {
            return None;
        }
        let content = self.content_times(ctx, layer);
        if !ctx.effects_in_comp(layer) || !self.mb_on(ctx, layer) {
            return content;
        }
        let sh = self.shutter(ctx);
        if sh.angle <= 0.0 {
            return content;
        }
        let preferred = if self.opts.draft { 4 } else { (sh.samples as usize).clamp(2, 64) };
        let probes = preferred.max(SHUTTER_PROBES);
        let matrix = |i| self.layer_to_comp(&ctx.at(self.outer_at(ctx, sh.offset(i, probes)).1), layer).0.0;
        let first = matrix(0);
        if !(1..probes).any(|i| matrix(i) != first) {
            return content;
        }
        let samples = if self.opts.draft {
            4
        } else {
            let window = match source {
                Some(source) => SourceWindow::of(source),
                None => self.effect_source_window(ctx, layer, content.as_deref())?,
            };
            adaptive_samples(self.window_effect_travel(ctx, layer, window), sh.samples, sh.limit)
        };
        Some((0..samples).map(|i| self.outer_at(ctx, sh.offset(i, samples)).1).collect())
    }

    /// Predict the source's raster geometry without building its pixels. Masks retain this
    /// window; content blur unions the same per-time windows and uses the same fallback limits.
    fn effect_source_window(&self, ctx: &EvalCtx, layer: &Layer, times: Option<&[Tick]>) -> Option<SourceWindow> {
        let at = |ctx: &EvalCtx| {
            let contents = layer.props.sub("contents")?;
            let scale = self.raster_scale(ctx, layer);
            let window = super::shapes::raster_bounds(ctx, layer, contents)
                .map(|bounds| bounds.intersect(kurbo::Rect::new(-20000.0, -20000.0, 20000.0, 20000.0)))
                .and_then(|bounds| super::text::raster_window(bounds, scale, self.raster_clip(ctx, layer)));
            let (width, height, offset) = window.unwrap_or((1, 1, [0.0; 2]));
            Some(SourceWindow { size: [width, height], offset, scale })
        };
        let Some(times) = times else { return at(ctx) };
        let windows: Vec<_> = times.iter().filter_map(|time| at(&ctx.at(*time))).collect();
        let scale = windows.first()?.scale;
        let offset = [0, 1].map(|axis| windows.iter().map(|window| window.offset[axis]).fold(f64::MIN, f64::max));
        let width = windows.iter().map(|window| offset[0] - window.offset[0] + window.size[0] as f64).fold(0.0, f64::max).ceil();
        let height = windows.iter().map(|window| offset[1] - window.offset[1] + window.size[1] as f64).fold(0.0, f64::max).ceil();
        if windows.iter().any(|window| (window.scale - scale).abs() > 1e-9) || !(width * height).is_finite() || width * height > (1u64 << 26) as f64 {
            return at(ctx);
        }
        Some(SourceWindow { size: [width as u32, height as u32], offset, scale })
    }

    /// Whether a comp-space shape effect needs child and collapsed-ancestor motion sampled together.
    /// A single pre-averaged child buffer would otherwise combine unrelated shutter times at placement.
    pub fn paired_effect_motion(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        if self.paired_effect_source.is_some()
            || self.through_lost
            || !ctx.effects_in_comp(layer)
            || !self.mb_on(ctx, layer)
            || !self.links().any(|link| link.blur)
        {
            return false;
        }
        let shutter = self.shutter(ctx);
        if shutter.angle <= 0.0 {
            return false;
        }
        // Preferred endpoints alone can agree after a full excursion. Keep at least the
        // bounded travel probes, while retaining finer preferred-time detection too.
        let samples = (if self.opts.draft { 4 } else { shutter.samples.clamp(2, 64) as usize }).max(SHUTTER_PROBES);
        let (first_outer, first_time) = self.outer_at(ctx, shutter.offset(0, samples));
        let first_child = self.layer_to_comp(&ctx.at(first_time), layer).0;
        let mut child_moves = false;
        let mut outer_moves = false;
        for i in 1..samples {
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, samples));
            child_moves |= self.layer_to_comp(&ctx.at(time), layer).0 != first_child;
            outer_moves |= outer != first_outer;
        }
        child_moves && outer_moves
    }

    /// Streams correlated effect/placement samples, keeping only one masked source and one result at a time.
    /// Source/content and mask blur retain their original policy; only the baked transform and outer placement
    /// advance together. The caller averages complete layer composites, including their blend and opacity.
    pub fn sample_paired_effect_motion(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        mut draw: impl FnMut(&Renderer<'_>, &EvalCtx<'_>, f32) -> Option<()>,
    ) -> Option<()> {
        let source = self.masked_source(ctx, layer)?;
        let shutter = self.shutter(ctx);
        let samples = if self.opts.draft { 4 } else { adaptive_samples(self.paired_effect_travel(ctx, layer, &source), shutter.samples, shutter.limit) };
        for i in 0..samples {
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, samples));
            let sample = Renderer {
                outer,
                through: [None; super::opts::MAX_THROUGH],
                through_lost: false,
                // These pixels also depend on the original masked source's context. Do not store them under
                // an ordinary instantaneous-layer key or replace the unchanged renderer's cached buffers.
                cache: None,
                paired_effect_source: Some((ctx.comp_id, layer.id.0, time, &source)),
                ..*self
            };
            draw(&sample, &ctx.at(time), 1.0 / samples as f32)?;
        }
        Some(())
    }

    /// The layer's source drawn at each of `times` and averaged (premultiplied) on the union of
    /// their bounds. Content that also changes its raster scale within the shutter, or would need
    /// an outsized buffer, is drawn once.
    pub(crate) fn blurred_source(&self, ctx: &EvalCtx, layer: &Layer, times: &[Tick]) -> Option<Buf> {
        let bufs: Vec<Buf> = times.iter().filter_map(|t| self.source(&ctx.at(*t), layer)).collect();
        let scale = bufs.first()?.scale;
        // Pixel = layer point × scale + offset: with the largest offset every buffer lands at
        // x + (off - its offset) ≥ 0.
        let off = [0, 1].map(|i| bufs.iter().map(|b| b.offset[i]).fold(f64::MIN, f64::max));
        let w = bufs.iter().map(|b| off[0] - b.offset[0] + b.img.width as f64).fold(0.0, f64::max).ceil();
        let h = bufs.iter().map(|b| off[1] - b.offset[1] + b.img.height as f64).fold(0.0, f64::max).ceil();
        if bufs.iter().any(|b| (b.scale - scale).abs() > 1e-9) || !(w * h).is_finite() || w * h > (1u64 << 26) as f64 {
            return self.source(ctx, layer);
        }
        let mut acc = Image::new(w as u32, h as u32);
        let k = 1.0 / bufs.len() as f32;
        for b in &bufs {
            let m = Mat3::translate(vec2(off[0] - b.offset[0], off[1] - b.offset[1]));
            effectcraft_raster::accumulate_warp(&mut acc, &b.img, &m, effectcraft_raster::Sampling::Bilinear, k);
        }
        Some(Buf { img: acc, offset: off, scale })
    }

    /// A processed-layer cache key that also covers content motion blur (the averaged source
    /// depends on the content at every sub-sample).
    pub(crate) fn content_key(&self, ctx: &EvalCtx, layer: &Layer, key: Option<u64>) -> Option<u64> {
        let k = self.mask_gate_key(ctx, layer, key)?;
        // A layer that reads other layers through its effects' layer parameters gets them drawn
        // by this renderer: the switches it passes down (Switches Affect Nested Comps, what the
        // comps above pass down, motion blur on) change those pixels, not just the layers' own.
        let k = if cache::reads_layers(ctx, layer) { cache::derive(k, self.nested_look()) } else { k };
        let Some(times) = self.effect_source_times(ctx, layer) else { return Some(k) };
        times.iter().try_fold(cache::derive(k, 0x6d62_6c72), |d, t| Some(cache::derive(d, cache::layer_key(&ctx.at(*t), layer, 1.0, false, false)?)))
    }

    /// Whether a layer is motion blurred: the render options, the comp's Enable Motion Blur
    /// switch in effect ([`Self::comp_motion_blur`]: a nested comp follows the comp it is
    /// rendered in when switches affect nested comps) and the layer's own switch. Layer motion,
    /// mask motion blur, effects that read the shutter and 3D all ask this.
    pub(crate) fn mb_on(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.opts.motion_blur && self.comp_motion_blur(ctx) && layer.switches.motion_blur
    }

    /// What a layer's mask motion blur may do in this render (see [`masks::MaskBlur`]): gated
    /// like [`Self::mb_on`] by the render options and the comp's switch in effect.
    pub(crate) fn mask_blur(&self, ctx: &EvalCtx, layer: &Layer) -> masks::MaskBlur {
        masks::MaskBlur {
            allowed: self.opts.motion_blur && self.comp_motion_blur(ctx),
            layer: layer.switches.motion_blur,
            samples: if self.opts.draft { 4 } else { ctx.comp.motion_blur_samples as usize },
        }
    }

    /// A cache key of a masked layer's buffer, told apart when mask motion blur can't run at all
    /// in this render ([`Self::mask_blur`]'s gate: the render options, the comp's switch in
    /// effect, which for a nested comp is not its own).
    /// The key has the layer's own motion blur state, but a mask set to On blurs without it.
    pub(crate) fn mask_gate_key(&self, ctx: &EvalCtx, layer: &Layer, key: Option<u64>) -> Option<u64> {
        // Queue jobs share this cache but may override Proxy Use differently. The item's
        // proxy switch alone does not describe the source a renderer actually reads.
        let k = key?;
        let k = match self.opts.proxy {
            effectcraft_project::render_queue::ProxyUse::CurrentSettings => k,
            effectcraft_project::render_queue::ProxyUse::UseAll => cache::derive(k, 0x7072_6f78_7901),
            effectcraft_project::render_queue::ProxyUse::UseCompOnly => cache::derive(k, 0x7072_6f78_7902),
            effectcraft_project::render_queue::ProxyUse::UseNone => cache::derive(k, 0x7072_6f78_7903),
        };
        let masked = layer.masks().is_some_and(|m| !m.children.is_empty());
        Some(if masked && !self.mask_blur(ctx, layer).allowed { cache::derive(k, 0x6d62_6f66) } else { k })
    }

    /// No inherited motion or instance-specific values outside this layer's properties.
    pub(super) fn independent_2d(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        !layer.is_3d()
            && layer.parent.is_none()
            && layer.auto_orient == effectcraft_project::AutoOrient::Off
            && self.outer.is_none()
            && !self.through_lost
            && self.links().next().is_none()
            && ctx.property_overrides.is_empty()
            && ctx.media_overrides.is_empty()
    }

    /// Motion-blur sub-samples for a layer buffer (1 = no motion blur). As in After Effects, a 2D
    /// layer gets about one sample per output pixel its corners travel during the shutter,
    /// at least Samples Per Frame and at most the comp's Adaptive Sample Limit; a layer that
    /// does not move within the shutter is drawn once.
    fn mb_samples(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> usize {
        if self.paired_effect_source_for(ctx, layer).is_some() || !self.blurred(ctx, layer) {
            return 1;
        }
        // Only placement is constant. Source animation and mask blur sample independently.
        if self.independent_2d(ctx, layer) && layer.transform().is_some_and(|tr| !tr.any_animated()) {
            return 1;
        }
        let travel = self.shutter_travel(ctx, layer, buf);
        if travel < 1e-3 {
            return 1;
        }
        if self.opts.draft {
            return 4;
        }
        let sh = self.shutter(ctx);
        adaptive_samples(travel, sh.samples, sh.limit)
    }

    /// The paired source can cross a composition-space effect field even when child and ancestor transforms
    /// cancel in the final image. Count that traversal too, at the output scale and at each probed ancestor scale.
    /// Keeping ancestor-only travel also preserves the density of the previous placement sampler.
    /// The same field traversal sizes unpaired sampling when only the child moves.
    fn paired_effect_travel(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> f64 {
        self.window_effect_travel(ctx, layer, SourceWindow::of(buf))
    }

    fn window_effect_travel(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> f64 {
        let shutter = self.shutter(ctx);
        let placements: [(Mat3, Mat3); SHUTTER_PROBES] = std::array::from_fn(|i| {
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, SHUTTER_PROBES));
            (outer.unwrap_or(Mat3::IDENTITY), self.layer_to_comp(&ctx.at(time), layer).0)
        });
        let mut travel = self.window_shutter_travel(ctx, layer, window);
        travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(placements[i].1, window)));
        travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(placements[i].0 * placements[i].1, window)));
        // A changing ancestor scale must not hide the child's field traversal behind a smaller center-time scale.
        // The matrices were evaluated once above; these additional bounded probes only apply stored transforms.
        for (outer, _) in &placements {
            travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(*outer * placements[i].1, window)));
        }
        travel
    }

    /// Largest distance (output pixels) a corner of the layer buffer moves during the shutter,
    /// measured along the path at a few points.
    fn shutter_travel(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> f64 {
        self.window_shutter_travel(ctx, layer, SourceWindow::of(buf))
    }

    fn window_shutter_travel(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> f64 {
        let shutter = self.shutter(ctx);
        Self::corner_travel(window, |i| self.window_matrix_at(ctx, layer, window, shutter.offset(i, SHUTTER_PROBES)))
    }

    fn corner_travel(window: SourceWindow, mut matrix: impl FnMut(usize) -> Mat3) -> f64 {
        let (w, h) = (window.size[0] as f64, window.size[1] as f64);
        let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h), (w * 0.5, h * 0.5)];
        let mut prev: Option<Vec<effectcraft_geom::Vec2>> = None;
        let mut travel = vec![0.0f64; corners.len()];
        for i in 0..SHUTTER_PROBES {
            let m = matrix(i);
            let pts: Vec<_> = corners.iter().map(|&(x, y)| m.apply(vec2(x, y))).collect();
            if let Some(p) = &prev {
                for (k, (a, b)) in p.iter().zip(&pts).enumerate() {
                    travel[k] += (b.x - a.x).hypot(b.y - a.y);
                }
            }
            prev = Some(pts);
        }
        travel.into_iter().fold(0.0, f64::max)
    }

    /// Canvas pixels that compositing `buf` for `layer` can change: the transformed buffer's
    /// bounds plus the resampling footprint. Stencil/silhouette modes, motion blur and
    /// perspective fall back to the whole canvas.
    ///
    /// A quantised buffer placed pixel-exactly (integer translation, Normal, 100%) over a blank
    /// canvas leaves exactly its own (quantised) pixels: nothing to re-quantise.
    fn footprint(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, opacity: f32, blank: bool, placement: Option<&Placement>) -> Region {
        if layer.blend_mode.is_stencil() {
            return Region::Full;
        }
        let m = match placement {
            Some(pl) => {
                let [matrix] = pl.matrices.as_slice() else { return Region::Full };
                *matrix
            }
            None if self.mb_samples(ctx, layer, buf) > 1 => return Region::Full,
            None => self.buf_matrix(ctx, layer, buf),
        };
        if !m.is_affine() {
            return Region::Full;
        }
        let matte = layer.track_matte.is_some_and(|tm| tm.layer != layer.id && ctx.comp.layer(tm.layer).is_some());
        let k = &m.0;
        let integral = |v: f64| v == v.round();
        if blank
            && layer.blend_mode == BlendMode::Normal
            && opacity == 1.0
            && !matte
            && !layer.preserve_transparency
            && self.pipe.to_blend().is_none()
            && k[0][0] == 1.0
            && k[1][1] == 1.0
            && k[0][1] == 0.0
            && k[1][0] == 0.0
            && integral(k[0][2])
            && integral(k[1][2])
        {
            return Region::Empty;
        }
        let (w, h) = (buf.img.width as f64, buf.img.height as f64);
        let c = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| m.apply(vec2(x, y)));
        let (x0, x1) = (c.iter().map(|p| p.x).fold(f64::INFINITY, f64::min), c.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max));
        let (y0, y1) = (c.iter().map(|p| p.y).fold(f64::INFINITY, f64::min), c.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max));
        color::PxRect::covering(x0, y0, x1, y1, 3.0).map_or(Region::Full, Region::Rect)
    }

    /// How a processed layer buffer lands in the output: one buffer → output matrix, or one per
    /// motion-blur sub-sample (averaged), with the layer's sampling filter and dissolve seed.
    pub fn placement(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> Placement {
        self.placement_at(ctx, layer, buf, self.mb_samples(ctx, layer, buf))
    }

    /// Where each buffer of a styled layer lands, all at the same motion-blur sub-samples, so
    /// the whole stack can be composited one sub-sample at a time.
    pub fn styled_placement(&self, ctx: &EvalCtx, layer: &Layer, st: &StyledLayer) -> StyledPlacement {
        let bufs = std::iter::once(&st.content).chain(st.passes.iter().map(|(b, _)| b)).chain(std::iter::once(&st.body));
        let samples = bufs.map(|b| self.mb_samples(ctx, layer, b)).max().unwrap_or(1);
        let at = |b: &Buf| self.placement_at(ctx, layer, b, samples);
        StyledPlacement { content: at(&st.content), passes: st.passes.iter().map(|(b, _)| at(b)).collect(), body: at(&st.body), samples }
    }

    fn placement_at(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, samples: usize) -> Placement {
        let (sampling, seed) = (self.sampling(layer), layer.id.0 as u32);
        if samples <= 1 {
            return Placement { matrices: vec![self.buf_matrix(ctx, layer, buf)], sampling, seed };
        }
        let sh = self.shutter(ctx);
        let matrices = (0..samples).map(|i| self.buf_matrix_at(ctx, layer, buf, sh.offset(i, samples))).collect();
        Placement { matrices, sampling, seed }
    }

    /// Draw a processed layer into `target` (transform, motion blur) with `mode`/`opacity`.
    pub(crate) fn place(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, target: &mut Image, mode: BlendMode, opacity: f32) {
        Self::place_changed(self.placement(ctx, layer, buf), buf, target, PlacementBlend { mode, opacity, quantize: None });
    }

    /// [`Self::place`], returning the target pixels it changed when the warp tracked them (then
    /// also quantised to `quantize` levels; see [`composite_warp_changed`]).
    fn place_changed(pl: Placement, buf: &Buf, target: &mut Image, blend: PlacementBlend) -> Option<[u32; 4]> {
        let PlacementBlend { mode, opacity, quantize } = blend;
        let opts = WarpOpts { sampling: pl.sampling, opacity, mode, seed: pl.seed, clip: None };
        if let [m] = pl.matrices.as_slice() {
            return composite_warp_changed(target, &buf.img, m, &opts, quantize);
        }
        // Sub-samples sum straight into one buffer (each warp is row-parallel).
        let mut acc = Image::new(target.width, target.height);
        let k = 1.0 / pl.matrices.len() as f32;
        let mut source = effectcraft_raster::warp::WarpSource::new(&buf.img);
        for m in &pl.matrices {
            source.accumulate(&mut acc, m, opts.sampling, k);
        }
        target.blend_from(&acc, mode, opacity, pl.seed);
        None
    }

    /// Cheap identity for the mixed-radii case: item plus resolved radius.
    /// A mismatch against the retained buffer skips full validation (and
    /// seeding) for this layer, bounding the overhead when radii vary and
    /// reuse can never hit; the next layer seeds afresh.
    fn blur_fingerprint(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(effectcraft_project::ItemId, u64)> {
        use effectcraft_keyframe::Value;
        use effectcraft_project::Node;

        let LayerSource::Solid { item } = layer.source else { return None };
        // Expression layers are rejected by `solid_blur`; don't evaluate them here either.
        if cache::has_expression(&layer.props) {
            return None;
        }
        let [Node::Group(g)] = layer.effects()?.children.as_slice() else { return None };
        let Value::Scalar(radius) = ctx.value(layer, g.get("radius")?) else { return None };
        Some((item, radius.to_bits()))
    }

    fn solid_blur(&self, ctx: &EvalCtx, layer: &Layer) -> Option<SolidBlur> {
        use effectcraft_keyframe::Value;
        use effectcraft_project::{GroupKind, Node};

        let LayerSource::Solid { item } = layer.source else { return None };
        // A layer with an expression is never shared, so reject it before evaluating anything.
        if cache::has_expression(&layer.props) {
            return None;
        }
        if layer.switches.adjustment
            || !layer.switches.effects
            || layer.switches.collapse
            || layer.track_matte.is_some()
            || layer.preserve_transparency
            || self.active_accel().is_some()
            || self.profile.is_some()
            || self.footage.called_off()
        {
            return None;
        }
        let [Node::Group(g)] = layer.effects()?.children.as_slice() else { return None };
        if !matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.blur.fastbox")
            || !g.enabled
            || g.children.len() != 4
            || !self.independent_2d(ctx, layer)
            || layer.layer_styles().is_some()
            || layer.masks().is_some_and(|m| !m.children.is_empty())
        {
            return None;
        }
        // Accept only the complete, flat built-in schema. Resolve keys at this
        // layer's time before comparing, including the fractional radius.
        let value = |name| g.get(name).map(|p| ctx.value(layer, p));
        let Value::Scalar(radius) = value("radius")? else { return None };
        let Value::Scalar(iterations) = value("iterations")? else { return None };
        let Value::Enum(dimensions) = value("dimensions")? else { return None };
        let Value::Bool(repeat_edge) = value("repeatEdge")? else { return None };
        Some(SolidBlur { item, quality: self.quality(layer), radius: radius.to_bits(), iterations: iterations.to_bits(), dimensions, repeat_edge })
    }

    fn draw_plain(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, canvas: &mut Image, opacity: f32, blank: bool) -> Region {
        // Reuse the warp's actual samples for bounds. Preserve evaluation order
        // for expressions, inherited transforms and isolated composites.
        let reuse = layer.track_matte.is_none() && !layer.preserve_transparency && self.independent_2d(ctx, layer) && !cache::has_expression(&layer.props);
        let placement = reuse.then(|| self.placement(ctx, layer, buf));
        // Pixels the warp tracks are quantised as it blends them (nothing left to do); the
        // footprint is still needed when it doesn't, or when no pixel needs quantising.
        let footprint = self.footprint(ctx, layer, buf, opacity, blank, placement.as_ref());
        let quantize = if footprint == Region::Empty { None } else { self.pipe.levels };
        let matte = layer.track_matte.is_some_and(|tm| tm.layer != layer.id && ctx.comp.layer(tm.layer).is_some());
        if matte || layer.preserve_transparency {
            // Render in isolation, then matte / preserve transparency, then blend.
            let mut iso = Image::new(canvas.width, canvas.height);
            let drawn =
                Self::place_changed(self.placement(ctx, layer, buf), buf, &mut iso, PlacementBlend { mode: BlendMode::Normal, opacity: 1.0, quantize: None });
            if matte && layer.blend_mode == BlendMode::Normal && let Some(bounds) = drawn
                // Zero times a nonfinite alpha can change even untouched pixels.
                && (!layer.preserve_transparency || canvas.data.par_iter().all(|p| p[3].is_finite()))
            {
                let bounds = self.apply_track_matte(ctx, layer, &mut iso, None, Some(bounds));
                zip_rect(canvas, &iso, bounds, |dst, src| {
                    let mut sp = *src;
                    if layer.preserve_transparency {
                        for c in &mut sp {
                            *c *= dst[3];
                        }
                    }
                    if sp[3] <= 0.0 {
                        return;
                    }
                    for c in &mut sp {
                        *c *= opacity;
                    }
                    // Opacity is applied once, above. The last argument is the Dissolve noise, which
                    // Normal ignores; `Image::blend_from` passes the same 0.5 for non-Dissolve modes.
                    *dst = effectcraft_color::blend_pixel(BlendMode::Normal, *dst, sp, 0.5);
                });
            } else {
                self.composite_iso(ctx, layer, iso, canvas, opacity);
            }
            return footprint;
        }
        let pl = placement.unwrap_or_else(|| self.placement(ctx, layer, buf));
        match Self::place_changed(pl, buf, canvas, PlacementBlend { mode: layer.blend_mode, opacity, quantize }) {
            Some(_) if quantize.is_some() => Region::Empty,
            drawn => narrow(footprint, drawn),
        }
    }

    /// Draw a 2D layer into `canvas`; returns the region it may have changed.
    pub(crate) fn draw_layer(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Image, blank: bool) -> Region {
        self.draw_layer_reusing(ctx, layer, canvas, blank, &mut None)
    }

    pub(super) fn draw_layer_reusing(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        canvas: &mut Image,
        blank: bool,
        previous: &mut Option<(SolidBlur, Arc<Buf>)>,
    ) -> Region {
        let blur = match previous.as_ref() {
            Some((key, _)) if self.blur_fingerprint(ctx, layer) != Some((key.item, key.radius)) => None,
            _ => self.solid_blur(ctx, layer),
        };
        let shared = previous.take().filter(|(key, _)| Some(key) == blur.as_ref());
        let opacity = ctx.opacity(layer) as f32 * self.opacity_mul;
        if self.quality(layer) == Quality::Wireframe && !layer.switches.adjustment {
            self.draw_wireframe(ctx, layer, canvas);
            return Region::Full;
        }
        if opacity <= 0.0 && !layer.switches.adjustment {
            return Region::Empty;
        }
        if layer.switches.adjustment {
            self.draw_adjustment(ctx, layer, canvas, opacity);
            return Region::Full;
        }
        if self.paired_effect_motion(ctx, layer) {
            let backdrop = canvas.clone();
            let mut accumulated = Image::new(canvas.width, canvas.height);
            let mut sample_canvas = backdrop.clone();
            let sampled = self.sample_paired_effect_motion(ctx, layer, |sample, at, weight| {
                sample_canvas.data.clone_from(&backdrop.data);
                sample.draw_layer(at, layer, &mut sample_canvas, blank);
                for (dst, src) in accumulated.data.iter_mut().zip(&sample_canvas.data) {
                    for channel in 0..4 {
                        dst[channel] += src[channel] * weight;
                    }
                }
                Some(())
            });
            if sampled.is_some() {
                *canvas = accumulated;
            }
            return Region::Full;
        }
        // Only the finished pixels are shared. Placement, opacity, blend and
        // quantisation still belong to this layer. Release a miss before building.
        if let Some((key, body)) = shared {
            let changed = self.draw_plain(ctx, layer, &body, canvas, opacity, blank);
            *previous = Some((key, body));
            return changed;
        }
        let mut timing = self.profile.map(|_| LayerTiming { depth: self.depth, layer: layer.name.clone(), ..Default::default() });
        let t0 = web_time::Instant::now();
        let Some(st) = self.styled(ctx, layer, timing.as_mut()) else { return Region::Empty };
        let st = self.styled_to_blend(st);
        let t1 = web_time::Instant::now();
        let changed = if st.plain {
            *previous = blur.map(|key| (key, st.body.clone()));
            self.draw_plain(ctx, layer, &st.body, canvas, opacity, blank)
        } else {
            self.composite_styled(ctx, layer, &st, canvas, opacity);
            Region::Full
        };
        if let (Some(prof), Some(mut timing)) = (self.profile, timing) {
            timing.process_ms = (t1 - t0).as_secs_f64() * 1e3;
            timing.composite_ms = t1.elapsed().as_secs_f64() * 1e3;
            if let Ok(mut v) = prof.lock() {
                v.push(timing);
            }
        }
        changed
    }

    /// Composite a styled layer: exterior passes with their own modes and the body with the
    /// layer's mode, the outside of a Stroke combined beside the body where they share a pixel
    /// (see `styles::blend_beside_body`); the layer's opacity fades the whole stack. Knockout
    /// clears what is below the layer's content; switched-off R/G/B channels keep the values
    /// below. With motion blur the whole stack is composited at each sub-sample and the results
    /// averaged, so the passes and the body cover the layers below together, as they do at each
    /// sub-sample. A Dissolve body is the exception: its sub-samples are averaged first and
    /// dissolved once, as a plain Dissolve layer is, so its grain does not turn into a ramp.
    fn composite_styled(&self, ctx: &EvalCtx, layer: &Layer, st: &StyledLayer, canvas: &mut Image, opacity: f32) {
        let bl = styles::blending(ctx, layer);
        let pl = self.styled_placement(ctx, layer, st);
        let (w, h) = (canvas.width, canvas.height);
        let rect = styled_rect(layer, st, &pl, bl.knockout > 0, w, h);
        // Scratch for the knockout shape and the body/ring shares, reused across sub-samples
        // and only cleared inside `rect` (the only pixels they are drawn on).
        let beside = st.passes.iter().any(|(_, b)| b.coverage == styles::PassCoverage::BodyGap);
        let scratch = RefCell::new((
            if bl.knockout > 0 || beside { Image::new(w, h) } else { Image::new(0, 0) },
            if beside { Image::new(w, h) } else { Image::new(0, 0) },
        ));
        let matte = layer.track_matte.is_some_and(|tm| tm.layer != layer.id && ctx.comp.layer(tm.layer).is_some());
        if matte || layer.preserve_transparency {
            let iso = average_samples(&Image::new(w, h), pl.samples, rect, |i, img| {
                warp_stack(img, st, &pl, i, BlendMode::Normal, rect, &mut scratch.borrow_mut());
            });
            self.composite_iso(ctx, layer, iso, canvas, opacity);
            return;
        }
        let knock = |i: usize, img: &mut Image| {
            if bl.knockout > 0 {
                knock_out(img, &st.content, &pl.content, i, &mut scratch.borrow_mut().0, rect);
            }
        };
        let tmp = if matches!(layer.blend_mode, BlendMode::Dissolve | BlendMode::DancingDissolve) {
            let mut below = average_samples(canvas, pl.samples, rect, |i, img| {
                knock(i, img);
                warp_passes(img, st, &pl, i);
            });
            let body = average_samples(&Image::new(w, h), pl.samples, rect, |i, img| warp_sample(img, &st.body, &pl.body, i, BlendMode::Normal));
            below.blend_from(&body, layer.blend_mode, 1.0, pl.body.seed);
            below
        } else {
            average_samples(canvas, pl.samples, rect, |i, img| {
                knock(i, img);
                warp_stack(img, st, &pl, i, layer.blend_mode, rect, &mut scratch.borrow_mut());
            })
        };
        // Outside `rect` the stack changed nothing, so the mix is the identity there.
        let ch = bl.channels;
        let (cw, x0, x1) = (w as usize, rect.x0 as usize, rect.x1 as usize);
        canvas.data.par_chunks_mut(cw.max(1)).zip(tmp.data.par_chunks(cw.max(1))).skip(rect.y0 as usize).take((rect.y1 - rect.y0) as usize).for_each(
            |(row, tmp_row)| {
                for (c, t) in row[x0..x1].iter_mut().zip(&tmp_row[x0..x1]) {
                    for i in 0..4 {
                        let v = if i < 3 && !ch[i] { c[i] } else { t[i] };
                        c[i] += (v - c[i]) * opacity;
                    }
                }
            },
        );
    }

    /// Apply the track matte / preserve transparency to an isolated layer render, then blend.
    pub(crate) fn composite_iso(&self, ctx: &EvalCtx, layer: &Layer, iso: Image, canvas: &mut Image, opacity: f32) {
        self.composite_iso_with(ctx, layer, iso, canvas, opacity, None);
    }

    /// [`Self::composite_iso`] with the track matte's pixels already drawn (`matte`, e.g. a 3D
    /// matte seen through the camera); otherwise the matte layer is placed in 2D.
    pub(crate) fn composite_iso_with(&self, ctx: &EvalCtx, layer: &Layer, mut iso: Image, canvas: &mut Image, opacity: f32, matte_img: Option<Image>) {
        self.apply_track_matte(ctx, layer, &mut iso, matte_img, None);
        if layer.preserve_transparency {
            iso.data.par_iter_mut().zip(canvas.data.par_iter()).for_each(|(p, q)| {
                for c in p.iter_mut() {
                    *c *= q[3];
                }
            });
        }
        canvas.blend_from(&iso, layer.blend_mode, opacity, layer.id.0 as u32);
    }

    /// Multiply `img` (comp-sized) by the layer's track matte, if it has one; `matte_img` as in
    /// [`Self::composite_iso_with`]. Return the bounds safe to use for the final blend.
    fn apply_track_matte(&self, ctx: &EvalCtx, layer: &Layer, img: &mut Image, matte_img: Option<Image>, mut bounds: Option<[u32; 4]>) -> Option<[u32; 4]> {
        let matte = layer.track_matte.and_then(|tm| ctx.comp.layer(tm.layer).filter(|m| m.id != layer.id).map(|m| (m, tm.kind)));
        if let Some((m, kind)) = matte {
            let mimg = match matte_img {
                Some(i) if i.width == img.width && i.height == img.height => i,
                _ => {
                    let mut mimg = Image::new(img.width, img.height);
                    if m.is_active_at(ctx.time)
                        && let Some(mb) = self.layer_buf(ctx, m)
                    {
                        let mo = ctx.opacity(m) as f32;
                        let drawn = Self::place_changed(
                            self.placement(ctx, m, &mb),
                            &mb,
                            &mut mimg,
                            PlacementBlend { mode: BlendMode::Normal, opacity: mo, quantize: None },
                        );
                        bounds = bounds.filter(|&layer| matte_bounds_safe(&mimg, drawn, layer));
                    }
                    mimg
                }
            };
            zip_rect(img, &mimg, bounds, |p, q| {
                let k = match kind {
                    MatteKind::Alpha => q[3],
                    MatteKind::AlphaInverted => 1.0 - q[3],
                    MatteKind::Luma => effectcraft_color::luminance(q[0], q[1], q[2]),
                    MatteKind::LumaInverted => 1.0 - effectcraft_color::luminance(q[0], q[1], q[2]),
                }
                .clamp(0.0, 1.0);
                for c in p.iter_mut() {
                    *c *= k;
                }
            });
        }
        bounds
    }

    /// Adjustment layer: effects applied to the comp below, limited to the layer's footprint
    /// and its track matte, and blended back in the layer's blend mode.
    fn draw_adjustment(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Image, opacity: f32) {
        #[cfg(test)]
        super::pipeline::ADJUSTMENT_PASSES.with(|n| n.set(n.get() + 1));
        let Some(mut foot) = self.source(ctx, layer) else { return };
        let _ = masks::apply(ctx, layer, &mut foot, self.mask_blur(ctx, layer));
        let mut matte = Image::new(canvas.width, canvas.height);
        self.place(ctx, layer, &foot, &mut matte, BlendMode::Normal, 1.0);
        self.apply_track_matte(ctx, layer, &mut matte, None, None);
        let o = self.roi_offset().map(|(x, y, _, _)| [-x, -y]).unwrap_or([0.0; 2]);
        let mut below = Buf { img: canvas.clone(), offset: o, scale: self.opts.scale };
        // Effects run in the working space, not the linear blending space.
        if let Some(c) = self.pipe.from_blend() {
            color::convert(&mut below.img, &c);
        }
        let mut adjusted = self.apply_effects(ctx, layer, below, true);
        // An effect that changed the frame (Motion Tile's Output size): back onto the canvas.
        if let Some((dx, dy)) =
            effectcraft_effects::adjustment_crop(adjusted.offset, o, (adjusted.img.width, adjusted.img.height), (canvas.width, canvas.height))
        {
            adjusted.img = adjusted.img.crop(dx, dy, canvas.width, canvas.height);
        }
        if let Some(c) = self.pipe.to_blend() {
            color::convert(&mut adjusted.img, &c);
        }
        if adjusted.img.width != canvas.width || adjusted.img.height != canvas.height {
            return;
        }
        if layer.blend_mode != BlendMode::Normal {
            // The adjusted comp is a layer in that mode over the comp below, as in After Effects:
            // an adjustment layer with no effects in Screen screens the comp with itself (#2618).
            let mut iso = adjusted.img;
            iso.data.par_iter_mut().zip(matte.data.par_iter()).for_each(|(p, m)| {
                for c in p.iter_mut() {
                    *c *= m[3];
                }
            });
            canvas.blend_from(&iso, layer.blend_mode, opacity, layer.id.0 as u32);
            return;
        }
        canvas.data.par_iter_mut().zip(adjusted.img.data.par_iter()).zip(matte.data.par_iter()).for_each(|((c, a), m)| {
            let k = m[3] * opacity;
            for i in 0..4 {
                c[i] += (a[i] - c[i]) * k;
            }
        });
    }
}

/// A layer ready to composite (see [`Renderer::styled_layer`]).
pub struct StyledLayer {
    /// Exterior style passes (Drop Shadow, Outer Glow, the outside of a Stroke unless it is Normal on a Normal layer or the layer is a stencil or silhouette) with their blend modes.
    pub passes: Vec<(Arc<Buf>, styles::PassBlend)>,
    pub body: Arc<Buf>,
    /// Pre-style pixels (knockout shape).
    pub content: Arc<Buf>,
    /// Styled cache key (the content key when plain).
    pub(crate) key: Option<u64>,
    /// Content cache key.
    ckey: Option<u64>,
    /// No layer styles: composite `body` the usual way.
    pub plain: bool,
    /// The source files the layer's buffers were made of (see [`crate::reads`]).
    pub(crate) files: Arc<crate::reads::ReadFiles>,
}

/// Where a layer buffer lands (see [`Renderer::placement`]).
#[derive(Clone, Debug)]
pub struct Placement {
    /// Buffer pixel → output pixel; several = motion-blur sub-samples (equal weights).
    pub matrices: Vec<Mat3>,
    pub sampling: effectcraft_raster::Sampling,
    /// Dissolve noise seed.
    pub seed: u32,
}

/// The buffers of a styled layer placed at shared motion-blur sub-samples (see
/// [`Renderer::styled_placement`]).
#[derive(Clone, Debug)]
pub struct StyledPlacement {
    pub content: Placement,
    pub passes: Vec<Placement>,
    pub body: Placement,
    pub samples: usize,
}

fn warp_sample(target: &mut Image, buf: &Buf, at: &Placement, sample: usize, mode: BlendMode) {
    let opts = WarpOpts { sampling: at.sampling, opacity: 1.0, mode, seed: at.seed, clip: None };
    composite_warp_changed(target, &buf.img, &at.matrices[sample], &opts, None);
}

/// The exterior passes, bottom first, each composited in its own mode (the outside of a
/// Stroke included, for a Dissolve body drawn over them afterwards).
fn warp_passes(target: &mut Image, st: &StyledLayer, pl: &StyledPlacement, sample: usize) {
    for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
        warp_sample(target, buf, at, sample, blend.mode);
    }
}

/// One sub-sample of the stack: the `Own` passes in their modes, then the body in
/// `body_mode`, combined beside the outside of a Stroke where they share a pixel.
/// `scratch` holds the placed body and ring shares; only `rect` of each is cleared or read.
fn warp_stack(
    target: &mut Image,
    st: &StyledLayer,
    pl: &StyledPlacement,
    sample: usize,
    body_mode: BlendMode,
    rect: color::PxRect,
    scratch: &mut (Image, Image),
) {
    let mut beside = None;
    for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
        match blend.coverage {
            styles::PassCoverage::Own => warp_sample(target, buf, at, sample, blend.mode),
            styles::PassCoverage::BodyGap => beside = Some((buf, at, blend.mode)),
        }
    }
    match beside {
        Some((buf, at, mode)) => {
            let (body, ring) = scratch;
            clear_rect(body, rect);
            clear_rect(ring, rect);
            warp_sample(body, &st.body, &pl.body, sample, BlendMode::Normal);
            warp_sample(ring, buf, at, sample, BlendMode::Normal);
            styles::blend_beside_body(target, body, ring, body_mode, mode, pl.body.seed, [rect.x0, rect.y0, rect.x1, rect.y1]);
        }
        None => warp_sample(target, &st.body, &pl.body, sample, body_mode),
    }
}

/// A NaN matte factor turns even transparent black into NaNs. Check the matte's
/// written region only if it extends beyond the isolated layer.
fn matte_bounds_safe(matte: &Image, drawn: Option<[u32; 4]>, [x0, y0, x1, y1]: [u32; 4]) -> bool {
    let [l, t, r, b] = drawn.unwrap_or([0, 0, matte.width, matte.height]);
    if l >= r || t >= b || (l >= x0 && t >= y0 && r <= x1 && b <= y1) {
        return true;
    }
    (t..b).into_par_iter().all(|y| {
        let i = y as usize * matte.width as usize;
        matte.data[i + l as usize..i + r as usize].iter().flatten().all(|c| c.is_finite())
    })
}

/// Pair matching pixels in two comp-sized images. A tracked empty warp can have
/// u32::MAX as its origin, so reject it before computing row offsets.
fn zip_rect(dst: &mut Image, src: &Image, bounds: Option<[u32; 4]>, f: impl Fn(&mut [f32; 4], &[f32; 4]) + Sync + Send) {
    let Some([x0, y0, x1, y1]) = bounds else {
        dst.data.par_iter_mut().zip(src.data.par_iter()).for_each(|(d, s)| f(d, s));
        return;
    };
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let w = dst.width as usize;
    let rows = y0 as usize * w..y1 as usize * w;
    dst.data[rows.clone()].par_chunks_mut(w).zip(src.data[rows].par_chunks(w)).for_each(|(d, s)| {
        let cols = x0 as usize..x1 as usize;
        for (p, q) in d[cols.clone()].iter_mut().zip(&s[cols]) {
            f(p, q);
        }
    });
}

/// Zero `rect` of `img` (scratch that is only drawn inside `rect`).
fn clear_rect(img: &mut Image, rect: color::PxRect) {
    let (w, x0, x1) = (img.width as usize, rect.x0 as usize, rect.x1 as usize);
    for y in rect.y0 as usize..rect.y1 as usize {
        img.data[y * w + x0..y * w + x1].fill([0.0; 4]);
    }
}

/// Clear the layer's knockout: what lies below the content's coverage. `k` is scratch for that
/// coverage; it is only ever drawn inside `rect`, so only `rect` is cleared.
fn knock_out(img: &mut Image, content: &Buf, at: &Placement, sample: usize, k: &mut Image, rect: color::PxRect) {
    let (w, x0, x1) = (img.width as usize, rect.x0 as usize, rect.x1 as usize);
    clear_rect(k, rect);
    warp_sample(k, content, at, sample, BlendMode::Normal);
    for y in rect.y0 as usize..rect.y1 as usize {
        let row = y * w;
        img.data[row + x0..row + x1].par_iter_mut().zip(k.data[row + x0..row + x1].par_iter()).for_each(|(p, q)| {
            let keep = 1.0 - q[3].clamp(0.0, 1.0);
            for c in p.iter_mut() {
                *c *= keep;
            }
        });
    }
}

/// The canvas pixels a styled layer's stack can change at any sub-sample: the union of where its
/// buffers land (the content too, when it knocks out). A stencil mode clears what lies outside
/// the layer, so then the whole canvas.
fn styled_rect(layer: &Layer, st: &StyledLayer, pl: &StyledPlacement, knockout: bool, w: u32, h: u32) -> color::PxRect {
    let full = color::PxRect { x0: 0, y0: 0, x1: w, y1: h };
    if layer.blend_mode.is_stencil() || st.passes.iter().any(|(_, b)| b.mode.is_stencil()) {
        return full;
    }
    let mut r = land_rect(&pl.body, &st.body, w, h);
    for ((buf, _), at) in st.passes.iter().zip(&pl.passes) {
        r = join_rect(r, land_rect(at, buf, w, h));
    }
    if knockout {
        r = join_rect(r, land_rect(&pl.content, &st.content, w, h));
    }
    r
}

/// Canvas pixels (of `w` × `h`) that `buf` may cover at any of `at`'s sub-samples.
fn land_rect(at: &Placement, buf: &Buf, w: u32, h: u32) -> color::PxRect {
    let empty = color::PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };
    let (bw, bh) = (buf.img.width as f64, buf.img.height as f64);
    let mut r = empty;
    for m in &at.matrices {
        let c = [(0.0, 0.0), (bw, 0.0), (0.0, bh), (bw, bh)].map(|(x, y)| m.apply(vec2(x, y)));
        let (x0, x1) = (c.iter().map(|p| p.x).fold(f64::INFINITY, f64::min), c.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max));
        let (y0, y1) = (c.iter().map(|p| p.y).fold(f64::INFINITY, f64::min), c.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max));
        // A corner at or behind the camera plane lands nowhere finite; the buffer may then
        // cover any of the canvas, so do not narrow the work to a rectangle.
        let Some(q) = color::PxRect::covering(x0, y0, x1, y1, 3.0) else {
            return color::PxRect { x0: 0, y0: 0, x1: w, y1: h };
        };
        r = join_rect(r, q);
    }
    color::PxRect { x0: r.x0.min(w), y0: r.y0.min(h), x1: r.x1.min(w), y1: r.y1.min(h) }
}

/// The bounding rectangle of two rectangles (an empty one adds nothing).
fn join_rect(a: color::PxRect, b: color::PxRect) -> color::PxRect {
    if a.x0 >= a.x1 || a.y0 >= a.y1 {
        return b;
    }
    if b.x0 >= b.x1 || b.y0 >= b.y1 {
        return a;
    }
    color::PxRect { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1) }
}

/// The average of `draw`'s result over `samples` motion-blur sub-samples of `backdrop`. `draw`
/// changes pixels only inside `rect`, so outside it every sample is the backdrop, and so is the
/// average. Inside it each sample is drawn on the backdrop and summed plainly (a sum keeps the
/// colour of a pixel whose alpha is zero, which an accumulating warp would drop).
fn average_samples(backdrop: &Image, samples: usize, rect: color::PxRect, draw: impl Fn(usize, &mut Image)) -> Image {
    let mut out = backdrop.clone();
    if samples <= 1 {
        draw(0, &mut out);
        return out;
    }
    if rect.x0 >= rect.x1 || rect.y0 >= rect.y1 {
        return out;
    }
    let w = backdrop.width as usize;
    let (cols, rows) = (rect.x0 as usize..rect.x1 as usize, rect.y0 as usize..rect.y1 as usize);
    let mut sample = backdrop.clone();
    let mut acc = vec![[0.0f32; 4]; cols.len() * rows.len()];
    let k = 1.0 / samples as f32;
    for i in 0..samples {
        for y in rows.clone() {
            let span = y * w + cols.start..y * w + cols.end;
            sample.data[span.clone()].copy_from_slice(&backdrop.data[span]);
        }
        draw(i, &mut sample);
        acc.par_chunks_mut(cols.len()).enumerate().for_each(|(j, acc_row)| {
            let span = (rows.start + j) * w + cols.start..(rows.start + j) * w + cols.end;
            acc_row.iter_mut().zip(&sample.data[span]).for_each(|(a, p)| {
                for c in 0..4 {
                    a[c] += p[c] * k;
                }
            });
        });
    }
    for (j, y) in rows.enumerate() {
        let span = y * w + cols.start..y * w + cols.end;
        out.data[span].copy_from_slice(&acc[j * cols.len()..(j + 1) * cols.len()]);
    }
    out
}

/// The part of `footprint` a warp actually changed (`drawn`, see [`composite_warp_changed`]):
/// pixels it left alone are still quantised.
fn narrow(footprint: Region, drawn: Option<[u32; 4]>) -> Region {
    let Some([x0, y0, x1, y1]) = drawn else { return footprint };
    if x0 >= x1 || y0 >= y1 {
        return Region::Empty;
    }
    let r = color::PxRect { x0, y0, x1, y1 };
    match footprint {
        Region::Empty => Region::Empty,
        Region::Full => Region::Rect(r),
        Region::Rect(f) => {
            let q = color::PxRect { x0: r.x0.max(f.x0), y0: r.y0.max(f.y0), x1: r.x1.min(f.x1), y1: r.y1.min(f.y1) };
            if q.x0 >= q.x1 || q.y0 >= q.y1 { Region::Empty } else { Region::Rect(q) }
        }
    }
}
