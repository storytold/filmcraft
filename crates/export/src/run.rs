use super::format::{ExportSettings, Format};
use super::output::{AudioWriter, Out, SharedBuf, write_output};
use super::still_encode::encode_still_with;
use super::{
    Arc, ExportError, Exporter, FrameRate, IntoParallelIterator, ItemId, Ordering, ParallelIterator, PoisonError, Progress, Project, Report, Result,
    SourceProvider, Step, Tick, TimeRange, Write, aac_out, audio_out, mp3_out, pcm, pipeline, stepped,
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
///
/// A single file on disk is rendered next to its destination and takes the destination's name only
/// once it is complete (a file with more than one name is overwritten in place instead), so a failed
/// or cancelled export leaves any earlier file at that path as it was (#2793).
pub fn export(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    let Some((staged, file, destination)) = reserve_staging(settings)? else { return export_pooled(project, seq, settings, sources, progress) };
    // declared before `staging`, so the reserved file is closed before the guard removes it
    let mut guard = StagingGuard { path: staged.clone(), progress, armed: true };
    let mut staging = settings.clone();
    staging.path = staged.clone();
    staging.output_file = Some(Arc::new(file));
    progress.staged.store(true, Ordering::Relaxed);
    let result = export_pooled(project, seq, &staging, sources, progress);
    progress.staged.store(false, Ordering::Relaxed);
    // the reserved file is closed before it is renamed or removed (Windows can't rename it open)
    drop(staging);
    let mut report = result?;
    let published = publish(&staged, &destination);
    // a failed rename or copy keeps the finished file the error points to
    guard.armed = false;
    if let Err(e) = published {
        return Err(ExportError::Io(format!("{}: {e} (the finished export is in {staged})", settings.path)));
    }
    report.path = settings.path.clone();
    if !settings.part_of_batch {
        progress.finish_staged(report.seconds);
    }
    Ok(report)
}

/// Gives the finished export at `staged` the destination's place. A destination with more than one
/// name (hard links) is overwritten in place, so every name sees the new export: a rename would give
/// it to this name alone and leave the others on the earlier file. Only a finished render gets here,
/// so a cancel or a failure leaves the earlier export under every name. Any other destination is
/// renamed over, so no name ever leads to half an export.
fn publish(staged: &str, destination: &std::path::Path) -> std::io::Result<()> {
    if !has_other_names(destination) {
        return std::fs::rename(staged, destination);
    }
    let mut from = std::fs::File::open(staged)?;
    // not truncated first: the earlier export stays whole until the copy over it starts
    let mut to = std::fs::OpenOptions::new().write(true).open(destination)?;
    let len = std::io::copy(&mut from, &mut to)?;
    to.set_len(len)?;
    to.sync_all()?;
    drop(from);
    // the export is in place; a staging file that can't be removed is only left over
    let _ = std::fs::remove_file(staged);
    Ok(())
}

/// Whether the file at `path` has another name too. Windows has no stable way to tell in `std`, so
/// there a destination is always renamed over.
#[cfg(unix)]
fn has_other_names(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| m.nlink() > 1)
}

#[cfg(not(unix))]
fn has_other_names(_: &std::path::Path) -> bool {
    false
}

/// Cleans up a staged export that didn't reach its rename, on an error or a panic alike: the
/// staging file is removed and `finished` is no longer held back.
struct StagingGuard<'a> {
    path: String,
    progress: &'a Progress,
    armed: bool,
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        self.progress.staged.store(false, Ordering::Relaxed);
        self.progress.staged_status.lock().unwrap_or_else(PoisonError::into_inner).take();
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Reserve the file an export to one file on disk is rendered to before it takes the destination's
/// name: a new hidden file next to it, with the same extension (the AAC writer chooses ADTS by it),
/// created exclusively so two exports to one destination never share it and no other file is
/// truncated. Returns it with the path it is renamed to. None when the output goes to a sink or an
/// already reserved file, must not replace one, or is several files (image sequences, MXF OP-Atom).
///
/// A rename needs only the folder's permission, so an existing destination is first opened for
/// writing, without truncating it: a read-only or locked file refuses the export before anything is
/// rendered, as opening it in place did. A destination that is a link is replaced where it leads,
/// as writing through the link did, so the link stays a link; a link that leads nowhere yet is
/// written through in place. A destination with more than one name is overwritten in place once
/// the render is finished ([`publish`]). The staging file has the group and permissions of the file
/// it replaces ([`create_staging`]).
fn reserve_staging(settings: &ExportSettings) -> Result<Option<(String, std::fs::File, std::path::PathBuf)>> {
    if cfg!(target_arch = "wasm32")
        || settings.sink.is_some()
        || settings.output_file.is_some()
        // creates its file only where none is: a rename would replace one made in the meantime
        || settings.exclusive_output
        || settings.format.is_image_sequence()
        || settings.format == Format::MxfOpAtom
    {
        return Ok(None);
    }
    let destination = match std::fs::symlink_metadata(&settings.path) {
        Ok(meta) if meta.file_type().is_symlink() => match std::fs::canonicalize(&settings.path) {
            Ok(target) => target,
            Err(_) => return Ok(None),
        },
        _ => std::path::PathBuf::from(&settings.path),
    };
    let earlier = match std::fs::OpenOptions::new().write(true).open(&destination).and_then(|f| f.metadata()) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(ExportError::Io(format!("{}: {e}", settings.path))),
    };
    let path = destination.as_path();
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Ok(None) };
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    for n in 0..64u32 {
        let tag = if n == 0 { String::new() } else { n.to_string() };
        let staged = path.with_file_name(format!(".{stem}.part{tag}{ext}")).to_string_lossy().into_owned();
        match create_staging(&staged, earlier.as_ref()) {
            Ok(file) => return Ok(Some((staged, file, path.to_path_buf()))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ExportError::Io(format!("{staged}: {e}"))),
        }
    }
    Err(ExportError::Io(format!("{}: too many unfinished exports beside it (.{stem}.part*{ext})", settings.path)))
}

/// Creates the staging file at `staged`, where no file may be yet. It takes the place of the
/// `earlier` file, if there is one, so it gets that file's group and permissions, which writing in
/// place kept: an export over a private file must not open it to others. It starts closed to
/// everyone else, and stays so if the permissions can't be set. Where the group can't be kept, the
/// staging file's own group gets no access. Access control lists and the owner are not carried over.
#[cfg(unix)]
fn create_staging(staged: &str, earlier: Option<&std::fs::Metadata>) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    let Some(earlier) = earlier else { return options.open(staged) };
    let file = options.mode(0o600).open(staged)?;
    let same_group = file.metadata().is_ok_and(|m| m.gid() == earlier.gid()) || fchown(&file, None, Some(earlier.gid())).is_ok();
    let mode = earlier.mode() & if same_group { 0o777 } else { 0o707 };
    // some file systems have no permissions to set: the export goes on with the file as created
    let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
    Ok(file)
}

#[cfg(not(unix))]
fn create_staging(staged: &str, _: Option<&std::fs::Metadata>) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(staged)
}

fn export_pooled(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, sources: &dyn SourceProvider, progress: &Progress) -> Result<Report> {
    match capped_pool(settings.max_threads) {
        Some(pool) => pool.install(|| export_here(project, seq, settings, sources, progress)),
        None => export_here(project, seq, settings, sources, progress),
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
            let pipe = pipeline::Pipeline::new(project.clone(), seq, settings, false)?;
            let batch = pipe.render_batch_limit(batch);
            let (f0, f1) = frame_span(pipe.rate, range);
            let count = (f1 - f0) as u64;
            let (w, h) = (pipe.w, pipe.h);
            if !settings.part_of_batch {
                progress.total.store(count, Ordering::Relaxed);
                progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
            }
            let mut total = 0u64;
            let gif_buf = SharedBuf::default();
            let mut gif = if settings.format == Format::Gif {
                let mut enc = image::codecs::gif::GifEncoder::new_with_speed(gif_buf.clone(), 10);
                enc.set_repeat(image::codecs::gif::Repeat::Infinite).map_err(|e| ExportError::Encode(e.to_string()))?;
                Some(enc)
            } else {
                None
            };
            let mut f = f0;
            while f < f1 {
                if cancelled() {
                    return Err(ExportError::Cancelled);
                }
                let end = (f + batch).min(f1);
                if let Some(enc) = gif.as_mut() {
                    let frames: Vec<Vec<u8>> = (f..end).into_par_iter().map(|fi| pipe.frame(fi, sources).0).collect();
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
                    let written: Vec<Result<u64>> = (f..end)
                        .into_par_iter()
                        .map(|fi| {
                            let data = encode_still_with(
                                settings.format,
                                pipe.frame(fi, sources).0,
                                w,
                                h,
                                settings.alpha,
                                settings.quality,
                                settings.exr_compression,
                            )?;
                            write_output(settings, &pcm::image_sequence_path(&settings.path, (fi - f0) as u64, count), data)
                        })
                        .collect();
                    for r in written {
                        total += r?;
                    }
                }
                progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
                f = end;
            }
            if let Some(enc) = gif {
                let buf = gif_buf.clone();
                drop(enc);
                let data = std::mem::take(&mut *buf.0.lock().unwrap_or_else(PoisonError::into_inner));
                total = write_output(settings, &settings.path, data)?;
            }
            (total, count)
        }
        _ => {
            // Handled by the stepped exporter above; reaching here would be a dispatch bug.
            return Err(ExportError::Unsupported(format!("{:?} must run as a stepped export", settings.format)));
        }
    };
    let secs = t0.elapsed().as_secs_f64();
    if !settings.part_of_batch {
        progress.set_done(format!("Done in {secs:.1}s"));
    }
    // an image sequence writes numbered stills, never `settings.path` itself: report its first
    // still, the name `file.import` and `probe --image-sequence` take for the sequence (#4009)
    let path = if settings.format.is_image_sequence() && nframes > 0 { pcm::image_sequence_path(&settings.path, 0, nframes) } else { settings.path.clone() };
    Ok(Report { path, frames: nframes, seconds: secs, bytes, render_fps: nframes as f64 / secs.max(1e-6), ..Default::default() })
}
