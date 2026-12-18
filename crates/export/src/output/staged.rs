//! A required foreground can fail after muxing starts. Write only to the
//! stage until the container has closed and the last cancellation check passes.
use super::{ExportError, Out, Result, same_file};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tempfile::NamedTempFile;

pub(crate) struct Destination {
    path: PathBuf,
    original: Option<Original>,
}

struct Original {
    file: File,
    // Snapshot once. Metadata queried later on the same handle reflects
    // intervening writes and cannot tell us what existed at admission.
    len: u64,
    modified: std::time::SystemTime,
}

impl Original {
    fn open(path: &Path) -> io::Result<Self> {
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        let metadata = file.metadata()?;
        let original = Self { file, len: metadata.len(), modified: metadata.modified()? };
        original.validate(path)?;
        Ok(original)
    }

    fn validate(&self, path: &Path) -> io::Result<()> {
        let now = fs::symlink_metadata(path)?;
        if !now.is_file() || now.permissions().readonly() || now.len() != self.len || now.modified()? != self.modified || !same_file(path, &self.file) {
            return Err(io::Error::other("output changed during linked export"));
        }
        Ok(())
    }
}

impl Destination {
    pub(super) fn stage(path: &str, new_only: bool) -> io::Result<Out> {
        let path = std::path::absolute(path)?;
        let parent = path.parent().ok_or_else(|| io::Error::other("missing output directory"))?;
        let original = match fs::symlink_metadata(&path) {
            Ok(_) if new_only => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "linked multi-file export needs unused output paths")),
            Ok(meta) if !meta.is_file() || meta.permissions().readonly() => return Err(io::Error::other("expected a writable regular output file")),
            Ok(_) => Some(Original::open(&path)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let temp = NamedTempFile::new_in(parent)?;
        Ok(Out::Staged(io::BufWriter::new(temp), Box::new(Self { path, original })))
    }

    pub(super) fn check_unoccupied(&self) -> Result<()> {
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ExportError::Io(format!("{}: {e}", self.path.display()))),
            Ok(_) => Err(ExportError::Io(format!("{} already exists", self.path.display()))),
        }
    }

    pub(super) fn publish(self, mut writer: io::BufWriter<NamedTempFile>, progress: &crate::Progress) -> Result<u64> {
        let io = |e: io::Error| ExportError::Io(format!("{}: {e}", self.path.display()));
        writer.flush().map_err(io)?;
        let temp = writer.into_inner().map_err(|e| io(e.into_error()))?;
        let bytes = temp.as_file().metadata().map_err(io)?.len();
        if let Some(original) = &self.original {
            original.validate(&self.path).map_err(io)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = original.file.metadata().map_err(io)?.permissions().mode();
                temp.as_file().set_permissions(fs::Permissions::from_mode(mode & 0o777)).map_err(io)?;
            }
        }
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        match self.original {
            Some(original) => replace(&self.path, original, temp).map_err(io)?,
            None => drop(temp.persist_noclobber(&self.path).map_err(|e| io(e.error))?),
        }
        Ok(bytes)
    }
}

// A check followed by an overwriting rename can delete a successor.
// Move the entry aside first, validate the entry actually moved and
// publish with no-clobber semantics. Never auto-delete a displaced file
// on error. If another writer wins the name, report the recovery path.
fn replace(path: &Path, original: Original, temp: NamedTempFile) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("missing output directory"))?;
    let dir = tempfile::Builder::new().prefix(".filmcraft-recovery-").tempdir_in(parent)?;
    let saved = dir.path().join("previous");
    let mut backup = tempfile::TempPath::try_from_path(saved)?;
    backup.disable_cleanup(true);
    let recovery = dir.keep();
    let result = move_and_publish(path, original, temp, backup);
    // Only remove an empty directory. Failed recovery keeps the previous file.
    let _ = fs::remove_dir(recovery);
    result
}

fn move_and_publish(path: &Path, original: Original, temp: NamedTempFile, backup: tempfile::TempPath) -> io::Result<()> {
    fs::rename(path, &backup)?;
    let check = original.validate(&backup);
    drop(original);
    let result = check.and_then(|()| temp.persist_noclobber(path).map(drop).map_err(|e| e.error));
    if let Err(error) = result {
        let saved = backup.to_path_buf();
        if let Err(restore) = backup.persist_noclobber(path) {
            return Err(io::Error::other(format!("{error}. Cannot restore the previous file ({restore}). Recover it from {}", saved.display())));
        }
        return Err(error);
    }
    if let Err(error) = fs::remove_file(&backup) {
        log::warn!("Linked export completed but the previous output remains at {}: {error}", backup.display());
    }
    Ok(())
}

#[test]
fn linked_publish_rechecks_the_entry_actually_moved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export.mov");
    fs::write(&path, b"old movie").unwrap();
    let original = Original::open(&path).unwrap();
    original.validate(&path).unwrap();
    fs::rename(&path, dir.path().join("old")).unwrap();
    fs::write(&path, b"successor").unwrap();
    let temp = NamedTempFile::new_in(dir.path()).unwrap();
    assert!(replace(&path, original, temp).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"successor");
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
}
