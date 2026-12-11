//! Native, content-addressed project-folder storage: convert a standard project into a folder of
//! verified bin and item records and back, save changed records as one revision, and recover a
//! historical cut. [`FolderSnapshot`] is an editor's open folder. The `project_folder` example is
//! a developer CLI over this module. See docs/project-files.md.
use crate::{Loaded, MAX_PROJECT_BYTES, atomic_write_new};
use craft_fcproj_format::records::ProjectRecords;
use filmcraft_media::reader::read_regular_file_bounded;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

mod checkpoint;
mod editor;
mod moves;
mod overlay;
mod paths;
mod recovery;
mod retention;
mod revisions;

pub use checkpoint::{Checkpoint, CheckpointStore, load_checkpoint};
pub use editor::{Departure, DepartureCut, FolderSnapshot, SaveResult, TransferSave};
pub use moves::{BinCopy, MoveBackup};
pub use recovery::{history, move_backups, rescue, restore_copy};
pub use retention::{RetentionPolicy, clean_up, keep_version, retention_policy, set_retention_policy};
pub use revisions::{checkout, publish, save, save_records, save_with};

/// The manifest file inside a project folder. Publishing it commits a conversion or revision.
pub const ROOT: &str = "project.fcmod";
const FORMAT: &str = "filmcraft.project-folder";
const MANIFEST_LIMIT: u64 = 16 << 20;
const RECORD_LIMIT: usize = 100_000;

// A build that doesn't know a field refuses the folder rather than saving without it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    layout: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<revisions::Revision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    copies: Vec<BinCopy>,
    envelope: String,
    bins: Vec<(u64, String)>,
    items: Vec<(u64, String)>,
}

impl Manifest {
    /// The digest of every record.
    fn hashes(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.envelope).chain(self.bins.iter().chain(&self.items).map(|(_, hash)| hash))
    }

    fn number(&self) -> u64 {
        self.revision.as_ref().map_or(0, |revision| revision.number)
    }

    fn same_records(&self, other: &Self) -> bool {
        self.envelope == other.envelope && self.bins == other.bins && self.items == other.items && self.copies == other.copies
    }
}

fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn read_member(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid(format!("expected a regular file at {}", path.display())));
    }
    read_regular_file_bounded(path, limit)
}

fn is_digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check_hash(hash: &str) -> io::Result<()> {
    if !is_digest(hash) {
        return Err(invalid("invalid SHA-256 digest"));
    }
    Ok(())
}

fn load_payload(folder: &Path, hash: &str, remaining: &mut u64) -> io::Result<Value> {
    Ok(serde_json::from_slice(&read_payload(folder, hash, remaining)?)?)
}

/// The whole record `hash`, of no more than the `remaining` bytes, which it is taken from.
fn read_payload(folder: &Path, hash: &str, remaining: &mut u64) -> io::Result<Vec<u8>> {
    check_hash(hash)?;
    let bytes = read_member(&folder.join(hash), *remaining)?;
    if digest(&bytes) != hash {
        return Err(invalid("SHA-256 mismatch"));
    }
    *remaining -= bytes.len() as u64;
    Ok(bytes)
}

fn load_group(folder: &Path, kind: &str, entries: &[(u64, String)], budget: &mut u64) -> io::Result<BTreeMap<u64, Value>> {
    let mut group = BTreeMap::new();
    for (id, hash) in entries {
        let data = load_payload(folder, hash, budget).map_err(|e| invalid(format!("{kind} {id}: {e}")))?;
        if data.get("id").and_then(Value::as_u64) != Some(*id) || group.insert(*id, data).is_some() {
            return Err(invalid(format!("mismatched or repeated {kind} {id}")));
        }
    }
    Ok(group)
}

fn check_manifest(manifest: &Manifest) -> io::Result<()> {
    if manifest.format != FORMAT || !matches!((manifest.layout, &manifest.revision), (1, None) | (2, Some(_))) {
        return Err(invalid(format!("unsupported project folder format {:?}, layout {}", manifest.format, manifest.layout)));
    }
    if let Some(revision) = &manifest.revision {
        revision.validate()?;
    }
    check_record_count(manifest.bins.len(), manifest.items.len())
}

fn check_record_count(bins: usize, items: usize) -> io::Result<()> {
    if bins.saturating_add(items) > RECORD_LIMIT {
        return Err(invalid("too many project records"));
    }
    Ok(())
}

fn read_records(folder: &Path, manifest: &Manifest) -> io::Result<ProjectRecords> {
    check_manifest(manifest)?;
    let mut budget = MAX_PROJECT_BYTES;
    let envelope = load_payload(folder, &manifest.envelope, &mut budget).map_err(|e| invalid(format!("project metadata: {e}")))?;
    let mut bins = load_group(folder, "bin", &manifest.bins, &mut budget)?;
    let items = load_group(folder, "item", &manifest.items, &mut budget)?;
    if manifest.copies.iter().any(|copy| !items.contains_key(&copy.copy)) {
        return Err(invalid("missing sequence copy"));
    }
    moves::rename_entries(&mut bins, &manifest.copies, moves::Side::Read)?;
    Ok(ProjectRecords { envelope, bins, items })
}

fn assemble(folder: &Path, manifest: &Manifest, destination: &Path) -> io::Result<Vec<u8>> {
    encode_at(folder, read_records(folder, manifest)?, destination)
}

fn encode_at(folder: &Path, records: ProjectRecords, destination: &Path) -> io::Result<Vec<u8>> {
    Ok(decode_at(folder, records, destination)?.0)
}

/// The standard document for `records` at `destination`, and what the ordinary reader makes of it
/// (with its migrations, and its repairs such as a raised `next_id`).
fn decode_at(folder: &Path, mut records: ProjectRecords, destination: &Path) -> io::Result<(Vec<u8>, Loaded)> {
    paths::rebase(&mut records, &folder.join(ROOT), destination)?;
    let version = crate::detect_version(&records.envelope).map_err(invalid)?;
    // The shared record layout preserves opaque fields, including project_links. Only its
    // version guard predates that map. Adapt the in-memory tag; published documents keep the linked-project schema.
    if version == crate::SCHEMA_VERSION {
        records.envelope["schema_version"] = craft_fcproj_format::SCHEMA_VERSION.into();
    }
    let mut document = records.into_document().map_err(invalid)?;
    document["schema_version"] = version.into();
    let document = crate::migrate_with(crate::MIGRATIONS, document, version).map_err(invalid)?;
    let bytes = serde_json::to_vec(&document)?;
    let loaded = crate::decode(&bytes).map_err(invalid)?;
    Ok((bytes, loaded))
}

fn write_payload(folder: &Path, value: Value, write_new: &mut impl FnMut(&Path, &[u8]) -> io::Result<()>) -> io::Result<String> {
    let bytes = serde_json::to_vec(&value)?;
    let hash = digest(&bytes);
    let path = folder.join(&hash);
    match write_new(&path, &bytes) {
        Ok(()) => (),
        // Equal content may share a payload. assemble verifies every referenced byte before publication.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    Ok(hash)
}

/// The shared records of the standard project at `source`, with file-backed media paths rebased
/// to the folder at `folder`.
pub fn records_from(source: &Path, folder: &Path) -> io::Result<ProjectRecords> {
    let mut records = {
        let bytes = read_regular_file_bounded(source, MAX_PROJECT_BYTES)?;
        crate::decode(&bytes).map_err(invalid)?;
        let document: Value = serde_json::from_slice(&bytes)?;
        let version = crate::detect_version(&document).map_err(invalid)?;
        let mut document = crate::migrate_with(crate::MIGRATIONS, document, version).map_err(invalid)?;
        document["schema_version"] = craft_fcproj_format::SCHEMA_VERSION.into();
        let mut records = ProjectRecords::split(&serde_json::to_vec(&document)?).map_err(invalid)?;
        records.envelope["schema_version"] = crate::SCHEMA_VERSION.into();
        records
    };
    check_record_count(records.bins.len(), records.items.len())?;
    let root = folder.join(ROOT);
    paths::rebase(&mut records, source, &root)?;
    Ok(records)
}

fn materialize(folder: &Path, records: ProjectRecords, mut write_new: impl FnMut(&Path, &[u8]) -> io::Result<()>) -> io::Result<Manifest> {
    let envelope = write_payload(folder, records.envelope, &mut write_new)?;
    let mut group = |values: BTreeMap<u64, Value>| -> io::Result<Vec<_>> {
        values.into_iter().map(|(id, value)| Ok((id, write_payload(folder, value, &mut write_new)?))).collect()
    };
    Ok(Manifest {
        format: FORMAT.to_owned(),
        layout: 1,
        revision: None,
        copies: Vec::new(),
        envelope,
        bins: group(records.bins)?,
        items: group(records.items)?,
    })
}

/// Split the standard project at `source` into the new folder `folder`, writing each member
/// through `write_new`: [`publish`], or a stand-in for it that watches or interrupts each write.
/// The manifest is written last, after the reassembled project verifies.
pub fn pack(source: &Path, folder: &Path, mut write_new: impl FnMut(&Path, &[u8]) -> io::Result<()>) -> io::Result<()> {
    let records = records_from(source, folder)?;
    fs::create_dir(folder)?; // Exclusively reserve a fresh destination. Never adopt an existing directory.
    let root = folder.join(ROOT);
    let manifest = materialize(folder, records, &mut write_new)?;
    let bytes = serde_json::to_vec(&manifest)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(invalid("manifest exceeds the folder layout's size limit"));
    }
    assemble(folder, &manifest, &root)?;
    #[cfg(unix)]
    fs::File::open(folder)?.sync_all()?;
    write_new(&root, &bytes)
}

/// Write the folder's current snapshot to the new standard project file `destination`.
pub fn unpack(folder: &Path, destination: &Path) -> io::Result<()> {
    let manifest = serde_json::from_slice(&read_member(&folder.join(ROOT), MANIFEST_LIMIT)?)?;
    atomic_write_new(destination, &assemble(folder, &manifest, destination)?)
}
