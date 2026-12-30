use std::collections::HashSet;

use filmcraft_project::{AudioChannels, BinId, ItemKind, ProjectItem, TrackKind, resolve_auto_points};

use super::{
    Arc, EngineError, ExportSettings, Format, ItemId, Path, PathBuf, PendingExport, Project, QueueItem, Result, Session, Tick, TimeRange, Value, bad,
    default_export_dir, enqueue, expand_home, file_name, file_safe, json, queue_list_json, range_param, sequence_files, settings_from_params, sidecar_path,
};
use crate::commands::{audio_placement_specs, default_seq_settings_for};

const COMMAND: &str = "export.queue.addBin";

pub(super) fn queue_add_bin(s: &mut Session, params: &Value) -> Result<Value> {
    let bin_id = params.get("bin").and_then(Value::as_u64).map(BinId).ok_or_else(|| bad(COMMAND, "need a Project bin id"))?;
    let bin = s.project.root.find_bin(bin_id).ok_or_else(|| bad(COMMAND, format!("no Project bin {}", bin_id.0)))?;
    let mut ids = Vec::new();
    bin.all_items(&mut ids);
    if ids.is_empty() {
        return Err(bad(COMMAND, format!("the bin `{}` is empty", bin.name)));
    }

    let (preset, settings, dir) = batch_settings(s, params, COMMAND)?;
    let mut names = OutputNames::new(s, &dir, None, COMMAND)?;
    let mut project = s.project.clone();
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let Some(item) = s.project.item(id) else {
            skipped.push(json!({"item": id.0, "reason": "Project item is missing"}));
            continue;
        };
        let (sequence, source_item, range) = match prepare_item(s, &mut project, item, &settings, &mut warnings) {
            Ok(prepared) => prepared,
            Err(reason) => {
                skipped.push(json!({"item": id.0, "name": item.name, "reason": reason}));
                continue;
            }
        };
        let mut settings = settings.clone();
        settings.path = names.take(&item.name, &settings);
        settings.range = range;
        settings.exclusive_output = true;
        items.push(PendingExport { sequence, settings, source_item });
    }
    if items.is_empty() {
        let details = skipped.iter().map(|item| item["reason"].as_str().unwrap_or_default()).collect::<Vec<_>>().join(", ");
        return Err(bad(COMMAND, format!("the bin `{}` contains no exportable clips or sequences ({details})", bin.name)));
    }
    let added = enqueue(s, params, project, preset.as_ref(), items);
    Ok(json!({"added": added, "items": queue_list_json(s), "warnings": warnings, "skipped": skipped}))
}

/// A batch of timeline edits uses the whole sequence mix over each span. No
/// subclips, mark changes or temporary sequences are needed.
pub(super) fn queue_add_ranges(s: &mut Session, params: &Value) -> Result<Value> {
    let cmd = "export.queue.addRanges";
    let sequence = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    if params.get("sequences").is_some() || params.get("sequence").is_some() {
        return Err(bad(cmd, "ranges come from the active sequence"));
    }
    let mut ranges: Vec<(&str, TimeRange)> = Vec::new();
    match params.get("by").and_then(Value::as_str) {
        Some("selectedClips") => {
            let ids = crate::commands::target_clips_p(s, params, cmd)?;
            let mut selected: HashSet<_> = ids.as_ref().unwrap_or(&s.state.selection).iter().copied().collect();
            // Video comes first, so a linked pair takes the picture's name.
            let mut seen = HashSet::new();
            for clip in q.all_tracks().flat_map(|t| &t.items) {
                if selected.remove(&clip.id) && seen.insert((clip.start, clip.duration)) {
                    ranges.push((&clip.name, clip.range()));
                }
            }
            if !selected.is_empty() || ranges.is_empty() {
                return Err(bad(cmd, "select timeline clips in the active sequence"));
            }
        }
        Some("markerRanges") => {
            if params.get("clip").is_some() || params.get("clips").is_some() {
                return Err(bad(cmd, "marker ranges cannot be combined with clip ids"));
            }
            for marker in &q.markers {
                if marker.duration > Tick::ZERO && !marker.name.trim().is_empty() {
                    ranges.push((&marker.name, TimeRange::new(marker.start, marker.duration)));
                }
            }
            if ranges.is_empty() {
                return Err(bad(cmd, "add a named sequence marker with a duration"));
            }
        }
        _ => return Err(bad(cmd, "choose selectedClips or markerRanges for by")),
    }
    ranges.sort_by_key(|(_, r)| (r.start, r.duration));
    let (preset, settings, dir) = batch_settings(s, params, cmd)?;
    let mut names = OutputNames::new(s, &dir, None, cmd)?;
    let end = q.duration();
    let mut items = Vec::with_capacity(ranges.len());
    for (i, (name, range)) in ranges.into_iter().enumerate() {
        filmcraft_export::validate_range(range).map_err(|e| bad(cmd, format!("{name}: {e}")))?;
        if range.end() > end {
            return Err(bad(cmd, format!("{name} extends past the sequence end")));
        }
        let mut settings = settings.clone();
        settings.path = names.take(&format!("{:03} {name}", i + 1), &settings);
        settings.range = Some(range);
        settings.exclusive_output = true;
        items.push(PendingExport { sequence, settings, source_item: None });
    }
    let added = enqueue(s, params, s.project.clone(), preset.as_ref(), items);
    Ok(json!({"added":added, "items":queue_list_json(s)}))
}

fn batch_settings(s: &Session, params: &Value, cmd: &str) -> Result<(Option<super::ExportPreset>, ExportSettings, PathBuf)> {
    // Each item exports its own range: source marks, sequence marks, clip spans or marker ranges.
    // A range key is refused whatever its value: a mistyped or unparseable one must not pass as
    // absent. The bare `start` key is the queue-control flag and stays allowed.
    const RANGE_KEYS: [&str; 10] =
        ["range", "ranges", "startTime", "startFrame", "startSeconds", "startTimecode", "endTime", "endFrame", "endSeconds", "endTimecode"];
    if RANGE_KEYS.iter().any(|key| params.get(key).is_some_and(|v| !v.is_null())) {
        return Err(bad(cmd, "each item exports its own range; range, ranges, start and end are not supported"));
    }
    let (preset, settings) = settings_from_params(s, params, cmd)?;
    let dir = match params.get("path") {
        None | Some(Value::Null) => {
            let dir = default_export_dir(s);
            // The browser's project storage cannot create files exclusively; its downloads folder can.
            if cfg!(target_arch = "wasm32") && !s.services.exclusive_writes(&dir.to_string_lossy()) { PathBuf::from("/exports") } else { dir }
        }
        Some(path) => {
            path.as_str().filter(|p| !p.trim().is_empty()).map(expand_home).map(PathBuf::from).ok_or_else(|| bad(cmd, "path must be an output directory"))?
        }
    };
    // Keep the folder as given for the output paths; compare folders by their resolved form.
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    if !s.services.exclusive_writes(&dir.to_string_lossy()) {
        return Err(bad(cmd, format!("{} cannot hold batch exports: it does not support creating files exclusively", dir.display())));
    }
    Ok((preset, settings, dir))
}

fn prepare_item(
    s: &Session,
    project: &mut Arc<Project>,
    item: &ProjectItem,
    settings: &ExportSettings,
    warnings: &mut Vec<&'static str>,
) -> std::result::Result<(ItemId, Option<ItemId>, Option<TimeRange>), String> {
    let id = item.id;
    match &item.kind {
        ItemKind::Sequence(sequence) if sequence.duration() > Tick::ZERO => {
            let picture = sequence.video_tracks.iter().any(|track| !track.items.is_empty())
                || settings.burn_captions && sequence.caption_tracks.iter().any(|track| !track.captions.is_empty());
            let sound = sequence.audio_tracks.iter().any(|track| !track.items.is_empty());
            require_stream(settings, picture, sound)?;
            let (range, notes) = range_param(s, project, id, None, &Value::Null, COMMAND).map_err(|e| e.to_string())?;
            warnings.extend(notes);
            Ok((id, None, range))
        }
        ItemKind::Media(_) | ItemKind::Subclip { .. } => {
            let (_, media, subclip) = s.project.resolve_media(id).ok_or("Clip source is missing")?;
            require_stream(settings, media.info.has_video(), media.info.has_audio())?;
            let range = subclip.or_else(|| crate::clip_ops::source_view(s, id).map(|view| view.selected_range())).ok_or("Clip range is missing")?;
            filmcraft_export::validate_range(range).map_err(|e| e.to_string())?;
            let sequence = media_sequence(Arc::make_mut(project), id, &item.name, media, range).map_err(|e| e.to_string())?;
            Ok((sequence, Some(id), Some(TimeRange::new(Tick::ZERO, range.duration))))
        }
        _ => Err("Item is not a media clip or a nonempty sequence".into()),
    }
}

fn require_stream(settings: &ExportSettings, picture: bool, sound: bool) -> std::result::Result<(), String> {
    if settings.has_video() && !picture {
        return Err(format!("{} export requires picture", settings.format.label()));
    }
    if !settings.has_video() && !sound {
        return Err(format!("{} export requires sound", settings.format.label()));
    }
    Ok(())
}

/// Put the source in a source-matched sequence in the queue snapshot. The live project keeps
/// its items, selection, and history, and the renderer can use its usual full-resolution source.
fn media_sequence(project: &mut Project, item: ItemId, name: &str, media: &filmcraft_project::MediaClip, range: TimeRange) -> Result<ItemId> {
    let mut settings = default_seq_settings_for(media);
    settings.frame_rate = media.frame_rate();
    let size = (settings.width, settings.height);
    let rate = settings.frame_rate;
    let video = media.info.has_video();
    let mut audio = Vec::new();
    if media.info.has_audio() {
        let channels = media.interpret.audio_channels.as_ref().map_or(&[][..], |m| m.clips.as_slice());
        for spec in audio_placement_specs(channels, media.info.audio_streams.len()) {
            let mut clip = project.make_track_item(item, TrackKind::Audio, Tick::ZERO, range, rate).ok_or_else(|| bad(COMMAND, "cannot place clip audio"))?;
            clip.duration = range.duration;
            clip.audio_stream = spec.audio_stream;
            if spec.audio_stream > 0 {
                clip.source_channels.clear();
            }
            if let Some(channels) = spec.source_channels {
                clip.source_channels = channels;
            }
            let count = if clip.source_channels.is_empty() {
                media.info.audio_streams.get(clip.audio_stream).map_or(0, |stream| stream.channels as usize)
            } else {
                clip.source_channels.len()
            };
            let layout = match count {
                0 | 1 => AudioChannels::Mono,
                6.. => AudioChannels::Surround51,
                _ => AudioChannels::Stereo,
            };
            if layout == AudioChannels::Surround51 {
                settings.audio_master = AudioChannels::Surround51;
            }
            audio.push((layout, clip));
        }
    }
    let video_clip = if video {
        let mut clip = project.make_track_item(item, TrackKind::Video, Tick::ZERO, range, rate).ok_or_else(|| bad(COMMAND, "cannot place clip video"))?;
        clip.duration = range.duration;
        for effect in &mut clip.effects {
            resolve_auto_points(effect, size, size);
        }
        Some(clip)
    } else {
        None
    };
    let seq = project.new_sequence(name, settings, usize::from(video), audio.len(), None);
    let sequence = project.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
    if let Some((track, clip)) = sequence.video_tracks.first_mut().zip(video_clip) {
        track.items.push(clip);
    }
    for (track, (layout, clip)) in sequence.audio_tracks.iter_mut().zip(audio) {
        track.channels = layout;
        track.items.push(clip);
    }
    Ok(seq)
}

/// Retry may have to use a new name if the earlier attempt wrote files or another writer has
/// since taken the destination. Leave those files in place and reserve an unused name.
pub(super) fn retry_path(s: &Session, item: &QueueItem) -> Result<String> {
    let path = &item.settings.path;
    let dir = Path::new(path).parent().unwrap_or_else(|| Path::new("."));
    let mut names = OutputNames::new(s, dir, Some(item.id), "export.queue.retry")?;
    if names.free(&output_stems(path, &item.settings), &item.settings) { Ok(path.clone()) } else { Ok(names.take(&item.sequence_name, &item.settings)) }
}

/// An explicitly named queue export may overwrite its output as usual. Reject it if a batch job
/// already owns the same output in this queue, including files derived from the given base name.
pub(super) fn check_output_reservations(s: &Session, project: &Project, items: &[PendingExport]) -> Result<()> {
    let reserved: Vec<_> = s
        .export_queue
        .items
        .iter()
        .filter(|item| item.settings.exclusive_output)
        .map(|item| (item.id, OutputFiles::new(&item.project, item.sequence, &item.settings)))
        .collect();
    if reserved.is_empty() {
        return Ok(());
    }
    for item in items {
        let output = OutputFiles::new(project, item.sequence, &item.settings);
        if let Some((id, _)) = reserved.iter().find(|(_, other)| output.overlaps(other)) {
            return Err(bad(
                "export.queue.add",
                format!("{} overlaps output reserved by bin export or timeline range {id}; choose another name or directory", item.settings.path),
            ));
        }
    }
    Ok(())
}

struct OutputFiles {
    directory: PathBuf,
    names: Vec<String>,
    stills: Option<NumberedStills>,
}

impl OutputFiles {
    fn new(project: &Project, sequence: ItemId, settings: &ExportSettings) -> Self {
        let path = Path::new(&settings.path);
        let directory = normalized_dir(path.parent().unwrap_or_else(|| Path::new(".")));
        let mut names: Vec<_> = opatom_audio_paths(&settings.path, settings).iter().map(|path| file_name(path).to_lowercase()).collect();
        let stills = if settings.is_image_sequence() {
            sequence_files(project, sequence, settings).and_then(|(first, last)| {
                Some(NumberedStills {
                    stem: path.file_stem()?.to_string_lossy().to_lowercase(),
                    extension: format!(".{}", path.extension()?.to_string_lossy().to_lowercase()),
                    first: file_name(&first).to_lowercase(),
                    last: file_name(&last).to_lowercase(),
                })
            })
        } else {
            names.push(file_name(&settings.path).to_lowercase());
            None
        };
        if let Some(sidecar) = caption_sidecar(project, sequence, settings) {
            names.push(file_name(&sidecar).to_lowercase());
        }
        Self { directory, names, stills }
    }

    fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|output| output == name) || self.stills.as_ref().is_some_and(|stills| stills.contains(name))
    }

    fn overlaps(&self, other: &Self) -> bool {
        same_directory(&self.directory, &other.directory)
            && (self.names.iter().any(|name| other.contains(name))
                || other.names.iter().any(|name| self.contains(name))
                || self.stills.as_ref().zip(other.stills.as_ref()).is_some_and(|(a, b)| a.contains(&b.first) || b.contains(&a.first)))
    }
}

/// The caption sidecar an export of `sequence` writes beside its output, if any.
pub(super) fn caption_sidecar(project: &Project, sequence: ItemId, settings: &ExportSettings) -> Option<String> {
    let kind = settings.caption_sidecar.as_deref()?;
    let format = filmcraft_captions::Format::from_name(kind)?;
    project.sequence(sequence).is_some_and(|sequence| !sequence.caption_tracks.is_empty()).then(|| sidecar_path(&settings.path, kind, format))
}

/// Numbered stills form a contiguous range with a fixed-width number inside each filename.
/// Compare those ranges without materializing a filename for every frame.
struct NumberedStills {
    stem: String,
    extension: String,
    first: String,
    last: String,
}

impl NumberedStills {
    fn contains(&self, name: &str) -> bool {
        name.len() == self.first.len()
            && (self.first.as_str()..=self.last.as_str()).contains(&name)
            && name
                .strip_prefix(&self.stem)
                .and_then(|rest| rest.strip_suffix(&self.extension))
                .is_some_and(|number| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()))
    }
}

/// Use different stems for every item in the output directory so jobs can share neither media
/// files nor caption sidecars. Keep the final underscore before numbered image frames.
struct OutputNames<'a> {
    dir: &'a Path,
    stems: HashSet<String>,
    /// Existing files' stems without their trailing digits: only numbered stills can meet them.
    numbered: HashSet<String>,
}

impl<'a> OutputNames<'a> {
    fn new(s: &Session, dir: &'a Path, exclude: Option<u64>, command: &str) -> Result<Self> {
        // List the folder the export will really write to: `new/../renders` cannot be listed
        // while `new` does not exist, yet it becomes usable when the export creates its parents.
        let resolved = normalized_dir(dir);
        let listed = if s.services.export_in_memory() { dir } else { &resolved };
        let entries = match s.services.list_entries(&listed.to_string_lossy()) {
            Some(Ok(entries)) => entries,
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => return Err(bad(command, format!("{}: {error}", dir.display()))),
            _ => Vec::new(),
        };
        let mut names = Self { dir, stems: HashSet::new(), numbered: HashSet::new() };
        for entry in entries {
            if let Some(stem) = Path::new(&entry.name).file_stem() {
                let stem = stem.to_string_lossy().to_lowercase();
                names.numbered.insert(stem.trim_end_matches(|c: char| c.is_ascii_digit()).to_string());
                names.stems.insert(stem);
            }
        }
        for job in &s.export_queue.items {
            if exclude == Some(job.id) {
                continue;
            }
            let path = Path::new(&job.settings.path);
            if path.parent().is_some_and(
                |parent| {
                    if s.services.export_in_memory() { parent == dir } else { same_directory(&normalized_dir(parent), &resolved) }
                },
            ) {
                for stem in output_stems(&job.settings.path, &job.settings) {
                    if job.settings.is_image_sequence() {
                        names.stems.insert(stem.trim_end_matches(|c: char| c.is_ascii_digit()).to_string());
                    }
                    names.stems.insert(stem);
                }
            }
        }
        Ok(names)
    }

    fn free(&self, stems: &[String], settings: &ExportSettings) -> bool {
        let numbered = settings.is_image_sequence();
        stems.iter().all(|stem| !self.stems.contains(stem) && !(numbered && self.numbered.contains(stem)))
    }

    fn take(&mut self, label: &str, settings: &ExportSettings) -> String {
        let name = file_safe(label);
        let separator = if settings.is_image_sequence() { "_" } else { "" };
        let mut stem = format!("{name}{separator}");
        let mut suffix = 2;
        loop {
            let path = self.dir.join(format!("{stem}.{}", settings.extension())).to_string_lossy().into_owned();
            let stems = output_stems(&path, settings);
            if self.free(&stems, settings) {
                self.stems.extend(stems);
                return path;
            }
            stem = format!("{name}_{suffix}{separator}");
            suffix += 1;
        }
    }
}

fn output_stems(path: &str, settings: &ExportSettings) -> Vec<String> {
    let mut paths = vec![path.to_string()];
    paths.extend(opatom_audio_paths(path, settings));
    paths.iter().filter_map(|path| Path::new(path).file_stem().map(|stem| stem.to_string_lossy().to_lowercase())).collect()
}

fn opatom_audio_paths(path: &str, settings: &ExportSettings) -> Vec<String> {
    if settings.format == Format::MxfOpAtom && settings.has_audio() {
        let channels = settings.resolve(1, 1, Default::default(), 48_000).channels as usize;
        filmcraft_export::opatom_audio_paths(path, channels)
    } else {
        Vec::new()
    }
}

/// Resolve existing symlinks before normalizing the tail, even when the output folder has
/// not yet been created.
fn normalized_dir(path: &Path) -> PathBuf {
    use std::path::Component;

    let path = if path.as_os_str().is_empty() { Path::new(".") } else { path };
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut tail = Vec::new();
    let mut base = PathBuf::new();
    for ancestor in absolute.ancestors() {
        if let Ok(resolved) = ancestor.canonicalize() {
            base = resolved;
            break;
        }
        if ancestor.parent().is_none() {
            // An unresolvable root (a missing drive or share) keeps its prefix as written.
            base = ancestor.to_path_buf();
            break;
        }
        tail.extend(ancestor.components().next_back());
    }
    for component in tail.into_iter().rev() {
        match component {
            Component::ParentDir if base.file_name().is_some() => {
                base.pop();
            }
            Component::ParentDir if base.has_root() => {}
            Component::CurDir => {}
            component => base.push(component.as_os_str()),
        }
    }
    base
}

fn same_directory(a: &Path, b: &Path) -> bool {
    if cfg!(windows) { a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase() } else { a == b }
}
