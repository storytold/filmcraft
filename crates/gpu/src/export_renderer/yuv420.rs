//! Opt-in 8-bit 4:2:0 export. The source must be the opaque, gamma-encoded export
//! resolve. Applying the BT.709 matrix to the linear accumulator would be wrong.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use craft_gpu_yuv::{Conversion, Converter, Format, Matrix, Planes, Range};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::plan::{FramePlan, plan_frame};
use filmcraft_render::{RenderOptions, SourceProvider};
use filmcraft_time::Tick;

use super::{ExportRenderer, timing};

/// Only the renderer acquires buffers. The encode thread can return them
/// concurrently, even after the renderer has changed format or resolution.
#[derive(Default)]
pub(super) struct Pool {
    idle: Vec<wgpu::Buffer>,
    held_bytes: u64,
    held: usize,
    size: u64,
}

impl Pool {
    fn resize(&mut self, size: u64) {
        if self.size != size {
            self.idle.clear();
            self.size = size;
        }
    }

    /// Budget for the held views and the renderer's next staging buffer.
    /// If either limit is reached we pack the already mapped frame instead.
    fn replace(&mut self, device: &wgpu::Device, current: &mut wgpu::Buffer) -> Option<wgpu::Buffer> {
        let size = current.size();
        self.resize(size);
        if self.held >= 32 || self.held_bytes.checked_add(size.checked_mul(2)?)? > 64 * 1024 * 1024 {
            return None;
        }
        let next = if let Some(buffer) = self.idle.pop() {
            buffer
        } else {
            let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let buffer = staging(device, size);
            if !matches!(crate::poll_now(oom.pop()), Some(None)) {
                return None;
            }
            buffer
        };
        self.held_bytes += size;
        self.held += 1;
        Some(std::mem::replace(current, next))
    }
}

struct Lease {
    buffer: wgpu::Buffer,
    pool: std::sync::Weak<Mutex<Pool>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.buffer.unmap();
        if let Some(pool) = self.pool.upgrade() {
            let mut pool = pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            pool.held -= 1;
            pool.held_bytes -= self.buffer.size();
            if pool.size == self.buffer.size() {
                pool.idle.push(self.buffer.clone());
            }
        }
    }
}

enum Readback {
    Packed(Vec<u8>),
    // Rust drops fields in declaration order. Release the view before the
    // lease unmaps the buffer and makes it available to the render thread.
    Mapped { view: wgpu::BufferView, stride: usize, _lease: Lease },
}

impl AsRef<[u8]> for Readback {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Packed(data) => data,
            Self::Mapped { view, .. } => view.as_ref(),
        }
    }
}

fn staging(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("filmcraft-yuv420-readback"),
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

fn nv12_stride(layout: &craft_gpu_yuv::FrameLayout) -> Option<usize> {
    let [y, uv] = layout.planes.as_slice() else { return None };
    let stride = u64::from(y.bytes_per_row);
    let rows = u64::from(layout.height);
    if layout.format != Format::Nv12
        || y.offset != 0
        || y.bytes_per_row != uv.bytes_per_row
        || uv.offset != stride.checked_mul(rows)?
        || layout.buffer_size != uv.offset.checked_add(stride.checked_mul(rows / 2)?)?
        || layout.buffer_size > u64::from(layout.width).checked_mul(rows)?.checked_mul(4)?
    {
        return None;
    }
    usize::try_from(stride).ok()
}

/// One set per renderer. A failed map retires the whole target so it can
/// never be overwritten by the next frame while the previous map is pending.
pub(super) struct Target {
    converter: Converter,
    planes: Planes,
    bindings: Option<Bindings>,
    backdrop_bindings: Option<Bindings>,
    // Device handoff never needs a host-readable copy of the planes.
    staging: Option<wgpu::Buffer>,
}

/// One pair per live accumulator or backdrop. Only renderer-owned scratch views.
/// A same-size replacement must rebind even when the plane layout still fits.
struct Bindings {
    accum: wgpu::TextureView,
    output: wgpu::TextureView,
    resolve: wgpu::BindGroup,
    source: craft_gpu_yuv::Source,
}

impl Target {
    fn new(device: &wgpu::Device, w: u32, h: u32, format: Format) -> Option<Self> {
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let converter = Converter::new(device, Conversion::new(format, Matrix::Bt709, Range::Limited));
        let target = converter.planes(device, w, h).map(|planes| Self { converter, planes, bindings: None, backdrop_bindings: None, staging: None });
        let errors = [crate::poll_now(validation.pop()), crate::poll_now(internal.pop())];
        if errors.iter().any(|e| !matches!(e, Some(None))) {
            log::warn!("{format:?} conversion unavailable on this device: {errors:?}");
            return None;
        }
        target.map_err(|e| log::warn!("{format:?} target unavailable: {e}")).ok()
    }

    fn key(&self) -> (u32, u32, Format) {
        let layout = self.planes.layout();
        (layout.width, layout.height, layout.format)
    }

    fn copy_to_staging(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder) -> Option<()> {
        if self.staging.is_none() {
            let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
            let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let buffer = staging(device, self.planes.layout().buffer_size);
            let errors = [crate::poll_now(oom.pop()), crate::poll_now(validation.pop()), crate::poll_now(internal.pop())];
            if errors.iter().any(|e| !matches!(e, Some(None))) {
                log::warn!("YUV420 staging buffer unavailable: {errors:?}");
                return None;
            }
            self.staging = Some(buffer);
        }
        self.planes.copy_to_buffer(enc, self.staging.as_ref()?, 0).ok()
    }

    fn map(&mut self, device: &wgpu::Device, submission: wgpu::SubmissionIndex, pool: Option<&Arc<Mutex<Pool>>>) -> Option<Readback> {
        let started = Instant::now();
        let buffer = self.staging.as_mut()?;
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let mapped = wait_for_planes(&rx, || {
            device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(crate::MAP_TIMEOUT) }).ok()?;
            Some(())
        });
        timing::add_map_wait(started.elapsed());
        mapped?;
        let started = Instant::now();
        let layout = self.planes.layout();
        let data = slice.get_mapped_range().ok()?;
        let bytes = layout.frame_bytes() as u64;
        if let Some(pool) = pool
            && let Some(stride) = nv12_stride(layout)
            && let Some(buffer) = pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(device, buffer)
        {
            timing::add_convert(started.elapsed());
            timing::yuv420_readback(layout.format, bytes, layout.buffer_size.saturating_sub(bytes));
            timing::nv12_mapped(layout.buffer_size);
            return Some(Readback::Mapped { view: data, stride, _lease: Lease { buffer, pool: Arc::downgrade(pool) } });
        }
        let mut frame = vec![0; layout.frame_bytes()];
        let result = layout.unpack(&data, &mut frame);
        drop(data);
        buffer.unmap();
        timing::add_convert(started.elapsed());
        result.ok()?;
        timing::yuv420_readback(layout.format, bytes, layout.buffer_size.saturating_sub(bytes));
        Some(Readback::Packed(frame))
    }
}

/// A different export worker may have dispatched this callback already. Only
/// poll our own submission when pending. Both waits share one timeout budget.
fn wait_for_planes<T>(rx: &std::sync::mpsc::Receiver<Result<(), T>>, poll: impl FnOnce() -> Option<()>) -> Option<()> {
    use std::sync::mpsc::TryRecvError;
    match rx.try_recv() {
        Ok(result) => {
            result.ok()?;
            timing::yuv420_map(false);
            Some(())
        }
        Err(TryRecvError::Disconnected) => None,
        Err(TryRecvError::Empty) => {
            timing::yuv420_map(true);
            let started = Instant::now();
            poll()?;
            rx.recv_timeout(crate::MAP_TIMEOUT.saturating_sub(started.elapsed())).ok()?.ok()
        }
    }
}

type MapNv12<T> = fn(bool, usize, Box<dyn AsRef<[u8]> + Send + Sync>) -> T;

/// A device handoff can decline before taking the pending plane copies.
/// The mapped callback receives the original linked state, stride and byte lease.
pub struct Nv12Handoff<T, F = fn(Nv12Pass<'_>) -> Option<T>> {
    pub device: F,
    pub mapped: MapNv12<T>,
}

/// Borrowed planes and pending conversion commands. The platform supplies a private
/// destination buffer on this device. Both plane copies precede its release.
pub struct Nv12Pass<'a> {
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    planes: &'a Planes,
    linked: bool,
    encoder: &'a mut Option<wgpu::CommandEncoder>,
    stride: u32,
}

impl<'a> Nv12Pass<'a> {
    pub fn linked(&self) -> bool {
        self.linked
    }
    pub fn device(&self) -> &'a wgpu::Device {
        self.device
    }
    pub fn queue(&self) -> &'a wgpu::Queue {
        self.queue
    }
    pub fn dimensions(&self) -> (u32, u32, u32) {
        let l = self.planes.layout();
        (l.width, l.height, self.stride)
    }
    pub fn copy(self, dst: &wgpu::Buffer) -> Result<wgpu::CommandBuffer, String> {
        let encoder = self.encoder.as_mut().ok_or("NV12 pass already consumed")?;
        self.planes.copy_to_buffer(encoder, dst, 0).map_err(|e| e.to_string())?;
        Ok(self.encoder.take().ok_or("NV12 pass already consumed")?.finish())
    }
}

// A CPU-planned base (for example a dissolve) is only the finished frame
// without a link. With a link it still needs the foreground and GPU resolve.
enum PlaneSource<'a> {
    Cpu(&'a filmcraft_render::Image),
    Composite(usize, usize),
}

fn plane_source(plan: &FramePlan, linked: bool) -> PlaneSource<'_> {
    match plan {
        FramePlan::Image(image) if !linked => PlaneSource::Cpu(image),
        FramePlan::Image(image) => PlaneSource::Composite(image.w, image.h),
        FramePlan::Layers { width, height, .. } | FramePlan::Composite { width, height, .. } => PlaneSource::Composite(*width, *height),
    }
}

impl ExportRenderer {
    /// A non-YUV draw can replace or hand off the output texture. Release its
    /// references while keeping the converter and plane allocations reusable.
    pub(super) fn release_yuv_bindings(&mut self) {
        if let Some(target) = &mut self.yuv420 {
            target.bindings = None;
            target.backdrop_bindings = None;
        }
    }

    /// A successful YUV draw must include the installed external composition.
    pub fn has_linear_filter(&self) -> bool {
        self.filter.is_some()
    }

    /// Packed Y, U, V planes of an opaque 8-bit SDR picture. The caller must
    /// check the output signal, geometry and encoder support before requesting.
    pub fn render_i420(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.packed_yuv420(Format::I420, project, seq, t, opts, sources)
    }

    /// Packed Y and interleaved CbCr planes of an opaque 8-bit SDR picture. The caller must
    /// check the output signal, geometry and encoder support before requesting.
    pub fn render_nv12(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.packed_yuv420(Format::Nv12, project, seq, t, opts, sources)
    }

    /// Opaque limited-range BT.709 NV12. Rows of both planes use the returned
    /// stride and the UV plane starts at stride * height. Drop the data after
    /// encoding to release its staging slot. A packed fallback has stride = width.
    pub fn render_nv12_mapped(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, usize, impl AsRef<[u8]> + Send + Sync + 'static + use<>)> {
        let (w, h, data) = self.render_yuv420((Format::Nv12, true), project, seq, t, opts, sources)?;
        let stride = match &data {
            Readback::Mapped { stride, .. } => *stride,
            Readback::Packed(_) => w,
        };
        Some((w, h, stride, data))
    }

    fn packed_yuv420(
        &mut self,
        format: Format,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        let (w, h, Readback::Packed(data)) = self.render_yuv420((format, false), project, seq, t, opts, sources)? else { return None };
        Some((w, h, data))
    }

    fn render_yuv420(
        &mut self,
        (format, mapped): (Format, bool),
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
    ) -> Option<(usize, usize, Readback)> {
        if self.failed() {
            timing::yuv420_miss(format);
            return None;
        }
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        // Layer exhaustion can still produce an already rendered CPU image
        // after the inexpensive CPU-frame check. Preserve it without another
        // pass through the planner or an upload just to convert pixel format.
        if let PlaneSource::Cpu(img) = plane_source(&plan, self.filter.is_some()) {
            return Some((img.w, img.h, self.cpu_planes(img, format)?));
        }
        let result = self.draw_yuv420(&plan, format, mapped, t);
        if result.is_none() {
            timing::yuv420_miss(format);
        }
        result
    }

    fn cpu_planes(&self, img: &filmcraft_render::Image, format: Format) -> Option<Readback> {
        timing::yuv420_miss(format);
        timing::cpu_plan();
        let (w, h) = (u32::try_from(img.w).ok()?, u32::try_from(img.h).ok()?);
        let conversion = Conversion::new(format, Matrix::Bt709, Range::Limited);
        let started = Instant::now();
        let planes = craft_gpu_yuv::cpu::convert(&img.over_black_rgba8(), w, h, conversion, w, h).ok()?;
        timing::add_convert(started.elapsed());
        Some(Readback::Packed(planes))
    }

    fn convert_planes(&mut self, plan: &FramePlan, format: Format, tick: Tick) -> Option<(Target, wgpu::CommandEncoder)> {
        let PlaneSource::Composite(w, h) = plane_source(plan, self.filter.is_some()) else { return None };
        let (w, h) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
        let c = &mut self.compositor;
        // Check the conversion target before recording any compositing work.
        let mut target = match self.yuv420.take() {
            Some(target) if target.key() == (w, h, format) => target,
            _ => {
                self.nv12_pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner).resize(0);
                Target::new(&c.device, w, h, format)?
            }
        };
        let mut enc = if let Some(filter) = self.filter.as_mut() {
            if matches!(plan, FramePlan::Image(_)) {
                timing::cpu_plan();
            }
            let start = Instant::now();
            let mut result = Err("missing composition".to_string());
            timing::render(c, |c| result = filter(c, plan, tick));
            result.map_err(|e| log::error!("Linked export failed: {e}")).ok()?;
            timing::linked(start.elapsed());
            c.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("filmcraft-yuv420-export") })
        } else {
            c.encode_export(plan, None)
        };
        let (_, view, size) = c.output.as_ref()?;
        if *size != (w, h) {
            return None;
        }
        let (_, accum, _) = c.accum.as_ref()?;
        // LinkedFrame::overlay swaps accumulator and backdrop after each draw.
        // Keep only pairs still owned by this compositor and this output view.
        for pair in [target.bindings.take(), target.backdrop_bindings.take()].into_iter().flatten() {
            if pair.output != *view {
                continue;
            }
            if pair.accum == *accum {
                target.bindings = Some(pair);
            } else if c.backdrop.as_ref().is_some_and(|(_, backdrop, _)| pair.accum == *backdrop) {
                target.backdrop_bindings = Some(pair);
            }
        }
        let reused = target.bindings.is_some();
        let bindings = target.bindings.get_or_insert_with(|| Bindings {
            accum: accum.clone(),
            output: view.clone(),
            resolve: c.export_resolve_binding(accum),
            source: target.converter.bind(&c.device, view),
        });
        c.draw_export_resolve(&mut enc, view, &bindings.resolve);
        target.converter.draw(&mut enc, &bindings.source, &target.planes).ok()?;
        timing::yuv420_bindings(reused);
        Some((target, enc))
    }

    /// Hand off NV12 on the render device, without mapping either plane.
    pub fn render_nv12_device<T>(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
        handoff: impl FnOnce(Nv12Pass<'_>) -> Option<T>,
    ) -> Option<(usize, usize, T)> {
        if self.failed() {
            return None;
        }
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        self.handoff_nv12(&plan, t, handoff, None)
    }

    /// Mapping on a declined device import must not run a linked filter twice.
    pub fn render_nv12_or_mapped<T>(
        &mut self,
        project: &Project,
        seq: ItemId,
        t: Tick,
        opts: RenderOptions,
        sources: &dyn SourceProvider,
        handoff: Nv12Handoff<T, impl FnOnce(Nv12Pass<'_>) -> Option<T>>,
    ) -> Option<(usize, usize, T)> {
        if self.failed() {
            return None;
        }
        let plan = plan_frame(project, seq, t, opts, self.caps(), sources);
        if let PlaneSource::Cpu(img) = plane_source(&plan, self.filter.is_some()) {
            let bytes = self.cpu_planes(img, Format::Nv12)?;
            return Some((img.w, img.h, (handoff.mapped)(false, img.w, Box::new(bytes))));
        }
        self.handoff_nv12(&plan, t, handoff.device, Some(handoff.mapped))
    }

    fn handoff_nv12<T>(
        &mut self,
        plan: &FramePlan,
        t: Tick,
        handoff: impl FnOnce(Nv12Pass<'_>) -> Option<T>,
        mapped: Option<MapNv12<T>>,
    ) -> Option<(usize, usize, T)> {
        let started = Instant::now();
        let (target, enc) = self.convert_planes(plan, Format::Nv12, t)?;
        let (w, h, _) = target.key();
        let c = &self.compositor;
        let linked = self.filter.is_some();
        let mut pending = Some(enc);
        let data = nv12_stride(target.planes.layout())
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|stride| handoff(Nv12Pass { device: &c.device, queue: &c.queue, planes: &target.planes, stride, linked, encoder: &mut pending }))
            // A callback that skipped copy() cannot have received this frame.
            .filter(|_| pending.is_none());
        // Only an untouched command encoder can be submitted to the fallback.
        // Once copy() takes it, the platform owns completion and any late map.
        if data.is_none()
            && let (Some(map), Some(enc)) = (mapped, pending)
        {
            let (w, h, bytes) = self.read_planes(target, enc, true, started)?;
            let stride = match &bytes {
                Readback::Mapped { stride, .. } => *stride,
                Readback::Packed(_) => w,
            };
            return Some((w, h, map(linked, stride, Box::new(bytes))));
        }
        timing::add_submit(started.elapsed());
        self.yuv420 = Some(target);
        let data = data?;
        if self.failed() {
            return None;
        }
        timing::add_frame();
        Some((w as usize, h as usize, data))
    }

    fn draw_yuv420(&mut self, plan: &FramePlan, format: Format, mapped: bool, t: Tick) -> Option<(usize, usize, Readback)> {
        let started = Instant::now();
        let (target, enc) = self.convert_planes(plan, format, t)?;
        self.read_planes(target, enc, mapped, started)
    }

    fn read_planes(&mut self, mut target: Target, mut enc: wgpu::CommandEncoder, mapped: bool, started: Instant) -> Option<(usize, usize, Readback)> {
        let (w, h, _) = target.key();
        let c = &mut self.compositor;
        target.copy_to_staging(&c.device, &mut enc)?;
        let submission = c.queue.submit([enc.finish()]);
        timing::add_submit(started.elapsed());
        let data = target.map(&c.device, submission, mapped.then_some(&self.nv12_pool))?;
        c.note_readback_bytes(target.planes.layout().frame_bytes() as u64);
        if self.failed() {
            return None;
        }
        self.yuv420 = Some(target);
        timing::add_frame();
        Some((w as usize, h as usize, data))
    }
}

#[test]
fn completed_plane_maps_do_not_poll_another_frame() {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(Ok(())).unwrap();
    assert!(wait_for_planes(&rx, || panic!("already mapped")).is_some());
    tx.send(Err(())).unwrap();
    assert!(wait_for_planes(&rx, || panic!("already failed")).is_none());
    assert!(wait_for_planes(&rx, || None).is_none());
    assert!(wait_for_planes(&rx, || tx.send(Ok(())).ok()).is_some());
    drop(tx);
    assert!(wait_for_planes(&rx, || panic!("disconnected")).is_none());
}

#[test]
fn cpu_planned_images_still_require_the_linked_foreground() {
    let image = FramePlan::Image(filmcraft_render::Image::new(16, 8));
    assert!(matches!(plane_source(&image, false), PlaneSource::Cpu(_)));
    assert!(matches!(plane_source(&image, true), PlaneSource::Composite(16, 8)));
}

#[test]
fn yuv_bindings_follow_same_size_view_replacements() {
    let Some(mut renderer) = ExportRenderer::new() else {
        assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required YUV test could not initialize the export renderer");
        eprintln!("SKIPPED (GPU YUV bindings): no adapter");
        return;
    };
    let black = FramePlan::Layers { width: 16, height: 16, layers: Vec::new() };
    let white = FramePlan::Layers {
        width: 16,
        height: 16,
        layers: vec![crate::PlanLayer::new(
            Arc::new(filmcraft_frame::VideoFrame::rgba_f32(16, 16, vec![1.0; 16 * 16 * 4])),
            filmcraft_geom::Affine::IDENTITY,
            1.0,
            filmcraft_render::Blend::Normal,
        )],
    };
    let draw = |r: &mut ExportRenderer, plan: &FramePlan| {
        let (_, _, bytes) = r.draw_yuv420(plan, Format::Nv12, false, Tick::ZERO).expect("GPU NV12");
        let bindings = r.yuv420.as_ref().and_then(|t| t.bindings.as_ref()).expect("resolve and conversion");
        (bindings.resolve.clone(), bytes.as_ref()[0])
    };
    let (initial, dark) = draw(&mut renderer, &black);
    let (reused, bright) = draw(&mut renderer, &white);
    assert_eq!(reused, initial);
    assert!(bright > dark);
    renderer.compositor.output = None;
    let (rebound, luma) = draw(&mut renderer, &black);
    assert_ne!(rebound, initial);
    assert_eq!(luma, dark);
    renderer.compositor.accum = None;
    let (next, luma) = draw(&mut renderer, &white);
    assert_ne!(next, rebound);
    assert_eq!(luma, bright);

    // A transparent linked foreground keeps the video pixels but swaps
    // accumulator and backdrop every frame. Reuse both bindings with fresh video.
    let transparent = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linked transparent foreground"),
        size: 16 * 16 * 16,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    renderer.set_linear_filter(move |c, plan, _| {
        assert!(c.prepare_linked_frame(plan).unwrap().overlay(&transparent));
        Ok(())
    });
    let (other, luma) = draw(&mut renderer, &black);
    assert_ne!(other, next);
    assert_eq!(luma, dark);
    assert_eq!(draw(&mut renderer, &black), (next, dark));
    assert_eq!(draw(&mut renderer, &white), (other, bright));

    // The CPU planner can supply a black base. The opaque linked foreground
    // must reach both packed and mapped planes, never just the base.
    let foreground = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linked opaque foreground"),
        size: 16 * 16 * 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    renderer.compositor.queue.write_buffer(&foreground, 0, bytemuck::cast_slice(&[1.0f32; 16 * 16 * 4]));
    renderer.set_linear_filter(move |c, plan, _| {
        assert!(c.prepare_linked_frame(plan).unwrap().overlay(&foreground));
        Ok(())
    });
    let base = FramePlan::Image(filmcraft_render::Image::new(16, 16));
    assert_eq!(draw(&mut renderer, &base).1, bright);
    let (_, _, planes) = renderer.draw_yuv420(&base, Format::I420, false, Tick::ZERO).unwrap();
    assert_eq!(planes.as_ref()[0], bright);
    let (_, _, mapped) = renderer.draw_yuv420(&base, Format::Nv12, true, Tick::ZERO).unwrap();
    assert_eq!(mapped.as_ref()[0], bright);
}

#[test]
fn nv12_device_handoff_defers_staging_until_first_readback() {
    let Some(mut renderer) = ExportRenderer::new() else {
        assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required NV12 test could not initialize the export renderer");
        eprintln!("SKIPPED (GPU NV12): no adapter");
        return;
    };
    let plan = FramePlan::Layers { width: 320, height: 180, layers: Vec::new() };
    let handoff = |pass: Nv12Pass<'_>| {
        let queue = pass.queue();
        let dst = pass.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-nv12-device-destination"),
            size: pass.planes.layout().buffer_size,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Some(queue.submit([pass.copy(&dst).expect("device copy")]))
    };
    renderer.handoff_nv12(&plan, Tick::ZERO, handoff, None).expect("device handoff");
    assert!(renderer.yuv420.as_ref().expect("retained target").staging.is_none());

    let (_, _, first) = renderer.draw_yuv420(&plan, Format::Nv12, false, Tick::ZERO).expect("first readback");
    let staging = renderer.yuv420.as_ref().and_then(|t| t.staging.clone()).expect("readback buffer");
    let (_, _, next) = renderer.draw_yuv420(&plan, Format::Nv12, false, Tick::ZERO).expect("second readback");
    assert_eq!(renderer.yuv420.as_ref().and_then(|t| t.staging.as_ref()), Some(&staging));
    assert_eq!(first.as_ref(), next.as_ref());

    // A premature success must leave the original conversion available to the fallback.
    assert!(renderer.handoff_nv12(&plan, Tick::ZERO, |_| Some(()), None).is_none());
    let (_, _, bytes) = renderer
        .handoff_nv12(
            &plan,
            Tick::ZERO,
            |_| Some(Vec::new()),
            Some(|_, stride, mapped| mapped.as_ref().as_ref().chunks_exact(stride).flat_map(|row| row[..320].iter().copied()).collect()),
        )
        .expect("untouched encoder falls back to mapped NV12");
    assert_eq!(bytes, first.as_ref());
}
