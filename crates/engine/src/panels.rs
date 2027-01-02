//! Engine side of the M12.6 panels (the scopes are in [`crate::scopes`]).
//!
//! | Id | What |
//! |---|---|
//! | `events.list` / `events.clear` | the Events panel: warnings and errors of commands, background jobs and the auto-save worker ([`EventLog`]) |
//! | `metadata.get` / `metadata.set` | the Metadata panel: an item's clip and file properties; editable log fields (undoable) |
//! | `project.notes` / `project.setNotes` | the Project Notes panel: free plain text saved in the project (undoable) |
//!
//! The Progress panel uses `jobs.list` / `jobs.cancel`; the Timecode panel and the Reference
//! Monitor are frontend state only.

use std::collections::{BTreeMap, VecDeque};

use filmcraft_project::{ItemId, ItemKind, Label, MediaRef, Project};
use filmcraft_time::{Tick, TimeDisplay, format_time};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, item_p, str_p, u64_p};
use crate::{Result, Session};

// ------------------------------------------------------------------------------------ events log

/// Severity of an Events panel entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "Info",
            Level::Warning => "Warning",
            Level::Error => "Error",
        }
    }
    pub fn from_name(s: &str) -> Option<Level> {
        match s.to_ascii_lowercase().as_str() {
            "info" => Some(Level::Info),
            "warning" | "warn" => Some(Level::Warning),
            "error" => Some(Level::Error),
            _ => None,
        }
    }
}

/// One Events panel entry. Repeats of the newest entry (same level, source and message) bump
/// `count` instead of adding a row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub id: u64,
    pub level: Level,
    /// Command id, `job`, `autosave` or `app`.
    pub source: String,
    pub message: String,
    pub count: u32,
    /// Wall-clock time of the last occurrence (ms since the Unix epoch).
    pub time_ms: u64,
}

/// The session's event log (newest last, at most [`EventLog::LIMIT`] entries).
#[derive(Clone, Debug, Default)]
pub struct EventLog {
    pub entries: VecDeque<LogEntry>,
    next: u64,
    /// Jobs already reported: id → finished.
    pub(crate) jobs: BTreeMap<u64, bool>,
}

fn now_ms() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl EventLog {
    pub const LIMIT: usize = 1000;

    pub fn push(&mut self, level: Level, source: &str, message: impl Into<String>) {
        let message = message.into();
        let t = now_ms();
        if let Some(last) = self.entries.back_mut()
            && last.level == level
            && last.source == source
            && last.message == message
        {
            last.count += 1;
            last.time_ms = t;
            return;
        }
        self.next += 1;
        self.entries.push_back(LogEntry { id: self.next, level, source: source.to_string(), message, count: 1, time_ms: t });
        while self.entries.len() > Self::LIMIT {
            self.entries.pop_front();
        }
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn count(&self, level: Level) -> usize {
        self.entries.iter().filter(|e| e.level == level).count()
    }
}

/// `name` with its middle left out when it is long, so that a message has room for the others.
fn short_name(name: &str) -> String {
    let n = name.chars().count();
    if n <= 40 {
        return name.to_string();
    }
    let (start, end): (String, String) = (name.chars().take(26).collect(), name.chars().skip(n - 12).collect());
    format!("{start}…{end}")
}

/// The media export `jobs` drew as offline, each once, for the line that reports it:
/// `a.mov (missing)`, the first three by name. None when they used all their media.
pub(crate) fn unavailable_media(s: &Session, jobs: impl IntoIterator<Item = u64>) -> Option<String> {
    let mut list: Vec<crate::media_pool::OfflineMedia> = Vec::new();
    for job in jobs {
        let Some(of_job) = s.export_offline.get(&job) else { continue };
        for media in of_job.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            // the same file missing in several exports, whatever each project calls it by number
            if !list.iter().any(|m| (&m.name, &m.path, m.status) == (&media.name, &media.path, media.status)) {
                list.push(media.clone());
            }
        }
    }
    let named: Vec<String> = list.iter().take(3).map(|m| format!("{} ({})", short_name(&m.name), m.status)).collect();
    let more = match list.len().saturating_sub(named.len()) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    (!named.is_empty()).then(|| format!("{}{more}", named.join(", ")))
}

/// Report background jobs that started or finished since the last call. An export that failed, or
/// that finished without some of its media, also shows a message: it runs in the background, and
/// its progress bar just goes away either way. Returns what it showed, by job.
pub fn log_jobs(s: &mut Session) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut messages = Vec::new();
    for j in &s.jobs {
        let export = matches!(j.kind, crate::JobKind::Export | crate::JobKind::QuickExport | crate::JobKind::Queue);
        let finished = j.result.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let known = s.log.jobs.get(&j.id).copied();
        if known.is_none() {
            out.push((Level::Info, format!("Started: {}", j.label)));
        }
        if known != Some(true)
            && let Some(r) = finished
        {
            let cancelled = j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed);
            match r {
                Ok(report) => {
                    out.push((Level::Info, format!("Finished: {}", j.label)));
                    // what the export said about how it ran: hardware encoding asked for, software ran
                    out.extend(report.warnings.iter().map(|w| (Level::Warning, format!("{}: {w}", j.label))));
                    if let Some(media) = unavailable_media(s, [j.id]) {
                        let message = format!("{} finished without some of its media: {media}", j.label);
                        out.push((Level::Warning, message.clone()));
                        messages.push((j.id, message));
                    }
                }
                Err(e) => {
                    if cancelled {
                        out.push((Level::Warning, format!("Cancelled: {}", j.label)));
                    } else {
                        out.push((Level::Error, format!("Failed: {}: {e}", j.label)));
                        if export {
                            messages.push((j.id, format!("{} failed: {e}", j.label)));
                        }
                    }
                    // what the work it finished before it stopped reported
                    let warnings = j.progress.warnings.lock().unwrap_or_else(|e| e.into_inner());
                    out.extend(warnings.iter().map(|w| (Level::Warning, format!("{}: {w}", j.label))));
                }
            }
            s.log.jobs.insert(j.id, true);
        } else {
            s.log.jobs.entry(j.id).or_insert(false);
        }
    }
    for (l, m) in out {
        s.log.push(l, "job", m);
    }
    // one message: the window shows the last of those that come together
    if !messages.is_empty() {
        let message = messages.iter().map(|(_, m)| m.as_str()).collect::<Vec<_>>().join("; ");
        s.events.push(crate::Event::Toast { message, error: true });
    }
    messages
}

fn events_list(s: &mut Session, p: &Value) -> Result<Value> {
    log_jobs(s);
    let min = str_p(p, "level").and_then(Level::from_name).unwrap_or(Level::Info);
    let since = u64_p(p, "since").unwrap_or(0);
    let entries: Vec<&LogEntry> = s.log.entries.iter().filter(|e| e.level >= min && e.id > since).collect();
    Ok(json!({
        "entries": entries,
        "counts": {"info": s.log.count(Level::Info), "warning": s.log.count(Level::Warning), "error": s.log.count(Level::Error)},
    }))
}

// ------------------------------------------------------------------------------------ metadata

/// The log fields the Metadata panel edits (stored in `ProjectItem::metadata`), in panel order.
pub const LOG_FIELDS: [&str; 9] = ["Description", "Scene", "Shot", "Take", "Log Note", "Comment", "Tape Name", "Client", "Camera Angle"];

/// One Metadata panel row.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    /// "Clip", "File" or "Metadata".
    pub section: &'static str,
    pub name: String,
    /// Stable command selector; distinct from the displayed heading.
    pub id: String,
    pub value: String,
    pub editable: bool,
}

/// The item the Metadata panel describes: `item`, else the item of timeline clip `clip`, else the
/// Project panel selection, else the timeline selection.
pub fn metadata_target(s: &Session, p: &Value) -> Option<ItemId> {
    if let Some(i) = item_p(p, "item") {
        return Some(i);
    }
    let clip = u64_p(p, "clip").map(filmcraft_project::ClipId);
    let seq = s.active_sequence();
    let clip_item = |c| seq.and_then(|q| q.find_item(c)).map(|(_, it)| it.item);
    if let Some(c) = clip {
        return clip_item(c);
    }
    s.state.project_selection.first().copied().or_else(|| s.state.selection.first().and_then(|c| clip_item(*c)))
}

fn tc(t: Tick, rate: filmcraft_time::FrameRate, drop_frame: bool) -> String {
    format_time(t, rate, drop_frame, TimeDisplay::Timecode, 48000)
}

/// Every Metadata panel row of an item (Clip section, then File section). `translate` gives the
/// words a value names that the panel translates, a Dolby Vision base layer's name; `String::from`
/// keeps them English, as `metadata.get` reports them.
pub fn metadata_fields(p: &Project, id: ItemId, translate: impl Fn(&'static str) -> String) -> Vec<Field> {
    let Some(it) = p.item(id) else { return Vec::new() };
    // A subclip has no media of its own: it shows the media its chain of subclips ends in, and that
    // media's timecode, as the Info panel and the Source monitor do.
    let media = p.resolve_media(id).map(|(_, m, _)| m);
    let rate = p.item_rate(id);
    let mut out = Vec::new();
    let mut add = |section, name: &str, value: String, editable| out.push(Field { section, name: name.to_string(), id: name.to_string(), value, editable });
    add("Clip", "Name", it.name.clone(), true);
    add("Clip", "Label", it.label_value(), true);
    add("Clip", "Media Type", it.type_label().to_string(), false);
    let col = |c: &str| filmcraft_project::find::column_text(p, it, c);
    add("Clip", "Frame Rate", col("Frame Rate"), false);
    // media start / end / duration in the item's own timecode
    let start = media.map_or(Tick::ZERO, filmcraft_project::MediaClip::timecode_start);
    let (offset, dur) = match &it.kind {
        ItemKind::Subclip { range, .. } => (range.start, range.duration),
        _ => (Tick::ZERO, it.duration()),
    };
    let first = start + offset;
    // in the file's own count: drop-frame when it is
    let df = media.is_some_and(|m| m.info.drop_frame_timecode);
    add("Clip", "Media Start", tc(first, rate, df), false);
    let last = if dur > Tick::ZERO { first + dur - rate.frame_duration() } else { first };
    add("Clip", "Media End", tc(last, rate, df), false);
    add("Clip", "Media Duration", tc(dur, rate, df), false);
    let marks = match &it.kind {
        ItemKind::Media(m) => (m.mark_in, m.mark_out),
        ItemKind::Sequence(q) => (q.mark_in, q.mark_out),
        _ => (None, None),
    };
    // `mark_out` is the start of the last frame kept, as edits and the Project panel read it
    if let (Some(i), Some(o)) = marks {
        add("Clip", "In Point", tc(start + i, rate, df), false);
        add("Clip", "Out Point", tc(start + o, rate, df), false);
    }
    if let Some(v) = media.and_then(|m| m.info.video.as_ref()) {
        add("Clip", "Video Info", format!("{} x {} ({:.4})", v.width, v.height, v.par.0 as f64 / v.par.1.max(1) as f64), false);
        add("Clip", "Video Codec", v.codec.clone(), false);
        if let Some(dv) = &v.dolby_vision {
            add("Clip", crate::dolby_vision::CAPTION, dv.label(&translate), false);
        }
        let detected = filmcraft_color::ColorSpace::from_info(&v.color);
        let cs = media.and_then(|m| m.interpret.color_space).unwrap_or(detected);
        add("Clip", "Color Space", cs.label().to_string(), false);
    }
    if let Some((info, a)) = media.and_then(|m| Some((&m.info, m.info.audio()?))) {
        add("Clip", "Audio Info", format!("{} Hz - {} ch", a.sample_rate, info.shown_channels()), false);
        add("Clip", "Audio Codec", a.codec.clone(), false);
    }
    if let ItemKind::Sequence(q) = &it.kind {
        add("Clip", "Video Info", format!("{} x {}", q.settings.width, q.settings.height), false);
        add("Clip", "Color Space", q.settings.color.working.label().to_string(), false);
    }
    for k in LOG_FIELDS {
        add("Clip", k, it.metadata.get(k).cloned().unwrap_or_default(), true);
    }
    if let Some(m) = media {
        let path = match &m.media {
            MediaRef::File { path } => path.clone(),
            other => format!("{other:?}"),
        };
        add("File", "File Path", path, false);
        add("File", "Format", m.info.container.clone(), false);
        if let Some(sz) = m.info.file_size {
            add("File", "File Size", format_bytes(sz), false);
        }
        if let Some(v) = &m.info.video
            && let Some(b) = v.bitrate
        {
            add("File", "Video Bitrate", format!("{:.2} Mbit/s", b as f64 / 1e6), false);
        }
        add("File", "Status", if m.offline { "Offline".into() } else { "Online".into() }, false);
    }
    // Stored fields have their own identity even when named Name, Label or File Path.
    for (k, v) in &it.metadata {
        if !LOG_FIELDS.contains(&k.as_str()) && !crate::project_panel::is_internal_key(k) {
            out.push(Field { section: "Metadata", name: k.clone(), id: filmcraft_project::find::metadata_id(k), value: v.clone(), editable: true });
        }
    }
    out
}

fn format_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.2} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

fn metadata_get(s: &mut Session, p: &Value) -> Result<Value> {
    let id = metadata_target(s, p).ok_or_else(|| bad("metadata.get", "no item: pass `item` or `clip`, or select one"))?;
    let it = s.project.item(id).ok_or_else(|| bad("metadata.get", "no such item"))?;
    let fields = metadata_fields(&s.project, id, String::from);
    Ok(json!({"item": id.0, "name": it.name, "fields": fields, "metadata": it.metadata}))
}

/// A single edit for Project log fields. Validate the entire selection before changing any item.
fn edit_log(s: &mut Session, p: &Value) -> Result<Value> {
    let invalid = |why| bad("clip.editMetadata", why);
    let fields = p.get("fields").and_then(Value::as_object).filter(|m| !m.is_empty()).ok_or_else(|| invalid("enter or clear at least one field"))?;
    let mut changes = Vec::new();
    for (name, value) in fields {
        if !LOG_FIELDS.contains(&name.as_str()) {
            return Err(invalid("only clip log fields can be edited together"));
        }
        changes.push((name.as_str(), value.as_str().ok_or_else(|| invalid("log values must be text"))?));
    }
    let mut ids = match p.get("items") {
        None => s.state.project_selection.clone(),
        Some(Value::Array(items)) => items.iter().map(|id| id.as_u64().map(ItemId).ok_or_else(|| invalid("expected clip ids"))).collect::<Result<Vec<_>>>()?,
        _ => return Err(invalid("items must be an array")),
    };
    if ids.is_empty() {
        return Err(invalid("select clips in the Project panel"));
    }
    ids.sort_unstable();
    ids.dedup();
    let mut changed = Vec::new();
    let mut bytes = 0usize;
    for id in ids {
        let item = s
            .project
            .item(id)
            .filter(|it| matches!(it.kind, ItemKind::Media(_) | ItemKind::Subclip { .. }))
            .ok_or_else(|| invalid("select only media clips or subclips"))?;
        let mut differs = false;
        for &(key, value) in &changes {
            if item.metadata.get(key).map(String::as_str) != (!value.is_empty()).then_some(value) {
                differs = true;
                bytes = bytes.saturating_add(value.len());
            }
        }
        if differs {
            changed.push(id);
        }
    }
    // A pasted string can fan out to every selected clip.
    if bytes > 16 * 1024 * 1024 {
        return Err(invalid("more than 16 MiB of new metadata. Select fewer clips"));
    }
    if !changed.is_empty() {
        s.edit("Edit Metadata", |project, _| {
            for &id in &changed {
                let it = project.item_mut(id).ok_or_else(|| invalid("no such clip"))?;
                for &(key, value) in &changes {
                    set_log_field(&mut it.metadata, key, value);
                }
            }
            Ok(())
        })?;
    }
    Ok(json!({"changed":changed.len()}))
}

fn set_log_field(metadata: &mut BTreeMap<String, String>, key: &str, value: &str) {
    if value.is_empty() {
        metadata.remove(key);
    } else if metadata.get(key).is_none_or(|old| old != value) {
        metadata.insert(key.to_owned(), value.to_owned());
    }
}

/// `metadata.set {item?, field, value}` or `{item?, fields: {name: value}}`: one undo step.
/// Name renames the item, Label sets its label, every other name is a log field (an empty value
/// removes it). An explicit `metadata:<exact key>` edits only stored metadata and preserves
/// an empty string as a present value. Use `metadata.get` field IDs when editing UI rows.
fn metadata_set(s: &mut Session, p: &Value) -> Result<Value> {
    let id = metadata_target(s, p).ok_or_else(|| bad("metadata.set", "no item: pass `item` or `clip`, or select one"))?;
    let mut changes: Vec<(String, String)> = Vec::new();
    if let Some(f) = str_p(p, "field") {
        let v = p.get("value").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
        changes.push((f.to_string(), v));
    }
    if let Some(m) = p.get("fields").and_then(Value::as_object) {
        for (k, v) in m {
            changes.push((k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())));
        }
    }
    if changes.is_empty() {
        return Err(bad("metadata.set", "need `field` + `value` or `fields`"));
    }
    for (k, v) in &changes {
        if let Some(key) = filmcraft_project::find::metadata_key(k) {
            if key.trim().is_empty() || crate::project_panel::is_internal_key(key) {
                return Err(bad("metadata.set", "empty or internal metadata key"));
            }
            continue;
        }
        if k.trim().is_empty() {
            return Err(bad("metadata.set", "empty field name"));
        }
        if k.eq_ignore_ascii_case("label") && Label::from_color_name(v).is_none() && filmcraft_project::HexColor::parse(v).is_none() {
            return Err(bad("metadata.set", format!("unknown label `{v}`")));
        }
        if k.eq_ignore_ascii_case("name") && v.trim().is_empty() {
            return Err(bad("metadata.set", "the name cannot be empty"));
        }
        if metadata_fields(&s.project, id, String::from).iter().any(|f| f.name.eq_ignore_ascii_case(k) && !f.editable) {
            return Err(bad("metadata.set", format!("`{k}` is read-only")));
        }
    }
    let unchanged = {
        let it = s.project.item(id).ok_or_else(|| bad("metadata.set", "no such item"))?;
        changes.iter().all(|(k, v)| {
            if let Some(key) = filmcraft_project::find::metadata_key(k) {
                return it.metadata.get(key) == Some(v);
            }
            match k.to_ascii_lowercase().as_str() {
                "name" => it.name == *v,
                "label" => {
                    if let Some(color) = filmcraft_project::HexColor::parse(v) {
                        it.custom_label_color == Some(color)
                    } else {
                        it.custom_label_color.is_none() && Label::from_color_name(v) == Some(it.label)
                    }
                }
                _ if v.is_empty() => !it.metadata.contains_key(k),
                _ => it.metadata.get(k) == Some(v),
            }
        })
    };
    if !unchanged {
        s.edit("Edit Metadata", |pr, _| {
            let it = pr.item_mut(id).ok_or_else(|| bad("metadata.set", "no such item"))?;
            for (k, v) in &changes {
                if let Some(key) = filmcraft_project::find::metadata_key(k) {
                    it.metadata.insert(key.to_string(), v.clone());
                    continue;
                }
                match k.to_ascii_lowercase().as_str() {
                    "name" => it.name = v.trim().to_string(),
                    "label" => {
                        if let Some(label) = Label::from_color_name(v) {
                            it.label = label;
                        }
                        it.custom_label_color = filmcraft_project::HexColor::parse(v);
                    }
                    _ => set_log_field(&mut it.metadata, k, v),
                }
            }
            Ok(())
        })?;
    }
    let it = s.project.item(id).ok_or_else(|| bad("metadata.set", "no such item"))?;
    Ok(json!({"item": id.0, "name": it.name, "label": it.label_value(), "metadata": it.metadata, "changed": !unchanged}))
}

// ------------------------------------------------------------------------------------ project notes

/// Longest project notes accepted (bytes of UTF-8), so a script or a pasted file cannot grow the
/// project (and every undo step) without bound.
pub const MAX_NOTES_BYTES: usize = 1 << 20;

/// `project.notes`: the project notes.
fn notes_get(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"text": s.project.notes}))
}

/// `project.setNotes {text, merge?}`: replace the project notes as one undo step. Calls with the
/// same `merge` key and no other edit in between share that step (typing in the panel).
fn notes_set(s: &mut Session, p: &Value) -> Result<Value> {
    let text = p.get("text").and_then(Value::as_str).ok_or_else(|| bad("project.setNotes", "need `text` (a string)"))?;
    if text.len() > MAX_NOTES_BYTES {
        return Err(bad("project.setNotes", format!("the notes are too long ({} bytes; at most {MAX_NOTES_BYTES})", text.len())));
    }
    let changed = s.project.notes != text;
    if changed {
        let body = |pr: &mut Project, _: &mut crate::EditorState| {
            pr.notes = text.to_string();
            Ok(())
        };
        match str_p(p, "merge") {
            Some(key) => s.edit_merged("Edit Project Notes", &format!("project.notes:{key}"), body)?,
            None => s.edit("Edit Project Notes", body)?,
        }
    }
    Ok(json!({"text": s.project.notes, "changed": changed}))
}

// ------------------------------------------------------------------------------------ registry

pub(crate) fn commands() -> Vec<CommandSpec> {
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
        q("events.list", "List Events", r#"{"level":"info|warning|error"?,"since":id?}"#, events_list),
        CommandSpec {
            id: "events.clear",
            label: "Clear All Events",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: |s, _| {
                let n = s.log.entries.len();
                s.log.clear();
                Ok(json!({"cleared": n}))
            },
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "clip.editMetadata",
            label: "Edit Metadata…",
            menu: &["Clip"],
            shortcut: None,
            params: r#"{"items":[id]?,"fields":{name:str}?}"#,
            enabled: |s| if s.state.project_selection.is_empty() { Err("select clips in the Project panel".into()) } else { Ok(()) },
            run: edit_log,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        q("metadata.get", "Get Metadata", r#"{"item":id?,"clip":id?}"#, metadata_get),
        CommandSpec {
            id: "metadata.set",
            label: "Edit Metadata",
            menu: &[],
            shortcut: None,
            params: r#"{"item":id?,"clip":id?,"field":"Name|Label|Description|Scene|Shot|Log Note|Comment|Tape Name|Client|Camera Angle|…","value":str} | {"item":id?,"fields":{name:str}}"#,
            enabled: always,
            run: metadata_set,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        q("project.notes", "Get Project Notes", "{}", notes_get),
        CommandSpec {
            id: "project.setNotes",
            label: "Edit Project Notes",
            menu: &[],
            shortcut: None,
            params: r#"{"text":str,"merge":str?}"#,
            enabled: always,
            run: notes_set,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}
