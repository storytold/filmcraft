//! Local writer serialization and optimistic revision checks. The manifest rename is the
//! commit point. Older manifests and payloads stay available by digest.
use super::{MANIFEST_LIMIT, Manifest, ROOT, assemble, check_record_count, digest, invalid, is_digest, materialize, read_member, records_from};
use crate::atomic_write_new;
use craft_fcproj_format::records::ProjectRecords;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{collections::BTreeMap, io, path::Path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revision {
    pub(super) number: u64,
    pub(super) parent: String,
    bin_edits: BTreeMap<u64, Edit>,
    item_edits: BTreeMap<u64, Edit>,
}

impl Revision {
    pub(super) fn validate(&self) -> io::Result<()> {
        if self.number == 0 || !is_digest(&self.parent) {
            return Err(invalid("invalid project revision metadata"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Edit {
    utc_ms: i64,
    revision: u64,
}

fn edits(old: &[(u64, String)], new: &[(u64, String)], previous: Option<&BTreeMap<u64, Edit>>, edit: Edit) -> BTreeMap<u64, Edit> {
    let old: BTreeMap<_, _> = old.iter().map(|(id, hash)| (*id, hash)).collect();
    new.iter()
        .filter_map(|(id, hash)| {
            let stamp = if old.get(id).copied() == Some(hash) { previous.and_then(|m| m.get(id)).copied() } else { Some(edit) };
            stamp.map(|s| (*id, s))
        })
        .collect()
}

fn writer(folder: &Path) -> io::Result<File> {
    let path = folder.join(".writer.lock");
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => return Err(invalid("project lock must be a regular file")),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(io::Error::new(io::ErrorKind::WouldBlock, "another writer holds the project lock")),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    Ok(file)
}

/// Write the current snapshot to the new standard project file `destination` and return its
/// revision digest.
pub fn checkout(folder: &Path, destination: &Path) -> io::Result<String> {
    let bytes = read_member(&folder.join(ROOT), MANIFEST_LIMIT)?;
    let manifest = serde_json::from_slice(&bytes)?;
    atomic_write_new(destination, &assemble(folder, &manifest, destination)?)?;
    Ok(digest(&bytes))
}

/// Publish one file of a project folder: replace [`ROOT`] atomically, and create any other member,
/// failing if it exists. The writer [`save`] and [`save_records`] use.
pub fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.file_name().is_some_and(|name| name == ROOT) { crate::atomic_write(path, bytes) } else { atomic_write_new(path, bytes) }
}

/// Whether the folder has the member at `path`. An empty file there isn't one, as every member is
/// JSON: on exFAT, a crash in [`publish`] can leave it. It is removed, so that saving the same
/// edit again works. Call this under the writer lock, after verifying the live revision.
fn has_member(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => fs::remove_file(path).map(|()| false),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Save the edited standard project at `source` as the next revision, if the live revision is
/// still `expected`. Returns the new revision digest, or `expected` when nothing changed.
pub fn save(folder: &Path, expected: &str, source: &Path) -> io::Result<String> {
    save_records(folder, expected, records_from(source, folder)?)
}

/// [`save`] for records already in memory, as [`records_from`] makes them: a relative media or proxy
/// path in them starts at `folder`, not at the project file they came from.
pub fn save_records(folder: &Path, expected: &str, records: ProjectRecords) -> io::Result<String> {
    save_with(folder, expected, records, publish)
}

/// [`save_records`] with `write` in place of [`publish`], to watch or interrupt each publication.
/// Its `records` are the same, relative paths included.
///
/// `write` gets the path and bytes of each new member, then of the archived manifest, then of
/// [`ROOT`], which commits the revision. It must do what [`publish`] does, best by calling it:
/// - [`ROOT`] already exists, and is the live manifest until the new one is in place. Replace it
///   atomically (write a temporary file, sync, rename): a write that fails halfway over it leaves
///   the folder without a readable live manifest.
/// - Any other path is an immutable member named by its digest. Create it whole, or fail if it
///   exists.
pub fn save_with(folder: &Path, expected: &str, records: ProjectRecords, mut write: impl FnMut(&Path, &[u8]) -> io::Result<()>) -> io::Result<String> {
    // Before `write` gets any payload: a save refused later leaves the ones it wrote behind.
    check_record_count(records.bins.len(), records.items.len())?;
    let _guard = writer(folder)?;
    let root = folder.join(ROOT);
    let previous_bytes = read_member(&root, MANIFEST_LIMIT)?;
    let base = digest(&previous_bytes);
    if expected != base {
        return Err(io::Error::other(format!("stale project revision; current revision is {base}")));
    }
    let previous: Manifest = serde_json::from_slice(&previous_bytes)?;
    assemble(folder, &previous, &root)?;
    let mut next = materialize(folder, records, |p, b| {
        // All reused bytes are verified by assemble before publishing the candidate.
        if has_member(p)? { Ok(()) } else { write(p, b) }
    })?;
    if previous.envelope == next.envelope && previous.items == next.items && previous.bins == next.bins {
        return Ok(base);
    }
    let prior = previous.revision.as_ref();
    let number = prior.map_or(0, |r| r.number).checked_add(1).ok_or_else(|| invalid("revision limit reached"))?;
    let utc_ms = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).map_err(invalid)?.as_millis()).map_err(invalid)?;
    let edit = Edit { revision: number, utc_ms };
    next.layout = 2;
    next.revision = Some(Revision {
        number,
        parent: base.clone(),
        bin_edits: edits(&previous.bins, &next.bins, prior.map(|r| &r.bin_edits), edit),
        item_edits: edits(&previous.items, &next.items, prior.map(|r| &r.item_edits), edit),
    });
    let bytes = serde_json::to_vec(&next)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(invalid("revision manifest exceeds size limit"));
    }
    assemble(folder, &next, &root)?;
    let archive = folder.join(&base);
    if has_member(&archive)? {
        if read_member(&archive, MANIFEST_LIMIT)? != previous_bytes {
            return Err(invalid("damaged archived manifest"));
        }
    } else {
        write(&archive, &previous_bytes)?;
    }
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    write(&root, &bytes)?;
    Ok(digest(&bytes))
}
