//! `.fcproj` save/open through the command interface: schema envelope, legacy upgrade, Save a Copy,
//! Revert.

use super::*;
use serde_json::json;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("fc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn saved_file_is_versioned_and_save_copy_keeps_state() {
    let d = temp_dir("schema");
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["schema_version"], filmcraft_format::SCHEMA_VERSION);
    assert_eq!(v["format"], "filmcraft.project");
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    assert!(s.is_dirty());
    let copy = d.join("copy.fcproj").to_string_lossy().to_string();
    s.execute("file.saveCopy", json!({"path": copy})).unwrap();
    assert!(s.is_dirty(), "Save a Copy leaves the project unsaved");
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
    let mut t = Session::default();
    t.execute("file.open", json!({"path": copy})).unwrap();
    assert_eq!(*t.project, *s.project);
    // Revert discards the edit.
    s.execute("file.revert", json!({})).unwrap();
    assert!(!s.is_dirty());
    assert_ne!(*t.project, *s.project);
    assert!(!Session::default().is_enabled("file.revert"), "nothing to revert to before a save");
    // No temp files left next to the project.
    let stray: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(stray.is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn legacy_project_opens_and_first_save_keeps_a_backup() {
    let d = temp_dir("legacy");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../format/tests/fixtures/v1-edit.fcproj");
    let path = d.join("old.fcproj");
    std::fs::copy(&fixture, &path).unwrap();
    let p = path.to_string_lossy().to_string();
    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": p})).unwrap();
    assert_eq!(r["schemaVersion"], 1);
    assert_eq!(r["migrated"], true);
    assert_eq!(s.project.name, "Legacy Edit");
    assert!(s.drain_events().iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("Upgraded"))));
    let r = s.execute("file.save", json!({})).unwrap();
    let backup = r["backup"].as_str().unwrap().to_string();
    assert!(backup.ends_with("old (schema v1 backup).fcproj"), "{backup}");
    assert_eq!(std::fs::read(&backup).unwrap(), std::fs::read(&fixture).unwrap());
    let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["schema_version"], filmcraft_format::SCHEMA_VERSION);
    // Second save: no new backup.
    assert!(s.execute("file.save", json!({})).unwrap()["backup"].is_null());
    // A file from the future is refused clearly.
    let mut v = v;
    v["schema_version"] = json!(filmcraft_format::SCHEMA_VERSION + 1);
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let e = Session::default().execute("file.open", json!({"path": p})).unwrap_err().to_string();
    assert!(e.contains("newer version of FilmCraft"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn project_is_named_after_its_file() {
    let d = temp_dir("name");
    let mut s = demo();
    let a = d.join("Apollo 11 - Tranquility.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": a})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    assert_eq!(s.project.root.name, "Apollo 11 - Tranquility");
    assert!(!s.is_dirty(), "renaming on Save As is not an edit");
    // Save a Copy keeps the current name.
    let c = d.join("Backup copy.fcproj").to_string_lossy().to_string();
    s.execute("file.saveCopy", json!({"path": c})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    s.execute("file.open", json!({"path": c})).unwrap();
    assert_eq!(s.project.name, "Apollo 11 - Tranquility");
    let _ = std::fs::remove_dir_all(&d);
}

/// A Save As that cannot write its file leaves the project's name as it was.
#[test]
fn failed_save_as_keeps_the_project_name() {
    let d = temp_dir("name-failed");
    let mut s = demo();
    let (name, root) = (s.project.name.clone(), s.project.root.name.clone());
    let missing = d.join("no such folder").join("Renamed.fcproj").to_string_lossy().to_string();
    assert!(s.execute("file.saveAs", json!({"path": missing})).is_err());
    assert_eq!(s.project.name, name);
    assert_eq!(s.project.root.name, root);
    assert_eq!(s.path, None);
    let _ = std::fs::remove_dir_all(&d);
}

/// A bounded read refuses an oversize file before its bytes are read (audit: FilmCraft F1).
#[test]
fn bounded_read_refuses_a_file_over_the_limit() {
    let d = temp_dir("bounded-read");
    let path = d.join("p.fcproj");
    std::fs::write(&path, b"12345").unwrap();
    let path = path.to_string_lossy().to_string();
    assert_eq!(FsServices.read_file_bounded(&path, 5).unwrap(), b"12345");
    let e = FsServices.read_file_bounded(&path, 4).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    assert!(e.to_string().contains("over the 4 byte limit"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// #1545: `file.newProject` answers with the project it made (name and revision, as
/// `project_inspect` reports them) instead of `null`.
#[test]
fn new_project_answers_with_its_name_and_revision() {
    let mut s = Session::default();
    let r = s.execute("file.newProject", json!({"name": "Trailer"})).unwrap();
    assert_eq!(r["name"], "Trailer");
    assert_eq!(r["revision"].as_u64(), Some(s.revision));
    assert_eq!(s.project.name, "Trailer");
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert_eq!(r["name"], "Untitled", "the default name");
}

/// `file.newProject` with a `path` starts a project that is saved there.
#[test]
fn new_project_with_a_path_starts_saved() {
    let d = temp_dir("new-path");
    let path = d.join("Trailer v1.2.fcproj").to_string_lossy().to_string();
    let mut s = demo();
    let r = s.execute("file.newProject", json!({"path": path, "name": "Ignored"})).unwrap();
    assert_eq!((&r["name"], &r["path"]), (&json!("Trailer v1.2"), &json!(path)), "named after its file");
    assert_eq!(s.path.as_deref(), Some(path.as_str()));
    assert!(!s.is_dirty());
    assert_eq!(s.project.sequences().count(), 0);
    assert_eq!(s.prefs.general.recent_projects, std::slice::from_ref(&path));
    // The file opens as the project it made.
    let made = s.project.clone();
    s.execute("file.newBin", json!({"name": "Footage"})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    s.execute("file.newProject", json!({})).unwrap();
    assert!(s.path.is_none());
    s.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!((s.project.name.as_str(), s.project.root.children.len()), (made.name.as_str(), made.root.children.len() + 1));
    let _ = std::fs::remove_dir_all(&d);
}

/// A `path` that is taken or has no folder keeps the open project and what is on disk.
#[test]
fn new_project_at_a_path_it_cannot_use_changes_nothing() {
    let (mut s, d) = snapshot_session("new-refused");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let taken = d.join("taken.fcproj");
    std::fs::write(&taken, b"keep me").unwrap();
    std::fs::create_dir_all(d.join("folder.fcproj")).unwrap();
    let before = (s.document_epoch, s.revision);
    for (path, why) in [(taken.clone(), "already exists"), (d.join("folder.fcproj"), "already exists"), (d.join("missing/new.fcproj"), "no folder")] {
        for force in [false, true] {
            let e = s.execute("file.newProject", json!({"path": path, "force": force})).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
            assert_eq!(((s.document_epoch, s.revision), s.project.name.as_str()), (before, DEMO));
            assert!(s.is_dirty() && s.path.is_none());
        }
    }
    assert_eq!(std::fs::read(&taken).unwrap(), b"keep me");
    assert!(!d.join("missing").exists(), "no folder is made");
    let _ = std::fs::remove_dir_all(&d);
}

/// The disk, with one folder that goes away as soon as it has been found to be there.
struct GoneOnceListed(std::path::PathBuf);

impl Services for GoneOnceListed {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file_new(path, data)
    }
    fn write_file_new_in_folder(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file_new_in_folder(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        FsServices.file_size(path)
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        let listed = FsServices.list_dir(dir);
        if std::path::Path::new(dir) == self.0 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
        listed
    }
}

/// A folder that goes away between the check and the write isn't made again.
#[test]
fn new_project_in_a_folder_that_just_went_changes_nothing() {
    let d = temp_dir("new-gone");
    let folder = d.join("card");
    std::fs::create_dir(&folder).unwrap();
    let mut s = Session::new(std::sync::Arc::new(GoneOnceListed(folder.clone())));
    s.execute("file.openDemoProject", json!({})).unwrap();
    let before = (s.document_epoch, s.revision);
    let e = s.execute("file.newProject", json!({"path": folder.join("new.fcproj"), "force": true})).unwrap_err().to_string();
    assert!(e.contains("no folder") && e.contains("card"), "{e}");
    assert_eq!(((s.document_epoch, s.revision), s.project.name.as_str()), (before, DEMO));
    assert!(s.path.is_none() && !folder.exists(), "no folder is made");
    let _ = std::fs::remove_dir_all(&d);
}

/// An unsaved project's previews don't move into the folder of the project that replaces it.
#[test]
fn new_project_with_a_path_leaves_the_old_previews() {
    let (mut s, d) = snapshot_session("new-previews");
    let old = s.previews.dir().unwrap();
    std::fs::create_dir_all(&old).unwrap();
    let name = "0123456789abcdef0123456789abcdef-0-10.mov";
    std::fs::write(old.join(name), b"preview").unwrap();
    s.previews.set_dir(Some(old.clone()));
    s.execute("file.newProject", json!({"path": d.join("new.fcproj")})).unwrap();
    assert_ne!(s.previews.dir().unwrap(), old);
    assert!(old.join(name).exists() && !s.previews.dir().unwrap().join(name).exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// Media paths are stored relative to the project file, so the project and the media beside it
/// keep working when the folder moves to another drive, share or machine (#3067). Files from
/// older builds hold absolute paths and open the same as before.
#[test]
fn media_paths_are_stored_relative_to_the_project_file() {
    let d = temp_dir("rel-paths");
    let media = d.join("media");
    std::fs::create_dir_all(&media).unwrap();
    let clip = media.join("clip.mov");
    crate::media_test_util::make_movie(&clip, filmcraft_media::DemoScene::OceanSunset, 64, 36, 4);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    let proj = d.join("cut.fcproj");
    s.execute("file.saveAs", json!({"path": proj.to_string_lossy()})).unwrap();
    // the file holds the relative form; the session keeps the path it imported
    let loaded = filmcraft_format::decode(&std::fs::read(&proj).unwrap()).unwrap();
    let m = loaded.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: "media/clip.mov".into() });
    assert!(
        matches!(&s.project.item(item).unwrap().as_media().unwrap().media, filmcraft_project::MediaRef::File { path } if path == clip.to_string_lossy().as_ref())
    );
    // Save As to another folder rebases the stored path, it does not blindly copy it.
    let other = d.join("nested").join("saveas.fcproj");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    s.execute("file.saveAs", json!({"path": other.to_string_lossy()})).unwrap();
    let loaded = filmcraft_format::decode(&std::fs::read(&other).unwrap()).unwrap();
    let m = loaded.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: "../media/clip.mov".into() });
    // Move the whole folder: the moved project opens with its media found.
    // Windows does not rename a folder with files open in it: close the session first.
    drop(s);
    let moved = temp_dir("rel-paths-moved");
    std::fs::remove_dir(&moved).unwrap();
    std::fs::rename(&d, &moved).unwrap();
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": moved.join("cut.fcproj").to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    let m = t.project.item(item).and_then(|i| i.as_media()).unwrap();
    assert_eq!(m.media, filmcraft_project::MediaRef::File { path: moved.join("media").join("clip.mov").to_string_lossy().into_owned() });
    // A file written by an older build holds absolute paths; it opens and finds its media too.
    let mut doc: Value = serde_json::from_slice(&std::fs::read(moved.join("cut.fcproj")).unwrap()).unwrap();
    doc["project"]["items"][item.0.to_string()]["kind"]["Media"]["media"]["File"]["path"] = json!(moved.join("media").join("clip.mov").to_string_lossy());
    let old = moved.join("old.fcproj");
    std::fs::write(&old, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut u = Session::default();
    let r = u.execute("file.open", json!({"path": old.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    let _ = std::fs::remove_dir_all(&moved);
}

/// The media and proxy paths of `item` in a loaded project.
fn file_paths(p: &filmcraft_project::Project, item: filmcraft_project::ItemId) -> (String, Option<String>) {
    let m = p.item(item).and_then(|i| i.as_media()).unwrap();
    let path = |r: &filmcraft_project::MediaRef| match r {
        filmcraft_project::MediaRef::File { path } => path.clone(),
        other => panic!("not a file: {other:?}"),
    };
    (path(&m.media), m.proxy.as_ref().map(path))
}

/// A project file also keeps the absolute path of each file it stores relative, and opening falls
/// back to it (#5568): a template copied alone to another folder still finds its media and proxy.
/// A whole template folder copied while the original is still there uses the copy's media, or the
/// original's with Settings ▸ Media ▸ Find media set to the saved location.
#[test]
fn a_project_file_copied_away_from_its_media_still_finds_it() {
    let d = temp_dir("saved-paths");
    let template_dir = d.join("Templates");
    std::fs::create_dir_all(template_dir.join("media")).unwrap();
    let clip = template_dir.join("media").join("logo.mov");
    let proxy = template_dir.join("media").join("logo proxy.mov");
    crate::media_test_util::make_movie(&clip, filmcraft_media::DemoScene::OceanSunset, 64, 36, 4);
    crate::media_test_util::make_movie(&proxy, filmcraft_media::DemoScene::OceanSunset, 32, 18, 4);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let item = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    let template = template_dir.join("intro.fcproj");
    s.execute("file.saveAs", json!({"path": template.to_string_lossy()})).unwrap();
    let in_memory = file_paths(&s.project, item);
    drop(s);

    // The file stores both paths relative, as #3067 asks.
    let stored = filmcraft_format::decode(&std::fs::read(&template).unwrap()).unwrap().project;
    let (media, proxy_path) = file_paths(&stored, item);
    assert!(!std::path::Path::new(&media).is_absolute() && !std::path::Path::new(proxy_path.as_deref().unwrap()).is_absolute());

    // Copied alone into a folder with no media beside it: both files are still found.
    let episode = d.join("Videos").join("Episode 1");
    std::fs::create_dir_all(&episode).unwrap();
    let copy = episode.join("episode.fcproj");
    std::fs::copy(&template, &copy).unwrap();
    let mut t = Session::default();
    let r = t.execute("file.open", json!({"path": copy.to_string_lossy()})).unwrap();
    assert_eq!(r["missingMedia"], json!(0), "{r}");
    assert_eq!(file_paths(&t.project, item), in_memory);
    assert!(t.project.saved_media_paths.is_empty(), "used up on open");
    // Saved again from there, the copy keeps working when copied once more.
    t.execute("file.save", json!({})).unwrap();
    drop(t);
    let again = d.join("Videos").join("episode 2.fcproj");
    std::fs::copy(&copy, &again).unwrap();
    let mut t = Session::default();
    assert_eq!(t.execute("file.open", json!({"path": again.to_string_lossy()})).unwrap()["missingMedia"], json!(0));
    drop(t);

    // The whole folder copied, the original still in place.
    let folder_copy = d.join("Episode 2");
    std::fs::create_dir_all(folder_copy.join("media")).unwrap();
    for name in ["logo.mov", "logo proxy.mov"] {
        std::fs::copy(template_dir.join("media").join(name), folder_copy.join("media").join(name)).unwrap();
    }
    std::fs::copy(&template, folder_copy.join("intro.fcproj")).unwrap();
    let open = |find: &str| {
        let mut u = Session::default();
        u.execute("prefs.set", json!({"key": "media.findMedia", "value": find})).unwrap();
        let r = u.execute("file.open", json!({"path": folder_copy.join("intro.fcproj").to_string_lossy()})).unwrap();
        assert_eq!(r["missingMedia"], json!(0), "{r}");
        file_paths(&u.project, item)
    };
    let (copy_media, copy_proxy) = open("relativeFirst");
    assert!(copy_media.starts_with(folder_copy.to_string_lossy().as_ref()) && copy_proxy.unwrap().starts_with(folder_copy.to_string_lossy().as_ref()));
    assert_eq!(open("savedLocationFirst"), in_memory);

    // A file written before the absolute paths (v0.21) has nothing to fall back to.
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&template).unwrap()).unwrap();
    doc["project"].as_object_mut().unwrap().remove("saved_media_paths");
    let older = episode.join("older.fcproj");
    std::fs::write(&older, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut w = Session::default();
    assert_ne!(w.execute("file.open", json!({"path": older.to_string_lossy()})).unwrap()["missingMedia"], json!(0));
    drop(w);
    let _ = std::fs::remove_dir_all(&d);
}

/// Opening the demo after a saved project must not keep that path: Save would overwrite it.
#[test]
fn open_demo_project_clears_saved_path_so_save_does_not_overwrite() {
    let d = temp_dir("demo-path");
    let original = d.join("original.fcproj").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.newProject", json!({"name": "Original"})).unwrap();
    s.execute("file.newBin", json!({"name": "ORIGINAL"})).unwrap();
    s.execute("file.saveAs", json!({"path": original})).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    assert!(s.path.is_none(), "demo is unsaved, like New Project");
    let err = s.execute("file.save", json!({})).unwrap_err().to_string();
    assert!(err.contains("no path") || err.contains("Save As"), "{err}");
    let mut reopen = Session::default();
    reopen.execute("file.open", json!({"path": original})).unwrap();
    assert!(
        reopen.project.root.children.iter().any(|e| matches!(e, filmcraft_project::BinEntry::Bin(b) if b.name == "ORIGINAL")),
        "original.fcproj still has the ORIGINAL bin"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// The Demo Project's name, which its auto-save versions are named after.
const DEMO: &str = "FilmCraft – Demo Project";

fn snapshot_session(tag: &str) -> (Session, std::path::PathBuf) {
    let d = std::env::temp_dir().join(format!("fc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(&d)).unwrap();
    (s, d)
}

fn listed_auto_saves(s: &mut Session, name: &str) -> Vec<String> {
    let r = s.execute("file.listAutoSaves", json!({"name": name})).unwrap();
    r["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect()
}

#[test]
fn new_project_snapshots_a_dirty_never_saved_project_first() {
    let (mut s, _d) = snapshot_session("snap-new");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    assert!(s.is_dirty());
    let before = (*s.project).clone();
    let r = s.execute("file.newProject", json!({"name": "Next"})).unwrap();
    let snap = r["snapshot"].as_str().expect("returns the snapshot path").to_string();
    assert_eq!(listed_auto_saves(&mut s, DEMO), vec![snap.clone()]);
    let restored = filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap();
    assert_eq!(restored.project, before, "the snapshot holds the replaced project");
    assert_eq!(s.project.name, "Next");
}

#[test]
fn new_project_and_open_write_nothing_for_a_clean_project() {
    let (mut s, d) = snapshot_session("snap-clean");
    let r = s.execute("file.newProject", json!({"name": "A"})).unwrap();
    assert!(r["snapshot"].is_null());
    let path = d.join("p.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(!s.is_dirty());
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert!(r["snapshot"].is_null());
    assert!(listed_auto_saves(&mut s, "A").is_empty());
}

#[test]
fn open_snapshots_a_dirty_project_first() {
    let (mut s, d) = snapshot_session("snap-open");
    let other = d.join("other.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": other})).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    assert!(s.is_dirty());
    let before = (*s.project).clone();
    let r = s.execute("file.open", json!({"path": other})).unwrap();
    let snap = r["snapshot"].as_str().expect("snapshot path").to_string();
    assert_eq!(listed_auto_saves(&mut s, DEMO).len(), 1);
    let restored = filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap();
    assert_eq!(restored.project, before);
}

#[test]
fn a_replaced_saved_project_is_listed_from_its_own_directory() {
    let (mut s, d) = snapshot_session("snap-dir");
    let elsewhere = d.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let path = elsewhere.join("film.fcproj").to_string_lossy().to_string();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let r = s.execute("file.newProject", json!({"name": "Next"})).unwrap();
    let snap = std::path::PathBuf::from(r["snapshot"].as_str().unwrap());
    assert!(snap.starts_with(&elsewhere), "beside the replaced project: {snap:?}");
    let listed = s.execute("file.listAutoSaves", json!({"name": "film", "dir": snap.parent().unwrap()})).unwrap();
    assert_eq!(listed["files"].as_array().unwrap().len(), 1, "{listed}");
}

#[test]
fn a_folder_that_snapshots_keep_going_to_stays_listed() {
    let (mut s, d) = snapshot_session("snap-dir-limit");
    // Replaces an edited project saved in folder `n`; returns the folder its snapshot went to.
    let replace = |s: &mut Session, n: usize| {
        let dir = d.join(format!("folder{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        s.execute("file.saveAs", json!({"path": dir.join("film.fcproj").to_string_lossy()})).unwrap();
        s.execute("file.newBin", json!({"name": "Edit"})).unwrap();
        let r = s.execute("file.newProject", json!({"name": "Next"})).unwrap();
        std::path::PathBuf::from(r["snapshot"].as_str().unwrap()).parent().unwrap().to_path_buf()
    };
    let list = |s: &mut Session, dir: &std::path::Path| s.execute("file.listAutoSaves", json!({"name": "film", "dir": dir}));
    let dirs: Vec<_> = (0..16).map(|n| replace(&mut s, n)).collect();
    assert_eq!(replace(&mut s, 0), dirs[0], "the first folder again");
    replace(&mut s, 16);
    assert_eq!(s.snapshot_dirs.len(), 16, "still limited");
    assert!(!list(&mut s, &dirs[0]).unwrap()["files"].as_array().unwrap().is_empty(), "the folder just used again is still listed");
    assert!(list(&mut s, &dirs[1]).is_err(), "the folder left longest is the one dropped");
}

#[test]
fn snapshots_in_the_same_second_keep_each_other() {
    let (mut s, _d) = snapshot_session("snap-twice");
    let mut taken = std::collections::BTreeSet::new();
    for n in 0..3 {
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("sequence.addEdit", json!({"seconds": 1.0 + f64::from(n)})).unwrap();
        let r = s.execute("file.newProject", json!({"name": "Same"})).unwrap();
        taken.insert(r["snapshot"].as_str().unwrap().to_string());
    }
    assert_eq!(taken.len(), 3, "each replacement keeps its own version: {taken:?}");
    assert_eq!(listed_auto_saves(&mut s, DEMO).len(), 3);
}

#[test]
fn a_one_version_limit_still_keeps_the_latest_snapshot() {
    let (mut s, _d) = snapshot_session("snap-one");
    s.prefs.auto_save.max_versions = 1;
    for n in 0..3 {
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("sequence.addEdit", json!({"seconds": 1.0 + f64::from(n)})).unwrap();
        let r = s.execute("file.newProject", json!({"name": "Same"})).unwrap();
        let snap = r["snapshot"].as_str().unwrap();
        assert!(std::path::Path::new(snap).exists(), "snapshot {n} survives its own rotation: {snap}");
    }
}

#[test]
fn opening_the_only_retained_version_is_not_rotated_away() {
    let (mut s, _d) = snapshot_session("snap-open-self");
    s.prefs.auto_save.max_versions = 1;
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let first = s.execute("file.newProject", json!({"name": "A"})).unwrap()["snapshot"].as_str().unwrap().to_string();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 2.0})).unwrap();
    // the dirty project is replaced by the one retained version, which the new snapshot would rotate away
    let r = s.execute("file.open", json!({"path": first}));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(s.project.name, DEMO);
    assert!(s.is_dirty(), "the opened version was rotated away: nothing backs it, so it stays unsaved");
    assert!(s.execute("file.open", json!({"path": "/nonexistent/x.fcproj"})).is_err());
}

/// A version dated far in the future sorts as the newest, so with a one-version limit every snapshot is
/// rotated away as soon as it is written: the replacement is refused rather than leaving no copy.
#[test]
fn a_snapshot_that_cannot_be_kept_refuses_the_replacement() {
    let (mut s, d) = snapshot_session("snap-overflow");
    s.prefs.auto_save.max_versions = 1;
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let dir = d.join(filmcraft_format::autosave::AUTO_SAVE_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{DEMO}-2026-01-01_00-00-00-9223372036854775807.fcproj")), b"x").unwrap();
    let e = s.execute("file.newProject", json!({"name": "Next"})).unwrap_err().to_string();
    assert!(e.contains("force"), "{e}");
    assert_eq!(s.project.name, DEMO, "the dirty project is kept");
    assert!(s.is_dirty());
    s.execute("file.newProject", json!({"name": "Next", "force": true})).unwrap();
    assert_eq!(s.project.name, "Next", "force replaces it anyway");
}

#[test]
fn a_dirty_project_with_nowhere_to_keep_a_copy_is_not_discarded_silently() {
    let mut s = Session::default();
    assert!(s.persistence.is_none() && s.path.is_none());
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let e = s.execute("file.newProject", json!({"name": "Next"})).unwrap_err().to_string();
    assert!(e.contains("force"), "{e}");
    assert_eq!(s.project.name, DEMO, "refused: the project is kept");
    assert!(s.is_dirty());
    let d = std::env::temp_dir().join(format!("fc-nowhere-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let other = d.join("o.fcproj").to_string_lossy().to_string();
    let mut t = Session::default();
    t.execute("file.saveAs", json!({"path": other})).unwrap();
    assert!(s.execute("file.open", json!({"path": other})).unwrap_err().to_string().contains("force"));
    // dropping the changes on purpose
    let r = s.execute("file.newProject", json!({"name": "Next", "force": true})).unwrap();
    assert!(r["snapshot"].is_null());
    assert_eq!(s.project.name, "Next");
    // a clean session is replaced without ceremony
    s.execute("file.newProject", json!({"name": "Again"})).unwrap();
}

#[test]
fn import_replace_does_not_drop_unsaved_changes_that_cannot_be_kept() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let e = s.execute("file.import", json!({"paths": ["/nonexistent/clip.mp4"], "replace": true})).unwrap_err().to_string();
    assert!(e.contains("force"), "{e}");
    assert_eq!(s.project.name, DEMO);
    assert!(s.is_dirty());
}

#[test]
fn a_snapshot_keeps_document_relative_media_pointing_at_the_original_files() {
    let (mut s, d) = snapshot_session("snap-relative");
    let films = d.join("films");
    std::fs::create_dir_all(&films).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let id = *s.project.items.iter().find(|(_, i)| i.as_media().is_some()).map(|(id, _)| id).unwrap();
    let relative = "media/clip.mp4";
    let mut p = (*s.project).clone();
    p.items.get_mut(&id).and_then(|i| i.as_media_mut()).unwrap().media = filmcraft_project::MediaRef::File { path: relative.into() };
    let cut = films.join("cut.fcproj").to_string_lossy().to_string();
    std::fs::write(&cut, filmcraft_format::encode(&p, false)).unwrap();
    s.execute("file.open", json!({"path": cut})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let snap = s.execute("file.newProject", json!({"name": "Next"})).unwrap()["snapshot"].as_str().unwrap().to_string();
    let restored = filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap().project;
    let want = films.join(relative).to_string_lossy().to_string();
    let Some(filmcraft_project::MediaRef::File { path }) = restored.items.get(&id).and_then(|i| i.as_media()).map(|m| m.media.clone()) else {
        panic!("file media")
    };
    // read the way a document's stored paths are read: relative to the snapshot's own folder
    let read = crate::doc_path::resolve(&path, Some(std::path::Path::new(&snap))).unwrap();
    assert_eq!(std::path::Path::new(&read), std::path::Path::new(&want), "the snapshot names the original file, not one beside the auto-save");
}

#[test]
fn a_one_version_limit_keeps_the_snapshot_with_the_auto_save_worker_running() {
    let (mut s, _d) = snapshot_session("snap-worker");
    s.prefs.auto_save.max_versions = 1;
    for n in 0..20 {
        s.execute("file.openDemoProject", json!({})).unwrap();
        s.execute("sequence.addEdit", json!({"seconds": 1.0 + f64::from(n)})).unwrap();
        // the worker writes (and rotates) in the same folder right before the replacement
        let _ = s.execute("file.autoSaveNow", json!({}));
        let snap = s.execute("file.newProject", json!({"name": "Same"})).unwrap()["snapshot"].as_str().unwrap().to_string();
        assert!(std::path::Path::new(&snap).exists(), "round {n}: the snapshot {snap} survives the worker's rotation");
    }
}

#[test]
fn the_demo_project_does_not_replace_unsaved_changes_silently() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let before = (*s.project).clone();
    // nowhere to keep a copy: refused with the structured kind, nothing replaced
    let e = s.execute("file.openDemoProject", json!({})).unwrap_err();
    assert!(matches!(e, crate::EngineError::UnsavedChanges(_)), "{e:?}");
    assert_eq!(*s.project, before);
    // with an auto-save location the project is snapshotted first
    let (mut t, _d) = snapshot_session("snap-demo");
    t.execute("file.openDemoProject", json!({})).unwrap();
    t.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let edited = (*t.project).clone();
    let snap = t.execute("file.openDemoProject", json!({})).unwrap()["snapshot"].as_str().expect("snapshot path").to_string();
    assert_eq!(filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap().project, edited);
    // dropping the changes on purpose
    s.execute("file.openDemoProject", json!({"force": true})).unwrap();
}

#[test]
fn list_auto_saves_lists_only_auto_save_folders() {
    let (mut s, d) = snapshot_session("snap-list-dir");
    let elsewhere = d.join("not-an-auto-save-folder");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("secret-2026-01-01_00-00-00-1767225600.fcproj"), b"x").unwrap();
    let e = s.execute("file.listAutoSaves", json!({"name": "secret", "dir": elsewhere})).unwrap_err().to_string();
    assert!(e.contains("auto-save folder"), "{e}");
    // the current project's own folder and the one a snapshot went to are fine
    s.execute("file.listAutoSaves", json!({})).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let snap = std::path::PathBuf::from(s.execute("file.newProject", json!({"name": "Next"})).unwrap()["snapshot"].as_str().unwrap());
    s.execute("file.listAutoSaves", json!({"name": DEMO, "dir": snap.parent().unwrap()})).unwrap();
}

/// Codex P1 on #3621: the snapshot and the auto-save worker name versions `<project>-<second>`; in the
/// same second the later writer used to replace the other's only copy.
#[test]
fn a_snapshot_and_an_auto_save_in_the_same_second_both_survive() {
    let (mut s, _d) = snapshot_session("snap-vs-worker");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let replaced = (*s.project).clone();
    // a project of the same name, so both write `FilmCraft Demo-<second>`
    let snap = s.execute("file.newProject", json!({"name": DEMO})).unwrap()["snapshot"].as_str().unwrap().to_string();
    s.execute("file.newSequence", json!({"name": "S", "width": 1280, "height": 720, "fps": 24})).unwrap();
    let worker = s.execute("file.autoSaveNow", json!({})).unwrap()["path"].as_str().expect("the worker wrote a version").to_string();
    assert_ne!(snap, worker, "two writers, two files");
    assert_eq!(filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap().project, replaced, "the snapshot keeps the replaced project");
    assert_ne!(filmcraft_format::decode(&std::fs::read(&worker).unwrap()).unwrap().project, replaced);
    assert_eq!(listed_auto_saves(&mut s, DEMO).len(), 2);
}

/// #5449: an agent's `file.open` of the project that is already open used to reload it from disk and
/// throw its unsaved edits away. They are kept as an auto-save version first.
#[test]
fn reopening_the_open_project_keeps_its_unsaved_edits() {
    let (mut s, d) = snapshot_session("snap-reopen");
    let path = d.join("film.fcproj").to_string_lossy().to_string();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let edited = (*s.project).clone();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert!(!s.is_dirty(), "the saved file is open again");
    assert_ne!(*s.project, edited, "the edit is not in the saved file");
    let snap = r["snapshot"].as_str().expect("the edits were kept").to_string();
    assert!(listed_auto_saves(&mut s, "film").contains(&snap), "listed with the project's versions");
    assert!(s.drain_events().iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("auto-save"))), "the user is told");
    let back = filmcraft_format::decode(&std::fs::read(&snap).unwrap()).unwrap().project;
    assert_eq!(back, edited, "the snapshot holds the edit");
}

/// `file.import` with `replace` answers with the replaced project's snapshot, like New and Open do.
#[test]
fn import_replace_reports_the_snapshot_of_the_replaced_project() {
    let (mut s, d) = snapshot_session("snap-import");
    let still = d.join("still.png");
    image::RgbaImage::from_pixel(16, 9, image::Rgba([255, 0, 0, 255])).save(&still).unwrap();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    let r = s.execute("file.import", json!({"paths": [still.to_string_lossy()], "replace": true})).unwrap();
    assert_eq!(r["items"].as_array().map(Vec::len), Some(1), "{r}");
    let snap = r["snapshot"].as_str().expect("the replaced project's copy").to_string();
    assert!(listed_auto_saves(&mut s, DEMO).contains(&snap));
}

#[test]
fn demo_open_lasts_until_another_project_or_a_file_replaces_the_demo() {
    let d = temp_dir("demo-open");
    let mut s = Session::default();
    assert!(!s.demo_open(), "the empty project is not the demo");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newBin", json!({"name": "Edited"})).unwrap();
    assert!(s.demo_open(), "an edit keeps the demo the open project");
    s.execute("file.closeProject", json!({"force": true})).unwrap();
    assert!(!s.demo_open(), "closed");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newProject", json!({"name": "Other"})).unwrap();
    assert!(!s.demo_open(), "a new project replaced it");
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.saveAs", json!({"path": d.join("cut.fcproj").to_string_lossy()})).unwrap();
    assert!(!s.demo_open(), "saved, it is that file's project");
    let _ = std::fs::remove_dir_all(&d);
}

/// A one-second silent mono WAV, a file any launch can be asked to open.
fn silent_wav(dir: &std::path::Path) -> String {
    let data = vec![0u8; 16_000];
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, 8000, 16_000, 0x0010_0002] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(&data);
    let path = dir.join("silence.wav");
    std::fs::write(&path, b).unwrap();
    path.to_string_lossy().to_string()
}

#[test]
fn opening_a_file_at_launch_does_not_mark_the_project_edited() {
    let wav = silent_wav(&temp_dir("startup-import"));
    // a clean project (the demo, or an empty one) stays clean, with the file imported
    for mut s in [demo(), Session::default()] {
        assert!(!s.is_dirty());
        let before = s.project.items.len();
        s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
        assert!(s.project.items.len() > before, "the file is imported");
        assert!(!s.is_dirty(), "opening a file just to look at it is not an edit");
    }
    // a project opened from a file has the import only in memory: closing still asks to save
    let mut s = demo();
    let saved = temp_dir("startup-import-saved").join("saved.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": saved})).unwrap();
    assert!(!s.is_dirty());
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    assert!(s.is_dirty(), "the import is not in the saved file");
    // unsaved changes stay unsaved, and a plain import is still an edit
    let mut s = demo();
    s.execute("sequence.addEdit", json!({"seconds": 1.0})).unwrap();
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    assert!(s.is_dirty());
    let mut s = demo();
    s.execute("file.import", json!({"paths": [wav]})).unwrap();
    assert!(s.is_dirty());
}

/// The auto-save worker hears that the launch import left the project clean: it keeps no changed
/// snapshot to journal, which a crash before the first poll would offer to recover.
#[test]
fn opening_a_file_at_launch_tells_auto_save_the_project_is_clean() {
    let d = temp_dir("startup-import-autosave");
    let wav = silent_wav(&d);
    let mut s = Session::default();
    s.start_autosave(crate::autosave::AutosaveConfig::new(d.join("data"))).unwrap();
    s.import_startup_media(std::slice::from_ref(&wav)).unwrap();
    let sent = s.persistence.as_ref().and_then(|p| p.last_sent.clone()).unwrap();
    assert_eq!(sent.revision, sent.saved_revision, "the worker was last told the project is clean");
    s.shutdown();
    let _ = std::fs::remove_dir_all(&d);
}

fn bin_names(path: &str) -> Vec<String> {
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    s.project.root.children.iter().filter_map(|c| if let filmcraft_project::BinEntry::Bin(b) = c { Some(b.name.clone()) } else { None }).collect()
}

/// Two windows with one project: the second to save must not take away what the first one saved.
#[test]
fn a_save_keeps_the_version_another_window_saved() {
    let d = temp_dir("two-windows");
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut b = Session::default();
    b.execute("file.open", json!({"path": path})).unwrap();
    for work in ["Interviews", "Music"] {
        b.execute("file.newBin", json!({"name": work})).unwrap();
        let r = b.execute("file.save", json!({})).unwrap();
        assert!(r["keptVersion"].is_null(), "saving again over one's own save keeps nothing: {r}");
    }
    let theirs = std::fs::read(&path).unwrap();
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    a.events.clear();
    let r = a.execute("file.save", json!({})).unwrap();
    let kept = d.join("film (saved elsewhere).fcproj");
    assert_eq!(r["keptVersion"].as_str(), kept.to_str(), "{r}");
    assert_eq!(std::fs::read(&kept).unwrap(), theirs);
    assert!(bin_names(&path).contains(&"Titles".to_string()));
    assert!(a.events.iter().any(|e| matches!(e, Event::OtherVersionKept(path) if path.as_str() == kept.to_str().unwrap())), "{:?}", a.events);
    assert!(!a.is_dirty());
    a.execute("file.newBin", json!({"name": "Sound"})).unwrap();
    assert!(a.execute("file.save", json!({})).unwrap()["keptVersion"].is_null());
    // and the other way round: the first copy is not replaced either
    b.execute("file.newBin", json!({"name": "Grading"})).unwrap();
    let r = b.execute("file.save", json!({})).unwrap();
    assert_eq!(r["keptVersion"].as_str(), d.join("film (saved elsewhere 2).fcproj").to_str(), "{r}");
    assert_eq!(std::fs::read(&kept).unwrap(), theirs);
    let _ = std::fs::remove_dir_all(&d);
}

/// The disk, where no new file can be made.
struct NoNewFiles;

impl Services for NoNewFiles {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        FsServices.write_file(path, data)
    }
}

#[test]
fn another_windows_version_that_cannot_be_kept_is_not_replaced() {
    let d = temp_dir("two-windows-full");
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut b = Session::default();
    b.execute("file.open", json!({"path": path})).unwrap();
    b.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
    b.execute("file.save", json!({})).unwrap();
    let theirs = std::fs::read(&path).unwrap();
    a.services = std::sync::Arc::new(NoNewFiles);
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    let e = a.execute("file.save", json!({})).unwrap_err().to_string();
    assert!(e.contains("Save As"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    assert!(a.is_dirty());
    let _ = std::fs::remove_dir_all(&d);
}

/// A project two sessions have open, `film.fcproj` in `d`, after the second saved work into it: the
/// first session, with unsaved work, and what the file holds.
fn overtaken(d: &std::path::Path) -> (Session, String, Vec<u8>) {
    let path = d.join("film.fcproj").to_string_lossy().into_owned();
    let mut a = demo();
    a.execute("file.saveAs", json!({"path": path})).unwrap();
    let mut b = Session::default();
    b.execute("file.open", json!({"path": path})).unwrap();
    b.execute("file.newBin", json!({"name": "Interviews"})).unwrap();
    b.execute("file.save", json!({})).unwrap();
    a.execute("file.newBin", json!({"name": "Titles"})).unwrap();
    let theirs = std::fs::read(&path).unwrap();
    (a, path, theirs)
}

/// A project file that is there but can't be read may hold another window's work.
#[test]
fn a_save_does_not_replace_a_project_file_it_cannot_read() {
    struct Unreadable;
    impl Services for Unreadable {
        fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
    }
    let d = temp_dir("two-windows-unreadable");
    let (mut a, path, theirs) = overtaken(&d);
    a.services = std::sync::Arc::new(Unreadable);
    let e = a.execute("file.save", json!({})).unwrap_err().to_string();
    assert!(e.contains("Save As"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), theirs);
    // too large to read
    a.services = std::sync::Arc::new(FsServices);
    let size = filmcraft_format::MAX_PROJECT_BYTES + 1;
    std::fs::File::create(&path).unwrap().set_len(size).unwrap();
    assert!(a.execute("file.save", json!({})).is_err());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    assert!(a.is_dirty());
    // a file that is gone has nothing to lose
    std::fs::remove_file(&path).unwrap();
    assert!(a.execute("file.save", json!({})).unwrap()["keptVersion"].is_null());
    let _ = std::fs::remove_dir_all(&d);
}

/// Save a Copy can be pointed at the project's own file.
#[test]
fn a_copy_saved_over_the_project_keeps_the_version_another_window_saved() {
    let d = temp_dir("two-windows-copy");
    let (mut a, path, theirs) = overtaken(&d);
    let r = a.execute("file.saveCopy", json!({"path": path})).unwrap();
    assert_eq!(std::fs::read(r["keptVersion"].as_str().unwrap_or_else(|| panic!("not kept: {r}"))).unwrap(), theirs);
    let r = a.execute("file.save", json!({})).unwrap();
    assert!(r["keptVersion"].is_null(), "the copy was this session's own: {r}");
    let _ = std::fs::remove_dir_all(&d);
}

/// The project's file under another spelling of its path is the same file.
#[test]
fn a_save_under_another_spelling_keeps_the_version_another_window_saved() {
    let mut spellings: Vec<fn(&str) -> String> = vec![|p| p.replace("film.fcproj", "sub/../film.fcproj")];
    if cfg!(windows) {
        spellings.extend([(|p| p.replace("film.fcproj", "FILM.FCPROJ")) as fn(&str) -> String, |p| p.replace('\\', "/"), |p| format!(r"\\?\{p}")]);
    }
    for spelling in spellings {
        for command in ["file.save", "file.saveAs"] {
            let d = temp_dir("two-windows-spelling");
            std::fs::create_dir_all(d.join("sub")).unwrap();
            let (mut a, path, theirs) = overtaken(&d);
            let other = spelling(&path);
            let r = a.execute(command, json!({"path": other})).unwrap();
            let kept = r["keptVersion"].as_str().unwrap_or_else(|| panic!("{command} {other}: not kept: {r}"));
            // beside the file as the project has it: another spelling can be a link in another folder
            assert_eq!(Some(kept), d.join("film (saved elsewhere).fcproj").to_str());
            assert_eq!(std::fs::read(kept).unwrap(), theirs);
            a.execute("file.newBin", json!({"name": "Sound"})).unwrap();
            assert!(a.execute("file.save", json!({})).unwrap()["keptVersion"].is_null(), "{other}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_kept_version_is_private_even_beside_a_shared_project() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("two-windows-private");
    let (mut a, path, _) = overtaken(&d);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    let r = a.execute("file.save", json!({})).unwrap();
    let kept = r["keptVersion"].as_str().unwrap_or_else(|| panic!("not kept: {r}"));
    for (file, mode) in [(kept, 0o600), (&path, 0o640)] {
        assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o777, mode, "{file}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A save that keeps another window's version and then fails tells where it kept it.
#[test]
fn a_save_that_fails_after_keeping_a_version_names_it() {
    /// A disk with no room left for the project itself.
    struct FullForProjects;
    impl Services for FullForProjects {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            FsServices.read_file(path)
        }
        fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file_new(path, data)
        }
    }
    let d = temp_dir("two-windows-kept-then-full");
    let (mut a, path, theirs) = overtaken(&d);
    let kept = d.join("film (saved elsewhere).fcproj");
    a.services = std::sync::Arc::new(FullForProjects);
    a.events.clear();
    let e = a.execute("file.save", json!({})).unwrap_err().to_string();
    assert!(e.contains(kept.to_str().unwrap()), "{e}");
    assert!(a.events.iter().any(|e| matches!(e, Event::OtherVersionKept(p) if p.as_str() == kept.to_str().unwrap())), "{:?}", a.events);
    assert_eq!([std::fs::read(&path).unwrap(), std::fs::read(&kept).unwrap()], [theirs.clone(), theirs]);
    a.services = std::sync::Arc::new(FsServices);
    a.execute("file.save", json!({})).unwrap();
    assert!(!d.join("film (saved elsewhere 2).fcproj").exists(), "kept once");
    let _ = std::fs::remove_dir_all(&d);
}
