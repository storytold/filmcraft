//! Interchange documents (CMX 3600 EDL, FCP7 XML, FCPXML, OTIO, AAF, OMF) ↔ the session's project.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use filmcraft_interchange::{ExportOptions, Format, ImportOptions};
use filmcraft_project::{BinId, ItemId, ItemKind, MediaRef};

use crate::{EngineError, Result, Session};

/// File extensions of the interchange documents `file.import` reads (lower case). The Media
/// Browser lists the same set.
pub const EXTENSIONS: [&str; 8] = ["edl", "xml", "fcpxml", "otio", "aaf", "omf", "omfi", "prproj"];

/// The interchange format of a file, if it is one (by content, with the extension as a hint).
pub fn detect(path: &str, bytes: &[u8]) -> Option<Format> {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    if !ext.as_deref().is_some_and(|e| EXTENSIONS.contains(&e)) {
        return None;
    }
    filmcraft_interchange::detect(bytes, ext.as_deref())
}

fn report_json(r: &filmcraft_interchange::Report) -> Vec<String> {
    r.entries.iter().map(|e| if e.count > 1 { format!("{} (×{})", e.message, e.count) } else { e.message.clone() }).collect()
}

/// What opening one of a document's media files came to, before the import changes anything.
pub(crate) enum Opened {
    File(filmcraft_media::SharedSource, filmcraft_project::FileRecord),
    /// The stored path can't be followed to a file (why).
    NotFollowed(String),
    Unopened,
}

/// The media opened by one import attempt that waited for a file still loading (the web build):
/// its next attempt reuses them instead of reading every file again. Independent imports of the
/// same project keep separate entries, keyed by their import owner.
pub(crate) struct Preflight {
    pub(crate) epoch: u64,
    /// The media opened by each (import owner, document) pair.
    pub(crate) entries: HashMap<(String, String), HashMap<String, Opened>>,
}

/// Release one document's retained preflight for `owner` (the document path when no owner was
/// given), leaving sibling documents' retained sources under the same owner intact.
pub(crate) fn release_preflight_entry(s: &mut Session, owner: Option<&str>, document: &str) {
    let owner = owner.unwrap_or(document);
    let empty = match s.interchange_preflight.as_mut() {
        Some(p) => {
            p.entries.remove(&(owner.to_owned(), document.to_owned()));
            p.entries.is_empty()
        }
        None => false,
    };
    if empty {
        s.interchange_preflight = None;
    }
}

/// Open one path resolved in its document's context, or keep the preflight to retry it.
fn open_preflight_path(s: &mut Session, mpath: &str, file: &str, owner_key: &str, document: &str, opened: &mut HashMap<String, Opened>) -> Result<()> {
    // Only a file that won't open is offline: one whose identity is still loading (the
    // browser) is linked all the same, its identity unknown until the file is next read.
    // Opening that still deferred a required read (a timecode sample) is incomplete: keep
    // the already opened files and retry once those bytes arrive.
    let earlier = filmcraft_media::pending::save();
    let _ = filmcraft_media::pending::take();
    let opened_file = s.media.open_file_recorded_status(file, &*s.services, crate::media_pool::Identify::IfReadable);
    let call_deferred = filmcraft_media::pending::is_set();
    if !call_deferred {
        filmcraft_media::pending::restore(earlier);
    }
    match opened_file {
        Ok((src, record, false)) => {
            opened.insert(mpath.to_owned(), Opened::File(src, record));
            Ok(())
        }
        Ok((_, _, true)) | Err(_) if call_deferred => {
            let saved = std::mem::take(opened);
            let preflight = s.interchange_preflight.get_or_insert_with(|| Preflight { epoch: s.document_epoch, entries: HashMap::new() });
            preflight.entries.insert((owner_key.to_owned(), document.to_owned()), saved);
            Err(EngineError::Other(format!("{document}: {mpath}: {}", crate::media_pool::STILL_LOADING)))
        }
        Ok(_) | Err(_) => {
            opened.insert(mpath.to_owned(), Opened::Unopened);
            Ok(())
        }
    }
}

/// Open every path of the document not already in `opened`, each in the document's own context.
fn open_preflight_paths(
    s: &mut Session,
    paths: &[String],
    resolved: &HashMap<String, std::result::Result<String, crate::doc_path::NotFollowed>>,
    owner_key: &str,
    document: &str,
    opened: &mut HashMap<String, Opened>,
) -> Result<()> {
    for mpath in paths {
        if opened.contains_key(mpath) {
            continue;
        }
        match resolved.get(mpath) {
            Some(Ok(file)) => open_preflight_path(s, mpath, file, owner_key, document, opened)?,
            Some(Err(why)) => {
                opened.insert(mpath.clone(), Opened::NotFollowed(why.to_string()));
            }
            None => {
                opened.insert(mpath.clone(), Opened::Unopened);
            }
        }
    }
    Ok(())
}

fn is_file_media(item: &filmcraft_project::ProjectItem) -> bool {
    matches!(&item.kind, ItemKind::Media(m) if matches!(m.media, MediaRef::File { .. }))
}

/// Write embedded audio without replacing an occupied path; return the path used. A numbered
/// name changes only the file name: the folder keeps its separators as written (`/` or `\`).
fn write_embedded_audio(s: &Session, path: &str, wav: &[u8]) -> Result<String> {
    let (folder, name) = path.split_at(path.rfind(['/', '\\']).map_or(0, |i| i + 1));
    if matches!(name, "" | "." | "..") {
        return Err(EngineError::Other(format!("{path}: missing audio file name")));
    }
    let (stem, extension) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    for number in 1..=1_000 {
        let candidate = if number == 1 { path.to_owned() } else { format!("{folder}{stem} ({number}){extension}") };
        match s.services.write_file_new(&candidate, wav) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(EngineError::Other(format!("{candidate}: {e}"))),
        }
    }
    Err(EngineError::Other(format!("{path}: no unused embedded-audio filename after 1000 attempts")))
}

/// Import a document: merge its bins, media and sequences into the project and link each media file
/// that exists on disk, as one undo step. Returns the new sequences. The document's items go
/// into `bin` (the Project panel's current bin, as for media files); the root when it is `None`
/// or no longer exists.
///
/// A media file whose bytes are still being fetched (the web build) fails the import before anything
/// is written or changed, with the pending flag set: the caller imports it again once they are there
/// (`file.import` from the browser does).
pub fn import(s: &mut Session, path: &str, bytes: &[u8], format: Format, bin: Option<BinId>) -> Result<Value> {
    import_with_owner(s, path, bytes, format, bin, None)
}

/// [`import`], with `owner` naming the caller's import attempt so independent attempts do not
/// discard each other's retained preflight. Without an owner, the document path is the owner.
pub fn import_with_owner(s: &mut Session, path: &str, bytes: &[u8], format: Format, bin: Option<BinId>, owner: Option<&str>) -> Result<Value> {
    let p = std::path::Path::new(path);
    // A relative document is taken from the working directory, as `doc_path::resolve` takes it.
    // Its media paths then come out absolute, and following them as paths stored in the document
    // doesn't join its folder a second time (#4001).
    let document = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let opts = ImportOptions {
        base_dir: document.parent().map(|d| d.to_string_lossy().to_string()),
        name: p.file_stem().map(|n| n.to_string_lossy().to_string()),
        ..Default::default()
    };
    let owner_key = owner.map(str::to_owned).unwrap_or_else(|| path.to_owned());
    let entry_key = (owner_key.clone(), path.to_owned());
    let mut opened: HashMap<String, Opened> = HashMap::new();
    let stale = match s.interchange_preflight.as_mut() {
        Some(p) if p.epoch == s.document_epoch => {
            if let Some(entry) = p.entries.remove(&entry_key) {
                opened = entry.into_iter().filter(|(_, opened)| matches!(opened, Opened::File(..))).collect();
            }
            p.entries.is_empty()
        }
        _ => true,
    };
    if stale {
        s.interchange_preflight = None;
    }
    let retained: Vec<String> = opened.keys().cloned().collect();
    let (mut fragment, extracted, report) = match format {
        // AAF / OMF may embed audio: it is written next to the document (the media items point
        // there) once the document's other media is known to open
        Format::Aaf | Format::Omf => {
            let r = if format == Format::Aaf { filmcraft_interchange::aaf::import(bytes, &opts) } else { filmcraft_interchange::omf::import(bytes, &opts) };
            let (mut fragment, extracted, report) = r.map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            crate::doc_path::absolutize(&mut fragment.project, Some(path), crate::doc_path::FindMedia::of(s));
            (fragment, extracted, report)
        }
        _ => {
            let (fragment, report) = filmcraft_interchange::import_with(bytes, format, &opts).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            (fragment, Vec::new(), report)
        }
    };
    for item in fragment.project.items.values() {
        if let ItemKind::Sequence(sequence) = &item.kind {
            sequence.settings.validate().map_err(|e| EngineError::Other(format!("{path}: invalid imported sequence settings: {e}")))?;
        }
    }
    crate::doc_path::absolutize(&mut fragment.project, Some(path), crate::doc_path::FindMedia::of(s));
    // Open the document's media before anything is written or changed: a file whose bytes are still
    // being fetched fails the whole import, which the caller repeats once they are there: the files
    // already opened are kept for that next attempt. The sequence is then imported once, and its
    // source timecode is rebased on the file's header as for a file that was there at once.
    // Only a file that opened stays open across attempts: a file that was missing or still loading
    // is looked for again, so one supplied before the next attempt is linked then.
    let mut paths = Vec::new();
    for (id, item) in &fragment.project.items {
        if let ItemKind::Media(m) = &item.kind
            && let MediaRef::File { path: mpath } = &m.media
            && !extracted.iter().any(|e| e.item == *id)
            && !paths.contains(mpath)
        {
            paths.push(mpath.clone());
        }
    }
    // Resolve each reference in its own document's context before publishing or reusing it: the
    // media pool keeps the first document a stored path came from, so a later document's rule
    // must decide whether its own reference opens or stays offline.
    let follow_document = |stored: &str| -> std::result::Result<String, crate::doc_path::NotFollowed> {
        if cfg!(target_arch = "wasm32") { Ok(stored.to_string()) } else { crate::doc_path::resolve(stored, Some(&document)) }
    };
    let resolved: HashMap<String, std::result::Result<String, crate::doc_path::NotFollowed>> =
        paths.iter().map(|mpath| (mpath.clone(), follow_document(mpath))).collect();
    // A path registered by a document with a different access context keeps that document's rule
    // in the media pool. Reject the conflict before opening or merging anything, as native project
    // import does, so a link accepted in this document's context cannot later be refused.
    let destination = s.path.as_deref().map(std::path::Path::new);
    for mpath in &paths {
        let Some(source_resolution) = resolved.get(mpath) else { continue };
        let now_allowed = source_resolution.is_err() && crate::doc_path::resolve(mpath, destination).is_ok();
        let different_context = source_resolution.as_ref().ok() != s.media.follow(mpath).as_ref().ok()
            && (s.media.has_stored_path(mpath)
                || crate::project_import::media_paths(&s.project).any(|p| p == mpath)
                || s.history.undo.iter().any(|(_, before, _, _)| crate::project_import::media_paths(before).any(|p| p == mpath)));
        if !cfg!(target_arch = "wasm32") && (now_allowed || different_context) {
            return Err(EngineError::Other(format!("{path}: media path {mpath} has a different access context in the current project")));
        }
    }
    // Open the paths still waiting before revalidating retained ones: on a host whose reader keeps
    // one file at a time, probing an older source first would evict the file whose open can finish.
    open_preflight_paths(s, &paths, &resolved, &owner_key, path, &mut opened)?;
    // A retained source belongs to the file that occupied its path when it was opened. On a host
    // whose paths can change between attempts, revalidate it before using its record or timecode.
    // A one-file cache defers the first read of a non-resident file while making it resident, so
    // retry that probe once; an unchanged file then stays retained instead of being reopened and
    // evicted again, while a changed file is reopened immediately while it is resident.
    for mpath in retained {
        let Some(Opened::File(_, record)) = opened.get(&mpath) else { continue };
        let record = record.clone();
        // Probe the same spelling the open uses, so a host keying its cache by path sees the file
        // as resident after the probe and the reopen does not defer on it again.
        let probe_path = match resolved.get(&mpath) {
            Some(Ok(file)) => crate::doc_path::spelled_out(file),
            _ => mpath.clone(),
        };
        let changed = if record.identity.is_none() {
            true
        } else {
            let earlier_pending = filmcraft_media::pending::save();
            let mut outcome = (false, true);
            for _ in 0..2 {
                let _ = filmcraft_media::pending::take();
                let (probe, deferred) = crate::media_pool::deferring(|| -> std::io::Result<bool> {
                    let stamp = s.services.file_stamp(&probe_path)?;
                    let identity = crate::relink::identity_of(&*s.services, &probe_path)?;
                    let now = filmcraft_project::FileRecord { file: probe_path.clone(), stamp, identity: Some(identity) };
                    Ok(record.describes(&now))
                });
                outcome = (probe.unwrap_or(false), deferred);
                if !deferred {
                    break;
                }
            }
            filmcraft_media::pending::restore(earlier_pending);
            outcome.1 || !outcome.0
        };
        if !changed {
            continue;
        }
        opened.remove(&mpath);
        match resolved.get(&mpath) {
            Some(Ok(file)) => open_preflight_path(s, &mpath, file, &owner_key, path, &mut opened)?,
            Some(Err(why)) => {
                opened.insert(mpath.clone(), Opened::NotFollowed(why.to_string()));
            }
            None => {
                opened.insert(mpath.clone(), Opened::Unopened);
            }
        }
    }
    for m in extracted {
        let media = fragment
            .project
            .item_mut(m.item)
            .and_then(|item| item.as_media_mut())
            .ok_or_else(|| EngineError::Other(format!("{}: embedded audio has no media item", m.path)))?;
        let written_path = write_embedded_audio(s, &m.path, &m.wav)?;
        // The newly written file must be opened again: an earlier preflight can have cached it
        // as unopened while it did not exist yet.
        opened.remove(&written_path);
        if written_path != m.path {
            media.media = MediaRef::File { path: written_path };
        }
    }
    let before: std::collections::HashSet<ItemId> = s.project.items.keys().copied().collect();
    let name = opts.name.clone().unwrap_or_else(|| format.name().to_string());
    let (media, services) = (s.media.clone(), s.services.clone());
    // The media is linked inside the edit, not in one of its own per file: undo takes the whole
    // import back in one step, and a document with many files leaves the user's history alone.
    let (seqs, linked, mut offline) = s.edit(&format!("Import {name}"), |proj, _| {
        let seqs = filmcraft_interchange::merge_into(proj, fragment, bin);
        let new_media: Vec<(ItemId, String)> = proj
            .items
            .values()
            .filter(|i| !before.contains(&i.id))
            .filter_map(|i| match &i.kind {
                ItemKind::Media(m) => match &m.media {
                    MediaRef::File { path } => Some((i.id, path.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        // The document's media was opened above; the embedded audio only now exists, so it opens here.
        media.add_stored_paths(new_media.iter().map(|(_, p)| p.clone()), Some(path));
        let mut linked = BTreeMap::new();
        let mut offline = Vec::new();
        // Link media: each new file-backed item that opened, through the host's reader as a direct
        // import does (only the container index is read now, not the whole file: #461).
        for (id, mpath) in new_media {
            let (src, record) = match opened.get(&mpath) {
                Some(Opened::File(src, record)) => (src.clone(), record.clone()),
                Some(Opened::NotFollowed(why)) => {
                    log::warn!("{mpath} is not opened: {why}");
                    offline.push(mpath);
                    continue;
                }
                Some(Opened::Unopened) => {
                    offline.push(mpath);
                    continue;
                }
                None => {
                    let file = match follow_document(&mpath) {
                        Ok(file) => file,
                        Err(why) => {
                            log::warn!("{mpath} is not opened: {why}");
                            offline.push(mpath);
                            continue;
                        }
                    };
                    let Ok(pair) = media.open_file_recorded(&file, &*services, crate::media_pool::Identify::IfReadable) else {
                        offline.push(mpath);
                        continue;
                    };
                    pair
                }
            };
            let info = src.info().clone();
            let rebase = (format == Format::Edl).then_some(info.start_timecode).flatten();
            let rate = info.video.as_ref().map(|v| v.frame_rate);
            if let Some(m) = proj.item_mut(id).and_then(|i| i.as_media_mut()) {
                m.info = info;
                m.offline = false;
                m.identity = record.identity;
                m.last_read = Some(record);
            }
            if let (Some(tc), Some(rate)) = (rebase, rate) {
                filmcraft_interchange::rebase_source_timecode(proj, id, tc, rate);
            }
            linked.insert(id, (mpath, src));
        }
        // A document that sets only some Motion parameters leaves the others at their "auto"
        // (NaN) defaults. Resolve them as placing a clip does, for every format. The picture size
        // of a media file that wasn't linked is only what the document says (an EDL says nothing:
        // the importer assumes the sequence size), so its clips' anchors stay "auto" until it is.
        proj.resolve_placed_auto_points(|seq| !before.contains(&seq), |source| !is_file_media(source) || linked.contains_key(&source.id));
        Ok((seqs, linked, offline))
    })?;
    s.note_reads(&linked.keys().copied().collect::<Vec<_>>());
    let mut linked_count = 0;
    for (id, (mpath, src)) in linked {
        s.media.insert_file(id, &mpath, src);
        // A file whose picture FilmCraft can't show stays linked, so its sound plays, but its clips
        // show the slate: it is reported with the files that do.
        match s.media.offline_status(id) {
            Some(why) => {
                log::warn!("{mpath} shows no picture: {}", why.error);
                offline.push(mpath);
            }
            None => linked_count += 1,
        }
    }
    if let Some(&first) = seqs.first() {
        s.state.active_sequence = Some(first);
        if !s.state.open_sequences.contains(&first) {
            s.state.open_sequences.push(first);
        }
    }
    Ok(json!({
        "format": format.name(),
        "sequences": seqs.iter().map(|i| i.0).collect::<Vec<_>>(),
        "linkedMedia": linked_count,
        "offlineMedia": offline,
        "report": report_json(&report),
    }))
}

/// `file.exportInterchange {format: "edl"|"xml"|"fcpxml"|"otio"|"aaf"|"omf" = "xml", path, sequence?}`
pub fn export(s: &mut Session, p: &Value) -> Result<Value> {
    // FCP7 XML only when no format is asked for: a format we don't know is an error, not XML.
    // The names are the documented ones (each format's extension, in either case) and nothing
    // else, so the error can list exactly what is accepted.
    let format = match p.get("format") {
        None | Some(Value::Null) => Format::Fcp7Xml,
        Some(v) => v.as_str().and_then(|name| Format::ALL.into_iter().find(|f| f.extension().eq_ignore_ascii_case(name))).ok_or_else(|| {
            let names: Vec<&str> = Format::ALL.iter().map(|f| f.extension()).collect();
            crate::commands::bad("file.exportInterchange", format!("unknown format {v}: use one of {}", names.join(", ")))
        })?,
    };
    let path = p.get("path").and_then(Value::as_str).ok_or_else(|| EngineError::Other("need `path`".into()))?.to_string();
    let seq = p.get("sequence").and_then(Value::as_u64).map(ItemId).or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
    let opts = ExportOptions {
        relative_to: std::path::Path::new(&path).parent().map(|d| d.to_string_lossy().to_string()),
        name: s.project.item(seq).map(|i| i.name.clone()),
        ..Default::default()
    };
    // Other apps open the paths the document writes: resolved files, not stored paths.
    let resolved = crate::doc_path::resolved_project(&s.project, |p| s.media.follow(p));
    let (bytes, report) = filmcraft_interchange::export(&resolved, seq, format, &opts).map_err(|e| EngineError::Other(e.to_string()))?;
    s.services.write_file(&path, &bytes).map_err(|e| EngineError::Other(e.to_string()))?;
    Ok(json!({"path": path, "bytes": bytes.len(), "report": report_json(&report)}))
}

#[cfg(test)]
mod embedded_audio_tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    use crate::{Services, Session};

    use super::write_embedded_audio;

    #[derive(Default)]
    struct VirtualFiles(Mutex<HashMap<String, Vec<u8>>>);

    impl Services for VirtualFiles {
        fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
            self.0.lock().unwrap().get(path).cloned().ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn write_file(&self, path: &str, data: &[u8]) -> io::Result<()> {
            self.0.lock().unwrap().insert(path.to_owned(), data.to_vec());
            Ok(())
        }

        fn write_file_new(&self, path: &str, data: &[u8]) -> io::Result<()> {
            let mut files = self.0.lock().unwrap();
            if files.contains_key(path) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            files.insert(path.to_owned(), data.to_vec());
            Ok(())
        }
    }

    #[test]
    fn virtual_extraction_keeps_existing_media() {
        let files = Arc::new(VirtualFiles::default());
        files.0.lock().unwrap().insert("/files/cut Audio.wav".into(), b"first".to_vec());
        files.0.lock().unwrap().insert("/files/cut Audio (2).wav".into(), b"second".to_vec());
        let session = Session::new(files.clone());
        let path = write_embedded_audio(&session, "/files/cut Audio.wav", b"new audio").unwrap();
        assert_eq!(path, "/files/cut Audio (3).wav");
        let stored = files.0.lock().unwrap();
        assert_eq!(stored["/files/cut Audio.wav"], b"first");
        assert_eq!(stored["/files/cut Audio (2).wav"], b"second");
        assert_eq!(stored["/files/cut Audio (3).wav"], b"new audio");
    }

    #[test]
    fn numbered_names_keep_the_path_separators() {
        for path in ["C:/files/cut Audio.wav", "C:\\files\\cut Audio.wav"] {
            let files = Arc::new(VirtualFiles::default());
            files.0.lock().unwrap().insert(path.into(), b"first".to_vec());
            let session = Session::new(files.clone());
            let numbered = write_embedded_audio(&session, path, b"new audio").unwrap();
            assert_eq!(numbered, path.replace("cut Audio.wav", "cut Audio (2).wav"));
            assert_eq!(files.0.lock().unwrap()[path], b"first");
        }
    }
}
