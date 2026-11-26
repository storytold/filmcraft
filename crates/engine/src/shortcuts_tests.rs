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
fn defaults_follow_the_registry_and_the_premiere_audit() {
    let mut s = Session::default();
    with_ui_commands(&mut s);
    let sc = &s.shortcuts;
    assert_eq!(sc.primary("sequence.addEdit"), Some(norm("Cmd+K")));
    assert_eq!(sc.primary("playback.toggle"), Some(norm("Space")));
    // the audit adopts Premiere defaults for commands that had none
    let audit = sc.audit();
    let has = |c: &str, k: &str, p: Option<&str>| audit.iter().any(|b| b.0 == c && b.1 == norm(k) && b.2.as_deref() == p);
    assert!(has("trim.applyDefaultTransition", "Shift+D", None), "{audit:?}");
    assert!(has("playback.slowForward", "Shift+L", None));
    assert!(has("playback.playAround", "Shift+K", None));
    assert!(has("source.open", "Shift+O", Some("Project")));
    assert_eq!(sc.primary("trim.applyDefaultTransition"), Some(norm("Shift+D")));
    // no conflicts in any built-in preset (macOS)
    for name in crate::shortcuts::BUILTIN_PRESETS {
        let mut t = Session::default();
        with_ui_commands(&mut t);
        t.shortcuts.load_preset(name).unwrap();
        let found = t.shortcuts.keymap_for(Platform::Mac).conflicts();
        assert!(found.is_empty(), "{name}: {} conflicts", found.len());
    }
    // command.list reports the live bindings
    let list = s.execute("command.list", json!({})).unwrap();
    let ae = list.as_array().unwrap().iter().find(|c| c["id"] == "sequence.addEdit").unwrap();
    assert_eq!(ae["shortcut"], json!(norm("Cmd+K")));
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
    // the same clear made in the shortcuts dialog, which edits the keymap and reports the command
    let mut s = Session::default();
    let file_close = CommandRef::new("file.close");
    {
        let (k, _, _) = s.shortcuts.edit();
        for b in k.bindings(&file_close).into_iter().filter(|b| b.scope.as_ref().is_none_or(|sc| sc.is_app())) {
            k.remove(&file_close, &b);
        }
    }
    s.shortcuts.follow_twins(&file_close);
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
    assert!(folder.join("profiles.json").exists());
    let mut t = Shortcuts::new();
    t.set_dir(&dir);
    assert_eq!(t.primary("edit.undo"), Some(norm("Cmd+Alt+Z")));
    let _ = std::fs::remove_dir_all(&dir);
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
    let s = Session::default();
    for p in [Platform::Mac, Platform::Windows, Platform::Linux] {
        let found = s.shortcuts.keymap_for(p).conflicts();
        assert!(found.is_empty(), "{p:?}: {} conflicts, first {:?}", found.len(), found.first().map(|c| (&c.a.0.id, &c.b.0.id)));
    }
    // macOS keeps every Premiere key it had
    let mac = s.shortcuts.keymap_for(Platform::Mac);
    for (cmd, keys) in [("multicam.cutToCamera9", "Ctrl+9"), ("markers.addRange", "Ctrl+Shift+M"), ("graphics.newText", "Cmd+T")] {
        assert!(mac.bindings(&CommandRef::new(cmd)).iter().any(|b| b.trigger.portable() == norm(keys)), "{cmd} {keys} on macOS");
    }
}
