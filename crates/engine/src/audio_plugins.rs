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
        let tmp = path.with_extension(format!("json.{}-{n}.tmp", std::process::id()));
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| {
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

/// Largest saved scan read.
const MAX_CACHE: u64 = 64 << 20;

fn read_cache(dir: &Path) -> Option<SavedScan> {
    let path = dir.join(CACHE_FILE);
    let len = std::fs::metadata(&path).ok()?.len();
    if len > MAX_CACHE {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&text).map_err(|e| log::warn!("audio plug-ins: {}: {e}", path.display())).ok()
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
/// time; `each` hears of every format before its folders are read (its index, the count, it) and
/// answers whether to go on. `None`: it said stop (cancelled), and nothing was saved or published.
pub(crate) fn scan_with(folders: &[(PluginFormat, PathBuf)], dir: Option<&Path>, each: &dyn Fn(usize, usize, PluginFormat) -> bool) -> Option<SavedScan> {
    let Some(host) = filmcraft_render::plugins::host() else {
        return Some(SavedScan::default());
    };
    let folders = if folders.is_empty() { host.default_folders() } else { folders.to_vec() };
    let mut formats: Vec<PluginFormat> = folders.iter().map(|f| f.0).collect();
    formats.sort();
    formats.dedup();
    let mut report = ScanReport { folders: folders.clone(), ..ScanReport::default() };
    for (i, format) in formats.iter().enumerate() {
        // between host calls only: a native scan running is never interrupted
        if !each(i, formats.len(), *format) {
            return None;
        }
        let of_format: Vec<(PluginFormat, PathBuf)> = folders.iter().filter(|f| f.0 == *format).cloned().collect();
        let part = host.scan(&of_format);
        for p in part.plugins {
            // a plug-in found through two folders (a link) is listed once
            if !report.plugins.iter().any(|q| q.format == p.format && q.uid == p.uid) {
                report.plugins.push(p);
            }
        }
        report.failures.extend(part.failures);
    }
    if let Some(last) = formats.last()
        && !each(formats.len(), formats.len(), *last)
    {
        return None;
    }
    let mut scan = SavedScan::from_report(report);
    if let Some(dir) = dir {
        match write_cache(dir, &scan) {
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
/// here, the library the scan found: absolute and canonical (links resolved; on Windows
/// absolute), so a relative path read from another working directory never names another file.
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
        if cfg!(windows) { path.exists() } else { std::fs::canonicalize(path).is_ok_and(|c| c == path) }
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
/// could not start them): their audio passed through unprocessed. From what the render's own
/// chains did since `mark` ([`filmcraft_render::plugins::outcome_mark`]), not from the scan as
/// it is afterwards: a rescan during the export changes nothing in what it reports. Limited to the
/// effects of the sequence, its submixes and Mix, and the sequences nested in it (another render
/// running at the same time does not add its own).
pub fn export_warnings(project: &filmcraft_project::Project, seq: filmcraft_project::ItemId, mark: u64) -> Vec<String> {
    let used = plugin_effects_of(project, seq);
    filmcraft_render::plugins::passed_through_since(mark)
        .into_iter()
        .filter(|(id, _)| used.contains(id))
        .map(|(_, reason)| format!("an audio plug-in did not run, its audio passed through unprocessed: {reason}"))
        .collect()
}

/// The enabled plug-in effect ids of `seq`, its submixes and Mix, and the sequences nested in it.
fn plugin_effects_of(project: &filmcraft_project::Project, seq: filmcraft_project::ItemId) -> std::collections::HashSet<String> {
    let mut seen_fx = std::collections::HashSet::new();
    let mut seen_seq = std::collections::HashSet::new();
    let mut todo = vec![seq];
    while let Some(id) = todo.pop() {
        if !seen_seq.insert(id) {
            continue;
        }
        let Some(q) = project.sequence(id) else { continue };
        todo.extend(q.all_tracks().flat_map(|t| t.items.iter()).map(|c| c.item));
        let clip_fx = q.all_tracks().flat_map(|t| t.items.iter()).filter(|c| c.enabled).flat_map(|c| c.effects.iter());
        let track_fx = q.all_tracks().chain(&q.submix_tracks).flat_map(|t| t.effects.iter());
        for e in clip_fx.chain(track_fx).chain(&q.master_effects) {
            if e.enabled && plugin::is_plugin_id(&e.effect) {
                seen_fx.insert(e.effect.clone());
            }
        }
    }
    seen_fx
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
