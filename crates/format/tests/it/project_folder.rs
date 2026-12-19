use filmcraft_format::project_folder::{ROOT, checkout, history, pack, publish, records_from, rescue, restore_copy, save, save_records, save_with, unpack};
use filmcraft_format::{SCHEMA_VERSION, atomic_write_new};
use filmcraft_project::{ItemId, ItemKind, ProjectItem, Sequence};
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::{fs, io, path::Path};
use tempfile::tempdir;

pub(super) fn fixture(name: &str) -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

/// A pack/unpack move may need a different spelling for a file path to keep naming the same
/// target. Leave every other field, and every path that needs no rebase or cannot be followed,
/// subject to the exact migration comparison below.
#[cfg(windows)]
fn preserve_rebased_file_targets(actual: &Value, expected: &mut Value, source: &Path, output: &Path) {
    use std::path::{Component, Prefix};

    let drive = |path: &Path| {
        path.components().find_map(|component| match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => Some(drive.to_ascii_uppercase()),
                _ => None,
            },
            _ => None,
        })
    };
    if !matches!((drive(source), drive(output)), (Some(source), Some(output)) if source != output) {
        return;
    }
    let item_ids: Vec<_> = expected["project"]["items"].as_object().unwrap().keys().cloned().collect();
    for id in item_ids {
        for field in ["media", "proxy"] {
            let pointer = format!("/project/items/{id}/kind/Media/{field}/File/path");
            let Some(expected_path) = expected.pointer(&pointer).and_then(Value::as_str) else { continue };
            let Ok(source_target) = craft_docpath::resolve(expected_path, Some(source)) else { continue };
            if craft_docpath::resolve(expected_path, Some(output)) == Ok(source_target.clone())
                || craft_docpath::classify(expected_path) == craft_docpath::PathKind::Network
            {
                continue;
            }

            let actual_path = actual.pointer(&pointer).and_then(Value::as_str).unwrap_or_else(|| panic!("roundtrip removed rebased file path {pointer}"));
            assert_eq!(craft_docpath::resolve(actual_path, Some(output)), Ok(source_target), "roundtrip changed the target of {pointer}");
            *expected.pointer_mut(&pointer).unwrap() = Value::String(actual_path.to_owned());
        }
    }
}

#[test]
fn legacy_roundtrips_match_migration_and_preserve_file_targets() {
    let tmp = tempdir().unwrap();
    for entry in fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")).unwrap() {
        let src = entry.unwrap().path();
        if src.extension().is_none_or(|ext| ext != "fcproj") {
            continue;
        }
        let folder = tmp.path().join(src.file_stem().unwrap());
        let out = tmp.path().join(src.file_name().unwrap());
        let bytes = fs::read(&src).unwrap();
        pack(&src, &folder, atomic_write_new).unwrap();
        unpack(&folder, &out).unwrap();
        let result = fs::read(&out).unwrap();
        let schema = craft_fcproj_format::detect_bytes(&bytes).unwrap();
        let expected = craft_fcproj_format::migrate_with(craft_fcproj_format::MIGRATIONS, serde_json::from_slice(&bytes).unwrap(), schema).unwrap();
        let migrated_project = filmcraft_format::decode(&serde_json::to_vec(&expected).unwrap()).unwrap().project;
        assert_eq!(migrated_project, filmcraft_format::decode(&bytes).unwrap().project);
        let actual: Value = serde_json::from_slice(&result).unwrap();
        #[cfg(windows)]
        let expected = {
            let mut expected = expected;
            preserve_rebased_file_targets(&actual, &mut expected, &src, &out);
            expected
        };
        assert_eq!(actual, expected);
        assert_eq!(filmcraft_format::decode(&result).unwrap().project, filmcraft_format::decode(&serde_json::to_vec(&expected).unwrap()).unwrap().project);
    }
}

#[cfg(windows)]
#[test]
fn a_rooted_file_path_keeps_its_target_when_the_document_moves_across_drives() {
    let source = Path::new(r"D:\source\edit.fcproj");
    let output = Path::new(r"C:\archive\edit.fcproj");
    let expected_path = r"/cards/A001.mov";
    let actual_path = r"D:\cards\A001.mov";
    let source_target = craft_docpath::resolve(expected_path, Some(source)).unwrap();
    assert_ne!(source_target, craft_docpath::resolve(expected_path, Some(output)).unwrap());
    assert_eq!(craft_docpath::resolve(actual_path, Some(output)).unwrap(), source_target);

    let mut expected = json!({"project":{"items":{"5":{"kind":{"Media":{"media":{"File":{"path":expected_path}}}}}}}});
    let mut actual = expected.clone();
    *actual.pointer_mut("/project/items/5/kind/Media/media/File/path").unwrap() = json!(actual_path);
    preserve_rebased_file_targets(&actual, &mut expected, source, output);
    assert_eq!(actual, expected);
    assert_eq!(expected.pointer("/project/items/5/kind/Media/media/File/path").and_then(Value::as_str), Some(actual_path));
}

pub(super) fn current() -> Value {
    let loaded = filmcraft_format::decode(&fixture("v1-edit.fcproj")).unwrap();
    let mut doc: Value = serde_json::from_slice(&filmcraft_format::encode(&loaded.project, false)).unwrap();
    doc["extra"] = json!({"unknown":[null,{}]});
    doc["view"] = json!({"open_sequences":[21,73],"active_sequence":73});
    let p = &mut doc["project"];
    let mut seq = p["items"]["21"].clone();
    seq["id"] = json!(73);
    seq["kind"]["Sequence"]["video_tracks"][0]["items"][0]["item"] = json!(21);
    p["items"]["73"] = seq;
    let mut unfiled = p["items"]["5"].clone();
    unfiled["id"] = json!(74);
    p["items"]["74"] = unfiled;
    p["root"]["children"][0]["Bin"]["children"].as_array_mut().unwrap().push(json!({"Bin":{"id":88,"name":"Footage","children":[{"Item":73}]}}));
    p["next_id"] = json!(900000);
    doc
}

#[test]
fn camera_raw_settings_survive_pack_and_unpack() {
    use filmcraft_project::{ItemKind, Label, ScriptDocument};
    use std::sync::Arc;

    let tmp = tempdir().unwrap();
    let mut project = filmcraft_format::decode(&fixture("v1-edit.fcproj")).unwrap().project;
    let script = ScriptDocument::from_text("A camera test").unwrap();
    let script_id = project.add_item("Script", Label::Blue, ItemKind::Script(Arc::new(script.clone())), None);
    let mut document: Value = serde_json::from_slice(&filmcraft_format::encode(&project, false)).unwrap();
    let settings = json!({
        "white_balance": {"Custom": {"temperature": 3200.0, "tint": 12.5}},
        "exposure": -0.75,
        "highlights": "Recover",
        "demosaic": "Fast",
        "output": "SceneLinearRec709"
    });
    let raw_path = "/project/items/5/kind/Media/interpret/raw";
    document.pointer_mut("/project/items/5/kind/Media/interpret").unwrap()["raw"] = settings.clone();

    for version in [18, SCHEMA_VERSION] {
        let source = tmp.path().join(format!("source-{version}.fcproj"));
        let folder = tmp.path().join(format!("folder-{version}"));
        let export = tmp.path().join(format!("export-{version}.fcproj"));
        document["schema_version"] = version.into();
        let source_bytes = serde_json::to_vec(&document).unwrap();
        fs::write(&source, &source_bytes).unwrap();

        pack(&source, &folder, atomic_write_new).unwrap();
        unpack(&folder, &export).unwrap();
        let exported = fs::read(&export).unwrap();
        let exported_document: Value = serde_json::from_slice(&exported).unwrap();
        assert_eq!(exported_document.pointer(raw_path), Some(&settings));
        let reopened = filmcraft_format::decode(&exported).unwrap();
        assert_eq!(reopened.schema_version, SCHEMA_VERSION);
        assert_eq!(reopened.project.item(script_id).unwrap().as_script(), Some(&script));
        assert_eq!(fs::read(source).unwrap(), source_bytes);
    }
}

#[test]
fn offline_sources_and_proxies_follow_the_document_and_views_and_opaque_fields_survive() {
    let tmp = tempdir().unwrap();
    let base = tmp.path();
    let src = base.join("edit/cut.fcproj");
    let folder = base.join("archive/day1/cut");
    let out = base.join("delivery/restored.fcproj");
    for parent in [&src, &folder, &out] {
        fs::create_dir_all(parent.parent().unwrap()).unwrap();
    }
    let mut expected = current();
    let orig = "/project/items/5/kind/Media/media";
    let proxy = "/project/items/5/kind/Media/proxy";
    expected.pointer_mut("/project/items/5/kind/Media").unwrap()["proxy"] = json!({"File":{"path":"../proxies/p.mov"}});
    *expected.pointer_mut(orig).unwrap() = json!({"File":{"path":"media/a.mov"}});
    let bytes = serde_json::to_vec(&expected).unwrap();
    fs::write(&src, &bytes).unwrap();

    pack(&src, &folder, atomic_write_new).unwrap();
    unpack(&folder, &out).unwrap();
    assert_eq!(fs::read(&src).unwrap(), bytes);
    let result = fs::read(&out).unwrap();
    let mut actual: Value = serde_json::from_slice(&result).unwrap();
    let view = filmcraft_format::decode(&result).unwrap().view.unwrap();
    assert_eq!(view.active_sequence, Some(filmcraft_project::ItemId(73)));
    assert_eq!(view, filmcraft_format::decode(&bytes).unwrap().view.unwrap());
    for ptr in [orig, proxy] {
        let value = actual.pointer_mut(ptr).unwrap();
        assert_eq!(
            craft_docpath::resolve_absolute(value["File"]["path"].as_str().unwrap(), Some(&out)).unwrap(),
            craft_docpath::resolve_absolute(expected.pointer(ptr).unwrap()["File"]["path"].as_str().unwrap(), Some(&src)).unwrap()
        );
        *value = expected.pointer(ptr).unwrap().clone();
    }
    assert_eq!(actual, expected);
}

#[test]
fn occupied_destinations_and_write_failures_preserve_existing_data() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("input.fcproj");
    let bytes = fixture("v1-edit.fcproj");
    fs::write(&src, &bytes).unwrap();
    let mut perms = fs::metadata(&src).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&src, perms).unwrap();
    let folder = tmp.path().join("folder");
    fs::create_dir(&folder).unwrap();
    assert_eq!(pack(&src, &folder, atomic_write_new).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    for fail_at in [1, 3] {
        let dest = tmp.path().join(format!("failed-{fail_at}"));
        let mut count = 0;
        let err = pack(&src, &dest, |p, bytes| {
            count += 1;
            if count == fail_at {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            atomic_write_new(p, bytes)
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert!(!dest.join(ROOT).exists());
        assert!(unpack(&dest, &tmp.path().join("should-not-exist")).is_err());
    }
    let dest = tmp.path().join("complete");
    pack(&src, &dest, atomic_write_new).unwrap();
    assert_eq!(unpack(&dest, &src).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&src).unwrap(), bytes);
}

#[test]
fn damaged_missing_and_unknown_records_refuse_export() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("input");
    fs::write(&src, fixture("v1-edit.fcproj")).unwrap();
    let dir = tmp.path().join("dir");
    pack(&src, &dir, atomic_write_new).unwrap();
    let root = dir.join(ROOT);
    let mut m: Value = serde_json::from_slice(&fs::read(&root).unwrap()).unwrap();
    let file = dir.join(m["items"][0][1].as_str().unwrap());
    let out = tmp.path().join("export");
    fs::write(&file, b"{}").unwrap();
    for _ in 0..2 {
        let error = unpack(&dir, &out).unwrap_err().to_string();
        assert!(error.contains(&format!("item {}", m["items"][0][0])), "{error}");
        assert!(!out.exists());
        if file.exists() {
            fs::remove_file(&file).unwrap();
        }
    }
    m["layout"] = json!(2);
    fs::write(root, serde_json::to_vec(&m).unwrap()).unwrap();
    assert!(unpack(&dir, &out).unwrap_err().to_string().contains("unsupported"));
}

#[test]
fn verification_precedes_commit_and_interrupted_publication_is_unreadable() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::write(&src, fixture("v1-edit.fcproj")).unwrap();
    for corrupt in [true, false] {
        let dir = tmp.path().join(format!("dest-{corrupt}"));
        let result = pack(&src, &dir, |p, bytes| {
            if corrupt {
                atomic_write_new(p, b"corrupted")
            } else if p.file_name().unwrap() == ROOT {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                atomic_write_new(p, bytes)
            }
        });
        assert!(result.is_err());
        assert!(!dir.join(ROOT).exists());
    }
}

#[cfg(unix)]
#[test]
fn foreign_absolute_paths_are_preserved_in_both_directions() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src");
    let folder = tmp.path().join("folder");
    let out = tmp.path().join("out");
    let mut doc = current();
    let media = doc.pointer_mut("/project/items/5/kind/Media").unwrap();
    media["media"] = json!({"File":{"path":r"C:\Camera\A.mov"}});
    media["proxy"] = json!({"File":{"path":r"\\server\media\A.mov"}});
    fs::write(&src, serde_json::to_vec(&doc).unwrap()).unwrap();
    pack(&src, &folder, atomic_write_new).unwrap();
    unpack(&folder, &out).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(out).unwrap()).unwrap(), doc);
}

#[test]
fn invalid_inputs_never_publish_a_destination() {
    let tmp = tempdir().unwrap();
    let input = tmp.path().join("input.fcproj");
    let folder = tmp.path().join("folder");
    let mut project = current();
    project["schema_version"] = json!(filmcraft_format::SCHEMA_VERSION + 1);
    fs::write(&input, serde_json::to_vec(&project).unwrap()).unwrap();
    assert!(pack(&input, &folder, atomic_write_new).is_err());
    assert!(!folder.exists());

    fs::write(&input, fixture("v1-edit.fcproj")).unwrap();
    pack(&input, &folder, atomic_write_new).unwrap();
    let root = folder.join(ROOT);
    let original: Value = serde_json::from_slice(&fs::read(&root).unwrap()).unwrap();
    let mut repeated = original.clone();
    repeated["items"].as_array_mut().unwrap().push(original["items"][0].clone());
    let mut wrong_id = original.clone();
    wrong_id["items"][0][0] = json!(900000);
    let mut invalid_digest = original;
    invalid_digest["envelope"] = json!("../input.fcproj");
    let out = tmp.path().join("output.fcproj");
    for manifest in [repeated, wrong_id, invalid_digest] {
        fs::write(&root, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(unpack(&folder, &out).is_err());
        assert!(!out.exists());
    }
}

#[test]
fn editing_one_sequence_changes_only_its_record() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("source.fcproj");
    let mut project = current();
    let write_snapshot = |name: &str, doc: &Value| {
        fs::write(&source, serde_json::to_vec(doc).unwrap()).unwrap();
        let dir = tmp.path().join(name);
        pack(&source, &dir, atomic_write_new).unwrap();
        serde_json::from_slice::<Value>(&fs::read(dir.join(ROOT)).unwrap()).unwrap()
    };
    let first = write_snapshot("first", &project);
    project["project"]["items"]["73"]["name"] = json!("Revised cut");
    let second = write_snapshot("second", &project);
    assert_eq!(first["bins"], second["bins"]);
    assert_eq!(first["envelope"], second["envelope"]);
    let items = |v: &Value| {
        let entries: Vec<(u64, String)> = serde_json::from_value(v["items"].clone()).unwrap();
        entries.into_iter().collect::<std::collections::BTreeMap<_, _>>()
    };
    let mut old = items(&first);
    let mut new = items(&second);
    let old_cut = old.remove(&73).unwrap();
    let new_cut = new.remove(&73).unwrap();
    assert_ne!(old_cut, new_cut);
    assert_eq!(old, new);
    let cut: Value = serde_json::from_slice(&fs::read(tmp.path().join("second").join(new_cut)).unwrap()).unwrap();
    assert_eq!(cut, project["project"]["items"]["73"]);
}

pub(super) fn write_doc(path: &Path, doc: &Value) {
    fs::write(path, serde_json::to_vec(doc).unwrap()).unwrap();
}

#[test]
fn held_writer_lock_keeps_a_competing_save_from_publishing() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("source.fcproj");
    let edit = tmp.path().join("edit.fcproj");
    let folder = tmp.path().join("project");
    let mut doc = current();
    write_doc(&source, &doc);
    pack(&source, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &edit).unwrap();
    doc["project"]["items"]["73"]["name"] = json!("Revised cut");
    write_doc(&edit, &doc);

    let lock = fs::OpenOptions::new().create_new(true).read(true).write(true).open(folder.join(".writer.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(save(&folder, &base, &edit).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let reopened = tmp.path().join("reopened.fcproj");
    assert_eq!(checkout(&folder, &reopened).unwrap(), base);
    drop(lock);
    assert_ne!(save(&folder, &base, &edit).unwrap(), base);
}

#[test]
fn checkout_refuses_an_invalid_live_revision() {
    let tmp = tempdir().unwrap();
    let source = tmp.path().join("source.fcproj");
    let folder = tmp.path().join("project");
    let export = tmp.path().join("export.fcproj");
    write_doc(&source, &current());
    pack(&source, &folder, atomic_write_new).unwrap();
    let root = folder.join(ROOT);
    let mut manifest: Value = serde_json::from_slice(&fs::read(&root).unwrap()).unwrap();
    manifest["layout"] = json!(2);
    manifest["revision"] = json!({"number": 1, "parent": "invalid digest", "bin_edits": {}, "item_edits": {}});
    write_doc(&root, &manifest);
    assert_eq!(checkout(&folder, &export).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(!export.exists());
}

#[test]
fn trim_publishes_only_its_record_and_revision_metadata_and_rejects_a_stale_editor() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.fcproj");
    let folder = tmp.path().join("folder");
    let edit = tmp.path().join("edit.fcproj");
    let mut doc = current();
    write_doc(&src, &doc);
    pack(&src, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &edit).unwrap();
    let first: Value = serde_json::from_slice(&fs::read(folder.join(ROOT)).unwrap()).unwrap();
    assert_eq!(save(&folder, &base, &edit).unwrap(), base);

    let duration = &mut doc["project"]["items"]["73"]["kind"]["Sequence"]["video_tracks"][0]["items"][0]["duration"];
    *duration = json!(duration.as_i64().unwrap() / 2);
    write_doc(&edit, &doc);
    let mut writes = Vec::new();
    let next = save_with(&folder, &base, records_from(&edit, &folder).unwrap(), |path, bytes| {
        writes.push((path.file_name().unwrap().to_owned(), bytes.len()));
        publish(path, bytes)
    })
    .unwrap();
    let second: Value = serde_json::from_slice(&fs::read(folder.join(ROOT)).unwrap()).unwrap();
    let cut = second["items"].as_array().unwrap().iter().find(|r| r[0] == 73).unwrap();
    let cut_size = serde_json::to_vec(&doc["project"]["items"]["73"]).unwrap().len();
    assert_eq!(
        writes,
        vec![
            (cut[1].as_str().unwrap().into(), cut_size),
            (base.as_str().into(), serde_json::to_vec(&first).unwrap().len()),
            (ROOT.into(), serde_json::to_vec(&second).unwrap().len())
        ]
    );
    assert_eq!(second["bins"], first["bins"]);
    assert_eq!(second["envelope"], first["envelope"]);
    assert_eq!(second["revision"]["item_edits"].as_object().unwrap().len(), 1);
    let stamp = second["revision"]["item_edits"]["73"].clone();
    assert!(stamp["utc_ms"].as_i64().unwrap() > 0);
    assert_eq!(stamp["revision"], 1);
    assert_eq!(second["revision"]["parent"], base);
    assert!(save(&folder, &base, &src).unwrap_err().to_string().contains("stale"));

    doc["project"]["items"]["21"]["name"] = json!("Another reel");
    write_doc(&edit, &doc);
    save(&folder, &next, &edit).unwrap();
    let third: Value = serde_json::from_slice(&fs::read(folder.join(ROOT)).unwrap()).unwrap();
    assert_eq!(third["revision"]["item_edits"]["73"], stamp);
    assert_eq!(third["revision"]["item_edits"]["21"]["revision"], 2);
}

/// On exFAT, a crash while a save publishes a member leaves an empty file at its name.
#[test]
fn an_edit_saves_again_after_an_interrupted_save_left_an_empty_member() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.fcproj");
    let mut doc = current();
    write_doc(&src, &doc);
    let edit = tmp.path().join("edit.fcproj");
    doc["project"]["items"]["21"]["name"] = json!("Another reel");
    write_doc(&edit, &doc);
    for archive in [false, true] {
        let folder = tmp.path().join(format!("folder-{archive}"));
        pack(&src, &folder, atomic_write_new).unwrap();
        let base = checkout(&folder, &tmp.path().join(format!("base-{archive}.fcproj"))).unwrap();
        let mut left = None;
        let interrupted = save_with(&folder, &base, records_from(&edit, &folder).unwrap(), |path, bytes| {
            if path.ends_with(&base) != archive {
                return publish(path, bytes);
            }
            left = Some(path.to_owned());
            fs::write(path, b"").unwrap();
            Err(io::ErrorKind::Interrupted.into())
        });
        assert_eq!(interrupted.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(left.unwrap()).unwrap(), b"");
        assert_eq!(checkout(&folder, &tmp.path().join(format!("still-{archive}.fcproj"))).unwrap(), base);

        let saved = save(&folder, &base, &edit).unwrap();
        assert_ne!(saved, base);
        let out = tmp.path().join(format!("out-{archive}.fcproj"));
        assert_eq!(checkout(&folder, &out).unwrap(), saved);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(out).unwrap()).unwrap(), doc);
        // the revision it replaced can be read too
        rescue(&folder, &base, 73, &tmp.path().join(format!("rescued-{archive}.fcproj"))).unwrap();
    }
}

#[test]
fn an_empty_record_of_the_live_revision_is_not_taken_for_an_interrupted_save() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.fcproj");
    let folder = tmp.path().join("folder");
    write_doc(&src, &current());
    pack(&src, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &tmp.path().join("base.fcproj")).unwrap();
    let root = fs::read(folder.join(ROOT)).unwrap();
    let manifest: Value = serde_json::from_slice(&root).unwrap();
    let record = folder.join(manifest["envelope"].as_str().unwrap());
    fs::write(&record, b"").unwrap();
    assert!(save(&folder, &base, &src).unwrap_err().to_string().contains("SHA-256 mismatch"));
    assert_eq!(fs::read(&record).unwrap(), b"");
    assert_eq!(fs::read(folder.join(ROOT)).unwrap(), root);
}

#[test]
fn records_in_memory_save_one_revision_after_another() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.fcproj");
    let folder = tmp.path().join("folder");
    let edit = tmp.path().join("edit.fcproj");
    let mut doc = current();
    write_doc(&src, &doc);
    pack(&src, &folder, atomic_write_new).unwrap();
    let mut revision = checkout(&folder, &edit).unwrap();
    // Each save replaces the live manifest, which a create-new write would refuse.
    for (n, name) in ["First cut", "Second cut"].into_iter().enumerate() {
        doc["project"]["items"]["21"]["name"] = json!(name);
        write_doc(&edit, &doc);
        let records = || records_from(&edit, &folder).unwrap();
        let next = save_records(&folder, &revision, records()).unwrap();
        assert_ne!(next, revision);
        assert!(save_records(&folder, &revision, records()).unwrap_err().to_string().contains("stale"));
        assert_eq!(save_records(&folder, &next, records()).unwrap(), next, "nothing changed");
        let saved = tmp.path().join(format!("saved{n}.fcproj"));
        assert_eq!(checkout(&folder, &saved).unwrap(), next);
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(saved).unwrap()).unwrap(), doc);
        revision = next;
    }
}

#[test]
fn too_many_records_in_memory_are_refused_before_anything_is_written() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.fcproj");
    let folder = tmp.path().join("folder");
    write_doc(&src, &current());
    pack(&src, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &tmp.path().join("edit.fcproj")).unwrap();
    let names = || {
        let mut names: Vec<_> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = names();
    // bins and items each within the limit of 100,000, and over it together
    let records = || {
        let mut records = records_from(&src, &folder).unwrap();
        for id in 0..50_001 {
            records.bins.insert(1_000_000 + id, json!({"id": 1_000_000 + id}));
            records.items.insert(2_000_000 + id, json!({"id": 2_000_000 + id}));
        }
        records
    };
    let refused = save_with(&folder, &base, records(), |path, _| panic!("wrote {}", path.display()));
    assert!(refused.unwrap_err().to_string().contains("too many project records"));
    assert!(save_records(&folder, &base, records()).unwrap_err().to_string().contains("too many project records"));
    assert_eq!(names(), before);
}

#[test]
fn moving_a_sequence_survives_writer_death_at_each_publication_boundary() {
    // The subprocess exits without running any Rust destructors, including the writer guard.
    const CHILD: &str = "FILMCRAFT_FOLDER_MOVE_EXIT_TEST";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = Path::new(&dir);
        let base = fs::read_to_string(dir.join("base")).unwrap();
        let stop: usize = fs::read_to_string(dir.join("stop")).unwrap().parse().unwrap();
        let folder = dir.join("folder");
        let records = records_from(&dir.join("moved"), &folder).unwrap();
        let mut count = 0;
        save_with(&folder, &base, records, |path, bytes| {
            if count == stop {
                std::process::exit(85)
            }
            publish(path, bytes)?;
            count += 1;
            if path.ends_with(ROOT) {
                std::process::exit(86)
            }
            Ok(())
        })
        .unwrap();
        panic!("child missed commit");
    }
    for stop in 0..=4 {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let folder = dir.join("folder");
        let old = current();
        write_doc(&dir.join("input"), &old);
        pack(&dir.join("input"), &folder, atomic_write_new).unwrap();
        let base = checkout(&folder, &dir.join("initial")).unwrap();
        fs::write(dir.join("base"), &base).unwrap();
        fs::write(dir.join("stop"), stop.to_string()).unwrap();
        let mut moved = old.clone();
        let bin = &mut moved["project"]["root"]["children"][0]["Bin"];
        let list = bin["children"].as_array_mut().unwrap();
        let nested = list.iter_mut().find_map(|v| v.get_mut("Bin")).unwrap();
        let item = nested["children"].as_array_mut().unwrap().pop().unwrap();
        list.push(item);
        write_doc(&dir.join("moved"), &moved);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "project_folder::moving_a_sequence_survives_writer_death_at_each_publication_boundary"])
            .env(CHILD, dir)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(if stop < 4 { 85 } else { 86 }));
        let reopened = dir.join("reopened");
        unpack(&folder, &reopened).unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(reopened).unwrap()).unwrap();
        assert_eq!(&doc, if stop < 4 { &old } else { &moved });
        if stop < 4 {
            let next = save(&folder, &base, &dir.join("moved")).unwrap();
            let retried = dir.join("retried");
            assert_eq!(checkout(&folder, &retried).unwrap(), next);
            assert_eq!(serde_json::from_slice::<Value>(&fs::read(retried).unwrap()).unwrap(), moved);
        }
    }
}

/// `kind` with its own ids renumbered from 1, so two copies of one cut compare equal.
fn canonical(mut kind: ItemKind) -> ItemKind {
    let mut next = 0;
    kind.reassign_ids(&mut || {
        next += 1;
        next
    });
    kind
}

/// The ids a sequence owns: tracks, clips, captions, transitions and markers.
fn owned_ids(q: &Sequence) -> BTreeSet<u64> {
    let mut ids: BTreeSet<u64> = q.markers.iter().map(|m| m.id.0).collect();
    for track in q.all_tracks().chain(&q.submix_tracks) {
        ids.insert(track.id.0);
        ids.extend(track.items.iter().flat_map(|clip| std::iter::once(clip.id.0).chain(clip.markers.iter().map(|m| m.id.0))));
        ids.extend(track.transitions.iter().map(|t| t.id.0));
    }
    for track in &q.caption_tracks {
        ids.insert(track.id.0);
        ids.extend(track.captions.iter().map(|c| c.id.0));
    }
    ids
}

#[test]
fn historical_cut_restores_as_a_new_sequence_and_keeps_todays_edits() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join("project");
    let input = tmp.path().join("input");
    let mut past = current();
    let mut other_reel = past["project"]["items"]["21"].clone();
    other_reel["id"] = json!(75);
    other_reel["created"] = json!(75);
    other_reel["name"] = json!("Reel 4");
    past["project"]["items"]["75"] = other_reel;
    past["project"]["root"]["children"].as_array_mut().unwrap().push(json!({"Item": 75}));
    write_doc(&input, &past);
    pack(&input, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &tmp.path().join("base")).unwrap();
    let mut edited = past.clone();
    edited["project"]["items"]["73"]["name"] = json!("Revised cut");
    let clip = &mut edited["project"]["items"]["73"]["kind"]["Sequence"]["video_tracks"][0]["items"][0];
    clip["duration"] = json!(clip["duration"].as_i64().unwrap() / 2);
    edited["project"]["items"]["75"]["name"] = json!("Reel 4 with today's sound edits");
    let other_clip = &mut edited["project"]["items"]["75"]["kind"]["Sequence"]["audio_tracks"][0]["items"][0];
    other_clip["duration"] = json!(other_clip["duration"].as_i64().unwrap() / 3);
    write_doc(&input, &edited);
    let current_revision = save(&folder, &base, &input).unwrap();
    let (id, restored) = restore_copy(&folder, &current_revision, &base, 73).unwrap();
    assert!(edited["project"]["items"].get(id.to_string()).is_none());
    let mut revisions = Vec::new();
    history(&folder, |n, hash| {
        revisions.push((n, hash.to_owned()));
        Ok(())
    })
    .unwrap();
    assert_eq!(revisions, [(2, restored.clone()), (1, current_revision.clone()), (0, base.clone())]);
    let out = tmp.path().join("result");
    unpack(&folder, &out).unwrap();
    let result_bytes = fs::read(out).unwrap();
    let reopened = filmcraft_format::decode(&result_bytes).unwrap();
    assert_eq!(reopened.schema_version, SCHEMA_VERSION);
    assert!(reopened.project.sequence(ItemId(id)).is_some());
    let result: Value = serde_json::from_slice(&result_bytes).unwrap();
    // The copy is the historical cut under its own ids: commands find clips by id, so an id it
    // shared with another sequence would let an edit meant for one cut act on the other.
    let copy = reopened.project.item(ItemId(id)).unwrap();
    let historical: ProjectItem = serde_json::from_value(past["project"]["items"]["73"].clone()).unwrap();
    assert_eq!(canonical(copy.kind.clone()), canonical(historical.kind));
    let copy_ids = owned_ids(copy.as_sequence().unwrap());
    assert!(!copy_ids.is_empty());
    for other in reopened.project.sequences().filter(|item| item.id.0 != id) {
        assert!(copy_ids.is_disjoint(&owned_ids(other.as_sequence().unwrap())), "shares ids with {}", other.name);
    }
    assert!(result["project"]["next_id"].as_u64().unwrap() > reopened.project.max_id());
    // Everything else is today's project.
    let mut expected = edited;
    expected["project"]["items"][id.to_string()] = result["project"]["items"][id.to_string()].clone();
    let nested = expected["project"]["root"]["children"][0]["Bin"]["children"].as_array_mut().unwrap().iter_mut().find_map(|v| v.get_mut("Bin")).unwrap();
    nested["children"].as_array_mut().unwrap().push(json!({"Item":id}));
    expected["project"]["next_id"] = result["project"]["next_id"].clone();
    assert_eq!(result, expected);
    assert!(restore_copy(&folder, &current_revision, &base, 73).unwrap_err().to_string().contains("stale"));
    assert!(restore_copy(&folder, &restored, &base, 5).is_err());
    fs::write(folder.join(&base), b"damaged").unwrap();
    assert!(restore_copy(&folder, &restored, &base, 73).unwrap_err().to_string().contains("damaged archived manifest"));
    assert_eq!(checkout(&folder, &tmp.path().join("after")).unwrap(), restored);
}

#[test]
fn rescue_recovers_nested_sources_despite_unrelated_damage_but_refuses_missing_required_items() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join("project");
    let input = tmp.path().join("input");
    let mut doc = current();
    doc["project"]["items"]["5"]["kind"]["Media"]["interpret"]["raw"] = json!({"exposure": -0.75});
    write_doc(&input, &doc);
    pack(&input, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &tmp.path().join("base")).unwrap();
    let mut edited = doc.clone();
    edited["project"]["items"]["5"]["kind"]["Media"]["interpret"]["raw"]["exposure"] = json!(1.0);
    write_doc(&input, &edited);
    let next = save(&folder, &base, &input).unwrap();
    let live_root = fs::read(folder.join(ROOT)).unwrap();
    assert!(restore_copy(&folder, &next, &base, 73).unwrap_err().to_string().contains("dependency item 5"));
    assert_eq!(fs::read(folder.join(ROOT)).unwrap(), live_root);
    let manifest: Value = serde_json::from_slice(&fs::read(folder.join(&base)).unwrap()).unwrap();
    let path_for = |group: &str, id: u64| folder.join(manifest[group].as_array().unwrap().iter().find(|row| row[0] == id).unwrap()[1].as_str().unwrap());
    fs::remove_file(path_for("items", 74)).unwrap();
    fs::remove_file(path_for("bins", 88)).unwrap();
    assert!(unpack(&folder, &tmp.path().join("all")).is_err());
    let out = tmp.path().join("rescue.fcproj");
    rescue(&folder, &base, 73, &out).unwrap();
    let bytes = fs::read(&out).unwrap();
    let loaded = filmcraft_format::decode(&bytes).unwrap();
    assert_eq!(loaded.schema_version, SCHEMA_VERSION);
    assert_eq!(loaded.project.items.keys().map(|id| id.0).collect::<Vec<_>>(), [5, 21, 73]);
    assert_eq!(loaded.view.unwrap().active_sequence, Some(filmcraft_project::ItemId(73)));
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    for id in ["5", "21", "73"] {
        assert_eq!(saved["project"]["items"][id], doc["project"]["items"][id]);
    }
    assert_eq!(fs::read(folder.join(ROOT)).unwrap(), live_root);
    assert!(rescue(&folder, &base, 73, &out).is_err());
    fs::write(path_for("items", 5), b"damaged").unwrap();
    let refused = tmp.path().join("refused");
    assert!(rescue(&folder, &base, 73, &refused).unwrap_err().to_string().contains("item 5"));
    assert!(!refused.exists());
    assert_eq!(fs::read(out).unwrap(), bytes);
}

#[test]
fn a_deleted_sequence_recovers_into_the_root_and_corrupt_history_cannot_be_used() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join("project");
    let input = tmp.path().join("input");
    let mut doc = current();
    write_doc(&input, &doc);
    pack(&input, &folder, atomic_write_new).unwrap();
    let base = checkout(&folder, &tmp.path().join("base")).unwrap();
    doc["project"]["items"].as_object_mut().unwrap().remove("73");
    let bins = doc["project"]["root"]["children"][0]["Bin"]["children"].as_array_mut().unwrap();
    bins.retain(|entry| entry.get("Bin").is_none());
    write_doc(&input, &doc);
    let deleted = save(&folder, &base, &input).unwrap();
    let (id, next) = restore_copy(&folder, &deleted, &base, 73).unwrap();
    let result = tmp.path().join("result");
    unpack(&folder, &result).unwrap();
    let out: Value = serde_json::from_slice(&fs::read(result).unwrap()).unwrap();
    assert!(out["project"]["items"].get("73").is_none());
    assert_eq!(out["project"]["root"]["children"].as_array().unwrap().last(), Some(&json!({"Item":id})));
    let archived = folder.join(&base);
    let root = fs::read(folder.join(ROOT)).unwrap();
    fs::write(&archived, &root).unwrap();
    let error = restore_copy(&folder, &next, &base, 73).unwrap_err();
    assert!(error.to_string().contains("damaged archived manifest"));
    assert_eq!(fs::read(folder.join(ROOT)).unwrap(), root);
}

#[test]
fn a_legacy_project_saved_by_the_editor_restores_against_its_unchanged_sources() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join("project");
    let legacy = tmp.path().join("legacy.fcproj");
    fs::write(&legacy, fixture("v1-edit.fcproj")).unwrap();
    pack(&legacy, &folder, atomic_write_new).unwrap();
    let checked_out = tmp.path().join("base.fcproj");
    let base = checkout(&folder, &checked_out).unwrap();
    let packed: Value = serde_json::from_slice(&fs::read(&checked_out).unwrap()).unwrap();
    // Save from the editor: read and write the project as the app does, changing only the cut.
    let mut project = filmcraft_format::decode(&fs::read(&checked_out).unwrap()).unwrap().project;
    project.item_mut(ItemId(21)).unwrap().name = "Today's cut".into();
    let saved = tmp.path().join("saved.fcproj");
    fs::write(&saved, filmcraft_format::encode(&project, false)).unwrap();
    let today = save(&folder, &base, &saved).unwrap();
    let written: Value = serde_json::from_slice(&fs::read(&saved).unwrap()).unwrap();
    assert_ne!(written["project"]["items"]["5"], packed["project"]["items"]["5"], "the editor rewrote the untouched media record");
    let (id, _) = restore_copy(&folder, &today, &base, 21).unwrap();
    let out = tmp.path().join("result");
    unpack(&folder, &out).unwrap();
    let reopened = filmcraft_format::decode(&fs::read(out).unwrap()).unwrap().project;
    assert!(reopened.sequence(ItemId(id)).is_some());
    assert_eq!(reopened.item(ItemId(21)).unwrap().name, "Today's cut");
}
