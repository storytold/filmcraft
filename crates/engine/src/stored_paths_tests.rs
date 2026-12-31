//! Media paths stored in a project or an interchange file are opened only when they name a file
//! on this computer or on the document's own share (`doc_path`): the open-time scan, rendering
//! and the growing-files look never reach another computer, while a path beside the document and
//! a file the user links in this session still open.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_media::DemoScene;
use filmcraft_project::{ItemId, MediaRef};
use filmcraft_render::offline::OfflineReason;
use serde_json::json;

use crate::media_test_util::{make_movie, session_with, tmp_dir};
use crate::{FsServices, Services, Session};

const W: u32 = 160;
const H: u32 = 90;

/// The file system, remembering every path it is asked about.
#[derive(Default)]
struct Recording(Arc<Mutex<Vec<String>>>);

impl Recording {
    fn note(&self, path: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_string());
    }
}

impl Services for Recording {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.note(path);
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.note(path);
        FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.note(path);
        FsServices.file_size(path)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        self.note(path);
        FsServices.read_range(path, offset, len)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        self.note(path);
        FsServices.reader(path)
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        self.note(dir);
        FsServices.list_dir(dir)
    }
}

/// A session reading files through [`Recording`], and the paths it was asked about.
fn recording_session() -> (Session, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::<Mutex<Vec<String>>>::default();
    let s = Session { services: Arc::new(Recording(seen.clone())), ..Session::default() };
    (s, seen)
}

/// Paths that name another computer, or `//<local path>` (on Unix the system reads it as the
/// local file; the resolver reads it as a share and refuses it).
fn foreign(paths: &[String]) -> Vec<&String> {
    paths.iter().filter(|p| p.contains("192.0.2.1") || p.starts_with("//") || p.starts_with(r"\\") || p.starts_with("file:")).collect()
}

/// `//<path>` for an absolute Unix path (None elsewhere).
fn slashed(path: &Path) -> Option<String> {
    cfg!(unix).then(|| format!("/{}", path.display()))
}

#[test]
fn stored_media_paths_open_only_on_this_computer_or_beside_the_project() {
    let root = tmp_dir("stored-paths");
    let media = root.join("Media");
    let project = root.join("Project");
    std::fs::create_dir_all(&media).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let a = media.join("a.mov");
    let beside = project.join("b.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&beside, DemoScene::CityNight, W, H, 12);

    let mut stored = vec![r"\\192.0.2.1\share\a.mov".to_string(), "file://192.0.2.1/s/a.mov".to_string()];
    stored.extend(slashed(&a));
    let refused = stored.len();
    stored.push("b.mov".to_string());
    let files: Vec<&Path> = (0..refused).map(|_| a.as_path()).chain([beside.as_path()]).collect();
    let (mut s, items, _) = session_with(&files);
    let p = Arc::make_mut(&mut s.project);
    for (id, path) in items.iter().zip(&stored) {
        p.item_mut(*id).unwrap().as_media_mut().unwrap().media = MediaRef::File { path: path.clone() };
    }
    let doc = project.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": doc})).unwrap();

    let (mut t, seen) = recording_session();
    let r = t.execute("file.open", json!({"path": doc})).unwrap();
    assert_eq!(r["missingMedia"], json!(refused), "{r}");
    for &id in &items {
        assert!(t.media.full_res_source(&t.project, id, &*t.services).is_some());
    }
    t.execute("media.refreshChanged", json!({})).unwrap();

    let asked = seen.lock().unwrap().clone();
    assert!(foreign(&asked).is_empty(), "stored paths on other computers were opened: {:?}", foreign(&asked));
    for (id, path) in items.iter().zip(&stored).take(refused) {
        let st = t.media.offline_status(*id).unwrap_or_else(|| panic!("{path} must render offline"));
        assert_eq!(st.reason, OfflineReason::Missing);
        assert!(st.error.contains("is not opened"), "{st:?}");
        assert!(!t.media_stamps.contains_key(path), "{path} was stamped");
    }
    let rel = items[refused];
    assert_eq!(t.media.offline_status(rel), None, "a path beside the project opens");
    // a stored path opens as the file it resolves to, and the watch stamps that file
    assert!(t.media_stamps.contains_key(beside.to_string_lossy().as_ref()));

    // linking a file in this session opens it, even at the path the project stored
    if let Some(path) = slashed(&a) {
        let id = items[refused - 1];
        t.execute("media.relink", json!({"item": id.0, "path": path, "force": true})).unwrap();
        t.media.remove(id);
        assert!(t.media.full_res_source(&t.project, id, &*t.services).is_some());
        assert_eq!(t.media.offline_status(id), None, "a file linked in this session opens");
    }
}

/// A one-clip FCP7 XML sequence using the file at `pathurl`.
fn xml(pathurl: &str) -> String {
    let rate = "<rate><timebase>24</timebase><ntsc>FALSE</ntsc></rate>";
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE xmeml>
<xmeml version="4">
  <sequence id="sequence-1">
    <name>Cut</name>
    <duration>12</duration>
    {rate}
    <media>
      <video>
        <format><samplecharacteristics>{rate}<width>{W}</width><height>{H}</height></samplecharacteristics></format>
        <track>
          <clipitem id="clipitem-1">
            <name>shot</name>
            {rate}
            <start>0</start><end>12</end><in>0</in><out>12</out>
            <file id="file-1">
              <name>shot.mov</name>
              <pathurl>{pathurl}</pathurl>
              {rate}
              <duration>12</duration>
            </file>
          </clipitem>
        </track>
      </video>
    </media>
  </sequence>
</xmeml>
"#
    )
}

/// The virtual host can offer already picked files, without granting a folder search.
struct Picked {
    files: Vec<(String, String)>,
    defer: std::sync::atomic::AtomicBool,
}

impl Services for Picked {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if self.files.iter().any(|(_, p)| p == path) && self.defer.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Err(filmcraft_media::pending::would_block());
        }
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        FsServices.file_size(path)
    }
    fn picked_media(&self) -> Vec<(String, String)> {
        self.files.clone()
    }
}

#[test]
fn interchange_matches_picked_media_by_decoded_name_then_unique_stem() {
    let root = tmp_dir("picked-media");
    let doc = root.join("cut.xml");
    let shot = root.join("Clip A.mov");
    let other = root.join("Clip A.mp4");
    make_movie(&shot, DemoScene::Aurora, W, H, 12);
    make_movie(&other, DemoScene::Aurora, W, H, 12);
    let shot = shot.to_string_lossy().into_owned();
    let other = other.to_string_lossy().into_owned();
    for (name, picks, expected) in [
        ("Clip%20A.mov", vec![other.clone(), shot.clone()], Some(&shot)),
        ("Clip%20A.mxf", vec![shot.clone()], Some(&shot)),
        ("Clip%20A.mxf", vec![shot.clone(), root.join("Clip A.wav").to_string_lossy().into_owned()], Some(&shot)),
        #[cfg(not(windows))]
        ("weird%5CClip%20A.mov", vec![shot.clone()], None),
        ("Clip%20A.mxf", vec![other.clone(), shot.clone()], None),
        ("Clip%20B.mov", vec![shot.clone()], None),
        ("Clip%20A.wav", vec![shot.clone()], None),
        ("Clip%20A.mov", vec![], None),
        ("Clip%20A.mov", vec![shot.clone(), root.join("second/Clip A.mov").to_string_lossy().into_owned()], None),
    ] {
        std::fs::write(&doc, xml(&format!("file:///other-machine/card/{name}"))).unwrap();
        let files = picks.into_iter().map(|p| (Path::new(&p).file_name().unwrap().to_string_lossy().into_owned(), p)).collect();
        let mut s = Session::new(Arc::new(Picked { files, defer: false.into() }));
        let r = s.execute("file.import", json!({"paths": [doc]})).unwrap();
        let report = &r["documents"][0];
        assert_eq!(report["linkedMedia"], usize::from(expected.is_some()), "{name}: {r}");
        assert_eq!(report["offlineMedia"].as_array().unwrap().len(), usize::from(expected.is_none()));
        if expected.is_none() {
            assert!(report["offlineMedia"][0].as_str().unwrap().ends_with(&name.replace("%20", " ").replace("%5C", "/")));
        }
        if let Some(path) = expected {
            let clip = s.project.items.values().find_map(|i| i.as_media()).unwrap();
            assert!(matches!(&clip.media, MediaRef::File { path: p } if p == path));
            assert!(!clip.offline);
        }
    }
}

/// The virtual table numbers collisions, but the timeline names the original files.
#[test]
fn picked_media_keeps_original_names_when_the_browser_numbers_a_collision() {
    let root = tmp_dir("numbered-picks");
    let doc = root.join("cut.xml");
    let mut files = Vec::new();
    for name in ["shot.mov", "shot (2).mov"] {
        let path = root.join(name);
        make_movie(&path, DemoScene::Aurora, W, H, 12);
        files.push(("shot.mov".into(), path.to_string_lossy().into_owned()));
    }
    let mut s = Session::new(Arc::new(Picked { files, defer: false.into() }));
    for name in ["shot.mov", "shot (2).mov"] {
        std::fs::write(&doc, xml(&format!("file:///card/{name}"))).unwrap();
        let r = s.execute("file.import", json!({"paths": [doc]})).unwrap();
        assert_eq!(r["documents"][0]["linkedMedia"], 0, "{r}");
    }
}

/// A cache miss must leave the project untouched so the browser can safely retry the import.
#[test]
fn picked_media_pending_read_retries_without_a_second_timeline() {
    let root = tmp_dir("pending-pick");
    let doc = root.join("cut.xml");
    std::fs::write(&doc, xml("file:///card/shot.mov")).unwrap();
    let shot = root.join("shot.mov");
    make_movie(&shot, DemoScene::Aurora, W, H, 12);
    // The reader sees the resolved path even when the temporary folder is a symlink.
    let files = vec![("shot.mov".into(), crate::doc_path::spelled_out(&shot.to_string_lossy()))];
    let mut s = Session::new(Arc::new(Picked { files, defer: true.into() }));
    let before = s.project.clone();
    let _ = filmcraft_media::pending::take();
    let first = s.execute("file.import", json!({"paths": [doc]}));
    assert!(filmcraft_media::pending::take());
    assert!(first.is_err(), "a pending import has to signal a retry: {first:?}");
    assert!(Arc::ptr_eq(&before, &s.project));
    let retry = s.execute("file.import", json!({"paths": [doc]})).unwrap();
    assert_eq!(retry["documents"][0]["linkedMedia"], 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items, before.items);
}

/// A saved virtual path wins over the original names, even when its bytes are cold.
#[test]
fn picked_media_defers_an_exact_path_despite_ambiguous_names() {
    let root = tmp_dir("cold-pick");
    let doc = root.join("cut.xml");
    let mut files = Vec::new();
    for name in ["shot.mov", "shot (2).mov"] {
        let shot = root.join(name);
        make_movie(&shot, DemoScene::Aurora, W, H, 12);
        files.push(("shot.mov".into(), crate::doc_path::spelled_out(&shot.to_string_lossy())));
    }
    for (_, path) in &files {
        std::fs::write(&doc, xml(&filmcraft_interchange::path_to_file_url(path, false))).unwrap();
        let mut s = Session::new(Arc::new(Picked { files: files.clone(), defer: true.into() }));
        let before = s.project.clone();
        let _ = filmcraft_media::pending::take();
        let mut import = crate::interchange::BrowserImport::new(doc.to_string_lossy().into_owned(), s.project.root.id.0);
        assert!(import.attempt(&mut s).is_err());
        assert!(filmcraft_media::pending::take());
        assert!(Arc::ptr_eq(&before, &s.project));
        let result = import.attempt(&mut s).unwrap();
        assert_eq!(result["documents"][0]["linkedMedia"], 1);
        let clip = s.project.items.values().find_map(|i| i.as_media()).unwrap();
        assert!(matches!(&clip.media, MediaRef::File {path: p} if p == path));
    }
}

/// Only one picked file fits in the browser cache. After opening the first, the
/// pending read of the second evicts it. Reopening both on every attempt would loop.
#[test]
fn picked_media_probes_survive_eviction_between_attempts() {
    struct Window {
        files: Vec<(String, String)>,
        current: Mutex<Option<String>>,
    }
    impl Services for Window {
        fn picked_media(&self) -> Vec<(String, String)> {
            self.files.clone()
        }
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if self.files.iter().any(|(_, p)| p == path) {
                let mut current = self.current.lock().unwrap();
                if current.as_deref() != Some(path) {
                    *current = Some(path.to_owned());
                    return Err(filmcraft_media::pending::would_block());
                }
            }
            FsServices.read_file(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
        fn file_size(&self, path: &str) -> std::io::Result<u64> {
            FsServices.file_size(path)
        }
    }
    let root = tmp_dir("picked-window");
    let doc = root.join("cut.xml");
    let first = xml("file:///card/shot.mov");
    let clip = first.split_once("<track>").unwrap().1.split_once("</track>").unwrap().0;
    let second =
        clip.replace("shot", "other").replace("item-1", "item-2").replace("file-1", "file-2").replace("<start>0</start><end>12", "<start>12</start><end>24");
    std::fs::write(&doc, first.replacen("<duration>12", "<duration>24", 1).replace("</track>", &format!("{second}</track>"))).unwrap();
    let mut files = Vec::new();
    for name in ["shot.mov", "other.mov"] {
        let shot = root.join(name);
        make_movie(&shot, DemoScene::Aurora, W, H, 12);
        files.push((name.into(), crate::doc_path::spelled_out(&shot.to_string_lossy())));
    }
    let mut s = Session::new(Arc::new(Window { files, current: Mutex::new(None) }));
    let before = s.project.clone();
    let _ = filmcraft_media::pending::take();
    let mut import = crate::interchange::BrowserImport::new(doc.to_string_lossy().into_owned(), s.project.root.id.0);
    for _ in 0..2 {
        assert!(import.attempt(&mut s).is_err());
        assert!(filmcraft_media::pending::take());
        assert!(Arc::ptr_eq(&before, &s.project));
    }
    let imported = import.attempt(&mut s).unwrap();
    assert_eq!(imported["documents"][0]["linkedMedia"], 2, "{imported}");
    assert_eq!(imported["sequences"].as_array().unwrap().len(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.items, before.items);
}

#[test]
fn interchange_media_paths_open_only_on_this_computer_or_beside_the_document() {
    let root = tmp_dir("stored-paths-xml");
    std::fs::create_dir_all(root.join("media")).unwrap();
    let shot = root.join("media").join("shot.mov");
    make_movie(&shot, DemoScene::Aurora, W, H, 12);

    let mut urls = vec!["file://192.0.2.1/s/shot.mov".to_string()];
    urls.extend(slashed(&shot).map(|p| format!("file://{p}")));
    for (k, url) in urls.iter().enumerate() {
        let doc = root.join(format!("refused-{k}.xml"));
        std::fs::write(&doc, xml(url)).unwrap();
        let (mut s, seen) = recording_session();
        let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
        assert_eq!(r["documents"][0]["linkedMedia"], json!(0), "{r}");
        let asked = seen.lock().unwrap().clone();
        assert!(foreign(&asked).is_empty(), "{url} was opened: {:?}", foreign(&asked));
        let ids: Vec<ItemId> = s.project.items.keys().copied().collect();
        for id in ids {
            s.media.full_res_source(&s.project, id, &*s.services);
        }
        let asked = seen.lock().unwrap().clone();
        assert!(foreign(&asked).is_empty(), "{url} was rendered: {:?}", foreign(&asked));
    }

    let doc = root.join("beside.xml");
    std::fs::write(&doc, xml("media/shot.mov")).unwrap();
    let (mut s, _) = recording_session();
    let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
    assert_eq!(r["documents"][0]["linkedMedia"], json!(1), "a path beside the document links: {r}");
}

/// `path` written relative to the working directory, or None when the two share no root (another
/// drive on Windows).
fn from_working_dir(path: &Path) -> Option<std::path::PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let (here, there): (Vec<_>, Vec<_>) = (cwd.components().collect(), path.components().collect());
    let common = here.iter().zip(&there).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut rel: std::path::PathBuf = std::iter::repeat_n("..", here.len() - common).collect();
    rel.extend(&there[common..]);
    Some(rel)
}

// A document given by a relative path (the CLI, MCP) links its relative media. Its media paths
// came out relative to the working directory and were then taken from the document's folder a
// second time (`edit/edit/sub/a.mov`, #4001).
#[test]
fn a_document_given_by_a_relative_path_links_its_relative_media() {
    let root = tmp_dir("stored-paths-relative-doc");
    std::fs::create_dir_all(root.join("edit").join("sub")).unwrap();
    std::fs::create_dir_all(root.join("media")).unwrap();
    make_movie(&root.join("edit").join("sub").join("a.mov"), DemoScene::Aurora, W, H, 12);
    make_movie(&root.join("media").join("b.mov"), DemoScene::CityNight, W, H, 12);
    let edit = root.join("edit");
    // the same document also through a folder and back: its absolute path keeps `sub/..`
    let (Some(doc), Some(via_sub)) = (from_working_dir(&edit.join("cut.xml")), from_working_dir(&edit.join("sub").join("..").join("cut.xml"))) else {
        return;
    };
    for (doc, url) in [(&doc, "sub/a.mov"), (&doc, "../media/b.mov"), (&via_sub, "../media/b.mov")] {
        std::fs::write(doc, xml(url)).unwrap();
        let mut s = Session::default();
        let r = s.execute("file.import", json!({"paths": [doc.to_string_lossy()]})).unwrap();
        assert_eq!(r["documents"][0]["linkedMedia"], json!(1), "{url} from {}: {r}", doc.display());
    }
    let _ = std::fs::remove_dir_all(&root);
}
