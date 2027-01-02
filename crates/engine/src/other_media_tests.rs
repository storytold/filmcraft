//! A project copied beside other media of the same names says that it uses other files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use filmcraft_media::DemoScene;
use filmcraft_project::{FileStamp, ItemId, MediaRef, Project};
use serde_json::{Value, json};

use crate::media_test_util::{make_movie, session_with};
use crate::{FsServices, Services, Session};

/// `film/cut.fcproj` with its two clips in `film/media`, and a copy of the project in `copy`.
struct Copied {
    root: tempfile::TempDir,
    items: Vec<ItemId>,
}

impl Copied {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let film = root.path().join("film");
        std::fs::create_dir_all(film.join("media")).unwrap();
        std::fs::create_dir_all(root.path().join("copy").join("media")).unwrap();
        let clips = ["a.mov", "b.mov"].map(|n| film.join("media").join(n));
        make_movie(&clips[0], DemoScene::OceanSunset, 64, 36, 8);
        make_movie(&clips[1], DemoScene::CityNight, 64, 36, 8);
        let (mut s, items, _) = session_with(&[clips[0].as_path(), clips[1].as_path()]);
        s.execute("file.saveAs", json!({"path": film.join("cut.fcproj")})).unwrap();
        std::fs::copy(film.join("cut.fcproj"), root.path().join("copy").join("cut.fcproj")).unwrap();
        Self { root, items }
    }

    fn at(&self, path: &str) -> PathBuf {
        path.split('/').fold(self.root.path().to_path_buf(), |p, n| p.join(n))
    }

    /// Another film's clips under the same names beside the copy.
    fn other_clips(&self) {
        make_movie(&self.at("copy/media/a.mov"), DemoScene::Forest, 32, 18, 5);
        make_movie(&self.at("copy/media/b.mov"), DemoScene::Forest, 32, 18, 5);
    }

    fn edit(&self, edit: impl Fn(&mut Value)) {
        let path = self.at("copy/cut.fcproj");
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut doc);
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    }
}

fn open(s: &mut Session, path: &Path) {
    s.execute("file.open", json!({"path": path})).unwrap();
}

/// Opens `path` in a new session, and says whether that started a check (held until then, so that
/// it can't be over already).
fn opened(path: &Path) -> (Session, bool) {
    let (mut s, gate, _) = Slow::session();
    let held = gate.lock().unwrap();
    open(&mut s, path);
    let checking = s.other_media.checking();
    drop(held);
    (s, checking)
}

/// The names of the other files, once the check is done.
fn others(s: &mut Session) -> Vec<String> {
    while s.other_media.checking() {
        crate::other_media::poll(s);
        std::thread::yield_now();
    }
    s.other_media.files.iter().map(|f| crate::other_media::file_name(f).to_string()).collect()
}

fn told(s: &Session) -> bool {
    s.log.entries.iter().any(|e| e.level == crate::panels::Level::Warning && e.message.contains("not the ones it was saved with"))
}

fn media_path(p: &Project, id: ItemId) -> PathBuf {
    let MediaRef::File { path } = &p.item(id).unwrap().as_media().unwrap().media else { panic!("not a file") };
    path.into()
}

#[test]
fn other_files_of_the_same_names_are_told_and_can_be_linked() {
    let c = Copied::new();
    c.other_clips();
    let mut s = Session::default();
    open(&mut s, &c.at("copy/cut.fcproj"));
    assert_eq!(others(&mut s), ["a.mov", "b.mov"]);
    assert!(told(&s));
    // only told: the files stay, and the project is not changed
    assert_eq!(media_path(&s.project, c.items[0]), c.at("copy/media/a.mov"));
    assert!(!s.is_dirty());
    // the way the card names; a file no item uses any more is not listed, and is again on undo
    let id = c.items[0].0;
    s.execute("media.makeOffline", json!({"items": [id]})).unwrap();
    assert_eq!(others(&mut s), ["b.mov"]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(others(&mut s), ["a.mov", "b.mov"]);
    s.execute("edit.redo", json!({})).unwrap();
    let listed = s.execute("media.linkMedia", json!({})).unwrap();
    assert!(listed["missing"].as_array().unwrap().iter().any(|m| m["item"] == id), "{listed}");
    s.execute("media.relink", json!({"item": id, "path": c.at("film/media/a.mov")})).unwrap();
    assert_eq!(media_path(&s.project, c.items[0]), c.at("film/media/a.mov"));
    assert_eq!(others(&mut s), ["b.mov"]);
}

/// The size alone doesn't tell them apart.
#[test]
fn another_file_of_the_same_size_is_told() {
    let c = Copied::new();
    std::fs::copy(c.at("film/media/b.mov"), c.at("copy/media/b.mov")).unwrap();
    let mut bytes = std::fs::read(c.at("film/media/a.mov")).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(c.at("copy/media/a.mov"), bytes).unwrap();
    // written in the same moment as the original on a coarse clock, it would pass as its copy
    let file = std::fs::File::options().write(true).open(c.at("copy/media/a.mov")).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
    drop(file);
    let mut s = Session::default();
    open(&mut s, &c.at("copy/cut.fcproj"));
    assert_eq!(others(&mut s), ["a.mov"]);
}

/// In its usual place, moved whole, and beside copies of its media (with their time or a new one).
#[test]
fn a_project_with_its_own_media_says_nothing() {
    let c = Copied::new();
    assert!(!opened(&c.at("film/cut.fcproj")).1, "nothing to compare in the usual place");
    for retimed in [false, true] {
        for name in ["a.mov", "b.mov"] {
            let copy = c.at("copy/media").join(name);
            std::fs::copy(c.at("film/media").join(name), &copy).unwrap();
            if retimed {
                let file = std::fs::File::options().write(true).open(&copy).unwrap();
                file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
            }
        }
        let (mut s, checked) = opened(&c.at("copy/cut.fcproj"));
        assert!(checked);
        assert!(others(&mut s).is_empty());
    }
    std::fs::rename(c.at("film"), c.at("moved")).unwrap();
    let mut s = Session::default();
    open(&mut s, &c.at("moved/cut.fcproj"));
    assert!(others(&mut s).is_empty());
}

/// Without files beside it the copy uses the saved place, and a project without identities (from
/// an older build) can't be compared.
#[test]
fn nothing_is_compared_without_a_file_beside_or_an_identity() {
    let c = Copied::new();
    assert!(!opened(&c.at("copy/cut.fcproj")).1);
    c.other_clips();
    c.edit(|doc| {
        for item in doc["project"]["items"].as_object_mut().unwrap().values_mut() {
            if let Some(m) = item.pointer_mut("/kind/Media").and_then(Value::as_object_mut) {
                m.remove("identity");
                m.remove("last_read");
            }
        }
    });
    assert!(!opened(&c.at("copy/cut.fcproj")).1);
}

/// A path the document may not name, with a saved place, is not among the files to compare.
#[test]
fn a_refused_path_is_not_compared() {
    let c = Copied::new();
    let copy = c.at("copy/cut.fcproj");
    let mut p = filmcraft_format::decode(&std::fs::read(&copy).unwrap()).unwrap().project;
    let beside = |p: &Project| crate::other_media::beside(p, copy.to_str()).into_keys().collect::<Vec<_>>();
    assert_eq!(beside(&p), c.items);
    p.item_mut(c.items[0]).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: r"\\192.0.2.1\share\a.mov".into() };
    assert_eq!(beside(&p), c.items[1..]);
}

/// The files on this computer, where the check waits for as long as the test holds the gate, as it
/// would for a slow drive.
struct Slow {
    gate: Arc<Mutex<()>>,
    looks: Arc<AtomicUsize>,
}

impl Slow {
    fn wait(&self) {
        if std::thread::current().name() == Some("other-media") {
            drop(self.gate.lock().unwrap());
        }
    }
}

impl Services for Slow {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.wait();
        FsServices.file_size(path)
    }
    fn file_stamp(&self, path: &str) -> std::io::Result<Option<FileStamp>> {
        self.wait();
        if std::thread::current().name() == Some("other-media") {
            self.looks.fetch_add(1, Ordering::Relaxed);
        }
        FsServices.file_stamp(path)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        self.wait();
        FsServices.read_range(path, offset, len)
    }
}

impl Slow {
    fn session() -> (Session, Arc<Mutex<()>>, Arc<AtomicUsize>) {
        let (gate, looks) = (Arc::default(), Arc::default());
        (Session::new(Arc::new(Slow { gate: Arc::clone(&gate), looks: Arc::clone(&looks) })), gate, looks)
    }
}

/// Opening doesn't wait for the check, and what it finds is not told in another project.
#[test]
fn opening_does_not_wait_and_another_project_is_told_nothing() {
    let c = Copied::new();
    c.other_clips();
    let (mut s, gate, looks) = Slow::session();
    let held = gate.lock().unwrap();
    open(&mut s, &c.at("copy/cut.fcproj"));
    assert!(s.other_media.checking());
    assert_eq!(looks.load(Ordering::Relaxed), 0);
    drop(held);
    assert_eq!(others(&mut s).len(), 2);
    open(&mut s, &c.at("film/cut.fcproj"));
    assert!(s.other_media.files.is_empty());

    // nor does the check of the other project go on
    let held = gate.lock().unwrap();
    open(&mut s, &c.at("copy/cut.fcproj"));
    open(&mut s, &c.at("film/cut.fcproj"));
    assert!(!s.other_media.checking());
    drop(held);

    // also a check that is done by the time the next command opens another project
    let (mut s, gate, _) = Slow::session();
    let held = gate.lock().unwrap();
    open(&mut s, &c.at("copy/cut.fcproj"));
    drop(held);
    while !s.other_media.done() {
        std::thread::yield_now();
    }
    open(&mut s, &c.at("film/cut.fcproj"));
    assert!(!told(&s) && others(&mut s).is_empty());
}

/// An item linked while the check ran doesn't use the file it found any more.
#[test]
fn a_file_no_item_uses_any_more_is_not_told() {
    let c = Copied::new();
    c.other_clips();
    let (mut s, gate, _) = Slow::session();
    let held = gate.lock().unwrap();
    open(&mut s, &c.at("copy/cut.fcproj"));
    s.execute("media.relink", json!({"item": c.items[0].0, "path": c.at("film/media/a.mov"), "force": true, "relinkOthers": false})).unwrap();
    drop(held);
    assert_eq!(others(&mut s), ["b.mov"]);
}

/// Two items on one file: it is read once, and told where it is not the one of either.
#[test]
fn a_file_two_items_use_is_looked_at_once() {
    let c = Copied::new();
    c.edit(|doc| {
        for id in &c.items {
            doc["project"]["items"][id.0.to_string()]["kind"]["Media"]["media"] = json!({"File": {"path": "media/a.mov"}});
        }
    });
    std::fs::copy(c.at("film/media/a.mov"), c.at("copy/media/a.mov")).unwrap();
    let (mut s, _, looks) = Slow::session();
    open(&mut s, &c.at("copy/cut.fcproj"));
    assert_eq!(others(&mut s), ["a.mov"]);
    assert_eq!(looks.load(Ordering::Relaxed), 1);
}
