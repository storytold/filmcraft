//! The `Custom Actions` folder in the data folder. Links are not followed: an action file cannot
//! point out of the folder.

use std::io::Read;
use std::path::Path;

use super::file::{ActionFile, MAX_FILE_BYTES};

pub const FOLDER: &str = "Custom Actions";
pub const FILE_NAME: &str = "action.json";
/// Folders read from the `Custom Actions` folder; more are left out and the list says so.
pub const MAX_FOLDERS: usize = 200;

/// One folder of the `Custom Actions` folder: its action file, or why it cannot be loaded.
pub struct Found {
    pub folder: String,
    pub file: Result<ActionFile, String>,
}

/// What [`scan`] found.
#[derive(Default)]
pub struct Scan {
    /// The folders of the root in name order.
    pub found: Vec<Found>,
    /// Some were left out (over [`MAX_FOLDERS`]).
    pub truncated: bool,
    /// Why the root itself was not read, when it is there and was not.
    pub error: Option<String>,
}

/// The action folders of `root`. A root that is not there is an empty list, with no reason.
pub fn scan(root: &Path) -> Scan {
    let unread = |why: String| Scan { error: Some(why), ..Scan::default() };
    match std::fs::symlink_metadata(root) {
        Err(_) => return Scan::default(),
        Ok(m) if m.file_type().is_symlink() => return unread(format!("the {FOLDER} folder is a link, and links are not followed: make it a real folder")),
        Ok(m) if !m.is_dir() => return unread(format!("{FOLDER} is not a folder")),
        Ok(_) => {}
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return unread(format!("the {FOLDER} folder cannot be read ({})", e.kind())),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    let truncated = names.len() > MAX_FOLDERS;
    names.truncate(MAX_FOLDERS);
    Scan { found: names.into_iter().map(|folder| Found { file: read_file(&root.join(&folder)), folder }).collect(), truncated, error: None }
}

fn read_file(dir: &Path) -> Result<ActionFile, String> {
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("this folder is a link, and links are not followed".into());
    }
    let path = dir.join(FILE_NAME);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Err(format!("there is no {FILE_NAME} in this folder"));
    };
    if meta.file_type().is_symlink() || has_other_names(&meta) {
        return Err(format!("{FILE_NAME} is a link, and links are not followed"));
    }
    if !meta.is_file() {
        return Err(format!("{FILE_NAME} is not a file"));
    }
    // read one byte past the limit: a file that grew since it was measured is still refused
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{FILE_NAME} cannot be read ({})", e.kind()))?;
    ActionFile::parse(&bytes)
}

/// A file with more than one name (a hard link) may also live outside the folder, so it counts as a
/// link. Where the count of names cannot be read (not unix), only symbolic links are found.
fn has_other_names(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}
