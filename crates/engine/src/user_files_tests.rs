//! Files of the user that this build cannot read whole: what is readable is used, and no save
//! replaces the file before a copy of it is kept.

use std::path::Path;

use serde_json::{Value, json};

use crate::Session;
use crate::autosave::{AutosaveConfig, Preferences};
use crate::presets::PresetLibrary;

fn start(dir: &Path) -> Session {
    let mut s = Session::default();
    s.start_autosave(AutosaveConfig::new(dir)).unwrap();
    s
}

/// The files beside `name` that keep a copy of it, each with its bytes.
fn copies(dir: &Path, name: &str) -> Vec<Vec<u8>> {
    let prefix = format!("{name}.unreadable");
    let files = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap());
    files.filter(|f| f.file_name().to_string_lossy().starts_with(&prefix)).map(|f| std::fs::read(f.path()).unwrap()).collect()
}

fn write(dir: &Path, name: &str, v: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec_pretty(v).unwrap();
    std::fs::write(dir.join(name), &bytes).unwrap();
    bytes
}

fn saved_export_presets(dir: &Path) -> Value {
    let mut s = Session::default();
    s.export_presets.set_dir(dir);
    s.execute("export.presets.save", json!({"name": "Mine", "from": "YouTube 1080p Full HD"})).unwrap();
    s.execute("export.presets.save", json!({"name": "Theirs", "from": "YouTube 1080p Full HD"})).unwrap();
    s.execute("export.presets.favorite", json!({"name": "Mine", "favorite": true})).unwrap();
    serde_json::from_slice(&std::fs::read(dir.join("export-presets.json")).unwrap()).unwrap()
}

#[test]
fn an_unreadable_export_preset_neither_hides_nor_wipes_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut file = saved_export_presets(dir);
    file["presets"][1]["settings"]["format"] = json!("a-format-of-a-newer-build");
    let before = write(dir, "export-presets.json", &file);

    let mut s = start(dir);
    assert!(s.export_presets.find("Mine").is_some(), "the readable preset is there");
    assert!(s.export_presets.is_favorite("Mine"));
    s.execute("export.presets.save", json!({"name": "New", "from": "Mine"})).unwrap();
    assert_eq!(copies(dir, "export-presets.json"), [before], "the file as it was is kept");
    s.shutdown();

    let mut again = Session::default();
    again.export_presets.set_dir(dir);
    assert!(again.export_presets.find("Mine").is_some() && again.export_presets.find("New").is_some());
}

#[test]
fn an_export_preset_file_of_a_newer_version_is_kept_before_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut file = saved_export_presets(dir);
    file["version"] = json!(2);
    let before = write(dir, "export-presets.json", &file);
    let mut s = Session::default();
    s.export_presets.set_dir(dir);
    s.execute("export.presets.save", json!({"name": "New", "from": "YouTube 1080p Full HD"})).unwrap();
    assert_eq!(copies(dir, "export-presets.json"), [before]);
}

#[test]
fn an_unreadable_effect_preset_does_not_hide_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let preset = |name: &str, effect: &str| {
        let mut p = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
        p["name"] = json!(name);
        p["effects"][0]["effect"] = json!(effect);
        p
    };
    let known = crate::presets::builtin_presets()[0].effects[0].effect.clone();
    let presets = [preset("Mine", &known), preset("Newer", "an_effect_of_a_newer_build")];
    let before = write(dir, "effect-presets.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": presets}));

    let mut library = PresetLibrary::default();
    library.set_dir(dir);
    assert_eq!(library.user.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Mine"]);
    assert_eq!(copies(dir, "effect-presets.json"), [before]);
}

/// Windows that start together find the same file: one makes the copy, and none refuses to save after that.
#[test]
fn windows_that_start_together_make_one_copy() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("preferences.json");
    let together = std::sync::Barrier::new(8);
    let made: Vec<_> = std::thread::scope(|scope| {
        let start = || {
            together.wait();
            crate::user_files::set_aside(&file, b"{not json", "damaged")
        };
        let windows: Vec<_> = (0..8).map(|_| scope.spawn(start)).collect();
        windows.into_iter().map(|w| w.join().unwrap()).collect()
    });
    assert!(made.iter().flatten().all(|unread| unread.guard().is_ok()), "{made:?}");
    assert_eq!(copies(dir.path(), "preferences.json"), [b"{not json".to_vec()]);
}

#[test]
fn an_effect_preset_index_of_a_newer_version_is_kept_before_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let index = json!({"format": "filmcraft.effect-preset-library", "version": 2, "files": {}});
    let before = write(dir, "effect-preset-library.json", &index);
    std::fs::create_dir(dir.join("Effect Presets")).unwrap();
    let preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
    write(&dir.join("Effect Presets"), "shared.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]}));

    PresetLibrary::default().set_dir(dir);
    assert_ne!(std::fs::read(dir.join("effect-preset-library.json")).unwrap(), before, "premise: the scan writes the index");
    assert_eq!(copies(dir, "effect-preset-library.json"), [before]);
}

#[cfg(unix)]
#[test]
fn a_copy_is_private_even_when_the_file_is_not() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("preferences.json");
    std::fs::write(&file, b"{not json").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let copy = crate::user_files::set_aside(&file, b"{not json", "damaged").unwrap().copy.unwrap();
    assert_eq!(std::fs::metadata(copy).unwrap().permissions().mode() & 0o777, 0o600);
}

/// A damaged file of which no copy can be made (every name for one is taken) is not saved over, and the save says so.
#[test]
fn a_file_that_cannot_be_copied_is_never_saved_over() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let files = ["export-presets.json", "effect-presets.json"];
    for name in files {
        std::fs::write(dir.join(name), b"{not json").unwrap();
        std::fs::write(dir.join(format!("{name}.unreadable")), b"another").unwrap();
        for n in 1..crate::user_files::MAX_COPIES {
            std::fs::write(dir.join(format!("{name}.unreadable.{n}")), b"another").unwrap();
        }
    }
    // a file left as it is is told at every start, as its changes are not saved then either
    for _ in 0..2 {
        let mut s = start(dir);
        let error = s.execute("export.presets.save", json!({"name": "New", "from": "YouTube 1080p Full HD"})).unwrap_err().to_string();
        assert!(error.contains("left as it is"), "{error}");
        let builtin = "YouTube 1080p Full HD";
        s.execute("export.presets.favorite", json!({"name": builtin})).unwrap_err();
        assert!(s.export_presets.user.is_empty() && !s.export_presets.is_favorite(builtin), "a refused change is not made");
        let pack = json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [crate::presets::builtin_presets()[0]]});
        let error = crate::presets::import_bytes(&mut s, "pack.json", &serde_json::to_vec(&pack).unwrap()).unwrap_err();
        assert!(error.contains("left as it is") && s.presets.user.is_empty(), "{error}");
        assert_eq!(s.unread_files.len(), 2, "{:?}", s.unread_files);
        s.shutdown();
    }
    for name in files {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"{not json", "{name}");
    }
}

/// Starting again without a save in between finds the same file: it has its copy, and there is nothing new to say.
#[test]
fn the_same_unreadable_file_is_copied_and_told_once() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    std::fs::write(dir.join("export-presets.json"), b"{not json").unwrap();
    for told in [1, 0] {
        let mut s = start(dir);
        assert_eq!(s.unread_files.len(), told, "{:?}", s.unread_files);
        s.shutdown();
    }
    assert_eq!(copies(dir, "export-presets.json").len(), 1);
}

/// Every value of a file reads, but it has a key this build does not save: the file is kept. The user is not told, as
/// an older build's retired settings look the same.
#[test]
fn a_file_with_a_key_this_version_does_not_save_is_kept_before_a_save() {
    let added = json!({"since": "a newer build"});
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut export = saved_export_presets(dir);
    export["presets"][1]["settings"]["addedLater"] = added.clone();
    let export = write(dir, "export-presets.json", &export);
    let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
    preset["addedLater"] = added.clone();
    let effects = write(dir, "effect-presets.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]}));
    let index = json!({"format": "filmcraft.effect-preset-library", "version": 1, "files": {}, "addedLater": added});
    let index = write(dir, "effect-preset-library.json", &index);
    let mut s = start(dir);
    s.execute("export.presets.save", json!({"name": "New", "from": "Mine"})).unwrap();
    assert!(s.unread_files.is_empty(), "{:?}", s.unread_files);
    s.shutdown();
    for (name, before) in [("export-presets.json", export), ("effect-presets.json", effects), ("effect-preset-library.json", index)] {
        assert_eq!(copies(dir, name), [before], "{name}");
    }
}

/// A byte order mark in front of a file hides neither its presets nor what a save leaves out.
#[test]
fn a_file_with_a_byte_order_mark_is_read_like_any_other() {
    let bom = |dir: &Path, name: &str, v: &Value| {
        let bytes = [b"\xef\xbb\xbf".to_vec(), serde_json::to_vec_pretty(v).unwrap()].concat();
        std::fs::write(dir.join(name), &bytes).unwrap();
        bytes
    };
    let effect = |name: &str| {
        let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
        preset["name"] = json!(name);
        preset
    };
    for (added_key, told) in [(true, 0), (false, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut export = saved_export_presets(dir);
        let mut effects = json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [effect("Mine"), effect("Theirs")]});
        if added_key {
            export["addedLater"] = json!(true);
            effects["addedLater"] = json!(true);
        } else {
            export["presets"][1]["settings"]["format"] = json!("a-format-of-a-newer-build");
            effects["presets"][1]["effects"][0]["effect"] = json!("an_effect_of_a_newer_build");
        }
        let (export, effects) = (bom(dir, "export-presets.json", &export), bom(dir, "effect-presets.json", &effects));
        let mut s = start(dir);
        assert!(s.export_presets.find("Mine").is_some() && s.presets.user.iter().any(|p| p.name == "Mine"), "added key: {added_key}");
        assert_eq!(s.unread_files.len(), told, "{:?}", s.unread_files);
        s.shutdown();
        assert_eq!(copies(dir, "export-presets.json"), [export]);
        assert_eq!(copies(dir, "effect-presets.json"), [effects]);
    }
}

/// The user file holds a Premiere preset: it reads, and a save would turn it into JSON, so it is kept.
#[test]
fn a_user_file_that_is_no_json_is_never_whole() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let xml = crate::presets_tests::SAMPLE_PRFPSET_XML.as_bytes();
    std::fs::write(dir.join("effect-presets.json"), xml).unwrap();
    let mut library = PresetLibrary::default();
    library.set_dir(dir);
    assert!(!library.user.is_empty());
    assert_eq!(copies(dir, "effect-presets.json"), [xml]);
}

/// While the index of the preset folder is left as it is, no start imports the folder again under new names.
#[test]
fn a_preset_folder_whose_index_is_left_alone_is_not_imported_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    std::fs::create_dir(dir.join("Effect Presets")).unwrap();
    let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
    preset["name"] = json!("Shared");
    write(&dir.join("Effect Presets"), "shared.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]}));
    PresetLibrary::default().set_dir(dir);
    std::fs::write(dir.join("effect-preset-library.json"), b"{not json").unwrap();
    std::fs::write(dir.join("effect-preset-library.json.unreadable"), b"another").unwrap();
    for n in 1..crate::user_files::MAX_COPIES {
        std::fs::write(dir.join(format!("effect-preset-library.json.unreadable.{n}")), b"another").unwrap();
    }
    for _ in 0..2 {
        let mut library = PresetLibrary::default();
        library.set_dir(dir);
        assert_eq!(library.user.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Shared"]);
        assert!(library.rescan().errors.iter().any(|e| e.contains("left as it is")));
    }

    // an import still brings its presets: not by way of the folder, which is not scanned
    let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
    preset["name"] = json!("Picked");
    let picked = tempfile::tempdir().unwrap();
    write(picked.path(), "picked.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]}));
    let mut s = start(dir);
    let result = s.execute("presets.import", json!({"path": picked.path().join("picked.json").to_string_lossy()})).unwrap();
    assert_eq!(result["imported"], json!(["Picked"]));
    assert!(s.presets.user.iter().any(|p| p.name == "Picked") && !dir.join("Effect Presets").join("picked.json").exists());

    // one with a name that is there replaces nothing: the preset may be the folder's
    let mut presets = vec![serde_json::to_value(&crate::presets::builtin_presets()[1]).unwrap(); 2];
    (presets[0]["name"], presets[1]["name"]) = (json!("Another"), json!("Shared"));
    write(picked.path(), "picked.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": presets}));
    let before = s.presets.user.clone();
    let error = s.execute("presets.import", json!({"path": picked.path().join("picked.json").to_string_lossy()})).unwrap_err().to_string();
    assert!(error.contains("`Shared`"), "{error}");
    assert!(s.presets.user == before, "nothing is imported or replaced");
    s.shutdown();
}

/// A preset file leaves the folder, and one of the two files that say so cannot be written at that scan. The name is free
/// for a preset of the user's, which the next start must not take for the folder's.
#[test]
fn a_scan_that_could_not_be_saved_is_saved_before_the_next_change() {
    for blocked in ["effect-presets.json", "effect-preset-library.json"] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let preset = |name: &str| {
            let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
            preset["name"] = json!(name);
            json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]})
        };
        std::fs::create_dir(dir.join("Effect Presets")).unwrap();
        write(&dir.join("Effect Presets"), "shared.json", &preset("X"));
        write(dir, "own.presets", &preset("X"));
        let own = json!({"path": dir.join("own.presets").to_string_lossy()});
        let mut s = start(dir);
        assert!(s.presets.is_library_preset("X"), "premise");

        // a folder in its place: the file cannot be replaced
        let (file, away) = (dir.join(blocked), dir.join("away.json"));
        std::fs::rename(&file, &away).unwrap();
        std::fs::create_dir(&file).unwrap();
        std::fs::remove_file(dir.join("Effect Presets").join("shared.json")).unwrap();
        assert!(!s.presets.rescan().errors.is_empty(), "premise: {blocked} is not written");
        assert!(s.execute("presets.import", own.clone()).is_err(), "{blocked}: a change is refused meanwhile");
        assert!(s.presets.user.is_empty(), "{blocked}: and not made");
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&away, &file).unwrap();

        s.execute("presets.import", own).unwrap();
        s.shutdown();
        let s = start(dir);
        assert_eq!(s.presets.user.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["X"], "{blocked}");
        assert!(!s.presets.is_library_preset("X"), "{blocked}");
    }
}

/// While the user's effect presets are left as they are, the names a scan gives the folder's are no names in that file:
/// kept in the index, they would make the user's own preset the folder's, which goes with its file.
#[test]
fn a_scan_beside_unreadable_effect_presets_does_not_claim_the_users_own() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let preset = |description: &str| {
        let mut preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
        (preset["name"], preset["description"]) = (json!("X"), json!(description));
        json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]})
    };
    std::fs::create_dir(dir.join("Effect Presets")).unwrap();
    write(&dir.join("Effect Presets"), "shared.json", &preset("the folder's"));
    write(dir, "effect-presets.json", &preset("my own"));
    PresetLibrary::default().set_dir(dir);

    // for one start and one scan the file cannot be read
    let (file, away) = (dir.join("effect-presets.json"), dir.join("away.json"));
    std::fs::rename(&file, &away).unwrap();
    std::fs::create_dir(&file).unwrap();
    let mut library = PresetLibrary::default();
    library.set_dir(dir);
    assert!(library.unread.as_ref().is_some_and(|unread| unread.guard().is_err()), "premise: it is left as it is");
    library.rescan();
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&away, &file).unwrap();

    let mut library = PresetLibrary::default();
    library.set_dir(dir);
    std::fs::remove_file(dir.join("Effect Presets").join("shared.json")).unwrap();
    library.rescan();
    assert_eq!(library.user.iter().map(|p| p.description.as_str()).collect::<Vec<_>>(), ["my own"]);
}

/// Two builds that take turns make a copy each time. Once there are too many, the older one still saves.
#[test]
fn an_added_key_never_ends_the_saves() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut file = saved_export_presets(dir);
    file["addedLater"] = json!(true);
    write(dir, "export-presets.json", &file);
    std::fs::write(dir.join("export-presets.json.unreadable"), b"another").unwrap();
    for n in 1..crate::user_files::MAX_COPIES {
        std::fs::write(dir.join(format!("export-presets.json.unreadable.{n}")), b"another").unwrap();
    }
    let mut s = start(dir);
    s.execute("export.presets.save", json!({"name": "New", "from": "Mine"})).unwrap();
    assert!(s.unread_files.is_empty(), "{:?}", s.unread_files);
    s.shutdown();

    // a free name is used, whichever it is
    let before = write(dir, "export-presets.json", &file);
    std::fs::remove_file(dir.join("export-presets.json.unreadable.7")).unwrap();
    start(dir).shutdown();
    assert_eq!(std::fs::read(dir.join("export-presets.json.unreadable.7")).unwrap(), before);
}

/// The files this version writes hold nothing it would leave out: no start makes a copy of them.
#[test]
fn a_file_of_this_version_is_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    saved_export_presets(dir);
    std::fs::create_dir(dir.join("Effect Presets")).unwrap();
    let preset = serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap();
    write(&dir.join("Effect Presets"), "shared.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 1, "presets": [preset]}));
    start(dir).shutdown();
    start(dir).shutdown();
    for name in ["export-presets.json", "effect-presets.json", "effect-preset-library.json"] {
        assert!(dir.join(name).exists() && copies(dir, name).is_empty(), "{name}");
    }
}

/// A file of version 0, which the full reader takes too, is read preset by preset like one of version 1.
#[test]
fn an_unreadable_preset_of_a_version_0_file_does_not_hide_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut export = saved_export_presets(dir);
    export["version"] = json!(0);
    export["presets"][1]["settings"]["format"] = json!("a-format-of-a-newer-build");
    write(dir, "export-presets.json", &export);
    let mut presets = vec![serde_json::to_value(&crate::presets::builtin_presets()[0]).unwrap(); 2];
    presets[0]["name"] = json!("Mine");
    presets[1]["effects"][0]["effect"] = json!("an_effect_of_a_newer_build");
    write(dir, "effect-presets.json", &json!({"format": crate::presets::FILE_FORMAT, "version": 0, "presets": presets}));
    let mut s = start(dir);
    assert!(s.export_presets.find("Mine").is_some());
    assert_eq!(s.presets.user.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Mine"]);
    s.shutdown();
}

/// A copy that is there already, made by an older version with the file's own mode, becomes private too.
#[cfg(unix)]
#[test]
fn an_earlier_copy_is_made_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("effect-presets.json");
    let copy = dir.path().join("effect-presets.json.unreadable");
    for path in [&file, &copy] {
        std::fs::write(path, b"{not json").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert_eq!(crate::user_files::set_aside(&file, b"{not json", "damaged"), None);
    assert_eq!(std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(copies(dir.path(), "effect-presets.json").len(), 1);
}

/// A link that leads to the file itself, or nowhere, is no copy of it.
#[cfg(unix)]
#[test]
fn a_link_is_no_copy() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("export-presets.json");
    std::fs::write(&file, b"{not json").unwrap();
    std::os::unix::fs::symlink(&file, dir.path().join("export-presets.json.unreadable")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join("export-presets.json.unreadable.1")).unwrap();
    let copy = crate::user_files::set_aside(&file, b"{not json", "damaged").unwrap().copy;
    assert_eq!(copy, Some(dir.path().join("export-presets.json.unreadable.2")));
}

/// The user's file is a link to the file that has a copy's name: a save replaces that one, so it is no copy.
#[cfg(unix)]
#[test]
fn the_file_a_save_replaces_is_no_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (file, target) = (dir.path().join("preferences.json"), dir.path().join("preferences.json.unreadable"));
    std::fs::write(&target, b"{not json").unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let copy = crate::user_files::set_aside(&file, b"{not json", "damaged").unwrap().copy;
    assert_eq!(copy, Some(dir.path().join("preferences.json.unreadable.1")));
}

/// Labels are mended after the file is read: one of a newer build, or a colour this one cannot use, is kept all the same.
#[test]
fn a_label_this_version_does_not_have_is_kept_before_a_save() {
    for (label, told) in [(json!({"newlabel": {"name": "New", "color": "#112233"}}), 0), (json!({"violet": {"name": "Violet", "color": "teal"}}), 1)] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut file = Preferences::default().to_value();
        file["labels"]["colors"].as_object_mut().unwrap().extend(label.as_object().unwrap().clone());
        let before = write(dir, "preferences.json", &file);
        let mut s = start(dir);
        assert_eq!(s.unread_files.len(), told, "{label}: {:?}", s.unread_files);
        s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8})).unwrap();
        s.shutdown();
        assert_eq!(copies(dir, "preferences.json"), [before], "{label}");
    }
}

#[test]
fn an_unreadable_preference_neither_resets_nor_wipes_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut prefs = Preferences::default();
    prefs.auto_save.max_versions = 7;
    prefs.general.recent_projects = vec!["/work/cut.fcproj".into()];
    let mut file = prefs.to_value();
    file["voiceOver"]["name"] = json!({"a newer build's": "name"});
    file["general"]["recentProjects"].as_array_mut().unwrap().push(json!({"path": "/work/new.fcproj"}));
    let before = write(dir, "preferences.json", &file);

    let mut s = start(dir);
    assert_eq!(s.prefs.auto_save.max_versions, 7);
    assert_eq!(s.prefs.general.recent_projects, ["/work/cut.fcproj"]);
    s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8})).unwrap();
    assert_eq!(copies(dir, "preferences.json"), [before], "the file as it was is kept");
    assert_eq!(Preferences::load(&dir.join("preferences.json")).general.recent_projects, ["/work/cut.fcproj"]);
    s.shutdown();
}

#[test]
fn a_damaged_preferences_file_is_kept_before_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    std::fs::write(dir.join("preferences.json"), b"{\"autoSave\": {\"maxVer").unwrap();
    let mut s = start(dir);
    s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8})).unwrap();
    assert_eq!(copies(dir, "preferences.json"), [b"{\"autoSave\": {\"maxVer".to_vec()]);
    s.shutdown();
}

/// A choice, a number and a favourite theme of a newer build: the known favourites stay, and the file is kept.
#[test]
fn a_preference_value_of_a_newer_version_is_kept_before_a_save() {
    let path = Path::new("preferences.json");
    let mut prefs = Preferences::default();
    prefs.appearance.favorite_themes = vec!["dark".into(), "light".into()];
    let whole = tempfile::tempdir().unwrap();
    write(whole.path(), "preferences.json", &prefs.to_value());
    assert_eq!(Preferences::load_keeping(&whole.path().join(path)).1, None, "a file of this version is whole");

    for (key, value) in [
        ("/general/atStartup", json!("a choice of a newer build")),
        ("/trim/largeTrimOffset", json!("five")),
        ("/appearance/favoriteThemes", json!(["dark", "a theme of a newer build", "light"])),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut file = prefs.to_value();
        *file.pointer_mut(key).unwrap() = value;
        let before = write(dir, "preferences.json", &file);
        let mut s = start(dir);
        assert_eq!(s.prefs.appearance.favorite_themes, ["dark", "light"], "{key}");
        s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8})).unwrap();
        assert_eq!(copies(dir, "preferences.json"), [before], "{key}");
        s.shutdown();
    }
}

/// Every preference reads, but the file has a key this build does not save: it is kept. The user is told only of
/// a newer version, as an older one's retired settings look the same.
#[test]
fn preferences_with_a_key_this_version_does_not_save_are_kept_before_a_save() {
    let added = json!({"since": "a newer build"});
    let mut newer = Preferences::default().to_value();
    newer["version"] = json!(99);
    let mut prefs = Preferences::default().to_value();
    prefs["general"]["addedLater"] = added.clone();
    let mut newer_added = newer.clone();
    newer_added["addedLater"] = added.clone();
    for (file, told) in [(&newer, 1), (&newer_added, 1), (&prefs, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let before = write(dir, "preferences.json", file);
        let mut s = start(dir);
        assert_eq!(s.unread_files.len(), told, "{:?}", s.unread_files);
        s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8})).unwrap();
        s.shutdown();
        assert_eq!(copies(dir, "preferences.json"), [before]);
    }
}

/// The preferences this version writes are whole, and ones that cannot be copied are never saved over.
#[test]
fn preferences_are_copied_only_when_needed_and_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let set = |s: &mut Session| s.execute("prefs.set", json!({"key": "autoSave.maxVersions", "value": 8}));
    let mut s = start(dir);
    set(&mut s).unwrap();
    s.shutdown();
    start(dir).shutdown();
    assert!(copies(dir, "preferences.json").is_empty());

    std::fs::write(dir.join("preferences.json"), b"{not json").unwrap();
    std::fs::write(dir.join("preferences.json.unreadable"), b"another").unwrap();
    for n in 1..crate::user_files::MAX_COPIES {
        std::fs::write(dir.join(format!("preferences.json.unreadable.{n}")), b"another").unwrap();
    }
    let mut s = start(dir);
    let error = set(&mut s).unwrap_err().to_string();
    assert!(error.contains("left as it is"), "{error}");
    assert_eq!(s.prefs.auto_save.max_versions, 8, "the change holds for the session");
    s.shutdown();
    assert_eq!(std::fs::read(dir.join("preferences.json")).unwrap(), b"{not json");
}

/// Preferences with a byte order mark read like any others, also for a reader that does not save them.
#[test]
fn preferences_with_a_byte_order_mark_are_read_like_any_other() {
    let mut prefs = Preferences::default();
    prefs.auto_save.max_versions = 7;
    let mut added = prefs.to_value();
    added["addedLater"] = json!(true);
    let mut unusable = prefs.to_value();
    unusable["trim"]["largeTrimOffset"] = json!("five");
    for (file, kept, told) in [(prefs.to_value(), false, 0), (added, true, 0), (unusable, true, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let path = dir.join("preferences.json");
        let bytes = [b"\xef\xbb\xbf".to_vec(), serde_json::to_vec(&file).unwrap()].concat();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(Preferences::load(&path).auto_save.max_versions, 7);
        let mut s = start(dir);
        assert_eq!((s.prefs.auto_save.max_versions, s.unread_files.len()), (7, told), "{:?}", s.unread_files);
        s.shutdown();
        assert_eq!(copies(dir, "preferences.json"), if kept { vec![bytes] } else { vec![] });
    }
}

/// Whatever a user can set, the file this version writes of it is whole: no start copies it, tells of it or changes it.
#[test]
fn no_setting_makes_the_preferences_file_less_than_whole() {
    use crate::settings::{Kind, fields};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preferences.json");
    let mut s = Session { prefs_path: Some(path.clone()), ..Session::default() };
    let mut set = 0;
    for (_, field) in fields() {
        let values: Vec<Value> = match field.kind {
            Kind::Choice(options) => options.iter().map(|option| json!(option.0)).collect(),
            Kind::Int { min, max, .. } => vec![json!(min), json!(max)],
            Kind::Float { min, max, .. } => vec![json!(min), json!(min + (max - min) / 3.0), json!(max)],
            Kind::Duration { .. } => vec![json!(0.7), json!(12)],
            Kind::Color => vec![json!("#2f6bdf")],
            _ => vec![json!(true), json!(false)],
        };
        for value in values {
            if s.execute("prefs.set", json!({"key": field.key, "value": value})).is_err() {
                continue;
            }
            set += 1;
            let (read, unread) = Preferences::load_keeping(&path);
            assert_eq!(unread, None, "{} = {value}", field.key);
            assert_eq!(read.to_value(), s.prefs.to_value(), "{} = {value}", field.key);
        }
    }
    assert!(set > 100, "premise: the settings can be set ({set})");
    assert!(copies(dir.path(), "preferences.json").is_empty());
}
