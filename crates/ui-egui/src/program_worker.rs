//! Prepare the next Program pictures on the monitor's device. The audio clock
//! still selects the exact frame to display. No queue waits on the UI thread.
use crate::frames::{FrameKey, FrameServer, Target};
use filmcraft_gpu::GpuCompositor;
use filmcraft_render::plan::FramePlan;
use filmcraft_time::{FrameRate, Tick};
use std::sync::{Arc, Mutex, PoisonError, Weak, atomic::Ordering, mpsc};
use std::time::{Duration, Instant};

// A held shot may already have a finished display texture in this window.
// A weak identity never extends the decoder allocation or a CPU retry closure.
#[derive(Clone)]
struct HeldInput {
    owner: Weak<dyn filmcraft_frame::Nv12Surface>,
    source: (u32, u32),
    output: (usize, usize),
    color: filmcraft_color::ColorInfo,
    matrix: filmcraft_geom::Affine,
    opacity: f32,
}

impl HeldInput {
    fn new(plan: &FramePlan) -> Option<Self> {
        let FramePlan::Layers { width, height, layers } = plan else { return None };
        let [layer] = layers.as_slice() else { return None };
        if layer.fx.is_some() || layer.input.is_some() || layer.blend != filmcraft_render::Blend::Normal {
            return None;
        }
        let frame = &layer.frame;
        let filmcraft_frame::PixelData::Nv12(surface) = &frame.data else { return None };
        Some(Self {
            owner: Arc::downgrade(surface.texture_owner().unwrap_or(surface)),
            source: (frame.width, frame.height),
            output: (*width, *height),
            color: frame.color,
            matrix: layer.matrix,
            opacity: layer.opacity,
        })
    }

    fn same_picture(&self, other: &Self) -> bool {
        self.owner.ptr_eq(&other.owner)
            && self.source == other.source
            && self.output == other.output
            && self.color == other.color
            && self.matrix == other.matrix
            && self.opacity == other.opacity
    }
}

#[derive(Clone)]
pub(crate) struct Picture {
    held: Option<HeldInput>,
    pub view: eframe::wgpu::TextureView,
    pub size: (u32, u32),
}

impl Picture {
    fn bytes(&self) -> usize {
        (self.size.0 as usize).saturating_mul(self.size.1 as usize).saturating_mul(4)
    }
}

// On the first UI update after an audio callback, block_picture samples the
// beginning of the confirmed block. A busy editor may only see those updates.
// Keep the phase in ticks: a 10 ms block at 240 fps steps by both 2 and 3.
#[derive(Clone, Copy, PartialEq)]
struct AudioBlock {
    end: Tick,
    length: Tick,
    // Interpolation stops at 10 ms. Callback boundaries can be farther
    // apart, e.g. 512 samples at 48 kHz. Keep their true phase separately.
    period: Tick,
    rate: FrameRate,
    confirmations: u8,
}

impl AudioBlock {
    fn following(&mut self, old: Self) {
        if self.length != old.length || self.rate != old.rate {
            return;
        }
        let elapsed = self.end - old.end;
        if elapsed == Tick::ZERO {
            *self = old; // repeated layout pass
        } else if elapsed == old.period || elapsed == old.period * 2 {
            self.period = old.period;
            self.confirmations = old.confirmations.saturating_add(1);
        } else if elapsed > self.length && elapsed < self.length * 2 {
            // A new period needs fresh confirmation, including after a
            // device change that leaves the interpolation limit unchanged.
            self.period = elapsed;
            self.confirmations = 1;
        }
    }

    fn predicts(self, frame: i64) -> bool {
        if self.confirmations < 3 {
            return true;
        }
        // First boundary on or after the frame start. Sampling on the exact
        // next frame boundary belongs to that next picture.
        let start = self.rate.tick_of(frame);
        let offset = (self.end - self.length - start).0.rem_euclid(self.period.0);
        self.rate.frame_at(start + Tick(offset)) == frame
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Window {
    due: FrameKey,
    steps: [u8; 3],
    block: Option<AudioBlock>,
    last: i64,
    depth: u8,
    // No autonomous extension before playback starts or when hidden.
    interval: Option<Duration>,
    epoch: u64,
}

impl Window {
    // Trust a new cadence only after repeatedly outrunning the ordinary
    // horizon. Duplicate paints contribute no sample. A discontinuity, seek,
    // preroll or a return to nearby frames restores dense scheduling at once.
    fn following(mut self, previous: Option<Self>) -> Self {
        let Some(old) = previous else { return self };
        if self.interval.is_none()
            || self.interval != old.interval
            || self.epoch != old.epoch
            || self.last != old.last
            || self.due != (FrameKey { frame: self.due.frame, ..old.due })
        {
            return self;
        }
        let delta = self.due.frame.saturating_sub(old.due.frame);
        if (0..=i64::from(self.depth)).contains(&delta)
            && let (Some(block), Some(prior)) = (&mut self.block, old.block)
        {
            block.following(prior);
        }
        if delta == 0 {
            self.steps = old.steps;
        } else if delta > i64::from(self.depth) && delta < i64::from(u64::BITS) - 1 {
            // A late UI tick can observe two audio blocks at once. Alternating
            // one- and two-block jumps still outrun every dense prediction.
            // Keep three actual steps inside the plan cache's offset mask.
            let [_, prev, last] = old.steps;
            self.steps = [prev, last, delta as u8];
        }
        self
    }

    pub(crate) fn sparse_lead(self) -> Option<i64> {
        let mut steps = self.steps;
        if steps[0] == 0 {
            return None;
        }
        steps.sort_unstable();
        // Ignore an isolated discontinuity. A one-block / two-block cadence
        // can differ by one extra frame due to sample-to-frame rounding.
        if steps[2] > steps[0].saturating_mul(2).saturating_add(1) {
            return None;
        }
        Some(i64::from(steps[1]) - 1)
    }

    fn offsets(self) -> std::ops::RangeInclusive<i64> {
        match self.sparse_lead() {
            Some(first) => first..=first + 2,
            None => 1..=i64::from(self.depth),
        }
    }

    fn contains(self, k: FrameKey) -> bool {
        k.frame <= self.last && self.offsets().contains(&k.frame.saturating_sub(self.due.frame)) && k == FrameKey { frame: k.frame, ..self.due }
    }

    // Narrow only speculative draws of decoded video. Plans stay available
    // for a faster refresh and in-progress composition work keeps its lead.
    fn draw(self, frame: i64, plan: &FramePlan) -> bool {
        self.block.is_none_or(|block| block.predicts(frame))
            || !matches!(plan, FramePlan::Layers { layers, .. } if layers.iter().all(|l| matches!(l.frame.data, filmcraft_frame::PixelData::Nv12(_))))
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Counts {
    pub peak_ready: usize,
    pub sparse_windows: u64,
    pub extended_ready: u64,
    pub extended_used: u64,
    pub audio_jumps: u64,
    pub retained: u64,
    pub max_overrun: Tick,
    pub peak_bytes: usize,
    pub submitted: u64,
    pub reused: u64,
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
    pub composition_frames: u64,
    pub composition_upload_bytes: u64,
    pub composition_fallbacks: u64,
}

struct Ready<T> {
    key: FrameKey,
    value: T,
    extended: bool,
}

// Surface configuration waits for the shared device queue to empty. wgpu
// rejects it if another submit arrives during that wait. Keep the reservation
// under the existing state lock, but never hold that lock over GPU work.
#[cfg(any(windows, target_os = "linux"))]
#[derive(Default, PartialEq, Eq)]
enum QueueUse {
    #[default]
    Idle,
    Drawing,
    Surface,
}

struct State<T> {
    #[cfg(any(windows, target_os = "linux"))]
    queue: QueueUse,
    window: Option<Window>,
    generation: u64,
    ready: Vec<Ready<T>>,
    extra: u8,
    deadline: Option<Instant>,
    skipped: Vec<FrameKey>,
    // Predictions outside this callback's cadence. Do not touch those plans
    // again on every decoder wake. Reconsider them on the next UI update.
    deferred: Vec<FrameKey>,
    stop: bool,
    counts: Counts,
}

impl<T> Default for State<T> {
    fn default() -> Self {
        Self {
            #[cfg(any(windows, target_os = "linux"))]
            queue: QueueUse::Idle,
            window: None,
            extra: 0,
            deadline: None,
            generation: 0,
            ready: Vec::new(),
            skipped: Vec::new(),
            deferred: Vec::new(),
            stop: false,
            counts: Counts::default(),
        }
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
        if overrun > boundary_grace(rate) || !w.contains(next) || !self.ready.iter().any(|entry| entry.key == next) {
            return audio;
        }
        self.counts.retained += 1;
        self.counts.max_overrun = self.counts.max_overrun.max(overrun);
        rate.tick_of(next.frame)
    }

    fn horizon(&self) -> Option<Window> {
        self.window.map(|w| Window { depth: w.depth.saturating_add(self.extra), ..w })
    }

    // Only the monitor advances the due frame. After a missed refresh, extend
    // the tail by one cached plan per frame interval, at most one more window.
    // Wait for a plan notification on a hole. No decode or periodic idle poll.
    fn next_wake(&mut self, now: Instant) -> Option<Duration> {
        let w = self.window?;
        let interval = w.interval?;
        let deadline = self.deadline?;
        let tail = w.due.frame.saturating_add(i64::from(w.depth) + i64::from(self.extra));
        if self.extra >= w.depth || tail >= w.last || !self.ready.iter().any(|entry| entry.key.frame == tail) {
            return None;
        }
        if now < deadline {
            return Some(deadline.duration_since(now));
        }
        self.extra += 1;
        self.deadline = now.checked_add(interval);
        Some(Duration::ZERO)
    }

    fn advance(&mut self, next: Option<Window>) -> Option<T> {
        if self.window == next {
            return None;
        }
        let continuous = self.horizon().zip(next).is_some_and(|(a, b)| a.epoch == b.epoch && (a.due == b.due || a.contains(b.due)));
        if !continuous {
            self.generation = self.generation.wrapping_add(1);
        }
        self.counts.sparse_windows += u64::from(next.is_some_and(|w| w.sparse_lead().is_some()));
        self.window = next;
        self.deferred.clear();
        self.extra = 0;
        // Sparse predictions already cover the next monitor update. Extending
        // them on every source tick would recreate the work we just skipped.
        self.deadline =
            next.filter(|w| w.sparse_lead().is_none()).and_then(|w| w.interval).and_then(|period| Instant::now().checked_add(period.saturating_mul(2)));
        let found = next.filter(|_| continuous).and_then(|w| self.ready.iter().position(|entry| entry.key == w.due));
        let result = found.map(|i| {
            let ready = self.ready.swap_remove(i);
            self.counts.extended_used += u64::from(ready.extended);
            ready.value
        });
        self.counts.used += u64::from(result.is_some());
        let keep = |k| continuous && next.is_some_and(|w| w.contains(k));
        self.skipped.retain(|&k| keep(k));
        let before = self.ready.len();
        self.ready.retain(|entry| keep(entry.key));
        self.counts.discarded += (before - self.ready.len()) as u64;
        result
    }

    // Called between submissions, including a wake with no new plan. Give up
    // reusable targets before discarding pictures, keeping the nearest first.
    fn retained_bytes(&mut self, limit: usize, working: &mut usize, bytes: impl Fn(&T) -> usize) -> usize {
        let mut queued = self.ready.iter().map(|entry| bytes(&entry.value)).fold(0usize, usize::saturating_add);
        if self.ready.is_empty() || queued.saturating_add(*working) > limit {
            *working = 0;
        }
        while queued > limit {
            // Plans can arrive out of order, and advance removes by swap.
            let Some((index, _)) = self.ready.iter().enumerate().max_by_key(|(_, entry)| entry.key.frame) else { break };
            queued = queued.saturating_sub(bytes(&self.ready.swap_remove(index).value));
            self.counts.discarded += 1;
        }
        queued.saturating_add(*working)
    }

    fn next(&self, after: Option<i64>) -> Option<(u64, FrameKey)> {
        let w = self.horizon()?;
        for offset in w.offsets() {
            let key = FrameKey { frame: w.due.frame.checked_add(offset)?, ..w.due };
            if after.is_none_or(|f| key.frame > f)
                && w.contains(key)
                && !self.skipped.contains(&key)
                && !self.deferred.contains(&key)
                && !self.ready.iter().any(|entry| entry.key == key)
            {
                return Some((self.generation, key));
            }
        }
        None
    }

    fn wants(&self, generation: u64, key: FrameKey) -> bool {
        generation == self.generation && self.horizon().is_some_and(|w| w.contains(key))
    }

    fn publish(&mut self, generation: u64, key: FrameKey, value: T) {
        if self.wants(generation, key) {
            let extended = self.window.is_some_and(|w| !w.contains(key));
            self.counts.extended_ready += u64::from(extended);
            self.ready.push(Ready { key, value, extended });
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
        match &layer.frame.data {
            filmcraft_frame::PixelData::Nv12(surface) if surface.has_gpu_views() => {}
            filmcraft_frame::PixelData::Composition(_) => {
                // Each clip keeps a separate linear texture through blending.
                // The native renderer reserves the shared scratch buffer.
                bytes = bytes.checked_add(layer.frame.byte_size() / 2)?;
            }
            _ => return None,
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

// A new plan or transport change interrupts the wait. When the horizon
// has just grown, return to rendering immediately without polling the channel.
fn wake_or_elapsed(rx: &mpsc::Receiver<()>, wait: Option<Duration>) -> bool {
    match wait {
        None => rx.recv().is_ok(),
        Some(Duration::ZERO) => true,
        Some(delay) => !matches!(rx.recv_timeout(delay), Err(mpsc::RecvTimeoutError::Disconnected)),
    }
}

type Shared = Arc<Mutex<State<Picture>>>;
pub(crate) struct Worker {
    thread: Option<std::thread::JoinHandle<()>>,
    state: Shared,
    wake: mpsc::SyncSender<()>,
    // UI thread only. A second paint of the same key still needs this worker.
    requested: bool,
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
        let thread = std::thread::Builder::new()
            .name("program-compositor".into())
            .spawn(move || {
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut wait = None;
                    // Current targets and display allowance, excluding ready views.
                    let mut working = 0;
                    while wake_or_elapsed(&rx, wait) {
                        if broken.load(Ordering::Acquire) {
                            break;
                        }
                        while active.load(Ordering::Acquire) && render_one(&shared, &source, &mut compositor, max, &mut working) {}
                        let limit = if active.load(Ordering::Acquire) { source.upgrade().map_or(0, |f| f.playback_budget() / 2) } else { 0 };
                        let had_targets = working > 0;
                        let retained = {
                            let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                            if state.stop {
                                break;
                            }
                            let retained = state.retained_bytes(limit, &mut working, Picture::bytes);
                            wait = state.next_wake(Instant::now());
                            retained
                        };
                        if had_targets && working == 0 {
                            compositor.release_playback_frames();
                        }
                        charge.store(retained, Ordering::Release);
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
        Some(Self { thread: Some(thread), state, wake, requested: false })
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn reserve_surface(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.queue == QueueUse::Drawing {
            return false;
        }
        state.queue = QueueUse::Surface;
        true
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn resume_after_surface(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.queue == QueueUse::Surface {
            state.queue = QueueUse::Idle;
            drop(state);
            let _ = self.wake.try_send(());
        }
    }

    fn request(&mut self, window: Window) -> Option<Picture> {
        self.requested = true;
        self.update(Some(window))
    }

    pub fn finish_pass(&mut self, failed: bool, discarded: bool) {
        let requested = std::mem::take(&mut self.requested);
        // A sizing pass may omit the monitor. Only a completed pass without
        // a request retires it, unless a panic interrupted the whole frame.
        if failed || (!discarded && !requested) {
            self.reset();
        }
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

    pub(crate) fn shutdown(mut self) {
        let thread = self.thread.take();
        drop(self); // signal stop and release the state lock before joining
        if let Some(thread) = thread {
            let _ = thread.join();
        }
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

fn render_one(shared: &Shared, source: &Weak<FrameServer>, compositor: &mut GpuCompositor, max: u32, working: &mut usize) -> bool {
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
    let held = HeldInput::new(&plan.plan);
    {
        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.wants(generation, key) {
            return true;
        }
        if state.window.is_some_and(|w| !w.draw(key.frame, &plan.plan)) {
            state.deferred.push(key);
            return true;
        }
        let Some(scratch) = scratch else {
            state.counts.rejected += 1;
            state.skipped.push(key);
            return true;
        };
        // An alias keeps the previous draw's targets, even across a shot
        // change. Count each view in case its original leaves the window.
        let reuse = held.as_ref().and_then(|input| state.ready.iter().find(|e| e.value.held.as_ref().is_some_and(|prev| prev.same_picture(input))));
        let next = reuse.map_or(scratch, |entry| working.saturating_add(entry.value.bytes()));
        let bytes = state.ready.iter().fold(next, |total, entry| total.saturating_add(entry.value.bytes()));
        // Keep at least half the allowance for decoding and the current frame.
        // Re-evaluate on the next clock step as ready pictures leave the queue.
        if bytes > budget / 2 || !frames.admit_prediction(bytes) {
            state.counts.rejected += 1;
            return false;
        }
        let reuse = reuse.map(|entry| entry.value.clone());
        state.counts.peak_bytes = state.counts.peak_bytes.max(bytes);
        if let Some(picture) = reuse {
            state.counts.reused += 1;
            state.publish(generation, key, picture);
            return true;
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            if state.queue == QueueUse::Surface {
                return false;
            }
            state.queue = QueueUse::Drawing;
        }
        *working = scratch;
    }
    drop(frames);
    let before = compositor.resident_layers;
    let started = Instant::now();
    let (view, size) = compositor.composite_playback(&plan.plan, &plan.prepared);
    let elapsed = started.elapsed();
    let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
    #[cfg(any(windows, target_os = "linux"))]
    {
        state.queue = QueueUse::Idle;
    }
    let c = &mut state.counts;
    c.submitted += 1;
    c.submit_ns += elapsed.as_nanos() as u64;
    c.layers = compositor.resident_layers;
    c.composition_frames = compositor.composition_frames;
    c.composition_upload_bytes = compositor.composition_upload_bytes;
    c.composition_fallbacks = compositor.composition_fallbacks;
    c.bytes = compositor.uploaded_bytes;
    c.uploads = compositor.plane_uploads;
    c.hits = compositor.upload_hits;
    (c.reads, c.read_bytes) = compositor.readback_stats();
    // Never cache a fallback as proof of a successful resident draw.
    let held = held.filter(|_| compositor.resident_layers > before);
    let picture = Picture { view, size, held };
    *working = working.saturating_sub(picture.bytes());
    state.publish(generation, key, picture);
    true
}

impl crate::FilmcraftApp {
    fn observed_program_block(&self, frame: i64) -> Option<AudioBlock> {
        let p = &self.playback;
        // An update inside the block (e.g. a fast monitor or Program only)
        // restores dense draws immediately, even at the same due frame.
        if !p.audio_clock || p.smooth_playhead?.1 != p.audio_seen.1 {
            return None;
        }
        let rate = self.session.sequence_rate();
        let length = p.program_audio_block;
        if length <= rate.frame_duration() {
            return None;
        }
        let sample_rate = self.audio.as_ref()?.sample_rate();
        if sample_rate == 0 {
            return None;
        }
        let end = p.anchor_tick + Tick::from_seconds_f64(p.audio_seen.0 as f64 / f64::from(sample_rate));
        (rate.frame_at(end - length) == frame).then_some(AudioBlock { end, length, period: length, rate, confirmations: 0 })
    }

    pub(crate) fn prediction_window(&mut self, key: FrameKey, last: i64, fps: f64, active: bool) -> Option<Window> {
        let gpu = self.gpu.as_mut()?;
        let enabled = matches!(key.target, Target::SequencePlan(_, caps) if caps.resident_nv12) && !key.draft && !gpu.broken.load(Ordering::Acquire);
        if !active || !enabled || self.frames.export_active() {
            gpu.worker.as_ref()?.reset();
            return None;
        }
        if gpu.worker.is_none() {
            gpu.worker = Worker::start(gpu, &self.frames);
        }
        let interval = if self.playback.preroll.is_none() && !self.playback.hidden {
            Duration::try_from_secs_f64(fps.recip()).ok().filter(|d| !d.is_zero())
        } else {
            None
        };
        let previous = gpu.worker.as_ref()?.state.lock().unwrap_or_else(PoisonError::into_inner).window;
        let block = interval.and_then(|_| self.observed_program_block(key.frame));
        Some(Window { due: key, steps: [0; 3], block, last, depth: depth(fps), interval, epoch: self.session.document_epoch }.following(previous))
    }

    pub(crate) fn predicted_picture(&mut self, window: Window) -> Option<Picture> {
        self.gpu.as_mut()?.worker.as_mut()?.request(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_frame::{Nv12Surface, PixelData, VideoFrame};
    use filmcraft_project::ItemId;
    use filmcraft_render::{Blend, plan::PlanLayer};

    #[derive(Debug)]
    struct Surface;
    impl Nv12Surface for Surface {
        fn textures(&self) -> &dyn std::any::Any {
            self
        }
        fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
            panic!("comparing held pictures must not read pixels")
        }
    }

    #[test]
    fn held_shots_reuse_only_identical_draws_without_pinning_the_decoder() {
        use filmcraft_geom::Affine;
        let source: Arc<dyn Nv12Surface> = Arc::new(Surface);
        let layer = |src: Arc<dyn Nv12Surface>| {
            let frame = VideoFrame { data: PixelData::Nv12(src), ..VideoFrame::transparent_f32(4, 2) };
            PlanLayer::new(Arc::new(frame.with_cpu_recovery(|_| panic!("no CPU fallback"))), Affine::IDENTITY, 1.0, Blend::Normal)
        };
        let draw = |layers| HeldInput::new(&FramePlan::Layers { width: 4, height: 2, layers });
        let first = draw(vec![layer(source.clone())]).unwrap();
        let same = |l| draw(vec![l]).is_some_and(|next| first.same_picture(&next));
        assert!(same(layer(source.clone())));
        assert!(!same(layer(Arc::new(Surface))));
        let mut shifted = layer(source.clone());
        shifted.matrix.e += 1.0;
        assert!(!same(shifted));
        let mut faded = layer(source.clone());
        faded.opacity = 0.5;
        assert!(!same(faded));
        assert!(draw(vec![layer(source.clone()), layer(source.clone())]).is_none());
        drop(source);
        assert!(first.owner.upgrade().is_none());
    }

    fn at(frame: i64) -> Window {
        let caps = filmcraft_render::plan::DeviceCaps { resident_nv12: true, ..filmcraft_render::plan::DeviceCaps::NONE };
        Window {
            due: FrameKey { target: Target::SequencePlan(ItemId(1), caps), frame, size: 1000, revision: 7, draft: false },
            epoch: 3,
            steps: [0; 3],
            block: None,
            last: 59,
            depth: 2,
            interval: None,
        }
    }

    #[test]
    fn block_paced_draws_follow_fractional_frame_boundaries_and_restore_dense_work_on_fast_paints() {
        use filmcraft_geom::Affine;
        #[derive(Debug)]
        struct Composition;
        impl filmcraft_frame::CompositionPicture for Composition {
            fn render(&self, _: &mut dyn std::any::Any) -> Result<u64, String> {
                panic!("prediction must not render a composition")
            }
            fn linear_pixels(&self) -> Result<Arc<Vec<f32>>, String> {
                panic!("prediction must not read a composition")
            }
        }
        let layer = |data| {
            let frame = VideoFrame { data, ..VideoFrame::transparent_f32(4, 2) };
            PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal)
        };
        let video = layer(PixelData::Nv12(Arc::new(Surface)));
        let ec = layer(PixelData::Composition(Arc::new(Composition)));
        let mixed = FramePlan::Layers { width: 4, height: 2, layers: vec![video.clone(), ec] };
        let clip = FramePlan::Layers { width: 4, height: 2, layers: vec![video] };
        for (fps, samples) in [(120, 480), (240, 480), (120, 512), (240, 512)] {
            let rate = FrameRate::new(fps, 1);
            let length = Tick::from_seconds_f64(0.010);
            let period = Tick::from_units(samples, 48_000);
            let update = |n: i64| {
                let end = period * (n + 1);
                let block = AudioBlock { end, length, period: length, rate, confirmations: 0 };
                Window {
                    block: Some(block),
                    interval: Some(Duration::from_secs_f64(1.0 / fps as f64)),
                    depth: depth(fps as f64),
                    ..at(rate.frame_at(end - length))
                }
            };
            let mut w = update(0);
            for n in [1, 1, 3, 4] {
                w = update(n).following(Some(w));
            }
            let mut state = State::<i64>::default();
            state.advance(Some(w));
            for frame in w.due.frame + 1..=w.due.frame + i64::from(w.depth) {
                let reachable = (5..=10).any(|n| update(n).due.frame == frame);
                assert_eq!(w.draw(frame, &clip), reachable);
                if !reachable {
                    state.deferred.push(at(frame).due);
                }
                assert!(w.draw(frame, &mixed));
                assert!(Window { block: None, ..w }.following(Some(w)).draw(frame, &clip));
                assert!(update(1).following(Some(w)).draw(frame, &clip));
            }
            assert_eq!(state.next(None).unwrap().1, update(5).due);
            state.advance(Some(Window { block: None, ..w }.following(Some(w))));
            assert_eq!(state.next(None).unwrap().1.frame, w.due.frame + 1);
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn surface_change_defers_instead_of_waiting_for_a_draw_and_wakes_the_same_window() {
        let (wake, rx) = mpsc::sync_channel(1);
        let mut worker = Worker { thread: None, state: Shared::default(), wake, requested: false };
        let window = at(10);
        assert!(worker.request(window).is_none());
        rx.try_recv().unwrap();
        worker.state.lock().unwrap().queue = QueueUse::Drawing;
        assert!(!worker.reserve_surface());
        worker.state.lock().unwrap().queue = QueueUse::Idle;
        assert!(worker.reserve_surface());
        assert!(worker.reserve_surface()); // second layout pass
        assert!(rx.try_recv().is_err());
        worker.resume_after_surface();
        rx.try_recv().unwrap();
        let state = worker.state.lock().unwrap();
        assert!(state.queue == QueueUse::Idle);
        assert!(state.window == Some(window));
    }

    #[test]
    fn absent_or_failed_monitor_retires_in_flight_work_without_waiting_for_a_new_picture() {
        let (wake, rx) = mpsc::sync_channel(1);
        let mut worker = Worker { thread: None, state: Shared::default(), wake, requested: false };
        let window = at(10);
        assert!(worker.request(window).is_none());
        rx.try_recv().unwrap();
        let (generation, key) = worker.state.lock().unwrap().next(None).unwrap();
        worker.finish_pass(false, false);
        // A discarded sizing pass and a repaint at the same position must
        // both preserve the frame the compositor is already preparing.
        worker.finish_pass(false, true);
        assert!(worker.request(window).is_none());
        worker.finish_pass(false, false);
        assert!(worker.state.lock().unwrap().wants(generation, key));
        assert!(rx.try_recv().is_err());

        // The Program tab disappears. Wake the sleeping compositor to free
        // scratch storage, and reject old work even if the tab reopens.
        worker.finish_pass(false, false);
        rx.try_recv().unwrap();
        assert!(worker.request(window).is_none());
        rx.try_recv().unwrap();
        assert!(!worker.state.lock().unwrap().wants(generation, key));
        // A panic after the request also cancels a discarded pass.
        worker.finish_pass(true, true);
        rx.try_recv().unwrap();
        assert!(worker.state.lock().unwrap().next(None).is_none());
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
    fn sparse_prediction_tracks_actual_updates_and_only_returns_the_exact_due_picture() {
        let mut state = State::default();
        let update = |frame| Window { interval: Some(Duration::from_secs_f64(1.0 / 960.0)), last: 1000, depth: depth(960.0), ..at(frame) };
        for frame in [0, 18, 18, 37] {
            let w = update(frame).following(state.window);
            assert!(w.sparse_lead().is_none());
            state.advance(Some(w));
        }
        let w = update(54).following(state.window);
        state.advance(Some(w));
        let mut offsets = Vec::new();
        while let Some((generation, key)) = state.next(None) {
            offsets.push(key.frame - w.due.frame);
            state.publish(generation, key, key.frame);
        }
        assert_eq!(offsets, [17, 18, 19]);
        assert!(state.next_wake(Instant::now() + Duration::from_secs(1)).is_none());
        assert_eq!(state.advance(Some(update(72).following(state.window))), Some(72));
        let (generation, key) = state.next(None).unwrap();
        // An early refresh does not substitute a future result for a miss.
        assert_eq!(state.advance(Some(update(73).following(state.window))), None);
        assert!(!state.wants(generation, key));
        assert_eq!(state.next(None).unwrap().1.frame, 74);
    }

    #[test]
    fn sparse_prediction_survives_alternating_audio_block_counts() {
        let update = |frame| Window { interval: Some(Duration::from_secs_f64(1.0 / 960.0)), last: 1000, depth: depth(960.0), ..at(frame) };
        let mut state = State::<i64>::default();
        for frame in [0, 9, 28, 38, 57, 67, 86] {
            state.advance(Some(update(frame).following(state.window)));
        }
        let window = state.window.unwrap();
        assert!(window.contains(at(105).due));
        assert!(!window.contains(at(87).due));
        assert!(state.counts.sparse_windows > 1);
        assert!(update(138).following(Some(window)).sparse_lead().is_none());
        assert!(update(87).following(Some(window)).contains(at(88).due));
    }

    #[test]
    fn sparse_prediction_resets_on_transport_changes_and_leaves_dense_playback_alone() {
        let update = |frame| Window { interval: Some(Duration::from_millis(1)), last: 1000, depth: depth(960.0), ..at(frame) };
        let mut w = update(0);
        for frame in [18, 36, 54] {
            w = update(frame).following(Some(w));
        }
        assert!(w.sparse_lead().is_some());
        for changed in [
            update(0),
            update(500),
            Window { interval: None, ..update(72) },
            Window { epoch: 4, ..update(72) },
            Window { due: FrameKey { revision: 8, ..at(72).due }, ..update(72) },
            Window { last: 75, ..update(72) },
        ] {
            assert!(changed.following(Some(w)).sparse_lead().is_none());
        }
        for fps in [120.0, 240.0] {
            let mut last = None;
            for frame in [0, 4, 9, 14, 18, 24] {
                let current = Window { interval: Some(Duration::from_secs_f64(1.0 / fps)), depth: depth(fps), ..update(frame) }.following(last);
                assert!(current.contains(at(frame + 1).due));
                last = Some(current);
            }
        }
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
        assert!(state.ready.iter().all(|entry| entry.key.frame > 13));
    }

    #[test]
    fn stalled_monitor_can_take_a_later_cached_picture_without_an_intermediate_refresh() {
        let mut state = State::default();
        let start = Window { interval: Some(Duration::from_millis(33)), ..at(10) };
        state.advance(Some(start));
        let deadline = state.deadline.unwrap();
        // A missing plan must still wake by notification, never by polling.
        assert_eq!(state.next_wake(deadline), None);
        while let Some((generation, key)) = state.next(None) {
            state.publish(generation, key, key.frame);
        }
        assert!(state.next_wake(deadline - start.interval.unwrap()).is_some_and(|d| !d.is_zero()));
        assert!(state.next(None).is_none());
        assert_eq!(state.next_wake(deadline), Some(Duration::ZERO));
        let (generation, key) = state.next(None).unwrap();
        assert!(!start.contains(key));
        state.publish(generation, key, key.frame);
        assert_eq!(state.advance(Some(at(key.frame))), Some(key.frame));
        assert_eq!(state.counts.extended_used, state.counts.used);
        assert!(state.ready.is_empty());
    }

    #[test]
    fn extension_stops_at_the_range_or_second_window_and_rejects_late_work() {
        for last in [13, 59] {
            let mut state = State::default();
            let start = Window { interval: Some(Duration::from_millis(33)), last, ..at(10) };
            state.advance(Some(start));
            let mut now = state.deadline.unwrap() + Duration::from_secs(5);
            for _ in 0..=start.depth {
                while let Some((generation, key)) = state.next(None) {
                    assert!(key.frame <= last && key.frame <= start.due.frame + i64::from(start.depth) * 2);
                    state.publish(generation, key, key.frame);
                }
                if state.next_wake(now).is_none() {
                    break;
                }
                if let Some((generation, key)) = state.next(None) {
                    assert!(key.frame <= last && key.frame <= start.due.frame + i64::from(start.depth) * 2);
                    state.publish(generation, key, key.frame);
                    // A late decode must not release several predictions in a burst.
                    assert!(state.next_wake(now).is_none_or(|delay| !delay.is_zero()));
                }
                now += start.interval.unwrap();
            }
            assert!(state.next_wake(now).is_none());
            assert!(state.counts.extended_ready > 0);
            let late = state.ready.last().unwrap().key;
            let generation = state.generation;
            state.advance(None);
            assert!(state.next_wake(now).is_none());
            state.advance(Some(start));
            state.publish(generation, late, late.frame);
            assert!(state.ready.is_empty());
        }
    }

    #[test]
    fn prediction_charge_follows_the_playhead_even_without_another_decode() {
        let mut state = State::default();
        state.advance(Some(at(10)));
        let mut working = 16;
        for frame in [11, 12] {
            state.publish(state.generation, at(frame).due, 4usize);
        }
        let full = state.retained_bytes(usize::MAX, &mut working, |b| *b);
        let shown = state.advance(Some(at(11))).unwrap();
        assert_eq!(state.retained_bytes(usize::MAX, &mut working, |b| *b), full - shown);
        assert!(working > 0);
        state.advance(Some(at(12)));
        assert_eq!(state.retained_bytes(usize::MAX, &mut working, |b| *b), 0);
        assert_eq!(working, 0);
    }

    #[test]
    fn prediction_pressure_releases_targets_then_the_farthest_picture_before_export() {
        let mut state = State::default();
        state.advance(Some(at(10)));
        let mut working = 16;
        // A later frame finished first.
        for frame in [12, 11] {
            state.publish(state.generation, at(frame).due, 4usize);
        }
        assert_eq!(state.retained_bytes(8, &mut working, |b| *b), 8);
        assert_eq!(working, 0);
        assert_eq!(state.retained_bytes(4, &mut working, |b| *b), 4);
        assert_eq!(state.ready[0].key, at(11).due);
        assert_eq!(state.retained_bytes(0, &mut working, |b| *b), 0);
        assert!(state.ready.is_empty());
        assert_eq!(state.counts.discarded, 2);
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
