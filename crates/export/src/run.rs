use super::format::{ExportSettings, Format};
use super::output::{AudioWriter, Out, SharedBuf, SinkStaging, write_output};
use super::still_encode::encode_still_with;
use super::{
    Arc, ExportError, Exporter, FrameRate, IndexedParallelIterator, IntoParallelIterator, ItemId, Ordering, ParallelIterator, PoisonError, Progress, Project,
    Report, Result, SourceProvider, Step, Tick, TimeRange, Write, aac_out, audio_out, mp3_out, pcm, pipeline, stepped,
};
use filmcraft_project::marked_end;

/// Whether [`ImageExporter`] handles a format: still image sequences and GIF animations.
pub fn image_stepped(format: Format) -> bool {
    format.is_image_sequence() || format == Format::Gif
}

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

/// The delay of the `i`th GIF frame (from the start of the export) in centiseconds, the unit GIF
/// stores. Each frame runs from its rounded start time to the next frame's, so the delays add up
/// to the exact duration (24 fps: 4, 4, 5, 4, 4, 4 cs …) instead of every frame truncating
/// 4.17 cs to 4 cs and the animation playing 4 % fast (#854).
pub(crate) fn gif_delay_cs(rate: FrameRate, i: i64) -> u16 {
    let num = i128::from(rate.num.max(1));
    let den = i128::from(rate.den.max(0));
    // start of frame `k` in centiseconds, rounded half up
    let at = |k: i64| i128::from(k.max(0)).saturating_mul(200).saturating_mul(den).saturating_add(num) / num.saturating_mul(2);
    let cs = at(i.saturating_add(1)).saturating_sub(at(i));
    u16::try_from(cs.clamp(0, i128::from(u16::MAX))).unwrap_or(u16::MAX)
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

/// One still waiting for publication: its encoded bytes in a host staging entry or a job-owned
/// temporary file, or in memory for an in-memory sink under a bounded staging budget.
struct StagedStill {
    path: String,
    temp: Option<StagedTemp>,
    data: Vec<u8>,
    size: u64,
}

/// The identity of the open file `file`: (device, inode) on Unix, a stable file-handle identity on
/// Windows (through `same-file`, which uses `GetFileInformationByHandle` without unstable std
/// APIs); elsewhere there is none and a reopened staging file is checked by its regular-file type,
/// length and modification time.
/// Open a staging path for reading without blocking on a FIFO swapped in between the metadata
/// check and the reopen. The caller checks the opened handle's type and identity before reading.
fn open_staged_nonblocking(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "mips", target_arch = "mips32r6", target_arch = "mips64", target_arch = "mips64r6")
        ))]
        o.custom_flags(0x80);
        #[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "sparc", target_arch = "sparc64")))]
        o.custom_flags(0x4000);
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(any(
                target_arch = "mips",
                target_arch = "mips32r6",
                target_arch = "mips64",
                target_arch = "mips64r6",
                target_arch = "sparc",
                target_arch = "sparc64"
            ))
        ))]
        o.custom_flags(0o4000);
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd", target_os = "dragonfly"))]
        o.custom_flags(0x4);
    }
    o.open(path)
}

fn staged_file_identity(file: &std::fs::File) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().ok()?;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::hash::{Hash, Hasher};
        let clone = file.try_clone().ok()?;
        let handle = same_file::Handle::from_file(clone).ok()?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        handle.hash(&mut hasher);
        Some((hasher.finish(), 0))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

fn same_staged_identity(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        _ => false,
    }
}

/// The staging file's timestamp after closing the writer, read only once the path still reaches
/// the same file with the same identity and length (Windows can change mtime on close).
fn closed_staged_modified(path: &std::path::Path, len: Option<u64>, identity: Option<(u64, u64)>) -> Option<std::time::SystemTime> {
    let f = open_staged_nonblocking(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || Some(meta.len()) != len || !same_staged_identity(identity, staged_file_identity(&f)) {
        return None;
    }
    meta.modified().ok()
}

/// A staged still held outside memory.
enum StagedTemp {
    /// A job-owned file opened with owner-only permissions, closed after staging so a long
    /// sequence does not keep one handle per still; a read reopens it and checks that the path
    /// still reaches the same regular file (device and inode on Unix, length and mtime elsewhere).
    File { path: std::path::PathBuf, len: u64, identity: Option<(u64, u64)>, modified: Option<std::time::SystemTime> },
    /// A host-private staging entry for a filesystem-free sink (the browser).
    Host { staging: SinkStaging, path: String },
}

impl StagedTemp {
    /// Read the staged bytes back through a verified reopen or the host callback.
    fn read(&self) -> Result<Vec<u8>> {
        match self {
            Self::File { path, len, identity, modified } => {
                let io = |e: std::io::Error| ExportError::Io(format!("{}: {e}", path.display()));
                let changed = || ExportError::Io(format!("{}: staging file changed since it was staged", path.display()));
                let path_meta = std::fs::symlink_metadata(path).map_err(io)?;
                if !path_meta.file_type().is_file() {
                    return Err(changed());
                }
                let mut f = open_staged_nonblocking(path).map_err(io)?;
                let opened = f.metadata().map_err(io)?;
                let same_identity = same_staged_identity(*identity, staged_file_identity(&f));
                if !opened.is_file() || opened.len() != *len || opened.modified().ok() != *modified || !same_identity {
                    return Err(changed());
                }
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut f, &mut data).map_err(io)?;
                if data.len() as u64 != *len {
                    return Err(changed());
                }
                Ok(data)
            }
            Self::Host { staging, path } => (staging.read)(path).map_err(|e| ExportError::Io(format!("{path}: {e}"))),
        }
    }

    /// Remove the staged entry. A file is removed only when the path still reaches the same
    /// staging file; a replacement is left untouched. Returns the entry back when removal does
    /// not finish so the caller can keep it for a later retry.
    fn remove(self) -> std::result::Result<(), Self> {
        match self {
            Self::File { path, len, identity, modified } => {
                let owned = (|| -> std::io::Result<bool> {
                    let path_meta = std::fs::symlink_metadata(&path)?;
                    if !path_meta.file_type().is_file() {
                        return Ok(false);
                    }
                    let f = open_staged_nonblocking(&path)?;
                    let opened = f.metadata()?;
                    let same_identity = same_staged_identity(identity, staged_file_identity(&f));
                    Ok(opened.is_file() && opened.len() == len && opened.modified().ok() == modified && same_identity)
                })()
                .unwrap_or(false);
                if owned && std::fs::remove_file(&path).is_ok() { Ok(()) } else { Err(Self::File { path, len, identity, modified }) }
            }
            Self::Host { staging, path } => {
                if (staging.remove)(&path).is_ok() {
                    Ok(())
                } else {
                    Err(Self::Host { staging, path })
                }
            }
        }
    }
}

/// Stages encoded stills until the whole sequence is ready, then publishes them. Staging files are
/// removed on drop; an in-memory sink keeps at most [`MAX_MEMORY_STAGED_STILLS`] and spills the rest
/// to host-backed staging (or job-owned temporary files without one).
struct StillStager {
    items: Vec<StagedStill>,
    leftovers: Vec<StagedTemp>,
    memory_bytes: usize,
    token: u64,
    next: u64,
    /// Next staged item to publish, so publication can resume in later steps.
    cursor: usize,
    /// The host said atomic batch publication is unsupported: skip it on later steps.
    staged_unsupported: bool,
    batch_unsupported: bool,
}

/// Whether this export stages its stills in the host so the whole set can be published by moving
/// staged entries without loading it into memory.
fn uses_staged_exclusive(settings: &ExportSettings) -> bool {
    settings.exclusive_output && settings.sink.is_some() && settings.sink_exclusive_staged.is_some() && settings.sink_staging.is_some()
}

const MAX_MEMORY_STAGED_STILLS: usize = 256 << 20;
/// Limits of publication work done in one export step.
const PUBLISH_FILES_PER_STEP: usize = 4;
const PUBLISH_BYTES_PER_STEP: u64 = 8 << 20;

/// Remove a staging file after a failed reopen, keeping it in `leftovers` when removal cannot finish.
fn stage_discard(stager: &mut StillStager, path: std::path::PathBuf, len: u64, identity: Option<(u64, u64)>, metadata: Option<&std::fs::Metadata>) {
    let modified = closed_staged_modified(&path, Some(len), identity).or_else(|| metadata.and_then(|m| m.modified().ok()));
    let staged = StagedTemp::File { path, len, identity, modified };
    if let Err(leftover) = staged.remove() {
        stager.leftovers.push(leftover);
    }
}

impl StillStager {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { items: Vec::new(), leftovers: Vec::new(), memory_bytes: 0, token, next: 0, cursor: 0, staged_unsupported: false, batch_unsupported: false }
    }

    fn create_temp(&mut self, settings: &ExportSettings, path: &str) -> Result<(std::path::PathBuf, std::fs::File)> {
        let fallback = std::env::temp_dir();
        let sibling = if settings.sink.is_some() {
            None
        } else {
            let output = std::path::Path::new(path);
            Some(output.parent().filter(|parent| !parent.as_os_str().is_empty()).map_or_else(|| std::path::PathBuf::from("."), std::path::Path::to_path_buf))
        };
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        if let Some(sibling) = sibling
            && sibling != fallback
        {
            dirs.push(sibling);
        }
        dirs.push(fallback);
        let mut last_error = None;
        for dir in dirs {
            loop {
                let temp = dir.join(format!(".fcstage-{}-{}-{}.tmp", std::process::id(), self.token, self.next));
                self.next += 1;
                let mut options = std::fs::OpenOptions::new();
                options.read(true).write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                match options.open(&temp) {
                    Ok(file) => return Ok((temp, file)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => {
                        last_error = Some(ExportError::Io(format!("{}: {e}", temp.display())));
                        break;
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| ExportError::Io("could not create a staging file".into())))
    }

    fn place_temp(&mut self, settings: &ExportSettings, path: &str, data: &[u8]) -> Result<StagedTemp> {
        if settings.sink.is_some()
            && let Some(staging) = settings.sink_staging.clone()
        {
            let temp = format!("/.fcstage-{}-{}.tmp", self.token, self.next);
            self.next += 1;
            if let Err(e) = (staging.write)(&temp, data) {
                let error = ExportError::Io(format!("{temp}: {e}"));
                let staged = StagedTemp::Host { staging, path: temp };
                if let Err(leftover) = staged.remove() {
                    self.leftovers.push(leftover);
                }
                return Err(error);
            }
            return Ok(StagedTemp::Host { staging, path: temp });
        }
        // The writer is closed at the end of this block, before its stamp is read: Windows can
        // update the last-write time on close.
        let (temp, written, handle_metadata, handle_identity) = {
            let (temp, mut file) = self.create_temp(settings, path)?;
            let written = std::io::Write::write_all(&mut file, data).and_then(|_| std::io::Write::flush(&mut file));
            // Capture ownership from the open handle before closing it: the path can be replaced by
            // another writer once the file is closed, so metadata read from the path cannot
            // establish that the bytes later published through it are this exporter's.
            (temp, written, file.metadata().ok(), staged_file_identity(&file))
        };
        let handle_len = handle_metadata.as_ref().map(|m| m.len());
        if let Err(e) = written {
            let error = ExportError::Io(format!("{}: {e}", temp.display()));
            let modified = closed_staged_modified(&temp, handle_len, handle_identity).or_else(|| handle_metadata.as_ref().and_then(|m| m.modified().ok()));
            let staged = StagedTemp::File { path: temp, len: handle_len.unwrap_or(0), identity: handle_identity, modified };
            if let Err(leftover) = staged.remove() {
                self.leftovers.push(leftover);
            }
            return Err(error);
        }
        let label = temp.display().to_string();
        let path_file = match open_staged_nonblocking(&temp) {
            Ok(file) => file,
            Err(e) => {
                stage_discard(self, temp.clone(), handle_len.unwrap_or(0), handle_identity, handle_metadata.as_ref());
                return Err(ExportError::Io(format!("{label}: {e}")));
            }
        };
        let path_metadata = match path_file.metadata() {
            Ok(metadata) => metadata,
            Err(e) => {
                stage_discard(self, temp.clone(), handle_len.unwrap_or(0), handle_identity, handle_metadata.as_ref());
                return Err(ExportError::Io(format!("{label}: {e}")));
            }
        };
        let same_identity = same_staged_identity(handle_identity, staged_file_identity(&path_file));
        if !path_metadata.is_file() || !same_identity || Some(path_metadata.len()) != handle_len {
            return Err(ExportError::Io(format!("{label}: staging file changed while closing")));
        }
        let modified = path_metadata.modified().ok();
        let staged = StagedTemp::File { path: temp, len: path_metadata.len(), identity: handle_identity, modified };
        Ok(staged)
    }

    fn stage_to_temp(&mut self, settings: &ExportSettings, path: String, data: &[u8]) -> Result<()> {
        let temp = self.place_temp(settings, &path, data)?;
        self.items.push(StagedStill { path, temp: Some(temp), data: Vec::new(), size: data.len() as u64 });
        Ok(())
    }

    fn stage(&mut self, settings: &ExportSettings, path: String, data: Vec<u8>) -> Result<()> {
        if settings.sink.is_some() && !uses_staged_exclusive(settings) && self.memory_bytes.saturating_add(data.len()) <= MAX_MEMORY_STAGED_STILLS {
            self.memory_bytes += data.len();
            let size = data.len() as u64;
            self.items.push(StagedStill { path, temp: None, data, size });
            return Ok(());
        }
        if settings.sink.is_some() && !uses_staged_exclusive(settings) {
            // Larger sink sequences spill staged frames to host-backed staging when the host offers
            // it, or to job-owned temporary files otherwise.
            for idx in 0..self.items.len() {
                if self.items[idx].temp.is_none() {
                    let data = std::mem::take(&mut self.items[idx].data);
                    let path = self.items[idx].path.clone();
                    match self.place_temp(settings, &path, &data) {
                        Ok(temp) => {
                            self.items[idx].temp = Some(temp);
                            self.memory_bytes = self.memory_bytes.saturating_sub(data.len());
                        }
                        Err(e) => {
                            self.items[idx].data = data;
                            return Err(e);
                        }
                    }
                }
            }
        }
        self.stage_to_temp(settings, path, &data)
    }

    /// Publish up to `PUBLISH_FILES_PER_STEP` files or `PUBLISH_BYTES_PER_STEP` bytes, returning
    /// the bytes written and whether all staged files are published. Cancellation stops before the
    /// next file; already published downloads or host handoffs stay in place and are reported.
    fn publish_batch(&mut self, settings: &ExportSettings, written: &mut Vec<String>, progress: &Progress) -> Result<(u64, bool)> {
        // An exclusive in-memory export publishes its whole set atomically when the host supports
        // it: a later collision leaves no delivered prefix. Host-staged files are published by
        // moving their staged entries, without loading the sequence into memory; a byte batch is
        // bounded so it can't gather an oversized set. Other hosts fall back to per-file
        // publication below.
        if settings.exclusive_output && settings.sink.is_some() {
            let remaining = &self.items[self.cursor..];
            let staged = settings.sink_exclusive_staged.as_ref().filter(|_| {
                !self.staged_unsupported && uses_staged_exclusive(settings) && remaining.iter().all(|item| matches!(&item.temp, Some(StagedTemp::Host { .. })))
            });
            if let Some(staged) = staged {
                let files: Vec<(String, String)> = remaining
                    .iter()
                    .filter_map(|item| match &item.temp {
                        Some(StagedTemp::Host { path, .. }) => Some((path.clone(), item.path.clone())),
                        _ => None,
                    })
                    .collect();
                let total = remaining.iter().fold(0u64, |sum, item| sum.saturating_add(item.size));
                match (staged.0)(&files) {
                    Ok(()) => {
                        for idx in self.cursor..self.items.len() {
                            self.items[idx].temp = None;
                            written.push(self.items[idx].path.clone());
                        }
                        self.cursor = self.items.len();
                        return Ok((total, true));
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::Unsupported => return Err(ExportError::Io(e.to_string())),
                    Err(_) => self.staged_unsupported = true,
                }
            }
            if let Some(batch) = settings.sink_exclusive_batch.as_ref().filter(|_| !self.batch_unsupported) {
                let total: u64 = remaining.iter().fold(0u64, |sum, item| sum.saturating_add(item.size));
                if remaining.len() > PUBLISH_FILES_PER_STEP || total > PUBLISH_BYTES_PER_STEP {
                    return Err(ExportError::Unsupported(format!(
                        "atomic publication of {} files ({total} bytes) exceeds the {PUBLISH_FILES_PER_STEP}-file / {PUBLISH_BYTES_PER_STEP}-byte step limit",
                        remaining.len()
                    )));
                }
                let mut files = Vec::with_capacity(remaining.len());
                let mut total_written = 0u64;
                for item in remaining {
                    let data = match &item.temp {
                        Some(temp) => temp.read()?,
                        None => item.data.clone(),
                    };
                    total_written = total_written.saturating_add(data.len() as u64);
                    files.push((item.path.clone(), data));
                }
                match (batch.0)(&files) {
                    Ok(()) => {
                        for idx in self.cursor..self.items.len() {
                            if let Some(temp) = self.items[idx].temp.take()
                                && let Err(leftover) = temp.remove()
                            {
                                self.leftovers.push(leftover);
                            }
                            written.push(self.items[idx].path.clone());
                        }
                        self.cursor = self.items.len();
                        return Ok((total_written, true));
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::Unsupported => return Err(ExportError::Io(e.to_string())),
                    Err(_) => self.batch_unsupported = true,
                }
            }
        }
        let mut total = 0u64;
        let mut count = 0usize;
        while self.cursor < self.items.len() {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err(ExportError::Cancelled);
            }
            if count > 0
                && (count >= PUBLISH_FILES_PER_STEP
                    || total >= PUBLISH_BYTES_PER_STEP
                    || total.saturating_add(self.items[self.cursor].size) > PUBLISH_BYTES_PER_STEP)
            {
                break;
            }
            let i = self.cursor;
            let path = self.items[i].path.clone();
            let temp = self.items[i].temp.take();
            let read = match &temp {
                Some(t) => t.read(),
                None => Ok(std::mem::take(&mut self.items[i].data)),
            };
            let data = match read {
                Ok(data) => data,
                Err(e) => {
                    self.items[i].temp = temp;
                    return Err(e);
                }
            };
            let res = write_output(settings, &path, data);
            let n = match res {
                Ok(n) => n,
                Err(e) => {
                    self.items[i].temp = temp;
                    return Err(e);
                }
            };
            total += n;
            self.cursor += 1;
            count += 1;
            written.push(path);
            if let Some(t) = temp
                && let Err(leftover) = t.remove()
            {
                self.items[i].temp = Some(leftover);
            }
        }
        Ok((total, self.cursor >= self.items.len()))
    }
}

impl Drop for StillStager {
    fn drop(&mut self) {
        for item in &mut self.items {
            if let Some(temp) = item.temp.take() {
                let _ = temp.remove();
            }
        }
        for temp in self.leftovers.drain(..) {
            let _ = temp.remove();
        }
    }
}

/// Published files are left in place: a removal cannot guarantee it still removes the job's own
/// file after a separate identity check, so report them instead.
fn rollback_owned(written: &[String]) -> Vec<String> {
    written.to_vec()
}

/// Render the still/GIF frames `[f, end)` for one batch, isolating the per-thread pending flag.
/// A deferred frame leaves the batch to be rendered again by the next call.
fn render_still_frames(pipe: &pipeline::Pipeline, f: i64, end: i64, sources: &dyn SourceProvider) -> (Vec<Vec<u8>>, bool) {
    let deferred = std::sync::atomic::AtomicBool::new(false);
    let frames: Vec<Vec<u8>> = (f..end)
        .into_par_iter()
        .map(|fi| {
            let earlier_pending = filmcraft_media::pending::save();
            let earlier_optional = filmcraft_media::optional::save();
            let earlier_coded = filmcraft_media::coded::suspend();
            let rgba = pipe.frame(fi, sources).0;
            let required = filmcraft_media::pending::take();
            let optional = filmcraft_media::optional::take_deferred();
            filmcraft_media::pending::restore(earlier_pending);
            filmcraft_media::optional::restore(earlier_optional);
            filmcraft_media::coded::restore(earlier_coded);
            if required || optional {
                deferred.store(true, Ordering::Relaxed);
            }
            rgba
        })
        .collect();
    (frames, deferred.load(Ordering::Relaxed))
}

/// A still image sequence or GIF export advanced one batch at a time. The pipeline and its
/// decoders stay open while media loads: a deferred batch is rendered again on the next step,
/// instead of restarting the export from a cold decoder.
pub struct ImageExporter {
    pipe: pipeline::Pipeline,
    settings: ExportSettings,
    f0: i64,
    f1: i64,
    next: i64,
    batch: i64,
    count: u64,
    w: u32,
    h: u32,
    gif_buf: SharedBuf,
    gif: Option<image::codecs::gif::GifEncoder<SharedBuf>>,
    stager: StillStager,
    written_paths: Vec<String>,
    published_bytes: u64,
    t0: web_time::Instant,
}

impl ImageExporter {
    /// Set up a still sequence or GIF export; sets `progress.total`.
    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        if !image_stepped(settings.format) {
            return Err(ExportError::Unsupported(format!("{} is not a still or GIF export", settings.format.label())));
        }
        settings.validate()?;
        let range = export_range(&project, seq, settings)?;
        let pipe = pipeline::Pipeline::new(project, seq, settings, false)?;
        let batch = pipe.render_batch_limit(rayon::current_num_threads().clamp(2, 16) as i64);
        let (f0, f1) = frame_span(pipe.rate, range);
        let count = (f1 - f0) as u64;
        let (w, h) = (pipe.w, pipe.h);
        if !settings.part_of_batch {
            progress.total.store(count, Ordering::Relaxed);
            progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
        }
        let gif_buf = SharedBuf::default();
        let gif = if settings.format == Format::Gif {
            let mut enc = image::codecs::gif::GifEncoder::new_with_speed(gif_buf.clone(), 10);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).map_err(|e| ExportError::Encode(e.to_string()))?;
            Some(enc)
        } else {
            None
        };
        Ok(Self {
            pipe,
            settings: settings.clone(),
            f0,
            f1,
            next: f0,
            batch,
            count,
            w,
            h,
            gif_buf,
            gif,
            stager: StillStager::new(),
            written_paths: Vec::new(),
            published_bytes: 0,
            t0: web_time::Instant::now(),
        })
    }

    /// Render, encode and stage the next batch (or finish the output).
    pub fn set_batch(&mut self, n: i64) {
        self.batch = self.pipe.render_batch_limit(n.max(1));
    }

    /// Stop a cancelled export, reporting any files already delivered in earlier publication steps.
    fn cancelled(&self, progress: &Progress) -> Result<Step> {
        if !self.written_paths.is_empty() {
            let note = format!("left published files in place: {}", self.written_paths.join(", "));
            progress.warnings.lock().unwrap_or_else(PoisonError::into_inner).push(note);
        }
        Err(ExportError::Cancelled)
    }

    pub fn step(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        if progress.cancel.load(Ordering::Relaxed) {
            return self.cancelled(progress);
        }
        if self.next < self.f1 {
            let f = self.next;
            let end = f.saturating_add(self.batch).min(self.f1);
            let (frames, deferred) = render_still_frames(&self.pipe, f, end, sources);
            if deferred {
                return Ok(Step::Pending);
            }
            if let Some(enc) = self.gif.as_mut() {
                for (fi, mut rgba) in (f..end).zip(frames) {
                    // GIF89a has one transparent palette index, not partial alpha. Decide
                    // coverage before quantization and keep the straight colour of visible pixels.
                    if self.settings.keeps_alpha() {
                        for px in rgba.as_chunks_mut::<4>().0 {
                            if px[3] < 128 {
                                *px = [0; 4];
                            } else {
                                px[3] = 255;
                            }
                        }
                    }
                    let img = image::RgbaImage::from_raw(self.w, self.h, rgba).ok_or_else(|| ExportError::Encode("frame".into()))?;
                    let delay = image::Delay::from_numer_denom_ms(u32::from(gif_delay_cs(self.pipe.rate, fi - self.f0)) * 10, 1);
                    enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).map_err(|e| ExportError::Encode(e.to_string()))?;
                }
            } else {
                let settings = &self.settings;
                let (f0, w, h, count) = (self.f0, self.w, self.h, self.count);
                let encoded: Vec<Result<(String, Vec<u8>)>> = frames
                    .into_par_iter()
                    .enumerate()
                    .map(|(i, rgba)| {
                        let fi = f + i as i64;
                        let path = pcm::image_sequence_path(&settings.path, (fi - f0) as u64, count);
                        let data = encode_still_with(settings.format, rgba, w, h, settings.alpha, settings.quality, settings.exr_compression)?;
                        Ok((path, data))
                    })
                    .collect();
                let mut first_error = None;
                let direct = self.settings.sink.is_none() && !self.settings.exclusive_output;
                for r in encoded {
                    match r {
                        Ok((path, data)) => {
                            if direct {
                                // A native nonexclusive sequence writes each rendered batch at once,
                                // as before staging existed, so a later writer's update is not lost.
                                let n = write_output(&self.settings, &path, data)?;
                                self.published_bytes += n;
                                self.written_paths.push(path);
                            } else {
                                self.stager.stage(&self.settings, path, data)?;
                            }
                        }
                        Err(e) => {
                            if first_error.is_none() {
                                first_error = Some(e);
                            }
                        }
                    }
                }
                if let Some(e) = first_error {
                    return Err(e);
                }
            }
            if end < self.f1 || self.settings.part_of_batch {
                progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
            }
            self.next = end;
            return Ok(Step::Progress);
        }
        if progress.cancel.load(Ordering::Relaxed) {
            return self.cancelled(progress);
        }
        if !self.settings.part_of_batch {
            progress.set_status("Publishing output…");
        }
        let gif = self.gif.take();
        let result = if let Some(enc) = gif {
            let buf = self.gif_buf.clone();
            drop(enc);
            let data = std::mem::take(&mut *buf.0.lock().unwrap_or_else(PoisonError::into_inner));
            write_output(&self.settings, &self.settings.path, data).map(|n| (n, true))
        } else {
            let Self { settings, stager, written_paths, .. } = self;
            let r = stager.publish_batch(settings, written_paths, progress);
            if !settings.part_of_batch && settings.format.is_image_sequence() {
                progress.done.store(stager.cursor as u64, Ordering::Relaxed);
            }
            r
        };
        let (bytes, done) = match result {
            Ok(v) => v,
            Err(e) => {
                if !self.written_paths.is_empty() && (self.settings.exclusive_output || matches!(e, ExportError::Cancelled)) {
                    let left = rollback_owned(&self.written_paths);
                    if !left.is_empty() {
                        let note = format!("left published files in place: {}", left.join(", "));
                        if matches!(e, ExportError::Cancelled) {
                            progress.warnings.lock().unwrap_or_else(PoisonError::into_inner).push(note);
                            return Err(e);
                        }
                        return Err(ExportError::Io(format!("{e}; {note}")));
                    }
                }
                return Err(e);
            }
        };
        let bytes = self.published_bytes + bytes;
        self.published_bytes = bytes;
        if !done {
            return Ok(Step::Progress);
        }
        if !self.settings.part_of_batch {
            progress.done.store(self.count, Ordering::Relaxed);
        }
        let secs = self.t0.elapsed().as_secs_f64();
        if !self.settings.part_of_batch {
            progress.finished.store(true, Ordering::Relaxed);
            progress.set_status(format!("Done in {secs:.1}s"));
        }
        let path = if self.settings.format.is_image_sequence() && self.count > 0 {
            pcm::image_sequence_path(&self.settings.path, 0, self.count)
        } else {
            self.settings.path.clone()
        };
        Ok(Step::Done(Report { path, frames: self.count, seconds: secs, bytes, render_fps: self.count as f64 / secs.max(1e-6), ..Default::default() }))
    }
}

/// [`export`] on the threads it is called from.
fn export_here(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    settings.validate()?;
    if stepped(settings.format) {
        let mut ex = Exporter::new(project.clone(), seq, settings, progress)?;
        loop {
            match ex.step(sources, progress)? {
                Step::Progress => {}
                Step::Done(r) => return Ok(r),
                // only asynchronous (web) sources defer; a blocking export cannot wait for them
                Step::Pending => return Err(ExportError::Io("media data is still loading; run the export as a stepped job".into())),
            }
        }
    }
    if image_stepped(settings.format) {
        let mut ex = ImageExporter::new(project.clone(), seq, settings, progress)?;
        loop {
            match ex.step(sources, progress)? {
                Step::Progress => {}
                Step::Done(r) => return Ok(r),
                // only asynchronous (web) sources defer; the browser runs this export stepped
                Step::Pending => return Err(ExportError::Io("media data is still loading; run the export as a stepped job".into())),
            }
        }
    }
    let t0 = web_time::Instant::now();
    let range = export_range(project, seq, settings)?;
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    let (bytes, nframes) = match settings.format {
        Format::Aac => aac_out::export(project, seq, settings, range, sources, progress)?,
        Format::Mp3 => mp3_out::export(project, seq, settings, range, sources, progress)?,
        Format::Wav | Format::Aiff | Format::Flac => {
            let mut a = audio_out::AudioOut::new(project.clone(), seq, settings, range)?;
            let (ch, sr, fmt) = (a.channels as u16, a.sr, settings.audio.sample_format());
            let frames = a.remaining();
            // the sizes are known up front: refuse an AIFF that cannot hold them before measuring
            let mut writer = match settings.format {
                Format::Flac => {
                    let mut cfg = craft_audio::flac::EncoderConfig::new(sr, ch as u8, fmt.bits() as u8);
                    cfg.level = settings.audio.flac_level.min(8);
                    AudioWriter::Flac(Box::new(craft_audio::flac::Encoder::new(cfg).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?))
                }
                Format::Wav => AudioWriter::Pcm(pcm::PcmContainer::Wav),
                _ => AudioWriter::Pcm(pcm::PcmContainer::Aiff),
            };
            let head = match &writer {
                AudioWriter::Pcm(c) => pcm::header(*c, ch, sr, fmt, frames).map_err(ExportError::Unsupported)?,
                AudioWriter::Flac(enc) => enc.header(&[]),
            };
            // one second per chunk: memory stays flat however long the range is
            let chunk = i64::from(sr.max(1));
            if !settings.part_of_batch {
                progress.total.store(frames.div_ceil(chunk as u64).max(1), Ordering::Relaxed);
                progress.set_status(format!("Exporting audio ({})", settings.format.label()));
            }
            a.measure(settings, sources, &cancelled)?;
            *progress.loudness.lock().unwrap_or_else(PoisonError::into_inner) = a.loudness;
            let mut out = Out::create(settings)?;
            let io = |e: std::io::Error| ExportError::Io(e.to_string());
            out.write_all(&head).map_err(io)?;
            let mut buf = Vec::new();
            while let Some(planar) = a.pull(a.out.saturating_add(chunk), sources) {
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                buf.clear();
                match &mut writer {
                    AudioWriter::Pcm(c) => pcm::encode(*c, &audio_out::interleave(&planar), fmt, &mut buf),
                    AudioWriter::Flac(enc) => {
                        let ints: Vec<Vec<i32>> = planar.iter().map(|c| c.iter().map(|&s| fmt.quantise(s)).collect()).collect();
                        let refs: Vec<&[i32]> = ints.iter().map(Vec::as_slice).collect();
                        buf = enc.encode(&refs).map_err(|e| ExportError::Encode(format!("FLAC: {e}")))?;
                    }
                }
                out.write_all(&buf).map_err(io)?;
                if !settings.part_of_batch {
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
            }
            match &mut writer {
                AudioWriter::Pcm(_) => out.write_all(pcm::pad(frames, ch, fmt)).map_err(io)?,
                AudioWriter::Flac(enc) => {
                    out.write_all(&enc.finish()).map_err(io)?;
                    // the frame sizes and MD5 are known now: fill them into STREAMINFO
                    use std::io::{Seek, SeekFrom};
                    out.seek(SeekFrom::Start(craft_audio::flac::STREAMINFO_OFFSET)).map_err(io)?;
                    out.write_all(&enc.streaminfo()).map_err(io)?;
                    out.seek(SeekFrom::End(0)).map_err(io)?;
                }
            }
            let n = out.finish(settings)?;
            if settings.part_of_batch {
                progress.done.store(1, Ordering::Relaxed);
            }
            (n, frames)
        }
        _ => {
            // Handled by the stepped exporter above; reaching here would be a dispatch bug.
            return Err(ExportError::Unsupported(format!("{:?} must run as a stepped export", settings.format)));
        }
    };
    let secs = t0.elapsed().as_secs_f64();
    if !settings.part_of_batch {
        progress.finished.store(true, Ordering::Relaxed);
        progress.set_status(format!("Done in {secs:.1}s"));
    }
    // an image sequence writes numbered stills, never `settings.path` itself: report its first
    // still, the name `file.import` and `probe --image-sequence` take for the sequence (#4009)
    let path = if settings.format.is_image_sequence() && nframes > 0 { pcm::image_sequence_path(&settings.path, 0, nframes) } else { settings.path.clone() };
    Ok(Report { path, frames: nframes, seconds: secs, bytes, render_fps: nframes as f64 / secs.max(1e-6), ..Default::default() })
}
