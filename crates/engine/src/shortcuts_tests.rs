//! Keyboard shortcuts: defaults, presets, conflicts, panel scope, twins, files.

use super::*;
use crate::shortcuts::{CommandInfo, DroppedKey, Shortcuts};
use craft::keymap::{Active, Chord, CommandRef, Lookup, Platform, Trigger};
use serde_json::json;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-shortcuts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The frontend's commands, as the egui UI registers them (a few are enough here).
fn with_ui_commands(s: &mut Session) {
    s.shortcuts.register_external(vec![
        CommandInfo::new("playback.toggle", "Play/Stop", &[], Some("Space")),
        CommandInfo::new("playback.forward", "Shuttle Right", &[], Some("L")),
        CommandInfo::new("playback.slowForward", "Shuttle Slow Right", &[], None),
        CommandInfo::new("playback.playAround", "Play Around", &[], None),
        CommandInfo::new("tool.razor", "Razor Tool", &[], Some("C")),
        CommandInfo::new("app.keyboardShortcuts", "Keyboard Shortcuts…", &["Edit"], Some("Cmd+Alt+K")),
    ]);
}

/// The canonical text the shortcuts report for `keys`.
fn norm(keys: &str) -> String {
    Trigger::parse(keys).unwrap().portable()
}

/// What the keymap runs for `keys` with `panel` focused on `platform`.
fn runs(s: &Shortcuts, keys: &str, panel: Option<&str>, platform: Platform) -> Option<String> {
    let active = panel.map_or(Active::NONE, Active::panel);
    match s.keymap_for(platform).lookup(&Chord::parse(keys).unwrap(), false, &active) {
        Lookup::Run(c) => Some(c.id),
        _ => None,
    }
}

#[test]
fn resolving_a_plain_press_ignores_a_panel_double_press() {
    let keys = "Alt+Shift+Y";
    let double = format!("{keys} {keys}");
    let mut s = Session::default();
    let mut command = CommandInfo::new("playback.previewTest", "Preview", &[], Some(keys));
    command.defaults.push((double.clone(), Some("Timeline".into())));
    s.shortcuts.register_external(vec![command]);
    let bindings = s.shortcuts.for_command("playback.previewTest");
    assert!(bindings.contains(&(norm(&double), Some("Timeline".into()))), "{bindings:?}");
    let resolved = s.execute("shortcuts.resolve", json!({"keys": keys, "panel": "Timeline"})).unwrap();
    assert_eq!(resolved, json!({"command": "playback.previewTest", "panel": null}));
}

#[test]
fn clear_close_sequence_also_clears_file_close() {
    // #773: File ▸ Close (`file.close`, Cmd+W) aliases Close Sequence (`sequence.close`).
    // The editor's Clear sends panel Application against `sequence.close`, which had only a
    // Timeline binding — Cmd+W stayed on `file.close`.
    let mut s = Session::default();
    let p = Platform::current();
    assert_eq!(s.shortcuts.primary("file.close"), Some(norm("Cmd+W")));
    assert_eq!(s.shortcuts.primary("sequence.close"), Some(norm("Cmd+W")));
    assert!(s.shortcuts.for_command("sequence.close").iter().any(|b| b.0 == norm("Cmd+W")));
    let r = s.execute("shortcuts.clear", json!({"command": "sequence.close", "panel": "Application"})).unwrap();
    assert!(r["removed"].as_u64().unwrap() >= 1, "{r}");
    assert!(s.shortcuts.for_command("sequence.close").is_empty(), "{:?}", s.shortcuts.for_command("sequence.close"));
    assert!(s.shortcuts.primary("file.close").is_none());
    assert_eq!(runs(&s.shortcuts, "Cmd+W", None, p), None);
    assert_eq!(runs(&s.shortcuts, "Cmd+W", Some("Timeline"), p), None);
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+W", "add": true})).unwrap();
    assert_eq!(runs(&s.shortcuts, "Cmd+W", None, p).as_deref(), Some("sequence.addEdit"));
    // the same clear made in the shortcuts dialog, whose rule after an edit of one command follows the twins
    let mut s = Session::default();
    let file_close = CommandRef::new("file.close");
    {
        let (k, _, _) = s.shortcuts.edit();
        let before = k.clone();
        for b in k.bindings(&file_close).into_iter().filter(|b| b.scope.as_ref().is_none_or(|sc| sc.is_app())) {
            k.remove(&file_close, &b);
        }
        crate::shortcuts::follow_twins_after_edit(k, &file_close, &before);
    }
    s.shortcuts.notify_changed();
    assert!(s.shortcuts.for_command("file.close").is_empty(), "{:?}", s.shortcuts.for_command("file.close"));
    assert_eq!(runs(&s.shortcuts, "Cmd+W", None, p), None);
    assert_eq!(runs(&s.shortcuts, "Cmd+W", Some("Timeline"), p), None);
}

#[test]
fn clear_new_bin_frees_cmd_b_in_the_project_panel_too() {
    // #1333: New Bin has Cmd+B application-wide and again in the Project panel. The editor's Clear
    // sends panel Application, so only the first went; the Project panel kept Cmd+B.
    let mut s = Session::default();
    let p = Platform::current();
    assert_eq!(runs(&s.shortcuts, "Cmd+B", Some("Project"), p).as_deref(), Some("file.newBin"));
    s.execute("shortcuts.clear", json!({"command": "file.newBin", "panel": "Application"})).unwrap();
    assert!(s.shortcuts.for_command("file.newBin").is_empty(), "{:?}", s.shortcuts.for_command("file.newBin"));
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+B"})).unwrap();
    assert_eq!(runs(&s.shortcuts, "Cmd+B", None, p).as_deref(), Some("sequence.addEdit"));
    assert_eq!(runs(&s.shortcuts, "Cmd+B", Some("Project"), p).as_deref(), Some("sequence.addEdit"));
    assert!(s.shortcuts.for_command("file.newBin").is_empty());
}

#[test]
fn reassigning_new_bin_moves_its_project_panel_key_too() {
    // #1333: assigning New Bin another key replaced Cmd+B application-wide only.
    let mut s = Session::default();
    s.execute("shortcuts.set", json!({"command": "file.newBin", "keys": "Cmd+Alt+B"})).unwrap();
    assert_eq!(s.shortcuts.for_command("file.newBin"), [(norm("Cmd+Alt+B"), None)]);
    assert_ne!(runs(&s.shortcuts, "Cmd+B", Some("Project"), Platform::Mac).as_deref(), Some("file.newBin"));
    // a panel key of its own (History ▸ Left for Undo) is not a copy of the application one: it stays
    s.execute("shortcuts.set", json!({"command": "edit.undo", "keys": "Cmd+Alt+Z"})).unwrap();
    assert!(s.shortcuts.for_command("edit.undo").iter().any(|b| b.1.as_deref() == Some("History") && b.0 == norm("Left")));
}

#[test]
fn delete_clears_timeline_clips_and_project_items() {
    // #243: with the Timeline focused, Delete (the forward-delete key, labelled Delete on Windows
    // and Linux keyboards) resolved to Project ▸ Clear and left the selected clips in place.
    let s = Session::default();
    for p in [Platform::Mac, Platform::Windows] {
        assert_eq!(runs(&s.shortcuts, "Delete", Some("Timeline"), p).as_deref(), Some("edit.clear"), "{p:?}");
        assert_eq!(runs(&s.shortcuts, "Delete", Some("Project"), p).as_deref(), Some("project.delete"), "{p:?}");
        assert_eq!(runs(&s.shortcuts, "Delete", None, p).as_deref(), Some("project.delete"), "{p:?}");
    }
}

#[test]
fn compat_presets_map_other_editors() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    s.execute("shortcuts.loadPreset", json!({"name": "Premiere Pro Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("markers.clearIn"), Some(norm("Alt+I")));
    assert_eq!(s.shortcuts.primary("edit.clear"), Some(norm("Delete")));
    assert!(s.shortcuts.for_command("edit.clear").iter().any(|b| b.1.as_deref() == Some("Timeline") && b.0 == norm("Backspace")));
    s.execute("shortcuts.loadPreset", json!({"name": "Final Cut Pro Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("source.insert"), Some(norm("W")));
    assert_eq!(s.shortcuts.primary("tool.razor"), Some(norm("B")));
    assert!(s.shortcuts.primary("trim.rippleNext").is_none(), "W was taken by Insert");
    s.execute("shortcuts.loadPreset", json!({"name": "Avid Media Composer Compatible"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.lift"), Some(norm("Z")));
    assert_eq!(s.shortcuts.for_command("markers.markIn").len(), 2, "I and E");
    assert!(s.execute("shortcuts.loadPreset", json!({"name": "Nope"})).is_err());
    s.execute("shortcuts.loadPreset", json!({"name": "FilmCraft Default"})).unwrap();
    assert_eq!(s.shortcuts.primary("source.insert"), Some(norm(",")));
}

#[test]
fn split_preset_maps_desktop_keys_and_exports_an_editable_copy() {
    let name = shortcuts::SPLIT_PRESET;
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let mut s = Session { shortcuts: Shortcuts::for_platform(platform), ..Session::default() };
        s.shortcuts.register_external(vec![
            CommandInfo::new("view.zoomIn", "Zoom In", &["View"], Some("=")),
            CommandInfo::new("view.zoomOut", "Zoom Out", &["View"], Some("-")),
            CommandInfo::new("mode.export", "Export", &["File", "Export"], Some("Cmd+M")),
        ]);
        let delete = if platform == Platform::Mac { "Backspace" } else { "Delete" };
        let other = runs(&s.shortcuts, delete, Some("Script"), platform);
        s.execute("shortcuts.loadPreset", json!({"name": name})).unwrap();
        for (key, id) in [
            ("Cmd+B", "sequence.addEdit"),
            ("Cmd+Shift+B", "sequence.addEditAllTracks"),
            ("Cmd+Shift+D", "edit.rippleDelete"),
            (delete, "edit.clear"),
            ("Q", "trim.ripplePrevious"),
            ("W", "trim.rippleNext"),
            ("Cmd+=", "view.zoomIn"),
            ("Cmd+-", "view.zoomOut"),
            ("Cmd+E", "mode.export"),
        ] {
            assert_eq!(runs(&s.shortcuts, key, Some("Timeline"), platform).as_deref(), Some(id), "{platform:?} {key}");
        }
        assert_eq!(runs(&s.shortcuts, delete, Some("Script"), platform), other);
        for (key, id) in [("Left", "edit.undo"), ("Right", "edit.redo")] {
            assert_eq!(runs(&s.shortcuts, key, Some("History"), platform).as_deref(), Some(id), "{platform:?} {key} in History");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    s.shortcuts.set_dir(dir.path());
    s.execute("shortcuts.loadPreset", json!({"name":name})).unwrap();
    s.execute("shortcuts.set", json!({"command":"sequence.addEdit","keys":"Cmd+Alt+B"})).unwrap();
    s.execute("shortcuts.savePreset", json!({"name":"My split"})).unwrap();
    let path = dir.path().join("edit.json");
    s.execute("shortcuts.export", json!({"path":path})).unwrap();
    let imported_dir = tempfile::tempdir().unwrap();
    let mut imported = Session::default();
    imported.shortcuts.set_dir(imported_dir.path());
    imported.execute("shortcuts.import", json!({"path":path})).unwrap();
    assert_eq!(imported.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Alt+B")));
    assert_eq!(runs(&imported.shortcuts, "Cmd+Alt+B", Some("Timeline"), Platform::Mac).as_deref(), Some("sequence.addEdit"));
    s.execute("shortcuts.loadPreset", json!({"name":name})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+B")));
}

#[test]
fn edit_preset_switches_tools_and_source_edits_and_preserves_other_panels() {
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let mut s = Session { shortcuts: Shortcuts::for_platform(platform), ..Session::default() };
        with_ui_commands(&mut s);
        let deletes = |s: &Session| {
            ["Project", "Script", "Source", "Program", "History", "Text"]
                .map(|panel| ["Backspace", "Delete", "Shift+Backspace", "Shift+Delete"].map(|key| runs(&s.shortcuts, key, Some(panel), platform)))
        };
        let original = deletes(&s);
        s.execute("shortcuts.loadPreset", json!({"name":"Edit (A B T, F9 F10)"})).unwrap();
        for (key, id) in [
            ("F9", "source.insert"),
            ("F10", "source.overwrite"),
            ("B", "tool.razor"),
            ("F", "sequence.matchFrame"),
            ("D", "clip.enable"),
            ("Cmd+B", "sequence.addEdit"),
            ("Alt+X", "markers.clearInOut"),
            (",", "trim.backward"),
            (".", "trim.forward"),
        ] {
            assert_eq!(runs(&s.shortcuts, key, Some("Timeline"), platform).as_deref(), Some(id), "{platform:?} {key}");
        }
        assert_eq!(deletes(&s), original);
        assert_eq!(runs(&s.shortcuts, "Shift+Delete", Some("Timeline"), platform).as_deref(), Some("edit.rippleDelete"));
        s.execute("shortcuts.loadPreset", json!({"name":"FilmCraft Default"})).unwrap();
        assert_eq!(runs(&s.shortcuts, ",", Some("Timeline"), platform).as_deref(), Some("source.insert"));
        assert_eq!(runs(&s.shortcuts, "Delete", Some("Timeline"), platform).as_deref(), Some("edit.clear"));
    }
}

#[test]
fn edit_preset_zooms_the_timeline_instead_of_resizing_tracks() {
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let mut s = Session { shortcuts: Shortcuts::for_platform(platform), ..Session::default() };
        s.shortcuts.register_external(vec![
            CommandInfo::new("view.zoomIn", "Zoom In", &["View"], Some("=")),
            CommandInfo::new("view.zoomOut", "Zoom Out", &["View"], Some("-")),
            CommandInfo::new("timeline.increaseVideoHeight", "Increase Video Tracks Height", &[], None),
            CommandInfo::new("timeline.decreaseVideoHeight", "Decrease Video Tracks Height", &[], None),
        ]);
        let command = |s: &Session, key| runs(&s.shortcuts, key, Some("Timeline"), platform);
        s.execute("shortcuts.loadPreset", json!({"name":shortcuts::RESOLVE_PRESET})).unwrap();
        assert_eq!(command(&s, "Cmd+=").as_deref(), Some("view.zoomIn"));
        assert_eq!(command(&s, "Cmd+-").as_deref(), Some("view.zoomOut"));
        assert_eq!(command(&s, "=").as_deref(), Some("view.zoomIn"));
        assert_eq!(command(&s, "-").as_deref(), Some("view.zoomOut"));
        s.execute("shortcuts.loadPreset", json!({"name":shortcuts::DEFAULT_PRESET})).unwrap();
        assert_eq!(command(&s, "Cmd+=").as_deref(), Some("timeline.increaseVideoHeight"));
        assert_eq!(command(&s, "Cmd+-").as_deref(), Some("timeline.decreaseVideoHeight"));
    }
}

#[test]
fn edit_preset_clears_or_ripples_the_middle_clip_and_undo_restores_it() {
    for platform in [Platform::Windows, Platform::Linux, Platform::Mac] {
        let mut s = Session { shortcuts: Shortcuts::for_platform(platform), ..Session::default() };
        with_ui_commands(&mut s);
        s.execute("shortcuts.loadPreset", json!({"name":shortcuts::RESOLVE_PRESET})).unwrap();
        s.execute("file.newSequence", json!({"fps":25,"video":1,"audio":0})).unwrap();
        let matte = s.execute("file.newColorMatte", json!({"seconds":1,"color":"#006699"})).unwrap()["item"].clone();
        for second in 0..3 {
            s.execute("timeline.place", json!({"item":matte,"track":"V1","seconds":second})).unwrap();
        }
        let layout = |s: &Session| s.active_sequence().unwrap().video_tracks[0].items.iter().map(|c| (c.id, c.start, c.duration)).collect::<Vec<_>>();
        let before = layout(&s);
        assert_eq!(before.len(), 3);
        assert_eq!(before[0].1 + before[0].2, before[1].1);
        assert_eq!(before[1].1 + before[1].2, before[2].1);
        for (key, command, last) in [("Backspace", "edit.clear", before[2].1), ("Delete", "edit.rippleDelete", before[1].1)] {
            s.execute("timeline.select", json!({"clips":[before[1].0.0]})).unwrap();
            let resolved = runs(&s.shortcuts, key, Some("Timeline"), platform).unwrap();
            assert_eq!(resolved, command, "{platform:?} {key}");
            s.execute(&resolved, json!({})).unwrap();
            assert_eq!(layout(&s), [before[0], (before[2].0, last, before[2].2)], "{platform:?} {key}");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(layout(&s), before);
        }
    }
}

#[test]
fn edit_preset_preserves_a_saved_timeline_delete_override() {
    let dir = temp_dir("edit-delete");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    s.execute("shortcuts.loadPreset", json!({"name":shortcuts::RESOLVE_PRESET})).unwrap();
    s.execute("shortcuts.set", json!({"command":"edit.clear","keys":"Delete","panel":"Timeline","add":true})).unwrap();
    s.execute("shortcuts.savePreset", json!({"name":"Custom clear"})).unwrap();
    let mut reopened = Session::default();
    reopened.shortcuts.set_dir(&dir);
    for (name, command) in [(shortcuts::RESOLVE_PRESET, "edit.rippleDelete"), ("Custom clear", "edit.clear")] {
        reopened.execute("shortcuts.loadPreset", json!({"name":name})).unwrap();
        assert_eq!(runs(&reopened.shortcuts, "Delete", Some("Timeline"), Platform::current()).as_deref(), Some(command));
    }
}

#[test]
fn custom_presets_persist_export_and_import() {
    let dir = temp_dir("presets");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    let r = s.execute("shortcuts.savePreset", json!({"name": "My Keys"})).unwrap();
    assert!(std::path::Path::new(r["path"].as_str().unwrap()).exists());
    let p = s.execute("shortcuts.presets", json!({})).unwrap();
    assert_eq!(p["active"], json!("My Keys"));
    assert!(p["custom"].as_array().unwrap().contains(&json!("My Keys")), "{p}");
    assert!(s.execute("shortcuts.savePreset", json!({"name": "FilmCraft Default"})).is_err());
    // the sets survive a restart
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(t.edit().1.active(), "My Keys");
    assert_eq!(t.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    // switch away and back
    s.execute("shortcuts.loadPreset", json!({"name": "FilmCraft Default"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+K")));
    s.execute("shortcuts.loadPreset", json!({"name": "My Keys"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    // export, then import a Windows-notation file
    let out = dir.join("export.json");
    s.execute("shortcuts.export", json!({"path": out.to_string_lossy()})).unwrap();
    assert!(std::fs::read_to_string(&out).unwrap().contains("sequence.addEdit"));
    let win = dir.join("win.json");
    std::fs::write(
        &win,
        serde_json::to_vec(&json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "From Windows", "platform": "windows",
            "bindings": [{"command": "edit.undo", "keys": "Ctrl+Z"}, {"command": "sequence.addEdit", "keys": "Ctrl+Alt+K"}, {"command": "no.such", "keys": "K"}]}))
        .unwrap(),
    )
    .unwrap();
    let r = s.execute("shortcuts.import", json!({"path": win.to_string_lossy()})).unwrap();
    assert_eq!(r["name"], json!("From Windows"));
    assert_eq!(s.shortcuts.primary("edit.undo"), Some(norm("Cmd+Z")));
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Alt+K")));
    assert!(s.shortcuts.for_command("edit.redo").is_empty(), "a command the file does not list has no key");
    s.execute("shortcuts.deletePreset", json!({"name": "My Keys"})).unwrap();
    assert!(s.execute("shortcuts.deletePreset", json!({"name": "FilmCraft Default"})).is_err());
    // editing a built-in set kept the edits as a copy of it ("(Edited)"); only the deleted set is gone
    let custom = s.execute("shortcuts.presets", json!({})).unwrap()["custom"].clone();
    assert!(custom.as_array().unwrap().contains(&json!("From Windows")), "{custom}");
    assert!(!custom.as_array().unwrap().contains(&json!("My Keys")), "{custom}");
    // #2489: a built-in set's file imported again is listed, under a name of its own
    let builtin = dir.join("FilmCraft Default.json");
    std::fs::write(
        &builtin,
        serde_json::to_vec(&json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "FilmCraft Default", "bindings": []})).unwrap(),
    )
    .unwrap();
    let r = s.execute("shortcuts.import", json!({"path": builtin.to_string_lossy()})).unwrap();
    assert_eq!(r["name"], json!("FilmCraft Default (Imported)"));
    let presets = s.execute("shortcuts.presets", json!({})).unwrap();
    assert_eq!(presets["active"], json!("FilmCraft Default (Imported)"));
    assert!(presets["custom"].as_array().unwrap().contains(&json!("FilmCraft Default (Imported)")), "{presets}");
    // the saved-set text of an export imports again under no built-in name
    s.execute("shortcuts.loadPreset", json!({"name": "FilmCraft Default"})).unwrap();
    let again = dir.join("again.json");
    s.execute("shortcuts.export", json!({"path": again.to_string_lossy()})).unwrap();
    let name = s.execute("shortcuts.import", json!({"path": again.to_string_lossy()})).unwrap()["name"].as_str().unwrap().to_string();
    assert!(!crate::shortcuts::BUILTIN_PRESETS.contains(&name.as_str()), "{name}");
    // a file past the size limit is refused, not read whole
    let big = dir.join("big.json");
    std::fs::write(&big, vec![b' '; (8 << 20) + 16]).unwrap();
    assert!(s.execute("shortcuts.import", json!({"path": big.to_string_lossy()})).unwrap_err().to_string().contains("too large"));
    // Premiere's own files say why they can't be read
    let kys = dir.join("Mine.kys");
    std::fs::write(&kys, b"<?xml version=\"1.0\"?><shortcuts/>").unwrap();
    let e = s.execute("shortcuts.import", json!({"path": kys.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains(".kys") && e.contains("Premiere Pro Compatible"), "{e}");
    // an export named .kys still imports: the contents decide, not the name (#2705 review)
    let named_kys = dir.join("Exported.kys");
    s.execute("shortcuts.export", json!({"path": named_kys.to_string_lossy()})).unwrap();
    assert!(s.execute("shortcuts.import", json!({"path": named_kys.to_string_lossy()})).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_of_earlier_versions_migrate_once_and_stay() {
    let dir = temp_dir("legacy");
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, v: serde_json::Value| std::fs::write(folder.join(name), serde_json::to_vec(&v).unwrap()).unwrap();
    write(
        "active.json",
        json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "FilmCraft Default", "modified": true,
            "bindings": [{"command": "edit.undo", "keys": "Cmd+Alt+Z"}]}),
    );
    write(
        "Mine.json",
        json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "Mine", "bindings": [{"command": "edit.redo", "keys": "Cmd+Alt+Y"}]}),
    );
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    assert_eq!(s.shortcuts.primary("edit.undo"), Some(norm("Cmd+Alt+Z")));
    assert!(s.execute("shortcuts.presets", json!({})).unwrap()["custom"].as_array().unwrap().contains(&json!("Mine")));
    assert!(folder.join("active.json").exists() && folder.join("Mine.json").exists(), "the old files stay in place");
    assert!(!folder.join("profiles.json").exists(), "not written before the frontend's commands are known");
    with_ui_commands(&mut s);
    assert!(folder.join("profiles.json").exists());
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(t.primary("edit.undo"), Some(norm("Cmd+Alt+Z")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A start that stops before the frontend registers its commands writes nothing, so the next start
/// migrates again and keeps the key of a frontend command (`playback.toggle`) the first pass could
/// not convert yet.
#[test]
fn an_interrupted_migration_is_retried_from_the_old_files() {
    let dir = temp_dir("legacy-retry");
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    let active = json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "FilmCraft Default", "modified": true,
        "bindings": [{"command": "playback.toggle", "keys": "Cmd+Alt+P"}, {"command": "edit.undo", "keys": "Cmd+Z"}]});
    std::fs::write(folder.join("active.json"), serde_json::to_vec(&active).unwrap()).unwrap();
    let mut first = Session::default();
    first.shortcuts.set_dir(&dir);
    drop(first);
    assert!(!folder.join("profiles.json").exists());
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    with_ui_commands(&mut s);
    assert_eq!(s.shortcuts.primary("playback.toggle"), Some(norm("Cmd+Alt+P")));
    let mut t = Session::default();
    t.shortcuts.set_dir(&dir);
    with_ui_commands(&mut t);
    assert_eq!(t.shortcuts.primary("playback.toggle"), Some(norm("Cmd+Alt+P")), "the written migration has it");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preset file of an earlier version without `active.json` imports as a set but is not selected:
/// those versions used FilmCraft Default then.
#[test]
fn migrated_sets_without_an_active_file_keep_the_default() {
    let dir = temp_dir("legacy-no-active");
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    let mine = json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "Mine", "bindings": [{"command": "edit.redo", "keys": "Cmd+Alt+Y"}]});
    std::fs::write(folder.join("Mine.json"), serde_json::to_vec(&mine).unwrap()).unwrap();
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    with_ui_commands(&mut s);
    let presets = s.execute("shortcuts.presets", json!({})).unwrap();
    assert_eq!(presets["active"], json!(crate::shortcuts::DEFAULT_PRESET), "{presets}");
    assert!(presets["custom"].as_array().unwrap().contains(&json!("Mine")), "{presets}");
    assert_eq!(s.shortcuts.primary("edit.undo"), Some(norm("Cmd+Z")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `profiles.json` that exists but cannot be read is not replaced by a migration of the older files.
#[test]
fn an_unreadable_profile_file_is_not_migrated_over() {
    let dir = temp_dir("legacy-unreadable");
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    let active = json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "FilmCraft Default", "modified": true,
        "bindings": [{"command": "edit.undo", "keys": "Cmd+Alt+Z"}]});
    std::fs::write(folder.join("active.json"), serde_json::to_vec(&active).unwrap()).unwrap();
    // a read that fails, and not because the file is missing
    std::fs::create_dir_all(folder.join("profiles.json")).unwrap();
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    with_ui_commands(&mut s);
    assert_eq!(s.shortcuts.primary("edit.undo"), Some(norm("Cmd+Z")), "the old files were not migrated");
    assert!(folder.join("profiles.json").is_dir(), "left alone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `profiles.json` that exists but cannot be read (damaged, or from a newer version) is not saved over by a later
/// shortcut change: the change applies to the session, and the file keeps its bytes.
#[test]
fn an_unreadable_profile_file_is_not_overwritten_by_a_change() {
    let dir = temp_dir("unreadable-kept");
    let folder = dir.join("Keyboard Shortcuts");
    std::fs::create_dir_all(&folder).unwrap();
    let damaged = b"{\"sets\": [ not json";
    std::fs::write(folder.join("profiles.json"), damaged).unwrap();
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    with_ui_commands(&mut s);
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")), "the change applies to the session");
    assert!(s.execute("shortcuts.savePreset", json!({"name": "Mine"})).is_err(), "saving a set says it cannot be saved");
    assert_eq!(std::fs::read(folder.join("profiles.json")).unwrap(), damaged, "left alone");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Undoing a switch between two custom sets selects the earlier set again with its keys, and saves
/// nothing over the set switched to; redo switches again.
#[test]
fn undoing_a_set_switch_keeps_both_sets() {
    let dir = temp_dir("undo-switch");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    let set = |s: &mut Session, keys: &str| s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": keys})).unwrap();
    set(&mut s, "Cmd+Shift+B");
    s.execute("shortcuts.savePreset", json!({"name": "A"})).unwrap();
    s.execute("shortcuts.savePreset", json!({"name": "B"})).unwrap();
    set(&mut s, "Cmd+Alt+Shift+B");
    s.execute("shortcuts.loadPreset", json!({"name": "A"})).unwrap();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    let active = |s: &mut Session| s.execute("shortcuts.presets", json!({})).unwrap()["active"].clone();

    s.execute("shortcuts.undo", json!({})).unwrap();
    assert_eq!(active(&mut s), json!("B"));
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Alt+Shift+B")));
    s.execute("shortcuts.redo", json!({})).unwrap();
    assert_eq!(active(&mut s), json!("A"));
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    s.execute("shortcuts.undo", json!({})).unwrap();

    // neither set took the other's keys, on disk either
    let mut t = Session::default();
    t.shortcuts.set_dir(&dir);
    assert_eq!(active(&mut t), json!("B"));
    assert_eq!(t.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Alt+Shift+B")));
    t.execute("shortcuts.loadPreset", json!({"name": "A"})).unwrap();
    assert_eq!(t.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the Keyboard Shortcuts dialog previews its edits, a command from the control channel edits
/// and saves the committed keys, not the preview: Cancel then keeps the command's change and drops
/// the dialog's, in force and on disk.
#[test]
fn a_cancelled_preview_keeps_control_edits_and_saves_none_of_its_own() {
    let dir = temp_dir("preview");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    let (mut copy, _, _) = s.shortcuts.editing_copy();
    let dialog_key = craft::keymap::Binding::new(Trigger::parse("Cmd+Alt+Shift+Y").unwrap());
    copy.assign(&CommandRef::new("edit.redo"), dialog_key, craft::keymap::Policy::Steal).unwrap();
    s.shortcuts.preview(&copy);
    assert!(s.shortcuts.for_command("edit.redo").iter().any(|b| b.0 == norm("Cmd+Alt+Shift+Y")), "the preview is in force");
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    s.shortcuts.end_preview();
    assert_eq!(s.shortcuts.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")), "the control edit stays");
    assert!(!s.shortcuts.for_command("edit.redo").iter().any(|b| b.0 == norm("Cmd+Alt+Shift+Y")), "the preview is gone");
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(t.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")));
    assert!(!t.for_command("edit.redo").iter().any(|b| b.0 == norm("Cmd+Alt+Shift+Y")), "the preview was never saved");
    let _ = std::fs::remove_dir_all(&dir);
}

/// OK in the Keyboard Shortcuts dialog keeps its own edits and a command's change made while it was open, in force
/// and on disk.
#[test]
fn an_accepted_dialog_keeps_control_edits_made_while_it_was_open() {
    let dir = temp_dir("accept");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    let (mut copy, _, _) = s.shortcuts.editing_copy();
    let dialog_key = craft::keymap::Binding::new(Trigger::parse("Cmd+Alt+Shift+Y").unwrap());
    copy.assign(&CommandRef::new("edit.redo"), dialog_key, craft::keymap::Policy::Steal).unwrap();
    s.shortcuts.preview(&copy);
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    s.shortcuts.accept(copy, None);
    let check = |s: &Shortcuts| {
        assert_eq!(s.primary("sequence.addEdit"), Some(norm("Cmd+Shift+B")), "the control edit stays");
        assert!(s.for_command("edit.redo").iter().any(|b| b.0 == norm("Cmd+Alt+Shift+Y")), "the dialog's edit is kept");
    };
    check(&s.shortcuts);
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    check(&t);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Off macOS `Cmd+K` and `Ctrl+K` are one key: clearing either removes the binding, as setting either replaces it.
#[cfg(not(target_os = "macos"))]
#[test]
fn clearing_a_key_matches_it_as_the_keymap_does() {
    let mut s = Session::default();
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Ctrl+Shift+B"})).unwrap();
    assert!(s.shortcuts.for_command("sequence.addEdit").iter().any(|b| b.0 == norm("Ctrl+Shift+B")));
    s.execute("shortcuts.clear", json!({"command": "sequence.addEdit", "keys": "Cmd+Shift+B"})).unwrap();
    assert!(
        !s.shortcuts.for_command("sequence.addEdit").iter().any(|b| b.0 == norm("Ctrl+Shift+B") || b.0 == norm("Cmd+Shift+B")),
        "{:?}",
        s.shortcuts.for_command("sequence.addEdit")
    );
}

/// `shortcuts.savePreset` reports a set it could not write and keeps the set in use.
#[test]
fn a_preset_that_cannot_be_saved_is_an_error() {
    let dir = temp_dir("save-fails");
    let mut s = Session::default();
    s.shortcuts.set_dir(&dir);
    // the file's place is taken by a folder: writing it fails
    std::fs::create_dir_all(dir.join("Keyboard Shortcuts").join("profiles.json")).unwrap();
    assert!(s.execute("shortcuts.savePreset", json!({"name": "Mine"})).is_err());
    let presets = s.execute("shortcuts.presets", json!({})).unwrap();
    assert_eq!(presets["active"], json!(crate::shortcuts::DEFAULT_PRESET), "{presets}");
    assert!(!presets["custom"].as_array().unwrap().contains(&json!("Mine")), "{presets}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `shortcuts.export` answers the number of bindings it wrote (`bindings`) and the set's name.
#[test]
fn export_reports_its_binding_count_and_set() {
    let dir = temp_dir("export-count");
    let mut s = Session::default();
    let out = dir.join("export.json");
    let r = s.execute("shortcuts.export", json!({"path": out.to_string_lossy()})).unwrap();
    assert!(r["bindings"].as_u64().is_some_and(|n| n > 100), "{r}");
    assert_eq!(r["set"], json!(crate::shortcuts::DEFAULT_PRESET));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assigning a key the keymap treats as one already bound (off macOS `Ctrl+K` is `Cmd+K`) in place
/// of the command's other keys keeps that binding instead of removing it.
#[test]
fn replacing_with_an_equivalent_key_keeps_the_binding() {
    let mut s = Session::default();
    let p = Platform::current();
    s.execute("shortcuts.set", json!({"command": "sequence.addEdit", "keys": "Ctrl+K", "add": false})).unwrap();
    assert_eq!(runs(&s.shortcuts, "Ctrl+K", None, p).as_deref(), Some("sequence.addEdit"));
    assert!(!s.shortcuts.for_command("sequence.addEdit").is_empty());
}

#[test]
fn list_searches_labels_and_keys() {
    let s = Session::default();
    let r = s.shortcuts.commands();
    assert!(r.iter().any(|c| c.id == "trim.forward"));
    assert!(!r.iter().any(|c| c.id == "timeline.move"), "commands with required params are not bindable");
    // a parameter doc holds parameters only (each optional or with a default): a result
    // description in it would take the command out of this list
    for id in ["clip.replaceFromBin", "clip.replaceFromSource", "clip.replaceFromSourceMatchFrame"] {
        assert!(r.iter().any(|c| c.id == id), "{id} has no required parameter, so it can be bound");
    }
    let mut s = s;
    let v = s.execute("shortcuts.list", json!({"query": "ripple delete"})).unwrap();
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == "edit.rippleDelete"), "{v}");
    let v = s.execute("shortcuts.list", json!({"query": "cmd+k", "platform": "windows"})).unwrap();
    assert!(v.as_array().unwrap().iter().any(|c| c["id"] == "sequence.addEdit"), "{v}");
    let v = s.execute("shortcuts.list", json!({"panel": "History", "assigned": true})).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 3, "{v}");
}

/// A command run without parameters whose parameters are all optional or defaulted opens its
/// dialog instead of running (ui-egui routes them through clip_dialogs / menu_dialogs /
/// media_dialogs), so it belongs in the shortcut editor. A parameter left marked required takes it
/// out of the list even though the engine defaults it (#2024).
///
/// The engine cannot see ui-egui's dialog tables, so this list is the dialog commands of today.
/// ui-egui's `every_command_with_a_clip_dialog_can_be_bound` and
/// `every_command_with_a_menu_dialog_can_be_bound` walk the registry against `clip_dialogs::meta`
/// and `menu_dialogs::meta` themselves, so a command added to either table later is checked too.
#[test]
fn commands_that_open_dialogs_can_be_bound() {
    let r = Session::default().shortcuts.commands();
    for id in [
        // clip_dialogs::meta
        "edit.pasteAttributes",
        "edit.removeAttributes",
        "file.newOfflineFile",
        "clip.nest",
        "clip.makeSubclip",
        "clip.editSubclip",
        "clip.audioChannels",
        "clip.modifyTimecode",
        "clip.frameHoldOptions",
        "clip.fieldOptions",
        "clip.speedDuration",
        "file.closeProject",
        // menu_dialogs::meta, minus file.mediaProperties and clip.sourceSettings (views, not
        // undoable actions: they stay out of the editor on purpose even though a default key
        // names mediaProperties)
        "edit.find",
        "file.newSearchBin",
        "clip.editOffline",
        "clip.updateMetadata",
        "clip.automateToSequence",
        "clip.sceneEditDetection",
        "sequence.normalizeMixTrack",
        "sequence.simplify",
        "sequence.transcribe",
        "file.saveAsTemplate",
        "markers.addFlashCue",
        "file.newColorMatte",
        // a note in its parameter text must keep every top-level piece optional or defaulted
        "file.projectSettings.general",
        // media_dialogs::route, minus the ones that relink a file picked in a native dialog
        // (media.attachProxies, media.reconnectFullRes) and media.linkMedia (a dialog the app
        // opens but does not edit the project, so it is not a bindable action)
        "media.makeOffline",
        "media.createProxies",
    ] {
        assert!(r.iter().any(|c| c.id == id), "{id} opens its dialog when run without parameters, so it can be bound");
    }
    // and the assignment goes through, so the key can be recorded and shown in the editor
    let mut s = Session::default();
    s.execute("shortcuts.set", json!({"command": "clip.nest", "keys": "Cmd+Alt+N"})).unwrap();
    assert_eq!(s.shortcuts.primary("clip.nest"), Some(norm("Cmd+Alt+N")));
}

#[test]
fn default_keymaps_have_no_conflicts_on_any_platform() {
    // The Premiere audit used to check keys on macOS only, so off macOS `⌃9`/`⌘9`, `⌃⇧M`/`⌘⇧M` and
    // `⌃T`/`⌘T` ended up on the same Ctrl key; CI only ran on macOS, so nobody saw it.
    // Only a Clash is a conflict: a panel key over an application key is a Shadow, an override.
    let clashes = |s: &Session, p: Platform| {
        s.shortcuts.keymap_for(p).conflicts().into_iter().filter(|c| c.kind == craft::keymap::ConflictKind::Clash).collect::<Vec<_>>()
    };
    let s = Session::default();
    for p in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let found = clashes(&s, p);
        assert!(found.is_empty(), "{p:?}: {} conflicts, first {:?}", found.len(), found.first().map(|c| (&c.a.0.id, &c.b.0.id)));
    }
    // no conflicts in any built-in preset either
    for name in crate::shortcuts::BUILTIN_PRESETS {
        let mut t = Session::default();
        with_ui_commands(&mut t);
        t.shortcuts.load_preset(name).unwrap();
        let found = clashes(&t, Platform::Mac);
        assert!(found.is_empty(), "{name}: {} conflicts", found.len());
    }
    // macOS keeps every Premiere key it had
    let mac = s.shortcuts.keymap_for(Platform::Mac);
    for (cmd, keys) in [("multicam.cutToCamera9", "Ctrl+9"), ("markers.addRange", "Ctrl+Shift+M"), ("graphics.newText", "Cmd+T")] {
        assert!(mac.bindings(&CommandRef::new(cmd)).iter().any(|b| b.trigger.portable() == norm(keys)), "{cmd} {keys} on macOS");
    }
}

/// `shortcuts`, with the Export command the frontend registers.
fn with_export(mut s: Shortcuts) -> Shortcuts {
    s.register_external(vec![CommandInfo::new("mode.export", "Export", &["File", "Export"], Some("Cmd+M"))]);
    s
}

/// A set in which `(command, keys)` each have exactly these keys, as craft-keymap text named `name`.
fn set_json(name: &str, keys: &[(&str, &[&str])]) -> String {
    let mut overrides = craft::keymap::Overrides::new();
    for (command, keys) in keys {
        overrides.insert(CommandRef::new(*command).key(), keys.iter().map(|k| norm(k)).collect::<Vec<_>>());
    }
    let mut profiles = craft::keymap::Profiles::default();
    let builtins = [(crate::shortcuts::DEFAULT_PRESET, craft::keymap::Overrides::new())];
    profiles.save_as(name, overrides, &builtins).unwrap();
    profiles.export(name, &builtins).unwrap()
}

/// `profiles.json` in `dir` with `sets`, the last of them in use.
fn write_profiles(dir: &std::path::Path, sets: &[(&str, &[(&str, &[&str])])]) {
    let builtins = [(crate::shortcuts::DEFAULT_PRESET, craft::keymap::Overrides::new())];
    let mut profiles = craft::keymap::Profiles::default();
    for (name, keys) in sets {
        profiles.import(&set_json(name, keys), &builtins).unwrap();
        profiles.select(name, &builtins).unwrap();
    }
    std::fs::create_dir_all(dir.join("Keyboard Shortcuts")).unwrap();
    std::fs::write(dir.join("Keyboard Shortcuts").join("profiles.json"), serde_json::to_vec(&profiles).unwrap()).unwrap();
}

fn lost(set: &str, command: &str, keys: &str, runs: &str) -> DroppedKey {
    DroppedKey { set: set.into(), command: command.into(), keys: norm(keys), panel: None, runs: runs.into() }
}

/// #1737: the files of a FilmCraft from before the defaults left `⌃M` out off macOS have it and Export's `⌘M`, one key
/// there. Export keeps it, as does any other Command key; the keys the user chose stay; and it is told once.
#[test]
fn old_files_leave_ctrl_m_to_export_off_macos() {
    for platform in [Platform::Windows, Platform::Linux] {
        let dir = temp_dir(&format!("ctrl-m-{platform:?}"));
        let folder = dir.join("Keyboard Shortcuts");
        std::fs::create_dir_all(&folder).unwrap();
        let active = json!({"format": "filmcraft-keyboard-shortcuts", "version": 1, "name": "FilmCraft Default", "modified": true, "bindings": [
            {"command": "markers.addRangeInOut", "keys": "Ctrl+M"}, {"command": "markers.addRangeInOut", "keys": "Cmd+Alt+F9"}, {"command": "mode.export", "keys": "Cmd+M"},
            {"command": "markers.addRange", "keys": "Ctrl+Shift+M"}, {"command": "markers.goPrev", "keys": "Cmd+Shift+M"},
            {"command": "edit.undo", "keys": "Cmd+Alt+Z"}]});
        std::fs::write(folder.join("active.json"), serde_json::to_vec(&active).unwrap()).unwrap();
        let start = || {
            let mut s = Shortcuts::for_platform(platform);
            s.set_dir(&dir);
            with_export(s)
        };
        let check = |s: &Shortcuts| {
            assert_eq!(runs(s, "Cmd+M", None, platform).as_deref(), Some("mode.export"));
            assert_eq!(s.for_command("markers.addRangeInOut"), [(norm("Cmd+Alt+F9"), None)], "its other key stays");
            assert_eq!(runs(s, "Cmd+Shift+M", None, platform).as_deref(), Some("markers.goPrev"));
            assert!(s.for_command("markers.addRange").is_empty());
            assert_eq!(s.primary("edit.undo"), Some(norm("Cmd+Alt+Z")));
        };
        let mut s = start();
        check(&s);
        let told = s.take_dropped();
        let set = told[0].set.clone();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.contains(&lost(&set, "markers.addRangeInOut", "Ctrl+M", "mode.export")), "{told:?}");
        assert!(told.contains(&lost(&set, "markers.addRange", "Ctrl+Shift+M", "markers.goPrev")), "{told:?}");
        assert!(s.take_dropped().is_empty());

        let mut again = start();
        check(&again);
        assert!(again.take_dropped().is_empty(), "the saved sets no longer have it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A `profiles.json` an earlier version migrated with the key is cleaned once the frontend's Export is known, in the
/// sets that are not in use too, and the set in use stays the same.
#[test]
fn saved_sets_leave_ctrl_m_to_export_off_macos() {
    let dir = temp_dir("ctrl-m-profiles");
    write_profiles(&dir, &[("Theirs", &[("markers.addRangeInOut", &["Ctrl+M"])]), ("Mine", &[("edit.undo", &["Cmd+Alt+Z"])])]);
    let mut s = Shortcuts::for_platform(Platform::Windows);
    s.set_dir(&dir);
    let mut s = with_export(s);
    assert_eq!(s.primary("edit.undo"), Some(norm("Cmd+Alt+Z")), "Mine stays the set in use");
    assert_eq!(s.take_dropped(), [lost("Theirs", "markers.addRangeInOut", "Ctrl+M", "mode.export")]);

    let mut t = Shortcuts::for_platform(Platform::Windows);
    t.set_dir(&dir);
    let mut t = with_export(t);
    assert!(t.take_dropped().is_empty(), "the cleaned set was saved");
    assert_eq!(t.primary("edit.undo"), Some(norm("Cmd+Alt+Z")));
    t.load_preset("Theirs").unwrap();
    assert_eq!(runs(&t, "Cmd+M", None, Platform::Windows).as_deref(), Some("mode.export"));
    assert!(t.for_command("markers.addRangeInOut").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Telling the first keys leaves the ones after them pending, and asking for more than there are is fine.
#[test]
fn take_dropped_first_leaves_later_keys_pending() {
    let dir = temp_dir("ctrl-m-first");
    write_profiles(&dir, &[("Theirs", &[("markers.addRangeInOut", &["Ctrl+M"])])]);
    let mut s = Shortcuts::for_platform(Platform::Windows);
    s.set_dir(&dir);
    let mut s = with_export(s);
    let first = lost("Theirs", "markers.addRangeInOut", "Ctrl+M", "mode.export");
    assert_eq!(s.dropped(), std::slice::from_ref(&first));
    assert!(s.take_dropped_first(0).is_empty());
    assert_eq!(s.dropped(), std::slice::from_ref(&first));
    assert_eq!(s.take_dropped_first(5), [first]);
    assert!(s.dropped().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// macOS has both keys, so a set there keeps them, and its file is the same on the next start.
#[test]
fn saved_sets_keep_control_keys_on_macos() {
    let dir = temp_dir("ctrl-m-mac");
    write_profiles(&dir, &[("Mine", &[("markers.addRangeInOut", &["Ctrl+M"]), ("mode.export", &["Cmd+M"])])]);
    let mut s = Shortcuts::for_platform(Platform::Mac);
    s.set_dir(&dir);
    let mut s = with_export(s);
    assert!(s.take_dropped().is_empty());
    assert_eq!(runs(&s, "Ctrl+M", None, Platform::Mac).as_deref(), Some("markers.addRangeInOut"));
    assert_eq!(runs(&s, "Cmd+M", None, Platform::Mac).as_deref(), Some("mode.export"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Only a built-in Control key that is another command's key gives way: two commands the user put on one key, a Control
/// key of the user's own, and `⌃M` in a set whose Export has another key stay as they are.
#[test]
fn saved_sets_keep_the_keys_the_user_chose() {
    let own: [&[(&str, &[&str])]; 3] = [
        &[("markers.addRangeInOut", &["Cmd+M"])],
        &[("sequence.addEdit", &["Ctrl+M"])],
        &[("markers.addRangeInOut", &["Ctrl+M"]), ("mode.export", &["Cmd+E"])],
    ];
    for (i, keys) in own.into_iter().enumerate() {
        let dir = temp_dir(&format!("ctrl-m-own-{i}"));
        write_profiles(&dir, &[("Mine", keys)]);
        let mut s = Shortcuts::for_platform(Platform::Windows);
        s.set_dir(&dir);
        let mut s = with_export(s);
        assert!(s.take_dropped().is_empty(), "{keys:?}");
        for (command, keys) in keys {
            assert_eq!(s.primary(command), Some(norm(keys[0])), "{command}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Only the Control key leaves: a Command key the user put on the same command stays, though it is one key with the
/// Control one off macOS.
#[test]
fn only_the_control_key_leaves_a_command_that_also_has_the_command_key() {
    let text = set_json("Mine", &[("markers.addRangeInOut", &["Ctrl+M", "Cmd+M"])]);
    for platform in [Platform::Windows, Platform::Linux] {
        let s = with_export(Shortcuts::for_platform(platform));
        let (cleaned, dropped) = s.set_text(&text).unwrap();
        assert_eq!(dropped, [lost("Mine", "markers.addRangeInOut", "Ctrl+M", "mode.export")], "{platform:?}");
        let mut profiles = craft::keymap::Profiles::default();
        profiles.import(&cleaned, &[]).unwrap();
        let (_, overrides) = profiles.sets().iter().find(|(n, _)| n.as_str() == "Mine").unwrap();
        let keys = overrides.get(&CommandRef::new("markers.addRangeInOut").key()).unwrap().to_vec();
        assert_eq!(keys, [norm("Cmd+M")], "{platform:?}");
    }
}

/// `shortcuts.import` takes the key out of a set it reads, of this version or an earlier one, and answers with it; the
/// dialog's own import reads a text without it.
#[test]
fn an_imported_set_leaves_ctrl_m_to_export_and_says_so() {
    let dir = temp_dir("ctrl-m-import");
    let old = json!({"format": "filmcraft-keyboard-shortcuts", "name": "Mine",
        "bindings": [{"command": "markers.addRangeInOut", "keys": "Ctrl+M"}, {"command": "mode.export", "keys": "Cmd+M"}]})
    .to_string();
    let new = set_json("Mine", &[("markers.addRangeInOut", &["Ctrl+M"])]);
    for (i, text) in [old, new].into_iter().enumerate() {
        let path = dir.join(format!("{i}.json"));
        std::fs::write(&path, &text).unwrap();
        let mut s = Session { shortcuts: with_export(Shortcuts::for_platform(Platform::Windows)), ..Session::default() };
        let (cleaned, dropped) = s.shortcuts.set_text(&text).unwrap();
        assert_eq!(dropped, [lost("Mine", "markers.addRangeInOut", "Ctrl+M", "mode.export")], "{i}");
        assert!(s.shortcuts.dropped().is_empty(), "the dialog tells these itself");

        let answer = s.execute("shortcuts.import", json!({"path": path})).unwrap();
        let expected = json!([{"set": "Mine", "command": "markers.addRangeInOut", "keys": norm("Ctrl+M"), "panel": null, "runs": "mode.export"}]);
        assert_eq!(answer["dropped"], expected, "{i}");
        assert_eq!(runs(&s.shortcuts, "Cmd+M", None, Platform::Windows).as_deref(), Some("mode.export"));
        assert_eq!(s.shortcuts.take_dropped().len(), 1, "and the frontend can tell");

        // nothing to take out of the cleaned text, which comes back as it is
        let again = s.shortcuts.set_text(&cleaned).unwrap();
        assert_eq!(again, (cleaned, Vec::new()), "{i}");
    }
    let mut s = Session { shortcuts: with_export(Shortcuts::for_platform(Platform::Mac)), ..Session::default() };
    let answer = s.execute("shortcuts.import", json!({"path": dir.join("1.json")})).unwrap();
    assert_eq!(answer["dropped"], json!([]), "macOS has both keys");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Off macOS a Control key in a built-in set's table leaves a Command key alone, as in the defaults: the Premiere set's
/// `⌃M` and `⌃⇧M` had taken Export's key and Go to Previous Marker's (#1737).
#[test]
fn builtin_sets_leave_command_keys_alone_off_macos() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let mut s = with_export(Shortcuts::for_platform(platform));
        s.load_preset("Premiere Pro Compatible").unwrap();
        for (keys, command) in [("Cmd+M", "mode.export"), ("Cmd+Shift+M", "markers.goPrev"), ("Cmd+T", "graphics.newText")] {
            assert_eq!(runs(&s, keys, None, platform).as_deref(), Some(command), "{platform:?}");
        }
        s.load_preset("Final Cut Pro Compatible").unwrap();
        assert_eq!(runs(&s, "Cmd+R", None, platform).as_deref(), Some("clip.speedDuration"), "{platform:?}");
        for name in crate::shortcuts::BUILTIN_PRESETS {
            s.load_preset(name).unwrap();
            let clashes: Vec<_> = s.keymap_for(platform).conflicts().into_iter().filter(|c| c.kind == craft::keymap::ConflictKind::Clash).collect();
            assert!(clashes.is_empty(), "{platform:?} {name}: {:?}", clashes.first().map(|c| (&c.a.0.id, &c.b.0.id)));
        }
    }
}

/// #6234: the unshifted Windows chord must not dispatch Clear All.
#[test]
fn premiere_marker_shortcuts_clear_one_or_all_and_undo() {
    for (platform, one, all) in [(Platform::Windows, "Cmd+Alt+M", "Cmd+Alt+Shift+M"), (Platform::Mac, "Alt+M", "Cmd+Alt+M")] {
        let mut s = Session { shortcuts: Shortcuts::for_platform(platform), ..Session::default() };
        s.execute("file.newSequence", json!({"fps": 25, "width": 640, "height": 360})).unwrap();
        s.shortcuts.load_preset(crate::shortcuts::PREMIERE_PRESET).unwrap();
        for time in [0, filmcraft_time::TICKS_PER_SECOND] {
            s.execute("markers.add", json!({"time": time, "target": "program"})).unwrap();
        }
        let original = s.active_sequence().unwrap().markers.clone();
        assert_eq!(original.len(), 2);
        for (keys, remaining) in [(one, 1), (all, 0)] {
            let command = runs(&s.shortcuts, keys, Some("Timeline"), platform).unwrap();
            s.execute(&command, json!({"target": "program"})).unwrap();
            assert_eq!(s.active_sequence().unwrap().markers, original[2 - remaining..], "{platform:?} {keys}");
            s.undo().unwrap();
            assert_eq!(s.active_sequence().unwrap().markers, original);
        }
    }
}

#[test]
fn premiere_marker_shortcuts_leave_saved_windows_bindings_alone() {
    let dir = temp_dir("marker-keys");
    write_profiles(&dir, &[("Mine", &[("markers.clearCurrent", &["Alt+M"]), ("markers.clearAll", &["Cmd+Alt+M"])])]);
    let mut s = Shortcuts::for_platform(Platform::Windows);
    s.set_dir(&dir);
    for (name, expected) in
        [(crate::shortcuts::PREMIERE_PRESET, "markers.clearCurrent"), (crate::shortcuts::DEFAULT_PRESET, "markers.clearCurrent"), ("Mine", "markers.clearAll")]
    {
        s.load_preset(name).unwrap();
        assert_eq!(runs(&s, "Cmd+Alt+M", Some("Timeline"), Platform::Windows).as_deref(), Some(expected), "{name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
