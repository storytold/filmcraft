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
#[derive(Clone)]
enum Opened {
    File(filmcraft_media::SharedSource, filmcraft_project::FileRecord, Option<String>),
    /// The stored path can't be followed to a file (why).
    NotFollowed(String),
    Unopened,
}

/// The media opened by one import attempt that waited for a file still loading (the web build):
/// its next attempt reuses them instead of reading every file again. Independent imports of the
/// same project keep separate entries, keyed by import attempt and document.
pub(crate) struct Preflight {
    epoch: u64,
    entries: HashMap<(String, String), HashMap<String, Opened>>,
}

impl Preflight {
    /// Drop one import attempt's retained preflight; true when nothing is left.
    pub(crate) fn abandon_owner(&mut self, owner: &str) -> bool {
        self.entries.retain(|(attempt, _), _| attempt != owner);
        self.entries.is_empty()
    }

    /// Drop one prepared document's retained preflight; true when nothing is left.
    pub(crate) fn remove(&mut self, key: &(String, String)) -> bool {
        self.entries.remove(key);
        self.entries.is_empty()
    }
}

fn is_file_media(item: &filmcraft_project::ProjectItem) -> bool {
    matches!(&item.kind, ItemKind::Media(m) if matches!(m.media, MediaRef::File { .. }))
}

/// Whether the retained `Opened::File` of `mpath` still describes the file the document now
/// points to. A host that gives the file's registration token can prove it is the same file
/// without reading any content again, so a cache holding one header at a time still lets the
/// import finish. Otherwise a host that gives the file's stamp can prove it unchanged; without
/// either, compare the file's identity, and a read still loading leaves the source to be reopened.
fn retained_file_unchanged(s: &Session, mpath: &str, document: &str, record: &filmcraft_project::FileRecord, token: Option<&str>) -> bool {
    let Ok(current) = s.media.follow_in_document(mpath, document) else { return false };
    let current = crate::doc_path::spelled_out(&current);
    if current != record.file {
        return false;
    }
    if let Some(then) = token {
        return matches!(s.services.file_token(&current), Ok(Some(now)) if now == then);
    }
    if let (Ok(Some(stamp)), Some(then)) = (s.services.file_stamp(&current), record.stamp) {
        return stamp == then;
    }
    let earlier = filmcraft_media::pending::save();
    let now = crate::relink::identity_of(&*s.services, &current);
    let _ = filmcraft_media::pending::take();
    filmcraft_media::pending::restore(earlier);
    matches!((record.identity, now), (Some(then), Ok(now)) if then == now)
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
/// A media file whose bytes are still being fetched (the web build) fails the import so the caller
/// can repeat it once the bytes are there; the files already opened are kept for that attempt.
pub fn import(s: &mut Session, path: &str, bytes: &[u8], format: Format, bin: Option<BinId>) -> Result<Value> {
    import_with_owner(s, path, bytes, format, bin, None)
}

/// [`import`], with `owner` naming the caller's import attempt so independent attempts do not
/// discard each other's retained preflight. Without an owner, the document path is the owner.
pub(crate) struct PreparedImport {
    pub(crate) fragment: filmcraft_interchange::Imported,
    extracted: Vec<filmcraft_interchange::ExtractedMedia>,
    report: filmcraft_interchange::Report,
    opts: ImportOptions,
    format: Format,
    opened: HashMap<String, Opened>,
    preflight_key: (String, String),
}

impl PreparedImport {
    pub(crate) fn preflight_key(&self) -> &(String, String) {
        &self.preflight_key
    }
}

pub(crate) fn prepare_import(s: &mut Session, path: &str, bytes: &[u8], format: Format, owner: Option<&str>) -> Result<PreparedImport> {
    let p = std::path::Path::new(path);
    // A relative document is taken from the working directory, as `doc_path::resolve` takes it.
    // Its media paths then come out absolute, and following them as paths stored in the document
    // doesn't join its folder a second time (#4001).
    let document = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let document_key = document.to_string_lossy().to_string();
    let content_key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        h.finish()
    };
    let opts = ImportOptions {
        base_dir: document.parent().map(|d| d.to_string_lossy().to_string()),
        name: p.file_stem().map(|n| n.to_string_lossy().to_string()),
        ..Default::default()
    };
    let (mut imported, extracted, report) = match format {
        // AAF / OMF may embed audio: it is written next to the document (the media items point
        // there) once the document's other media is known to open
        Format::Aaf | Format::Omf => {
            let r = if format == Format::Aaf { filmcraft_interchange::aaf::import(bytes, &opts) } else { filmcraft_interchange::omf::import(bytes, &opts) };
            let (mut imported, extracted, report) = r.map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            crate::doc_path::absolutize(&mut imported.project, Some(path), crate::doc_path::FindMedia::of(s));
            (imported, extracted, report)
        }
        _ => {
            let (imported, report) = filmcraft_interchange::import_with(bytes, format, &opts).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            (imported, Vec::new(), report)
        }
    };
    for item in imported.project.items.values() {
        if let ItemKind::Sequence(sequence) = &item.kind {
            sequence.settings.validate().map_err(|e| EngineError::Other(format!("{path}: invalid imported sequence settings: {e}")))?;
        }
    }
    crate::doc_path::absolutize(&mut imported.project, Some(path), crate::doc_path::FindMedia::of(s));
    // Open the document's media before anything is written or changed: a file whose bytes are still
    // being fetched fails the whole import, which the caller repeats once they are there: the files
    // already opened are kept for that next attempt. The sequence is then imported once, and its
    // source timecode is rebased on the file's header as for a file that was there at once.
    // Only a file that opened stays open across attempts: a file that was missing or still loading
    // is looked for again, so one supplied before the next attempt is linked then.
    let owner_key = owner.map(str::to_owned).unwrap_or_else(|| format!("{path}\0{content_key}"));
    let preflight_key = (owner_key, document_key);
    let mut opened: HashMap<String, Opened> = HashMap::new();
    let stale = match s.interchange_preflight.as_mut() {
        Some(p) if p.epoch == s.document_epoch => {
            if owner.is_none() {
                // Ownerless attempts keep one retained version per document path: drop an older
                // content hash's opens before reusing the current one.
                let prefix = format!("{path}\0");
                p.entries.retain(|(attempt, doc), _| doc != &preflight_key.1 || attempt == &preflight_key.0 || !attempt.starts_with(&prefix));
            }
            if let Some(saved) = p.entries.remove(&preflight_key) {
                opened = saved.into_iter().filter(|(_, opened)| matches!(opened, Opened::File(..))).collect();
            }
            p.entries.is_empty()
        }
        _ => true,
    };
    if stale {
        s.interchange_preflight = None;
    }
    let mut paths = Vec::new();
    let extracted_ids: std::collections::HashSet<ItemId> = extracted.iter().map(|e| e.item).collect();
    let mut seen_paths = std::collections::HashSet::new();
    for (id, item) in &imported.project.items {
        if let ItemKind::Media(m) = &item.kind
            && let MediaRef::File { path: mpath } = &m.media
            && !extracted_ids.contains(id)
            && seen_paths.insert(mpath.clone())
        {
            paths.push(mpath.clone());
        }
    }
    for mpath in paths {
        let keep = match opened.get(&mpath) {
            Some(Opened::File(_, record, token)) => retained_file_unchanged(s, &mpath, path, record, token.as_deref()),
            Some(_) => true,
            None => false,
        };
        if keep {
            continue;
        }
        opened.remove(&mpath);
        let outcome = match s.media.follow_in_document(&mpath, path) {
            Ok(file) => {
                // Only a file that won't open is offline: one whose identity is still loading (the
                // browser) is linked all the same, its identity unknown until the file is next read.
                let (r, deferred) = crate::media_pool::deferring(|| s.media.open_file_recorded(&file, &*s.services, crate::media_pool::Identify::IfReadable));
                if deferred {
                    // The file is still loading: fail this attempt before anything is written or
                    // changed, and keep the files opened so far for the next one.
                    let preflight = s.interchange_preflight.get_or_insert_with(|| Preflight { epoch: s.document_epoch, entries: HashMap::new() });
                    preflight.entries.insert(preflight_key.clone(), opened.clone());
                    return Err(EngineError::Other(format!("{mpath}: {}", crate::media_pool::STILL_LOADING)));
                }
                match r {
                    Ok((src, record)) => {
                        // the token of the file the record names: the retained check asks for it by that
                        // spelling (symbolic links and Windows short names resolved), not the one followed
                        let token = s.services.file_token(&record.file).ok().flatten();
                        // Number the channels now, while the source has one owner: the clones taken from
                        // `opened` later can't be reshaped.
                        Opened::File(crate::media_pool::with_file_channels(src), record, token)
                    }
                    Err(_) => Opened::Unopened,
                }
            }
            Err(why) => Opened::NotFollowed(why.to_string()),
        };
        opened.insert(mpath, outcome);
    }
    let preflight = s.interchange_preflight.get_or_insert_with(|| Preflight { epoch: s.document_epoch, entries: HashMap::new() });
    preflight.entries.insert(preflight_key.clone(), opened.clone());
    Ok(PreparedImport { fragment: imported, extracted, report, opts, format, opened, preflight_key })
}

pub fn import_with_owner(s: &mut Session, path: &str, bytes: &[u8], format: Format, bin: Option<BinId>, owner: Option<&str>) -> Result<Value> {
    let prepared = prepare_import(s, path, bytes, format, owner)?;
    import_prepared(s, path, prepared, bin)
}

/// Apply an interchange import prepared by [`prepare_import`], without reopening its media.
pub(crate) fn import_prepared(s: &mut Session, path: &str, prepared: PreparedImport, bin: Option<BinId>) -> Result<Value> {
    let preflight_key = prepared.preflight_key.clone();
    let result = import_prepared_into(s, path, prepared, bin);
    let empty = s.interchange_preflight.as_mut().is_some_and(|p| {
        p.entries.remove(&preflight_key);
        p.entries.is_empty()
    });
    if empty {
        s.interchange_preflight = None;
    }
    result
}

fn import_prepared_into(s: &mut Session, path: &str, prepared: PreparedImport, bin: Option<BinId>) -> Result<Value> {
    let PreparedImport { mut fragment, extracted, report, opts, format, mut opened, preflight_key: _ } = prepared;
    for m in extracted {
        let media = fragment
            .project
            .item_mut(m.item)
            .and_then(|item| item.as_media_mut())
            .ok_or_else(|| EngineError::Other(format!("{}: embedded audio has no media item", m.path)))?;
        let written_path = write_embedded_audio(s, &m.path, &m.wav)?;
        if written_path != m.path {
            media.media = MediaRef::File { path: written_path.clone() };
        }
        // The embedded audio only now exists: open the WAV written by this import and put it in
        // `opened`, replacing any earlier Unopened result for the same path, so the link loop below
        // links this item to the file just written. If it cannot be opened yet, report it offline
        // without extracting it again.
        s.media.add_stored_paths(std::iter::once(written_path.clone()), Some(path));
        match s.media.open_file_recorded(&written_path, &*s.services, crate::media_pool::Identify::IfReadable) {
            Ok((src, record)) => {
                let token = s.services.file_token(&record.file).ok().flatten();
                // Number the channels now, while the source has one owner: the clones taken from
                // `opened` later can't be reshaped.
                opened.insert(written_path, Opened::File(crate::media_pool::with_file_channels(src), record, token));
            }
            Err(e) => {
                log::warn!("{written_path} is not opened: {e}");
                opened.insert(written_path, Opened::Unopened);
            }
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
        // Register every new media path now that the import commits; preflight did not touch the
        // live stored-path table.
        media.add_stored_paths(new_media.iter().map(|(_, p)| p.clone()), Some(path));
        let mut linked = BTreeMap::new();
        let mut offline = Vec::new();
        // Link media: each new file-backed item that opened, through the host's reader as a direct
        // import does (only the container index is read now, not the whole file: #461).
        for (id, mpath) in new_media {
            // Media a document describes is read with each sound track to its own end, also when it
            // is linked later: only a saved project is cut to the shortest.
            if let Some(m) = proj.item_mut(id).and_then(|i| i.as_media_mut()) {
                filmcraft_codecs::mxf::mark_all_tracks(&mut m.info);
            }
            let (src, record) = match opened.get(&mpath) {
                Some(Opened::File(src, record, _)) => (src.clone(), record.clone()),
                Some(Opened::NotFollowed(why)) => {
                    log::warn!("{mpath} is not opened: {why}");
                    offline.push(mpath);
                    continue;
                }
                None | Some(Opened::Unopened) => {
                    let file = match media.follow(&mpath) {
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
            // A timeline document numbers a file's channels through all its sound tracks.
            let src = crate::media_pool::with_file_channels(src);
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
