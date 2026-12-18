#[cfg(test)]
use super::Ordering;
use super::encoders::{aac_factory, apv_factory, dnx_factory, h264_factory, mjpeg_factory, prores_factory, uncompressed_factory};
use super::format::{ExportSettings, Format, Yuv420Layout};
#[cfg(test)]
use super::stats::{GPU_FALLBACKS, GPU_FRAMES};
use super::{FrameRate, ItemId, Mutex, OnceLock, PoisonError, Project, Result, RwLock, SampleEntry, SourceProvider, Tick};

/// A packet produced by a video encoder.
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub key: bool,
    /// Duration in encoder timescale units.
    pub duration: u32,
    /// pts − dts in encoder timescale units.
    pub composition_offset: i32,
}

/// Input picture for encoders: straight sRGB RGBA8 (encoders convert to their own YUV), or the
/// encoded R'G'B' (3 floats per pixel, 0..1) in `hdr`: PQ/HLG BT.2020 for HDR exports, the sRGB curve
/// and BT.709 for SDR exports to an encoder that codes more than 8 bits. `rgba` is then empty, or
/// with alpha the whole RGBA8 picture, for its alpha.
pub struct EncoderFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
    pub hdr: Option<&'a [f32]>,
    pub index: u64,
}

/// Owned output of a renderer. The export can queue a mapped NV12 buffer
/// across threads without importing a graphics API or copying the picture.
/// The last user releases storage on success, cancellation or a pending batch.
pub enum Yuv420Frame {
    /// Packed Y, U and V planes.
    I420(Vec<u8>),
    /// Returned only after successful processing by the external compositor.
    LinkedI420(Vec<u8>),
    /// Platform-owned input. The encoder also checks the concrete type and allocation dimensions.
    DeviceNv12 { linked: bool, width: usize, height: usize, image: Box<dyn std::any::Any + Send + Sync> },
    /// Y followed by interleaved CbCr, including the final padding of each row.
    Nv12 { stride: usize, bytes: Box<dyn AsRef<[u8]> + Send + Sync> },
    /// Mapped NV12 from a completed external composition, including a device handoff fallback.
    LinkedNv12 { stride: usize, bytes: Box<dyn AsRef<[u8]> + Send + Sync> },
}

impl Yuv420Frame {
    pub fn i420(&self, w: usize, h: usize) -> Option<(&[u8], &[u8], &[u8])> {
        let (Self::I420(bytes) | Self::LinkedI420(bytes)) = self else { return None };
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            return None;
        }
        let size = w.checked_mul(h)?;
        if bytes.len() != size.checked_add(size / 2)? {
            return None;
        }
        let (y, c) = bytes.split_at(size);
        let (u, v) = c.split_at(size / 4);
        Some((y, u, v))
    }
    pub(crate) fn linked(&self) -> bool {
        matches!(self, Self::LinkedI420(_) | Self::LinkedNv12 { .. } | Self::DeviceNv12 { linked: true, .. })
    }

    /// Both NV12 planes use the same stride. Bound padded frames by the RGBA8
    /// budget used for scheduling, even when a renderer supplies bad metadata.
    pub fn nv12(&self, w: usize, h: usize) -> Option<craft_video::h264::Nv12Frame<'_>> {
        let (Self::Nv12 { stride, bytes } | Self::LinkedNv12 { stride, bytes }) = self else { return None };
        let row = *stride;
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || row < w {
            return None;
        }
        let y_size = row.checked_mul(h)?;
        let data = bytes.as_ref().as_ref();
        if data.len() != y_size.checked_add(y_size / 2)? || data.len() > w.checked_mul(h)?.checked_mul(4)? {
            return None;
        }
        let (y, uv) = data.split_at(y_size);
        Some(craft_video::h264::Nv12Frame { y, uv, y_stride: row, uv_stride: row })
    }

    pub(crate) fn matches(&self, layout: Yuv420Layout, w: usize, h: usize) -> bool {
        match (layout, self) {
            (Yuv420Layout::I420, _) => self.i420(w, h).is_some(),
            (Yuv420Layout::Nv12, Self::DeviceNv12 { width, height, .. }) => {
                w != 0 && h != 0 && w.is_multiple_of(2) && h.is_multiple_of(2) && (*width, *height) == (w, h)
            }
            (Yuv420Layout::Nv12, _) => self.nv12(w, h).is_some(),
        }
    }
}

/// Per-picture work an encoder hands to the export's render threads, see
/// [`VideoEncoder::prepare_ahead`].
pub type PrepareAhead = std::sync::Arc<dyn Fn(&EncoderFrame) + Send + Sync>;

/// An owned GPU export picture with the same opaque sRGB RGBA8 pixels as the host route.
/// The renderer must leave it unchanged after returning it, including while rendering later frames.
pub trait GpuRgba8Frame: Send {
    fn dimensions(&self) -> (u32, u32);
    fn encoder_input(&self) -> &dyn std::any::Any;
    /// Read the same resolved pixels if the encoder cannot consume this GPU resource.
    fn read_rgba8(&self) -> Option<Vec<u8>>;
}

/// What [`FrameRenderer::render_gpu_rgba8`] returns for one frame.
pub enum GpuRgba8Render {
    /// The finished picture on the rendering device.
    Resident(Box<dyn GpuRgba8Frame>),
    /// The renderer already had this frame as one CPU image: opaque sRGB RGBA8 as
    /// `(width, height, pixels)`, the bytes [`FrameRenderer::render_rgba8`] would return. The export
    /// uses them instead of rendering the frame again.
    Host(usize, usize, Vec<u8>),
}

pub trait VideoEncoder: Send {
    /// MP4/MOV sample entry (codec config) — may only be complete after the first frame.
    fn sample_entry(&self) -> SampleEntry;
    /// Whether [`sample_entry`](Self::sample_entry) can describe the stream yet. An export may
    /// open the container's video track before this is true (a hardware encoder can hold its
    /// first packet until flush); it replaces the track's sample entry after flushing when it
    /// was not. A Matroska header cannot be replaced, so a Matroska export flushes a short export
    /// first and otherwise fails. Encoders that learn their codec headers from the first encoded
    /// packet override it.
    fn sample_entry_ready(&self) -> bool {
        true
    }
    fn timescale(&self) -> u32;
    fn encode(&mut self, frame: &EncoderFrame) -> Result<Vec<EncodedPacket>>;

    /// Also accepts 8-bit limited-range BT.709 4:2:0 at
    /// output resolution. Regular RGBA remains available on a per-frame miss.
    fn accepts_yuv420(&self, _layout: Yuv420Layout) -> bool {
        false
    }

    /// The matching encode operation. Only called for encoders opting in above.
    fn encode_yuv420(&mut self, _index: u64, _frame: &Yuv420Frame) -> Result<Vec<EncodedPacket>> {
        Err(crate::ExportError::Unsupported("encoder does not take 4:2:0".into()))
    }

    fn accepts_gpu_rgba8(&self) -> bool {
        false
    }
    /// `None` declines this resource before submitting the picture, so it can be read back and
    /// passed through `encode`. Once submitted, errors are returned without retrying the picture.
    fn encode_gpu_rgba8(&mut self, _frame: &dyn std::any::Any, _index: u64) -> Option<Result<Vec<EncodedPacket>>> {
        None
    }
    fn flush(&mut self) -> Result<Vec<EncodedPacket>>;
    /// Media start offset for an edit list (B-frame delay), in the encoder timescale.
    fn media_start(&self) -> Option<i64> {
        None
    }
    /// First-pass statistics of a two-pass encode (H.264).
    fn pass_stats(&self) -> Option<craft_video::h264::PassStats> {
        None
    }
    /// Work on a rendered picture that needs nothing of the encoder's state (H.264: the colour
    /// conversion), for the render threads to do while earlier pictures are being encoded.
    /// [`VideoEncoder::encode`] picks the result up by [`EncoderFrame::index`] and does the work
    /// itself for a picture that has none; the encoded bytes are the same either way.
    fn prepare_ahead(&self) -> Option<PrepareAhead> {
        None
    }
    /// The hardware encoder doing the work ("NVENC", "VideoToolbox"), `None` for FilmCraft's own
    /// software encoders: what the export's [`crate::Report::encoder`] names.
    fn hardware(&self) -> Option<&'static str> {
        None
    }
    /// A stable identifier of the encoder for [`crate::Report::encoder_id`]: "software",
    /// "nvenc", "videotoolbox", "media_foundation". Machine-readable where
    /// [`VideoEncoder::hardware`] is the display name, so a consumer can compare it without
    /// matching text. A hardware encoder that overrides `hardware` must override this too,
    /// or its export is reported as software.
    fn id(&self) -> &'static str {
        "software"
    }
}

/// Audio encoder (AAC) plugged in by codec crates; PCM is built in.
pub trait AudioEncoder: Send {
    fn sample_entry(&self) -> SampleEntry;
    fn encode(&mut self, planar: &[Vec<f32>]) -> Result<Vec<Vec<u8>>>;
    fn flush(&mut self) -> Result<Vec<Vec<u8>>>;
    /// Encoder delay (priming) in samples.
    fn priming(&self) -> u32;
    /// Samples per access unit (1024 for AAC).
    fn frame_size(&self) -> u32;
    /// [`AudioEncoder::flush`] with each access unit's duration, for codecs whose last unit is
    /// shorter than [`AudioEncoder::frame_size`] (FLAC); by default every unit is a full frame.
    fn flush_timed(&mut self) -> Result<Vec<(Vec<u8>, u32)>> {
        let n = self.frame_size();
        Ok(self.flush()?.into_iter().map(|au| (au, n)).collect())
    }
    /// The sample entry once everything is encoded, when it differs from the first one (the FLAC
    /// STREAMINFO learns its frame sizes and MD5 at the end).
    fn final_sample_entry(&self) -> Option<SampleEntry> {
        None
    }
}

pub type EncoderFactory = fn(format: Format, width: u32, height: u32, rate: FrameRate, settings: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>>;

pub type AudioEncoderFactory = fn(format: Format, sample_rate: u32, channels: u32, settings: &ExportSettings) -> Option<Result<Box<dyn AudioEncoder>>>;

pub(crate) fn video_factories() -> &'static RwLock<Vec<EncoderFactory>> {
    static F: OnceLock<RwLock<Vec<EncoderFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(vec![h264_factory, prores_factory, dnx_factory, apv_factory, mjpeg_factory, uncompressed_factory]))
}

pub(crate) fn audio_factories() -> &'static RwLock<Vec<AudioEncoderFactory>> {
    static F: OnceLock<RwLock<Vec<AudioEncoderFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(vec![aac_factory]))
}

/// Register a video encoder factory (tried before the built-in ones and those registered earlier).
/// Registering the same factory twice is harmless.
pub fn register_encoder(f: EncoderFactory) {
    let mut g = video_factories().write().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|x| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, f);
    }
}

/// Whether `f` is among the registered video encoder factories (startup diagnostics, tests).
pub fn encoder_registered(f: EncoderFactory) -> bool {
    video_factories().read().unwrap_or_else(PoisonError::into_inner).iter().any(|x| std::ptr::fn_addr_eq(*x, f))
}

/// Renders one export frame on something other than the CPU reference renderer — today the GPU
/// compositor (`filmcraft-gpu`), registered by the app or CLI at startup. `render` returns the
/// frame exactly as [`filmcraft_render::render_sequence`] would (same size, premultiplied
/// linear-light RGBA), or `None` to let the CPU render this frame (no adapter, a plan the GPU
/// cannot draw, any internal error): the CPU renderer is the reference and the fallback.
pub trait FrameRenderer: Send {
    fn render(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<filmcraft_render::Image>;

    /// What the renderer's device runs. The export plans with it before taking a renderer
    /// ([`filmcraft_render::plan::is_cpu_frame`]), so a frame the device can't composite renders
    /// on the export's own thread instead of on the CPU inside the renderer.
    fn caps(&self) -> filmcraft_render::plan::DeviceCaps;

    /// Can an encoder request packed I420 and NV12 from this renderer?
    fn supports_yuv420(&self) -> bool {
        false
    }

    /// Optional opaque SDR picture in the requested layout (BT.709, limited range).
    /// Declining a frame uses the CPU reference without a second GPU draw.
    fn render_yuv420(
        &mut self,
        _layout: Yuv420Layout,
        _project: &Project,
        _seq: ItemId,
        _t: Tick,
        _opts: filmcraft_render::RenderOptions,
        _sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Yuv420Frame)> {
        None
    }

    /// Can the export also ask for RGBA8 when it will crop or pad the picture?
    /// The renderer must return the full render size, including any pixels outside
    /// the export rectangle. Existing renderers keep their float placement path.
    fn supports_rgba8_placement(&self) -> bool {
        false
    }

    /// The frame as [`render`](Self::render) followed by
    /// [`over_black_rgba8`](filmcraft_render::Image::over_black_rgba8) would give it: opaque 8-bit
    /// sRGB RGBA at the render size, `(width, height, pixels)`. The export asks for this instead
    /// for opaque SDR without resampling or overlays. Cropping or padding also
    /// requires the renderer to opt in to RGBA8 placement.
    /// `None` to let the CPU render this frame.
    fn render_rgba8(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.render(project, seq, t, opts, sources).map(|img| {
            let rgba = img.over_black_rgba8();
            let (w, h) = (img.w, img.h);
            filmcraft_frame::pool::recycle_f32(img.px);
            (w, h, rgba)
        })
    }

    /// Return the finished RGBA8 picture on the rendering device when this renderer supports
    /// passing it to a hardware encoder. A frame the renderer had to render on the CPU anyway comes
    /// back as [`GpuRgba8Render::Host`]. `None` keeps the standard export rendering route, and only
    /// then may the export render the frame again.
    fn render_gpu_rgba8(
        &mut self,
        _project: &Project,
        _seq: ItemId,
        _t: Tick,
        _opts: filmcraft_render::RenderOptions,
        _sources: &dyn SourceProvider,
    ) -> Option<GpuRgba8Render> {
        None
    }
}

/// Allocate a whole group at once so concurrent export pipelines never
/// share a cancellation boundary. These renderers do not enter the idle pool.
type LinkedPoolFactory = fn(usize) -> Vec<Box<dyn FrameRenderer>>;
static LINKED_POOL: OnceLock<LinkedPoolFactory> = OnceLock::new();

pub fn register_linked_renderer_pool(factory: LinkedPoolFactory) {
    let _ = LINKED_POOL.set(factory);
}

/// A required Program foreground cannot use the ordinary source renderer as a fallback.
pub(crate) fn linked_renderers(count: usize) -> Vec<Box<dyn FrameRenderer>> {
    LINKED_POOL.get().map_or_else(Vec::new, |create| create(count))
}

/// Builds the frame renderer for one export, or `None` when this host cannot (no adapter).
pub type FrameRendererFactory = fn() -> Option<Box<dyn FrameRenderer>>;

fn frame_renderer_factories() -> &'static RwLock<Vec<FrameRendererFactory>> {
    static F: OnceLock<RwLock<Vec<FrameRendererFactory>>> = OnceLock::new();
    F.get_or_init(|| RwLock::new(Vec::new()))
}

/// Register a frame-renderer factory (tried before those registered earlier). Registering the
/// same factory twice is harmless.
pub fn register_frame_renderer(f: FrameRendererFactory) {
    let mut g = frame_renderer_factories().write().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|x| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, f);
        // renderers built by the factories before this one are not what a new export would get
        release_idle_renderers();
    }
}

/// Whether `f` is among the registered frame-renderer factories (startup diagnostics, tests).
pub fn frame_renderer_registered(f: FrameRendererFactory) -> bool {
    frame_renderer_factories().read().unwrap_or_else(PoisonError::into_inner).iter().any(|x| std::ptr::fn_addr_eq(*x, f))
}

/// Clear the registered frame-renderer factories. Test-only: registration is a process-wide
/// startup step and tests that register their own must not see each other's.
#[cfg(test)]
pub(crate) fn reset_frame_renderers_for_tests() {
    frame_renderer_factories().write().unwrap_or_else(PoisonError::into_inner).clear();
    release_idle_renderers();
    GPU_FRAMES.store(0, Ordering::Relaxed);
    GPU_FALLBACKS.store(0, Ordering::Relaxed);
}

/// Pick the first registered factory that can build a renderer for this host.
pub(crate) fn build_frame_renderer() -> Option<Box<dyn FrameRenderer>> {
    let g = frame_renderer_factories().read().unwrap_or_else(PoisonError::into_inner);
    g.iter().filter_map(|f| f()).next()
}

/// The most renderers kept between exports: one export's pool.
const MAX_IDLE_RENDERERS: usize = 4;

/// Frame renderers of finished exports that are parts of a larger job, kept for the next part.
/// Building one (a GPU device, its pipelines and shaders) costs far more than a short part
/// renders: a preview segment of a cut-heavy timeline spent most of its setup on it.
fn idle_renderers() -> &'static Mutex<Vec<Box<dyn FrameRenderer>>> {
    static I: OnceLock<Mutex<Vec<Box<dyn FrameRenderer>>>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(Vec::new()))
}

/// A renderer for an export: one kept from an earlier part of the same job, else a new one.
pub(crate) fn take_frame_renderer() -> Option<Box<dyn FrameRenderer>> {
    let kept = idle_renderers().lock().unwrap_or_else(PoisonError::into_inner).pop();
    kept.or_else(build_frame_renderer)
}

/// Keep `renderers` (a finished part's, all working) for the next part, up to one pool's worth.
pub(crate) fn keep_idle_renderers(renderers: Vec<Box<dyn FrameRenderer>>) {
    let mut idle = idle_renderers().lock().unwrap_or_else(PoisonError::into_inner);
    for r in renderers {
        if idle.len() >= MAX_IDLE_RENDERERS {
            break;
        }
        idle.push(r);
    }
}

/// Free the renderers kept between exports (their GPU devices and memory). A standalone export
/// does this when it ends, and so does a job of several parts (render previews, proxies)
/// through the engine's job wrapper; registering a frame renderer factory does it too.
pub fn release_idle_renderers() {
    let idle = std::mem::take(&mut *idle_renderers().lock().unwrap_or_else(PoisonError::into_inner));
    drop(idle);
}

/// How many renderers are kept between exports (tests).
pub fn idle_renderer_count() -> usize {
    idle_renderers().lock().unwrap_or_else(PoisonError::into_inner).len()
}

pub fn register_audio_encoder(f: AudioEncoderFactory) {
    audio_factories().write().unwrap_or_else(PoisonError::into_inner).insert(0, f);
}

type FormatProbe = (Format, fn() -> bool);

fn format_probes() -> &'static RwLock<Vec<FormatProbe>> {
    static P: OnceLock<RwLock<Vec<FormatProbe>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(Vec::new()))
}

/// Say how to find out whether the encoder of a format without a built-in one ([`Format::has_builtin_encoder`])
/// works on this machine: `probe` runs when [`available`] asks (it should cache its answer).
/// Registering the same probe twice is harmless.
pub fn register_format_probe(format: Format, probe: fn() -> bool) {
    let mut g = format_probes().write().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|(f, p)| *f == format && std::ptr::fn_addr_eq(*p, probe)) {
        g.push((format, probe));
    }
}

fn background_thread_hook() -> &'static RwLock<Option<fn()>> {
    static H: OnceLock<RwLock<Option<fn()>>> = OnceLock::new();
    H.get_or_init(|| RwLock::new(None))
}

/// Say what to run on each thread of a background job's pool as it starts ([`crate::on_own_threads`]):
/// the platform layer lowers the thread's scheduling priority, so the monitors and the UI come
/// first while an export runs. A second registration replaces the first.
pub fn register_background_thread_start(f: fn()) {
    *background_thread_hook().write().unwrap_or_else(PoisonError::into_inner) = Some(f);
}

/// Run the registered background-thread hook, if any, on the calling thread.
pub(crate) fn background_thread_start() {
    let hook = *background_thread_hook().read().unwrap_or_else(PoisonError::into_inner);
    if let Some(f) = hook {
        f();
    }
}

fn hdr_probes() -> &'static RwLock<Vec<FormatProbe>> {
    static P: OnceLock<RwLock<Vec<FormatProbe>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(Vec::new()))
}

/// Say how to find out whether the registered encoder of `format` can write HDR (PQ / HLG) on this
/// machine: `probe` runs when [`hdr_available`] asks (it should cache its answer). Only H.265 needs
/// one: its encoders are hardware-only and not all of them take 10-bit pictures, so an HDR sequence
/// exports as tone-mapped SDR unless a probe says otherwise. Registering the same probe twice is harmless.
pub fn register_hdr_probe(format: Format, probe: fn() -> bool) {
    let mut g = hdr_probes().write().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|(f, p)| *f == format && std::ptr::fn_addr_eq(*p, probe)) {
        g.push((format, probe));
    }
}

/// Whether a registered probe says the encoder of `format` writes HDR here (false without one).
pub fn hdr_available(format: Format) -> bool {
    // the probes run outside the lock: one may take a while
    let probes: Vec<fn() -> bool> = hdr_probes().read().unwrap_or_else(PoisonError::into_inner).iter().filter(|(f, _)| *f == format).map(|(_, p)| *p).collect();
    probes.into_iter().any(|p| p())
}

fn cqp_probes() -> &'static RwLock<Vec<FormatProbe>> {
    static P: OnceLock<RwLock<Vec<FormatProbe>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(Vec::new()))
}

/// Register a probe indicating whether the encoder of `format` supports CQP (constant quantizer) mode.
pub fn register_cqp_probe(format: Format, probe: fn() -> bool) {
    let mut g = cqp_probes().write().unwrap_or_else(PoisonError::into_inner);
    if !g.iter().any(|(f, p)| *f == format && std::ptr::fn_addr_eq(*p, probe)) {
        g.push((format, probe));
    }
}

/// Whether a registered probe says the encoder of `format` supports CQP mode on this machine.
pub fn cqp_available(format: Format) -> bool {
    let probes: Vec<fn() -> bool> = cqp_probes().read().unwrap_or_else(PoisonError::into_inner).iter().filter(|(f, _)| *f == format).map(|(_, p)| *p).collect();
    probes.into_iter().any(|p| p())
}

/// Whether a format can currently be exported: it has a built-in encoder, or a registered probe
/// says its encoder works here.
pub fn available(format: Format) -> bool {
    if !Format::ALL.contains(&format) {
        return false;
    }
    format.has_builtin_encoder() || format_probes().read().unwrap_or_else(PoisonError::into_inner).iter().any(|(f, probe)| *f == format && probe())
}
