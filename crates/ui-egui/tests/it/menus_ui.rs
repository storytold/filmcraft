//! Headless UI tests of the M3.11 menu long tail: Find, Create Search Bin (and its Project panel
//! rows), Project Settings, Scene Edit Detection, Simplify Sequence, Automate to Sequence,
//! Normalize Mix Track, Dynamic Audio Waveforms, Reveal Log Files and the System Compatibility
//! Report, and Clip ▸ Source Settings… for camera raw footage, all driven by automation id through
//! the control channel.

use std::sync::mpsc::channel;

use crate::support::{Drive, build, builder, demo_session, driver, start};
use filmcraft_engine::project::ItemId;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new() -> Self {
        let s = demo_session();
        let (tx, rx) = channel();
        let mut app = FilmcraftApp::new(s).with_control(rx);
        // never hand paths to the real OS opener from a test
        app.hooks.open_path = Some(Box::new(|_, _| Ok(())));
        let harness = build(builder(), app);
        start(Driver { harness, tx })
    }

    fn item_named(&mut self, name: &str) -> u64 {
        self.app().session.project.items.values().find(|i| i.name == name).unwrap().id.0
    }

    fn dialog_open(&mut self) -> bool {
        self.app().ui.extras.dialog.is_some()
    }
}

#[test]
fn menu_items_toggles_and_help() {
    let mut d = Driver::new();
    let menus = d.ok("ui.menu.list", json!({}));
    let find = |id: &str| menus.as_array().unwrap().iter().find(|m| m["id"] == id).cloned().unwrap_or_else(|| panic!("{id} not in menus"));
    assert_eq!(find("view.dynamicAudioWaveforms")["checked"], true);
    assert_eq!(find("help.systemCompatibilityReport")["path"], json!(["Help"]));
    assert_eq!(find("file.mediaProperties")["path"], json!(["File", "Get Media File Properties for"]));
    assert_eq!(find("clip.sceneEditDetection")["label"], "Scene Edit Detection…");
    // Dynamic Audio Waveforms toggles
    d.menu("view.dynamicAudioWaveforms");
    assert!(!d.app().ui.extras.dynamic_waveforms);
    let menus = d.ok("ui.menu.list", json!({}));
    assert_eq!(menus.as_array().unwrap().iter().find(|m| m["id"] == "view.dynamicAudioWaveforms").unwrap()["checked"], false);
    // System Compatibility Report
    assert_eq!(d.menu("help.systemCompatibilityReport")["dialog"], "systemReport");
    assert!(d.has("systemReport.ok"));
    d.click("systemReport.ok");
    assert!(!d.dialog_open());
    // Reveal Log Files writes this session's log and reveals it
    let r = d.menu("help.revealLogFiles");
    let path = r["path"].as_str().unwrap().to_string();
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"os\""));
    assert_eq!(d.app().ui.extras.opened.last(), Some(&path));
    let _ = std::fs::remove_file(&path);
    // Import from Media Browser needs a Media Browser selection
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "file.importFromMediaBrowser"}))["ok"], false);
}

/// #2623: the engine's on/off commands in the Sequence and Markers menus show their state, so
/// choosing one visibly turns it on or off.
#[test]
fn engine_toggles_show_their_checkmark() {
    let mut d = Driver::new();
    let checked = |d: &mut Driver, id: &str| {
        let menus = d.ok("ui.menu.list", json!({}));
        menus.as_array().unwrap().iter().find(|m| m["id"] == id).unwrap_or_else(|| panic!("{id} not in menus"))["checked"].clone()
    };
    for (id, on) in [
        ("sequence.snap", true),
        ("sequence.linkedSelection", true),
        ("sequence.selectionFollowsPlayhead", false),
        ("sequence.showThroughEdits", false),
        ("markers.rippleSequenceMarkers", false),
        ("markers.copyPasteIncludesSequenceMarkers", false),
    ] {
        assert_eq!(checked(&mut d, id), json!(on), "{id} before");
        d.menu(id);
        assert_eq!(checked(&mut d, id), json!(!on), "{id} after choosing it");
    }
    assert!(d.app().session.state.ripple_sequence_markers);
    d.menu("markers.rippleSequenceMarkers");
    assert_eq!(checked(&mut d, "markers.rippleSequenceMarkers"), json!(false));
    assert!(!d.app().session.state.ripple_sequence_markers);
}

#[test]
fn import_image_sequence_from_the_file_menu_and_media_browser() {
    let dir = std::env::temp_dir().join(format!("fc-ui-imgseq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<String> = (1..=5)
        .map(|n| {
            let p = dir.join(format!("plate_{n:03}.png"));
            image::RgbaImage::from_pixel(16, 9, image::Rgba([n as u8 * 40, 0, 0, 255])).save(&p).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    let mut d = Driver::new();
    let menus = d.ok("ui.menu.list", json!({}));
    let item = menus.as_array().unwrap().iter().find(|m| m["id"] == "file.importImageSequence").cloned().expect("File ▸ Import Image Sequence…");
    assert_eq!(item["path"], json!(["File"]));
    // File ▸ Import Image Sequence… with the first frame chosen
    let r = d.ok("ui.menu.invoke", json!({"id": "file.importImageSequence", "params": {"path": paths[0]}}));
    assert_eq!(r["imageSequences"][0]["frames"], 5);
    let id = ItemId(r["items"][0].as_u64().unwrap());
    let kind = d.app().session.project.item(id).unwrap().as_media().unwrap().info.kind;
    assert_eq!(kind, filmcraft_media::MediaKind::ImageSequence);
    // Media Browser ▸ Import as Image Sequence (the selection, from frame 3)
    d.exec("mediaBrowser.select", json!({"paths": [paths[2]]}));
    let r = d.ok("ui.menu.invoke", json!({"id": "file.importFromMediaBrowser", "params": {"imageSequence": true}}));
    assert_eq!(r["imageSequences"][0]["frames"], 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn find_dialog_and_search_bins() {
    let mut d = Driver::new();
    d.ok("ui.set", json!({"focused": "Project"}));
    assert_eq!(d.menu("edit.find")["dialog"], "find");
    for id in
        ["find.scope.project", "find.row.0.column", "find.row.0.operator", "find.row.0.text", "find.row.1.text", "find.match.any", "find.ok", "find.cancel"]
    {
        assert!(d.has(id), "{id}");
    }
    d.ok(
        "ui.set",
        json!({"menuDialog": {"rows": [{"column": "Name", "operator": "beginsWith", "text": "Neon"}, {"column": "Name", "operator": "contains", "text": ""}]}}),
    );
    d.click("find.ok");
    let neon = d.item_named("Neon_Loop.mov");
    assert_eq!(d.app().session.state.project_selection, vec![ItemId(neon)]);
    assert!(d.dialog_open(), "Find stays open until Done");
    d.click("find.cancel");
    assert!(!d.dialog_open());
    // timeline Find from the Timeline panel
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.menu("edit.find");
    assert_eq!(d.app().ui.extras.dialog.as_ref().unwrap().params["scope"], "timeline");
    d.ok("ui.set", json!({"menuDialog": {"rows": [{"column": "Name", "operator": "contains", "text": "forest"}]}}));
    d.click("find.ok");
    assert_eq!(d.app().session.state.selection.len(), 1);
    d.click("find.cancel");

    // Create Search Bin, shown in the Project panel's list view with its live contents
    d.exec("project.view.set", json!({"view": "list"}));
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.menu("file.newSearchBin");
    assert!(d.has("searchBin.text") && d.has("searchBin.column"));
    d.ok("ui.set", json!({"menuDialog": {"text": "ocean", "name": "Ocean shots"}}));
    d.click("searchBin.ok");
    let bin = d.app().session.project.search_bins[0].id.0;
    d.frames(3);
    assert!(d.has(&format!("project.searchBin.{bin}")));
    d.click(&format!("project.searchBin.{bin}"));
    let ocean = d.item_named("Ocean_Sunset.mp4");
    assert!(d.app().ui.expanded_bins.contains(&bin));
    let items = d.ok("ui.elements", json!({"prefix": format!("project.item.{ocean}")}));
    assert!(!items.as_array().unwrap().is_empty(), "listed under the expanded search bin: {items}");
}

#[test]
fn project_settings_dialog() {
    let mut d = Driver::new();
    assert_eq!(d.menu("file.projectSettings.scratchDisks")["dialog"], "projectSettings");
    assert_eq!(d.app().ui.extras.dialog.as_ref().unwrap().params["tab"], "scratchDisks");
    for id in ["projectSettings.scratch.captured", "projectSettings.scratch.videoPreviews.browse", "projectSettings.scratch.autoSave.same"] {
        assert!(d.has(id), "{id}");
    }
    d.click("projectSettings.tab.general");
    for id in ["projectSettings.renderer", "projectSettings.videoDisplay", "projectSettings.titleSafe.horizontal", "projectSettings.captureFormat"] {
        assert!(d.has(id), "{id}");
    }
    d.ok(
        "ui.set",
        json!({"menuDialog": {"titleSafe": [15.0, 12.0], "renderer": filmcraft_engine::project_tools::RENDERER_SOFTWARE, "captured": "/tmp/fc-captured"}}),
    );
    d.click("projectSettings.tab.ingest");
    assert!(d.has("projectSettings.ingest.enabled"));
    d.click("projectSettings.ok");
    assert!(!d.dialog_open());
    let st = d.app().session.project.settings.clone();
    assert_eq!(st.title_safe, (15.0, 12.0));
    assert_eq!(st.renderer, filmcraft_engine::project_tools::RENDERER_SOFTWARE);
    assert_eq!(st.scratch.captured.as_deref(), Some("/tmp/fc-captured"));
    assert!(filmcraft_ui_egui::panels::menu_dialogs::software_renderer(d.app()));
}

#[test]
fn clip_and_sequence_dialogs() {
    let mut d = Driver::new();
    // Scene Edit Detection needs a selected video clip
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "clip.sceneEditDetection"}))["ok"], false);
    let c = d.app().session.active_sequence().unwrap().video_tracks[0].items[0].id.0;
    d.exec("timeline.select", json!({"clips": [c]}));
    d.menu("clip.sceneEditDetection");
    for id in ["sceneDetect.applyCuts", "sceneDetect.createSubclips", "sceneDetect.generateMarkers", "sceneDetect.sensitivity", "sceneDetect.ok"] {
        assert!(d.has(id), "{id}");
    }
    d.click("sceneDetect.cancel");
    assert!(!d.dialog_open());
    // Normalize Mix Track
    d.menu("sequence.normalizeMixTrack");
    d.ok("ui.set", json!({"menuDialog": {"db": -6.0}}));
    d.click("normalizeMix.ok");
    assert!(!d.dialog_open());
    assert!(d.app().session.active_sequence().unwrap().master_volume_db != 0.0);
    // Simplify Sequence
    let n = d.app().session.project.items.len();
    d.menu("sequence.simplify");
    assert!(d.has("simplify.keep.audio") && d.has("simplify.closeGaps"));
    d.click("simplify.closeGaps");
    d.click("simplify.ok");
    assert_eq!(d.app().session.project.items.len(), n + 1);
    let active = d.app().session.state.active_sequence.unwrap();
    assert_eq!(d.app().session.project.item(active).unwrap().name, "Main Edit (Simplified)");
    // Automate to Sequence into a new sequence
    d.exec("file.newSequence", json!({"name": "Auto"}));
    let ids: Vec<u64> = ["Ocean_Sunset.mp4", "Misty_Forest.mp4"].iter().map(|n| d.item_named(n)).collect();
    d.exec("project.select", json!({"items": ids}));
    assert_eq!(d.menu("clip.automateToSequence")["dialog"], "automate");
    d.click("automate.method.overwrite");
    d.click("automate.ordering.selection");
    d.click("automate.ok");
    assert!(!d.dialog_open());
    let q = d.app().session.active_sequence().unwrap().clone();
    assert_eq!(q.video_tracks[0].items.iter().map(|i| i.item.0).collect::<Vec<_>>(), ids);
    // Get Media File Properties for ▸ Selection shows the probe info
    d.exec("project.select", json!({"items": [ids[0]]}));
    assert_eq!(d.menu("file.mediaProperties")["dialog"], "properties");
    assert_eq!(d.app().ui.extras.dialog.as_ref().unwrap().info[0]["video"]["width"], 1920);
    d.click("properties.ok");
    assert!(!d.dialog_open());
}

/// #29: File ▸ New ▸ Color Matte… asks for the color (and name, size, duration), and an existing
/// matte's color can be changed afterwards (double-click in the Project panel, or
/// `project.matteColor`), which used to leave every matte stuck at its first, dark grey color.
#[test]
fn color_matte_dialog_picks_and_changes_the_color() {
    let mut d = Driver::new();
    let matte_color = |d: &mut Driver, id: u64| match &d.app().session.project.item(ItemId(id)).unwrap().kind {
        filmcraft_engine::project::ItemKind::Media(m) => match &m.media {
            filmcraft_engine::project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { color }) => filmcraft_color::to_hex(*color),
            g => panic!("not a matte: {g:?}"),
        },
        _ => panic!("not media"),
    };
    assert_eq!(d.menu("file.newColorMatte")["dialog"], "colorMatte");
    for id in ["colorMatte.color", "colorMatte.name", "colorMatte.width", "colorMatte.height", "colorMatte.seconds", "colorMatte.ok"] {
        assert!(d.has(id), "{id}");
    }
    d.ok("ui.set", json!({"menuDialog": {"color": "#ff8000", "name": "Orange"}}));
    d.click("colorMatte.ok");
    assert!(!d.dialog_open());
    let orange = d.item_named("Orange");
    assert_eq!(matte_color(&mut d, orange), "#ff8000");
    // change it: the dialog starts from the current color
    d.exec("project.select", json!({"items": [orange]}));
    assert_eq!(d.menu("project.matteColor")["dialog"], "matteColor");
    assert_eq!(d.app().ui.extras.dialog.as_ref().unwrap().params["color"], "#ff8000");
    assert!(d.has("matteColor.color"));
    d.ok("ui.set", json!({"menuDialog": {"color": "#2040c0"}}));
    d.click("matteColor.ok");
    assert_eq!(matte_color(&mut d, orange), "#2040c0");
    // without a Color Matte selected there is nothing to change
    let seq = d.app().session.state.active_sequence.unwrap().0;
    d.exec("project.select", json!({"items": [seq]}));
    assert_eq!(d.call("ui.menu.invoke", json!({"id": "project.matteColor"}))["ok"], json!(false));
    assert!(!d.dialog_open());
}

/// A 24 × 16 RGGB DNG of a flat grey (12-bit, lossless JPEG): camera raw footage.
fn dng() -> Vec<u8> {
    use filmcraft_dng::tiff::tags;
    use filmcraft_dng::writer::{Compression, Options, Value, write};
    let o = Options {
        width: 24,
        height: 16,
        bits: 12,
        compression: Compression::LosslessJpeg { predictor: 1, components: 2, restart_lines: 0, pt: 0 },
        raw_tags: vec![(tags::WHITE_LEVEL, Value::Short(vec![4095]))],
        main_tags: vec![(tags::AS_SHOT_NEUTRAL, Value::rationals(&[1.0, 1.0, 1.0]))],
        ..Default::default()
    };
    write(&vec![1000u16; 24 * 16], &o)
}

/// Clip ▸ Source Settings… edits camera raw footage (white balance, exposure, demosaic) as one
/// undo step; for other footage it only says why there are no source settings.
#[test]
fn source_settings_dialog_for_camera_raw() {
    let mut d = Driver::new();
    let dir = std::env::temp_dir().join(format!("filmcraft-source-settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("A001_C001_still.dng");
    std::fs::write(&path, dng()).unwrap();
    let r = d.exec("file.import", json!({"paths": [path.to_string_lossy()]}));
    let id = r["items"][0].as_u64().unwrap();
    d.exec("project.select", json!({"items": [id]}));
    assert_eq!(d.menu("clip.sourceSettings")["dialog"], "sourceSettings");
    for k in ["whiteBalance.asShot", "whiteBalance.custom", "exposure", "demosaic.high", "demosaic.fast", "reset", "ok", "cancel"] {
        assert!(d.has(&format!("sourceSettings.{k}")), "{k}");
    }
    assert!(!d.has("sourceSettings.temperature"), "As Shot has no temperature control");
    d.click("sourceSettings.whiteBalance.custom");
    assert!(d.has("sourceSettings.temperature") && d.has("sourceSettings.tint"));
    d.ok("ui.set", json!({"menuDialog": {"temperature": 4000.0, "tint": 5.0, "exposure": 1.0}}));
    d.frames(2);
    d.click("sourceSettings.demosaic.fast");
    let undo = d.app().session.history.undo.len();
    d.click("sourceSettings.ok");
    assert!(!d.dialog_open());
    let raw = d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.unwrap();
    assert_eq!(raw.white_balance, filmcraft_dng::WhiteBalance::Custom { temperature: 4000.0, tint: 5.0 });
    assert_eq!((raw.exposure, raw.demosaic), (1.0, filmcraft_dng::DemosaicQuality::Fast));
    assert_eq!(d.app().session.history.undo.len(), undo + 1);
    // reopened, the dialog shows the item's settings; Reset to As Shot + OK develops as the file says
    d.menu("clip.sourceSettings");
    assert!(d.has("sourceSettings.temperature"));
    assert_eq!(d.app().ui.extras.dialog.as_ref().unwrap().params["exposure"], 1.0);
    d.click("sourceSettings.reset");
    d.click("sourceSettings.ok");
    assert!(d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.is_none());
    // several selected raw items: the dialog edits the first one only, and keeps a fractional
    // custom white balance as stored
    let path2 = dir.join("A001_C002_still.dng");
    std::fs::write(&path2, dng()).unwrap();
    let id2 = d.exec("file.import", json!({"paths": [path2.to_string_lossy()]}))["items"][0].as_u64().unwrap();
    d.exec("clip.sourceSettings", json!({"items": [id], "whiteBalance": "custom", "temperature": 4321.5, "tint": 2.25}));
    d.exec("project.select", json!({"items": [id, id2]}));
    d.menu("clip.sourceSettings");
    let params = d.app().ui.extras.dialog.as_ref().unwrap().params.clone();
    assert_eq!(params["items"], json!([id]));
    assert_eq!((params["temperature"].as_f64(), params["tint"].as_f64()), (Some(4321.5), Some(2.25)));
    d.click("sourceSettings.cancel");
    d.exec("clip.sourceSettings", json!({"items": [id], "reset": true}));
    d.exec("project.select", json!({"items": [id]}));
    // Cancel changes nothing
    d.menu("clip.sourceSettings");
    d.click("sourceSettings.whiteBalance.custom");
    d.click("sourceSettings.cancel");
    assert!(!d.dialog_open());
    assert!(d.app().session.project.item(ItemId(id)).unwrap().as_media().unwrap().interpret.raw.is_none());
    // other footage: an information dialog
    let ocean = d.item_named("Ocean_Sunset.mp4");
    d.exec("project.select", json!({"items": [ocean]}));
    d.menu("clip.sourceSettings");
    assert!(d.has("sourceSettings.ok") && !d.has("sourceSettings.cancel") && !d.has("sourceSettings.exposure"));
    d.click("sourceSettings.ok");
    assert!(!d.dialog_open());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reveal_in_finder_opens_an_imported_clip() {
    let dir = std::env::temp_dir().join(format!("fc-ui-reveal-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clip.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
    let mut d = Driver::new();
    let item = d.exec("file.import", json!({"paths": [path.to_string_lossy()]}))["items"][0].as_u64().unwrap();
    assert!(!d.app().session.is_enabled("file.reveal"));
    d.exec("project.select", json!({"items": [item]}));
    assert!(d.app().session.is_enabled("file.reveal"));
    let r = d.ok("ui.menu.invoke", json!({"id": "file.reveal"}));
    assert_eq!(r["paths"][0], path.to_string_lossy().as_ref());
    assert_eq!(d.app().ui.extras.opened.last().map(String::as_str), Some(path.to_string_lossy().as_ref()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project saved for the first time is listed at the top of Home's Recent list and of File ▸
/// Open Recent, both of which reopen it; Clear Recent Files empties the list (#1461).
#[test]
fn saved_projects_are_listed_in_home_and_open_recent() {
    let dir = std::env::temp_dir().join(format!("fc-ui-recent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("first cut.fcproj").to_string_lossy().to_string();
    let b = dir.join("second cut.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": a}));
    d.exec("file.newProject", json!({"name": "Second"}));
    d.exec("file.saveAs", json!({"path": b}));
    let menus = d.ok("ui.menu.list", json!({}));
    let recent: Vec<&Value> = menus.as_array().unwrap().iter().filter(|m| m["path"] == json!(["File", "Open Recent"])).collect();
    let labels: Vec<&str> = recent.iter().map(|m| m["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["second cut.fcproj", "first cut.fcproj", "Clear Recent Files"]);
    assert_eq!(recent[0]["id"], "file.openRecent.0");
    // File ▸ Open Recent reopens the older one, which moves to the top
    d.menu("file.openRecent.1");
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()));
    assert_eq!(d.app().session.prefs.general.recent_projects, [a.clone(), b.clone()]);
    // Home lists them too, newest first, and a click opens one in Edit
    d.click("header.home");
    assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Home);
    let rows = d.ok("ui.elements", json!({"prefix": "home.recent."}));
    let rows: Vec<&str> = rows.as_array().unwrap().iter().map(|e| e["label"].as_str().unwrap()).collect();
    assert_eq!(rows, ["first cut.fcproj", "second cut.fcproj"]);
    d.click("home.recent.1");
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    assert_eq!(d.app().ui.mode, filmcraft_ui_egui::state::Mode::Edit);
    // Clear Recent Files empties both lists
    d.menu("file.clearRecent");
    assert!(d.app().session.prefs.general.recent_projects.is_empty());
    let menus = d.ok("ui.menu.list", json!({}));
    let clear = menus.as_array().unwrap().iter().find(|m| m["id"] == "file.clearRecent").cloned().expect("Clear Recent Files");
    assert_eq!(clear["enabled"], false);
    assert!(!menus.as_array().unwrap().iter().any(|m| m["id"].as_str().is_some_and(|id| id.starts_with("file.openRecent."))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saving_the_project_says_where_in_the_status_bar() {
    let dir = std::env::temp_dir().join(format!("fc-ui-saved-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = Driver::new();
    let status = |d: &mut Driver| d.app().ui.status.clone();
    let first = dir.join("first.fcproj").to_string_lossy().to_string();
    d.ok("ui.menu.invoke", json!({"id": "file.saveAs", "params": {"path": first}}));
    assert_eq!(status(&mut d), format!("Project saved to {first}"));
    d.app().ui.status.clear();
    d.menu("file.save");
    assert_eq!(status(&mut d), format!("Project saved to {first}"));
    d.app().ui.status.clear();
    d.menu("file.saveAll");
    assert_eq!(status(&mut d), format!("Project saved to {first}"));
    let copy = dir.join("copy.fcproj").to_string_lossy().to_string();
    d.ok("ui.menu.invoke", json!({"id": "file.saveCopy", "params": {"path": copy}}));
    assert_eq!(status(&mut d), format!("Copy of the project saved to {copy}"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Home's Recent Projects show each project's thumbnail: the open one's from the session at once,
/// the others read from their files in the background. A project saved with no open sequence
/// has none and keeps the icon.
#[test]
fn home_recent_projects_show_their_thumbnails() {
    let dir = std::env::temp_dir().join(format!("fc-ui-recent-thumbs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let demo = dir.join("demo.fcproj").to_string_lossy().to_string();
    let empty = dir.join("empty.fcproj").to_string_lossy().to_string();
    // saved with no sequence open, so without a thumbnail
    filmcraft_engine::Session::default().execute("file.saveAs", json!({"path": empty})).unwrap();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": demo}));
    d.exec("file.open", json!({"path": empty}));
    d.click("header.home");
    // with the empty one open, the demo's is read from its file off the UI thread
    let mut shown = false;
    for _ in 0..200 {
        if d.has("home.thumbnail.1") {
            shown = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        d.frames(1);
    }
    assert!(shown, "the demo's thumbnail appears");
    assert!(!d.has("home.thumbnail.0"), "a project saved with nothing open has no thumbnail");
    // reopened and saved at another frame, the demo's comes from the session at once
    d.click("home.recent.1");
    let seq = d.app().session.state.active_sequence.unwrap();
    let before = d.app().session.thumbnail.clone().unwrap();
    d.app().session.state.playheads.insert(seq, filmcraft_time::Tick(254_016_000_000 * 4));
    d.exec("file.save", json!({}));
    assert_ne!(d.app().session.thumbnail.as_ref(), Some(&before), "a later frame makes a new thumbnail");
    d.click("header.home");
    assert!(d.has("home.thumbnail.0"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Home (the header's Home button): New Project and Open, the size cards, and the Community
/// links. A size card adds a sequence of that size to the open project and goes to Edit, so the
/// project's work is kept; New Project starts an empty one in Edit.
#[test]
fn home_starts_sequences_at_common_sizes_and_new_projects() {
    use filmcraft_ui_egui::state::Mode;
    let mut d = Driver::new();
    let before = d.app().session.project.items.len();
    d.click("header.home");
    assert_eq!(d.app().ui.mode, Mode::Home);
    for id in ["home.new", "home.open", "home.link.discord", "home.link.github"] {
        assert!(d.has(id), "{id} on Home");
    }
    let cards = d.ok("ui.elements", json!({"prefix": "home.sequence."}));
    let cards: Vec<&str> = cards.as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(
        cards,
        [
            "home.sequence.1920x1080",
            "home.sequence.3840x2160",
            "home.sequence.1080x1920",
            "home.sequence.2160x3840",
            "home.sequence.1080x1350",
            "home.sequence.1080x1080"
        ]
    );
    // Vertical 4:5 is a new 1080 × 1350 sequence beside the demo's
    d.click("home.sequence.1080x1350");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert!(d.app().session.project.items.len() > before, "the demo project is kept");
    let seq = d.app().session.active_sequence().map(|q| (q.settings.width, q.settings.height));
    assert_eq!(seq, Some((1080, 1350)));
    assert_eq!(d.app().session.state.active_sequence.map(|s| s.0), Some(d.item_named("Vertical 4:5")));
    // Opening the Home screen and editing there doesn't leave it; New Project does
    d.click("header.home");
    d.exec("file.newBin", json!({"name": "Stays on Home"}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home);
    // with unsaved changes it asks first (home_asks_to_save_changes_before_replacing_the_project)
    d.click("home.new");
    assert_eq!(d.app().ui.mode, Mode::Home);
    d.click("closeProject.dontSave");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    assert!(d.app().session.active_sequence().is_none(), "a new, empty project");
}

/// A project opened from outside Home (File ▸ Open, an agent's `file.open`) replaces Home with Edit.
#[test]
fn opening_a_project_leaves_home() {
    use filmcraft_ui_egui::state::Mode;
    let dir = std::env::temp_dir().join(format!("fc-ui-home-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cut.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": path}));
    d.ok("engine.execute", json!({"command": "mode.home", "params": {}}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home);
    d.exec("file.open", json!({"path": path}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closing the project (File ▸ Close Project) shows Home instead of empty panels.
#[test]
fn closing_the_project_shows_home() {
    use filmcraft_ui_egui::state::Mode;
    let mut d = Driver::new();
    assert_eq!(d.app().ui.mode, Mode::Edit);
    d.exec("file.closeProject", json!({"force": true}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home);
    // New Project from there goes back to Edit
    d.click("home.new");
    assert_eq!(d.app().ui.mode, Mode::Edit);
}

/// Home lists the recent projects that still exist: when the newest entries are gone, an older
/// project beyond Home's six rows is listed (At Startup ▸ Show Home chooses Home because of it).
#[test]
fn home_lists_recent_projects_that_still_exist() {
    let dir = std::env::temp_dir().join(format!("fc-ui-home-missing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let kept = dir.join("kept.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": kept}));
    let mut recent: Vec<String> = (0..9).map(|i| dir.join(format!("gone {i}.fcproj")).to_string_lossy().to_string()).collect();
    recent.push(kept.clone());
    d.app().session.prefs.general.recent_projects = recent;
    d.click("header.home");
    let rows = d.ok("ui.elements", json!({"prefix": "home.recent."}));
    let rows: Vec<&str> = rows.as_array().unwrap().iter().map(|e| e["label"].as_str().unwrap()).collect();
    assert_eq!(rows, ["kept.fcproj"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Home scrolls, so a Community link below the window has no automation element: `ui.click` must
/// not resolve a point outside the window from its full rectangle.
#[test]
fn home_registers_only_visible_community_links() {
    let mut d = Driver::new();
    d.harness.set_size(egui::vec2(1600.0, 420.0));
    d.frames(3);
    d.click("header.home");
    assert!(d.has("home.new"));
    let all = d.ok("ui.elements", json!({"prefix": "home."}));
    for e in all.as_array().unwrap() {
        let bottom = e["rect"][1].as_f64().unwrap() + e["rect"][3].as_f64().unwrap();
        assert!(bottom <= 420.0, "{} is registered below the window: {e}", e["id"]);
    }
    assert!(!d.has("home.link.discord"), "the Discord link is scrolled out of view");
}

/// Home's recent projects and New Project replace the open project, so with unsaved changes they
/// ask Save / Don't Save / Cancel first: Cancel keeps everything, Don't Save then opens the
/// chosen project, Save saves and then starts the new one.
#[test]
fn home_asks_to_save_changes_before_replacing_the_project() {
    use filmcraft_ui_egui::state::Mode;
    let dir = std::env::temp_dir().join(format!("fc-ui-home-dirty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.fcproj").to_string_lossy().to_string();
    let b = dir.join("b.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": a}));
    d.exec("file.newProject", json!({"name": "B"}));
    d.exec("file.saveAs", json!({"path": b}));
    d.exec("file.newBin", json!({"name": "Unsaved"}));
    assert!(d.app().session.is_dirty());
    d.click("header.home");
    let rows = d.ok("ui.elements", json!({"prefix": "home.recent."}));
    let row_a = rows.as_array().unwrap().iter().find(|e| e["label"] == "a.fcproj").unwrap()["id"].as_str().unwrap().to_string();
    // Cancel: nothing happens (opening a project asks with upstream's Open prompt, #3843)
    d.click(&row_a);
    assert!(d.has("openProject.cancel"), "Save / Don't Save / Cancel is asked");
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    d.click("openProject.cancel");
    assert_eq!(d.app().session.path.as_deref(), Some(b.as_str()));
    assert!(d.app().session.is_dirty(), "the changes are still there");
    assert_eq!(d.app().ui.mode, Mode::Home);
    // Don't Save: the chosen project opens, in Edit
    d.click(&row_a);
    d.click("openProject.dontSave");
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()));
    assert!(!d.app().session.is_dirty());
    assert_eq!(d.app().ui.mode, Mode::Edit);
    // Save: New Project saves the changes first
    d.exec("file.newSequence", json!({"name": "Kept", "width": 1920, "height": 1080}));
    d.frames(30); // the timeline fits the new sequence
    d.click("header.home");
    d.click("home.new");
    assert!(d.has("closeProject.save"));
    assert_eq!(d.app().session.path.as_deref(), Some(a.as_str()), "nothing replaced before the answer");
    d.click("closeProject.save");
    assert_eq!(d.app().session.path, None, "a new project");
    assert_eq!(d.app().ui.mode, Mode::Edit);
    let mut o = filmcraft_engine::Session::default();
    o.execute("file.open", json!({"path": a})).unwrap();
    assert!(o.project.items.values().any(|i| i.name == "Kept"), "the changes were saved");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Toggling proxies refreshes the project (ProjectChanged) without opening one, so Home stays up.
#[test]
fn toggling_proxies_on_home_stays_on_home() {
    use filmcraft_ui_egui::state::Mode;
    let mut d = Driver::new();
    d.click("header.home");
    d.exec("media.toggleProxies", json!({"enabled": true}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home);
    d.exec("media.toggleProxies", json!({"enabled": false}));
    d.frames(2);
    assert_eq!(d.app().ui.mode, Mode::Home);
}

/// Home checks which recent projects exist when it is shown or the list changes, not every frame:
/// a file removed while Home is up stays listed until Home is shown again.
#[test]
fn home_checks_recent_projects_when_shown_not_every_frame() {
    let dir = std::env::temp_dir().join(format!("fc-ui-home-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.fcproj").to_string_lossy().to_string();
    let mut d = Driver::new();
    d.exec("file.saveAs", json!({"path": a}));
    let rows = |d: &mut Driver| -> Vec<String> {
        let v = d.ok("ui.elements", json!({"prefix": "home.recent."}));
        v.as_array().unwrap().iter().map(|e| e["label"].as_str().unwrap().to_string()).collect()
    };
    d.click("header.home");
    assert_eq!(rows(&mut d), ["a.fcproj"]);
    std::fs::remove_file(&a).unwrap();
    d.frames(3);
    assert_eq!(rows(&mut d), ["a.fcproj"], "not checked again while Home is up");
    // leaving and coming back checks again
    d.ok("ui.set", json!({"mode": "edit"}));
    d.frames(2);
    d.click("header.home");
    assert!(rows(&mut d).is_empty());
    // so does a change of the list
    let b = dir.join("b.fcproj").to_string_lossy().to_string();
    d.exec("file.saveAs", json!({"path": b}));
    d.frames(2);
    assert_eq!(rows(&mut d), ["b.fcproj"]);
    let _ = std::fs::remove_dir_all(&dir);
}
