//! Third-party audio effect plug-ins (VST3, CLAP, LV2): scanning the plug-in folders, the list the
//! Effects panel shows, and the saved result of the last scan (`docs/audio-plugins.md`).
//!
//! The engine does not load plug-ins itself: it asks the host the app installed
//! ([`filmcraft_render::plugins::host`]). The list of found plug-ins is kept in
//! [`filmcraft_project::plugin`] (process-wide) and saved to `audio-plugins.json` in the data
//! directory, so the next start has it without scanning; with Settings ▸ Plugins ▸ "Scan the
//! plug-in folders at every startup" on, start-up scans again in the background.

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

/// Scans `folders` (the host's standard folders when empty), publishes the result and saves it
/// in `dir` when given. Without a host, nothing is found.
pub fn scan(folders: &[(PluginFormat, PathBuf)], dir: Option<&Path>) -> SavedScan {
    let Some(host) = filmcraft_render::plugins::host() else {
        return SavedScan::default();
    };
    let folders = if folders.is_empty() { host.default_folders() } else { folders.to_vec() };
    let scan = SavedScan::from_report(host.scan(&folders));
    if let Some(dir) = dir {
        write_cache(dir, &scan);
    }
    publish(scan.clone());
    scan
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
            let spawned = std::thread::Builder::new().name("audio-plugin-scan".into()).spawn(move || {
                let found = scan(&[], Some(&dir));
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
                _ => Err(bad("plugins.scan", "each folder needs a `format` (vst3, clap or lv2) and a `path`")),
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
    let found = scan(&folders, dir.as_deref());
    Ok(scan_json(&found))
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
            params: r#"{"folders":[{"format":"vst3"|"clap"|"lv2","path":str}]?}"#,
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
