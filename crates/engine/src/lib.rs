//! The FilmCraft engine façade.
//!
//! Every user-visible action is a command with a stable id (`sequence.addEdit`,
//! `timeline.trim`, `markers.markIn`…) and JSON parameters, dispatched through
//! [`Session::execute`]. The egui UI, the CLI, the control channel and the MCP server all use this
//! one entry point; that is what makes the UI swappable and the whole app agent-drivable.
//!
//! The project is an `Arc<Project>` edited copy-on-write; undo keeps whole-project snapshots (cheap
//! thanks to structural sharing of untouched items).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod aaf_omf;
pub mod autosave;
pub mod captions;
pub mod clip_ops;
pub mod color;
pub mod commands;
pub mod demo;
pub mod doc_path;
pub mod dolby_vision;
pub mod essential_sound;
pub mod export_tools;
#[cfg(not(target_arch = "wasm32"))]
mod folder_edit;
#[cfg(not(target_arch = "wasm32"))]
mod folder_recovery;
pub mod graphic_templates;
pub mod graphics;
pub mod interchange;
pub mod keyboard;
mod keyframe_move;
pub mod marker_color_commands;
mod marker_edit;
mod marker_export;
mod marker_find;
pub mod masks;
pub mod media_browser;
pub mod media_pool;

use media_pool::OfflineChange;
#[cfg(not(target_arch = "wasm32"))]
mod media_queue;
pub mod media_watch;
pub mod mixer;
pub mod multicam;
pub mod narration;
mod palette;
pub mod panels;
pub mod paste_media;
pub mod perf;
pub mod presets;
pub mod previews;
pub mod prfpset;
mod project_import;
pub mod project_manager;
pub mod project_panel;
pub mod project_tools;
pub mod proxies;
pub mod raw_settings;
pub mod recent_projects;
pub mod relink;
pub mod remix;
pub mod rolls;
pub mod scene_detect;
pub mod scopes;
pub mod script_commands;
pub mod sequence_extras;
pub mod sequence_tools;
pub mod settings;
pub mod shortcut_presets;
pub mod shortcuts;
pub mod slip;
pub mod source_monitor;
pub mod speech_models;
pub mod stabilizer;
pub mod still_migration;
pub mod sync;
pub mod transcript;
pub mod transcript_cache;
pub mod transcript_export;
pub mod transcript_long;
pub mod transcript_search;
pub mod trim;
pub mod voiceover;

use std::sync::Arc;

use filmcraft_edit::EditCtx;
use filmcraft_project::{ClipId, ItemId, Project, Sequence, Track, TrackId, TrackItem, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use commands::{CommandSpec, command_specs, find as find_command};
pub use filmcraft_export as export;
pub use filmcraft_project as project;
pub use filmcraft_render as render;
pub use filmcraft_time as time;
pub use media_pool::MediaPool;

/// The OS temp folder; `/tmp` on wasm32, where `std::env::temp_dir()` panics ("no filesystem on
/// this platform"). Use this instead of `std::env::temp_dir()` in any code the web build runs.
pub fn temp_dir() -> std::path::PathBuf {
    if cfg!(target_arch = "wasm32") { std::path::PathBuf::from("/tmp") } else { std::env::temp_dir() }
}

/// A folder under [`temp_dir`] that only this user can enter, created fresh the first time it is asked
/// for and the same for the rest of the process (a new one if the cached folder was removed). Use it, not a fixed name in the shared temp folder:
/// another local user can pre-create that name and plant links in it. An error when no folder could
/// be created (a missing `TMPDIR`): callers must not fall back to creating the path themselves, which
/// would make it with the default mode. On wasm32 the virtual filesystem has no owner, so the path is
/// returned as is.
pub fn private_temp_dir() -> std::io::Result<std::path::PathBuf> {
    use std::hash::{BuildHasher, Hasher};
    // The folder and, on unix, the (device, inode) it was created with.
    static DIR: std::sync::Mutex<Option<(std::path::PathBuf, Option<(u64, u64)>)>> = std::sync::Mutex::new(None);
    // Where a folder's identity cannot be read (non-unix) this is `None`, and the check below is only "still a real folder".
    fn identity(p: &std::path::Path) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
        }
        #[cfg(not(unix))]
        {
            let _ = p;
            None
        }
    }
    let mut cached = DIR.lock().unwrap_or_else(|e| e.into_inner());
    // A folder removed or swapped since (a temp cleaner, then another user's folder or link at the
    // same name) is replaced by a new private one, not recreated by a caller with the default mode.
    // shortcut: this is a check at reuse; a swap between the check and the write needs directory-handle I/O.
    if let Some((d, _)) =
        cached.as_ref().filter(|(d, id)| cfg!(target_arch = "wasm32") || (std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir()) && identity(d) == *id))
    {
        return Ok(d.clone());
    }
    let mut last = None;
    for _ in 0..16 {
        let nonce = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let path = temp_dir().join(format!("FilmCraft-{nonce:016x}"));
        if cfg!(target_arch = "wasm32") {
            *cached = Some((path.clone(), None));
            return Ok(path);
        }
        // Owner-only on Unix. Elsewhere there's no mode to set, and a `mut` would be unused.
        #[cfg(unix)]
        let dir = {
            let mut dir = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
            dir
        };
        #[cfg(not(unix))]
        let dir = std::fs::DirBuilder::new();
        // `create` fails when the name exists, so a folder someone else made is never accepted
        match dir.create(&path) {
            Ok(()) => {
                *cached = Some((path.clone(), identity(&path)));
                return Ok(path);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no private temp folder")))
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("no active sequence")]
    NoSequence,
    #[error("edit failed: {0}")]
    Edit(#[from] filmcraft_edit::EditError),
    #[error("media: {0}")]
    Media(#[from] filmcraft_media::MediaError),
    /// A project with unsaved changes would be closed, or would be replaced and they cannot be kept (a copy
    /// could not be written, or there is nowhere to write one): the caller may pass `force: true` to discard them (#3621).
    #[error("{0}")]
    UnsavedChanges(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Host services (file access, clipboard…) injected by the frontend.
pub trait Services: Send + Sync {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>>;
    /// Read a whole file, refusing one over `max` bytes. Hosts that can read natively override
    /// this so an oversize file is refused before its bytes fill memory.
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        let bytes = self.read_file(path)?;
        if bytes.len() as u64 > max {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{path}: {} bytes is over the {max} byte limit", bytes.len())));
        }
        Ok(bytes)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()>;
    /// A token issued when a queued export starts. A delayed export must not replace a file
    /// written by a later export or by another writer after this token. Hosts that return `None`
    /// run non-exclusive still and GIF exports inline, so those are never published late.
    fn export_write_token(&self) -> Option<u64> {
        None
    }
    /// Publish one output file of an export that started with `token`. Hosts with durable deferred
    /// writes reject with `AlreadyExists` when a newer write replaced the destination.
    /// A host that issues tokens must implement this; the default publishes nothing.
    fn write_export_file(&self, _path: &str, _data: &[u8], _token: u64) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "guarded export publication is unavailable on this host"))
    }
    /// [`Services::write_file`] with the contents written by `fill` as they are made, for files
    /// too large to build in memory first. The default collects them and calls `write_file`
    /// (hosts without a filesystem keep the file in memory anyway); `fill` failing writes nothing.
    fn write_file_with(&self, path: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<()> {
        let mut data = Vec::new();
        fill(&mut data)?;
        self.write_file(path, &data)
    }
    /// Publish a complete new file only when the final path is unoccupied. Publication must
    /// reject a concurrent collision; a prior existence check alone is insufficient.
    /// Return `ErrorKind::AlreadyExists` for an occupied final path so the importer can retry
    /// with a numbered name; return other errors without publishing a partial file.
    /// Hosts without this operation fail closed.
    fn write_file_new(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "exclusive file creation is unavailable on this host"))
    }
    /// Reserve a new sidecar for a queued export. Download hosts can hold its bytes until the
    /// media succeeds. Native filesystems create it exclusively now.
    fn stage_export_sidecar(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.write_file_new(path, data)
    }
    /// Offer a staged sidecar for download after the media succeeds. Returns an error when the
    /// reservation is missing or the path was replaced before publication.
    fn publish_export_sidecar(&self, _path: &str) -> std::io::Result<()> {
        Ok(())
    }
    /// Check before publishing an exclusive export's media that its staged sidecar reservation is
    /// still intact, so a replaced sidecar is reported before any media is delivered. Hosts that
    /// have no deferred sidecar return `Ok`.
    fn verify_export_sidecar(&self, _path: &str) -> std::io::Result<()> {
        Ok(())
    }
    /// Create a whole set of new files exclusively: either every path is created and handed to
    /// the host, or none. Hosts that can't guarantee this fail with `Unsupported`.
    fn write_files_new_exclusive(&self, _files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "exclusive multi-file publication is unavailable on this host"))
    }
    /// Atomically move host-staged export files `(staging key, final path)` into their final paths:
    /// either every path is published or none. Hosts that can't guarantee this fail with
    /// `Unsupported` without consuming any staged entry.
    fn write_export_stages_new_exclusive(&self, _files: &[(String, String)]) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "exclusive staged multi-file publication is unavailable on this host"))
    }
    /// Whether the host can publish a whole exclusive export set atomically in `dir` (bytes or
    /// host-staged entries). In-memory hosts that only implement `write_file_new` must leave this
    /// `false`, so the exporter uses bounded per-file publication instead of the atomic limit.
    fn supports_atomic_export_batches(&self, _dir: &str) -> bool {
        false
    }
    /// Write a temporary export staging file without publishing it (a host-backed staging area).
    fn write_export_stage(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.write_file(path, data)
    }
    /// Read back a temporary export staging file.
    fn read_export_stage(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.read_file(path)
    }
    /// Remove a temporary export staging file.
    fn remove_export_stage(&self, path: &str) -> std::io::Result<()> {
        self.remove_file(path)
    }
    /// Whether [`Services::write_file_new`] can create files in the folder `dir`.
    fn exclusive_writes(&self, _dir: &str) -> bool {
        false
    }
    /// Delete a file this session created. Hosts without this operation leave it in place.
    fn remove_file(&self, _path: &str) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "file removal is unavailable on this host"))
    }
    /// [`Services::write_file_new`] into a folder that is there already: a missing one is an error, and is never made.
    /// The default is for hosts that have no folders.
    fn write_file_new_in_folder(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.write_file_new(path, data)
    }
    /// Size of a file in bytes (an error when it is missing). Hosts should override this: the
    /// default reads the whole file.
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.read_file(path).map(|b| b.len() as u64)
    }
    /// A file's size and modification time, from a look that reads none of its content (an error
    /// when it is missing). `None` where the host keeps no modification times: in the browser a
    /// file only says it is there, so a look at it can never show it unchanged. The default looks
    /// at the file system's own record of the file natively.
    fn file_stamp(&self, path: &str) -> std::io::Result<Option<filmcraft_project::FileStamp>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let meta = std::fs::metadata(path)?;
            Ok(meta.modified().ok().map(|t| filmcraft_project::FileStamp::new(meta.len(), t)))
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.file_size(path).map(|_| None)
        }
    }
    /// A stable token for the file registration at `path`, without reading its content (the
    /// browser Blob id). `None` where the host has no such token.
    fn file_token(&self, _path: &str) -> std::io::Result<Option<String>> {
        Ok(None)
    }
    /// Settle a provisional relink file registration after its action: keep it when `linked`,
    /// release it otherwise. Hosts without provisional registrations need no action.
    fn settle_relink_file(&self, _path: &str, _linked: bool) {}
    /// Up to `len` bytes of a file starting at `offset` (fewer at the end of the file).
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let b = self.read_file(path)?;
        let a = (offset as usize).min(b.len());
        Ok(b[a..(a + len).min(b.len())].to_vec())
    }
    /// A random-access reader for a media file, so containers are opened without reading the
    /// whole file (web: `Blob` range reads). `None`: the host has none; media are read whole.
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        None
    }
    /// File names in a directory (image sequence detection). `None`: the host cannot list
    /// directories; sequences are then found by probing consecutive frame numbers.
    fn list_dir(&self, _dir: &str) -> Option<std::io::Result<Vec<String>>> {
        None
    }
    /// A loader the media pool keeps for reading files later (image sequence frames on demand).
    /// `None`: the frames are read when the sequence is opened.
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        None
    }
    /// Exports are encoded in memory and handed to [`Services::write_file`] (hosts without a
    /// filesystem, e.g. the web: the file is then offered as a download). Otherwise they stream
    /// to the output path.
    fn export_in_memory(&self) -> bool {
        false
    }
    /// Whether the host provides private, readable and removable temporary export staging through
    /// [`Services::write_export_stage`], [`Services::read_export_stage`] and
    /// [`Services::remove_export_stage`]. Hosts that do not opt in use job-owned temporary files.
    fn export_staging(&self) -> bool {
        false
    }
    /// The kind, size and date of one file (the Home page's recent projects). `None`: the host
    /// cannot tell without reading the file, so the details stay unknown.
    fn file_entry(&self, _path: &str) -> Option<std::io::Result<media_browser::DirEntry>> {
        None
    }
    /// Entries of a directory with their kind, size and date (the Media Browser). The default
    /// derives them from [`Services::list_dir`] (every name a file).
    fn list_entries(&self, dir: &str) -> Option<std::io::Result<Vec<media_browser::DirEntry>>> {
        self.list_dir(dir).map(|r| r.map(|names| names.into_iter().map(|name| media_browser::DirEntry { name, ..Default::default() }).collect()))
    }
    /// Drives and network locations (Media Browser ▸ Local Drives / Network).
    fn volumes(&self) -> Vec<media_browser::Volume> {
        Vec::new()
    }
    /// The user's home directory (where the Media Browser starts).
    fn home_dir(&self) -> Option<String> {
        None
    }
    /// The user's Documents folder, wherever the system has it.
    fn documents_dir(&self) -> Option<String> {
        None
    }
}

/// Native filesystem services.
pub struct FsServices;
impl Services for FsServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        filmcraft_media::reader::read_regular_file(std::path::Path::new(path))
    }
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        filmcraft_media::reader::read_regular_file_bounded(std::path::Path::new(path), max)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        // Atomic + durable: temp file in the same directory, fsync, rename, fsync the directory.
        filmcraft_format::atomic_write(std::path::Path::new(path), data)
    }
    fn write_file_with(&self, path: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<()> {
        // Streamed into the same atomic temp file, so a failure leaves the old file in place.
        filmcraft_format::atomic_write_with(std::path::Path::new(path), |file| {
            let mut out = std::io::BufWriter::new(file);
            fill(&mut out)?;
            std::io::Write::flush(&mut out)
        })
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        let path = std::path::Path::new(path);
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(dir).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                std::io::Error::new(std::io::ErrorKind::NotADirectory, format!("{} is not a directory: {error}", dir.display()))
            } else {
                error
            }
        })?;
        publish_new(path, data)
    }
    fn write_file_new_in_folder(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        publish_new(std::path::Path::new(path), data)
    }
    fn exclusive_writes(&self, _dir: &str) -> bool {
        true
    }
    fn remove_file(&self, path: &str) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        let m = std::fs::metadata(path)?;
        if m.is_file() { Ok(m.len()) } else { Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("{path} is not a file"))) }
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        let dir = if dir.is_empty() { "." } else { dir };
        Some(std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()))
    }
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        Some(std::sync::Arc::new(|p: &str| filmcraft_media::reader::read_regular_file(std::path::Path::new(p))))
    }
    /// Media are read in place from the open file: a clip costs its index, not its size.
    #[cfg(any(unix, windows))]
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        Some(filmcraft_media::reader::FileReader::open(std::path::Path::new(path)).map(|r| std::sync::Arc::new(r) as filmcraft_media::SharedReader))
    }
    fn list_entries(&self, dir: &str) -> Option<std::io::Result<Vec<media_browser::DirEntry>>> {
        Some(media_browser::std_list_entries(dir))
    }
    fn file_entry(&self, path: &str) -> Option<std::io::Result<media_browser::DirEntry>> {
        Some(media_browser::std_file_entry(path))
    }
    fn volumes(&self) -> Vec<media_browser::Volume> {
        media_browser::std_volumes()
    }
    fn home_dir(&self) -> Option<String> {
        media_browser::std_home_dir()
    }
    fn documents_dir(&self) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        return dirs::document_dir().map(|dir| dir.to_string_lossy().into_owned());
        #[cfg(target_arch = "wasm32")]
        None
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut out = Vec::with_capacity(len);
        f.take(len as u64).read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Write the new file `path`, in a folder that is there.
fn publish_new(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => filmcraft_format::atomic_write_new(path, data),
        Err(e) => Err(e),
    }
}

/// A point in the undo history (its top step), from [`Session::undo_mark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndoMark(Option<usize>);

/// The exact live snapshot paired with a display-only edit, without retaining the project.
#[derive(Clone, Debug)]
pub struct DisplayPeer(std::sync::Weak<Project>);

impl PartialEq for DisplayPeer {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// Label, project snapshot, originating command, and the matching other snapshot for a display-only step.
pub type HistoryStep = (String, Arc<Project>, Option<String>, Option<DisplayPeer>);

/// What [`Session::roll_back`] returns to.
struct Checkpoint {
    project: Arc<Project>,
    state: EditorState,
    undo: usize,
    redo: Vec<HistoryStep>,
}

/// Undo history of whole-project snapshots. Each step is its label, the project before (undo) or
/// after (redo) it, and the id of the command that made it (None for an edit made outside
/// [`Session::execute`]); the History panel draws that command's icon.
#[derive(Clone, Default)]
pub struct History {
    pub undo: Vec<HistoryStep>,
    pub redo: Vec<HistoryStep>,
    /// Labels of all applied states, oldest first (History panel).
    pub limit: usize,
    /// Key of the last [`Session::edit_merged`] step: a continuous gesture (a fader drag) with the
    /// same key folds into that one undo step.
    pub merge_key: Option<String>,
    /// Set while [`Session::one_undo_step`] runs: how many undo steps there were before it. The
    /// first edit after them adds a step, and every later one folds into it.
    one_step_from: Option<usize>,
}

impl History {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// The History panel's Delete Redoable Actions: removes every step that Redo would bring
    /// back. The project and the undo steps stay as they are. Returns how many steps were removed.
    pub fn delete_redoable(&mut self) -> usize {
        let n = self.redo.len();
        self.redo.clear();
        n
    }
    /// The History panel's Clear History: removes every undo and redo step. The project stays as
    /// it is. Returns how many steps were removed.
    pub fn clear(&mut self) -> usize {
        let n = self.undo.len() + self.redo.len();
        self.undo.clear();
        self.redo.clear();
        self.merge_key = None;
        n
    }
}

/// Source patching / track targeting (the track header "V1/A1" source buttons + target toggles).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Targeting {
    /// Timeline tracks targeted for navigation / paste / match frame.
    pub targeted: Vec<TrackId>,
    /// Destination track for the source's video (source patch), None = unpatched.
    pub video_dest: Option<TrackId>,
    pub audio_dest: Option<TrackId>,
}

/// A gap on one track of the active sequence (see [`EditorState::gap_selection`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapSelection {
    pub track: TrackId,
    pub range: TimeRange,
}

/// An effect of a clip (`effects.select`): its id and which of the clip's effects with that id it
/// is (0 = the first). Not its index, which applying an effect shifts (standard effects go first).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectSel {
    pub clip: ClipId,
    pub effect: String,
    pub instance: usize,
}

impl EffectSel {
    /// The selection of `effects[index]` of `clip`.
    pub fn of(clip: ClipId, effects: &[filmcraft_project::EffectInstance], index: usize) -> Option<Self> {
        let id = &effects.get(index)?.effect;
        let instance = effects.iter().take(index).filter(|e| &e.effect == id).count();
        Some(Self { clip, effect: id.clone(), instance })
    }

    /// Where the selected effect is in the clip's `effects`.
    pub fn index(&self, effects: &[filmcraft_project::EffectInstance]) -> Option<usize> {
        effects.iter().enumerate().filter(|(_, e)| e.effect == self.effect).nth(self.instance).map(|(i, _)| i)
    }
}

/// Editing state that commands depend on (not project data, but headless-relevant).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditorState {
    pub active_sequence: Option<ItemId>,
    /// Playhead per sequence.
    pub playheads: std::collections::BTreeMap<ItemId, Tick>,
    /// Item loaded in the Source monitor and its playhead (media time).
    pub source_item: Option<ItemId>,
    pub source_playhead: Tick,
    /// Clips opened in the Source monitor, most recent first: the Source panel's list of recent
    /// clips (#313). Kept up to date after every command; items gone from the project drop out.
    #[serde(default)]
    pub source_history: Vec<ItemId>,
    /// Selected timeline items.
    pub selection: Vec<ClipId>,
    /// Selected project panel items.
    pub project_selection: Vec<ItemId>,
    pub targeting: std::collections::BTreeMap<ItemId, Targeting>,
    pub snapping: bool,
    pub linked_selection: bool,
    /// The Timeline's "Insert and overwrite sequences as nests or individual clips" toggle, turned
    /// off: a sequence edits in as its clips instead of one nested clip.
    #[serde(default)]
    pub sequences_as_clips: bool,
    /// Lined Script tab identities, independent of document edits.
    #[serde(default)]
    pub script_tabs: filmcraft_project::ScriptTabsView,
    /// Open sequences (timeline tabs), in tab order.
    pub open_sequences: Vec<ItemId>,
    /// How each sequence is shown in the Timeline panel (zoom, scroll, track heights): every
    /// sequence keeps its own. The frontend writes the active sequence's view here as it changes
    /// and takes a sequence's view from here when it becomes the active one.
    #[serde(default)]
    pub timeline_views: std::collections::BTreeMap<ItemId, filmcraft_project::SequenceView>,
    /// Timeline clipboard (serialized track items with their relative track index).
    #[serde(skip)]
    pub clipboard: Vec<(TrackKind, usize, filmcraft_project::TrackItem)>,
    /// Goes up with every copy or cut that replaces the clipboard, so a window can tell that one came while it was open.
    #[serde(skip)]
    pub clipboard_copies: u64,
    /// The Paste Attributes parameters kept for the clips on the clipboard ("Don't show until next copy"): the next
    /// pastes use them without asking. Copying or cutting forgets them.
    #[serde(skip)]
    pub attribute_choice: Option<serde_json::Value>,
    pub default_video_transition: String,
    pub default_audio_transition: String,
    /// Selected edit points (trim mode).
    #[serde(default)]
    pub edit_points: Vec<trim::EditPoint>,
    /// Trim Monitor Out/In shift counters for the selected edit point.
    #[serde(default)]
    pub trim_shift: trim::TrimShift,
    /// Selected captions (caption tracks / Captions panel).
    #[serde(default)]
    pub caption_selection: Vec<ClipId>,
    /// Selected transitions (clicked in the Timeline): Effect Controls shows one, Delete removes
    /// them. Selecting clips clears it and selecting transitions clears the clip selection.
    #[serde(default)]
    pub transition_selection: Vec<filmcraft_project::TransitionId>,
    /// The selected gap (#648, #668): empty time on one track, clicked in the Timeline, from the
    /// end of a clip (or the sequence start) up to the next clip. Delete, Backspace and Ripple
    /// Delete close it. Selecting clips, transitions or edit points clears it, and so does an edit
    /// that changes the gap.
    #[serde(default)]
    pub gap_selection: Option<GapSelection>,
    /// Selected layers (indices among the graphic layers, 0 = back) of the selected graphic clip.
    #[serde(default)]
    pub graphic_layers: Vec<usize>,
    /// The mask being edited on the Program monitor (Effect Controls selection).
    #[serde(default)]
    pub selected_mask: Option<masks::MaskSel>,
    /// The effect selected in Effect Controls (its header or one of its properties): Motion and
    /// Transform show their handles on the Program monitor. Selecting a mask clears it, and
    /// selecting an effect clears the mask selection.
    #[serde(default)]
    pub selected_effect: Option<EffectSel>,
    /// Multi-Camera Audio Follows Video: switching a multi-camera clip's angle switches its linked
    /// audio clips too.
    #[serde(default)]
    pub multicam_audio_follows_video: bool,
    /// Multi-Camera view settings: grid layout and page, selection order, preview monitor,
    /// playback quality, transmit.
    #[serde(default)]
    pub multicam_view: multicam::MulticamView,
    /// Audio Clip Mixer automation mode per audio track (track id → mode; missing = Read):
    /// Latch / Touch / Write record the clip Volume and Panner moves as clip keyframes.
    #[serde(default)]
    pub clip_mixer_modes: std::collections::BTreeMap<u64, filmcraft_project::AutomationMode>,
    /// Sequence ▸ Selection Follows Playhead: moving the playhead selects the clips under it on
    /// targeted tracks.
    #[serde(default)]
    pub selection_follows_playhead: bool,
    /// Sequence ▸ Show Through Edits: the timeline marks cuts between continuous pieces of a clip.
    #[serde(default)]
    pub show_through_edits: bool,
    /// Timeline Display Settings ▸ Show Duplicate Frame Markers: a stripe along the bottom of a
    /// clip under the media frames another clip also shows.
    #[serde(default)]
    pub show_duplicate_frame_markers: bool,
    /// Markers ▸ Ripple Sequence Markers: ripple edits move (and delete) sequence markers too.
    #[serde(default)]
    pub ripple_sequence_markers: bool,
    /// Markers ▸ Copy Paste Includes Sequence Markers.
    #[serde(default)]
    pub copy_paste_sequence_markers: bool,
    /// Marker colours hidden in the Markers panel (Show All Marker Colors clears this).
    #[serde(default)]
    pub hidden_marker_colors: Vec<filmcraft_project::Label>,
    #[serde(default)]
    pub hidden_custom_marker_colors: Vec<filmcraft_project::HexColor>,
    /// Sequence markers copied with the clipboard clips (start relative to the copied range).
    #[serde(skip)]
    pub clipboard_markers: Vec<filmcraft_project::Marker>,
    /// Transitions copied with the clipboard clips (#3450): those whose every clip is copied, with
    /// their track kind and relative track index (start relative to the copied range, `from`/`to`
    /// still the copied clips' original ids).
    #[serde(skip)]
    pub clipboard_transitions: Vec<(TrackKind, usize, filmcraft_project::Transition)>,
    /// Captions copied from the Timeline, with their caption track's index (starts relative to the
    /// copied range). Copying clips empties it and copying captions empties `clipboard`, so Paste
    /// places whichever was copied last.
    #[serde(skip)]
    pub caption_clipboard: Vec<(usize, filmcraft_project::Caption)>,
    /// The last Edit ▸ Find… (Find Next continues it).
    #[serde(default)]
    pub find: Option<project_tools::FindState>,
}

/// Events for frontends (drained each frame).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Event {
    ProjectChanged {
        revision: u64,
    },
    Toast {
        message: String,
        error: bool,
    },
    OpenSequence(ItemId),
    OpenSource(ItemId),
    /// Show the source monitor while retaining the panel that requested the cue.
    CueSource(ItemId),
    /// Show this item in the Project panel (Reveal in Project).
    RevealInProject(ItemId),
}

/// The paths of a deferred `file.import` batch that already completed, so a retry with the same
/// `importId` returns their result without importing them again. Bound to the original ordered
/// paths and effective import options: a changed request needs a new `importId`.
pub(crate) struct ImportProgress {
    pub(crate) epoch: u64,
    pub(crate) bin: Option<u64>,
    pub(crate) request: crate::commands::ImportRequest,
    pub(crate) timeline_changed: bool,
    pub(crate) completed: std::collections::HashMap<(String, usize), Value>,
    pub(crate) post_errors: Vec<String>,
    pub(crate) ingest: Value,
    pub(crate) open_sequences: Vec<u64>,
    pub(crate) active_sequence: Option<u64>,
}

/// A `file.import` replacement attempt, bound to the document epoch it started in.
#[derive(Clone)]
pub(crate) struct ReplaceImportAttempt {
    pub(crate) epoch: u64,
    pub(crate) bin: Option<u64>,
    pub(crate) request: crate::commands::ImportRequest,
    pub(crate) failed: std::collections::HashSet<String>,
    pub(crate) errors: Vec<String>,
    pub(crate) installed: bool,
    pub(crate) completed: bool,
    /// The replaced project's snapshot returned when the replacement was installed.
    pub(crate) snapshot: Value,
}

pub struct Session {
    pub project: Arc<Project>,
    /// Runtime identity of the opened project, stable across edits/undo and renewed on replacement.
    pub project_instance: Arc<()>,
    pub history: History,
    pub revision: u64,
    /// How many of those revisions changed only a sequence's time display format, which no picture
    /// or sound depends on; see [`Session::render_revision`].
    pub display_only_revisions: u64,
    /// Bumped whenever the session installs a different project document (`file.newProject`,
    /// open/import/recovery/template). Frontends use it to discard UI state (text edits, IME
    /// owners) that belongs to the replaced document even if item ids are reused.
    pub document_epoch: u64,
    /// The `document_epoch` the demo project (`file.openDemoProject`) was installed at; see [`Session::demo_open`].
    pub demo_epoch: Option<u64>,
    /// The media an interchange import opened while it waited for another file still loading (the web
    /// build), kept for its next attempt at the same document.
    pub(crate) interchange_preflight: Option<crate::interchange::Preflight>,
    /// Completed paths of a `file.import` batch retried with the same `importId` in this document.
    pub(crate) import_progress: std::collections::HashMap<String, ImportProgress>,
    /// Import ids invalidated by Undo; retries with the same id stay rejected.
    pub(crate) canceled_imports: std::collections::HashSet<String>,
    /// `importId` → document epoch a `file.import` with `replace` installed. A retry in that
    /// epoch reuses the installed project; another epoch rejects the stale retry.
    pub(crate) replace_imports: std::collections::HashMap<String, ReplaceImportAttempt>,
    /// Per media item: how many attach/detach edits changed its media source, so queued UI work
    /// can tell a media edit from fields that changed and changed back.
    media_edits: std::collections::HashMap<filmcraft_project::ItemId, u64>,
    media_edit_seq: u64,
    /// Per item: a generation that changes when its media identity changes or history restores
    /// another item with the same id, so deferred work cannot act on a successor.
    item_lifetimes: std::collections::HashMap<filmcraft_project::ItemId, u64>,
    item_lifetime_seq: u64,
    /// Per caption track: a generation that changes when the track disappears or a new track
    /// takes its id, so deferred import retries cannot replay a report for another track.
    caption_track_lifetimes: std::collections::HashMap<(filmcraft_project::ItemId, TrackId), u64>,
    caption_track_lifetime_seq: u64,
    pub saved_revision: u64,
    pub path: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    project_folders: bool,
    #[cfg(not(target_arch = "wasm32"))]
    folder: Option<Box<folder_edit::OpenFolder>>,
    pub state: EditorState,
    pub media: Arc<MediaPool>,
    pub services: Arc<dyn Services>,
    pub events: Vec<Event>,
    /// Commands executed (for macros/debugging): (id, params).
    pub journal: Vec<(String, Value)>,
    /// Background jobs (exports, render previews…).
    pub jobs: Vec<Job>,
    /// Export job → the offline items it drew the slate for, filled when the export finishes
    /// (#1054; `offlineMedia` in `file.exportMedia` and queue results).
    pub export_offline: std::collections::HashMap<u64, Arc<std::sync::Mutex<Vec<media_pool::OfflineMedia>>>>,
    /// User preferences (`prefs.*` commands) and where they persist (None = not persisted).
    pub prefs: autosave::Preferences,
    pub prefs_path: Option<std::path::PathBuf>,
    /// Auto-save ring + crash-recovery journal (native frontends start it; None = off).
    pub persistence: Option<autosave::Persistence>,
    /// Folders the snapshots taken before a project was replaced went to, newest last: the only places
    /// besides the current project's own where `file.listAutoSaves` lists another project's versions.
    pub(crate) snapshot_dirs: Vec<std::path::PathBuf>,
    /// Schema version of the file at `path` as found on disk (older = upgraded on load; the first
    /// save over it keeps a backup of the original).
    pub loaded_schema: u32,
    /// Render preview files + render-bar segments (shared with the frontend's frame workers).
    pub previews: Arc<previews::PreviewStore>,
    /// Audio Track Mixer automation pass in progress.
    pub mixrec: mixer::Recorder,
    /// Multi-camera live switching pass in progress.
    pub mcrec: multicam::Recorder,
    /// Voice-over recording: the input device and the take in progress.
    pub voiceover: voiceover::VoiceOver,
    /// The last `tts.preview` result, for the host to play (Text to Speech ▸ Preview).
    pub tts_preview: Option<Arc<filmcraft_tts::Audio>>,
    /// Synthesized narrations (`tts.render` fills it from a background job).
    pub tts_cache: narration::SynthCache,
    /// Dynamic (J/K/L) trimming and trim-mode loop playback in progress.
    pub trim_play: trim::TrimPlayback,
    /// Keyboard shortcuts (active bindings, presets; `shortcuts.*` commands).
    pub shortcuts: shortcuts::Shortcuts,
    /// Missing / offline media found by the last scan (Link Media dialog).
    pub offline: relink::OfflineState,
    /// Proxy / ingest / project-manager jobs whose results still have to be applied to the project.
    pub media_jobs: Vec<proxies::PendingJob>,
    /// Mask tracking jobs whose keyframes are still being written.
    pub mask_jobs: Vec<masks::PendingTrack>,
    /// Scene Edit Detection jobs whose results are applied when they finish.
    pub scene_jobs: Vec<scene_detect::PendingScene>,
    /// Warp Stabilizer analyses still running (the effect's Stabilize button).
    pub stabilizer_jobs: Vec<stabilizer::PendingStabilizer>,
    /// Reads of files the pool opens anew, and what each path awaits until one lands
    /// ([`Session::read_anew`]).
    pub(crate) pending_reads: media_watch::PendingReads,
    /// Background transcriptions whose transcripts are stored when they finish.
    pub transcribe_jobs: Vec<transcript::PendingTranscribe>,
    /// How many times each media item's file was reread at the same path (`media.refreshChanged`),
    /// so a background transcription can tell its audio was replaced while it ran.
    pub(crate) media_revisions: std::collections::HashMap<ItemId, u64>,
    /// How many times each item's transcript changed (set, replaced, deleted, undone or redone),
    /// so a background transcription can tell its item's transcript was touched while it ran even
    /// when it ended as it began.
    pub(crate) transcript_revisions: std::collections::HashMap<ItemId, u64>,
    /// Effect presets (built-in + the user's, persisted in the data directory).
    pub presets: presets::PresetLibrary,
    /// User-saved caption track styles, persisted in the data directory.
    pub caption_style_presets: captions::CaptionStyleLibrary,
    /// Caption style copied for use on another track in this session.
    pub caption_style_clipboard: Option<filmcraft_project::CaptionStyle>,
    /// Export presets (built-in + the user's, persisted in the data directory) and favourites.
    pub export_presets: export_tools::ExportPresetLibrary,
    /// Cached graphics template library, invalidated when its directory changes.
    pub(crate) template_library: Option<Arc<Vec<graphic_templates::LibraryEntry>>>,
    /// Revision of the cached graphics template library.
    pub(crate) template_library_revision: u64,
    /// The export queue (session state, not saved with the project).
    pub export_queue: export_tools::ExportQueue,
    /// Exports run a batch at a time by [`Session::pump_jobs`] (hosts without threads: web).
    pub stepped: Vec<SteppedJob>,
    /// Speech recogniser for `transcript.generate` (None = the Whisper model named by the command,
    /// feature `whisper`). Hosts and tests install one here.
    pub transcriber: Option<Arc<dyn craft_asr::transcribe::Transcriber>>,
    /// Physical memory currently available for long-recording planning, when the host can report it.
    pub memory_probe: Option<fn() -> Option<u64>>,
    /// The Events panel log: failed commands, job results, auto-save errors, messages.
    pub log: panels::EventLog,
    /// Media Browser navigation (directory, back / forward history, selected files).
    pub browser: media_browser::BrowserState,
    /// Nesting depth of [`Session::execute`] (commands that run other commands).
    exec_depth: u32,
    /// Id of the outermost command [`Session::execute`] is running, stored with each undo step
    /// it makes.
    pub(crate) command_origin: Option<String>,
    /// What was last seen of each media file, by the path its items name: its size and
    /// modification time when the watcher last looked (Settings ▸ Media ▸ Automatically refresh
    /// growing files, [`media_watch`]), and the latest read of it ([`media_watch::Seen`]).
    pub media_stamps: std::collections::HashMap<String, media_watch::Seen>,
    /// The stamps being taken on a worker thread ([`Session::start_media_scan`]).
    pub media_scan: Option<media_watch::MediaScan>,
}

/// An export advanced a batch at a time on the host's thread ([`Session::pump_jobs`]).
pub struct SteppedJob {
    pub job: u64,
    pub exporter: SteppedExporter,
    pub provider: media_pool::PoolProvider,
    pub progress: Arc<filmcraft_export::Progress>,
    pub result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
}

/// The stepped export jobs the browser host can advance between UI frames.
pub enum SteppedExporter {
    /// An encoded-video export.
    Video(Box<filmcraft_export::Exporter>),
    /// A still image sequence or GIF export.
    Images(Box<filmcraft_export::ImageExporter>),
}

impl SteppedExporter {
    fn step(
        &mut self,
        provider: &dyn filmcraft_render::SourceProvider,
        progress: &filmcraft_export::Progress,
    ) -> filmcraft_export::Result<filmcraft_export::Step> {
        match self {
            Self::Video(exporter) => exporter.step(provider, progress),
            Self::Images(exporter) => exporter.step(provider, progress),
        }
    }
}

/// What a background job is, so readers need not parse its label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JobKind {
    /// A foreground export.
    Export,
    /// A Quick Export.
    QuickExport,
    /// A render-queue item.
    Queue,
    /// A preview video segment render.
    Preview,
    /// An audio preview render.
    AudioPreview,
    /// Any other job.
    #[default]
    Other,
}

/// A background job with shared progress.
#[derive(Clone)]
pub struct Job {
    pub id: u64,
    pub label: String,
    /// What the job is; job records are not saved.
    pub kind: JobKind,
    pub progress: Arc<filmcraft_export::Progress>,
    pub result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
}

impl Job {
    /// A job record of the given kind, with fresh progress and no result.
    pub fn new(id: u64, label: String, kind: JobKind) -> Self {
        Self { id, label, kind, progress: Default::default(), result: Default::default() }
    }

    pub fn to_json(&self) -> Value {
        use std::sync::atomic::Ordering;
        let res = self.result.lock().unwrap_or_else(|e| e.into_inner()).clone();
        serde_json::json!({
            "id": self.id,
            "label": self.label,
            "kind": match self.kind {
                JobKind::Export => "export",
                JobKind::QuickExport => "quickExport",
                JobKind::Queue => "queue",
                JobKind::Preview => "preview",
                JobKind::AudioPreview => "audioPreview",
                JobKind::Other => "other",
            },
            "progress": self.progress.fraction(),
            // seconds left at the job's recent speed; null until it can tell
            "etaSeconds": self.progress.eta().map(|d| d.as_secs_f64()),
            "done": self.progress.done.load(Ordering::Relaxed),
            "total": self.progress.total.load(Ordering::Relaxed),
            "status": self.progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            "finished": res.is_some(),
            "result": match res { Some(Ok(r)) => serde_json::to_value(r).unwrap_or_default(), Some(Err(e)) => {
                let warnings = self.progress.warnings.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if warnings.is_empty() { serde_json::json!({"error": e}) } else { serde_json::json!({"error": e, "warnings": warnings}) }
            } None => Value::Null },
        })
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Arc::new(FsServices))
    }
}

impl Session {
    /// Replacing a document invalidates all outstanding work and its backing revision.
    fn begin_document(&mut self) {
        self.project_instance = Arc::new(());
        self.document_epoch = self.document_epoch.wrapping_add(1);
        self.interchange_preflight = None;
        self.import_progress.clear();
        self.canceled_imports.clear();
        self.media_edits.clear();
        self.item_lifetimes.clear();
        self.caption_track_lifetimes.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.folder = None;
        }
    }

    pub fn new(services: Arc<dyn Services>) -> Self {
        Self {
            project: Arc::new(Project::new("Untitled")),
            project_instance: Arc::new(()),
            history: History { limit: 200, ..Default::default() },
            revision: 1,
            display_only_revisions: 0,
            document_epoch: 0,
            demo_epoch: None,
            interchange_preflight: None,
            import_progress: std::collections::HashMap::new(),
            canceled_imports: std::collections::HashSet::new(),
            replace_imports: std::collections::HashMap::new(),
            media_edits: std::collections::HashMap::new(),
            media_edit_seq: 0,
            item_lifetimes: std::collections::HashMap::new(),
            item_lifetime_seq: 0,
            caption_track_lifetimes: std::collections::HashMap::new(),
            caption_track_lifetime_seq: 0,
            saved_revision: 1,
            path: None,
            #[cfg(not(target_arch = "wasm32"))]
            project_folders: false,
            #[cfg(not(target_arch = "wasm32"))]
            folder: None,
            state: EditorState {
                snapping: true,
                linked_selection: true,
                default_video_transition: "cross_dissolve".into(),
                default_audio_transition: "constant_power".into(),
                ..Default::default()
            },
            media: Arc::new(MediaPool::default()),
            services,
            events: Vec::new(),
            journal: Vec::new(),
            jobs: Vec::new(),
            export_offline: Default::default(),
            prefs: Default::default(),
            prefs_path: None,
            persistence: None,
            snapshot_dirs: Vec::new(),
            loaded_schema: filmcraft_format::SCHEMA_VERSION,
            previews: Arc::new(previews::PreviewStore::temp()),
            mixrec: Default::default(),
            mcrec: Default::default(),
            voiceover: Default::default(),
            tts_preview: None,
            tts_cache: Default::default(),
            trim_play: Default::default(),
            shortcuts: shortcuts::Shortcuts::new(),
            offline: Default::default(),
            media_jobs: Vec::new(),
            mask_jobs: Vec::new(),
            scene_jobs: Vec::new(),
            stabilizer_jobs: Vec::new(),
            pending_reads: Default::default(),
            transcribe_jobs: Vec::new(),
            media_revisions: Default::default(),
            transcript_revisions: Default::default(),
            presets: Default::default(),
            caption_style_presets: Default::default(),
            caption_style_clipboard: None,
            export_presets: Default::default(),
            template_library: None,
            template_library_revision: 0,
            export_queue: Default::default(),
            stepped: Vec::new(),
            transcriber: None,
            memory_probe: None,
            log: Default::default(),
            browser: Default::default(),
            exec_depth: 0,
            command_origin: None,
            media_stamps: Default::default(),
            media_scan: None,
        }
    }

    /// Advance stepped jobs ([`SteppedJob`]) for up to `budget` (at least one step). Returns
    /// whether jobs remain. A job whose media is still loading waits for the next call.
    pub fn pump_jobs(&mut self, budget: std::time::Duration) -> bool {
        export_tools::pump_queue(self, false);
        let t0 = web_time::Instant::now();
        while let Some(j) = self.stepped.first_mut() {
            match j.exporter.step(&j.provider, &j.progress) {
                Ok(filmcraft_export::Step::Progress) => {}
                Ok(filmcraft_export::Step::Pending) => break,
                Ok(filmcraft_export::Step::Done(r)) => {
                    let job = j.job;
                    let offline = j.provider.offline_used();
                    *j.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(r));
                    self.stepped.remove(0);
                    if let Some(slot) = self.export_offline.get(&job) {
                        *slot.lock().unwrap_or_else(|x| x.into_inner()) = offline;
                    }
                }
                Err(e) => {
                    let job = j.job;
                    let offline = j.provider.offline_used();
                    let e = e.to_string();
                    *j.progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                    j.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
                    *j.result.lock().unwrap_or_else(|x| x.into_inner()) = Some(Err(e));
                    self.stepped.remove(0);
                    if let Some(slot) = self.export_offline.get(&job) {
                        *slot.lock().unwrap_or_else(|x| x.into_inner()) = offline;
                    }
                }
            }
            if t0.elapsed() >= budget {
                break;
            }
        }
        // A cancelled job queued behind one that waits (a video whose media is still loading)
        // settles now instead of waiting for that one: its step only reports the cancellation.
        let mut i = 1;
        while i < self.stepped.len() {
            let j = &mut self.stepped[i];
            if !j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                i += 1;
                continue;
            }
            let outcome = j.exporter.step(&j.provider, &j.progress);
            let job = j.job;
            let offline = j.provider.offline_used();
            match outcome {
                Ok(filmcraft_export::Step::Done(r)) => *j.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(r)),
                Ok(_) => {
                    i += 1;
                    continue;
                }
                Err(e) => {
                    let e = e.to_string();
                    *j.progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                    j.progress.finished.store(true, std::sync::atomic::Ordering::Relaxed);
                    *j.result.lock().unwrap_or_else(|x| x.into_inner()) = Some(Err(e));
                }
            }
            self.stepped.remove(i);
            if let Some(slot) = self.export_offline.get(&job) {
                *slot.lock().unwrap_or_else(|x| x.into_inner()) = offline;
            }
        }
        // A job finishing its media publication is settled in this same call, so an ordinary
        // write cannot replace its reserved sidecar between media delivery and sidecar delivery.
        export_tools::pump_queue(self, false);
        !self.stepped.is_empty() || self.export_queue.is_active()
    }

    /// Start auto-save and the crash-recovery journal (native frontends). Loads preferences from
    /// the data directory and finds unsaved changes left by sessions that died
    /// ([`Session::recovery_candidates`]).
    pub fn start_autosave(&mut self, cfg: autosave::AutosaveConfig) -> std::io::Result<()> {
        let prefs_path = cfg.data_dir.join("preferences.json");
        self.prefs = autosave::Preferences::load(&prefs_path);
        // a restart restores the persisted Selection Follows Playhead toggle (#3089)
        self.state.selection_follows_playhead = self.prefs.timeline.selection_follows_playhead;
        self.prefs.apply_hardware_decoding();
        self.media.set_use_proxies(self.prefs.media.enable_proxies);
        self.shortcuts.set_dir(&cfg.data_dir);
        self.presets.set_dir(&cfg.data_dir);
        self.caption_style_presets.set_dir(&cfg.data_dir);
        self.export_presets.set_dir(&cfg.data_dir);
        self.prefs_path = Some(prefs_path);
        self.apply_media_cache();
        self.persistence = Some(autosave::Persistence::start(&cfg, self.prefs.auto_save.clone())?);
        self.sync_persistence();
        Ok(())
    }

    /// Clean shutdown: flush and stop the worker. Unsaved changes stay in the journal (offered on
    /// the next launch); otherwise the session's journal directory is removed.
    pub fn shutdown(&mut self) {
        self.sync_persistence();
        if let Some(p) = self.persistence.take() {
            p.close();
        }
    }

    pub fn recovery_candidates(&self) -> &[autosave::RecoveryCandidate] {
        self.persistence.as_ref().map(|p| p.candidates.as_slice()).unwrap_or(&[])
    }

    /// Tell the worker about the current project state if it changed (cheap: an `Arc` clone and a
    /// channel send; serialization happens on the worker). Called after every command.
    pub fn sync_persistence(&mut self) {
        let dirty = self.is_dirty();
        let Some(p) = self.persistence.as_mut() else { return };
        let cur = autosave::Sent { revision: self.revision, saved_revision: self.saved_revision, path: self.path.clone() };
        if p.last_sent.as_ref() == Some(&cur) {
            return;
        }
        if dirty {
            p.send_dirty(self.project.clone(), self.media.clone(), self.revision, self.path.clone());
        } else {
            p.send_clean();
        }
        p.last_sent = Some(cur);
    }

    /// Apply worker notifications (call regularly, e.g. once per UI frame). Also applies the
    /// results of finished proxy / ingest jobs, and the reads of files the pool opened anew.
    pub fn poll_persistence(&mut self) {
        proxies::poll(self);
        masks::poll(self);
        scene_detect::poll(self);
        stabilizer::poll(self);
        self.poll_reads();
        transcript::poll(self);
        export_tools::pump_queue(self, false);
        panels::log_jobs(self);
        let Some(p) = self.persistence.as_mut() else { return };
        for ev in p.drain_events() {
            match ev {
                autosave::WorkerEvent::SavedProject { path, revision }
                    if self.path.as_deref() == Some(path.as_str()) && revision > self.saved_revision && revision <= self.revision =>
                {
                    self.saved_revision = revision;
                }
                autosave::WorkerEvent::Error(m) => {
                    self.log.push(panels::Level::Error, "autosave", m.clone());
                    self.events.push(Event::Toast { message: m, error: true });
                }
                _ => {}
            }
        }
        self.sync_persistence();
    }

    /// Replace preferences (persisting them and updating the worker).
    /// Settings ▸ AI Integrations' values, saved with the other preferences. Not a command: the agent
    /// settings name the folders agents may use, so only the person changes them, in the dialog.
    /// A save that fails leaves the settings as they were, so the dialog's next OK still sees the
    /// change and tries again.
    pub fn set_agent_settings(&mut self, agents: autosave::Integrations) -> std::io::Result<()> {
        let before = self.prefs.integrations.clone();
        let mut next = self.prefs.clone();
        next.integrations = agents;
        let saved = self.set_prefs(next);
        if saved.is_err() {
            // Nothing else follows the agent settings, so only they go back.
            self.prefs.integrations = before;
        }
        saved
    }

    pub fn set_prefs(&mut self, p: autosave::Preferences) -> std::io::Result<()> {
        let cache_changed = self.prefs.media_cache != p.media_cache;
        let decoding_changed = self.prefs.playback.hardware_decoding != p.playback.hardware_decoding;
        self.prefs = p;
        // the session mirrors the persisted Selection Follows Playhead toggle (#3089)
        self.state.selection_follows_playhead = self.prefs.timeline.selection_follows_playhead;
        // The switch is process-wide: a change of another setting leaves it as it is.
        if decoding_changed {
            self.prefs.apply_hardware_decoding();
        }
        if cache_changed {
            self.apply_media_cache();
        }
        if self.media.use_proxies() != self.prefs.media.enable_proxies {
            self.media.set_use_proxies(self.prefs.media.enable_proxies);
            self.bump_view();
        }
        if let Some(w) = &self.persistence {
            w.set_prefs(self.prefs.auto_save.clone());
        }
        match &self.prefs_path {
            Some(path) => self.prefs.save(path),
            None => Ok(()),
        }
    }

    /// Keep render previews next to the saved project (moves an unsaved project's previews).
    pub fn previews_follow_path(&mut self) {
        if let Some(p) = &self.path
            && !cfg!(target_arch = "wasm32")
        {
            self.previews.move_to(project_tools::previews_dir(self).unwrap_or_else(|| previews::dir_for_project(p)));
        }
    }

    /// A change of what the project *looks like* that isn't an edit (proxies toggled): bumps the
    /// revision so frame caches refresh, without marking a clean project as modified.
    pub fn bump_view(&mut self) {
        let clean = !self.is_dirty();
        self.bump();
        if clean {
            self.saved_revision = self.revision;
        }
    }

    /// The open project is the demo project, saved nowhere yet: no other document was installed since
    /// `file.openDemoProject`, and Save As has not given it a file (from then on it is that file's project).
    /// Drop the media an interchange import opened, when that import is abandoned: its sources
    /// would otherwise stay allocated until another interchange import or the session's end.
    pub fn abandon_interchange_preflight(&mut self) {
        self.interchange_preflight = None;
    }

    /// Drop the retained preflight of one import attempt only.
    /// How many committed attach/detach edits changed media item `item`.
    pub fn media_edit_generation(&self, item: filmcraft_project::ItemId) -> u64 {
        self.media_edits.get(&item).copied().unwrap_or(0)
    }

    /// Record a committed media edit (proxy attach/detach) for `item`.
    pub(crate) fn note_media_edit(&mut self, item: filmcraft_project::ItemId) {
        self.media_edit_seq = self.media_edit_seq.wrapping_add(1);
        self.media_edits.insert(item, self.media_edit_seq);
    }

    /// The current lifetime of `item`; changes when its media changes or an undo/redo restores
    /// another item under the same id.
    pub fn item_lifetime(&self, item: filmcraft_project::ItemId) -> u64 {
        self.item_lifetimes.get(&item).copied().unwrap_or(0)
    }

    /// The current lifetime of a caption track; changes when the track disappears or another
    /// track reuses its id.
    pub fn caption_track_lifetime(&self, sequence: filmcraft_project::ItemId, track: TrackId) -> u64 {
        self.caption_track_lifetimes.get(&(sequence, track)).copied().unwrap_or(0)
    }

    /// Bump the lifetime of caption tracks that appeared after `before`, and forget the ones
    /// that disappeared. A track that stays keeps its lifetime across caption edits.
    fn note_caption_track_lifetimes(&mut self, before: &Project) {
        let keys = |p: &Project| -> Vec<(ItemId, TrackId)> {
            p.items
                .iter()
                .filter_map(|(id, it)| match &it.kind {
                    filmcraft_project::ItemKind::Sequence(seq) => Some((*id, seq)),
                    _ => None,
                })
                .flat_map(|(id, seq)| seq.caption_tracks.iter().map(move |t| (id, t.id)))
                .collect()
        };
        let old: std::collections::HashSet<_> = keys(before).into_iter().collect();
        let new_keys = keys(&self.project);
        let new: std::collections::HashSet<_> = new_keys.iter().copied().collect();
        self.caption_track_lifetimes.retain(|key, _| new.contains(key));
        for key in &new_keys {
            if !old.contains(key) && !self.caption_track_lifetimes.contains_key(key) {
                self.caption_track_lifetime_seq = self.caption_track_lifetime_seq.wrapping_add(1);
                self.caption_track_lifetimes.insert(*key, self.caption_track_lifetime_seq);
            }
        }
    }

    /// Bump the media-edit generation of every item whose proxy or proxy origin changed between
    /// `before` and the current project, as a history restore does.
    fn note_media_edit_history(&mut self, before: &Project) {
        let mut ids: Vec<_> = before.items.keys().chain(self.project.items.keys()).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let proxy = |p: &Project| p.item(id).and_then(|it| it.as_media()).map(|m| (m.proxy.clone(), m.proxy_made_from.clone()));
            if proxy(before) != proxy(&self.project) {
                self.note_media_edit(id);
            }
        }
    }

    /// Bump the lifetime of media items added, removed or changed between `before` and the project.
    pub(crate) fn note_item_lifetimes(&mut self, before: &Project) {
        let mut ids: Vec<_> = before.items.keys().chain(self.project.items.keys()).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        let changed: Vec<_> = ids
            .into_iter()
            .filter(|id| match (before.item(*id), self.project.item(*id)) {
                (None, None) => false,
                (Some(old), Some(new)) => match (old.as_media(), new.as_media()) {
                    // Source identity only: marks, markers and other edits that leave the media
                    // source unchanged do not start a new item lifetime.
                    (Some(old), Some(new)) => {
                        old.media != new.media
                            || old.info != new.info
                            || old.interpret != new.interpret
                            || old.offline != new.offline
                            || old.identity != new.identity
                    }
                    (None, None) => false,
                    _ => true,
                },
                _ => true,
            })
            .collect();
        for id in changed {
            self.item_lifetime_seq = self.item_lifetime_seq.wrapping_add(1);
            self.item_lifetimes.insert(id, self.item_lifetime_seq);
        }
        self.note_caption_track_lifetimes(before);
    }

    /// Refresh the saved lifetime of a completed import item after a media job replaces it, so a
    /// retry with the same `importId` still accepts it. Only records whose saved lifetime still
    /// matches `expected` (the lifetime just before the relink) are refreshed; an intervening
    /// history change that invalidated the completion must stay invalidated.
    pub(crate) fn refresh_import_lifetimes(&mut self, item: filmcraft_project::ItemId, expected: u64) {
        let lifetime = self.item_lifetime(item);
        let key = item.0.to_string();
        for progress in self.import_progress.values_mut() {
            for part in progress.completed.values_mut() {
                if let Some(lifetimes) = part.get_mut("lifetimes").and_then(Value::as_object_mut)
                    && lifetimes.get(&key).and_then(Value::as_u64) == Some(expected)
                {
                    lifetimes.insert(key.clone(), serde_json::json!(lifetime));
                }
            }
        }
    }

    pub fn abandon_interchange_preflight_for(&mut self, owner: &str) {
        self.import_progress.remove(owner);
        let empty = self.interchange_preflight.as_mut().is_some_and(|p| p.abandon_owner(owner));
        if empty {
            self.interchange_preflight = None;
        }
    }

    pub fn demo_open(&self) -> bool {
        self.demo_epoch == Some(self.document_epoch) && self.path.is_none()
    }

    /// Import the files a launch was asked to open (`filmcraft clip.mp4`). Opening a file just to look at
    /// it is not an edit: a fresh project (the demo or an empty one, with no file of its own) that was
    /// clean stays clean, so closing the window right away does not ask to save. A project opened from a
    /// file, or one with unsaved changes, stays modified: the import is not on disk.
    pub fn import_startup_media(&mut self, paths: &[String]) -> Result<Value> {
        let clean = !self.is_dirty() && self.path.is_none();
        let r = self.execute("file.import", serde_json::json!({ "paths": paths }))?;
        if clean {
            self.saved_revision = self.revision;
            // the import told the auto-save worker the project changed: tell it the project is clean again
            self.sync_persistence();
        }
        Ok(r)
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Run a command by id.
    pub fn execute(&mut self, id: &str, params: Value) -> Result<Value> {
        let spec = commands::find(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        // headless sessions (CLI, MCP, control channel) have no UI frame loop calling
        // `poll_persistence`: apply background mask tracking before each command (#3302)
        if self.exec_depth == 0 && !self.mask_jobs.is_empty() {
            masks::poll(self);
        }
        // Likewise, a finished Warp Stabilizer analysis is saved into the project before the
        // next headless command (e.g. `jobs.list`, then `file.save`), not only on a UI frame.
        if self.exec_depth == 0 && !self.stabilizer_jobs.is_empty() {
            // A cancel must reach its analysis before polling settles and applies that result.
            if id == "jobs.cancel"
                && let Some(job) = commands::checked_u64_p(&params, "job")
            {
                stabilizer::cancel_job(self, job);
            }
            stabilizer::poll(self);
        }
        // and the reads a project opened started, so its proxies are read once proved current
        if self.exec_depth == 0 && !self.pending_reads.is_empty() {
            self.poll_reads();
        }
        // and finished background transcriptions, except before `jobs.cancel`: a Cancel that reaches
        // the session before a transcription's result is stored wins, so the next poll stores nothing
        if self.exec_depth == 0 && !self.transcribe_jobs.is_empty() && id != "jobs.cancel" {
            transcript::poll(self);
        }
        let journal = spec.journal && !commands::reports_only(id, &params);
        if self.exec_depth == 0 && journal && self.trim_play.active() {
            self.settle_trim_playback(id);
        }
        // a live switching pass held open past its stop ends before any other edit
        if self.exec_depth == 0 && journal && !multicam::keeps_held_pass(id) {
            self.close_held_pass();
        }
        if let Err(why) = self.enabled_for(spec, &params) {
            let e = EngineError::Disabled(id.to_string(), why);
            if self.exec_depth == 0 {
                self.log.push(panels::Level::Warning, id, e.to_string());
            }
            return Err(e);
        }
        // Only an editing command can introduce clips for the sequence-only scope. Loading a
        // document or restoring an undo snapshot must not run recognition or change that snapshot.
        let transcription_before = (self.exec_depth == 0
            && spec.journal
            && self.prefs.media_analysis.auto_transcribe
            && self.prefs.media_analysis.auto_transcribe_scope == "sequenceClips"
            && !matches!(id, "edit.undo" | "edit.redo" | "file.newProject" | "file.openDemoProject" | "file.open" | "file.revert" | "file.recover"))
        .then(|| self.project.clone());
        let outermost = self.exec_depth == 0;
        if outermost {
            self.command_origin = Some(id.to_string());
        }
        self.exec_depth += 1;
        // Last-resort guard: a panic in a command (a bug that escaped the never-crash rules)
        // becomes an error for the caller (UI, CLI, control channel, MCP) instead of taking the
        // session and its unsaved project down. The panic hook has logged where it happened.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (spec.run)(self, &params)))
            .unwrap_or_else(|_| Err(EngineError::Other(format!("internal error in `{id}` (see the crash log); the command did not complete"))));
        self.exec_depth -= 1;
        if outermost {
            self.command_origin = None;
        }
        if self.exec_depth == 0 {
            source_monitor::track_history(self);
        }
        // source graphics: an edited instance updates the shared layers and the other instances;
        // the clip the command names identifies that instance
        if r.is_ok() && journal && (id.starts_with("graphics.") || id == "presets.applyEffect") && !self.project.source_graphics.is_empty() {
            let edited = commands::clip_p(&params, "clip");
            graphic_templates::sync_source_graphics(self, edited);
        }
        if r.is_ok()
            && let Some(before) = transcription_before
            && !Arc::ptr_eq(&before, &self.project)
            && let Err(e) = transcript::auto_transcribe_sequence_clips(self, &before)
        {
            let message = format!("Automatic transcription: {e}");
            self.log.push(panels::Level::Warning, id, message.clone());
            self.events.push(Event::Toast { message, error: true });
        }
        if self.exec_depth == 0
            && let Err(e) = &r
        {
            self.log.push(panels::Level::Error, id, e.to_string());
        }
        self.sync_persistence();
        // playback reads the newest snapshot (mixer moves, mutes… are heard while playing)
        self.previews.live.publish_project(self.project.clone());
        if r.is_ok() && journal {
            self.journal.push((id.to_string(), params));
            if self.journal.len() > 10_000 {
                self.journal.drain(..1000);
            }
        }
        r
    }

    /// Another command arrives while trim-mode playback runs: a dynamic trim is committed first
    /// (so e.g. Undo undoes it as one step); loop playback stops unless it is a trim command.
    fn settle_trim_playback(&mut self, id: &str) {
        const LIVE: [&str; 5] = ["trim.shuttle", "trim.tick", "trim.shuttleStop", "trim.cancelDynamic", "trim.playAround"];
        if LIVE.contains(&id) {
            return;
        }
        if self.trim_play.dynamic.is_some() {
            trim::commit(self);
        }
        if !id.starts_with("trim.") {
            self.trim_play.around = None;
        }
    }

    /// Enablement of `spec` for one call. `enabled()` reads the selection, which is right for the
    /// menus and for a call without targets. A caller that names its targets in `params`, under a
    /// key the command documents (`clips` / `clip`: timeline clips, `items` / `item`: project
    /// items), is asked the same question about those targets instead: the check runs again with
    /// them standing in for the selection, so every other condition (an open sequence, a filled
    /// clipboard, the kind of item…) still applies. The selections are put back before returning.
    fn enabled_for(&mut self, spec: &CommandSpec, params: &Value) -> std::result::Result<(), String> {
        let by_selection = (spec.enabled)(self);
        if by_selection.is_ok() {
            return by_selection;
        }
        let clips = commands::named_clips(self, spec, params);
        let items = commands::named_items(self, spec, params);
        // clips were named but none is one of the active sequence: say which and why, rather
        // than "no clips selected" to a caller that did not mean the selection (#591)
        let missing = if clips.is_none() { commands::named_clips_missing(self, spec, params) } else { None };
        if clips.is_none() && items.is_none() {
            return by_selection.map_err(|why| missing.unwrap_or(why));
        }
        let mut clips = clips.unwrap_or_else(|| self.state.selection.clone());
        let mut items = items.unwrap_or_else(|| self.state.project_selection.clone());
        std::mem::swap(&mut self.state.selection, &mut clips);
        std::mem::swap(&mut self.state.project_selection, &mut items);
        let by_params = (spec.enabled)(self);
        self.state.selection = clips;
        self.state.project_selection = items;
        by_params.map_err(|why| missing.unwrap_or(why))
    }

    /// Whether the command can run on the current selection (what the menus show).
    pub fn is_enabled(&self, id: &str) -> bool {
        commands::find(id).is_some_and(|c| (c.enabled)(self).is_ok())
    }

    /// What is open, to store beside the project when it is saved.
    pub fn project_view(&self) -> filmcraft_project::ProjectView {
        let is_seq = |id: &ItemId| self.project.sequence(*id).is_some();
        filmcraft_project::ProjectView {
            script_tabs: self.state.script_tabs.clone().checked(&self.project),
            open_sequences: self.state.open_sequences.iter().copied().filter(is_seq).collect(),
            active_sequence: self.state.active_sequence.filter(is_seq),
            sequences: self.state.timeline_views.iter().filter(|(id, _)| is_seq(id)).map(|(id, v)| (*id, *v)).collect(),
            playheads: self.state.playheads.iter().filter(|(id, _)| is_seq(id)).map(|(id, t)| (*id, *t)).collect(),
        }
    }

    /// Open what was open when the project was saved. Nothing in `view` is trusted: ids that are
    /// not sequences of this project are dropped (also a second mention of the same sequence),
    /// and numbers are brought into range (a playhead also lands on a frame of its sequence). A
    /// view without any open sequence leaves the project on its first sequence: a project saved
    /// by a session that never showed one (a script, the CLI) should not open on an empty Timeline.
    pub fn restore_project_view(&mut self, view: filmcraft_project::ProjectView) {
        self.state.script_tabs = view.script_tabs.checked(&self.project);
        if !self.prefs.timeline.restore_open_sequences {
            return;
        }
        let mut open: Vec<ItemId> = Vec::new();
        for id in view.open_sequences {
            if self.project.sequence(id).is_some() && !open.contains(&id) {
                open.push(id);
            }
        }
        if !open.is_empty() {
            self.state.active_sequence = view.active_sequence.filter(|id| open.contains(id)).or(open.first().copied());
            self.state.open_sequences = open;
        }
        self.state.timeline_views =
            view.sequences.into_iter().filter(|(id, _)| self.project.sequence(*id).is_some()).filter_map(|(id, v)| Some((id, v.checked()?))).collect();
        for (id, t) in view.playheads {
            if let Some(seq) = self.project.sequence(id) {
                let t = t.clamp(Tick::ZERO, filmcraft_project::ProjectView::MAX_PLAYHEAD);
                self.state.playheads.insert(id, seq.settings.frame_rate.snap(t));
            }
        }
    }

    /// Every edit passes through here: one that would put a sequence inside itself (directly or
    /// through another nested sequence) is refused, whichever command asked for it. A project that
    /// was opened with such a sequence already in it can still be edited (and repaired).
    fn refuse_self_nesting(&self, edited: &Project) -> Result<()> {
        match edited.nest_cycle() {
            Some(id) if self.project.nest_cycle().is_none() => {
                let name = edited.item(id).map(|i| i.name.as_str()).unwrap_or_default();
                Err(EngineError::Other(format!("a sequence cannot be nested inside itself (\u{201c}{name}\u{201d})")))
            }
            _ => Ok(()),
        }
    }

    /// Every edit passes through here too: a transition whose clip the edit removed, or whose two
    /// clips it moved apart, goes away (`filmcraft_edit::remove_orphan_transitions`), whichever
    /// command made the edit. Sequences the edit did not touch are left as they are (the edit
    /// cloned only what it changed, so this costs nothing for them).
    fn drop_orphan_transitions(&self, edited: &mut Project) {
        for (id, it) in &mut edited.items {
            let filmcraft_project::ItemKind::Sequence(q) = &mut it.kind else { continue };
            if matches!(self.project.items.get(id).map(|o| &o.kind), Some(filmcraft_project::ItemKind::Sequence(o)) if Arc::ptr_eq(o, q)) {
                continue;
            }
            for t in Arc::make_mut(q).all_tracks_mut() {
                filmcraft_edit::remove_orphan_transitions(t);
            }
        }
    }

    /// Apply an undoable project edit. The closure gets a mutable copy; on error nothing changes.
    pub fn edit<R>(&mut self, label: &str, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<R>) -> Result<R> {
        self.edit_with_display_flag(label, |p, st| Ok((f(p, st)?, false)))
    }

    fn edit_with_display_flag<R>(&mut self, label: &str, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<(R, bool)>) -> Result<R> {
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        let (r, display_only) = f(&mut p, &mut st)?;
        self.refuse_self_nesting(&p)?;
        // A counter change cannot orphan a transition. Keep the snapshot otherwise identical.
        if !display_only {
            self.drop_orphan_transitions(&mut p);
        }
        let old = std::mem::replace(&mut self.project, Arc::new(p));
        self.note_transcript_changes(&old);
        self.note_item_lifetimes(&old);
        // in `one_undo_step`, only the project from before its first edit is kept
        if self.history.one_step_from.is_none_or(|n| self.history.undo.len() <= n) {
            self.history.undo.push((label.to_string(), old, self.command_origin.clone(), display_only.then(|| DisplayPeer(Arc::downgrade(&self.project)))));
            if self.history.undo.len() > self.history.limit {
                self.history.undo.remove(0);
            }
        } else if let Some(step) = self.history.undo.last_mut() {
            step.3 = None; // The step includes several edits.
        }
        self.history.redo.clear();
        self.history.merge_key = None;
        self.state = st;
        self.drop_stale_gap();
        self.bump_edit(display_only);
        Ok(r)
    }

    /// Like [`Session::edit`], but consecutive calls with the same `key` (and no other edit in
    /// between) share one undo step: dragging a control is one undoable change.
    pub fn edit_merged<R>(&mut self, label: &str, key: &str, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<R>) -> Result<R> {
        let merge = self.history.merge_key.as_deref() == Some(key) && self.history.undo.last().is_some_and(|u| u.0 == label);
        if !merge {
            let r = self.edit(label, f)?;
            self.history.merge_key = Some(key.to_string());
            return Ok(r);
        }
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        let r = f(&mut p, &mut st)?;
        self.refuse_self_nesting(&p)?;
        self.drop_orphan_transitions(&mut p);
        let before = std::mem::replace(&mut self.project, Arc::new(p));
        self.note_transcript_changes(&before);
        self.note_item_lifetimes(&before);
        self.state = st;
        self.drop_stale_gap();
        self.bump();
        Ok(r)
    }

    /// Run several undoable edits as one undo step labelled `label`. If `f` fails, every edit it made
    /// is rolled back and the history is as before.
    pub fn edit_group<R>(&mut self, label: &str, f: impl FnOnce(&mut Session) -> Result<R>) -> Result<R> {
        let (before, limit) = (self.checkpoint(), self.history.limit);
        let undo = before.undo;
        // keep every step the group makes, however many, so the first one can be found afterwards
        self.history.limit = usize::MAX;
        // a panic inside the group must not leave the history unlimited: restore, then let it go on
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.history.limit = limit;
        let first = self.history.undo.get(undo).map(|e| (e.1.clone(), e.2.clone()));
        match (r, first) {
            (Ok(Ok(v)), Some((first, origin))) => {
                self.history.undo.truncate(undo);
                self.history.undo.push((label.to_string(), first, origin, None));
                if self.history.undo.len() > limit {
                    self.history.undo.remove(0);
                }
                self.history.merge_key = None;
                Ok(v)
            }
            (Ok(Ok(v)), None) => Ok(v),
            (Ok(Err(e)), _) => {
                self.roll_back(before);
                Err(e)
            }
            (Err(panic), _) => {
                self.roll_back(before);
                std::panic::resume_unwind(panic)
            }
        }
    }

    /// Run any number of undoable edits as one undo step labelled `label`, for work that can make
    /// thousands of them (an import). Unlike [`Session::edit_group`] it keeps one copy of the
    /// project, not one per edit, and takes nothing back when part of `f` fails. `f` must not undo
    /// or revert its own edits: the steps between them don't exist.
    pub(crate) fn one_undo_step<R>(&mut self, label: &str, f: impl FnOnce(&mut Session) -> R) -> R {
        let (undo, limit, outer) = (self.history.undo.len(), self.history.limit, self.history.one_step_from);
        // a full history must not drop a step, and so move the new one, while `f` runs
        self.history.limit = usize::MAX;
        self.history.one_step_from = outer.or(Some(undo));
        // a panic must not leave the history in this mode: restore, then let it go on
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.history.limit = limit;
        self.history.one_step_from = outer;
        if let Some(step) = self.history.undo.get_mut(undo) {
            step.0 = label.to_string();
        }
        if self.history.undo.len() > limit {
            self.history.undo.remove(0);
        }
        r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// [`Session::one_undo_step`] for work that is taken back whole when `f` fails, which leaves the
    /// undo history as it was.
    pub(crate) fn one_undo_step_or_none<R>(&mut self, label: &str, f: impl FnOnce(&mut Session) -> Result<R>) -> Result<R> {
        let before = self.checkpoint();
        self.one_undo_step(label, |s| {
            let r = f(s);
            // now, as a full history drops its oldest step when this one ends
            if r.is_err() && !Arc::ptr_eq(&s.project, &before.project) {
                s.roll_back(before);
            }
            r
        })
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint { project: self.project.clone(), state: self.state.clone(), undo: self.history.undo.len(), redo: self.history.redo.clone() }
    }

    /// Take back the edits made since `to`, and their undo steps. No step from before it may have
    /// left the history since.
    fn roll_back(&mut self, to: Checkpoint) {
        self.history.undo.truncate(to.undo);
        self.history.redo = to.redo;
        self.history.merge_key = None;
        let previous = std::mem::replace(&mut self.project, to.project);
        self.note_transcript_changes(&previous);
        self.note_item_lifetimes(&previous);
        self.note_media_edit_history(&previous);
        self.take_latest_reads();
        self.fix_media_after_history_change(None, &previous);
        self.state = to.state;
        self.bump();
    }

    /// Where the undo history stands now, for [`Session::revert_to`].
    pub fn undo_mark(&self) -> UndoMark {
        UndoMark(self.history.undo.last().map(|u| Arc::as_ptr(&u.1) as usize))
    }

    /// Take back every edit made since `mark` (a gesture cancelled with Escape, #580), merged or
    /// not: the project returns to how it was at `mark`, and neither undo nor redo keeps them.
    /// Nothing happens when `mark` has left the history. Returns how many steps were taken back.
    pub fn revert_to(&mut self, mark: UndoMark) -> usize {
        if let UndoMark(Some(p)) = mark
            && !self.history.undo.iter().any(|u| Arc::as_ptr(&u.1) as usize == p)
        {
            return 0;
        }
        let mut earliest = None;
        let mut n = 0;
        while self.undo_mark() != mark {
            let Some((_, prev, _, _)) = self.history.undo.pop() else { break };
            earliest = Some(prev);
            n += 1;
        }
        if let Some(prev) = earliest {
            let cur = std::mem::replace(&mut self.project, prev);
            self.note_transcript_changes(&cur);
            self.note_item_lifetimes(&cur);
            self.note_media_edit_history(&cur);
            self.take_latest_reads();
            self.fix_media_after_history_change(None, &cur);
            self.history.merge_key = None;
            self.fix_state();
            self.bump();
        }
        n
    }

    /// Edit the active sequence with the edit-algebra context.
    pub fn edit_sequence<R>(&mut self, label: &str, f: impl FnOnce(&mut Sequence, &mut EditCtx, &mut EditorState) -> Result<R>) -> Result<R> {
        self.edit_sequence_as(label, None, f)
    }

    /// [`Session::edit_sequence`] that shares one undo step with the previous edit of the same
    /// `merge` key, like [`Session::edit_merged`] (a drag is one undoable change).
    pub fn edit_sequence_as<R>(
        &mut self,
        label: &str,
        merge: Option<&str>,
        f: impl FnOnce(&mut Sequence, &mut EditCtx, &mut EditorState) -> Result<R>,
    ) -> Result<R> {
        let seq_id = self.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let media = self.media.clone();
        let body = move |p: &mut Project, st: &mut EditorState| {
            let project_snapshot = std::sync::Arc::new(p.clone());
            let snap = project_snapshot.clone();
            let durations = move |id: ItemId| -> Option<Tick> { media_duration(&project_snapshot, &media, id) };
            let starts = move |id: ItemId| media_start(&snap, id);
            let min = p.sequence(seq_id).map(|s| s.settings.frame_rate.frame_duration()).unwrap_or(Tick(1));
            let mut next = p.next_id;
            let r = {
                let seq = p.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
                let mut ctx = EditCtx { next_id: &mut next, media_duration: &durations, media_start: &starts, min_duration: min };
                f(seq, &mut ctx, st)?
            };
            p.next_id = next;
            if let Some(s) = p.sequence(seq_id) {
                s.check().map_err(EngineError::Other)?;
            }
            Ok(r)
        };
        match merge {
            Some(key) => self.edit_merged(label, key, body),
            None => self.edit(label, body),
        }
    }

    /// Ends a live switching pass held open past its stop, as [`Session::execute`] does before an
    /// edit: the pass is then one undo step like any other, and a later stop can't replay its cuts
    /// over the state that undo or redo leaves (the History panel calls them directly).
    fn close_held_pass(&mut self) {
        if self.mcrec.held()
            && let Err(e) = multicam::close_held(self)
        {
            self.log.push(panels::Level::Warning, "multicam.recordStop", e.to_string());
        }
    }

    pub fn undo(&mut self) -> Option<String> {
        self.close_held_pass();
        let step = self.history.undo.pop()?;
        let inverse = self.restore_history_step(step);
        let label = inverse.0.clone();
        self.history.redo.push(inverse);
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        self.close_held_pass();
        let step = self.history.redo.pop()?;
        let inverse = self.restore_history_step(step);
        let label = inverse.0.clone();
        self.history.undo.push(inverse);
        Some(label)
    }

    fn restore_history_step(&mut self, (label, snapshot, origin, display_peer): HistoryStep) -> HistoryStep {
        self.history.merge_key = None;
        let cur = std::mem::replace(&mut self.project, snapshot);
        self.note_transcript_changes(&cur);
        self.note_item_lifetimes(&cur);
        self.note_media_edit_history(&cur);
        // A display-only step can reuse frames while both snapshots still match. A newer media
        // read or an edit outside the history may have replaced either of them.
        let restored = display_peer.filter(|peer| peer.0.as_ptr() == Arc::as_ptr(&cur)).map(|_| DisplayPeer(Arc::downgrade(&self.project)));
        self.take_latest_reads();
        self.fix_media_after_history_change(origin.as_deref(), &cur);
        let restored = restored.filter(|peer| peer.0.as_ptr() == Arc::as_ptr(&self.project));
        self.fix_state();
        self.bump_edit(restored.is_some());
        (label, cur, origin, restored)
    }

    /// Count a change for every item whose transcript differs between `before` and the current
    /// project ([`Session::transcript_revisions`]).
    fn note_transcript_changes(&mut self, before: &Project) {
        let (old, new) = (&before.transcripts, &self.project.transcripts);
        let changed: Vec<ItemId> = old
            .iter()
            .filter(|(id, t)| new.get(id).is_none_or(|n| !Arc::ptr_eq(t, n)))
            .map(|(id, _)| *id)
            .chain(new.keys().filter(|id| !old.contains_key(id)).copied())
            .collect();
        for id in changed {
            *self.transcript_revisions.entry(id).or_default() += 1;
        }
    }

    fn fix_media_after_history_change(&mut self, origin: Option<&str>, previous: &Project) {
        if matches!(origin, Some("file.import" | "mediaBrowser.import" | "file.importFromMediaBrowser")) {
            for id in previous.items.keys().filter(|id| !self.project.items.contains_key(id)) {
                self.media.remove(*id);
            }
            relink::refresh(self);
        }
        // A history change swaps the whole project, offline flags and all, without touching the
        // pool. The watcher stops looking at the file of media made offline, so that file may have
        // changed unseen while the flag said offline: for every media item whose flag the swap
        // moved, let go of what the pool holds and move the item's pictures off their old keys, so
        // the file opened after the swap is never stood in for by a frame decoded before it.
        let offline_in = |p: &Project, id: ItemId| p.item(id).and_then(|it| it.as_media()).is_some_and(|m| m.offline);
        let moved: std::collections::BTreeSet<ItemId> =
            self.project.items.keys().chain(previous.items.keys()).copied().filter(|id| offline_in(&self.project, *id) != offline_in(previous, *id)).collect();
        for id in moved {
            // The record says the flag as the swap left it: a job that queued from the other
            // side's snapshot is superseded by it, not the other way round.
            self.media.let_go(id, MediaPool::made_offline_status(&self.project, id).map_or(OfflineChange::Online, OfflineChange::Set));
        }
    }

    /// Drop dangling references after undo/redo/delete.
    pub fn fix_state(&mut self) {
        let p = self.project.clone();
        if let Some(m) = self.state.selected_mask {
            let ok =
                self.active_sequence().and_then(|q| q.find_item(m.clip)).and_then(|(_, it)| it.effects.get(m.effect)).is_some_and(|e| m.mask < e.masks.len());
            if !ok {
                self.state.selected_mask = None;
            }
        }
        if let Some(e) = &self.state.selected_effect
            && self.active_sequence().and_then(|q| q.find_item(e.clip)).and_then(|(_, it)| e.index(&it.effects)).is_none()
        {
            self.state.selected_effect = None;
        }
        if let Some(s) = self.state.active_sequence
            && p.sequence(s).is_none()
        {
            self.state.active_sequence = p.sequences().next().map(|i| i.id);
        }
        self.state.open_sequences.retain(|s| p.sequence(*s).is_some());
        self.state.timeline_views.retain(|s, _| p.sequence(*s).is_some());
        if let Some(s) = self.state.source_item
            && p.item(s).is_none()
        {
            self.state.source_item = None;
        }
        source_monitor::track_history(self);
        if let Some(seq) = self.state.active_sequence.and_then(|s| p.sequence(s)) {
            self.state.selection.retain(|c| seq.find_item(*c).is_some());
            self.state.caption_selection.retain(|c| seq.find_caption(*c).is_some());
        } else {
            self.state.selection.clear();
            self.state.caption_selection.clear();
        }
        self.state.project_selection.retain(|i| p.item(*i).is_some());
        self.drop_stale_gap();
    }

    /// Forget the selected gap when it is no longer a gap of the active sequence (a clip moved
    /// into it or next to it, its track went, another sequence became the active one).
    fn drop_stale_gap(&mut self) {
        if let Some(g) = self.state.gap_selection
            && !self.active_sequence().and_then(|q| q.track(g.track)).is_some_and(|tr| filmcraft_edit::through::track_gaps(tr).contains(&g.range))
        {
            self.state.gap_selection = None;
        }
    }

    fn bump(&mut self) {
        self.revision += 1;
        self.events.push(Event::ProjectChanged { revision: self.revision });
    }

    fn bump_edit(&mut self, display_only: bool) {
        if display_only {
            self.display_only_revisions += 1;
        }
        self.bump();
    }

    /// The revision of what the project renders: it moves with [`Session::revision`] except for a
    /// change of only a sequence's time display format (Timecode, Feet + Frames, Frames), so frames
    /// cached for a sequence stay valid when the format is changed, undone or redone.
    pub fn render_revision(&self) -> u64 {
        self.revision.saturating_sub(self.display_only_revisions)
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        let message = msg.into();
        self.log.push(panels::Level::Info, "app", message.clone());
        self.events.push(Event::Toast { message, error: false });
    }

    /// An error message for the user (a toast, and an Events panel entry from `source`).
    pub fn error_toast(&mut self, source: &str, msg: impl Into<String>) {
        let message = msg.into();
        self.log.push(panels::Level::Error, source, message.clone());
        self.events.push(Event::Toast { message, error: true });
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    // ---- accessors ----

    pub fn active_sequence(&self) -> Option<&Sequence> {
        self.state.active_sequence.and_then(|s| self.project.sequence(s))
    }

    /// The id for a new job: one past every job's id, so ids grow as jobs start.
    pub fn next_job_id(&self) -> u64 {
        match self.jobs.iter().map(|job| job.id).max() {
            None => 1,
            // a job may hold the last id (a stand-in a capture holds): the smallest id no job has, never a wrap to one in use
            Some(last) => last.checked_add(1).unwrap_or_else(|| (1..=u64::MAX).find(|id| self.jobs.iter().all(|job| job.id != *id)).unwrap_or(0)),
        }
    }

    pub fn playhead(&self) -> Tick {
        self.state.active_sequence.and_then(|s| self.state.playheads.get(&s).copied()).unwrap_or_default()
    }

    pub fn set_playhead(&mut self, t: Tick) {
        if let Some(s) = self.state.active_sequence {
            let rate = self.active_sequence().map(|s| s.settings.frame_rate).unwrap_or_default();
            self.state.playheads.insert(s, rate.snap(t.max(Tick::ZERO)));
            if self.state.selection_follows_playhead {
                sequence_tools::select_under_playhead(self);
            }
        }
    }

    pub fn sequence_rate(&self) -> FrameRate {
        self.active_sequence().map(|s| s.settings.frame_rate).unwrap_or_default()
    }

    pub fn targeting(&self) -> Targeting {
        let Some(sid) = self.state.active_sequence else { return Targeting::default() };
        if let Some(t) = self.state.targeting.get(&sid) {
            return t.clone();
        }
        // Default: V1/A1 patched and all tracks targeted.
        let seq = self.active_sequence();
        Targeting {
            targeted: seq.map(|s| s.all_tracks().map(|t| t.id).collect()).unwrap_or_default(),
            video_dest: seq.and_then(|s| s.video_tracks.first().map(|t| t.id)),
            audio_dest: seq.and_then(|s| s.audio_tracks.first().map(|t| t.id)),
        }
    }

    /// The clip under the playhead on a targeted track, from top video track down, then audio.
    pub fn targeted_clip_at_playhead(&self) -> Option<(&Track, &TrackItem)> {
        let seq = self.active_sequence()?;
        let t = self.playhead();
        let targeted = self.targeting().targeted;
        seq.video_tracks.iter().rev().chain(&seq.audio_tracks).filter(|tr| targeted.contains(&tr.id)).find_map(|tr| tr.item_at(t).map(|clip| (tr, clip)))
    }

    /// The media source for an item (creating it on first use).
    pub fn source(&self, item: ItemId) -> Option<filmcraft_media::SharedSource> {
        self.media.source_for(&self.project, item, &*self.services)
    }

    /// [`Self::source`], with the identity of the file supplying its audio, from that one lookup.
    pub fn source_and_audio_path(&self, item: ItemId) -> Option<(filmcraft_media::SharedSource, String)> {
        self.media.source_and_audio_path(&self.project, item, &*self.services)
    }

    /// Render the active sequence at the playhead in its working colour space (HDR values kept;
    /// for scopes and analysis).
    pub fn render_program_working(&self, scale: f32) -> Option<filmcraft_render::Image> {
        let seq = self.renderable_sequence(scale).ok()?;
        let provider = self.media.provider(self.project.clone(), self.services.clone());
        let opts = filmcraft_render::RenderOptions { scale, working_output: true, ..Default::default() };
        Some(filmcraft_render::render_sequence(&self.project, seq, self.playhead(), opts, &provider))
    }

    /// Render the active sequence at the playhead (CPU reference path).
    pub fn render_program(&self, scale: f32) -> Option<filmcraft_render::Image> {
        self.render_program_at(scale, self.playhead())
    }

    /// Render the active sequence at `t` (snapped to its frame, as the playhead would be) without
    /// moving the playhead (CPU reference path). `None` when there is no sequence or the frame
    /// cannot be rendered at `scale`; [`Session::try_render_program_at`] says why.
    pub fn render_program_at(&self, scale: f32, t: Tick) -> Option<filmcraft_render::Image> {
        self.try_render_program_at(scale, t).ok()
    }

    /// [`Session::render_program_at`], with the reason when nothing can be rendered.
    pub fn try_render_program_at(&self, scale: f32, t: Tick) -> Result<filmcraft_render::Image> {
        self.render_program_with(scale, t, &self.media.provider(self.project.clone(), self.services.clone()))
    }

    /// [`Session::try_render_program_at`], also naming the offline items the frame drew the slate
    /// for (#1054).
    pub fn try_render_program_with_offline_at(&self, scale: f32, t: Tick) -> Result<(filmcraft_render::Image, Vec<media_pool::OfflineMedia>)> {
        let provider = self.media.provider(self.project.clone(), self.services.clone()).recording();
        let img = self.render_program_with(scale, t, &provider)?;
        Ok((img, provider.offline_used()))
    }

    fn render_program_with(&self, scale: f32, t: Tick, provider: &dyn filmcraft_render::SourceProvider) -> Result<filmcraft_render::Image> {
        let seq = self.renderable_sequence(scale)?;
        let t = self.sequence_rate().snap(t.max(Tick::ZERO));
        let opts = filmcraft_render::RenderOptions { scale, captions: true, ..Default::default() };
        Ok(filmcraft_render::render_sequence(&self.project, seq, t, opts, provider))
    }

    /// The active sequence, if a frame of it at `scale` is within the image size limits.
    fn renderable_sequence(&self, scale: f32) -> Result<ItemId> {
        let id = self.state.active_sequence.ok_or(EngineError::NoSequence)?;
        let seq = self.project.sequence(id).ok_or(EngineError::NoSequence)?;
        if !scale.is_finite() || scale <= 0.0 {
            return Err(EngineError::Other(format!("render scale {scale} must be finite and positive")));
        }
        let (w, h) = filmcraft_render::output_size(seq, scale);
        let size = u32::try_from(w).ok().zip(u32::try_from(h).ok());
        let Some((w, h)) = size else { return Err(EngineError::Other("the requested render frame exceeds the image size limits".into())) };
        filmcraft_project::validate_frame_size(w, h).map_err(|e| EngineError::Other(format!("cannot render a {w}x{h} frame: {e}")))?;
        Ok(id)
    }
}

/// The earliest media time clips of an item may show: a subclip that restricts trims starts at its
/// In point, everything else at 0.
pub fn media_start(p: &Project, id: ItemId) -> Tick {
    match p.item(id).map(|i| &i.kind) {
        Some(filmcraft_project::ItemKind::Subclip { range, restrict_trims: true, .. }) => range.start,
        _ => Tick::ZERO,
    }
}

/// Media duration of an item (None for stills/adjustment layers = unlimited handles).
pub fn media_duration(p: &Project, _pool: &MediaPool, id: ItemId) -> Option<Tick> {
    // a subclip's limit is its parent's: follow the chain, bounded (a damaged project file can make
    // it cyclic or arbitrarily deep)
    let mut id = id;
    for _ in 0..=MAX_SUBCLIP_CHAIN {
        let it = p.item(id)?;
        return match &it.kind {
            filmcraft_project::ItemKind::Media(m) => match m.info.kind {
                filmcraft_media::MediaKind::Still | filmcraft_media::MediaKind::Synthetic => None,
                _ => Some(m.info.duration),
            },
            filmcraft_project::ItemKind::Sequence(s) => Some(s.duration()),
            // a subclip that restricts trims ends at its Out point; otherwise its parent's media is the limit
            filmcraft_project::ItemKind::Subclip { range, restrict_trims: true, .. } => Some(range.end()),
            filmcraft_project::ItemKind::Subclip { parent, .. } => {
                id = *parent;
                continue;
            }
            filmcraft_project::ItemKind::AdjustmentLayer { .. } | filmcraft_project::ItemKind::Graphic { .. } | filmcraft_project::ItemKind::Script(_) => None,
        };
    }
    None
}

/// Subclips of subclips followed before giving up (real projects nest one or two deep).
const MAX_SUBCLIP_CHAIN: usize = 16;

#[cfg(test)]
mod aaf_omf_tests;
#[cfg(test)]
mod animated_image_tests;
#[cfg(test)]
mod audio_effects_tests;
#[cfg(test)]
mod audio_placement_tests;
#[cfg(test)]
mod autosave_tests;
#[cfg(test)]
mod avi_import_tests;
#[cfg(test)]
mod clip_mismatch_tests;
#[cfg(test)]
mod clip_ops_tests;
#[cfg(test)]
mod color_tests;
#[cfg(test)]
mod dolby_vision_tests;
#[cfg(test)]
mod essential_sound_tests;
#[cfg(test)]
mod explicit_targets_tests;
#[cfg(test)]
mod export_routing_tests;
#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod gap_selection_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod image_sequence_tests;
#[cfg(test)]
mod individual_selection_tests;
#[cfg(test)]
mod interchange_auto_points_tests;
#[cfg(test)]
mod interchange_bin_tests;
#[cfg(test)]
mod job_spawn_tests;
#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
mod linked_speed_tests;
#[cfg(test)]
mod linked_trim_tests;
#[cfg(test)]
mod locked_clip_edits_tests;
#[cfg(test)]
mod masks_tests;
#[cfg(test)]
mod media_browser_tests;
#[cfg(test)]
mod media_test_util;
#[cfg(test)]
mod media_watch_tests;
#[cfg(test)]
mod mixer_tests;
#[cfg(test)]
mod multicam_tests;
#[cfg(test)]
mod named_targets_tests;
#[cfg(test)]
mod narration_tests;
#[cfg(test)]
mod nest_editing_tests;
#[cfg(test)]
mod nest_fidelity_tests;
#[cfg(test)]
mod nesting_tests;
#[cfg(test)]
mod one_step_commands_tests;
#[cfg(test)]
mod panels_tests;
#[cfg(test)]
mod par_tests;
#[cfg(test)]
mod paste_media_tests;
#[cfg(test)]
mod place_items_tests;
#[cfg(test)]
mod presets_tests;
#[cfg(test)]
mod previews_tests;
#[cfg(test)]
mod project_manager_tests;
#[cfg(test)]
mod project_panel_tests;
#[cfg(test)]
mod proxies_tests;
#[cfg(test)]
mod prproj_import_tests;
#[cfg(test)]
mod raw_settings_tests;
#[cfg(test)]
mod relink_tests;
#[cfg(test)]
mod remix_tests;
#[cfg(test)]
mod ripple_delete_tests;
#[cfg(test)]
mod ripple_head_tests;
#[cfg(test)]
mod roll_linked_tests;
#[cfg(test)]
mod scopes_tests;
#[cfg(test)]
mod sequence_inspect_tests;
#[cfg(test)]
mod sequence_tabs_tests;
#[cfg(test)]
mod sequence_tools_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod shortcuts_tests;
#[cfg(test)]
mod slip_tests;
#[cfg(test)]
mod split_edit_ripple_trim_tests;
#[cfg(test)]
mod still_migration_tests;
#[cfg(test)]
mod stored_paths_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod timeline_move_tests;
#[cfg(test)]
mod track_params_tests;
#[cfg(test)]
mod transcript_cache_tests;
#[cfg(test)]
mod transcript_tests;
#[cfg(test)]
mod trim_tests;
#[cfg(test)]
mod unreadable_targets_tests;
#[cfg(test)]
mod vfx_tests;
#[cfg(test)]
mod voiceover_tests;
#[cfg(test)]
mod work_area_tests;

#[cfg(test)]
mod source_placement_tests;

#[cfg(test)]
mod frame_export_tests;
#[cfg(test)]
mod wasm_clock_tests;

#[cfg(all(test, unix))]
mod private_temp_dir_tests {
    #[test]
    fn the_private_temp_dir_is_new_owner_only_and_stable() {
        use std::os::unix::fs::PermissionsExt;
        let d = super::private_temp_dir().unwrap();
        assert!(d.is_dir());
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(d, super::private_temp_dir().unwrap());
    }
}
