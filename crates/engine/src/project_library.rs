//! Native desktop project discovery and guarded in-place writes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

pub(crate) const FOLDER_PREF: &str = "general.projectLibraryFolder";

/// The folder is chosen through desktop Projects, with validation and a save guard. Keep it
/// out of the ordinary preferences automation surface, which also serves unscoped MCP sessions.
pub(crate) fn automation_preferences(prefs: &crate::autosave::Preferences) -> Value {
    let mut prefs = prefs.to_value();
    if let Some(general) = prefs["general"].as_object_mut() {
        general.remove("projectLibraryFolder");
    }
    prefs
}

#[derive(Default)]
pub struct Library {
    enabled: bool,
    default_folder: Option<PathBuf>,
    current: Option<LibraryFile>,
}

struct LibraryFile {
    path: String,
    fingerprint: Option<u64>,
    managed: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub folder: Option<String>,
    pub projects: Vec<Entry>,
    pub recent: Vec<Entry>,
    #[serde(default)]
    pub folders: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub folder: String,
    pub modified: Option<std::time::SystemTime>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub timelines: Option<u32>,
    #[serde(default)]
    pub thumbnail: Option<String>,
}

impl Library {
    /// Opt into local file access. Headless, scoped-automation and browser sessions do not call this.
    pub fn enable(&mut self, default_folder: Option<PathBuf>) {
        self.enabled = !cfg!(target_arch = "wasm32");
        self.default_folder = default_folder;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn folder<'a>(&'a self, configured: Option<&'a str>) -> Option<&'a Path> {
        configured.map(Path::new).or(self.default_folder.as_deref()).filter(|_| self.enabled)
    }

    pub(crate) fn track(&mut self, path: &str, fingerprint: Option<u64>, managed: bool) {
        if self.enabled {
            self.current = Some(LibraryFile { path: path.to_owned(), fingerprint, managed });
        }
    }

    pub(crate) fn forget(&mut self) {
        self.current = None;
    }

    pub fn manages(&self, path: Option<&str>) -> bool {
        self.current.as_ref().is_some_and(|file| file.managed && Some(file.path.as_str()) == path)
    }

    pub(crate) fn can_manage(&self, configured: Option<&str>, path: &str) -> bool {
        self.folder(configured).is_some_and(|folder| contains(folder, Path::new(path)))
    }

    pub(crate) fn expected_at(&self, path: &str) -> Option<Option<u64>> {
        self.current.as_ref().filter(|file| same_path(&file.path, path)).map(|file| file.fingerprint)
    }
}

fn is_project(path: &Path) -> bool {
    filmcraft_format::is_project_path(path)
}

fn same_path(a: &str, b: &str) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn contains(root: &Path, path: &Path) -> bool {
    if !is_project(path) || std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return false;
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    match (std::fs::canonicalize(root), std::fs::canonicalize(parent)) {
        (Ok(root), Ok(parent)) => parent.starts_with(root),
        _ => parent.is_absolute() && parent.starts_with(root),
    }
}

pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    // Process-local byte fingerprint for detecting external saves, including same-size saves within
    // a file server's timestamp resolution.
    use std::hash::Hasher as _;
    let mut hash = std::hash::DefaultHasher::new();
    hash.write(bytes);
    hash.finish()
}

/// Use the same adjacent lock name as an in-place CLI run. The lock file stays in place because
/// replacing it would let another process lock a different inode for the same project.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lock(path: &str) -> std::io::Result<std::fs::File> {
    let path = Path::new(path);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let sidecar = path.with_file_name(format!(".{}.lock", &name[..name.floor_char_boundary(200)]));
    let file = std::fs::File::options().create(true).truncate(false).read(true).write(true).open(sidecar)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "another session is saving this project")),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn lock(_path: &str) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the Projects library is only available on desktop"))
}

/// Deterministic 64-bit FNV-1a hash so thumbnail cache filenames survive process restarts.
fn stable_path_hash(path: &Path) -> u64 {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in key.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn thumbnail_dir(session: &Session) -> Option<PathBuf> {
    session.prefs_path.as_deref().and_then(Path::parent).map(|dir| dir.join("Project Thumbnails"))
}

pub(crate) fn thumbnail_path(session: &Session, project_path: &str) -> Option<PathBuf> {
    let dir = thumbnail_dir(session)?;
    let hash = stable_path_hash(Path::new(project_path));
    Some(dir.join(format!("{hash:016x}.png")))
}

/// Best-effort preview frame capture for desktop project cards; never fails a save.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn capture_thumbnail(session: &Session, project_path: &str) {
    if !session.project_library.enabled() {
        return;
    }
    let Some(dest) = thumbnail_path(session, project_path) else {
        return;
    };
    let seq_id = session.state.active_sequence.or_else(|| session.project.sequences().next().map(|item| item.id));
    let Some(seq_id) = seq_id else {
        let _ = std::fs::remove_file(&dest);
        return;
    };
    let Some(seq) = session.project.sequence(seq_id) else {
        return;
    };
    let playhead = session.state.playheads.get(&seq_id).copied().unwrap_or(filmcraft_time::Tick::ZERO);
    let has_at_playhead =
        seq.video_tracks.iter().any(|track| !track.muted && track.items.iter().any(|item| item.enabled && item.start <= playhead && playhead < item.end()));
    let sample_time = if has_at_playhead {
        Some(playhead)
    } else {
        seq.video_tracks.iter().filter(|track| !track.muted).flat_map(|track| track.items.iter()).filter(|item| item.enabled).map(|item| item.start).min()
    };
    let Some(sample_time) = sample_time else {
        let _ = std::fs::remove_file(&dest);
        return;
    };
    let width = seq.settings.width.max(1);
    let scale = (320.0 / width as f32).clamp(0.05, 1.0);
    let provider = session.media.provider(session.project.clone(), session.services.clone());
    let sample_time = seq.settings.frame_rate.snap(sample_time.max(filmcraft_time::Tick::ZERO));
    let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
    let frame = filmcraft_render::render_sequence(&session.project, seq_id, sample_time, opts, &provider);
    let (Ok(w), Ok(h)) = (u32::try_from(frame.w), u32::try_from(frame.h)) else {
        return;
    };
    let Some(rgba) = image::RgbaImage::from_raw(w, h, frame.to_rgba8()) else {
        return;
    };
    let mut png = Vec::new();
    if rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_err() {
        return;
    }
    if let Some(parent) = dest.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let _ = filmcraft_format::atomic_write(&dest, &png);
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn capture_thumbnail(_session: &Session, _project_path: &str) {}

fn move_thumbnail(session: &Session, old_path: &str, new_path: &str) {
    let (Some(old_thumb), Some(new_thumb)) = (thumbnail_path(session, old_path), thumbnail_path(session, new_path)) else {
        return;
    };
    if old_thumb != new_thumb && old_thumb.is_file() {
        let _ = std::fs::rename(&old_thumb, &new_thumb);
    }
}

#[derive(Deserialize)]
struct FileSummary {
    project: Option<ProjectSummary>,
    view: Option<ViewSummary>,
    #[serde(default)]
    items: std::collections::BTreeMap<u64, ItemSummary>,
}

#[derive(Deserialize)]
struct ProjectSummary {
    #[serde(default)]
    items: std::collections::BTreeMap<u64, ItemSummary>,
}

#[derive(Deserialize)]
struct ViewSummary {
    active_sequence: Option<u64>,
}

#[derive(Deserialize)]
struct ItemSummary {
    kind: KindSummary,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum KindSummary {
    Sequence {
        #[serde(rename = "Sequence")]
        sequence: SequenceSummary,
    },
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct SequenceSummary {
    settings: SequenceSize,
}

#[derive(Deserialize)]
struct SequenceSize {
    width: u32,
    height: u32,
}

/// Lightweight summary read (resolution + timeline count) without decoding full clips or effects.
fn inspect_summary(path: &Path) -> Option<(u32, u32, u32)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > filmcraft_format::MAX_PROJECT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let summary: FileSummary = serde_json::from_slice(&bytes).ok()?;
    let items = summary.project.map_or(summary.items, |p| p.items);
    let mut timelines: u32 = 0;
    let mut first_size: Option<(u32, u32)> = None;
    let mut active_size: Option<(u32, u32)> = None;
    let active_id = summary.view.and_then(|v| v.active_sequence);
    for (id, item) in items {
        if let KindSummary::Sequence { sequence } = item.kind {
            timelines = timelines.saturating_add(1);
            let size = (sequence.settings.width, sequence.settings.height);
            if first_size.is_none() {
                first_size = Some(size);
            }
            if active_id == Some(id) {
                active_size = Some(size);
            }
        }
    }
    let (width, height) = active_size.or(first_size).unwrap_or((1920, 1080));
    Some((width, height, timelines))
}

fn entry(session: &Session, path: &Path, folder: &Path, metadata: Option<std::fs::Metadata>) -> Option<Entry> {
    let path_str = path.to_str()?.to_owned();
    let summary = inspect_summary(path);
    let thumbnail = thumbnail_path(session, &path_str).filter(|p| p.is_file()).and_then(|p| p.to_str().map(str::to_owned));
    Some(Entry {
        path: path_str,
        name: path.file_stem()?.to_string_lossy().into_owned(),
        folder: folder.to_string_lossy().into_owned(),
        modified: metadata.and_then(|m| m.modified().ok()).filter(|time| *time >= std::time::UNIX_EPOCH),
        width: summary.map(|(w, _, _)| w),
        height: summary.map(|(_, h, _)| h),
        timelines: summary.map(|(_, _, t)| t),
        thumbnail,
    })
}

fn read_folder(path: &Path) -> std::io::Result<std::fs::ReadDir> {
    if !std::fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotADirectory, "the Projects folder must be a directory"));
    }
    std::fs::read_dir(path)
}

fn scan(session: &Session, root: &Path, projects: &mut Vec<Entry>, folders: &mut Vec<String>) -> std::io::Result<()> {
    let mut dirs = vec![root.to_owned()];
    let mut first_error = None;
    while let Some(dir) = dirs.pop() {
        let items = match read_folder(&dir) {
            Ok(items) => items,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        for item in items {
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            let path = item.path();
            match item.file_type() {
                Ok(kind) if kind.is_dir() => {
                    let hidden = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.'));
                    if !hidden {
                        if let Ok(rel) = path.strip_prefix(root)
                            && let Some(rel_str) = rel.to_str()
                            && !rel_str.is_empty()
                        {
                            folders.push(rel_str.to_owned());
                        }
                        dirs.push(path);
                    }
                }
                Ok(kind) if kind.is_file() && is_project(&path) => {
                    if let Some(row) = entry(session, &path, dir.strip_prefix(root).unwrap_or(&dir), item.metadata().ok()) {
                        projects.push(row);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
    }
    projects.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    folders.sort();
    first_error.map_or(Ok(()), Err)
}

pub(crate) fn list(session: &Session) -> Listing {
    let configured = session.prefs.general.project_library_folder.as_deref();
    let root = session.project_library.folder(configured);
    let mut listing = Listing { folder: root.map(|p| p.to_string_lossy().into_owned()), ..Listing::default() };
    if let Some(root) = root {
        if let Err(error) = scan(session, root, &mut listing.projects, &mut listing.folders)
            && (configured.is_some() || error.kind() != std::io::ErrorKind::NotFound)
        {
            listing.error = Some(error.to_string());
        }
    } else {
        listing.error = Some("The Documents folder is unavailable.".into());
    }
    for recent in &session.prefs.general.recent_projects {
        let path = Path::new(recent);
        if root.is_some_and(|root| contains(root, path)) {
            continue;
        }
        if let Some(row) = entry(session, path, path.parent().unwrap_or_else(|| Path::new("")), path.metadata().ok()) {
            listing.recent.push(row);
        }
    }
    listing
}

pub(crate) fn set_folder(session: &mut Session, path: Option<&str>) -> Result<Value> {
    let folder = path
        .map(|path| {
            let path = std::fs::canonicalize(path).map_err(|error| file_error(Path::new(path), error))?;
            std::fs::read_dir(&path).map_err(|error| file_error(&path, error))?;
            path.to_str().map(str::to_owned).ok_or_else(|| EngineError::Other("The Projects folder path must be Unicode.".into()))
        })
        .transpose()?;
    session.flush_library_project()?;
    let mut prefs = session.prefs.clone();
    prefs.general.project_library_folder = folder;
    if let Some(path) = &session.prefs_path {
        prefs.save(path).map_err(|error| file_error(path, error))?;
    }
    session.prefs = prefs;
    if let Some(file) = session.project_library.current.as_ref() {
        let managed = session.project_library.can_manage(session.prefs.general.project_library_folder.as_deref(), &file.path);
        if let Some(file) = session.project_library.current.as_mut() {
            file.managed = managed;
        }
    }
    Ok(json!({"folder": session.project_library.folder(session.prefs.general.project_library_folder.as_deref())}))
}

pub(crate) fn default_project_name() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0).map_or_else(|| "0101".to_owned(), |dt| dt.format("%m%d").to_string())
}

/// Format a project modification timestamp for display using `chrono`.
pub fn format_modified(time: std::time::SystemTime) -> String {
    let secs = time.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0).map_or_else(|| "Unavailable".to_owned(), |dt| dt.format("%a %b %-d %Y %H:%M").to_string())
}

fn validate_name(title: &str, kind: &str) -> Result<String> {
    let title = title.trim();
    if title.is_empty() || title.len() > 180 || title == "." || title == ".." || filmcraft_format::autosave::file_stem(title) != title {
        return Err(EngineError::Other(format!("The {kind} name must be a valid file name.")));
    }
    Ok(title.to_owned())
}

fn resolve_subfolder(root: &Path, relative: Option<&str>) -> Result<PathBuf> {
    let Some(relative) = relative.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(root.to_owned());
    };
    let mut target = root.to_owned();
    for component in Path::new(relative).components() {
        match component {
            std::path::Component::Normal(part) => target.push(part),
            _ => return Err(EngineError::Other("The subfolder path must stay inside the Projects folder.".into())),
        }
    }
    Ok(target)
}

pub(crate) fn create(session: &mut Session, title: Option<&str>, subfolder: Option<&str>) -> Result<Value> {
    // A UI caller may provide a custom name; otherwise default to a date-based numeric name (MMDD).
    let fallback = default_project_name();
    let title = validate_name(title.unwrap_or(&fallback), "project")?;
    let configured = session.prefs.general.project_library_folder.as_deref();
    let root = session.project_library.folder(configured).ok_or_else(|| EngineError::Other("Choose a Projects folder first.".into()))?.to_owned();
    if configured.is_none() {
        std::fs::create_dir_all(&root).map_err(|error| file_error(&root, error))?;
    }
    let folder = resolve_subfolder(&root, subfolder)?;
    read_folder(&folder).map_err(|error| file_error(&folder, error))?;
    let mut filename_number = 1_u64;
    loop {
        let name = if filename_number == 1 { title.clone() } else { format!("{title} {filename_number}") };
        let path = folder.join(format!("{name}.{}", filmcraft_format::PROJECT_EXTENSION));
        let path_string = path.to_str().ok_or_else(|| EngineError::Other("The Projects folder path must be Unicode.".into()))?.to_owned();
        let project = filmcraft_project::Project::new(&name);
        let bytes = filmcraft_format::encode_with_view(&project, None, false);
        match filmcraft_format::atomic_write_new(&path, &bytes) {
            Ok(()) => {
                crate::masks::discard_jobs(session);
                crate::commands::install_project(session, project, Some(path_string.clone()), true);
                session.project_library.track(&path_string, Some(fingerprint(&bytes)), true);
                session.note_recent_project();
                return Ok(json!({"path": path_string, "name": name, "revision": session.revision}));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                filename_number = filename_number.checked_add(1).ok_or_else(|| file_error(&path, error))?;
            }
            Err(error) => return Err(file_error(&path, error)),
        }
    }
}

pub(crate) fn create_folder(session: &Session, name: &str, parent: Option<&str>) -> Result<Value> {
    let name = validate_name(name, "folder")?;
    let configured = session.prefs.general.project_library_folder.as_deref();
    let root = session.project_library.folder(configured).ok_or_else(|| EngineError::Other("Choose a Projects folder first.".into()))?.to_owned();
    if configured.is_none() {
        std::fs::create_dir_all(&root).map_err(|error| file_error(&root, error))?;
    }
    let base = resolve_subfolder(&root, parent)?;
    read_folder(&base).map_err(|error| file_error(&base, error))?;
    let target = base.join(&name);
    std::fs::create_dir(&target).map_err(|error| file_error(&target, error))?;
    let rel = target.strip_prefix(&root).unwrap_or(&target).to_string_lossy().into_owned();
    Ok(json!({"folder": rel}))
}

pub(crate) fn import_project(session: &Session, source_path: &str, subfolder: Option<&str>) -> Result<Value> {
    let source = Path::new(source_path);
    if !is_project(source) {
        return Err(EngineError::Other("Only Botanical (.botproj) or FilmCraft (.fcproj) project files can be imported.".into()));
    }
    let bytes = session.services.read_file_bounded(source_path, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| file_error(source, e))?;
    let loaded = filmcraft_format::decode(&bytes).map_err(|e| file_error(source, e))?;
    let configured = session.prefs.general.project_library_folder.as_deref();
    let root = session.project_library.folder(configured).ok_or_else(|| EngineError::Other("Choose a Projects folder first.".into()))?.to_owned();
    if configured.is_none() {
        std::fs::create_dir_all(&root).map_err(|error| file_error(&root, error))?;
    }
    let folder = resolve_subfolder(&root, subfolder)?;
    read_folder(&folder).map_err(|error| file_error(&folder, error))?;
    let stem = source.file_stem().and_then(|s| s.to_str()).and_then(|s| validate_name(s, "project").ok()).unwrap_or_else(default_project_name);
    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or(filmcraft_format::PROJECT_EXTENSION);
    let mut n = 1_u64;
    loop {
        let name = if n == 1 { stem.clone() } else { format!("{stem} {n}") };
        let dest = folder.join(format!("{name}.{ext}"));
        let dest_str = dest.to_str().ok_or_else(|| EngineError::Other("The Projects folder path must be Unicode.".into()))?.to_owned();
        let mut proj = loaded.project.clone();
        if proj.name != name {
            proj.root.name.clone_from(&name);
            proj.name.clone_from(&name);
        }
        let encoded = filmcraft_format::encode_with_view(&proj, loaded.view.as_ref(), false);
        match filmcraft_format::atomic_write_new(&dest, &encoded) {
            Ok(()) => return Ok(json!({"path": dest_str, "name": name})),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                n = n.checked_add(1).ok_or_else(|| file_error(&dest, error))?;
            }
            Err(error) => return Err(file_error(&dest, error)),
        }
    }
}

pub(crate) fn export_project(session: &mut Session, source_path: &str, destination: &str) -> Result<Value> {
    let source = Path::new(source_path);
    if !is_project(source) {
        return Err(EngineError::Other("Select a valid project file to export.".into()));
    }
    if session.path.as_deref().is_some_and(|current| same_path(current, source_path)) {
        session.flush_library_project()?;
    }
    let bytes = session.services.read_file_bounded(source_path, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| file_error(source, e))?;
    let dest = Path::new(destination);
    filmcraft_format::atomic_write(dest, &bytes).map_err(|e| file_error(dest, e))?;
    Ok(json!({"path": destination, "bytes": bytes.len()}))
}

fn replace_recent(session: &mut Session, old_path: &str, new_path: &str) {
    let mut changed = false;
    for entry in &mut session.prefs.general.recent_projects {
        if same_path(entry, old_path) {
            *entry = new_path.to_owned();
            changed = true;
        }
    }
    if changed && let Some(prefs_path) = &session.prefs_path {
        let _ = session.prefs.save(prefs_path);
    }
}

pub(crate) fn rename_project(session: &mut Session, target_path: Option<&str>, new_name: &str) -> Result<Value> {
    let new_name = validate_name(new_name, "project")?;
    let renaming_current = match (target_path, session.path.as_deref()) {
        (None, _) => true,
        (Some(target), Some(current)) => same_path(target, current),
        (Some(_), None) => false,
    };
    if renaming_current {
        if session.project.name == new_name {
            return Ok(json!({"name": new_name, "path": session.path}));
        }
        let managed_path = session.path.clone().filter(|p| session.project_library.manages(Some(p.as_str())));
        if let Some(old_path_str) = managed_path {
            let old_path = Path::new(&old_path_str);
            let parent = old_path.parent().ok_or_else(|| file_error(old_path, "missing parent folder"))?;
            let ext = old_path.extension().and_then(|e| e.to_str()).unwrap_or(filmcraft_format::PROJECT_EXTENSION);
            let new_path = parent.join(format!("{new_name}.{ext}"));
            let new_path_str = new_path.to_str().ok_or_else(|| EngineError::Other("The Projects folder path must be Unicode.".into()))?.to_owned();
            let _lock = lock(&old_path_str).map_err(|error| file_error(old_path, error))?;
            if let Some(expected) = session.project_library.expected_at(&old_path_str) {
                let disk = session.services.read_file_bounded(&old_path_str, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| file_error(old_path, e))?;
                if Some(fingerprint(&disk)) != expected {
                    return Err(file_error(old_path, "the file changed on disk; save a copy before renaming"));
                }
            }
            let view = session.project_view();
            let mut stored = crate::doc_path::project_for_document(&session.project, Some(&new_path_str), |p| session.media.follow(p));
            stored.to_mut().root.name.clone_from(&new_name);
            stored.to_mut().name.clone_from(&new_name);
            let bytes = filmcraft_format::encode_with_view(&stored, Some(&view), false);
            if same_path(&old_path_str, &new_path_str) {
                filmcraft_format::atomic_write(&new_path, &bytes).map_err(|e| file_error(&new_path, e))?;
            } else {
                filmcraft_format::atomic_write_new(&new_path, &bytes).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        EngineError::Other(format!("A project named “{new_name}” already exists in this folder."))
                    } else {
                        file_error(&new_path, e)
                    }
                })?;
                let _ = std::fs::remove_file(old_path);
            }
            let proj = std::sync::Arc::make_mut(&mut session.project);
            proj.root.name.clone_from(&new_name);
            proj.name.clone_from(&new_name);
            session.path = Some(new_path_str.clone());
            session.project_library.track(&new_path_str, Some(fingerprint(&bytes)), true);
            session.previews_follow_path();
            replace_recent(session, &old_path_str, &new_path_str);
            move_thumbnail(session, &old_path_str, &new_path_str);
            session.revision += 1;
            session.saved_revision = session.revision;
            session.events.push(crate::Event::ProjectChanged { revision: session.revision });
            return Ok(json!({"name": new_name, "path": new_path_str}));
        }
        let proj = std::sync::Arc::make_mut(&mut session.project);
        proj.root.name.clone_from(&new_name);
        proj.name.clone_from(&new_name);
        session.revision += 1;
        session.events.push(crate::Event::ProjectChanged { revision: session.revision });
        return Ok(json!({"name": new_name, "path": session.path}));
    }

    let Some(old_path_str) = target_path else {
        return Err(EngineError::Other("No project specified to rename.".into()));
    };
    if !session.project_library.enabled() {
        return Err(EngineError::Other("The Projects library is unavailable in this session.".into()));
    }
    let configured = session.prefs.general.project_library_folder.as_deref();
    if !session.project_library.can_manage(configured, old_path_str) {
        return Err(EngineError::Other("Only projects inside the Projects folder can be renamed here.".into()));
    }
    let old_path = Path::new(old_path_str);
    let parent = old_path.parent().ok_or_else(|| file_error(old_path, "missing parent folder"))?;
    let ext = old_path.extension().and_then(|e| e.to_str()).unwrap_or(filmcraft_format::PROJECT_EXTENSION);
    let new_path = parent.join(format!("{new_name}.{ext}"));
    let new_path_str = new_path.to_str().ok_or_else(|| EngineError::Other("The Projects folder path must be Unicode.".into()))?.to_owned();
    let _lock = lock(old_path_str).map_err(|error| file_error(old_path, error))?;
    let bytes = session.services.read_file_bounded(old_path_str, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| file_error(old_path, e))?;
    let mut loaded = filmcraft_format::decode(&bytes).map_err(|e| file_error(old_path, e))?;
    loaded.project.root.name.clone_from(&new_name);
    loaded.project.name.clone_from(&new_name);
    let encoded = filmcraft_format::encode_with_view(&loaded.project, loaded.view.as_ref(), false);
    if same_path(old_path_str, &new_path_str) {
        filmcraft_format::atomic_write(&new_path, &encoded).map_err(|e| file_error(&new_path, e))?;
    } else {
        filmcraft_format::atomic_write_new(&new_path, &encoded).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                EngineError::Other(format!("A project named “{new_name}” already exists in this folder."))
            } else {
                file_error(&new_path, e)
            }
        })?;
        let _ = std::fs::remove_file(old_path);
    }
    replace_recent(session, old_path_str, &new_path_str);
    move_thumbnail(session, old_path_str, &new_path_str);
    Ok(json!({"name": new_name, "path": new_path_str}))
}

pub(crate) fn file_error(path: &Path, error: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("{}: {error}", path.display()))
}

impl Session {
    pub fn flush_library_project(&mut self) -> Result<()> {
        if self.project_library.manages(self.path.as_deref()) {
            if self.trim_play.active() {
                self.settle_trim_playback("file.save");
            }
            if self.is_dirty() {
                self.execute("file.save", json!({}))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(folder: &Path) -> Session {
        let mut session = Session::default();
        session.project_library.enable(Some(folder.to_owned()));
        session
    }

    fn saved_project(path: &Path) -> filmcraft_project::Project {
        filmcraft_format::decode(&std::fs::read(path).unwrap()).unwrap().project
    }

    #[test]
    fn new_projects_are_published_before_editing_and_never_replace_an_existing_draft() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Documents").join("FilmCraft Projects");
        let mut first = desktop(&folder);
        let mut second = desktop(&folder);
        assert_eq!(first.execute("projects.list", json!({})).unwrap()["projects"], json!([]));
        assert!(!folder.exists());

        let one = first.execute("projects.new", json!({})).unwrap();
        let two = second.execute("projects.new", json!({})).unwrap();
        assert_ne!(one["path"], two["path"]);
        assert_eq!(saved_project(Path::new(one["path"].as_str().unwrap())).name, one["name"]);
        assert_eq!(saved_project(Path::new(two["path"].as_str().unwrap())).name, two["name"]);
        assert!(!second.is_dirty());

        second.execute("file.closeProject", json!({})).unwrap();
        let listings = second.execute("projects.list", json!({})).unwrap();
        assert_eq!(listings["projects"].as_array().unwrap().len(), 2);
        assert_eq!(listings["recent"], json!([]));
    }

    #[test]
    fn library_lists_nested_files_newest_first_and_keeps_external_recents_separate() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("library");
        let inside = folder.join("Footage").join("New.FCPROJ");
        let older = folder.join("Old.fcproj");
        let outside = temp.path().join("Outside.fcproj");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        for path in [&older, &inside, &outside] {
            std::fs::write(path, b"").unwrap();
        }
        std::fs::File::open(&older).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path(), folder.join("loop")).unwrap();

        let mut session = desktop(&folder);
        session.prefs.general.recent_projects = vec![inside.to_str().unwrap().into(), outside.to_str().unwrap().into()];
        let listing = list(&session);
        assert!(listing.error.is_none());
        assert_eq!(listing.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["New", "Old"]);
        assert_eq!(listing.projects[0].folder, "Footage");
        assert_eq!(listing.recent.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Outside"]);
    }

    #[test]
    fn a_missing_chosen_folder_preserves_the_open_edit_and_can_be_changed() {
        let temp = tempfile::tempdir().unwrap();
        let chosen = temp.path().join("drive");
        let fallback = temp.path().join("default");
        std::fs::create_dir(&chosen).unwrap();
        let mut session = desktop(&fallback);
        session.execute("projects.setFolder", json!({"path": chosen})).unwrap();
        session.execute("file.newBin", json!({"name": "In Progress"})).unwrap();
        let in_progress = session.project.clone();
        std::fs::remove_dir(&chosen).unwrap();

        assert!(session.execute("projects.new", json!({})).is_err(), "automation must refuse to replace an unsaved external document");
        assert!(session.execute("projects.new", json!({"force": true})).is_err(), "a failed creation must keep the document even after a discard decision");
        assert!(std::sync::Arc::ptr_eq(&session.project, &in_progress));
        assert!(session.is_dirty());
        assert!(!chosen.exists());
        assert!(!fallback.exists());
        assert!(list(&session).error.is_some());

        session.execute("projects.setFolder", json!({"path": temp.path()})).unwrap();
        session.execute("projects.new", json!({"force": true})).unwrap();
        assert!(session.path.as_deref().is_some_and(|path| Path::new(path).starts_with(temp.path().canonicalize().unwrap())));
    }

    #[test]
    fn a_stale_window_cannot_overwrite_the_other_windows_save() {
        let temp = tempfile::tempdir().unwrap();
        let mut first = desktop(temp.path());
        let mut second = desktop(temp.path());
        first.execute("projects.new", json!({})).unwrap();
        let path = first.path.clone().unwrap();
        second.execute("file.open", json!({"path": path})).unwrap();
        first.execute("file.newBin", json!({"name": "First Window"})).unwrap();
        let bin = second.execute("file.newBin", json!({"name": "Second Window"})).unwrap();
        let bin = filmcraft_project::BinId(bin["bin"].as_u64().unwrap());
        first.flush_library_project().unwrap();
        let persisted = std::fs::read(&path).unwrap();

        assert!(second.flush_library_project().is_err());
        assert!(second.is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), persisted);
        assert!(second.execute("file.closeProject", json!({})).is_err());
        let copy = temp.path().join("Kept Edits.fcproj");
        second.execute("file.saveAs", json!({"path": copy})).unwrap();
        assert_eq!(saved_project(&copy).root.find_bin(bin).unwrap().name, "Second Window");
        assert!(!second.is_dirty());
    }

    #[cfg(unix)]
    #[test]
    fn autosave_keeps_the_edit_if_the_project_path_becomes_a_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let mut session = desktop(temp.path());
        session.execute("projects.new", json!({})).unwrap();
        let path = session.path.clone().unwrap();
        let moved = temp.path().join("Moved.fcproj");
        std::fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        session.execute("file.newBin", json!({"name": "Pending Edit"})).unwrap();

        assert!(session.flush_library_project().is_err());
        assert!(session.is_dirty());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    #[test]
    fn the_legacy_autosave_worker_keeps_versions_without_replacing_library_files() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("library");
        let mut session = desktop(&library);
        session.start_autosave(crate::autosave::AutosaveConfig::new(temp.path().join("profile"))).unwrap();
        let mut prefs = session.prefs.clone();
        prefs.auto_save.save_current_project = true;
        session.set_prefs(prefs).unwrap();
        session.execute("projects.new", json!({})).unwrap();
        let path = session.path.clone().unwrap();
        let original = std::fs::read(&path).unwrap();
        session.execute("file.newBin", json!({"name": "Pending Edit"})).unwrap();
        let version = session.execute("file.autoSaveNow", json!({})).unwrap();
        assert!(Path::new(version["path"].as_str().unwrap()).is_file());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(session.is_dirty());
        session.shutdown();
    }

    #[test]
    fn list_reports_sequence_resolution_timeline_count_and_folders() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("library");
        let mut session = desktop(&library);
        session.execute("projects.newFolder", json!({"name": "Client Work"})).unwrap();
        session.execute("projects.new", json!({"name": "Promo", "folder": "Client Work"})).unwrap();
        session.execute("file.newSequence", json!({"name": "Main", "width": 3840, "height": 2160})).unwrap();
        session.flush_library_project().unwrap();
        session.execute("file.closeProject", json!({})).unwrap();

        let listing = list(&session);
        assert!(listing.folders.iter().any(|f| f == "Client Work"));
        let entry = listing.projects.iter().find(|p| p.name == "Promo").unwrap();
        assert_eq!(entry.folder, "Client Work");
        assert_eq!((entry.width, entry.height, entry.timelines), (Some(3840), Some(2160), Some(1)));
    }

    #[test]
    fn import_export_and_rename_manage_library_files_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("library");
        let mut session = desktop(&library);
        session.execute("projects.new", json!({"name": "Draft"})).unwrap();
        let old_path = session.path.clone().unwrap();

        // Rename active managed project
        let renamed = session.execute("projects.rename", json!({"name": "Final Cut"})).unwrap();
        let new_path = renamed["path"].as_str().unwrap().to_owned();
        assert_ne!(old_path, new_path);
        assert!(!Path::new(&old_path).exists());
        assert!(Path::new(&new_path).is_file());
        assert_eq!(session.project.name, "Final Cut");
        assert!(!session.is_dirty());

        // Export project to external location
        let exported = temp.path().join("Exported.botproj");
        session.execute("projects.export", json!({"path": new_path, "destination": exported})).unwrap();
        assert!(exported.is_file());

        // Import external project back into library without overwriting
        session.execute("file.closeProject", json!({})).unwrap();
        let imported = session.execute("projects.import", json!({"path": exported})).unwrap();
        let imported_path = imported["path"].as_str().unwrap();
        assert!(Path::new(imported_path).is_file());
        assert_eq!(imported["name"], "Exported");
    }

    #[test]
    fn saving_a_project_with_video_content_captures_a_cached_thumbnail() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("library");
        let mut session = desktop(&library);
        session.start_autosave(crate::autosave::AutosaveConfig::new(temp.path().join("profile"))).unwrap();
        session.execute("projects.new", json!({"name": "With Frame"})).unwrap();
        let path = session.path.clone().unwrap();
        let matte = session.execute("file.newColorMatte", json!({"name": "Purple", "r": 180, "g": 120, "b": 240})).unwrap();
        let matte_id = matte["item"].as_u64().unwrap();
        session.execute("file.newSequence", json!({"name": "Seq", "width": 640, "height": 360})).unwrap();
        session.execute("timeline.place", json!({"item": matte_id, "track": "V1", "at": 0})).unwrap();
        session.flush_library_project().unwrap();

        let listing = list(&session);
        let entry = listing.projects.iter().find(|p| p.path == path).unwrap();
        let thumb = entry.thumbnail.as_deref().expect("thumbnail should be cached after saving visual sequence");
        assert!(Path::new(thumb).is_file());
        session.shutdown();
    }
}
