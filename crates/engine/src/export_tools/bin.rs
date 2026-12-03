use std::collections::HashSet;

use filmcraft_project::{BinId, ItemKind, TrackKind, resolve_auto_points};

use super::{
    Arc, EngineError, ExportSettings, Format, ItemId, Path, PathBuf, PendingExport, Project, Result, Session, Tick, TimeRange, Value, bad, default_export_dir,
    enqueue, expand_home, file_safe, json, queue_list_json, range_param, settings_from_params, u64_p,
};
use crate::commands::{audio_placement_specs, default_seq_settings_for};

const COMMAND: &str = "export.queue.addBin";

pub(super) fn queue_add_bin(s: &mut Session, params: &Value) -> Result<Value> {
    let bin_id = u64_p(params, "bin").map(BinId).ok_or_else(|| bad(COMMAND, "need a Project bin id"))?;
    let bin = s.project.root.find_bin(bin_id).ok_or_else(|| bad(COMMAND, format!("no Project bin {}", bin_id.0)))?;
    let mut ids = Vec::new();
    bin.all_items(&mut ids);
    if ids.is_empty() {
        return Err(bad(COMMAND, format!("the bin `{}` is empty", bin.name)));
    }

    let (preset, settings) = settings_from_params(s, params, COMMAND)?;
    let dir = match params.get("path") {
        None | Some(Value::Null) => default_export_dir(s),
        Some(path) => path
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .map(expand_home)
            .map(PathBuf::from)
            .ok_or_else(|| bad(COMMAND, "path must be an output directory"))?,
    };
    let mut names = OutputNames::new(s, &dir)?;
    let mut project = s.project.clone();
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let Some(item) = s.project.item(id) else {
            skipped.push(json!({"item": id.0, "reason": "Project item is missing"}));
            continue;
        };
        let (sequence, source_item, range) = match &item.kind {
            ItemKind::Sequence(sequence) if sequence.duration() > Tick::ZERO => {
                let (range, notes) = range_param(s, &project, id, None, &Value::Null, COMMAND)?;
                warnings.extend(notes);
                (id, None, range)
            }
            ItemKind::Media(_) | ItemKind::Subclip { .. } => {
                let Some((_, media, subclip)) = s.project.resolve_media(id).filter(|(_, m, _)| m.info.has_video() || m.info.has_audio()) else {
                    skipped.push(json!({"item": id.0, "name": item.name, "reason": "Clip has no picture or sound"}));
                    continue;
                };
                let range = subclip
                    .or_else(|| crate::clip_ops::source_view(s, id).map(|view| view.selected_range()))
                    .ok_or_else(|| bad(COMMAND, "clip range is missing"))?;
                filmcraft_export::validate_range(range).map_err(|e| bad(COMMAND, format!("{}: {e}", item.name)))?;
                let sequence = media_sequence(Arc::make_mut(&mut project), id, &item.name, media, range)?;
                (sequence, Some(id), Some(TimeRange::new(Tick::ZERO, range.duration)))
            }
            _ => {
                skipped.push(json!({"item": id.0, "name": item.name, "reason": "Item is not a media clip or a nonempty sequence"}));
                continue;
            }
        };
        let mut settings = settings.clone();
        settings.path = names.take(&item.name, &settings);
        settings.range = range;
        items.push(PendingExport { sequence, settings, source_item });
    }
    if items.is_empty() {
        return Err(bad(COMMAND, format!("the bin `{}` contains no exportable clips or sequences", bin.name)));
    }
    let added = enqueue(s, params, project, preset.as_ref(), items);
    Ok(json!({"added": added, "items": queue_list_json(s), "warnings": warnings, "skipped": skipped}))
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
            audio.push(clip);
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
    for (track, clip) in sequence.audio_tracks.iter_mut().zip(audio) {
        track.items.push(clip);
    }
    Ok(seq)
}

/// Use different stems for every item in the output directory so jobs can share neither media
/// files nor caption sidecars. Keep the final underscore before numbered image frames.
struct OutputNames<'a> {
    dir: &'a Path,
    stems: HashSet<String>,
}

impl<'a> OutputNames<'a> {
    fn new(s: &Session, dir: &'a Path) -> Result<Self> {
        let entries = match s.services.list_entries(&dir.to_string_lossy()) {
            Some(Ok(entries)) => entries,
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => return Err(bad(COMMAND, format!("{}: {error}", dir.display()))),
            _ => Vec::new(),
        };
        let mut names = Self { dir, stems: HashSet::new() };
        for entry in entries {
            if let Some(stem) = Path::new(&entry.name).file_stem() {
                let stem = stem.to_string_lossy().to_lowercase();
                names.stems.insert(stem.trim_end_matches(|c: char| c.is_ascii_digit()).to_string());
                names.stems.insert(stem);
            }
        }
        let dest = absolute_dir(dir);
        for job in &s.export_queue.items {
            let path = Path::new(&job.settings.path);
            if path.parent().is_some_and(|parent| absolute_dir(parent) == dest) {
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

    fn take(&mut self, label: &str, settings: &ExportSettings) -> String {
        let name = file_safe(label);
        let separator = if settings.is_image_sequence() { "_" } else { "" };
        let mut stem = format!("{name}{separator}");
        let mut suffix = 2;
        loop {
            let path = self.dir.join(format!("{stem}.{}", settings.extension())).to_string_lossy().into_owned();
            let stems = output_stems(&path, settings);
            if stems.iter().all(|stem| !self.stems.contains(stem)) {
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
    if settings.format == Format::MxfOpAtom && settings.has_audio() {
        let channels = settings.resolve(1, 1, Default::default(), 48_000).channels as usize;
        paths.extend(filmcraft_export::opatom_audio_paths(path, channels));
    }
    paths.iter().filter_map(|path| Path::new(path).file_stem().map(|stem| stem.to_string_lossy().to_lowercase())).collect()
}

fn absolute_dir(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(if path.as_os_str().is_empty() { Path::new(".") } else { path }))
        .unwrap_or_else(|_| path.to_path_buf())
}
