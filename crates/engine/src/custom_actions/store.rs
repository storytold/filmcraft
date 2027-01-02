//! The `Custom Actions` folder in the data folder. Links are not followed: an action file cannot
//! point out of the folder.

use std::ffi::OsString;
use std::io::{ErrorKind, Read};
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
    /// Why the root was not read, or not in full, when that is more than it not being there.
    pub error: Option<String>,
}

/// The action folders of `root`. A root that is not there is an empty list, with no reason.
pub fn scan(root: &Path) -> Scan {
    let unread = |why: String| Scan { error: Some(why), ..Scan::default() };
    let cannot = |e: std::io::Error| format!("the {FOLDER} folder cannot be read ({})", e.kind());
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Scan::default(),
        Err(e) => return unread(cannot(e)),
        Ok(m) if m.file_type().is_symlink() => return unread(format!("the {FOLDER} folder is a link, and links are not followed: make it a real folder")),
        Ok(m) if !m.is_dir() => return unread(format!("{FOLDER} is not a folder")),
        Ok(_) => {}
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return unread(cannot(e)),
    };
    let mut error = None;
    let mut dirs = Vec::new();
    for entry in entries {
        match entry.and_then(|e| Ok((e.file_type()?, e.file_name()))) {
            Ok((t, name)) if t.is_dir() || t.is_symlink() => dirs.push(name),
            Ok(_) => {}
            Err(e) => error = Some(cannot(e)),
        }
    }
    let mut names = in_name_order(dirs);
    let truncated = names.len() > MAX_FOLDERS;
    names.truncate(MAX_FOLDERS);
    Scan { found: names.into_iter().map(|(folder, name)| Found { file: read_file(&root.join(name)), folder }).collect(), truncated, error }
}

/// The folders to read, hidden ones left out, in name order: the name to show, which loses bytes
/// that are no text, beside the name to open.
fn in_name_order(names: Vec<OsString>) -> Vec<(String, OsString)> {
    let mut out: Vec<(String, OsString)> =
        names.into_iter().map(|n| (n.to_string_lossy().into_owned(), n)).filter(|(shown, _)| !shown.starts_with('.')).collect();
    out.sort_by_key(|(shown, _)| shown.to_lowercase());
    out
}

fn read_file(dir: &Path) -> Result<ActionFile, String> {
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("this folder is a link, and links are not followed".into());
    }
    let path = dir.join(FILE_NAME);
    let unreadable = |e: std::io::Error| format!("{FILE_NAME} cannot be read ({})", e.kind());
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|e| if e.kind() == ErrorKind::NotFound { format!("there is no {FILE_NAME} in this folder") } else { unreadable(e) })?;
    if meta.file_type().is_symlink() || has_other_names(&meta) {
        return Err(format!("{FILE_NAME} is a link, and links are not followed"));
    }
    if !meta.is_file() {
        return Err(format!("{FILE_NAME} is not a file"));
    }
    // read one byte past the limit: a file that grew since it was measured is still refused
    let mut bytes = Vec::new();
    std::fs::File::open(&path).and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)).map_err(unreadable)?;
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

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    /// Not every file system takes such a name (macOS refuses it), so the names are given directly.
    #[test]
    fn a_folder_is_opened_by_its_own_name_not_by_the_shown_one() {
        let own = OsString::from_vec(vec![b'a', 0xFF]);
        let found = in_name_order(vec![own.clone()]);
        assert_eq!(found, [("a\u{FFFD}".to_string(), own)]);
    }
}
