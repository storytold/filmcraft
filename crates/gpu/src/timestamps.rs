//! Optional device time of layer raster passes. Mapping completes during normal
//! queue progress, with no additional polls, blocking waits or pixel copies.
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

const QUERIES: u32 = 128;
static EXPORT: OnceLock<Arc<Totals>> = OnceLock::new();
static FOREGROUND: OnceLock<Arc<Totals>> = OnceLock::new();

#[derive(Default)]
struct Totals {
    passes: AtomicU64,
    ns: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
    pending: AtomicU64,
    bytes: AtomicU64,
    gaps: Gaps,
    next_preview: AtomicU64,
    skipped_frames: AtomicU64,
}

#[derive(Clone, Copy)]
struct Span {
    frame: u64,
    start: u64,
    end: u64,
}

#[derive(Default)]
struct Gaps {
    recent: Mutex<[Option<Span>; 4]>,
    count: AtomicU64,
    ns: AtomicU64,
    max_ns: AtomicU64,
}

impl Gaps {
    // Either neighbour can finish first. Match each edge once, on arrival of
    // the second endpoint. Lost, truncated or very late frames leave holes.
    fn record(&self, span: Span, period: f64) {
        let Ok(mut recent) = self.recent.try_lock() else { return };
        let index = span.frame as usize % recent.len();
        if recent[index].is_some_and(|s| s.frame >= span.frame) {
            return;
        }
        for &other in recent.iter().flatten() {
            let (a, b) = if other.frame < span.frame { (other, span) } else { (span, other) };
            if b.frame - a.frame == 1
                && let Some(ticks) = b.start.checked_sub(a.end)
            {
                let ns = (ticks as f64 * period).round() as u64;
                self.ns.fetch_add(ns, Relaxed);
                self.max_ns.fetch_max(ns, Relaxed);
                self.count.fetch_add(1, Release);
            }
        }
        recent[index] = Some(span);
    }
}

pub(crate) fn enabled() -> bool {
    std::env::var("CRAFT_GPU_TRACE_MS").is_ok_and(|v| v.parse::<u64>().is_ok())
}

pub(crate) fn counters(v: &mut Vec<(&'static str, u64)>) {
    let Some(t) = EXPORT.get() else { return };
    let count = t.passes.load(Acquire);
    v.extend([
        ("gpuLayerPasses", count),
        ("gpuLayerSkipped", t.skipped.load(Relaxed)),
        ("gpuLayerFailed", t.failed.load(Relaxed)),
        ("gpuLayerPending", t.pending.load(Relaxed)),
        ("gpuTimestampBytes", t.bytes.load(Relaxed)),
    ]);
    if count > 0 {
        v.push(("gpuLayerNs", t.ns.load(Relaxed)));
    }
    if let Some(t) = FOREGROUND.get() {
        let count = t.passes.load(Acquire);
        v.extend([
            ("gpuForegroundPasses", count),
            ("gpuForegroundSkipped", t.skipped.load(Relaxed)),
            ("gpuForegroundFailed", t.failed.load(Relaxed)),
            ("gpuForegroundPending", t.pending.load(Relaxed)),
            ("gpuForegroundTimestampBytes", t.bytes.load(Relaxed)),
        ]);
        if count > 0 {
            v.push(("gpuForegroundNs", t.ns.load(Relaxed)));
        }
    }
}

struct Slot {
    buffer: wgpu::Buffer,
    busy: Arc<AtomicBool>,
}

// A conversion or device handoff can discard the command buffer. The map
// callback then drops without running, and its slot must still be reusable.
struct Pending {
    busy: Arc<AtomicBool>,
    totals: Arc<Totals>,
    passes: u64,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.totals.pending.fetch_sub(self.passes, Relaxed);
        self.busy.store(false, Release);
    }
}

pub(crate) struct Clock {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: [Slot; 3],
    period: f64,
    totals: Arc<Totals>,
    preview: bool,
}

impl Clock {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        Self::create(device, queue, false)
    }

    pub(crate) fn preview(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        Self::create(device, queue, true)
    }

    /// A separate query set and mapping ring for each writer. Shared frame
    /// numbers keep preview gaps meaningful across a change of compositor.
    pub(crate) fn playback_worker(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !self.preview {
            return None;
        }
        let mut worker = Self::preview(device, queue)?;
        worker.totals.clone_from(&self.totals);
        Some(worker)
    }

    fn create(device: &wgpu::Device, queue: &wgpu::Queue, preview: bool) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) || !enabled() {
            return None;
        }
        let period = f64::from(queue.get_timestamp_period());
        if !period.is_finite() || period <= 0.0 {
            return None;
        }
        let label = Some(if preview { "preview layer timestamps" } else { "export layer timestamps" });
        let set = device.create_query_set(&wgpu::QuerySetDescriptor { label, ty: wgpu::QueryType::Timestamp, count: QUERIES });
        let buffer = |usage| device.create_buffer(&wgpu::BufferDescriptor { label, size: u64::from(QUERIES) * 8, usage, mapped_at_creation: false });
        let resolve = buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC);
        let slots = std::array::from_fn(|_| Slot {
            buffer: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            busy: Arc::new(AtomicBool::new(false)),
        });
        let totals = if preview { Arc::default() } else { EXPORT.get_or_init(Arc::default).clone() };
        Some(Self { set, resolve, slots, period, totals, preview })
    }

    pub(crate) fn skip_preview(&self) {
        if self.preview {
            self.totals.next_preview.fetch_add(1, Relaxed);
            self.totals.skipped_frames.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn preview_counters(&self) -> Vec<(&'static str, u64)> {
        if !self.preview {
            return Vec::new();
        }
        let t = &self.totals;
        vec![
            ("previewLayerPasses", t.passes.load(Acquire)),
            ("previewLayerNs", t.ns.load(Relaxed)),
            ("previewLayerSkipped", t.skipped.load(Relaxed)),
            ("previewLayerFailed", t.failed.load(Relaxed)),
            ("previewLayerPending", t.pending.load(Relaxed)),
            ("previewTimestampBytes", t.bytes.load(Relaxed)),
            ("previewGapCount", t.gaps.count.load(Acquire)),
            ("previewGapNs", t.gaps.ns.load(Relaxed)),
            ("previewGapMaxNs", t.gaps.max_ns.load(Relaxed)),
            ("previewFramesSkipped", t.skipped_frames.load(Relaxed)),
        ]
    }
}

/// A compositor has a single writer. A pending mapping owns its slot until unmap.
pub(crate) struct Batch<'a> {
    clock: Option<&'a Clock>,
    totals: Option<&'a Arc<Totals>>,
    slot: Option<&'a Slot>,
    used: u32,
    preview_frame: Option<u64>,
}

impl<'a> Batch<'a> {
    pub(crate) fn new(clock: Option<&'a Clock>, preview: bool) -> Self {
        let clock = clock.filter(|c| c.preview == preview);
        let preview_frame = clock.filter(|c| c.preview).map(|c| c.totals.next_preview.fetch_add(1, Relaxed));
        let slot = clock.and_then(|c| c.slots.iter().find(|s| !s.busy.load(Acquire)));
        Self { clock, slot, used: 0, preview_frame, totals: clock.map(|c| &c.totals) }
    }

    /// The preceding video pass has submitted its query resolve. Reuse the
    /// same bounded ring, reporting the blend separately from video layers.
    pub(crate) fn foreground(clock: Option<&'a Clock>) -> Self {
        let mut batch = Self::new(clock, false);
        batch.totals = batch.clock.map(|_| FOREGROUND.get_or_init(Arc::default));
        batch
    }

    pub(crate) fn writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let (clock, totals) = self.clock.zip(self.totals)?;
        if self.slot.is_none() || self.used >= QUERIES {
            totals.skipped.fetch_add(1, Relaxed);
            if self.preview_frame.take().is_some() {
                totals.skipped_frames.fetch_add(1, Relaxed);
            }
            return None;
        }
        let first = self.used;
        self.used += 2;
        Some(wgpu::RenderPassTimestampWrites { query_set: &clock.set, beginning_of_pass_write_index: Some(first), end_of_pass_write_index: Some(first + 1) })
    }

    pub(crate) fn record(self, enc: &mut wgpu::CommandEncoder) {
        let (Some(clock), Some(slot), Some(totals)) = (self.clock, self.slot.filter(|_| self.used > 0), self.totals) else {
            return;
        };
        let len = u64::from(self.used) * 8;
        enc.resolve_query_set(&clock.set, 0..self.used, &clock.resolve, 0);
        enc.copy_buffer_to_buffer(&clock.resolve, 0, &slot.buffer, 0, len);
        let period = clock.period;
        let buf = slot.buffer.clone();
        slot.busy.store(true, Release);
        let passes = len / 16;
        let pending = Pending { busy: slot.busy.clone(), totals: totals.clone(), passes };
        let frame = self.preview_frame;
        pending.totals.pending.fetch_add(passes, Relaxed);
        enc.map_buffer_on_submit(&slot.buffer, wgpu::MapMode::Read, ..len, move |status| {
            let t = &pending.totals;
            t.bytes.fetch_add(len, Relaxed);
            let mut good = 0;
            let (mut start, mut end) = (0, 0);
            if status.is_ok() {
                if let Ok(data) = buf.slice(..len).get_mapped_range() {
                    for pair in data.as_chunks::<16>().0 {
                        let [a, b] = bytemuck::pod_read_unaligned::<[u64; 2]>(pair);
                        if let Some(ticks) = b.checked_sub(a) {
                            if good == 0 {
                                start = a;
                            }
                            end = b;
                            t.ns.fetch_add((ticks as f64 * period).round() as u64, Relaxed);
                            good += 1;
                        }
                    }
                }
                buf.unmap();
            }
            if let Some(frame) = frame
                && good == passes
                && end >= start
            {
                t.gaps.record(Span { frame, start, end }, period);
            }
            t.failed.fetch_add(passes - good, Relaxed);
            t.passes.fetch_add(good, Release);
            drop(pending);
        });
    }
}

#[test]
fn discarded_export_draw_keeps_previous_pixels_and_releases_timestamp_slot() {
    use crate::{Blend, FramePlan, GpuCompositor, PlanLayer, VideoFrame};
    use filmcraft_geom::Affine;

    let Some((device, queue)) = crate::blend_tests::device() else { return };
    let mut gpu = GpuCompositor::new(&device, &queue);
    gpu.layer_clock = Clock::new(&device, &queue);
    let picture = |opacity| {
        let frame = Arc::new(VideoFrame::rgba_f32(2, 2, vec![1.0; 16]));
        let layer = PlanLayer::new(frame, Affine::IDENTITY, opacity, Blend::Normal);
        FramePlan::Layers { width: 2, height: 2, layers: vec![layer] }
    };
    let initial = gpu.render_export_prepared(&picture(0.25), None).unwrap();
    // Both abandoning a conversion and declining a completed device copy
    // must release the optional query slot without submitting the draw.
    drop(gpu.encode_export(&picture(0.5), None));
    drop(gpu.encode_export(&picture(0.75), None).finish());
    assert_eq!(gpu.read_accumulator().unwrap(), initial);
    if let Some(clock) = &gpu.layer_clock {
        assert!(clock.slots.iter().all(|slot| !slot.busy.load(Acquire)));
    }
    let next = gpu.render_export_prepared(&picture(1.0), None).unwrap();
    assert!(next.2[0] > initial.2[0]);
}
