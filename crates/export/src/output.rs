use super::format::ExportSettings;
use super::{Arc, ExportError, Mutex, PoisonError, Result, Write, pcm};

/// Receives in-memory export output: `(path, bytes)` per finished file.
#[derive(Clone)]
pub struct OutputSink(pub Arc<dyn Fn(&str, Vec<u8>) -> std::io::Result<()> + Send + Sync>);

impl std::fmt::Debug for OutputSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutputSink")
    }
}

/// How an audio-only export codes its samples.
pub(crate) enum AudioWriter {
    Pcm(pcm::PcmContainer),
    Flac(Box<craft_audio::flac::Encoder>),
}

/// An export's output file: on disk, or in memory for an [`OutputSink`].
pub(crate) enum Out {
    File(std::io::BufWriter<std::fs::File>),
    #[cfg(not(target_arch = "wasm32"))]
    Staged(std::io::BufWriter<tempfile::NamedTempFile>, Box<Destination>),
    Mem(std::io::Cursor<Vec<u8>>),
}

#[cfg(not(target_arch = "wasm32"))]
mod staged;
#[cfg(not(target_arch = "wasm32"))]
use staged::Destination;

/// Track only newly staged paths. Caller-owned handles and sinks retain
/// their original ownership rules.
#[derive(Default)]
pub(crate) struct VideoGroup {
    #[cfg(not(target_arch = "wasm32"))]
    files: Vec<staged::Published>,
}

impl VideoGroup {
    pub(crate) fn rollback(self, error: ExportError) -> ExportError {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut failed = Vec::new();
            for entry in self.files.into_iter().rev() {
                if let Err(e) = entry.rollback() {
                    failed.push(e.to_string());
                }
            }
            if !failed.is_empty() {
                return ExportError::Io(format!("{error}. Incomplete MXF cleanup: {}", failed.join(", ")));
            }
        }
        error
    }
}

impl Out {
    pub(crate) fn create_video(settings: &ExportSettings, linked: bool) -> Result<Out> {
        #[cfg(not(target_arch = "wasm32"))]
        if (linked || settings.stage_compositions) && !settings.exclusive_output && settings.output_file.is_none() && settings.sink.is_none() {
            return Destination::stage(&settings.path, linked && settings.caption_sidecar.is_some())
                .map_err(|e| ExportError::Io(format!("{}: {e}", settings.path)));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = linked;
        Self::create(settings)
    }

    pub(crate) fn create_new_video_path(settings: &ExportSettings, path: &str, linked: bool) -> Result<Out> {
        #[cfg(not(target_arch = "wasm32"))]
        if (linked || settings.stage_compositions)
            && !settings.exclusive_output
            && (path != settings.path || settings.output_file.is_none())
            && settings.sink.is_none()
        {
            return Destination::stage(path, linked).map_err(|e| ExportError::Io(format!("{path}: {e}")));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = linked;
        Self::create_path(settings, path)
    }

    /// Check the entire group before publishing the first OP-Atom file.
    pub(crate) fn preflight_video(&mut self, progress: &crate::Progress) -> Result<()> {
        if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Self::Staged(writer, destination) = self {
            writer.flush().map_err(|e| ExportError::Io(e.to_string()))?;
            destination.check_unchanged()?;
        }
        Ok(())
    }

    pub(crate) fn finish_video(self, settings: &ExportSettings, progress: &crate::Progress) -> Result<u64> {
        self.finish_video_path(settings, &settings.path, progress, None)
    }

    pub(crate) fn finish_video_path(self, settings: &ExportSettings, path: &str, progress: &crate::Progress, group: Option<&mut VideoGroup>) -> Result<u64> {
        if progress.cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ExportError::Cancelled);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Self::Staged(writer, destination) = self {
            return destination.publish(writer, progress, group);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (progress, group);
        self.finish_path(settings, path)
    }

    pub(crate) fn create(settings: &ExportSettings) -> Result<Out> {
        if let Some(file) = &settings.output_file {
            let file = file.try_clone().map_err(|e| ExportError::Io(e.to_string()))?;
            return Ok(Out::File(std::io::BufWriter::new(file)));
        }
        Out::create_path(settings, &settings.path)
    }

    /// An output file at `path` (OP-Atom exports write several).
    pub(crate) fn create_path(settings: &ExportSettings, path: &str) -> Result<Out> {
        if settings.sink.is_some() {
            return Ok(Out::Mem(std::io::Cursor::new(Vec::new())));
        }
        if path == settings.path
            && let Some(file) = &settings.output_file
        {
            let file = file.try_clone().map_err(|e| ExportError::Io(e.to_string()))?;
            return Ok(Out::File(std::io::BufWriter::new(file)));
        }
        let f = open_output_file(settings, path).map_err(|e| ExportError::Io(format!("{path}: {e}")))?;
        Ok(Out::File(std::io::BufWriter::new(f)))
    }

    /// Flush (and hand in-memory output to the sink); returns the file size.
    pub(crate) fn finish_path(self, settings: &ExportSettings, path: &str) -> Result<u64> {
        match self {
            Out::File(mut w) => {
                w.flush().map_err(|e| ExportError::Io(e.to_string()))?;
                if settings.exclusive_output {
                    if !path_is_file(path, w.get_ref()) {
                        return Err(ExportError::Io(format!("{path} was replaced while the export was written")));
                    }
                    return w.get_ref().metadata().map(|m| m.len()).map_err(|e| ExportError::Io(format!("{path}: {e}")));
                }
                Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
            }
            Out::Mem(c) => write_output(settings, path, c.into_inner()),
            #[cfg(not(target_arch = "wasm32"))]
            Out::Staged(..) => Err(ExportError::Io("linked output requires video finalization".into())),
        }
    }
}

fn open_output_file(settings: &ExportSettings, path: &str) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(settings.format.is_mp4_with(settings.effective_multiplexer())).write(true);
    if settings.exclusive_output {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(path)
}

/// Whether `path` still names the open `file` (device and inode or volume and file index). Another process can
/// replace a reserved output's directory entry while the handle stays open; a write through the
/// handle then lands in a file nobody can reach. Where the identity cannot be read (other
/// targets) this says yes, as an unchecked write did before.
pub fn path_is_file(path: &str, file: &std::fs::File) -> bool {
    same_file(std::path::Path::new(path), file)
}

fn same_file(path: &std::path::Path, file: &std::fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(path), file.metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Inspect the directory entry itself if a reparse point replaced the output.
        let Ok(current) = std::fs::OpenOptions::new().access_mode(0).custom_flags(0x0020_0000).open(path) else { return false };
        let identity = |f: &std::fs::File| {
            winapi_util::file::information(winapi_util::HandleRef::from_file(f)).map(|info| (info.volume_serial_number(), info.file_index()))
        };
        matches!((identity(&current), identity(file)), (Ok(a), Ok(b)) if a == b)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, file);
        true
    }
}

/// Write one finished output file (to the sink when there is one); returns its size.
pub(crate) fn write_output(settings: &ExportSettings, path: &str, data: Vec<u8>) -> Result<u64> {
    let n = data.len() as u64;
    match (&settings.sink, &settings.output_file) {
        (Some(sink), _) => (sink.0)(path, data),
        // the primary file was reserved and opened by the caller: write through that handle, as
        // reopening the path would follow whatever replaced the entry in the meantime
        (None, Some(file)) if path == settings.path => (|| {
            let mut f = file.try_clone()?;
            f.set_len(0)?;
            std::io::Seek::rewind(&mut f)?;
            f.write_all(&data)?;
            f.flush()?;
            if path_is_file(path, &f) {
                Ok(())
            } else {
                Err(std::io::Error::other(format!("{path} was replaced while the export was written; the export was not saved there")))
            }
        })(),
        (None, _) if settings.exclusive_output => open_output_file(settings, path).and_then(|mut f| {
            f.write_all(&data)?;
            if path_is_file(path, &f) { Ok(()) } else { Err(std::io::Error::other("file was replaced while the export was written")) }
        }),
        (None, _) => std::fs::write(path, &data),
    }
    .map_err(|e| ExportError::Io(if settings.exclusive_output { format!("{path}: {e}") } else { e.to_string() }))?;
    Ok(n)
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => w.write(buf),
            #[cfg(not(target_arch = "wasm32"))]
            Out::Staged(w, _) => w.write(buf),
            Out::Mem(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Out::File(w) => w.flush(),
            #[cfg(not(target_arch = "wasm32"))]
            Out::Staged(w, _) => w.flush(),
            Out::Mem(w) => w.flush(),
        }
    }
}

impl std::io::Seek for Out {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Out::File(w) => w.seek(pos),
            #[cfg(not(target_arch = "wasm32"))]
            Out::Staged(w, _) => w.seek(pos),
            Out::Mem(w) => w.seek(pos),
        }
    }
}

impl std::io::Read for Out {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Out::File(w) => {
                // Fast-start muxing reads media back to shift it in place. Commit buffered
                // writes before reading through the same file handle and cursor.
                w.flush()?;
                std::io::Read::read(w.get_mut(), buf)
            }
            #[cfg(not(target_arch = "wasm32"))]
            Out::Staged(w, _) => {
                w.flush()?;
                std::io::Read::read(w.get_mut(), buf)
            }
            Out::Mem(w) => std::io::Read::read(w, buf),
        }
    }
}

/// An in-memory writer that stays reachable after the encoder that owns a clone is dropped.
#[derive(Clone, Default)]
pub(crate) struct SharedBuf(pub(crate) Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn composition_footage_preserves_normal_caption_and_atom_overwrite_rules() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.mxf");
    let settings =
        ExportSettings { path: path.to_string_lossy().into_owned(), caption_sidecar: Some("srt".into()), stage_compositions: true, ..Default::default() };
    std::fs::write(&path, b"old").unwrap();
    let progress = crate::Progress::default();
    assert!(Out::create_video(&settings, true).is_err());
    assert!(Out::create_new_video_path(&settings, &settings.path, true).is_err());
    for atom in [false, true] {
        let mut out = if atom { Out::create_new_video_path(&settings, &settings.path, false) } else { Out::create_video(&settings, false) }.unwrap();
        out.write_all(b"new").unwrap();
        out.preflight_video(&progress).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        out.finish_video(&settings, &progress).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::write(&path, b"old").unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_displaced_reservation_is_an_error_and_the_replacement_is_kept() {
        let dir = std::env::temp_dir().join(format!("fc-displaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.gif");
        let path_str = path.to_string_lossy().into_owned();
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        assert!(path_is_file(&path_str, &file));
        let settings = ExportSettings { path: path_str.clone(), output_file: Some(Arc::new(file)), ..Default::default() };
        assert_eq!(write_output(&settings, &path_str, b"gif".to_vec()).unwrap(), 3);
        assert_eq!(std::fs::read(&path).unwrap(), b"gif");
        // another process replaces the entry
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"theirs").unwrap();
        assert!(write_output(&settings, &path_str, b"gif".to_vec()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod linked_tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Seek},
        sync::atomic::Ordering,
    };

    fn settings(dir: &tempfile::TempDir) -> ExportSettings {
        ExportSettings { path: dir.path().join("previous.mp4").to_string_lossy().into_owned(), ..Default::default() }
    }

    #[test]
    fn linked_commit_keeps_the_file_identity_and_refuses_a_locked_writer() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        fs::write(&settings.path, b"prior delivery").unwrap();
        let original = fs::File::open(&settings.path).unwrap();
        let publish = || {
            let mut out = Out::create_video(&settings, true).unwrap();
            out.write_all(b"new").unwrap();
            out.finish_video(&settings, &crate::Progress::default())
        };
        let writer = fs::OpenOptions::new().read(true).write(true).open(&settings.path).unwrap();
        writer.try_lock().unwrap();
        assert!(publish().is_err());
        drop(writer);
        assert_eq!(fs::read(&settings.path).unwrap(), b"prior delivery");
        publish().unwrap();
        assert!(path_is_file(&settings.path, &original));
        assert_eq!(fs::read(&settings.path).unwrap(), b"new");
    }

    #[test]
    fn failed_linked_audio_group_releases_owned_names_and_preserves_a_successor() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        let mut group = VideoGroup::default();
        let progress = crate::Progress::default();
        let publish = |name: &str, group: &mut VideoGroup| {
            let path = dir.path().join(name);
            let name = path.to_str().unwrap();
            let mut out = Out::create_new_video_path(&settings, name, true).unwrap();
            out.write_all(b"audio").unwrap();
            out.finish_video_path(&settings, name, &progress, Some(group)).unwrap();
            path
        };
        let first = publish("first.mxf", &mut group);
        let second = publish("second.mxf", &mut group);
        fs::rename(&second, dir.path().join("moved")).unwrap();
        fs::write(&second, b"other").unwrap();
        assert!(matches!(group.rollback(ExportError::Cancelled), ExportError::Io(_)));
        assert!(!first.exists());
        assert_eq!(fs::read(&second).unwrap(), b"other");
        let mut retry = VideoGroup::default();
        publish("first.mxf", &mut retry);
        assert!(matches!(retry.rollback(ExportError::Cancelled), ExportError::Cancelled));
        assert!(!first.exists());
    }

    #[test]
    fn linked_failure_or_late_cancellation_keeps_the_old_movie() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        fs::write(&settings.path, b"existing").unwrap();
        let progress = crate::Progress::default();
        for cancelled in [false, true] {
            let mut out = Out::create_video(&settings, true).unwrap();
            out.write_all(b"first packets").unwrap();
            out.flush().unwrap();
            assert_eq!(fs::read(&settings.path).unwrap(), b"existing");
            if cancelled {
                progress.cancel.store(true, Ordering::Relaxed);
                assert!(matches!(out.finish_video(&settings, &progress), Err(ExportError::Cancelled)));
            } else {
                // A failed linked frame drops the container without finalizing it.
                drop(out);
            }
            assert_eq!(fs::read(&settings.path).unwrap(), b"existing");
            assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        }
    }

    #[test]
    fn linked_publish_preserves_an_in_place_edit() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        fs::write(&settings.path, b"old").unwrap();
        let mut out = Out::create_video(&settings, true).unwrap();
        out.write_all(b"export").unwrap();
        fs::write(&settings.path, b"change from another writer").unwrap();
        assert!(out.finish_video(&settings, &crate::Progress::default()).is_err());
        assert_eq!(fs::read(&settings.path).unwrap(), b"change from another writer");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn linked_publish_refuses_a_same_size_successor_with_the_same_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        fs::write(&settings.path, b"old").unwrap();
        let stamp = fs::metadata(&settings.path).unwrap().modified().unwrap();
        let mut out = Out::create_video(&settings, true).unwrap();
        out.write_all(b"export").unwrap();
        fs::rename(&settings.path, dir.path().join("old")).unwrap();
        fs::write(&settings.path, b"new").unwrap();
        fs::OpenOptions::new().write(true).open(&settings.path).unwrap().set_modified(stamp).unwrap();
        assert_eq!(fs::metadata(&settings.path).unwrap().modified().unwrap(), stamp);
        assert!(out.finish_video(&settings, &crate::Progress::default()).is_err());
        assert_eq!(fs::read(&settings.path).unwrap(), b"new");
    }

    #[test]
    fn linked_fast_start_rewrites_only_the_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(&dir);
        fs::write(&settings.path, b"previous deliverable").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&settings.path, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let mut out = Out::create_video(&settings, true).unwrap();
        out.write_all(b"mdat").unwrap();
        out.rewind().unwrap();
        let mut media = Vec::new();
        out.read_to_end(&mut media).unwrap();
        out.rewind().unwrap();
        out.write_all(b"moov").unwrap();
        out.write_all(&media).unwrap();
        let bytes = out.finish_video(&settings, &crate::Progress::default()).unwrap();
        let finished = fs::read(&settings.path).unwrap();
        assert_eq!(bytes, finished.len() as u64);
        assert_eq!(finished, b"moovmdat");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&settings.path).unwrap().permissions().mode() & 0o777, 0o640);
        }
    }

    #[test]
    fn linked_export_preserves_a_file_created_after_the_job_started_and_respects_exclusive_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings(&dir);
        let mut out = Out::create_video(&settings, true).unwrap();
        out.write_all(b"export").unwrap();
        fs::write(&settings.path, b"other job").unwrap();
        assert!(out.finish_video(&settings, &crate::Progress::default()).is_err());
        settings.exclusive_output = true;
        assert!(Out::create_video(&settings, true).is_err());
        assert_eq!(fs::read(&settings.path).unwrap(), b"other job");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}
