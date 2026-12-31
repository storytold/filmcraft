//! Read a native project and import a copy of its contents into the current project.

use filmcraft_interchange::Imported;
use filmcraft_project::{BinId, ItemId, MediaRef, Project};
use serde_json::{Value, json};

use crate::{EngineError, MediaPool, Result, Services, Session};

pub(crate) fn is_project_file(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fcproj"))
}

pub(crate) fn read(services: &dyn Services, path: &str) -> Result<filmcraft_format::Loaded> {
    let bytes = services.read_file_bounded(path, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    filmcraft_format::decode(&bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))
}

pub(crate) fn import(s: &mut Session, path: &str, bin: Option<BinId>) -> Result<Value> {
    let mut source = read(&*s.services, path)?.project;
    crate::doc_path::absolutize(&mut source, Some(path), crate::doc_path::FindMedia::of(s));
    // Use the source document's path policy for the same legacy-still repair as opening it.
    let source_media = MediaPool::default();
    let stored: Vec<_> = media_paths(&source).cloned().collect();
    source_media.add_stored_paths(stored.iter().cloned(), Some(path));
    let destination = s.path.as_deref().map(std::path::Path::new);
    for media_path in &stored {
        let source_resolution = source_media.follow(media_path);
        let now_allowed = source_resolution.is_err() && crate::doc_path::resolve(media_path, destination).is_ok();
        let different_context = source_resolution.ok() != s.media.follow(media_path).ok()
            && (s.media.has_stored_path(media_path)
                || media_paths(&s.project).any(|p| p == media_path)
                || s.history.undo.iter().any(|(_, before, _, _)| media_paths(before).any(|p| p == media_path)));
        // The media pool associates a path with one document. Sharing the key must neither
        // open a refused source path nor block an existing reference in the destination.
        if !cfg!(target_arch = "wasm32") && (now_allowed || different_context) {
            return Err(EngineError::Other(format!("{path}: media path {media_path} has a different access context in the current project")));
        }
    }
    crate::still_migration::migrate_legacy_still_sizes(&mut source, &source_media, &*s.services, |_| {});

    let first = ItemId(s.project.next_id);
    let sequences: Vec<ItemId> = source.sequences().map(|item| item.id).collect();
    // Layer compositing documents are keyed by clip id: keep the source's documents keyed by the
    // old clip ids and copy them onto the imported clips below (fresh ids assigned by merge_into).
    let source_compositing = source.compositing.clone();
    let old_clips: Vec<Vec<filmcraft_project::ClipId>> =
        sequences.iter().filter_map(|id| source.sequence(*id)).map(filmcraft_project::Project::sequence_clip_ids).collect();
    let label = format!("Import {}", source.name);
    let fragment = Imported { project: source, sequences };
    let sequences = s
        .edit(&label, |project, _| {
            let merged = filmcraft_interchange::merge_into(project, fragment, bin);
            if !source_compositing.is_empty() {
                for (new_seq_id, old_seq_clips) in merged.iter().zip(old_clips.iter()) {
                    let Some(new_seq) = project.sequence(*new_seq_id) else { continue };
                    let new_clips = Project::sequence_clip_ids(new_seq);
                    let docs: Vec<_> =
                        old_seq_clips.iter().zip(new_clips).filter_map(|(old, new)| source_compositing.get(old).map(|doc| (new, doc.clone()))).collect();
                    for (new, doc) in docs {
                        project.compositing.insert(new, doc);
                    }
                }
            }
            Ok(merged)
        })
        .map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let mut items = Vec::new();
    for (&id, item) in s.project.items.range(first..) {
        items.push(id.0);
        if item.as_media().is_some() {
            // Undo can reuse these ids. Discard any old generator, media or proxy at the id.
            s.media.remove(id);
        }
    }
    s.media.add_stored_paths(stored, Some(path));
    let missing = crate::relink::scan_items(s.project.items.range(first..).map(|(_, item)| item), &s.media, &*s.services);
    Ok(
        json!({"format": "FilmCraft Project", "path": path, "items": items, "sequences": sequences.iter().map(|id| id.0).collect::<Vec<_>>(), "missingMedia": missing}),
    )
}

fn media_paths(project: &Project) -> impl Iterator<Item = &String> {
    project.items.values().filter_map(|item| item.as_media()).flat_map(|m| [&m.media].into_iter().chain(m.proxy.iter())).filter_map(|media| match media {
        MediaRef::File { path } => Some(path),
        MediaRef::Generator(_) => None,
    })
}

#[cfg(test)]
mod tests;
