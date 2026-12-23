use super::prefs::MediaCachePrefs;
use super::{Path, PathBuf, Session};

// ------------------------------------------------------------------ media cache

/// The folder FilmCraft makes inside a custom media cache location.
pub const CUSTOM_CACHE_FOLDER: &str = "FilmCraft Media Cache";

/// The media cache folder: a folder of its own inside the configured location (as Premiere keeps
/// its cache in a dedicated subfolder), else `<data dir>/Media Cache`. The cache policy and
/// "Delete…" remove old cache files and empty folders in it, so it is never a folder the user
/// chose, like the home folder or a footage folder (#2772).
pub fn media_cache_dir(prefs: &MediaCachePrefs, data_dir: Option<&Path>) -> Option<PathBuf> {
    if !prefs.location.trim().is_empty() {
        return Some(PathBuf::from(prefs.location.trim()).join(CUSTOM_CACHE_FOLDER));
    }
    data_dir.map(|d| d.join("Media Cache"))
}

/// Where unsaved projects keep their render previews inside the media cache.
pub fn previews_root(cache: &Path) -> PathBuf {
    cache.join("Previews")
}

/// The files FilmCraft keeps in the media cache `dir`: (path, bytes, modified). These are the render
/// previews of unsaved projects and the transcripts, each known by its folder and name. Any other
/// file is the user's, such as a project saved in an unsaved project's preview folder: it is neither
/// counted nor deleted. A new kind of cache file has to be added here to be cleaned.
fn cache_files(dir: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    // a project can be saved under any name
    let no_project = |path: &Path| crate::project_import::may_hold_project(path).is_ok_and(|project| !project);
    let preview = |name: &str, path: &Path| crate::previews::is_preview_name(name) && no_project(path);
    // a transcript is JSON too
    let transcript = |name: &str, path: &Path| crate::transcript_cache::is_entry_name(name) && (no_project(path) || crate::transcript_cache::holds_entry(path));
    let mut add = |folder: &Path, ours: &dyn Fn(&str, &Path) -> bool| {
        for (e, md) in entries(folder) {
            if md.is_file() && ours(&e.file_name().to_string_lossy(), &e.path()) {
                out.push((e.path(), md.len(), md.modified().unwrap_or(std::time::UNIX_EPOCH)));
            }
        }
    };
    for (e, _) in entries(&previews_root(dir)).filter(|(e, _)| e.file_name().to_string_lossy().starts_with("untitled-")) {
        add(&e.path(), &preview);
    }
    add(&crate::transcript_cache::dir(dir), &transcript);
    out
}

/// What is in `folder`, with metadata that does not follow links; nothing when `folder` is a link.
fn entries(folder: &Path) -> impl Iterator<Item = (std::fs::DirEntry, std::fs::Metadata)> {
    let rd = cleanable(folder).then(|| std::fs::read_dir(folder).ok()).flatten();
    rd.into_iter().flatten().flatten().filter_map(|e| e.metadata().ok().map(|md| (e, md)))
}

/// Size and file count of the media cache.
pub fn cache_usage(dir: &Path) -> (u64, usize) {
    let f = cache_files(dir);
    (f.iter().map(|x| x.1).sum(), f.len())
}

/// Remove `files` of the cache `dir`, skipping anything inside `keep`; returns (files, bytes) removed.
/// Skipped too: a file whose folder became a link since it was listed.
fn remove_files(dir: &Path, files: &[(PathBuf, u64, std::time::SystemTime)], keep: Option<&Path>) -> (usize, u64) {
    let in_place = |p: &Path| p.ancestors().skip(1).take_while(|a| a.starts_with(dir)).all(cleanable);
    let mut n = (0usize, 0u64);
    for (p, len, _) in files {
        if keep.is_some_and(|k| p.starts_with(k)) {
            continue;
        }
        if in_place(p) && std::fs::remove_file(p).is_ok() {
            n.0 += 1;
            n.1 += len;
        }
    }
    n
}

/// Deepest folder level `prune_empty_dirs` descends to.
const MAX_PRUNE_DEPTH: usize = 64;

/// Remove empty folders under `dir`, except `keep` and its parents. A symlink or junction is never
/// followed: `DirEntry::file_type` doesn't traverse it, where `Path::is_dir` would (#2772).
fn prune_empty_dirs(dir: &Path, keep: Option<&Path>) {
    prune_empty_dirs_at(dir, keep, 0);
}

fn prune_empty_dirs_at(dir: &Path, keep: Option<&Path>, depth: usize) {
    if depth >= MAX_PRUNE_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let p = e.path();
        prune_empty_dirs_at(&p, keep, depth + 1);
        if keep.is_none_or(|k| !k.starts_with(&p)) {
            let _ = std::fs::remove_dir(&p);
        }
    }
}

/// Whether `dir` may be cleaned: a real folder, not a symlink or junction to one. The cache
/// folder's name inside a custom location is known, so someone who can write to that location
/// could put a link there to a folder of the user's, and cleaning would delete what's in it.
fn cleanable(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
}

/// Media Cache Management: apply the automatic deletion policy to `dir` at `now`, never touching
/// `keep` (the open project's files). Returns (files, bytes) removed; nothing when `dir` is a link.
pub fn enforce_policy(dir: &Path, prefs: &MediaCachePrefs, keep: Option<&Path>, now: std::time::SystemTime) -> (usize, u64) {
    if !cleanable(dir) {
        return (0, 0);
    }
    let mut files = cache_files(dir);
    let removed = match prefs.management.as_str() {
        "olderThan" => {
            let max_age = std::time::Duration::from_secs(prefs.older_than_days as u64 * 86_400);
            let old: Vec<_> = files.into_iter().filter(|f| now.duration_since(f.2).is_ok_and(|a| a > max_age)).collect();
            remove_files(dir, &old, keep)
        }
        "exceedsSize" => {
            let limit = prefs.max_size_gb as u64 * 1_000_000_000;
            let mut total: u64 = files.iter().map(|f| f.1).sum();
            files.sort_by_key(|f| f.2);
            let mut doomed = Vec::new();
            for f in files {
                if total <= limit {
                    break;
                }
                if keep.is_some_and(|k| f.0.starts_with(k)) {
                    continue;
                }
                total -= f.1;
                doomed.push(f);
            }
            remove_files(dir, &doomed, keep)
        }
        _ => (0, 0),
    };
    prune_empty_dirs(dir, keep);
    removed
}

/// Delete every cache file of the media cache except `keep` ("Delete…" ▸ unused files); nothing when
/// `dir` is a link.
pub fn clean(dir: &Path, keep: Option<&Path>) -> (usize, u64) {
    if !cleanable(dir) {
        return (0, 0);
    }
    let files = cache_files(dir);
    let r = remove_files(dir, &files, keep);
    prune_empty_dirs(dir, keep);
    r
}

impl Session {
    /// The media cache folder (None without a data directory, e.g. tests and the web).
    pub fn media_cache_dir(&self) -> Option<PathBuf> {
        if cfg!(target_arch = "wasm32") {
            return None;
        }
        media_cache_dir(&self.prefs.media_cache, self.prefs_path.as_deref().and_then(Path::parent))
    }

    /// Point unsaved projects' render previews into the media cache and apply the automatic
    /// deletion policy (on startup and when the Media Cache settings change).
    pub fn apply_media_cache(&mut self) {
        let Some(dir) = self.media_cache_dir() else { return };
        let root = previews_root(&dir);
        if self.previews.temp_root() != Some(root.clone()) {
            self.previews.set_temp_root(Some(root));
            if self.path.is_none() && self.previews.count() == 0 {
                self.previews.reset_temp();
            }
        }
        let keep = self.previews.dir();
        enforce_policy(&dir, &self.prefs.media_cache, keep.as_deref(), std::time::SystemTime::now());
    }

    /// Note a project file as the most recent one (General ▸ At Startup ▸ Open Most Recent).
    pub fn note_recent_project(&mut self) {
        let Some(p) = self.path.clone() else { return };
        if self.prefs.general.recent_projects.first() == Some(&p) {
            return;
        }
        let mut next = self.prefs.clone();
        next.note_recent(&p);
        let _ = self.set_prefs(next);
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    /// The folder of listed files, or one it is in, becomes a link before they are removed.
    #[test]
    fn files_reached_through_a_link_made_after_the_listing_stay() {
        let base = crate::media_test_util::tmp_dir("cache-swapped");
        let hash = "0a".repeat(16);
        for level in 1..=3 {
            let (dir, theirs) = (base.join("cache"), base.join("theirs"));
            let file = previews_root(&dir).join("untitled-1-a").join(format!("{hash}.mov"));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"theirs").unwrap();
            let files = cache_files(&dir);
            assert_eq!(files.len(), 1);
            let swapped = file.ancestors().nth(level).unwrap();
            std::fs::rename(swapped, &theirs).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&theirs, swapped).unwrap();
            #[cfg(windows)]
            assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(swapped).arg(&theirs).output().unwrap().status.success());
            assert_eq!(remove_files(&dir, &files, None), (0, 0));
            assert!(file.is_file(), "a file was deleted through the link {}", swapped.display());
            std::fs::remove_dir_all(&base).unwrap();
        }
    }
}
