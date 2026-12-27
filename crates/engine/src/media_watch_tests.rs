//! Media files changing on disk while the project is open (Settings ▸ Media ▸ Automatically
//! refresh growing files, `media_watch`): a re-rendered movie is read again (new length, new
//! picture, new identity) without an undo step, a file still being written is tried again, and
//! the background look does the same.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use filmcraft_media::{DemoScene, SharedSource};
use filmcraft_project::{ItemId, Project, SequenceSettings, TrackKind};
use filmcraft_render::SourceProvider;
use filmcraft_time::{Tick, TimeRange};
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

/// Wait for the look [`Session::start_media_scan`] began and apply it, as the interface does when
/// it polls: to the project as it is by then.
fn finish_look(s: &mut Session) -> serde_json::Value {
    let t0 = std::time::Instant::now();
    loop {
        if let Some(r) = s.poll_media_scan() {
            return r.unwrap();
        }
        assert!(t0.elapsed().as_secs() < 10, "the look never finished");
        std::thread::yield_now();
    }
}

#[test]
fn a_background_look_reads_changed_media_again() {
    let root = tmp_dir("watch-scan");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let look = |s: &mut Session| {
        s.start_media_scan();
        finish_look(s)
    };
    assert_eq!(look(&mut s), json!({"refreshed": []}));
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(look(&mut s), json!({"refreshed": [items[0].0]}));
    assert!(s.media_scan.is_none());
}

/// A host whose first open of a media file stops half way: it says the open has begun, waits to be
/// let go, then reads the file as it was (`None`: the read fails, as one caught by the rewrite
/// would). Later opens read the file as it is now, through `host`.
struct HeldOpen {
    host: Arc<dyn Services>,
    was: Option<Arc<[u8]>>,
    begun: mpsc::Sender<()>,
    go: Mutex<mpsc::Receiver<()>>,
    held: AtomicBool,
}

impl Services for HeldOpen {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.host.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.host.write_file(path, data)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        if self.held.swap(true, Ordering::SeqCst) {
            return self.host.reader(path);
        }
        self.begun.send(()).unwrap();
        self.go.lock().unwrap().recv().unwrap();
        Some(match &self.was {
            Some(bytes) => Ok(Arc::new(filmcraft_media::reader::MemReader(bytes.clone()))),
            None => Err(std::io::Error::other(format!("{path}: changed while read"))),
        })
    }
}

/// A thread (playback, a waveform job) opening the item of `file` through [`HeldOpen`], held half
/// way. It began on first use after the project opened, so nothing was cached for the item.
struct LateOpen {
    s: Session,
    item: ItemId,
    file: PathBuf,
    go: mpsc::Sender<()>,
    open: std::thread::JoinHandle<Option<SharedSource>>,
}

impl LateOpen {
    /// Once let go, the open reads `a.mov` as it was (`reads_old_file`) or fails on the rewrite.
    fn begin(name: &str, reads_old_file: bool) -> Self {
        let file = tmp_dir(name).join("a.mov");
        make_movie(&file, DemoScene::Aurora, W, H, 12);
        let was: Arc<[u8]> = std::fs::read(&file).unwrap().into();
        let (mut s, items, _) = session_with(&[&file]);
        let item = items[0];
        refresh(&mut s);
        s.media.clear();
        let (begun_tx, begun) = mpsc::channel();
        let (go, go_rx) = mpsc::channel();
        let host =
            HeldOpen { host: s.services.clone(), was: reads_old_file.then_some(was), begun: begun_tx, go: Mutex::new(go_rx), held: AtomicBool::new(false) };
        let provider = s.media.provider(s.project.clone(), Arc::new(host));
        let open = std::thread::spawn(move || provider.source(item));
        begun.recv().expect("the open began");
        Self { s, item, file, go, open }
    }

    /// Let the open finish: the session, and the source the open returned.
    fn finish(self) -> (Session, SharedSource) {
        self.go.send(()).unwrap();
        (self.s, self.open.join().unwrap().unwrap())
    }
}

/// While a thread opens `a.mov` (see [`LateOpen`]), the file is replaced and the watcher reads the
/// new one; the open then finishes reading the old file (`reads_old_file`) or fails on the rewrite.
fn open_overtaken_by_the_watcher(name: &str, reads_old_file: bool) {
    let mut open = LateOpen::begin(name, reads_old_file);
    let item = open.item;
    // Longer, so its size alone tells the watcher it changed.
    make_movie(&open.file, DemoScene::CityNight, W, H, 24);
    assert_eq!(refresh(&mut open.s), json!({"refreshed": [item.0]}));
    let watched = open.s.media.cached(item).unwrap();
    let record = open.s.media.offline_status(item);
    let (s, late) = open.finish();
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

/// An open that began before the pool let go of the item's source never caches the old file: the
/// item is opened again from the file now on disk, which here no longer opens, so it says why. The
/// pool lets go of a source when the item is removed (deleted, or its replaced file refused) and
/// when a project opens.
#[test]
fn an_open_begun_before_the_pool_let_go_of_the_item_never_caches_the_old_file() {
    let ways: [(&str, fn(&Session, ItemId)); 2] = [("let-go-remove", |s, item| s.media.remove(item)), ("let-go-clear", |s, _| s.media.clear())];
    for (name, let_go) in ways {
        let open = LateOpen::begin(name, true);
        let item = open.item;
        // Replaced by a file that doesn't open, which renders as a refused one does: the unreadable
        // slate, saying why. The old file's open would play instead.
        std::fs::write(&open.file, b"not a movie").unwrap();
        let_go(&open.s, item);
        let (s, late) = open.finish();
        assert!(s.media.offline_status(item).is_some(), "{name}: the item says its file doesn't open, instead of playing the old one");
        assert!(Arc::ptr_eq(&late, &s.media.cached(item).unwrap()), "{name}: the late open returns what the pool holds");
    }
}

/// With no overlap, the pool's open of the file is cached and shared by later uses, and the
/// watcher's read of the replaced file then takes its place.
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

/// The watcher stops looking at the file of media made offline, and a look that runs meanwhile
/// must not forget what the file was when it was last seen: if the file is replaced while the
/// media is offline, that change is still owed, and the first look after an undo brings the media
/// back opens the file again (seen for the first time, it would only be remembered, and the
/// change never read).
#[test]
fn a_file_replaced_while_made_offline_is_read_again_when_the_media_comes_back() {
    let root = tmp_dir("watch-offline-return");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the premise: the file's stamp is remembered");
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the watcher does not read the file of made-offline media");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the media back online gets its changed file opened again");
    let m = s.project.item(item).unwrap().as_media().unwrap().clone();
    assert_eq!(m.info.duration.0, length.0 * 2, "the new length");
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(psnr(&after, &reference("watch-offline-return-ref", DemoScene::CityNight, 24)) > 40.0, "the reopened file's picture");
}

/// A look that began while media was made offline does not take its file. When an undo brings the
/// media back before the look is applied, the file must keep the stamp it was last seen with: seen
/// for the first time by the next look, a change made while the media was offline is never read.
#[test]
fn a_look_begun_while_media_was_offline_keeps_its_files_stamp_for_the_media_an_undo_brings_back() {
    let root = tmp_dir("watch-offline-at-look");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    refresh(&mut s);
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    assert!(s.media_scan.is_some(), "the premise: a look of the file still online began");
    assert!(s.undo().is_some(), "Make Offline is taken back before the look is applied");
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "the look did not take the file of media made offline");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the next look reads the file changed while its media was offline");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// A look finds a changed file, and the media on it is made offline before the look is applied:
/// nothing reads the change then, so it must stay owed, and the first look after an undo brings
/// the media back reads the file. Taken as seen, the change would never be read.
#[test]
fn a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_the_media_comes_back() {
    let a = tmp_dir("watch-offline-before-apply").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    refresh(&mut s);
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "media made offline is not read");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the change the look found is read once the media is back");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// Media still online on a file that media made offline also uses reads a change of the file
/// once, like media on a file of its own: the change is read, so the looks after it find nothing
/// to read again.
#[test]
fn a_file_shared_with_media_made_offline_is_read_once_for_the_media_still_online() {
    let a = tmp_dir("watch-offline-shared").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let imported = s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    let other = ItemId(imported["items"][0].as_u64().unwrap());
    assert!(other != items[0], "the premise: another item on the same file");
    refresh(&mut s);
    s.execute("media.makeOffline", json!({"items": [items[0].0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": [other.0]}), "the media still online reads the change");
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "once, not on every look");
}

/// A caller that kept the project as it was while the media was online (a job that queues and
/// opens its sources only later) comes round after Make Offline. It reads the *current*
/// generation, so only the record the transition itself wrote can keep its view of the old file
/// out of the shared cache and off the item's word on itself — the word the proxy builder and the
/// export report read, and which would otherwise let a made-offline clip's proxy be transcoded
/// from the slate.
#[test]
fn an_export_that_kept_an_online_snapshot_leaves_made_offline_media_saying_offline() {
    use filmcraft_render::offline::OfflineReason;
    let root = tmp_dir("pool-stale-online");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let online = s.project.clone();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
    let stale = open(&s, &online);
    assert_eq!(
        s.media.offline_status(item).map(|st| st.reason),
        Some(OfflineReason::MadeOffline),
        "Make Offline's own record outlives the stale open, before any view has asked"
    );
    let slate = open(&s, &s.project);
    assert!(!Arc::ptr_eq(&stale, &slate), "the stale snapshot got its own file, uncached");
    assert!(Arc::ptr_eq(&open(&s, &s.project), &slate), "the live slate is the one cached from then on");
    assert_eq!(s.media.offline_status(item).map(|st| st.reason), Some(OfflineReason::MadeOffline), "and the item still says offline");
}

/// Its mirror: a caller that kept the made-offline snapshot comes round after an undo brought the
/// media back. The stale slate claims neither the item's word on the flag nor the cache the
/// brought-back file was opened into, and the live item keeps the source its file now backs.
#[test]
fn an_export_that_kept_an_offline_snapshot_leaves_brought_back_media_on_its_file() {
    let root = tmp_dir("pool-stale-offline");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    let offline_snap = s.project.clone();
    assert!(s.undo().is_some(), "the media is back online");
    let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
    open(&s, &offline_snap);
    assert!(s.media.offline_status(item).is_none(), "the stale slate records nothing over the brought-back media");
    let opened = open(&s, &s.project);
    open(&s, &offline_snap);
    assert!(Arc::ptr_eq(&open(&s, &s.project), &opened), "the live source outlives the stale slate, cached or not");
}

/// A read that changes an item's record of its file lets go of the item's source, but not of the
/// word the last change of its offline flag wrote: a read moves no flag. Here the watcher reads a
/// file written over by bytes that won't open, for media still online on it, and every item on the
/// file takes that read, also one made offline or brought back by an undo. A caller that kept the
/// project from the other side of the flag's change then comes round, as an export does in
/// `an_export_that_kept_an_online_snapshot_leaves_made_offline_media_saying_offline` and its
/// mirror, and must find the item's word where the change left it.
#[test]
fn a_read_that_changes_a_record_leaves_the_offline_flags_word_on_the_item() {
    use filmcraft_render::offline::OfflineReason;
    for brought_back in [false, true] {
        let a = tmp_dir(if brought_back { "watch-read-brought-back" } else { "watch-read-made-offline" }).join("a.mov");
        make_movie(&a, DemoScene::Aurora, W, H, 12);
        let (mut s, items, _) = session_with(&[&a]);
        let item = items[0];
        s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
        refresh(&mut s);
        let online = s.project.clone();
        s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
        let offline = s.project.clone();
        if brought_back {
            assert!(s.undo().is_some(), "Make Offline is taken back");
        }
        let record = |s: &Session| s.project.item(item).unwrap().as_media().unwrap().last_read.clone();
        let before = record(&s);
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&a, b"not a movie, and not the file the items read").unwrap();
        refresh(&mut s);
        assert_ne!(record(&s), before, "the premise: the item takes the watcher's read of its file");
        let open = |s: &Session, p: &Project| s.media.source_for(p, item, &*s.services).unwrap();
        if brought_back {
            open(&s, &offline);
            assert!(s.media.offline_status(item).is_none(), "the stale slate records nothing over the brought-back media");
        } else {
            open(&s, &online);
            assert_eq!(s.media.offline_status(item).map(|st| st.reason), Some(OfflineReason::MadeOffline), "the made-offline item still says so");
        }
    }
}

/// The media's own file, and its path, record nothing: an item as a project saved before the
/// records existed brings it. What the file keeps while only made-offline media uses it is all
/// a later look can tell a change from: nothing on the file compares with the file any more.
/// `a_file_replaced_while_made_offline_is_read_again_when_the_media_comes_back` runs the same
/// sequence for media that record their file, where the comparison covers for the stamp too.
#[test]
fn a_file_replaced_while_made_offline_is_read_again_when_an_item_with_no_record_comes_back() {
    let root = tmp_dir("watch-offline-return-no-record");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    s.media_stamps.clear();
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the premise: the file is remembered by its stamp");
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    rerender(&a, DemoScene::CityNight, 24);
    assert_eq!(refresh(&mut s), json!({"refreshed": []}), "the watcher does not read the file of made-offline media");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(
        refresh(&mut s),
        json!({"refreshed": [item.0]}),
        "the first look after the media comes back finds the change not yet seen: the file kept its last stamp while it was offline"
    );
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// The same as `a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_the_media_comes_back`,
/// for an item that records nothing of its file and nothing is read at its path: the look that
/// finds the change while the media is still online, and is applied only after it went offline,
/// must keep the stamp it saw unspent. The records can tell the change from for no later look.
#[test]
fn a_change_found_by_a_look_applied_after_its_media_went_offline_is_read_when_an_item_with_no_record_comes_back() {
    let a = tmp_dir("watch-offline-before-apply-no-record").join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let item = items[0];
    let length = s.project.item(item).unwrap().duration();
    Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().last_read = None;
    s.media_stamps.clear();
    refresh(&mut s);
    rerender(&a, DemoScene::CityNight, 24);
    s.start_media_scan();
    s.execute("media.makeOffline", json!({"items": [item.0]})).unwrap();
    assert_eq!(finish_look(&mut s), json!({"refreshed": []}), "media made offline is not read");
    assert!(s.undo().is_some(), "Make Offline is taken back");
    assert_eq!(refresh(&mut s), json!({"refreshed": [item.0]}), "the change the look found is read once the media is back: the look left its stamp unspent");
    assert!(s.project.item(item).unwrap().duration() > length, "the clip takes the new file's length");
}

/// A white square on black, `x` pixels from the left of a 320 x 180 picture.
fn square_at(path: &std::path::Path, x: u32) {
    let square = |px: u32, py: u32| (x..x + 50).contains(&px) && (65..115).contains(&py);
    image::RgbaImage::from_fn(320, 180, |px, py| image::Rgba(if square(px, py) { [255; 4] } else { [0, 0, 0, 255] })).save(path).unwrap();
}

/// How many of `frame`'s pixels show the square.
fn lit(frame: &[u8]) -> usize {
    frame.as_chunks::<4>().0.iter().filter(|p| p[0] > 200).count()
}

/// A portrait sequence that Auto Reframes its one clip: the picture at `paths`, or with two the nest of them, the
/// second above the first. Returns the session and the nest.
fn portrait(paths: &[&std::path::Path]) -> (Session, Option<ItemId>) {
    let (mut s, items, _) = session_with(paths);
    let mut p = (*s.project).clone();
    let rate = s.sequence_rate();
    let range = TimeRange::new(Tick::ZERO, rate.tick_of(10));
    let nest = (items.len() > 1).then(|| {
        let inner = p.new_sequence("Inner", SequenceSettings { width: 320, height: 180, frame_rate: rate, ..Default::default() }, 2, 1, None);
        for (track, item) in items.iter().enumerate() {
            let mut v = p.make_track_item(*item, TrackKind::Video, Tick::ZERO, range, rate).unwrap();
            for e in &mut v.effects {
                filmcraft_project::resolve_auto_points(e, (320, 180), (320, 180));
            }
            p.sequence_mut(inner).unwrap().video_tracks[track].items.push(v);
        }
        inner
    });
    let seq = p.new_sequence("Portrait", SequenceSettings { width: 180, height: 320, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let mut v = p.make_track_item(nest.unwrap_or(items[0]), TrackKind::Video, Tick::ZERO, range, rate).unwrap();
    for e in &mut v.effects {
        filmcraft_project::resolve_auto_points(e, (180, 320), (320, 180));
    }
    let clip = v.id.0;
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("effects.apply", json!({"clips": [clip], "effect": "auto_reframe"})).unwrap();
    (s, nest)
}

/// What frame `frame` looks like in a session that saw no other picture than the one at `path`. Ask for it after the
/// picture under test: a position that a session keeps must not be there for that one to find.
fn framed_alone(path: &std::path::Path, frame: i64) -> Vec<u8> {
    frame_rgba(&mut portrait(&[path]).0, frame, 1.0).2
}

/// Auto Reframe keeps where it found the subject. A file rendered again may show it elsewhere.
#[test]
fn auto_reframe_looks_again_when_the_file_changes() {
    let root = tmp_dir("watch-reframe");
    let (a, fresh) = (root.join("a.png"), root.join("fresh.png"));
    square_at(&a, 10);
    square_at(&fresh, 260);
    let (mut s, _) = portrait(&[&a]);
    refresh(&mut s);
    assert!(lit(&frame_rgba(&mut s, 3, 1.0).2) > 1000, "premise: the square is in the frame");
    std::thread::sleep(std::time::Duration::from_millis(30));
    square_at(&a, 260);
    assert_eq!(refresh(&mut s)["refreshed"].as_array().unwrap().len(), 1);
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(lit(&after) > 1000, "the square of the new picture is in the frame: {} lit pixels", lit(&after));
    assert!(psnr(&after, &framed_alone(&fresh, 3)) > 40.0, "framed as the new picture alone would be");
}

/// Item ids and clip ranges are the same in a copy of a project with other footage.
#[test]
fn auto_reframe_frames_another_project_by_its_own_picture() {
    let root = tmp_dir("watch-reframe-projects");
    let (a, b) = (root.join("a.png"), root.join("b.png"));
    square_at(&a, 10);
    square_at(&b, 260);
    let (first, second) = (root.join("first.fcproj"), root.join("second.fcproj"));
    let (mut other, _) = portrait(&[&b]);
    other.execute("file.saveAs", json!({"path": second.to_string_lossy()})).unwrap();
    let (mut s, _) = portrait(&[&a]);
    s.execute("file.saveAs", json!({"path": first.to_string_lossy()})).unwrap();
    assert!(lit(&frame_rgba(&mut s, 3, 1.0).2) > 1000, "premise: the first project is framed");
    s.execute("file.open", json!({"path": second.to_string_lossy()})).unwrap();
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(lit(&after) > 1000, "framed by its own picture: {} lit pixels", lit(&after));
    assert!(psnr(&after, &frame_rgba(&mut other, 3, 1.0).2) > 40.0, "as that project alone frames it");
}

/// Write a movie that shows the square of [`square_at`] and put it in `path`'s place, as a render app does: whoever
/// has the old file open goes on reading the old one.
fn square_movie(path: &std::path::Path, x: u32) {
    let still = path.with_extension("png");
    square_at(&still, x);
    let (s, _, seq) = session_with(&[&still]);
    let settings = filmcraft_export::ExportSettings {
        format: filmcraft_export::Format::ProRes,
        path: path.with_extension("new.mov").to_string_lossy().into_owned(),
        include_audio: false,
        ..Default::default()
    };
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone());
    std::thread::sleep(std::time::Duration::from_millis(30));
    filmcraft_export::export(&s.project, seq, &settings, &provider, &Default::default()).unwrap();
    std::fs::rename(path.with_extension("new.mov"), path).unwrap();
}

/// An export or preview render reads its own copy of each file, and goes on with it when the file changes.
#[test]
fn auto_reframe_of_a_job_on_the_old_file_does_not_frame_the_new_one() {
    let root = tmp_dir("watch-reframe-job");
    let (a, fresh) = (root.join("a.mov"), root.join("fresh.mov"));
    square_movie(&a, 10);
    square_movie(&fresh, 260);
    let old = frame_rgba(&mut portrait(&[&a]).0, 7, 1.0).2;
    let (mut s, _) = portrait(&[&a]);
    refresh(&mut s);
    let (project, seq) = (s.project.clone(), s.state.active_sequence.unwrap());
    let job = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources();
    let job_frame = |frame: i64| {
        let t = project.sequence(seq).unwrap().settings.frame_rate.tick_of(frame);
        filmcraft_render::render_sequence_rgba8(&project, seq, t, Default::default(), &job).2
    };
    assert!(lit(&job_frame(1)) > 1000, "premise: the job reads the old picture");
    square_movie(&a, 260);
    assert_eq!(refresh(&mut s)["refreshed"].as_array().unwrap().len(), 1);
    assert!(psnr(&job_frame(7), &old) > 40.0, "premise: the job goes on with the old picture");
    let after = frame_rgba(&mut s, 7, 1.0).2;
    assert!(lit(&after) > 1000, "framed by the new picture: {} lit pixels", lit(&after));
    assert!(psnr(&after, &framed_alone(&fresh, 7)) > 40.0, "as the new file alone is framed");
}

/// An export opens each file anew, also one replaced on disk that no look has seen yet: it frames what it reads.
#[test]
fn auto_reframe_of_a_job_frames_a_file_replaced_before_any_refresh() {
    let root = tmp_dir("watch-reframe-unseen");
    let (a, fresh) = (root.join("a.mov"), root.join("fresh.mov"));
    square_movie(&a, 10);
    square_movie(&fresh, 260);
    let (mut s, _) = portrait(&[&a]);
    refresh(&mut s);
    assert!(lit(&frame_rgba(&mut s, 3, 1.0).2) > 1000, "premise: the old picture is framed");
    square_movie(&a, 260);
    let (project, seq) = (s.project.clone(), s.state.active_sequence.unwrap());
    let job = s.media.full_res_provider(project.clone(), s.services.clone()).own_sources();
    let t = project.sequence(seq).unwrap().settings.frame_rate.tick_of(3);
    let frame = filmcraft_render::render_sequence_rgba8(&project, seq, t, Default::default(), &job).2;
    assert!(lit(&frame) > 1000, "framed by the new picture: {} lit pixels", lit(&frame));
    assert!(psnr(&frame, &framed_alone(&fresh, 3)) > 40.0, "as the new file alone is framed");
}

#[test]
fn auto_reframe_of_a_nest_looks_again_after_an_edit_inside_it() {
    let root = tmp_dir("watch-reframe-nest");
    let (a, b) = (root.join("a.png"), root.join("b.png"));
    square_at(&a, 10);
    square_at(&b, 260);
    let switch_off_the_upper = |s: &mut Session, nest: ItemId| {
        let mut p = (*s.project).clone();
        p.sequence_mut(nest).unwrap().video_tracks[1].items[0].enabled = false;
        s.project = Arc::new(p);
    };
    let (mut s, nest) = portrait(&[&a, &b]);
    assert!(lit(&frame_rgba(&mut s, 3, 1.0).2) > 1000, "premise: the upper square is framed");
    switch_off_the_upper(&mut s, nest.unwrap());
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(lit(&after) > 1000, "framed by what the nest shows now: {} lit pixels", lit(&after));
    let (mut fresh, nest) = portrait(&[&a, &b]);
    switch_off_the_upper(&mut fresh, nest.unwrap());
    assert!(psnr(&after, &frame_rgba(&mut fresh, 3, 1.0).2) > 40.0, "as a session that never saw the upper one frames it");
}

/// A portrait sequence that Auto Reframes a graphic of the landscape size: a square shape centred `x` pixels from the
/// left. Returns the session and the graphic clip.
fn portrait_graphic(x: u32) -> (Session, u64) {
    let still = tmp_dir("watch-reframe-graphic").join("still.png");
    square_at(&still, 10);
    let (mut s, _, landscape) = session_with(&[&still]);
    let made = s.execute("graphics.newRectangle", json!({"position": [x, 90], "size": [50, 50]})).unwrap();
    let clip = made["clip"].as_u64().unwrap();
    let mut p = (*s.project).clone();
    let rate = s.sequence_rate();
    let mut v = p.sequence(landscape).unwrap().video_tracks.iter().flat_map(|t| &t.items).find(|i| i.id.0 == clip).unwrap().clone();
    v.start = Tick::ZERO;
    for e in &mut v.effects {
        filmcraft_project::resolve_auto_points(e, (180, 320), (320, 180));
    }
    let seq = p.new_sequence("Portrait", SequenceSettings { width: 180, height: 320, frame_rate: rate, ..Default::default() }, 1, 1, None);
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    s.execute("effects.apply", json!({"clips": [clip], "effect": "auto_reframe"})).unwrap();
    (s, clip)
}

/// A graphic's picture is its layers, which are kept on the clip.
#[test]
fn auto_reframe_of_a_graphic_looks_again_after_a_shape_moves() {
    let (mut s, clip) = portrait_graphic(35);
    assert!(lit(&frame_rgba(&mut s, 3, 1.0).2) > 1000, "premise: the shape is framed");
    s.execute("graphics.set", json!({"clip": clip, "layer": 0, "props": {"position": [285, 90]}})).unwrap();
    let after = frame_rgba(&mut s, 3, 1.0).2;
    assert!(lit(&after) > 1000, "the shape is framed where it is now: {} lit pixels", lit(&after));
    assert!(psnr(&after, &frame_rgba(&mut portrait_graphic(285).0, 3, 1.0).2) > 40.0, "as a graphic made there is framed");
}
