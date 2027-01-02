//! Media Browser (M12.7): directory listing, navigation history, Favorites, recent directories,
//! file-type filter, import and Open in Source Monitor. All file access goes through the host's
//! [`Services`] (`list_entries`, `volumes`, `home_dir`), so tests run against a fake filesystem
//! and the web build lists the files the user picked or dropped.
//!
//! | Id | What |
//! |---|---|
//! | `mediaBrowser.roots` | Favorites, Local Drives, Network, recent directories, home |
//! | `mediaBrowser.list` | entries of a directory (default: the current one), filtered by file type |
//! | `mediaBrowser.navigate` | go to a directory, or `back` / `forward` / `up` |
//! | `mediaBrowser.select` | the selected files (File ▸ Import from Media Browser uses them) |
//! | `mediaBrowser.favorite` | Add to / Remove from Favorites |
//! | `mediaBrowser.clearRecent` | Clear Recent Directories |
//! | `mediaBrowser.settings` | file types, view (list / thumbnails), columns (Edit Columns…) and their widths, Import as Image Sequence, Hover Scrub, thumbnail size |
//! | `mediaBrowser.import` | Import (the selection or `paths`; a folder becomes a bin, its sub-folders bins inside it; Project ▸ Ingest settings apply) |
//! | `mediaBrowser.openInSource` | Open In Source Monitor (Shift+O) |
//! | `mediaBrowser.probe` | a file's media properties (frame rate, duration, video / audio info), cached; a deferred (still loading) probe is retried with a backoff |
//!
//! Navigation history and the selection are session state ([`BrowserState`]); Favorites, recent
//! directories and the view settings are preferences ([`MediaBrowserPrefs`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use web_time::Instant;

use filmcraft_media::MediaInfo;
use filmcraft_project::ItemId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, str_p, u64_p};
use crate::{EngineError, Result, Services, Session};

/// One directory entry as the host reports it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// Modification time (seconds since the Unix epoch).
    pub modified: Option<u64>,
}

/// Where a volume shows in the directory tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VolumeKind {
    #[default]
    Local,
    Network,
}

/// A drive or network location (Local Drives / Network).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    pub name: String,
    pub path: String,
    pub kind: VolumeKind,
}

/// File types shown (the "File Types Displayed" menu).
pub const FILE_TYPES: [(&str, &str); 6] = [
    ("all", "All Supported Files"),
    ("video", "Video Files"),
    ("audio", "Audio Files"),
    ("image", "Still Images"),
    ("project", "Projects and Interchange"),
    ("caption", "Captions"),
];

/// Columns the list view can show (Edit Columns…), in default order.
pub const ALL_COLUMNS: [&str; 10] =
    ["Name", "Media Type", "Size", "Date Modified", "Frame Rate", "Media Duration", "Video Info", "Audio Info", "Video Codec", "Audio Codec"];
pub const DEFAULT_COLUMNS: [&str; 5] = ["Name", "Frame Rate", "Media Duration", "Video Info", "Size"];

/// Project and interchange files the browser can import: FilmCraft projects and every
/// interchange document `file.import` reads ([`crate::interchange::EXTENSIONS`], AAF and OMF
/// included). Avid Log Exchange (`.ale`) is left out: FilmCraft writes it (File ▸ Export) but,
/// like Premiere, does not read it (#1292).
const PROJECT_EXTENSIONS: [&str; 9] = ["fcproj", "edl", "xml", "fcpxml", "otio", "aaf", "omf", "omfi", "prproj"];
const CAPTION_EXTENSIONS: [&str; 3] = ["srt", "vtt", "scc"];
const RECENT_MAX: usize = 10;

/// Preferences of the Media Browser (`Preferences::media_browser`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaBrowserPrefs {
    pub favorites: Vec<String>,
    /// Recent directories, newest first.
    pub recent: Vec<String>,
    /// Directory shown when the browser opens ("" = the home directory).
    pub last_dir: String,
    /// One of [`FILE_TYPES`], or a file extension (`mov`).
    pub file_types: String,
    /// `list` | `thumbnails`.
    pub view: String,
    pub columns: Vec<String>,
    /// List view column widths (points) the user dragged; the others keep their default width.
    pub column_widths: BTreeMap<String, f32>,
    pub import_as_image_sequence: bool,
    pub hover_scrub: bool,
    pub thumbnail_size: f32,
}

impl Default for MediaBrowserPrefs {
    fn default() -> Self {
        MediaBrowserPrefs {
            favorites: Vec::new(),
            recent: Vec::new(),
            last_dir: String::new(),
            file_types: "all".into(),
            view: "list".into(),
            columns: DEFAULT_COLUMNS.iter().map(|c| c.to_string()).collect(),
            column_widths: BTreeMap::new(),
            import_as_image_sequence: false,
            hover_scrub: true,
            thumbnail_size: THUMBNAIL_SIZE_DEFAULT,
        }
    }
}

/// How long after the first deferral a probe is retried, and the longest it ever waits: the
/// delay doubles per deferral, so a web Media Browser does not retry a loading file every repaint.
const PROBE_RETRY_MIN: Duration = Duration::from_millis(100);
const PROBE_RETRY_MAX: Duration = Duration::from_secs(2);
/// Deferrals without progress before a pending probe is marked exhausted: at the capped
/// backoff, about a minute. For readers that report missing chunks, each newly reached chunk is
/// progress and a repeated chunk is a stall. Other readers use their available-byte count.
/// Exhausted probes are not retried until Refresh clears the probe caches.
const PROBE_RETRY_ATTEMPTS_MAX: u32 = 30;

/// A probe whose read the host deferred (the web `BlobReader` is still fetching the bytes): its
/// result is not cached as a miss, and it is tried again once the backoff has passed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingProbe {
    /// Deferrals without progress so far: each doubles the wait, up to [`PROBE_RETRY_MAX`].
    pub attempts: u32,
    /// Earliest time of the next attempt (`None` = now, or no attempt when exhausted).
    pub retry_at: Option<Instant>,
    /// The retry cap was reached: no attempt until Refresh clears the probe caches.
    pub exhausted: bool,
    /// The highest byte count reported by readers that cannot identify the unavailable range.
    last_available: Option<u64>,
    /// Requested unavailable chunk intervals; a repeated chunk is not progress when the cache
    /// evicts and refetches the same ranges. Adjacent requests merge to keep sequential scans small.
    requested_ranges: BTreeMap<u64, u64>,
}

impl PendingProbe {
    /// Record a requested chunk, returning whether it is new. Consecutive chunks merge into one
    /// interval so scanning a large file does not keep one allocation per chunk.
    fn record_requested_chunk(&mut self, chunk: u64) -> bool {
        let previous = self.requested_ranges.range(..=chunk).next_back().map(|(&start, &end)| (start, end));
        if previous.is_some_and(|(_, end)| chunk <= end) {
            return false;
        }
        let next = self.requested_ranges.range(chunk..).next().map(|(&start, &end)| (start, end));
        if next.is_some_and(|(start, _)| start == chunk) {
            return false;
        }
        let joins_previous = previous.and_then(|(_, end)| end.checked_add(1)) == Some(chunk);
        let joins_next = chunk.checked_add(1).is_some_and(|next_chunk| next.is_some_and(|(start, _)| start == next_chunk));
        let start = if joins_previous { previous.map_or(chunk, |(start, _)| start) } else { chunk };
        let end = if joins_next { next.map_or(chunk, |(_, end)| end) } else { chunk };
        if joins_previous && let Some((old_start, _)) = previous {
            self.requested_ranges.remove(&old_start);
        }
        if joins_next && let Some((old_start, _)) = next {
            self.requested_ranges.remove(&old_start);
        }
        self.requested_ranges.insert(start, end);
        true
    }

    /// Record one more deferral and schedule the next attempt. A newly requested chunk is
    /// progress, including a range below an earlier high-water mark; a repeated chunk is a stall,
    /// even if the cache is refilling. Readers without range information use available bytes.
    fn defer(&mut self, now: Instant, available: Option<u64>, requested_chunk: Option<u64>) {
        let progressed = if let Some(chunk) = requested_chunk {
            self.record_requested_chunk(chunk)
        } else {
            matches!((available, self.last_available), (Some(a), Some(b)) if a > b)
        };
        if let Some(a) = available {
            self.last_available = Some(self.last_available.map_or(a, |b| b.max(a)));
        }
        self.attempts = if progressed { 0 } else { self.attempts.saturating_add(1) };
        // capped, so a file that takes long is retried at PROBE_RETRY_MAX intervals for as long
        // as the data takes to arrive, and never on every repaint
        let doublings = self.attempts.saturating_sub(1).min(8);
        let delay = PROBE_RETRY_MIN.saturating_mul(1u32 << doublings).min(PROBE_RETRY_MAX);
        self.retry_at = now.checked_add(delay);
    }

    /// Whether the next attempt may run at `now`.
    fn due(&self, now: Instant) -> bool {
        self.retry_at.is_none_or(|t| now >= t)
    }
}

/// The least Thumbnails view tile size (`thumbnailSize`, points).
pub const THUMBNAIL_SIZE_MIN: f32 = 60.0;
/// The largest Thumbnails view tile size.
pub const THUMBNAIL_SIZE_MAX: f32 = 320.0;
/// The default tile size: the size the UI shows at zoom 1, the card side.
pub const THUMBNAIL_SIZE_DEFAULT: f32 = 120.0;
/// The tile size change per key press on the size slider.
pub const THUMBNAIL_SIZE_STEP: f32 = 1.0;

/// Session state of the Media Browser.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserState {
    /// The directory shown ("" = not chosen yet: the last or home directory).
    pub dir: String,
    pub back: Vec<String>,
    pub forward: Vec<String>,
    pub selection: Vec<String>,
    /// Probed media properties by path (None = not a readable media file).
    #[serde(skip)]
    pub probes: BTreeMap<String, Option<MediaInfo>>,
    /// Probes the host deferred, by path: not in [`Self::probes`] yet, retried with backoff, and
    /// kept as exhausted once the retry cap is reached.
    #[serde(skip)]
    pub pending_probes: BTreeMap<String, PendingProbe>,
    /// Paths [`probe_background`] is probing, and the results its threads hand back.
    #[serde(skip)]
    pub probing: BTreeSet<String>,
    #[serde(skip)]
    pub probe_results: Arc<Mutex<Vec<(String, Option<MediaInfo>)>>>,
}

impl BrowserState {
    /// Refresh: drop every cached and deferred probe, so paths given up on are tried again.
    pub fn clear_probes(&mut self) {
        self.probes.clear();
        self.pending_probes.clear();
    }
}

/// A listed entry with what the browser shows about it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// `folder` | `video` | `audio` | `image` | `project` | `caption`.
    pub kind: &'static str,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    /// A numbered still (Import as Image Sequence applies).
    pub numbered: bool,
}

fn ext_of(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// The kind of file a name is, or None when the browser doesn't show it.
pub fn kind_of(name: &str) -> Option<&'static str> {
    let e = ext_of(name);
    if filmcraft_media::VIDEO_EXTENSIONS.contains(&e.as_str()) {
        Some("video")
    } else if filmcraft_media::AUDIO_EXTENSIONS.contains(&e.as_str()) {
        Some("audio")
    } else if filmcraft_media::STILL_EXTENSIONS.contains(&e.as_str()) {
        Some("image")
    } else if PROJECT_EXTENSIONS.contains(&e.as_str()) {
        Some("project")
    } else if CAPTION_EXTENSIONS.contains(&e.as_str()) {
        Some("caption")
    } else {
        None
    }
}

/// Whether a name is a project, timeline document or caption file, which is never a frame of an image
/// sequence.
pub(crate) fn is_document(name: &str) -> bool {
    matches!(kind_of(name), Some("project" | "caption"))
}

/// Does a file of `kind` and extension pass the file-type filter?
pub fn passes(filter: &str, kind: &str, name: &str) -> bool {
    match filter {
        "" | "all" => true,
        "video" | "audio" | "image" | "project" | "caption" => kind == filter,
        ext => ext_of(name) == ext.trim_start_matches('.').to_ascii_lowercase(),
    }
}

/// Every extension the browser lists (for the file-type menu).
pub fn extensions() -> Vec<&'static str> {
    filmcraft_media::VIDEO_EXTENSIONS
        .iter()
        .chain(filmcraft_media::AUDIO_EXTENSIONS)
        .chain(filmcraft_media::STILL_EXTENSIONS)
        .chain(&PROJECT_EXTENSIONS)
        .chain(&CAPTION_EXTENSIONS)
        .copied()
        .collect()
}

fn windows_style(p: &str) -> bool {
    p.contains('\\') && !p.contains('/')
}

/// `dir` + `name` with the directory's separator.
pub fn join(dir: &str, name: &str) -> String {
    let sep = if windows_style(dir) { '\\' } else { '/' };
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with(sep) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{sep}{name}")
    }
}

/// The parent directory (None at a root).
pub fn parent(dir: &str) -> Option<String> {
    let sep = if windows_style(dir) { '\\' } else { '/' };
    let t = dir.trim_end_matches(sep);
    if t.is_empty() {
        return None;
    }
    let i = t.rfind(sep)?;
    let p = &t[..i];
    if p.is_empty() {
        Some(sep.to_string())
    } else if windows_style(dir) && p.ends_with(':') {
        Some(format!("{p}\\"))
    } else {
        Some(p.to_string())
    }
}

/// The last path component (a directory's name in the tree).
pub fn base_name(path: &str) -> String {
    let sep = if windows_style(path) { '\\' } else { '/' };
    let t = path.trim_end_matches(sep);
    t.rsplit(sep).next().filter(|n| !n.is_empty()).unwrap_or(path).to_string()
}

/// List a directory: sub-directories first, then files the browser shows (hidden files left out),
/// each group by name (case-insensitive).
pub fn list(services: &dyn Services, dir: &str, filter: &str) -> std::io::Result<Vec<Entry>> {
    let raw = services.list_entries(dir).unwrap_or_else(|| Err(std::io::Error::other("this host cannot list directories")))?;
    let mut out: Vec<Entry> = raw
        .into_iter()
        .filter(|e| !e.name.starts_with('.'))
        .filter_map(|e| {
            let path = join(dir, &e.name);
            if e.is_dir {
                return Some(Entry { numbered: false, name: e.name, path, is_dir: true, kind: "folder", size: None, modified: e.modified });
            }
            let kind = kind_of(&e.name)?;
            if !passes(filter, kind, &e.name) {
                return None;
            }
            let numbered = kind == "image" && filmcraft_media::sequence::Numbered::parse(&path).is_some();
            Some(Entry { numbered, name: e.name, path, is_dir: false, kind, size: e.size, modified: e.modified })
        })
        .collect();
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// The directory shown: the current one, else the last one, else home, else the first volume.
pub fn current_dir(s: &Session) -> String {
    if !s.browser.dir.is_empty() {
        return s.browser.dir.clone();
    }
    let last = &s.prefs.media_browser.last_dir;
    if !last.is_empty() {
        return last.clone();
    }
    s.services.home_dir().or_else(|| s.services.volumes().first().map(|v| v.path.clone())).unwrap_or_else(|| "/".into())
}

fn save_prefs(s: &mut Session, prefs: crate::autosave::Preferences) -> Result<()> {
    if prefs != s.prefs {
        s.set_prefs(prefs).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
    }
    Ok(())
}

fn state_json(s: &Session) -> Value {
    json!({
        "dir": current_dir(s),
        "canBack": !s.browser.back.is_empty(),
        "canForward": !s.browser.forward.is_empty(),
        "canUp": parent(&current_dir(s)).is_some(),
        "selection": s.browser.selection,
        "favorite": s.prefs.media_browser.favorites.contains(&current_dir(s)),
    })
}

fn roots(s: &mut Session, _: &Value) -> Result<Value> {
    let vols = s.services.volumes();
    let (local, network): (Vec<Volume>, Vec<Volume>) = vols.into_iter().partition(|v| v.kind == VolumeKind::Local);
    let mb = &s.prefs.media_browser;
    let named = |v: &Vec<String>| v.iter().map(|p| json!({"name": base_name(p), "path": p})).collect::<Vec<_>>();
    Ok(json!({
        "favorites": named(&mb.favorites),
        "localDrives": local,
        "network": network,
        "recent": named(&mb.recent),
        "home": s.services.home_dir(),
    }))
}

fn list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let dir = str_p(p, "path").map(str::to_string).unwrap_or_else(|| current_dir(s));
    let filter = str_p(p, "fileTypes").map(str::to_string).unwrap_or_else(|| s.prefs.media_browser.file_types.clone());
    let entries = list(&*s.services, &dir, &filter).map_err(|e| bad("mediaBrowser.list", format!("{dir}: {e}")))?;
    let mut out = state_json(s);
    out["dir"] = json!(dir);
    out["fileTypes"] = json!(filter);
    out["entries"] = serde_json::to_value(&entries).unwrap_or_default();
    Ok(out)
}

fn go(s: &mut Session, dir: String, history: bool) -> Result<()> {
    // the directory must be listable
    list(&*s.services, &dir, "all").map_err(|e| bad("mediaBrowser.navigate", format!("{dir}: {e}")))?;
    let cur = current_dir(s);
    if history && cur != dir {
        s.browser.back.push(cur);
        s.browser.forward.clear();
    }
    s.browser.dir = dir.clone();
    s.browser.selection.clear();
    let mut prefs = s.prefs.clone();
    let mb = &mut prefs.media_browser;
    mb.recent.retain(|r| *r != dir);
    mb.recent.insert(0, dir.clone());
    mb.recent.truncate(RECENT_MAX);
    mb.last_dir = dir;
    save_prefs(s, prefs)
}

fn navigate(s: &mut Session, p: &Value) -> Result<Value> {
    if bool_p(p, "back") == Some(true) {
        let to = s.browser.back.pop().ok_or_else(|| bad("mediaBrowser.navigate", "nothing to go back to"))?;
        let cur = current_dir(s);
        if let Err(e) = go(s, to.clone(), false) {
            s.browser.back.push(to);
            return Err(e);
        }
        s.browser.forward.push(cur);
    } else if bool_p(p, "forward") == Some(true) {
        let to = s.browser.forward.pop().ok_or_else(|| bad("mediaBrowser.navigate", "nothing to go forward to"))?;
        let cur = current_dir(s);
        if let Err(e) = go(s, to.clone(), false) {
            s.browser.forward.push(to);
            return Err(e);
        }
        s.browser.back.push(cur);
    } else if bool_p(p, "up") == Some(true) {
        let to = parent(&current_dir(s)).ok_or_else(|| bad("mediaBrowser.navigate", "already at the top"))?;
        go(s, to, true)?;
    } else {
        let path = str_p(p, "path").ok_or_else(|| bad("mediaBrowser.navigate", "need `path`, or `back` / `forward` / `up`"))?;
        go(s, path.to_string(), true)?;
    }
    list_cmd(s, &json!({}))
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let paths: Vec<String> =
        p.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    s.browser.selection = paths;
    Ok(state_json(s))
}

fn favorite(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").map(str::to_string).unwrap_or_else(|| current_dir(s));
    let remove = bool_p(p, "remove").unwrap_or(false);
    let mut prefs = s.prefs.clone();
    let fav = &mut prefs.media_browser.favorites;
    if remove {
        if !fav.contains(&path) {
            return Err(bad("mediaBrowser.favorite", format!("{path} is not a favorite")));
        }
        fav.retain(|f| *f != path);
    } else if !fav.contains(&path) {
        fav.push(path);
    }
    save_prefs(s, prefs)?;
    Ok(json!({"favorites": s.prefs.media_browser.favorites}))
}

fn settings(s: &mut Session, p: &Value) -> Result<Value> {
    let mut prefs = s.prefs.clone();
    let mb = &mut prefs.media_browser;
    let mut filter = None;
    if let Some(v) = str_p(p, "fileTypes") {
        let v = v.trim().trim_start_matches('.').to_ascii_lowercase();
        if !FILE_TYPES.iter().any(|f| f.0 == v) && !extensions().contains(&v.as_str()) {
            return Err(bad("mediaBrowser.settings", format!("unknown file type `{v}`")));
        }
        mb.file_types.clone_from(&v);
        filter = Some(v);
    }
    if let Some(v) = str_p(p, "view") {
        mb.view = match v.to_ascii_lowercase().as_str() {
            "list" => "list".into(),
            "thumbnails" | "thumbnail" | "icon" => "thumbnails".into(),
            _ => return Err(bad("mediaBrowser.settings", "view is `list` or `thumbnails`")),
        };
    }
    if let Some(a) = p.get("columns").and_then(Value::as_array) {
        let mut cols = vec!["Name".to_string()];
        for c in a.iter().filter_map(Value::as_str) {
            let c = ALL_COLUMNS.iter().find(|x| x.eq_ignore_ascii_case(c)).ok_or_else(|| bad("mediaBrowser.settings", format!("unknown column `{c}`")))?;
            if !cols.iter().any(|x| x == c) {
                cols.push(c.to_string());
            }
        }
        mb.columns = cols;
    }
    if bool_p(p, "resetColumnWidths").unwrap_or(false) {
        mb.column_widths.clear();
    }
    if let Some(o) = p.get("columnWidths").and_then(Value::as_object) {
        for (c, w) in o {
            let c = ALL_COLUMNS.iter().find(|x| x.eq_ignore_ascii_case(c)).ok_or_else(|| bad("mediaBrowser.settings", format!("unknown column `{c}`")))?;
            let w = w.as_f64().filter(|w| w.is_finite()).ok_or_else(|| bad("mediaBrowser.settings", format!("width of `{c}` is not a number")))?;
            mb.column_widths.insert(c.to_string(), (w as f32).clamp(30.0, 800.0));
        }
    }
    if let Some(v) = bool_p(p, "importAsImageSequence") {
        mb.import_as_image_sequence = v;
    }
    if let Some(v) = bool_p(p, "hoverScrub") {
        mb.hover_scrub = v;
    }
    if let Some(v) = f64_p(p, "thumbnailSize") {
        mb.thumbnail_size = (v as f32).clamp(THUMBNAIL_SIZE_MIN, THUMBNAIL_SIZE_MAX);
    }
    save_prefs(s, prefs)?;
    // Files the new filter hides leave the selection, so Import and Open In Source act only on files the listing shows
    // (folders always show).
    if let Some(filter) = filter {
        s.browser.selection.retain(|path| {
            let name = base_name(path);
            kind_of(&name).is_none_or(|kind| passes(&filter, kind, &name))
        });
    }
    Ok(serde_json::to_value(&s.prefs.media_browser).unwrap_or_default())
}

fn paths_p(s: &Session, p: &Value) -> Vec<String> {
    match p.get("paths").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        None => str_p(p, "path").map(|x| vec![x.to_string()]).unwrap_or_else(|| s.browser.selection.clone()),
    }
}

/// Most folders one import walks, and how deep it goes: a folder import mirrors the tree as bins,
/// and symlinked folders can loop.
const FOLDER_IMPORT_MAX_FOLDERS: usize = 4096;
const FOLDER_IMPORT_MAX_DEPTH: usize = 32;

/// A folder to import as a bin: its name, its files and its sub-folders that hold files.
struct Folder {
    name: String,
    files: Vec<String>,
    /// The first frame of each raw recording of the folder ([`raw_recordings`]); its frames are not in `files`.
    recordings: Vec<String>,
    subs: Vec<Folder>,
}

/// Whether a folder import leaves `path` out: a Premiere project, which brings in all of its
/// sequences. A job's folder holds the project and dozens of its auto-saves beside the media, so a
/// folder import takes the media; a project chosen by itself imports.
fn skipped_in_folder(path: &str) -> bool {
    ext_of(path) == "prproj"
}

/// The message for a folder import that left `n` files out ([`skipped_in_folder`]).
fn skipped_message(dir: &str, n: usize) -> String {
    let projects = if n == 1 { "1 Premiere project".into() } else { format!("{n} Premiere projects") };
    format!("{dir}: {projects} in the folder not imported (choose a project file to import it)")
}

/// Whether the DNG file at `path` says a frame rate, as the frames of a raw recording do and a photo does not.
fn says_frame_rate(services: &dyn Services, path: &str) -> bool {
    services
        .read_file(path)
        .ok()
        .and_then(|bytes| filmcraft_media::still::dng::probe(&base_name(path), &bytes).ok())
        .is_some_and(|(.., info)| info.frame_rate.is_some())
}

/// Takes the frames of each CinemaDNG recording out of a folder's `files` and gives the first frame of each: two or
/// more numbered DNG files of one name whose first says its frame rate. Only that first file is read. DNG files without
/// a rate are photos and stay.
fn raw_recordings(services: &dyn Services, files: &mut Vec<String>) -> Vec<String> {
    use filmcraft_media::sequence::Numbered;
    let mut numbered: Vec<(Numbered, &String)> = files.iter().filter(|f| ext_of(f) == "dng").filter_map(|f| Some((Numbered::parse(f)?, f))).collect();
    numbered.sort_by_cached_key(|(n, _)| (n.prefix.clone(), n.suffix.to_ascii_lowercase(), n.number));
    let mut firsts = Vec::new();
    let mut frames = std::collections::HashSet::new();
    for named_alike in numbered.chunk_by(|(a, _), (b, _)| a.prefix == b.prefix && a.suffix.eq_ignore_ascii_case(&b.suffix)) {
        // numbers written with another width are another run
        let mut rest = named_alike.to_vec();
        while let Some((first, path)) = rest.first().cloned() {
            let (run, other): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(_, p)| *p == path || first.number_of(&base_name(p)).is_some());
            if run.last().is_some_and(|(last, _)| last.number > first.number) && says_frame_rate(services, path) {
                firsts.push(path.clone());
                frames.extend(run.into_iter().map(|(_, p)| p.clone()));
            }
            rest = other;
        }
    }
    files.retain(|f| !frames.contains(f));
    firsts
}

/// What a folder import takes of a folder's files.
#[derive(Clone, Copy)]
struct FolderRules {
    /// Project files are taken too.
    include_projects: bool,
    /// The frames of a raw recording are one clip.
    join_recordings: bool,
}

/// The files the browser shows in `dir` and its sub-folders, as a tree; `None` when the tree
/// holds none (or `budget` folders were walked already). A folder that cannot be listed is added
/// to `errors` rather than silently left out of the import, and `skipped` counts the files left
/// out ([`skipped_in_folder`]).
fn walk_folder(
    services: &dyn Services,
    dir: &str,
    depth: usize,
    budget: &mut usize,
    errors: &mut Vec<String>,
    skipped: &mut usize,
    rules: FolderRules,
) -> Option<Folder> {
    *budget = budget.checked_sub(1)?;
    let entries = match list(services, dir, "all") {
        Ok(entries) => entries,
        Err(e) => {
            errors.push(format!("{dir}: {e}"));
            return None;
        }
    };
    let mut folder = Folder { name: base_name(dir), files: Vec::new(), recordings: Vec::new(), subs: Vec::new() };
    for e in entries {
        if !e.is_dir {
            if skipped_in_folder(&e.path) {
                *skipped += 1;
            } else if rules.include_projects || !crate::project_import::is_project_file(&e.path) {
                folder.files.push(e.path);
            }
        } else if depth < FOLDER_IMPORT_MAX_DEPTH
            && let Some(sub) = walk_folder(services, &e.path, depth + 1, budget, errors, skipped, rules)
        {
            folder.subs.push(sub);
        }
    }
    if rules.join_recordings {
        folder.recordings = raw_recordings(services, &mut folder.files);
    }
    (!folder.files.is_empty() || !folder.recordings.is_empty() || !folder.subs.is_empty()).then_some(folder)
}

/// Add a `file.import` result to the merged one: arrays add up, other values (the Ingest result)
/// are listed.
fn merge_import(out: &mut serde_json::Map<String, Value>, r: Value) {
    let Value::Object(r) = r else { return };
    for (k, v) in r {
        let slot = out.entry(k).or_insert_with(|| json!([]));
        let Value::Array(all) = slot else { continue };
        match v {
            Value::Null => {}
            Value::Array(a) => all.extend(a),
            other => all.push(other),
        }
    }
}

/// Run `file.import` and merge its result; a failure becomes an error of the merged result. `sequences`: each file is
/// the first frame of an image sequence.
fn import_into(s: &mut Session, files: &[String], sequences: bool, bin: Option<u64>, out: &mut serde_json::Map<String, Value>) {
    let mut q = json!({"paths": files, "imageSequence": sequences});
    if let Some(b) = bin {
        q["bin"] = json!(b);
    }
    match s.execute("file.import", q) {
        Ok(r) => merge_import(out, r),
        Err(e) => merge_import(out, json!({"errors": [e.to_string()]})),
    }
}

/// Import a folder as a bin named after it, in `parent`: its files go into the bin, each
/// sub-folder becomes a bin inside it (Premiere's Media Browser keeps the folder structure).
fn import_folder(s: &mut Session, folder: &Folder, parent: Option<u64>, out: &mut serde_json::Map<String, Value>) -> Result<()> {
    let name = folder.name.clone();
    let bin = s.edit("New Bin", |pr, _| Ok(pr.add_bin(&name, parent.map(filmcraft_project::BinId))))?;
    merge_import(out, json!({"bins": [bin.0]}));
    if !folder.files.is_empty() {
        import_into(s, &folder.files, false, Some(bin.0), out);
    }
    if !folder.recordings.is_empty() {
        import_into(s, &folder.recordings, true, Some(bin.0), out);
    }
    // recursion as deep as the walk went, which is bounded
    for sub in &folder.subs {
        import_folder(s, sub, Some(bin.0), out)?;
    }
    Ok(())
}

/// `mediaBrowser.import {paths?, bin?, imageSequence?}`: imports files. A folder becomes a bin
/// named after it (in `bin`) holding its files, and each sub-folder a bin inside that, as in
/// Premiere; the result then also lists the new `bins`. With Ingest off, the frames of a CinemaDNG recording in a folder are one clip. Premiere projects in a folder are left out
/// and counted in `errors`; a project given by itself imports. Import as Image Sequence takes the first
/// image instead, and any project, timeline document or caption file given with it imports as
/// itself. `includeProjects: false` is used by drags, which carry media clips.
fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let paths = paths_p(s, p);
    if paths.is_empty() {
        return Err(bad("mediaBrowser.import", "select files in the Media Browser"));
    }
    let label = crate::commands::import_label(&paths);
    let seq = bool_p(p, "imageSequence").unwrap_or(s.prefs.media_browser.import_as_image_sequence);
    let bin = u64_p(p, "bin");
    let include_projects = bool_p(p, "includeProjects").unwrap_or(true);
    // ingest copies single files only: with it on, a recording's frames stay files of their own, so that each is copied
    let rules = FolderRules { include_projects, join_recordings: !s.project.settings.ingest.enabled };
    let mut files = Vec::new();
    let mut folders = Vec::new();
    let mut empty = Vec::new();
    let mut walk_errors = Vec::new();
    let mut budget = FOLDER_IMPORT_MAX_FOLDERS;
    for path in paths {
        let is_dir = matches!(s.services.list_entries(&path), Some(Ok(_))) && kind_of(&path).is_none();
        if !is_dir {
            if include_projects || !crate::project_import::is_project_file(&path) {
                files.push(path);
            }
        } else if seq {
            // an image sequence: the folder's frames, not a document or an unnumbered image beside them
            match list(&*s.services, &path, "all") {
                Ok(entries) => {
                    let skipped = entries.iter().filter(|e| !e.is_dir && skipped_in_folder(&e.path)).count();
                    if skipped > 0 {
                        walk_errors.push(skipped_message(&path, skipped));
                    }
                    let numbered = |e: &Entry| !e.is_dir && filmcraft_media::sequence::Numbered::parse(&e.path).is_some();
                    let frames: Vec<String> = entries.into_iter().filter(numbered).map(|e| e.path).collect();
                    if frames.is_empty() {
                        walk_errors.push(format!("{path}: no numbered images"));
                    }
                    files.extend(frames);
                }
                Err(_) => files.push(path),
            }
        } else {
            let mut skipped = 0;
            match walk_folder(&*s.services, &path, 0, &mut budget, &mut walk_errors, &mut skipped, rules) {
                Some(f) => folders.push(f),
                None => empty.push(path.clone()),
            }
            if skipped > 0 {
                walk_errors.push(skipped_message(&path, skipped));
            }
        }
    }
    // an image sequence imports from its first selected frame only; the documents selected with it
    // import as they are
    if seq {
        let mut framed = false;
        files.retain(|f| is_document(f) || !std::mem::replace(&mut framed, true));
    }
    // folders without media, or with sub-folders that could not be listed: reported alongside
    // whatever did import, not silently skipped
    let folder_errors: Vec<String> = walk_errors.into_iter().chain(empty.iter().map(|e| format!("{e}: no media files"))).collect();
    if folders.is_empty() {
        if files.is_empty() && !folder_errors.is_empty() {
            return Err(bad("mediaBrowser.import", folder_errors.join("; ")));
        }
        let mut q = json!({"paths": files, "imageSequence": seq});
        if let Some(b) = bin {
            q["bin"] = json!(b);
        }
        // named after what was chosen: for an image sequence, `files` holds a frame of the folder
        return match s.one_undo_step(&label, |s| s.execute("file.import", q)) {
            Ok(r) if folder_errors.is_empty() => Ok(r),
            // `file.import`'s result keeps its shape (an Ingest result stays an object); the folder
            // errors are added to its `errors`
            Ok(mut r) => {
                if let Value::Object(m) = &mut r {
                    match m.get_mut("errors") {
                        Some(Value::Array(a)) => a.extend(folder_errors.into_iter().map(Value::String)),
                        _ => {
                            m.insert("errors".into(), json!(folder_errors));
                        }
                    }
                }
                Ok(r)
            }
            Err(e) if folder_errors.is_empty() => Err(e),
            Err(e) => Err(bad("mediaBrowser.import", format!("{e}; {}", folder_errors.join("; ")))),
        };
    }
    let mut out = serde_json::Map::new();
    merge_import(&mut out, json!({"items": [], "errors": folder_errors, "bins": []}));
    s.one_undo_step(&label, |s| {
        if !files.is_empty() {
            import_into(s, &files, false, bin, &mut out);
        }
        for f in &folders {
            import_folder(s, f, bin, &mut out)?;
        }
        Ok(Value::Object(out))
    })
}

/// The project item that already references a file. Items loaded from a project file carry stored
/// paths (relative to it), so the comparison is between the files they resolve to.
pub fn item_for_path(s: &Session, path: &str) -> Option<ItemId> {
    // A path that does not resolve on its own (on Windows, a rooted path without a drive) is
    // compared as given, on both sides.
    let file = |p: &str| crate::doc_path::resolve(p, None).unwrap_or_else(|_| p.to_string());
    let path = file(path);
    s.project
        .items
        .values()
        .find(|i| {
            i.as_media().is_some_and(|m| {
                matches!(&m.media, filmcraft_project::MediaRef::File { path: p }
                    if s.media.follow(p).ok().map(|f| file(&f)).as_deref() == Some(path.as_str()))
            })
        })
        .map(|i| i.id)
}

fn open_in_source(s: &mut Session, p: &Value) -> Result<Value> {
    let path = paths_p(s, p).into_iter().next().ok_or_else(|| bad("mediaBrowser.openInSource", "select a file in the Media Browser"))?;
    let item = match item_for_path(s, &path) {
        Some(i) => i,
        None => {
            let r = import(s, &json!({"paths": [path], "imageSequence": false}))?;
            r["items"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_u64)
                .map(ItemId)
                .ok_or_else(|| bad("mediaBrowser.openInSource", "the file could not be imported"))?
        }
    };
    s.execute("source.open", json!({"item": item.0}))?;
    Ok(json!({"item": item.0}))
}

/// Media properties of a file (cached per path, except a probe the host deferred). Only the
/// container's index is read; a format without a streaming reader is read whole only when small
/// (see [`MediaPool::probe_file`]), so browsing a folder of large AVI or WAV files doesn't read
/// all of them (#157).
///
/// A probe the host defers (the web's `Blob` reads are asynchronous) is not cached as a miss: it
/// is kept in [`BrowserState::pending_probes`] and retried with a backoff, so the web Media
/// Browser does not re-probe a loading file on every repaint. Once the retry cap is reached it is
/// kept as exhausted (a definitive no answer) until Refresh clears the probe caches.
///
/// [`MediaPool::probe_file`]: crate::media_pool::MediaPool::probe_file
pub fn probe(s: &mut Session, path: &str) -> Option<MediaInfo> {
    probe_at(s, path, Instant::now())
}

/// [`probe`] at `now`: a deferred probe waits out its backoff instead of being retried on every
/// call (the web Media Browser probes on every repaint), and one that reached the retry cap is
/// not read again until Refresh.
pub(crate) fn probe_at(s: &mut Session, path: &str, now: Instant) -> Option<MediaInfo> {
    if let Some(v) = s.browser.probes.get(path) {
        return v.clone();
    }
    if let Some(p) = s.browser.pending_probes.get(path) {
        // Exhausted is a definitive no answer, given up; otherwise it is not due before its
        // backoff. Neither reads the file again.
        if p.exhausted || !p.due(now) {
            return None;
        }
    }
    // The pending flag is shared by every read on this thread: take it so only this probe's
    // reads are attributed to it, and put back a flag left by another operation's on every
    // return path.
    let stale = filmcraft_media::pending::take();
    let info = if kind_of(path).is_some_and(|k| matches!(k, "video" | "audio" | "image")) {
        s.media.probe_file(path, &*s.services).ok().map(|src| src.info().clone())
    } else {
        None
    };
    if filmcraft_media::pending::is_set() {
        // Still fetching: no answer yet, so nothing is cached as a miss; the next attempt is
        // scheduled after the backoff. This probe's flag is consumed, and a flag taken from
        // another operation is put back. The reader's missing chunk distinguishes new ranges
        // from cache refills; available bytes remain a fallback for readers without range data.
        let available = filmcraft_media::pending::available_bytes();
        let requested_chunk = filmcraft_media::pending::requested_chunk();
        let _ = filmcraft_media::pending::take();
        if stale {
            filmcraft_media::pending::mark();
        }
        let attempts = {
            let p = s.browser.pending_probes.entry(path.to_string()).or_default();
            p.defer(now, available, requested_chunk);
            p.attempts
        };
        if attempts >= PROBE_RETRY_ATTEMPTS_MAX {
            // Retried long enough: keep the path marked exhausted instead of dropping it, so
            // the next repaint does not restart the retry cycle. Refresh clears the caches.
            if let Some(p) = s.browser.pending_probes.get_mut(path) {
                p.exhausted = true;
                p.retry_at = None;
            }
        }
        return None;
    }
    if stale {
        filmcraft_media::pending::mark();
    }
    s.browser.pending_probes.remove(path);
    s.browser.probes.insert(path.to_string(), info.clone());
    info
}

/// How long until the next retry of a deferred probe, when one is waiting: the web Media Browser
/// asks for a repaint then instead of polling, and arriving data repaints as well, so the retry
/// runs once it is due. `None` when no probe is deferred, and also when every deferred probe is
/// already due (there is nothing to wait for: the next probe call retries them, or they are not
/// shown).
pub fn probe_retry_in(s: &Session) -> Option<Duration> {
    let now = Instant::now();
    // A due probe is either retried this pass or not shown; leaving it out keeps a stale entry
    // from asking for an immediate repaint over and over.
    s.browser
        .pending_probes
        .values()
        .filter(|p| !p.exhausted)
        .filter_map(|p| p.retry_at)
        .map(|t| t.saturating_duration_since(now))
        .filter(|d| !d.is_zero())
        .min()
}

/// At most this many [`probe_background`] threads at once.
const PROBE_THREADS: usize = 4;

/// [`probe`] without blocking: an unknown file is probed on a background thread and `None` is
/// returned until its result is in (big files take seconds to open).
pub fn probe_background(s: &mut Session, path: &str) -> Option<Option<MediaInfo>> {
    collect_probes(s);
    if let Some(v) = s.browser.probes.get(path) {
        return Some(v.clone());
    }
    if cfg!(target_arch = "wasm32") {
        let info = probe(s, path);
        // A deferred read has no answer yet: None asks the caller to come back later. An
        // exhausted probe has given up, so it answers now (no info) and the caller stops
        // scheduling retries for it.
        return match s.browser.pending_probes.get(path) {
            Some(p) if !p.exhausted => None,
            _ => Some(info),
        };
    }
    if !kind_of(path).is_some_and(|k| matches!(k, "video" | "audio" | "image")) {
        return Some(probe(s, path));
    }
    if s.browser.probing.contains(path) || s.browser.probing.len() >= PROBE_THREADS {
        return None;
    }
    let (media, services, results, key) = (s.media.clone(), s.services.clone(), s.browser.probe_results.clone(), path.to_string());
    let run = move || {
        let info =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| media.probe_file(&key, &*services).ok().map(|src| src.info().clone()))).ok().flatten();
        results.lock().unwrap_or_else(PoisonError::into_inner).push((key, info));
    };
    if std::thread::Builder::new().name("filmcraft-browser-probe".into()).spawn(run).is_ok() {
        s.browser.probing.insert(path.to_string());
        None
    } else {
        Some(probe(s, path))
    }
}

/// Caches the results the [`probe_background`] threads have handed back.
fn collect_probes(s: &mut Session) {
    let done = std::mem::take(&mut *s.browser.probe_results.lock().unwrap_or_else(PoisonError::into_inner));
    for (p, info) in done {
        s.browser.probing.remove(&p);
        s.browser.probes.insert(p, info);
    }
}

/// Drops what is cached for `path`, so the next [`probe_background`] reads the file as it is now.
/// `false` while an earlier probe of it is still running, as its result may describe an older file:
/// call again later.
pub fn forget_probe(s: &mut Session, path: &str) -> bool {
    collect_probes(s);
    if s.browser.probing.contains(path) {
        return false;
    }
    s.browser.probes.remove(path);
    true
}

/// The text of a list column for an entry (`probe`: its media properties, when known).
pub fn column_text(e: &Entry, column: &str, probe: Option<&MediaInfo>) -> String {
    match column {
        "Name" => e.name.clone(),
        "Media Type" => {
            if e.is_dir {
                "Folder".into()
            } else {
                format!("{}{}", e.kind[..1].to_uppercase(), &e.kind[1..])
            }
        }
        "Size" => e.size.map(format_size).unwrap_or_default(),
        "Date Modified" => e.modified.map(format_date).unwrap_or_default(),
        "Frame Rate" => probe.and_then(|i| i.video.as_ref()).filter(|_| e.kind == "video").map(|v| format!("{} fps", v.frame_rate.label())).unwrap_or_default(),
        "Media Duration" => probe
            .filter(|_| e.kind != "image")
            .map(|i| {
                let rate = i.video.as_ref().map(|v| v.frame_rate).unwrap_or_default();
                // counted as the file counts its timecode, drop-frame when it does, as the Project panel's column
                filmcraft_time::format_time(i.duration, rate, i.drop_frame_timecode, filmcraft_time::TimeDisplay::Timecode, 48000)
            })
            .unwrap_or_default(),
        "Video Info" => probe.and_then(|i| i.video.as_ref()).map(|v| format!("{} x {}", v.width, v.height)).unwrap_or_default(),
        "Audio Info" => probe.and_then(|i| Some((i.audio()?, i.shown_channels()))).map(|(a, n)| format!("{} Hz - {n} ch", a.sample_rate)).unwrap_or_default(),
        "Video Codec" => probe.and_then(|i| i.video.as_ref()).map(|v| v.codec.clone()).unwrap_or_default(),
        "Audio Codec" => probe.and_then(|i| i.audio()).map(|a| a.codec.clone()).unwrap_or_default(),
        _ => String::new(),
    }
}

/// A byte count as the file lists show it (`2.4 MB`).
pub fn format_size(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.2} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

/// Unix seconds → (proleptic Gregorian year, the same wall-clock instant moved into chrono's range
/// by whole 400-year cycles). The Gregorian calendar repeats every 400 years (146_097 days), so
/// month, day and time of day come from chrono and only the year is carried, which keeps every
/// input exact instead of collapsing out-of-range years to the epoch. `secs` is `u64`, so `days`
/// (≤ `u64::MAX / 86_400`) always fits an `i64`.
fn utc_parts(secs: u64) -> (i64, chrono::NaiveDateTime) {
    use chrono::Datelike;
    let (days, sod) = ((secs / 86_400) as i64, (secs % 86_400) as i64);
    let (cycles, rest) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    // `rest + 719_163` (1970-01-01 is CE day 719_163) is always a valid CE day, and `sod` < 86_400.
    let date = i32::try_from(rest + 719_163).ok().and_then(chrono::NaiveDate::from_num_days_from_ce_opt);
    let time = u32::try_from(sod).ok().and_then(|s| chrono::NaiveTime::from_num_seconds_from_midnight_opt(s, 0));
    match (date, time) {
        (Some(d), Some(t)) => {
            let y = i128::from(d.year()) + i128::from(cycles) * 400;
            (i64::try_from(y).unwrap_or(i64::MAX), d.and_time(t))
        }
        _ => (1970, chrono::NaiveDateTime::default()), // unreachable
    }
}

/// `YYYY-MM-DD HH:MM` (UTC) from Unix seconds. Years far outside chrono's own range are preserved
/// (the old hand-rolled conversion kept them) rather than collapsing to the epoch.
pub fn format_date(secs: u64) -> String {
    let (y, t) = utc_parts(secs);
    // `{:04}` rather than `%Y`, which writes a `+` before years past 9999.
    format!("{y:04}-{}", t.format("%m-%d %H:%M"))
}

fn probe_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("mediaBrowser.probe", "need `path`"))?.to_string();
    let info = probe(s, &path);
    let state = s.browser.pending_probes.get(&path);
    let pending = state.is_some_and(|p| !p.exhausted);
    let exhausted = state.is_some_and(|p| p.exhausted);
    Ok(json!({"path": path, "media": info.is_some(), "pending": pending, "exhausted": exhausted, "info": info}))
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    let c = |id, label, params, run| CommandSpec {
        id,
        label,
        menu: &[],
        shortcut: None,
        params,
        enabled: always,
        run,
        journal: true,
        named: crate::commands::NamedKeys::NONE,
    };
    let q = |id, label, params, run| CommandSpec {
        id,
        label,
        menu: &[],
        shortcut: None,
        params,
        enabled: always,
        run,
        journal: false,
        named: crate::commands::NamedKeys::NONE,
    };
    vec![
        q("mediaBrowser.roots", "Media Browser Locations", "{}", roots),
        q("mediaBrowser.list", "List Directory", r#"{"path":str?,"fileTypes":str?}"#, list_cmd),
        c("mediaBrowser.navigate", "Go to Directory", r#"{"path":str} | {"back":true} | {"forward":true} | {"up":true}"#, navigate),
        c("mediaBrowser.select", "Select Files", r#"{"paths":[str]}"#, select),
        c("mediaBrowser.favorite", "Add to Favorites", r#"{"path":str?,"remove":bool?}"#, favorite),
        c("mediaBrowser.clearRecent", "Clear Recent Directories", "{}", |s, _| {
            let mut prefs = s.prefs.clone();
            prefs.media_browser.recent.clear();
            save_prefs(s, prefs)?;
            Ok(Value::Null)
        }),
        c(
            "mediaBrowser.settings",
            "Media Browser Settings",
            r#"{"fileTypes":"all|video|audio|image|project|caption|<ext>"?,"view":"list|thumbnails"?,"columns":[str]?,"columnWidths":{str:f32}?,"resetColumnWidths":bool?,"importAsImageSequence":bool?,"hoverScrub":bool?,"thumbnailSize":f32?}"#,
            settings,
        ),
        c("mediaBrowser.import", "Import", r#"{"paths":[str]?,"bin":binId?,"imageSequence":bool?,"includeProjects":bool=true}"#, import),
        CommandSpec {
            id: "mediaBrowser.openInSource",
            label: "Open In Source Monitor",
            menu: &[],
            shortcut: None,
            params: r#"{"path":str?}"#,
            enabled: always,
            run: open_in_source,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        q("mediaBrowser.probe", "Media File Properties", r#"{"path":str}"#, probe_cmd),
    ]
}

// ------------------------------------------------------------------------------------ native fs

/// Directory entries through `std::fs` (the desktop host).
pub fn std_list_entries(dir: &str) -> std::io::Result<Vec<DirEntry>> {
    let dir = if dir.is_empty() { "." } else { dir };
    let rd = std::fs::read_dir(dir)?;
    Ok(rd
        .flatten()
        .map(|e| {
            // follow symlinks (aliases to folders show as folders)
            let md = std::fs::metadata(e.path()).ok();
            let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
            DirEntry {
                name: e.file_name().to_string_lossy().to_string(),
                is_dir,
                size: md.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
                modified: md.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
            }
        })
        .collect())
}

/// One file's entry through `std::fs` (the desktop host), following links as a listing does.
pub fn std_file_entry(path: &str) -> std::io::Result<DirEntry> {
    let md = std::fs::metadata(path)?;
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(DirEntry {
        name,
        is_dir: md.is_dir(),
        size: md.is_file().then_some(md.len()),
        modified: md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
    })
}

/// Drives and network locations of the desktop host.
pub fn std_volumes() -> Vec<Volume> {
    let mut v = Vec::new();
    let dir_names = |d: &str| -> Vec<String> {
        std::fs::read_dir(d)
            .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default()
    };
    if cfg!(windows) {
        for l in 'A'..='Z' {
            let p = format!("{l}:\\");
            if std::path::Path::new(&p).exists() {
                v.push(Volume { name: format!("({l}:)"), path: p, kind: VolumeKind::Local });
            }
        }
        return v;
    }
    if cfg!(target_os = "macos") {
        let mut names = dir_names("/Volumes");
        names.sort();
        for n in names {
            v.push(Volume { path: format!("/Volumes/{n}"), name: n, kind: VolumeKind::Local });
        }
        if v.is_empty() {
            v.push(Volume { name: "/".into(), path: "/".into(), kind: VolumeKind::Local });
        }
        if std::path::Path::new("/Network").is_dir() {
            v.push(Volume { name: "Network".into(), path: "/Network".into(), kind: VolumeKind::Network });
        }
        return v;
    }
    v.push(Volume { name: "/".into(), path: "/".into(), kind: VolumeKind::Local });
    for base in ["/media", "/mnt", "/run/media"] {
        for n in dir_names(base) {
            let p = format!("{base}/{n}");
            // /media/<user>/<volume>
            let inner = dir_names(&p);
            if base != "/mnt" && !inner.is_empty() {
                for m in inner {
                    v.push(Volume { path: format!("{p}/{m}"), name: m, kind: VolumeKind::Local });
                }
            } else {
                v.push(Volume { name: n, path: p, kind: VolumeKind::Local });
            }
        }
    }
    v
}

/// The desktop user's home directory. Windows prefers `USERPROFILE`: shells like Git Bash set
/// `HOME` to a Unix-style path (`/c/Users/…`) that native file APIs cannot open.
pub fn std_home_dir() -> Option<String> {
    let vars = if cfg!(windows) { ["USERPROFILE", "HOME"] } else { ["HOME", "USERPROFILE"] };
    vars.iter().find_map(|v| std::env::var(v).ok().filter(|h| !h.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_date_is_utc_minutes() {
        // Pinned against the previous hand-rolled civil-from-days output.
        assert_eq!(format_date(0), "1970-01-01 00:00");
        assert_eq!(format_date(951_782_400), "2000-02-29 00:00");
        assert_eq!(format_date(1_709_164_800), "2024-02-29 00:00");
        assert_eq!(format_date(1_790_775_907), "2026-09-30 13:45");
        // Years past 9999 keep the plain zero-padded year (no `+`).
        assert_eq!(format_date(253_402_300_800), "10000-01-01 00:00");
        // Values far beyond chrono's own range are preserved (the old hand-rolled civil-from-days
        // kept them); they must not collapse to the epoch (reviewer FredApps).
        assert_eq!(format_date(10_000_000_000_000), "318857-05-20 17:46");
        assert_eq!(format_date(u64::MAX), "584554051223-11-09 07:00");
    }
}
