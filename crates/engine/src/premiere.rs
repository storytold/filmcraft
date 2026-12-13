//! Native `.prproj` open/save on the session (File ▸ Open / Save), separate from `file.import`.

use std::path::Path;

use filmcraft_interchange::{Format, ImportOptions};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

/// Live `.prproj` document kept beside the FilmCraft project for File → Save round-trip.
/// Held behind `Arc` on the session so autosave Dirty messages share the XML until Save replaces it.
#[derive(Clone, Debug)]
pub struct NativeOpen {
    /// Expanded Premiere XML (unknown elements retained).
    pub source: filmcraft_interchange::premiere::NativeSource,
    /// FilmCraft ↔ Premiere ObjectID / ObjectUID map.
    pub bindings: filmcraft_interchange::premiere::NativeBindings,
    /// Whether the file on disk was gzip-compressed when opened (Save writes the same).
    pub gzip: bool,
}

/// Whether `path` names a Premiere Pro project (`.prproj`).
pub fn is_project(path: &str) -> bool {
    Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("prproj"))
}

/// Open a `.prproj` as the session's live document (not an import into a new `.fcproj`).
pub fn open_document(s: &mut Session, path: &str) -> Result<Value> {
    let source_path = Path::new(path);
    let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let gzip = bytes.starts_with(&[0x1f, 0x8b]);
    let base = source_path.parent().and_then(|p| p.to_str());
    let opts =
        ImportOptions { base_dir: base.map(str::to_string), name: source_path.file_stem().map(|p| p.to_string_lossy().into_owned()), ..Default::default() };
    let (imported, import_report) =
        filmcraft_interchange::import_with(&bytes, Format::Prproj, &opts).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let (source, bindings) =
        filmcraft_interchange::premiere::bindings_for_bytes(&bytes, &imported.project, base).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    crate::commands::install_project(s, imported.project, Some(path.to_string()), true);
    s.premiere_native = Some(std::sync::Arc::new(NativeOpen { source, bindings, gzip }));
    if let Some(seq) = s.state.active_sequence {
        s.events.push(crate::Event::OpenSequence(seq));
    }
    s.note_recent_project();
    let missing = crate::relink::on_open(s);
    let warnings: Vec<String> = import_report.entries.iter().map(|e| e.message.clone()).collect();
    if !warnings.is_empty() {
        s.toast(format!("Opened Premiere project with {} warning(s); Save writes mapped fields back into the .prproj", warnings.len()));
    }
    Ok(json!({
        "path": path,
        "format": "prproj",
        "gzip": gzip,
        "missingMedia": missing,
        "warnings": warnings,
        "native": true,
    }))
}

/// Save the live project into a `.prproj`, patching mapped fields and retaining unmodeled XML.
pub fn save_document(s: &mut Session, path: &str, adopt: bool) -> Result<Value> {
    let t0 = web_time::Instant::now();
    let Some(native) = s.premiere_native.as_ref() else {
        return Err(EngineError::Other("no Premiere project is open for native save; open a .prproj first or use Save As to a .fcproj".into()));
    };
    // Stage on a clone so a failed write or Save a Copy does not mutate the retained sidecar (in-flight autosave Arcs keep the pre-save XML).
    let mut staged = native.source.clone();
    let mut report = filmcraft_interchange::Report::default();
    filmcraft_interchange::premiere::sync_from_project(&mut staged, &native.bindings, &s.project, &mut report)
        .map_err(|e| EngineError::Other(e.to_string()))?;
    let gzip = native.gzip;
    let bytes = filmcraft_interchange::premiere::encode(&staged, gzip).map_err(|e| EngineError::Other(e.to_string()))?;
    s.services.write_file(path, &bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let warnings: Vec<String> = report.entries.iter().map(|e| e.message.clone()).collect();
    for w in &warnings {
        s.log.push(crate::panels::Level::Warning, "premiere.save", w.clone());
    }
    if adopt {
        if let Some(live) = s.premiere_native.as_mut() {
            // Clone-on-write when the worker still holds the previous Arc (#5236 P2).
            let live = std::sync::Arc::make_mut(live);
            live.source = staged;
            // Next unrelated edit must not rewrite In/Out until FilmCraft timing changes again (#5236 P1).
            live.bindings.refresh_clip_timing_baselines(&s.project);
        }
        if let Some(name) = Path::new(path).file_stem().map(|n| n.to_string_lossy().into_owned())
            && s.project.name != name
        {
            crate::commands::name_project(std::sync::Arc::make_mut(&mut s.project), name);
        }
        s.path = Some(path.to_string());
        s.previews_follow_path();
        s.note_recent_project();
        s.saved_revision = s.revision;
    }
    Ok(json!({
        "path": path,
        "format": "prproj",
        "bytes": bytes.len(),
        "ms": t0.elapsed().as_secs_f64() * 1000.0,
        "warnings": warnings,
        "native": true,
    }))
}
