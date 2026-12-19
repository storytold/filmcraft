//! Decode item records directly. Only the directory and the envelope go through a JSON tree.
use super::FileStamp;
use crate::project_folder::{Manifest, ROOT, check_hash, decode_at, invalid, load_group, load_payload, moves, read_payload, read_records};
use crate::{Loaded, MAX_PROJECT_BYTES, SCHEMA_VERSION};
use craft_fcproj_format::records::ProjectRecords;
use filmcraft_project::{ItemId, Project, ProjectItem};
use serde_json::json;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn read(
    folder: &Path,
    manifest: &Manifest,
    files: &mut BTreeMap<String, FileStamp>,
    unavailable: &mut BTreeMap<ItemId, String>,
) -> io::Result<Loaded> {
    let mut budget = MAX_PROJECT_BYTES;
    let envelope = load_payload(folder, &manifest.envelope, &mut budget)?;
    if envelope["schema_version"] != SCHEMA_VERSION {
        for (_, hash) in &manifest.items {
            check_hash(hash)?;
            files.insert(hash.clone(), FileStamp::read(&folder.join(hash))?);
        }
        return Ok(decode_at(folder, read_records(folder, manifest)?, &folder.join(ROOT))?.1);
    }

    let mut bins = load_group(folder, "bin", &manifest.bins, &mut budget)?;
    let mut items = BTreeMap::new();
    let mut jobs = Vec::new();
    let before_items = budget;
    for (id, hash) in &manifest.items {
        if items.insert(*id, json!({"id":id})).is_some() {
            return Err(invalid(format!("repeated item {id}")));
        }
        let stamp = match check_hash(hash).and_then(|()| FileStamp::read(&folder.join(hash))) {
            Ok(stamp) if stamp.len > MAX_PROJECT_BYTES => {
                unavailable.insert(ItemId(*id), "record exceeds project size limit".into());
                continue;
            }
            Ok(stamp) => stamp,
            Err(error) => {
                unavailable.insert(ItemId(*id), error.to_string());
                continue;
            }
        };
        // Reserve each worker's allowance before spawning. A growing file can never
        // consume the budget assigned to another record.
        budget = budget.checked_sub(stamp.len).ok_or_else(|| invalid("project records too large"))?;

        files.insert(hash.clone(), stamp);
        jobs.push((ItemId(*id), hash.as_str(), stamp.len));
    }
    if manifest.copies.iter().any(|copy| !items.contains_key(&copy.copy)) {
        return Err(invalid("missing sequence copy"));
    }
    moves::rename_entries(&mut bins, &manifest.copies, moves::Side::Read)?;
    // ID-only records preserve the shared reader's inventory, bin and ordering checks.
    let mut doc = ProjectRecords { envelope, bins, items }.into_document().map_err(invalid)?;
    doc["project"]["items"] = json!({});
    let header = serde_json::to_vec(&doc)?;
    // Count each item's quoted key, colon and separator in the joined document too.
    let keys: u64 = manifest.items.iter().map(|(id, _)| id.to_string().len() as u64 + 4).sum();
    let payload_bytes = before_items - budget;
    if header.len() as u64 + keys.saturating_sub(1) + payload_bytes > MAX_PROJECT_BYTES {
        return Err(invalid("assembled project too large"));
    }
    let (env, version) = craft_fcproj_format::decode::<Project>(&header).map_err(invalid)?;
    let mut loaded = crate::loaded(env, version);
    read_items(folder, &jobs, &mut loaded.project.items, unavailable)?;
    crate::validate_loaded(loaded).map_err(invalid)
}

fn read_item(folder: &Path, (id, hash, mut limit): (ItemId, &str, u64)) -> io::Result<ProjectItem> {
    let bytes = read_payload(folder, hash, &mut limit)?;
    let item: ProjectItem = serde_json::from_slice(&bytes)?;
    if item.id != id {
        return Err(invalid(format!("wrong identity for item {}", id.0)));
    }
    crate::check_item(&item).map_err(invalid)?;
    Ok(item)
}

fn read_items(
    folder: &Path,
    jobs: &[(ItemId, &str, u64)],
    items: &mut BTreeMap<ItemId, ProjectItem>,
    unavailable: &mut BTreeMap<ItemId, String>,
) -> io::Result<()> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut results = Vec::new();
        while let Some(&job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            results.push((job.0, read_item(folder, job)));
        }
        results
    };
    let mut collect = |results: Vec<(ItemId, io::Result<ProjectItem>)>| {
        for (id, result) in results {
            match result {
                Ok(item) => {
                    items.insert(id, item);
                }
                Err(error) => {
                    unavailable.insert(id, error.to_string());
                }
            }
        }
    };
    // Keep the calling thread busy too. There is no benefit in starting a worker for a single item.
    let count = std::thread::available_parallelism().map_or(1, usize::from).min(4).min(jobs.len());
    if count <= 1 {
        collect(worker());
        return Ok(());
    }
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 1..count {
            workers.push(std::thread::Builder::new().spawn_scoped(scope, worker)?);
        }
        collect(worker());
        for thread in workers {
            collect(thread.join().map_err(|_| io::Error::other("project reader worker failed"))?);
        }
        Ok(())
    })
}
