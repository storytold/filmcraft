//! What keeps a plug-in that crashes the scan from crashing every scan after it. Plug-ins are read
//! inside FilmCraft, so a crash ends the process: the file being read is noted in the data folder
//! first, and a note still there when a scan starts (and no other scan is running) names the file
//! an earlier one stopped in. That file is listed as failed and left alone until it changes.

use std::fs::File;
use std::path::{Path, PathBuf};

use filmcraft_render::plugins::ScanWatch;
use serde::{Deserialize, Serialize};

/// The file being read by a running scan.
pub(crate) const SCANNING_FILE: &str = "audio-plugins-scanning.json";
/// The files scans stopped in.
pub(crate) const CRASHED_FILE: &str = "audio-plugins-crashed.json";
/// Locked by the scan that writes [`SCANNING_FILE`], for as long as it runs: a note whose writer
/// still holds it is no crash.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) const LOCK_FILE: &str = "audio-plugins-scanning.lock";

const MAX_BYTES: u64 = 4 << 20;

/// A plug-in file as it was when a scan read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    path: String,
    size: u64,
    modified: u64,
}

impl Entry {
    /// `path` as it is now: its size and newest modification time, over the files of a bundle
    /// (bounded), so an updated plug-in is read again. Zeros for what is no file (an Audio Unit).
    pub(crate) fn of(path: &Path) -> Entry {
        let (mut size, mut modified) = (0u64, 0u64);
        let mut left = vec![(path.to_path_buf(), 0u8)];
        let mut seen = 0;
        while let Some((p, depth)) = left.pop() {
            seen += 1;
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            if meta.is_dir() {
                if depth < 4 && seen < 1000 {
                    left.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().take(1000).map(|e| (e.path(), depth + 1)));
                }
                continue;
            }
            size = size.saturating_add(meta.len());
            let at = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            modified = modified.max(at.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)));
        }
        Entry { path: path.to_string_lossy().into_owned(), size, modified }
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = filmcraft_media::reader::read_regular_file_bounded(path, MAX_BYTES).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Writes `value` to `path` whole (a crash leaves the old file or the new one).
fn write<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(value).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

/// One scan's watch over the files it reads.
pub(crate) struct Marker {
    dir: PathBuf,
    /// `None` while another scan holds it: this one then writes no note.
    lock: Option<File>,
    crashed: Vec<Entry>,
}

#[cfg(not(target_arch = "wasm32"))]
fn lock(dir: &Path) -> Option<File> {
    std::fs::create_dir_all(dir).ok()?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE)).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

#[cfg(target_arch = "wasm32")]
fn lock(_dir: &Path) -> Option<File> {
    None
}

impl Marker {
    /// Takes up what earlier scans left in `dir`.
    pub(crate) fn open(dir: &Path) -> Marker {
        let mut marker = Marker { dir: dir.to_path_buf(), lock: lock(dir), crashed: read(&dir.join(CRASHED_FILE)).unwrap_or_default() };
        let note = dir.join(SCANNING_FILE);
        if marker.lock.is_some()
            && let Some(left) = read::<Entry>(&note)
        {
            log::warn!("audio plug-in scan: an earlier scan stopped while reading {}", left.path);
            marker.crashed.retain(|e| e.path != left.path);
            marker.crashed.push(left);
            // the note goes only once the list holds its file
            if marker.save_crashed() {
                let _ = std::fs::remove_file(note);
            }
        }
        marker
    }

    fn save_crashed(&self) -> bool {
        match write(&self.dir.join(CRASHED_FILE), &self.crashed) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("audio plug-in scan: cannot note the files left alone in {}: {e}", self.dir.display());
                false
            }
        }
    }
}

impl ScanWatch for Marker {
    fn reading(&mut self, file: &Path) -> Option<String> {
        let now = Entry::of(file);
        if self.crashed.contains(&now) {
            return Some(format!(
                "crashed during the last scan that read it (or FilmCraft was closed then), so it is left alone: update the plug-in, or delete {} in the data folder, to try again",
                CRASHED_FILE
            ));
        }
        // it has changed since: another chance
        let before = self.crashed.len();
        self.crashed.retain(|e| e.path != now.path);
        if self.lock.is_some() {
            if self.crashed.len() != before {
                self.save_crashed();
            }
            if let Err(e) = write(&self.dir.join(SCANNING_FILE), &now) {
                log::warn!("audio plug-in scan: cannot note the file being read: {e}");
            }
        }
        None
    }

    fn read(&mut self) {
        if self.lock.is_some() {
            let _ = std::fs::remove_file(self.dir.join(SCANNING_FILE));
        }
    }
}
