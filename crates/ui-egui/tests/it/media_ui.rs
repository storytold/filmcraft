//! Headless UI tests of media management: the Link Media dialog opening for a project whose media
//! moved (search a folder, link, the others follow) and not for missing proxies alone, Project panel
//! offline / proxy badges, the monitors' Toggle Proxies button, Create Proxies and Project Manager dialogs.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render the window offscreen with wgpu and write PNGs
//! there (`media-*.png`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::support::{Drive, Launch, builder, driver, save_snapshot, with_snapshots};
use egui_kittest::kittest::Queryable;
use filmcraft_engine::Session;
use filmcraft_engine::project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::json;

pub(super) fn tmp_dir(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("filmcraft-ui-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A 24 fps ProRes movie of a demo scene (our own encoder).
pub(super) fn make_movie(path: &Path, scene: DemoScene, w: u32, h: u32, frames: i64) {
    let rate = FrameRate::FPS_24;
    let dur = rate.tick_of(frames);
    let src = GeneratorSource::new(Generator::Demo(scene), w, h, rate, dur);
    let clip = MediaClip {
        media: MediaRef::Generator(Generator::Demo(scene)),
        info: src.info().clone(),
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    };
    let mut p = Project::new("fixture");
    let item = p.add_item("scene", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let mut v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, dur), rate).unwrap();
    for e in &mut v.effects {
        filmcraft_engine::project::resolve_auto_points(e, (w, h), (w, h));
    }
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let settings = filmcraft_engine::export::ExportSettings {
        format: filmcraft_engine::export::Format::ProRes,
        path: path.to_string_lossy().into_owned(),
        include_audio: false,
        ..Default::default()
    };
    let shared: filmcraft_media::SharedSource = Arc::new(src);
    let provider = move |id| (id == item).then(|| shared.clone());
    filmcraft_engine::export::export(&Arc::new(p), seq, &settings, &provider, &Default::default()).unwrap();
}

/// `<root>/p.fcproj` with a sequence of `<root>/Media/{Harbour,Night}.mov`; the media folder is
/// then moved to `<root>/Moved/Media`.
fn moved_project(root: &Path) -> String {
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let files = [media.join("Harbour.mov"), media.join("Night.mov")];
    make_movie(&files[0], DemoScene::OceanSunset, 640, 360, 24);
    make_movie(&files[1], DemoScene::CityNight, 640, 360, 24);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let rate = FrameRate::FPS_24;
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("Harbour Cut", SequenceSettings { width: 640, height: 360, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let mut at = Tick::ZERO;
    for it in items {
        let it = filmcraft_engine::project::ItemId(it);
        let d = rate.tick_of(24);
        let mut v = p.make_track_item(it, TrackKind::Video, at, TimeRange::new(Tick::ZERO, d), rate).unwrap();
        for e in &mut v.effects {
            filmcraft_engine::project::resolve_auto_points(e, (640, 360), (640, 360));
        }
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
        at += d;
    }
    s.project = Arc::new(p);
    let path = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": path})).unwrap();
    drop(s); // Close decoder files before moving their directory on Windows.
    std::fs::create_dir_all(root.join("Moved")).unwrap();
    std::fs::rename(&media, root.join("Moved").join("Media")).unwrap();
    path
}

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn new(session: Session) -> Self {
        Self::open(session, with_snapshots(builder()))
    }
    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 3, &format!("{name}.png"));
    }

    fn dialog_id(&mut self, key: &str) -> Option<String> {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array()?.iter().find(|dialog| dialog["key"] == key)?["id"].as_str().map(str::to_owned)
    }
}

/// #301: Source transport must step by frame index when frame durations need rounding.
#[test]
fn source_transport_steps_every_frame_at_a_fractional_tick_rate() {
    let rate = FrameRate::new(31, 1);
    let generator = Generator::Demo(DemoScene::OceanSunset);
    let src = GeneratorSource::new(generator.clone(), 32, 18, rate, rate.tick_of(41));
    let mut session = Session::default();
    let item = Arc::make_mut(&mut session.project).add_item(
        "31 fps source",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(generator),
            info: src.info().clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    session.execute("source.open", json!({"item": item.0})).unwrap();
    let mut d = Driver::new(session);
    for frame in 1..=40 {
        d.click("source.transport.src.stepFwd");
        assert_eq!(rate.frame_at(d.app().session.state.source_playhead), frame);
    }
    d.click("source.transport.src.stepFwd");
    assert_eq!(rate.frame_at(d.app().session.state.source_playhead), 40, "stop at the last source frame");
    for frame in (0..40).rev() {
        d.click("source.transport.src.stepBack");
        assert_eq!(rate.frame_at(d.app().session.state.source_playhead), frame);
    }
    d.click("source.transport.src.stepBack");
    assert_eq!(d.app().session.state.source_playhead, Tick::ZERO);
}

/// Source-focused menu/keyboard commands use the same frame grid as the Source toolbar.
#[test]
fn source_menu_steps_use_ordinals_for_explicit_targets_and_focus() {
    let rate = FrameRate::new(31, 1);
    for explicit_source in [true, false] {
        let generator = Generator::Demo(DemoScene::OceanSunset);
        let src = GeneratorSource::new(generator.clone(), 32, 18, rate, rate.tick_of(41));
        let mut session = Session::default();
        session.execute("file.newSequence", json!({"fps": 31, "width": 32, "height": 18})).unwrap();
        session.execute("playhead.set", json!({"frame": 10})).unwrap();
        session.execute("prefs.set", json!({"key": "playback.stepManyFrames", "value": 12})).unwrap();
        let item = Arc::make_mut(&mut session.project).add_item(
            "31 fps menu source",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(generator),
                info: src.info().clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        session.execute("source.open", json!({"item": item.0})).unwrap();
        let mut d = Driver::new(session);
        d.ok("ui.set", json!({"focused": if explicit_source { "Program" } else { "Source" }}));
        let project = d.app().session.project.clone();
        let history = d.exec("history.list", json!({}));
        let mut source_metadata = d.exec("source.inspect", json!({}));
        source_metadata.as_object_mut().unwrap().remove("playhead");
        let source_params = if explicit_source { json!({"monitor": "source"}) } else { json!({}) };
        for (command, frame) in [
            ("playhead.stepForward", 1),
            ("playhead.stepForward", 2),
            ("playhead.stepBack", 1),
            ("playhead.stepBack", 0),
            ("playhead.stepBack", 0),
            ("playhead.stepForward5", 12),
            ("playhead.stepForward5", 24),
            ("playhead.stepForward5", 36),
            ("playhead.stepForward5", 40),
            ("playhead.stepForward5", 40),
            ("playhead.stepBack5", 28),
            ("playhead.stepBack5", 16),
            ("playhead.stepBack5", 4),
            ("playhead.stepBack5", 0),
            ("playhead.stepBack5", 0),
        ] {
            d.ok("ui.menu.invoke", json!({"id": command, "params": source_params.clone()}));
            let mut source = d.exec("source.inspect", json!({}));
            assert_eq!(source["playhead"], json!(rate.tick_of(frame).0), "{command}, explicit Source target: {explicit_source}");
            source.as_object_mut().unwrap().remove("playhead");
            assert_eq!(source, source_metadata);
            assert_eq!(d.app().session.playhead(), rate.tick_of(10));
            assert!(Arc::ptr_eq(&d.app().session.project, &project), "Source navigation must preserve the document");
            assert_eq!(d.exec("history.list", json!({})), history);
            let state = d.ok("ui.inspect", json!({}));
            assert_eq!(state["playback"]["playing"], json!(false));
            assert_eq!(state["sourcePlayback"]["playing"], json!(false));
        }
        // An explicit Program target takes priority even while Source has focus.
        for (command, frame) in [("playhead.stepForward", 11), ("playhead.stepBack", 10)] {
            d.ok("ui.menu.invoke", json!({"id": command, "params": {"monitor": "program"}}));
            assert_eq!(d.app().session.playhead(), rate.tick_of(frame));
            assert_eq!(d.app().session.state.source_playhead, Tick::ZERO);
            assert!(Arc::ptr_eq(&d.app().session.project, &project));
            assert_eq!(d.exec("history.list", json!({})), history);
        }
    }
}

// Requires the wide Time arithmetic: the accepted Source rate has more than one frame per tick.
fn zero_tick_frame_duration_source() -> (Driver, Tick) {
    let rate = FrameRate::new(i64::MAX, 1000);
    let current = Tick(254_270_016_000_000); // 1001 seconds, beyond the i64 frame-index range.
    assert_eq!(rate.frame_duration(), Tick::ZERO);
    assert_eq!(rate.frame_at(current), i64::MAX);
    assert_eq!(rate.tick_of(i64::MAX), Tick(254_016_000_000_000));
    assert_eq!(rate.snap(current), current, "the composed Time helper must retain the exact cursor");
    let generator = Generator::ColorMatte { color: [0.2, 0.8, 0.2, 1.0] };
    let src = GeneratorSource::new(generator.clone(), 32, 18, rate, Tick(508_032_000_000_000)); // 2000 seconds.
    let mut session = Session::default();
    session.execute("file.newSequence", json!({"fps": 31, "width": 32, "height": 18})).unwrap();
    let item = Arc::make_mut(&mut session.project).add_item(
        "Source with less than one tick per frame",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(generator),
            info: src.info().clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    assert_eq!(filmcraft_engine::clip_ops::source_view(&session, item).unwrap().rate, rate);
    session.execute("source.open", json!({"item": item.0})).unwrap();
    let mut d = Driver::new(session);
    d.exec("source.setPlayhead", json!({"time": current.0}));
    assert_eq!(d.app().session.state.source_playhead, current, "the public Source seek must accept the exact starting cursor");
    (d, current)
}

#[test]
fn source_toolbar_steps_preserve_zero_tick_frame_duration_cursor() {
    let (mut d, current) = zero_tick_frame_duration_source();
    for button in ["source.transport.src.stepFwd", "source.transport.src.stepBack"] {
        d.click(button);
        assert_eq!(d.app().session.state.source_playhead, current, "{button} must retain the existing zero-duration no-op");
    }
}

#[test]
fn source_menu_steps_preserve_zero_tick_frame_duration_cursor() {
    for explicit_source in [true, false] {
        let (mut d, current) = zero_tick_frame_duration_source();
        d.ok("ui.set", json!({"focused": if explicit_source { "Program" } else { "Source" }}));
        let params = if explicit_source { json!({"monitor": "source"}) } else { json!({}) };
        for command in ["playhead.stepForward", "playhead.stepBack"] {
            d.ok("ui.menu.invoke", json!({"id": command, "params": params.clone()}));
            assert_eq!(d.app().session.state.source_playhead, current, "{command}, explicit Source target: {explicit_source}");
        }
    }
}

/// Production's: a hundred missing clips with long paths keep Link Media's actions inside the window, at every
/// window size.
#[test]
fn link_media_large_lists_and_long_paths_keep_actions_on_screen() {
    for (width, height) in [(1600.0, 980.0), (1024.0, 768.0), (800.0, 600.0)] {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let mut p = (*s.project).clone();
        let template = p.items.values().find_map(|i| i.as_media()).unwrap().clone();
        for n in 0..100 {
            let mut media = template.clone();
            media.media = MediaRef::File { path: format!("/missing/{}/clip-{n}.mov", "long-project-directory/".repeat(20)) };
            media.offline = true;
            let id = p.add_item(&format!("Missing clip {n}"), Label::Iris, ItemKind::Media(Box::new(media)), None);
            s.offline.missing.push(id);
        }
        s.project = Arc::new(p);
        let (h, tx) = crate::support::launch(s, builder().with_size(egui::vec2(width, height)));
        let mut d = crate::support::start(Driver::from_parts(h, tx));
        d.ok("ui.menu.invoke", json!({"id": "media.linkMedia"}));
        d.frames(8);
        for id in ["linkMedia.locate", "linkMedia.cancel", "linkMedia.offlineAll", "linkMedia.link"] {
            let e = d.find_element(id).unwrap_or_else(|| panic!("{id} is shown at {width}x{height}"));
            let r = crate::support::rect_of(&e);
            assert!(
                r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= f64::from(width) && r[1] + r[3] <= f64::from(height),
                "{id} at {r:?} outside {width}x{height}"
            );
        }
    }
}

#[test]
fn link_media_dialog_relinks_moved_media() {
    let root = tmp_dir("link");
    let path = moved_project(&root);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let mut d = Driver::new(s);
    d.frames(6);
    // the dialog opened by itself, listing both clips; the Project panel marks them
    let rows = d.ids("linkMedia.row.");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(!d.ids("linkMedia.locate").is_empty() && !d.ids("linkMedia.offlineAll").is_empty());
    d.snapshot("media-link-dialog");
    // search the moved folder for the selected clip
    let folder = root.join("Moved").to_string_lossy().into_owned();
    let dialog = d.dialog_id("linkMedia").expect("Link Media is open");
    d.ok("ui.dialog.set", json!({"dialog": dialog, "field": "folder", "value": folder}));
    d.click("linkMedia.search");
    // a candidate row has parts of its own (`.icon`): count the rows
    let candidates: Vec<String> =
        d.ids("linkMedia.candidate.").into_iter().filter(|id| id["linkMedia.candidate.".len()..].bytes().all(|b| b.is_ascii_digit())).collect();
    assert_eq!(candidates.len(), 1, "{candidates:?}");
    d.frames(4);
    d.snapshot("media-link-search");
    d.click("linkMedia.link");
    d.frames(4);
    let dialogs = d.ok("ui.inspect", json!({}));
    assert!(
        dialogs["dialogs"].as_array().is_some_and(|items| items.iter().all(|item| item["key"] != "linkMedia")),
        "both clips relinked (the second by folder remap), dialog closed: {dialogs}"
    );
    let st = d.exec("media.status", json!({}));
    assert!(st.as_array().unwrap().iter().all(|m| m["status"] == "online"), "{st}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A clip with a proxy attached: its project item, its media file and its proxy file.
struct Proxied {
    item: u64,
    media: PathBuf,
    proxy: PathBuf,
}

/// A project of `n` clips in `root`, each with a proxy attached (a copy of its movie in `root/Proxies`). The session
/// that built it is gone, so no decoder holds the files and a test can delete them on every platform.
fn proxied_clips(root: &Path, n: usize) -> (Arc<Project>, Vec<Proxied>) {
    let proxies = root.join("Proxies");
    std::fs::create_dir_all(&proxies).unwrap();
    let names: Vec<String> = (0..n).map(|k| format!("Clip {k}.mov")).collect();
    for name in &names {
        make_movie(&root.join(name), DemoScene::OceanSunset, 64, 36, 2);
        std::fs::copy(root.join(name), proxies.join(name)).unwrap();
    }
    let paths = |dir: &Path| names.iter().map(|name| dir.join(name).to_string_lossy().into_owned()).collect::<Vec<_>>();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": paths(root)})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    s.execute("media.attachProxies", json!({"items": items, "paths": paths(&proxies)})).unwrap();
    let project = Arc::clone(&s.project);
    drop(s);
    let file = |media: &MediaRef| match media {
        MediaRef::File { path } => PathBuf::from(path),
        other => panic!("not a file: {other:?}"),
    };
    let clips = items
        .into_iter()
        .map(|item| {
            let media = project.item(filmcraft_engine::project::ItemId(item)).and_then(|i| i.as_media()).expect("an imported clip");
            Proxied { item, media: file(&media.media), proxy: file(media.proxy.as_ref().expect("a proxy attached")) }
        })
        .collect();
    (project, clips)
}

/// File ▸ Link Media… with every media file online and only proxy files gone has no row to list: it opens no dialog and
/// says in the status line how many proxy files are missing, while automation still lists them.
#[test]
fn link_media_with_only_proxies_missing_opens_no_dialog_and_counts_them() {
    let root = tmp_dir("link-proxies");
    let (project, clips) = proxied_clips(&root, 3);
    let gone = &clips[..2];
    for clip in gone {
        std::fs::remove_file(&clip.proxy).unwrap();
    }
    let mut s = Session::default();
    s.project = project;
    let mut d = Driver::new(s);
    // The route itself, not the control channel: a dialog opened empty closes within the same frame, so only the
    // window's dialogs right after the route show whether it opened.
    let ctx = d.harness.ctx.clone();
    let result = filmcraft_ui_egui::panels::media_dialogs::route(d.app(), &ctx, "media.linkMedia", &json!({})).expect("Link Media's route").unwrap();
    let dialogs = craft::ui::shell::WindowDialogs::of(&ctx, &craft::ui::runtime::env::WindowKey::main()).with(|host| host.open_dialogs());
    assert!(dialogs.iter().all(|dialog| dialog.key.as_deref() != Some("linkMedia")), "no Link Media dialog without a row to list");
    let mut listed: Vec<u64> =
        result["missing"].as_array().unwrap().iter().filter(|m| m["status"] == "proxyMissing").map(|m| m["item"].as_u64().unwrap()).collect();
    listed.sort_unstable();
    let mut deleted: Vec<u64> = gone.iter().map(|clip| clip.item).collect();
    deleted.sort_unstable();
    assert_eq!(listed, deleted, "media.linkMedia lists the clips whose proxy is missing");
    let status = d.app().ui.status.clone();
    let counts: Vec<usize> = status.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
    assert_eq!(counts, [gone.len()], "the status counts the missing proxy files: {status}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With a media file missing as well, File ▸ Link Media… opens and lists that file alone: a clip whose media is online
/// has nothing to link, whatever its proxy.
#[test]
fn link_media_with_a_missing_file_and_a_missing_proxy_lists_only_the_file() {
    let root = tmp_dir("link-file-and-proxy");
    let (project, clips) = proxied_clips(&root, 2);
    std::fs::remove_file(&clips[0].proxy).unwrap();
    std::fs::remove_file(&clips[1].media).unwrap();
    let mut s = Session::default();
    s.project = project;
    let mut d = Driver::new(s);
    d.ok("ui.menu.invoke", json!({"id": "media.linkMedia"}));
    d.frames(3);
    let inspect = d.ok("ui.inspect", json!({}));
    let link = inspect["dialogs"].as_array().and_then(|dialogs| dialogs.iter().find(|dialog| dialog["key"] == "linkMedia")).expect("Link Media is open");
    let rows: Vec<u64> = link["fields"]["rows"].as_array().unwrap().iter().map(|row| row["item"].as_u64().unwrap()).collect();
    assert_eq!(rows, [clips[1].item], "only the missing file's row: {link}");
    let _ = std::fs::remove_dir_all(&root);
}

/// File ▸ Link Media… with every media file online and one clip's proxy out of date (its movie replaced on disk and
/// read again, so the proxy was made from a file that is gone) has no row to list: it opens no dialog, and the status line
/// counts that proxy as out of date, not missing, since making it again is the fix, not attaching it.
#[test]
fn link_media_with_only_a_proxy_out_of_date_opens_no_dialog_and_says_so() {
    let root = tmp_dir("link-proxy-stale");
    let (project, clips) = proxied_clips(&root, 2);
    let mut s = Session::default();
    s.project = project;
    // The watcher remembers the files, then reads the replaced one again.
    s.execute("media.refreshChanged", json!({})).unwrap();
    let other = root.join("Other.mov");
    make_movie(&other, DemoScene::CityNight, 48, 28, 2);
    std::fs::copy(&other, &clips[0].media).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&clips[0].media).unwrap().set_modified(later).unwrap();
    assert_eq!(s.execute("media.refreshChanged", json!({})).unwrap()["refreshed"], json!([clips[0].item]));
    let mut d = Driver::new(s);
    let ctx = d.harness.ctx.clone();
    let result = filmcraft_ui_egui::panels::media_dialogs::route(d.app(), &ctx, "media.linkMedia", &json!({})).expect("Link Media's route").unwrap();
    let dialogs = craft::ui::shell::WindowDialogs::of(&ctx, &craft::ui::runtime::env::WindowKey::main()).with(|host| host.open_dialogs());
    assert!(dialogs.iter().all(|dialog| dialog.key.as_deref() != Some("linkMedia")), "no Link Media dialog without a row to list");
    let stale: Vec<u64> = result["missing"].as_array().unwrap().iter().filter(|m| m["status"] == "proxyStale").map(|m| m["item"].as_u64().unwrap()).collect();
    assert_eq!(stale, [clips[0].item], "media.linkMedia lists the clip whose proxy is out of date");
    let status = d.app().ui.status.clone();
    let counts: Vec<usize> = status.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
    assert_eq!(counts, [1], "the status counts the out-of-date proxy alone: {status}");
    assert!(status.contains("out of date") && !status.contains("missing"), "an out-of-date proxy is not called missing: {status}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The browser's Locate… (answered by reference, through the window's file intake) asks the Script-marks question like
/// a native pick, and its confirmation relinks the clip keeping the marks.
#[test]
fn a_browser_locate_asks_the_script_marks_question() {
    let root = tmp_dir("locate-script-marks");
    let path = moved_project(&root);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let item = s.project.items.iter().find(|(_, i)| i.name == "Harbour.mov").map(|(id, _)| id.0).expect("Harbour.mov");
    let script = s.execute("script.importText", json!({"name": "Script", "text": "a line"})).unwrap()["item"].as_u64().unwrap();
    let line = s.project.item(filmcraft_engine::project::ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
    let take = s.execute("script.addTake", json!({"item": script, "source": item, "startLine": line, "endLine": line})).unwrap()["take"].as_u64().unwrap();
    s.execute("script.addMark", json!({"item": script, "take": take, "line": line, "sourceTime": 0})).unwrap();
    let other = root.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    let replacement = other.join("Harbour.mov");
    make_movie(&replacement, DemoScene::Dunes, 640, 360, 24);
    let replacement = replacement.to_string_lossy().into_owned();
    let mut d = Driver::new(s);
    d.frames(6);
    assert!(d.dialog_id("linkMedia").is_some(), "Link Media is open");
    let ctx = d.harness.ctx.clone();
    let params = json!({"item": item, "force": true, "relinkOthers": false});
    assert!(filmcraft_ui_egui::panels::media_dialogs::locate_answered(&ctx, params, replacement.clone()).is_ok());
    d.frames(4);
    let question = d.dialog_id("linkMedia.scriptMarks").expect("the Script-marks question");
    d.ok("ui.dialog.confirm", json!({"dialog": question, "choice": "proceed"}));
    d.frames(4);
    let media = d.app().session.project.item(filmcraft_engine::project::ItemId(item)).and_then(|i| i.as_media()).map(|m| m.media.clone());
    assert_eq!(media, Some(MediaRef::File { path: replacement }), "the confirmed relink goes through");
    let marks = d
        .app()
        .session
        .project
        .item(filmcraft_engine::project::ItemId(script))
        .and_then(|i| i.as_script())
        .and_then(|doc| doc.take(filmcraft_project::ScriptTakeId(take)))
        .map_or(0, |t| t.marks.len());
    assert_eq!(marks, 1, "the Script marks are kept");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn offline_badges_proxy_toggle_and_dialogs() {
    let root = tmp_dir("badges");
    let path = moved_project(&root);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let mut d = Driver::new(s);
    d.frames(4);
    d.click("linkMedia.cancel");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|dialogs| dialogs.iter().all(|dialog| dialog["key"] != "linkMedia")));
    // the Program monitor shows the offline slate; the project panel marks offline items
    d.exec("playhead.set", json!({"frame": 6}));
    d.frames(30);
    let offline_badges = d.ids("project.item.").into_iter().filter(|i| i.ends_with(".offline")).count();
    assert_eq!(offline_badges, 2, "icon-view offline markers");
    d.snapshot("media-offline-project");
    // relink by folder remap, create proxies through the dialog, toggle them from the monitor
    d.exec("media.autoRelink", json!({"from": root.join("Media").to_string_lossy(), "to": root.join("Moved/Media").to_string_lossy()}));
    let items: Vec<u64> = d.exec("media.status", json!({})).as_array().unwrap().iter().map(|m| m["item"].as_u64().unwrap()).collect();
    d.exec("project.select", json!({"items": items}));
    d.ok("ui.menu.invoke", json!({"id": "media.createProxies"}));
    d.frames(3);
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|dialogs| dialogs.iter().any(|dialog| dialog["key"] == "proxies")));
    d.snapshot("media-create-proxies");
    d.click("proxies.preset.prores_proxy_quarter");
    let dialog = d.dialog_id("proxies").expect("Create Proxies is open");
    d.ok("ui.dialog.set", json!({"dialog": dialog, "field": "destination", "value": root.join("Proxies").to_string_lossy()}));
    let prior_jobs = d.app().session.jobs.len();
    d.click("proxies.ok");
    let proxy_jobs = d.app().session.jobs[prior_jobs..].to_vec();
    assert!(!proxy_jobs.is_empty(), "creating proxies starts a media job");
    // Media jobs share a queue with other UI tests; allow a queued transcode up to 60 seconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        d.frames(1);
        let attached = d.app().session.project.items.values().filter(|i| i.as_media().is_some_and(|m| m.proxy.is_some())).count();
        let finished = proxy_jobs.iter().all(|job| job.result.lock().unwrap_or_else(|e| e.into_inner()).is_some());
        if attached == 2 || finished {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let jobs = d.exec("jobs.list", json!({}));
    assert_eq!(d.app().session.project.items.values().filter(|i| i.as_media().is_some_and(|m| m.proxy.is_some())).count(), 2, "proxies attached; jobs: {jobs}");
    d.click("program.transport.media.toggleProxies");
    assert!(d.app().session.prefs.media.enable_proxies);
    assert_eq!(d.ids("project.item.").into_iter().filter(|i| i.ends_with(".proxy")).count(), 2, "proxy badges");
    d.frames(20);
    d.snapshot("media-proxies-on");
    // Project Manager dialog: calculate the size estimate
    d.ok("ui.menu.invoke", json!({"id": "file.projectManager"}));
    d.frames(2);
    let dialog = d.dialog_id("pm").expect("Project Manager is open");
    d.ok("ui.dialog.set", json!({"dialog": dialog, "field": "destination", "value": root.join("Collected").to_string_lossy()}));
    // What the Disk space row shows: its caption and the value Calculate sets (a captioned read-only row).
    let sizes_label = |d: &mut Driver| {
        let e = d.find_element("pm.sizes").expect("disk space estimate");
        format!("{}: {}", e["label"].as_str().unwrap_or_default(), e["value"].as_str().unwrap_or_default())
    };
    let placeholder = sizes_label(&mut d);
    d.click("pm.calculate");
    let calculated = sizes_label(&mut d);
    assert_ne!(calculated, placeholder, "Calculate fills the estimate");
    // An edit of an option the estimate depends on clears it again.
    d.click("pm.mode.consolidate");
    assert_eq!(sizes_label(&mut d), placeholder, "an edit clears the estimate");
    d.click("pm.mode.collect");
    d.click("pm.calculate");
    // The estimate counts proxies and preview files, so including them clears it too.
    for option in ["pm.includeProxies", "pm.includePreviews"] {
        assert_ne!(sizes_label(&mut d), placeholder);
        d.click(option);
        assert_eq!(sizes_label(&mut d), placeholder, "{option} clears the estimate");
        d.click(option);
        d.click("pm.calculate");
    }
    d.snapshot("media-project-manager");
    d.click("pm.ok");
    assert!(d.ok("ui.inspect", json!({}))["dialogs"].as_array().is_some_and(|dialogs| dialogs.iter().all(|dialog| dialog["key"] != "pm")));
    let _ = std::fs::remove_dir_all(&root);
}

/// Make Offline acts on the clips its dialog counted, not on what is selected when it is accepted.
#[test]
fn make_offline_acts_on_the_clips_the_dialog_opened_for() {
    let root = tmp_dir("make-offline");
    let files = [root.join("A.mov"), root.join("B.mov")];
    for file in &files {
        make_movie(file, DemoScene::OceanSunset, 64, 36, 2);
    }
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let mut d = Driver::new(s);
    d.exec("project.select", json!({"items": [items[0]]}));
    d.ok("ui.menu.invoke", json!({"id": "media.makeOffline"}));
    d.frames(3);
    assert!(d.dialog_id("makeOffline").is_some(), "Make Offline is open");
    d.exec("project.select", json!({"items": [items[1]]}));
    d.click("makeOffline.ok");
    let offline =
        |d: &mut Driver, id: u64| d.app().session.project.item(filmcraft_engine::project::ItemId(id)).and_then(|i| i.as_media()).is_some_and(|m| m.offline);
    assert!(offline(&mut d, items[0]), "the counted clip goes offline");
    assert!(!offline(&mut d, items[1]), "the clip selected later stays online");
    let _ = std::fs::remove_dir_all(&root);
}

/// #111: Link Media ▸ Locate… relinks the selected clip instead of importing it.
#[test]
fn locate_relinks_instead_of_importing() {
    let root = tmp_dir("locate");
    let path = moved_project(&root);
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    let file = root.join("Moved/Media/Harbour.mov");
    let files = Arc::new(craft::host::ScriptedFiles::answering([craft::host::Picked::Paths(vec![file])]));
    let (tx, rx) = std::sync::mpsc::channel();
    let app = FilmcraftApp::new(s, &egui::Context::default()).with_control(rx);
    let host_files = files.clone();
    let harness = with_snapshots(builder()).build_eframe(move |cc| {
        let mut services = filmcraft_ui_egui::framework::HostServices::headless();
        services.files = host_files;
        filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
        app
    });
    let mut d = crate::support::start(Driver::from_parts(harness, tx));
    d.frames(6);
    let items = d.app().session.project.items.len();
    d.click("linkMedia.locate");
    d.frames(4);
    let requests = files.requests();
    assert_eq!(requests.len(), 1, "Locate files one pick: {requests:?}");
    assert_eq!(requests[0].purpose, "relink", "Locate never requests an import");
    assert_eq!(d.app().session.project.items.len(), items, "no new project item");
    let st = d.exec("media.status", json!({}));
    assert!(st.as_array().unwrap().iter().all(|m| m["status"] == "online"), "{st}");
    let _ = std::fs::remove_dir_all(&root);
}

/// [`make_movie`]'s ProRes file with its sample entry retyped `icod`: an Apple Intermediate Codec
/// movie as far as the demuxer can tell, which no FilmCraft decoder reads (#3646).
fn aic_movie(path: &Path) {
    make_movie(path, DemoScene::OceanSunset, 64, 32, 2);
    let mut b = std::fs::read(path).unwrap();
    // stsd (ISO/IEC 14496-12 §8.5.2): type, version/flags, entry_count, then the first entry's
    // size and type; the video track's entry is the ProRes one (`ap..`)
    let k =
        (0..b.len().saturating_sub(20)).filter(|&k| &b[k..k + 4] == b"stsd").map(|k| k + 16).find(|&k| b[k..k + 2] == *b"ap").expect("a ProRes sample entry");
    b[k..k + 4].copy_from_slice(b"icod");
    std::fs::write(path, b).unwrap();
}

/// #3646: a movie in a codec FilmCraft cannot decode (Apple Intermediate Codec) imports under the
/// codec's name, and its Unreadable badge says why on hover in Icon and List views.
#[test]
fn unreadable_badge_says_why_on_hover() {
    let root = tmp_dir("aic");
    let file = root.join("Holiday.mov");
    aic_movie(&file);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [file.to_string_lossy()]})).unwrap();
    let item = r["items"][0].as_u64().expect("imported item");
    let id = filmcraft_engine::project::ItemId(item);
    let codec = s.project.item(id).and_then(|i| i.as_media()).and_then(|m| m.info.video.as_ref()).map(|v| v.codec.clone());
    assert_eq!(codec.as_deref(), Some("Apple Intermediate Codec"));
    let mut d = Driver::new(s);
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.ok("ui.menu.invoke", json!({"id": "window.maximizeFrame"}));
    d.frames(3);
    let why = "no decoder for Apple Intermediate Codec video";
    let badge = format!("project.item.{item}.offline");
    for view in ["icon", "list"] {
        d.exec("project.view.set", json!({"view": view}));
        // a thumbnail decode fails, and the media pool marks the item unreadable
        let t0 = std::time::Instant::now();
        while !d.ids(&badge).contains(&badge) {
            assert!(t0.elapsed().as_secs() < 120, "{view} view: no offline badge on {item}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            d.frames(1);
        }
        assert_eq!(d.app().session.media.offline_status(id).map(|st| st.error).as_deref(), Some(why));
        // the tooltip is a node of its own, with the reason as its label
        let shown = |d: &Driver| d.harness.query_all_by_label(why).count();
        let before = shown(&d);
        d.ok("ui.move", json!({"id": badge, "fx": 0.5, "fy": 0.5}));
        for _ in 0..60 {
            if shown(&d) > before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            d.frames(1);
        }
        assert!(shown(&d) > before, "{view} view: hovering the Unreadable badge shows why");
        d.snapshot(&format!("media-unreadable-{view}"));
        // off the badge before the next view draws its own
        d.ok("ui.move", json!({"id": "panel.Project", "fx": 0.5, "fy": 0.95}));
        d.frames(3);
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A re-render that kept its file's name is told from the file in use by its folder.
#[test]
fn replace_from_folder_names_the_folder_of_a_file_with_the_same_name() {
    let root = tmp_dir("replace-from-folder-same-name");
    let old = root.join("Shot.mov");
    make_movie(&old, DemoScene::OceanSunset, 64, 36, 2);
    std::fs::create_dir_all(root.join("Again")).unwrap();
    make_movie(&root.join("Again/Shot.mov"), DemoScene::OceanSunset, 64, 36, 2);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [old.to_string_lossy()]})).unwrap();
    let mut d = Driver::new(s);
    d.exec("project.select", json!({"items": r["items"]}));
    d.ok("ui.menu.invoke", json!({"id": "media.replaceFromFolder"}));
    d.frames(3);
    d.click("replaceFromFolder.find");
    d.frames(3);
    d.snapshot("media-replace-from-folder-same-name");
    let boxes = d.harness.query_all_by_role_and_label(egui::accesskit::Role::CheckBox, "Shot.mov → Again/Shot.mov").count();
    assert_eq!(boxes, 1, "the pair names the folder of the new file");
    d.click("replaceFromFolder.cancel");
    d.frames(3);
    let _ = std::fs::remove_dir_all(&root);
}

/// Nick: a folder is read after a button is pressed, not as the dialog opens and not while its name is typed (a
/// huge folder stalls the window). A list is of the folder that was read: once the field names another, the list
/// goes, and OK replaces nothing until that folder is read too.
#[test]
fn replace_from_folder_reads_a_folder_only_when_its_button_is_pressed() {
    let root = tmp_dir("replace-from-folder-button");
    let old = root.join("Shot_r1.mov");
    for file in [&old, &root.join("Shot_r2.mov")] {
        make_movie(file, DemoScene::OceanSunset, 64, 36, 2);
    }
    let empty = root.join("Empty");
    std::fs::create_dir_all(&empty).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [old.to_string_lossy()]})).unwrap();
    let item = r["items"][0].as_u64().unwrap();
    // frames 1/60 s apart, as on a display
    let mut d = Driver::open(s, with_snapshots(builder().with_step_dt(1.0 / 60.0)));
    let file = |d: &mut Driver| match d.app().session.project.item(filmcraft_engine::project::ItemId(item)).and_then(|i| i.as_media()).map(|m| m.media.clone())
    {
        Some(MediaRef::File { path }) => PathBuf::from(path).file_name().unwrap().to_string_lossy().into_owned(),
        _ => panic!("file media"),
    };
    let pairs = |d: &Driver| d.harness.query_all_by_role_and_label(egui::accesskit::Role::CheckBox, "Shot_r1.mov → Shot_r2.mov").count();
    let ok_enabled = |d: &mut Driver| d.find_element("replaceFromFolder.ok").map(|e| e["enabled"].clone());
    d.exec("project.select", json!({"items": [item]}));
    d.ok("ui.menu.invoke", json!({"id": "media.replaceFromFolder"}));
    d.frames(90);
    assert_eq!(pairs(&d), 0, "the folder is not read as the dialog opens, however long it stays open");
    assert_eq!(ok_enabled(&mut d), Some(json!(false)), "with no list there is nothing to replace");
    d.snapshot("media-replace-from-folder-before");
    d.click("replaceFromFolder.find");
    d.frames(3);
    assert_eq!(pairs(&d), 1, "the button reads the folder the field names");

    // another folder in the field: the list on screen is not of it
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "folder", "value": empty.to_string_lossy()}));
    d.frames(90);
    assert_eq!(pairs(&d), 0, "the list of the other folder goes");
    assert_eq!(ok_enabled(&mut d), Some(json!(false)));
    d.click("replaceFromFolder.ok");
    d.frames(3);
    assert_eq!(file(&mut d), "Shot_r1.mov", "nothing is replaced from a folder that was not read");
    assert!(d.dialog_id("replaceFromFolder").is_some(), "the dialog stays open");

    // back to the first folder: still nothing until the button is pressed
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "folder", "value": root.to_string_lossy()}));
    d.frames(90);
    assert_eq!(pairs(&d), 0, "a typed folder waits for the button too");
    d.click("replaceFromFolder.find");
    d.frames(3);
    assert_eq!(pairs(&d), 1);
    d.click("replaceFromFolder.ok");
    d.frames(3);
    assert_eq!(file(&mut d), "Shot_r2.mov", "OK replaces from the list of the folder that was read");
    let _ = std::fs::remove_dir_all(&root);
}

/// Only so many files of a folder are read. With more in it, a newer version may be among the files that were not
/// read: the dialog says so, and the pairs it found are not ticked for the user.
#[test]
fn replace_from_folder_says_when_a_folder_was_not_read_whole() {
    let root = tmp_dir("replace-from-folder-cut");
    let old = root.join("Shot_r1.mov");
    for file in [&old, &root.join("Shot_r2.mov")] {
        make_movie(file, DemoScene::OceanSunset, 64, 36, 2);
    }
    // more files than are read (20,000), in a folder that is walked after the two movies
    let frames = root.join("Frames");
    std::fs::create_dir_all(&frames).unwrap();
    for k in 0..20_000 {
        std::fs::File::create(frames.join(format!("frame{k:06}.dpx"))).unwrap();
    }
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [old.to_string_lossy()]})).unwrap();
    let item = r["items"][0].as_u64().unwrap();
    let mut d = Driver::new(s);
    d.exec("project.select", json!({"items": [item]}));
    d.ok("ui.menu.invoke", json!({"id": "media.replaceFromFolder"}));
    d.frames(3);
    d.click("replaceFromFolder.find");
    d.frames(3);
    assert_eq!(
        d.harness.query_all_by_role_and_label(egui::accesskit::Role::CheckBox, "Shot_r1.mov → Shot_r2.mov").count(),
        1,
        "the pair that was found is listed"
    );
    assert!(d.harness.query_all_by_label_contains("were read").count() > 0, "the dialog says that the folder was not read whole");
    assert_eq!(d.find_element("replaceFromFolder.ok").map(|e| e["enabled"].clone()), Some(json!(false)), "no pair is ticked for the user");
    // the user ticks the pair: it is theirs to replace
    d.click(&format!("replaceFromFolder.pair.{item}"));
    assert_eq!(d.find_element("replaceFromFolder.ok").map(|e| e["enabled"].clone()), Some(json!(true)));
    d.click("replaceFromFolder.cancel");
    let _ = std::fs::remove_dir_all(&root);
}

/// Replace From Folder lists each clip's newer file once its folder is read, and replaces the pairs left ticked.
#[test]
fn replace_from_folder_lists_newer_files_and_replaces_the_ticked_pairs() {
    let root = tmp_dir("replace-from-folder");
    let old = [root.join("Map_r1.mov"), root.join("Title_r1.mov"), root.join("Wide_r1.mov"), root.join("Lone_r1.mov")];
    // re-renders written next to the files they replace: the dialog opens on that folder
    let new = [root.join("Map_r2.mov"), root.join("Title_r2.mov")];
    for file in old.iter().chain(&new) {
        make_movie(file, DemoScene::OceanSunset, 64, 36, 2);
    }
    // a re-render at another frame size does not fit its clips
    make_movie(&root.join("Wide_r2.mov"), DemoScene::OceanSunset, 128, 72, 2);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": old.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let items: Vec<u64> = r["items"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let mut d = Driver::new(s);
    let file =
        |d: &mut Driver, id: u64| match d.app().session.project.item(filmcraft_engine::project::ItemId(id)).and_then(|i| i.as_media()).map(|m| m.media.clone())
        {
            Some(MediaRef::File { path }) => PathBuf::from(path).file_name().unwrap().to_string_lossy().into_owned(),
            _ => panic!("file media"),
        };
    d.exec("project.select", json!({"items": items}));
    d.ok("ui.menu.invoke", json!({"id": "media.replaceFromFolder"}));
    d.frames(3);
    assert!(d.dialog_id("replaceFromFolder").is_some(), "Replace From Folder is open");
    d.click("replaceFromFolder.find");
    d.frames(3);
    d.snapshot("media-replace-from-folder");
    // each pair is a checkbox named for its two files; a refused pair is listed with its reason, not as a checkbox
    let boxes = |d: &Driver, pair: &str| d.harness.query_all_by_role_and_label(egui::accesskit::Role::CheckBox, pair).count();
    assert_eq!(boxes(&d, "Map_r1.mov → Map_r2.mov"), 1);
    assert_eq!(boxes(&d, "Wide_r1.mov → Wide_r2.mov"), 0);
    assert!(d.harness.query_all_by_label_contains("Wide_r1.mov → Wide_r2.mov").count() > 0, "the refused pair is listed");
    // the second pair is left out
    d.click(&format!("replaceFromFolder.pair.{}", items[1]));
    d.click("replaceFromFolder.ok");
    d.frames(3);
    assert_eq!(file(&mut d, items[0]), "Map_r2.mov", "the ticked pair is replaced");
    assert_eq!(file(&mut d, items[1]), "Title_r1.mov", "the pair left out keeps its file");
    assert_eq!(file(&mut d, items[2]), "Wide_r1.mov", "a file the list refused replaces nothing");
    assert!(d.dialog_id("replaceFromFolder").is_none(), "the dialog closes once it has replaced");
    let _ = std::fs::remove_dir_all(&root);
}
