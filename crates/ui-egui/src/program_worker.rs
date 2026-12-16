//! Prepare the next Program pictures on the monitor's device. The audio clock
//! still selects the exact frame to display. No queue waits on the UI thread.
use crate::frames::{FrameKey, FrameServer, Target};
use filmcraft_gpu::GpuCompositor;
use filmcraft_render::plan::FramePlan;
use std::sync::{Arc, Mutex, PoisonError, Weak, atomic::Ordering, mpsc};
use std::time::Instant;

pub(crate) struct Picture {
    pub view: eframe::wgpu::TextureView,
    pub size: (u32, u32),
}

#[derive(Clone, Copy, PartialEq)]
struct Window {
    due: FrameKey,
    last: i64,
    epoch: u64,
}

impl Window {
    fn contains(self, k: FrameKey) -> bool {
        k.frame <= self.last && k.frame > self.due.frame && k.frame.abs_diff(self.due.frame) <= 2 && k == FrameKey { frame: k.frame, ..self.due }
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Counts {
    pub rendered: u64,
    pub used: u64,
    pub discarded: u64,
    pub rejected: u64,
    pub submit_ns: u64,
    pub uploads: u64,
    pub bytes: u64,
    pub hits: u64,
    pub reads: u64,
    pub read_bytes: u64,
    pub layers: u64,
}

struct State<T> {
    window: Option<Window>,
    generation: u64,
    ready: Vec<(FrameKey, T)>,
    skipped: Vec<FrameKey>,
    stop: bool,
    counts: Counts,
}

impl<T> Default for State<T> {
    fn default() -> Self {
        Self { window: None, generation: 0, ready: Vec::new(), skipped: Vec::new(), stop: false, counts: Counts::default() }
    }
}

impl<T> State<T> {
    fn advance(&mut self, next: Option<Window>) -> Option<T> {
        if self.window == next {
            return None;
        }
        let continuous = self.window.zip(next).is_some_and(|(a, b)| a.epoch == b.epoch && (a.due == b.due || a.contains(b.due)));
        if !continuous {
            self.generation = self.generation.wrapping_add(1);
        }
        self.window = next;
        let found = next.filter(|_| continuous).and_then(|w| self.ready.iter().position(|(k, _)| *k == w.due));
        let result = found.map(|i| self.ready.swap_remove(i).1);
        self.counts.used += u64::from(result.is_some());
        let keep = |k| continuous && next.is_some_and(|w| w.contains(k));
        self.skipped.retain(|&k| keep(k));
        let before = self.ready.len();
        self.ready.retain(|(k, _)| keep(*k));
        self.counts.discarded += (before - self.ready.len()) as u64;
        result
    }

    fn next(&self) -> Option<(u64, FrameKey)> {
        let w = self.window?;
        for offset in 1..=2 {
            let key = FrameKey { frame: w.due.frame.checked_add(offset)?, ..w.due };
            if w.contains(key) && !self.skipped.contains(&key) && !self.ready.iter().any(|(k, _)| *k == key) {
                return Some((self.generation, key));
            }
        }
        None
    }

    fn wants(&self, generation: u64, key: FrameKey) -> bool {
        generation == self.generation && self.window.is_some_and(|w| w.contains(key))
    }

    fn publish(&mut self, generation: u64, key: FrameKey, value: T) {
        self.counts.rendered += 1;
        if self.wants(generation, key) { self.ready.push((key, value)) } else { self.counts.discarded += 1 }
    }
}

// One accumulator, possible backdrop, two predictions and the previously
// displayed output. The FX pool shares its scratch textures by size.
fn fits(plan: &FramePlan, max: u32, effect_limit: u32, budget: usize) -> bool {
    let FramePlan::Layers { width, height, layers } = plan else { return false };
    if layers.is_empty() || plan.max_side() > max as usize {
        return false;
    }
    let mut bytes = width.saturating_mul(*height).saturating_mul(28);
    let mut sizes = Vec::new();
    for layer in layers {
        let filmcraft_frame::PixelData::Nv12(surface) = &layer.frame.data else { return false };
        if !surface.has_gpu_views() {
            return false;
        }
        if let Some(fx) = &layer.fx {
            // The foreground compositor can fall back to a CPU working
            // image. Never map a decoder surface for speculative playback.
            if effect_limit == 0 || fx.size.0.max(fx.size.1) > effect_limit {
                return false;
            }
            if sizes.contains(&fx.size) {
                continue;
            }
            sizes.push(fx.size);
            bytes = bytes.saturating_add((fx.size.0 as usize).saturating_mul(fx.size.1 as usize).saturating_mul(48));
        }
    }
    bytes <= budget / 2
}

type Shared = Arc<Mutex<State<Picture>>>;
pub(crate) struct Worker {
    state: Shared,
    wake: mpsc::SyncSender<()>,
}

impl Worker {
    pub fn start(gpu: &crate::GpuState, frames: &Arc<FrameServer>) -> Option<Self> {
        let state = Shared::default();
        let (wake, rx) = mpsc::sync_channel(1);
        let shared = state.clone();
        let source = Arc::downgrade(frames);
        let broken = gpu.broken.clone();
        let active = gpu.resident_nv12.clone()?;
        let max = gpu.max_texture;
        let mut compositor = gpu.compositor.playback_worker();
        std::thread::Builder::new()
            .name("program-compositor".into())
            .spawn(move || {
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    while rx.recv().is_ok() {
                        if broken.load(Ordering::Acquire) {
                            break;
                        }
                        while active.load(Ordering::Acquire) && render_one(&shared, &source, &mut compositor, max) {}
                        let (stop, idle) = {
                            let state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                            (state.stop, state.window.is_none())
                        };
                        if stop {
                            break;
                        }
                        if idle || !active.load(Ordering::Acquire) {
                            compositor.release_playback_frames();
                        }
                    }
                }));
                if ran.is_err() {
                    log::error!("Program compositor worker failed");
                    broken.store(true, Ordering::Release);
                }
            })
            .ok()?;
        frames.set_playback_wake(wake.clone());
        Some(Self { state, wake })
    }

    fn update(&self, new: Option<Window>) -> Option<Picture> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.window == new {
            return None;
        }
        let out = state.advance(new);
        drop(state);
        let _ = self.wake.try_send(());
        out
    }

    pub fn reset(&self) {
        self.update(None);
    }
    pub fn counts(&self) -> Counts {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).counts
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stop = true;
        state.advance(None);
        drop(state);
        let _ = self.wake.try_send(());
    }
}

fn render_one(shared: &Shared, source: &Weak<FrameServer>, compositor: &mut GpuCompositor, max: u32) -> bool {
    let Some((generation, key)) = shared.lock().unwrap_or_else(PoisonError::into_inner).next() else { return false };
    let Some(frames) = source.upgrade() else { return false };
    // A plan insertion wakes the worker. Never wait here or start a second decode.
    let Some(plan) = frames.get_plan(&key) else { return false };
    let allowed = fits(&plan.plan, max, compositor.caps().adjust_side, frames.playback_budget());
    drop(frames);
    {
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.wants(generation, key) {
            return true;
        }
        if !allowed {
            state.counts.rejected += 1;
            state.skipped.push(key);
            return true;
        }
    }
    let started = Instant::now();
    let (view, size) = compositor.composite_playback(&plan.plan, &plan.prepared);
    let elapsed = started.elapsed();
    let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let c = &mut state.counts;
    c.submit_ns += elapsed.as_nanos() as u64;
    c.layers = compositor.resident_layers;
    c.bytes = compositor.uploaded_bytes;
    c.uploads = compositor.plane_uploads;
    c.hits = compositor.upload_hits;
    (c.reads, c.read_bytes) = compositor.readback_stats();
    state.publish(generation, key, Picture { view, size });
    true
}

impl crate::FilmcraftApp {
    pub(crate) fn predicted_picture(&mut self, key: FrameKey, last: i64, active: bool) -> Option<Picture> {
        let gpu = self.gpu.as_mut()?;
        let enabled = matches!(key.target, Target::SequencePlan(_, caps) if caps.resident_nv12) && !key.draft && !gpu.broken.load(Ordering::Acquire);
        if !active || !enabled {
            gpu.worker.as_ref()?.reset();
            return None;
        }
        if gpu.worker.is_none() {
            gpu.worker = Worker::start(gpu, &self.frames);
        }
        gpu.worker.as_ref()?.update(Some(Window { due: key, last, epoch: self.session.document_epoch }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::ItemId;

    fn at(frame: i64) -> Window {
        let caps = filmcraft_render::plan::DeviceCaps { resident_nv12: true, ..filmcraft_render::plan::DeviceCaps::NONE };
        Window { due: FrameKey { target: Target::SequencePlan(ItemId(1), caps), frame, size: 1000, revision: 7, draft: false }, epoch: 3, last: 59 }
    }

    #[test]
    fn only_the_due_picture_can_replace_the_monitor() {
        let mut state = State::default();
        state.advance(Some(at(56)));
        for i in [57, 58] {
            let (generation, k) = state.next().unwrap();
            assert_eq!(k.frame, i);
            state.publish(generation, k, i);
        }
        assert!(state.next().is_none());
        assert_eq!(state.advance(Some(at(56))), None);
        // The clock skipped one interval. Never present 57 after it is due.
        assert_eq!(state.advance(Some(at(58))), Some(58));
        assert_eq!(state.counts.discarded, 1);
        let (generation, k) = state.next().unwrap();
        state.publish(generation, k, 59);
        assert!(state.next().is_none());
        state.advance(Some(Window { last: 58, ..at(58) }));
        assert_eq!(state.advance(Some(at(59))), None);
        assert!(state.next().is_none());
    }

    #[test]
    fn late_work_cannot_cross_stop_seek_edit_or_project_replacement() {
        for changed in [
            None,
            Some(at(44)),
            Some(at(3)),
            Some(Window { epoch: 4, ..at(5) }),
            Some(Window { due: FrameKey { revision: 8, ..at(5).due }, ..at(5) }),
            Some(Window { due: FrameKey { size: 500, ..at(5).due }, ..at(5) }),
        ] {
            let mut state = State::default();
            state.advance(Some(at(5)));
            let (generation, k) = state.next().unwrap();
            state.advance(changed);
            state.advance(Some(at(5)));
            state.publish(generation, k, 6);
            assert_eq!(state.advance(Some(at(6))), None);
            assert_eq!(state.counts.discarded, 1);
        }
    }

    #[test]
    fn a_late_submission_never_replaces_the_fallback_or_rewinds_playback() {
        let mut state = State::default();
        state.advance(Some(at(23)));
        let (generation, k) = state.next().unwrap();
        assert_eq!(state.advance(Some(at(24))), None);
        state.publish(generation, k, 24);
        assert_eq!(state.advance(Some(at(24))), None);
        assert_eq!(state.next().unwrap().1.frame, 25);
    }
}
