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
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub folder: String,
    pub modified: Option<std::time::SystemTime>,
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
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("fcproj"))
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

fn entry(path: &Path, folder: &Path, metadata: Option<std::fs::Metadata>) -> Option<Entry> {
    Some(Entry {
        path: path.to_str()?.to_owned(),
        name: path.file_stem()?.to_string_lossy().into_owned(),
        folder: folder.to_string_lossy().into_owned(),
        modified: metadata.and_then(|m| m.modified().ok()).filter(|time| *time >= std::time::UNIX_EPOCH),
    })
}

fn read_folder(path: &Path) -> std::io::Result<std::fs::ReadDir> {
    if !std::fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotADirectory, "the Projects folder must be a directory"));
    }
    std::fs::read_dir(path)
}

fn scan(root: &Path, projects: &mut Vec<Entry>) -> std::io::Result<()> {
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
                Ok(kind) if kind.is_dir() => dirs.push(path),
                Ok(kind) if kind.is_file() && is_project(&path) => {
                    if let Some(row) = entry(&path, dir.strip_prefix(root).unwrap_or(&dir), item.metadata().ok()) {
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
    first_error.map_or(Ok(()), Err)
}

pub(crate) fn list(session: &Session) -> Listing {
    let configured = session.prefs.general.project_library_folder.as_deref();
    let root = session.project_library.folder(configured);
    let mut listing = Listing { folder: root.map(|p| p.to_string_lossy().into_owned()), ..Listing::default() };
    if let Some(root) = root {
        if let Err(error) = scan(root, &mut listing.projects)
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
        if let Some(row) = entry(path, path.parent().unwrap_or_else(|| Path::new("")), path.metadata().ok()) {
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

pub(crate) fn create(session: &mut Session, title: &str) -> Result<Value> {
    // A UI caller may provide its translation; do not allow path components in a base name.
    let title = title.trim();
    if title.len() > 180 || filmcraft_format::autosave::file_stem(title) != title {
        return Err(EngineError::Other("The project name must be a valid file name.".into()));
    }
    let configured = session.prefs.general.project_library_folder.as_deref();
    let folder = session.project_library.folder(configured).ok_or_else(|| EngineError::Other("Choose a Projects folder first.".into()))?;
    if configured.is_none() {
        std::fs::create_dir_all(folder).map_err(|error| file_error(folder, error))?;
    }
    read_folder(folder).map_err(|error| file_error(folder, error))?;
    let mut filename_number = 1_u64;
    loop {
        let name = if filename_number == 1 { title.to_owned() } else { format!("{title} {filename_number}") };
        let path = folder.join(format!("{name}.fcproj"));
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
}
