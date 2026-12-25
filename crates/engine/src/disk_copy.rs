//! What the project file held when this session last read or wrote it. A save compares it with
//! the file, to find out that another window or program has saved the project since.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{EngineError, Result, Services};

/// Shared with the auto-save worker, which can save the project too. Keep it locked from the
/// comparison until [`Known::note`], so neither takes a half-noted save of the other for a stranger's.
#[derive(Clone, Default)]
pub(crate) struct DiskCopy(Arc<Mutex<Known>>);

#[derive(Default)]
pub(crate) struct Known(Option<Record>);

struct Record {
    /// The path of the open project as the session writes it.
    path: String,
    /// Hash of the file's bytes, `None` when this session has not read or written it (after a recovery).
    hash: Option<u64>,
    /// The session's revision that is in the file.
    revision: u64,
}

pub(crate) fn hash(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl DiskCopy {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Known {
    /// The file at `path` holds `bytes`, the project at `revision`.
    pub(crate) fn note(&mut self, path: &str, bytes: &[u8], revision: u64) {
        self.0 = Some(Record { path: path.to_owned(), hash: Some(hash(bytes)), revision });
    }

    /// The file at `path` was last seen with this hash, or not seen. No revision of this session is in it.
    pub(crate) fn recall(&mut self, path: &str, hash: Option<u64>) {
        self.0 = Some(Record { path: path.to_owned(), hash, revision: 0 });
    }

    pub(crate) fn forget(&mut self) {
        self.0 = None;
    }

    /// Whether `path` is the project file this is about and holds an older state than `revision`.
    pub(crate) fn is_behind(&self, path: &str, revision: u64) -> bool {
        self.0.as_ref().is_some_and(|r| r.path == path && r.revision < revision)
    }

    /// The hash the file at `path` was last seen with.
    pub(crate) fn seen(&self, path: &str) -> Option<u64> {
        self.0.as_ref().filter(|r| r.path == path).and_then(|r| r.hash)
    }

    /// [`Known::seen`] for a recovery of the state `revision`: `None` when newer work is in the file,
    /// which the recovered state must not replace unseen.
    pub(crate) fn seen_by(&self, path: &str, revision: u64) -> Option<u64> {
        self.0.as_ref().filter(|r| r.revision <= revision).and_then(|_| self.seen(path))
    }

    /// What is in the project file `path` now, if this session neither read nor wrote it: `read` is
    /// the outcome of reading the file. A file that is not there has nothing to lose; one that can't
    /// be read may have, so that is an error.
    pub(crate) fn strange(&self, path: &str, read: std::io::Result<Vec<u8>>) -> std::io::Result<Option<Vec<u8>>> {
        match read {
            Ok(now) => Ok((self.seen(path) != Some(hash(&now))).then_some(now)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Keep `bytes`, a version of the project at `path` this session doesn't know, in a new file beside
/// it (so the media paths in it still lead to the same files), on Unix readable by this user alone. Returns that file.
pub(crate) fn keep_other_version(services: &dyn Services, path: &str, bytes: &[u8]) -> Result<String> {
    let (stem, ext) = match path.len().checked_sub(".fcproj".len()).and_then(|at| path.split_at_checked(at)) {
        Some((stem, ext)) if ext.eq_ignore_ascii_case(".fcproj") => (stem, ext),
        _ => (path, ".fcproj"),
    };
    let mut n = 1;
    loop {
        let number = if n == 1 { String::new() } else { format!(" {n}") };
        let kept = format!("{stem} (saved elsewhere{number}){ext}");
        match services.write_file_new_private(&kept, bytes) {
            Ok(()) => return Ok(kept),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => {
                return Err(EngineError::Other(format!(
                    "{path} was changed since it was opened here, and that version could not be kept ({kept}: {e}). Nothing was saved; use Save As"
                )));
            }
        }
    }
}
