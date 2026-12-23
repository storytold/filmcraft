use super::format::ExportSettings;
use super::{Arc, ExportError, FrameRate, ItemId, PoisonError, Progress, Project, Report, Result, SourceProvider, Step, SteppedExport, Tick, TimeRange};
use filmcraft_project::marked_end;

/// The range to export (settings → In/Out → whole sequence).
pub fn export_range(project: &Project, seq: ItemId, settings: &ExportSettings) -> Result<TimeRange> {
    let q = project.sequence(seq).ok_or(ExportError::NoSequence)?;
    q.check_bounds().map_err(ExportError::Unsupported)?;
    if let Some(r) = settings.range {
        validate_range(r)?;
        return Ok(r);
    }
    let fd = q.settings.frame_rate.frame_duration();
    let a = q.mark_in.unwrap_or(Tick::ZERO);
    let minimum_end = a.0.checked_add(fd.0).ok_or_else(|| ExportError::Unsupported("export In point overflows the time range".into()))?;
    // `check_bounds` keeps the Out mark and one frame each within `Tick::MAX`, so their sum fits.
    let b = marked_end(q.mark_out, q.settings.frame_rate).unwrap_or_else(|| q.export_end(a)).0;
    let duration = b.max(minimum_end).checked_sub(a.0).ok_or_else(|| ExportError::Unsupported("export range duration overflows".into()))?;
    let range = TimeRange::new(a, Tick(duration));
    validate_range(range)?;
    Ok(range)
}

/// Validate input time before frame/sample conversion or any `TimeRange::end` arithmetic.
pub fn validate_range(range: TimeRange) -> Result<()> {
    if range.start.0 < 0 || range.duration.0 <= 0 || range.start.0.checked_add(range.duration.0).is_none_or(|end| end > Tick::MAX.0) {
        return Err(ExportError::Unsupported("export range must start at or after zero, have positive duration and end within supported time bounds".into()));
    }
    Ok(())
}

/// Output frames `[f0, f1)` of `range` at `rate` (frame `f` is at `rate.tick_of(f)`).
pub fn frame_span(rate: FrameRate, range: TimeRange) -> (i64, i64) {
    let f0 = rate.frame_at(range.start);
    let f1 = rate.frame_at(range.end() - Tick(1)) + 1;
    (f0, f1.max(f0))
}

/// The part of the sequence the sound of a picture export covers (EXP-2): from the start of the
/// frame `range` starts in, which the first exported frame shows ([`frame_span`]), to the end of
/// the range. Sound from `range.start` itself would lead the picture by up to a frame when the
/// range does not start on a frame of the output `rate`.
pub(crate) fn sound_span(rate: FrameRate, range: TimeRange) -> TimeRange {
    let start = rate.snap(range.start).clamp(Tick::ZERO, range.start);
    TimeRange::new(start, Tick(range.end().0.saturating_sub(start.0)))
}

/// A pool of `max_threads` threads to run an export on, or `None` when it should run where it is:
/// no cap (0), a cap that is not below the pool the caller is in already, or no threads to spare
/// (the browser).
fn capped_pool(max_threads: u32) -> Option<rayon::ThreadPool> {
    let cap = max_threads as usize;
    if cap == 0 || cap >= rayon::current_num_threads() || cfg!(target_arch = "wasm32") {
        return None;
    }
    rayon::ThreadPoolBuilder::new().num_threads(cap).thread_name(|i| format!("filmcraft-export-{i}")).build().ok()
}

/// Run `f`, a background job's exports, on the background pool: one thread per core, shared by
/// every background job, so two at once (an export and Render Previews) split the cores instead
/// of each taking them all. A job capped below the cores (`max_threads`, 0 = no cap) gets a pool
/// of that many threads of its own. From a plain thread an export renders on the global pool,
/// where the monitors render their frames: those then queue behind the export's work for as long
/// as it runs. Each thread runs the hook of [`crate::register_background_thread_start`] as it
/// starts (the platform layer lowers its priority). Runs `f` where it is called in the browser,
/// or when no pool can be made.
pub fn on_own_threads<T: Send>(max_threads: u32, f: impl FnOnce() -> T + Send) -> T {
    static SHARED: std::sync::Mutex<Option<Arc<rayon::ThreadPool>>> = std::sync::Mutex::new(None);
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let pool = match usize::try_from(max_threads) {
        Ok(cap) if cap > 0 && cap < cores => background_pool(cap).map(Arc::new),
        _ => made_once(&SHARED, || background_pool(cores)),
    };
    match pool {
        Some(pool) => pool.install(f),
        None => f(),
    }
}

/// What `slot` holds, or what `make` makes, kept in `slot`. A `make` that fails (no threads to be
/// had for now) leaves the slot empty, so the next call tries again.
pub(crate) fn made_once<T>(slot: &std::sync::Mutex<Option<Arc<T>>>, make: impl FnOnce() -> Option<T>) -> Option<Arc<T>> {
    let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if held.is_none() {
        *held = make().map(Arc::new);
    }
    held.clone()
}

fn background_pool(threads: usize) -> Option<rayon::ThreadPool> {
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("filmcraft-export-{i}"))
        .start_handler(|_| super::registry::background_thread_start())
        .build()
        .ok()
}

/// Run an export (blocking; call from a worker thread). With `settings.max_threads` set it runs on
/// a pool of that many threads, so its rendering and software encoding use at most that many cores.
pub fn export(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    match capped_pool(settings.max_threads) {
        Some(pool) => pool.install(|| export_here(project, seq, settings, sources, progress)),
        None => export_here(project, seq, settings, sources, progress),
    }
}

/// [`export`] on the threads it is called from.
fn export_here(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    let mut job = SteppedExport::new(project.clone(), seq, settings, progress)?;
    // media is only ever still loading in the browser, where the next export or playback must not
    // find the silence this one mixed for it
    job.set_waits(cfg!(target_arch = "wasm32"));
    loop {
        match job.step(sources, progress)? {
            Step::Progress => {}
            Step::Done(r) => return Ok(r),
            // only asynchronous (web) sources defer; a blocking export cannot wait for them
            Step::Pending => return Err(ExportError::Io("media data is still loading; run the export as a stepped job".into())),
        }
    }
}
