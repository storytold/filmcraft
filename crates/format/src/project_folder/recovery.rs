//! History is reachable from a single snapshot of the root. Rescue reads only the
//! envelope and the selected sequence's transitive project-item dependencies.
use super::{
    MANIFEST_LIMIT, Manifest, MoveBackup, ROOT, check_hash, check_manifest, decode_at, digest, encode_at, invalid, load_payload, read_member, read_records,
    retention::Catalog, revisions,
};
use crate::{MAX_PROJECT_BYTES, atomic_write_new};
use craft_fcproj_format::records::ProjectRecords;
use filmcraft_project::{ItemId, Narration, Project, ProjectItem, ProjectLut, SourceGraphic, Transcript};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::Path};

const SIDECARS: [&str; 3] = ["transcripts", "source_graphics", "narrations"];

/// Visit each revision reachable from the live one, newest first, until `visit` returns true.
/// Returns the one it stopped at.
pub(super) fn walk(folder: &Path, visit: impl FnMut(&str, &Manifest) -> io::Result<bool>) -> io::Result<Option<Manifest>> {
    walk_from(folder, read_member(&folder.join(ROOT), MANIFEST_LIMIT)?, visit)
}

/// [`walk`] from the revision whose manifest is `bytes`.
pub(super) fn walk_from(folder: &Path, mut bytes: Vec<u8>, mut visit: impl FnMut(&str, &Manifest) -> io::Result<bool>) -> io::Result<Option<Manifest>> {
    let mut hash = digest(&bytes);
    let mut expected_number = None;
    loop {
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        check_manifest(&manifest)?;
        let number = manifest.number();
        if expected_number.is_some_and(|n| number != n) {
            return Err(invalid("broken project revision numbering"));
        }
        if visit(&hash, &manifest)? {
            return Ok(Some(manifest));
        }
        let Some(revision) = manifest.revision else { return Ok(None) };
        // check_manifest validated the parent digest and nonzero revision number.
        bytes = read_member(&folder.join(&revision.parent), MANIFEST_LIMIT)?;
        if digest(&bytes) != revision.parent {
            return Err(invalid(format!("damaged archived manifest {}", revision.parent)));
        }
        hash = revision.parent;
        expected_number = Some(number - 1);
    }
}

/// Visit each revision reachable from the current manifest, newest first, as its number and digest.
/// Those that [`super::clean_up`] retired are left out.
pub fn history(folder: &Path, mut visit: impl FnMut(u64, &str) -> io::Result<()>) -> io::Result<()> {
    let catalog = catalog(folder);
    walk(folder, |hash, m| {
        if catalog.has(m.number(), hash) {
            visit(m.number(), hash)?;
        }
        Ok(false)
    })?;
    Ok(())
}

/// Which versions are retired. Without a readable catalog it's unknown, and a version that is has
/// records missing: recovery from the others goes on.
fn catalog(folder: &Path) -> Catalog {
    Catalog::read(folder).unwrap_or_default()
}

/// Visit the cut each sequence move in the history left to recover, newest first, with the number
/// of the revision that recorded it.
pub fn move_backups(folder: &Path, mut visit: impl FnMut(u64, &MoveBackup) -> io::Result<()>) -> io::Result<()> {
    walk(folder, |_, manifest| {
        if let Some(revision) = &manifest.revision {
            revision.moves.iter().try_for_each(|backup| visit(revision.number, backup))?;
        }
        Ok(false)
    })?;
    Ok(())
}

/// The revision `requested` in the folder's history, or the cut a move kept under that digest.
pub(super) fn at(folder: &Path, requested: &str) -> io::Result<Manifest> {
    check_hash(requested)?;
    let catalog = catalog(folder);
    let mut is_backup = false;
    let found = walk(folder, |hash, manifest| {
        is_backup = manifest.revision.as_ref().is_some_and(|r| r.moves.iter().any(|backup| backup.snapshot == requested));
        Ok(is_backup || requested == hash && catalog.has(manifest.number(), hash))
    })?
    .ok_or_else(|| invalid("selected revision is outside the current project history"))?;
    if is_backup { move_backup(folder, requested) } else { Ok(found) }
}

/// The cut a move kept under the digest `snapshot`.
pub(super) fn move_backup(folder: &Path, snapshot: &str) -> io::Result<Manifest> {
    let bytes = read_member(&folder.join(snapshot), MANIFEST_LIMIT)?;
    if digest(&bytes) != snapshot {
        return Err(invalid("damaged sequence move backup"));
    }
    let backup = serde_json::from_slice(&bytes)?;
    check_manifest(&backup)?;
    Ok(backup)
}

/// Check that `sequence` can be rescued from `manifest`.
pub(super) fn verify_cut(folder: &Path, manifest: &Manifest, sequence: u64) -> io::Result<()> {
    encode_at(folder, extract(folder, manifest, sequence)?.0, &folder.join(ROOT)).map(|_| ())
}

/// The sequence `sequence` of `manifest` with its transitive sources, and the sources it names
/// that were already deleted.
fn extract(folder: &Path, manifest: &Manifest, sequence: u64) -> io::Result<(ProjectRecords, BTreeSet<u64>)> {
    let mut budget = MAX_PROJECT_BYTES;
    let mut envelope = load_payload(folder, &manifest.envelope, &mut budget)?;
    let project = envelope.get_mut("project").and_then(Value::as_object_mut).ok_or_else(|| invalid("missing project metadata"))?;
    let root = project.get("root").and_then(Value::as_u64).ok_or_else(|| invalid("missing root bin id"))?;
    let inventory: Vec<u64> = serde_json::from_value(project.get("items").ok_or_else(|| invalid("missing item inventory"))?.clone())?;
    let inventory_len = inventory.len();
    let inventory: BTreeSet<_> = inventory.into_iter().collect();
    if inventory.len() != inventory_len {
        return Err(invalid("duplicate item in project inventory"));
    }
    let hashes: BTreeMap<_, _> = manifest.items.iter().map(|(id, hash)| (*id, hash)).collect();
    if hashes.len() != manifest.items.len() {
        return Err(invalid("duplicate item in manifest"));
    }
    let (mut items, mut deleted) = (BTreeMap::new(), BTreeSet::new());
    let mut pending = vec![sequence];
    while let Some(id) = pending.pop() {
        if items.contains_key(&id) {
            continue;
        }
        // A clip can outlive its item. The project saved it like that, so the cut recovers like that.
        if id != sequence && !inventory.contains(&id) && !hashes.contains_key(&id) {
            deleted.insert(id);
            continue;
        }
        let hash = hashes.get(&id).filter(|_| inventory.contains(&id)).ok_or_else(|| invalid(format!("missing item {id}")))?;
        let value = load_payload(folder, hash, &mut budget).map_err(|e| invalid(format!("item {id}: {e}")))?;
        let item: ProjectItem = serde_json::from_value(value.clone()).map_err(|e| invalid(format!("item {id}: {e}")))?;
        if item.id.0 != id {
            return Err(invalid(format!("mismatched item {id}")));
        }
        if id == sequence && item.as_sequence().is_none() {
            return Err(invalid(format!("item {id} is not a sequence")));
        }
        item.visit_source_items(|source| pending.push(source.0));
        items.insert(id, value);
    }
    for key in SIDECARS {
        if let Some(map) = project.get_mut(key).and_then(Value::as_object_mut) {
            map.retain(|id, _| id.parse::<u64>().is_ok_and(|id| items.contains_key(&id)));
        }
    }
    let ids: Vec<_> = items.keys().copied().collect();
    project.insert("items".into(), json!(ids));
    project.remove("search_bins");
    envelope["view"] = json!({"open_sequences":[sequence], "active_sequence":sequence});
    let entries: Vec<_> = ids.iter().map(|id| json!({"Item":id})).collect();
    let bin = json!({"id":root,"name":"Recovered","children":entries});
    Ok((ProjectRecords { envelope, bins: BTreeMap::from([(root, bin)]), items }, deleted))
}

/// Write the sequence `sequence` from revision `revision`, with its transitive sources and a
/// fresh root bin, to the new standard project file `output`.
pub fn rescue(folder: &Path, revision: &str, sequence: u64, output: &Path) -> io::Result<()> {
    let (records, _) = extract(folder, &at(folder, revision)?, sequence)?;
    atomic_write_new(output, &encode_at(folder, records, output)?)
}

/// The stored value as the project reader reads it, `None` when absent.
fn read<T: DeserializeOwned>(value: Option<&Value>) -> io::Result<Option<T>> {
    value.map(T::deserialize).transpose().map_err(invalid)
}

/// Whether two stored values are the same to the project reader. Saving from the editor
/// rewrites legacy fields (a media item's `info.audio` becomes `info.audio_streams`) and
/// writes defaults out, so raw JSON equality would call an untouched record changed.
fn same<T: DeserializeOwned + PartialEq>(past: Option<&Value>, present: Option<&Value>) -> io::Result<bool> {
    Ok(read::<T>(past)? == read::<T>(present)?)
}

/// Whether a historical dependency still matches the live record. The loader can normalize a
/// creation stamp when it opens a project and a folder save persists the normalized stamp, so
/// `created` may differ; every source field must still match.
fn same_dependency(past: Option<&Value>, present: Option<&Value>) -> io::Result<bool> {
    let (mut a, mut b) = (read::<ProjectItem>(past)?, read::<ProjectItem>(present)?);
    match (&mut a, &mut b) {
        (Some(a), Some(b)) => {
            a.created = b.created;
            Ok(*a == *b)
        }
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}

fn same_sidecars(past: &Value, present: &Value, key: &str) -> io::Result<bool> {
    let entry = |field: &str| (past[field].get(key), present[field].get(key));
    let (transcripts, graphics, narrations) = (entry("transcripts"), entry("source_graphics"), entry("narrations"));
    Ok(same::<Transcript>(transcripts.0, transcripts.1)? && same::<SourceGraphic>(graphics.0, graphics.1)? && same::<Narration>(narrations.0, narrations.1)?)
}

/// Add the sequence `sequence` from revision `historical` as a new sequence beside today's cut,
/// if the live revision is still `expected`. Returns the copy's item ID and the new revision.
pub fn restore_copy(folder: &Path, expected: &str, historical: &str, sequence: u64) -> io::Result<(u64, String)> {
    let root = folder.join(ROOT);
    let current = read_member(&root, MANIFEST_LIMIT)?;
    if digest(&current) != expected {
        return Err(invalid("stale project revision"));
    }
    let manifest = serde_json::from_slice(&current)?;
    let mut live = read_records(folder, &manifest)?;
    // One reading of the records just loaded gives the destination bin and the id counter the
    // standard reader repairs. The writer checks its locked base again before publishing.
    let copy = ProjectRecords { envelope: live.envelope.clone(), bins: live.bins.clone(), items: live.items.clone() };
    let (_, loaded) = decode_at(folder, copy, &root)?;
    // Apply the loader's normalized stamps to the records that will be saved, changing only
    // `created` so unknown fields and stored paths stay intact, before allocating the copy.
    for id in loaded.normalized_created.keys() {
        if let (Some(created), Some(record)) = (loaded.project.item(*id).map(|item| item.created), live.items.get_mut(&id.0))
            && let Some(object) = record.as_object_mut()
        {
            object.insert("created".into(), json!(created));
        }
    }
    let project = loaded.project;
    let (mut recovered, deleted) = extract(folder, &at(folder, historical)?, sequence)?;
    validate_sources(&recovered, &deleted, sequence, &live)?;
    let past = &recovered.envelope["project"];
    let present = &mut live.envelope["project"];
    let item: ProjectItem = serde_json::from_value(recovered.items.remove(&sequence).ok_or_else(|| invalid("missing selected sequence"))?)?;
    // Hand out ids past every id the live project or this cut's history has used. The copy's
    // tracks, clips, markers and the rest get fresh ids too, so it shares none with the live
    // cut: commands find clips by id, and a shared id would act on both cuts.
    let first = project.next_id.max(past["next_id"].as_u64().ok_or_else(|| invalid("missing historical id counter"))?);
    let created = project.next_created();
    let (item, next) = recovered_item(item, first, created)?;
    let id = item.id.0;
    live.items.insert(id, serde_json::to_value(&item)?);
    present["items"].as_array_mut().ok_or_else(|| invalid("missing inventory"))?.push(json!(id));
    present["next_id"] = json!(next);
    for field in SIDECARS {
        if let Some(value) = past[field].get(sequence.to_string()) {
            present[field][id.to_string()] = value.clone();
        }
    }
    let bin_id = project.root.parent_of(ItemId(sequence)).unwrap_or(project.root.id);
    let bin = live.bins.get_mut(&bin_id.0).ok_or_else(|| invalid("missing destination bin"))?;
    bin["children"].as_array_mut().ok_or_else(|| invalid("missing bin children"))?.push(json!({"Item":id}));
    Ok((id, revisions::save_records(folder, expected, live)?))
}

/// Read just one page of retained saves, including the protected cuts saved by moves.
pub fn recovery_versions(folder: &Path, before: Option<u64>) -> io::Result<Value> {
    let catalog = Catalog::read(folder)?;
    let mut versions = Vec::new();
    let mut next = None;
    walk(folder, |hash, m| {
        let n = m.number();
        if before.is_some_and(|b| n >= b) {
            return Ok(false);
        }
        let moves = m.revision.as_ref().map_or(&[][..], |r| r.moves.as_slice());
        let available = catalog.has(n, hash);
        if available || !moves.is_empty() {
            if versions.len() == 24 {
                next = Some(n + 1);
                return Ok(true);
            }
            versions.push(json!({"number":n,"revision":available.then_some(hash),"moves":moves}));
        }
        Ok(false)
    })?;
    Ok(json!({"versions":versions,"before":next}))
}

/// List the sequences as they were named in a saved revision, even if now deleted.
pub fn historical_sequences(folder: &Path, revision: &str) -> io::Result<Vec<(u64, String)>> {
    let m = at(folder, revision)?;
    let mut remaining = MAX_PROJECT_BYTES;
    let mut out = Vec::new();
    for (id, hash) in m.items {
        let raw = load_payload(folder, &hash, &mut remaining)?;
        if raw["id"].as_u64() != Some(id) {
            return Err(invalid("mismatched historical item"));
        }
        if raw["kind"].get("Sequence").is_some() {
            out.push((id, raw["name"].as_str().ok_or_else(|| invalid("missing sequence name"))?.to_owned()));
        }
    }
    Ok(out)
}

fn validate_sources(recovered: &ProjectRecords, deleted: &BTreeSet<u64>, sequence: u64, live: &ProjectRecords) -> io::Result<()> {
    let past = &recovered.envelope["project"];
    let present = &live.envelope["project"];
    let luts = |project: &Value| read::<Vec<ProjectLut>>(project.get("luts")).map(Option::unwrap_or_default);
    if luts(past)? != luts(present)? {
        return Err(invalid("project LUT library changed; use rescue to export the historical sequence"));
    }
    // The cut was offline there, and would play an item that has come back since.
    if let Some(id) = deleted.iter().find(|id| live.items.contains_key(id)) {
        return Err(invalid(format!("dependency item {id} wasn't there and is now; use rescue to export the historical sequence")));
    }
    for (&id, value) in &recovered.items {
        if id == sequence {
            continue;
        }
        if !same_dependency(Some(value), live.items.get(&id))? || !same_sidecars(past, present, &id.to_string())? {
            return Err(invalid(format!("dependency item {id} changed or is missing; use rescue to export the historical sequence")));
        }
    }
    Ok(())
}

/// Prepare an undoable copy. On-disk paths and resolved editor paths are compared
/// separately so an unsaved relink cannot silently change the recovered cut.
pub fn editor_cut(folder: &Path, expected: &str, historical: &str, sequence: u64, baseline: &Project, working: &Project) -> io::Result<Project> {
    let (_, head) = revisions::read_base(folder, expected)?;
    check_manifest(&head)?;
    let (records, deleted) = extract(folder, &at(folder, historical)?, sequence)?;
    let mut budget = MAX_PROJECT_BYTES;
    let envelope = load_payload(folder, &head.envelope, &mut budget)?;
    let required: Vec<_> = head.items.into_iter().filter(|(id, _)| *id != sequence && (records.items.contains_key(id) || deleted.contains(id))).collect();
    let items = super::load_group(folder, "item", &required, &mut budget)?;
    validate_sources(&records, &deleted, sequence, &ProjectRecords { envelope, items, bins: BTreeMap::new() })?;
    if baseline.luts != working.luts || deleted.iter().any(|id| working.items.contains_key(&ItemId(*id))) {
        return Err(invalid("the working project has conflicting sources or LUTs"));
    }
    for id in records.items.keys().copied().filter(|id| *id != sequence).map(ItemId) {
        if baseline.item(id).is_none()
            || baseline.item(id) != working.item(id)
            || baseline.transcripts.get(&id) != working.transcripts.get(&id)
            || baseline.source_graphics.get(&id) != working.source_graphics.get(&id)
            || baseline.narrations.get(&id) != working.narrations.get(&id)
        {
            return Err(invalid(format!("dependency item {} has unsaved changes", id.0)));
        }
    }
    Ok(decode_at(folder, records, &folder.join(ROOT))?.1.project)
}

/// Allocate fresh identities throughout the recovered sequence for both editor and CLI.
pub fn recovered_item(mut item: ProjectItem, first: u64, created: u64) -> io::Result<(ProjectItem, u64)> {
    if first >= Project::MAX_NEXT_ID {
        return Err(invalid("project id limit reached"));
    }
    let mut next = first;
    let mut alloc = || {
        next += 1;
        next - 1
    };
    let id = alloc();
    item.kind.reassign_ids(&mut alloc);
    if next > Project::MAX_NEXT_ID {
        return Err(invalid("project id limit reached"));
    }
    item.id = ItemId(id);
    item.created = created;
    item.name = format!("{} (Recovered)", item.name);
    Ok((item, next))
}
