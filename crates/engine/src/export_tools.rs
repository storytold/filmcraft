//! Export mode for every client: export presets (built-in + the user's), building
//! [`ExportSettings`] from a preset plus overrides, the export queue and Quick Export.
//!
//! - **Presets.** Built-ins come from [`filmcraft_export::presets`]; user presets and favourites
//!   persist in `<data dir>/export-presets.json`
//!   (`{"format": "filmcraft.export-presets", "version": 1, "presets": […], "favorites": […]}`); the
//!   same format is used to import / export preset files. A user preset shadows a built-in of the
//!   same name. Names compare case- and punctuation-insensitively.
//! - **Settings.** Every export command takes `preset` (a name), `settings` (an
//!   [`ExportSettings`] JSON object in camelCase, merged over the preset) and a few flat
//!   overrides (`format`, `width`/`height`, `fps`, `bitrateKbps`, …), plus `path`, `sequence` and
//!   `range` (`entire` | `inOut` | `workArea` | `custom` with `start…` / `end…` times).
//! - **Queue** (session state, not saved with the project). `export.queue.add` snapshots the
//!   project and resolves the settings; `export.queue.start` encodes the ready items one after
//!   another as ordinary background jobs ([`crate::Job`], visible in `jobs.list`); the frontend's
//!   per-frame [`Session::poll_persistence`] (or `export.queue.list`) advances it.
//! - **Quick Export** (`export.quick`): the active sequence with a preset (the last one used,
//!   initially Match Source – Adaptive High Bitrate) to the Default Output Folder preference
//!   (`general.defaultOutputFolder`) when set, else a default path next to the project.
//!
//! Commands: `export.presets.{list,get,save,delete,favorite,import,export}`, `export.formats`,
//! `export.resolve`, `export.queue.{add,addBin,list,start,stop,cancel,retry,remove,move,clear}`,
//! `export.quick`; `file.exportMedia` uses the same settings builder.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use filmcraft_export::presets::{DEFAULT_PRESET, preset_key};
use filmcraft_export::{BitrateMode, ExportPreset, ExportSettings, Format, GpuRendering, HardwareEncoding};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, str_p, time_p, u64_p};
use crate::{EngineError, Event, Result, Session};

mod bin;

pub const FILE_FORMAT: &str = "filmcraft.export-presets";
const LIBRARY_FILE: &str = "export-presets.json";

// ---------------------------------------------------------------------------------------------
// preset library
// ---------------------------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct PresetFile {
    format: String,
    version: u32,
    #[serde(default)]
    presets: Vec<ExportPreset>,
    #[serde(default)]
    favorites: Vec<String>,
}

/// User export presets and favourites (+ where they persist).
#[derive(Default)]
pub struct ExportPresetLibrary {
    pub user: Vec<ExportPreset>,
    /// Favourite preset names (built-in or user).
    pub favorites: Vec<String>,
    dir: Option<PathBuf>,
}

impl ExportPresetLibrary {
    /// Persist in `data_dir` (and load what is there).
    pub fn set_dir(&mut self, data_dir: &Path) {
        self.dir = Some(data_dir.to_path_buf());
        let path = data_dir.join(LIBRARY_FILE);
        if let Ok(bytes) = std::fs::read(&path) {
            match parse_file(&bytes) {
                Ok(f) => {
                    self.user = f.presets;
                    self.favorites = f.favorites;
                }
                Err(e) => log::warn!("{}: {e}", path.display()),
            }
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn persist(&self) -> std::result::Result<(), String> {
        let Some(d) = &self.dir else { return Ok(()) };
        let _ = std::fs::create_dir_all(d);
        filmcraft_format::atomic_write(&d.join(LIBRARY_FILE), &file_bytes(&self.user, &self.favorites)).map_err(|e| e.to_string())
    }

    /// Built-in and user presets (user presets shadow built-ins of the same name).
    pub fn all(&self) -> Vec<ExportPreset> {
        let mut v: Vec<ExportPreset> =
            filmcraft_export::builtin_presets().into_iter().filter(|b| !self.user.iter().any(|u| preset_key(&u.name) == preset_key(&b.name))).collect();
        v.extend(self.user.iter().cloned());
        v
    }

    pub fn find(&self, name: &str) -> Option<ExportPreset> {
        let k = preset_key(name);
        self.user.iter().find(|p| preset_key(&p.name) == k).cloned().or_else(|| filmcraft_export::presets::find_builtin(name))
    }

    pub fn is_favorite(&self, name: &str) -> bool {
        let k = preset_key(name);
        self.favorites.iter().any(|f| preset_key(f) == k)
    }
}

fn file_bytes(presets: &[ExportPreset], favorites: &[String]) -> Vec<u8> {
    let f = PresetFile { format: FILE_FORMAT.into(), version: 1, presets: presets.to_vec(), favorites: favorites.to_vec() };
    serde_json::to_vec_pretty(&f).unwrap_or_default()
}

fn parse_file(bytes: &[u8]) -> std::result::Result<PresetFile, String> {
    let f: PresetFile = serde_json::from_slice(bytes).map_err(|e| format!("not an export preset file: {e}"))?;
    if f.format != FILE_FORMAT {
        return Err(format!("not an export preset file (format `{}`)", f.format));
    }
    if f.version > 1 {
        return Err(format!("export preset file version {} is newer than this build reads (1)", f.version));
    }
    if let Some(p) = f.presets.iter().find(|p| p.name.trim().is_empty()) {
        return Err(format!("a preset has no name ({:?})", p.category));
    }
    Ok(f)
}

// ---------------------------------------------------------------------------------------------
// settings
// ---------------------------------------------------------------------------------------------

/// `sampleRate` → `sample_rate`.
fn camel_to_snake(k: &str) -> String {
    let mut out = String::with_capacity(k.len() + 2);
    for c in k.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Deep-merge `patch` into `base` (objects merge, everything else replaces).
fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                // Some nested settings structs serialize snake_case (`audio.sample_rate`); accept the documented camelCase
                // spelling for them too instead of adding a second, ignored key next to the default.
                let snake = camel_to_snake(k);
                let key = if !b.contains_key(k) && b.contains_key(&snake) { snake } else { k.clone() };
                merge(b.entry(key).or_insert(Value::Null), v);
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// The first key of `patch` (as a dotted path) that the resolved settings `known` don't have,
/// matched as [`merge`] matches them (the camelCase spelling of a snake_case field counts).
/// A null value is accepted anywhere: it sets nothing.
fn unknown_key(known: &Value, patch: &Value, prefix: &str) -> Option<String> {
    let (Value::Object(k), Value::Object(p)) = (known, patch) else { return None };
    for (key, v) in p {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        match k.get(key).or_else(|| k.get(&camel_to_snake(key))) {
            None if !v.is_null() => return Some(path),
            Some(kv) => {
                if let Some(found) = unknown_key(kv, v, &path) {
                    return Some(found);
                }
            }
            None => {}
        }
    }
    None
}

/// A frame rate from a number of frames per second (29.97 → 30000/1001) or "num/den".
pub fn parse_rate(v: &Value) -> Option<FrameRate> {
    if let Some(s) = v.as_str() {
        if let Some((n, d)) = s.split_once('/') {
            return Some(FrameRate::new(n.trim().parse().ok()?, d.trim().parse().ok()?));
        }
        return parse_rate(&json!(s.trim().parse::<f64>().ok()?));
    }
    let f = v.as_f64().filter(|f| *f > 0.0 && *f <= 1000.0)?;
    let ntsc = [(23.976, FrameRate::FPS_23_976), (29.97, FrameRate::FPS_29_97), (59.94, FrameRate::FPS_59_94), (119.88, FrameRate::FPS_119_88)];
    if let Some((_, r)) = ntsc.iter().find(|(x, _)| (f - x).abs() < 0.01) {
        return Some(*r);
    }
    if (f - f.round()).abs() < 1e-6 { Some(FrameRate::new(f.round() as i64, 1)) } else { Some(FrameRate::new((f * 1000.0).round() as i64, 1000)) }
}

/// The preset named in `p` (or None), and the settings: preset ⊕ `settings` ⊕ flat overrides.
pub fn settings_from_params(s: &Session, p: &Value, cmd: &str) -> Result<(Option<ExportPreset>, ExportSettings)> {
    let preset = match str_p(p, "preset") {
        Some(name) => Some(s.export_presets.find(name).ok_or_else(|| bad(cmd, format!("no export preset named `{name}` (see export.presets.list)")))?),
        None => None,
    };
    let mut settings = preset.as_ref().map(|x| x.settings.clone()).unwrap_or_default();
    if preset.is_none()
        && let Some(f) = str_p(p, "format")
    {
        settings.format = Format::from_name(f).ok_or_else(|| bad(cmd, format!("unknown format `{f}`")))?;
    }
    apply_nested_settings(&mut settings, p, cmd)?;
    apply_flat_overrides(&mut settings, p, cmd)?;
    settings.validate().map_err(|e| bad(cmd, e.to_string()))?;
    Ok((preset, settings))
}

fn apply_nested_settings(settings: &mut ExportSettings, params: &Value, cmd: &str) -> Result<()> {
    let Some(patch) = params.get("settings").filter(|value| value.is_object()) else { return Ok(()) };
    let mut value = serde_json::to_value(&*settings).map_err(|error| EngineError::Other(error.to_string()))?;
    merge(&mut value, patch);
    *settings = serde_json::from_value(value).map_err(|error| bad(cmd, format!("settings: {error}")))?;
    // A bitrate given in `settings` is the bitrate, as the flat `bitrateKbps` is: an adaptive
    // bitrate from the preset would otherwise replace it (`ExportSettings::resolve`).
    if patch.get("bitrateKbps").is_some() && patch.get("adaptiveBitrate").is_none() {
        settings.adaptive_bitrate = None;
    }
    // serde ignores unknown keys; detect misspelled or misplaced settings before returning.
    let known = serde_json::to_value(&*settings).map_err(|error| EngineError::Other(error.to_string()))?;
    if let Some(path) = unknown_key(&known, patch, "") {
        return Err(bad(cmd, format!("settings: unknown key `{path}` (see export.presets.get for the settings' keys)")));
    }
    Ok(())
}

/// Apply flat bitrate / rate-control override parameters to export settings.
fn apply_rate_control_overrides(settings: &mut ExportSettings, p: &Value, cmd: &str) -> Result<()> {
    if let Some(v) = crate::commands::checked_u32_p(p, "bitrateKbps", cmd)? {
        settings.bitrate_kbps = v;
        settings.adaptive_bitrate = None;
    }
    if let Some(v) = crate::commands::checked_u32_p(p, "maxBitrateKbps", cmd)? {
        settings.max_bitrate_kbps = Some(v);
    }
    if let Some(v) = str_p(p, "bitrateMode") {
        settings.bitrate_mode = serde_json::from_value(json!(v)).map_err(|_| bad(cmd, "bitrateMode: cbr | vbr1Pass | vbr2Pass | crf | cqp"))?;
    }
    if let Some(v) = f64_p(p, "crf") {
        settings.crf = v as f32;
        if p.get("bitrateMode").is_none() {
            settings.bitrate_mode = BitrateMode::Crf;
        }
    }
    if let Some(v) = crate::commands::checked_u32_p(p, "qp", cmd)? {
        settings.qp = Some(v);
        if p.get("bitrateMode").is_none() {
            settings.bitrate_mode = BitrateMode::Cqp;
        }
    }
    if let Some(v) = bool_p(p, "multipass") {
        settings.multipass = v;
    }
    if let Some(v) = bool_p(p, "spatialAq") {
        settings.spatial_aq = v;
    }
    if let Some(v) = crate::commands::checked_u32_p(p, "lookahead", cmd)? {
        settings.lookahead = (v > 0).then_some(v);
    }
    Ok(())
}

/// Apply the legacy flat export parameters after preset and nested settings have been resolved.
fn apply_flat_overrides(settings: &mut ExportSettings, p: &Value, cmd: &str) -> Result<()> {
    // flat overrides (the original file.exportMedia parameters and a few common ones)
    if let Some(f) = str_p(p, "format") {
        settings.format = Format::from_name(f).ok_or_else(|| bad(cmd, format!("unknown format `{f}`")))?;
    }
    if let Some(v) = f64_p(p, "scale") {
        settings.scale = v as f32;
    }
    if let Some(v) = bool_p(p, "audio") {
        settings.include_audio = v;
    }
    if let Some(v) = u64_p(p, "quality") {
        settings.quality = v.min(100) as u8;
    }
    if let Some(v) = crate::commands::checked_u32_p(p, "maxThreads", cmd)? {
        settings.max_threads = v;
    }
    apply_rate_control_overrides(settings, p, cmd)?;
    if let Some(v) = crate::commands::checked_u32_p(p, "keyframeDistance", cmd)? {
        settings.keyframe_distance = Some(v);
    }
    if let Some(v) = p.get("hardwareEncoding") {
        settings.hardware_encoding = parse_hardware_encoding(v, cmd)?;
    }
    if let Some(v) = p.get("gpuRendering") {
        settings.gpu_rendering = parse_gpu_rendering(v, cmd)?;
    }
    if let Some(v) = bool_p(p, "burnCaptions") {
        settings.burn_captions = v;
    }
    if let Some(v) = str_p(p, "proresProfile") {
        settings.prores_profile = v.to_string();
    }
    if let Some(v) = str_p(p, "dnxProfile") {
        settings.dnx_profile = v.to_string();
    }
    if let Some(v) = str_p(p, "apvProfile") {
        settings.apv_profile = v.to_string();
    }
    if let Some(v) = p.get("uncompressedPixelFormat") {
        settings.uncompressed_pixel_format = serde_json::from_value(v.clone()).map_err(|_| bad(cmd, "uncompressedPixelFormat: uyvy8 | v210 | rgb24"))?;
    }
    if let Some(v) = str_p(p, "h264Profile") {
        settings.h264_profile = serde_json::from_value(json!(v)).map_err(|_| bad(cmd, "h264Profile: baseline | main | high | high10"))?;
    }
    if let Some(v) = bool_p(p, "h264IntraOnly") {
        settings.h264_intra_only = v;
    }
    if let Some(v) = str_p(p, "audioCodec") {
        settings.audio.codec = serde_json::from_value(json!(v)).map_err(|_| bad(cmd, "audioCodec: auto | aac | pcm | flac"))?;
    }
    if let Some(v) = u64_p(p, "flacLevel") {
        settings.audio.flac_level = v.min(8) as u8;
    }
    if let Some(v) = str_p(p, "mxfVideoCodec") {
        settings.mxf_video_codec = serde_json::from_value(json!(v)).map_err(|_| bad(cmd, "mxfVideoCodec: dnxhr | proRes | h264"))?;
    }
    if let Some(v) = bool_p(p, "sdr") {
        settings.sdr = v;
    }
    if let Some(v) = bool_p(p, "alpha") {
        settings.alpha = v;
    }
    if let Some(v) = str_p(p, "exrCompression") {
        settings.exr_compression = serde_json::from_value(json!(v)).map_err(|_| bad(cmd, "exrCompression: none | rle | zips | zip"))?;
    }
    match (crate::commands::checked_u32_p(p, "width", cmd)?, crate::commands::checked_u32_p(p, "height", cmd)?) {
        (Some(w), Some(h)) => settings.frame_size = Some((w, h)),
        (None, None) => {}
        _ => return Err(bad(cmd, "provide both width and height")),
    }
    if let Some(v) = p.get("fps") {
        settings.frame_rate = Some(parse_rate(v).ok_or_else(|| bad(cmd, "fps: a number (29.97) or \"num/den\""))?);
    }
    if let Some(v) = str_p(p, "captionSidecar") {
        settings.caption_sidecar = (!v.is_empty() && v != "none").then(|| v.to_ascii_lowercase());
    }
    if let Some(v) = bool_p(p, "captionSidecarEveryFrame") {
        settings.caption_sidecar_every_frame = v;
    }
    if let Some(v) = f64_p(p, "loudnessLufs") {
        settings.effects.loudness.enabled = true;
        settings.effects.loudness.target_lufs = v;
    }
    Ok(())
}

fn parse_hardware_encoding(value: &Value, cmd: &str) -> Result<HardwareEncoding> {
    match value {
        Value::Bool(true) => Ok(HardwareEncoding::Auto),
        Value::Bool(false) => Ok(HardwareEncoding::Off),
        other => serde_json::from_value(other.clone()).map_err(|_| bad(cmd, "hardwareEncoding: off | auto")),
    }
}

fn parse_gpu_rendering(value: &Value, cmd: &str) -> Result<GpuRendering> {
    match value {
        Value::Bool(true) => Ok(GpuRendering::Auto),
        Value::Bool(false) => Ok(GpuRendering::Off),
        other => serde_json::from_value(other.clone()).map_err(|_| bad(cmd, "gpuRendering: off | auto")),
    }
}

/// The sequence an export command targets (`sequence` param, else the active one).
pub fn sequence_param(s: &Session, p: &Value, cmd: &str) -> Result<ItemId> {
    match u64_p(p, "sequence") {
        Some(id) => {
            let id = ItemId(id);
            s.project.sequence(id).map(|_| id).ok_or_else(|| bad(cmd, "no such sequence"))
        }
        None => s.state.active_sequence.ok_or(EngineError::NoSequence),
    }
}

/// Export ▸ Range: `entire` | `inOut` | `workArea` | `custom` (`start…` / `end…` times).
/// None = the default (In/Out when set, else the whole sequence); bare `start…` / `end…` times
/// without a `range` mean `custom`. Returns the range and any advisories.
pub fn range_param(s: &Session, project: &Project, seq: ItemId, v: Option<&Value>, p: &Value, cmd: &str) -> Result<(Option<TimeRange>, Vec<&'static str>)> {
    range_with_warnings(s, project, seq, v, p, cmd)
}

/// A marked range of one sequence frame is valid, but easily left behind by accident.
/// Explicit custom/work-area/entire ranges must not inherit this warning.
pub fn single_frame_in_out(q: &filmcraft_project::Sequence, range: TimeRange) -> bool {
    let rate = q.settings.frame_rate;
    (q.mark_in.is_some() || q.mark_out.is_some()) && range.duration > Tick::ZERO && rate.frame_at(range.start) == rate.frame_at(range.end() - Tick(1))
}

/// The warning of an In/Out range of one frame.
pub const SINGLE_FRAME_WARNING: &str = "In/Out range is 1 frame; pass range: entire for the whole sequence";

fn range_with_warnings(s: &Session, project: &Project, seq: ItemId, v: Option<&Value>, p: &Value, cmd: &str) -> Result<(Option<TimeRange>, Vec<&'static str>)> {
    let q = project.sequence(seq).ok_or(EngineError::NoSequence)?;
    q.check_bounds().map_err(|e| bad(cmd, e))?;
    let fd = q.settings.frame_rate.frame_duration();
    let whole = TimeRange::from_bounds(Tick::ZERO, q.export_end(Tick::ZERO).max(fd));
    let mode = match v {
        None | Some(Value::Null) if time_p(s, p, "start").is_some() || time_p(s, p, "end").is_some() => "custom".to_string(),
        None | Some(Value::Null) => {
            let range = filmcraft_export::export_range(project, seq, &ExportSettings::default()).map_err(|e| bad(cmd, e.to_string()))?;
            let warnings = if single_frame_in_out(q, range) { vec![SINGLE_FRAME_WARNING] } else { Vec::new() };
            return Ok((None, warnings));
        }
        Some(Value::String(m)) => m.to_ascii_lowercase().replace(['-', '_', ' ', '/'], ""),
        Some(o @ Value::Object(_)) => return range_with_warnings(s, project, seq, o.get("mode").or(Some(&json!("custom"))), o, cmd),
        Some(other) => return Err(bad(cmd, format!("range: unexpected {other}"))),
    };
    let range = match mode.as_str() {
        "entire" | "entiresequence" | "sequence" | "all" => whole,
        "inout" | "sequenceinout" => filmcraft_export::export_range(project, seq, &ExportSettings::default()).map_err(|e| bad(cmd, e.to_string()))?,
        "workarea" => q.work_area.ok_or_else(|| bad(cmd, "the sequence has no work area"))?,
        "custom" => {
            let a = time_p(s, p, "start").ok_or_else(|| bad(cmd, "custom range: need start (startTime / startSeconds / startFrame / startTimecode)"))?;
            let b = time_p(s, p, "end").ok_or_else(|| bad(cmd, "custom range: need end (endTime / endSeconds / endFrame / endTimecode)"))?;
            if b <= a {
                return Err(bad(cmd, "custom range: end must be after start"));
            }
            let duration = b.0.checked_sub(a.0).ok_or_else(|| bad(cmd, "custom range: duration overflows"))?;
            TimeRange::new(a, Tick(duration))
        }
        other => return Err(bad(cmd, format!("range `{other}`: entire | inOut | workArea | custom"))),
    };
    filmcraft_export::validate_range(range).map_err(|e| bad(cmd, e.to_string()))?;
    let warnings = if matches!(mode.as_str(), "inout" | "sequenceinout") && single_frame_in_out(q, range) { vec![SINGLE_FRAME_WARNING] } else { Vec::new() };
    Ok((Some(range), warnings))
}

/// User preference for native exports. The web build continues to use virtual destinations.
/// `~`, `~/x` (and `~\x` on Windows) expand to the home folder. A value that is still relative
/// (or `~` with no home folder) is ignored, so exports never land in the working directory.
pub fn configured_export_dir(s: &Session) -> Option<PathBuf> {
    let folder = s.prefs.general.default_output_folder.trim();
    if cfg!(target_arch = "wasm32") || folder.is_empty() {
        return None;
    }
    let expanded = match folder {
        "~" => crate::media_browser::std_home_dir()?,
        _ if cfg!(windows) && folder.starts_with("~\\") => expand_home(&folder.replacen('\\', "/", 1)),
        _ => expand_home(folder),
    };
    let dir = PathBuf::from(expanded);
    dir.is_absolute().then_some(dir)
}

/// Where exports go when no path is given: the preferred folder, beside the saved project, or
/// the platform's default destination.
pub fn default_export_dir(s: &Session) -> PathBuf {
    if let Some(dir) = configured_export_dir(s) {
        return dir;
    }
    if let Some(d) = s.path.as_deref().and_then(|p| Path::new(p).parent()).filter(|d| !d.as_os_str().is_empty()) {
        return d.to_path_buf();
    }
    if cfg!(target_arch = "wasm32") {
        // the web build's virtual file table: written files are offered as downloads
        return PathBuf::from("/exports");
    }
    if let Some(h) = crate::media_browser::std_home_dir() {
        let movies = Path::new(&h).join("Movies");
        return if movies.is_dir() { movies } else { PathBuf::from(h) };
    }
    crate::temp_dir()
}

/// Convert project-derived display text into exactly one safe output filename component.
pub fn file_safe(n: &str) -> String {
    let s: String = n.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let s = s.trim().to_string();
    if s.is_empty() || matches!(s.as_str(), "." | "..") { "Export".into() } else { s }
}

/// `path` with the settings' extension (added when missing; image sequences keep theirs).
fn with_extension(path: &str, settings: &ExportSettings) -> String {
    let ext = settings.extension();
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some(e)
            if e.eq_ignore_ascii_case(ext)
                || (settings.format == Format::TiffSequence && e.eq_ignore_ascii_case("tiff"))
                || (settings.format == Format::JpegSequence && e.eq_ignore_ascii_case("jpeg"))
                || (settings.format == Format::Aac && e.eq_ignore_ascii_case("aac")) =>
        {
            path.to_string()
        }
        Some(_) if settings.is_image_sequence() || matches!(settings.format, Format::Aiff) => format!("{}.{ext}", path.rsplit_once('.').map_or(path, |x| x.0)),
        _ => format!("{path}.{ext}"),
    }
}

/// `~/` expanded to the home directory (`USERPROFILE` on Windows). On Windows `/` becomes `\`:
/// after a `\\?\` prefix (what `canonicalize` returns) `/` is not a separator.
pub fn expand_home(p: &str) -> String {
    let p = match (p.strip_prefix("~/"), crate::media_browser::std_home_dir()) {
        (Some(rest), Some(h)) => format!("{h}/{rest}"),
        _ => p.to_string(),
    };
    if cfg!(windows) { p.replace('/', "\\") } else { p }
}

/// `x` names a folder: it ends in a separator or already exists as one.
fn is_folder(x: &str) -> bool {
    x.ends_with(['/', '\\']) || Path::new(x).is_dir()
}

/// Output path for `seq`: the `path` param (a file, or a directory ending in `/` or existing), else
/// `<default dir>/<sequence name>.<ext>`; `suffix` distinguishes several items.
fn output_path(s: &Session, p: &Value, seq: ItemId, settings: &ExportSettings, suffix: Option<usize>) -> String {
    let name = s.project.item(seq).map(|i| i.name.clone()).unwrap_or_else(|| "Sequence".into());
    let base = match str_p(p, "path").map(expand_home) {
        Some(x) if is_folder(&x) => Path::new(&x).join(file_safe(&name)).to_string_lossy().to_string(),
        Some(x) => x,
        None => default_export_dir(s).join(file_safe(&name)).to_string_lossy().to_string(),
    };
    let path = with_extension(&base, settings);
    match suffix {
        Some(n) if n > 0 => match path.rsplit_once('.') {
            Some((a, e)) => format!("{a}_{}.{e}", n + 1),
            None => format!("{path}_{}", n + 1),
        },
        _ => path,
    }
}

/// Write the caption sidecar (`settings.caption_sidecar`) next to `path` for `range` of `seq`.
/// Returns what `captions.export` reports for the file: `path`, `format`, `captions` and `warnings`
/// (what the format could not hold as it is).
fn write_sidecar(s: &Session, project: &Project, seq: ItemId, settings: &ExportSettings) -> Result<Option<Value>> {
    let Some(kind) = settings.caption_sidecar.as_deref() else {
        if settings.caption_sidecar_every_frame {
            return Err(bad("export", "captionSidecarEveryFrame pads an MCC sidecar: set captionSidecar to mcc"));
        }
        return Ok(None);
    };
    let q = project.sequence(seq).ok_or(EngineError::NoSequence)?;
    // A packet on every frame is asked for a continuous stream, so the MCC is written with or
    // without a caption track (empty packets only, then); a sparse sidecar needs captions.
    let track = q.caption_tracks.first();
    if track.is_none() && !settings.caption_sidecar_every_frame {
        return Ok(None);
    }
    let format = filmcraft_captions::Format::from_name(kind)
        .ok_or_else(|| bad("export", format!("caption sidecar `{kind}`: srt | vtt | scc | mcc | stl | ttml | dfxp")))?;
    let range = filmcraft_export::export_range(project, seq, settings).map_err(|e| EngineError::Other(e.to_string()))?;
    let mut opts = filmcraft_captions::write_options(
        q.settings.drop_frame,
        Some(filmcraft_captions::FrameRate { num: q.settings.frame_rate.num, den: q.settings.frame_rate.den }),
    );
    // With a packet on every frame (MCC, written at 29.97 fps, which the export must be too): one per
    // frame the export writes, from its first frame `f0`. The range may start inside a frame, so
    // count the frames the export writes, not the range's length.
    let every_frame = if settings.caption_sidecar_every_frame {
        let rate = settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate).rate;
        let (f0, f1) = filmcraft_export::frame_span(rate, range);
        let until = crate::captions::every_frame_until("export", "captionSidecarEveryFrame", format, rate, rate.tick_of(f1 - f0))?;
        opts.every_frame_until = Some(until);
        Some(rate.tick_of(f0))
    } else {
        None
    };
    // SCC and MCC carry the master's time codes: they count from the sequence's start timecode, as
    // `captions.export` writes them, so a ranged sidecar agrees with it frame for frame and with an
    // MXF export's time code. Their cues keep their sequence times, except with a packet on every
    // frame: the writer pads from the document's time zero, so there the cues count from the first
    // exported frame, which is labelled with its master time code (the same labels). Other formats
    // count from the first exported frame.
    let timecoded = matches!(format, filmcraft_captions::Format::Scc | filmcraft_captions::Format::Mcc);
    let offset = match every_frame {
        Some(first_frame) => first_frame,
        None if timecoded => Tick::ZERO,
        None => range.start,
    };
    let mut doc = track.map_or_else(filmcraft_captions::Document::default, |track| filmcraft_captions::document_from_track(track, offset));
    if timecoded {
        doc.start_timecode = crate::captions::start_label(q);
        if every_frame.is_some() {
            // the master time code of the first exported frame, counted in the MCC's frames
            let mcc = filmcraft_captions::mcc::RATE;
            let frames = filmcraft_captions::label_frame(doc.start_timecode, mcc, opts.drop_frame) + mcc.frame_at(offset);
            doc.start_timecode = filmcraft_captions::label_time(frames, mcc, opts.drop_frame);
        }
    }
    let (first, end) = (range.start - offset, range.end() - offset);
    doc.cues.retain_mut(|cue| {
        cue.start = cue.start.max(first);
        cue.end = cue.end.min(end);
        cue.start < cue.end
    });
    let warnings = filmcraft_captions::charset_warnings(&doc, format, opts);
    let path = sidecar_path(&settings.path, kind, format);
    // An exclusive export (a bin sent to the queue) reserves its sidecar's name: the host creates it
    // only if it is free, and may hold the bytes until the media succeeds.
    let written = if settings.exclusive_output {
        s.services.stage_export_sidecar(&path, &filmcraft_captions::write(&doc, format, opts))
    } else {
        crate::captions::write_streamed(s, &path, &doc, format, opts).map(drop)
    };
    written.map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(Some(json!({"path": path, "format": format.name(), "captions": doc.cues.len(), "warnings": warnings})))
}

fn sidecar_path(path: &str, kind: &str, format: filmcraft_captions::Format) -> String {
    let ext = if format == filmcraft_captions::Format::WebVtt { "vtt" } else { kind };
    format!("{}.{ext}", path.rsplit_once('.').map_or(path, |x| x.0))
}

/// Run an export of `seq` in `project` as a background job (or now, with `wait`); returns the job id
/// and the caption sidecar it wrote first, as [`write_sidecar`] reports it.
pub fn spawn_export(
    s: &mut Session,
    project: Arc<Project>,
    seq: ItemId,
    mut settings: ExportSettings,
    label: String,
    kind: crate::JobKind,
    wait: bool,
) -> Result<(u64, Option<Value>)> {
    let format = settings.format;
    if !filmcraft_export::available(format) {
        return Err(EngineError::Other(format!("{} export is not available (no encoder registered)", format.label())));
    }
    if s.services.export_in_memory() {
        let services = s.services.clone();
        let exclusive = settings.exclusive_output;
        settings.sink =
            Some(filmcraft_export::OutputSink(Arc::new(
                move |path: &str, data: Vec<u8>| {
                    if exclusive { services.write_file_new(path, &data) } else { services.write_file(path, &data) }
                },
            )));
    }
    if let Some(dir) = Path::new(&settings.path).parent().filter(|d| !d.as_os_str().is_empty() && !s.services.export_in_memory()) {
        let _ = std::fs::create_dir_all(dir);
    }
    let sidecar = write_sidecar(s, &project, seq, &settings)?;
    if let Some(written) = &settings.written
        && let Some(path) = sidecar.as_ref().and_then(|v| v["path"].as_str())
    {
        written.add(path);
    }
    let exclusive = settings.exclusive_output;
    let started = start_export(s, project, seq, settings, label, kind, wait);
    if started.is_err() {
        // The job never ran: the exclusive sidecar written above would stay behind, and a retry
        // writes another one under a new name. A failed `write_sidecar` returned before this point.
        discard_sidecar(s, exclusive, sidecar.as_ref().and_then(|v| v["path"].as_str()));
    }
    started.map(|id| (id, sidecar))
}

/// Remove the caption sidecar an exclusive export wrote when its job did not run to the end.
/// Only a path this job created exclusively reaches here, never a file that was already there.
pub(crate) fn discard_sidecar(s: &Session, exclusive: bool, sidecar: Option<&str>) {
    if let Some(path) = sidecar.filter(|_| exclusive) {
        let _ = s.services.remove_file(path);
    }
}

/// The part of [`spawn_export`] after the sidecar: create the exporter and start the job.
fn start_export(s: &mut Session, project: Arc<Project>, seq: ItemId, settings: ExportSettings, label: String, kind: crate::JobKind, wait: bool) -> Result<u64> {
    let format = settings.format;
    let id = s.next_job_id();
    let job = crate::Job::new(id, label, kind);
    // Export always renders full-resolution media, whatever the proxy toggle says, from its own
    // copies of the files so the monitors keep their decoders.
    let provider = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources().recording();
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let offline = s.export_offline.entry(id).or_default().clone();
    if cfg!(target_arch = "wasm32") && !wait && filmcraft_export::stepped(format) {
        // No threads: the host advances the export between UI frames (`Session::pump_jobs`).
        let mut exporter = filmcraft_export::Exporter::new(project, seq, &settings, &prog).map_err(|e| EngineError::Other(e.to_string()))?;
        exporter.set_batch(1);
        s.jobs.push(job);
        s.stepped.push(crate::SteppedJob { job: id, exporter, provider, progress: prog, result: res });
        return Ok(id);
    }
    let run = move || {
        let r = filmcraft_export::on_own_threads(settings.max_threads, || filmcraft_export::export(&project, seq, &settings, &provider, &prog))
            .map_err(|e| e.to_string());
        *offline.lock().unwrap_or_else(|x| x.into_inner()) = provider.offline_used();
        if let Err(e) = &r {
            *prog.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            prog.finished.store(true, Ordering::Relaxed);
        }
        *res.lock().unwrap_or_else(|x| x.into_inner()) = Some(r);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    if wait || cfg!(target_arch = "wasm32") {
        run();
    } else {
        spawn_job(s, id, "filmcraft-export", run)?;
    }
    Ok(id)
}

/// Last-resort guard for a background job body (export, previews, proxies, …): a panic marks the
/// job failed with an error instead of killing its thread and leaving the job "running" forever.
/// The panic hook has already logged where it happened.
pub(crate) fn guard_job(
    progress: Arc<filmcraft_export::Progress>,
    result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>>,
    run: impl FnOnce() + Send + 'static,
) -> impl FnOnce() + Send + 'static {
    move || {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
            fail_job(&progress, &result, "internal error (see the crash log); the job was stopped".to_string());
        }
        // the parts of a job (preview segments, proxies) share the renderers they kept; the job
        // is over, so free them (GPU devices and memory) instead of holding them idle
        filmcraft_export::release_idle_renderers();
    }
}

/// End a job that will never finish on its own as failed, saying why: its error, finished, and
/// an `Err` result, so `jobs.list`, the header and the polls that wait on it all see it over.
pub(crate) fn fail_job(progress: &filmcraft_export::Progress, result: &crate::narration::JobResult, msg: String) {
    *progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(msg.clone());
    // Release, as where a media job marks itself finished: whoever sees it finished sees the error
    progress.finished.store(true, Ordering::Release);
    *result.lock().unwrap_or_else(|x| x.into_inner()) = Some(Err(msg));
}

#[cfg(test)]
thread_local! {
    /// Set by a test: the next job thread started from this thread is refused, as the OS refuses
    /// one at its thread limit.
    pub(crate) static REFUSE_NEXT_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Start the thread, named `name`, that runs the body of job `id`, the job listed last with that
/// id. A thread that cannot start drops `run` unrun, so the job is failed here with the reason,
/// which is also returned: otherwise it would show as running for good, and Cancel could not end
/// it.
pub(crate) fn spawn_job(s: &Session, id: u64, name: &str, run: impl FnOnce() + Send + 'static) -> Result<()> {
    spawn_thread(name, run).map_err(|e| {
        let msg = format!("could not start the job: {e}");
        if let Some(job) = s.jobs.iter().rev().find(|j| j.id == id) {
            fail_job(&job.progress, &job.result, msg.clone());
        }
        EngineError::Other(msg)
    })
}

fn spawn_thread(name: &str, run: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if REFUSE_NEXT_SPAWN.take() {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    std::thread::Builder::new().name(name.into()).spawn(run).map(drop)
}

/// How many numbered stills an image-sequence export writes (`None`: not an image sequence, or no
/// frames).
fn sequence_count(project: &Project, seq: ItemId, settings: &ExportSettings) -> Option<u64> {
    if !settings.is_image_sequence() {
        return None;
    }
    let q = project.sequence(seq)?;
    let range = filmcraft_export::export_range(project, seq, settings).ok()?;
    let r = settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
    let (f0, f1) = filmcraft_export::frame_span(r.rate, range);
    u64::try_from(f1.saturating_sub(f0)).ok().filter(|n| *n > 0)
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

/// For an image sequence, the first and last numbered stills it writes: it never writes
/// `settings.path` itself. They are counted the way `export.resolve` counts `frames` (#4009).
fn sequence_files(project: &Project, seq: ItemId, settings: &ExportSettings) -> Option<(String, String)> {
    let count = sequence_count(project, seq, settings)?;
    Some((filmcraft_export::image_sequence_path(&settings.path, 0, count), filmcraft_export::image_sequence_path(&settings.path, count - 1, count)))
}

/// An export's `path` in a command result: the file written, for an image sequence its first
/// still, with `lastPath` beside it and `basePath`, the name the stills are numbered from (what
/// cleaning up after a cancelled export goes by).
fn output_json(out: &mut Value, path: &str, files: Option<(String, String)>) {
    match files {
        Some((first, last)) => {
            out["path"] = json!(first);
            out["lastPath"] = json!(last);
            out["basePath"] = json!(path);
        }
        None => out["path"] = json!(path),
    }
}

/// `file.exportMedia`: export the active (or `sequence`) sequence now.
pub fn export_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.exportMedia";
    let seq = sequence_param(s, p, cmd)?;
    let (preset, mut settings) = settings_from_params(s, p, cmd)?;
    if str_p(p, "path").is_none() {
        return Err(bad(cmd, "need `path`"));
    }
    let project = s.project.clone();
    let (range, warnings) = range_with_warnings(s, &project, seq, p.get("range"), p, cmd)?;
    settings.range = range;
    settings.path = output_path(s, p, seq, &settings, None);
    let wait = bool_p(p, "wait").unwrap_or(false);
    let path = settings.path.clone();
    let files = sequence_files(&project, seq, &settings);
    let (id, sidecar) = spawn_export(s, project, seq, settings, format!("Export {}", file_name(&path)), crate::JobKind::Export, wait)?;
    let mut out = json!({"job": id, "warnings": warnings});
    output_json(&mut out, &path, files);
    if let Some(sidecar) = sidecar {
        out["captionSidecar"] = sidecar;
    }
    if let Some(pr) = preset {
        out["preset"] = json!(pr.name);
    }
    if !wait {
        // where the job can be followed (#1544: it is not in `export.queue.list`, which only lists
        // the Export Queue, so agents looked there and found nothing)
        out["poll"] = json!("jobs.list");
        out["cancel"] = json!("jobs.cancel");
    }
    if wait && let Some(j) = s.jobs.iter().find(|j| j.id == id) {
        let v = j.to_json();
        if let Some(e) = v["result"]["error"].as_str() {
            return Err(EngineError::Other(format!("export failed: {e}")));
        }
        out["result"] = v["result"].clone();
        out["offlineMedia"] = offline_media_json(s, id);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// queue
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QueueStatus {
    Ready,
    Encoding,
    Done,
    Failed,
    Cancelled,
}

/// One queued export.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: u64,
    pub sequence: ItemId,
    pub sequence_name: String,
    /// The original media or subclip when `sequence` exists only in the export snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_item: Option<ItemId>,
    /// Preset the settings came from ("" = custom).
    pub preset: String,
    pub settings: ExportSettings,
    pub status: QueueStatus,
    /// The background job while encoding / after it ran.
    pub job: Option<u64>,
    pub error: Option<String>,
    /// The share of the encode done when it stopped (failed or cancelled), kept after its job is gone.
    pub reached: Option<f64>,
    /// What its last run has written.
    #[serde(skip)]
    pub(crate) written: filmcraft_export::WrittenFiles,
    /// The files its runs wrote, as the last one left them ([`queue_replaces`]).
    #[serde(skip)]
    pub(crate) left: HashSet<ReplacedFile>,
    /// The files there it may replace, as they were when the window asked (`asked`): the queue stops before it when
    /// another file has the name of one, or one is made or changed since. `None` when nothing asked.
    #[serde(skip)]
    pub(crate) agreed: Option<HashSet<ReplacedFile>>,
    /// The project as it was when the item was queued.
    #[serde(skip)]
    pub project: Arc<Project>,
}

/// The export queue (session state).
#[derive(Default)]
pub struct ExportQueue {
    pub items: Vec<QueueItem>,
    /// Started: ready items are encoded one after another.
    pub running: bool,
    next_id: u64,
    /// Quick Export's preset (the last one used).
    pub quick_preset: Option<String>,
}

impl ExportQueue {
    pub fn is_active(&self) -> bool {
        self.items.iter().any(|i| i.status == QueueStatus::Encoding) || (self.running && self.items.iter().any(|i| i.status == QueueStatus::Ready))
    }
}

/// A `jobs.list` entry: [`crate::Job::to_json`], plus `offlineMedia` for an export job, so callers
/// that poll an export (the bridge, MCP long exports) can report it like `file.exportMedia` does.
pub(crate) fn job_json(s: &Session, j: &crate::Job) -> Value {
    let mut v = j.to_json();
    if s.export_offline.contains_key(&j.id) {
        v["offlineMedia"] = offline_media_json(s, j.id);
    }
    v
}

/// The offline items export job `job` drew the slate for, as JSON (`[]` while it runs or when none).
fn offline_media_json(s: &Session, job: u64) -> Value {
    let list = s.export_offline.get(&job).map(|o| o.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap_or_default();
    serde_json::to_value(list).unwrap_or_else(|_| json!([]))
}

fn item_json(s: &Session, it: &QueueItem) -> Value {
    let job = it.job.and_then(|id| s.jobs.iter().find(|j| j.id == id));
    let (progress, status_text) = match job {
        Some(j) => (j.progress.fraction() as f64, j.progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone()),
        None => (if it.status == QueueStatus::Done { 1.0 } else { it.reached.unwrap_or(0.0) }, String::new()),
    };
    let mut value = json!({
        "id": it.id,
        "sequence": it.sequence.0,
        "sequenceName": it.sequence_name,
        "preset": it.preset,
        "format": it.settings.format.id(),
        "path": it.settings.path,
        "range": it.settings.range,
        "status": it.status,
        "progress": progress,
        "etaSeconds": job.filter(|_| it.status == QueueStatus::Encoding).and_then(|j| j.progress.eta()).map(|d| d.as_secs_f64()),
        "statusText": status_text,
        "job": it.job,
        "error": it.error,
        "offlineMedia": it.job.map_or_else(|| json!([]), |j| offline_media_json(s, j)),
        // the finished export's report, as `file.exportMedia` and `jobs.list` give it: the encoder
        // that ran and its warnings (`null` until it is done, and when it failed)
        "result": job.and_then(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone()).and_then(std::result::Result::ok),
    });
    if let Some(item) = it.source_item {
        value["sourceItem"] = json!(item.0);
    }
    value
}

/// Advance the queue: settle finished encodes, start the next ready item. `wait` encodes all of
/// them now (blocking), after the encode already running, if any.
pub fn pump_queue(s: &mut Session, wait: bool) {
    loop {
        // settle; `unsettled`: an encode this pass saw still running
        let mut finished_any = false;
        let mut unsettled = false;
        for i in 0..s.export_queue.items.len() {
            let it = &s.export_queue.items[i];
            if it.status != QueueStatus::Encoding {
                continue;
            }
            let Some(j) = it.job.and_then(|id| s.jobs.iter().find(|j| j.id == id)) else { continue };
            let res = j.result.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(r) = res else {
                unsettled = true;
                continue;
            };
            let reached = f64::from(j.progress.fraction());
            let it = &mut s.export_queue.items[i];
            match r {
                Ok(_) => it.status = QueueStatus::Done,
                Err(e) if e == "cancelled" => {
                    it.status = QueueStatus::Cancelled;
                    it.reached = Some(reached);
                }
                Err(e) => {
                    it.status = QueueStatus::Failed;
                    it.error = Some(e);
                    it.reached = Some(reached);
                }
            }
            // Only successful bin exports offer the previously reserved sidecar for download.
            // Failed and cancelled jobs release the file so a retry can use the same name.
            if it.settings.exclusive_output
                && let Some(sidecar) = bin::caption_sidecar(&it.project, it.sequence, &it.settings)
            {
                if it.status == QueueStatus::Done {
                    s.services.publish_export_sidecar(&sidecar);
                } else {
                    discard_sidecar(s, true, Some(&sidecar));
                }
            }
            keep_written(s, i);
            finished_any = true;
        }
        // an encode started earlier without waiting is still running: waiting means seeing it
        // through, then the rest of the queue (there is no encode thread or sleep on wasm32). The
        // pass's own reading decides, so an encode that ends just after it is settled next time
        if wait && unsettled && !cfg!(target_arch = "wasm32") {
            std::thread::sleep(std::time::Duration::from_millis(5));
            continue;
        }
        if s.export_queue.items.iter().any(|i| i.status == QueueStatus::Encoding) || !s.export_queue.running {
            return;
        }
        let Some(i) = s.export_queue.items.iter().position(|i| i.status == QueueStatus::Ready) else {
            s.export_queue.running = false;
            if finished_any || !wait {
                let failed = s.export_queue.items.iter().filter(|i| i.status == QueueStatus::Failed).count();
                let message = if failed > 0 { format!("Export queue finished ({failed} failed)") } else { "Export queue finished".into() };
                s.events.push(Event::Toast { message, error: failed > 0 });
            }
            return;
        };
        // what was asked about may have changed while it waited, the encodes before it included
        if changed_since_asked(s, &s.export_queue.items[i]) {
            s.export_queue.running = false;
            s.events.push(Event::ExportQueueHeld(s.export_queue.items[i].id));
            return;
        }
        s.export_queue.items[i].written = Default::default();
        let it = s.export_queue.items[i].clone();
        let mut settings = it.settings.clone();
        settings.written = Some(it.written.clone());
        let label = format!("Queue: {} → {}", it.sequence_name, file_name(&it.settings.path));
        match spawn_export(s, it.project.clone(), it.sequence, settings, label, crate::JobKind::Queue, wait) {
            Ok((job, _)) => {
                let x = &mut s.export_queue.items[i];
                x.status = QueueStatus::Encoding;
                x.job = Some(job);
                x.error = None;
            }
            Err(e) => {
                let x = &mut s.export_queue.items[i];
                x.status = QueueStatus::Failed;
                x.error = Some(e.to_string());
                keep_written(s, i);
            }
        }
        if !wait {
            return;
        }
    }
}

/// Notes what the ended run of item `i` wrote as the item's own, so that the app need not ask before a retry writes it
/// again. A file at a name the run never opened, there before it or made by somebody else during it, is not. One that
/// somebody else puts in the place of a file the run did open counts as the run's.
fn keep_written(s: &mut Session, i: usize) {
    // a listing may spell a name in another letter case than the run wrote it with
    let key = |path: &str| queue_path_key(&Path::new(path).components().collect::<PathBuf>().to_string_lossy());
    let written: HashSet<String> = s.export_queue.items[i].written.paths().iter().map(|path| key(path)).collect();
    let now = ReplacedFile::of(s, &s.export_queue.items[i]);
    let it = &mut s.export_queue.items[i];
    it.left = now.into_iter().filter(|file| written.contains(&key(&file.path)) || it.left.contains(file)).collect();
}

/// Whether `item` would replace a file the window has not asked about: one there now that it did not agree to, and that
/// no run of the queue left.
fn changed_since_asked(s: &Session, item: &QueueItem) -> bool {
    let Some(agreed) = &item.agreed else { return false };
    // a file another export in the queue left (two exports can write the same captions) was made by the queue itself
    let ours = |file: &ReplacedFile| s.export_queue.items.iter().any(|other| other.left.contains(file));
    ReplacedFile::of(s, item).iter().any(|file| !agreed.contains(file) && !ours(file))
}

/// With `asked`, notes the files the ready items would replace now as agreed to, or those of the items `only`. Without,
/// what was noted before stays.
fn note_asked(s: &mut Session, p: &Value, only: Option<&[u64]>) {
    if !bool_p(p, "asked").unwrap_or(false) {
        return;
    }
    for i in 0..s.export_queue.items.len() {
        let it = &s.export_queue.items[i];
        if it.status != QueueStatus::Ready || only.is_some_and(|ids| !ids.contains(&it.id)) {
            continue;
        }
        // a bin export replaces no file
        let agreed = (!it.settings.exclusive_output).then(|| ReplacedFile::of(s, it).into_iter().collect());
        s.export_queue.items[i].agreed = agreed;
    }
}

fn queue_item_p(s: &Session, p: &Value, cmd: &str) -> Result<usize> {
    let id = u64_p(p, "id").ok_or_else(|| bad(cmd, "need `id` (see export.queue.list)"))?;
    s.export_queue.items.iter().position(|i| i.id == id).ok_or_else(|| bad(cmd, format!("no queued export {id}")))
}

/// The warning of a queued export whose name got a number.
pub const RENAMED_WARNING: &str = "another queued export writes to this file; numbered to keep both";

/// How a queued output is compared: case-insensitively, as on Windows and macOS (elsewhere this only
/// numbers a few more names).
fn queue_path_key(path: &str) -> String {
    path.to_lowercase()
}

/// Whether an export to `path` would replace a file: the file itself, or for an image sequence any
/// of its numbered stills ([`filmcraft_export::image_sequence_path`]: the stem, at least three
/// digits, the extension). Asked of the host too, whose files (web) are not on the native file
/// system: its listing is searched, and for a host that cannot list, the first still is checked
/// at every padding width.
fn output_occupied(s: &Session, path: &str, format: filmcraft_export::Format) -> bool {
    let there = |f: &str| Path::new(f).exists() || s.services.file_size(f).is_ok();
    if !format.is_image_sequence() {
        return there(path);
    }
    if (3..=9).any(|digits| there(&filmcraft_export::image_sequence_path(path, 0, 10u64.pow(digits)))) {
        return true;
    }
    let p = Path::new(path);
    let stem = p.file_stem().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_else(|| "png".into());
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    folder_names(s, dir).unwrap_or_default().iter().any(|name| {
        let name = name.to_lowercase();
        name.strip_prefix(stem.as_str())
            .and_then(|rest| rest.strip_suffix(ext.as_str()))
            .and_then(|rest| rest.strip_suffix('.'))
            .is_some_and(|digits| digits.len() >= 3 && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The names of the files in `dir`, from the disk and from the host, whose files (web) are not on it. `None` when the
/// folder may be there but neither can list it.
fn folder_names(s: &Session, dir: &Path) -> Option<Vec<String>> {
    let disk = std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>());
    let missing = matches!(&disk, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let host = s.services.list_entries(&dir.to_string_lossy()).and_then(std::result::Result::ok);
    if disk.is_err() && host.is_none() && !missing {
        return None;
    }
    let mut names = disk.unwrap_or_default();
    names.extend(host.into_iter().flatten().filter(|e| !e.is_dir).map(|e| e.name));
    Some(names)
}

/// The most stills looked for one by one in a folder that cannot be listed (55 minutes at 30 fps).
const STILLS_LOOKED_FOR: u64 = 100_000;

/// The names of the files there now that an export of `seq` with `settings` replaces: its own file, or the numbered
/// stills of an image sequence, then the caption file and the channel files of an OP-Atom MXF written beside it.
fn replaced_files(s: &Session, project: &Project, seq: ItemId, settings: &ExportSettings) -> Vec<String> {
    let mut found = Vec::new();
    let mut files = bin::opatom_audio_paths(&settings.path, settings);
    if !settings.is_image_sequence() {
        files.insert(0, settings.path.clone());
    } else if let Some(stills) = Stills::of(project, seq, settings) {
        let dir = Path::new(&settings.path).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let prefix = file_name(&stills.prefix);
        // the number of the still a file name ends with, and what is before it
        let numbered = |name: &str| {
            let body = name.strip_suffix(stills.ext.as_str())?.strip_suffix('.')?;
            let (lead, digits) = body.split_at_checked(body.len().checked_sub(stills.digits as usize)?)?;
            let number = digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse::<u64>().ok())??;
            (number < stills.count).then(|| (lead.to_owned(), number))
        };
        let (mut listed, mut others) = (HashSet::new(), HashSet::new());
        let names = folder_names(s, dir);
        // a folder that cannot be listed may still hold the stills: look for each by its name
        if names.is_none() {
            others.extend(0..stills.count.min(STILLS_LOOKED_FOR));
        }
        for name in names.into_iter().flatten() {
            let Some((lead, number)) = numbered(&name.to_lowercase()) else { continue };
            if lead == prefix {
                listed.insert(number);
                found.push(name);
            } else if !lead.is_ascii() && !prefix.is_ascii() {
                others.insert(number);
            }
        }
        // a file system may list an accent in another spelling than the path has it, and still take both for one name
        let own = others.difference(&listed).map(|number| filmcraft_export::image_sequence_path(&settings.path, *number, stills.count));
        found.extend(own.filter(|still| s.services.file_size(still).is_ok()).map(|still| file_name(&still)));
        found.sort();
        found.dedup();
    }
    if let Some(kind) = settings.caption_sidecar.as_deref()
        && (settings.caption_sidecar_every_frame || project.sequence(seq).is_some_and(|q| !q.caption_tracks.is_empty()))
        && let Some(format) = filmcraft_captions::Format::from_name(kind)
    {
        files.push(sidecar_path(&settings.path, kind, format));
    }
    found.extend(files.iter().filter(|file| s.services.file_size(file).is_ok()).map(|file| file_name(file)));
    found
}

/// A file an export would replace, as it was when this was made: another file under its name later, or the same one
/// written again, is not equal to it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReplacedFile {
    pub path: String,
    /// Its size and modification time, `None` where the host does not tell them.
    pub stamp: Option<filmcraft_project::FileStamp>,
}

impl ReplacedFile {
    /// The file at `path` as it is now.
    pub fn now(s: &Session, path: String) -> Self {
        Self { stamp: s.services.file_stamp(&path).ok().flatten(), path }
    }

    /// The files `names` of the folder an export to `output` writes to, as they are now.
    pub fn beside(s: &Session, output: &str, names: impl IntoIterator<Item = String>) -> Vec<Self> {
        let dir = Path::new(output).parent().unwrap_or(Path::new(""));
        names.into_iter().map(|name| Self::now(s, dir.join(name).to_string_lossy().into_owned())).collect()
    }

    /// The files a run of `item` would replace now.
    fn of(s: &Session, item: &QueueItem) -> Vec<Self> {
        Self::beside(s, &item.settings.path, replaced_files(s, &item.project, item.sequence, &item.settings))
    }
}

/// The files there now that running the queue would replace, for each export that would: the ones that wait, and the
/// ended one `retry` as [`queue_retry`] would run it, with the number it may get. Not the files an item wrote itself,
/// unchanged since.
pub fn queue_replaces(s: &Session, retry: Option<u64>) -> Vec<(u64, Vec<ReplacedFile>)> {
    let runs = s.export_queue.items.iter().filter(|i| i.status == QueueStatus::Ready || retry == Some(i.id));
    // a bin export replaces no file
    let replaces = runs.filter(|i| !i.settings.exclusive_output).map(|i| {
        let mut files = match QueueClaims::of(s, Some(i.id)).free_path(s, &i.project, i.sequence, &i.settings) {
            Some(path) if i.status != QueueStatus::Ready => {
                let settings = ExportSettings { path, ..i.settings.clone() };
                ReplacedFile::beside(s, &settings.path, replaced_files(s, &i.project, i.sequence, &settings))
            }
            _ => ReplacedFile::of(s, i),
        };
        files.retain(|file| !i.left.contains(file));
        (i.id, files)
    });
    replaces.filter(|(_, files)| !files.is_empty()).collect()
}

/// `path` with the first `_N` (from 2) that is `free`.
fn free_queue_path(path: &str, free: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = match path.rsplit_once('.') {
        Some((a, e)) if !e.contains(['/', '\\']) => (a, Some(e)),
        _ => (path, None),
    };
    (2..)
        .map(|n| match ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        })
        .take(100_000)
        .find(|c| free(c))
        .unwrap_or_else(|| path.to_string())
}

/// The numbered stills an image-sequence export writes ([`filmcraft_export::image_sequence_path`]):
/// `prefix` (the lower-cased path up to the frame number), frame numbers `0..count` padded to
/// `digits`, then `.ext`.
#[derive(Debug, Clone, PartialEq)]
struct Stills {
    prefix: String,
    ext: String,
    digits: u32,
    count: u64,
}

impl Stills {
    fn of(project: &Project, seq: ItemId, settings: &ExportSettings) -> Option<Stills> {
        let count = sequence_count(project, seq, settings)?;
        let digits = u32::try_from(count.saturating_sub(1).max(1).to_string().len().max(3)).ok()?;
        let first = filmcraft_export::image_sequence_path(&settings.path, 0, count).to_lowercase();
        let (body, ext) = first.rsplit_once('.')?;
        let prefix = body.get(..body.len().checked_sub(digits as usize)?)?;
        Some(Stills { prefix: prefix.to_string(), ext: ext.to_string(), digits, count })
    }

    /// Whether a still of `self` has the name of a still of `other`. With one prefix extending the
    /// other by digits `s` (`shot` and `shot1`), the shorter one's frame numbers must be `s`
    /// followed by the longer one's: the smallest, `s × 10^digits`, must be one it writes.
    fn overlap(&self, other: &Stills) -> bool {
        if self.ext != other.ext {
            return false;
        }
        let (short, long) = if self.prefix.len() <= other.prefix.len() { (self, other) } else { (other, self) };
        let Some(s) = long.prefix.strip_prefix(short.prefix.as_str()) else { return false };
        if !s.bytes().all(|b| b.is_ascii_digit()) || u32::try_from(s.len()).ok().and_then(|n| n.checked_add(long.digits)) != Some(short.digits) {
            return false;
        }
        let lead: u64 = if s.is_empty() {
            0
        } else {
            match s.parse() {
                Ok(v) => v,
                Err(_) => return false,
            }
        };
        10u64.checked_pow(long.digits).and_then(|m| lead.checked_mul(m)).is_some_and(|first| first < short.count)
    }
}

/// The outputs queue items hold: an item that will write or has written its file keeps it, so
/// another with the same output gets the next free `_N` instead of overwriting it (#4175).
/// Cancelled and failed items let go. Image sequences hold the stills they write.
struct QueueClaims {
    /// As [`queue_path_key`]s.
    paths: Vec<String>,
    stills: Vec<Stills>,
}

impl QueueClaims {
    /// What the queue's items hold, except item `except`.
    fn of(s: &Session, except: Option<u64>) -> QueueClaims {
        let mut c = QueueClaims { paths: Vec::new(), stills: Vec::new() };
        for i in
            s.export_queue.items.iter().filter(|i| Some(i.id) != except && matches!(i.status, QueueStatus::Ready | QueueStatus::Encoding | QueueStatus::Done))
        {
            c.add(&i.project, i.sequence, &i.settings);
        }
        c
    }

    fn add(&mut self, project: &Project, seq: ItemId, settings: &ExportSettings) {
        self.paths.push(queue_path_key(&settings.path));
        self.stills.extend(Stills::of(project, seq, settings));
    }

    /// Whether an export of `seq` with `settings` would write what the queue holds.
    fn holds(&self, project: &Project, seq: ItemId, settings: &ExportSettings) -> bool {
        self.paths.contains(&queue_path_key(&settings.path)) || Stills::of(project, seq, settings).is_some_and(|x| self.stills.iter().any(|t| t.overlap(&x)))
    }

    /// `settings.path`, or when the queue or a file holds it, the first free `_N` of it.
    fn free_path(&self, s: &Session, project: &Project, seq: ItemId, settings: &ExportSettings) -> Option<String> {
        if !self.holds(project, seq, settings) {
            return None;
        }
        Some(free_queue_path(&settings.path, |c| {
            let mut t = settings.clone();
            t.path = c.to_string();
            !self.holds(project, seq, &t) && !output_occupied(s, c, settings.format)
        }))
    }
}

fn queue_add(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.queue.add";
    let (preset, settings) = settings_from_params(s, p, cmd)?;
    let seqs: Vec<ItemId> = match p.get("sequences").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_u64).map(ItemId).collect(),
        None => vec![sequence_param(s, p, cmd)?],
    };
    if seqs.is_empty() {
        return Err(bad(cmd, "no sequences"));
    }
    for q in &seqs {
        if s.project.sequence(*q).is_none() {
            return Err(bad(cmd, format!("{} is not a sequence", q.0)));
        }
    }
    let ranges: Vec<Option<&Value>> = match p.get("ranges").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => a.iter().map(Some).collect(),
        _ => vec![p.get("range")],
    };
    let project = s.project.clone();
    let many = seqs.len() * ranges.len() > 1;
    let mut n = 0usize;
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    for &seq in &seqs {
        for r in &ranges {
            let mut st = settings.clone();
            let times = match r {
                Some(v) if v.is_object() => *v,
                _ => p,
            };
            let (range, range_warnings) = range_param(s, &project, seq, *r, times, cmd)?;
            st.range = range;
            warnings.extend(range_warnings);
            // several ranges of one sequence get numbered names; several sequences their own names
            let suffix = if many && (ranges.len() > 1 || str_p(p, "path").is_some_and(|x| !is_folder(&expand_home(x)))) { Some(n) } else { None };
            st.path = output_path(s, p, seq, &st, suffix);
            n += 1;
            items.push(PendingExport { sequence: seq, settings: st, source_item: None });
        }
    }
    bin::check_output_reservations(s, &project, &items)?;
    let mut claims = QueueClaims::of(s, None);
    for item in &mut items {
        if let Some(path) = claims.free_path(s, &project, item.sequence, &item.settings) {
            item.settings.path = path;
            warnings.push(RENAMED_WARNING);
        }
        claims.add(&project, item.sequence, &item.settings);
    }
    let ids = enqueue(s, p, project, preset.as_ref(), items);
    Ok(json!({"added": ids, "items": queue_list_json(s), "warnings": warnings}))
}

struct PendingExport {
    sequence: ItemId,
    settings: ExportSettings,
    source_item: Option<ItemId>,
}

fn enqueue(s: &mut Session, p: &Value, project: Arc<Project>, preset: Option<&ExportPreset>, items: Vec<PendingExport>) -> Vec<u64> {
    let mut ids = Vec::new();
    for PendingExport { sequence, settings, source_item } in items {
        s.export_queue.next_id += 1;
        let id = s.export_queue.next_id;
        let name = project.item(sequence).map(|i| i.name.clone()).unwrap_or_default();
        s.export_queue.items.push(QueueItem {
            id,
            sequence,
            sequence_name: name,
            source_item,
            preset: preset.map(|x| x.name.clone()).unwrap_or_default(),
            settings,
            status: QueueStatus::Ready,
            job: None,
            error: None,
            reached: None,
            written: Default::default(),
            left: HashSet::new(),
            agreed: None,
            project: project.clone(),
        });
        ids.push(id);
    }
    note_asked(s, p, Some(&ids));
    if bool_p(p, "start").unwrap_or(false) {
        s.export_queue.running = true;
        pump_queue(s, bool_p(p, "wait").unwrap_or(false));
    }
    ids
}

fn queue_list_json(s: &Session) -> Value {
    Value::Array(s.export_queue.items.iter().map(|i| item_json(s, i)).collect())
}

fn queue_list(s: &mut Session, _: &Value) -> Result<Value> {
    pump_queue(s, false);
    Ok(json!({"running": s.export_queue.running, "items": queue_list_json(s)}))
}

fn queue_start(s: &mut Session, p: &Value) -> Result<Value> {
    if !s.export_queue.items.iter().any(|i| matches!(i.status, QueueStatus::Ready | QueueStatus::Encoding)) {
        return Err(bad("export.queue.start", "nothing to export: the queue has no ready items"));
    }
    note_asked(s, p, None);
    s.export_queue.running = true;
    pump_queue(s, bool_p(p, "wait").unwrap_or(false));
    Ok(json!({"running": s.export_queue.running, "items": queue_list_json(s)}))
}

fn queue_stop(s: &mut Session, _: &Value) -> Result<Value> {
    // the encode in progress finishes; nothing new starts
    s.export_queue.running = false;
    Ok(json!({"running": false, "items": queue_list_json(s)}))
}

fn cancel_item(s: &mut Session, i: usize) {
    let it = &mut s.export_queue.items[i];
    match it.status {
        QueueStatus::Encoding => {
            if let Some(j) = it.job.and_then(|id| s.jobs.iter().find(|j| j.id == id)) {
                j.progress.cancel.store(true, Ordering::Relaxed);
            }
            // settled to Cancelled by `pump_queue` when the job stops
        }
        QueueStatus::Ready => it.status = QueueStatus::Cancelled,
        _ => {}
    }
}

fn queue_cancel(s: &mut Session, p: &Value) -> Result<Value> {
    // the item the call cancels, when it names one: the wait below is for that item alone
    let mut target = None;
    if p.get("id").is_some() {
        let i = queue_item_p(s, p, "export.queue.cancel")?;
        cancel_item(s, i);
        target = Some(i);
    } else {
        s.export_queue.running = false;
        for i in 0..s.export_queue.items.len() {
            cancel_item(s, i);
        }
    }
    // wait for a cancelled encode to stop (there is no encode thread, clock or sleep on wasm32)
    if bool_p(p, "wait").unwrap_or(false) && !cfg!(target_arch = "wasm32") {
        let t0 = web_time::Instant::now();
        let encoding = |s: &Session| match target {
            Some(i) => s.export_queue.items.get(i).is_some_and(|it| it.status == QueueStatus::Encoding),
            None => s.export_queue.items.iter().any(|it| it.status == QueueStatus::Encoding),
        };
        while encoding(s) && t0.elapsed() < std::time::Duration::from_secs(60) {
            let running = s.export_queue.running;
            s.export_queue.running = false;
            pump_queue(s, false);
            s.export_queue.running = running;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    Ok(json!({"items": queue_list_json(s)}))
}

fn queue_retry(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.queue.retry";
    let i = queue_item_p(s, p, cmd)?;
    let Some(it) = s.export_queue.items.get(i) else { return Err(bad(cmd, "no such item")) };
    if matches!(it.status, QueueStatus::Encoding | QueueStatus::Ready) {
        return Err(bad(cmd, "only finished, failed or cancelled exports can be retried"));
    }
    let mut warnings = Vec::new();
    let renamed = if it.settings.exclusive_output {
        // a bin export keeps its files: a retry takes an unused name where the old one is gone or taken
        Some(bin::retry_path(s, it)?)
    } else {
        // a cancelled or failed item let go of its file: if another item has it since, number this one
        let renamed = QueueClaims::of(s, Some(it.id)).free_path(s, &it.project, it.sequence, &it.settings);
        if renamed.is_some() {
            warnings.push(RENAMED_WARNING);
        }
        renamed
    };
    let Some(it) = s.export_queue.items.get_mut(i) else { return Err(bad(cmd, "no such item")) };
    if let Some(path) = renamed {
        it.settings.path = path;
    }
    it.status = QueueStatus::Ready;
    it.error = None;
    it.reached = None;
    it.job = None;
    // what was agreed to for the old run may name another path
    it.agreed = None;
    let id = it.id;
    let start = bool_p(p, "start").unwrap_or(false);
    // the queue runs the ones that wait too; without `start` this one is agreed to now, as export.queue.add does
    note_asked(s, p, (!start).then_some(&[id][..]));
    if start {
        s.export_queue.running = true;
        pump_queue(s, bool_p(p, "wait").unwrap_or(false));
    }
    Ok(json!({"items": queue_list_json(s), "warnings": warnings}))
}

fn queue_remove(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.queue.remove";
    let i = queue_item_p(s, p, cmd)?;
    if s.export_queue.items[i].status == QueueStatus::Encoding {
        return Err(bad(cmd, "cancel the export before removing it"));
    }
    s.export_queue.items.remove(i);
    Ok(json!({"items": queue_list_json(s)}))
}

fn queue_move(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.queue.move";
    let i = queue_item_p(s, p, cmd)?;
    let n = s.export_queue.items.len() as i64;
    let to = match (p.get("to").and_then(Value::as_i64), p.get("by").and_then(Value::as_i64)) {
        (Some(t), _) => t,
        (None, Some(b)) => (i as i64).saturating_add(b),
        _ => return Err(bad(cmd, "need `to` (index) or `by` (±n)")),
    }
    .clamp(0, n - 1) as usize;
    let it = s.export_queue.items.remove(i);
    s.export_queue.items.insert(to, it);
    Ok(json!({"items": queue_list_json(s)}))
}

fn queue_clear(s: &mut Session, p: &Value) -> Result<Value> {
    let all = bool_p(p, "all").unwrap_or(false);
    if all && s.export_queue.items.iter().any(|i| i.status == QueueStatus::Encoding) {
        return Err(bad("export.queue.clear", "an export is encoding; cancel it first"));
    }
    s.export_queue.items.retain(|i| !all && matches!(i.status, QueueStatus::Ready | QueueStatus::Encoding));
    Ok(json!({"items": queue_list_json(s)}))
}

// ---------------------------------------------------------------------------------------------
// quick export, resolve, presets commands
// ---------------------------------------------------------------------------------------------

fn quick(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.quick";
    let name = str_p(p, "preset").map(str::to_string).or_else(|| s.export_queue.quick_preset.clone()).unwrap_or_else(|| DEFAULT_PRESET.to_string());
    let mut q = p.clone();
    if !q.is_object() {
        q = json!({});
    }
    q["preset"] = json!(name);
    let seq = sequence_param(s, &q, cmd)?;
    let (preset, mut settings) = settings_from_params(s, &q, cmd)?;
    let project = s.project.clone();
    let (range, warnings) = range_with_warnings(s, &project, seq, q.get("range"), &q, cmd)?;
    settings.range = range;
    settings.path = output_path(s, &q, seq, &settings, None);
    let wait = bool_p(p, "wait").unwrap_or(false);
    let path = settings.path.clone();
    let files = sequence_files(&project, seq, &settings);
    let (id, _) = spawn_export(s, project, seq, settings, format!("Quick Export {}", file_name(&path)), crate::JobKind::QuickExport, wait)?;
    let used = preset.map(|x| x.name).unwrap_or(name);
    s.export_queue.quick_preset = Some(used.clone());
    let mut out = json!({"job": id, "preset": used, "warnings": warnings});
    output_json(&mut out, &path, files);
    Ok(out)
}

fn resolve(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.resolve";
    let seq = sequence_param(s, p, cmd)?;
    let (preset, mut settings) = settings_from_params(s, p, cmd)?;
    let project = s.project.clone();
    let (range, warnings) = range_with_warnings(s, &project, seq, p.get("range"), p, cmd)?;
    settings.range = range;
    settings.path = output_path(s, p, seq, &settings, None);
    if bool_p(p, "queued").unwrap_or(false)
        && let Some(path) = QueueClaims::of(s, None).free_path(s, &project, seq, &settings)
    {
        settings.path = path;
    }
    let q = project.sequence(seq).ok_or(EngineError::NoSequence)?;
    let range = filmcraft_export::export_range(&project, seq, &settings).map_err(|e| EngineError::Other(e.to_string()))?;
    let (w, h, rate, sr) = (q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
    let r = settings.resolve(w, h, rate, sr);
    let (f0, f1) = filmcraft_export::frame_span(r.rate, range);
    let summary = settings.summary(w, h, rate, sr, range.duration);
    let mut out = json!({
        "preset": preset.map(|x| x.name),
        "settings": settings,
        "range": {"start": range.start.0, "duration": range.duration.0, "seconds": range.duration.seconds()},
        "frames": f1 - f0,
        "warnings": warnings,
        "output": {"width": r.width, "height": r.height, "fps": r.rate.label(), "sampleRate": r.sample_rate, "channels": r.channels,
                   "targetKbps": r.target_kbps, "maxKbps": r.max_kbps, "keyframeDistance": r.keyint},
        "summary": summary,
        "source": format!("Sequence, {}x{}, {} fps, {} Hz", w, h, rate.label(), sr),
    });
    if bool_p(p, "checkFiles").unwrap_or(false) {
        out["replaces"] = json!(replaced_files(s, &project, seq, &settings));
    }
    Ok(out)
}

fn preset_json(s: &Session, pr: &ExportPreset, full: bool) -> Value {
    let mut v = json!({
        "name": pr.name,
        "category": pr.category,
        "description": pr.description,
        "builtin": pr.builtin,
        "favorite": s.export_presets.is_favorite(&pr.name),
        "format": pr.settings.format.id(),
        "formatLabel": pr.settings.format.label(),
        "extension": pr.settings.extension(),
        "frameSize": pr.settings.frame_size,
    });
    if full {
        v["settings"] = serde_json::to_value(&pr.settings).unwrap_or_default();
    }
    v
}

/// Lower-cased alphanumerics only, so `h264`, `h.264` and `H.264` compare equal.
fn squash_alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn presets_list(s: &mut Session, p: &Value) -> Result<Value> {
    let query = str_p(p, "query").unwrap_or("").to_ascii_lowercase();
    let squashed = squash_alnum(&query);
    let cat = str_p(p, "category").map(str::to_ascii_lowercase);
    let fav = bool_p(p, "favorites").unwrap_or(false);
    let fmt = str_p(p, "format").and_then(Format::from_name);
    let v: Vec<Value> = s
        .export_presets
        .all()
        .iter()
        .filter(|x| {
            query.is_empty()
                || x.name.to_ascii_lowercase().contains(&query)
                || x.description.to_ascii_lowercase().contains(&query)
                || x.category.to_ascii_lowercase().contains(&query)
                // The format id (`h264`) and label (`H.264`) are equivalent spellings.
                || (!squashed.is_empty()
                    && (squash_alnum(x.settings.format.id()).contains(&squashed)
                        || squash_alnum(x.settings.format.label()).contains(&squashed)))
        })
        .filter(|x| cat.as_ref().is_none_or(|c| x.category.to_ascii_lowercase() == *c))
        .filter(|x| !fav || s.export_presets.is_favorite(&x.name))
        .filter(|x| fmt.is_none_or(|f| x.settings.format == f))
        .map(|x| preset_json(s, x, false))
        .collect();
    Ok(json!({"presets": v, "default": DEFAULT_PRESET}))
}

fn presets_get(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").ok_or_else(|| bad("export.presets.get", "need `name`"))?;
    let pr = s.export_presets.find(name).ok_or_else(|| bad("export.presets.get", format!("no export preset named `{name}`")))?;
    Ok(preset_json(s, &pr, true))
}

fn presets_save(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.presets.save";
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "need a `name`"))?.to_string();
    if filmcraft_export::presets::find_builtin(&name).is_some() {
        return Err(bad(cmd, format!("`{name}` is a built-in preset; choose another name")));
    }
    // the settings: `settings` (over `from`, a preset to start from), plus flat overrides
    let mut q = p.clone();
    if let Some(from) = str_p(p, "from") {
        q["preset"] = json!(from);
    } else if let Some(o) = q.as_object_mut() {
        o.remove("preset");
    }
    let (_, mut settings) = settings_from_params(s, &q, cmd)?;
    settings.path.clear();
    settings.range = None;
    let k = preset_key(&name);
    let existing = s.export_presets.user.iter().position(|x| preset_key(&x.name) == k);
    if existing.is_some() && !bool_p(p, "overwrite").unwrap_or(true) {
        return Err(bad(cmd, format!("a preset named `{name}` exists")));
    }
    let pr = ExportPreset {
        name: name.clone(),
        category: str_p(p, "category").unwrap_or("User").to_string(),
        description: str_p(p, "description").map(str::to_string).unwrap_or_else(|| format!("{} (custom)", settings.format.label())),
        settings,
        builtin: false,
    };
    match existing {
        Some(i) => s.export_presets.user[i] = pr,
        None => s.export_presets.user.push(pr),
    }
    s.export_presets.persist().map_err(EngineError::Other)?;
    Ok(json!({"name": name}))
}

fn presets_delete(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.presets.delete";
    let name = str_p(p, "name").ok_or_else(|| bad(cmd, "need `name`"))?;
    let k = preset_key(name);
    let n = s.export_presets.user.len();
    s.export_presets.user.retain(|x| preset_key(&x.name) != k);
    if s.export_presets.user.len() == n {
        return Err(bad(
            cmd,
            if filmcraft_export::presets::find_builtin(name).is_some() {
                format!("`{name}` is built in and cannot be deleted")
            } else {
                format!("no user preset named `{name}`")
            },
        ));
    }
    s.export_presets.favorites.retain(|f| preset_key(f) != k);
    s.export_presets.persist().map_err(EngineError::Other)?;
    Ok(json!({"deleted": name}))
}

fn presets_favorite(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.presets.favorite";
    let name = str_p(p, "name").ok_or_else(|| bad(cmd, "need `name`"))?;
    let pr = s.export_presets.find(name).ok_or_else(|| bad(cmd, format!("no export preset named `{name}`")))?;
    let on = bool_p(p, "favorite").unwrap_or(!s.export_presets.is_favorite(&pr.name));
    let k = preset_key(&pr.name);
    s.export_presets.favorites.retain(|f| preset_key(f) != k);
    if on {
        s.export_presets.favorites.push(pr.name.clone());
    }
    s.export_presets.persist().map_err(EngineError::Other)?;
    Ok(json!({"name": pr.name, "favorite": on}))
}

fn presets_import(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.presets.import";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`"))?;
    let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let f = parse_file(&bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let mut names = Vec::new();
    let mut incoming = Vec::with_capacity(f.presets.len());
    for mut pr in f.presets {
        if filmcraft_export::presets::find_builtin(&pr.name).is_some() {
            pr.name = format!("{} (imported)", pr.name);
        }
        pr.builtin = false;
        names.push(pr.name.clone());
        incoming.push(pr);
    }
    crate::presets::merge_by_key(&mut s.export_presets.user, incoming, |x| preset_key(&x.name));
    s.export_presets.persist().map_err(EngineError::Other)?;
    Ok(json!({"imported": names}))
}

fn presets_export(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "export.presets.export";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`"))?;
    let list: Vec<ExportPreset> = match p.get("names").and_then(Value::as_array) {
        Some(names) => names
            .iter()
            .filter_map(Value::as_str)
            .map(|n| s.export_presets.find(n).ok_or_else(|| bad(cmd, format!("no export preset named `{n}`"))))
            .collect::<Result<_>>()?,
        None => s.export_presets.user.clone(),
    };
    let favs: Vec<String> = s.export_presets.favorites.iter().filter(|f| list.iter().any(|x| preset_key(&x.name) == preset_key(f))).cloned().collect();
    s.services.write_file(path, &file_bytes(&list, &favs)).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    Ok(json!({"path": path, "presets": list.len()}))
}

fn formats(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(Value::Array(
        Format::ALL
            .iter()
            .map(|f| {
                let st = ExportSettings { format: *f, ..Default::default() };
                json!({"id": f.id(), "label": f.label(), "extension": f.extension(), "video": st.has_video(), "audio": st.has_audio() || !st.has_video(),
                       "imageSequence": st.is_image_sequence(), "available": filmcraft_export::available(*f)})
            })
            .collect(),
    ))
}

type Run = fn(&mut Session, &Value) -> Result<Value>;

fn spec(
    id: &'static str,
    label: &'static str,
    params: &'static str,
    enabled: fn(&Session) -> std::result::Result<(), String>,
    run: Run,
    journal: bool,
) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec("export.presets.list", "List Export Presets", r#"{"query":str?,"category":str?,"format":str?,"favorites":bool?}"#, always, presets_list, false),
        spec("export.presets.get", "Get Export Preset", r#"{"name":str}"#, always, presets_get, false),
        spec(
            "export.presets.save",
            "Save Export Preset",
            r#"{"name":str,"from":str?,"settings":ExportSettings?,"category":str?,"description":str?,"overwrite":bool=true, …flat overrides}"#,
            always,
            presets_save,
            true,
        ),
        spec("export.presets.delete", "Delete Export Preset", r#"{"name":str}"#, always, presets_delete, true),
        spec("export.presets.favorite", "Favorite Export Preset", r#"{"name":str,"favorite":bool?}"#, always, presets_favorite, true),
        spec("export.presets.import", "Import Export Presets", r#"{"path":str}"#, always, presets_import, true),
        spec("export.presets.export", "Export Export Presets", r#"{"path":str,"names":[str]?}"#, always, presets_export, false),
        spec("export.formats", "List Export Formats", "{}", always, formats, false),
        spec("export.resolve", "Resolve Export Settings", "{…settings params, \"path\":str?, \"queued\":bool?, \"checkFiles\":bool?}", has_seq, resolve, false),
        spec(
            "export.queue.add",
            "Send to Export Queue",
            r#"{…settings params,"path":str|dir?,"sequences":[id]?,"ranges":[range]?,"start":bool?,"wait":bool?,"asked":bool?}"#,
            has_seq,
            queue_add,
            true,
        ),
        spec(
            "export.queue.addBin",
            "Send Bin to Export Queue",
            r#"{…settings params,"bin":id,"path":dir?,"start":bool?,"wait":bool?}"#,
            always,
            bin::queue_add_bin,
            true,
        ),
        spec("export.queue.list", "List Export Queue", "{}", always, queue_list, false),
        spec("export.queue.start", "Start Export Queue", r#"{"wait":bool=false,"asked":bool=false}"#, always, queue_start, true),
        spec("export.queue.stop", "Stop Export Queue", "{}", always, queue_stop, true),
        spec("export.queue.cancel", "Cancel Queued Export", r#"{"id":id?,"wait":bool?}"#, always, queue_cancel, true),
        spec("export.queue.retry", "Retry Queued Export", r#"{"id":id,"start":bool?,"wait":bool?,"asked":bool?}"#, always, queue_retry, true),
        spec("export.queue.remove", "Remove Queued Export", r#"{"id":id}"#, always, queue_remove, true),
        spec("export.queue.move", "Reorder Queued Export", r#"{"id":id,"to":index?,"by":int?}"#, always, queue_move, true),
        spec("export.queue.clear", "Clear Finished Exports", r#"{"all":bool=false}"#, always, queue_clear, true),
        spec("export.quick", "Quick Export", r#"{"preset":str?,"path":str?,"wait":bool?, …settings params}"#, has_seq, quick, true),
    ]
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    /// A panicking job body must leave the job finished with an error, not "running" forever.
    #[test]
    fn panicking_job_is_reported_as_failed() {
        let progress: Arc<filmcraft_export::Progress> = Arc::default();
        let result: Arc<std::sync::Mutex<Option<std::result::Result<filmcraft_export::Report, String>>>> = Arc::default();
        let run = guard_job(progress.clone(), result.clone(), || panic!("job bug"));
        std::thread::spawn(run).join().expect("the guard catches the panic");
        assert!(progress.finished.load(Ordering::Relaxed));
        assert!(progress.error.lock().unwrap().is_some());
        assert!(matches!(&*result.lock().unwrap(), Some(Err(_))));
    }
}

#[cfg(test)]
mod stills_tests {
    use super::Stills;

    fn stills(prefix: &str, count: u64) -> Stills {
        let digits = count.saturating_sub(1).max(1).to_string().len().max(3) as u32;
        Stills { prefix: prefix.into(), ext: "png".into(), digits, count }
    }

    /// Two image sequences share a still exactly when one's names are among the other's.
    #[test]
    fn image_sequences_overlap_when_they_write_a_same_named_still() {
        // still.png, 1001 frames: still0000 … still1000; still0.png, 1 frame: still0000
        assert!(stills("still", 1001).overlap(&stills("still0", 1)));
        assert!(stills("still0", 1).overlap(&stills("still", 1001)));
        // still1.png writes still1000 …: still.png reaches still1000 only from 1001 frames
        assert!(stills("still", 1001).overlap(&stills("still1", 5)));
        assert!(!stills("still", 1000).overlap(&stills("still1", 5)));
        // 3-digit numbers never meet still0's 4-digit ones
        assert!(!stills("still", 642).overlap(&stills("still0", 1)));
        // the same prefix and width share frame 0; other widths share nothing
        assert!(stills("still", 10).overlap(&stills("still", 20)));
        assert!(!stills("still", 10).overlap(&stills("still", 2000)));
        // not digits, another extension, another name
        assert!(!stills("still", 2000).overlap(&stills("stillx", 1)));
        let mut tif = stills("still0", 1);
        tif.ext = "tif".into();
        assert!(!stills("still", 1001).overlap(&tif));
        assert!(!stills("shot", 1001).overlap(&stills("still0", 1)));
        // huge counts and prefixes do not overflow
        assert!(!stills("s", u64::MAX).overlap(&stills("s99999999999999999999999", 1)));
    }
}
