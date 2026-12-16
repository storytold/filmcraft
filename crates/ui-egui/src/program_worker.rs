//! Prepare the next Program pictures on the monitor's device. The audio clock
//! still selects the exact frame to display. No queue waits on the UI thread.
use crate::frames::{FrameKey, FrameServer, Target};
use filmcraft_gpu::GpuCompositor;
use filmcraft_render::plan::FramePlan;
use filmcraft_time::{FrameRate, Tick};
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
    depth: u8,
    epoch: u64,
}

impl Window {
    fn contains(self, k: FrameKey) -> bool {
        k.frame <= self.last
            && k.frame > self.due.frame
            && k.frame.abs_diff(self.due.frame) <= u64::from(self.depth)
            && k == FrameKey { frame: k.frame, ..self.due }
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Counts {
    pub peak_ready: usize,
    pub audio_jumps: u64,
    pub retained: u64,
    pub max_overrun: Tick,
    pub peak_bytes: usize,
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

// An audio callback advances by a whole block. Allow an already prepared
// intervening frame only just past its end. Never offset the next audio sample.
pub(crate) fn boundary_grace(rate: FrameRate) -> Tick {
    Tick((rate.frame_duration().0 / 3).min(Tick::from_seconds_f64(0.010).0))
}

impl<T> State<T> {
    fn picture_time(&mut self, shown: FrameKey, epoch: u64, audio: Tick, rate: FrameRate) -> Tick {
        let Some(w) = self.window else { return audio };
        if w.epoch != epoch || w.due != shown || rate.frame_at(audio).saturating_sub(shown.frame) != 2 {
            return audio;
        }
        self.counts.audio_jumps += 1;
        let overrun = audio - rate.snap(audio);
        let next = FrameKey { frame: shown.frame.saturating_add(1), ..shown };
        if overrun > boundary_grace(rate) || !w.contains(next) || !self.ready.iter().any(|(key, _)| *key == next) {
            return audio;
        }
        self.counts.retained += 1;
        self.counts.max_overrun = self.counts.max_overrun.max(overrun);
        rate.tick_of(next.frame)
    }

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

    fn next(&self, after: Option<i64>) -> Option<(u64, FrameKey)> {
        let w = self.window?;
        for offset in 1..=i64::from(w.depth) {
            let key = FrameKey { frame: w.due.frame.checked_add(offset)?, ..w.due };
            if after.is_none_or(|f| key.frame > f) && w.contains(key) && !self.skipped.contains(&key) && !self.ready.iter().any(|(k, _)| *k == key) {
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
        if self.wants(generation, key) {
            self.ready.push((key, value));
            self.counts.peak_ready = self.counts.peak_ready.max(self.ready.len());
        } else {
            self.counts.discarded += 1;
        }
    }
}

// Cover a short interruption of the UI without running unbounded on a
// paused or hidden monitor. Memory admission can shorten this window.
fn depth(fps: f64) -> u8 {
    (fps * 0.12).ceil().clamp(2.0, 6.0) as u8
}

// Accumulator, optional backdrop, the displayed output and this submission.
// The FX pool shares its scratch textures by size.
fn working_bytes(plan: &FramePlan, max: u32, effect_limit: u32) -> Option<usize> {
    let FramePlan::Layers { width, height, layers } = plan else { return None };
    if layers.is_empty() || plan.max_side() > max as usize {
        return None;
    }
    let backdrop = layers.iter().any(|layer| layer.blend.reads_destination());
    let mut bytes = width.saturating_mul(*height).saturating_mul(if backdrop { 24 } else { 16 });
    let mut sizes = Vec::new();
    for layer in layers {
        let filmcraft_frame::PixelData::Nv12(surface) = &layer.frame.data else { return None };
        if !surface.has_gpu_views() {
            return None;
        }
        if let Some(fx) = &layer.fx {
            // The foreground compositor can fall back to a CPU working
            // image. Never map a decoder surface for speculative playback.
            if effect_limit == 0 || fx.size.0.max(fx.size.1) > effect_limit {
                return None;
            }
            if sizes.contains(&fx.size) {
                continue;
            }
            sizes.push(fx.size);
            bytes = bytes.saturating_add((fx.size.0 as usize).saturating_mul(fx.size.1 as usize).saturating_mul(48));
        }
    }
    Some(bytes)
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
        let charge = frames.prediction_charge();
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
                            charge.store(0, Ordering::Release);
                        }
                    }
                }));
                charge.store(0, Ordering::Release);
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

    pub fn picture_time(&self, shown: FrameKey, epoch: u64, audio: Tick, rate: FrameRate) -> Tick {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).picture_time(shown, epoch, audio, rate)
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
    let Some(frames) = source.upgrade() else { return false };
    // An out-of-order decode must not leave the GPU idle. A plan insertion
    // wakes us again to fill any holes. Never start a second decode.
    let mut after = None;
    let (generation, key, plan) = loop {
        let Some((generation, key)) = shared.lock().unwrap_or_else(PoisonError::into_inner).next(after) else { return false };
        if let Some(plan) = frames.get_plan(&key) {
            break (generation, key, plan);
        }
        after = Some(key.frame);
    };
    let budget = frames.playback_budget();
    let scratch = working_bytes(&plan.plan, max, compositor.caps().adjust_side);
    {
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.wants(generation, key) {
            return true;
        }
        let Some(mut bytes) = scratch else {
            state.counts.rejected += 1;
            state.skipped.push(key);
            return true;
        };
        for (_, picture) in &state.ready {
            let (w, h) = picture.size;
            bytes = bytes.saturating_add((w as usize).saturating_mul(h as usize).saturating_mul(4));
        }
        // Keep at least half the allowance for decoding and the current frame.
        // Re-evaluate on the next clock step as ready pictures leave the queue.
        if bytes > budget / 2 {
            state.counts.rejected += 1;
            return false;
        }
        frames.prediction_charge().store(bytes, Ordering::Release);
        state.counts.peak_bytes = state.counts.peak_bytes.max(bytes);
    }
    drop(frames);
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
    pub(crate) fn predicted_picture(&mut self, key: FrameKey, last: i64, fps: f64, active: bool) -> Option<Picture> {
        let gpu = self.gpu.as_mut()?;
        let enabled = matches!(key.target, Target::SequencePlan(_, caps) if caps.resident_nv12) && !key.draft && !gpu.broken.load(Ordering::Acquire);
        if !active || !enabled {
            gpu.worker.as_ref()?.reset();
            return None;
        }
        if gpu.worker.is_none() {
            gpu.worker = Worker::start(gpu, &self.frames);
        }
        gpu.worker.as_ref()?.update(Some(Window { due: key, last, depth: depth(fps), epoch: self.session.document_epoch }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::ItemId;

    fn at(frame: i64) -> Window {
        let caps = filmcraft_render::plan::DeviceCaps { resident_nv12: true, ..filmcraft_render::plan::DeviceCaps::NONE };
        Window { due: FrameKey { target: Target::SequencePlan(ItemId(1), caps), frame, size: 1000, revision: 7, draft: false }, epoch: 3, last: 59, depth: 2 }
    }

    #[test]
    fn only_a_ready_intervening_picture_from_this_run_can_bridge_an_audio_step() {
        let mut state = State::default();
        let rate = FrameRate::FPS_30;
        let w = at(10);
        let audio = rate.tick_of(12) + Tick::from_seconds_f64(0.004);
        state.advance(Some(w));
        let (generation, key) = state.next(None).unwrap();
        assert_eq!(state.picture_time(w.due, w.epoch, audio, rate), audio);
        state.publish(generation, key, key.frame);
        assert_eq!(state.picture_time(w.due, w.epoch + 1, audio, rate), audio);
        let edited = FrameKey { revision: w.due.revision + 1, ..w.due };
        assert_eq!(state.picture_time(edited, w.epoch, audio, rate), audio);
        let late = audio + Tick::from_seconds_f64(0.018);
        assert_eq!(state.picture_time(w.due, w.epoch, late, rate), late);
        assert_eq!(state.picture_time(w.due, w.epoch, audio, rate), rate.tick_of(key.frame));
        assert_eq!(state.advance(Some(at(11))), Some(key.frame));
        assert_eq!(state.picture_time(key, w.epoch, late, rate), late);
        assert!(state.counts.retained < state.counts.audio_jumps);
    }

    #[test]
    fn one_wake_can_bridge_multiple_refreshes_and_a_late_decode() {
        let mut state = State::default();
        let w = Window { depth: depth(30.0), ..at(10) };
        state.advance(Some(w));
        let (_, missing) = state.next(None).unwrap();
        while let Some((generation, k)) = state.next(Some(missing.frame)) {
            state.publish(generation, k, k.frame);
        }
        assert!(state.ready.len() > 1);
        assert!(state.ready.len() < usize::from(w.depth));
        let (generation, k) = state.next(None).unwrap();
        assert_eq!(k, missing);
        state.publish(generation, k, k.frame);
        assert_eq!(state.advance(Some(at(13))), Some(13));
        assert!(state.ready.iter().all(|(k, _)| k.frame > 13));
    }

    #[test]
    fn only_the_due_picture_can_replace_the_monitor() {
        let mut state = State::default();
        state.advance(Some(at(56)));
        for i in [57, 58] {
            let (generation, k) = state.next(None).unwrap();
            assert_eq!(k.frame, i);
            state.publish(generation, k, i);
        }
        assert!(state.next(None).is_none());
        assert_eq!(state.advance(Some(at(56))), None);
        // The clock skipped one interval. Never present 57 after it is due.
        assert_eq!(state.advance(Some(at(58))), Some(58));
        assert_eq!(state.counts.discarded, 1);
        let (generation, k) = state.next(None).unwrap();
        state.publish(generation, k, 59);
        assert!(state.next(None).is_none());
        state.advance(Some(Window { last: 58, ..at(58) }));
        assert_eq!(state.advance(Some(at(59))), None);
        assert!(state.next(None).is_none());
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
            let (generation, k) = state.next(None).unwrap();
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
        let (generation, k) = state.next(None).unwrap();
        assert_eq!(state.advance(Some(at(24))), None);
        state.publish(generation, k, 24);
        assert_eq!(state.advance(Some(at(24))), None);
        assert_eq!(state.next(None).unwrap().1.frame, 25);
    }
}
