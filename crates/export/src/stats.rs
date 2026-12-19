use super::Ordering;

/// Hardware encoder counters (`perf.stats` `export.hardware`): pictures encoded by hardware
/// encoders, encoders created, and requests a hardware encoder declined (the software encoder
/// took them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwEncodeStats {
    pub frames: u64,
    /// Pictures submitted to the hardware encoder directly from GPU memory.
    pub resident_frames: u64,
    pub sessions: u64,
    pub declined: u64,
}

static HW_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static HW_RESIDENT_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static HW_SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static HW_DECLINED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The hardware encoder counters so far.
pub fn hw_encode_stats() -> HwEncodeStats {
    use std::sync::atomic::Ordering::Relaxed;
    HwEncodeStats {
        frames: HW_FRAMES.load(Relaxed),
        resident_frames: HW_RESIDENT_FRAMES.load(Relaxed),
        sessions: HW_SESSIONS.load(Relaxed),
        declined: HW_DECLINED.load(Relaxed),
    }
}

pub(crate) fn note_hw_resident_frame() {
    HW_RESIDENT_FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// A hardware encoder encoded a picture.
pub fn note_hw_encode_frame() {
    HW_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A hardware encoder was created.
pub fn note_hw_encode_session() {
    HW_SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A hardware encoder declined a request (the software encoder takes it). A factory called
/// outside an encoder walk counts it at once; inside one ([`HwEncodeWalk`]) it is counted once
/// when the walk ends without a hardware encoder, however many factories declined that one
/// request: a later hardware encoder that takes the export discards it, so the counter never
/// goes down.
pub fn note_hw_encode_declined() {
    if HW_WALKS.with(|w| w.get()) > 0 {
        HW_DECLINE_PENDING.with(|c| c.set(1));
    } else {
        HW_DECLINED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

thread_local! {
    /// Why a hardware encoder last declined a request on this thread ([`note_hw_encode_declined_by`]).
    static HW_DECLINE: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
    /// Whether a decline was noted on this thread inside an encoder walk (1), not counted yet:
    /// added to the counter only if the walk ends without a hardware encoder. One walk is one
    /// request, so several declining factories still count once.
    static HW_DECLINE_PENDING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Encoder walks running on this thread ([`HwEncodeWalk`]).
    static HW_WALKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A hardware encoder (`encoder`: "NVENC", "VideoToolbox") declined a request, and why: counted as
/// [`note_hw_encode_declined`], and kept for the export that asked (factories run on its thread), so
/// its report can say that the software encoder took over and why.
pub fn note_hw_encode_declined_by(encoder: &str, why: &str) {
    note_hw_encode_declined();
    HW_DECLINE.set(Some(format!("{encoder}: {why}")));
}

/// Take the reason [`note_hw_encode_declined_by`] kept on this thread; the next walk does not
/// inherit it.
pub(crate) fn take_hw_encode_decline() -> Option<String> {
    HW_DECLINE.take()
}

/// One encoder walk (`pick_encoder`): declines noted on this thread while it runs are counted
/// when it ends without a hardware encoder ([`Self::finish`]), and discarded when a hardware
/// encoder takes the export ([`Self::took_hardware`]). A factory called outside a walk counts
/// its decline at once, as it always did.
pub(crate) struct HwEncodeWalk {
    /// Declines an enclosing walk had pending, handed back when this one ends.
    outer_pending: u64,
    /// The last decline reason from an enclosing walk, restored when this one ends.
    outer_reason: Option<String>,
    /// Whether an enclosing walk was active at [`Self::begin`]: only then is there an enclosing
    /// reason to restore, so a stale reason taken at the start of a walk of its own is discarded.
    nested: bool,
    /// Whether [`Self::took_hardware`] or [`Self::finish`] decided the outcome.
    decided: bool,
}

impl HwEncodeWalk {
    pub(crate) fn begin() -> Self {
        let nested = HW_WALKS.with(|w| w.get() > 0);
        let outer_pending = HW_DECLINE_PENDING.with(|c| c.replace(0));
        let outer_reason = take_hw_encode_decline();
        HW_WALKS.with(|w| w.set(w.get().saturating_add(1)));
        Self { outer_pending, outer_reason, nested, decided: false }
    }

    /// A hardware encoder registered later in the walk took the export: the declines before it
    /// were not requests that ended in software, so they are never counted.
    pub(crate) fn took_hardware(&mut self) {
        self.decided = true;
        HW_DECLINE_PENDING.with(|c| c.set(0));
        HW_DECLINE.with(|d| d.set(None));
    }

    /// The walk ended without a hardware encoder: count the declines it noted (they ended in the
    /// software encoder or in an error) and hand back why, for the export's report.
    pub(crate) fn finish(&mut self) -> Option<String> {
        self.decided = true;
        let noted = HW_DECLINE_PENDING.with(|c| c.replace(0));
        if noted > 0 {
            HW_DECLINED.fetch_add(noted, std::sync::atomic::Ordering::Relaxed);
        }
        HW_DECLINE.take()
    }
}

impl Drop for HwEncodeWalk {
    fn drop(&mut self) {
        if !self.decided {
            // A panic ended the walk before its outcome was known: count what it noted, since
            // only a hardware encoder taking the export discards declines.
            let noted = HW_DECLINE_PENDING.with(|c| c.replace(0));
            if noted > 0 {
                HW_DECLINED.fetch_add(noted, std::sync::atomic::Ordering::Relaxed);
            }
            HW_DECLINE.with(|d| d.set(None));
        }
        HW_DECLINE_PENDING.with(|c| c.set(self.outer_pending));
        if self.nested {
            HW_DECLINE.set(self.outer_reason.take());
        }
        HW_WALKS.with(|w| w.set(w.get().saturating_sub(1)));
    }
}

/// The stages of an export whose wall time [`stage_times`] adds up (`perf.stats` `export.stages`). The
/// render of one batch overlaps the encoding of the previous one (`Exporter::overlapping`), so
/// [`Stage::Render`] and [`Stage::Encode`] with its neighbours can sum to more than the export took;
/// [`Stage::Wait`] is the time left waiting for the render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// [`crate::Exporter::new`]: settings, pipeline, encoder and audio set-up.
    Setup,
    /// The loudness pass before the first frame (normalised audio only).
    Loudness,
    /// Rendering a batch of frames (parallel; includes decoding the sources, effects, colour).
    Render,
    /// Encoding the rendered frames, colour conversion included (serial).
    Encode,
    /// Time spent converting RGB to the encoder's YUV: part of [`Stage::Encode`], or, when the encoder
    /// converts ahead ([`crate::VideoEncoder::prepare_ahead`]), summed over the render threads.
    Convert,
    /// Mixing and encoding audio and writing it to the container.
    Audio,
    /// Writing video samples to the container (and creating it).
    Mux,
    /// Flushing the encoders and finishing the file.
    Finish,
    /// Time the encoding side waited, after encoding a batch, for the next batch to finish rendering
    /// (only with overlap: large means the export is render-bound, near zero encode-bound).
    Wait,
}

const STAGES: usize = 9;

impl Stage {
    pub const ALL: [Stage; STAGES] =
        [Stage::Setup, Stage::Loudness, Stage::Render, Stage::Encode, Stage::Convert, Stage::Audio, Stage::Mux, Stage::Finish, Stage::Wait];

    /// The name in `perf.stats`.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Setup => "setup",
            Stage::Loudness => "loudness",
            Stage::Render => "render",
            Stage::Encode => "encode",
            Stage::Convert => "convert",
            Stage::Audio => "audio",
            Stage::Mux => "mux",
            Stage::Finish => "finish",
            Stage::Wait => "wait",
        }
    }
}

static STAGE_NS: [std::sync::atomic::AtomicU64; STAGES] = [const { std::sync::atomic::AtomicU64::new(0) }; STAGES];

/// Wall time each export stage has taken so far in this process, in nanoseconds, summed over every
/// stepped export (they only grow: diff two readings to measure one export). Measuring costs two
/// clock reads per stage per batch; nothing an export does depends on it.
pub fn stage_times() -> Vec<(Stage, u64)> {
    Stage::ALL.iter().map(|s| (*s, STAGE_NS.get(*s as usize).map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed)))).collect()
}

/// Add `d` to a stage's wall time (also for encoders outside this crate: [`Stage::Convert`]).
pub fn note_stage(stage: Stage, d: std::time::Duration) {
    if let Some(a) = STAGE_NS.get(stage as usize) {
        a.fetch_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Run `f`, adding its wall time to `stage`.
pub fn timed<T>(stage: Stage, f: impl FnOnce() -> T) -> T {
    let t = web_time::Instant::now();
    let r = f();
    note_stage(stage, t.elapsed());
    r
}

pub(crate) static GPU_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) static GPU_FALLBACKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static LOCK_WAIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A frame was composited by the registered GPU renderer.
pub fn note_gpu_frame() {
    GPU_FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// The GPU renderer declined a frame (the CPU reference renderer took it).
pub fn note_gpu_fallback() {
    GPU_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

/// Time an export worker waited for a free GPU renderer (process-wide, for the bench).
pub(crate) fn note_lock_wait(d: std::time::Duration) {
    LOCK_WAIT_NS.fetch_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// Total time export workers waited for a GPU renderer since [`reset_export_lock_wait`].
pub fn export_lock_wait() -> std::time::Duration {
    std::time::Duration::from_nanos(LOCK_WAIT_NS.load(Ordering::Relaxed))
}

/// Start [`export_lock_wait`] again from zero.
pub fn reset_export_lock_wait() {
    LOCK_WAIT_NS.store(0, Ordering::Relaxed);
}

/// GPU-vs-CPU frame counters of the export renderer (per-process, like the hardware ones).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuRenderStats {
    pub frames: u64,
    pub fallbacks: u64,
    /// Why GPU rendering is off for this process (no adapter, a device error), once it is; the
    /// first reason only. `None` while the GPU renders, or before an export asked for it.
    pub disabled: Option<String>,
}

pub fn gpu_render_stats() -> GpuRenderStats {
    GpuRenderStats {
        frames: GPU_FRAMES.load(Ordering::Relaxed),
        fallbacks: GPU_FALLBACKS.load(Ordering::Relaxed),
        disabled: gpu_disabled().lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

pub(crate) fn gpu_disabled() -> &'static std::sync::Mutex<Option<String>> {
    static D: std::sync::OnceLock<std::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();
    D.get_or_init(|| std::sync::Mutex::new(None))
}

/// The GPU frame renderer is off for the rest of this process, for `why` (#1616): the reason an
/// export that asked for the GPU renders on the CPU, so `perf.stats` can say so where no logger
/// runs (the CLI). A frame renderer factory says so when it cannot build its renderer. The first
/// reason is kept; later ones are the same device's follow-up errors. Bounded to 500 characters.
pub fn note_gpu_render_disabled(why: &str) {
    let mut d = gpu_disabled().lock().unwrap_or_else(|e| e.into_inner());
    if d.is_none() {
        *d = Some(bounded(why));
    }
}

/// At most 500 characters, the ellipsis included.
fn bounded(why: &str) -> String {
    if why.chars().count() > 500 { why.chars().take(499).chain(['…']).collect() } else { why.to_string() }
}

#[cfg(test)]
mod bounded_tests {
    use super::bounded;

    #[test]
    fn a_reason_stays_within_its_bound_ellipsis_included() {
        assert_eq!(bounded("short"), "short");
        assert_eq!(bounded(&"é".repeat(500)), "é".repeat(500));
        let long = bounded(&"é".repeat(501));
        assert_eq!(long.chars().count(), 500);
        assert!(long.ends_with('…'));
    }
}
