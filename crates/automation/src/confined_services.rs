//! The file services of a headless session while `--automation-read-root/--automation-write-root`
//! are in force (#985). [`crate::roots`] checks the paths a command is given; this checks every
//! path the session then opens through its services, whoever chose it. That covers what no command
//! parameter names: the media a project file points at (which `render_frame` would hand back) and
//! the folder a command picks for itself.
//!
//! A refused read looks like an unreadable file to the engine, so media outside the read root shows
//! as offline. The bridge can't be covered this way: the session lives in the desktop app.

use std::io::{Error, ErrorKind, Result};
use std::sync::Arc;

use filmcraft_engine::Services;
use filmcraft_engine::media_browser::{DirEntry, Volume};

use crate::roots::{Access, AutomationRoots};

pub struct ConfinedServices {
    inner: Arc<dyn Services>,
    roots: Arc<AutomationRoots>,
}

impl ConfinedServices {
    /// Check what `inner` is asked to open against `roots`.
    pub fn new(inner: Arc<dyn Services>, roots: Arc<AutomationRoots>) -> Self {
        Self { inner, roots }
    }

    /// [`AutomationRoots::check`] as an I/O error, which the engine reports like an unreadable file.
    fn check(&self, path: &str, access: Access) -> Result<()> {
        self.roots.check(path, access).map_err(|e| Error::new(ErrorKind::PermissionDenied, e))
    }
}

/// The name to list for a file called `name`, or `None` when it isn't valid UTF-8. A lossy name
/// would name a different file (one with replacement characters in its name), so such entries are
/// left out of a listing instead.
fn listable_name(name: &std::ffi::OsStr) -> Option<String> {
    name.to_str().map(str::to_owned)
}

/// `entry` as the desktop host lists it: links followed, so that an alias of a folder shows as a folder.
/// `None` for a name [`listable_name`] can't give exactly.
fn listed(entry: &std::fs::DirEntry) -> Option<DirEntry> {
    let name = listable_name(&entry.file_name())?;
    let md = std::fs::metadata(entry.path()).ok();
    let modified = md.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    Some(DirEntry {
        name,
        is_dir: md.as_ref().is_some_and(|m| m.is_dir()),
        size: md.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
        modified: modified.map(|d| d.as_secs()),
    })
}

#[cfg(all(test, unix))]
mod listing_tests {
    use super::listable_name;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    /// A name that isn't UTF-8 is left out of a listing rather than given as a lossy name, which
    /// would point at a different file; an ordinary name passes through unchanged.
    #[test]
    fn a_name_that_is_not_utf8_is_not_listed() {
        assert_eq!(listable_name(OsStr::new("take 1.wav")), Some("take 1.wav".to_owned()));
        assert_eq!(listable_name(OsStr::from_bytes(b"take \xff.wav")), None);
    }
}

impl Services for ConfinedServices {
    /// Allowed inside the read root.
    fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        self.check(path, Access::Read)?;
        self.inner.read_file(path)
    }

    /// Allowed inside the read root, keeping the host's byte limit.
    fn read_file_bounded(&self, path: &str, max: u64) -> Result<Vec<u8>> {
        self.check(path, Access::Read)?;
        self.inner.read_file_bounded(path, max)
    }

    /// Allowed inside the write root.
    fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.write_file(path, data)
    }

    /// Allowed inside the write root, streaming through `fill` only after the check passes.
    fn write_file_with(&self, path: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<()>) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.write_file_with(path, fill)
    }

    /// Allowed inside the write root.
    fn write_file_new(&self, path: &str, data: &[u8]) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.write_file_new(path, data)
    }

    /// Allowed inside the write root.
    fn stage_export_sidecar(&self, path: &str, data: &[u8]) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.stage_export_sidecar(path, data)
    }

    /// Allowed inside the write root.
    fn publish_export_sidecar(&self, path: &str) {
        if self.check(path, Access::Write).is_ok() {
            self.inner.publish_export_sidecar(path);
        }
    }

    /// Exclusive writes are only reported available inside the write root.
    fn exclusive_writes(&self, dir: &str) -> bool {
        self.check(dir, Access::Write).is_ok() && self.inner.exclusive_writes(dir)
    }

    /// Allowed inside the write root.
    fn remove_file(&self, path: &str) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.remove_file(path)
    }

    /// Allowed inside the write root.
    fn write_file_new_in_folder(&self, path: &str, data: &[u8]) -> Result<()> {
        self.check(path, Access::Write)?;
        self.inner.write_file_new_in_folder(path, data)
    }

    /// Allowed inside either root: commands pick a free file name in the write root this way, and
    /// a refusal would read as "free" and overwrite the file that is there.
    fn file_size(&self, path: &str) -> Result<u64> {
        self.check(path, Access::Read).or_else(|_| self.check(path, Access::Write))?;
        self.inner.file_size(path)
    }

    /// Allowed inside either root, matching [`Self::file_size`], so the default `std::fs::metadata`
    /// never touches paths outside the roots.
    fn file_stamp(&self, path: &str) -> Result<Option<filmcraft_engine::project::FileStamp>> {
        self.check(path, Access::Read).or_else(|_| self.check(path, Access::Write))?;
        self.inner.file_stamp(path)
    }

    /// Allowed inside the read root.
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.check(path, Access::Read)?;
        self.inner.read_range(path, offset, len)
    }

    /// Allowed inside the read root; a refusal is an error, not `None`, which would mean the host has no reader.
    fn reader(&self, path: &str) -> Option<Result<filmcraft_media::SharedReader>> {
        if let Err(e) = self.check(path, Access::Read) {
            return Some(Err(e));
        }
        self.inner.reader(path)
    }

    /// Allowed inside the read root; a refusal is an error, not `None`, which would mean the host can't list.
    fn list_dir(&self, dir: &str) -> Option<Result<Vec<String>>> {
        if let Err(e) = self.check(dir, Access::Read) {
            return Some(Err(e));
        }
        self.inner.list_dir(dir)
    }

    /// The host's loader, checking each frame against the read root when it is loaded.
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        let inner = self.inner.file_loader()?;
        let roots = self.roots.clone();
        Some(Arc::new(move |path: &str| {
            roots.check(path, Access::Read).map_err(|e| Error::new(ErrorKind::PermissionDenied, e))?;
            inner(path)
        }))
    }

    /// Whether exports stay in memory and are written through [`Services::write_file`], which this wrapper checks.
    fn export_in_memory(&self) -> bool {
        self.inner.export_in_memory()
    }

    /// A derived output (an AAF `<stem> Media` mixdown, an OMF audio folder) must sit inside the write root.
    fn confine_write(&self, path: &str) -> Result<()> {
        self.check(path, Access::Write)
    }

    /// Allowed inside the read root; a refusal is an error, not `None`.
    fn file_entry(&self, path: &str) -> Option<Result<DirEntry>> {
        if let Err(e) = self.check(path, Access::Read) {
            return Some(Err(e));
        }
        self.inner.file_entry(path)
    }

    /// Allowed inside the read root; a refusal is an error, not `None`. The host's own listing follows every link to
    /// say whether it is a folder, which would look at a target outside the root, and on Windows contact its host,
    /// before any check. So a link is put to the roots first and left out when they refuse it, and the rest is
    /// listed as the host lists it.
    fn list_entries(&self, dir: &str) -> Option<Result<Vec<DirEntry>>> {
        self.list_checked(dir, false)
    }

    /// Allowed inside either root, for an export picking free names in its folder, as [`Self::file_size`] already
    /// allows: names, kinds and sizes only, and a link in it is kept only when the roots allow it. Browsing uses
    /// [`Self::list_entries`], which stays inside the read root.
    fn list_output_entries(&self, dir: &str) -> Option<Result<Vec<DirEntry>>> {
        self.list_checked(dir, true)
    }

    /// Drives and the home folder name places outside the roots.
    fn volumes(&self) -> Vec<Volume> {
        Vec::new()
    }

    /// No home directory: reporting one would name a folder outside the roots.
    fn home_dir(&self) -> Option<String> {
        None
    }

    /// No Documents directory: reporting one would name a folder outside the roots.
    fn documents_dir(&self) -> Option<String> {
        None
    }
}

impl ConfinedServices {
    /// Lists `dir` when the read root allows it, or the write root too when `write_too`. Each link is checked the same
    /// way before it is listed.
    fn list_checked(&self, dir: &str, write_too: bool) -> Option<Result<Vec<DirEntry>>> {
        let allowed = |path: &str| self.check(path, Access::Read).or_else(|e| if write_too { self.check(path, Access::Write) } else { Err(e) });
        if let Err(e) = allowed(dir) {
            return Some(Err(e));
        }
        let read = match std::fs::read_dir(if dir.is_empty() { "." } else { dir }) {
            Ok(read) => read,
            Err(e) => return Some(Err(e)),
        };
        let mut entries = Vec::new();
        for entry in read {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => return Some(Err(e)),
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(e) => return Some(Err(e)),
            };
            if file_type.is_symlink() && !entry.path().to_str().is_some_and(|path| allowed(path).is_ok()) {
                continue;
            }
            entries.extend(listed(&entry));
        }
        Some(Ok(entries))
    }
}
