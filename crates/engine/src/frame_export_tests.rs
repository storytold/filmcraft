use crate::{Session, keyboard};
use filmcraft_media::{DemoScene, Generator, generators::GeneratorSource};
use filmcraft_project::{ItemId, Label};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde_json::json;
use std::sync::Arc;

fn session() -> (Session, ItemId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width":128,"height":72,"fps":24})).unwrap();
    let item = crate::demo::add_generator(
        Arc::make_mut(&mut s.project),
        &s.media,
        GeneratorSource::new(Generator::Demo(DemoScene::Aurora), 128, 72, FrameRate::FPS_24, Tick(5 * TICKS_PER_SECOND)),
        "Source clip",
        Label::Iris,
        None,
    );
    s.execute("timeline.place", json!({"item":item.0,"track":"V1"})).unwrap();
    s.execute("source.open", json!({"item":item.0})).unwrap();
    (s, item)
}

#[test]
fn frame_export_uses_the_preference_when_no_path_is_given() {
    let (mut s, _) = session();
    let dir = std::env::temp_dir().join(format!("fc-frame-default-output-{}", std::process::id()));
    let preferred = dir.join("stills");
    let project = dir.join("project");
    std::fs::create_dir_all(&preferred).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    s.path = Some(project.join("edit.fcproj").to_string_lossy().into_owned());
    s.execute("prefs.set", json!({"key": "general.defaultOutputFolder", "value": preferred})).unwrap();
    let still = s.execute("file.exportFrame", json!({})).unwrap();
    let path = std::path::Path::new(still["path"].as_str().unwrap());
    assert_eq!(path.parent(), Some(preferred.as_path()));
    assert!(path.is_file());
    let explicit = project.join("chosen.png");
    s.execute("file.exportFrame", json!({"path": explicit})).unwrap();
    assert!(explicit.is_file());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn frame_export_creates_a_missing_preferred_folder() {
    let (mut s, _) = session();
    let dir = std::env::temp_dir().join(format!("fc-frame-missing-output-{}", std::process::id()));
    let preferred = dir.join("not yet").join("stills");
    s.execute("prefs.set", json!({"key": "general.defaultOutputFolder", "value": preferred})).unwrap();
    let still = s.execute("file.exportFrame", json!({})).unwrap();
    let path = std::path::Path::new(still["path"].as_str().unwrap());
    assert_eq!(path.parent(), Some(preferred.as_path()));
    assert!(path.is_file());
    // the dialog passes the folder it shows as part of an explicit path
    let explicit = dir.join("also missing").join("chosen.png");
    s.execute("file.exportFrame", json!({"path": explicit})).unwrap();
    assert!(explicit.is_file());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn frame_export_selects_the_correct_monitor_time_and_original_media() {
    let (mut s, item) = session();
    let dir = std::env::temp_dir().join(format!("fc-frame-original-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let proxy = dir.join("proxy.png");
    image::RgbaImage::from_pixel(16, 9, image::Rgba([255, 0, 0, 255])).save(&proxy).unwrap();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().proxy =
        Some(filmcraft_project::MediaRef::File { path: proxy.to_string_lossy().into_owned() });
    s.media.set_use_proxies(true);
    s.state.source_playhead = FrameRate::FPS_24.tick_of(20);
    s.set_playhead(FrameRate::FPS_24.tick_of(35));
    let before = s.project.to_json();
    let revision = s.revision;
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
    let expected_source = filmcraft_render::render_item(&s.project, item, s.state.source_playhead, 1.0, &provider).unwrap().to_rgba8();
    let preview_provider = s.media.provider(s.project.clone(), s.services.clone());
    let preview = filmcraft_render::render_item(&s.project, item, s.state.source_playhead, 1.0, &preview_provider).unwrap().to_rgba8();
    assert_ne!(preview, expected_source, "the preview really uses the red proxy");
    let seq = s.state.active_sequence.unwrap();
    let expected_program =
        filmcraft_render::render_sequence(&s.project, seq, s.playhead(), filmcraft_render::RenderOptions { captions: true, ..Default::default() }, &provider)
            .to_rgba8();
    assert_ne!(expected_source, expected_program);
    for (target, time, expected) in [("source", s.state.source_playhead, expected_source), ("program", s.playhead(), expected_program)] {
        let path = dir.join(format!("{target}.png"));
        let result = s.execute("file.exportFrame", json!({"target":target,"path":path.to_string_lossy()})).unwrap();
        assert_eq!(result["time"], json!(time.0));
        let image = image::load_from_memory(&std::fs::read(path).unwrap()).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (128, 72));
        assert_eq!(image.into_raw(), expected);
    }
    assert_eq!(s.project.to_json(), before);
    assert_eq!(s.revision, revision);
    assert!(s.media.use_proxies());
    drop(s);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_frame_export_works_without_an_active_sequence_and_rejects_bad_params() {
    let (mut s, item) = session();
    s.state.active_sequence = None;
    let path = std::env::temp_dir().join(format!("fc-source-frame-{}.png", std::process::id()));
    let r = s.execute("file.exportFrame", json!({"target":"source","path":path.to_string_lossy()})).unwrap();
    assert_eq!(r["width"], 128);
    assert!(s.execute("file.exportFrame", json!({"path":path.to_string_lossy()})).is_err());
    for params in [
        json!({"target":"wrong"}),
        json!({"target":3}),
        json!({"target":"source","time":-1}),
        json!({"target":"source","time":"bad"}),
        json!({"target":"source","item":0}),
        json!({"target":"source","format":false}),
        json!({"target":"source","import":"yes"}),
        json!({"target":"source","path":""}),
    ] {
        assert!(s.execute("file.exportFrame", params.clone()).is_err(), "{params}");
    }
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().info.video = None;
    assert!(s.execute("file.exportFrame", json!({"target":"source","path":path.to_string_lossy()})).is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn frame_export_snapshots_are_independent_of_later_monitor_selection() {
    let (mut s, item) = session();
    s.state.source_playhead = FrameRate::FPS_24.tick_of(19);
    let target = keyboard::frame_export_target(&s, &json!({"target":"source"})).unwrap();
    s.state.source_item = None;
    s.state.source_playhead = Tick::ZERO;
    let path = std::env::temp_dir().join(format!("fc-captured-frame-{}.bmp", std::process::id()));
    let r = s.execute("file.exportFrame", json!({"target":"source","item":item.0,"time":target.time.0,"format":"bmp","path":path.to_string_lossy()})).unwrap();
    assert_eq!(r["time"], json!(target.time.0));
    assert_eq!(&std::fs::read(&path).unwrap()[..2], b"BM");
    std::fs::remove_file(path).unwrap();
    let seq = s.state.active_sequence.unwrap();
    Arc::make_mut(&mut s.project).sequence_mut(seq).unwrap().settings.frame_rate = FrameRate { num: 1, den: i64::MAX };
    assert!(keyboard::frame_export_target(&s, &json!({})).is_err());
}

/// A source whose pictures are still on their way, as a WebCodecs decode or a Blob read on the web.
struct Loading(filmcraft_media::MediaInfo);

impl filmcraft_media::MediaSource for Loading {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.0
    }
    fn video_frame(&self, _: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        filmcraft_media::pending::mark();
        Err(filmcraft_media::MediaError::Decode("still decoding".into()))
    }
    fn audio(&self, _: i64, _: usize, _: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        filmcraft_media::pending::mark();
        Err(filmcraft_media::MediaError::Decode("still loading".into()))
    }
}

#[test]
fn a_frame_still_loading_is_reported_not_saved_blank() {
    let (mut s, item) = session();
    let generator = s.media.cached(item).unwrap();
    s.media.insert(item, Arc::new(Loading(generator.info().clone())));
    let dir = std::env::temp_dir().join(format!("fc-frame-loading-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for target in ["program", "source"] {
        let path = dir.join(format!("{target}.png"));
        let err = s.execute("file.exportFrame", json!({"target":target,"path":path.to_string_lossy()})).unwrap_err();
        assert!(err.to_string().contains("still loading"), "{target}: {err}");
        assert!(!path.exists(), "{target}: nothing is written");
    }
    // once the picture is there, the same export succeeds
    s.media.insert(item, generator);
    for target in ["program", "source"] {
        let path = dir.join(format!("{target}.png"));
        s.execute("file.exportFrame", json!({"target":target,"path":path.to_string_lossy()})).unwrap();
        assert!(path.exists(), "{target}");
    }
    drop(s);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_earlier_deferred_read_does_not_fail_the_export() {
    let (mut s, _) = session();
    filmcraft_media::pending::mark();
    let path = std::env::temp_dir().join(format!("fc-frame-stale-pending-{}.png", std::process::id()));
    s.execute("file.exportFrame", json!({"target":"program","path":path.to_string_lossy()})).unwrap();
    assert!(!filmcraft_media::pending::is_set());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn jpeg_xl_frame_rejects_import_before_overwriting_the_destination() {
    let (mut s, _) = session();
    let dir = tempfile::tempdir().unwrap();
    s.execute("prefs.set", json!({"key": "general.defaultOutputFolder", "value": dir.path()})).unwrap();
    let result = s.execute("file.exportFrame", json!({"format":"JXL","depth":16})).unwrap();
    let path = std::path::Path::new(result["path"].as_str().unwrap());
    assert_eq!(path.extension().unwrap(), "jxl");
    assert!(path.is_file());
    std::fs::write(path, b"keep me").unwrap();
    let request = json!({"target":"source","path":path,"format":"jxl","import":true});
    assert!(s.execute("file.exportFrame", request).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep me");
}

#[test]
fn jpeg_xl_encoder_failure_leaves_the_existing_file_intact() {
    // The pinned JPEG XL writer needs at least two rows.
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"width":3,"height":1})).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("still.jxl");
    std::fs::write(&path, b"existing picture").unwrap();
    assert!(s.execute("file.exportFrame", json!({"format":"jxl","path":path})).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"existing picture");
}
