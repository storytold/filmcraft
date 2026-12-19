//! Off-screen GPU export renderer: composite a frame with the same
//! [`filmcraft_render::plan::plan_frame`] + [`GpuCompositor`] path the monitors use, then read
//! the **linear float accumulator** back (not the sRGB display texture), so the result matches
//! `filmcraft_render::render_sequence`'s premultiplied linear-light RGBA and the export pipeline's
//! placement, overlays and video limiter see exactly what the CPU renderer would have produced.
//!
//! Renderers share one off-screen wgpu device (no window), created by the first and kept for the
//! process, so an export can run several (one per export worker; each has its own compositor and
//! textures) without opening a device each. With no adapter (headless
//! machine, unsupported GPU) [`ExportRenderer::new`] returns `None` and the export falls back to
//! the CPU renderer; a `FramePlan::Image` plan (HDR / wide gamut / anything the plan sends to the
//! CPU) is returned unchanged — it already is the CPU image.

mod yuv420;
pub use yuv420::{Nv12Handoff, Nv12Pass};

use crate::GpuCompositor;
use filmcraft_project::{ItemId, Project};
use filmcraft_render::plan::{DeviceCaps, FramePlan, plan_frame};
use filmcraft_render::{Image, RenderOptions, SourceProvider};
use filmcraft_time::Tick;

/// Where export rendering spends its time (process-wide totals for live diagnostics and benchmarks).
pub mod timing {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static UNAVAILABLE: AtomicU64 = AtomicU64::new(0);

    pub(super) fn unavailable() {
        UNAVAILABLE.fetch_add(1, Ordering::Relaxed);
    }

    static ADAPTER_NS: AtomicU64 = AtomicU64::new(0);
    static VULKAN_DEVICES: AtomicU64 = AtomicU64::new(0);
    static DX12_DEVICES: AtomicU64 = AtomicU64::new(0);
    static DEVICE_INIT_NS: AtomicU64 = AtomicU64::new(0);
    static PROGRAM_BUILD_NS: AtomicU64 = AtomicU64::new(0);
    static PROGRAM_BUILDS: AtomicU64 = AtomicU64::new(0);
    static RENDERERS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn initialized(backend: wgpu::Backend, selection: Duration, device: Duration, programs: Duration) {
        if backend == wgpu::Backend::Vulkan {
            VULKAN_DEVICES.fetch_add(1, Ordering::Relaxed);
        } else if backend == wgpu::Backend::Dx12 {
            DX12_DEVICES.fetch_add(1, Ordering::Relaxed);
        }
        // Selection is included in device initialization.
        add(&ADAPTER_NS, selection);
        add(&DEVICE_INIT_NS, device);
        add(&PROGRAM_BUILD_NS, programs);
        PROGRAM_BUILDS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn renderer() {
        RENDERERS.fetch_add(1, Ordering::Relaxed);
    }

    static SUBMIT_NS: AtomicU64 = AtomicU64::new(0);
    static MAP_WAIT_NS: AtomicU64 = AtomicU64::new(0);
    static CONVERT_NS: AtomicU64 = AtomicU64::new(0);
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static COMBINED_DRAWS: AtomicU64 = AtomicU64::new(0);

    /// Layer draws recorded into the export output encoder. A later handoff
    /// can still fail, so this counts recorded work rather than encoded frames.
    pub(crate) fn combined_draw() {
        COMBINED_DRAWS.fetch_add(1, Ordering::Relaxed);
    }

    static PLANE_UPLOADS: AtomicU64 = AtomicU64::new(0);
    static UPLOADED_BYTES: AtomicU64 = AtomicU64::new(0);
    static UPLOAD_HITS: AtomicU64 = AtomicU64::new(0);
    static RESIDENT_LAYERS: AtomicU64 = AtomicU64::new(0);
    static CPU_TRANSITIONS: AtomicU64 = AtomicU64::new(0);
    static GPU_TRANSITIONS: AtomicU64 = AtomicU64::new(0);
    static CPU_ADJUSTMENTS: AtomicU64 = AtomicU64::new(0);
    static GPU_ADJUSTMENTS: AtomicU64 = AtomicU64::new(0);
    static READBACKS: AtomicU64 = AtomicU64::new(0);
    static READBACK_BYTES: AtomicU64 = AtomicU64::new(0);
    static LINK_STARTS: AtomicU64 = AtomicU64::new(0);
    static LINK_START_NS: AtomicU64 = AtomicU64::new(0);
    pub fn linked_start(elapsed: Duration) {
        LINK_STARTS.fetch_add(1, Ordering::Relaxed);
        add(&LINK_START_NS, elapsed);
    }
    static LINK_IPC: AtomicU64 = AtomicU64::new(0);
    static LINK_HOST_UPLOAD: AtomicU64 = AtomicU64::new(0);
    static LINK_SOURCE_READ: AtomicU64 = AtomicU64::new(0);
    static LINK_SOURCE_UPLOAD: AtomicU64 = AtomicU64::new(0);
    static LINK_GPU: AtomicU64 = AtomicU64::new(0);
    static LINK_CPU: AtomicU64 = AtomicU64::new(0);
    static LINK_HITS: AtomicU64 = AtomicU64::new(0);

    /// Successful transfers of one finished foreground, separate from the
    /// compositor's own uploads and the logical buffer spans.
    pub fn linked_image(ipc: u64, host_upload: u64, source_read: u64, source_upload: u64, gpu: u64, cpu: u64, hits: u64) {
        LINK_IPC.fetch_add(ipc, Ordering::Relaxed);
        LINK_HOST_UPLOAD.fetch_add(host_upload, Ordering::Relaxed);
        LINK_SOURCE_READ.fetch_add(source_read, Ordering::Relaxed);
        LINK_SOURCE_UPLOAD.fetch_add(source_upload, Ordering::Relaxed);
        LINK_GPU.fetch_add(gpu, Ordering::Relaxed);
        LINK_CPU.fetch_add(cpu, Ordering::Relaxed);
        LINK_HITS.fetch_add(hits, Ordering::Relaxed);
    }
    static FOREGROUND_FRAMES: AtomicU64 = AtomicU64::new(0);
    static FOREGROUND_BYTES: AtomicU64 = AtomicU64::new(0);
    static FOREGROUND_BATCHES: AtomicU64 = AtomicU64::new(0);
    pub(crate) fn foreground(bytes: u64, batched: bool) {
        if batched {
            FOREGROUND_BATCHES.fetch_add(1, Ordering::Relaxed);
        }
        FOREGROUND_FRAMES.fetch_add(1, Ordering::Relaxed);
        FOREGROUND_BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
    static LINKED: AtomicU64 = AtomicU64::new(0);
    static LINKED_BYTES: AtomicU64 = AtomicU64::new(0);
    static LINKED_NS: AtomicU64 = AtomicU64::new(0);
    pub(crate) fn video_roundtrip(bytes: u64) {
        LINKED_BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
    pub(super) fn linked(elapsed: Duration) {
        LINKED.fetch_add(1, Ordering::Relaxed);
        add(&LINKED_NS, elapsed);
    }
    static YUV_BINDING_BUILDS: AtomicU64 = AtomicU64::new(0);
    static YUV_BINDING_REUSES: AtomicU64 = AtomicU64::new(0);
    static YUV_MAP_POLLS: AtomicU64 = AtomicU64::new(0);
    static YUV_MAP_READY: AtomicU64 = AtomicU64::new(0);
    static NV12_MAPPED_FRAMES: AtomicU64 = AtomicU64::new(0);
    static NV12_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);
    static NV12_FRAMES: AtomicU64 = AtomicU64::new(0);
    static NV12_BYTES: AtomicU64 = AtomicU64::new(0);
    static NV12_PADDING: AtomicU64 = AtomicU64::new(0);
    static NV12_MISSES: AtomicU64 = AtomicU64::new(0);
    static I420_FRAMES: AtomicU64 = AtomicU64::new(0);
    static I420_BYTES: AtomicU64 = AtomicU64::new(0);
    static I420_PADDING: AtomicU64 = AtomicU64::new(0);
    static I420_MISSES: AtomicU64 = AtomicU64::new(0);
    static READBACK_PADDING_BYTES: AtomicU64 = AtomicU64::new(0);
    static CPU_PLAN_FRAMES: AtomicU64 = AtomicU64::new(0);
    static COMPOSITION_FRAMES: AtomicU64 = AtomicU64::new(0);
    static COMPOSITION_UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
    static COMPOSITION_FALLBACKS: AtomicU64 = AtomicU64::new(0);

    // Sample the worker-local compositor on either side of rendering. Preview work
    // uses separate instances and must never appear in export totals.
    pub(crate) fn render(c: &mut crate::GpuCompositor, render: impl FnOnce(&mut crate::GpuCompositor)) {
        let plane_uploads = c.plane_uploads;
        let composition = (c.composition_frames, c.composition_upload_bytes, c.composition_fallbacks);
        let uploaded_bytes = c.uploaded_bytes;
        let upload_hits = c.upload_hits;
        let resident_layers = c.resident_layers;
        let cpu_transitions = c.cpu_transitions;
        let gpu_transitions = c.gpu_transitions;
        let cpu_adjustments = c.cpu_adjustments;
        let gpu_adjustments = c.gpu_adjustments;
        render(c);
        COMPOSITION_FRAMES.fetch_add(c.composition_frames.saturating_sub(composition.0), Ordering::Relaxed);
        COMPOSITION_UPLOAD_BYTES.fetch_add(c.composition_upload_bytes.saturating_sub(composition.1), Ordering::Relaxed);
        COMPOSITION_FALLBACKS.fetch_add(c.composition_fallbacks.saturating_sub(composition.2), Ordering::Relaxed);
        PLANE_UPLOADS.fetch_add(c.plane_uploads.saturating_sub(plane_uploads), Ordering::Relaxed);
        UPLOADED_BYTES.fetch_add(c.uploaded_bytes.saturating_sub(uploaded_bytes), Ordering::Relaxed);
        UPLOAD_HITS.fetch_add(c.upload_hits.saturating_sub(upload_hits), Ordering::Relaxed);
        RESIDENT_LAYERS.fetch_add(c.resident_layers.saturating_sub(resident_layers), Ordering::Relaxed);
        CPU_TRANSITIONS.fetch_add(c.cpu_transitions.saturating_sub(cpu_transitions), Ordering::Relaxed);
        GPU_TRANSITIONS.fetch_add(c.gpu_transitions.saturating_sub(gpu_transitions), Ordering::Relaxed);
        CPU_ADJUSTMENTS.fetch_add(c.cpu_adjustments.saturating_sub(cpu_adjustments), Ordering::Relaxed);
        GPU_ADJUSTMENTS.fetch_add(c.gpu_adjustments.saturating_sub(gpu_adjustments), Ordering::Relaxed);
    }

    pub(crate) fn readback(w: u32, h: u32, bpp: u64, pitch: usize) {
        let row = u64::from(w) * bpp;
        READBACK_BYTES.fetch_add(row * u64::from(h), Ordering::Relaxed);
        READBACK_PADDING_BYTES.fetch_add((pitch as u64).saturating_sub(row) * u64::from(h), Ordering::Relaxed);
        READBACKS.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn yuv420_readback(format: craft_gpu_yuv::Format, bytes: u64, padding: u64) {
        READBACKS.fetch_add(1, Ordering::Relaxed);
        READBACK_BYTES.fetch_add(bytes, Ordering::Relaxed);
        READBACK_PADDING_BYTES.fetch_add(padding, Ordering::Relaxed);
        let (frames, payload, extra) = match format {
            craft_gpu_yuv::Format::I420 => (&I420_FRAMES, &I420_BYTES, &I420_PADDING),
            craft_gpu_yuv::Format::Nv12 => (&NV12_FRAMES, &NV12_BYTES, &NV12_PADDING),
            craft_gpu_yuv::Format::P010 => return,
        };
        frames.fetch_add(1, Ordering::Relaxed);
        payload.fetch_add(bytes, Ordering::Relaxed);
        extra.fetch_add(padding, Ordering::Relaxed);
    }

    /// One pair per recorded resolve and conversion, including declined device imports.
    pub(super) fn yuv420_bindings(reused: bool) {
        let counter = if reused { &YUV_BINDING_REUSES } else { &YUV_BINDING_BUILDS };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn yuv420_map(polled: bool) {
        let counter = if polled { &YUV_MAP_POLLS } else { &YUV_MAP_READY };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn nv12_mapped(bytes: u64) {
        NV12_MAPPED_FRAMES.fetch_add(1, Ordering::Relaxed);
        NV12_MAPPED_BYTES.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn yuv420_miss(format: craft_gpu_yuv::Format) {
        let misses = match format {
            craft_gpu_yuv::Format::I420 => &I420_MISSES,
            craft_gpu_yuv::Format::Nv12 => &NV12_MISSES,
            craft_gpu_yuv::Format::P010 => return,
        };
        misses.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn cpu_plan() {
        CPU_PLAN_FRAMES.fetch_add(1, Ordering::Relaxed);
    }

    const COUNTERS: &[(&str, &AtomicU64)] = &[
        ("adapterSelectionNs", &ADAPTER_NS),
        ("vulkanDevices", &VULKAN_DEVICES),
        ("dx12Devices", &DX12_DEVICES),
        ("deviceInitNs", &DEVICE_INIT_NS),
        ("programBuildNs", &PROGRAM_BUILD_NS),
        ("programBuilds", &PROGRAM_BUILDS),
        ("renderers", &RENDERERS),
        ("planeUploads", &PLANE_UPLOADS),
        ("compositionGpuFrames", &COMPOSITION_FRAMES),
        ("compositionSourceUploadBytes", &COMPOSITION_UPLOAD_BYTES),
        ("compositionCpuFallbacks", &COMPOSITION_FALLBACKS),
        ("uploadedBytes", &UPLOADED_BYTES),
        ("reusedUploads", &UPLOAD_HITS),
        ("residentNv12Layers", &RESIDENT_LAYERS),
        ("combinedExportDraws", &COMBINED_DRAWS),
        ("cpuTransitions", &CPU_TRANSITIONS),
        ("gpuTransitions", &GPU_TRANSITIONS),
        ("cpuAdjustments", &CPU_ADJUSTMENTS),
        ("gpuAdjustments", &GPU_ADJUSTMENTS),
        ("readbacks", &READBACKS),
        ("readbackBytes", &READBACK_BYTES),
        ("readbackPaddingBytes", &READBACK_PADDING_BYTES),
        ("linkedWorkerStarts", &LINK_STARTS),
        ("linkedWorkerStartNs", &LINK_START_NS),
        ("linkedFrames", &LINKED),
        ("linkedForegroundFrames", &FOREGROUND_FRAMES),
        ("linkedForegroundBatches", &FOREGROUND_BATCHES),
        ("linkedForegroundBytes", &FOREGROUND_BYTES),
        ("linkedBytesPerDirection", &LINKED_BYTES),
        ("linkedNs", &LINKED_NS),
        ("linkedIpcImageBytes", &LINK_IPC),
        ("linkedHostUploadBytes", &LINK_HOST_UPLOAD),
        ("linkedSourceReadbackBytes", &LINK_SOURCE_READ),
        ("linkedSourceUploadBytes", &LINK_SOURCE_UPLOAD),
        ("linkedSourceGpuFrames", &LINK_GPU),
        ("linkedSourceCpuFrames", &LINK_CPU),
        ("linkedImageCacheHits", &LINK_HITS),
        ("yuv420BindingBuilds", &YUV_BINDING_BUILDS),
        ("yuv420BindingReuses", &YUV_BINDING_REUSES),
        ("yuv420MapPolls", &YUV_MAP_POLLS),
        ("yuv420MapsReady", &YUV_MAP_READY),
        ("nv12MappedFrames", &NV12_MAPPED_FRAMES),
        ("nv12MappedBytes", &NV12_MAPPED_BYTES),
        ("nv12Readbacks", &NV12_FRAMES),
        ("nv12ReadbackBytes", &NV12_BYTES),
        ("nv12PaddingBytes", &NV12_PADDING),
        ("nv12Misses", &NV12_MISSES),
        ("i420Readbacks", &I420_FRAMES),
        ("i420ReadbackBytes", &I420_BYTES),
        ("i420PaddingBytes", &I420_PADDING),
        ("i420Misses", &I420_MISSES),
        ("cpuPlanFrames", &CPU_PLAN_FRAMES),
        ("rendererUnavailable", &UNAVAILABLE),
        ("submitNs", &SUBMIT_NS),
        ("mapWaitNs", &MAP_WAIT_NS),
        ("convertNs", &CONVERT_NS),
        ("frames", &FRAMES),
    ];

    /// Cumulative pixel transfers, recorded work and host timings. Live reads
    /// are approximate across workers and never wait for the GPU.
    /// `yuv420BindingBuilds` and `yuv420BindingReuses` count pairs of resolve
    /// and conversion bindings per draw, even when an encoder declines it.
    /// `yuv420MapPolls` counts host readback waits attempted on the device.
    /// `yuv420MapsReady` counts completed maps that needed no further poll.
    /// Resident handoffs use neither map path.
    pub fn counters() -> Vec<(&'static str, u64)> {
        let mut out = COUNTERS.iter().map(|&(name, c)| (name, c.load(Ordering::Relaxed))).collect();
        crate::timestamps::counters(&mut out);
        out
    }

    /// Totals since the last [`reset`].
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GpuTimings {
        /// Recording and submitting the frame's commands.
        pub submit: Duration,
        /// Waiting for the GPU and the staging buffer's mapping.
        pub map_wait: Duration,
        /// Half float → f32 conversion of the read-back pixels.
        pub convert: Duration,
        /// Frames composited by the GPU.
        pub frames: u64,
    }

    fn add(counter: &AtomicU64, d: Duration) {
        counter.fetch_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    pub(crate) fn add_submit(d: Duration) {
        add(&SUBMIT_NS, d);
    }

    pub(crate) fn add_map_wait(d: Duration) {
        add(&MAP_WAIT_NS, d);
    }

    pub(crate) fn add_convert(d: Duration) {
        add(&CONVERT_NS, d);
    }

    pub(crate) fn add_frame() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get() -> GpuTimings {
        let d = |c: &AtomicU64| Duration::from_nanos(c.load(Ordering::Relaxed));
        GpuTimings { submit: d(&SUBMIT_NS), map_wait: d(&MAP_WAIT_NS), convert: d(&CONVERT_NS), frames: FRAMES.load(Ordering::Relaxed) }
    }

    pub fn reset() {
        for &(_, c) in COUNTERS {
            c.store(0, Ordering::Relaxed);
        }
    }
}

/// Set once the shared export device reported an uncaptured error (validation, out of memory)
/// or was lost: every export renders on the CPU from then on. The device is shared by every
/// renderer and lives in a `OnceLock`, so it is not recreated in this process.
static DEVICE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Retire the shared export device, logging the first reason only.
fn mark_device_failed(why: &str) {
    if !DEVICE_FAILED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        log::error!("GPU export disabled for this session ({why}); exports render on the CPU");
    }
}

fn device_failed() -> bool {
    DEVICE_FAILED.load(std::sync::atomic::Ordering::SeqCst)
}

/// What [`ExportRenderer::render_gpu_rgba8`] hands back for one frame.
pub enum ExportPicture {
    /// The finished picture as its own RGBA8 texture on the export device.
    Resident { device: wgpu::Device, queue: wgpu::Queue, texture: wgpu::Texture },
    /// A frame the planner rendered on the CPU as one image, already as opaque 8-bit sRGB RGBA
    /// (`width`, `height`, pixels), so the caller does not render it a second time.
    Host(usize, usize, Vec<u8>),
}

/// Offscreen compositor on the monitor's device. Its own targets and caches
/// are independent, but decoder textures are valid without another upload.
pub struct WindowExport {
    adapter: Option<wgpu::Adapter>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    backend: wgpu::Backend,
    decoder: std::sync::Arc<std::sync::atomic::AtomicBool>,
    broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    programs: std::sync::OnceLock<crate::CompositorPrograms>,
}

impl WindowExport {
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        backend: wgpu::Backend,
        decoder: std::sync::Arc<std::sync::atomic::AtomicBool>,
        broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self { adapter: None, device, queue, backend, decoder, broken, programs: Default::default() }
    }

    /// The window adapter that created the supplied device and queue.
    pub fn with_adapter(mut self, adapter: &wgpu::Adapter) -> Self {
        self.adapter = Some(adapter.clone());
        self
    }

    pub fn renderer(&self) -> Option<ExportRenderer> {
        if self.broken.load(std::sync::atomic::Ordering::Acquire) || device_failed() {
            return None;
        }
        let programs = self.programs.get_or_init(|| {
            let started = std::time::Instant::now();
            let mut programs = crate::CompositorPrograms::new(&self.device, &self.queue);
            programs.adapter = self.adapter.clone();
            timing::initialized(self.backend, std::time::Duration::ZERO, std::time::Duration::ZERO, started.elapsed());
            programs
        });
        let mut renderer = ExportRenderer::from_shared(None, programs.clone(), Some(self.decoder.clone()), false)?;
        renderer.window_error = Some(self.broken.clone());
        (!renderer.failed()).then_some(renderer)
    }
}

/// Replace the linear accumulator with an externally composited frame.
type LinearFilter = Box<dyn FnMut(&mut GpuCompositor, &FramePlan, Tick) -> Result<(), String> + Send>;
pub struct ExportRenderer {
    filter: Option<LinearFilter>,
    window_error: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    _instance: Option<wgpu::Instance>,
    device: wgpu::Device,
    decoder: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    queue: wgpu::Queue,
    shared_with_encoder: bool,
    compositor: GpuCompositor,
    yuv420: Option<yuv420::Target>,
    nv12_pool: std::sync::Arc<std::sync::Mutex<yuv420::Pool>>,
}

impl ExportRenderer {
    /// Apply a linked foreground before the final transfer function and plane conversion.
    pub fn set_linear_filter(&mut self, filter: impl FnMut(&mut GpuCompositor, &FramePlan, Tick) -> Result<(), String> + Send + 'static) {
        self.filter = Some(Box::new(filter));
    }
    /// The off-screen device, or `None` when this host has no usable adapter or this build no
    /// wgpu backend. The device is shared by the whole process and opened by whichever
    /// constructor runs first: a process that hands frames to a hardware encoder must call
    /// [`new_with_shared_device`](Self::new_with_shared_device) before any `new()`, or the
    /// device is opened without that interoperability and stays so.
    pub fn new() -> Option<Self> {
        Self::open(|_, _| None, false)
    }

    /// The headless host may enable platform interop on the first shared
    /// device. An unsupported extension leaves normal adapter selection intact.
    pub fn with_device_opener(open: impl FnOnce(&wgpu::Adapter, &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)>) -> Option<Self> {
        Self::open(open, false)
    }

    /// Offer an opener that enables the RGBA8 texture handoff to an encoder.
    /// A failed attempt falls back to the same adapter with host pixels.
    pub fn new_with_shared_device(open: fn(&wgpu::Adapter, &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)>) -> Option<Self> {
        Self::open(open, true)
    }

    fn open(open: impl FnOnce(&wgpu::Adapter, &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)>, encoder: bool) -> Option<Self> {
        let renderer = Self::try_new(open, encoder);
        if renderer.is_none() {
            timing::unavailable();
        }
        renderer
    }

    fn try_new(open: impl FnOnce(&wgpu::Adapter, &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)>, encoder: bool) -> Option<Self> {
        // Keep the first device and its actual encoder capability together. A decoder
        // opener alone does not establish that the encoder accepts RGBA8 textures.
        static SHARED: std::sync::OnceLock<Option<(wgpu::Instance, crate::CompositorPrograms, bool, bool)>> = std::sync::OnceLock::new();
        let (instance, programs, shared_with_encoder, offered) = SHARED
            .get_or_init(|| {
                let start = std::time::Instant::now();
                // A library consumer may still build without any native backend.
                if wgpu::Instance::enabled_backend_features().is_empty() {
                    log::warn!("GPU export unavailable: no wgpu backend compiled");
                    return None;
                }
                // The GPU the app's window asks for: the high-performance one (`WGPU_POWER_PREF`
                // overrides it, as for the window). With no preference the first adapter listed
                // can be an integrated GPU whose read-back memory is uncached.
                let power_preference = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance);
                let (instance, adapter) = crate::adapter::export_adapter(power_preference)?;
                let info = adapter.get_info();
                let selection = start.elapsed();
                log::info!("export rendering on {} ({:?})", info.name, info.backend);
                let mut required_features = crate::optional_features(&adapter);
                #[cfg(windows)]
                if std::env::var_os("FILMCRAFT_MF_DX12").as_deref() == Some(std::ffi::OsStr::new("1")) && adapter.get_info().backend == wgpu::Backend::Dx12 {
                    required_features |= adapter.features() & wgpu::Features::TEXTURE_FORMAT_NV12;
                }
                if crate::timestamps::enabled() {
                    required_features |= adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
                }
                let desc = wgpu::DeviceDescriptor { required_features, ..Default::default() };
                let (device, queue, shared_with_encoder) = match open(&adapter, &desc) {
                    Some((device, queue)) => (device, queue, encoder),
                    None => {
                        let (device, queue) = pollster::block_on(adapter.request_device(&desc)).ok()?;
                        (device, queue, false)
                    }
                };
                // wgpu's default handler panics on a validation or out-of-memory error; log it and
                // send the remaining frames to the CPU instead.
                device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| mark_device_failed(&format!("GPU error: {e}"))));
                device.set_device_lost_callback(|reason, msg| mark_device_failed(&format!("GPU device lost ({reason:?}): {msg}")));
                let device_time = start.elapsed();
                let build = std::time::Instant::now();
                let mut programs = crate::CompositorPrograms::new(&device, &queue);
                programs.adapter = Some(adapter);
                timing::initialized(info.backend, selection, device_time, build.elapsed());
                Some((instance, programs, shared_with_encoder, encoder))
            })
            .as_ref()?
            .clone();
        if encoder && !offered {
            log::warn!("the export device was opened before the encoder's opener was offered, so frames go to the encoder through host memory");
        }
        if device_failed() {
            return None;
        }
        Self::from_shared(Some(instance), programs, None, shared_with_encoder)
    }

    fn from_shared(
        instance: Option<wgpu::Instance>,
        programs: crate::CompositorPrograms,
        decoder: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        shared_with_encoder: bool,
    ) -> Option<Self> {
        let device = programs.device.clone();
        let queue = programs.queue.clone();
        let mut compositor = GpuCompositor::from_programs(programs);
        timing::renderer();
        compositor.layer_clock = crate::timestamps::Clock::new(&device, &queue);
        Some(Self {
            filter: None,
            window_error: None,
            _instance: instance,
            device,
            queue,
            shared_with_encoder,
            compositor,
            decoder,
            yuv420: None,
            nv12_pool: Default::default(),
        })
    }

    /// Attach the headless decoder to the shared export device. A desktop
    /// process reserves its registration for the window's separate device.
    pub fn attach_decoder(&mut self, install: impl FnOnce(&wgpu::Device, &wgpu::Queue) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
        self.decoder = install(&self.device, &self.queue);
    }

    /// What this renderer's device runs: frames are planned with it, here and by the export
    /// before it takes this renderer.
    pub fn caps(&self) -> DeviceCaps {
        let resident_nv12 = self.decoder.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
        DeviceCaps { resident_nv12, ..self.compositor.caps() }
    }

    fn failed(&self) -> bool {
        self.compositor.composition_failed || device_failed() || self.window_error.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    }

    /// One frame as `render_sequence` would return it (premultiplied linear-light RGBA at the
    /// render size), or `None` when this frame must go to the CPU renderer.
    pub fn render(&mut self, project: &Project, seq: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Option<Image> {
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        match &plan {
            // Already the CPU image: return it unchanged instead of rendering it twice.
            FramePlan::Image(img) => {
                timing::cpu_plan();
                Some(img.clone())
            }
            FramePlan::Layers { .. } | FramePlan::Composite { .. } => {
                if self.failed() {
                    return None;
                }
                // Already on the export worker. Let upload check residency before converting any planes.
                self.release_yuv_bindings();
                let (w, h, px) = self.compositor.render_export_prepared(&plan, None)?;
                // an error reported while this frame was drawn leaves its pixels untrusted
                if self.failed() {
                    return None;
                }
                timing::add_frame();
                Some(Image { w: w as usize, h: h as usize, px })
            }
        }
    }

    /// One frame as `render(..)` followed by `Image::over_black_rgba8` would make it (opaque
    /// 8-bit sRGB RGBA at the render size), for an export that needs nothing else done to the
    /// picture: composited and encoded on the GPU, without the float frame. `None` when this
    /// frame must go to the CPU renderer.
    pub fn render_rgba8(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        match &plan {
            // Already the CPU image: encode it here.
            FramePlan::Image(img) => {
                timing::cpu_plan();
                Some((img.w, img.h, img.over_black_rgba8()))
            }
            FramePlan::Layers { .. } | FramePlan::Composite { .. } => {
                if self.failed() {
                    return None;
                }
                // Already on the export worker. Let upload check residency before converting any planes.
                self.release_yuv_bindings();
                let (w, h, px) = self.compositor.render_export_rgba8_prepared(&plan, None)?;
                if self.failed() {
                    return None;
                }
                timing::add_frame();
                Some((w as usize, h as usize, px))
            }
        }
    }

    /// Resolve an eligible SDR frame into its own RGBA8 texture without mapping it to the CPU.
    /// The resolve is submitted before returning. Later work on `queue` can consume the texture
    /// in submission order, even while the renderer starts the next frame. A frame the planner
    /// already rendered on the CPU (a plan that fell back to one image) comes back as that
    /// picture's host pixels, the same bytes [`render_rgba8`](Self::render_rgba8) gives, so the
    /// frame is not rendered twice.
    pub fn render_gpu_rgba8(&mut self, project: &Project, seq: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Option<ExportPicture> {
        if !self.shared_with_encoder || self.failed() || self.has_linear_filter() {
            return None;
        }
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        if let FramePlan::Image(img) = &plan {
            timing::cpu_plan();
            return Some(ExportPicture::Host(img.w, img.h, img.over_black_rgba8()));
        }
        self.release_yuv_bindings();
        let texture = self.compositor.render_export_rgba8_texture(&plan, None)?;
        if self.failed() {
            return None;
        }
        timing::add_frame();
        Some(ExportPicture::Resident { device: self.device.clone(), queue: self.queue.clone(), texture })
    }

    /// Read the earlier resolve, if the selected encoder declines the resident texture.
    pub fn read_rgba8_texture(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Option<Vec<u8>> {
        let (w, h, pitch, rgba) = crate::read_rgba8_texture(device, queue, texture, timing::add_map_wait)?;
        timing::readback(w, h, 4, pitch as usize);
        Some(rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{f16_to_f32, f32_to_f16, prepare, prepare_with};
    use filmcraft_export::FrameRenderer;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
    use filmcraft_render::SourceMap;
    use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};
    use std::sync::Arc;

    const EPS: f32 = 1e-4;

    /// A solid colour generator at 320×180 on V1 (V2 empty) plus a tone generator (mirrors the
    /// export tests' fixture-free project helper).
    fn project(transform: bool) -> (Arc<Project>, ItemId, SourceMap) {
        let mut p = Project::new("x");
        let g = GeneratorSource::new(
            Generator::ColorMatte { color: [0.2, 0.5, 0.9, 1.0] },
            320,
            180,
            filmcraft_time::FrameRate::FPS_24,
            Tick(2 * TICKS_PER_SECOND),
        );
        let tone = GeneratorSource::new(Generator::Tone { hz: 440.0, db: -6.0 }, 320, 180, filmcraft_time::FrameRate::FPS_24, Tick(2 * TICKS_PER_SECOND));
        let add = |p: &mut Project, g: &GeneratorSource| {
            let info = g.info().clone();
            p.add_item(
                &info.name.clone(),
                Label::Iris,
                ItemKind::Media(Box::new(MediaClip {
                    media: MediaRef::Generator(g.generator.clone()),
                    info,
                    interpret: Default::default(),
                    mark_in: None,
                    mark_out: None,
                    markers: vec![],
                    offline: false,
                    proxy: None,
                    proxy_made_from: None,
                    identity: None,
                    last_read: None,
                })),
                None,
            )
        };
        let red = add(&mut p, &g);
        let t = add(&mut p, &tone);
        let seq =
            p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: filmcraft_time::FrameRate::FPS_24, ..Default::default() }, 2, 1, None);
        let r = filmcraft_time::FrameRate::FPS_24;
        let v = p.make_track_item(red, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        let a = p.make_track_item(t, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(24)), r).unwrap();
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
        if transform {
            // Motion + opacity as fixed effects (the way the golden transform scene does it).
            if let Some(clip) = p.sequence_mut(seq).unwrap().video_tracks[0].items.last_mut() {
                let m = clip.effect_mut("motion").unwrap();
                if let Some(pm) = m.param_mut("scale") {
                    pm.value = filmcraft_project::ParamValue::Float(45.0);
                }
                if let Some(pm) = m.param_mut("rotation") {
                    pm.value = filmcraft_project::ParamValue::Float(20.0);
                }
                if let Some(pm) = m.param_mut("position") {
                    pm.value = filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(215.0, 70.0));
                }
                if let Some(o) = clip.effect_mut("opacity")
                    && let Some(pm) = o.param_mut("opacity")
                {
                    pm.value = filmcraft_project::ParamValue::Float(70.0);
                }
            }
        }
        p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(a);
        let mut m = SourceMap::default();
        m.0.insert(red, Arc::new(g));
        m.0.insert(t, Arc::new(tone));
        (Arc::new(p), seq, m)
    }

    /// GPU parity: p99 of the per-pixel max RGB difference (over black, 8-bit) ≤ 6 and mean < 1.5
    /// — the same criterion the golden GPU-vs-CPU parity tests use.
    fn assert_parity(cpu: &Image, gpu: &Image, what: &str) {
        assert_eq!((cpu.w, cpu.h), (gpu.w, gpu.h), "{what}: size mismatch");
        let to8 = |img: &Image| -> Vec<u8> { img.over_black_rgba8() };
        let (a, b) = (to8(cpu), to8(gpu));
        let mut d: Vec<u32> = a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .map(|(x, y)| (0..3).map(|k| (x[k] as u32).abs_diff(y[k] as u32)).max().unwrap_or(0))
            .collect();
        d.sort_unstable();
        let p99 = d[d.len() * 99 / 100];
        let mean = d.iter().sum::<u32>() as f64 / d.len() as f64;
        eprintln!("{what}: GPU vs CPU over-black p99 {p99}, mean {mean:.3}");
        assert!(p99 <= 6 && mean < 1.5, "{what}: GPU parity p99 {p99}, mean {mean:.3}");
    }

    #[test]
    fn i420_matches_software_conversion_and_reads_only_planes() {
        let Some(mut r) = ExportRenderer::new() else {
            assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required I420 test could not initialize the export renderer");
            eprintln!("SKIPPED (GPU I420): no adapter");
            return;
        };
        // Same target with different content, then a size change. Rotated
        // transparency exercises chroma taps straddling a black edge.
        for (transform, scale) in [(false, 1.0), (true, 1.0), (true, 0.5)] {
            let (p, seq, m) = project(transform);
            let opts = RenderOptions { scale, ..Default::default() };
            let (w, h, rgba) = r.render_rgba8(&p, seq, Tick::ZERO, opts, &m).expect("opaque reference");
            let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
            filmcraft_export::rgba_to_yuv420_8(&rgba, w, h, &mut y, &mut u, &mut v);
            let expected = [y, u, v].concat();
            let before = r.compositor.readback_stats();
            let (rw, rh, actual) = r.render_i420(&p, seq, Tick::ZERO, opts, &m).expect("GPU I420");
            let after = r.compositor.readback_stats();
            assert_eq!((rw, rh, actual.len()), (w, h, expected.len()));
            assert_eq!((after.0 - before.0, after.1 - before.1), (1, actual.len() as u64), "no extra color readback");
            let worst = actual.iter().zip(&expected).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 1, "I420 differs by {worst} codes at {w}x{h}");
        }
    }

    #[test]
    fn nv12_matches_i420_after_interleaving_and_switches_layout_on_reuse() {
        let Some(mut r) = ExportRenderer::new() else {
            assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required NV12 test could not initialize the export renderer");
            eprintln!("SKIPPED (GPU NV12): no adapter");
            return;
        };
        for transform in [false, true] {
            let (p, seq, m) = project(transform);
            let opts = RenderOptions::default();
            let (w, h, reference) = r.render_i420(&p, seq, Tick::ZERO, opts, &m).expect("GPU I420");
            let (y, chroma) = reference.split_at(w * h);
            let (u, v) = chroma.split_at(w * h / 4);
            let before = r.compositor.readback_stats();
            let (rw, rh, nv12) = r.render_nv12(&p, seq, Tick::ZERO, opts, &m).expect("GPU NV12");
            let after = r.compositor.readback_stats();
            assert_eq!((rw, rh, nv12.len()), (w, h, reference.len()));
            assert_eq!((after.0 - before.0, after.1 - before.1), (1, nv12.len() as u64));
            let (luma, uv) = nv12.split_at(w * h);
            assert!(luma == y);
            assert!(uv.as_chunks::<2>().0.iter().zip(u.iter().zip(v)).all(|(pair, (&cb, &cr))| *pair == [cb, cr]));
        }
    }

    #[test]
    fn nv12_decline_maps_the_linked_draw_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let Some(mut r) = ExportRenderer::new() else {
            assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required NV12 test could not initialize the export renderer");
            eprintln!("SKIPPED (GPU linked NV12): no adapter");
            return;
        };
        let (p, seq, m) = project(true);
        let opts = RenderOptions::default();
        let (w, h, expected) = r.render_nv12(&p, seq, Tick::ZERO, opts, &m).expect("packed frame");
        let draws = Arc::new(AtomicUsize::new(0));
        let count = draws.clone();
        r.set_linear_filter(move |c, plan, _| {
            count.fetch_add(1, Ordering::Relaxed);
            c.render_plan(plan, None, true, false);
            Ok(())
        });
        let mut declined = false;
        let handoff = Nv12Handoff {
            device: |pass: Nv12Pass<'_>| {
                declined = pass.linked();
                None
            },
            mapped: |linked, stride, bytes| {
                assert!(linked);
                (stride, bytes)
            },
        };
        let before = r.compositor.readback_stats();
        let (rw, rh, (stride, bytes)) = r.render_nv12_or_mapped(&p, seq, Tick::ZERO, opts, &m, handoff).expect("decline before copy");
        assert!(declined);
        assert_eq!((rw, rh), (w, h));
        assert_eq!(draws.load(Ordering::Relaxed), 1);
        assert_eq!(r.compositor.readback_stats().0 - before.0, 1);
        let visible = bytes.as_ref().as_ref().chunks_exact(stride).flat_map(|row| row[..w].iter().copied());
        assert!(visible.eq(expected));

        // Once the device path takes the commands, even a failed handoff
        // cannot submit the same draw again for a mapped fallback.
        let consumed = Nv12Handoff {
            device: |pass: Nv12Pass<'_>| {
                let (_, height, pitch) = pass.dimensions();
                let dst = pass.device().create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: u64::from(pitch) * u64::from(height) * 3 / 2,
                    usage: wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                drop(pass.copy(&dst).unwrap());
                None::<()>
            },
            mapped: |_, _, _| panic!("late failure cannot map consumed commands"),
        };
        assert!(r.render_nv12_or_mapped(&p, seq, Tick::ZERO, opts, &m, consumed).is_none());
        assert_eq!(draws.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn nv12_held_mapping_survives_reuse_and_renderer_drop() {
        let Some(mut r) = ExportRenderer::new() else {
            assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required NV12 test could not initialize the export renderer");
            eprintln!("SKIPPED (GPU mapped NV12): no adapter");
            return;
        };
        let (p, seq, m) = project(false);
        let opts = RenderOptions::default();
        let (w, h, expected) = r.render_nv12(&p, seq, Tick::ZERO, opts, &m).expect("packed frame");
        let (rw, rh, stride, held) = r.render_nv12_mapped(&p, seq, Tick::ZERO, opts, &m).expect("held frame");
        assert_eq!((rw, rh), (w, h));
        assert!(stride > w, "this fixture has padded rows");
        let visible = |data: &[u8]| data.chunks_exact(stride).flat_map(|row| row[..w].iter().copied()).collect::<Vec<_>>();
        assert!(visible(held.as_ref()) == expected);
        let (p, seq, m) = project(true);
        for _ in 0..2 {
            let (_, _, next_stride, other) = r.render_nv12_mapped(&p, seq, Tick::ZERO, opts, &m).expect("another frame");
            assert_eq!(next_stride, stride);
            assert!(visible(other.as_ref()) != expected);
            std::thread::spawn(move || drop(other)).join().unwrap();
        }
        drop(r);
        assert!(visible(held.as_ref()) == expected, "the encoder may outlive its renderer");
    }

    #[test]
    fn solid_frame_matches_cpu() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export parity): no adapter");
            return;
        };
        let (p, seq, m) = project(false);
        let t = Tick::ZERO;
        let cpu = filmcraft_render::render_sequence(&p, seq, t, RenderOptions::default(), &m);
        let gpu = r.render(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
        assert!(cpu.px.as_chunks::<4>().0.iter().any(|pixel| pixel[..3].iter().any(|x| *x > 0.1)), "solid fixture must contain a visible picture");
        // The linear premultiplied accumulator should be very close to the CPU float image.
        assert_eq!((cpu.w, cpu.h), (gpu.w, gpu.h));
        let max: f32 = cpu.px.iter().zip(&gpu.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        eprintln!("solid: max |GPU-CPU| linear {max:.6}");
        assert!(max < 0.02, "solid frame differs by {max}");
        assert_parity(&cpu, &gpu, "solid");
    }

    #[test]
    fn resident_resolve_survives_the_next_frame_at_the_same_size() {
        let Some(mut renderer) = ExportRenderer::new() else {
            eprintln!("SKIPPED (resident export texture): no adapter");
            return;
        };
        let (first, first_seq, first_sources) = project(false);
        let (second, second_seq, second_sources) = project(true);
        let options = RenderOptions::default();
        let (_, _, expected) = renderer.render_rgba8(&first, first_seq, Tick::ZERO, options, &first_sources).unwrap();
        let plan = plan_frame(&first, first_seq, Tick::ZERO, options, renderer.caps(), &first_sources);
        let texture = renderer.compositor.render_export_rgba8_texture(&plan, None).unwrap();
        let (_, _, next) = renderer.render_rgba8(&second, second_seq, Tick::ZERO, options, &second_sources).unwrap();
        assert_ne!(expected, next, "the second render must change the resolved pixels");
        assert_eq!(ExportRenderer::read_rgba8_texture(&renderer.device, &renderer.queue, &texture).unwrap(), expected);
    }

    /// Without an effect stage the renderer says so (`DeviceCaps::NONE`): the export renders a
    /// frame with an adjustment layer on its own thread (`is_cpu_frame`) instead of taking this
    /// renderer, and a frame planned for it holds no adjustment step to composite on the CPU here.
    #[test]
    fn adjustment_layers_without_an_effect_stage_go_back_to_the_cpu() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export adjustment): no adapter");
            return;
        };
        let (p, seq, m) = project(false);
        let mut p = Arc::unwrap_or_clone(p);
        let rate = filmcraft_time::FrameRate::FPS_24;
        let a = p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate, duration: rate.tick_of(24) }, None);
        let mut ti = p.make_track_item(a, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
        let mut e = filmcraft_project::find_effect("proc_amp").unwrap().instance();
        e.param_mut("brightness").unwrap().value = filmcraft_project::ParamValue::Float(25.0);
        ti.effects.insert(0, e);
        p.sequence_mut(seq).unwrap().video_tracks[1].items.push(ti);
        let (t, opts) = (Tick::ZERO, RenderOptions::default());
        let cpu = filmcraft_render::render_sequence(&p, seq, t, opts, &m);
        if r.compositor.fx.is_some() {
            assert!(!filmcraft_render::plan::is_cpu_frame(&p, seq, t, opts, r.caps()), "the effect stage runs the adjustment layer");
            let gpu = r.render(&p, seq, t, opts, &m).expect("GPU rendered the frame");
            assert_parity(&cpu, &gpu, "adjustment layer");
            assert_eq!((r.compositor.gpu_adjustments, r.compositor.cpu_adjustments), (1, 0));
        }
        r.compositor.fx = None;
        assert_eq!(r.caps(), DeviceCaps::NONE);
        assert!(filmcraft_render::plan::is_cpu_frame(&p, seq, t, opts, r.caps()), "no effect stage: the export renders the frame without this renderer");
        let counts = (r.compositor.gpu_adjustments, r.compositor.cpu_adjustments);
        // asked anyway, it hands back the CPU renderer's picture, planned as one image
        let img = r.render(&p, seq, t, opts, &m).expect("the CPU image the frame was planned as");
        assert_eq!(img.px, cpu.px);
        assert_eq!((r.compositor.gpu_adjustments, r.compositor.cpu_adjustments), counts, "no adjustment step reached the compositor");
    }

    /// A frame planned as one CPU image comes back from `render_gpu_rgba8` as its host pixels (what
    /// `render_rgba8` returns), so the export that asked does not render it a second time.
    #[test]
    fn a_cpu_planned_frame_comes_back_as_host_pixels_from_the_resident_route() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export cpu plan): no adapter");
            return;
        };
        let (p, seq, m) = project(false);
        let mut p = Arc::unwrap_or_clone(p);
        let rate = filmcraft_time::FrameRate::FPS_24;
        let a = p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate, duration: rate.tick_of(24) }, None);
        let mut ti = p.make_track_item(a, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
        let mut e = filmcraft_project::find_effect("proc_amp").unwrap().instance();
        e.param_mut("brightness").unwrap().value = filmcraft_project::ParamValue::Float(25.0);
        ti.effects.insert(0, e);
        p.sequence_mut(seq).unwrap().video_tracks[1].items.push(ti);
        // no effect stage: the planner draws the whole frame on the CPU
        r.compositor.fx = None;
        r.shared_with_encoder = true;
        let (t, opts) = (Tick::ZERO, RenderOptions::default());
        let expected = filmcraft_render::render_sequence(&p, seq, t, opts, &m).over_black_rgba8();
        let Some(ExportPicture::Host(w, h, rgba)) = r.render_gpu_rgba8(&p, seq, t, opts, &m) else {
            panic!("the CPU image the frame was planned as");
        };
        assert_eq!((w, h, rgba), (320, 180, expected));
    }

    /// `g` as a media item of `p`, its source in `m`.
    fn media_item(p: &mut Project, m: &mut SourceMap, g: GeneratorSource) -> ItemId {
        let info = g.info().clone();
        let media = MediaClip {
            media: MediaRef::Generator(g.generator.clone()),
            info: info.clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        };
        let item = p.add_item(&info.name, Label::Iris, ItemKind::Media(Box::new(media)), None);
        m.0.insert(item, Arc::new(g));
        item
    }

    /// `item` on video track `track` of `seq` from frame `start` for `frames` frames, scaled to
    /// the frame; returns the clip.
    fn put(p: &mut Project, seq: ItemId, track: usize, item: ItemId, start: i64, frames: i64) -> filmcraft_project::ClipId {
        let rate = filmcraft_time::FrameRate::FPS_24;
        let mut ti = p.make_track_item(item, TrackKind::Video, rate.tick_of(start), TimeRange::new(Tick::ZERO, rate.tick_of(frames)), rate).unwrap();
        ti.scale_to_frame = true;
        let id = ti.id;
        let q = p.sequence_mut(seq).unwrap();
        q.video_tracks[track].items.push(ti);
        q.video_tracks[track].sort();
        id
    }

    fn set_param(p: &mut Project, seq: ItemId, clip: filmcraft_project::ClipId, effect: &str, param: &str, v: f64) {
        let it = p.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        it.effect_mut(effect).unwrap().params.get_mut(param).unwrap().value = filmcraft_project::ParamValue::Float(v);
    }

    /// A full-frame adjustment layer on track `track` of `seq` for frames 0..48 with Proc Amp
    /// (brightness 25) and Gaussian Blur (6): the kind a device with an effect stage runs as a
    /// `PlanStep::Adjust`, the blur spreading the picture into any transparent part of the canvas.
    fn adjustment_layer(p: &mut Project, seq: ItemId, track: usize) {
        let rate = filmcraft_time::FrameRate::FPS_24;
        let a = p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 320, height: 180, rate, duration: rate.tick_of(48) }, None);
        let clip = put(p, seq, track, a, 0, 48);
        let it = p.sequence_mut(seq).unwrap().find_item_mut(clip).unwrap().1;
        for (id, param, v) in [("gaussian_blur", "blurriness", 6.0), ("proc_amp", "brightness", 25.0)] {
            let mut e = filmcraft_project::find_effect(id).unwrap().instance();
            e.param_mut(param).unwrap().value = filmcraft_project::ParamValue::Float(v);
            it.effects.insert(0, e);
        }
    }

    /// The alpha of `gpu` against the CPU reference's, in 8-bit steps (`assert_parity` compares
    /// the colour over black, which hides a wrong alpha).
    fn assert_alpha_parity(cpu: &Image, gpu: &Image, what: &str) {
        let mut d: Vec<u32> =
            cpu.px.iter().skip(3).step_by(4).zip(gpu.px.iter().skip(3).step_by(4)).map(|(a, b)| ((a - b).abs() * 255.0).round() as u32).collect();
        d.sort_unstable();
        let p99 = d[d.len() * 99 / 100];
        let max = d.last().copied().unwrap_or(0);
        eprintln!("{what}: GPU vs CPU alpha p99 {p99}, max {max}");
        assert!(p99 <= 2 && max <= 8, "{what}: alpha parity p99 {p99}, max {max}");
    }

    /// A Push under an adjustment layer exports on the GPU (the Push and then the adjustment
    /// layer, both by the compositor) and matches `render_sequence` over black, forward and
    /// reversed, at full and half resolution.
    #[test]
    fn push_under_an_adjustment_layer_exports_on_the_gpu() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu push + adjustment export): no adapter");
            return;
        };
        if r.caps() == DeviceCaps::NONE {
            eprintln!("SKIPPED (gpu push + adjustment export): no effect stage on this device");
            return;
        }
        let mut p = Project::new("x");
        let mut m = SourceMap::default();
        let ocean = media_item(&mut p, &mut m, GeneratorSource::demo(filmcraft_media::DemoScene::OceanSunset));
        let blue = media_item(
            &mut p,
            &mut m,
            GeneratorSource::new(
                Generator::ColorMatte { color: [0.1, 0.4, 0.95, 1.0] },
                320,
                180,
                filmcraft_time::FrameRate::FPS_24,
                Tick(4 * TICKS_PER_SECOND),
            ),
        );
        let seq =
            p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: filmcraft_time::FrameRate::FPS_24, ..Default::default() }, 2, 0, None);
        let a = put(&mut p, seq, 0, ocean, 0, 24);
        let b = put(&mut p, seq, 0, blue, 24, 24);
        adjustment_layer(&mut p, seq, 1);
        let rate = filmcraft_time::FrameRate::FPS_24;
        for reverse in [false, true] {
            p.sequence_mut(seq).unwrap().video_tracks[0].transitions = vec![filmcraft_project::Transition {
                id: filmcraft_project::TransitionId(1),
                effect: filmcraft_project::find_effect("push").unwrap().instance(),
                start: rate.tick_of(18),
                duration: rate.tick_of(12),
                from: Some(a),
                to: Some(b),
                align: Default::default(),
                reverse,
            }];
            for scale in [1.0, 0.5] {
                let opts = RenderOptions { scale, ..Default::default() };
                for f in [20, 24, 27] {
                    let (t, what) = (rate.tick_of(f), format!("Push + adjustment, reverse {reverse}, scale {scale}, frame {f}"));
                    assert!(!filmcraft_render::plan::is_cpu_frame(&p, seq, t, opts, r.caps()), "{what}: takes a GPU renderer");
                    let before = (r.compositor.gpu_transitions, r.compositor.gpu_adjustments, r.compositor.cpu_adjustments);
                    let gpu = r.render(&p, seq, t, opts, &m).expect("GPU frame");
                    let after = (r.compositor.gpu_transitions, r.compositor.gpu_adjustments, r.compositor.cpu_adjustments);
                    assert_eq!(after, (before.0 + 1, before.1 + 1, before.2), "{what}: the Push and the adjustment layer drawn on the GPU");
                    let cpu = filmcraft_render::render_sequence(&p, seq, t, opts, &m);
                    assert_parity(&cpu, &gpu, &what);
                    let (w8, h8, gpu8) = r.render_rgba8(&p, seq, t, opts, &m).expect("GPU RGBA8 frame");
                    let after8 = (r.compositor.gpu_transitions, r.compositor.gpu_adjustments, r.compositor.cpu_adjustments);
                    assert_eq!(after8, (after.0 + 1, after.1 + 1, after.2), "{what}: render_rgba8 runs the Push and adjustment layer on the GPU");
                    assert_eq!((w8, h8), (gpu.w, gpu.h));
                    assert_eq!(gpu8, gpu.over_black_rgba8(), "{what}: render_rgba8 matches float frame over black");
                }
            }
        }
    }

    /// Adjustment layers composited on the GPU match `render_sequence` (not the plan's own CPU
    /// executor) over a partly transparent canvas, one over another, over an empty canvas, over a
    /// nested sequence and inside one, at full and half resolution, alpha included.
    #[test]
    fn adjustment_layers_match_the_cpu_renderer() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu adjustment parity): no adapter");
            return;
        };
        if r.caps() == DeviceCaps::NONE {
            eprintln!("SKIPPED (gpu adjustment parity): no effect stage on this device");
            return;
        }
        let rate = filmcraft_time::FrameRate::FPS_24;
        let settings = SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() };
        // V1 of `seq`: a 160×88 matte at 70 % opacity in the middle, unscaled, so transparent
        // around it and translucent inside, with its edges on whole pixels at both scales: the
        // comparison measures the adjustment layer, not how a resampled edge is covered
        let patch = |p: &mut Project, m: &mut SourceMap, seq: ItemId| {
            let g = media_item(p, m, GeneratorSource::new(Generator::ColorMatte { color: [0.9, 0.5, 0.2, 1.0] }, 160, 88, rate, Tick(4 * TICKS_PER_SECOND)));
            let c = put(p, seq, 0, g, 0, 48);
            p.sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1.scale_to_frame = false;
            set_param(p, seq, c, "opacity", "opacity", 70.0);
        };
        // (what, project, sequence, sources, adjustment steps in the frame)
        let mut cases: Vec<(&str, Project, ItemId, SourceMap, u64)> = Vec::new();
        {
            let (mut p, mut m) = (Project::new("x"), SourceMap::default());
            let seq = p.new_sequence("s", settings.clone(), 2, 0, None);
            patch(&mut p, &mut m, seq);
            adjustment_layer(&mut p, seq, 1);
            cases.push(("a partly transparent canvas", p, seq, m, 1));
        }
        {
            let (mut p, mut m) = (Project::new("x"), SourceMap::default());
            let seq = p.new_sequence("s", settings.clone(), 3, 0, None);
            patch(&mut p, &mut m, seq);
            adjustment_layer(&mut p, seq, 1);
            adjustment_layer(&mut p, seq, 2);
            cases.push(("two adjustment layers, one over the other", p, seq, m, 2));
        }
        {
            // nothing below the adjustment layer: it adjusts an empty canvas
            let (mut p, m) = (Project::new("x"), SourceMap::default());
            let seq = p.new_sequence("s", settings.clone(), 2, 0, None);
            adjustment_layer(&mut p, seq, 1);
            cases.push(("an empty canvas", p, seq, m, 1));
        }
        {
            // the matte inside a nested sequence on V1, drawn with the outer layers
            let (mut p, mut m) = (Project::new("x"), SourceMap::default());
            let inner = p.new_sequence("inner", settings.clone(), 1, 0, None);
            patch(&mut p, &mut m, inner);
            let seq = p.new_sequence("s", settings.clone(), 2, 0, None);
            put(&mut p, seq, 0, inner, 0, 48);
            adjustment_layer(&mut p, seq, 1);
            cases.push(("a nested sequence below", p, seq, m, 1));
        }
        {
            // an adjustment layer inside a nested sequence adjusts only the nest (the matte), not
            // the red matte under the nest
            let (mut p, mut m) = (Project::new("x"), SourceMap::default());
            let red = media_item(
                &mut p,
                &mut m,
                GeneratorSource::new(Generator::ColorMatte { color: [0.9, 0.2, 0.1, 1.0] }, 320, 180, rate, Tick(4 * TICKS_PER_SECOND)),
            );
            let inner = p.new_sequence("inner", settings.clone(), 2, 0, None);
            patch(&mut p, &mut m, inner);
            adjustment_layer(&mut p, inner, 1);
            let seq = p.new_sequence("s", settings.clone(), 2, 0, None);
            put(&mut p, seq, 0, red, 0, 48);
            put(&mut p, seq, 1, inner, 0, 48);
            cases.push(("an adjustment layer inside a nested sequence", p, seq, m, 0));
        }
        for (what, p, seq, m, steps) in &cases {
            for scale in [1.0, 0.5] {
                let (t, opts) = (rate.tick_of(12), RenderOptions { scale, ..Default::default() });
                let what = format!("{what} at {scale}");
                assert!(!filmcraft_render::plan::is_cpu_frame(p, *seq, t, opts, r.caps()), "{what}: takes a GPU renderer");
                let before = (r.compositor.gpu_adjustments, r.compositor.cpu_adjustments);
                let gpu = r.render(p, *seq, t, opts, m).expect("GPU frame");
                assert_eq!((r.compositor.gpu_adjustments, r.compositor.cpu_adjustments), (before.0 + steps, before.1), "{what}: adjustment steps on the GPU");
                let cpu = filmcraft_render::render_sequence(p, *seq, t, opts, m);
                assert_parity(&cpu, &gpu, &what);
                assert_alpha_parity(&cpu, &gpu, &what);
            }
        }
    }

    /// Frames inside a Push transition (forward and reversed), which plans as a GPU composite,
    /// export on the GPU and match the CPU; a transition it cannot draw stays a CPU frame.
    #[test]
    fn transition_frames_export_on_the_gpu() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu transition export): no adapter");
            return;
        };
        let rate = filmcraft_time::FrameRate::FPS_24;
        let mut p = Project::new("x");
        let mut m = SourceMap::default();
        let mut clips = Vec::new();
        for (i, color) in [[0.9, 0.2, 0.1, 1.0], [0.1, 0.4, 0.95, 1.0]].into_iter().enumerate() {
            let g = GeneratorSource::new(Generator::ColorMatte { color }, 320, 180, rate, Tick(4 * TICKS_PER_SECOND));
            let info = g.info().clone();
            let media = MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            };
            let item = p.add_item(&format!("c{i}"), Label::Iris, ItemKind::Media(Box::new(media)), None);
            m.0.insert(item, Arc::new(g));
            clips.push(item);
        }
        let seq = p.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 1, 0, None);
        let mut ids = Vec::new();
        for (k, item) in clips.into_iter().enumerate() {
            let it = p.make_track_item(item, TrackKind::Video, rate.tick_of(24 * k as i64), TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
            ids.push(it.id);
            p.sequence_mut(seq).unwrap().video_tracks[0].items.push(it);
        }
        let opts = RenderOptions::default();
        for (id, reverse) in [("push", false), ("push", true)] {
            p.sequence_mut(seq).unwrap().video_tracks[0].transitions = vec![filmcraft_project::Transition {
                id: filmcraft_project::TransitionId(1),
                effect: filmcraft_project::find_effect(id).unwrap().instance(),
                start: rate.tick_of(18),
                duration: rate.tick_of(12),
                from: ids.first().copied(),
                to: ids.get(1).copied(),
                align: Default::default(),
                reverse,
            }];
            for f in [20, 24, 27] {
                let t = rate.tick_of(f);
                assert!(!filmcraft_render::plan::is_cpu_frame(&p, seq, t, opts, r.caps()), "{id} takes a GPU renderer");
                let before = r.compositor.gpu_transitions;
                let gpu = r.render(&p, seq, t, opts, &m).expect("GPU transition frame");
                assert_eq!(r.compositor.gpu_transitions, before + 1, "{id}: drawn on the GPU");
                assert_parity(&filmcraft_render::render_sequence(&p, seq, t, opts, &m), &gpu, &format!("{id} reverse={reverse} frame {f}"));
                let (w8, h8, gpu8) = r.render_rgba8(&p, seq, t, opts, &m).expect("GPU transition RGBA8 frame");
                assert_eq!(r.compositor.gpu_transitions, before + 2, "{id}: render_rgba8 drawn on the GPU");
                assert_eq!((w8, h8), (gpu.w, gpu.h));
                assert_eq!(gpu8, gpu.over_black_rgba8(), "{id} reverse={reverse} frame {f}: render_rgba8 matches float frame over black");
            }
        }
        // Film Dissolve has no GPU stage: the whole frame stays a CPU image
        p.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].effect = filmcraft_project::find_effect("film_dissolve").unwrap().instance();
        assert!(filmcraft_render::plan::is_cpu_frame(&p, seq, rate.tick_of(24), opts, r.caps()));
    }

    #[test]
    fn halftone_wipe_exports_on_the_gpu_with_clip_alpha_effects_and_blends() {
        use filmcraft_geom::Vec2;
        use filmcraft_project::mask::{Mask, MaskPath};
        use filmcraft_project::multicam::MulticamSel;
        use filmcraft_project::{ParamValue, Transition, TransitionId};
        use filmcraft_render::blend::Blend;

        let Some(mut r) = ExportRenderer::new() else {
            assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required GPU test could not initialize the export renderer");
            eprintln!("SKIPPED (GPU Halftone Wipe): no adapter");
            return;
        };
        let rate = filmcraft_time::FrameRate::FPS_24;
        let mut project = Project::new("halftone");
        let mut media = SourceMap::default();
        let seq = project.new_sequence("s", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 2, 0, None);
        let matte = |color| GeneratorSource::new(Generator::ColorMatte { color }, 320, 180, rate, rate.tick_of(48));
        let background = media_item(&mut project, &mut media, matte([0.24, 0.72, 0.31, 0.62]));
        let a = media_item(&mut project, &mut media, matte([0.9, 0.3, 0.14, 0.75]));
        let b_source = media_item(&mut project, &mut media, matte([0.12, 0.33, 0.94, 0.85]));
        put(&mut project, seq, 0, background, 0, 48);
        let a = put(&mut project, seq, 1, a, 0, 24);
        let b = put(&mut project, seq, 1, b_source, 24, 24);
        set_param(&mut project, seq, b, "opacity", "opacity", 75.0);
        let incoming = project.sequence_mut(seq).unwrap().find_item_mut(b).unwrap().1;
        let mut proc_amp = filmcraft_project::find_effect("proc_amp").unwrap().instance();
        proc_amp.param_mut("brightness").unwrap().value = ParamValue::Float(12.0);
        incoming.effects.insert(0, proc_amp);
        let outgoing = project.sequence_mut(seq).unwrap().find_item_mut(a).unwrap().1;
        outgoing.effect_mut("opacity").unwrap().param_mut("blend").unwrap().value = ParamValue::Choice(Blend::Multiply.index());
        outgoing.effect_mut("motion").unwrap().param_mut("position").unwrap().value = ParamValue::Vec2(Vec2::new(176.0, 100.0));

        let graphic = project.add_item("Off-canvas graphic", Label::Iris, ItemKind::Graphic { width: 320, height: 180, rate }, None);
        let multicam = project.new_sequence("Angle", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 1, 0, None);
        put(&mut project, multicam, 0, b_source, 0, 48);
        let mut effect = filmcraft_project::find_effect("halftone_wipe").unwrap().instance();
        effect.param_mut("dot_spacing").unwrap().value = ParamValue::Float(46.0);
        effect.param_mut("feather").unwrap().value = ParamValue::Float(5.0);
        let cases = [
            (false, 1.0, Some(b), 18, 12, None),
            (true, 0.5, Some(b), 18, 12, None),
            (false, 1.0, None, 18, 6, None),
            (false, 1.0, Some(b), 18, 12, Some(graphic)),
            (false, 1.0, Some(b), 18, 12, Some(multicam)),
        ];
        for (reverse, scale, to, start, length, replacement) in cases {
            if let Some(item) = replacement {
                let incoming = project.sequence_mut(seq).unwrap().find_item_mut(b).unwrap().1;
                incoming.item = item;
                incoming.effects.retain(|e| e.def().is_some_and(|def| def.intrinsic));
                if item == graphic {
                    incoming.effects.push(filmcraft_project::graphic::new_shape_layer(0, Vec2::new(700.0, 500.0), Vec2::new(60.0, 40.0), vec![]));
                } else {
                    incoming.multicam = Some(MulticamSel { enabled: true, angle: 0 });
                    let mut mask = Mask::new("Left half", MaskPath::rect(0.0, 0.0, 160.0, 180.0));
                    mask.feather.value = ParamValue::Float(0.0);
                    incoming.effect_mut("opacity").unwrap().masks.push(mask);
                }
            }
            project.sequence_mut(seq).unwrap().video_tracks[1].transitions = vec![Transition {
                id: TransitionId(1),
                effect: effect.clone(),
                start: rate.tick_of(start),
                duration: rate.tick_of(length),
                from: Some(a),
                to,
                align: Default::default(),
                reverse,
            }];
            let opts = RenderOptions { scale, ..Default::default() };
            for f in [start + 1, start + length / 2, start + length - 1] {
                let t = rate.tick_of(f);
                let case = format!("Halftone Wipe reverse={reverse} scale={scale} to={to:?} replacement={replacement:?} frame={f}");
                assert!(!filmcraft_render::plan::is_cpu_frame(&project, seq, t, opts, r.caps()), "{case}: selected the GPU renderer");
                let before = (r.compositor.gpu_transitions, r.compositor.cpu_transitions);
                let cpu = filmcraft_render::render_sequence(&project, seq, t, opts, &media);
                let gpu = r.render(&project, seq, t, opts, &media).expect("floating-point GPU frame");
                assert_eq!((r.compositor.gpu_transitions, r.compositor.cpu_transitions), (before.0 + 1, before.1), "{case}: GPU transition draw");
                assert_parity(&cpu, &gpu, &case);
                assert_alpha_parity(&cpu, &gpu, &case);
                let (w, h, rgba8) = r.render_rgba8(&project, seq, t, opts, &media).expect("RGBA8 GPU frame");
                assert_eq!((r.compositor.gpu_transitions, r.compositor.cpu_transitions), (before.0 + 2, before.1), "{case}: GPU RGBA8 transition draw");
                assert_eq!((w, h), (gpu.w, gpu.h));
                assert_eq!(rgba8, gpu.over_black_rgba8(), "{case}: RGBA8 output agrees with the float frame");
            }
        }
    }

    #[test]
    fn transformed_frame_matches_cpu() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export parity): no adapter");
            return;
        };
        let (p, seq, m) = project(true);
        let t = filmcraft_time::FrameRate::FPS_24.tick_of(10);
        let cpu = filmcraft_render::render_sequence(&p, seq, t, RenderOptions::default(), &m);
        let gpu = r.render(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
        assert!(cpu.px.as_chunks::<4>().0.iter().any(|pixel| pixel[..3].iter().any(|x| *x > 0.1)), "transformed fixture must contain a visible picture");
        assert_parity(&cpu, &gpu, "transformed");
    }

    /// The 8-bit frame encoded by the export LUT resolve shader matches the float frame encoded
    /// on the CPU (`over_black_rgba8`) byte-for-byte, and stays within the CPU parity bound.
    #[test]
    fn rgba8_frame_matches_float_frame_over_black() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export parity): no adapter");
            return;
        };
        for transform in [false, true] {
            let (p, seq, m) = project(transform);
            let t = filmcraft_time::FrameRate::FPS_24.tick_of(10);
            let (w, h, gpu8) = r.render_rgba8(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
            let float = r.render(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
            assert_eq!((w, h), (float.w, float.h));
            assert_eq!(gpu8.len(), w * h * 4);
            let encoded = float.over_black_rgba8();
            assert_eq!(gpu8, encoded, "transform {transform}: 8-bit frame must match the encoded float frame byte-for-byte");
            let cpu = filmcraft_render::render_sequence(&p, seq, t, RenderOptions::default(), &m);
            assert_parity(&cpu, &Image { w, h, px: gpu8.iter().map(|&c| filmcraft_color::srgb_u8_to_linear_table()[c as usize]).collect() }, "rgba8");
        }
    }

    fn demo_effects_project(scene: filmcraft_media::generators::DemoScene, w: u32, h: u32, rate: filmcraft_time::FrameRate) -> (Project, ItemId, SourceMap) {
        use filmcraft_project::{ParamValue, find_effect};
        let mut p = Project::new("x");
        let g = GeneratorSource::new(Generator::Demo(scene), w, h, rate, Tick(2 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let id = p.add_item(
            &info.name.clone(),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 3, 1, None);
        let layers: [(f64, (f64, f64), f64, &[(&str, &[(&str, f64)])]); 3] = [
            (100.0, (0.0, 0.0), 100.0, &[("proc_amp", &[("contrast", 110.0)]), ("gaussian_blur", &[("blurriness", 8.0)]), ("vignette", &[])]),
            (50.0, (160.0, -90.0), 100.0, &[("brightness_contrast", &[("brightness", 10.0), ("contrast", 15.0)])]),
            (33.0, (-186.0, 100.0), 70.0, &[("sharpen", &[("amount", 40.0)])]),
        ];
        for (i, (scale, (px, py), opacity, fx)) in layers.into_iter().enumerate() {
            let mut v = p.make_track_item(id, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(24)), rate).unwrap();
            let m = v.effect_mut("motion").unwrap();
            m.params.get_mut("scale").unwrap().value = ParamValue::Float(scale);
            m.params.get_mut("position").unwrap().value = ParamValue::Vec2(filmcraft_geom::Vec2::new(px, py));
            v.effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(opacity);
            for (k, (fx_id, set)) in fx.iter().enumerate() {
                let mut e = find_effect(fx_id).unwrap().instance();
                for (name, val) in *set {
                    e.params.get_mut(*name).unwrap().value = ParamValue::Float(*val);
                }
                v.effects.insert(k, e);
            }
            p.sequence_mut(seq).unwrap().video_tracks[i].items.push(v);
        }
        let mut m = SourceMap::default();
        m.0.insert(id, Arc::new(g));
        (p, seq, m)
    }

    /// Across all demo scenes and the bench's multi-layer effects stack (three scaled layers, one
    /// at 70 % opacity, with proc amp, Gaussian blur, vignette, brightness/contrast and sharpen),
    /// `render_rgba8` resolves `accum` through the 4096-entry sRGB LUT and matches `render` +
    /// `over_black_rgba8()` byte-for-byte.
    #[test]
    fn rgba8_frame_with_effects_matches_float_frame_over_black() {
        let Some(mut r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export parity): no adapter");
            return;
        };
        let rate = filmcraft_time::FrameRate::FPS_24;
        for scene in filmcraft_media::generators::DemoScene::ALL {
            let (p, seq, m) = demo_effects_project(scene, 640, 360, rate);
            for frame in [3, 17] {
                let t = rate.tick_of(frame);
                let (_, _, gpu8) = r.render_rgba8(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
                let float = r.render(&p, seq, t, RenderOptions::default(), &m).expect("GPU rendered the frame");
                let cpu8 = float.over_black_rgba8();
                assert_eq!(gpu8, cpu8, "{scene:?} frame {frame}: GPU LUT resolve must match over_black_rgba8 byte-for-byte");
            }
        }
    }

    /// Build the 256×256 raw f16 accumulator fixture (all 65,536 halves in R, G, and B) and its
    /// expected `over_black_rgba8()` output.
    fn raw_f16_lut_fixture() -> (u32, u32, Vec<u8>, Vec<u8>) {
        let (fw, fh) = (256u32, 256u32);
        let mut raw_f16_bytes = Vec::with_capacity((fw * fh * 8) as usize);
        let mut expected_f32 = Vec::with_capacity((fw * fh * 4) as usize);
        for i in 0..=u16::MAX {
            let r = i;
            let g = i.wrapping_add(21_845);
            let b = i.wrapping_add(43_690);
            let a = 0x3c00u16; // 1.0
            for h in [r, g, b, a] {
                raw_f16_bytes.extend_from_slice(&h.to_le_bytes());
                expected_f32.push(f16_to_f32(h));
            }
        }
        let expected_rgba8 = Image { w: fw as usize, h: fh as usize, px: expected_f32 }.over_black_rgba8();
        (fw, fh, raw_f16_bytes, expected_rgba8)
    }

    /// Build a prepared-plan fixture from LUT rounding-midpoint inputs `(k * 0.5 / 4095.0) ± 1 ULP`
    /// for `k in 0..=8190`, plus `NaN`, `±Inf`, `-0.0`, negatives, and `> 1.0`. Because `prepare`
    /// quantizes `f32` inputs to `f16` before either render path runs, adjacent `f32` values may
    /// collapse to the same `f16` value; exhaustive coverage of every `f16` bit pattern at the
    /// resolve pass comes from [`raw_f16_lut_fixture`].
    fn rounding_threshold_lut_fixture() -> (usize, usize, FramePlan, crate::PreparedPlan) {
        let mut threshold_vals = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, 0.0, 1.0, -1.0, 2.0, 1e-30];
        threshold_vals.extend(
            (0..=8190).map(|k| k as f32 * 0.5 / 4095.0).flat_map(|b| [b, f32::from_bits(b.to_bits() + 1), f32::from_bits(b.to_bits().saturating_sub(1))]),
        );
        let (tw, th) = (256usize, 36usize);
        let mut threshold_px = vec![1.0f32; tw * th * 4];
        for (idx, &v) in threshold_vals.iter().enumerate() {
            let p = idx % (tw * th);
            threshold_px[p * 4] = v;
            threshold_px[p * 4 + 1] = threshold_vals[(idx + 8191) % threshold_vals.len()];
            threshold_px[p * 4 + 2] = threshold_vals[(idx + 16382) % threshold_vals.len()];
            threshold_px[p * 4 + 3] = 1.0;
        }
        let threshold_plan = FramePlan::Image(Image { w: tw, h: th, px: threshold_px });
        let threshold_prep = prepare(&threshold_plan);
        (tw, th, threshold_plan, threshold_prep)
    }

    /// Enforce GPU coverage when `required` (`FILMCRAFT_REQUIRE_GPU` is set); otherwise skip
    /// cleanly when no usable adapter/device ran the LUT precision checks.
    fn require_lut_backend_renders(rendered_count: usize, required: bool, reason: &str) -> bool {
        if rendered_count > 0 {
            return true;
        }
        assert!(!required, "required GPU LUT precision test did not run: {reason}");
        eprintln!("SKIPPED (gpu LUT precision): {reason}");
        false
    }

    /// Run all three 4096-entry LUT resolve precision checks on one device and return the
    /// rendered transformed scene bytes for cross-backend comparison.
    fn verify_lut_precision_on_device(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        info: &wgpu::AdapterInfo,
        (fw, fh, raw_f16_bytes, expected_f16_rgba8): (u32, u32, &[u8], &[u8]),
        (tw, th, threshold_plan, threshold_prep): (usize, usize, &FramePlan, &crate::PreparedPlan),
        (scene_p, scene_seq, scene_t, scene_m): (&Project, ItemId, Tick, &SourceMap),
    ) -> Vec<u8> {
        let mut c = GpuCompositor::new(device, queue);

        // 1. All 65,536 raw f16 bit patterns in `accum` -> `resolve_export_rgba8`.
        c.render_plan(&FramePlan::Layers { width: fw as usize, height: fh as usize, layers: Vec::new() }, None, true, false);
        let accum_tex = c.accum.as_ref().expect("accum allocated").0.clone();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &accum_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            raw_f16_bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(fw * 8), rows_per_image: Some(fh) },
            wgpu::Extent3d { width: fw, height: fh, depth_or_array_layers: 1 },
        );
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("test-lut-f16") });
        c.resolve_export_rgba8(&mut enc).expect("resolve_export_rgba8");
        let size = c.copy_output(&mut enc).expect("copy_output");
        let sub = queue.submit([enc.finish()]);
        let (_, _, got_f16_rgba8) = c.map_output(size, sub).expect("map_output");
        assert_eq!(got_f16_rgba8, expected_f16_rgba8, "{:?} ({}) failed raw f16 LUT parity", info.backend, info.name);

        // 2. Threshold-derived fixture (quantized to f16 by `prepare`) through
        //    `render_export_rgba8_prepared` vs `render_export_prepared`.
        let (_, _, got_thresh_rgba8) = c.render_export_rgba8_prepared(threshold_plan, Some(threshold_prep)).expect("threshold rgba8");
        let (_, _, got_thresh_f32) = c.render_export_prepared(threshold_plan, Some(threshold_prep)).expect("threshold f32");
        let want_thresh_rgba8 = Image { w: tw, h: th, px: got_thresh_f32 }.over_black_rgba8();
        assert_eq!(got_thresh_rgba8, want_thresh_rgba8, "{:?} ({}) failed rounding threshold LUT parity", info.backend, info.name);

        // 3. Transformed scene parity on this backend and return bytes for cross-backend check.
        let plan = plan_frame(scene_p, scene_seq, scene_t, RenderOptions::default(), c.caps(), scene_m);
        let prep = prepare_with(&plan, c.uploads_raw_16bit());
        let (_, _, scene_rgba8) = c.render_export_rgba8_prepared(&plan, Some(&prep)).expect("scene rgba8");
        let (sw, sh, scene_f32) = c.render_export_prepared(&plan, Some(&prep)).expect("scene f32");
        assert_eq!(
            scene_rgba8,
            Image { w: sw as usize, h: sh as usize, px: scene_f32 }.over_black_rgba8(),
            "{:?} ({}) scene rgba8 != over_black_rgba8",
            info.backend,
            info.name
        );
        scene_rgba8
    }

    #[test]
    fn lut_precision_policy_skips_without_adapter_unless_required() {
        assert!(!require_lut_backend_renders(0, false, "no adapter"));
        assert!(require_lut_backend_renders(1, false, "unused"));
        assert!(require_lut_backend_renders(1, true, "unused"));
    }

    #[test]
    #[should_panic(expected = "required GPU LUT precision test did not run")]
    fn lut_precision_policy_fails_when_gpu_required_and_none_rendered() {
        let _ = require_lut_backend_renders(0, true, "no adapter");
    }

    /// Precision and multi-backend verification of the 4096-entry LUT export resolve pass:
    /// 1. All 65,536 `f16` bit patterns (`0x0000..=0xffff`, including signaling/quiet `NaN`,
    ///    `±Inf`, `-0.0`, negatives, subnormals, `> 1.0`, and every `f16` in `[0.0, 1.0]`) written
    ///    into `accum` (`Rgba16Float`) across R, G, and B resolve to the exact same bytes as
    ///    `Image::over_black_rgba8()`.
    /// 2. Threshold-derived `f32` inputs, quantized to `f16` by `prepare` before rendering
    ///    (including `NaN`, `±Inf`, `-0.0`, `-1.0`, `2.0`), through `render_export_rgba8_prepared`
    ///    match `render_export_prepared` + `over_black_rgba8()` byte-for-byte.
    /// 3. Runs across every usable backend in the renderer's backend set
    ///    ([`crate::adapter::native_instance`]) and checks cross-backend agreement. Skips cleanly
    ///    when no usable adapter/device is available unless `FILMCRAFT_REQUIRE_GPU` is set.
    #[test]
    fn rgba8_lut_matches_over_black_rgba8_across_all_f16_and_rounding_thresholds() {
        let required = std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_some();
        if wgpu::Instance::enabled_backend_features().is_empty() {
            require_lut_backend_renders(0, required, "no wgpu backend enabled");
            return;
        }
        let (fw, fh, raw_f16_bytes, expected_f16_rgba8) = raw_f16_lut_fixture();
        let (tw, th, threshold_plan, threshold_prep) = rounding_threshold_lut_fixture();
        let (scene_p, scene_seq, scene_m) = project(true);
        let scene_t = filmcraft_time::FrameRate::FPS_24.tick_of(10);

        // Enumerate across the renderer's own backend set (`native_instance`), honoring
        // `WGPU_BACKEND` and `WGPU_POWER_PREF` the same way `ExportRenderer::new` does.
        let instance = crate::adapter::native_instance();
        let power = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance);
        let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        if let Some(named) = wgpu::Backends::from_env()
            && adapters.iter().any(|a| named.contains(a.get_info().backend.into()))
        {
            adapters.retain(|a| named.contains(a.get_info().backend.into()));
        }
        let mut backends: Vec<wgpu::Backend> = Vec::new();
        for adapter in &adapters {
            let backend = adapter.get_info().backend;
            if !backends.contains(&backend) {
                backends.push(backend);
            }
        }

        let mut backend_renders: Vec<(wgpu::Backend, String, Vec<u8>)> = Vec::new();
        for backend in backends {
            let group: Vec<wgpu::Adapter> = adapters.iter().filter(|a| a.get_info().backend == backend).cloned().collect();
            let Ok(adapter) = crate::adapter::pick(&group, None, power) else {
                continue;
            };
            if !adapter.get_texture_format_features(crate::ACCUM_FORMAT).allowed_usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT) {
                continue;
            }
            let info = adapter.get_info();
            let Ok((device, queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
                continue;
            };
            eprintln!("GPU test adapter (LUT precision): {} ({:?}, {:?})", info.name, info.backend, info.device_type);
            let scene_rgba8 = verify_lut_precision_on_device(
                &device,
                &queue,
                &info,
                (fw, fh, &raw_f16_bytes, &expected_f16_rgba8),
                (tw, th, &threshold_plan, &threshold_prep),
                (&scene_p, scene_seq, scene_t, &scene_m),
            );
            backend_renders.push((info.backend, info.name.clone(), scene_rgba8));
        }

        let reason = if adapters.is_empty() {
            "no GPU adapter available across renderer backends"
        } else {
            "no usable GPU device could be created across renderer backends"
        };
        if !require_lut_backend_renders(backend_renders.len(), required, reason) {
            return;
        }
        for w in backend_renders.windows(2) {
            let ((b0, n0, r0), (b1, n1, r1)) = (&w[0], &w[1]);
            let max_diff = r0.iter().zip(r1).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
            eprintln!("cross-backend {b0:?} ({n0}) vs {b1:?} ({n1}): max channel diff = {max_diff}");
            assert!(max_diff <= 1, "cross-backend {b0:?} vs {b1:?} differed by {max_diff}");
        }
    }

    #[test]
    fn transformed_nested_picture_matches_cpu() {
        let Some(mut renderer) = ExportRenderer::new() else {
            eprintln!("SKIPPED (nested GPU parity): no adapter");
            return;
        };
        for textured in [false, true] {
            let (mut p, inner, mut sources) = project(false);
            let project = Arc::make_mut(&mut p);
            let media = *sources.0.iter().find(|(_, s)| s.info().has_video()).unwrap().0;
            let rate = filmcraft_time::FrameRate::FPS_24;
            if textured {
                let source = GeneratorSource::new(Generator::Demo(filmcraft_media::DemoScene::OceanSunset), 320, 180, rate, Tick(2 * TICKS_PER_SECOND));
                let ItemKind::Media(clip) = &mut project.item_mut(media).unwrap().kind else { panic!("expected generated media") };
                clip.info = source.info().clone();
                clip.media = MediaRef::Generator(source.generator.clone());
                sources.0.insert(media, Arc::new(source));
            }
            let range = TimeRange::new(Tick::ZERO, rate.tick_of(24));
            // Keep the source partly outside the nest: a future flattened plan must still clip it.
            project.sequence_mut(inner).unwrap().video_tracks[0].items[0].effect_mut("motion").unwrap().param_mut("position").unwrap().value =
                filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(240.0, 90.0));
            let outer = project.new_sequence("outer", project.sequence(inner).unwrap().settings.clone(), 1, 0, None);
            let mut nest = project.make_track_item(inner, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
            let motion = nest.effect_mut("motion").unwrap();
            motion.param_mut("position").unwrap().value = filmcraft_project::ParamValue::Vec2(filmcraft_geom::Vec2::new(185.0, 75.0));
            motion.param_mut("scale").unwrap().value = filmcraft_project::ParamValue::Float(60.0);
            motion.param_mut("uniform_scale").unwrap().value = filmcraft_project::ParamValue::Bool(false);
            project.sequence_mut(outer).unwrap().video_tracks[0].items.push(nest);
            for (rotation, width) in [(0.0, 60.0), (19.0, 60.0), (0.0, 30.0), (0.0, 120.0)] {
                let motion = Arc::make_mut(&mut p).sequence_mut(outer).unwrap().video_tracks[0].items[0].effect_mut("motion").unwrap();
                motion.param_mut("rotation").unwrap().value = filmcraft_project::ParamValue::Float(rotation);
                motion.param_mut("scale_width").unwrap().value = filmcraft_project::ParamValue::Float(width);
                for scale in [1.0, 0.5] {
                    let opts = RenderOptions { scale, ..Default::default() };
                    let cpu = filmcraft_render::render_sequence(&p, outer, Tick::ZERO, opts, &sources);
                    assert!(cpu.px.as_chunks::<4>().0.iter().any(|pixel| pixel[..3].iter().any(|x| *x > 0.1)), "fixture must contain a visible picture");
                    let gpu = renderer.render(&p, outer, Tick::ZERO, opts, &sources).expect("GPU rendered the nest");
                    assert_parity(&cpu, &gpu, "transformed nest");
                }
            }
        }
    }

    #[test]
    fn gpu_render_impls_frame_renderer() {
        // dev-dependency: the same wrapper the app and CLI register.
        struct R(ExportRenderer);
        impl FrameRenderer for R {
            fn render(&mut self, project: &Project, seq: ItemId, t: Tick, opts: RenderOptions, sources: &dyn SourceProvider) -> Option<Image> {
                self.0.render(project, seq, t, opts, sources)
            }

            fn caps(&self) -> DeviceCaps {
                self.0.caps()
            }
        }
        let Some(r) = ExportRenderer::new() else {
            eprintln!("SKIPPED (gpu export parity): no adapter");
            return;
        };
        let (p, seq, m) = project(false);
        let gpu = R(r).render(&p, seq, Tick::ZERO, RenderOptions::default(), &m).expect("rendered");
        let cpu = filmcraft_render::render_sequence(&p, seq, Tick::ZERO, RenderOptions::default(), &m);
        assert_parity(&cpu, &gpu, "frame renderer");
    }

    #[test]
    fn f16_roundtrip() {
        for v in [0.0f32, 1.0, 0.5, 2.0, 1e-3, 65504.0, -1.0, -0.25] {
            assert!((f16_to_f32(f32_to_f16(v)) - v).abs() <= EPS * v.abs().max(1.0), "f16 {v}");
        }
    }
}
