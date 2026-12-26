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
}

impl SavedScan {
    fn from_report(r: ScanReport) -> SavedScan {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        SavedScan {
            plugins: r.plugins,
            failures: r.failures.into_iter().map(|(p, why)| (p.to_string_lossy().into_owned(), why)).collect(),
            folders: r.folders.into_iter().map(|(f, p)| (f, p.to_string_lossy().into_owned())).collect(),
            scanned_at: now,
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

fn write_cache(dir: &Path, scan: &SavedScan) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = dir.join(CACHE_FILE);
        let text = match serde_json::to_string_pretty(scan) {
            Ok(t) => t,
            Err(e) => return log::warn!("audio plug-ins: {e}"),
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
            log::warn!("audio plug-ins: cannot save {}: {e}", path.display());
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (dir, scan);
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
struct ScanTurn;

impl ScanTurn {
    fn take() -> Option<ScanTurn> {
        use std::sync::atomic::Ordering;
        SCANNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok().then_some(ScanTurn)
    }
}

impl Drop for ScanTurn {
    fn drop(&mut self) {
        SCANNING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Scans `folders` (the host's standard folders when empty), publishes the result and saves it
/// in `dir` when given. Without a host, nothing is found. The folders are read a format at a
/// time; `each` hears of every format before its folders are read (its index, the count, it).
fn scan_with(folders: &[(PluginFormat, PathBuf)], dir: Option<&Path>, each: &dyn Fn(usize, usize, PluginFormat)) -> SavedScan {
    let Some(host) = filmcraft_render::plugins::host() else {
        return SavedScan::default();
    };
    let folders = if folders.is_empty() { host.default_folders() } else { folders.to_vec() };
    let mut formats: Vec<PluginFormat> = folders.iter().map(|f| f.0).collect();
    formats.sort();
    formats.dedup();
    let mut report = ScanReport { folders: folders.clone(), ..ScanReport::default() };
    for (i, format) in formats.iter().enumerate() {
        each(i, formats.len(), *format);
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
    let scan = SavedScan::from_report(report);
    if let Some(dir) = dir {
        write_cache(dir, &scan);
    }
    publish(scan.clone());
    scan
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
    scan_with(folders, dir, &|_, _, _| {})
}

/// At start-up: the saved list, then (when `rescan`) a fresh scan on a background thread.
pub(crate) fn start(dir: &Path, rescan: bool) {
    if !available() {
        return;
    }
    if let Some(saved) = read_cache(dir) {
        publish(saved);
    }
    if rescan {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = dir.to_path_buf();
            let Some(turn) = ScanTurn::take() else { return };
            let spawned = std::thread::Builder::new().name("audio-plugin-scan".into()).spawn(move || {
                let _turn = turn;
                let found = scan_with(&[], Some(&dir), &|_, _, _| {});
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
    })
}

/// The plug-in effects the open project uses that cannot run here, with the reason.
fn missing_in_project(s: &Session) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in s.project.sequences() {
        let Some(q) = item.as_sequence() else { continue };
        let clip_fx = q.all_tracks().flat_map(|t| t.items.iter()).flat_map(|c| c.effects.iter());
        let track_fx = q.all_tracks().flat_map(|t| t.effects.iter());
        for e in clip_fx.chain(track_fx) {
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
    let dir = s.prefs_path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
    if p.get("background").and_then(Value::as_bool) == Some(true) {
        return start_job(s, folders, dir);
    }
    let found = scan(&folders, dir.as_deref());
    Ok(scan_json(&found))
}

/// What a finished scan job says.
pub fn found_text(scan: &SavedScan) -> String {
    match scan.failures.len() {
        0 => format!("Audio plug-ins found: {}.", scan.plugins.len()),
        n => format!("Audio plug-ins found: {}; {n} plug-in file(s) could not be read.", scan.plugins.len()),
    }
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
        let job = crate::Job::new(id, "Scan audio plug-ins".into(), crate::JobKind::Other);
        let worker = job.clone();
        let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), move || {
            let _turn = turn;
            let progress = &worker.progress;
            let found = scan_with(&folders, dir.as_deref(), &|i, n, format| {
                progress.total.store(n as u64, Ordering::Relaxed);
                progress.done.store(i as u64, Ordering::Relaxed);
                *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("Scanning the {} folders", format.name());
            });
            progress.done.store(progress.total.load(Ordering::Relaxed), Ordering::Relaxed);
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = found_text(&found);
            *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(Default::default()));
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
