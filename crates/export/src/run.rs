use super::format::{ExportSettings, Format};
use super::output::{AudioWriter, Out, SharedBuf, write_output};
use super::still_encode::encode_still_with;
use super::{
    Arc, ExportError, Exporter, FrameRate, IndexedParallelIterator, IntoParallelIterator, ItemId, Ordering, ParallelIterator, PoisonError, Progress, Project,
    Report, Result, SourceProvider, Step, Tick, TimeRange, Write, aac_out, audio_out, mp3_out, pcm, pipeline, stepped,
};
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

/// One still waiting for publication: its encoded bytes in a job-owned temporary file, or in
/// memory for an in-memory sink under a bounded staging budget.
struct StagedStill {
    path: String,
    temp: Option<std::path::PathBuf>,
    data: Vec<u8>,
}

/// Stages encoded stills until the whole sequence is ready, then publishes them. Temporary
/// files are removed on drop; an in-memory sink keeps at most [`MAX_MEMORY_STAGED_STILLS`].
struct StillStager {
    items: Vec<StagedStill>,
    memory_bytes: usize,
    token: u64,
    next: u64,
}

const MAX_MEMORY_STAGED_STILLS: usize = 256 << 20;

impl StillStager {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { items: Vec::new(), memory_bytes: 0, token, next: 0 }
    }

    fn create_temp(&mut self, settings: &ExportSettings, path: &str) -> Result<(std::path::PathBuf, std::fs::File)> {
        let dir = if settings.sink.is_some() {
            std::env::temp_dir()
        } else {
            let output = std::path::Path::new(path);
            output.parent().filter(|parent| !parent.as_os_str().is_empty()).map_or_else(|| std::path::PathBuf::from("."), std::path::Path::to_path_buf)
        };
        loop {
            let temp = dir.join(format!(".fcstage-{}-{}-{}.tmp", std::process::id(), self.token, self.next));
            self.next += 1;
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => return Ok((temp, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ExportError::Io(format!("{}: {e}", temp.display()))),
            }
        }
    }

    fn stage_to_temp(&mut self, settings: &ExportSettings, path: String, data: &[u8]) -> Result<()> {
        let (temp, mut file) = self.create_temp(settings, &path)?;
        let io = |e: std::io::Error| ExportError::Io(format!("{}: {e}", temp.display()));
        // Register the file before writing so a failed write still removes the partial staging file.
        self.items.push(StagedStill { path, temp: Some(temp.clone()), data: Vec::new() });
        std::io::Write::write_all(&mut file, data).map_err(io)?;
        std::io::Write::flush(&mut file).map_err(io)?;
        Ok(())
    }

    fn stage(&mut self, settings: &ExportSettings, path: String, data: Vec<u8>) -> Result<()> {
        if settings.sink.is_some() && self.memory_bytes.saturating_add(data.len()) <= MAX_MEMORY_STAGED_STILLS {
            self.memory_bytes += data.len();
            self.items.push(StagedStill { path, temp: None, data });
            return Ok(());
        }
        if settings.sink.is_some() {
            // Larger sink sequences spill staged frames to host-backed temporary files.
            for idx in 0..self.items.len() {
                if self.items[idx].temp.is_none() {
                    let data = std::mem::take(&mut self.items[idx].data);
                    let path = self.items[idx].path.clone();
                    let (temp, mut file) = self.create_temp(settings, &path)?;
                    let io = |e: std::io::Error| ExportError::Io(format!("{}: {e}", temp.display()));
                    self.items[idx].temp = Some(temp.clone());
                    self.memory_bytes = self.memory_bytes.saturating_sub(data.len());
                    std::io::Write::write_all(&mut file, &data).map_err(io)?;
                    std::io::Write::flush(&mut file).map_err(io)?;
                }
            }
        }
        self.stage_to_temp(settings, path, &data)
    }

    fn publish(&mut self, settings: &ExportSettings, cancelled: &impl Fn() -> bool, written: &mut Vec<String>) -> Result<u64> {
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        let mut total = 0u64;
        for i in 0..self.items.len() {
            if i > 0 && cancelled() {
                return Err(ExportError::Cancelled);
            }
            let path = self.items[i].path.clone();
            let data = match &self.items[i].temp {
                Some(temp) => std::fs::read(temp).map_err(|e| ExportError::Io(format!("{}: {e}", temp.display())))?,
                None => std::mem::take(&mut self.items[i].data),
            };
            let n = write_output(settings, &path, data)?;
            total += n;
            written.push(path);
            if let Some(temp) = self.items[i].temp.clone()
                && std::fs::remove_file(&temp).is_ok()
            {
                self.items[i].temp = None;
            }
        }
        Ok(total)
    }
}

impl Drop for StillStager {
    fn drop(&mut self) {
        for item in &self.items {
            if let Some(temp) = &item.temp {
                let _ = std::fs::remove_file(temp);
            }
        }
    }
}

/// Published files are left in place: a removal cannot guarantee it still removes the job's own
/// file after a separate identity check, so report them instead.
fn rollback_owned(written: &[String]) -> Vec<String> {
    written.to_vec()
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
    let t0 = web_time::Instant::now();
    let range = export_range(project, seq, settings)?;
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    let batch = rayon::current_num_threads().clamp(2, 16) as i64;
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
        f if f.is_image_sequence() || f == Format::Gif => {
            let mut written_paths: Vec<String> = Vec::new();
            let result = (|| -> Result<(u64, u64)> {
                let pipe = pipeline::Pipeline::new(project.clone(), seq, settings, false)?;
                let batch = pipe.render_batch_limit(batch);
                let (f0, f1) = frame_span(pipe.rate, range);
                let count = (f1 - f0) as u64;
                let (w, h) = (pipe.w, pipe.h);
                if !settings.part_of_batch {
                    progress.total.store(count, Ordering::Relaxed);
                    progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
                }
                let gif_buf = SharedBuf::default();
                let mut gif = if settings.format == Format::Gif {
                    let mut enc = image::codecs::gif::GifEncoder::new_with_speed(gif_buf.clone(), 10);
                    enc.set_repeat(image::codecs::gif::Repeat::Infinite).map_err(|e| ExportError::Encode(e.to_string()))?;
                    Some(enc)
                } else {
                    None
                };
                let mut stager = StillStager::new();
                let mut f = f0;
                while f < f1 {
                    if cancelled() {
                        return Err(ExportError::Cancelled);
                    }
                    let end = (f + batch).min(f1);
                    let deferred = std::sync::atomic::AtomicBool::new(false);
                    let render = |fi: i64| {
                        let earlier_pending = filmcraft_media::pending::save();
                        let earlier_optional = filmcraft_media::optional::save();
                        let rgba = pipe.frame(fi, sources).0;
                        let required = filmcraft_media::pending::take();
                        let optional = filmcraft_media::optional::take_deferred();
                        filmcraft_media::pending::restore(earlier_pending);
                        filmcraft_media::optional::restore(earlier_optional);
                        if required || optional {
                            deferred.store(true, Ordering::Relaxed);
                        }
                        rgba
                    };
                    if let Some(enc) = gif.as_mut() {
                        let frames: Vec<Vec<u8>> = (f..end).into_par_iter().map(&render).collect();
                        if deferred.load(Ordering::Relaxed) {
                            return Err(ExportError::Io("media data is still loading; retry the export once it has loaded".into()));
                        }
                        for (fi, mut rgba) in (f..end).zip(frames) {
                            // GIF89a has one transparent palette index, not partial alpha. Decide
                            // coverage before quantization and keep the straight colour of visible pixels.
                            if settings.keeps_alpha() {
                                for px in rgba.as_chunks_mut::<4>().0 {
                                    if px[3] < 128 {
                                        *px = [0; 4];
                                    } else {
                                        px[3] = 255;
                                    }
                                }
                            }
                            let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| ExportError::Encode("frame".into()))?;
                            let delay = image::Delay::from_numer_denom_ms(u32::from(gif_delay_cs(pipe.rate, fi - f0)) * 10, 1);
                            enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).map_err(|e| ExportError::Encode(e.to_string()))?;
                        }
                    } else {
                        let frames: Vec<Vec<u8>> = (f..end).into_par_iter().map(render).collect();
                        if deferred.load(Ordering::Relaxed) {
                            return Err(ExportError::Io("media data is still loading; retry the export once it has loaded".into()));
                        }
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
                        for r in encoded {
                            match r {
                                Ok((path, data)) => stager.stage(settings, path, data)?,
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
                    progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
                    f = end;
                }
                let total = if let Some(enc) = gif {
                    let buf = gif_buf.clone();
                    drop(enc);
                    let data = std::mem::take(&mut *buf.0.lock().unwrap_or_else(PoisonError::into_inner));
                    write_output(settings, &settings.path, data)?
                } else {
                    // Publish the stills only once every frame is ready, so a deferred retry
                    // starts with no files written (including through an output sink).
                    stager.publish(settings, &cancelled, &mut written_paths)?
                };
                Ok((total, count))
            })();
            match result {
                Ok(v) => v,
                Err(e) => {
                    if settings.sink.is_none() && settings.exclusive_output {
                        let left = rollback_owned(&written_paths);
                        if !left.is_empty() {
                            return Err(ExportError::Io(format!("{e}; left published files in place: {}", left.join(", "))));
                        }
                    }
                    return Err(e);
                }
            }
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
