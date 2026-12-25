//! Pictures with a side longer than a sequence frame may have (screenshots of web pages, panoramas).

use serde_json::json;

use crate::Session;

/// Saves `file` with a picture of `w`x`h`, white with a black right half, and imports it.
fn import(s: &mut Session, file: &std::path::Path, w: u32, h: u32) -> u64 {
    if file.extension().is_some_and(|e| e == "y4m") {
        let mut data = format!("YUV4MPEG2 W{w} H{h} F24:1 Ip A1:1 Cmono\nFRAME\n").into_bytes();
        data.resize(data.len() + (w * h) as usize, 235);
        std::fs::write(file, data).unwrap();
    } else {
        image::GrayImage::from_fn(w, h, |x, _| image::Luma([if x < w / 2 { 255 } else { 0 }])).save(file).unwrap();
    }
    s.execute("file.import", json!({"paths": [file.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap()
}

fn saved_and_opened(s: &mut Session, dir: &std::path::Path) -> Session {
    let path = dir.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap_or_else(|e| panic!("the saved project doesn't open: {e}"));
    t
}

/// The project opens again with the picture in it, and shows, thumbnails and exports it as before.
#[test]
fn a_project_with_a_very_long_picture_opens_again() {
    for (name, w, h) in [("wide.png", 33_000, 16), ("tall.png", 16, 33_000), ("wide.y4m", 33_000, 16)] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"width": 640, "height": 360})).unwrap();
        let item = import(&mut s, &dir.path().join(name), w, h);
        let clip = s.execute("timeline.place", json!({"item": item, "time": 0, "track": "V1"})).unwrap()["clips"][0].clone();
        // every pixel of the picture counts, not a reduced one
        s.execute("effects.setParam", json!({"clip": clip, "effect": "motion", "param": "scale", "value": 100.0})).unwrap();
        let mut t = saved_and_opened(&mut s, dir.path());

        let video = t.project.item(filmcraft_project::ItemId(item)).unwrap().as_media().unwrap().info.video.clone().unwrap();
        assert_eq!((video.width, video.height), (w, h), "{name}");
        let picture = |s: &mut Session, out: &str| {
            let out = dir.path().join(out);
            s.execute("file.exportFrame", json!({"path": out.to_string_lossy()})).unwrap();
            image::open(out).unwrap().to_rgb8()
        };
        let (before, after) = (picture(&mut s, "before.png"), picture(&mut t, "after.png"));
        assert!(before.get_pixel(316, 180).0[0] > 200, "{name} is in the picture");
        assert!(name == "wide.y4m" || before.get_pixel(324, 180).0[0] < 50, "{name}: its middle is in the middle");
        assert_eq!(before, after, "{name}");
        let thumbnail = filmcraft_render::render_item(
            &t.project,
            filmcraft_project::ItemId(item),
            filmcraft_time::Tick::ZERO,
            160.0 / w as f32,
            &t.media.provider(t.project.clone(), t.services.clone()),
        )
        .unwrap();
        assert!(thumbnail.w > 0 && thumbnail.h > 0, "{name}");

        // the file is gone: the slate that stands in for it has the size the project gives
        std::fs::remove_file(dir.path().join(name)).unwrap();
        let mut offline = Session::default();
        offline.execute("file.open", json!({"path": dir.path().join("p.fcproj").to_string_lossy()})).unwrap();
        picture(&mut offline, "offline.png");
    }
}

/// A sequence can't have such a frame, and one that has keeps the project from opening: it is not
/// made.
#[test]
fn a_sequence_is_not_made_in_the_size_of_a_very_long_picture() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::default();
    let item = import(&mut s, &dir.path().join("wide.png"), 40_000, 10);
    let sound = dir.path().join("sound.wav");
    crate::media_test_util::write_wav(&sound, 1.0);
    let sound = s.execute("file.import", json!({"paths": [sound.to_string_lossy()]})).unwrap()["items"][0].clone();
    let sequences = s.project.sequences().count();
    for (command, params) in [
        ("file.newSequenceFromClip", json!({"items": [item]})),
        ("file.newSequence", json!({"fromItem": item})),
        ("clip.createMulticam", json!({"items": [item], "method": "in"})),
        ("clip.mergeClips", json!({"items": [item, sound], "method": "in"})),
    ] {
        let error = s.execute(command, params).unwrap_err().to_string();
        assert!(error.contains("at most 32768 pixels per side"), "{command}: {error}");
        assert_eq!(s.project.sequences().count(), sequences, "{command}");
    }
    saved_and_opened(&mut s, dir.path());
}

/// After a crash, the recovery file of such a project opens too.
#[test]
fn a_project_with_a_very_long_picture_is_recovered() {
    let dir = tempfile::tempdir().unwrap();
    let start = |s: &mut Session| {
        let mut cfg = crate::autosave::AutosaveConfig::new(dir.path().join("data"));
        cfg.journal_debounce = std::time::Duration::ZERO;
        s.start_autosave(cfg).unwrap();
    };
    let mut s = Session::default();
    start(&mut s);
    let item = import(&mut s, &dir.path().join("wide.png"), 40_000, 1000);
    let t0 = std::time::Instant::now();
    while s.persistence.as_ref().unwrap().status.journaled_revision != s.revision {
        assert!(t0.elapsed().as_secs() < 10, "the recovery file is not written");
        std::thread::sleep(std::time::Duration::from_millis(10));
        s.poll_persistence();
    }
    s.persistence.take().unwrap().simulate_crash();

    let mut t = Session::default();
    start(&mut t);
    t.execute("file.recover", json!({})).unwrap();
    let video = t.project.item(filmcraft_project::ItemId(item)).unwrap().as_media().unwrap().info.video.clone().unwrap();
    assert_eq!((video.width, video.height), (40_000, 1000));
    t.shutdown();
}
