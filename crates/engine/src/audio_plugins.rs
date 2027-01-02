//! Third-party audio effect plug-ins (VST3, CLAP, LV2): scanning the plug-in folders, the list the
//! Effects panel shows, and the saved result of the last scan (`docs/audio-plugins.md`).
//!
//! The engine does not load plug-ins itself: it asks the host the app installed
//! ([`filmcraft_render::plugins::host`]). The list of found plug-ins is kept in
//! [`filmcraft_project::plugin`] (process-wide) and saved to `audio-plugins.json` in the data
//! directory, so the next start has it without scanning; with Settings ▸ Plugins ▸ "Scan the
//! plug-in folders at every startup" on, start-up scans again in the background.
//!
//! `plugins.scan` waits for the scan (for automation); with `"background": true` it starts a job
//! instead (the Rescan buttons), which reports the folder it is in and ends with the count found.
//! One scan runs at a time.

use std::path::{Path, PathBuf};

use filmcraft_project::plugin::{self, PluginDescriptor, PluginFormat};
use filmcraft_render::plugins::ScanReport;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad};
use crate::{Result, Session};

#[path = "audio_plugins_marker.rs"]
pub(crate) mod marker;

/// The saved scan, in the data directory.
pub const CACHE_FILE: &str = "audio-plugins.json";

/// The label of the background job a rescan runs as (the status bar names it by this).
pub const SCAN_JOB: &str = "Scan audio plug-ins";

/// What `audio-plugins.json` holds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedScan {
    pub plugins: Vec<PluginDescriptor>,
    /// Bundles that could not be read, with the reason.
    pub failures: Vec<(String, String)>,
    /// The folders that were scanned, as `(format, path)`.
    pub folders: Vec<(PluginFormat, String)>,
    /// Seconds since the Unix epoch.
    pub scanned_at: u64,
    /// Whether this scan was saved to `audio-plugins.json` (not saved: the next start without a
    /// scan restores the previous list).
    #[serde(skip)]
    pub saved: bool,
    /// Why saving it failed.
    #[serde(skip)]
    pub save_error: Option<String>,
}

impl SavedScan {
    fn from_report(r: ScanReport) -> SavedScan {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        SavedScan {
            plugins: r.plugins,
            failures: r.failures.into_iter().map(|(p, why)| (p.to_string_lossy().into_owned(), why)).collect(),
            folders: r.folders.into_iter().map(|(f, p)| (f, p.to_string_lossy().into_owned())).collect(),
            scanned_at: now,
            saved: false,
            save_error: None,
        }
    }
}

fn last() -> &'static std::sync::Mutex<SavedScan> {
    static L: std::sync::OnceLock<std::sync::Mutex<SavedScan>> = std::sync::OnceLock::new();
    L.get_or_init(Default::default)
}

/// The last scan (or the saved one read at start-up).
pub fn last_scan() -> SavedScan {
    last().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Finished scan jobs' results until [`take_job_scan`] takes them, each with its job's progress
/// (the job itself, in any session: job ids are only unique within one), oldest first.
type JobScans = Vec<(std::sync::Weak<filmcraft_export::Progress>, SavedScan)>;

fn job_scans() -> &'static std::sync::Mutex<JobScans> {
    static J: std::sync::OnceLock<std::sync::Mutex<JobScans>> = std::sync::OnceLock::new();
    J.get_or_init(Default::default)
}

/// What the scan job with this progress found (once it has finished; taken, so asked once): its
/// own result, not [`last_scan`], which a later scan may have replaced meanwhile. `None` when it
/// is not kept (taken already, or dropped as one of the oldest of many nobody asked for).
pub fn take_job_scan(progress: &std::sync::Arc<filmcraft_export::Progress>) -> Option<SavedScan> {
    let mut j = job_scans().lock().unwrap_or_else(|e| e.into_inner());
    let at = j.iter().position(|(p, _)| std::ptr::eq(p.as_ptr(), std::sync::Arc::as_ptr(progress)) && p.strong_count() > 0)?;
    Some(j.remove(at).1)
}

/// Whether this build can host plug-ins (an app installed a host).
pub fn available() -> bool {
    filmcraft_render::plugins::host().is_some()
}

/// The formats this build hosts.
pub fn formats() -> Vec<PluginFormat> {
    filmcraft_render::plugins::host().map(|h| h.formats()).unwrap_or_default()
}

fn publish(scan: SavedScan) {
    plugin::set_scanned(scan.plugins.clone());
    *last().lock().unwrap_or_else(|e| e.into_inner()) = scan;
}

/// Saves `scan` as `dir`'s `audio-plugins.json`, or says why it could not.
pub(crate) fn write_cache(dir: &Path, scan: &SavedScan) -> std::result::Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = dir.join(CACHE_FILE);
        let text = serde_json::to_string_pretty(scan).map_err(|e| e.to_string())?;
        // a name no other writer uses (another FilmCraft process, or a CLI run, may save at once):
        // each renames a whole file of its own into place, so the file is always one whole scan
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // a list the next start would refuse to read does not replace the one it can
        if text.len() as u64 > MAX_CACHE {
            return Err(format!("cannot save {}: the list is {} bytes, over the {MAX_CACHE} byte limit a start reads", path.display(), text.len()));
        }
        let tmp = path.with_extension(format!("json.{}-{n}.tmp", std::process::id()));
        // the data folder may not exist yet (a first run, a CLI `--data-dir`)
        std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&tmp, text)).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot save {}: {e}", path.display())
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (dir, scan);
        Ok(())
    }
}

/// What the saved list is now (a hash of its bytes; `None` when there is none, or it cannot be
/// read): a scan compares it with what it was when the scan started before replacing it.
fn cache_fingerprint(dir: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let bytes = filmcraft_media::reader::read_regular_file_bounded(&dir.join(CACHE_FILE), MAX_CACHE).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    Some(h.finish())
}

/// The file the processes saving a plug-in list in one data folder take turns with
/// ([`commit_cache`]).
pub const LOCK_FILE: &str = "audio-plugins.lock";

/// Puts back the list a cancelled scan had partly replaced: `previous`, or no list. Only while
/// the saved one is still this scan's (`ours`).
fn restore_cache(dir: &Path, previous: Option<&[u8]>, ours: Option<u64>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = dir.join(CACHE_FILE);
        let restored = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE)).and_then(|lock| {
            lock.lock()?;
            if cache_fingerprint(dir) != ours {
                return Ok(());
            }
            match previous {
                Some(bytes) => {
                    let tmp = path.with_extension(format!("json.{}-restore.tmp", std::process::id()));
                    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path))
                }
                None => std::fs::remove_file(&path),
            }
        });
        if let Err(e) = restored {
            log::warn!("audio plug-ins: cannot put back {}: {e}", path.display());
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (dir, previous, ours);
    }
}

/// What is saved while a scan runs: the formats read so far, and for those still to read
/// (`to_read`) what the previous list had.
fn partial(report: &ScanReport, previous: Option<&SavedScan>, to_read: &[PluginFormat]) -> SavedScan {
    let mut scan = SavedScan::from_report(report.clone());
    if let Some(previous) = previous {
        scan.plugins.extend(previous.plugins.iter().filter(|p| to_read.contains(&p.format)).cloned());
    }
    scan
}

/// Saves `scan` in place of the list that was there when it started (`before`,
/// [`cache_fingerprint`]): under an exclusive lock on [`LOCK_FILE`], which every process saving
/// there takes for the comparison and the replacement, so a list another process saved meanwhile
/// is never replaced by this older scan. That case is an error, and nothing is written.
fn commit_cache(dir: &Path, scan: &SavedScan, before: Option<u64>) -> std::result::Result<Option<u64>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let lock_path = dir.join(LOCK_FILE);
        let lock = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path))
            .map_err(|e| format!("cannot save {} (its lock {}): {e}", dir.join(CACHE_FILE).display(), lock_path.display()))?;
        // held until `lock` is dropped (closed), at the end of this function
        lock.lock().map_err(|e| format!("cannot save {} (its lock {}): {e}", dir.join(CACHE_FILE).display(), lock_path.display()))?;
        if cache_fingerprint(dir) != before {
            return Err(format!("another FilmCraft saved a plug-in list in {} while this scan ran; this scan's list was not saved over it", dir.display()));
        }
        write_cache(dir, scan)?;
        Ok(cache_fingerprint(dir))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = before;
        write_cache(dir, scan)?;
        Ok(None)
    }
}

/// Largest saved scan read.
const MAX_CACHE: u64 = 64 << 20;

fn read_cache(dir: &Path) -> Option<SavedScan> {
    let path = dir.join(CACHE_FILE);
    // a regular file, read up to the limit (a named pipe there would block startup)
    let bytes = filmcraft_media::reader::read_regular_file_bounded(&path, MAX_CACHE).ok()?;
    serde_json::from_slice(&bytes).map_err(|e| log::warn!("audio plug-ins: {}: {e}", path.display())).ok()
}

/// Set while a scan runs (one at a time: two would race to publish and save).
static SCANNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a scan is running.
pub fn scanning() -> bool {
    SCANNING.load(std::sync::atomic::Ordering::Acquire)
}

/// Holds [`SCANNING`] for one scan.
pub(crate) struct ScanTurn;

impl ScanTurn {
    pub(crate) fn take() -> Option<ScanTurn> {
        use std::sync::atomic::Ordering;
        SCANNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok().then(|| ScanTurn)
    }
}

impl Drop for ScanTurn {
    fn drop(&mut self) {
        SCANNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Scans `folders` (the host's standard folders when empty), publishes the result and saves it
/// in `dir` when given. Without a host, nothing is found. The folders are read a format at a
/// time, each one's results saved as it ends (so a crash later in the scan keeps them), and the
/// file being read is noted ([`marker`]), so a file that crashed a scan is left alone by the next;
/// `each` hears of every format before its folders are read (its index, the count, it) and
/// answers whether to go on. `None`: it said stop (cancelled), and nothing was saved or published.
pub(crate) fn scan_with(folders: &[(PluginFormat, PathBuf)], dir: Option<&Path>, each: &dyn Fn(usize, usize, PluginFormat) -> bool) -> Option<SavedScan> {
    let Some(host) = filmcraft_render::plugins::host() else {
        return Some(SavedScan::default());
    };
    let folders = if folders.is_empty() { host.default_folders() } else { folders.to_vec() };
    // the saved list this scan replaces: another process (the app and a CLI run share the data
    // folder) may save its own scan meanwhile, which this one does not then overwrite
    let mut replaces = dir.map(cache_fingerprint);
    // what a cancelled scan puts back, and what stands in for formats not yet read
    let previous_bytes = dir.and_then(|d| filmcraft_media::reader::read_regular_file_bounded(&d.join(CACHE_FILE), MAX_CACHE).ok());
    let previous = dir.and_then(read_cache);
    let mut saved_part = false;
    let mut watch = dir.map(marker::Marker::open);
    let cancel = |saved_part: bool, ours: Option<Option<u64>>| {
        if saved_part && let (Some(dir), Some(ours)) = (dir, ours) {
            restore_cache(dir, previous_bytes.as_deref(), ours);
        }
    };
    let mut formats: Vec<PluginFormat> = folders.iter().map(|f| f.0).collect();
    formats.sort();
    formats.dedup();
    let mut report = ScanReport { folders: folders.clone(), ..ScanReport::default() };
    for (i, format) in formats.iter().enumerate() {
        // between host calls only: a native scan running is never interrupted
        if !each(i, formats.len(), *format) {
            cancel(saved_part, replaces);
            return None;
        }
        let of_format: Vec<(PluginFormat, PathBuf)> = folders.iter().filter(|f| f.0 == *format).cloned().collect();
        let part = match watch.as_mut() {
            Some(watch) => host.scan_watched(&of_format, watch),
            None => host.scan(&of_format),
        };
        for p in part.plugins {
            // a plug-in found through two folders (a link) is listed once
            if !report.plugins.iter().any(|q| q.format == p.format && q.uid == p.uid) {
                report.plugins.push(p);
            }
        }
        report.failures.extend(part.failures);
        // (the last format is saved with the finished scan)
        if let (Some(dir), Some(before)) = (dir, replaces)
            && i + 1 < formats.len()
        {
            match commit_cache(dir, &partial(&report, previous.as_ref(), &formats[i + 1..]), before) {
                Ok(now) => {
                    replaces = Some(now);
                    saved_part = true;
                }
                Err(e) => log::warn!("audio plug-ins: {e}"),
            }
        }
    }
    if let Some(last) = formats.last()
        && !each(formats.len(), formats.len(), *last)
    {
        cancel(saved_part, replaces);
        return None;
    }
    let mut scan = SavedScan::from_report(report);
    if let Some(dir) = dir {
        let written = match replaces {
            Some(before) => commit_cache(dir, &scan, before).map(|_| ()),
            None => write_cache(dir, &scan),
        };
        match written {
            Ok(()) => scan.saved = true,
            Err(e) => {
                log::warn!("audio plug-ins: {e}");
                scan.save_error = Some(e);
            }
        }
    }
    publish(scan.clone());
    Some(scan)
}

/// Scans `folders` (the host's standard folders when empty), publishes the result and saves it
/// in `dir` when given, waiting for another scan to end first. Without a host, nothing is found.
pub fn scan(folders: &[(PluginFormat, PathBuf)], dir: Option<&Path>) -> SavedScan {
    let _turn = loop {
        match ScanTurn::take() {
            Some(t) => break t,
            None => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    };
    scan_with(folders, dir, &|_, _, _| true).unwrap_or_default()
}

/// A saved scan as this process may use it: an entry is kept only when its path names, from
/// here, the library the scan found: absolute and canonical (links resolved, on Windows too:
/// [`filmcraft_render::plugins::canonical_path`], as the scan saves them), so a relative path read
/// from another working directory, one through another folder, or one whose folder was redirected
/// through a link since the scan, never names another file.
/// The others are listed as failures (rescan to find them again).
fn validated(mut scan: SavedScan) -> SavedScan {
    let same_library = |p: &PluginDescriptor| {
        if p.format == PluginFormat::AudioUnit {
            return true; // the system's registry finds them, not a path
        }
        let path = Path::new(&p.path);
        if !path.is_absolute() {
            return false;
        }
        filmcraft_render::plugins::canonical_path(path).is_ok_and(|c| c == path)
    };
    let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut scan.plugins).into_iter().partition(|p| same_library(p));
    scan.plugins = kept;
    for p in dropped {
        scan.failures.push((p.path.clone(), format!("{} ({}): not where the saved scan found it; rescan the plug-in folders", p.name, p.format.name())));
    }
    scan.saved = true;
    scan
}

/// The data directory scans are saved in, when no session's preferences name one (the CLI).
pub(crate) fn data_dir() -> &'static std::sync::Mutex<Option<PathBuf>> {
    static D: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> = std::sync::OnceLock::new();
    D.get_or_init(Default::default)
}

/// Uses the plug-ins last scanned into `dir` without scanning (the CLI, which has no start-up
/// scan): only scanned plug-ins run, so without this a project's plug-ins would pass through.
/// Later `plugins.scan` calls save there.
pub fn use_saved(dir: &Path) {
    if !available() {
        return;
    }
    *data_dir().lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
    if let Some(saved) = read_cache(dir) {
        publish(validated(saved));
    }
}

/// At start-up: the saved list, then (when `rescan`) a fresh scan on a background thread.
pub(crate) fn start(dir: &Path, rescan: bool) {
    if !available() {
        return;
    }
    if let Some(saved) = read_cache(dir) {
        publish(validated(saved));
    }
    if rescan {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = dir.to_path_buf();
            let Some(turn) = ScanTurn::take() else { return };
            let spawned = std::thread::Builder::new().name("audio-plugin-scan".into()).spawn(move || {
                let _turn = turn;
                let found = scan_with(&[], Some(&dir), &|_, _, _| true).unwrap_or_default();
                log::info!("audio plug-ins: {} found at start-up", found.plugins.len());
            });
            if let Err(e) = spawned {
                log::warn!("audio plug-ins: cannot scan at start-up: {e}");
            }
        }
    }
}

fn descriptor_json(d: &PluginDescriptor) -> Value {
    json!({
        "effect": d.effect_id(),
        "format": d.format.key(),
        "formatName": d.format.name(),
        "uid": d.uid,
        "name": d.name,
        "vendor": d.vendor,
        "version": d.version,
        "path": d.path,
        "inputs": d.inputs,
        "outputs": d.outputs,
        "params": d.params,
    })
}

fn scan_json(scan: &SavedScan) -> Value {
    json!({
        "available": available(),
        "formats": formats().iter().map(|f| f.key()).collect::<Vec<_>>(),
        "plugins": scan.plugins.iter().map(descriptor_json).collect::<Vec<_>>(),
        "failures": scan.failures.iter().map(|(path, why)| json!({"path": path, "error": why})).collect::<Vec<_>>(),
        "folders": scan.folders.iter().map(|(f, p)| json!({"format": f.key(), "path": p})).collect::<Vec<_>>(),
        "scannedAt": scan.scanned_at,
        // whether the next start restores this list (false: not saved, see `saveError`)
        "saved": scan.saved,
        "saveError": scan.save_error,
    })
}

/// The plug-in effects the open project uses that cannot run here, with the reason.
fn missing_in_project(s: &Session) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in s.project.sequences() {
        let Some(q) = item.as_sequence() else { continue };
        let clip_fx = q.all_tracks().flat_map(|t| t.items.iter()).flat_map(|c| c.effects.iter());
        let track_fx = q.all_tracks().chain(&q.submix_tracks).flat_map(|t| t.effects.iter());
        for e in clip_fx.chain(track_fx).chain(&q.master_effects) {
            if !plugin::is_plugin_id(&e.effect) || !seen.insert(e.effect.clone()) {
                continue;
            }
            if let Some(reason) = plugin::missing_reason(&e.effect, e.plugin.as_deref()) {
                let name = e.plugin.as_ref().map_or_else(|| e.effect.clone(), |d| d.name.clone());
                out.push(json!({"effect": e.effect, "name": name, "reason": reason}));
            }
        }
    }
    out
}

fn parse_folders(p: &Value) -> Result<Vec<(PluginFormat, PathBuf)>> {
    let Some(list) = p.get("folders") else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or_else(|| bad("plugins.scan", "`folders` must be a list of {format, path}"))?;
    list.iter()
        .map(|f| {
            let format = f.get("format").and_then(Value::as_str).and_then(PluginFormat::from_key);
            let path = f.get("path").and_then(Value::as_str).filter(|p| !p.is_empty());
            match (format, path) {
                (Some(format), Some(path)) => Ok((format, PathBuf::from(path))),
                _ => Err(bad("plugins.scan", "each folder needs a `format` (vst3, clap, lv2 or au) and a `path`")),
            }
        })
        .collect()
}

fn run_scan(s: &mut Session, p: &Value) -> Result<Value> {
    if !available() {
        return Err(bad("plugins.scan", "this build cannot host audio plug-ins"));
    }
    let folders = parse_folders(p)?;
    let dir = s.prefs_path.as_deref().and_then(Path::parent).map(Path::to_path_buf).or_else(|| data_dir().lock().unwrap_or_else(|e| e.into_inner()).clone());
    if p.get("background").and_then(Value::as_bool) == Some(true) {
        return start_job(s, folders, dir);
    }
    let found = scan(&folders, dir.as_deref());
    Ok(scan_json(&found))
}

/// What a finished scan job says.
pub fn found_text(scan: &SavedScan) -> String {
    let found = match scan.failures.len() {
        0 => format!("Audio plug-ins found: {}.", scan.plugins.len()),
        n => format!("Audio plug-ins found: {}; {n} plug-in file(s) could not be read.", scan.plugins.len()),
    };
    match &scan.save_error {
        Some(e) => format!("{found} The list was not saved ({e}): the next start without a scan uses the previous one."),
        None => found,
    }
}

/// What an export should say about its plug-in effects that did not run (missing, or the host
/// could not start them): their audio passed through unprocessed. From what its own provider was
/// told while it rendered ([`crate::media_pool::PoolProvider::plugins_passed_through`]), not from
/// the scan as it is afterwards, nor from what other renders running at the same time did.
pub fn export_warnings(passed: &[(String, String)]) -> Vec<String> {
    passed
        .iter()
        .map(|(effect, reason)| {
            if effect.starts_with(filmcraft_render::plugins::OUT_OF_SYNC) {
                format!("an audio plug-in's latency kept changing while it rendered, so part of its audio may be out of sync: {reason}")
            } else {
                format!("an audio plug-in did not run, its audio passed through unprocessed: {reason}")
            }
        })
        .collect()
}

/// Starts the scan as a job on its own thread (`{"job": id}`).
fn start_job(s: &mut Session, folders: Vec<(PluginFormat, PathBuf)>, dir: Option<PathBuf>) -> Result<Value> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, folders, dir);
        Err(bad("plugins.scan", "this build cannot host audio plug-ins"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::Ordering;
        let turn = ScanTurn::take().ok_or_else(|| bad("plugins.scan", "the plug-in folders are being scanned already"))?;
        let id = s.next_job_id();
        let job = crate::Job::new(id, SCAN_JOB.into(), crate::JobKind::Other);
        let worker = job.clone();
        let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), move || {
            let _turn = turn;
            let progress = &worker.progress;
            let found = scan_with(&folders, dir.as_deref(), &|i, n, format| {
                if progress.cancel.load(Ordering::Acquire) {
                    return false;
                }
                progress.total.store(n as u64, Ordering::Relaxed);
                progress.done.store(i as u64, Ordering::Relaxed);
                if i < n {
                    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("Scanning the {} folders", format.name());
                }
                true
            });
            let Some(found) = found else {
                // the list in use and the saved one stay as they were
                *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Cancelled".into();
                *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err("cancelled".into()));
                progress.finished.store(true, Ordering::Release);
                return;
            };
            progress.done.store(progress.total.load(Ordering::Relaxed), Ordering::Relaxed);
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = found_text(&found);
            {
                let mut j = job_scans().lock().unwrap_or_else(|e| e.into_inner());
                // results nobody can ask for any more (their job is gone), then the oldest past 16
                j.retain(|(p, _)| p.strong_count() > 0);
                if j.len() >= 16 {
                    j.remove(0);
                }
                j.push((std::sync::Arc::downgrade(progress), found.clone()));
            }
            let warnings = found.save_error.iter().map(|e| format!("the plug-in list was not saved: {e}")).collect();
            *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(filmcraft_export::Report { warnings, ..Default::default() }));
            progress.finished.store(true, Ordering::Release);
        });
        std::thread::Builder::new().name("audio-plugin-scan".into()).spawn(run).map_err(|e| bad("plugins.scan", e.to_string()))?;
        s.jobs.push(job);
        Ok(json!({"job": id}))
    }
}

fn list(s: &mut Session, _p: &Value) -> Result<Value> {
    let mut v = scan_json(&last_scan());
    // what the registry holds now (a scan in the background may have replaced the list)
    v["plugins"] = Value::Array(plugin::scanned().iter().map(descriptor_json).collect());
    v["missing"] = Value::Array(missing_in_project(s));
    v["scanAtStartup"] = json!(s.prefs.plugins.scan_at_startup);
    Ok(v)
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "plugins.scan",
            label: "Rescan Audio Plug-ins",
            menu: &[],
            shortcut: None,
            params: r#"{"folders":[{"format":"vst3"|"clap"|"lv2"|"au","path":str}]?,"background":bool?}"#,
            enabled: always,
            run: run_scan,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: "plugins.list",
            label: "List Audio Plug-ins",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: list,
            journal: false,
            named: NamedKeys::NONE,
        },
    ]
}
