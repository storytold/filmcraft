//! Safe zones: layouts that show where a player's own interface covers the picture, drawn over
//! the monitors as a framing aid (`crates/ui-egui/src/panels/safe_zones.rs`).
//!
//! One layout is built in; the others are JSON files in `<data folder>/Safe Zones`
//! ([`layout::Layout`]). A file is data only and is not trusted: it is read with limits on its
//! size, its number of shapes and its texts; a link is never followed; a bad file is listed with
//! its reason and never stops the others.
//!
//! Which layout is shown, and in which monitor, is kept in the preferences
//! ([`crate::autosave::SafeZonePrefs`], `guides.safeZone.*`), never in the project.

pub mod layout;
mod text;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always};
use crate::{Result, Session};
pub use layout::{Area, Layout, MAX_FILE_BYTES, Shape, ShapeKind};
use text::is_id;
pub use text::short;

pub const FOLDER: &str = "Safe Zones";
/// Files read from the `Safe Zones` folder; more are left out and the list says so.
pub const MAX_FILES: usize = 100;
/// The id of the built-in layout, and the default choice.
pub const BUILT_IN_ID: &str = "filmcraft.vertical-short";
const BUILT_IN: &str = include_str!("safe_zones/vertical-short.json");
/// The guide a new `Safe Zones` folder starts with.
pub const GUIDE_FILE: &str = "How to write a safe zone file.md";
pub const GUIDE: &str = include_str!("../../../docs/safe-zones.md");
/// The range of `guides.safeZone.strength`, in percent.
pub const STRENGTH: std::ops::RangeInclusive<u32> = 10..=100;

/// One layout, or why its file cannot be used.
struct Entry {
    /// The file name in the `Safe Zones` folder; `None` for a built-in layout.
    file: Option<String>,
    layout: std::result::Result<Arc<Layout>, String>,
}

/// The safe zone layouts: the built-in one and those of the data folder.
pub struct SafeZones {
    dir: Option<PathBuf>,
    entries: Vec<Entry>,
    truncated: bool,
    /// Why the folder as a whole was not read.
    folder_note: Option<String>,
}

impl Default for SafeZones {
    fn default() -> Self {
        SafeZones { dir: None, entries: built_in(), truncated: false, folder_note: None }
    }
}

/// The layout that ships with the app, read once: every session starts with it, and many sessions are made only to
/// take their state.
fn built_in() -> Vec<Entry> {
    static PARSED: std::sync::LazyLock<std::result::Result<Arc<Layout>, String>> = std::sync::LazyLock::new(|| Layout::parse_built_in(BUILT_IN).map(Arc::new));
    vec![Entry { file: None, layout: PARSED.clone() }]
}

impl SafeZones {
    /// Use `data_dir`: read its `Safe Zones` folder. Nothing is written.
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        self.reload();
    }

    /// Make the `Safe Zones` folder of `data_dir` with the guide in it, if there is no such folder
    /// yet. For the start of the app; once the folder exists nothing is written, so a guide the
    /// user deleted stays deleted.
    pub fn seed(data_dir: &Path) {
        let root = data_dir.join(FOLDER);
        if std::fs::symlink_metadata(&root).is_ok() {
            return;
        }
        // `create_new`: a file or link already at the guide's place is left as it is, never written through
        let write_guide = || {
            use std::io::Write;
            std::fs::OpenOptions::new().write(true).create_new(true).open(root.join(GUIDE_FILE))?.write_all(GUIDE.as_bytes())
        };
        if let Err(e) = std::fs::create_dir_all(&root).and_then(|()| write_guide()) {
            log::warn!("{}: {e}", root.display());
        }
    }

    /// The `Safe Zones` folder, when a data folder is in use.
    pub fn folder(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(FOLDER))
    }

    /// Read the folder again.
    pub fn reload(&mut self) {
        let mut entries = built_in();
        let (found, truncated, folder_note) = match self.folder() {
            Some(root) => scan(&root),
            None => (Vec::new(), false, None),
        };
        for (file, layout) in found {
            let layout = layout.and_then(|l| match entries.iter().find(|e| e.layout.as_ref().is_ok_and(|other| other.id == l.id)) {
                Some(Entry { file: Some(first), .. }) => Err(format!("the id `{}` is already used by the file `{}`", l.id, short(first))),
                Some(_) => Err(format!("the id `{}` is already used by a built-in layout", l.id)),
                None => Ok(Arc::new(l)),
            });
            entries.push(Entry { file: Some(file), layout });
        }
        self.entries = entries;
        self.truncated = truncated;
        self.folder_note = folder_note;
    }

    /// The working layouts, in list order: built in first, then the files in name order.
    pub fn layouts(&self) -> impl Iterator<Item = &Arc<Layout>> {
        self.entries.iter().filter_map(|e| e.layout.as_ref().ok())
    }

    /// The working layout with this id.
    pub fn find(&self, id: &str) -> Option<Arc<Layout>> {
        self.layouts().find(|l| l.id == id).cloned()
    }

    /// How many layouts work, and how many files could not be used.
    pub fn counts(&self) -> (usize, usize) {
        let loaded = self.layouts().count();
        (loaded, self.entries.len() - loaded)
    }

    /// What `safeZones.list` answers: every layout, and every refused file with its reason.
    pub fn list(&self) -> Value {
        let layouts: Vec<Value> = self
            .entries
            .iter()
            .map(|e| match &e.layout {
                Ok(l) => {
                    let mut out = l.summary();
                    out["builtIn"] = json!(e.file.is_none());
                    out["file"] = json!(e.file.as_deref().map(short));
                    out["error"] = Value::Null;
                    out
                }
                Err(why) => json!({"file": e.file.as_deref().map(short), "id": null, "builtIn": e.file.is_none(), "error": why}),
            })
            .collect();
        json!({
            "folder": self.folder().map(|f| f.to_string_lossy().into_owned()), "folderNote": self.folder_note,
            "layouts": layouts, "truncated": self.truncated, "limit": MAX_FILES,
        })
    }
}

/// Whether `text` can be the id of a layout (the form only; the layout need not exist).
pub fn is_layout_id(text: &str) -> bool {
    is_id(text)
}

/// Check a value for one of the `guides.safeZone.*` preferences. `leaf` is the last part of `key`.
pub(crate) fn validate_pref(key: &str, leaf: &str, v: &Value) -> std::result::Result<(), String> {
    match leaf {
        "program" | "source" if v.is_boolean() => Ok(()),
        "program" | "source" => Err(format!("`{key}` must be true or false")),
        "layout" if v.as_str().is_some_and(is_id) => Ok(()),
        "layout" => Err(format!("`{key}` must be the id of a safe zone layout (letters, digits, dots, dashes, underscores)")),
        "strength" if v.as_f64().is_some_and(|n| n.fract() == 0.0 && n >= f64::from(*STRENGTH.start()) && n <= f64::from(*STRENGTH.end())) => Ok(()),
        "strength" => Err(format!("`{key}` must be a whole number from {} to {}", STRENGTH.start(), STRENGTH.end())),
        _ => Ok(()),
    }
}

type Found = (String, std::result::Result<Layout, String>);

/// The `*.json` files of `root` in name order, whether some were left out (over [`MAX_FILES`]),
/// and why the folder was not read when it was not.
fn scan(root: &Path) -> (Vec<Found>, bool, Option<String>) {
    // the Safe Zones folder itself must be a real folder: a link could point anywhere
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return (Vec::new(), false, None);
    };
    if meta.file_type().is_symlink() {
        return (Vec::new(), false, Some(format!("The {FOLDER} folder is a link, and links are not followed. No file was read.")));
    }
    if !meta.is_dir() {
        return (Vec::new(), false, Some(format!("{FOLDER} is not a folder. No file was read.")));
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return (Vec::new(), false, Some(format!("The {FOLDER} folder cannot be read ({}).", e.kind()))),
    };
    // the name as shown, and the name as the folder holds it: a name that is not valid UTF-8 is still opened as itself
    let mut names: Vec<(String, std::ffi::OsString)> = entries
        .flatten()
        .map(|e| {
            let file = e.file_name();
            (file.to_string_lossy().into_owned(), file)
        })
        .filter(|(n, _)| !n.starts_with('.') && n.to_lowercase().ends_with(".json"))
        .collect();
    names.sort_by_key(|(n, _)| n.to_lowercase());
    let truncated = names.len() > MAX_FILES;
    names.truncate(MAX_FILES);
    (names.into_iter().map(|(name, file)| (name, read_file(&root.join(file)))).collect(), truncated, None)
}

fn read_file(path: &Path) -> std::result::Result<Layout, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("the file cannot be read ({})", e.kind()))?;
    if meta.file_type().is_symlink() {
        return Err("the file is a link, and links are not followed".into());
    }
    if !meta.is_file() {
        return Err("this is not a plain file".into());
    }
    // opened without blocking and checked again on the handle: a FIFO swapped in after the check
    // above is refused, not waited on
    let bytes = filmcraft_media::reader::read_regular_file_bounded(path, MAX_FILE_BYTES).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidInput => "this is not a plain file".to_string(),
        std::io::ErrorKind::InvalidData => format!("the file is larger than {} KB", MAX_FILE_BYTES / 1024),
        kind => format!("the file cannot be read ({kind})"),
    })?;
    Layout::parse(&bytes)
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(s.safe_zones.list())
}

fn reload(s: &mut Session, _: &Value) -> Result<Value> {
    s.safe_zones.reload();
    Ok(s.safe_zones.list())
}

fn spec(id: &'static str, label: &'static str, run: fn(&mut Session, &Value) -> Result<Value>) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params: "{}", enabled: always, run, journal: false, named: NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![spec("safeZones.list", "List Safe Zone Layouts", list), spec("safeZones.reload", "Reload Safe Zone Files", reload)]
}
