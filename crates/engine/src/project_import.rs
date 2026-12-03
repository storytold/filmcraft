//! Read a native project and import a copy of its contents into the current project.

use filmcraft_interchange::Imported;
use filmcraft_project::{BinId, ItemId};
use serde_json::{Value, json};

use crate::{EngineError, MediaPool, Result, Services, Session};

pub(crate) fn read(services: &dyn Services, path: &str) -> Result<filmcraft_format::Loaded> {
    let bytes = services.read_file_bounded(path, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    filmcraft_format::decode(&bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))
}

pub(crate) fn import(s: &mut Session, path: &str, bin: Option<BinId>) -> Result<Value> {
    let mut source = read(&*s.services, path)?.project;
    crate::doc_path::absolutize(&mut source, Some(path));
    // Use the source document's path policy for the same legacy-still repair as opening it.
    let source_media = MediaPool::default();
    source_media.add_stored(&source, Some(path));
    crate::still_migration::migrate_legacy_still_sizes(&mut source, &source_media, &*s.services);

    let first = ItemId(s.project.next_id);
    let sequences = source.sequences().map(|item| item.id).collect();
    let label = format!("Import {}", source.name);
    let fragment = Imported { project: source, sequences };
    let sequences =
        s.edit(&label, |project, _| Ok(filmcraft_interchange::merge_into(project, fragment, bin))).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let mut stored = Vec::new();
    let mut items = Vec::new();
    for (&id, item) in s.project.items.range(first..) {
        items.push(id.0);
        if let Some(media) = item.as_media() {
            // Undo can reuse these ids. Discard any old generator, media or proxy at the id.
            s.media.remove(id);
            for reference in [&media.media].into_iter().chain(media.proxy.iter()) {
                if let filmcraft_project::MediaRef::File { path } = reference {
                    stored.push(path.clone());
                }
            }
        }
    }
    s.media.add_stored_paths(stored, Some(path));
    let missing = crate::relink::scan_items(s.project.items.range(first..).map(|(_, item)| item), &s.media, &*s.services);
    Ok(
        json!({"format": "FilmCraft Project", "path": path, "items": items, "sequences": sequences.iter().map(|id| id.0).collect::<Vec<_>>(), "missingMedia": missing}),
    )
}

#[cfg(test)]
mod tests;
