//! Files dropped from the OS onto the Timeline. With Preferences ▸ Timeline ▸ "Place files dropped
//! onto the Timeline directly on the Timeline" (`drop_import_to_timeline`) they are also placed at
//! the pointer; with it off they are only imported to the bin.

use std::path::{Path, PathBuf};

use filmcraft_engine::Session;
use serde_json::json;

use crate::support::{Drive, Launch, builder, demo_session, egui_rect};

crate::support::driver!(Driver);

impl Driver {
    /// The demo project with a new 720p sequence open.
    fn new_sequence() -> Self {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name":"Drop test","width":1280,"height":720,"fps":24})).unwrap();
        Self::open(s, builder())
    }

    /// An empty project: no sequence yet. Dropping on the empty Timeline must import *and* make a sequence.
    fn empty() -> Self {
        Self::open(Session::default(), builder())
    }

    fn pointer_to(&mut self, pos: egui::Pos2) {
        self.harness.input_mut().events.push(egui::Event::PointerMoved(pos));
        self.frames(1);
    }

    fn control_rect(&mut self, id: &str) -> egui::Rect {
        egui_rect(self.expect_rect(id))
    }

    /// A point 60 px into the Timeline's clip area on the named track row, in the part of the row the
    /// ruler does not cover: in a short Timeline body the first rows can scroll partly under it.
    fn point_on_row(&mut self, row_control: &str) -> egui::Pos2 {
        let row = self.control_rect(row_control);
        let panel = self.control_rect("panel.Timeline");
        let top = self.element_rect("timeline.ruler").map_or(row.min.y, |ruler| row.min.y.max((ruler[1] + ruler[3]) as f32));
        egui::pos2(panel.min.x + self.app().ui.timeline.header_w + 60.0, (top + row.max.y) / 2.0)
    }

    /// Drops `paths` with the pointer at `at`, as the OS does: the pointer is hovering first, then one
    /// frame carries the dropped files. They are cleared afterwards, as egui only reports them once.
    fn drop_files(&mut self, at: egui::Pos2, paths: &[PathBuf]) {
        self.pointer_to(at);
        for path in paths {
            self.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(path.clone())));
        }
        self.frames(1);
        self.harness.input_mut().dropped_files.clear();
        self.frames(1);
    }

    fn drop_on_row(&mut self, row_control: &str, path: &Path) {
        let at = self.point_on_row(row_control);
        self.drop_files(at, &[path.to_path_buf()]);
    }

    fn drop_on_empty_timeline(&mut self, path: &Path) {
        let at = self.control_rect("panel.Timeline").center();
        self.drop_files(at, &[path.to_path_buf()]);
    }

    /// (video clips, audio clips) on the active sequence.
    fn clip_counts(&mut self) -> (usize, usize) {
        let q = self.app().session.active_sequence().unwrap();
        (q.video_tracks.iter().map(|t| t.items.len()).sum(), q.audio_tracks.iter().map(|t| t.items.len()).sum())
    }

    fn status(&mut self) -> String {
        self.app().ui.status.clone()
    }
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn fixture(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/ui-egui");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A small generated PNG still.
fn still(name: &str) -> PathBuf {
    let p = fixture(name);
    image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 140, 220, 255])).save(&p).unwrap();
    p
}

/// A 0.5 s mono 48 kHz 16-bit WAV tone (audio only).
fn tone(name: &str) -> PathBuf {
    let p = fixture(name);
    let rate = 48_000u32;
    let n = rate / 2;
    let mut data = Vec::with_capacity(n as usize * 2);
    for i in 0..n {
        let s = (f32::sin(2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32) * 0.5 * i16::MAX as f32) as i16;
        data.extend_from_slice(&s.to_le_bytes());
    }
    let mut wav = Vec::with_capacity(44 + data.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);
    std::fs::write(&p, wav).unwrap();
    p
}

#[test]
fn still_dropped_on_empty_timeline_creates_a_sequence() {
    let mut d = Driver::empty();
    assert!(d.app().session.active_sequence().is_none());
    d.drop_on_empty_timeline(&still("drop_still_empty_timeline.png"));
    assert_eq!(d.app().session.project.items.len(), 2, "still plus the new sequence");
    let status = d.status();
    assert!(d.app().session.active_sequence().is_some(), "status: {status}");
    let s = &d.app().session;
    let sequence = s.state.active_sequence.expect("a sequence opens after the drop");
    assert_eq!(s.project.item(sequence).unwrap().name, "drop_still_empty_timeline");
    assert_eq!(d.clip_counts(), (1, 0), "status: {status}");
}

#[test]
fn with_drop_import_off_the_file_is_only_imported() {
    let mut d = Driver::new_sequence();
    d.app().session.prefs.timeline.drop_import_to_timeline = false;
    let items_before = d.app().session.project.items.len();
    d.drop_on_row("timeline.track.V1.target", &still("drop_still_pref_off.png"));
    assert_eq!(d.app().session.project.items.len(), items_before + 1, "the still is imported to the bin");
    let status = d.status();
    assert_eq!(d.clip_counts(), (0, 0), "status: {status}");
}

/// Several files dropped at once land end to end, and one undo takes all of them off the Timeline.
#[test]
fn several_files_dropped_together_are_placed_in_one_undo_step() {
    let mut d = Driver::new_sequence();
    let at = d.point_on_row("timeline.track.V1.target");
    let files: Vec<PathBuf> = ["drop_many_a.png", "drop_many_b.png", "drop_many_c.png"].into_iter().map(still).collect();
    d.drop_files(at, &files);
    let status = d.status();
    assert_eq!(d.clip_counts(), (3, 0), "status: {status}");
    let spans: Vec<(i64, i64)> = {
        let q = d.app().session.active_sequence().unwrap();
        let mut v: Vec<_> = q.video_tracks.iter().flat_map(|t| t.items.iter()).map(|i| (i.start.0, i.end().0)).collect();
        v.sort();
        v
    };
    assert!(spans.windows(2).all(|w| w[0].1 == w[1].0), "end to end: {spans:?}");
    d.exec("edit.undo", json!({}));
    assert_eq!(d.clip_counts(), (0, 0), "one undo removes every placed clip");
}

/// Stills dropped together on the empty Timeline follow each other end to end at the Still Image
/// Default Duration, not their 5 s media length: with a 2 s default there are no gaps between them.
#[test]
fn stills_dropped_on_the_empty_timeline_follow_each_other_at_the_still_duration() {
    let mut d = Driver::empty();
    d.app().session.prefs.timeline.still_image_duration = 2.0;
    d.app().session.prefs.timeline.still_image_unit = "seconds".into();
    let at = d.control_rect("panel.Timeline").center();
    let files: Vec<PathBuf> = ["drop_empty_a.png", "drop_empty_b.png", "drop_empty_c.png"].into_iter().map(still).collect();
    d.drop_files(at, &files);
    let status = d.status();
    assert_eq!(d.clip_counts(), (3, 0), "status: {status}");
    let q = d.app().session.active_sequence().unwrap();
    let mut spans: Vec<(i64, i64)> = q.video_tracks.iter().flat_map(|t| t.items.iter()).map(|i| (i.start.0, i.end().0)).collect();
    spans.sort();
    assert!(spans.windows(2).all(|w| w[0].1 == w[1].0), "end to end: {spans:?}");
}

/// Media Browser files dragged onto the empty Timeline make the sequence in the order they were
/// dragged, and a file already in the project goes in as its item instead of being imported again.
#[test]
fn media_browser_files_on_the_empty_timeline_keep_their_order_and_reuse_known_items() {
    let dir = tempfile::tempdir().unwrap();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 9600], 2, 48_000);
    let (fresh, known) = (dir.path().join("a-fresh.wav"), dir.path().join("b-known.wav"));
    std::fs::write(&fresh, &wav).unwrap();
    std::fs::write(&known, &wav).unwrap();
    let mut s = Session::default();
    s.execute("mediaBrowser.import", json!({"paths": [known.to_string_lossy()]})).unwrap();
    let known_item = filmcraft_engine::media_browser::item_for_path(&s, &known.to_string_lossy()).expect("imported");
    let mut d = Driver::open(s, builder());
    d.ok("ui.set", json!({"workspace": "Editing"}));
    d.ok("ui.panel.show", json!({"panel": "MediaBrowser"}));
    d.exec("mediaBrowser.navigate", json!({"path": dir.path()}));
    d.wait_for("mediaBrowser.entry.a-fresh.wav");
    d.wait_for("mediaBrowser.entry.b-known.wav");
    let a = d.expect_rect("mediaBrowser.entry.a-fresh.wav");
    let b = d.expect_rect("mediaBrowser.entry.b-known.wav");
    d.ok("ui.click", json!({"x": a[0] + 40.0, "y": a[1] + a[3] / 2.0}));
    d.ok("ui.click", json!({"x": b[0] + 40.0, "y": b[1] + b[3] / 2.0, "modifiers": {"command": true}}));
    let timeline = d.expect_rect("panel.Timeline");
    d.ok(
        "ui.drag",
        json!({
            "from": {"x": a[0] + 40.0, "y": a[1] + a[3] / 2.0},
            "to": {"x": timeline[0] + timeline[2] * 0.5, "y": timeline[1] + timeline[3] * 0.5},
            "steps": 20
        }),
    );
    d.frames(6);
    let status = d.status();
    let session = &d.app().session;
    assert_eq!(session.project.items.len(), 3, "the fresh file, the known one once and the new sequence: {status}");
    let fresh_item = filmcraft_engine::media_browser::item_for_path(session, &fresh.to_string_lossy()).expect("the fresh file was imported");
    let q = session.active_sequence().expect("a sequence");
    let start_of = |item| q.audio_tracks.iter().flat_map(|t| t.items.iter()).find(|c| c.item == item).map(|c| c.start);
    let (first, second) = (start_of(fresh_item).expect("the fresh file's clip"), start_of(known_item).expect("the known file's clip"));
    assert!(first < second, "in the order dragged: {first:?} then {second:?}");
}

crate::support::driver!(
    /// A Timeline whose OS reports the pointer only through the window system, as AppKit does while
    /// Finder drags files over the window (#4296): `system` stands in for it.
    OsDriver { system: std::sync::Arc<craft::window::system::FakeSystem> }
);

impl OsDriver {
    /// The demo project with a new 720p sequence open, the window at `origin` on the desktop in
    /// native points, under an interface zoom of `zoom`.
    fn new_sequence(origin: egui::Pos2, zoom: f32) -> Self {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name":"Drop test","width":1280,"height":720,"fps":24})).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let system = std::sync::Arc::new(craft::window::system::FakeSystem::new());
        let installed = system.clone();
        let harness = builder().with_size(egui::vec2(2400.0, 1600.0)).build_eframe(move |cc| {
            let services = filmcraft_ui_egui::framework::HostServices::headless();
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, installed, services);
            filmcraft_ui_egui::FilmcraftApp::new(s, &cc.egui_ctx).with_control(rx)
        });
        let mut d = OsDriver { harness, tx, system };
        d.harness.ctx.set_zoom_factor(zoom);
        // the window reports its place in UI points, as egui-winit does: native points over the zoom
        let inner = egui::Rect::from_min_size(origin / zoom, egui::vec2(2400.0, 1600.0) / zoom);
        let info = d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default();
        (info.inner_rect, info.outer_rect, info.focused) = (Some(inner), Some(inner), Some(true));
        d.frames(4);
        d
    }
}

/// #4296: files dragged in from Finder land on the Timeline at the cursor, which only the OS reports
/// (in its own points) while they are dragged. Under an interface zoom those points are divided by
/// the zoom to find the row and the time under the cursor.
#[test]
fn os_files_dropped_under_an_interface_zoom_land_at_the_desktop_pointer() {
    let (origin, zoom) = (egui::pos2(300.0, 120.0), 2.0);
    let mut d = OsDriver::new_sequence(origin, zoom);
    assert_eq!(d.harness.ctx.zoom_factor(), zoom, "the premise: the interface is zoomed");
    let row = egui_rect(d.expect_rect("timeline.track.V2.target"));
    let panel = egui_rect(d.expect_rect("panel.Timeline"));
    let top = d.element_rect("timeline.ruler").map_or(row.min.y, |ruler| row.min.y.max((ruler[1] + ruler[3]) as f32));
    let at = egui::pos2(panel.min.x + d.app().ui.timeline.header_w + 60.0, (top + row.max.y) / 2.0);
    // the OS pointer in native desktop points; the window itself sees no pointer during the drag
    let desktop = origin + at.to_vec2() * zoom;
    d.system.set_pointer(Some([desktop.x, desktop.y]));
    let path = still("drop_os_pointer_zoom.png");
    d.harness.input_mut().hovered_files = vec![egui::HoveredFile { path: Some(path.clone()), mime: String::new() }];
    d.frames(1);
    d.harness.input_mut().hovered_files.clear();
    d.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(path)));
    d.frames(1);
    d.harness.input_mut().dropped_files.clear();
    d.frames(2);
    let status = d.app().ui.status.clone();
    let q = d.app().session.active_sequence().unwrap();
    let counts: Vec<usize> = q.video_tracks.iter().map(|t| t.items.len()).collect();
    assert_eq!(counts.get(1), Some(&1), "the still is on V2, the row under the cursor: {counts:?}, status: {status}");
    assert_eq!(counts.iter().sum::<usize>(), 1, "{counts:?}");
}

/// A 24 fps ProRes movie of `frames` frames, with its sound when `audio` (our own encoder).
fn movie(name: &str, frames: i64, audio: bool) -> PathBuf {
    use filmcraft_engine::project::{Label, Project, SequenceSettings, TrackKind};
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{DemoScene, Generator};
    use filmcraft_time::{FrameRate, Tick, TimeRange};

    let path = fixture(name);
    let (w, h, rate) = (64, 36, FrameRate::FPS_24);
    let dur = rate.tick_of(frames);
    let source = || GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), w, h, rate, dur);
    let mut p = Project::new("fixture");
    let item = filmcraft_engine::demo::add_generator(&mut p, &filmcraft_engine::MediaPool::default(), source(), "scene", Label::Iris, None);
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 1, usize::from(audio), None);
    let range = TimeRange::new(Tick::ZERO, dur);
    let mut v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
    for e in &mut v.effects {
        filmcraft_engine::project::resolve_auto_points(e, (w, h), (w, h));
    }
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    if audio {
        let a = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, range, rate).unwrap();
        p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(a);
    }
    let settings = filmcraft_engine::export::ExportSettings {
        format: filmcraft_engine::export::Format::ProRes,
        path: path.to_string_lossy().into_owned(),
        include_audio: audio,
        ..Default::default()
    };
    let shared: filmcraft_media::SharedSource = std::sync::Arc::new(source().with_name("scene"));
    let provider = move |id| (id == item).then(|| shared.clone());
    filmcraft_engine::export::export(&std::sync::Arc::new(p), seq, &settings, &provider, &Default::default()).unwrap();
    path
}

impl Driver {
    /// Hovers `paths` over `pos` until the Timeline knows what each holds, as the OS drag does, and
    /// returns the drop preview's bands by automation id, as `[x, y, w, h]`; also whether a band is
    /// tagged "Insert".
    fn hover_files(&mut self, pos: egui::Pos2, paths: &[&Path], cmd: bool) -> (std::collections::BTreeMap<String, [f64; 4]>, bool) {
        self.pointer_to(pos);
        let input = self.harness.input_mut();
        input.hovered_files = paths.iter().map(|p| egui::HoveredFile { path: Some(p.to_path_buf()), mime: String::new() }).collect();
        input.events.push(egui::Event::ModifiersChanged(if cmd { egui::Modifiers::COMMAND } else { egui::Modifiers::NONE }));
        // The probes run on background threads: frames go on until each file has its answer
        let keys: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
        for _ in 0..5_000 {
            self.frames(1);
            if keys.iter().all(|k| self.app().session.browser.probes.contains_key(k)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.frames(2);
        let found = self
            .ok("ui.elements", json!({"prefix": "timeline.dropPreview."}))
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let id = e["id"].as_str()?.to_string();
                let r = e["rect"].as_array()?;
                Some((id, [r[0].as_f64()?, r[1].as_f64()?, r[2].as_f64()?, r[3].as_f64()?]))
            })
            .collect();
        let tagged = crate::support::painted_texts(&self.harness).iter().any(|t| t.galley.text() == "Insert");
        let input = self.harness.input_mut();
        input.hovered_files.clear();
        input.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        self.frames(1);
        (found, tagged)
    }
}

fn ids(bands: &std::collections::BTreeMap<String, [f64; 4]>) -> Vec<&str> {
    bands.keys().map(String::as_str).collect()
}

/// What an OS file drag over the Timeline previews: the tracks the file fills at its probed length,
/// several files end to end, and no Insert tag, as dropped files always overwrite.
#[test]
fn os_file_hover_previews_both_video_and_audio_tracks_with_probed_duration() {
    let mut d = Driver::new_sequence();
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
    d.frames(4);
    let v1 = d.point_on_row("timeline.track.V1.target");
    let a1 = d.point_on_row("timeline.track.A1.target");

    let short = movie("preview_av_short.mov", 24, true);
    let long = movie("preview_av_long.mov", 48, true);
    let picture = movie("preview_picture_only.mov", 24, false);

    // picture and sound, whichever row the pointer is on, and the time the file runs
    let mut widths = Vec::new();
    for pos in [v1, a1] {
        let (bands, _) = d.hover_files(pos, &[&short], false);
        assert_eq!(ids(&bands), ["timeline.dropPreview.A1", "timeline.dropPreview.V1"], "{bands:?}");
        let (a, v) = (bands["timeline.dropPreview.A1"], bands["timeline.dropPreview.V1"]);
        assert!((a[0] - v[0]).abs() < 1.0 && (a[2] - v[2]).abs() < 1.0, "picture and sound cover the same time: {bands:?}");
        widths.push(a[2]);
    }
    assert!((widths[0] - widths[1]).abs() < 1.0, "{widths:?}");
    let (bands, _) = d.hover_files(v1, &[&long], false);
    let long_w = bands["timeline.dropPreview.V1"][2];
    assert!((long_w - 2.0 * widths[0]).abs() < 2.0, "twice the frames, twice the width: {long_w} against {}", widths[0]);

    // the probe, not the extension, says a movie has no sound
    let (bands, _) = d.hover_files(v1, &[&picture], false);
    assert_eq!(ids(&bands), ["timeline.dropPreview.V1"], "{bands:?}");

    // several files go end to end, each band with a key of its own
    let (bands, _) = d.hover_files(v1, &[&short, &long], false);
    assert_eq!(ids(&bands), ["timeline.dropPreview.A1", "timeline.dropPreview.A1.2", "timeline.dropPreview.V1", "timeline.dropPreview.V1.2"], "{bands:?}");
    let (first, second) = (bands["timeline.dropPreview.V1"], bands["timeline.dropPreview.V1.2"]);
    assert!((second[0] - (first[0] + first[2])).abs() < 1.0, "the second file starts where the first ends: {bands:?}");
    assert!((second[2] - 2.0 * first[2]).abs() < 2.0, "{bands:?}");

    // dropped files overwrite, so Cmd does not promise an insert
    let (bands, tagged) = d.hover_files(v1, &[&short], true);
    assert_eq!(bands.len(), 2, "{bands:?}");
    assert!(!tagged, "no band is tagged Insert");

    let still_path = still("preview_still_upstream.png");
    let (bands, _) = d.hover_files(v1, &[&still_path], false);
    assert_eq!(ids(&bands), ["timeline.dropPreview.V1"], "a still fills V1 only: {bands:?}");

    let wav_path = tone("preview_wav_upstream.wav");
    let (bands, _) = d.hover_files(v1, &[&wav_path], false);
    assert_eq!(ids(&bands), ["timeline.dropPreview.A1"], "a WAV fills A1 only: {bands:?}");
    assert!(bands["timeline.dropPreview.A1"][2] < widths[0], "the tone's half second is shorter than the movie: {bands:?}");
}

/// With Import image sequences on, a lone numbered still previews at the length of the sequence it
/// imports as.
#[test]
fn os_file_hover_of_a_numbered_still_previews_the_image_sequence_it_imports() {
    let mut d = Driver::new_sequence();
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
    d.frames(4);
    let v1 = d.point_on_row("timeline.track.V1.target");
    let frames: Vec<PathBuf> = (1..=12).map(|n| still(&format!("preview_seq_{n:04}.png"))).collect();
    let first = frames[0].as_path();

    let (bands, _) = d.hover_files(v1, &[first], false);
    let as_still = bands["timeline.dropPreview.V1"][2];

    d.app().session.prefs.media.import_image_sequences = true;
    // the sequence's size differs from the Timeline's, which would ask before placing
    d.app().session.prefs.timeline.clip_mismatch_warning = false;
    d.harness.input_mut().hovered_files = vec![egui::HoveredFile { path: Some(first.to_path_buf()), mime: String::new() }];
    let mut width = as_still;
    for _ in 0..5_000 {
        d.frames(1);
        if let Some(r) = d.element_rect("timeline.dropPreview.V1") {
            width = r[2];
        }
        if width < as_still - 1.0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(width < as_still - 1.0, "twelve frames are shorter than a still: {width} against {as_still}");

    d.harness.input_mut().hovered_files.clear();
    d.drop_files(v1, &[first.to_path_buf()]);
    let q = d.app().session.active_sequence().unwrap();
    let clip = q.video_tracks[0].items.first().expect("the sequence is placed");
    let placed = (clip.end() - clip.start).seconds() as f32 * 50.0;
    assert!((placed - width as f32).abs() < 2.0, "the preview is as long as the clip placed: {width} against {placed}");
}

/// An OS drop imports a file anew, so the settings of an item already made from it do not shape the
/// preview.
#[test]
fn os_file_hover_of_a_known_file_previews_a_fresh_import() {
    let mut d = Driver::new_sequence();
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
    d.frames(4);
    let v1 = d.point_on_row("timeline.track.V1.target");
    let path = movie("preview_known_av.mov", 24, true);
    let key = path.to_string_lossy().to_string();
    d.exec("mediaBrowser.import", json!({"paths": [key]}));
    let session = &mut d.app().session;
    let item = filmcraft_engine::media_browser::item_for_path(session, &key).expect("imported");
    let media = std::sync::Arc::make_mut(&mut session.project).item_mut(item).and_then(|i| i.as_media_mut()).unwrap();
    media.interpret.audio_channels =
        Some(filmcraft_engine::project::AudioChannelMap { format: filmcraft_engine::project::AudioChannels::Mono, clips: vec![vec![0], vec![0]] });

    let (bands, _) = d.hover_files(v1, &[&path], false);
    assert_eq!(ids(&bands), ["timeline.dropPreview.A1", "timeline.dropPreview.V1"], "{bands:?}");
}

/// A file re-rendered between two drags previews at its new length, not the first probe's.
#[test]
fn os_file_hover_of_a_rerendered_file_previews_its_new_length() {
    let mut d = Driver::new_sequence();
    d.ok("ui.set", json!({"timeline": {"pps": 50.0, "scroll": 0.0}}));
    d.frames(4);
    let v1 = d.point_on_row("timeline.track.V1.target");
    let path = movie("preview_rerendered.mov", 24, true);
    let (bands, _) = d.hover_files(v1, &[&path], false);
    let short = bands["timeline.dropPreview.V1"][2];
    let longer = movie("preview_rerendered.mov", 48, true);
    assert_eq!(longer, path);
    let (bands, _) = d.hover_files(v1, &[&path], false);
    let long = bands["timeline.dropPreview.V1"][2];
    assert!(long > short * 1.5, "the second drag previews the new length: {short} then {long}");

    // a probe an earlier drag started is still running: its result, of the older file, is dropped
    let key = path.to_string_lossy().to_string();
    let mut old = d.app().session.browser.probes.get(&key).cloned().flatten().unwrap();
    old.duration = filmcraft_time::Tick(old.duration.0 / 2);
    d.app().session.browser.probing.insert(key.clone());
    d.harness.input_mut().hovered_files = vec![egui::HoveredFile { path: Some(path.clone()), mime: String::new() }];
    d.frames(2);
    d.app().session.browser.probe_results.lock().unwrap().push((key, Some(old)));
    let (bands, _) = d.hover_files(v1, &[&path], false);
    let after = bands["timeline.dropPreview.V1"][2];
    assert!((after - long).abs() < 2.0, "the late result is not previewed: {after} against {long}");
}

impl Driver {
    fn answer_numbered_drop(&mut self, label: &str) {
        for _ in 0..80 {
            let dialogs = self.ok("ui.inspect", json!({}))["dialogs"].clone();
            if dialogs.as_array().unwrap().iter().any(|d| d["key"] == "imageSequenceDrop") {
                self.ok("ui.click", json!({"label": label}));
                self.frames(3);
                return;
            }
            self.frames(1);
        }
        panic!("the numbered drop offered no choice");
    }
}

#[test]
fn numbered_drop_offers_the_whole_sequence_even_from_the_middle() {
    let mut d = Driver::empty();
    let files: Vec<_> = (1..=3).map(|n| still(&format!("drop_dialog_mid_{n:04}.png"))).collect();
    d.drop_on_empty_timeline(&files[1]);
    d.answer_numbered_drop("Import Image Sequence");
    assert_eq!(d.clip_counts(), (1, 0));
    let project = &d.app().session.project;
    let media = project.items.values().find_map(|item| item.as_media()).unwrap();
    assert_eq!(media.info.kind, filmcraft_media::MediaKind::ImageSequence);
    assert_eq!(media.info.duration, media.info.frame_rate().tick_of(3));
}

#[test]
fn numbered_drop_can_keep_the_still_or_cancel_without_placing_anything() {
    let mut d = Driver::new_sequence();
    d.app().session.prefs.timeline.clip_mismatch_warning = false;
    let files: Vec<_> = (1..=2).map(|n| still(&format!("drop_dialog_end_{n:04}.png"))).collect();
    let before = d.app().session.project.items.len();
    d.drop_on_row("timeline.track.V1.target", &files[1]);
    d.answer_numbered_drop("Cancel");
    assert_eq!(d.app().session.project.items.len(), before);
    assert_eq!(d.clip_counts(), (0, 0));
    d.drop_on_row("timeline.track.V1.target", &files[0]);
    d.answer_numbered_drop("Import Still");
    assert_eq!(d.clip_counts(), (1, 0));
    let q = d.app().session.active_sequence().unwrap();
    assert!(q.video_tracks[0].items[0].duration > q.settings.frame_rate.tick_of(2));
}

#[test]
fn numbered_drop_with_placement_off_imports_only_to_the_bin() {
    let mut d = Driver::new_sequence();
    d.app().session.prefs.timeline.drop_import_to_timeline = false;
    let files: Vec<_> = (1..=2).map(|n| still(&format!("drop_dialog_bin_{n:04}.png"))).collect();
    let before = d.app().session.project.items.len();
    d.drop_on_row("timeline.track.V1.target", &files[0]);
    d.answer_numbered_drop("Import Image Sequence");
    assert_eq!(d.app().session.project.items.len(), before + 1);
    assert!(d.app().session.project.items.values().filter_map(|i| i.as_media()).any(|m| m.info.kind == filmcraft_media::MediaKind::ImageSequence));
    assert_eq!(d.clip_counts(), (0, 0));
}

#[test]
fn numbered_drop_keeps_its_original_bin_after_navigation() {
    let mut d = Driver::new_sequence();
    d.app().session.prefs.timeline.drop_import_to_timeline = false;
    let bin = d.exec("file.newBin", json!({"name":"Later"}))["bin"].as_u64().unwrap();
    let files: Vec<_> = (1..=2).map(|n| still(&format!("drop_saved_bin_{n:04}.png"))).collect();
    let before: Vec<_> = d.app().session.project.items.keys().copied().collect();
    let root = d.app().session.project.root.id;
    assert_eq!(d.app().import_bin(), root);
    d.drop_on_row("timeline.track.V1.target", &files[0]);
    d.ok("ui.menu.invoke", json!({"id":"projectPanel.openBin","params":{"bin":bin,"how":"inPlace"}}));
    assert_eq!(d.app().import_bin().0, bin);
    d.answer_numbered_drop("Import Still");
    let project = &d.app().session.project;
    let item = *project.items.keys().find(|id| !before.contains(id)).expect("import despite bin navigation");
    assert!(project.root.children.contains(&filmcraft_project::BinEntry::Item(item)));
}
