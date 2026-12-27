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
    Mem(std::io::Cursor<Vec<u8>>),
}

impl Out {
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
    pub(crate) fn finish(self, settings: &ExportSettings) -> Result<u64> {
        self.finish_path(settings, &settings.path)
    }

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
    // A published WAV excludes new raw jobs. Only creation needs a reservation.
    let wav = std::path::Path::new(path);
    if wav.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav")) {
        let video = wav.with_extension("");
        if let Some(lock) = raw_lock_path(&video) {
            if !settings.exclusive_output && wav.try_exists()? {
                let file = options.create(false).truncate(false).open(path)?;
                // Check the lock first: a job publishing this WAV may finish
                // and remove its lock before we inspect the video.
                for entry in [&lock, &video] {
                    match entry.symlink_metadata() {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                        Ok(_) => return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "WAV reserved by a raw export")),
                    }
                }
                file.set_len(0)?;
                return Ok(file);
            }
            // A WAV appearing after the existence check must never be truncated.
            options.create_new(true);
            std::fs::create_dir(&lock)?;
            let opened = match video.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => options.open(path),
                Err(e) => Err(e),
                Ok(_) => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "WAV reserved by an existing raw video")),
            };
            std::fs::remove_dir(lock)?;
            return opened;
        }
    }
    options.open(path)
}

/// A same-length reservation for a raw video and its WAV. Preserve case
/// distinctions on case-sensitive volumes and let the filesystem resolve aliases.
pub fn raw_lock_path(video: &std::path::Path) -> Option<std::path::PathBuf> {
    let ext = video.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("ivf") {
        Some(video.with_extension(ext.replace('f', "l").replace('F', "L")))
    } else if ext == "266" {
        Some(video.with_extension("26l"))
    } else {
        None
    }
}

/// Whether `path` still names the open `file` (the same device and inode). Another process can
/// replace a reserved output's directory entry while the handle stays open; a write through the
/// handle then lands in a file nobody can reach. Where the identity cannot be read (non-Unix
/// targets) this says yes, as an unchecked write did before.
pub fn path_is_file(path: &str, file: &std::fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(path), file.metadata()) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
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
            Out::Mem(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Out::File(w) => w.flush(),
            Out::Mem(w) => w.flush(),
        }
    }
}

impl std::io::Seek for Out {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Out::File(w) => w.seek(pos),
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn existing_mix_requires_no_directory_write_but_respects_raw_ownership() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fc-mix-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for name in ["cut.ivf", "cut.266"] {
            let video = dir.join(name);
            let lock = raw_lock_path(&video).unwrap();
            let wav = dir.join(format!("{name}.wav"));
            let open = || open_output_file(&ExportSettings::default(), wav.to_str().unwrap());
            std::fs::write(&wav, b"mix").unwrap();
            std::fs::create_dir(&lock).unwrap();
            assert!(open().is_err());
            std::fs::write(&video, []).unwrap();
            std::fs::remove_dir(lock).unwrap();
            assert!(open().is_err());
            assert_eq!(std::fs::read(&wav).unwrap(), b"mix");
            std::fs::remove_file(video).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let result = open();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(result.unwrap().metadata().unwrap().len(), 0);
            std::fs::remove_file(wav).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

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
