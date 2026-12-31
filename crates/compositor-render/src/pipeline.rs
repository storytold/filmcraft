#[cfg(test)]
std::thread_local! {
    pub(crate) static ADJUSTMENT_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static MASKED_SOURCE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

use super::accel::{Accelerator, Backend, CpuFx, FxStep, FxTarget};
use super::footage::{FootageSource, RenderRead, continuously_rasterised};
use super::frames::{blend_frames, cineon_frame, content_bounds, field_frame, frame_blend_mode, frame_position, frame_size, interpret_pixels, roi_inside};
use super::fx_host::{FxHost, essential_overrides};
use super::opts::{Collapse3d, LayerTiming, MAX_THROUGH, RenderOpts, Through};
use super::reads::{ReadFiles, ReadLog};
use super::{
    Arc, AutoKey, AutoPick, AutoTicket, BlendMode, Buf, Comp, EffectCtx, EffectEnv, EvalCtx, Footage, FootageKind, FrameBlend, FrameRate, GroupKind, Image,
    ItemId, ItemKind, Layer, LayerCache, LayerSource, Params, Project, Quality, Region, Renderer, Tick, cache, color, masks, shapes, styles, text, three_d,
    vec2,
};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::LayerId;

/// Coordinate space and stack range shared by CPU and accelerated effect evaluation.
#[derive(Clone, Copy)]
pub(crate) struct EffectStack {
    pub adjustment: bool,
    pub limit: usize,
    pub origin: [f64; 2],
}

/// A footage layer's source as a shared decoded picture (see [`Renderer::footage_picture`]).
/// After applying `conversion`, its layer-space buffer is at offset `[0, 0]` and `scale`.
/// In effect space ([`Renderer::layer_input`]), it is at `effect_offset`.
#[derive(Clone, Debug)]
pub struct FootagePicture {
    pub img: Arc<Image>,
    /// Colour conversion to apply to the decoded premultiplied pixels before effects.
    pub conversion: Option<effectcraft_color::Conversion>,
    pub scale: f64,
    pub effect_offset: [f64; 2],
}

/// How a decoded footage frame becomes a layer buffer ([`Renderer::footage_buf`]).
enum FootageLayout {
    /// Its own pixels, at this buffer scale.
    Native { scale: f64 },
    /// Resampled to `width`×`height` at this buffer scale.
    Resample { width: u32, height: u32, scale: f64 },
}

/// A property value an Essential Properties override gives a layer of a collapsed precomp.
#[derive(Clone, Debug)]
pub struct PropertyOverride {
    pub(crate) layer: LayerId,
    pub(crate) prop: u64,
    pub(crate) value: Value,
    /// The override's keyframes, in the target layer's time.
    pub(crate) keys: Vec<Keyframe>,
    /// A Font control changes only the font of the target text, not its text.
    pub(crate) font: bool,
}

/// How [`Renderer::warp_effect_source`] lays out the placed buffer.
pub(crate) struct Placement {
    /// Buffer pixels per destination unit, lowered only to stay within the memory budget.
    pub(crate) scale: f64,
    /// A rectangle a later cover allocates at that scale, so it is budgeted for as well.
    pub(crate) cover: Option<kurbo::Rect>,
    /// A perspective placement: the camera-depth (`w`) row of source layer → comp, and the
    /// destination rectangle worth keeping (points near a horizon reach far past it).
    pub(crate) perspective: Option<([f64; 3], kurbo::Rect)>,
}

/// The part of the convex polygon `points` where `row · (x, y, 1)` is at least `min`.
fn clip_half_plane(points: &[effectcraft_geom::Vec2], row: [f64; 3], min: f64) -> Vec<effectcraft_geom::Vec2> {
    let side = |p: effectcraft_geom::Vec2| row[0] * p.x + row[1] * p.y + row[2] - min;
    let mut out = Vec::with_capacity(points.len() + 1);
    for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
        let (fa, fb) = (side(a), side(b));
        if fa >= 0.0 {
            out.push(a);
        }
        if (fa >= 0.0) != (fb >= 0.0) {
            out.push(a + (b - a) * (fa / (fa - fb)));
        }
    }
    out
}

/// [`effectcraft_raster::accumulate_warp`] for a perspective `m` (`source` pixel → `img` pixel),
/// leaving out what a plain divide by `w` would draw mirrored or the camera does not see: `img`
/// points whose `w` is not positive (beyond the horizon) and source points nearer than the
/// camera's near plane (`depth` is the `w` row of source layer → comp).
fn accumulate_in_front(img: &mut Image, source: &Buf, m: &effectcraft_geom::Mat3, depth: [f64; 3], sampling: effectcraft_raster::Sampling, weight: f32) {
    use effectcraft_raster::Sampling;
    use rayon::prelude::*;
    let Some(inverse) = m.inverse() else { return };
    let (width, height) = (f64::from(source.img.width), f64::from(source.img.height));
    img.data.par_chunks_mut((img.width as usize).max(1)).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let [a, b, w] = inverse.0.map(|r| r[0] * (x as f64 + 0.5) + r[1] * (y as f64 + 0.5) + r[2]);
            if w.is_nan() || w <= 0.0 {
                continue;
            }
            let p = vec2(a / w, b / w);
            let layer = vec2((p.x - source.offset[0]) / source.scale, (p.y - source.offset[1]) / source.scale);
            if depth[0] * layer.x + depth[1] * layer.y + depth[2] < three_d::camera::NEAR {
                continue;
            }
            if p.x < -1.0 || p.y < -1.0 || p.x > width + 1.0 || p.y > height + 1.0 {
                continue;
            }
            let s = match sampling {
                Sampling::Nearest => source.img.get(p.x.floor() as i64, p.y.floor() as i64),
                Sampling::Bilinear => source.img.sample_bilinear(p.x, p.y),
                Sampling::Bicubic => source.img.sample_bicubic(p.x, p.y),
            };
            if s[3] <= 0.0 {
                continue;
            }
            for (d, s) in px.iter_mut().zip(s) {
                *d += s * weight;
            }
        }
    });
}

/// A Media Replacement an Essential Properties override gives a footage layer of a collapsed
/// precomp.
#[derive(Clone, Copy, Debug)]
pub struct MediaOverride {
    pub(crate) layer: LayerId,
    pub(crate) item: ItemId,
}

/// The most pixels a solid layer's buffer holds (as the other layer buffers are held to).
const MAX_SOLID_PIXELS: f64 = 16.0e6;

/// The scale and whole-pixel size of a `width`×`height` solid rendered at `scale`, lowered until
/// the rounded size (each side at least one pixel) is within [`MAX_SOLID_PIXELS`].
pub(crate) fn solid_size(width: u32, height: u32, mut scale: f64) -> (f64, u32, u32) {
    let size = |s: f64| (((width as f64 * s).ceil() as u32).max(1), ((height as f64 * s).ceil() as u32).max(1));
    // Rounding up leaves an elongated solid over the cap after one step; each step shrinks the
    // overshoot geometrically, so a few are enough.
    for i in 0..64 {
        let (w, h) = size(scale);
        let area = w as f64 * h as f64;
        if area <= MAX_SOLID_PIXELS {
            break;
        }
        // The first step is the exact area ratio; later ones undershoot a little so rounding up
        // cannot leave the size stuck just over the cap.
        scale *= (MAX_SOLID_PIXELS / area).sqrt() * if i == 0 { 1.0 } else { 0.99 };
    }
    let (w, h) = size(scale);
    (scale, w, h)
}

impl MediaOverride {
    /// A Media Replacement of `layer`'s footage by `item`.
    pub fn new(layer: LayerId, item: ItemId) -> Self {
        MediaOverride { layer, item }
    }
}

/// A collapsed precomp layer: the nested comp and the instance overrides that apply to it.
pub struct Collapsed {
    pub item: ItemId,
    pub(crate) property_overrides: Vec<PropertyOverride>,
    pub(crate) media_overrides: Vec<MediaOverride>,
}

/// Cache key of a frame-blended footage frame: `seed` (which frames, how they mix, the footage
/// file) and the Interpret Footage settings that change the decoded pixels.
fn blended_frame_key(f: &Footage, seed: impl std::hash::Hash) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut h);
    // Every file of a sequence: the key must tell two projects apart whose items share an id
    // and a first frame (on disk, no project-wide salt does, #3184).
    f.sequence.hash(&mut h);
    if f.mpeg_picture_clock {
        "mpeg-picture-clock".hash(&mut h);
    }
    (f.alpha as u8).hash(&mut h);
    if f.alpha == effectcraft_project::AlphaMode::Premultiplied {
        f.premul_color.map(f32::to_bits).hash(&mut h);
    }
    if f.cineon_applies() {
        let c = &f.cineon;
        [c.converted_black, c.converted_white, c.black, c.white, c.gamma, c.rolloff].map(f32::to_bits).hash(&mut h);
    }
    h.finish()
}

#[test]
fn blended_frames_distinguish_mpeg_picture_clocks() {
    let mut f = Footage { path: "clip.ts".into(), kind: FootageKind::Video, ..Default::default() };
    let legacy = blended_frame_key(&f, (&f.path, 1));
    f.mpeg_picture_clock = true;
    assert_ne!(legacy, blended_frame_key(&f, (&f.path, 1)));
}

/// The property and media overrides of a collapsed precomp layer. `None` when its Essential
/// Properties group or the source comp's definitions are missing (the flattened path then
/// preserves the old behaviour).
fn collapsed_instance(ctx: &EvalCtx, layer: &Layer, item: ItemId) -> Option<(Vec<PropertyOverride>, Vec<MediaOverride>)> {
    use effectcraft_project::essential::{self, ControlType, EgKind};
    let over = essential::overridden(layer);
    if over.is_empty() {
        return Some((vec![], vec![]));
    }
    essential::group(layer)?;
    let nc = ctx.project.comp(item)?;
    let eg = nc.essential.as_ref()?;
    let mut property = vec![];
    let mut fonts: Vec<PropertyOverride> = vec![];
    let mut media = vec![];
    for over in essential_overrides(ctx, layer) {
        let Some(ctl) = eg.resolve(over.control) else { continue };
        match &ctl.kind {
            EgKind::Property { .. } => {
                let font = ctl.as_type == Some(ControlType::Font);
                for (target_layer, prop) in ctl.kind.targets() {
                    let keys = if font {
                        vec![]
                    } else {
                        nc.layer(target_layer).map(|target| essential::keys_in_layer_time(&over.keys, target.start_time, target.stretch)).unwrap_or_default()
                    };
                    let o = PropertyOverride { layer: target_layer, prop, value: over.value.clone(), keys, font };
                    if font { fonts.push(o) } else { property.push(o) }
                }
            }
            EgKind::Media { layer: target } => {
                let Value::Scalar(id) = over.value else { continue };
                let item = ItemId(id.max(0.0) as u64);
                if matches!(ctx.project.item(item).map(|i| &i.kind), Some(ItemKind::Footage(_))) {
                    media.push(MediaOverride { layer: *target, item });
                }
            }
            _ => {}
        }
    }
    // A Font control merges into the text its instance shows, after a whole-value (Text) override
    // of the same property, as `essential::with_overrides` does: keep one entry per property.
    for f in fonts {
        match property.iter_mut().rev().find(|o| o.layer == f.layer && o.prop == f.prop) {
            Some(o) => {
                effectcraft_project::essential::merge_font(&mut o.value, &f.value);
                for key in &mut o.keys {
                    effectcraft_project::essential::merge_font(&mut key.value, &f.value);
                }
            }
            None => property.push(f),
        }
    }
    Some((property, media))
}

pub(super) type CycleChecks = std::sync::Mutex<std::collections::HashMap<(ItemId, ItemId), bool>>;

impl<'a> Renderer<'a> {
    /// A renderer over `project` and `footage` with the given options.
    pub fn new(project: &'a Project, footage: &'a dyn FootageSource, opts: RenderOpts) -> Renderer<'a> {
        Renderer {
            frame_lookup: None,
            project,
            cycle_checks: None,
            footage,
            expr: None,
            opts,
            cache: None,
            reads: None,
            object_matte_warning: None,
            vector_failure: None,
            profile: None,
            accel: None,
            depth: 0,
            pipe: color::Pipe::of(&project.settings),
            outer: None,
            opacity_mul: 1.0,
            collapse3d: None,
            inherited: None,
            defer_dof: false,
            top: true,
            through: [None; MAX_THROUGH],
            through_lost: false,
            whole_raster: false,
            paired_effect_source: None,
        }
    }

    /// The layer cache to keep this render's buffers in: none once its footage reads were
    /// called off, as they may have come back empty ([`FootageSource::called_off`], #329).
    pub(crate) fn cache_to_keep(&self) -> Option<&'a LayerCache> {
        self.cache.filter(|_| !self.footage.called_off() && self.vector_failure.is_none_or(|failure| failure.get().is_none()))
    }

    /// `read`, a read of this render's footage source, with the files it uses noted in
    /// [`Renderer::reads`] (see [`FootageSource::recording`]).
    pub(crate) fn read<R>(&self, read: impl FnOnce() -> Option<R>) -> Option<R> {
        let Some(log) = self.reads else { return read() };
        let (mut read, mut out) = (Some(read), None);
        self.footage.recording(log, &mut || out = read.take().and_then(|f| f()));
        out
    }

    /// `ctx` noting what it reads (fonts, `sampleImage`) in this render's [`Renderer::reads`]:
    /// a context made by an outer render carries that render's log, not the one of the buffer
    /// [`Renderer::recorded`] makes.
    pub(crate) fn with_reads<'c>(&'c self, ctx: &EvalCtx<'c>) -> EvalCtx<'c> {
        EvalCtx { reads: self.reads, ..*ctx }
    }

    /// The buffer the layer cache keeps under `key`, with the files it was made of noted in
    /// [`Renderer::reads`].
    pub(crate) fn cached(&self, key: Option<u64>) -> Option<(Arc<Buf>, Arc<ReadFiles>)> {
        let (buf, files) = self.cache?.get(key?)?;
        if files.object_matte_mismatch() {
            self.warn_object_matte_mismatch();
        }
        if let Some(log) = self.reads {
            log.note_all(&files);
        }
        Some((buf, files))
    }

    /// Keep `buf`, made of `files`, under `key` (see [`Renderer::recorded`]): the buffer the cache
    /// keeps (another worker's, if it kept one first), or `buf` when nothing is kept, with the
    /// files that buffer was made of. Another worker's files are noted in [`Renderer::reads`]
    /// too: its pixels are the ones this render uses (a file that changed between the two reads
    /// then has two identities, and the list is incomplete).
    pub(crate) fn keep(&self, key: Option<u64>, buf: Arc<Buf>, files: &Arc<ReadFiles>) -> (Arc<Buf>, Arc<ReadFiles>) {
        // (a buffer made without a picture it needs is shown, never kept: see
        // `ReadFiles::is_partial`)
        let (Some(c), Some(k)) = (self.cache_to_keep().filter(|_| !files.is_partial()), key) else { return (buf, files.clone()) };
        let (kept, kept_files) = c.insert(k, buf, files.clone());
        if !Arc::ptr_eq(&kept_files, files) {
            if kept_files.object_matte_mismatch() {
                self.warn_object_matte_mismatch();
            }
            if let Some(log) = self.reads {
                log.note_all(&kept_files);
            }
        }
        (kept, kept_files)
    }

    pub(crate) fn note_object_matte_mismatch(&self) {
        if let Some(log) = self.reads {
            log.note_object_matte_mismatch();
        }
        self.warn_object_matte_mismatch();
    }

    fn warn_object_matte_mismatch(&self) {
        if let Some(warning) = self.object_matte_warning
            && log::log_enabled!(log::Level::Warn)
        {
            warning.call_once(|| log::warn!("Object Matte is using a live matte because its saved matte cannot be used: its settings changed since it was frozen, or the saved data is damaged or does not fit the layer. Unfreeze and freeze again."));
        }
    }

    /// What this render reads lacks a picture it needs (a preview shows a frame blend's available
    /// neighbour): noted in [`Renderer::reads`], so neither the buffer being made nor any buffer
    /// made from it is kept ([`ReadFiles::is_partial`]).
    fn note_partial(&self) {
        if let Some(log) = self.reads {
            log.mark_partial();
        }
    }

    /// Run `make`, which makes a buffer to keep under `key` in the layer cache, on this renderer
    /// with its reads noted apart: what `make` returns and the files it read (from the footage
    /// source, or the files of cached buffers it used), which go to [`Renderer::reads`] too. A
    /// cached buffer then reports the files it was made of whichever render uses it. Without a
    /// cache or a key, `make` runs on this renderer as it is (no files: nothing is kept).
    pub(crate) fn recorded<T>(&self, key: Option<u64>, make: impl FnOnce(&Renderer<'_>) -> T) -> (T, Arc<ReadFiles>) {
        if key.is_none() || self.cache.is_none() {
            return (make(self), Arc::default());
        }
        // (the generation before any read: a file dropped while `make` runs makes it stale)
        let log = self.cache.and_then(LayerCache::drop_generation).map_or_else(ReadLog::new, ReadLog::starting_at);
        let out = make(&Renderer { reads: Some(&log), ..*self });
        let files = log.into_files();
        if let Some(own) = self.reads {
            own.note_all(&files);
        }
        (out, Arc::new(files))
    }

    /// A layer's Quality switch, limited by the precomp layers above it when
    /// [`RenderOpts::nested_switches`] is on.
    pub fn quality(&self, layer: &Layer) -> Quality {
        let rank = |q: Quality| match q {
            Quality::Best => 0,
            Quality::Draft => 1,
            Quality::Wireframe => 2,
        };
        match self.inherited {
            Some((q, _)) if rank(q) > rank(layer.switches.quality) => q,
            _ => layer.switches.quality,
        }
    }

    /// What this renderer passes down to the layers it draws beyond their own switches
    /// ([`RenderOpts::nested_switches`], the quality inherited from the precomp layers above and
    /// the containing comp's Enable Motion Blur switch, motion blur on): part of the cache key of
    /// a buffer that reads other layers.
    pub(crate) fn nested_look(&self) -> u64 {
        let inherited = match self.inherited {
            None => 0,
            Some((q, mb)) => {
                let q = match q {
                    Quality::Best => 0,
                    Quality::Draft => 1,
                    Quality::Wireframe => 2,
                };
                1 + q * 2 + u64::from(mb)
            }
        };
        0x6e65_7374_0000_0000 | inherited << 2 | u64::from(self.opts.nested_switches) << 1 | u64::from(self.opts.motion_blur)
    }

    /// The Enable Motion Blur switch in effect for `ctx`'s comp: with
    /// [`RenderOpts::nested_switches`] on, a nested comp follows the comp it is rendered in (that
    /// comp's effective switch, all the way up); otherwise, and at the top level, its own.
    pub(crate) fn comp_motion_blur(&self, ctx: &EvalCtx) -> bool {
        match self.inherited {
            Some((_, mb)) if self.opts.nested_switches => mb,
            _ => ctx.comp.enable_motion_blur,
        }
    }

    /// The renderer for the nested comp of precomp layer `layer` in `ctx`'s comp: with
    /// [`RenderOpts::nested_switches`] on, the precomp layer's Quality limits the nested layers
    /// and the nested comp follows this comp's Enable Motion Blur switch. The precomp layer's
    /// own Motion Blur switch blurs only its own motion here, not the nested layers.
    fn nested_through(&self, ctx: &EvalCtx, layer: &Layer) -> Renderer<'a> {
        let mut sub = self.nested();
        if self.opts.nested_switches {
            sub.inherited = Some((self.quality(layer), self.comp_motion_blur(ctx)));
        }
        sub
    }

    // Nested draws share answers only while rendering the same immutable project.
    pub(super) fn comp_contains(&self, outer: ItemId, inner: ItemId) -> bool {
        let Some(checks) = self.cycle_checks else { return self.project.comp_contains(outer, inner) };
        let mut memo = checks.lock().unwrap_or_else(|e| e.into_inner());
        *memo.entry((outer, inner)).or_insert_with(|| self.project.comp_contains(outer, inner))
    }

    /// The render options one level down (precomps, collapsed precomps, comps read by effects):
    /// guide layers render only in their own comp, never when it is nested.
    fn nested_opts(&self) -> RenderOpts {
        RenderOpts { guides: false, ..self.opts }
    }

    /// A renderer for nested work (precomps, layers read by effects): one level deeper.
    pub(crate) fn nested(&self) -> Renderer<'a> {
        Renderer {
            opts: self.nested_opts(),
            depth: self.depth + 1,
            outer: None,
            opacity_mul: 1.0,
            collapse3d: None,
            defer_dof: false,
            top: false,
            through: [None; MAX_THROUGH],
            through_lost: false,
            // Effects and nested renders need whole layer-space pixels.
            whole_raster: true,
            paired_effect_source: None,
            ..*self
        }
    }

    /// A precomp layer's nested comp for an accelerator to render resident (no CPU render and
    /// upload of the nested frame): the renderer one level down, the comp, its time and the
    /// buffer scale, exactly as [`Self::layer_source`]'s comp branch would render it. `None`
    /// when that branch does more (composition proxy, Essential Properties overrides, frame
    /// blending, recursion) or draws nothing (outside the nested comp's span): use the CPU path.
    pub fn precomp_source(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(Renderer<'a>, ItemId, Tick, f64)> {
        let LayerSource::Comp { item } = layer.source else { return None };
        if layer.switches.adjustment || self.comp_contains(item, ctx.comp_id) {
            return None;
        }
        let nc = self.project.comp(item)?;
        let lt = ctx.nested_time(layer);
        if self.content_times(ctx, layer).is_some() {
            return None;
        }
        if !nc.covers(lt) || self.proxy_for(item).is_some() || !essential_overrides(ctx, layer).is_empty() || frame_blend_mode(ctx, layer) != FrameBlend::Off {
            return None;
        }
        let s = self.opts.scale;
        let bs = if s < 1.0 && nc.preserve_resolution { 1.0 } else { s };
        let base = self.nested_through(ctx, layer);
        Some((Renderer { opts: RenderOpts { scale: bs, ..base.opts }, ..base }, item, lt, bs))
    }

    /// The nested comp of a precomp layer whose transformations collapse into this comp: the
    /// Collapse Transformations switch is on and the layer has no masks, effects or layer
    /// styles (those force a flattened render of the precomp, as in After Effects). Essential
    /// Properties overrides travel with it and are applied as the nested layers are evaluated,
    /// so the nested comp is not rasterised at its frame.
    pub fn collapsed(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Collapsed> {
        if !layer.switches.collapse || layer.switches.adjustment || self.depth > super::MAX_COLLAPSE_DEPTH {
            return None;
        }
        let LayerSource::Comp { item } = &layer.source else { return None };
        if self.comp_contains(*item, ctx.comp_id) || self.project.comp(*item).is_none() {
            return None;
        }
        if layer.masks().is_some_and(|m| !m.children.is_empty()) {
            return None;
        }
        if layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)) {
            return None;
        }
        if styles::active(ctx, layer) {
            return None;
        }
        // A composition proxy or frame blending is drawn by the flattened path (`precomp_source`);
        // collapsing renders the nested comp directly and would ignore both.
        if self.proxy_for(*item).is_some() || frame_blend_mode(ctx, layer) != FrameBlend::Off {
            return None;
        }
        let (property_overrides, media_overrides) = collapsed_instance(ctx, layer, *item)?;
        Some(Collapsed { item: *item, property_overrides, media_overrides })
    }

    /// A renderer and context that draw a collapsed precomp's layers straight into this comp:
    /// their transforms are concatenated with the precomp layer's (one resample, no
    /// rasterisation at the precomp's bounds), their opacity multiplied by `opacity`, and their
    /// 3D layers use this comp's camera and lights.
    pub fn collapse_into<'p>(&self, ctx: &EvalCtx<'a>, layer: &'a Layer, collapsed: &'p Collapsed, opacity: f32) -> Option<(Renderer<'p>, EvalCtx<'p>)>
    where
        'a: 'p,
    {
        let item = collapsed.item;
        let nc = self.project.comp(item)?;
        let t = ctx.nested_time(layer);
        if !nc.covers(t) {
            return None;
        }
        let nctx = EvalCtx {
            comp_id: item,
            comp: nc,
            time: t,
            property_overrides: &collapsed.property_overrides,
            media_overrides: &collapsed.media_overrides,
            ..*ctx
        };
        let (l2c, _) = self.layer_to_comp(ctx, layer);
        let outer = Some(self.outer.map_or(l2c, |o| o * l2c));
        let world = self.world_matrix(ctx, layer);
        let c3 = Collapse3d {
            world: self.collapse3d.map_or(world, |c| c.world * world),
            cam: three_d::compose::camera_for(self, ctx),
            parent: self.collapse3d.map_or(*ctx, |c| c.parent),
        };
        // Motion blur follows the precomp layer's own motion too.
        let link = Through { comp_id: ctx.comp_id, comp: ctx.comp, time: ctx.time, layer, blur: self.mb_on(ctx, layer) };
        let mut through = self.through;
        let slot = through.iter_mut().find(|t| t.is_none());
        let through_lost = self.through_lost || slot.is_none();
        if let Some(slot) = slot {
            *slot = Some(link);
        }
        // The nested comp follows this comp's Enable Motion Blur switch as a flattened one does
        // (`nested_through`); the quality the layers inherit stays this comp's.
        let inherited = self.inherited_into(ctx);
        let sub =
            Renderer { opts: self.nested_opts(), depth: self.depth + 1, outer, opacity_mul: opacity, collapse3d: Some(c3), through, through_lost, ..*self };
        Some((Renderer { inherited, ..sub }, nctx))
    }

    /// What a comp rendered inside `ctx`'s comp inherits without a precomp layer's Quality (a
    /// collapsed precomp, a precomp's auxiliary channels): with [`RenderOpts::nested_switches`]
    /// on, this comp's inherited quality (Best: no limit) and its Enable Motion Blur switch in
    /// effect; otherwise what this comp inherited.
    pub(crate) fn inherited_into(&self, ctx: &EvalCtx) -> Option<(Quality, bool)> {
        if self.opts.nested_switches { Some((self.inherited.map_or(Quality::Best, |(q, _)| q), self.comp_motion_blur(ctx))) } else { self.inherited }
    }

    pub(crate) fn opacity_mul(&self) -> f32 {
        self.opacity_mul
    }

    /// Draw a collapsed 2D precomp layer: nested layers blend straight into `canvas` with their
    /// own modes (Normal precomp, no matte); otherwise they are drawn into an isolated buffer
    /// that then takes the precomp layer's track matte, Preserve Transparency and blend mode.
    /// Returns the region left to re-quantise (nested layers drawn straight into `canvas`
    /// quantise their own footprints).
    pub(crate) fn draw_collapsed(&self, ctx: &EvalCtx<'a>, layer: &'a Layer, collapsed: &Collapsed, canvas: &mut Image, blank: bool) -> Region {
        let opacity = ctx.opacity(layer) as f32 * self.opacity_mul;
        if opacity <= 0.0 {
            return Region::Empty;
        }
        let matte = layer.track_matte.is_some_and(|tm| tm.layer != layer.id && ctx.comp.layer(tm.layer).is_some());
        if layer.blend_mode == BlendMode::Normal && !matte && !layer.preserve_transparency {
            if let Some((sub, nctx)) = self.collapse_into(ctx, layer, collapsed, opacity) {
                sub.draw_comp(&nctx, canvas, blank);
            }
            return Region::Empty;
        }
        let Some((sub, nctx)) = self.collapse_into(ctx, layer, collapsed, 1.0) else { return Region::Empty };
        let mut iso = Image::new(canvas.width, canvas.height);
        sub.draw_comp(&nctx, &mut iso, true);
        self.composite_iso(ctx, layer, iso, canvas, opacity);
        Region::Full
    }

    /// Whether `layer`'s processed buffer (source → masks → effects) is cached and the same as
    /// one frame earlier: drawing it from the layer cache (an accelerator uploads it once) beats
    /// re-running its effects every frame.
    pub fn layer_is_static(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        if self.cache.is_none() {
            return false;
        }
        let (scale, draft, blur) = (self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer));
        let prev = ctx.time - ctx.comp.frame_rate.frame_duration();
        let before = ctx.at(prev);
        let now = self.clipped_key(ctx, layer, cache::layer_key(ctx, layer, scale, draft, blur));
        now.is_some() && now == self.clipped_key(&before, layer, cache::layer_key(&before, layer, scale, draft, blur))
    }

    /// Rasterisation scale of a layer's source: the output scale, or — for text and shape layers,
    /// which are always continuously rasterised (#390, #751), and Continuously Rasterize vector
    /// footage — the output scale times the layer's on-screen scale (quarter-octave steps, rounded
    /// up, so vector content is drawn at its final size and stays sharp when scaled up).
    pub fn raster_scale(&self, ctx: &EvalCtx, layer: &Layer) -> f64 {
        let s = self.opts.scale;
        let continuous = match layer.source {
            LayerSource::Text | LayerSource::Shape => true,
            LayerSource::Footage { item } => {
                let item = ctx.media_item(layer, item);
                matches!(self.project.item(item).map(|i| &i.kind), Some(ItemKind::Footage(f)) if continuously_rasterised(layer, f))
            }
            _ => false,
        };
        if !continuous {
            return s;
        }
        let (l2c, _) = self.layer_to_comp(ctx, layer);
        let m = self.outer.map_or(l2c, |o| o * l2c);
        let a = layer.transform().map(|tr| ctx.v3(layer, tr, "anchor", [0.0; 3])).unwrap_or([0.0; 3]);
        let p0 = m.apply(vec2(a[0], a[1]));
        let px = m.apply(vec2(a[0] + 1.0, a[1]));
        let py = m.apply(vec2(a[0], a[1] + 1.0));
        let k = ((px.x - p0.x).hypot(px.y - p0.y)).max((py.x - p0.x).hypot(py.y - p0.y));
        if !k.is_finite() || k <= 1e-6 {
            return s;
        }
        // The step is rounded up past rounding noise only: an unscaled layer whose position isn't
        // a whole number maps the unit vectors to lengths a hair over 1, which must stay 1 (#390:
        // rounded up to 2^¼, unscaled text was drawn larger and resampled, softer).
        let mut k = 2f64.powf((k.log2() * 4.0 - 1e-6).ceil() / 4.0).clamp(1.0 / 16.0, 64.0);
        // The area cap below is at least one. Avoid constructing glyph
        // paths before a cache lookup when measuring has no side effects.
        if k <= 1.0 && matches!(layer.source, LayerSource::Text) && text::plain_bundled_text(ctx, layer) {
            return s * k;
        }
        // Keep the buffer within about 16 million pixels (of the part the output shows, when
        // only that is rasterised: see `raster_clip`).
        if let Some(b) = content_bounds(ctx, layer) {
            let b = match self.raster_clip(ctx, layer) {
                Some(c) => {
                    let r = kurbo::Rect::new(b[0], b[1], b[2], b[3]).intersect(c);
                    [r.x0, r.y0, r.x1, r.y1]
                }
                None => b,
            };
            let area = ((b[2] - b[0]) * (b[3] - b[1])).max(1.0) * s * s;
            k = k.min((16.0e6 / area).sqrt().max(1.0));
        }
        s * k
    }

    /// The scale of the buffer `layer`'s effects run on (pixels per effect-space unit): the
    /// render scale for adjustment layers and composition-space effects, the decoded picture's
    /// for footage and comp proxies, full size for a Preserve Resolution precomp, else
    /// [`Self::raster_scale`].
    pub(crate) fn effect_buffer_scale(&self, ctx: &EvalCtx, layer: &Layer) -> f64 {
        let s = self.opts.scale;
        if layer.switches.adjustment || ctx.effects_in_comp(layer) {
            return s;
        }
        // A decoded picture `px` pixels wide for `w`×`h` layer pixels (see `footage_layout`).
        let picture = |px: u32, w: u32, h: u32| {
            let native = f64::from(px.max(1)) / f64::from(w.max(1));
            if self.reduced_size(w, h).is_some() && native >= 1.0 { s } else { native }
        };
        match layer.source {
            LayerSource::Footage { item } => {
                let item = ctx.media_item(layer, item);
                match self.project.item(item).map(|i| &i.kind) {
                    Some(ItemKind::Footage(f)) if !(layer.switches.collapse && crate::is_vector_footage(f)) => {
                        picture(self.proxy_for(item).unwrap_or(f).width, f.width, f.height)
                    }
                    _ => self.raster_scale(ctx, layer),
                }
            }
            LayerSource::Comp { item } => match (self.project.comp(item), self.proxy_for(item)) {
                (Some(nc), Some(proxy)) => picture(proxy.width, nc.width, nc.height),
                (Some(nc), None) if s < 1.0 && nc.preserve_resolution => 1.0,
                _ => s,
            },
            _ => self.raster_scale(ctx, layer),
        }
    }

    /// The layer-space part of a 3D text or shape layer the output shows, when only that part
    /// needs rasterising (#1388: text close to the camera was rasterised whole at up to 16
    /// million pixels, a quarter gigabyte per frame worker, though the frame showed a fraction
    /// of it; behind the camera it was rasterised and not drawn). `None` rasterises it whole:
    /// whenever pixels outside the frame can matter — effects, layer styles, masks, motion blur,
    /// depth of field, lights (shadows and transmission), Advanced 3D, per-character 3D, a
    /// collapsed 2D transform — or the visible part can't be bounded (see
    /// [`three_d::compose::visible_clip`]).
    pub(crate) fn raster_clip(&self, ctx: &EvalCtx, layer: &Layer) -> Option<kurbo::Rect> {
        if self.whole_raster || !layer.is_3d() || !matches!(layer.source, LayerSource::Text | LayerSource::Shape) || self.outer.is_some() {
            return None;
        }
        if (layer.switches.effects && layer.effects().is_some_and(|fx| !fx.children.is_empty()))
            || layer.masks().is_some_and(|m| !m.children.is_empty())
            || styles::active(ctx, layer)
            || ctx.comp.layers.iter().any(|l| matches!(l.source, LayerSource::Light { .. }))
            || self.is_adv3d(ctx)
            || (matches!(layer.source, LayerSource::Text) && (text::per_char_3d(ctx, layer) || text::animator_blur(ctx, layer)))
        {
            return None;
        }
        let v = three_d::compose::visible_clip(self, ctx, layer)?;
        if v.area() <= 0.0 {
            // Behind the camera.
            return Some(v);
        }
        let b = content_bounds(ctx, layer).map(|b| kurbo::Rect::new(b[0], b[1], b[2], b[3]))?;
        if v.x0 <= b.x0 && v.y0 <= b.y0 && v.x1 >= b.x1 && v.y1 >= b.y1 {
            return None;
        }
        // Whole cells of a layer-space grid whose cell is about a quarter of the part that shows,
        // rounded down to a power of two: a moving camera keeps one raster (and its cache entry)
        // while that part stays within the same cells, and a dolly changes the grid only at each
        // doubling. The cells cover at most about 2.25 times the part that shows. Worth it only
        // when it leaves out at least half of the content.
        let c = 2f64.powf(((v.width().max(v.height()) / 4.0).max(1e-6)).log2().floor());
        let snap = |v: f64, up: bool| if up { (v / c).ceil() * c } else { (v / c).floor() * c };
        // (Not cut to the content bounds: a stroke or a glyph's padding reaches past them.)
        let cells = kurbo::Rect::new(snap(v.x0, false), snap(v.y0, false), snap(v.x1, true), snap(v.y1, true));
        (cells.is_finite() && cells.intersect(b).area() <= b.area() * 0.5).then_some(cells)
    }

    /// A layer content cache key that also names the part rasterised ([`Self::raster_clip`]).
    pub(crate) fn clipped_key(&self, ctx: &EvalCtx, layer: &Layer, key: Option<u64>) -> Option<u64> {
        let k = key?;
        Some(match self.raster_clip(ctx, layer) {
            Some(c) => raster_clip_key(k, c),
            None => k,
        })
    }

    /// Draw a Wireframe-quality layer: its bounds as a one-pixel outline.
    pub(crate) fn draw_wireframe(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Image) {
        for (x, y) in self.wireframe_pixels(ctx, layer, (canvas.width, canvas.height)) {
            canvas.set(x, y, [1.0, 1.0, 1.0, 1.0]);
        }
    }

    /// The evaluation context of `comp` at `t`, carrying this renderer's expressions, footage and read log.
    pub(crate) fn ctx(&self, comp_id: ItemId, comp: &'a Comp, t: Tick) -> EvalCtx<'a> {
        EvalCtx {
            project: self.project,
            comp_id,
            comp,
            time: t,
            expr: self.expr,
            footage: Some(self.footage),
            property_overrides: &[],
            media_overrides: &[],
            reads: self.reads,
        }
    }

    /// This renderer with another accelerator (or none): the passes of
    /// [`passes::in_passes`] render with the accelerator, its CPU fallback without.
    pub fn with_accel(&self, accel: Option<&'a dyn Accelerator>) -> Renderer<'a> {
        Renderer { accel, ..*self }
    }

    /// The accelerator to use for this render, if any (see [`Backend`]).
    pub fn active_accel(&self) -> Option<&'a dyn Accelerator> {
        let a = self.accel?;
        match self.opts.backend {
            Backend::Cpu => None,
            Backend::Gpu => Some(a),
            Backend::Auto => self.project.settings.gpu_acceleration.then_some(a),
        }
    }

    /// Render a composition at comp time `t` (transparent background, comp size × scale).
    /// Top-level frames go to the GPU when [`Self::active_accel`] is set and handles them.
    pub fn comp_frame(&self, comp_id: ItemId, t: Tick) -> Image {
        self.comp_frame_noting_gpu_loss(comp_id, t).0
    }

    /// [`Self::comp_frame`], and whether the CPU rendered it because the accelerator declined it
    /// while no longer [available](Accelerator::available). Decided when the accelerator answers:
    /// a frame it rendered never counts, whatever another frame does to the device afterwards.
    pub fn comp_frame_noting_gpu_loss(&self, comp_id: ItemId, t: Tick) -> (Image, bool) {
        let checks = CycleChecks::default();
        let renderer = Renderer { cycle_checks: self.cycle_checks.or(Some(&checks)), ..*self };
        let lost = std::cell::Cell::new(false);
        let img = renderer
            .comp_frame_with(comp_id, t, false, |a| {
                let img = a.comp_frame(&renderer, comp_id, t);
                lost.set(img.is_none() && !a.available());
                Ok::<_, std::convert::Infallible>(img)
            })
            .unwrap_or_else(|never| match never {});
        (img, lost.get())
    }

    /// Render a frame, validating the accelerated attempt before starting any CPU fallback.
    /// The caller's scope must run only the accelerator, not this whole method: a GPU fault
    /// must release failed resources before a potentially large CPU render (#3357).
    /// A scope error returns immediately; the caller can then retry with a fresh CPU renderer
    /// without accelerator-produced cache entries. Healthy declines and Auto timing retain
    /// the same behavior as [`Self::comp_frame`]. Its fallback disables acceleration for
    /// effects too: GPU work must never escape the supplied error scope.
    pub fn comp_frame_scoped<E>(&self, comp_id: ItemId, t: Tick, scope: impl FnOnce(&dyn Accelerator) -> Result<Option<Image>, E>) -> Result<Image, E> {
        self.comp_frame_with(comp_id, t, true, scope)
    }

    fn comp_frame_with<E>(&self, comp_id: ItemId, t: Tick, scoped: bool, scope: impl FnOnce(&dyn Accelerator) -> Result<Option<Image>, E>) -> Result<Image, E> {
        let cpu = if scoped { self.with_accel(None) } else { self.with_accel(self.accel) };
        // Classic 3D runs composite on the GPU too (M12.7), so Auto sends 3D comps there as well;
        // Auto renders each comp on whichever compositor measured faster ([`AutoPick`]).
        if self.depth == 0
            && let Some(a) = self.active_accel()
        {
            // (an error returns with the ticket, which ends the frame unmeasured)
            let mut ticket = self.frame_auto(a, comp_id, false).map(|(p, key)| p.ticket(key));
            if ticket.as_ref().is_none_or(AutoTicket::gpu) {
                let t0 = web_time::Instant::now();
                if let Some(img) = scope(a)? {
                    if let Some(t) = ticket {
                        t.record(t0.elapsed().as_secs_f64() * 1e3);
                    }
                    return Ok(img);
                }
                if let Some(t) = &mut ticket {
                    t.declined();
                }
            }
            let t0 = web_time::Instant::now();
            let img = cpu.comp_frame_cpu(comp_id, t);
            if let Some(t) = ticket {
                t.record(t0.elapsed().as_secs_f64() * 1e3);
            }
            return Ok(img);
        }
        Ok(cpu.comp_frame_cpu(comp_id, t))
    }

    /// The Auto timing history and key for a top-level frame of `comp` (`None` unless the
    /// backend is [`Backend::Auto`] and the accelerator keeps history).
    pub fn frame_auto(&self, a: &'a dyn Accelerator, comp: ItemId, display: bool) -> Option<(&'a AutoPick, AutoKey)> {
        if self.opts.backend != Backend::Auto || self.opts.roi.is_some() {
            return None;
        }
        Some((a.auto_pick()?, AutoKey::new(comp, self.opts.scale, display)))
    }

    /// [`Self::comp_frame`] on the CPU compositor only.
    pub fn comp_frame_cpu(&self, comp_id: ItemId, t: Tick) -> Image {
        let Some(comp) = self.project.comp(comp_id) else { return Image::new(1, 1) };
        let s = self.opts.scale;
        let (w, h) = frame_size(comp.width, comp.height, s);
        // Region of interest on a comp with 3D layers: render the frame and crop it. A region
        // reaching past the comp frame (the Extended Viewer) renders Classic 3D natively — the
        // planes project through the offset camera — and Advanced 3D as the frame, padded.
        if self.depth == 0
            && let Some(r) = self.opts.roi
            && comp.has_3d()
            && (roi_inside(r, comp.width, comp.height) || comp.renderer == effectcraft_project::Renderer::Advanced3D)
        {
            let full = Renderer { opts: RenderOpts { roi: None, ..self.opts }, ..*self }.comp_frame(comp_id, t);
            let (x0, y0) = ((r[0] * s).round() as i64, (r[1] * s).round() as i64);
            let (rw, rh) = (((r[2] * s).round() as u32).max(1), ((r[3] * s).round() as u32).max(1));
            let mut out = Image::new(rw, rh);
            for y in 0..rh as i64 {
                let sy = y + y0;
                if sy < 0 || sy >= full.height as i64 {
                    continue;
                }
                for x in 0..rw as i64 {
                    let sx = x + x0;
                    if sx >= 0 && sx < full.width as i64 {
                        out.data[(y * rw as i64 + x) as usize] = full.data[(sy * full.width as i64 + sx) as usize];
                    }
                }
            }
            return out;
        }
        let (w, h) = match self.roi_offset() {
            Some((_, _, rw, rh)) => (rw, rh),
            None => (w, h),
        };
        let mut canvas = Image::new(w, h);
        if self.depth > 16 {
            return canvas;
        }
        let ctx = self.ctx(comp_id, comp, t);
        let checks = CycleChecks::default();
        Renderer { cycle_checks: self.cycle_checks.or(Some(&checks)), ..*self }.draw_comp(&ctx, &mut canvas, true);
        // The canvas is already quantised after every layer; only re-encoding changes it.
        if let Some(c) = self.pipe.from_blend() {
            self.pipe.convert_and_quantize(&mut canvas, &c);
        }
        // The top-level comp leaves the working space for the (sRGB) display / output.
        let out = self.output_pipe();
        if self.depth == 0
            && let Some(c) = out.output()
        {
            self.pipe.convert_and_quantize(&mut canvas, &c);
        }
        if self.depth == 0
            && let Some((lin, mode, enc)) = out.output_hdr()
        {
            color::output_hdr(&mut canvas, lin, mode, enc);
            self.pipe.quantize(&mut canvas);
        }
        canvas
    }

    /// A Normal, effect-free adjustment mixes the canvas with itself. Only elide
    /// that arithmetic for a known quantised, finite stack: subtracting infinities,
    /// adding zero to -0 and round-tripping through blend space can all change bits.
    fn identity_adjustments(&self, ctx: &EvalCtx, visible: &[&Layer]) -> bool {
        self.depth == 0
            && self.pipe.levels.is_some()
            && !self.pipe.linear
            && !self.pipe.linear_blend
            && self.opts.scale == 1.0
            && self.opts.roi.is_none()
            && visible.iter().all(|layer| {
                let LayerSource::Solid { item } = layer.source else { return false };
                let Some(ItemKind::Solid(s)) = self.project.item(item).map(|it| &it.kind) else { return false };
                if !self.independent_2d(ctx, layer)
                    || layer.switches.motion_blur
                    || layer.switches.collapse
                    || self.quality(layer) != Quality::Best
                    || layer.blend_mode != BlendMode::Normal
                    || layer.track_matte.is_some()
                    || layer.preserve_transparency
                    || layer.layer_styles().is_some()
                    || layer.masks().is_some_and(|m| !m.children.is_empty())
                    || layer.effects().is_some_and(|fx| !fx.children.is_empty())
                    || layer.props.any_animated()
                    || !s.color.iter().all(|v| v.to_bits() <= 1.0f32.to_bits())
                    || !(0.0..=1.0).contains(&ctx.opacity(layer))
                {
                    return false;
                }
                // Only pixel-aligned translations of full-resolution solids.
                let [[a, b, x], [c, d, y], _] = ctx.layer_to_comp(layer).0.0;
                [a, b, c, d] == [1.0, 0.0, 0.0, 1.0] && x.fract() == 0.0 && y.fract() == 0.0 && solid_size(s.width, s.height, 1.0).0 == 1.0
            })
    }

    /// Draw a comp's layers (bottom to top) into `canvas` (blending space).
    /// `blank`: the canvas is fully transparent (lets the first layer skip re-quantising).
    fn draw_comp(&self, ctx: &EvalCtx<'a>, canvas: &mut Image, blank: bool) {
        let lookup = crate::eval::FrameLookup::new(ctx.comp);
        Renderer { frame_lookup: Some(&lookup), ..*self }.draw_layers(ctx, canvas, blank);
    }

    fn draw_layers(&self, ctx: &EvalCtx<'a>, canvas: &mut Image, mut blank: bool) {
        // Bottom-to-top, with runs of consecutive 3D layers depth-sorted (farthest first).
        let visible = self.visible_layers(ctx);
        let blank_start = blank;
        let mut skip_adjustments = None;
        let mut previous_blur = None;
        let mut i = 0;
        while i < visible.len() {
            if visible[i].switches.adjustment && *skip_adjustments.get_or_insert_with(|| blank_start && self.identity_adjustments(ctx, &visible)) {
                blank = false;
                i += 1;
                continue;
            }
            if visible[i].is_3d() {
                previous_blur = None;
                let mut j = i;
                while j < visible.len() && visible[j].is_3d() {
                    j += 1;
                }
                three_d::compose::draw_run(self, ctx, &visible[i..j], canvas);
                i = j;
                self.pipe.quantize(canvas);
                blank = false;
            } else {
                let changed = match self.collapsed(ctx, visible[i]) {
                    Some(collapsed) => {
                        previous_blur = None;
                        self.draw_collapsed(ctx, visible[i], &collapsed, canvas, blank)
                    }
                    None => self.draw_layer_reusing(ctx, visible[i], canvas, blank, &mut previous_blur),
                };
                i += 1;
                // 8/16 bpc: the comp is an integer buffer after every layer (only the pixels the
                // layer touched need re-quantising).
                self.pipe.quantize_region(canvas, changed);
                blank = false;
            }
        }
    }

    /// Evaluate an effect instance's parameters.
    fn effect_params(&self, ctx: &EvalCtx, layer: &Layer, g: &effectcraft_project::PropGroup) -> Params {
        // Nested groups (Paint strokes, Puppet meshes and pins) are flattened too.
        effectcraft_effects::flatten_params(g, &mut |pr| ctx.value(layer, pr))
    }

    pub(crate) fn apply_effects(&self, ctx: &EvalCtx, layer: &Layer, buf: Buf, adjustment: bool) -> Buf {
        self.apply_effects_timed(ctx, layer, buf, adjustment, usize::MAX, None)
    }

    /// Run the first `limit` effects of the layer's stack (by position; disabled ones count) on
    /// `buf` (layer space, or the comp below for an adjustment layer).
    fn apply_effects_timed(&self, ctx: &EvalCtx, layer: &Layer, mut buf: Buf, adjustment: bool, limit: usize, timing: Option<&mut Vec<(String, f64)>>) -> Buf {
        // The comp below an adjustment layer is not in its layer space: it stays as it is.
        let origin = if adjustment { [0.0; 2] } else { ctx.effect_bounds(layer).1 };
        buf.rebase(origin);
        let mut out = self.effect_space_stack(ctx, layer, buf, EffectStack { adjustment, limit, origin }, timing);
        out.rebase([-origin[0], -origin[1]]);
        out
    }

    /// [`Renderer::apply_effects_timed`] on a buffer already in effect space (measured from
    /// `origin`, in layer coordinates); the result stays in effect space.
    fn effect_space_stack(&self, ctx: &EvalCtx, layer: &Layer, buf: Buf, stack: EffectStack, timing: Option<&mut Vec<(String, f64)>>) -> Buf {
        let mut t = CpuFx { accel: self.active_accel(), levels: self.pipe.levels, buf: Some(buf) };
        self.run_effect_stack(ctx, layer, stack, timing, &mut t);
        t.buf.unwrap_or_else(|| Buf { img: Image::new(1, 1), offset: [0.0; 2], scale: self.opts.scale })
    }

    /// Run the layer's video effect stack on `target` (in effect space, measured from `origin`
    /// in layer coordinates): runs of GPU-capable effects go to [`FxTarget::gpu`] (when an
    /// accelerator is active and supports them), the rest to [`FxTarget::cpu`] one by one
    /// (quantised to the bit depth after each).
    pub(crate) fn run_effect_stack(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        stack: EffectStack,
        mut timing: Option<&mut Vec<(String, f64)>>,
        target: &mut dyn FxTarget,
    ) {
        let EffectStack { adjustment, limit, origin } = stack;
        if !layer.switches.effects {
            return;
        }
        let Some(fx) = layer.effects() else { return };
        // The LUT files the stack reads go to this render's files: a frame on disk made with one
        // that changed since is not used (#3493).
        if let Some(log) = self.reads {
            for g in fx.groups().take(limit).filter(|g| g.enabled) {
                for f in super::reads::lut_files(ctx, layer, g) {
                    log.note(f);
                }
            }
        }
        let lt = layer.layer_time(ctx.time);
        let layer_size = ctx.effect_bounds(layer).0;
        // #659 / #1205: an authored layer's buffer spans only its painted content. Effects that
        // place pixels outside it grow the buffer themselves, by exactly what they need
        // (`layer_cover_pad`: CC Tiler, CC Smear, CC Mosaic sharp) instead of a blanket cover of
        // the whole layer rectangle on every stack — which paid a comp-sized texture per layer,
        // per frame in flight, for glow and blur that never use the extra room. The buffer still
        // takes the cover's pixel-grid phase: a downscaled layer resamples along that grid.
        // Effects not known to stay inside their own margins (Twirl, Bulge, Transform, ...) still
        // get the cover: they move content past the painted bounds without growing the buffer.
        let video = || {
            fx.groups().filter(|g| g.enabled).filter_map(|g| match &g.kind {
                GroupKind::Effect { effect } => {
                    effectcraft_effects::find(effect).filter(|s| !effectcraft_effects::audio_fx::is_audio_effect(s.id)).map(|s| (s, g))
                }
                _ => None,
            })
        };
        if !adjustment && video().next().is_some() {
            if video().all(|(s, g)| s.skips_cover_for(|| self.effect_params(ctx, layer, g))) {
                target.align(layer_size);
            } else {
                target.cover(layer_size);
            }
        }
        let mut mask_shapes = masks::shapes(ctx, layer);
        if ctx.effects_in_comp(layer) {
            let matrix = self.layer_to_comp(ctx, layer).0;
            for point in mask_shapes.iter_mut().flat_map(|mask| mask.points.iter_mut()) {
                let at = matrix.apply(vec2(point[0], point[1]));
                *point = [at.x, at.y];
            }
        }
        if origin != [0.0; 2] {
            for q in mask_shapes.iter_mut().flat_map(|m| m.points.iter_mut()) {
                *q = [q[0] - origin[0], q[1] - origin[1]];
            }
        }
        // Capture once, before preceding effects can expand or replace the input. An
        // adjustment stack's original is the comp below, not its solid source.
        let needs_original =
            fx.groups().take(limit).any(|g| g.enabled && matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.channel.cccomposite"));
        let mut original = None;
        if needs_original {
            target.cpu(&mut |buf| {
                original = Some(buf.clone());
                buf
            });
        }
        let host = FxHost { r: self, ctx, layer, origin, index: 0, original: original.as_ref(), aux: &Default::default() };
        let env = EffectEnv {
            masks: &mask_shapes,
            host: Some(&host),
            comp_time: ctx.time.seconds(),
            frame_rate: ctx.comp.frame_rate.as_f64(),
            effect_index: 0,
            working_space: self.pipe.space,
            working_linear: self.pipe.linear,
            linear_aux_encoding: (!self.pipe.linear).then(|| self.pipe.curve()),
            float_depth: self.pipe.levels.is_none(),
            shutter: self.mb_on(ctx, layer).then_some((ctx.comp.shutter_angle, ctx.comp.shutter_phase, ctx.comp.motion_blur_samples)),
            layer_span: crate::eval::layer_span(self.project, layer),
        };
        // Video effects in stack order (index, group, spec); disabled and audio effects skipped.
        let stack: Vec<(usize, &effectcraft_project::PropGroup, &'static effectcraft_effects::EffectSpec)> = fx
            .groups()
            .enumerate()
            .take_while(|(i, _)| *i < limit)
            .filter(|(_, g)| g.enabled)
            .filter_map(|(i, g)| match &g.kind {
                GroupKind::Effect { effect } => effectcraft_effects::find(effect).map(|s| (i, g, s)),
                _ => None,
            })
            .filter(|(_, _, s)| !effectcraft_effects::audio_fx::is_audio_effect(s.id))
            .collect();
        let accel = self.active_accel();
        let mut k = 0;
        let mut previous_control = false;
        while k < stack.len() {
            let (i, g, spec) = stack[k];
            // A run of GPU effects goes to the accelerator in one go.
            if let Some(a) = accel
                && spec.gpu
                && a.supports_effect(spec.id)
            {
                let run: Vec<_> = stack[k..].iter().take_while(|(_, _, s)| s.gpu && a.supports_effect(s.id)).collect();
                let params: Vec<Params> = run.iter().map(|(_, g, _)| self.effect_params(ctx, layer, g)).collect();
                let hosts: Vec<_> = run.iter().map(|(i, _, _)| FxHost { index: *i, ..host }).collect();
                let steps: Vec<FxStep> = run
                    .iter()
                    .zip(&params)
                    .zip(&hosts)
                    .map(|(((i, g, s), params), host)| FxStep {
                        spec: s,
                        ctx: EffectCtx {
                            params,
                            time: lt.seconds(),
                            layer_size,
                            seed: g.uid as u32,
                            adjustment,
                            env: EffectEnv { host: Some(host), effect_index: *i, ..env },
                        },
                    })
                    .collect();
                let t0 = web_time::Instant::now();
                if target.gpu(&steps) {
                    if let Some(v) = timing.as_deref_mut() {
                        let ms = t0.elapsed().as_secs_f64() * 1e3 / run.len() as f64;
                        v.extend(run.iter().map(|(_, _, s)| (format!("{} (gpu)", s.id), ms)));
                    }
                    previous_control = false;
                    k += run.len();
                    continue;
                }
            }
            k += 1;
            let params = self.effect_params(ctx, layer, g);
            let host = FxHost { index: i, ..host };
            let env = EffectEnv { host: Some(&host), effect_index: i, ..env };
            let ectx = EffectCtx { params: &params, time: lt.seconds(), layer_size, seed: g.uid as u32, adjustment, env };
            let t0 = web_time::Instant::now();
            // Built-in expression controls pass pixels through. Keep the first integer
            // conversion (the input may be off-grid), then reuse it until the run ends.
            let control = spec.id.starts_with("ec.control.");
            let quantize = !(control && previous_control);
            previous_control = control;
            target.cpu(&mut |buf| {
                let mut buf = effectcraft_effects::apply(spec, &ectx, buf);
                if quantize {
                    self.pipe.quantize(&mut buf.img);
                }
                buf
            });
            if let Some(v) = timing.as_deref_mut() {
                v.push((spec.id.to_string(), t0.elapsed().as_secs_f64() * 1e3));
            }
        }
    }

    /// Source pixels of a layer in layer space (before masks/effects).
    pub(crate) fn source(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Buf> {
        self.source_with(ctx, layer, false)
    }

    /// [`Renderer::source`]; with `quantized`, footage that [`Renderer::prequantized_footage`]
    /// counts comes quantised to the project depth.
    fn source_with(&self, ctx: &EvalCtx, layer: &Layer, quantized: bool) -> Option<Buf> {
        let s = self.opts.scale;
        match &layer.source {
            LayerSource::Solid { item } => {
                let ItemKind::Solid(sol) = &self.project.item(*item)?.kind else { return None };
                // One colour: a solid larger than MAX_SOLID_PIXELS is made at a lower scale (the
                // buffer carries it) instead of allocating gigabytes for a uniform plane.
                let (s, w, h) = solid_size(sol.width, sol.height, s);
                if layer.switches.adjustment {
                    return Some(Buf { img: Image::filled(w, h, [1.0; 4]), offset: [0.0; 2], scale: s });
                }
                let mut c = sol.color;
                if let Some(conv) = self.pipe.authored_in() {
                    c = conv.apply(c);
                }
                let px = self.pipe.quantize_px([c[0], c[1], c[2], 1.0]);
                Some(Buf { img: Image::filled(w, h, px), offset: [0.0; 2], scale: s })
            }
            LayerSource::Comp { item } => {
                if self.comp_contains(*item, ctx.comp_id) {
                    return None;
                }
                // A composition proxy (a rendered still or movie) stands in for the comp. It is
                // decoded like footage: its Separate Fields, Invert Alpha and Interpret As Linear
                // Light settings and the layer's Frame Blending apply. Nothing before the nested
                // comp starts or after it ends.
                let lt = ctx.nested_time(layer);
                if !self.project.comp(*item).is_some_and(|nc| nc.covers(lt)) {
                    return None;
                }
                if let Some(pf) = self.proxy_for(*item)
                    && let Some(nc) = self.project.comp(*item)
                {
                    let Some(img) = self.required(|| self.footage_frame(ctx, layer, *item, pf, lt, None)) else {
                        self.note_picture_failure(pf);
                        return None;
                    };
                    return Some(self.footage_buf(img, pf, nc.width, nc.height, false));
                }
                // Essential Properties overrides render the nested comp with this instance's
                // values.
                let ov = essential_overrides(ctx, layer);
                let tmp = if ov.is_empty() { None } else { effectcraft_project::essential::with_overrides(self.project, *item, &ov) };
                // Preserve resolution when nested: drawn at full size even when this comp renders
                // smaller (the buffer's scale places it).
                let full = s < 1.0 && self.project.comp(*item).is_some_and(|nc| nc.preserve_resolution);
                let bs = if full { 1.0 } else { s };
                let base = self.nested_through(ctx, layer);
                let base = Renderer { opts: RenderOpts { scale: bs, ..base.opts }, ..base };
                let sub = match &tmp {
                    Some(p) => Renderer { project: p, cycle_checks: None, ..base },
                    None => base,
                };
                // Frame blending between the nested comp's frames (time-stretched/remapped).
                let mode = frame_blend_mode(ctx, layer);
                if mode != FrameBlend::Off
                    && let Some(nc) = self.project.comp(*item)
                {
                    let (i, w) = frame_position(lt, nc.frame_rate);
                    if w > 1e-6 {
                        let a = sub.comp_frame(*item, nc.frame_rate.tick_of(i));
                        let b = sub.comp_frame(*item, nc.frame_rate.tick_of(i + 1));
                        return Some(Buf { img: blend_frames(mode, &a, &b, w as f32), offset: [0.0; 2], scale: bs });
                    }
                }
                Some(Buf { img: sub.comp_frame(*item, lt), offset: [0.0; 2], scale: bs })
            }
            LayerSource::Footage { item } => {
                let item = ctx.media_item(layer, *item);
                let it = self.project.item(item)?;
                let ItemKind::Footage(f) = &it.kind else { return None };
                if !f.has_video {
                    return None;
                }
                // Continuously rasterised vector footage: drawn at the on-screen scale.
                let continuous = continuously_rasterised(layer, f);
                if continuous {
                    let k = self.raster_scale(ctx, layer);
                    if let Some(img) = self.required(|| self.read(|| self.footage.vector_frame(item, f, k))) {
                        let mut buf = Buf { img: (*img).clone(), offset: [0.0; 2], scale: k };
                        if let Some(c) = self.pipe.media_in(f) {
                            color::convert(&mut buf.img, &c);
                        }
                        return Some(buf);
                    }
                }
                // 8 bpc plain footage: made from the footage's 8-bit levels, no float frame.
                if quantized && let Some(buf) = self.footage_buf8(ctx, layer, item, self.proxy_for(item).unwrap_or(f), f, ctx.source_time(layer)) {
                    return Some(buf);
                }
                let Some((img, pf)) = self.required(|| self.footage_picture_of(ctx, layer, item, f)) else {
                    // (a called-off read is no failure: it falls through to `note_picture_failure`,
                    // which ignores it as well)
                    if continuous
                        && let Some(failure) = self.vector_failure
                        && !self.footage.called_off()
                    {
                        failure.get_or_init(|| match self.proxy_for(item) {
                            Some(proxy) => format!("Could not draw {} or decode its proxy {}", f.path, proxy.path),
                            None => format!("Could not draw or decode {}", f.path),
                        });
                    } else {
                        self.note_picture_failure(self.proxy_for(item).unwrap_or(f));
                    }
                    return None;
                };
                Some(self.footage_buf(img, pf, f.width, f.height, quantized && Self::prequantized_footage(layer)))
            }
            // (the font files go to this render's log, which `ctx` may not carry: see
            // [`Renderer::with_reads`])
            LayerSource::Text => {
                // An Expression Selector evaluates per character: its results at other characters
                // than the first are not in the layer's cache key (an amount reading a footage
                // item's size by name, `textIndex == 1 ? 0 : footage("ref.png").width`), so the
                // buffer is kept in memory only, never on disk (the frame's key covers them).
                if cache::per_character_expressions(layer)
                    && let Some(log) = self.reads
                {
                    log.mark_unkeyed();
                }
                Some(self.authored(text::render_in(&self.with_reads(ctx), layer, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer))))
            }
            LayerSource::Shape => layer
                .props
                .sub("contents")
                .map(|c| self.authored(shapes::render_in(ctx, layer, c, self.raster_scale(ctx, layer), self.raster_clip(ctx, layer)))),
            _ => None,
        }
    }

    /// `read`, a footage read a strict render ([`Renderer::vector_failure`]) requires, tried once
    /// more when it comes back empty, before [`Renderer::note_picture_failure`] latches the job's
    /// failure. The latch is shared by every renderer of the job, including probes whose frames
    /// are discarded, so one transient failure (an I/O error any read can hit) must not fail an
    /// export whose read succeeds; a picture that stays unreadable still fails it. A called-off
    /// read is not retried.
    fn required<R>(&self, read: impl Fn() -> Option<R>) -> Option<R> {
        read().or_else(|| (self.vector_failure.is_some() && !self.footage.called_off()).then(&read).flatten())
    }

    /// Strict renders require the selected movie or vector picture, unless cancelled.
    fn note_picture_failure(&self, f: &Footage) {
        let Some(failure) = self.vector_failure else { return };
        if !f.has_video || self.footage.called_off() || (f.kind != FootageKind::Video && !crate::is_vector_footage(f)) {
            return;
        }
        failure.get_or_init(|| match self.footage.render_problem(f, RenderRead::Ordinary) {
            Some(why) => format!("Could not decode {}: {why}", f.path),
            None => format!("Could not decode {}", f.path),
        });
    }

    /// The proxy footage used for `item` under this render's Proxy Use, if any.
    pub fn proxy_for(&self, item: ItemId) -> Option<&'a Footage> {
        let it = self.project.item(item)?;
        let px = it.proxy.as_deref()?;
        (self.opts.proxy.uses(matches!(it.kind, ItemKind::Comp(_)), px.enabled) && px.footage.has_video).then_some(&px.footage)
    }

    /// A decoded frame of `f` as a layer buffer covering `w`×`h` layer pixels (the footage's
    /// nominal size; proxies are scaled up to it), converted from its colour profile.
    ///
    /// `quantized`: also clamp and quantise it to the project depth, as [`Renderer::masked_source`]
    /// would (fused with the copy of the cached frame: one pass over it instead of three).
    fn footage_buf(&self, img: Arc<Image>, f: &Footage, w: u32, h: u32, quantized: bool) -> Buf {
        let c = self.pipe.media_in(f);
        match self.footage_layout(&img, w, h) {
            FootageLayout::Native { scale } => {
                let img = match (quantized, &c) {
                    // A blended frame may already own its pixels. Keep them when the
                    // native float copy would neither transform nor quantise them.
                    (_, None) if self.pipe.levels.is_none() => Arc::unwrap_or_clone(img),
                    (true, _) => self.pipe.copy_converted(&img, c.as_ref()),
                    (false, Some(c)) => {
                        let mut img = (*img).clone();
                        color::convert(&mut img, c);
                        img
                    }
                    (false, None) => (*img).clone(),
                };
                Buf { img, offset: [0.0; 2], scale }
            }
            FootageLayout::Resample { width, height, scale } => {
                let mut img = effectcraft_raster::resample(&img, width, height);
                if let Some(c) = &c {
                    color::convert(&mut img, c);
                }
                if quantized {
                    self.pipe.quantize(&mut img);
                }
                Buf { img, offset: [0.0; 2], scale }
            }
        }
    }

    /// [`Renderer::footage_buf`]'s quantised buffer made from the footage's 8-bit levels
    /// ([`FootageSource::frame8`]), the same pixels to the bit, when nothing before the quantise
    /// changes them: an 8 bpc render of plain footage (no masks, colour profile, Separate
    /// Fields, Frame Blending, Cineon, Invert Alpha or linear light interpretation). At a reduced
    /// size, only levels the source resampled to that size (laid out as `footage_layout` lays out
    /// such a float frame; never a proxy's). `None` otherwise, and when the source
    /// has no 8-bit frame.
    // ponytail: the media pool keeps the 8-bit and the float frame as separate entries, so a
    // movie shown by both a plain and a masked layer in one 8 bpc comp is decoded twice per
    // frame; derive one from the other in the pool if a comp like that turns out common.
    #[allow(clippy::too_many_arguments)]
    fn footage_buf8(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId, pf: &Footage, f: &Footage, t: Tick) -> Option<Buf> {
        let plain = self.pipe.levels == Some(255.0)
            && Self::prequantized_footage(layer)
            && self.pipe.media_in(pf).is_none()
            && pf.fields == effectcraft_project::FieldOrder::Off
            && !(pf.invert_alpha || pf.linear_light_applies() || pf.cineon_applies())
            && frame_blend_mode(ctx, layer) == FrameBlend::Off;
        if !plain {
            return None;
        }
        let reduced = self.reduced_size(f.width, f.height);
        // (a proxy's levels at a reduced size would come back at the proxy's size, never used)
        if reduced.is_some() && self.proxy_for(item).is_some() {
            return None;
        }
        let fr = self.read(|| self.footage.frame8(item, pf, t, reduced, self.pipe.float_curve(pf)))?;
        let scale = match reduced {
            None => 1.0 / if fr.width > 0 { f.width.max(1) as f64 / fr.width as f64 } else { 1.0 },
            Some(s) if (fr.width, fr.height) == s => self.opts.scale,
            Some(_) => return None,
        };
        let n = (fr.width as usize).checked_mul(fr.height as usize)?;
        let px = fr.rgba.as_chunks::<4>().0;
        if px.len() != n {
            return None;
        }
        use rayon::prelude::*;
        let data = px.par_iter().map(|&p| effectcraft_raster::expand_u8(p)).collect();
        Some(Buf { img: Image { width: fr.width, height: fr.height, data }, offset: [0.0; 2], scale })
    }

    /// The layer's source is footage that [`Renderer::source`] hands over already quantised
    /// ([`Renderer::footage_buf`]): footage without masks (masks apply to unquantised pixels).
    /// Collapsed layers may be vector footage, drawn elsewhere: not counted.
    fn prequantized_footage(layer: &Layer) -> bool {
        matches!(layer.source, LayerSource::Footage { .. }) && !layer.switches.collapse && layer.masks().is_none_or(|m| m.groups().next().is_none())
    }

    /// How [`Renderer::footage_buf`] lays out a decoded frame `img` of footage `w`×`h` layer
    /// pixels: its own pixels, or resampled.
    fn footage_layout(&self, img: &Image, w: u32, h: u32) -> FootageLayout {
        let s = self.opts.scale;
        let k = if img.width > 0 { w.max(1) as f64 / img.width as f64 } else { 1.0 };
        // Keep native pixels when downsampling is small; resample otherwise.
        match self.reduced_size(w, h) {
            // The source resampled it already (`FootageSource::frame_at_size`).
            Some(size) if (img.width, img.height) == size => FootageLayout::Native { scale: s },
            Some((width, height)) if k <= 1.0 + 1e-9 => FootageLayout::Resample { width, height, scale: s },
            _ => FootageLayout::Native { scale: 1.0 / k },
        }
    }

    /// A footage layer's decoded frame at the context time (the proxy's when one is used) and
    /// the footage it was decoded from: what [`Renderer::source`] makes the layer's buffer of.
    fn footage_picture_of(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId, f: &'a Footage) -> Option<(Arc<Image>, &'a Footage)> {
        let lt = ctx.source_time(layer);
        // The proxy is decoded instead, at its own size, and fills the footage's frame.
        let proxy = self.proxy_for(item);
        let pf = proxy.unwrap_or(f);
        let size = self.reduced_size(f.width, f.height).filter(|_| proxy.is_none());
        // Only the rows a viewer region of interest shows of it (#3271).
        let rows = proxy.is_none().then(|| self.footage_rows(ctx, layer, f)).flatten();
        let img = self.footage_frame_in(ctx, layer, item, pf, lt, size, rows)?;
        Some((img, pf))
    }

    /// The decoded footage picture and its optional colour conversion for a 32 bpc footage
    /// layer whose source needs no masks or resampling. The buffer [`Renderer::layer_input`]
    /// gives for no effects is the converted picture at `effect_offset` and `scale`.
    /// Layers showing the same frame get the same `Arc` (the footage source's cached frame), so
    /// an accelerator can share one converted upload for a frame with the same conversion. With
    /// no conversion it can upload the original without copying it. `None`: the layer's buffer is
    /// made the usual way (any of the above applies, or the frame is missing), and also when the
    /// frame is made per call rather than served by the footage source (frame blending,
    /// separate fields, Invert Alpha, Interpret As Linear Light, Cineon conversion: a new
    /// picture each time, nothing to share) or when the layer cache already holds the layer's
    /// buffer (served from memory as before, without asking the footage source).
    pub fn footage_picture(&self, ctx: &EvalCtx, layer: &Layer) -> Option<FootagePicture> {
        let LayerSource::Footage { item } = &layer.source else { return None };
        if self.pipe.levels.is_some() || layer.masks().is_some_and(|m| !m.children.is_empty()) || frame_blend_mode(ctx, layer) != FrameBlend::Off {
            return None;
        }
        let item = ctx.media_item(layer, *item);
        let ItemKind::Footage(f) = &self.project.item(item)?.kind else { return None };
        if !f.has_video || continuously_rasterised(layer, f) {
            return None;
        }
        let pf = self.proxy_for(item).unwrap_or(f);
        if pf.fields != effectcraft_project::FieldOrder::Off || pf.invert_alpha || pf.linear_light_applies() || pf.cineon_applies() {
            return None;
        }
        if let Some(cache) = self.cache {
            let (scale, draft, blur) = (self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer));
            let content = self.content_key(ctx, layer, cache::layer_key(ctx, layer, scale, draft, blur));
            let input = self.content_key(ctx, layer, cache::input_key(ctx, layer, scale, draft, blur, 0));
            if [content, input].into_iter().flatten().any(|k| cache.holds(k)) {
                return None;
            }
        }
        // (some rows of the frame for a region of interest, #3271: a part of the picture, never
        // shared as the whole)
        if self.proxy_for(item).is_none() && self.footage_rows(ctx, layer, f).is_some() {
            return None;
        }
        let (img, pf) = self.footage_picture_of(ctx, layer, item, f)?;
        let FootageLayout::Native { scale } = self.footage_layout(&img, f.width, f.height) else { return None };
        // `layer_input`'s rebase into effect space (`Buf::rebase` of a buffer at the origin).
        let mut at = Buf { img: Image { width: 0, height: 0, data: Vec::new() }, offset: [0.0; 2], scale };
        at.rebase(ctx.effect_bounds(layer).1);
        Some(FootagePicture { img, conversion: self.pipe.media_in(pf), scale, effect_offset: at.offset })
    }

    /// The size of `w` × `h` layer pixels in this render when it is reduced enough that footage
    /// is resampled to it (below 3/4 scale).
    fn reduced_size(&self, w: u32, h: u32) -> Option<(u32, u32)> {
        let s = self.opts.scale;
        (s < 0.75).then(|| (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1)))
    }

    /// Authored colours into the working space (linear working spaces).
    fn authored(&self, mut buf: Buf) -> Buf {
        if let Some(c) = self.pipe.authored_in() {
            color::convert(&mut buf.img, &c);
        }
        buf
    }

    /// A footage frame at source time `t`, frame-blended between the two nearest source frames
    /// when the layer's Frame Blending switch (and the comp's Enable Frame Blending) is on and
    /// `t` falls between frames (footage rate ≠ comp rate, time stretch, time remapping).
    /// `size`: a plain frame may come resampled to it ([`FootageSource::frame_at_size`]).
    fn footage_frame(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>) -> Option<Arc<Image>> {
        self.footage_frame_in(ctx, layer, item, f, t, size, None)
    }

    /// The footage rows a top-level region of interest shows of footage layer `layer` (`f`), at
    /// full resolution, grown by what reaches into them: the layer's resampling (wider at a
    /// reduced scale) and its effects' declared margins (#3271). `None` (the whole frame) without
    /// a region, when the rows are all of it, or when anything may read the layer's other pixels:
    /// a 3D layer, motion blur, frame blending, fields, layer styles, an effect that doesn't
    /// declare its margin, or anything in the comp that reads layers' pixels (an effect's layer
    /// parameter, an expression).
    pub(crate) fn footage_rows(&self, ctx: &EvalCtx, layer: &Layer, f: &Footage) -> Option<(i64, i64)> {
        // (a caller that needs the whole layer: the Layer panel, sampleImage, effect inputs)
        let roi = self.opts.roi.filter(|_| self.top && !self.whole_raster)?;
        // (a collapsed precomp's layers are placed through the outer layers too, and an
        // adjustment layer's footprint is keyed whole: the whole frame there)
        if self.outer.is_some() || self.collapse3d.is_some() || self.depth > 0 || layer.switches.adjustment {
            return None;
        }
        if layer.switches.three_d
            || f.fields != effectcraft_project::FieldOrder::Off
            || !matches!(f.kind, FootageKind::Still | FootageKind::Sequence)
            || self.mb_on(ctx, layer)
            || frame_blend_mode(ctx, layer) != FrameBlend::Off
            || styles::group(layer).is_some()
        {
            return None;
        }
        let fx_margin = effects_margin(ctx, layer)?;
        // (a source that reads whole frames anyway: the whole frame, which the layer cache keeps)
        let reads_pixels = || comp_reads_pixels(ctx.comp);
        let reads_pixels = self.lookup_for(ctx).map_or_else(reads_pixels, |lookup| *lookup.reads_pixels.get_or_init(reads_pixels));
        if reads_pixels || !self.footage.reads_rows(f, ctx.source_time(layer)) {
            return None;
        }
        // (the transform the compositor places the 2D layer with: a 3D parent's matrix projected
        // to the comp's plane)
        let inv = self.layer_to_comp(ctx, layer).0.inverse()?;
        let ys: Vec<f64> = [[roi[0], roi[1]], [roi[0] + roi[2], roi[1]], [roi[0], roi[1] + roi[3]], [roi[0] + roi[2], roi[1] + roi[3]]]
            .iter()
            .map(|p| inv.apply(effectcraft_geom::vec2(p[0], p[1])).y)
            .collect();
        let (lo, hi) = ys.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), y| (lo.min(*y), hi.max(*y)));
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        // The warp samples its source with point taps (bilinear, bicubic: ±2 source pixels), so
        // the rows reach 2 buffer pixels past the region's mapped centres (a reduced buffer's
        // pixels are 1/scale footage rows), plus the region's rounding to output pixels: one
        // output pixel is `k / scale` footage rows, `k` the footage rows per comp pixel.
        let s = self.opts.scale.max(1e-3);
        let k = [effectcraft_geom::vec2(1.0, 0.0), effectcraft_geom::vec2(0.0, 1.0)].iter().map(|v| inv.apply_vec(*v).length()).fold(1.0f64, f64::max);
        if !k.is_finite() {
            return None;
        }
        let margin = 2.0 + (2.0 / s).ceil() + (2.0 * k / s).ceil() + fx_margin.ceil();
        let h = i64::from(f.height);
        let (y0, y1) = (((lo - margin).floor() as i64).clamp(0, h), ((hi + margin).ceil() as i64).clamp(0, h));
        (y0 > 0 || y1 < h).then_some((y0, y1.max(y0)))
    }

    /// [`Renderer::footage_frame`] of only the rows `rows` (see [`Renderer::footage_rows`]).
    #[allow(clippy::too_many_arguments)]
    fn footage_frame_in(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        item: ItemId,
        f: &Footage,
        t: Tick,
        size: Option<(u32, u32)>,
        rows: Option<(i64, i64)>,
    ) -> Option<Arc<Image>> {
        // Interpret Footage ▸ Separate Fields: each field is a frame at twice the rate.
        if f.fields != effectcraft_project::FieldOrder::Off && matches!(f.kind, FootageKind::Video | FootageKind::Sequence) {
            let field_rate = FrameRate::new(f.frame_rate.num * 2, f.frame_rate.den);
            let i = field_rate.frame_at(t).max(0);
            let img = cineon_frame(self.read(|| self.footage.frame_with(item, f, f.frame_rate.tick_of(i / 2), None, self.pipe.float_curve(f)))?, f);
            let dominant_upper = f.fields == effectcraft_project::FieldOrder::UpperFirst;
            // Upper field = even lines (0, 2, …).
            let parity = if (i % 2 == 0) == dominant_upper { 0 } else { 1 };
            return Some(Arc::new(interpret_pixels(&field_frame(&img, parity), f, self.pipe.linear_footage_space(f))));
        }
        // Interpretation is per pixel but not linear: it runs on the frame before resampling.
        let per_pixel = f.invert_alpha || f.linear_light_applies();
        let size = size.filter(|_| !(per_pixel || f.cineon_applies()));
        let img = match rows {
            // (no frame blending, no fields: see `footage_rows`)
            Some(rows) => self.read(|| self.footage.frame_rows(item, f, t, size, self.pipe.float_curve(f), rows)).map(|img| cineon_frame(img, f))?,
            None => self.footage_frame_raw(ctx, layer, item, f, t, size)?,
        };
        if per_pixel { Some(Arc::new(interpret_pixels(&img, f, self.pipe.linear_footage_space(f)))) } else { Some(img) }
    }

    /// The footage frame at source time `t` after frame blending: the average of the source frames one comp frame spans, else a blend of the two neighbouring frames, else the plain frame.
    /// Log scans are converted first, and blended frames are cached.
    fn footage_frame_raw(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>) -> Option<Arc<Image>> {
        let mode = frame_blend_mode(ctx, layer);
        let float = self.pipe.float_curve(f);
        if mode != FrameBlend::Off && matches!(f.kind, FootageKind::Video | FootageKind::Sequence) {
            // Many source frames per comp frame (footage interpreted much faster than the comp,
            // #3180): the frames the comp frame spans are averaged.
            if let Some(img) = self.mixed_span_frame(ctx, layer, item, f, t, size) {
                return Some(img);
            }
            let (i, w) = frame_position(t, f.frame_rate);
            if w > 1e-6 {
                // Blended frames are cached (Pixel Motion is expensive).
                let seed = (0x00f8_a3e5_u64, item, i, (w as f32).to_bits(), mode as u8, f.frame_rate.num, f.frame_rate.den, &f.path, float);
                let key = self.cache.map(|_| blended_frame_key(f, seed));
                if let Some((b, _)) = self.cached(key) {
                    return Some(Arc::new(b.img.clone()));
                }
                // Log scans are converted before they blend: the conversion is not linear.
                let ((a, b), files) = self.recorded(key, |r| {
                    let frame = |i| r.required(|| r.read(|| r.footage.frame_with(item, f, f.frame_rate.tick_of(i), None, float))).map(|a| cineon_frame(a, f));
                    (frame(i), frame(i + 1))
                });
                if let (Some(a), Some(b)) = (&a, &b) {
                    let img = blend_frames(mode, a, b, w as f32);
                    let _kept = self.keep(key, Arc::new(Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }), &files);
                    return Some(Arc::new(img));
                }
                // Preview can use either neighbour, but never cache it as a complete blend, nor
                // anything made from it (the layer's input, its buffers, a nested comp's): a
                // later render retries the missing picture.
                self.note_picture_failure(f);
                self.note_partial();
                if let Some(available) = a.or(b) {
                    return Some(available);
                }
            }
        }
        self.read(|| self.footage.frame_with(item, f, t, size, float)).map(|img| cineon_frame(img, f))
    }

    /// Is footage layer `layer` read in part ([`Renderer::footage_rows`]).
    pub(crate) fn reads_footage_rows(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        let LayerSource::Footage { item } = &layer.source else { return false };
        let item = ctx.media_item(layer, *item);
        if self.opts.roi.is_none() || !self.top || self.proxy_for(item).is_some() {
            return false;
        }
        let Some(ItemKind::Footage(f)) = ctx.project.item(item).map(|it| &it.kind) else { return false };
        self.footage_rows(ctx, layer, f).is_some()
    }

    /// A frame-blended footage frame at source time `t` when one comp frame runs through many
    /// source frames: the average of the source frames the comp frame spans, each weighted by
    /// the share of it the span covers ([`super::frames::mix_window`]). Both Frame Mix and
    /// Pixel Motion average real frames here (there is no in-between frame to synthesise).
    /// `size`: the frames may come resampled to it ([`FootageSource::frame_at_size`]). `None`
    /// when the span is too short (or a jump) to mix, or no frame decodes.
    fn mixed_span_frame(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId, f: &Footage, t: Tick, size: Option<(u32, u32)>) -> Option<Arc<Image>> {
        use rayon::prelude::*;
        let float = self.pipe.float_curve(f);
        let spans = super::frames::blend_spans(ctx, layer);
        let frames = super::frames::mix_window(t, spans, f.frame_rate)?;
        let seed = (0x00f8_a3e6_u64, item, t.0, spans, size, f.frame_rate.num, f.frame_rate.den, &f.path, float);
        let key = self.cache.map(|_| blended_frame_key(f, seed));
        if let Some((b, _)) = self.cached(key) {
            return Some(Arc::new(b.img.clone()));
        }
        // A weighted sum in one buffer, divided by the total weight at the end. A frame that does
        // not decode, or has another size than the first (a sequence of mixed sizes), is left
        // out and the mix renormalises over the rest. Log scans are converted before they mix.
        let ((acc, total, complete), files) = self.recorded(key, |r| {
            let mut acc: Option<Image> = None;
            let mut total = 0.0;
            let mut complete = true;
            for (j, w) in frames {
                let Some(img) = r.required(|| r.read(|| r.footage.frame_with(item, f, f.frame_rate.tick_of(j), size, float))).map(|a| cineon_frame(a, f))
                else {
                    complete = false;
                    r.note_picture_failure(f);
                    continue;
                };
                let sum = acc.get_or_insert_with(|| Image::new(img.width, img.height));
                if (sum.width, sum.height) != (img.width, img.height) {
                    continue;
                }
                let wf = w as f32;
                sum.data.par_iter_mut().zip(img.data.par_iter()).for_each(|(s, p)| {
                    for (a, b) in s.iter_mut().zip(p) {
                        *a += b * wf;
                    }
                });
                total += w;
            }
            (acc, total, complete)
        });
        let Some(mut img) = acc else {
            if !complete {
                self.note_partial();
            }
            return None;
        };
        if total <= 1e-9 {
            if !complete {
                self.note_partial();
            }
            return None;
        }
        let norm = (1.0 / total) as f32;
        img.data.par_iter_mut().for_each(|s| {
            for c in s.iter_mut() {
                *c *= norm;
            }
        });
        // A later render (a strict one too) must retry every sample omitted from a preview: not
        // kept here, nor in the buffers made from it.
        if complete {
            let _kept = self.keep(key, Arc::new(Buf { img: img.clone(), offset: [0.0; 2], scale: 1.0 }), &files);
        } else {
            self.note_partial();
        }
        Some(Arc::new(img))
    }

    /// Source → masks, clamped/quantised to the project depth.
    pub(crate) fn masked_source(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Buf> {
        #[cfg(test)]
        MASKED_SOURCE_BUILDS.with(|count| count.set(count.get() + 1));
        let (mut buf, quantized) = match self.content_times(ctx, layer) {
            Some(times) => (self.blurred_source(ctx, layer, &times)?, false),
            None => (self.source_with(ctx, layer, true)?, Self::prequantized_footage(layer)),
        };
        // A solid is filled with a quantised colour, and plain footage comes quantised: only
        // masks can take them off the grid.
        let solid = matches!(layer.source, LayerSource::Solid { .. });
        if masks::apply(ctx, layer, &mut buf, self.mask_blur(ctx, layer)) || !(solid || quantized) {
            self.pipe.quantize(&mut buf.img);
        }
        Some(buf)
    }

    /// Only the sampled layer at this exact time may reuse the original masked source. Effects reading
    /// another layer or a historical input still render that input through its ordinary source path.
    pub(crate) fn paired_effect_source_for(&self, ctx: &EvalCtx, layer: &Layer) -> Option<&Buf> {
        self.paired_effect_source.filter(|(comp, id, time, _)| *comp == ctx.comp_id && *id == layer.id.0 && *time == ctx.time).map(|(_, _, _, source)| source)
    }

    /// Shape masks stay in layer space. Their result is placed in comp coordinates before
    /// effects. The effect stack grows the painted rectangle to its logical
    /// comp-sized bounds when an effect needs that coverage.
    fn effect_source(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Buf> {
        if !ctx.effects_in_comp(layer) {
            return self.masked_source(ctx, layer);
        }
        // Keep the existing content and mask motion-blur policy in layer space. Reuse that
        // source for the placement samples, so masks are rasterised once with their own mode.
        let source = match self.paired_effect_source_for(ctx, layer) {
            Some(source) => std::borrow::Cow::Borrowed(source),
            None => std::borrow::Cow::Owned(self.masked_source(ctx, layer)?),
        };
        let times = self.effect_source_times_with(ctx, layer, Some(source.as_ref()));
        let times = times.as_deref().unwrap_or(std::slice::from_ref(&ctx.time));
        let transforms: Vec<_> = times.iter().map(|time| self.layer_to_comp(&ctx.at(*time), layer).0).collect();
        let (size, origin) = ctx.effect_bounds(layer);
        let cover = kurbo::Rect::new(origin[0], origin[1], origin[0] + size[0], origin[1] + size[1]);
        let to = Placement { scale: self.opts.scale, cover: Some(cover), perspective: None };
        Some(self.warp_effect_source(layer, source.as_ref(), &transforms, &to))
    }

    /// Place content on the destination's pixel grid without allocating the entire domain.
    pub(crate) fn warp_effect_source(&self, layer: &Layer, source: &Buf, transforms: &[effectcraft_geom::Mat3], to: &Placement) -> Buf {
        let x0 = -source.offset[0] / source.scale;
        let y0 = -source.offset[1] / source.scale;
        let x1 = (source.img.width as f64 - source.offset[0]) / source.scale;
        let y1 = (source.img.height as f64 - source.offset[1]) / source.scale;
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        let bounds = transforms
            .iter()
            .filter_map(|matrix| {
                let mut points = corners.map(|(x, y)| vec2(x, y)).to_vec();
                if let Some((depth, _)) = to.perspective {
                    // `apply` divides by `w` whatever its sign: keep only what is in front of
                    // the camera and on this side of the destination's horizon.
                    points = clip_half_plane(&points, depth, three_d::camera::NEAR);
                    points = clip_half_plane(&points, matrix.0[2], 1e-9);
                }
                let points: Vec<_> = points.into_iter().map(|p| matrix.apply(p)).collect();
                let bounds = kurbo::Rect::new(
                    points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min),
                    points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min),
                    points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max),
                    points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max),
                );
                bounds.is_finite().then_some(bounds)
            })
            .reduce(|a, b| a.union(b))
            .unwrap_or(kurbo::Rect::ZERO);
        let bounds = to.perspective.map_or(bounds, |(_, keep)| bounds.intersect(keep));
        let empty = || Buf { img: Image::new(1, 1), offset: [0.0; 2], scale: self.opts.scale };
        if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return empty();
        }
        // Off-comp paint can cast a shadow or be moved into view by an effect. Retain it,
        // but budget for a later cover too: it must not allocate the large gap between a
        // distant sparse source and the composition at full resolution.
        let extent = to.cover.map_or(bounds, |cover| bounds.union(cover));
        // Reserve raster-window padding and bound each conversion before casting to u32.
        let fit = to.scale.min(16_380.0 / extent.width()).min(16_380.0 / extent.height());
        if !fit.is_finite() || fit <= 0.0 {
            return empty();
        }
        let (factor, _, _) = solid_size((extent.width() * fit).ceil() as u32, (extent.height() * fit).ceil() as u32, 1.0);
        let scale = fit * factor;
        // Use the comp pixel grid even when the transformed content starts between pixels.
        let bounds = kurbo::Rect::new(
            (bounds.x0 * scale).floor() / scale,
            (bounds.y0 * scale).floor() / scale,
            (bounds.x1 * scale).ceil() / scale,
            (bounds.y1 * scale).ceil() / scale,
        );
        let Some((width, height, offset)) = text::raster_window(bounds, scale, None) else { return empty() };
        let mut img = Image::new(width, height);
        let weight = 1.0 / transforms.len() as f32;
        let mut warp = effectcraft_raster::warp::WarpSource::new(&source.img);
        for matrix in transforms {
            let m = effectcraft_geom::Mat3::translate(vec2(offset[0], offset[1]))
                * effectcraft_geom::Mat3::scale(vec2(scale, scale))
                * *matrix
                * effectcraft_geom::Mat3::scale(vec2(1.0 / source.scale, 1.0 / source.scale))
                * effectcraft_geom::Mat3::translate(vec2(-source.offset[0], -source.offset[1]));
            match to.perspective {
                Some((depth, _)) => accumulate_in_front(&mut img, source, &m, depth, self.sampling(layer), weight),
                None => warp.accumulate(&mut img, &m, self.sampling(layer), weight),
            }
        }
        self.pipe.quantize(&mut img);
        Buf { img, offset, scale }
    }

    /// Fully processed layer buffer (source → masks → effects → layer styles, flattened).
    /// Served from the layer cache when the layer's content key matches.
    pub fn layer_buf(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<Buf>> {
        self.layer_buf_keyed(ctx, layer).map(|(b, _, _)| b)
    }

    /// [`Self::layer_buf`] in the blending space (linear with Blend Colors Using 1.0 Gamma).
    pub fn blend_layer_buf(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<Buf>> {
        let (b, k, files) = self.layer_buf_keyed(ctx, layer)?;
        Some(self.to_blend(b, k, &files))
    }

    /// A buffer converted to the blending space (cached under a key derived from `key`, with
    /// `files`, the source files `b` was made of).
    pub(crate) fn to_blend(&self, b: Arc<Buf>, key: Option<u64>, files: &Arc<ReadFiles>) -> Arc<Buf> {
        let Some(c) = self.pipe.to_blend() else { return b };
        let key = key.map(|k| cache::derive(k, 0x1ea7));
        if let Some((x, _)) = self.cached(key) {
            return x;
        }
        let mut nb = (*b).clone();
        self.pipe.convert_for_blend(&mut nb.img, &c);
        self.keep(key, Arc::new(nb), files).0
    }

    /// The flattened layer buffer, its cache key and the source files it was made of.
    fn layer_buf_keyed(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(Arc<Buf>, Option<u64>, Arc<ReadFiles>)> {
        let st = self.styled(ctx, layer, None)?;
        if st.passes.is_empty() {
            return Some((st.body, st.key, st.files));
        }
        let key = st.key.map(|k| cache::derive(k, 0xf1a7));
        if let Some((b, files)) = self.cached(key) {
            return Some((b, key, files));
        }
        let flat = Arc::new(styles::Styled { passes: st.passes.iter().map(|(b, m)| ((**b).clone(), *m)).collect(), body: (*st.body).clone() }.flatten());
        let (flat, files) = self.keep(key, flat, &st.files);
        Some((flat, key, files))
    }

    /// A layer's source pixels at the context time, before masks, effects and the transform
    /// (what the motion tracker analyses, like After Effects' Layer panel). `None` for layers
    /// without pixels.
    pub fn layer_source(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Buf> {
        Renderer { whole_raster: true, ..*self }.source(ctx, layer)
    }

    /// Pixels after masks and effects, including content outside the viewport. Effected 2D
    /// shapes are in comp space (`EvalCtx::effects_in_comp`), other layers in layer space.
    /// Expression sampleImage maps its layer-space queries into the returned pixel space.
    pub fn layer_content(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<Buf>> {
        Renderer { whole_raster: true, ..*self }.content_buf(ctx, layer)
    }

    /// A 3D model or primitive layer rendered on its own, through the comp's camera: what an
    /// effect layer parameter reads when it references one, as After Effects, which renders 3D
    /// layers through the active camera. The comp's pixels at this render's scale; the layer's
    /// blend mode, track matte and video switch don't apply (a source read, not a composite —
    /// the solo clone of a 3D track matte, see `three_d::adv`).
    pub(crate) fn solo_3d(&self, ctx: &EvalCtx, layer: &Layer) -> Buf {
        let s = self.opts.scale;
        let w = ((ctx.comp.width as f64 * s).ceil() as u32).max(1);
        let h = ((ctx.comp.height as f64 * s).ceil() as u32).max(1);
        let mut canvas = Image::new(w, h);
        // Outside the layer's in/out points there is nothing to read: the copy is transparent
        // there, like any other layer reference (the 3D pipelines don't gate on the range).
        if !layer.is_active_at(ctx.time) {
            return Buf { img: canvas, offset: [0.0; 2], scale: s };
        }
        let mut solo = layer.clone();
        solo.track_matte = None;
        solo.blend_mode = effectcraft_color::BlendMode::Normal;
        solo.preserve_transparency = false;
        solo.switches.video = true;
        three_d::compose::draw_run(self, ctx, &[&solo], &mut canvas);
        Buf { img: canvas, offset: [0.0; 2], scale: s }
    }

    /// Layer pixels after source → masks → effects (no layer styles).
    pub fn content_buf(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Arc<Buf>> {
        self.content_buf_timed(ctx, layer, None).map(|(b, _, _)| b)
    }

    /// [`Self::content_buf`], its cache key and the source files it was made of.
    pub(crate) fn content_buf_timed(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        mut timing: Option<&mut LayerTiming>,
    ) -> Option<(Arc<Buf>, Option<u64>, Arc<ReadFiles>)> {
        let key = self.cache.and_then(|_| cache::layer_key(ctx, layer, self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer)));
        let key = self.content_key(ctx, layer, self.clipped_key(ctx, layer, key));
        if let Some((b, files)) = self.cached(key) {
            if let Some(t) = timing.as_deref_mut() {
                t.cached = true;
            }
            return Some((b, key, files));
        }
        // A footage layer read in part (a region of interest, #3271) isn't kept: its key names
        // the whole layer (a whole buffer kept before is used above).
        let key = key.filter(|_| !self.reads_footage_rows(ctx, layer));
        let (buf, files) = self.recorded(key, |r| {
            // (what expressions read while it is made, at shutter times too, goes to its files)
            let ctx = &r.with_reads(ctx);
            let buf = r.effect_source(ctx, layer)?;
            Some(r.apply_effects_timed(ctx, layer, buf, false, usize::MAX, timing.map(|t| &mut t.effects)))
        });
        let (buf, files) = self.keep(key, Arc::new(buf?), &files);
        Some((buf, key, files))
    }

    /// Whether [`Self::layer_input`] of `layer` (through its first `effects` effects) is kept in the
    /// layer cache, so asking again for an unchanged input is a lookup. `false` for inputs it
    /// renders every time: precomps (a whole nested composition), adjustment layers, layers whose
    /// effects read other times, and any input when the renderer has no cache.
    ///
    /// Callers that render an uncacheable input off the UI thread (the Puppet overlay, the Layer
    /// panel) decide by this, so it asks [`Self::whole_layer_input_key`] — the key
    /// [`Self::layer_input`] itself goes on to use — rather than deriving the answer a second
    /// time alongside it.
    pub fn layer_input_cacheable(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> bool {
        Renderer { whole_raster: true, ..*self }.whole_layer_input_key(ctx, layer, effects).is_some()
    }

    /// A layer's input at the context time: source → masks → its first `effects` effects
    /// (what Time effects read at neighbouring times), in effect space (see [`effect_bounds`]):
    /// what effect `effects` sees. Served from / stored in the layer cache under its own key,
    /// so scrubbing reuses frames rendered for earlier output frames.
    pub fn layer_input(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> Option<Arc<Buf>> {
        // The Layer panel, analysis tools and effect inputs read the whole layer, not the viewport.
        Renderer { whole_raster: true, ..*self }.whole_layer_input(ctx, layer, effects)
    }

    /// The layer cache key [`Self::whole_layer_input`] keeps its buffer under, `None` when the
    /// input is not kept and so renders every time. The one place that question is answered:
    /// [`Self::layer_input_cacheable`] asks it instead of deriving the key a second time, which
    /// had already fallen behind this one (the part-read footage filter of #3271 and the content
    /// key were added here only — today neither changes the answer, since `whole_raster` turns
    /// the footage filter off and the content key keeps every key `input_key` gives).
    fn whole_layer_input_key(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> Option<u64> {
        let key = self.cache.and_then(|_| cache::input_key(ctx, layer, self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer), effects));
        // (a footage layer read in part is never kept under a whole layer's key, #3271)
        let key = key.filter(|_| !self.reads_footage_rows(ctx, layer));
        self.content_key(ctx, layer, self.clipped_key(ctx, layer, key))
    }

    fn whole_layer_input(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> Option<Arc<Buf>> {
        let key = self.whole_layer_input_key(ctx, layer, effects);
        if let Some((b, _)) = self.cached(key) {
            return Some(b);
        }
        let (buf, files) = self.recorded(key, |r| {
            let ctx = &r.with_reads(ctx);
            let mut buf = r.effect_source(ctx, layer)?;
            let origin = ctx.effect_bounds(layer).1;
            buf.rebase(origin);
            if effects > 0 {
                buf = r.effect_space_stack(ctx, layer, buf, EffectStack { adjustment: false, limit: effects, origin }, None);
            }
            Some(buf)
        });
        Some(self.keep(key, Arc::new(buf?), &files).0)
    }
}

/// How far the enabled effects of `layer` reach around a pixel (layer pixels), `None` when one
/// doesn't declare it (`effectcraft_effects::pixel_margin`).
fn effects_margin(ctx: &EvalCtx, layer: &Layer) -> Option<f64> {
    if !layer.switches.effects {
        return Some(0.0);
    }
    let mut most: f64 = 0.0;
    for g in layer.effects().into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
        let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return None };
        let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
        most = most.max(effectcraft_effects::pixel_margin(effect, &params)?);
    }
    Some(most)
}

/// Does anything in the comp read layers' pixels where it likes: an enabled effect with a layer
/// parameter set, or an expression (`sampleImage`).
fn comp_reads_pixels(comp: &Comp) -> bool {
    fn group(g: &effectcraft_project::PropGroup, effects: bool) -> bool {
        g.children.iter().any(|c| match c {
            effectcraft_project::Node::Prop(p) => p.has_expression() || (effects && matches!(p.value, effectcraft_keyframe::Value::Layer(Some(_)))),
            effectcraft_project::Node::Group(sub) => group(sub, effects || matches!(sub.kind, effectcraft_project::GroupKind::Effect { .. })),
        })
    }
    comp.layers.iter().any(|l| group(&l.props, false))
}

/// Snap cells can be finer than 1/16 unit: preserve every coordinate bit so visible
/// clips cannot collide with another cell or the empty behind-camera raster.
pub(crate) fn raster_clip_key(key: u64, clip: kurbo::Rect) -> u64 {
    [clip.x0, clip.y0, clip.x1, clip.y1].iter().fold(cache::derive(key, 0xc11b), |key, coordinate| cache::derive(key, coordinate.to_bits()))
}
