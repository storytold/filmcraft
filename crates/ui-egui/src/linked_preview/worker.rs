//! Submit both FilmCraft passes on the composition thread. Only that thread
//! touches its private accumulator. The monitor receives an immutable view.
use crate::frames::GpuPlan;
use crate::link::{self, Client};
use eframe::wgpu::TextureView;
use filmcraft_frame::PixelData;
use filmcraft_gpu::GpuCompositor;
use filmcraft_render::plan::FramePlan;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use std::time::Instant;

pub(super) type Output = Arc<OnceLock<TextureView>>;

// The two working images charged to preview cover the UI and worker
// accumulators and the displayed and queued RGBA8 views. A backdrop or
// effect chain would need more scratch. Keep those on the foreground path.
pub(super) fn size(plan: &FramePlan, budget: impl FnOnce() -> usize) -> Option<(u32, u32)> {
    let FramePlan::Layers { width, height, layers } = plan else { return None };
    if layers.is_empty() {
        return None;
    }
    let mut uploads = 0usize;
    for layer in layers {
        if layer.fx.is_some() || layer.blend.reads_destination() {
            return None;
        }
        match &layer.frame.data {
            PixelData::Nv12(surface) if surface.has_gpu_views() => {}
            PixelData::Yuv8 { .. } => {
                // Charge four full planes even for subsampled sources. Two
                // queued pictures combined may use at most half the headroom.
                let pixels = (layer.frame.width as usize).checked_mul(layer.frame.height as usize)?;
                uploads = uploads.checked_add(pixels.checked_mul(4)?)?;
            }
            _ => return None,
        }
    }
    if uploads > 0 && uploads > budget() / 4 {
        return None;
    }
    Some((u32::try_from(*width).ok()?, u32::try_from(*height).ok()?))
}

const FIELDS: [&str; 6] = ["planeUploads", "reusedUploads", "readbacks", "readbackBytes", "uploadedBytes", "residentNv12Layers"];
fn counters(g: &GpuCompositor) -> [u64; 6] {
    let (reads, bytes) = g.readback_stats();
    [g.plane_uploads, g.upload_hits, reads, bytes, g.uploaded_bytes, g.resident_layers]
}

#[derive(Default)]
pub(super) struct Totals {
    transfers: [AtomicU64; 6],
    inputs: AtomicU64,
    outputs: AtomicU64,
    write_ns: AtomicU64,
    finish_ns: AtomicU64,
}
impl Totals {
    pub(super) fn report(&self, gpu: &mut Value) {
        let mut v = json!({"inputs":self.inputs.load(Relaxed),"outputs":self.outputs.load(Relaxed),
            "inputSubmitNs":self.write_ns.load(Relaxed),"displaySubmitNs":self.finish_ns.load(Relaxed)});
        for (name, value) in FIELDS.into_iter().zip(&self.transfers) {
            let count = value.load(Relaxed);
            v[name] = json!(count);
            gpu[name] = json!(gpu[name].as_u64().unwrap_or_default().saturating_add(count));
        }
        gpu["linkedPreview"]["worker"] = v;
    }
}

pub(super) struct Renderer {
    compositor: Arc<Mutex<GpuCompositor>>,
    totals: Arc<Totals>,
}
impl Renderer {
    pub(super) fn new(monitor: &GpuCompositor, totals: Arc<Totals>) -> Self {
        Self { compositor: Arc::new(Mutex::new(monitor.playback_worker())), totals }
    }

    pub(super) fn submit(&self, client: &mut Client, tick: i64, revision: u64, size: (u32, u32), plan: Arc<GpuPlan>) -> link::Result<Output> {
        let output = Output::default();
        let result = output.clone();
        let input = self.compositor.clone();
        let display = self.compositor.clone();
        let written = self.totals.clone();
        let finished = self.totals.clone();
        client.begin_preview_on_worker(
            tick,
            revision,
            size,
            Box::new(move |buffer| {
                let Ok(mut g) = input.try_lock() else { return false };
                let start = Instant::now();
                let before = counters(&g);
                let actual = g.render_linear_prepared(&plan.plan, Some(&plan.prepared), buffer);
                for ((total, old), new) in written.transfers.iter().zip(before).zip(counters(&g)) {
                    total.fetch_add(new.saturating_sub(old), Relaxed);
                }
                written.write_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
                written.inputs.fetch_add(1, Relaxed);
                actual == Some(size)
            }),
            Box::new(move |buffer| {
                let Ok(mut g) = display.try_lock() else { return false };
                let start = Instant::now();
                let Some(view) = g.display_playback_buffer(size.0, size.1, buffer) else { return false };
                finished.finish_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
                finished.outputs.fetch_add(1, Relaxed);
                result.set(view).is_ok()
            }),
        )?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, FramePlan, PixelData, size};
    use filmcraft_frame::{Chroma, VideoFrame};
    use filmcraft_geom::Affine;
    use filmcraft_render::{Blend, plan::PlanLayer};

    #[test]
    fn upload_limit_counts_source_pixels_even_when_the_monitor_is_small() {
        let plan = |side: u32| {
            let frame = VideoFrame {
                width: side,
                height: side,
                data: PixelData::Yuv8 { planes: std::array::from_fn(|_| Arc::new(vec![128; (side * side) as usize])), chroma: Chroma::C444, alpha: None },
                color: filmcraft_color::ColorInfo::REC709,
                par: (1, 1),
                pts: Default::default(),
            };
            FramePlan::Layers { width: 4, height: 4, layers: vec![PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal)] }
        };
        let room = || 4096;
        assert!(size(&plan(4), room).is_some());
        assert!(size(&plan(64), room).is_none());
        assert!(size(&plan(64), || 1024 * 1024).is_some());
        assert!(size(&plan(4), || 0).is_none());
    }
}
