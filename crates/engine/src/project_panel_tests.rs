//! Tests of the Project panel commands (`project_panel`): view settings, Metadata Display columns,
//! sorting, view presets, Freeform positions / stacks / arrangements (undoable, saved with the
//! project) and bin renames.

use std::sync::Arc;

use filmcraft_project::{BinEntry, ItemId, ItemKind, Label, MediaClip, MediaRef};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::Session;
use crate::project_panel::{self, FREEFORM_POS, FREEFORM_STACK, FontSize, ViewMode};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn media(s: &Session) -> Vec<ItemId> {
    let mut v: Vec<ItemId> = s.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).collect();
    v.sort();
    // the items of the first media item's bin (the demo's Footage bin)
    let bin = s.project.root.parent_of(v[0]);
    v.retain(|i| s.project.root.parent_of(*i) == bin);
    v
}

fn bin_of(s: &Session, i: ItemId) -> u64 {
    s.project.root.parent_of(i).unwrap().0
}

fn names(rows: &Value) -> Vec<String> {
    rows["rows"].as_array().unwrap().iter().filter(|r| r.get("item").is_some()).map(|r| r["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn view_settings_are_preferences() {
    let mut s = demo();
    assert_eq!(s.prefs.project_panel.view.mode, ViewMode::Icon);
    let r = s.execute("project.view.set", json!({"view": "list", "fontSize": "large", "previewArea": true, "iconSize": 1000, "hoverScrub": false})).unwrap();
    assert_eq!(r["view"]["mode"], "list");
    let pp = &s.prefs.project_panel;
    assert_eq!(pp.view.mode, ViewMode::List);
    assert_eq!(pp.view.font_size, FontSize::Large);
    assert!(pp.preview_area && !pp.hover_scrub);
    assert_eq!(pp.view.icon_size, 400.0, "clamped");
    assert!(s.execute("project.view.set", json!({"view": "grid"})).is_err());
    // round-trips through the preferences file format
    let text = serde_json::to_string(&s.prefs).unwrap();
    let back: crate::autosave::Preferences = serde_json::from_str(&text).unwrap();
    assert_eq!(back.project_panel, s.prefs.project_panel);
    // older preference files (no projectPanel key) load with the defaults
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v.as_object_mut().unwrap().remove("projectPanel");
    let old: crate::autosave::Preferences = serde_json::from_value(v).unwrap();
    assert_eq!(old.project_panel, project_panel::ProjectPanelPrefs::default());
}

#[test]
fn metadata_display_chooses_and_orders_columns() {
    let mut s = demo();
    let ids = media(&s);
    s.execute("metadata.set", json!({"item": ids[0].0, "field": "Mood", "value": "calm"})).unwrap();
    let l = s.execute("project.columns.list", json!({})).unwrap();
    let avail: Vec<&str> = l["available"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    for c in ["Name", "Label", "Media Duration", "Video Usage", "Mood"] {
        assert!(avail.contains(&c), "{c} missing from {avail:?}");
    }
    // Freeform bookkeeping keys are not offered
    s.execute("project.freeform.move", json!({"items": [ids[0].0], "x": 40, "y": 40})).unwrap();
    let l = s.execute("project.columns.list", json!({})).unwrap();
    assert!(!l["available"].as_array().unwrap().iter().any(|c| c["name"] == FREEFORM_POS));

    // Name stays first; unknown-case names are canonicalised; widths are kept
    s.execute("project.columns.set", json!({"columns": ["media duration", {"name": "Mood", "width": 90}, "Label"]})).unwrap();
    let cols: Vec<String> = s.prefs.project_panel.view.columns.iter().map(|c| c.name.clone()).collect();
    assert_eq!(cols, ["Name", "Media Duration", "Mood", "Label"]);
    assert_eq!(s.prefs.project_panel.view.columns[2].width, 90.0);
    s.execute("project.columns.resize", json!({"column": "Label", "width": 140})).unwrap();
    assert_eq!(s.prefs.project_panel.view.columns[3].width, 140.0);
    assert!(s.execute("project.columns.resize", json!({"column": "Frame Rate", "width": 140})).is_err(), "not shown");

    // the rows carry the shown columns' text
    let rows = s.execute("project.items", json!({"bin": bin_of(&s, ids[0])})).unwrap();
    let row = rows["rows"].as_array().unwrap().iter().find(|r| r["item"] == json!(ids[0].0)).unwrap();
    assert_eq!(row["cells"]["Mood"], "calm");
    assert!(row["cells"]["Media Duration"].as_str().unwrap().contains(':'));
}

#[test]
fn sorting_by_a_column_and_reversing() {
    let mut s = demo();
    let bin = bin_of(&s, media(&s)[0]);
    let by_name = names(&s.execute("project.items", json!({"bin": bin})).unwrap());
    let mut sorted = by_name.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert!(by_name.len() > 2);
    assert_eq!(by_name, sorted, "Name ascending by default");
    // the same column again reverses
    s.execute("project.sort", json!({"column": "name"})).unwrap();
    assert!(s.prefs.project_panel.view.sort.descending);
    let rev = names(&s.execute("project.items", json!({"bin": bin})).unwrap());
    assert_eq!(rev, sorted.iter().rev().cloned().collect::<Vec<_>>());
    // durations sort numerically, not as text
    s.execute("project.sort", json!({"column": "Media Duration", "descending": false})).unwrap();
    let rows = s.execute("project.items", json!({"bin": bin})).unwrap();
    let durs: Vec<i64> =
        rows["rows"].as_array().unwrap().iter().filter_map(|r| r["item"].as_u64()).map(|i| s.project.item(ItemId(i)).unwrap().duration().0).collect();
    assert!(durs.windows(2).all(|w| w[0] <= w[1]), "{durs:?}");
    assert!(s.execute("project.sort", json!({"column": "Nope"})).is_err());
}

#[test]
fn configured_metadata_column_can_sort_before_any_item_has_the_key() {
    let mut s = demo();
    assert!(s.project.items.values().all(|it| !it.metadata.contains_key("Mood")));
    s.execute("project.columns.set", json!({"columns": ["Name", "metadata:Mood", "Unused"]})).unwrap();
    s.execute("project.sort", json!({"column": "metadata:Mood"})).unwrap();
    assert_eq!(s.prefs.project_panel.view.sort.column, "metadata:Mood");
    s.execute("project.view.set", json!({"iconSort": "metadata:Mood"})).unwrap();
    assert_eq!(s.prefs.project_panel.view.icon_sort.column, "metadata:Mood");
    s.execute("project.sort", json!({"column": "Unused"})).unwrap();
    assert!(s.execute("project.sort", json!({"column": "metadata:Unknown"})).is_err());
    assert!(s.execute("project.sort", json!({"column": "Unknown"})).is_err());
}

#[test]
fn view_presets_save_restore_and_manage() {
    let mut s = demo();
    assert!(s.execute("project.viewPreset.save", json!({})).is_err(), "no current preset yet");
    assert!(s.execute("project.viewPreset.restore", json!({"slot": 1})).is_err(), "none saved");
    s.execute("project.view.set", json!({"view": "list"})).unwrap();
    s.execute("project.columns.set", json!({"columns": ["Name", "Label"]})).unwrap();
    let r = s.execute("project.viewPreset.saveAs", json!({"name": "Logging"})).unwrap();
    assert_eq!(r["current"], 1);
    assert_eq!(r["presets"][0]["name"], "Logging");
    // change the view, then restore preset 1
    s.execute("project.view.set", json!({"view": "freeform"})).unwrap();
    s.execute("project.columns.set", json!({"columns": ["Name", "Frame Rate", "Video Info"]})).unwrap();
    s.execute("project.viewPreset.saveAs", json!({})).unwrap();
    assert_eq!(s.prefs.project_panel.presets[1].as_ref().unwrap().name, "Project View Preset 2");
    s.execute("project.viewPreset.restore", json!({"slot": 1})).unwrap();
    assert_eq!(s.prefs.project_panel.view.mode, ViewMode::List);
    assert_eq!(s.prefs.project_panel.view.columns.len(), 2);
    // Save Current View Preset overwrites the current slot
    s.execute("project.view.set", json!({"fontSize": "small"})).unwrap();
    s.execute("project.viewPreset.save", json!({})).unwrap();
    assert_eq!(s.prefs.project_panel.presets[0].as_ref().unwrap().settings.font_size, FontSize::Small);
    assert_eq!(s.prefs.project_panel.presets[0].as_ref().unwrap().name, "Logging");
    // Manage: rename and delete
    s.execute("project.viewPreset.rename", json!({"slot": 2, "name": "Grid"})).unwrap();
    assert_eq!(s.prefs.project_panel.presets[1].as_ref().unwrap().name, "Grid");
    s.execute("project.viewPreset.delete", json!({"slot": 1})).unwrap();
    assert!(s.prefs.project_panel.presets[0].is_none());
    assert_eq!(s.prefs.project_panel.current_preset, None);
    assert!(s.execute("project.viewPreset.restore", json!({"slot": 11})).is_err());
    // slots fill up
    for _ in 0..9 {
        s.execute("project.viewPreset.saveAs", json!({})).unwrap();
    }
    assert!(s.execute("project.viewPreset.saveAs", json!({})).is_err(), "all ten used");
}

#[test]
fn view_presets_persist_in_the_preferences_file() {
    let dir = std::env::temp_dir().join(format!("fc-viewpresets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("preferences.json");
    let mut s = demo();
    s.prefs_path = Some(path.clone());
    s.execute("project.columns.set", json!({"columns": ["Name", "Scene", "Shot"]})).unwrap();
    s.execute("project.viewPreset.saveAs", json!({"name": "Scenes"})).unwrap();
    let loaded = crate::autosave::Preferences::load(&path);
    assert_eq!(loaded.project_panel.presets[0].as_ref().unwrap().name, "Scenes");
    assert_eq!(loaded.project_panel.view.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Name", "Scene", "Shot"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn freeform_positions_are_undoable_and_saved_with_the_project() {
    let mut s = demo();
    let ids = media(&s);
    let bin = bin_of(&s, ids[0]);
    let lay = s.execute("project.freeform.layout", json!({"bin": bin, "width": 600})).unwrap();
    let cards = lay["cards"].as_array().unwrap();
    assert!(cards.len() >= ids.len());
    assert!(cards.iter().all(|c| c["placed"] == false), "nothing placed yet: auto grid");
    // moving two cards keeps their offsets
    let a = cards.iter().find(|c| c["item"] == json!(ids[0].0)).unwrap().clone();
    let b = cards.iter().find(|c| c["item"] == json!(ids[1].0)).unwrap().clone();
    let dx = b["x"].as_f64().unwrap() - a["x"].as_f64().unwrap();
    s.execute("project.freeform.move", json!({"items": [ids[0].0, ids[1].0], "x": 300, "y": 200, "width": 600})).unwrap();
    let pos = |s: &Session, i: ItemId| project_panel::parse_pos(s.project.item(i).unwrap().metadata.get(FREEFORM_POS).unwrap()).unwrap();
    assert_eq!((pos(&s, ids[0]).0, pos(&s, ids[0]).1), (300.0, 200.0));
    assert_eq!(pos(&s, ids[1]).0, (300.0 + dx as f32).round());
    // placed cards come first; the rest go on the grid below them
    let lay = s.execute("project.freeform.layout", json!({"bin": bin, "width": 600})).unwrap();
    let unplaced: Vec<&Value> = lay["cards"].as_array().unwrap().iter().filter(|c| c["placed"] == false).collect();
    assert!(unplaced.iter().all(|c| c["y"].as_f64().unwrap() > 200.0));
    // undo puts the card back on the grid
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.project.item(ids[0]).unwrap().metadata.contains_key(FREEFORM_POS));
    s.execute("edit.redo", json!({})).unwrap();
    // snapping and Align to Grid
    s.execute("project.freeform.options", json!({"grid": 50, "snap": true})).unwrap();
    s.execute("project.freeform.move", json!({"items": [ids[2].0], "x": 123, "y": 77})).unwrap();
    assert_eq!((pos(&s, ids[2]).0, pos(&s, ids[2]).1), (100.0, 100.0));
    s.execute("project.freeform.options", json!({"snap": false})).unwrap();
    s.execute("project.freeform.move", json!({"items": [ids[2].0], "x": 133, "y": 77})).unwrap();
    s.execute("project.freeform.alignToGrid", json!({"bin": bin})).unwrap();
    assert_eq!((pos(&s, ids[2]).0, pos(&s, ids[2]).1), (150.0, 100.0));
    assert!(ids.iter().all(|i| s.project.item(*i).unwrap().metadata.contains_key(FREEFORM_POS)), "align pins every card");
    // Clip Size
    s.execute("project.freeform.resize", json!({"items": [ids[0].0], "size": 200})).unwrap();
    assert_eq!(pos(&s, ids[0]).2, Some(200.0));
    s.execute("project.freeform.resize", json!({"items": [ids[0].0], "step": 1})).unwrap();
    assert_eq!(pos(&s, ids[0]).2, Some(250.0));
    // saved with the project (item metadata) and back
    let text = serde_json::to_string(&*s.project).unwrap();
    let p2: filmcraft_project::Project = serde_json::from_str(&text).unwrap();
    assert_eq!(p2.item(ids[0]).unwrap().metadata.get(FREEFORM_POS), s.project.item(ids[0]).unwrap().metadata.get(FREEFORM_POS));
    // the Metadata panel doesn't list the bookkeeping keys
    let m = s.execute("metadata.get", json!({"item": ids[0].0})).unwrap();
    assert!(!m["fields"].as_array().unwrap().iter().any(|f| f["name"] == FREEFORM_POS));
    // Reset to Grid
    s.execute("project.freeform.reset", json!({"bin": bin})).unwrap();
    assert!(s.project.items.values().all(|i| !i.metadata.contains_key(FREEFORM_POS)));
}

#[test]
fn freeform_stacks_and_arrangements() {
    let mut s = demo();
    let ids = media(&s);
    assert!(s.execute("project.freeform.stack", json!({"items": [ids[0].0]})).is_err(), "needs two");
    s.execute("project.freeform.move", json!({"items": [ids[0].0], "x": 400, "y": 300})).unwrap();
    s.execute("project.freeform.stack", json!({"items": [ids[0].0, ids[1].0, ids[2].0]})).unwrap();
    let bin = bin_of(&s, ids[0]);
    let lay = s.execute("project.freeform.layout", json!({"bin": bin})).unwrap();
    let card = |i: ItemId| lay["cards"].as_array().unwrap().iter().find(|c| c["item"] == json!(i.0)).unwrap().clone();
    assert_eq!(card(ids[1])["stack"], json!(ids[0].0));
    // stacked cards sit on the first card, offset
    assert!((card(ids[1])["x"].as_f64().unwrap() - 406.0).abs() < 0.01);
    assert!((card(ids[2])["y"].as_f64().unwrap() - 312.0).abs() < 0.01);
    // one undo step
    let n = s.history.undo.len();
    s.execute("project.freeform.unstack", json!({"items": [ids[0].0]})).unwrap();
    assert_eq!(s.history.undo.len(), n + 1);
    assert!(ids[..3].iter().all(|i| !s.project.item(*i).unwrap().metadata.contains_key(FREEFORM_STACK)), "unstacking the first card releases all");
    let lay = s.execute("project.freeform.layout", json!({"bin": bin})).unwrap();
    let xs: Vec<f64> =
        ids[..3].iter().map(|i| lay["cards"].as_array().unwrap().iter().find(|c| c["item"] == json!(i.0)).unwrap()["x"].as_f64().unwrap()).collect();
    assert!(xs[0] < xs[1] && xs[1] < xs[2], "released cards are spread: {xs:?}");

    // arrangements
    s.execute("project.freeform.saveArrangement", json!({"name": "Rough", "bin": bin})).unwrap();
    s.execute("project.freeform.move", json!({"items": [ids[0].0], "x": 20, "y": 20})).unwrap();
    assert_eq!(s.execute("project.freeform.arrangements", json!({"bin": bin})).unwrap()["arrangements"], json!(["Rough"]));
    s.execute("project.freeform.restoreArrangement", json!({"name": "Rough", "bin": bin})).unwrap();
    let x0 = project_panel::parse_pos(s.project.item(ids[0]).unwrap().metadata.get(FREEFORM_POS).unwrap()).unwrap().0;
    assert_eq!(x0, 400.0);
    assert!(s.execute("project.freeform.restoreArrangement", json!({"name": "Nope", "bin": bin})).is_err());
    s.execute("project.freeform.deleteArrangement", json!({"name": "Rough", "bin": bin})).unwrap();
    assert_eq!(s.execute("project.freeform.arrangements", json!({"bin": bin})).unwrap()["arrangements"], json!([]));
}

#[test]
fn bins_rename_nest_and_list() {
    let mut s = demo();
    let b = s.execute("file.newBin", json!({"name": "Footage"})).unwrap()["bin"].as_u64().unwrap();
    let inner = s.execute("file.newBin", json!({"name": "Day 1", "parent": b})).unwrap()["bin"].as_u64().unwrap();
    let ids = media(&s);
    s.execute("project.moveToBin", json!({"items": [ids[0].0], "bin": inner})).unwrap();
    s.execute("project.renameBin", json!({"bin": b, "name": "Camera"})).unwrap();
    let rows = s.execute("project.items", json!({"recursive": true})).unwrap();
    let r = rows["rows"].as_array().unwrap();
    let cam = r.iter().position(|x| x["bin"] == json!(b)).unwrap();
    assert_eq!(r[cam]["name"], "Camera");
    assert_eq!(r[cam + 1]["bin"], json!(inner));
    assert_eq!(r[cam + 2]["item"], json!(ids[0].0));
    assert_eq!(r[cam + 2]["depth"], 2);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.find_bin(filmcraft_project::BinId(b)).unwrap().name, "Footage");
    assert!(s.execute("project.renameBin", json!({"bin": b, "name": "  "})).is_err());
    // only the bin's rows without `recursive`
    let rows = s.execute("project.items", json!({"bin": inner})).unwrap();
    assert_eq!(names(&rows).len(), 1);
}

#[test]
fn usage_counts_sequence_uses() {
    let s = demo();
    let used = s
        .project
        .sequences()
        .flat_map(|q| q.as_sequence().into_iter().flat_map(|q| q.all_tracks()).flat_map(|t| t.items.iter().map(|i| i.item)).collect::<Vec<_>>())
        .next()
        .expect("the demo sequence uses an item");
    let (v, a) = project_panel::usage(&s.project, used);
    assert!(v + a > 0);
    let it = s.project.item(used).unwrap();
    let (text, _) = project_panel::cell(&s.project, it, if v > 0 { "Video Usage" } else { "Audio Usage" });
    assert_eq!(text, (if v > 0 { v } else { a }).to_string());
    assert!(!matches!(it.kind, ItemKind::Graphic { .. }));
}

/// The List view's Proxy column follows the stale rule the proxy badge shows: once the file its
/// proxy was made from is written over and read again, the column no longer says the proxy is
/// attached but that it is out of date, in the badge's words.
#[test]
fn the_proxy_column_says_a_stale_proxy_is_out_of_date() {
    fn clip(s: &mut Session, id: ItemId) -> &mut MediaClip {
        Arc::make_mut(&mut s.project).item_mut(id).and_then(|i| i.as_media_mut()).unwrap()
    }
    let mut s = demo();
    let id = media(&s)[0];
    let proxy_cell = |s: &Session| project_panel::cell(&s.project, s.project.item(id).unwrap(), "Proxy").0;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.mov");
    std::fs::write(&file, b"the file the proxy is made from").unwrap();
    let path = file.to_string_lossy().into_owned();
    let record = crate::media_pool::read_record(&path, &*s.services, crate::media_pool::Identify::Required).unwrap();
    let m = clip(&mut s, id);
    m.media = MediaRef::File { path };
    m.identity = record.identity;
    m.last_read = Some(record.clone());
    m.attach_proxy(MediaRef::File { path: "proxy.mp4".into() }, Some(record));
    s.execute("media.refreshChanged", json!({})).unwrap();
    let [_, attached, out_of_date] = project_panel::PROXY_WORDS;
    assert_eq!(proxy_cell(&s), attached, "made from the file as it is");
    std::fs::write(&file, b"another file, written over the one the proxy is made from").unwrap();
    s.execute("media.refreshChanged", json!({})).unwrap();
    assert_eq!(proxy_cell(&s), out_of_date, "the column and the proxy badge say the same of a stale proxy");
}

#[test]
fn select_all_selects_every_project_item() {
    let mut s = demo();
    assert!(s.project.items.len() >= 3);
    s.state.project_selection.clear();
    let r = s.execute("project.selectAll", json!({})).unwrap();
    assert_eq!(r["selected"].as_u64(), Some(s.project.items.len() as u64));
    assert_eq!(s.state.project_selection.len(), s.project.items.len());
    assert!(s.project.items.keys().all(|i| s.state.project_selection.contains(i)));
    s.execute("project.deselectAll", json!({})).unwrap();
    assert!(s.state.project_selection.is_empty());
    // the timeline Select All still selects timeline clips and leaves the Project panel alone
    s.execute("project.selectAll", json!({})).unwrap();
    let before = s.state.project_selection.clone();
    s.execute("edit.selectAll", json!({})).unwrap();
    assert!(!s.state.selection.is_empty());
    assert_eq!(s.state.project_selection, before);
}

#[test]
fn project_copy_pastes_snapshots_into_the_chosen_bin() {
    let mut s = demo();
    let source = *s.project.items.keys().next().unwrap();
    let original = s.project.item(source).unwrap().clone();
    let bin = s.execute("file.newBin", json!({"name": "Copies"})).unwrap()["bin"].as_u64().unwrap();
    s.execute("project.select", json!({"items": [source.0]})).unwrap();
    assert_eq!(s.execute("project.copy", json!({})).unwrap()["copied"], json!(1));

    // Changing the selection does not change what Paste copied.
    s.execute("project.select", json!({"items": []})).unwrap();
    let pasted = s.execute("project.paste", json!({"bin": bin})).unwrap()["items"][0].as_u64().unwrap();
    let pasted = filmcraft_project::ItemId(pasted);
    assert_ne!(pasted, source);
    let item = s.project.item(pasted).unwrap();
    assert_eq!(item.name, original.name);
    assert_eq!(item.label, original.label);
    assert_eq!(item.kind, original.kind);
    assert_eq!(item.metadata, original.metadata);
    assert_eq!(item.split, original.split);
    assert_eq!(s.state.project_selection, vec![pasted]);
    assert!(
        s.project
            .root
            .find_bin(filmcraft_project::BinId(bin))
            .unwrap()
            .children
            .iter()
            .any(|entry| { matches!(entry, filmcraft_project::BinEntry::Item(id) if *id == pasted) })
    );
    assert_eq!(s.undo().as_deref(), Some("Paste"));
    assert!(s.project.item(pasted).is_none());
}

#[test]
fn project_paste_remaps_a_copied_subclip_to_its_copied_parent() {
    let mut s = demo();
    let parent = media(&s)[0];
    let subclip = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Copied subclip",
        Label::Iris,
        ItemKind::Subclip { parent, range: TimeRange::new(Tick::ZERO, Tick(100)), restrict_trims: true },
        None,
    );
    s.state.project_selection = vec![parent, subclip];
    s.execute("project.copy", json!({})).unwrap();
    let pasted = s.execute("project.paste", json!({})).unwrap()["items"].as_array().unwrap().iter().map(|id| ItemId(id.as_u64().unwrap())).collect::<Vec<_>>();
    let pasted_parent = pasted[0];
    let pasted_subclip = pasted[1];
    assert_ne!(pasted_parent, parent);
    assert_ne!(pasted_subclip, subclip);
    assert!(matches!(s.project.item(pasted_subclip).map(|item| &item.kind), Some(ItemKind::Subclip { parent, .. }) if *parent == pasted_parent));
}

#[test]
fn project_paste_rejects_a_subclip_whose_parent_was_deleted() {
    let mut s = demo();
    let parent = media(&s)[0];
    let subclip = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Orphaned subclip",
        Label::Iris,
        ItemKind::Subclip { parent, range: TimeRange::new(Tick::ZERO, Tick(100)), restrict_trims: false },
        None,
    );
    s.state.project_selection = vec![subclip];
    s.execute("project.copy", json!({})).unwrap();
    let before = s.project.clone();
    std::sync::Arc::make_mut(&mut s.project).items.remove(&parent);
    let after_delete = s.project.clone();

    let error = s.execute("project.paste", json!({})).unwrap_err().to_string();
    assert!(error.contains("parent item"));
    assert_eq!(s.project, after_delete, "a rejected paste must not commit partial items");
    assert_ne!(s.project, before);
}

#[test]
fn project_copy_and_cut_keep_source_graphics_consistent() {
    let mut s = demo();
    let graphic = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Shared title",
        Label::Rose,
        ItemKind::Graphic { width: 1920, height: 1080, rate: filmcraft_time::FrameRate::FPS_30 },
        None,
    );
    let design = filmcraft_project::SourceGraphic::default();
    std::sync::Arc::make_mut(&mut s.project).source_graphics.insert(graphic, design.clone());
    s.state.project_selection = vec![graphic];
    s.execute("project.copy", json!({})).unwrap();
    let pasted = ItemId(s.execute("project.paste", json!({})).unwrap()["items"][0].as_u64().unwrap());
    assert_eq!(s.project.source_graphics.get(&pasted), Some(&design));

    s.state.project_selection = vec![graphic];
    s.execute("project.cut", json!({})).unwrap();
    assert!(s.project.item(graphic).is_none());
    assert!(!s.project.source_graphics.contains_key(&graphic));
    assert_eq!(s.project.source_graphics.get(&pasted), Some(&design));
}

#[test]
fn project_cut_retains_the_complete_parent_chain_of_an_uncut_nested_subclip() {
    let mut s = demo();
    let media = media(&s)[0];
    let parent = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Parent subclip",
        Label::Iris,
        ItemKind::Subclip { parent: media, range: TimeRange::new(Tick::ZERO, Tick(200)), restrict_trims: false },
        None,
    );
    let child = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Uncut child",
        Label::Iris,
        ItemKind::Subclip { parent, range: TimeRange::new(Tick::ZERO, Tick(100)), restrict_trims: false },
        None,
    );

    s.state.project_selection = vec![media, parent];
    s.execute("project.cut", json!({})).unwrap();

    assert!(s.project.item(media).is_some(), "the uncut child's root media must remain resolvable");
    assert!(s.project.item(parent).is_some(), "the uncut child's direct parent must remain resolvable");
    assert!(matches!(s.project.item(child).map(|item| &item.kind), Some(ItemKind::Subclip { parent: id, .. }) if *id == parent));
}

#[test]
fn project_cut_retains_a_parent_chain_deeper_than_sixteen_subclips() {
    let mut s = demo();
    let root = media(&s)[0];
    let mut chain = vec![root];
    for depth in 0..20 {
        let parent = *chain.last().unwrap();
        let id = std::sync::Arc::make_mut(&mut s.project).add_item(
            &format!("Nested {depth}"),
            Label::Iris,
            ItemKind::Subclip { parent, range: TimeRange::new(Tick::ZERO, Tick(100)), restrict_trims: false },
            None,
        );
        chain.push(id);
    }
    let leaf = *chain.last().unwrap();

    // cut every ancestor but not the leaf: the leaf must still resolve all the way up
    s.state.project_selection = chain[..chain.len() - 1].to_vec();
    s.execute("project.cut", json!({})).unwrap();

    for id in &chain {
        assert!(s.project.item(*id).is_some(), "ancestor {id:?} of the uncut leaf must remain");
    }
    assert!(s.project.item(leaf).is_some());
}

#[test]
fn select_all_in_a_bin_skips_closed_bins_and_other_bins() {
    // #456: Cmd+A in the Project panel selected every item in the project, closed bins included
    let mut s = demo();
    let outer = s.execute("file.newBin", json!({"name": "Footage A"})).unwrap()["bin"].as_u64().unwrap();
    let inner = s.execute("file.newBin", json!({"name": "Day 1", "parent": outer})).unwrap()["bin"].as_u64().unwrap();
    let ids = media(&s);
    assert!(ids.len() >= 2);
    s.execute("project.moveToBin", json!({"items": [ids[0].0], "bin": outer})).unwrap();
    s.execute("project.moveToBin", json!({"items": [ids[1].0], "bin": inner})).unwrap();
    s.state.project_selection.clear();

    // only the bin's own items: the closed sub-bin's item stays unselected
    let r = s.execute("project.selectAll", json!({"bin": outer})).unwrap();
    assert_eq!(r["selected"].as_u64(), Some(1));
    assert_eq!(s.state.project_selection, vec![ids[0]]);

    // a sub-bin twirled open in List view counts
    s.execute("project.selectAll", json!({"bin": outer, "expanded": [inner]})).unwrap();
    let mut sel = s.state.project_selection.clone();
    sel.sort();
    assert_eq!(sel, vec![ids[0], ids[1]]);

    // the root: its direct items only, nothing from the (closed) bins
    let root = s.project.root.id;
    let mut want: Vec<ItemId> = s
        .project
        .root
        .children
        .iter()
        .filter_map(|e| if let BinEntry::Item(i) = e { Some(*i) } else { None })
        .filter(|i| s.project.item(*i).is_some_and(|it| project_panel::listed(&s.project, it)))
        .collect();
    want.sort();
    s.execute("project.selectAll", json!({"bin": root.0})).unwrap();
    let mut sel = s.state.project_selection.clone();
    sel.sort();
    assert_eq!(sel, want);
    assert!(!sel.contains(&ids[0]) && !sel.contains(&ids[1]));
    assert!(sel.len() < s.project.items.len());

    // an open bin inside a closed one is not shown, so it does not count either
    s.execute("project.selectAll", json!({"bin": root.0, "expanded": [inner]})).unwrap();
    assert!(!s.state.project_selection.contains(&ids[1]));
    // ... but open all the way down, it does
    s.execute("project.selectAll", json!({"bin": root.0, "expanded": [outer, inner]})).unwrap();
    assert!(s.state.project_selection.contains(&ids[0]) && s.state.project_selection.contains(&ids[1]));
}

#[test]
fn select_all_rejects_bad_bins_without_touching_the_selection() {
    let mut s = demo();
    let ids = media(&s);
    let root = s.project.root.id.0;
    s.execute("project.select", json!({"items": [ids[0].0]})).unwrap();
    for p in [
        json!({"bin": 987_654_321u64}),
        json!({"bin": "footage"}),
        json!({"bin": -1}),
        json!({"bin": root, "expanded": "all"}),
        json!({"bin": root, "expanded": ["x"]}),
    ] {
        assert!(s.execute("project.selectAll", p.clone()).is_err(), "{p}");
        assert_eq!(s.state.project_selection, vec![ids[0]], "{p}");
    }
    // unknown ids in `expanded` are simply not open bins
    assert!(s.execute("project.selectAll", json!({"bin": root, "expanded": [987_654_321u64]})).is_ok());
    // `bin: null` is the same as no bin: the whole project
    let r = s.execute("project.selectAll", json!({"bin": null})).unwrap();
    assert_eq!(r["selected"].as_u64(), Some(s.project.items.len() as u64));
}

#[test]
fn metadata_identity_survives_columns_sort_edit_and_reload() {
    use filmcraft_project::find::{FindOp, FindQuery, metadata_id};
    let mut s = demo();
    let ids = media(&s);
    let a = ids[0];
    let b = ids[1];
    let name = s.project.item(a).unwrap().name.clone();
    s.execute(
        "metadata.set",
        json!({"item": a.0, "fields": {
            "metadata:Scene": "upper", "metadata:scene": "lower", "metadata:Name": "z custom",
            "metadata:Label": "not a label", "metadata:File Path": "original path",
            "metadata:Mood": "z", "metadata:mood": "a", "metadata:Blank": "",
            "metadata:metadata:Name": "literal prefix", "metadata:Name (metadata)": "literal suffix", "metadata:résumé": "unicode"
        }}),
    )
    .unwrap();
    s.execute("metadata.set", json!({"item": b.0, "field": "metadata:Name", "value": "a custom"})).unwrap();
    let columns = project_panel::all_columns(&s.project);
    for key in ["metadata:Name", "metadata:Label", "metadata:File Path", "metadata:scene", "Mood", "mood", "metadata:metadata:Name", "Name (metadata)"] {
        assert!(columns.iter().any(|c| c == key), "missing {key}");
    }
    s.execute("project.columns.set", json!({"columns": ["Name", "metadata:Name", "Scene", "metadata:scene", "Mood", "mood"]})).unwrap();
    s.execute("project.columns.resize", json!({"column": "mood", "width": 171})).unwrap();
    let cols = &s.prefs.project_panel.view.columns;
    assert_eq!(cols.iter().find(|c| c.name == "mood").unwrap().width, 171.0);
    assert_ne!(cols.iter().find(|c| c.name == "Mood").unwrap().width, 171.0);
    s.execute("project.sort", json!({"column": "metadata:Name", "descending": false})).unwrap();
    let mut order = vec![a, b];
    project_panel::sort_items(&s.project, &mut order, &s.prefs.project_panel.view.sort);
    assert_eq!(order, vec![b, a]);
    let it = s.project.item(a).unwrap();
    for (key, expected) in
        [("Name", name.as_str()), ("metadata:Name", "z custom"), ("Scene", "upper"), ("metadata:scene", "lower"), ("Mood", "z"), ("mood", "a")]
    {
        assert_eq!(project_panel::cell(&s.project, it, key).0, expected);
    }
    assert_eq!(project_panel::cell(&s.project, it, "Name (metadata)").0, "literal suffix");
    assert_eq!(project_panel::cell(&s.project, it, "metadata:metadata:Name").0, "literal prefix");
    assert_eq!(FindQuery::simple(&metadata_id("Name"), FindOp::Matches, "z custom").find(&s.project), vec![a]);
    assert_eq!(FindQuery::simple("scene", FindOp::Matches, "lower").find(&s.project), vec![a]);
    assert_eq!(FindQuery::simple("SCENE", FindOp::Matches, "upper").find(&s.project), vec![]);
    let fields = crate::panels::metadata_fields(&s.project, a, String::from);
    assert_eq!(fields.iter().filter(|f| f.name == "Name").count(), 2);
    assert!(fields.iter().any(|f| f.id == "metadata:Label" && f.editable && f.value == "not a label"));
    let n = s.history.undo.len();
    s.execute("metadata.set", json!({"item": a.0, "field": "metadata:Name", "value": "edited"})).unwrap();
    assert_eq!(s.project.item(a).unwrap().name, name);
    assert_eq!(s.history.undo.len(), n + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.item(a).unwrap().metadata["Name"], "z custom");
    s.execute("edit.redo", json!({})).unwrap();
    let back = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap().project;
    assert_eq!(back.item(a).unwrap().metadata, s.project.item(a).unwrap().metadata);
    assert_eq!(back.item(a).unwrap().metadata.get("Blank").map(String::as_str), Some(""));
    assert!(!back.item(b).unwrap().metadata.contains_key("Blank"));
    let prefs: crate::autosave::Preferences = serde_json::from_str(&serde_json::to_string(&s.prefs).unwrap()).unwrap();
    assert_eq!(prefs.project_panel, s.prefs.project_panel);
}

#[test]
fn metadata_clear_removes_a_stored_empty_value_once() {
    let mut s = demo();
    let id = media(&s)[0];
    s.execute("metadata.set", json!({"item": id.0, "field": "metadata:Mood", "value": ""})).unwrap();
    assert_eq!(s.project.item(id).unwrap().metadata["Mood"], "");

    let clear = json!({"item": id.0, "field": "Mood", "value": ""});
    assert_eq!(s.execute("metadata.set", clear.clone()).unwrap()["changed"], true);
    assert!(!s.project.item(id).unwrap().metadata.contains_key("Mood"));
    assert_eq!(s.execute("metadata.set", clear).unwrap()["changed"], false);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.item(id).unwrap().metadata["Mood"], "");
}

#[test]
fn explicit_metadata_rejects_invalid_keys_atomically() {
    let mut s = demo();
    let id = media(&s)[0];
    for key in ["metadata:", "metadata:   "] {
        let before = filmcraft_format::encode(&s.project, false);
        assert!(s.execute("metadata.set", json!({"item": id.0, "fields": {key: "x", "metadata:valid": "y"}})).is_err());
        assert_eq!(filmcraft_format::encode(&s.project, false), before);
    }
    assert!(s.execute("metadata.set", json!({"item": id.0, "field": format!("metadata:{FREEFORM_POS}"), "value": "x"})).is_err());
    assert!(s.execute("metadata.set", json!({"item": u64::MAX, "field": "metadata:Name", "value": "x"})).is_err());
}

#[test]
fn project_paste_keeps_a_custom_label_color() {
    let mut s = demo();
    let source = media(&s)[0];
    let color: filmcraft_project::HexColor = serde_json::from_value(json!("#112233")).unwrap();
    std::sync::Arc::make_mut(&mut s.project).item_mut(source).unwrap().custom_label_color = Some(color);
    s.state.project_selection = vec![source];
    s.execute("project.copy", json!({})).unwrap();
    let pasted = ItemId(s.execute("project.paste", json!({})).unwrap()["items"][0].as_u64().unwrap());
    assert_eq!(s.project.item(pasted).unwrap().custom_label_color, Some(color));
}

#[test]
fn project_cut_of_the_active_sequence_repairs_the_editor_state() {
    let mut s = demo();
    let active = s.state.active_sequence.expect("the demo project has an active sequence");
    s.state.project_selection = vec![active];
    s.execute("project.cut", json!({})).unwrap();
    // an unreferenced sequence is removed; no stale reference to it may remain
    assert!(s.project.item(active).is_none());
    assert_ne!(s.state.active_sequence, Some(active));
    assert!(!s.state.open_sequences.contains(&active));
}

/// New Item / File ▸ New take an optional `bin` and make the item there (#4093).
#[test]
fn new_items_land_in_the_given_bin() {
    let mut s = Session::default();
    let root = s.project.root.id.0;
    let bin = s.execute("file.newBin", json!({"name": "Shots"})).unwrap()["bin"].as_u64().unwrap();
    let cases = [
        ("file.newSequence", json!({"name": "In bin", "bin": bin}), "sequence"),
        ("file.newAdjustmentLayer", json!({"bin": bin}), "item"),
        ("file.newBarsAndTone", json!({"bin": bin}), "item"),
        ("file.newBlackVideo", json!({"seconds": 2.0, "bin": bin}), "item"),
        ("file.newColorMatte", json!({"color": "#ff0000", "bin": bin}), "item"),
        ("file.newCountingLeader", json!({"bin": bin}), "item"),
        ("file.newTransparentVideo", json!({"bin": bin}), "item"),
    ];
    for (command, params, key) in cases {
        let id = ItemId(s.execute(command, params).unwrap()[key].as_u64().unwrap());
        assert_eq!(bin_of(&s, id), bin, "{command} lands in the bin");
        // and not in the root, which only lists the bin itself
        assert!(!s.project.root.children.iter().any(|c| matches!(c, BinEntry::Item(i) if *i == id)), "{command} is not in the root");
    }
    // without a bin, or with null, they still land in the project root
    for params in [json!({}), json!({"bin": null})] {
        let id = ItemId(s.execute("file.newBarsAndTone", params).unwrap()["item"].as_u64().unwrap());
        assert_eq!(bin_of(&s, id), root);
        let id = ItemId(s.execute("file.newSequence", json!({"bin": null})).unwrap()["sequence"].as_u64().unwrap());
        assert_eq!(bin_of(&s, id), root);
    }
    // a bin that is not there is an error, and makes nothing
    let (items, undo) = (s.project.items.len(), s.history.undo.len());
    for (command, params) in
        [("file.newSequence", json!({"bin": 987_654})), ("file.newBlackVideo", json!({"bin": 987_654})), ("file.newAdjustmentLayer", json!({"bin": "x"}))]
    {
        assert!(s.execute(command, params).is_err(), "{command} refuses an unknown bin");
    }
    assert_eq!((s.project.items.len(), s.history.undo.len()), (items, undo));
}

/// The Project panel cells of a subclip chain read its media: the streams from the media, Frame
/// Rate and Media Duration at its rate.
#[test]
fn a_subclip_of_a_subclip_shows_its_media_cells_in_the_project_panel() {
    // the whole four seconds, so the subclips' Media Duration is the media's
    let (s, media, direct, nested) = crate::media_test_util::subclip_chain(0, 100);
    let cell = |id: ItemId, column: &str| project_panel::cell(&s.project, s.project.item(id).unwrap(), column).0;
    assert!(!cell(media, "Video Info").is_empty(), "the bars carry picture");
    for column in ["Frame Rate", "Media Duration", "Video Info"] {
        assert_eq!(cell(nested, column), cell(direct, column), "{column} of a subclip of a subclip");
        assert_eq!(cell(nested, column), cell(media, column), "{column} follows the chain to the media");
    }
}
