//! Publishing the immutable records of a project folder, on file systems with or without an
//! exclusive rename.
use crate::atomic::stage_new;
use std::io::{self, Write};
use std::{fs, path::Path};

/// Create the record `path` whole, failing with [`io::ErrorKind::AlreadyExists`] if the name is
/// taken. The bytes are synced but the directory isn't: whoever publishes the manifest that names
/// the record syncs the folder once, first.
///
/// exFAT can't rename without replacing, so there the name is checked first. Call this only while
/// nothing else can publish in the folder: holding its writer lock, or packing a directory just
/// created.
pub(super) fn publish_record(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let staged = stage_new(path, |file| file.write_all(bytes).and_then(|()| file.sync_all()))?;
    match staged.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if is_unsupported(&e.error) => publish_unclaimed(e.file, path),
        Err(e) => Err(e.error),
    }
}

/// Whether the file system lacks the operation, rather than refusing this use of it.
fn is_unsupported(error: &io::Error) -> bool {
    // macOS has an ENOTSUP of its own (45), apart from the EOPNOTSUPP that `ErrorKind` knows.
    error.kind() == io::ErrorKind::Unsupported || (cfg!(target_os = "macos") && error.raw_os_error() == Some(45))
}

fn publish_unclaimed(staged: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => staged.persist(path).map(|_| ()).map_err(|e| e.error),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_an_exclusive_rename_a_taken_name_is_still_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        let publish = |bytes: &[u8]| publish_unclaimed(stage_new(&path, |f| f.write_all(bytes)).unwrap(), &path);
        publish(b"original").unwrap();
        assert_eq!(publish(b"other").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no staging file is left");
        #[cfg(unix)]
        {
            fs::remove_file(&path).unwrap();
            let missing = dir.path().join("missing");
            std::os::unix::fs::symlink(&missing, &path).unwrap();
            assert_eq!(publish(b"other").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_link(&path).unwrap(), missing);
        }
    }

    #[test]
    fn only_a_missing_operation_counts_as_unsupported() {
        assert!(is_unsupported(&io::ErrorKind::Unsupported.into()));
        assert_eq!(is_unsupported(&io::Error::from_raw_os_error(45)), cfg!(target_os = "macos"));
        for kind in [io::ErrorKind::AlreadyExists, io::ErrorKind::PermissionDenied, io::ErrorKind::StorageFull] {
            assert!(!is_unsupported(&kind.into()));
        }
    }
}
