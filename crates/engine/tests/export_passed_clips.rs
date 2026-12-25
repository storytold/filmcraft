//! An export opens its own copy of every clip and keeps it open to the end. Its decoder and its
//! decoded frames must not stay with it: a 4K clip holds hundreds of MB of each, so an export of many
//! clips held gigabytes for pictures it had long written (#1443). In a process of its own: the
//! decoders and the frames are counted process-wide.

use std::sync::{Arc, Mutex};

use filmcraft_codecs::gop::{cached_bytes, live_decoders};
use filmcraft_engine::Session;
use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;
use filmcraft_render::SourceProvider;
use filmcraft_time::Tick;
use serde_json::json;

const CLIPS: usize = 4;

/// The provider an export reads from, noting what is held each time a part has been rendered:
/// (timeline rendered so far, live decoders, bytes of decoded frames).
struct Noting<P> {
    inner: P,
    held: Mutex<Vec<(Tick, usize, usize)>>,
}

impl<P: SourceProvider> SourceProvider for Noting<P> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.inner.source(item)
    }
    fn rendered(&self, span: Tick) {
        self.inner.rendered(span);
        let mut held = self.held.lock().unwrap();
        let at = held.last().map_or(Tick::ZERO, |h| h.0) + span;
        held.push((at, live_decoders(), cached_bytes()));
    }
}

#[test]
fn an_export_lets_go_of_the_clips_it_has_passed() {
    let dir = filmcraft_testkit::workspace_root().join("target").join("export-tests").join(format!("engine-passed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| dir.join(name).to_string_lossy().to_string();

    // six seconds of small H.264, copied so that each clip is a file of its own
    let mut s = Session::default();
    let scene = s.execute("file.importDemoFootage", json!({"scene": "Aurora"})).unwrap()["items"][0].clone();
    s.execute("file.newSequence", json!({"name": "clip", "width": 160, "height": 90, "fps": 12})).unwrap();
    s.execute("timeline.place", json!({"item": scene, "seconds": 0})).unwrap();
    let r = s
        .execute("file.exportMedia", json!({"path": file("0.mp4"), "format": "h264", "range": "custom", "startSeconds": 0, "endSeconds": 6, "wait": true}))
        .unwrap();
    assert!(r["error"].is_null(), "{r}");
    let paths: Vec<String> = (0..CLIPS).map(|i| file(&format!("{i}.mp4"))).collect();
    for p in &paths[1..] {
        std::fs::copy(&paths[0], p).unwrap();
    }
    let items = s.execute("file.import", json!({"paths": paths})).unwrap()["items"].clone();
    s.execute("file.newSequence", json!({"name": "cut", "width": 160, "height": 90, "fps": 12})).unwrap();
    for (i, item) in items.as_array().unwrap().iter().enumerate() {
        s.execute("timeline.place", json!({"item": item, "seconds": 6 * i})).unwrap();
    }
    filmcraft_codecs::gop::release_idle();
    assert_eq!((live_decoders(), cached_bytes()), (0, 0));

    let provider = Noting { inner: s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources(), held: Mutex::default() };
    let settings = filmcraft_export::ExportSettings { path: file("out.mp4"), ..Default::default() };
    let seq = s.state.active_sequence.unwrap();
    let report = filmcraft_export::export(&Arc::clone(&s.project), seq, &settings, &provider, &Default::default()).unwrap();
    assert_eq!(report.frames, 12 * 6 * CLIPS as u64);

    let held = provider.held.into_inner().unwrap();
    let second = |n: i64| Tick(n * filmcraft_time::TICKS_PER_SECOND);
    assert_eq!(held.last().unwrap().0, second(6 * CLIPS as i64), "every part of the timeline is told once");
    // never more than the clip on screen and the one beside it, with 5 s to let go of a clip
    let most = held.iter().map(|h| h.1).max().unwrap();
    assert!((1..=2).contains(&most), "{most} live decoders at once: {held:?}");
    // and no more frames at the end than one clip leaves
    let one_clip = held.iter().filter(|h| h.0 <= second(5)).map(|h| h.2).max().unwrap();
    let last = held.last().unwrap();
    assert!(one_clip > 0 && last.1 == 1 && last.2 <= one_clip * 6 / 5 + (160 * 90 * 3 / 2) * 32, "{one_clip} bytes for one clip: {held:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
