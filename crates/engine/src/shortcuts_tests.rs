//! Keyboard shortcuts: defaults, presets, conflicts, panel scope, twins, files.

use super::*;
use crate::shortcuts::{CommandInfo, Shortcuts};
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

#[test]
fn pointer_gesture_assignment_and_reset_are_registered_commands() {
    let mut session = Session::default();
    session.shortcuts.register_external(vec![CommandInfo::new("timeline.sliderCenter", "Center on Playhead", &["Timeline"], Some("Double Click"))]);

    session.execute("shortcuts.setGesture", json!({"command": "timeline.sliderCenter", "gesture": "Triple Click"})).unwrap();
    assert_eq!(session.shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Triple Click"));

    session.execute("shortcuts.resetCommandToDefault", json!({"command": "timeline.sliderCenter"})).unwrap();
    assert_eq!(session.shortcuts.primary("timeline.sliderCenter").as_deref(), Some("Double Click"));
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
