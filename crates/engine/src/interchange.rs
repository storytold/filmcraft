//! Interchange documents (CMX 3600 EDL, FCP7 XML, FCPXML, OTIO, AAF, OMF) ↔ the session's project.

use std::collections::BTreeMap;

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

fn is_file_media(item: &filmcraft_project::ProjectItem) -> bool {
    matches!(&item.kind, ItemKind::Media(m) if matches!(m.media, MediaRef::File { .. }))
}

/// Index the browser's picks once per document. Two files of the same kind and stem are
/// ambiguous even when only one of them would open. Never choose by iteration order.
#[derive(Default)]
struct PickedMedia<'a> {
    paths: std::collections::HashSet<&'a str>,
    names: BTreeMap<&'a str, Option<&'a str>>,
    stems: BTreeMap<(&'static str, &'a str), Option<&'a str>>,
}

impl<'a> PickedMedia<'a> {
    fn new(paths: &'a [(String, String)]) -> Self {
        let mut picked = Self::default();
        for (name, path) in paths {
            picked.paths.insert(path);
            let file = std::path::Path::new(name);
            if let (Some(name), Some(stem)) = (file.file_name().and_then(|n| n.to_str()), file.file_stem().and_then(|s| s.to_str())) {
                picked.names.entry(name).and_modify(|candidate| *candidate = None).or_insert(Some(path));
                if let Some(kind) = crate::media_browser::kind_of(name) {
                    picked.stems.entry((kind, stem)).and_modify(|candidate| *candidate = None).or_insert(Some(path));
                }
            }
        }
        picked
    }

    fn matching(&self, path: &str) -> Option<&str> {
        // A saved virtual key identifies a particular pick even when its original
        // name is ambiguous. Wait for that pick before committing the timeline.
        if let Some(exact) = self.paths.get(path) {
            return Some(*exact);
        }
        if self.names.is_empty() {
            return None;
        }
        // A decoded backslash is part of a Unix filename. Only a Windows root
        // identifies a foreign path whose backslashes separate directories.
        let windows = path.starts_with(r"\\") || matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]);
        let name = if windows { path.rsplit(['/', '\\']).next()? } else { std::path::Path::new(path).file_name()?.to_str()? };
        if let Some(file) = self.names.get(name) {
            return *file;
        }
        let stem = std::path::Path::new(name).file_stem()?.to_str()?;
        self.stems.get(&(crate::media_browser::kind_of(name)?, stem)).copied().flatten()
    }
}

type Probes = BTreeMap<String, (filmcraft_media::SharedSource, filmcraft_project::FileRecord)>;

#[derive(Default)]
pub(crate) struct PickProbes {
    paths: Vec<(String, String)>,
    ready: Probes,
}

/// One browser file.import, including retries while its virtual files load.
/// The future owns the completed probes, so cancellation and timeout release them
/// and concurrent imports never share sources.
pub struct BrowserImport {
    path: String,
    bin: u64,
    project: Option<std::sync::Arc<()>>,
    probes: PickProbes,
}

impl BrowserImport {
    pub fn new(path: String, bin: u64) -> Self {
        Self { path, bin, project: None, probes: PickProbes::default() }
    }

    pub fn attempt(&mut self, s: &mut Session) -> Result<Value> {
        let project = self.project.get_or_insert_with(|| s.project_instance.clone());
        if !std::sync::Arc::ptr_eq(project, &s.project_instance) {
            return Err(EngineError::Other("The project changed while the file was loading".into()));
        }
        s.import_probes = Some(std::mem::take(&mut self.probes));
        let result = s.execute("file.import", json!({"paths": [self.path], "bin": self.bin}));
        self.probes = s.import_probes.take().unwrap_or_default();
        result
    }
}

/// Resolve browser picks before either merging the timeline or writing embedded audio.
/// A cache miss asks the browser to retry the command, so neither can happen on that pass.
fn prepare_picks(s: &mut Session, project: &mut filmcraft_project::Project, extracted: &[filmcraft_interchange::ExtractedMedia]) -> Result<Probes> {
    use filmcraft_media::pending;
    let paths = s.services.picked_media();
    if paths.is_empty() {
        return Ok(Probes::new());
    }
    // The browser never replaces a registered pick. Recheck the batch in case
    // another import added a second candidate while this one was waiting.
    let mut ready = match &mut s.import_probes {
        Some(saved) if saved.paths == paths => std::mem::take(&mut saved.ready),
        _ => Probes::new(),
    };
    let picked = PickedMedia::new(&paths);
    let embedded: std::collections::HashSet<_> = extracted.iter().map(|m| m.item).collect();
    for (id, item) in &mut project.items {
        if embedded.contains(id) {
            continue;
        }
        let Some(MediaRef::File { path }) = item.as_media_mut().map(|m| &mut m.media) else { continue };
        let Some(candidate) = picked.matching(path) else { continue };
        // Never substitute a pick for a present file, even a damaged one.
        if candidate != path && !s.services.file_size(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        if !ready.contains_key(candidate) {
            // A previous source may have opened successfully with a pending identity.
            // Only a deferral from this open should cause the import to be retried.
            let previous = pending::take();
            let opened = s.media.open_file_recorded(candidate, &*s.services, crate::media_pool::Identify::IfReadable);
            let deferred = pending::is_set();
            if previous && !deferred {
                pending::mark();
            }
            match opened {
                Ok(source) => {
                    ready.insert(candidate.to_owned(), source);
                }
                Err(e) if deferred => {
                    if let Some(saved) = &mut s.import_probes {
                        *saved = PickProbes { paths, ready };
                    }
                    return Err(e.into());
                }
                Err(_) => continue,
            }
        }
        *path = candidate.to_owned();
    }
    Ok(ready)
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
pub fn import(s: &mut Session, path: &str, bytes: &[u8], format: Format, bin: Option<BinId>) -> Result<Value> {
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
    let (mut fragment, extracted, report) = match format {
        Format::Aaf => filmcraft_interchange::aaf::import(bytes, &opts),
        Format::Omf => filmcraft_interchange::omf::import(bytes, &opts),
        _ => filmcraft_interchange::import_with(bytes, format, &opts).map(|(fragment, report)| (fragment, Vec::new(), report)),
    }
    .map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    for item in fragment.project.items.values() {
        if let ItemKind::Sequence(sequence) = &item.kind {
            sequence.settings.validate().map_err(|e| EngineError::Other(format!("{path}: invalid imported sequence settings: {e}")))?;
        }
    }
    // Match the decoded names before desktop path handling normalizes separators.
    let ready = prepare_picks(s, &mut fragment.project, &extracted)?;
    crate::doc_path::absolutize(&mut fragment.project, Some(path), crate::doc_path::FindMedia::of(s));
    // AAF / OMF can carry audio to extract beside the document.
    let has_embedded_audio = !extracted.is_empty();
    for m in extracted {
        let media = fragment
            .project
            .item_mut(m.item)
            .and_then(|item| item.as_media_mut())
            .ok_or_else(|| EngineError::Other(format!("{}: embedded audio has no media item", m.path)))?;
        let written_path = write_embedded_audio(s, &m.path, &m.wav)?;
        if written_path != m.path {
            media.media = MediaRef::File { path: written_path };
        }
    }
    if has_embedded_audio {
        // A numbered file written beside a relative document also needs a resolved path.
        crate::doc_path::absolutize(&mut fragment.project, Some(path), crate::doc_path::FindMedia::of(s));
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
        // The document's media paths are opened as stored paths of the document.
        media.add_stored_paths(new_media.iter().map(|(_, p)| p.clone()), Some(path));
        let mut linked = BTreeMap::new();
        let mut offline = Vec::new();
        // Link media: probe each new file-backed item that exists, through the host's reader as a
        // direct import does (only the container index is read now, not the whole file: #461).
        for (id, mpath) in new_media {
            let file = match media.follow(&mpath) {
                Ok(file) => file,
                Err(why) => {
                    log::warn!("{mpath} is not opened: {why}");
                    offline.push(mpath);
                    continue;
                }
            };
            // Reuse the probe, even if a later read has since evicted its bytes.
            let (src, record) = if let Some(opened) = ready.get(&file) {
                opened.clone()
            } else {
                let Ok(opened) = media.open_file_recorded(&file, &*services, crate::media_pool::Identify::IfReadable) else {
                    offline.push(mpath);
                    continue;
                };
                opened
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
