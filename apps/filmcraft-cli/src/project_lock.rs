//! One saving run at a time per project file.
//!
//! A `--save` run reads the project, edits it and writes the whole file back, so two at once would
//! silently drop the edits of whichever saved first (#3924). Each run holds an OS lock from before
//! its read until it exits; the next one waits, then reads what the first one saved.
//!
//! The lock is on a file next to the project, not on the project: a save replaces the project's
//! inode, and on Windows a locked file can't be read by other processes. The OS drops the lock when
//! the process ends, however it ends, so a crash leaves nothing stale. The file itself stays, since
//! removing it would let one run wait on the old file while another locks a new one.

use crate::args::Args;
use same_file::Handle;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

/// Most bytes of the project's file name kept in the lock's name; the rest of the 255-byte limit
/// is left for the leading dot and `.lock`.
const MAX_NAME_BYTES: usize = 200;

fn lock_path(project: &Path) -> PathBuf {
    let name = project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    project.with_file_name(format!(".{}.lock", &name[..name.floor_char_boundary(MAX_NAME_BYTES)]))
}

/// Do two paths name one existing file?
fn same_file(a: &str, b: &str) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The path this run saves over, when that is the file it opens. `--save-as` somewhere else replaces
/// that file whatever it held, so there is no edit of its to lose.
///
/// The lock goes by this path as written or, for a symlink, by the file it points to
/// ([`lock_names`]).
///
/// A missing `--project` is an error here, before anything else, the same one `Backend::open` would
/// give. If the run went on, another one could create the project before `Backend::open` reads it,
/// and this run would edit and save it with no lock. Checking first also means the paths compared
/// below exist, so `canonicalize` tells exactly whether they are one file, however they are spelt.
/// A project that exists but isn't a file gets no lock file beside it, and opening it reports why.
fn saved_in_place(a: &Args) -> Result<Option<&Path>, String> {
    // `--bridge` with `--project` is a usage error, which `Backend::open` reports
    let Some(project) = a.opt("--project").filter(|_| a.opt("--bridge").is_none()) else { return Ok(None) };
    match Path::new(project).metadata() {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("{project}: {e}")),
        _ => return Ok(None),
    }
    match a.opt("--save-as") {
        Some(target) if same_file(target, project) => Ok(Some(Path::new(target))),
        None if a.flag("--save") => Ok(Some(Path::new(project))),
        _ => Ok(None),
    }
}

/// The paths whose locks a save of `project` takes: one. A run through a symlink and a run through
/// the real path, or through another link, edit one file, so a link takes the lock of the file it
/// points to (#4151) and none of its own: since a save keeps the link (#4007), that lock keeps every
/// run on the file apart. A run that held two locks could deadlock with another: lock names keep
/// only the first 200 bytes of a file name, so two links whose lock names match each other's
/// targets would take the same two lock files in opposite orders (#5968).
fn lock_names(project: &Path) -> Vec<PathBuf> {
    if std::fs::symlink_metadata(project).is_ok_and(|m| m.file_type().is_symlink())
        && let Ok(target) = std::fs::canonicalize(project)
    {
        return vec![target];
    }
    vec![project.to_path_buf()]
}

/// Why [`lock`] couldn't lock a lock file.
#[derive(Debug)]
enum LockError {
    /// The lock file couldn't be opened or created. Another run may hold it, so a save without it
    /// could drop that run's edits.
    Open(std::io::Error),
    /// The file is open, but the file system won't lock it: one without locks, or a network share
    /// that refuses them. No run gets that lock, so none is holding it.
    Lock(std::io::Error),
}

/// Open the lock file `path` and lock it, calling `waiting` first if another run holds it. `None`
/// when `held` has it already. Two paths can name one lock file: the same folder and the same first
/// 200 bytes, a link to the folder, a case-insensitive volume, a hard link. A second lock on a file
/// this process holds would wait on itself forever, so lock files are told apart by what they are
/// (device and inode, or volume and file index), not by how their paths are spelt.
///
/// A lock file this user can't write, another user's, is opened to read: a lock taken through that
/// still keeps runs apart.
fn lock(path: &Path, held: &[Handle], waiting: impl FnOnce()) -> Result<Option<Handle>, LockError> {
    let file = match File::options().create(true).truncate(false).read(true).write(true).open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => File::open(path).map_err(|_| LockError::Open(e))?,
        file => file.map_err(LockError::Open)?,
    };
    let handle = Handle::from_file(file).map_err(LockError::Open)?;
    if held.contains(&handle) {
        return Ok(None);
    }
    match handle.as_file().try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            waiting();
            handle.as_file().lock().map_err(LockError::Lock)?;
        }
        Err(TryLockError::Error(e)) => return Err(LockError::Lock(e)),
    }
    Ok(Some(handle))
}

/// Take the project's locks if this run saves over the file it opens, or exit if `--project` is
/// missing. Call it before opening the project and keep the result until the save is done. Blocks
/// while another run holds a lock, which is fine here: nothing else is running yet. A lock file
/// this run can't open or create, for any reason, stops it before it reads the project: another run
/// may hold that lock, and saving without it could drop that run's edits. A file system that won't
/// lock an open file is a warning and not an error, so that saving works there as it did: no run
/// can hold a lock on it, so the lock keeps no one apart and stopping would only block saving.
pub fn for_save(a: &Args) -> Vec<Handle> {
    let Some(project) = saved_in_place(a).unwrap_or_else(|e| crate::fail(e)) else { return Vec::new() };
    let shown = project.display();
    let mut locks = Vec::new();
    for name in lock_names(project) {
        let file = lock_path(&name);
        let waiting = || crate::diag(format_args!("filmcraft-cli: waiting for another run saving {shown}"));
        match lock(&file, &locks, waiting) {
            Ok(Some(handle)) => {
                locks.push(handle);
                break;
            }
            Ok(None) => break,
            Err(LockError::Open(e)) => crate::fail(format_args!(
                "can't open the lock file {} ({e}), so this run can't take turns with others saving {shown}; nothing was saved",
                file.display()
            )),
            Err(LockError::Lock(e)) => {
                crate::diag(format_args!("filmcraft-cli: warning: can't lock {} ({e}); another run saving it now could overwrite these edits", file.display()))
            }
        }
    }
    locks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Args {
        Args::parse(list.iter().map(|s| s.to_string()))
    }

    /// The moment between this check and `Backend::open` can't be hit on demand, so this pins the
    /// decision that closes it: a run never goes on to open a project that wasn't there, however
    /// its paths are spelt and whatever it saves.
    #[test]
    fn a_missing_project_stops_the_run_before_anything_opens_it() {
        let name = format!("fc-cli-gone-{}.fcproj", std::process::id());
        let gone = std::env::temp_dir().join(&name);
        let gone = gone.to_str().unwrap();
        let alias = std::env::temp_dir().join(".").join(&name);
        let alias = alias.to_str().unwrap();
        let dotted = format!("./{name}");
        // in a folder that doesn't exist either, so no part of either spelling can be resolved
        let new_dir = std::env::temp_dir().join(format!("fc-cli-new-dir-{}", std::process::id()));
        let in_new_dir = new_dir.join("p.fcproj");
        let in_new_dir = in_new_dir.to_str().unwrap();
        let in_new_dir_alias = new_dir.join(".").join("p.fcproj");
        let in_new_dir_alias = in_new_dir_alias.to_str().unwrap();
        for list in [
            &["--project", gone, "--save", "exec"][..],
            &["--project", gone, "--save-as", gone, "exec"],
            &["--project", gone, "--save-as", alias, "exec"],
            &["--project", &name, "--save-as", &dotted, "exec"],
            &["--project", in_new_dir, "--save-as", in_new_dir_alias, "exec"],
            &["--project", gone, "--save-as", "other.fcproj", "exec"],
            &["--project", gone, "exec"],
        ] {
            let error = saved_in_place(&args(list)).unwrap_err();
            assert!(error.starts_with(list[1]), "{list:?}: {error}");
        }
        // --project with --bridge is a usage error, which `Backend::open` reports
        assert_eq!(saved_in_place(&args(&["--bridge", "127.0.0.1:1", "--project", gone, "--save", "exec"])), Ok(None));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_takes_only_the_lock_of_the_file_it_points_to() {
        let dir = std::env::temp_dir().join(format!("fc-cli-lock-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("links")).unwrap();
        let real = dir.join("p.fcproj");
        std::fs::write(&real, b"{}").unwrap();
        let link = dir.join("links/link.fcproj");
        std::os::unix::fs::symlink("../p.fcproj", &link).unwrap();
        let chained = dir.join("chained.fcproj");
        std::os::unix::fs::symlink(&link, &chained).unwrap();
        let real_name = std::fs::canonicalize(&real).unwrap();
        assert_eq!(lock_names(&real), std::slice::from_ref(&real));
        assert_eq!(lock_names(&link), std::slice::from_ref(&real_name));
        assert_eq!(lock_names(&chained), [real_name]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lock files held after locking `paths` in order, or `None` if that takes over ten seconds:
    /// without the identity check, a second path to one lock file waits on this test forever.
    fn held_after_locking(paths: Vec<PathBuf>) -> Option<usize> {
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for path in &paths {
                if let Some(handle) = lock(path, &held, || {}).unwrap() {
                    held.push(handle);
                }
            }
            let _ = done.send(held.len());
        });
        result.recv_timeout(std::time::Duration::from_secs(10)).ok()
    }

    /// Rows: lock-file paths taken in order, and how many lock files that is. Each alias of one
    /// file, however it is spelt, must count once. Every row has files of its own, so a row that
    /// waits on itself can't hold up the next.
    #[test]
    fn a_lock_file_is_taken_once_whatever_path_reaches_it() {
        let dir = std::env::temp_dir().join(format!("fc-cli-lock-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = |name: &str| dir.join(format!(".{name}.lock"));
        let shared = lock(&"p".repeat(MAX_NAME_BYTES));
        std::fs::write(lock("hard"), b"").unwrap();
        std::fs::hard_link(lock("hard"), lock("hard-alias")).unwrap();
        let mut rows: Vec<(&str, Vec<PathBuf>, usize)> = vec![
            ("one path twice (a link and its file sharing their first 200 bytes)", vec![shared.clone(), shared], 1),
            ("a hard link", vec![lock("hard"), lock("hard-alias")], 1),
            ("two files", vec![lock("one"), lock("two")], 2),
        ];
        #[cfg(unix)]
        {
            let folder = dir.join("folder");
            std::os::unix::fs::symlink(&dir, &folder).unwrap();
            rows.push(("through a link to the folder", vec![lock("linked"), folder.join(".linked.lock")], 1));
        }
        // only where the volume ignores case (macOS and Windows by default)
        std::fs::write(lock("case"), b"").unwrap();
        if lock("CASE").exists() {
            rows.push(("another case", vec![lock("case"), lock("CASE")], 1));
        }
        for (what, paths, want) in rows {
            assert_eq!(held_after_locking(paths), Some(want), "{what}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_lock_sits_next_to_the_project() {
        assert_eq!(lock_path(Path::new("/a/b/p.fcproj")), Path::new("/a/b/.p.fcproj.lock"));
        assert_eq!(lock_path(Path::new("p.fcproj")), Path::new(".p.fcproj.lock"));
    }

    #[test]
    fn a_long_project_name_still_gets_a_lock_name_the_file_system_takes() {
        for name in ["a".repeat(255), "é".repeat(127)] {
            let lock = lock_path(Path::new(&name));
            let lock = lock.to_str().unwrap();
            assert!(lock.len() <= 255, "{} bytes", lock.len());
            assert!(lock.ends_with(".lock"));
        }
    }
}
