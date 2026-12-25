//! The per-frame picture pipeline shared by every export format: render the sequence at the
//! output frame rate, fit it into the output frame (scale to fit / fill / stretch, pixel aspect),
//! apply the Export effects (image, name and timecode overlays, video limiter) and convert to the
//! encoder's input (straight sRGB RGBA8, or encoded R'G'B' floats for HDR and for SDR encoders that
//! code more than 8 bits).

use std::io::Cursor;
use std::sync::Arc;

use filmcraft_geom::Vec2;
use filmcraft_project::{ItemId, Project};
use filmcraft_render::{Image, RenderOptions, SourceProvider};
use filmcraft_time::{FrameRate, Tick};
use image::ImageDecoder;
use image::metadata::Orientation;
use rayon::prelude::*;

use crate::settings::{ExportEffects, Placement, Scaling, TextOverlay};
use crate::{
    ExportError, ExportSettings, FrameRenderer, GpuRendering, GpuRgba8Frame, GpuRgba8Render, Result, keep_idle_renderers, note_gpu_fallback, note_gpu_frame,
    take_frame_renderer,
};

/// A finished encoder input. Host pixels are straight RGBA8 or encoded HDR R'G'B' floats.
pub(crate) enum Frame {
    Pixels(Vec<u8>, Vec<f32>),
    Resident(Box<dyn GpuRgba8Frame>),
    Yuv420(crate::Yuv420Frame),
}

/// Image overlays originate outside the project and are expanded to f32 working images. This
/// admits ordinary 4K artwork while keeping both source decode and resampling bounded.
const MAX_OVERLAY_PIXELS: usize = 16 << 20;

fn bounded_overlay_dimensions(w: usize, h: usize) -> Result<()> {
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|pixels| pixels > MAX_OVERLAY_PIXELS) {
        return Err(ExportError::Unsupported("image overlay exceeds the pixel budget".into()));
    }
    Ok(())
}

/// Where the rendered picture lands in the output frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Geometry {
    pub w: u32,
    pub h: u32,
    /// Render scale (relative to the sequence frame size).
    pub render_scale: f32,
    /// Size of the picture in the output frame (None = as rendered).
    pub content: Option<(usize, usize)>,
    /// Top-left of the picture in the output frame (negative = cropped).
    pub offset: (i64, i64),
}

impl Geometry {
    pub fn new(settings: &ExportSettings, seq_w: u32, seq_h: u32, w: u32, h: u32) -> Self {
        let (sw, sh) = (seq_w.max(1) as f32, seq_h.max(1) as f32);
        if settings.frame_size.is_none() && settings.pixel_aspect.is_none() && !settings.max_render_quality {
            // the sequence size times `scale`, rendered directly (even-size crop/pad at the edge)
            return Geometry { w, h, render_scale: w as f32 / sw, content: None, offset: (0, 0) };
        }
        let par = settings.pixel_aspect.map(|(n, d)| n.max(1) as f32 / d.max(1) as f32).unwrap_or(1.0);
        let disp_w = w as f32 * par;
        let (fx, fy) = (disp_w / sw, h as f32 / sh);
        let (sx, sy) = match settings.scaling {
            Scaling::ScaleToFit => (fx.min(fy), fx.min(fy)),
            Scaling::ScaleToFill => (fx.max(fy), fx.max(fy)),
            Scaling::StretchToFill => (fx, fy),
        };
        let cw = (sw * sx / par).round().max(1.0) as usize;
        let ch = (sh * sy).round().max(1.0) as usize;
        let render_scale = if settings.max_render_quality { 1.0f32.max(sy).max(sx / par) } else { sy.max(sx / par) }.clamp(0.01, 4.0);
        Geometry { w, h, render_scale, content: Some((cw, ch)), offset: ((w as i64 - cw as i64) / 2, (h as i64 - ch as i64) / 2) }
    }

    /// Cropping and padding commute with encoding opaque pixels over black. Input
    /// and output sizes have both passed frame validation before reaching here.
    fn place_rgba8(self, mut pixels: Vec<u8>, (rw, rh): (usize, usize)) -> Option<Vec<u8>> {
        let (w, h) = (self.w as usize, self.h as usize);
        if pixels.len() != rw.checked_mul(rh)?.checked_mul(4)? {
            return None;
        }
        let (ox, oy) = self.offset;
        if (w, h) == (rw, rh) && (ox, oy) == (0, 0) {
            return Some(pixels);
        }
        let (sx, sy) = ((-ox).max(0) as usize, (-oy).max(0) as usize);
        let (dx, dy) = (ox.max(0) as usize, oy.max(0) as usize);
        let cols = rw.checked_sub(sx)?.min(w.checked_sub(dx)?);
        let rows = rh.checked_sub(sy)?.min(h.checked_sub(dy)?);
        let len = w.checked_mul(h)?.checked_mul(4)?;
        if (cols, rows) == (w, h) {
            // Moving rows towards the front cannot overwrite a future source row.
            if rw == w {
                pixels.copy_within(sy * w * 4..sy * w * 4 + len, 0);
            } else {
                for y in 0..h {
                    let start = ((sy + y) * rw + sx) * 4;
                    pixels.copy_within(start..start + w * 4, y * w * 4);
                }
            }
            pixels.truncate(len);
            return Some(pixels);
        }
        // Write each output byte once. Reuse a single row of opaque black for
        // both the letterbox bars and the sides of pillarboxed pictures.
        let mut out = Vec::new();
        out.try_reserve_exact(len).ok()?;
        let black = [0, 0, 0, 255].repeat(w);
        for y in 0..h {
            if y < dy || y >= dy + rows {
                out.extend_from_slice(&black);
            } else {
                let start = ((sy + y - dy) * rw + sx) * 4;
                out.extend_from_slice(&black[..dx * 4]);
                out.extend_from_slice(&pixels[start..start + cols * 4]);
                out.extend_from_slice(&black[(dx + cols) * 4..]);
            }
        }
        Some(out)
    }
}

/// GPU renderers shared by the export workers: a worker takes a free one for a frame and puts it
/// back (a single renderer behind a mutex made the workers queue, GPU export ~20 % slower than CPU).
struct RendererPool {
    /// Initial capacity, also the maximum number of frame tasks admitted at once.
    capacity: usize,
    /// What every renderer of the pool runs: a frame is planned for whichever one it gets.
    caps: filmcraft_render::plan::DeviceCaps,
    rgba8_placement: bool,
    yuv420: bool,
    renderers: std::sync::Mutex<Vec<Box<dyn FrameRenderer>>>,
    available: std::sync::Condvar,
    /// A renderer panicked: the pool is retired and the rest of the export renders on the CPU.
    failed: std::sync::atomic::AtomicBool,
}

impl RendererPool {
    /// `None` for an empty list (a pool nobody could take from).
    fn new(renderers: Vec<Box<dyn FrameRenderer>>) -> Option<Self> {
        let adjust_side = renderers.iter().map(|r| r.caps().adjust_side).min()?;
        Some(Self {
            capacity: renderers.len(),
            rgba8_placement: renderers.iter().all(|r| r.supports_rgba8_placement()),
            yuv420: renderers.iter().all(|r| r.supports_yuv420()),
            caps: filmcraft_render::plan::DeviceCaps { adjust_side, ..filmcraft_render::plan::DeviceCaps::NONE },
            renderers: std::sync::Mutex::new(renderers),
            available: std::sync::Condvar::new(),
            failed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Run `f` with a free renderer. Frame batches must respect `Pipeline::render_batch_limit`:
    /// a renderer can run nested Rayon work, which may steal another frame on the same thread.
    /// Admitting more frame tasks than renderers could then deadlock this condition variable
    /// against the suspended outer frame's renderer. `None` once a renderer has
    /// panicked: the panicking renderer is dropped (its state can't be trusted) and so are the
    /// others as they come back, so the caller falls back to the CPU for the rest of the export.
    fn with<R>(&self, f: impl FnOnce(&mut dyn FrameRenderer) -> R) -> Option<R> {
        use std::sync::atomic::Ordering;
        let mut free = self.renderers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut r = loop {
            if self.failed.load(Ordering::SeqCst) {
                return None;
            }
            match free.pop() {
                Some(r) => break r,
                None => free = self.available.wait(free).unwrap_or_else(std::sync::PoisonError::into_inner),
            }
        };
        drop(free);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut *r)));
        let mut free = self.renderers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if res.is_err() {
            // (the panic hook has logged the panic itself)
            self.failed.store(true, Ordering::SeqCst);
            free.clear();
            drop(free);
            drop(r);
        } else if self.failed.load(Ordering::SeqCst) {
            drop(free);
            drop(r);
        } else {
            free.push(r);
            drop(free);
        }
        // waiters re-check `failed` (or take the renderer that came back)
        self.available.notify_all();
        res.ok()
    }
}

/// The immutable part of an export: everything needed to produce one output frame.
pub(crate) struct Pipeline {
    pub project: Arc<Project>,
    /// The registered frame renderers (GPU compositors) when the setting allows and factories
    /// provide them; pooled because `frame` runs on several export threads at once.
    renderer: Option<RendererPool>,
    linked: bool,
    pub seq: ItemId,
    /// Output frame rate (frame `f` is at `rate.tick_of(f)`).
    pub rate: FrameRate,
    seq_rate: FrameRate,
    pub w: u32,
    pub h: u32,
    geom: Geometry,
    opts: RenderOptions,
    pub hdr_out: bool,
    /// Frames are encoded R'G'B' floats: HDR, and SDR for an encoder that codes more than 8 bits.
    pub float_frames: bool,
    /// Keep straight alpha in the RGBA8 output instead of flattening over black.
    alpha: bool,
    out_tf: Option<filmcraft_color::OutputTransform>,
    effects: ExportEffects,
    overlay: Option<Image>,
    start_tc: i64,
    drop_frame: bool,
    /// Free the pool's float images when the export ends: a standalone export, not one part of a
    /// batch (`ExportSettings::part_of_batch`).
    trim_pool: bool,
    /// Expected render size when opaque RGBA8 is sufficient. Any remaining crop
    /// or padding is an integer copy followed by the usual optional video limiter.
    rgba8_direct: Option<(usize, usize)>,
}

impl Drop for Pipeline {
    /// The export is over, however it ended (done, failed, cancelled, dropped half way). The float
    /// images its frames left on the `filmcraft_frame::pool` float shelf are the size of its
    /// frames, which nothing else asks for, so free them instead of holding up to 320 MiB idle. A
    /// job still rendering at that moment allocates a few images again; the pool is only a cache.
    /// Parts of a larger job (render-preview segments, proxies) keep them for the next part.
    /// The same goes for the decoded frames and decoders the sources' caches kept (up to 384 MiB
    /// per source, never trimmed once the export stops asking) and the 8/16-bit plane shelves:
    /// without this a long-lived process holds gigabytes after every export. Caches in use by
    /// another thread (a monitor) are left alone.
    fn drop(&mut self) {
        // A part of a larger job hands its working renderers to the next part (building them is
        // most of a short part's setup); a standalone export frees them with the rest.
        if let Some(pool) = self.renderer.take()
            && !self.trim_pool
            && !self.linked
            && !pool.failed.load(std::sync::atomic::Ordering::SeqCst)
        {
            keep_idle_renderers(std::mem::take(&mut *pool.renderers.lock().unwrap_or_else(std::sync::PoisonError::into_inner)));
        }
        if self.trim_pool {
            crate::release_idle_renderers();
            filmcraft_frame::pool::trim_f32();
            filmcraft_codecs::release_idle();
            filmcraft_frame::pool::trim_planes();
        }
    }
}

impl Pipeline {
    /// Bound outer frame tasks before spawning them, not inside a Rayon job. A renderer can
    /// invoke nested parallel decoding/conversion; those joins may steal another frame task.
    /// With at most one active batch and no more tasks than the initial renderer capacity,
    /// every stolen frame can acquire a renderer without waiting for an ancestor to return it.
    /// Keep the immutable capacity even after a failed renderer retires the pool.
    /// Whether [`Pipeline::frame`] returns the RGBA8 picture next to the floats: an SDR float frame
    /// with alpha keeps it for the alpha channel (HDR frames carry none).
    pub(crate) fn keeps_rgba_with_floats(&self) -> bool {
        self.float_frames && !self.hdr_out && self.alpha
    }

    pub(crate) fn render_batch_limit(&self, requested: i64) -> i64 {
        let requested = requested.max(1);
        self.renderer.as_ref().map_or(requested, |pool| requested.min(i64::try_from(pool.capacity).unwrap_or(i64::MAX)))
    }

    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, hdr_out: bool) -> Result<Self> {
        let q = project.sequence(seq).ok_or(ExportError::NoSequence)?;
        q.settings.validate().map_err(ExportError::Unsupported)?;
        settings.validate()?;
        let r = settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
        filmcraft_project::validate_frame_size(r.width, r.height).map_err(ExportError::Unsupported)?;
        let geom = Geometry::new(settings, q.settings.width, q.settings.height, r.width, r.height);
        if let Some((w, h)) = geom.content {
            let w = u32::try_from(w).map_err(|_| ExportError::Unsupported("scaled picture width is too large".into()))?;
            let h = u32::try_from(h).map_err(|_| ExportError::Unsupported("scaled picture height is too large".into()))?;
            filmcraft_project::validate_frame_size(w, h).map_err(ExportError::Unsupported)?;
        }
        let (w, h) = filmcraft_render::output_size(q, geom.render_scale);
        let w = u32::try_from(w).map_err(|_| ExportError::Unsupported("rendered picture width is too large".into()))?;
        let h = u32::try_from(h).map_err(|_| ExportError::Unsupported("rendered picture height is too large".into()))?;
        filmcraft_project::validate_frame_size(w, h).map_err(ExportError::Unsupported)?;
        let pipe = q.settings.color;
        let out_tf = hdr_out.then(|| filmcraft_color::OutputTransform::new(&pipe, pipe.working.output_space()));
        let opts = RenderOptions { scale: geom.render_scale, captions: settings.burn_captions, working_output: hdr_out, ..Default::default() };
        let effects = settings.effects.clone();
        let overlay = if effects.image_overlay.enabled && !effects.image_overlay.path.is_empty() {
            Some(load_overlay(&effects.image_overlay.path, r.width as f32 * effects.image_overlay.size_percent.clamp(0.5, 100.0) / 100.0)?)
        } else {
            None
        };
        let linked = settings.requires_linked_composition();
        let renderer = if settings.gpu_rendering == GpuRendering::Off {
            None
        } else {
            // Four renderers: as fast as one per worker (measured on 16 threads, where more only
            // contend for memory bandwidth in the read-back), with a quarter of the GPU memory.
            let count = rayon::current_num_threads().clamp(2, 4);
            let list = if linked { crate::registry::linked_renderers(count) } else { std::iter::from_fn(take_frame_renderer).take(count).collect() };
            RendererPool::new(list)
        };
        // Placement in integer pixels needs no linear-light interpolation.
        // Overlays, resampling, high bit depth and alpha still use the float path.
        let float_frames = hdr_out || settings.encodes_above_8_bit();
        let name_overlay = effects.name_overlay.enabled && !effects.name_overlay.text.trim().is_empty();
        let render_size = (w as usize, h as usize);
        let fits = geom.offset == (0, 0) && (w, h) == (r.width, r.height);
        let rgba8_direct = (!float_frames
            && !settings.keeps_alpha()
            && overlay.is_none()
            && !name_overlay
            && !effects.timecode_overlay.enabled
            && (fits || renderer.as_ref().is_some_and(|pool| pool.rgba8_placement))
            && geom.content.is_none_or(|c| c == render_size))
        .then_some(render_size);
        Ok(Pipeline {
            renderer,
            linked,
            seq_rate: q.settings.frame_rate,
            start_tc: q.start_timecode,
            drop_frame: q.settings.drop_frame,
            trim_pool: !settings.part_of_batch,
            project: project.clone(),
            seq,
            rate: r.rate,
            w: r.width,
            h: r.height,
            geom,
            opts,
            hdr_out,
            float_frames,
            alpha: settings.keeps_alpha(),
            out_tf,
            effects,
            overlay,
            rgba8_direct,
        })
    }

    /// Avoid changing encoder input format for an ineligible export. A
    /// CPU-only base stays on RGBA unless an explicitly required foreground
    /// still has to be composited. The job checks each resulting linked frame.
    pub(crate) fn supports_yuv420(&self, f: i64) -> bool {
        self.rgba8_direct == Some((self.w as usize, self.h as usize))
            && self.geom.offset == (0, 0)
            && self.w.is_multiple_of(2)
            && self.h.is_multiple_of(2)
            && !self.effects.video_limiter.enabled
            && self.renderer.as_ref().is_some_and(|pool| {
                pool.yuv420 && (!filmcraft_render::plan::is_cpu_frame(&self.project, self.seq, self.rate.tick_of(f), self.opts, pool.caps) || self.linked)
            })
    }

    pub(crate) fn try_yuv420(&self, layout: crate::Yuv420Layout, f: i64, sources: &dyn SourceProvider) -> Option<crate::Yuv420Frame> {
        let sources: &dyn SourceProvider = &filmcraft_render::ExactSources(sources);
        if !self.supports_yuv420(f) {
            return None;
        }
        let (w, h) = (self.w as usize, self.h as usize);
        let pool = self.renderer.as_ref()?;
        let t = self.rate.tick_of(f);
        let asked = web_time::Instant::now();
        let (rw, rh, planes) = pool.with(|r| {
            crate::note_lock_wait(asked.elapsed());
            r.render_yuv420(layout, &self.project, self.seq, t, self.opts, sources)
        })??;
        if (rw, rh) != (w, h) || !planes.matches(layout, w, h) {
            return None;
        }
        note_gpu_frame();
        Some(planes)
    }

    /// Output frame `f` as straight sRGB RGBA8 at the output size, or the encoded R'G'B' floats
    /// (3 per pixel) for HDR exports and SDR exports to an encoder that codes more than 8 bits. With
    /// alpha, an SDR float frame also carries the RGBA8 picture, for its alpha.
    pub fn frame(&self, f: i64, sources: &dyn SourceProvider) -> (Vec<u8>, Vec<f32>) {
        // A decoder registered with a tolerance plays the file, and never supplies a picture of
        // an export, a proxy or a render preview (#6446).
        let sources: &dyn SourceProvider = &filmcraft_render::ExactSources(sources);
        let t = self.rate.tick_of(f);
        self.pixels(t, sources, self.gpu_pool(t))
    }

    /// Recover a picture without taking a renderer from the next render batch.
    pub(crate) fn cpu_frame(&self, f: i64, sources: &dyn SourceProvider) -> (Vec<u8>, Vec<f32>) {
        let sources: &dyn SourceProvider = &filmcraft_render::ExactSources(sources);
        self.pixels(self.rate.tick_of(f), sources, None)
    }

    pub(crate) fn frame_for_encoder(&self, f: i64, sources: &dyn SourceProvider, accepts_gpu: bool) -> Frame {
        let sources: &dyn SourceProvider = &filmcraft_render::ExactSources(sources);
        let t = self.rate.tick_of(f);
        let pool = self.gpu_pool(t);
        if accepts_gpu
            && self.rgba8_direct == Some((self.w as usize, self.h as usize))
            && self.geom.offset == (0, 0)
            && !self.effects.video_limiter.enabled
            && let Some(pool) = pool
        {
            let asked = web_time::Instant::now();
            // One renderer, one lock wait: a renderer that declines the resident picture draws
            // the host picture while it is still held.
            let (frame, host) = pool
                .with(|r| {
                    crate::note_lock_wait(asked.elapsed());
                    match r.render_gpu_rgba8(&self.project, self.seq, t, self.opts, sources) {
                        Some(frame) => (Some(frame), None),
                        None => (None, r.render_rgba8(&self.project, self.seq, t, self.opts, sources)),
                    }
                })
                .unwrap_or((None, None));
            match frame {
                Some(GpuRgba8Render::Resident(frame)) if frame.dimensions() == (self.w, self.h) => return Frame::Resident(frame),
                // already rendered on the CPU while planning: use it, do not render it again
                Some(GpuRgba8Render::Host(w, h, rgba)) => {
                    if let Some(rgba) = self.direct_rgba8(Some((w, h, rgba))) {
                        return Frame::Pixels(rgba, Vec::new());
                    }
                }
                Some(GpuRgba8Render::Resident(_)) => {}
                None => {
                    if let Some(rgba) = self.direct_rgba8(host) {
                        return Frame::Pixels(rgba, Vec::new());
                    }
                    // no renderer drew it: the CPU reference does, without taking a renderer again
                    let (rgba, hdr) = self.pixels(t, sources, None);
                    return Frame::Pixels(rgba, hdr);
                }
            }
        }
        let (rgba, hdr) = self.pixels(t, sources, pool);
        Frame::Pixels(rgba, hdr)
    }

    fn gpu_pool(&self, t: Tick) -> Option<&RendererPool> {
        // The registered GPU renderer goes first; `None` (no adapter, a plan the GPU cannot
        // draw, any internal error) falls back to the CPU reference renderer below. A frame the
        // planner hands back as one CPU image anyway (an adjustment layer the GPU can't run, a
        // complex transition, HDR) does not take a pooled renderer: it would render on the CPU
        // inside the pool, as many frames at a time as there are renderers instead of one per
        // export thread.
        self.renderer.as_ref().filter(|pool| !filmcraft_render::plan::is_cpu_frame(&self.project, self.seq, t, self.opts, pool.caps))
    }

    fn pixels(&self, t: Tick, sources: &dyn SourceProvider, pool: Option<&RendererPool>) -> (Vec<u8>, Vec<f32>) {
        if self.rgba8_direct.is_some()
            && let Some(pool) = pool
        {
            // Nothing is done to this export's picture after rendering: the renderer hands over
            // the final 8-bit frame instead of a float one for the CPU to convert.
            let asked = web_time::Instant::now();
            let got = pool
                .with(|r| {
                    crate::note_lock_wait(asked.elapsed());
                    r.render_rgba8(&self.project, self.seq, t, self.opts, sources)
                })
                .flatten();
            if let Some(rgba) = self.direct_rgba8(got) {
                return (rgba, Vec::new());
            }
            // a frame the renderer did not draw (a transition, an error): the CPU reference renders it
            return self.pixels(t, sources, None);
        }
        let gpu = match pool {
            Some(pool) => {
                let asked = web_time::Instant::now();
                pool.with(|r| {
                    crate::note_lock_wait(asked.elapsed());
                    r.render(&self.project, self.seq, t, self.opts, sources)
                })
                .flatten()
            }
            None => None,
        };
        let img = match gpu {
            Some(img) => {
                note_gpu_frame();
                img
            }
            None => {
                if self.renderer.is_some() {
                    note_gpu_fallback();
                }
                filmcraft_render::render_sequence(&self.project, self.seq, t, self.opts, sources)
            }
        };
        self.finish(img, t)
    }

    /// Validate the renderer size before pixel-aligned cropping or padding.
    fn direct_rgba8(&self, got: Option<(usize, usize, Vec<u8>)>) -> Option<Vec<u8>> {
        let size = self.rgba8_direct?;
        let (_, _, pixels) = got.filter(|(gw, gh, _)| (*gw, *gh) == size)?;
        let mut rgba = self.geom.place_rgba8(pixels, size)?;
        note_gpu_frame();
        let lim = &self.effects.video_limiter;
        if lim.enabled {
            limit_rgba8(&mut rgba, lim.min_percent, lim.max_percent);
        }
        Some(rgba)
    }

    /// The rest of [`frame`](Self::frame) for a rendered picture: fitted into the output frame,
    /// overlaid and encoded.
    fn finish(&self, img: Image, t: filmcraft_time::Tick) -> (Vec<u8>, Vec<f32>) {
        let mut img = self.place(img);
        self.overlays(&mut img, t);
        let lim = &self.effects.video_limiter;
        if let Some(tf) = self.out_tf.as_ref().filter(|_| self.hdr_out) {
            let mut out = vec![0f32; img.w * img.h * 3];
            out.par_chunks_mut(img.w * 3).zip(img.px.par_chunks(img.w * 4)).for_each(|(o, s)| {
                for (o, p) in o.as_chunks_mut::<3>().0.iter_mut().zip(s.as_chunks::<4>().0) {
                    o.copy_from_slice(&tf.encode([p[0], p[1], p[2]]));
                }
            });
            if lim.enabled {
                limit_f32(&mut out, lim.min_percent, lim.max_percent);
            }
            // the float image is not needed any more: its buffer serves the next frame's layers
            filmcraft_frame::pool::recycle_f32(img.px);
            return (Vec::new(), out);
        }
        if self.float_frames {
            let mut out = srgb_floats(&img, self.alpha);
            if lim.enabled {
                limit_f32(&mut out, lim.min_percent, lim.max_percent);
            }
            let rgba = if self.alpha { img.to_rgba8() } else { Vec::new() };
            // the float image is not needed any more: its buffer serves the next frame's layers
            filmcraft_frame::pool::recycle_f32(img.px);
            return (rgba, out);
        }
        let mut rgba = if self.alpha { img.to_rgba8() } else { img.over_black_rgba8() };
        // the float image is not needed any more: its buffer serves the next frame's layers
        filmcraft_frame::pool::recycle_f32(img.px);
        if lim.enabled {
            limit_rgba8(&mut rgba, lim.min_percent, lim.max_percent);
        }
        (rgba, Vec::new())
    }

    /// Fit the rendered picture into the output frame.
    fn place(&self, img: Image) -> Image {
        let (w, h) = (self.w as usize, self.h as usize);
        let img = match self.geom.content {
            Some((cw, ch)) if (cw, ch) != (img.w, img.h) => resample(&img, cw, ch),
            _ => img,
        };
        if img.w == w && img.h == h && self.geom.offset == (0, 0) {
            return img;
        }
        let mut out = Image::new(w, h);
        let (ox, oy) = self.geom.offset;
        let x0 = ox.max(0) as usize;
        let x1 = (ox + img.w as i64).clamp(0, w as i64) as usize;
        if x1 <= x0 {
            return out;
        }
        out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            let sy = y as i64 - oy;
            if sy < 0 || sy >= img.h as i64 {
                return;
            }
            let sx0 = (x0 as i64 - ox) as usize;
            let src = &img.px[(sy as usize * img.w + sx0) * 4..(sy as usize * img.w + sx0 + (x1 - x0)) * 4];
            row[x0 * 4..x1 * 4].copy_from_slice(src);
        });
        out
    }

    fn overlays(&self, img: &mut Image, t: filmcraft_time::Tick) {
        let fx = &self.effects;
        if let Some(ov) = &self.overlay {
            let o = &fx.image_overlay;
            let (x, y) = anchor(o.placement, o.offset, img.w as f32, img.h as f32, ov.w as f32, ov.h as f32);
            composite(img, ov, x.round() as i64, y.round() as i64, o.opacity / 100.0);
        }
        if fx.name_overlay.enabled && !fx.name_overlay.text.trim().is_empty() {
            self.text(img, &fx.name_overlay, fx.name_overlay.text.trim());
        }
        if fx.timecode_overlay.enabled {
            let frame = self.seq_rate.frame_at(t) + self.start_tc;
            let tc = filmcraft_time::format_timecode_frames(frame, self.seq_rate, self.drop_frame);
            let text = if fx.timecode_overlay.text.trim().is_empty() { tc } else { format!("{} {tc}", fx.timecode_overlay.text.trim()) };
            self.text(img, &fx.timecode_overlay, &text);
        }
    }

    /// White text on a translucent black box (the Timecode / Clip Name burn-in look).
    fn text(&self, img: &mut Image, o: &TextOverlay, text: &str) {
        let px = (img.h as f32 * o.size_percent.clamp(1.0, 50.0) / 100.0).max(6.0);
        let family = filmcraft_text::fonts::DEFAULT_FAMILY;
        let st = filmcraft_text::TextStyle { family: family.into(), style: "Regular".into(), size: px, ..Default::default() };
        let l = filmcraft_text::layout(text, &st, &filmcraft_text::ParagraphStyle::default());
        let pad = px * 0.25;
        let (bw, bh) = (l.bounds[2] - l.bounds[0] + 2.0 * pad, px * 1.1 + 2.0 * pad);
        let (x, y) = anchor(o.placement, o.offset, img.w as f32, img.h as f32, bw, bh);
        let centre = Vec2::new((x + bw / 2.0) as f64, (y + bh / 2.0) as f64);
        let op = (o.opacity / 100.0).clamp(0.0, 1.0);
        if op >= 0.999 {
            filmcraft_render::graphics::burn_text(img, text, family, centre, px, 0.6);
            return;
        }
        // draw on a transparent layer, then composite it at the overlay's opacity
        let mut layer = Image::new(img.w, img.h);
        filmcraft_render::graphics::burn_text(&mut layer, text, family, centre, px, 0.6);
        composite(img, &layer, 0, 0, op);
    }
}

/// Top-left of a `bw`×`bh` box placed in a `w`×`h` frame (3 % margin) plus `offset`.
fn anchor(p: Placement, offset: (f32, f32), w: f32, h: f32, bw: f32, bh: f32) -> (f32, f32) {
    let (ax, ay) = p.anchor();
    let m = 0.03 * w.min(h);
    (m + ax * (w - 2.0 * m - bw) + offset.0, m + ay * (h - 2.0 * m - bh) + offset.1)
}

/// `src` (premultiplied) over `dst` at (`x`, `y`) with `opacity`.
fn composite(dst: &mut Image, src: &Image, x: i64, y: i64, opacity: f32) {
    let op = opacity.clamp(0.0, 1.0);
    if op <= 0.0 {
        return;
    }
    let w = dst.w;
    let xs = x.max(0)..(x + src.w as i64).min(w as i64);
    if xs.is_empty() {
        return;
    }
    dst.px.par_chunks_mut(w * 4).enumerate().for_each(|(dy, row)| {
        let sy = dy as i64 - y;
        if sy < 0 || sy >= src.h as i64 {
            return;
        }
        for dx in xs.clone() {
            let s = &src.px[(sy as usize * src.w + (dx - x) as usize) * 4..][..4];
            if s[3] <= 0.0 {
                continue;
            }
            let d = &mut row[dx as usize * 4..dx as usize * 4 + 4];
            let k = 1.0 - s[3] * op;
            for c in 0..4 {
                d[c] = s[c] * op + d[c] * k;
            }
        }
    });
}

/// Load a PNG / JPEG overlay as premultiplied linear light, `width` pixels wide.
fn load_overlay(path: &str, width: f32) -> Result<Image> {
    let bytes = filmcraft_media::reader::read_regular_file(std::path::Path::new(path)).map_err(|e| ExportError::Io(format!("image overlay {path}: {e}")))?;
    let decoded = decode_overlay(bytes).map_err(|e| ExportError::Unsupported(format!("image overlay {path}: {e}")))?;
    let rgba = decoded.into_rgba8();
    let (iw, ih) = (rgba.width() as usize, rgba.height() as usize);
    bounded_overlay_dimensions(iw, ih)?;
    let mut img = Image::new(iw, ih);
    for (o, p) in img.px.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_raw().as_chunks::<4>().0) {
        let a = p[3] as f32 / 255.0;
        for c in 0..3 {
            o[c] = filmcraft_color::srgb_to_linear(p[c] as f32 / 255.0) * a;
        }
        o[3] = a;
    }
    if !width.is_finite() || width <= 0.0 {
        return Err(ExportError::Unsupported("image overlay width is invalid".into()));
    }
    let nw = width.round().max(1.0) as usize;
    let nh = ((ih as f64 * nw as f64 / iw.max(1) as f64).round() as usize).max(1);
    bounded_overlay_dimensions(nw, nh)?;
    Ok(if (nw, nh) == (iw, ih) { img } else { resample(&img, nw, nh) })
}

/// Decode an overlay file and turn it upright by its EXIF Orientation, as a still is when it is
/// imported. One decoder reads the orientation and the pixels, so the file is opened once. A
/// missing or unreadable orientation means no transform: a damaged tag never fails an export.
fn decode_overlay(bytes: Vec<u8>) -> image::ImageResult<image::DynamicImage> {
    let mut limits = overlay_limits();
    let mut reader = image::ImageReader::new(Cursor::new(bytes));
    reader.limits(limits.clone());
    let mut decoder = reader.with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // `ImageReader::decode` charges the decoded picture to the allocation limit; a decoder taken
    // from the reader does not, so charge it here.
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let mut decoded = image::DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    Ok(decoded)
}

/// What reading an overlay file may cost: the side lengths and the allocation the pixel budget
/// allows.
fn overlay_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some((MAX_OVERLAY_PIXELS * 4) as u64);
    limits
}

/// Separable resample of a premultiplied image with a triangle filter widened by the reduction
/// factor (area-correct when downscaling, bilinear when enlarging).
pub(crate) fn resample(src: &Image, nw: usize, nh: usize) -> Image {
    // Width first holds an `nw` x `src.h` intermediate, height first a `src.w` x `nh` one. Opposing
    // thin shapes (1 x 16384 to 16384 x 1) make the first 16384 x 16384: when it is large and the
    // other order is smaller, take that one (the result is the same filter either way).
    let (wide, tall) = (nw.saturating_mul(src.h), src.w.saturating_mul(nh));
    if wide > MAX_RESAMPLE_INTERMEDIATE_PIXELS && tall < wide {
        let tmp = resample_axis(src, nh, false);
        return resample_axis(&tmp, nw, true);
    }
    let tmp = resample_axis(src, nw, true);
    resample_axis(&tmp, nh, false)
}

/// Pixels of intermediate image a resample may use before it tries the other axis order first
/// (16 Mi pixels, 256 MiB of float RGBA; HD to UHD is 4 Mi).
const MAX_RESAMPLE_INTERMEDIATE_PIXELS: usize = 16 << 20;

fn weights(n_src: usize, n_dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = n_src as f32 / n_dst as f32;
    let support = scale.max(1.0);
    (0..n_dst)
        .map(|i| {
            let c = (i as f32 + 0.5) * scale - 0.5;
            let lo = ((c - support).ceil() as i64).max(0) as usize;
            let hi = ((c + support).floor() as i64).min(n_src as i64 - 1).max(lo as i64) as usize;
            let mut ws: Vec<f32> = (lo..=hi).map(|j| (1.0 - (j as f32 - c).abs() / support).max(0.0)).collect();
            let sum: f32 = ws.iter().sum();
            if sum > 0.0 {
                ws.iter_mut().for_each(|w| *w /= sum);
            } else {
                ws.iter_mut().for_each(|w| *w = 0.0);
                if let Some(w) = ws.first_mut() {
                    *w = 1.0;
                }
            }
            (lo, ws)
        })
        .collect()
}

fn resample_axis(src: &Image, n: usize, horizontal: bool) -> Image {
    let (w, h) = if horizontal { (n, src.h) } else { (src.w, n) };
    if (horizontal && n == src.w) || (!horizontal && n == src.h) {
        return src.clone();
    }
    let ws = weights(if horizontal { src.w } else { src.h }, n);
    let mut out = Image::new(w, h);
    out.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let (lo, k) = if horizontal { &ws[x] } else { &ws[y] };
            let mut acc = [0f32; 4];
            for (j, wt) in k.iter().enumerate() {
                let (sx, sy) = if horizontal { (lo + j, y) } else { (x, lo + j) };
                let p = &src.px[(sy * src.w + sx) * 4..][..4];
                for c in 0..4 {
                    acc[c] += p[c] * wt;
                }
            }
            row[x * 4..x * 4 + 4].copy_from_slice(&acc);
        }
    });
    out
}

/// The float counterpart of [`Image::over_black_rgba8`], or with `straight` of [`Image::to_rgba8`]:
/// sRGB-encoded R'G'B' (3 per pixel, 0..1) of a premultiplied linear image. NaN counts as 0.
pub(crate) fn srgb_floats(img: &Image, straight: bool) -> Vec<f32> {
    if img.w == 0 || img.h == 0 {
        return Vec::new();
    }
    let encode = |v: f32| if v > 0.0 { filmcraft_color::linear_to_srgb(v.min(1.0)) } else { 0.0 };
    let mut out = vec![0f32; img.w * img.h * 3];
    out.par_chunks_mut(img.w * 3).zip(img.px.par_chunks(img.w * 4)).for_each(|(o, s)| {
        for (o, p) in o.as_chunks_mut::<3>().0.iter_mut().zip(s.as_chunks::<4>().0) {
            let k = match straight {
                false => 1.0,
                true if p[3] > 0.0 => 1.0 / p[3].min(1.0),
                true => 0.0,
            };
            *o = [encode(p[0] * k), encode(p[1] * k), encode(p[2] * k)];
        }
    });
    out
}

/// Keep BT.709 luma of display-encoded RGBA8 inside [min, max] percent: above the ceiling the
/// pixel is scaled down, below the floor it is lifted (hue kept), then channels are clipped.
pub fn limit_rgba8(rgba: &mut [u8], min_percent: f32, max_percent: f32) {
    let (lo, hi) = (min_percent.clamp(0.0, 100.0) / 100.0, max_percent.clamp(0.0, 100.0) / 100.0);
    rgba.par_chunks_mut(4 * 1024).for_each(|chunk| {
        for p in chunk.as_chunks_mut::<4>().0 {
            let mut c = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0];
            limit_px(&mut c, lo, hi);
            for i in 0..3 {
                p[i] = (c[i] * 255.0).floor().clamp(0.0, 255.0) as u8;
            }
        }
    });
}

fn limit_f32(rgb: &mut [f32], min_percent: f32, max_percent: f32) {
    let (lo, hi) = (min_percent.clamp(0.0, 100.0) / 100.0, max_percent.clamp(0.0, 100.0) / 100.0);
    rgb.par_chunks_mut(3 * 1024).for_each(|chunk| {
        for p in chunk.as_chunks_mut::<3>().0 {
            let mut c = [p[0], p[1], p[2]];
            limit_px(&mut c, lo, hi);
            p.copy_from_slice(&c);
        }
    });
}

fn limit_px(c: &mut [f32; 3], lo: f32, hi: f32) {
    let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    if y > hi && y > 0.0 {
        let k = hi / y;
        c.iter_mut().for_each(|v| *v *= k);
    } else if y < lo {
        let d = lo - y;
        c.iter_mut().for_each(|v| *v += d);
    }
    c.iter_mut().for_each(|v| *v = v.clamp(0.0, hi.max(lo)));
}

#[cfg(test)]
mod overlay_budget_tests {
    use image::ImageEncoder;

    use super::*;

    #[test]
    fn overlay_pixel_budget_is_checked_without_overflow() {
        assert!(bounded_overlay_dimensions(4096, 4096).is_ok());
        assert!(bounded_overlay_dimensions(4097, 4096).is_err());
        assert!(bounded_overlay_dimensions(usize::MAX, 2).is_err());
    }

    #[test]
    fn overlay_stored_sideways_is_drawn_upright() {
        let dir = std::env::temp_dir().join(format!("fc-export-overlay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let load = |name: &str, exif: Option<Vec<u8>>, width: f32| {
            let path = dir.join(name);
            std::fs::write(&path, wide_png(exif)).unwrap();
            load_overlay(&path.to_string_lossy(), width).unwrap()
        };
        let stored = load("stored.png", None, 3.0);
        // Orientation 6: the stored picture is the upright one turned a quarter turn, so its
        // bottom-left pixel is the upright picture's top-left.
        let upright = load("sideways.png", Some(orientation_exif(6)), 2.0);

        assert_eq!((stored.w, stored.h), (3, 2));
        assert_eq!((upright.w, upright.h), (stored.h, stored.w));
        assert_eq!(upright.px[..4], stored.px[stored.w * 4..stored.w * 4 + 4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jpeg_overlay_stored_sideways_is_drawn_upright() {
        // Stored 16 x 8, dark left half and bright right half, one 8 x 8 block each.
        let pixels: Vec<u8> = (0..8).flat_map(|_| (0..16).map(|x| if x < 8 { 20 } else { 230 })).collect();
        let jpeg = |exif: Option<Vec<u8>>| {
            let mut out = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new(&mut out);
            if let Some(exif) = exif {
                enc.set_exif_metadata(exif).unwrap();
            }
            enc.write_image(&pixels, 16, 8, image::ExtendedColorType::L8).unwrap();
            out
        };
        let dir = std::env::temp_dir().join(format!("fc-export-overlay-jpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let load = |name: &str, bytes: Vec<u8>, width: f32| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            load_overlay(&path.to_string_lossy(), width).unwrap()
        };
        let stored = load("stored.jpg", jpeg(None), 16.0);
        // Orientation 6: the stored left edge is the upright picture's top edge.
        let upright = load("sideways.jpg", jpeg(Some(orientation_exif(6))), 8.0);

        assert_eq!((upright.w, upright.h), (stored.h, stored.w));
        let (top, bottom) = (upright.px[0], upright.px[(upright.h - 1) * upright.w * 4]);
        assert!(top < bottom, "the dark stored left half is on top: {top} < {bottom}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_decode_keeps_its_side_and_allocation_limits() {
        let grey = |w: u32, h: u32| {
            let mut out = Vec::new();
            let mut enc = image::codecs::png::PngEncoder::new(&mut out);
            enc.set_exif_metadata(orientation_exif(6)).unwrap();
            enc.write_image(&vec![0; w as usize * h as usize], w, h, image::ExtendedColorType::L8).unwrap();
            out
        };
        let limits = overlay_limits();
        let widest = limits.max_image_width.unwrap();
        // The widest strip decodes, and is turned; one pixel wider is refused.
        let turned = decode_overlay(grey(widest, 1)).unwrap();
        assert_eq!((turned.width(), turned.height()), (1, widest));
        assert!(decode_overlay(grey(widest + 1, 1)).is_err());
        // Inside the side limits, a picture one row past the allocation limit is refused before
        // its pixels are decoded.
        let rows = (limits.max_alloc.unwrap() / u64::from(widest)) as u32;
        assert!(rows < limits.max_image_height.unwrap());
        assert!(decode_overlay(grey(widest, rows + 1)).is_err());
    }

    #[test]
    fn either_axis_order_gives_the_same_picture() {
        let mut src = Image::new(8, 3);
        for (i, v) in src.px.iter_mut().enumerate() {
            *v = ((i * 37) % 11) as f32 / 11.0;
        }
        let a = resample_axis(&resample_axis(&src, 5, true), 7, false);
        let b = resample_axis(&resample_axis(&src, 7, false), 5, true);
        assert!(a.px.iter().zip(&b.px).all(|(x, y)| (x - y).abs() < 1e-5));
    }

    #[test]
    fn opposing_thin_shapes_do_not_build_a_huge_intermediate() {
        // width first would be 6000 x 6000 pixels (576 MiB); height first is 1 x 1
        let mut src = Image::new(1, 6000);
        src.px.iter_mut().for_each(|v| *v = 0.5);
        let out = resample(&src, 6000, 1);
        assert_eq!((out.w, out.h), (6000, 1));
        assert!(out.px.iter().all(|v| (v - 0.5).abs() < 1e-4));
    }
    /// A 3 x 2 PNG whose six pixels all differ, carrying `exif` in an eXIf chunk.
    fn wide_png(exif: Option<Vec<u8>>) -> Vec<u8> {
        let pixels: Vec<u8> = (0..6u8).flat_map(|i| [40 * i, 255 - 40 * i, 90]).collect();
        let mut out = Vec::new();
        let mut enc = image::codecs::png::PngEncoder::new(&mut out);
        if let Some(exif) = exif {
            enc.set_exif_metadata(exif).unwrap();
        }
        enc.write_image(&pixels, 3, 2, image::ExtendedColorType::Rgb8).unwrap();
        out
    }

    /// A little-endian EXIF block (TIFF header, one IFD) holding only Orientation `o`
    /// (tag 0x0112, SHORT, count 1).
    fn orientation_exif(o: u16) -> Vec<u8> {
        let mut out = b"II*\0".to_vec();
        out.extend(8u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(0x0112u16.to_le_bytes());
        out.extend(3u16.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(o.to_le_bytes());
        out.extend([0, 0]);
        out.extend(0u32.to_le_bytes());
        out
    }
}
