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
}

struct Slot {
    buffer: wgpu::Buffer,
    busy: Arc<AtomicBool>,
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
    slot: Option<&'a Slot>,
    used: u32,
    preview_frame: Option<u64>,
}

impl<'a> Batch<'a> {
    pub(crate) fn new(clock: Option<&'a Clock>, preview: bool) -> Self {
        let clock = clock.filter(|c| c.preview == preview);
        let preview_frame = clock.filter(|c| c.preview).map(|c| c.totals.next_preview.fetch_add(1, Relaxed));
        let slot = clock.and_then(|c| c.slots.iter().find(|s| !s.busy.load(Acquire)));
        Self { clock, slot, used: 0, preview_frame }
    }

    pub(crate) fn writes(&mut self) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        let clock = self.clock?;
        if self.slot.is_none() || self.used >= QUERIES {
            clock.totals.skipped.fetch_add(1, Relaxed);
            if self.preview_frame.take().is_some() {
                clock.totals.skipped_frames.fetch_add(1, Relaxed);
            }
            return None;
        }
        let first = self.used;
        self.used += 2;
        Some(wgpu::RenderPassTimestampWrites { query_set: &clock.set, beginning_of_pass_write_index: Some(first), end_of_pass_write_index: Some(first + 1) })
    }

    pub(crate) fn submit(self, queue: &wgpu::Queue, mut enc: wgpu::CommandEncoder) {
        let (Some(clock), Some(slot)) = (self.clock, self.slot.filter(|_| self.used > 0)) else {
            queue.submit([enc.finish()]);
            return;
        };
        let len = u64::from(self.used) * 8;
        enc.resolve_query_set(&clock.set, 0..self.used, &clock.resolve, 0);
        enc.copy_buffer_to_buffer(&clock.resolve, 0, &slot.buffer, 0, len);
        queue.submit([enc.finish()]);
        let period = clock.period;
        let buf = slot.buffer.clone();
        let busy = slot.busy.clone();
        busy.store(true, Release);
        let passes = len / 16;
        let t = clock.totals.clone();
        let frame = self.preview_frame;
        t.pending.fetch_add(passes, Relaxed);
        t.bytes.fetch_add(len, Relaxed);
        slot.buffer.slice(..len).map_async(wgpu::MapMode::Read, move |status| {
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
            t.pending.fetch_sub(passes, Relaxed);
            busy.store(false, Release);
        });
    }
}
