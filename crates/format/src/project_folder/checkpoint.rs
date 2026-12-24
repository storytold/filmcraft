//! Crash-recovery checkpoints of a project with unsaved changes. Each writes only what changed
//! since the one before, so a project too big to write whole every few seconds can have them.
//!
//! A checkpoint is the project but for its items, each item, and an index of where those are. All
//! of it is appended to one file. Nothing already in the file is written over, so whatever
//! happens to a checkpoint, the one before it is whole. When most of the file is out of date, the
//! next checkpoint goes to a new one.
use super::editor::{JOIN_BYTES, metadata, same_item};
use super::{MANIFEST_LIMIT, check_record_count, digest, invalid};
use crate::{Loaded, MAX_PROJECT_BYTES};
use filmcraft_project::{ItemId, Project};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Out-of-date bytes a file may have however small the project is.
const SLACK: u64 = 256 << 10;
/// The index names a span for each record the manifest of a folder names a digest for.
const INDEX_LIMIT: u64 = 2 * MANIFEST_LIMIT;

/// Where [`load_checkpoint`] finds a checkpoint. Whoever writes checkpoints has to keep the latest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    file: u64,
    index: Span,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Span {
    start: u64,
    len: u64,
    sha256: String,
}

impl Span {
    fn read(&self, file: &mut File, limit: u64) -> io::Result<Vec<u8>> {
        if self.len > limit {
            return Err(invalid("checkpoint exceeds the project size limit"));
        }
        file.seek(SeekFrom::Start(self.start))?;
        let mut bytes = Vec::new();
        file.take(self.len).read_to_end(&mut bytes)?;
        if digest(&bytes) != self.sha256 {
            return Err(invalid("damaged checkpoint"));
        }
        Ok(bytes)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    /// The project without its items.
    project: Span,
    items: Vec<(u64, Span)>,
}

/// The checkpoints of one editing session, in a directory that is this session's alone.
pub struct CheckpointStore {
    dir: PathBuf,
    file: Option<CheckpointFile>,
}

impl CheckpointStore {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.to_owned(), file: None }
    }

    /// Write a checkpoint of `project`, and have `publish` store where it is. Returns the bytes
    /// written.
    ///
    /// Until `publish` succeeds the checkpoint before this one stays. `publish` has to replace
    /// what it stored atomically, and can have done so even if it returns an error.
    pub fn write(&mut self, project: &Arc<Project>, publish: impl FnOnce(&Checkpoint) -> io::Result<()>) -> io::Result<u64> {
        let appended = match &mut self.file {
            Some(file) if file.is_usable(&self.dir) => {
                let written = file.append(project)?;
                // Not if another file took its place meanwhile: that one doesn't have it.
                file.len_in(&self.dir).is_some_and(|len| len == file.end).then_some(written)
            }
            _ => None,
        };
        let (checkpoint, bytes) = match appended {
            Some(written) => written,
            None => {
                let mut file = CheckpointFile::create(&self.dir)?;
                let written = file.append(project);
                if written.is_err() {
                    remove(&self.dir.join(file_name(file.number)));
                }
                let written = written?;
                self.file = Some(file);
                written
            }
        };
        #[cfg(unix)]
        File::open(&self.dir)?.sync_all()?;
        publish(&checkpoint)?;
        for (number, path) in files(&self.dir).unwrap_or_default() {
            if number != checkpoint.file {
                remove(&path);
            }
        }
        Ok(bytes)
    }

    /// Delete the checkpoints, once nothing says where they are any more.
    pub fn clear(&mut self) -> io::Result<()> {
        self.file = None;
        files(&self.dir)?.into_iter().try_for_each(|(_, path)| fs::remove_file(path))
    }
}

/// The project in the checkpoint `checkpoint` of the directory `dir`.
pub fn load_checkpoint(dir: &Path, checkpoint: &Checkpoint) -> io::Result<Loaded> {
    let path = dir.join(file_name(checkpoint.file));
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(invalid(format!("expected a regular file at {}", path.display())));
    }
    let mut file = File::open(path)?;
    let index: Index = serde_json::from_slice(&checkpoint.index.read(&mut file, INDEX_LIMIT)?)?;
    let mut budget = MAX_PROJECT_BYTES;
    let mut read = |span: &Span| -> io::Result<Value> {
        let bytes = span.read(&mut file, budget)?;
        budget -= span.len;
        Ok(serde_json::from_slice(&bytes)?)
    };
    let mut document = read(&index.project)?;
    let mut items = Map::new();
    for (id, span) in &index.items {
        items.insert(id.to_string(), read(span)?);
    }
    let project = document.get_mut("project").and_then(Value::as_object_mut).ok_or_else(|| invalid("missing project"))?;
    project.insert("items".into(), json!(items));
    crate::decode(&serde_json::to_vec(&document)?).map_err(invalid)
}

fn file_name(number: u64) -> String {
    format!("checkpoint-{number}.bin")
}

/// The checkpoint files in `dir`, with their numbers.
fn files(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| name.strip_prefix("checkpoint-")?.strip_suffix(".bin")?.parse().ok());
        if let Some(number) = number {
            files.push((number, entry.path()));
        }
    }
    Ok(files)
}

/// Delete a file that only takes up space. The next checkpoint tries again.
fn remove(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        log::warn!("old checkpoint {}: {e}", path.display());
    }
}

/// A file of checkpoints, and the latest one in it.
struct CheckpointFile {
    number: u64,
    file: File,
    /// Where the latest checkpoint ends. A write that failed can have left bytes after it.
    end: u64,
    /// The bytes of the latest checkpoint's records.
    live: u64,
    latest: Option<(Arc<Project>, Span, BTreeMap<ItemId, Span>)>,
}

impl CheckpointFile {
    fn create(dir: &Path) -> io::Result<Self> {
        let number = files(dir)?.into_iter().map(|(number, _)| number).max().unwrap_or(0).checked_add(1).ok_or_else(|| invalid("too many checkpoints"))?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        Ok(Self { number, file: options.open(dir.join(file_name(number)))?, end: 0, live: 0, latest: None })
    }

    /// Whether the next checkpoint can go in the file too: it's where it was, and not mostly out of
    /// date.
    fn is_usable(&self, dir: &Path) -> bool {
        self.len_in(dir).is_some_and(|len| len >= self.end) && self.end <= self.live.saturating_mul(2).saturating_add(SLACK)
    }

    /// How long the file is, if it's still the one in `dir`. Elsewhere than on Unix, a copy of it
    /// passes for it, until it doesn't grow as the file does.
    fn len_in(&self, dir: &Path) -> Option<u64> {
        let found = fs::symlink_metadata(dir.join(file_name(self.number))).ok().filter(|m| m.is_file())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let open = self.file.metadata().ok()?;
            if (open.dev(), open.ino()) != (found.dev(), found.ino()) {
                return None;
            }
        }
        Some(found.len())
    }

    /// Add a checkpoint of `project`, and return it with the bytes written.
    fn append(&mut self, project: &Arc<Project>) -> io::Result<(Checkpoint, u64)> {
        check_record_count(0, project.items.len())?;
        self.file.seek(SeekFrom::Start(self.end))?;
        let mut out = Appender { out: BufWriter::new(&self.file), end: self.end };
        let mut live = 0u64;
        let mut items = BTreeMap::new();
        for (&id, item) in &project.items {
            let stored = self.latest.as_ref().and_then(|(old, _, spans)| spans.get(&id).filter(|_| old.item(id).is_some_and(|old| same_item(old, item))));
            let span = match stored {
                Some(span) => span.clone(),
                None => {
                    // The checkpoint before this one opens: this one doesn't take its place.
                    crate::reopen::item_culprit(item).map_err(invalid)?;
                    out.append(&serde_json::to_vec(item)?)?
                }
            };
            live += span.len;
            items.insert(id, span);
        }
        let mut rest = metadata(project, project.saved_media_paths.clone());
        rest.root = project.root.clone();
        let rest = crate::encode(&rest, false);
        let hash = digest(&rest);
        let rest = match &self.latest {
            Some((_, span, _)) if span.sha256 == hash => span.clone(),
            _ => {
                crate::decode(&rest).map_err(invalid)?;
                out.append(&rest)?
            }
        };
        live += rest.len;
        // As one document, which is how it's read.
        if live.saturating_add(JOIN_BYTES * (items.len() as u64 + 1)) > MAX_PROJECT_BYTES {
            return Err(invalid("checkpoint exceeds the project size limit"));
        }
        let index = Index { project: rest, items: items.iter().map(|(id, span)| (id.0, span.clone())).collect() };
        let checkpoint = Checkpoint { file: self.number, index: out.append(&serde_json::to_vec(&index)?)? };
        if checkpoint.index.len > INDEX_LIMIT {
            return Err(invalid("checkpoint index exceeds its size limit"));
        }
        let end = out.end;
        out.out.flush()?;
        drop(out);
        self.file.set_len(end)?; // without what a longer write that failed left
        self.file.sync_all()?;
        let written = end - self.end;
        (self.end, self.live) = (end, live);
        self.latest = Some((project.clone(), index.project, items));
        Ok((checkpoint, written))
    }
}

struct Appender<'a> {
    out: BufWriter<&'a File>,
    end: u64,
}

impl Appender<'_> {
    fn append(&mut self, bytes: &[u8]) -> io::Result<Span> {
        self.out.write_all(bytes)?;
        let span = Span { start: self.end, len: bytes.len() as u64, sha256: digest(bytes) };
        self.end += span.len;
        Ok(span)
    }
}
