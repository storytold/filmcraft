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
        Self::capture(path, fs::OpenOptions::new().read(true).write(!cfg!(windows)).open(path)?)
    }

    fn capture(path: &Path, file: File) -> io::Result<Self> {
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
        // Existing files can have stricter access rules than their parent.
        // On Windows use the user's temp directory for the uncommitted bytes.
        let temp = if cfg!(windows) && original.is_some() { NamedTempFile::new()? } else { NamedTempFile::new_in(parent)? };
        Ok(Out::Staged(io::BufWriter::new(temp), Box::new(Self { path, original })))
    }

    pub(super) fn check_unchanged(&self) -> Result<()> {
        if let Some(original) = &self.original {
            return original.validate(&self.path).map_err(|e| ExportError::Io(format!("{}: {e}", self.path.display())));
        }
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ExportError::Io(format!("{}: {e}", self.path.display()))),
            Ok(_) => Err(ExportError::Io(format!("{} already exists", self.path.display()))),
        }
    }

    pub(super) fn publish(self, mut writer: io::BufWriter<NamedTempFile>, progress: &crate::Progress, group: Option<&mut super::VideoGroup>) -> Result<u64> {
        let io = |e: io::Error| ExportError::Io(format!("{}: {e}", self.path.display()));
        writer.flush().map_err(io)?;
        let mut temp = writer.into_inner().map_err(|e| io(e.into_error()))?;
        let bytes = temp.as_file().metadata().map_err(io)?.len();
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        match self.original {
            Some(original) => {
                let (target, recovery) = replace(&self.path, original, progress, |target| write_contents(target, temp.as_file_mut()))?;
                // Keep the previous contents until the whole OP-Atom set has been published.
                // Hold the lock until then as well, so no other export can publish here. On
                // Windows it would block readers, and the handle's sharing mode refuses writers.
                if let Some(group) = group {
                    let modified = modified(&target);
                    #[cfg(windows)]
                    let _ = target.unlock();
                    group.files.push(Published::Replaced { path: self.path, target, staged: temp, modified, recovery });
                }
            }
            None => {
                let entry = if group.is_some() {
                    let file = temp.as_file().try_clone().map_err(io)?;
                    // As for a replaced file, hold it until the set commits or rolls back.
                    // Best effort: volumes without file locks still take new files.
                    #[cfg(not(windows))]
                    let _ = file.try_lock();
                    Some(Original::capture(temp.path(), file).map_err(io)?)
                } else {
                    None
                };
                temp.persist_noclobber(&self.path).map_err(|e| io(e.error))?;
                if let (Some(group), Some(entry)) = (group, entry) {
                    group.files.push(Published::Created(Created { path: self.path, entry }));
                }
            }
        }
        Ok(bytes)
    }
}

// Write through the checked file rather than replacing its directory entry.
// This keeps ownership, ACLs and already open readers attached to the movie.
// A writer that already holds the original cannot lose a displaced backup.
// Returns the locked destination and its recovery copy; dropping them commits.
fn replace(path: &Path, original: Original, progress: &crate::Progress, publish: impl FnOnce(&mut File) -> io::Result<()>) -> Result<(File, NamedTempFile)> {
    let output_error = |e: io::Error| ExportError::Io(format!("{}: {e}", path.display()));
    #[cfg(not(windows))]
    let mut target = original.file.try_clone().map_err(output_error)?;
    #[cfg(windows)]
    let mut target = {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow readers, but no other writers or renames during commitment.
        fs::OpenOptions::new().read(true).write(true).share_mode(1).custom_flags(0x0020_0000).open(path).map_err(output_error)?
    };
    target.try_lock().map_err(|e| {
        output_error(match e {
            fs::TryLockError::WouldBlock => io::Error::other("another export is writing this file"),
            fs::TryLockError::Error(error) => error,
        })
    })?;
    original.validate(path).map_err(output_error)?;
    if !same_file(path, &target) {
        return Err(output_error(io::Error::other("output changed during linked export")));
    }
    // A crash cannot make the final pathname disappear. Flush a recovery
    // copy before touching the destination, including when the volume is full.
    let mut recovery = tempfile::Builder::new().prefix("filmcraft-recovery-").suffix(".previous").tempfile().map_err(output_error)?;
    let saved = io::copy(&mut target, &mut recovery).map_err(output_error)?;
    recovery.as_file().sync_all().map_err(output_error)?;
    if saved != original.len {
        return Err(output_error(io::Error::other("output length changed during linked export")));
    }
    original.validate(path).map_err(output_error)?;
    if progress.cancel.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    if let Err(error) = publish(&mut target) {
        if let Err(restore) = write_contents(&mut target, recovery.as_file_mut()) {
            recovery.disable_cleanup(true);
            return Err(output_error(io::Error::other(format!(
                "{error}. Cannot restore ({restore}). Recover the previous movie from {}",
                recovery.path().display()
            ))));
        }
        return Err(output_error(error));
    }
    if !same_file(path, &target) {
        recovery.disable_cleanup(true);
        return Err(output_error(io::Error::other(format!("output moved during publication. Previous movie saved at {}", recovery.path().display()))));
    }
    Ok((target, recovery))
}

fn write_contents(target: &mut File, source: &mut File) -> io::Result<()> {
    use std::io::Seek;
    source.rewind()?;
    target.rewind()?;
    let len = io::copy(source, target)?;
    target.set_len(len)?;
    target.sync_all()
}

fn modified(file: &File) -> Option<std::time::SystemTime> {
    file.metadata().and_then(|metadata| metadata.modified()).ok()
}

fn same_contents(a: &mut File, b: &mut File) -> io::Result<bool> {
    use std::io::{BufRead, BufReader, Seek};
    a.rewind()?;
    b.rewind()?;
    let (mut a, mut b) = (BufReader::with_capacity(1 << 16, a), BufReader::with_capacity(1 << 16, b));
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        if left.is_empty() || right.is_empty() {
            return Ok(left.is_empty() && right.is_empty());
        }
        let n = left.len().min(right.len());
        if left[..n] != right[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

// An OP-Atom set is published picture last. Only roll back a sound file
// owned by this attempt. Move it aside and check again to avoid unlinking
// a successor installed between inspection and cleanup. A replaced sound
// file gets its previous contents back through the handle that still holds it,
// unless another export has published to it since.
pub(super) enum Published {
    Created(Created),
    Replaced {
        path: PathBuf,
        target: File,
        /// The bytes this attempt published, and the file's time right after.
        staged: NamedTempFile,
        modified: Option<std::time::SystemTime>,
        recovery: NamedTempFile,
    },
}

impl Published {
    pub(super) fn rollback(self) -> io::Result<()> {
        match self {
            Self::Created(created) => created.rollback(),
            Self::Replaced { path, mut target, mut staged, modified, mut recovery } => {
                let restored = restore(&path, &mut target, staged.as_file_mut(), modified, recovery.as_file_mut());
                restored.map_err(|error| {
                    recovery.disable_cleanup(true);
                    io::Error::other(format!("{}: {error}. Recover the previous file from {}", path.display(), recovery.path().display()))
                })
            }
        }
    }
}

// Put the previous contents back only while the file still holds this attempt's
// revision. The lock keeps other exports out; the check catches writers that
// ignore it.
fn restore(path: &Path, target: &mut File, staged: &mut File, published: Option<std::time::SystemTime>, previous: &mut File) -> io::Result<()> {
    if !same_file(path, target) {
        return Err(io::Error::other("output moved during publication"));
    }
    // Elsewhere the lock from publication is still held.
    #[cfg(windows)]
    match target.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Err(io::Error::other("another export is writing this file, so it was left unchanged")),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    if modified(target) != published || !same_contents(target, staged)? {
        return Err(io::Error::other("the file changed after this export wrote it, so the newer version was kept"));
    }
    write_contents(target, previous)
}

pub(super) struct Created {
    path: PathBuf,
    entry: Original,
}

impl Created {
    fn rollback(self) -> io::Result<()> {
        let path = &self.path;
        self.entry.validate(path)?;
        let parent = path.parent().ok_or_else(|| io::Error::other("missing output directory"))?;
        let dir = tempfile::Builder::new().prefix(".filmcraft-recovery-").tempdir_in(parent)?;
        let mut saved = tempfile::TempPath::try_from_path(dir.path().join("audio"))?;
        saved.disable_cleanup(true);
        let recovery = dir.keep();
        let result = self.withdraw(saved);
        let _ = fs::remove_dir(recovery);
        result
    }

    fn withdraw(self, saved: tempfile::TempPath) -> io::Result<()> {
        fs::rename(&self.path, &saved)?;
        let result = self.entry.validate(&saved).and_then(|()| fs::remove_file(&saved));
        if let Err(error) = result {
            let location = saved.to_path_buf();
            if let Err(restore) = saved.persist_noclobber(&self.path) {
                return Err(io::Error::other(format!("{error}. Cannot restore ({restore}). Recover the file from {}", location.display())));
            }
            return Err(error);
        }
        Ok(())
    }
}

#[test]
fn linked_publish_rechecks_the_destination_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export.mov");
    fs::write(&path, b"old movie").unwrap();
    let original = Original::open(&path).unwrap();
    original.validate(&path).unwrap();
    fs::rename(&path, dir.path().join("old")).unwrap();
    fs::write(&path, b"successor").unwrap();
    assert!(replace(&path, original, &crate::Progress::default(), |_| panic!("changed destination must not be written")).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"successor");
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
}

#[test]
fn failed_linked_write_restores_the_original_bytes_and_length() {
    use std::io::Seek;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export.mov");
    let previous = b"old movie";
    fs::write(&path, previous).unwrap();
    let original = Original::open(&path).unwrap();
    let reader = File::open(&path).unwrap();
    let result = replace(&path, original, &crate::Progress::default(), |target| {
        target.rewind()?;
        target.write_all(b"longer partial replacement")?;
        target.sync_all()?;
        Err(io::Error::other("injected partial write"))
    });
    assert!(matches!(result, Err(ExportError::Io(message)) if message.contains("injected partial write")));
    assert!(same_file(&path, &reader));
    assert_eq!(fs::read(&path).unwrap(), previous);
}

#[test]
fn group_rollback_restores_a_replaced_sound_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export_A1.mxf");
    fs::write(&path, b"old audio").unwrap();
    let Out::Staged(mut writer, destination) = Destination::stage(path.to_str().unwrap(), false).unwrap() else { panic!("an existing output is staged") };
    writer.write_all(b"new audio of a set that fails later").unwrap();
    let mut group = super::VideoGroup::default();
    destination.publish(writer, &crate::Progress::default(), Some(&mut group)).unwrap();
    assert_ne!(fs::read(&path).unwrap(), b"old audio");
    assert!(matches!(group.rollback(ExportError::Cancelled), ExportError::Cancelled));
    assert_eq!(fs::read(&path).unwrap(), b"old audio");
}

// Windows refuses other writers through the first set's sharing mode.
#[cfg(not(windows))]
#[test]
fn a_set_holds_its_sound_files_until_it_commits_or_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export_A1.mxf");
    let export = || {
        let Out::Staged(mut writer, destination) = Destination::stage(path.to_str().unwrap(), false).unwrap() else { panic!("the output is staged") };
        writer.write_all(b"same audio").unwrap();
        let mut group = super::VideoGroup::default();
        destination.publish(writer, &crate::Progress::default(), Some(&mut group)).map(|_| group)
    };
    // A newly created sound file and a replaced one.
    for previous in [None, Some(b"old audio".as_slice())] {
        if let Some(previous) = previous {
            fs::write(&path, previous).unwrap();
        }
        let first = export().unwrap();
        // The same bytes again: no time or content check could tell the two apart.
        let Err(error) = export() else { panic!("a second export published into an open set") };
        assert!(error.to_string().contains("another export is writing this file"), "{error}");
        assert!(matches!(first.rollback(ExportError::Cancelled), ExportError::Cancelled));
        assert_eq!(fs::read(&path).ok().as_deref(), previous);
        // A committed set releases its files.
        drop(export().unwrap());
        drop(export().unwrap());
    }
    // A program that ignores the lock: its newer version stays and the backup is named.
    fs::write(&path, b"old audio").unwrap();
    let first = export().unwrap();
    let Published::Replaced { recovery, .. } = &first.files[0] else { panic!("an existing output is replaced") };
    let backup = recovery.path().to_owned();
    fs::write(&path, b"other audio").unwrap();
    let error = first.rollback(ExportError::Cancelled).to_string();
    assert!(error.contains("the newer version was kept") && error.contains(backup.to_str().unwrap()), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"other audio");
    assert_eq!(fs::read(&backup).unwrap(), b"old audio");
    fs::remove_file(&backup).unwrap();
}
