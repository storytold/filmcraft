//! Crash-safe file replacement.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Most bytes of the target's file name kept in a temp name; the rest of the 255-byte limit is
/// left for the leading dot, pid, counter and `.tmp`.
const MAX_STEM_BYTES: usize = 200;

/// The temp file a save of `path` goes through (same directory, so the rename never crosses file
/// systems). Hidden, and unique per process and call.
fn temp_path(path: &Path) -> PathBuf {
    let dir = parent_dir(path);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
    // Keep the whole temp name under the 255-byte file name limit, cutting at a char boundary.
    let mut end = name.len().min(MAX_STEM_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let name = &name[..end];
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{name}.{}-{n}.tmp", std::process::id()))
}

fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Replace `path` with `data` atomically and durably:
/// write `data` to a temp file in the same directory, `fsync` it, rename it over `path`, then
/// `fsync` the directory so the rename itself survives a power cut. If anything fails the temp file
/// is removed and `path` is untouched.
///
/// Some writable network file systems (macOS SMB shares) report that `fsync` is unsupported. The
/// save then still publishes by atomic rename, so the file stays whole, but nothing guarantees which
/// bytes survive a sudden power loss. Any other sync error still fails the save. See
/// `docs/project-files.md`.
///
/// A symlink at `path` is followed: the file it points to is the one replaced, with the temp file
/// in that file's folder, and the link stays as it was (#4005). A link to nothing is an error.
pub fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |f| f.write_all(data))
}

/// [`atomic_write`] with the contents written by `write` straight into the temp file, so a large
/// file is never held in memory (wrap the file in a `BufWriter` for many small writes). The temp
/// file is synced and renamed over `path` only when `write` returns `Ok`. A symlink at `path` is
/// followed as [`atomic_write`] does.
pub fn atomic_write_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    replace_with(path, write, std::thread::sleep)
}

/// [`atomic_write_with`], waiting through `pause` while another program holds the file open.
fn replace_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>, pause: impl FnMut(Duration)) -> io::Result<()> {
    let target = follow_links(path)?;
    let path = target.as_path();
    // `rename` replaces the inode, so a new staging file must inherit an existing project's
    // access mode instead of silently broadening a private file to the process default.
    let target = match fs::metadata(path) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(with_stage(e, "reading destination metadata for", path)),
    };
    let tmp = temp_path(path);
    let r = (|| {
        {
            // closed before the rename
            let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| with_stage(e, "creating staging file", &tmp))?;
            if let Some(target) = target.as_ref() {
                f.set_permissions(target.permissions()).map_err(|e| with_stage(e, "setting permissions on", &tmp))?;
            }
            write(&mut f).map_err(|e| with_stage(e, "writing staging file", &tmp))?;
            sync_file(&f, &tmp)?;
        }
        while_held_open(path, target.as_ref().map(version), || fs::rename(&tmp, path), pause).map_err(|e| with_stage(e, "publishing project to", path))
    })();
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(&parent_dir(path));
    Ok(())
}

/// The pauses between attempts to publish a file that another program holds open. Saves run on the
/// UI thread, so their sum is the longest a save of a file that stays locked can stop the window.
const HELD_OPEN_PAUSES: [Duration; 6] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(100),
    Duration::from_millis(150),
];

/// What tells one content of a file from another without reading it: its length and the time it was
/// last written.
type Version = (u64, Option<SystemTime>);

fn version(meta: &fs::Metadata) -> Version {
    (meta.len(), meta.modified().ok())
}

/// Run `publish`, which moves a staged file to `path`, again after each pause while Windows refuses
/// it because another program has one of the two files open. Virus scanners, search indexers and
/// sync clients open a file for a moment just after it changed.
///
/// A read-only file or a folder at `path` gives the same error code but stays refused, so it is not
/// tried again. Neither is a file that is no longer `before`, as it was when this save began (`None`:
/// there was none): the program that had it open wrote it, and this save must not replace what it
/// wrote. The check is best effort: a write that leaves the length and the time as they were is not
/// noticed, nor is one that comes between the check and the rename right after it.
fn while_held_open(path: &Path, before: Option<Version>, mut publish: impl FnMut() -> io::Result<()>, mut pause: impl FnMut(Duration)) -> io::Result<()> {
    let mut result = publish();
    if !is_held_open(&result) || fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.permissions().readonly()) {
        return result;
    }
    for duration in HELD_OPEN_PAUSES {
        pause(duration);
        let now = match fs::symlink_metadata(path) {
            Ok(meta) => Some(version(&meta)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            // what is there is not known
            Err(_) => break,
        };
        if now != before {
            break;
        }
        result = publish();
        if !is_held_open(&result) {
            break;
        }
    }
    result
}

/// Whether Windows refused a rename in a way it does while another program has a file open.
fn is_held_open(result: &io::Result<()>) -> bool {
    // ERROR_ACCESS_DENIED (the target is open), ERROR_SHARING_VIOLATION (the staged file is) and
    // ERROR_LOCK_VIOLATION. The same numbers mean other things on other systems.
    cfg!(windows) && matches!(result, Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)))
}

/// Preserve an I/O error's category while adding the save stage and affected path.
fn with_stage(error: io::Error, action: &str, path: &Path) -> io::Error {
    io::Error::new(error.kind(), format!("{action} {}: {error}", path.display()))
}

/// Replace `path` with `data` atomically without writing through an alias at the destination.
///
/// A link, directory or other special entry at `path` is refused (and left untouched) instead of
/// being followed, so a raced or planted alias cannot redirect the bytes into another app's file.
/// The staged file is owner-only (`0600`), since this is used for private application state.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_no_follow(path: &Path, data: &[u8]) -> io::Result<()> {
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() && !metadata.file_type().is_symlink() => Some(version(&metadata)),
        Ok(_) => return Err(io::Error::other("the destination must be a regular file, not an alias or directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let tmp = temp_path(path);
    let r = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        {
            let mut f = options.open(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        // `rename` replaces whatever entry holds the name (a link itself, never its target).
        while_held_open(path, before, || fs::rename(&tmp, path), std::thread::sleep)
    })();
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(&parent_dir(path));
    Ok(())
}

#[cfg(target_arch = "wasm32")]
pub fn atomic_write_no_follow(_path: &Path, _data: &[u8]) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "native file replacement is unavailable in the browser"))
}

/// Publish a complete new file without replacing an occupied final path, including a symlink.
/// Bytes are staged and synced in the destination directory before no-clobber publication, except
/// on a file system that reports `fsync` as unsupported (macOS SMB shares): there the file is still
/// published whole, but its bytes are not guaranteed to survive a sudden power loss. Any other sync
/// error fails the write. A write failure leaves no partial final file; temporary-file cleanup is
/// best effort. Where the file system can't rename without replacing (exFAT on macOS), a crash while
/// publishing can leave an empty final file.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    atomic_write_new_with(path, |file| {
        file.write_all(data)?;
        sync_file(file, path)
    })
}

#[cfg(target_arch = "wasm32")]
pub fn atomic_write_new(_path: &Path, _data: &[u8]) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "native exclusive file creation is unavailable in the browser"))
}

/// [`atomic_write_new`] without syncing the directory, for a caller that creates several files and
/// syncs it once.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn atomic_write_new_unsynced(path: &Path, data: &[u8]) -> io::Result<()> {
    create_new_with(path, |file| {
        file.write_all(data)?;
        // the same policy as `atomic_write_new`: a filesystem that can't sync (macOS SMB) still publishes
        sync_file(file, path)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn atomic_write_new_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    create_new_with(path, write)?;
    sync_dir(&parent_dir(path));
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn create_new_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let dir = parent_dir(path);
    #[cfg(unix)]
    let mut staged = {
        use std::os::unix::fs::PermissionsExt;
        // Like an ordinary file creation: request 0666 and let the process umask decide the
        // effective mode (0644 with the usual 022, 0664 with 002).
        tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o666)).tempfile_in(&dir)? // NOSONAR
    };
    #[cfg(not(unix))]
    let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
    write(staged.as_file_mut())?;
    publish_new(staged, path, |staged, path| staged.persist_noclobber(path), std::thread::sleep)
}

/// Move a complete staged file to the unoccupied name `path`, through `exclusive` where the file
/// system has that operation.
#[cfg(not(target_arch = "wasm32"))]
fn publish_new(
    staged: tempfile::NamedTempFile,
    path: &Path,
    mut exclusive: impl FnMut(tempfile::NamedTempFile, &Path) -> Result<File, tempfile::PersistError>,
    pause: impl FnMut(Duration),
) -> io::Result<()> {
    // Given back by each attempt that fails.
    let mut staged = Some(staged);
    let publish = || match staged.take().map(|file| exclusive(file, path)) {
        Some(Err(e)) => {
            staged = Some(e.file);
            Err(e.error)
        }
        _ => Ok(()),
    };
    match (while_held_open(path, None, publish, pause), staged) {
        (Err(e), Some(file)) if is_unsupported(&e) => publish_claimed(file, path),
        // Another program took the name while the staged file was held open.
        (result, _) if is_held_open(&result) && fs::symlink_metadata(path).is_ok() => Err(io::ErrorKind::AlreadyExists.into()),
        (result, _) => result,
    }
}

/// Whether the file system lacks the operation, rather than refusing this use of it.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_unsupported(error: &io::Error) -> bool {
    // Rust before 1.100 doesn't count macOS's ENOTSUP (45) as `Unsupported`.
    error.kind() == io::ErrorKind::Unsupported || (cfg!(target_os = "macos") && error.raw_os_error() == Some(45))
}

/// [`publish_new`] without an exclusive rename or hard links (exFAT on macOS): create an empty file
/// at `path`, which fails if the name is taken, then rename the staged file over it. A crash
/// between the two leaves the empty file.
#[cfg(not(target_arch = "wasm32"))]
fn publish_claimed(staged: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    // Never follows a link: `create_new` counts one as taken.
    OpenOptions::new().write(true).create_new(true).open(path)?;
    staged.persist(path).map(|_| ()).map_err(|e| {
        // Give the name back, unless another program has put something there since.
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0) {
            let _ = fs::remove_file(path);
        }
        e.error
    })
}

/// Flush a staged file when the filesystem supports durable sync. macOS SMB shares can write and
/// atomically rename files but return `ENOTSUP` from `fsync`; refusing the save in that case loses
/// the filesystem's available atomicity without gaining durability. Other sync errors still abort
/// the save so full disks and I/O failures remain visible.
fn sync_file(file: &File, path: &Path) -> io::Result<()> {
    tolerate_unsupported_sync(file.sync_all(), path).map_err(|e| with_stage(e, "syncing staging file", path))
}

/// Accept only the filesystem's explicit "durable sync unsupported" result; every real I/O or
/// storage error still aborts publication.
fn tolerate_unsupported_sync(result: io::Result<()>, path: &Path) -> io::Result<()> {
    match result {
        Err(error) if unsupported_sync(&error) => {
            log::warn!("{}: filesystem does not support durable file sync; continuing with atomic rename", path.display());
            Ok(())
        }
        other => other,
    }
}

/// Whether this platform reports that the writable filesystem cannot provide durable file sync.
fn unsupported_sync(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        // macOS reports ENOTSUP from fsync on writable SMB shares but classifies it as
        // Uncategorized rather than ErrorKind::Unsupported.
        || (cfg!(target_os = "macos") && error.raw_os_error() == Some(45))
}

/// Best-effort directory sync; directory handles are not uniformly readable or syncable.
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Most symlinks followed from one path, the limit Linux uses.
const MAX_LINKS: usize = 40;

/// The file a write to `path` replaces: `path` itself, or the file at the end of the chain of
/// symlinks that starts there. Renaming over a link would replace the link and leave the file it
/// points to as it was. A link to nothing is an error: the save would land wherever it points, in
/// the empty mount point of a drive that isn't plugged in, for one.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    let mut followed = 0;
    loop {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if followed == MAX_LINKS {
                    return Err(io::Error::other(format!("{}: too many levels of symbolic links", path.display())));
                }
                followed += 1;
                // a relative target is relative to the link's folder; `join` keeps an absolute one
                let next = parent_dir(&path).join(fs::read_link(&path)?);
                if matches!(fs::symlink_metadata(&next), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("the symbolic link points to {}, which doesn't exist", next.display())));
                }
                path = next;
            }
            // not a link (or nothing there yet: a new file); the write itself reports any other problem
            _ => return Ok(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("filmcraft-atomic-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn long_file_name_still_saves() {
        let d = tmpdir("longname");
        let p = d.join(format!("{}.fcproj", "a".repeat(245)));
        fs::write(&p, b"old").unwrap();
        atomic_write(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        let multi = d.join(format!("{}.fcproj", "é".repeat(120)));
        assert!(temp_path(&multi).file_name().unwrap().len() <= 255);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn streamed_write_replaces_or_keeps_the_old_file() {
        let d = tmpdir("streamed");
        let p = d.join("cc.mcc");
        atomic_write(&p, b"old").unwrap();
        let ok: fn(&mut File) -> io::Result<()> = |f| (0..3).try_for_each(|i| writeln!(f, "line {i}"));
        let failed: fn(&mut File) -> io::Result<()> = |f| f.write_all(b"half").and(Err(io::Error::other("disk full")));
        // (writer, published, the file afterwards)
        for (write, published, after) in [(failed, false, "old"), (ok, true, "line 0\nline 1\nline 2\n")] {
            assert_eq!(atomic_write_with(&p, write).is_ok(), published);
            assert_eq!(fs::read_to_string(&p).unwrap(), after);
            assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replaces_and_leaves_no_temp_files() {
        let d = tmpdir("replace");
        let p = d.join("a.fcproj");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn failed_write_keeps_old_file() {
        let d = tmpdir("fail");
        let p = d.join("a.fcproj");
        atomic_write(&p, b"good").unwrap();
        // Renaming a file over a non-empty directory fails: the original target must survive.
        let dir_target = d.join("sub");
        fs::create_dir_all(dir_target.join("x")).unwrap();
        assert!(atomic_write(&dir_target, b"bad").is_err());
        assert_eq!(fs::read(&p).unwrap(), b"good");
        let tmp_left = fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(tmp_left, 0);
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacement_preserves_existing_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let d = tmpdir("permissions");
        let p = d.join("private.fcproj");
        fs::write(&p, b"before").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&p, b"after").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"after");
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&d).unwrap();
    }

    /// No `.tmp` file is left anywhere under `dir`.
    #[cfg(unix)]
    fn no_temp_files(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().flatten().all(|e| {
            let p = e.path();
            !e.file_name().to_string_lossy().ends_with(".tmp") && (p.is_symlink() || !p.is_dir() || no_temp_files(&p))
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_save_through_a_symlink_replaces_the_file_it_points_to() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let d = tmpdir("symlink");
        fs::create_dir_all(d.join("links")).unwrap();
        let real = d.join("real.fcproj");
        fs::write(&real, b"before").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        // relative and in another folder, then a chain with an absolute link at the end
        let relative = d.join("links/relative.fcproj");
        symlink("../real.fcproj", &relative).unwrap();
        let chained = d.join("links/chained.fcproj");
        symlink(&relative, &chained).unwrap();
        for (link, data) in [(&relative, &b"one"[..]), (&chained, b"two")] {
            atomic_write(link, data).unwrap();
            assert!(fs::symlink_metadata(&relative).unwrap().file_type().is_symlink(), "{link:?} replaced the link");
            assert!(fs::symlink_metadata(&chained).unwrap().file_type().is_symlink(), "{link:?} replaced the link");
            assert_eq!(fs::read(&real).unwrap(), data, "{link:?}");
            assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600, "{link:?}");
        }
        assert_eq!(fs::read_link(&relative).unwrap(), Path::new("../real.fcproj"));
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_or_a_loop_is_an_error_and_writes_nothing() {
        use std::os::unix::fs::symlink;

        let d = tmpdir("symlink-ends");
        let dangling = d.join("dangling.fcproj");
        symlink("new.fcproj", &dangling).unwrap();
        assert_eq!(atomic_write(&dangling, b"new").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert!(!d.join("new.fcproj").exists());
        let (a, b) = (d.join("a.fcproj"), d.join("b.fcproj"));
        symlink(&b, &a).unwrap();
        symlink(&a, &b).unwrap();
        assert!(atomic_write(&a, b"x").is_err());
        assert!(fs::symlink_metadata(&a).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(&b).unwrap().file_type().is_symlink());
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_chain_of_forty_symlinks_is_followed_and_one_of_forty_one_is_not() {
        let d = tmpdir("symlink-chain");
        let real = d.join("real.fcproj");
        fs::write(&real, b"before").unwrap();
        // link-1 points to the file, and each next one to the one before
        let mut previous = real.clone();
        for n in 1..=41 {
            let link = d.join(format!("link-{n}"));
            std::os::unix::fs::symlink(&previous, &link).unwrap();
            previous = link;
        }
        atomic_write(&d.join("link-40"), b"after").unwrap();
        assert_eq!(fs::read(&real).unwrap(), b"after");
        assert!(atomic_write(&d.join("link-41"), b"x").is_err());
        assert_eq!(fs::read(&real).unwrap(), b"after");
        assert!(no_temp_files(&d));
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn new_file_is_published_complete_without_clobbering_or_temp_leaks() {
        let d = tmpdir("new");
        let p = d.join("audio.wav");
        atomic_write_new(&p, b"complete").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let reference = d.join("normal-create");
            OpenOptions::new().write(true).create_new(true).open(&reference).unwrap();
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, fs::metadata(&reference).unwrap().permissions().mode() & 0o777);
            fs::remove_file(reference).unwrap();
        }
        assert_eq!(atomic_write_new(&p, b"replacement").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        #[cfg(unix)]
        {
            let link = d.join("link.wav");
            std::os::unix::fs::symlink(&p, &link).unwrap();
            assert_eq!(atomic_write_new(&link, b"replacement").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&p).unwrap(), b"complete");
        }
        let expected = if cfg!(unix) { 2 } else { 1 };
        assert_eq!(fs::read_dir(&d).unwrap().count(), expected, "staging file remained after publication");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn new_file_can_publish_in_a_directory_without_read_permission() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("write-only-directory");
        let original_permissions = fs::metadata(&d).unwrap().permissions();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o300)).unwrap();
        let p = d.join("audio.wav");
        let result = atomic_write_new(&p, b"complete");
        fs::set_permissions(&d, original_permissions).unwrap();
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn failed_staging_leaves_no_partial_destination() {
        let d = tmpdir("failed-new");
        let p = d.join("audio.wav");
        let error = atomic_write_new_with(&p, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated full disk"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "simulated full disk");
        assert!(!p.exists());
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Publish `bytes` at `path` as on a file system with no exclusive rename or hard links.
    /// `meanwhile` runs after the bytes are staged.
    #[cfg(not(target_arch = "wasm32"))]
    fn publish_on_exfat(path: &Path, bytes: &[u8], meanwhile: impl Fn(&Path)) -> io::Result<()> {
        let mut staged = tempfile::NamedTempFile::new_in(parent_dir(path)).unwrap();
        staged.write_all(bytes).unwrap();
        let without_exclusive_rename = |file: tempfile::NamedTempFile, _: &Path| {
            meanwhile(file.path());
            // macOS's ENOTSUP
            let error = if cfg!(target_os = "macos") { io::Error::from_raw_os_error(45) } else { io::ErrorKind::Unsupported.into() };
            Err(tempfile::PersistError { error, file })
        };
        publish_new(staged, path, without_exclusive_rename, |_| panic!("not held open by a program"))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_new_file_is_published_without_an_exclusive_rename_and_still_replaces_nothing() {
        let d = tmpdir("claimed");
        let p = d.join("auto-save.fcproj");
        publish_on_exfat(&p, b"complete", |_| {}).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        assert_eq!(publish_on_exfat(&p, b"replacement", |_| {}).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        #[cfg(unix)]
        for target in [p.clone(), d.join("missing")] {
            let link = d.join("link.fcproj");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(publish_on_exfat(&link, b"replacement", |_| {}).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_link(&link).unwrap(), target);
            fs::remove_file(link).unwrap();
        }
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failed_publication_gives_the_claimed_name_back() {
        let d = tmpdir("claim-failed");
        let p = d.join("auto-save.fcproj");
        // Without its staged file, the rename over the claim fails.
        let error = publish_on_exfat(&p, b"complete", |staged| fs::remove_file(staged).unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Open `path` as a program that lets no other one touch it meanwhile.
    #[cfg(windows)]
    fn hold_open(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new().read(true).write(true).share_mode(0).open(path).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_save_goes_through_when_the_program_holding_the_file_lets_go() {
        let d = tmpdir("held");
        let p = d.join("a.fcproj");
        fs::write(&p, b"old").unwrap();
        let mut held = Some(hold_open(&p));
        let mut pauses = 0;
        let release_later = |_| {
            pauses += 1;
            if pauses == 3 {
                held = None;
            }
        };
        replace_with(&p, |f| f.write_all(b"new"), release_later).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_stays_held_open_fails_the_save_and_is_kept() {
        let d = tmpdir("stays-held");
        let p = d.join("a.fcproj");
        fs::write(&p, b"old").unwrap();
        let held = hold_open(&p);
        let error = replace_with(&p, |f| f.write_all(b"new"), |_| {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        drop(held);
        assert_eq!(fs::read(&p).unwrap(), b"old");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn what_the_program_holding_the_file_wrote_is_not_replaced() {
        let d = tmpdir("held-and-written");
        let p = d.join("a.fcproj");
        fs::write(&p, b"old").unwrap();
        let mut held = Some(hold_open(&p));
        let write_and_release = |_| {
            if let Some(mut file) = held.take() {
                file.write_all(b"theirs").unwrap();
            }
        };
        assert!(replace_with(&p, |f| f.write_all(b"new"), write_and_release).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"theirs");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn what_a_program_wrote_before_the_first_refusal_is_not_replaced() {
        let d = tmpdir("written-while-staging");
        let p = d.join("a.fcproj");
        fs::write(&p, b"old").unwrap();
        let held = std::cell::RefCell::new(None);
        let stage_while_they_write = |f: &mut File| {
            let mut file = hold_open(&p);
            file.write_all(b"theirs")?;
            file.sync_all()?;
            *held.borrow_mut() = Some(file);
            f.write_all(b"new")
        };
        assert!(replace_with(&p, stage_while_they_write, |_| drop(held.take())).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"theirs");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "temp file left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_read_only_file_or_a_folder_is_not_waited_for() {
        let d = tmpdir("not-held");
        let folder = d.join("folder.fcproj");
        fs::create_dir_all(folder.join("x")).unwrap();
        let read_only = d.join("read-only.fcproj");
        fs::write(&read_only, b"old").unwrap();
        let writable = fs::metadata(&read_only).unwrap().permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&read_only, permissions).unwrap();
        for path in [&folder, &read_only] {
            // The error Windows gives for both, and for a file another program has open.
            let mut attempts = 0;
            let refused = || {
                attempts += 1;
                Err(io::Error::from_raw_os_error(5))
            };
            assert!(while_held_open(path, None, refused, |_| panic!("waited for {path:?}")).is_err());
            assert_eq!(attempts, 1, "{path:?}");
        }
        fs::set_permissions(&read_only, writable).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_path_that_cannot_be_looked_at_is_not_taken_for_a_free_one() {
        let mut attempts = 0;
        let refused = || {
            attempts += 1;
            Err(io::Error::from_raw_os_error(5))
        };
        // no file can have this name, so looking at it is an error other than `NotFound`
        let error = while_held_open(Path::new("a\0b"), None, refused, |_| {}).unwrap_err();
        assert_eq!((attempts, error.raw_os_error()), (1, Some(5)));
    }

    #[cfg(windows)]
    #[test]
    fn a_new_file_is_published_when_its_staged_file_is_let_go() {
        let d = tmpdir("staged-held");
        let p = d.join("auto-save.fcproj");
        let mut staged = tempfile::NamedTempFile::new_in(&d).unwrap();
        staged.write_all(b"complete").unwrap();
        let mut refusals = 2;
        let held_at_first = |file: tempfile::NamedTempFile, path: &Path| {
            if refusals > 0 {
                refusals -= 1;
                // a sharing violation
                return Err(tempfile::PersistError { error: io::Error::from_raw_os_error(32), file });
            }
            file.persist_noclobber(path)
        };
        publish_new(staged, &p, held_at_first, |_| {}).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"complete");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "staging file remained after publication");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_name_taken_while_the_staged_file_was_held_open_is_reported_as_taken() {
        let d = tmpdir("taken-meanwhile");
        let p = d.join("auto-save.fcproj");
        let mut staged = tempfile::NamedTempFile::new_in(&d).unwrap();
        staged.write_all(b"ours").unwrap();
        // a sharing violation
        let held = |file: tempfile::NamedTempFile, _: &Path| Err(tempfile::PersistError { error: io::Error::from_raw_os_error(32), file });
        let error = publish_new(staged, &p, held, |_| fs::write(&p, b"theirs").unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"theirs");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "staging file remained");
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn no_follow_refuses_aliases_and_never_touches_their_target() {
        let d = tmpdir("no-follow");
        let external = d.join("stable-state");
        fs::write(&external, b"stable bytes").unwrap();
        let link = d.join("nightly-session.json");
        std::os::unix::fs::symlink(&external, &link).unwrap();
        assert!(atomic_write_no_follow(&link, b"replacement").is_err());
        assert_eq!(fs::read(&external).unwrap(), b"stable bytes");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        // A missing destination is written (a new file), never an error; a directory is refused.
        fs::create_dir(d.join("sub")).unwrap();
        assert!(atomic_write_no_follow(&d.join("sub"), b"x").is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn no_follow_replaces_a_regular_file_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tmpdir("no-follow-replace");
        let p = d.join("nightly-session.json");
        fs::write(&p, b"old").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write_no_follow(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no staging file is left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn missing_directory_is_an_error() {
        let d = tmpdir("missing");
        assert!(atomic_write(&d.join("nope/a.fcproj"), b"x").is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unsupported_file_sync_does_not_block_atomic_publication() {
        let path = Path::new("network-share.fcproj");
        let unsupported = io::Error::from(io::ErrorKind::Unsupported);
        assert!(tolerate_unsupported_sync(Err(unsupported), path).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_smb_enotsup_does_not_block_atomic_publication() {
        let path = Path::new("smb-share.fcproj");
        assert!(tolerate_unsupported_sync(Err(io::Error::from_raw_os_error(45)), path).is_ok());
    }

    #[test]
    fn real_file_sync_errors_still_abort_publication() {
        let path = Path::new("full-disk.fcproj");
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert_eq!(tolerate_unsupported_sync(Err(full), path).unwrap_err().kind(), io::ErrorKind::StorageFull);
    }
}
