//! Media files changing on disk while the project is open (Settings ▸ Media ▸ Automatically
//! refresh growing files, `media_watch`): a re-rendered movie is read again (new length, new
//! picture, new identity) without an undo step, a file still being written is tried again, and
//! the background look does the same.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use filmcraft_media::DemoScene;
use filmcraft_render::SourceProvider;
use serde_json::json;

use crate::media_test_util::{frame_rgba, make_movie, psnr, session_with, tmp_dir};
use crate::{Services, Session};

const W: u32 = 160;
const H: u32 = 90;

/// Write a movie over `path` so its modification time moves even on coarse file systems.
fn rerender(path: &std::path::Path, scene: DemoScene, frames: i64) {
    std::thread::sleep(std::time::Duration::from_millis(30));
    make_movie(path, scene, W, H, frames);
}

fn refresh(s: &mut Session) -> serde_json::Value {
    s.execute("media.refreshChanged", json!({})).unwrap()
}

/// What frame 3 of a fresh import of `scene` looks like.
fn reference(name: &str, scene: DemoScene, frames: i64) -> Vec<u8> {
    let root = tmp_dir(name);
    let f = root.join("ref.mov");
    make_movie(&f, scene, W, H, frames);
    let (mut r, _, _) = session_with(&[&f]);
    frame_rgba(&mut r, 3, 1.0).2
}

#[test]
fn a_rerendered_movie_is_read_again_without_an_undo_step() {
    let root = tmp_dir("watch-rerender");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let before = frame_rgba(&mut s, 3, 1.0).2;
    let length = s.project.item(item).unwrap().duration();
    s.saved_revision = s.revision;
    let undo = s.history.undo.len();
    // First look: remembered, nothing to read.
    assert_eq!(refresh(&mut s), json!({"refreshed": []}));
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}));
    let m = s.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.duration.0, length.0 * 2, "the new length");
    assert_eq!(m.identity, crate::relink::identity_of(&*s.services, &a.to_string_lossy()).ok(), "relinking compares with the new file");
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(psnr(&after, &reference("watch-rerender-ref", DemoScene::CityNight, 24)) > 40.0, "the new picture");
    assert!(psnr(&after, &before) < 30.0, "not the old one");
    assert_eq!(s.history.undo.len(), undo, "the file changed, not the edit");
    assert!(!s.is_dirty());
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "acted on once");
}

#[test]
fn a_file_still_being_written_is_tried_again() {
    let root = tmp_dir("watch-partial");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    refresh(&mut s);
    // The other app has only written the start of the file so far.
    let full = root.join("full.mov");
    make_movie(&full, DemoScene::CityNight, W, H, 24);
    let bytes = std::fs::read(&full).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&a, &bytes[..64]).unwrap();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}));
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&a, &bytes).unwrap();
    assert_eq!(refresh(&mut s), json!({"refreshed": [items[0].0]}));
}

#[test]
fn a_background_look_reads_changed_media_again() {
    let root = tmp_dir("watch-scan");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let look = |s: &mut Session| {
        s.start_media_scan();
        let t0 = std::time::Instant::now();
        loop {
            if let Some(r) = s.poll_media_scan() {
                return r.unwrap();
            }
            assert!(t0.elapsed().as_secs() < 10, "the look never finished");
            std::thread::yield_now();
        }
    };
    assert_eq!(look(&mut s), json!({"refreshed": []}));
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(look(&mut s), json!({"refreshed": [items[0].0]}));
    assert!(s.media_scan.is_none());
}

/// A host whose first open of a media file stops half way: it says the open has begun, waits to be
/// let go, then reads the file as it was (`None`: the read fails, as one caught by the rewrite
/// would). Later opens read the same without waiting.
struct HeldOpen {
    was: Option<Arc<[u8]>>,
    begun: mpsc::Sender<()>,
    go: Mutex<mpsc::Receiver<()>>,
    held: AtomicBool,
}

impl Services for HeldOpen {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other(format!("{path}: read whole")))
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        if !self.held.swap(true, Ordering::SeqCst) {
            self.begun.send(()).unwrap();
            self.go.lock().unwrap().recv().unwrap();
        }
        Some(match &self.was {
            Some(bytes) => Ok(Arc::new(filmcraft_media::reader::MemReader(bytes.clone()))),
            None => Err(std::io::Error::other(format!("{path}: changed while read"))),
        })
    }
}

/// A thread opens `a.mov` for the item (playback, a waveform job) and is held half way while the
/// file is replaced and the watcher reads the new one; it then finishes reading the old file
/// (`reads_old_file`) or fails on the rewrite.
fn open_overtaken_by_the_watcher(name: &str, reads_old_file: bool) {
    let a = tmp_dir(name).join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let was: Arc<[u8]> = std::fs::read(&a).unwrap().into();
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    refresh(&mut s);
    // First use after opening the project: nothing cached for the item yet.
    s.media.remove(item);
    let (begun_tx, begun) = mpsc::channel();
    let (go, go_rx) = mpsc::channel();
    let host = HeldOpen { was: reads_old_file.then_some(was), begun: begun_tx, go: Mutex::new(go_rx), held: AtomicBool::new(false) };
    let provider = s.media.provider(s.project.clone(), Arc::new(host));
    let late = std::thread::spawn(move || provider.source(item));
    begun.recv().expect("the open began");
    // Longer, so its size alone tells the watcher it changed.
    make_movie(&a, DemoScene::CityNight, W, H, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}));
    let watched = s.media.cached(item).unwrap();
    let record = s.media.offline_status(item);
    go.send(()).unwrap();
    let late = late.join().unwrap().unwrap();
    assert!(Arc::ptr_eq(&s.media.source_for(&s.project, item, &*s.services).unwrap(), &watched), "the pool serves the new file");
    assert_eq!(s.media.offline_status(item), record, "the item keeps the offline record the watcher left");
    assert!(Arc::ptr_eq(&late, &watched), "the late open returns the new file too");
}

/// An open that began before the watcher read a replaced file never caches over the new file's
/// source or its offline record, whether it read the old file or failed on the rewrite.
#[test]
fn an_open_begun_before_the_file_was_replaced_never_caches_over_the_new_one() {
    open_overtaken_by_the_watcher("watch-late-open", true);
    open_overtaken_by_the_watcher("watch-late-failure", false);
}

/// With no overlap, as before: the pool's open of the file is cached and shared by later uses, and
/// the watcher's read of the replaced file then takes its place.
#[test]
fn an_open_and_a_replacement_that_do_not_overlap_are_cached_in_turn() {
    let a = tmp_dir("watch-in-turn").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    refresh(&mut s);
    s.media.remove(item);
    let open = |s: &Session| s.media.source_for(&s.project, item, &*s.services).unwrap();
    let opened = open(&s);
    assert!(Arc::ptr_eq(&open(&s), &opened), "the open is cached and shared");
    make_movie(&a, DemoScene::CityNight, W, H, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}));
    let watched = s.media.cached(item).unwrap();
    assert!(!Arc::ptr_eq(&watched, &opened), "the watcher's source replaces it");
    assert!(Arc::ptr_eq(&open(&s), &watched), "and is the one shared from then on");
}

/// The interface asks on every frame whether there is anything to watch: file media that is not
/// made offline. Generators are not files.
#[test]
fn only_file_media_is_watched() {
    let mut s = Session::default();
    s.execute("file.importDemoFootage", json!({"scene": "Aurora"})).unwrap();
    assert!(!crate::media_watch::has_media_files(&s.project));
    let a = tmp_dir("watch-has-files").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let item = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap()["items"][0].as_u64().unwrap();
    assert!(crate::media_watch::has_media_files(&s.project));
    s.execute("media.makeOffline", json!({"items": [item]})).unwrap();
    assert!(!crate::media_watch::has_media_files(&s.project));
}
