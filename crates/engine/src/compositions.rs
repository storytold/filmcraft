//! Saved compositions as ordinary source items. The native desktop
//! registers a native provider. The project keeps the file and stable item ID.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_media::{MediaError, MediaInfo, MediaKind, SharedSource, VideoStreamInfo};
use filmcraft_project::{FileRecord, Interpretation, ItemKind, MediaClip, MediaRef};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, bin_p, str_p};
use crate::media_pool::{Identify, read_record};
use crate::{Services, Session};

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub name: String,
    pub folder: String,
    pub width: u32,
    pub height: u32,
    pub duration: Tick,
    pub frame_rate: FrameRate,
    pub par: (u32, u32),
    pub has_audio: bool,
    pub root: bool,
}

/// The desktop picker can request local consent for this exact revision.
/// The closure stays in memory. Commands and saved links only get the entries.
pub type Confirm = Box<dyn Fn() -> Result<(), String> + Send + Sync>;
pub struct Selection {
    pub entries: Vec<Entry>,
    pub confirm: Option<Confirm>,
}

type List = fn(&Path) -> Result<Selection, String>;
type Open = fn(&Path, u64, RenderIssues) -> Result<SharedSource, String>;
type Validate = fn(&Path, &[u64]) -> Result<(), String>;
struct Provider {
    list: List,
    open: Open,
    validate: Validate,
}
static PROVIDER: OnceLock<Provider> = OnceLock::new();

/// A monitor can replace a failed frame and an audio mixer can fill a hole
/// with silence. Carry the original error to the owning pool or export even
/// when those consumers do not return it. Export workers never share the
/// monitor's latch, even if they read the very same project.
#[derive(Clone, Default)]
pub struct RenderIssues {
    first: Arc<Mutex<Option<String>>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl RenderIssues {
    pub(crate) fn for_export(cancel: Arc<AtomicBool>) -> Self {
        Self { cancel: Some(cancel), ..Self::default() }
    }

    pub fn report(&self, error: &str) {
        let mut slot = self.first.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.get_or_insert_with(|| error.to_owned());
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    pub fn take(&self) -> Option<String> {
        self.first.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

#[cfg(test)]
mod tests;

/// Register once at application startup. The validator checks selected graphs
/// together, without constructing a renderer for each requested source.
pub fn register(list: List, open: Open, validate: Validate) -> Result<(), String> {
    PROVIDER.set(Provider { list, open, validate }).map_err(|_| "a composition renderer is already registered".to_string())
}

pub fn available() -> bool {
    PROVIDER.get().is_some()
}

pub fn media_info(entry: &Entry) -> MediaInfo {
    MediaInfo {
        name: entry.name.clone(),
        kind: MediaKind::Movie,
        duration: entry.duration,
        video: Some(VideoStreamInfo {
            width: entry.width,
            height: entry.height,
            frame_rate: entry.frame_rate,
            par: entry.par,
            codec: "Composition".into(),
            pixel_format: "RGBA 32-bit float".into(),
            color: filmcraft_color::ColorInfo { transfer: filmcraft_color::Transfer::Linear, ..filmcraft_color::ColorInfo::SRGB_FULL },
            has_alpha: true,
            bitrate: None,
            hdr: None,
            color_assumed: None,
            dolby_vision: None,
            dolby_vision_switches: false,
        }),
        audio_streams: entry
            .has_audio
            .then(|| filmcraft_media::AudioStreamInfo { sample_rate: 48_000, channels: 2, codec: "PCM (composition)".into(), bits_per_sample: Some(32) })
            .into_iter()
            .collect(),
        container: "EffectCraft".into(),
        start_timecode: None,
        drop_frame_timecode: false,
        file_size: None,
    }
}

fn provider(path: &Path, services: &dyn Services) -> Result<&'static Provider, MediaError> {
    let provider = PROVIDER.get().ok_or_else(|| MediaError::Offline("no composition renderer is registered".into()))?;
    if !services.allow_composition(path) {
        return Err(MediaError::Offline("native composition access is unavailable on this host".into()));
    }
    let file = path.to_str().ok_or_else(|| MediaError::Io("invalid project path".into()))?;
    services.file_size(file).map_err(|e| MediaError::Offline(e.to_string()))?;
    Ok(provider)
}

/// Enumerate metadata without creating a renderer per composition.
pub fn list(path: &Path, services: &dyn Services) -> Result<Vec<Entry>, MediaError> {
    Ok(list_for_picker(path, services)?.entries)
}

pub fn list_for_picker(path: &Path, services: &dyn Services) -> Result<Selection, MediaError> {
    selection(path, provider(path, services)?)
}

fn selection(path: &Path, provider: &Provider) -> Result<Selection, MediaError> {
    let selection = (provider.list)(path).map_err(MediaError::Decode)?;
    let mut ids = BTreeSet::new();
    for entry in &selection.entries {
        if !ids.insert(entry.id) {
            return Err(MediaError::Decode(format!("duplicate composition ID {}", entry.id)));
        }
    }
    Ok(selection)
}

pub(crate) struct Catalog {
    pub entries: BTreeMap<u64, Entry>,
    pub record: FileRecord,
}

/// One verified metadata read for all the items linked to this project.
pub(crate) fn catalog(file: &str, services: &dyn Services, selected: Option<&[u64]>) -> Result<Catalog, MediaError> {
    let path = Path::new(file);
    let provider = provider(path, services)?;
    let record = read_record(file, services, Identify::Required)?;
    let entries: BTreeMap<_, _> = selection(path, provider)?.entries.into_iter().map(|e| (e.id, e)).collect();
    if let Some(selected) = selected {
        let mut unique = BTreeSet::new();
        for &id in selected {
            if !entries.contains_key(&id) || !unique.insert(id) {
                return Err(MediaError::Unsupported(format!("unknown or repeated composition ID {id}")));
            }
        }
        (provider.validate)(path, selected).map_err(MediaError::Unsupported)?;
    }
    verify(file, &record, services)?;
    Ok(Catalog { entries, record })
}

pub(crate) fn open(file: &str, id: u64, services: &dyn Services, issues: RenderIssues) -> Result<SharedSource, MediaError> {
    let path = Path::new(file);
    (provider(path, services)?.open)(path, id, issues).map_err(MediaError::Offline)
}

/// Reopen through the provider with a record that still describes the source
/// after it loads. A concurrent project save must not rebind the wrong file.
pub(crate) fn open_recorded(file: &str, id: u64, services: &dyn Services, issues: RenderIssues) -> Result<(SharedSource, FileRecord), MediaError> {
    let path = Path::new(file);
    let provider = provider(path, services)?;
    let before = read_record(file, services, Identify::Required)?;
    let source = (provider.open)(path, id, issues).map_err(MediaError::Offline)?;
    verify(file, &before, services)?;
    Ok((source, before))
}

fn verify(file: &str, record: &FileRecord, services: &dyn Services) -> Result<(), MediaError> {
    if *record != read_record(file, services, Identify::Required)? {
        return Err(MediaError::Io("composition project changed while opening".into()));
    }
    Ok(())
}

const LIST: &str = "media.listCompositions";
const IMPORT: &str = "media.importCompositions";

fn list_command(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad(LIST, "need a project path"))?;
    let entries = list(Path::new(path), &*s.services)?;
    Ok(json!({"compositions": entries.iter().map(|e| json!({
        "id": e.id, "name": e.name, "folder": e.folder, "width": e.width, "height": e.height,
        "duration": e.duration.seconds(), "frameRate": e.frame_rate.as_f64(), "root": e.root,
        "pixelAspect": e.par, "hasAudio": e.has_audio
    })).collect::<Vec<_>>()}))
}

fn import(s: &mut Session, p: &Value) -> crate::Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad(IMPORT, "need a project path"))?;
    let bin = bin_p(s, p, IMPORT)?;
    let requested = p.get("compositions").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or_else(|| bad(IMPORT, "select at least one composition"))?;
    let ids = requested.iter().map(|v| v.as_u64().ok_or_else(|| bad(IMPORT, "expected a composition ID"))).collect::<crate::Result<Vec<_>>>()?;
    let Catalog { mut entries, record } = catalog(path, &*s.services, Some(&ids))?;
    // Validate the entire selection before editing. The pool opens each source
    // lazily, so importing a folder does not allocate a renderer for every item.
    let mut selected = Vec::new();
    for id in ids {
        let entry = entries.remove(&id).ok_or_else(|| bad(IMPORT, format!("unknown or repeated composition ID {id}")))?;
        filmcraft_project::validate_frame_size(entry.width, entry.height).map_err(|why| bad(IMPORT, why))?;
        let info = media_info(&entry);
        let label = s.prefs.labels.for_media(info.kind, info.has_video(), info.has_audio());
        let clip = MediaClip {
            media: MediaRef::File { path: path.into() },
            info,
            interpret: Interpretation { composition: Some(id), ..Default::default() },
            mark_in: None,
            mark_out: None,
            markers: Vec::new(),
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: record.identity,
            last_read: Some(record.clone()),
        };
        selected.push((entry.name, label, ItemKind::Media(Box::new(clip))));
    }
    let ids = s.edit("Import Compositions", |project, _| {
        Ok(selected.into_iter().map(|(name, label, kind)| project.add_item(&name, label, kind, bin)).collect::<Vec<_>>())
    })?;
    s.media.allow(path);
    s.note_reads(&ids);
    Ok(json!({"items": ids.iter().map(|id| id.0).collect::<Vec<_>>()}))
}

pub(crate) fn commands() -> [CommandSpec; 2] {
    [
        CommandSpec {
            id: LIST,
            label: "List Compositions",
            menu: &[],
            shortcut: None,
            params: r#"{"path":str}"#,
            enabled: always,
            run: list_command,
            journal: false,
            named: NamedKeys::NONE,
        },
        CommandSpec {
            id: IMPORT,
            label: "Import Compositions",
            menu: &[],
            shortcut: None,
            params: r#"{"path":str,"compositions":[id,...],"bin":id?}"#,
            enabled: always,
            run: import,
            journal: true,
            named: NamedKeys::NONE,
        },
    ]
}
