//! Offline media and relinking end to end: moved media opens offline (the slate renders),
//! relinking one file finds the others by folder remap, fingerprint mismatches are refused,
//! Make Offline, folder search and undo.

use filmcraft_media::DemoScene;
use filmcraft_project::ItemId;
use filmcraft_render::offline::{OfflineReason, slate_rgba8};
use filmcraft_time::FrameRate;
use serde_json::json;

use crate::Session;
use crate::media_test_util::{frame_rgba, make_movie, make_movie_at, psnr, session_with, tmp_dir};
use crate::relink::{apply_remap, derive_remap};

const W: u32 = 160;
const H: u32 = 90;

/// A saved project at `<root>/Project/p.fcproj` using `<root>/Media/{a,b}.mov`.
fn saved_project(root: &std::path::Path) -> (String, Vec<ItemId>) {
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let (a, b) = (media.join("a.mov"), media.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    let proj = root.join("Project");
    std::fs::create_dir_all(&proj).unwrap();
    let path = proj.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": path})).unwrap();
    (path, items)
}

fn open(path: &str) -> Session {
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path})).unwrap();
    s
}

#[test]
fn identity_and_remap_helpers() {
    let a = crate::relink::identity_of_bytes(&vec![7u8; 3 << 20]);
    let mut v = vec![7u8; 3 << 20];
    v[(3 << 20) - 5] = 1;
    let b = crate::relink::identity_of_bytes(&v);
    assert_eq!(a.size, b.size);
    assert_ne!(a.fingerprint, b.fingerprint, "a change in the last MiB changes the fingerprint");
    assert_eq!(derive_remap("/Volumes/A/shoot/day1/a.mov", "/Users/me/shoot/day1/a.mov"), Some(("/Volumes/A".into(), "/Users/me".into())));
    assert_eq!(derive_remap(r"D:\proj\media\a.mov", "/Volumes/D/proj/media/a.mov"), Some(("D:".into(), "/Volumes/D".into())));
    assert_eq!(apply_remap(r"D:\proj\media\b.mov", "D:", "/Volumes/D").as_deref(), Some("/Volumes/D/proj/media/b.mov"));
    assert_eq!(apply_remap("/Volumes/AB/x.mov", "/Volumes/A", "/x"), None, "prefix must end at a separator");
}

#[test]
fn moved_media_opens_offline_and_relinks_others_by_folder() {
    let root = tmp_dir("relink-moved");
    let (path, items) = saved_project(&root);
    let online = frame_rgba(&mut open(&path), 3, 1.0).2;
    // move the media folder
    let moved = root.join("Moved").join("Media");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(root.join("Media"), &moved).unwrap();

    let mut s = Session::default();
    let r = s.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(r["missingMedia"], json!(2), "{r}");
    assert!(s.offline.prompt, "the Link Media dialog is requested");
    let (w, h, px) = frame_rgba(&mut s, 3, 1.0);
    let slate = slate_rgba8(w, h, "a.mov", OfflineReason::Missing);
    assert!(psnr(&px, &slate) > 40.0, "offline clip renders the offline slate");
    let m = s.execute("media.findMissing", json!({})).unwrap();
    assert_eq!(m["missing"].as_array().unwrap().len(), 2);

    // link a; b follows by the derived folder remap
    let r = s.execute("media.relink", json!({"item": items[0].0, "path": moved.join("a.mov").to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(r["remaining"], json!([]));
    assert!(!s.offline.prompt);
    assert_eq!(frame_rgba(&mut s, 3, 1.0).2, online, "relinked media renders as before the move");
    let b_path = s.project.item(items[1]).unwrap().as_media().unwrap().media.clone();
    let filmcraft_project::MediaRef::File { path: b_path } = b_path else { panic!("relinked media must remain file-based") };
    assert_eq!(std::path::Path::new(&b_path), moved.join("b.mov"));
    // undo brings the old (missing) paths back, and the slate with them
    s.execute("edit.undo", json!({})).unwrap();
    assert!(psnr(&frame_rgba(&mut s, 3, 1.0).2, &slate) > 40.0);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(frame_rgba(&mut s, 3, 1.0).2, online);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn auto_relink_by_prefix_and_by_folder_search() {
    let root = tmp_dir("relink-auto");
    let (path, items) = saved_project(&root);
    let dest = root.join("Archive").join("2026");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::rename(root.join("Media"), dest.join("Media")).unwrap();
    let mut s = open(&path);
    let r = s.execute("media.autoRelink", json!({"from": root.join("Media").to_string_lossy(), "to": dest.join("Media").to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    assert!(s.execute("media.findMissing", json!({})).unwrap()["missing"].as_array().unwrap().is_empty());

    // again, this time searching a folder tree
    let mut s = open(&path);
    let r = s.execute("media.search", json!({"folder": root.to_string_lossy(), "item": items[1].0})).unwrap();
    let c = &r["results"][0]["candidates"][0];
    assert_eq!(c["identityMatch"], json!(true), "{r}");
    let r = s.execute("media.autoRelink", json!({"folder": root.to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Renamed files are found by the folder search once File Name is unticked: it looks at every media file, not only at
/// those that still have the old name, and offers the ones that pass the other checks.
#[test]
fn folder_search_finds_a_renamed_file_when_the_name_need_not_match() {
    let root = tmp_dir("relink-renamed");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::rename(media.join("a.mov"), media.join("take one.mov")).unwrap();
    std::fs::remove_file(media.join("b.mov")).unwrap();
    make_movie(&media.join("longer.mov"), DemoScene::Aurora, W, H, 30);
    std::fs::copy(media.join("take one.mov"), media.join("take one.mp4")).unwrap();
    let mut s = open(&path);
    let mut found = |extra: serde_json::Value| -> Vec<String> {
        let mut params = json!({"folder": root.to_string_lossy(), "item": items[0].0});
        params["match"] = extra;
        let r = s.execute("media.search", params).unwrap();
        r["results"][0]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| std::path::Path::new(c["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    assert!(found(serde_json::Value::Null).is_empty(), "while the name has to match there is nothing to offer");
    let only = json!({"fileName": false, "extension": true, "duration": true, "clipId": false, "mediaStart": false, "metadata": false});
    assert_eq!(found(only), ["take one.mov"]);
    // with the fingerprint check left on as well
    assert_eq!(found(json!({"fileName": false})), ["take one.mov"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Linking one renamed file finds the other renamed ones beside it by their fingerprints.
#[test]
fn relinking_one_renamed_file_finds_the_other_renamed_ones() {
    let root = tmp_dir("relink-renamed-others");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::rename(media.join("a.mov"), media.join("one.mov")).unwrap();
    std::fs::rename(media.join("b.mov"), media.join("two.mov")).unwrap();
    let link = |matching: serde_json::Value| -> usize {
        let mut s = open(&path);
        let params = json!({"item": items[0].0, "path": media.join("one.mov").to_string_lossy(), "match": matching});
        let r = s.execute("media.relink", params).unwrap();
        r["relinked"].as_array().unwrap().len()
    };
    assert_eq!(link(json!({"fileName": false})), 2, "the fingerprint tells which file is which");
    let unchecked = json!({"fileName": false, "clipId": false, "metadata": false});
    assert_eq!(link(unchecked.clone()), 2, "it does so with Clip ID unticked too");
    std::fs::remove_file(media.join("two.mov")).unwrap();
    make_movie(&media.join("three.mov"), DemoScene::OceanSunset, W, H, 12);
    assert_eq!(link(unchecked), 1, "a file that is only as long may be anything: it is left to the user");
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder with many folders and files in it: a renamed file keeps its size, so it is found without opening the rest,
/// however many there are. The other renamed files are looked for in the whole folder that was searched.
#[test]
fn a_renamed_file_is_found_among_many_files_in_nested_folders() {
    let root = tmp_dir("relink-nested");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    for n in 0..600 {
        let dir = root.join("Library").join(format!("{}", n % 12));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("other {n}.mov")), b"not this one").unwrap();
    }
    let (deep, side) = (root.join("Library").join("3").join("deep"), root.join("Library").join("7"));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::rename(media.join("a.mov"), deep.join("one.mov")).unwrap();
    std::fs::rename(media.join("b.mov"), side.join("two.mov")).unwrap();
    let mut s = open(&path);
    let by_length = json!({"fileName": false, "clipId": false, "metadata": false});
    let library = root.join("Library").to_string_lossy().into_owned();
    let r = s.execute("media.search", json!({"folder": library, "item": items[0].0, "match": by_length})).unwrap();
    let found = r["results"][0]["candidates"].as_array().unwrap();
    assert!(found.iter().any(|c| c["path"].as_str().unwrap().ends_with("one.mov")), "{r}");
    let params = json!({"item": items[0].0, "path": deep.join("one.mov").to_string_lossy(), "folder": library, "match": {"fileName": false}});
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With the extension check off, a file renamed to another extension is still looked at, and found by what is in it.
#[test]
fn a_renamed_file_with_another_extension_is_found_when_the_extension_need_not_match() {
    let root = tmp_dir("relink-renamed-ext");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::rename(media.join("a.mov"), media.join("take.dat")).unwrap();
    let mut s = open(&path);
    let matching = json!({"fileName": false, "extension": false, "clipId": false, "metadata": false});
    let r = s.execute("media.search", json!({"folder": root.to_string_lossy(), "item": items[0].0, "match": matching})).unwrap();
    let found = r["results"][0]["candidates"].as_array().unwrap();
    assert!(found.iter().any(|c| c["path"].as_str().unwrap().ends_with("take.dat") && c["ok"] == true), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A file located by hand outside the folder typed for a search brings the others back from beside it only: the
/// folder field opens nothing it was not chosen for.
#[test]
fn a_file_located_outside_the_search_folder_looks_only_beside_itself() {
    let root = tmp_dir("relink-located-elsewhere");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let (picked, other) = (root.join("Picked"), root.join("Elsewhere"));
    std::fs::create_dir_all(&picked).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::rename(media.join("a.mov"), picked.join("one.mov")).unwrap();
    std::fs::rename(media.join("b.mov"), other.join("two.mov")).unwrap();
    let mut s = open(&path);
    let params = json!({
        "item": items[0].0, "path": picked.join("one.mov").to_string_lossy(),
        "folder": other.to_string_lossy(), "match": {"fileName": false},
    });
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 1, "the other file is in a folder the pick is not in: {r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A file picked in the search folder is in it even when it is a link to a file elsewhere: the rest of the search folder
/// is still looked through for the others.
#[cfg(unix)]
#[test]
fn a_linked_file_picked_in_the_search_folder_keeps_the_whole_folder() {
    let root = tmp_dir("relink-picked-link");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let (search, outside) = (root.join("Search"), root.join("Outside"));
    std::fs::create_dir_all(search.join("day1")).unwrap();
    std::fs::create_dir_all(search.join("day2")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::rename(media.join("a.mov"), outside.join("real one.mov")).unwrap();
    std::os::unix::fs::symlink(outside.join("real one.mov"), search.join("day1").join("one.mov")).unwrap();
    std::fs::rename(media.join("b.mov"), search.join("day2").join("two.mov")).unwrap();
    let mut s = open(&path);
    let params = json!({
        "item": items[0].0, "path": search.join("day1").join("one.mov").to_string_lossy(),
        "folder": search.to_string_lossy(), "match": {"fileName": false},
    });
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "the other file is elsewhere in the search folder: {r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// With every name allowed, a file of another size is opened only when its name says it is media: an unknown kind of
/// file would be read whole to be identified.
#[test]
fn a_file_of_another_size_is_opened_only_when_named_as_media() {
    let root = tmp_dir("relink-rest-media-only");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::remove_file(media.join("a.mov")).unwrap();
    std::fs::copy(media.join("b.mov"), media.join("other.mov")).unwrap();
    std::fs::copy(media.join("b.mov"), media.join("other.dat")).unwrap();
    let mut s = open(&path);
    let matching = json!({"fileName": false, "extension": false, "clipId": false, "metadata": false, "duration": false});
    let r = s.execute("media.search", json!({"folder": media.to_string_lossy(), "item": items[0].0, "match": matching})).unwrap();
    let found: Vec<&str> = r["results"][0]["candidates"].as_array().unwrap().iter().map(|c| c["path"].as_str().unwrap()).collect();
    assert!(found.iter().any(|p| p.ends_with("other.mov")), "{r}");
    assert!(!found.iter().any(|p| p.ends_with("other.dat")), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The file system, remembering the longest single read of any file.
struct LongestRead(std::sync::Arc<std::sync::atomic::AtomicUsize>);

struct LongestReadOf(filmcraft_media::SharedReader, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl crate::Services for LongestRead {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        let opened = crate::FsServices.reader(path)?;
        Some(opened.map(|r| std::sync::Arc::new(LongestReadOf(r, self.0.clone())) as filmcraft_media::SharedReader))
    }
}

impl filmcraft_media::ByteReader for LongestReadOf {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.1.fetch_max(buf.len(), std::sync::atomic::Ordering::Relaxed);
        self.0.read_at(offset, buf)
    }
    fn modified(&self) -> Option<std::time::SystemTime> {
        self.0.modified()
    }
}

/// With the extension check off, a large file of the original's size that is not media (a disk image) is not read whole
/// to find that out.
#[test]
fn a_large_unknown_file_of_the_same_size_is_not_read_whole() {
    let root = tmp_dir("relink-large-unknown");
    let (path, items) = saved_project(&root);
    let folder = root.join("Search");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::remove_file(root.join("Media").join("a.mov")).unwrap();
    let size = crate::media_pool::PROBE_WHOLE_FILE_MAX + 1;
    std::fs::File::create(folder.join("disk.img")).unwrap().set_len(size).unwrap();
    let longest = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = open(&path);
    s.services = std::sync::Arc::new(LongestRead(longest.clone()));
    set_identity(&mut s, items[0], |id| id.size = size);
    let matching = json!({"fileName": false, "extension": false, "clipId": false});
    let r = s.execute("media.search", json!({"folder": folder.to_string_lossy(), "item": items[0].0, "match": matching})).unwrap();
    assert_eq!(r["results"][0]["candidates"], json!([]), "{r}");
    let longest = longest.load(std::sync::atomic::Ordering::Relaxed) as u64;
    assert!(longest > 0 && longest < size, "read {longest} of {size} bytes at once");
    let _ = std::fs::remove_dir_all(&root);
}

/// A video file that is all zeros (a copy cut short) is not read whole by a search nobody chose it in: what is in a video
/// file shows at its start.
#[test]
fn a_large_damaged_video_is_not_read_whole_by_a_search_for_any_name() {
    let root = tmp_dir("relink-large-damaged");
    let (path, items) = saved_project(&root);
    let folder = root.join("Search");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::remove_file(root.join("Media").join("a.mov")).unwrap();
    let size = crate::media_pool::PROBE_WHOLE_FILE_MAX + 1;
    std::fs::File::create(folder.join("cut short.mov")).unwrap().set_len(size).unwrap();
    let longest = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = open(&path);
    s.services = std::sync::Arc::new(LongestRead(longest.clone()));
    let (found, r) = searched(&mut s, &folder, items[0], &json!({"fileName": false, "clipId": false}));
    assert!(found.is_empty(), "{r}");
    let longest = longest.load(std::sync::atomic::Ordering::Relaxed) as u64;
    assert!(longest > 0 && longest < size, "read {longest} of {size} bytes at once");
    let _ = std::fs::remove_dir_all(&root);
}

/// Change the identity recorded for item `id`.
fn set_identity(s: &mut Session, id: ItemId, change: impl FnOnce(&mut filmcraft_project::MediaIdentity)) {
    let p = std::sync::Arc::make_mut(&mut s.project);
    change(p.item_mut(id).and_then(|i| i.as_media_mut()).unwrap().identity.as_mut().unwrap());
}

/// The bytes of the movie `file` with one byte of its media data changed: another file of the same size and duration.
fn same_size_other_bytes(file: &std::path::Path) -> Vec<u8> {
    let mut bytes = std::fs::read(file).unwrap();
    let data = bytes.windows(4).position(|w| w == b"mdat").unwrap();
    bytes[data + 64] ^= 1;
    bytes
}

/// A rename or a move keeps the fingerprint, so a file that only has a missing clip's size is another file: Relink Others
/// leaves it to the user, with Clip ID unticked too.
#[test]
fn a_different_file_of_the_same_size_is_not_linked_with_the_others() {
    let root = tmp_dir("relink-same-size");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let (one, take) = (media.join("one.mov"), media.join("take.mov"));
    std::fs::rename(media.join("a.mov"), &one).unwrap();
    std::fs::write(&take, same_size_other_bytes(&media.join("b.mov"))).unwrap();
    std::fs::remove_file(media.join("b.mov")).unwrap();
    let mut s = open(&path);
    let matching = json!({"fileName": false, "clipId": false});
    let r = s.execute("media.relink", json!({"item": items[0].0, "path": one.to_string_lossy(), "match": matching})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 1, "{r}");
    // Search still offers it, for the user to pick
    let r = s.execute("media.search", json!({"folder": media.to_string_lossy(), "item": items[1].0, "match": matching})).unwrap();
    let found = r["results"][0]["candidates"].as_array().unwrap();
    assert!(found.iter().any(|c| c["path"].as_str().unwrap().ends_with("take.mov") && c["ok"] == true), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A file picked by its fingerprint and replaced by another of that size before it is linked is not the one that was picked.
#[test]
fn a_file_replaced_after_it_was_picked_is_not_linked() {
    let root = tmp_dir("relink-replaced");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let (one, two) = (media.join("one.mov"), media.join("two.mov"));
    std::fs::rename(media.join("a.mov"), &one).unwrap();
    std::fs::rename(media.join("b.mov"), &two).unwrap();
    let mut s = open(&path);
    let file = two.clone();
    crate::media_pool::set_seam(&crate::relink::RENAMED_PICKED, move || std::fs::write(&file, same_size_other_bytes(&file)).unwrap());
    let params = json!({"item": items[0].0, "path": one.to_string_lossy(), "match": {"fileName": false, "clipId": false}});
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 1, "{r}");
    // the file as it is now still passes the ticked checks: only the replacement stopped it
    let params = json!({"item": items[1].0, "path": two.to_string_lossy(), "match": {"fileName": false, "clipId": false}});
    assert_eq!(s.execute("media.relink", params).unwrap()["relinked"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Of the files with a clip's fingerprint, Relink Others takes the one Search lists first: the clip's own name before a
/// copy under another name.
#[test]
fn relink_others_prefers_the_file_with_the_clips_own_name_to_a_copy() {
    let root = tmp_dir("relink-own-name-first");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let (day1, day2) = (root.join("Moved/day1"), root.join("Moved/day2"));
    std::fs::create_dir_all(&day1).unwrap();
    std::fs::create_dir_all(&day2).unwrap();
    std::fs::rename(media.join("a.mov"), day1.join("a2.mov")).unwrap();
    std::fs::copy(media.join("b.mov"), day2.join("a backup.mov")).unwrap();
    std::fs::rename(media.join("b.mov"), day2.join("b.mov")).unwrap();
    let mut s = open(&path);
    let folder = root.join("Moved").to_string_lossy().into_owned();
    let r = s.execute("media.search", json!({"folder": folder, "item": items[1].0, "match": {"fileName": false}})).unwrap();
    let first = r["results"][0]["candidates"][0]["path"].as_str().unwrap().to_string();
    assert_eq!(std::path::Path::new(&first), day2.join("b.mov"));
    let params = json!({"item": items[0].0, "path": day1.join("a2.mov").to_string_lossy(), "folder": folder, "match": {"fileName": false}});
    let r = s.execute("media.relink", params).unwrap();
    let linked = r["relinked"].as_array().unwrap().iter().find(|x| x["item"] == items[1].0).unwrap_or_else(|| panic!("{r}"));
    assert_eq!(linked["path"], json!(first));
    let _ = std::fs::remove_dir_all(&root);
}

/// The candidates `media.search` gives for `item` in `folder`, as (file name, whether it passes), and the whole answer.
fn searched(s: &mut Session, folder: &std::path::Path, item: ItemId, matching: &serde_json::Value) -> (Vec<(String, bool)>, serde_json::Value) {
    let r = s.execute("media.search", json!({"folder": folder.to_string_lossy(), "item": item.0, "match": matching})).unwrap();
    let name = |c: &serde_json::Value| std::path::Path::new(c["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned();
    let found = r["results"][0]["candidates"].as_array().unwrap().iter().map(|c| (name(c), c["ok"] == true)).collect();
    (found, r)
}

/// The error of a search that left files unopened asks for a smaller folder and gives no number of files: where the search
/// stops, it does not know how many it would still have opened.
fn assert_no_count(r: &serde_json::Value) {
    let error = r["results"][0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("choose a smaller folder") && !error.contains(|c: char| c.is_ascii_digit()), "{r}");
}

/// With File Name unticked the file that still has the clip's name is listed as before: with its problem when it fails a
/// check, beside another file that has the original's size, and in a folder with too many other files to open.
#[test]
fn a_search_for_any_name_still_lists_the_file_with_the_clips_own_name() {
    let root = tmp_dir("relink-any-name-own-name");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    let b = media.join("b.mov");
    std::fs::write(media.join("Tr4.mov"), same_size_other_bytes(&b)).unwrap();
    // tagged anew: an empty box more, the same pictures
    let mut bytes = std::fs::read(&b).unwrap();
    bytes.extend_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
    std::fs::write(&b, bytes).unwrap();
    let mut s = open(&path);

    let (found, r) = searched(&mut s, &media, items[1], &json!({"fileName": false}));
    assert_eq!(found, [("b.mov".to_string(), false)], "{r}");
    assert!(r["results"][0]["candidates"][0]["problems"][0].as_str().unwrap().contains("not the same file"), "{r}");

    let loose = json!({"fileName": false, "clipId": false});
    let (found, r) = searched(&mut s, &media, items[1], &loose);
    assert_eq!(found, [("b.mov".to_string(), true), ("Tr4.mov".to_string(), true)], "{r}");

    std::fs::remove_file(media.join("Tr4.mov")).unwrap();
    for n in 0..=crate::relink::ANY_NAME_LIMIT {
        std::fs::write(media.join(format!("other {n}.mov")), b"x").unwrap();
    }
    let (found, r) = searched(&mut s, &media, items[1], &loose);
    assert_eq!(found, [("b.mov".to_string(), true)], "{r}");
    assert!(r["results"][0]["error"].is_string(), "the other files were not looked at, and the answer says so: {r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Files of the original's size count toward the most files a search opens; the one with the fingerprint is found anyway.
#[test]
fn files_of_the_originals_size_count_toward_the_limit_but_a_fingerprint_is_found() {
    let root = tmp_dir("relink-same-size-limit");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::rename(media.join("b.mov"), media.join("two.mov")).unwrap();
    let size = std::fs::metadata(media.join("two.mov")).unwrap().len();
    for n in 0..=crate::relink::ANY_NAME_LIMIT {
        std::fs::File::create(media.join(format!("other {n}.mov"))).unwrap().set_len(size).unwrap();
    }
    let mut s = open(&path);
    let loose = json!({"fileName": false, "clipId": false});
    let (found, r) = searched(&mut s, &media, items[1], &loose);
    assert_eq!(found, [("two.mov".to_string(), true)]);
    assert_no_count(&r);
    std::fs::remove_file(media.join("two.mov")).unwrap();
    assert!(s.execute("media.search", json!({"folder": media.to_string_lossy(), "item": items[1].0, "match": loose})).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

/// Files that have to be read whole, like stills, count by their bytes, and a search stops when it has read enough of them.
/// The clip's own file does not count and is found anyway, and files read in place do not count either.
#[test]
fn a_search_for_any_name_reads_only_so_many_bytes_of_files_whole() {
    let root = tmp_dir("relink-whole-bytes");
    let (media, sounds) = (root.join("Media"), root.join("Sounds"));
    std::fs::create_dir_all(&media).unwrap();
    std::fs::create_dir_all(&sounds).unwrap();
    // three of these fit in the limit, a fourth does not
    let size = crate::relink::ANY_NAME_WHOLE_BYTES / 3;
    let of_size = |file: std::path::PathBuf, start: &[u8]| {
        std::fs::write(&file, start).unwrap();
        std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(size).unwrap();
    };
    // a picture of one pixel, with zeros after it
    let mut bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0".to_vec();
    bmp.resize(58, 0);
    of_size(media.join("photo.bmp"), &bmp);
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [media.join("photo.bmp").to_string_lossy()]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    std::fs::rename(media.join("photo.bmp"), media.join("renamed.bmp")).unwrap();
    for n in 0..3 {
        of_size(media.join(format!("other {n}.bmp")), b"");
    }
    let loose = json!({"fileName": false, "clipId": false, "extension": false});
    let own = [("renamed.bmp".to_string(), true)];
    let (found, r) = searched(&mut s, &media, item, &loose);
    assert_eq!(found, own);
    assert!(r["results"][0].get("error").is_none(), "the clip's own file does not count: {r}");

    of_size(media.join("other 3.bmp"), b"");
    let (found, r) = searched(&mut s, &media, item, &loose);
    assert_eq!(found, own);
    assert_no_count(&r);
    std::fs::remove_file(media.join("renamed.bmp")).unwrap();
    assert!(s.execute("media.search", json!({"folder": media.to_string_lossy(), "item": item.0, "match": loose})).is_err());

    let wav = crate::voiceover::write_wav_f32(&[0.0; 480], 48_000);
    for n in 0..5 {
        of_size(sounds.join(format!("sound {n}.wav")), &wav);
    }
    let (found, r) = searched(&mut s, &sounds, item, &loose);
    assert_eq!(found, []);
    assert!(r["results"][0].get("error").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A picture larger than all a search may read is left out by its size, not read first and counted afterwards. The
/// search says so, and still finds the picture beside it.
#[test]
fn a_search_for_any_name_does_not_read_a_huge_picture() {
    let root = tmp_dir("relink-huge-picture");
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    // a picture of one pixel, once as it is and once with more zeros after it than a search reads
    let mut bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0".to_vec();
    bmp.resize(58, 0);
    std::fs::write(media.join("photo.bmp"), &bmp).unwrap();
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [media.join("photo.bmp").to_string_lossy()]})).unwrap();
    let item = ItemId(r["items"][0].as_u64().unwrap());
    std::fs::remove_file(media.join("photo.bmp")).unwrap();
    std::fs::write(media.join("a huge one.bmp"), &bmp).unwrap();
    std::fs::OpenOptions::new().write(true).open(media.join("a huge one.bmp")).unwrap().set_len(crate::relink::ANY_NAME_WHOLE_BYTES * 2).unwrap();
    bmp.push(0);
    std::fs::write(media.join("small.bmp"), &bmp).unwrap();
    let (found, r) = searched(&mut s, &media, item, &json!({"fileName": false, "clipId": false, "extension": false}));
    assert_eq!(found, [("small.bmp".to_string(), true)]);
    assert_no_count(&r);
    let _ = std::fs::remove_dir_all(&root);
}

/// A file imported by its content under an extension FilmCraft does not list is found after a rename that keeps it.
#[test]
fn a_renamed_file_with_an_unlisted_extension_is_found() {
    let root = tmp_dir("relink-unlisted-ext");
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let (a, b) = (media.join("a.mov"), media.join("b.qt"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&media.join("b.mov"), DemoScene::CityNight, W, H, 12);
    std::fs::rename(media.join("b.mov"), &b).unwrap();
    assert!(!filmcraft_media::is_importable(&b));
    let (mut s, items, _) = session_with(&[&a, &b]);
    let project = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": project})).unwrap();
    drop(s);
    std::fs::rename(&a, media.join("one.mov")).unwrap();
    std::fs::rename(&b, media.join("two.qt")).unwrap();
    let mut s = open(&project);
    let (found, r) = searched(&mut s, &media, items[1], &json!({"fileName": false}));
    assert_eq!(found, [("two.qt".to_string(), true)], "{r}");
    let params = json!({"item": items[0].0, "path": media.join("one.mov").to_string_lossy(), "match": {"fileName": false}});
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The file system, counting how often each file is opened.
#[derive(Default)]
struct CountedOpens(std::sync::Mutex<std::collections::BTreeMap<String, usize>>);

impl crate::Services for CountedOpens {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        crate::FsServices.file_size(path)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
        *self.0.lock().unwrap().entry(name).or_default() += 1;
        crate::FsServices.reader(path)
    }
}

/// Many renamed files of one size: linking one opens each of the others once to identify it and once to link it, not once
/// for every missing clip.
#[test]
fn renamed_files_of_one_size_are_each_identified_once() {
    const CLIPS: usize = 8;
    let root = tmp_dir("relink-identified-once");
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    let first = media.join("clip 0.mov");
    make_movie(&first, DemoScene::Aurora, W, H, 12);
    let files: Vec<std::path::PathBuf> = (0..CLIPS).map(|n| media.join(format!("clip {n}.mov"))).collect();
    let bytes = std::fs::read(&first).unwrap();
    let data = bytes.windows(4).position(|w| w == b"mdat").unwrap();
    for (n, file) in files.iter().enumerate().skip(1) {
        let mut other = bytes.clone();
        other[data + 64] ^= n as u8;
        std::fs::write(file, other).unwrap();
    }
    let (mut s, items, _) = session_with(&files.iter().map(|f| f.as_path()).collect::<Vec<_>>());
    let project = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.save", json!({"path": project})).unwrap();
    drop(s);
    for (n, file) in files.iter().enumerate() {
        std::fs::rename(file, media.join(format!("take {n}.mov"))).unwrap();
    }
    let mut s = open(&project);
    let opens = std::sync::Arc::new(CountedOpens::default());
    s.services = opens.clone();
    let params = json!({"item": items[0].0, "path": media.join("take 0.mov").to_string_lossy(), "match": {"fileName": false}});
    let r = s.execute("media.relink", params).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), CLIPS, "{r}");
    let opens = opens.0.lock().unwrap();
    assert_eq!(opens.len(), CLIPS);
    assert!(opens.values().all(|n| *n <= 2), "{opens:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A search for every missing item gives what it found for the others when one has too many files to open, and says so
/// for that one.
#[test]
fn a_search_for_all_items_keeps_the_results_of_the_others_when_one_has_too_many_files() {
    let root = tmp_dir("relink-search-budget");
    let (path, items) = saved_project(&root);
    let media = root.join("Media");
    std::fs::rename(media.join("a.mov"), media.join("one.mov")).unwrap();
    std::fs::remove_file(media.join("b.mov")).unwrap();
    for n in 0..=crate::relink::ANY_NAME_LIMIT {
        std::fs::write(media.join(format!("other {n}.mov")), b"x").unwrap();
    }
    let mut s = open(&path);
    let mut params = json!({"folder": media.to_string_lossy(), "match": {"fileName": false, "clipId": false}});
    let r = s.execute("media.search", params.clone()).unwrap();
    let of = |id: ItemId| r["results"].as_array().unwrap().iter().find(|x| x["item"] == id.0).unwrap();
    assert_eq!(of(items[0])["candidates"].as_array().unwrap().len(), 1, "{r}");
    assert!(of(items[0]).get("error").is_none(), "{r}");
    assert_eq!(of(items[1])["candidates"], json!([]));
    assert!(of(items[1])["error"].is_string(), "{r}");
    params["item"] = json!(items[1].0);
    assert!(s.execute("media.search", params).is_err(), "a search for that item alone fails");
    let _ = std::fs::remove_dir_all(&root);
}

// An EDL line with no `* SOURCE FILE:` names its file by clip name only. Imported away from the
// file, the clip is missing like any file that isn't found: the folder search and Relink Others
// find it, and opening the project asks for it. It was made offline, which all three skip.
#[test]
fn edl_clips_named_only_by_clip_name_are_missing_not_made_offline() {
    let root = tmp_dir("relink-edl-reel");
    let media = root.join("Media");
    std::fs::create_dir_all(&media).unwrap();
    make_movie(&media.join("a.mov"), DemoScene::Aurora, W, H, 24);
    make_movie(&media.join("b.mov"), DemoScene::CityNight, W, H, 24);
    let edit = root.join("Edit");
    std::fs::create_dir_all(&edit).unwrap();
    let edl = "TITLE: CUT\nFCM: NON-DROP FRAME\n\n\
        001  A        V     C        00:00:00:00 00:00:00:12 01:00:00:00 01:00:00:12\n* FROM CLIP NAME: a.mov\n\n\
        002  B        V     C        00:00:00:00 00:00:00:12 01:00:00:12 01:00:01:00\n* FROM CLIP NAME: b.mov\n";
    std::fs::write(edit.join("cut.edl"), edl).unwrap();
    let mut s = Session::default();
    s.execute("file.import", json!({"paths": [edit.join("cut.edl").to_string_lossy()]})).unwrap();
    let m = s.execute("media.findMissing", json!({})).unwrap();
    let statuses: Vec<&str> = m["missing"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["missing", "missing"], "{m}");
    let path = root.join("p.fcproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(open(&path).offline.prompt, "opening the project asks for the missing files");

    // The EDL gives neither a duration nor a picture size, so those checks are off.
    let checks = json!({"duration": false, "metadata": false});
    let r = s.execute("media.autoRelink", json!({"folder": media.to_string_lossy(), "match": checks})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 2, "{r}");
    let mut s = open(&path);
    let (item, name) = (m["missing"][0]["item"].as_u64().unwrap(), m["missing"][0]["fileName"].as_str().unwrap());
    let r = s.execute("media.relink", json!({"item": item, "path": media.join(name).to_string_lossy(), "match": checks})).unwrap();
    assert_eq!(r["remaining"], json!([]), "relinking one finds the other in its folder: {r}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fingerprint_mismatch_is_refused_unless_forced() {
    let root = tmp_dir("relink-mismatch");
    let (path, items) = saved_project(&root);
    std::fs::remove_dir_all(root.join("Media")).unwrap();
    // same name, duration, size and rate — different pictures
    let other = root.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    make_movie(&other.join("a.mov"), DemoScene::Dunes, W, H, 12);
    let mut s = open(&path);
    let e = s.execute("media.relink", json!({"item": items[0].0, "path": other.join("a.mov").to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("not the same file"), "{e}");
    assert_eq!(s.offline.missing.len(), 2, "nothing changed");
    let r =
        s.execute("media.relink", json!({"item": items[0].0, "path": other.join("a.mov").to_string_lossy(), "force": true, "relinkOthers": false})).unwrap();
    assert_eq!(r["relinked"].as_array().unwrap().len(), 1);
    assert_eq!(r["remaining"], json!([items[1].0]));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn script_marks_follow_same_file_relink_but_block_unverified_forced_replacement() {
    let root = tmp_dir("relink-script-marks");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let script = s.execute("script.importText", json!({"name":"Script","text":"a line"})).unwrap()["item"].as_u64().unwrap();
    let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
    let take = s.execute("script.addTake", json!({"item":script,"source":items[0].0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
    s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":0})).unwrap();
    s.execute("file.save", json!({"path":path})).unwrap();

    let moved = root.join("Moved");
    std::fs::rename(root.join("Media"), &moved).unwrap();
    let mut s = open(&path);
    let same = moved.join("a.mov").to_string_lossy().into_owned();
    s.execute("media.relink", json!({"item":items[0].0,"path":same,"relinkOthers":false})).unwrap();
    let script_take =
        |session: &Session| session.project.item(ItemId(script)).unwrap().as_script().unwrap().take(filmcraft_project::ScriptTakeId(take)).unwrap().clone();
    assert_eq!(script_take(&s).marks[0].source_time.0, 0);
    assert_eq!(script_take(&s).source_identity, s.project.item(items[0]).unwrap().as_media().unwrap().identity);

    let other = root.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    make_movie(&other.join("a.mov"), DemoScene::Dunes, W, H, 12);
    let replacement = other.join("a.mov").to_string_lossy().into_owned();
    let err = s.execute("media.relink", json!({"item":items[0].0,"path":replacement,"force":true,"relinkOthers":false})).unwrap_err().to_string();
    assert!(err.contains(crate::relink::SCRIPT_MARKS_RELINK_REVIEW), "{err}");
    assert_eq!(script_take(&s).marks.len(), 1);
    assert_eq!(s.project.item(items[0]).unwrap().as_media().unwrap().media, filmcraft_project::MediaRef::File { path: same });

    // The command accepts a user's explicit same-footage assertion. The engine cannot infer
    // visual equivalence from bytes; the UI requires a separate review before sending it.
    s.execute("media.relink", json!({"item":items[0].0,"path":replacement,"force":true,"confirmScriptSameFootage":true,"relinkOthers":false})).unwrap();
    assert_eq!(script_take(&s).marks.len(), 1);
    assert_eq!(script_take(&s).source_identity, s.project.item(items[0]).unwrap().as_media().unwrap().identity);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn confirming_one_script_relink_does_not_confirm_automatically_found_sources() {
    let root = tmp_dir("relink-script-review-each-source");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let script = s.execute("script.importText", json!({"name":"Script","text":"A\nB"})).unwrap()["item"].as_u64().unwrap();
    let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
    let takes: Vec<u64> = items
        .iter()
        .zip(&lines)
        .map(|(source, line)| {
            let take = s.execute("script.addTake", json!({"item":script,"source":source.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
            s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":0})).unwrap();
            take
        })
        .collect();
    {
        let project = std::sync::Arc::make_mut(&mut s.project);
        let doc = project.item_mut(ItemId(script)).unwrap().as_script_mut().unwrap();
        for take in &takes {
            doc.take_mut(filmcraft_project::ScriptTakeId(*take)).unwrap().source_identity = None;
        }
        // An older project can have no stored identity for an automatically matched clip.
        project.item_mut(items[1]).unwrap().as_media_mut().unwrap().identity = None;
    }
    s.execute("file.save", json!({"path":path})).unwrap();
    drop(s);

    let moved = root.join("Moved");
    std::fs::rename(root.join("Media"), &moved).unwrap();
    let mut s = open(&path);
    let result = s
        .execute(
            "media.relink",
            json!({
                "item":items[0].0,
                "path":moved.join("a.mov").to_string_lossy(),
                "relinkOthers":true,
                "confirmScriptSameFootage":true
            }),
        )
        .unwrap();
    assert_eq!(result["relinked"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["remaining"], json!([items[1].0]));
    assert_eq!(result["needsReview"][0]["item"], items[1].0);
    let second = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(filmcraft_project::ScriptTakeId(takes[1])).unwrap();
    assert_eq!(second.source_identity, None);
    assert_eq!(second.marks.len(), 1);

    s.execute(
        "media.relink",
        json!({
            "item":items[1].0,
            "path":moved.join("b.mov").to_string_lossy(),
            "relinkOthers":false,
            "confirmScriptSameFootage":true
        }),
    )
    .unwrap();
    let second = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(filmcraft_project::ScriptTakeId(takes[1])).unwrap();
    assert!(second.source_identity.is_some());
    assert_eq!(second.marks.len(), 1);
    drop(s);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn auto_relink_reports_script_review_without_blocking_other_sources() {
    for folder_search in [false, true] {
        let root = tmp_dir("auto-relink-script-review");
        let (path, items) = saved_project(&root);
        let mut s = open(&path);
        let script = s.execute("script.importText", json!({"name":"Script","text":"Line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":items[0].0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":0})).unwrap();
        let take_id = filmcraft_project::ScriptTakeId(take);
        let project = std::sync::Arc::make_mut(&mut s.project);
        project.item_mut(items[0]).unwrap().as_media_mut().unwrap().identity = None;
        project.item_mut(ItemId(script)).unwrap().as_script_mut().unwrap().take_mut(take_id).unwrap().source_identity = None;
        s.execute("file.save", json!({"path":path})).unwrap();
        drop(s);
        let moved = root.join("Moved");
        std::fs::rename(root.join("Media"), &moved).unwrap();
        let mut s = open(&path);
        let original = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(take_id).unwrap().clone();
        let params = if folder_search {
            json!({"folder":moved.to_string_lossy()})
        } else {
            json!({"from":root.join("Media").to_string_lossy(),"to":moved.to_string_lossy()})
        };
        let result = s.execute("media.autoRelink", params).unwrap();
        assert_eq!(result["relinked"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["relinked"][0]["item"], items[1].0);
        assert_eq!(result["needsReview"].as_array().unwrap().len(), 1);
        assert_eq!(result["needsReview"][0]["item"], items[0].0);
        assert_eq!(result["failed"], json!([]));
        assert_eq!(result["remaining"], json!([items[0].0]));
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(take_id).unwrap(), &original);
        let path_for = |session: &Session| {
            let filmcraft_project::MediaRef::File { path } = &session.project.item(items[1]).unwrap().as_media().unwrap().media else {
                panic!("relinked media must remain file-based");
            };
            std::path::PathBuf::from(path)
        };
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(path_for(&s), root.join("Media").join("b.mov"));
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(path_for(&s), moved.join("b.mov"));
        drop(s);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn forced_relink_takes_the_new_files_properties() {
    let root = tmp_dir("relink-forced-info");
    let (path, items) = saved_project(&root);
    std::fs::remove_dir_all(root.join("Media")).unwrap();
    // same name, different pictures and a different size
    let other = root.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    make_movie(&other.join("a.mov"), DemoScene::Dunes, W * 2, H * 2, 12);
    let mut s = open(&path);
    s.execute("media.relink", json!({"item": items[0].0, "path": other.join("a.mov").to_string_lossy(), "force": true, "relinkOthers": false})).unwrap();
    let width = s.project.item(items[0]).and_then(|i| i.as_media()).and_then(|m| m.info.video.as_ref().map(|v| v.width));
    assert_eq!(width, Some(W * 2), "the item describes the replacement file");
    let _ = std::fs::remove_dir_all(&root);
}

/// A relink between two files of different sizes: a clip cut on a half-size proxy is linked to its
/// full-size original. The Motion anchor (source pixels) keeps its spot in the picture, keyframes
/// too, so the picture stays centred instead of moving right and down by half the proxy's size.
/// Position and Scale are untouched.
#[test]
fn relinking_to_another_frame_size_keeps_the_anchor_on_the_same_spot_of_the_picture() {
    use filmcraft_geom::Vec2;
    use filmcraft_project::{Keyframe, ParamValue};
    let root = tmp_dir("relink-anchor-size");
    std::fs::create_dir_all(root.join("proxy")).unwrap();
    std::fs::create_dir_all(root.join("original")).unwrap();
    let (proxy, original) = (root.join("proxy/a.mov"), root.join("original/a.mov"));
    make_movie(&proxy, DemoScene::Aurora, W, H, 12);
    make_movie(&original, DemoScene::Aurora, W * 2, H * 2, 12);
    let (mut s, items, seq) = session_with(&[&proxy]);
    let motion = |s: &Session| s.project.sequence(seq).unwrap().video_tracks[0].items[0].effect("motion").unwrap().clone();
    let anchor = |s: &Session| {
        let m = motion(s);
        let p = m.param("anchor").unwrap();
        (p.value.as_vec2().unwrap(), p.keyframes.iter().map(|k| k.value.as_vec2().unwrap()).collect::<Vec<_>>())
    };
    // an animated anchor: the centre, then a point of the user's own
    let mut p = (*s.project).clone();
    let clip = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    let a = clip.effect_mut("motion").unwrap().param_mut("anchor").unwrap();
    a.keyframes = vec![
        Keyframe::new(filmcraft_time::Tick::ZERO, ParamValue::Vec2(Vec2::new(80.0, 45.0))),
        Keyframe::new(filmcraft_time::FrameRate::FPS_24.tick_of(6), ParamValue::Vec2(Vec2::new(40.0, 30.0))),
    ];
    s.project = std::sync::Arc::new(p);
    let before = motion(&s);
    assert_eq!(anchor(&s), (Vec2::new(80.0, 45.0), vec![Vec2::new(80.0, 45.0), Vec2::new(40.0, 30.0)]));
    s.execute("media.relink", json!({"item": items[0].0, "path": original.to_string_lossy(), "force": true, "alignTimecode": true})).unwrap();
    assert_eq!(s.project.source_size(items[0]), Some((W * 2, H * 2)));
    assert_eq!(anchor(&s), (Vec2::new(160.0, 90.0), vec![Vec2::new(160.0, 90.0), Vec2::new(80.0, 60.0)]), "the same spots of the bigger picture");
    let after = motion(&s);
    for k in ["position", "scale", "rotation"] {
        assert_eq!(after.param(k).map(|p| &p.value), before.param(k).map(|p| &p.value), "{k} does not depend on the source size");
    }
    // one undo step takes the link and the anchor back together
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.source_size(items[0]), Some((W, H)));
    assert_eq!(anchor(&s), (Vec2::new(80.0, 45.0), vec![Vec2::new(80.0, 45.0), Vec2::new(40.0, 30.0)]));
    let _ = std::fs::remove_dir_all(&root);
}

/// A replacement that changes the aspect ratio scales the anchor by each axis on its own, in a clip
/// of the item and in a clip of its subclip in another sequence, keyframes too; undo brings every
/// animated value back.
#[test]
fn relinking_to_another_aspect_ratio_scales_the_anchor_per_axis_through_subclips_and_undoes() {
    use filmcraft_geom::Vec2;
    use filmcraft_project::{Keyframe, ParamValue, TrackKind};
    let root = tmp_dir("relink-anchor-aspect");
    std::fs::create_dir_all(root.join("proxy")).unwrap();
    std::fs::create_dir_all(root.join("original")).unwrap();
    let (proxy, original) = (root.join("proxy/a.mov"), root.join("original/a.mov"));
    // 160×96 to 320×144: twice as wide, one and a half times as tall
    make_movie(&proxy, DemoScene::Aurora, 160, 96, 12);
    make_movie(&original, DemoScene::Aurora, 320, 144, 12);
    let (mut s, items, seq) = session_with(&[&proxy]);
    let r = s.execute("clip.makeSubclip", json!({"item": items[0].0, "startFrame": 2, "endFrame": 8})).unwrap();
    let subclip = ItemId(r["item"].as_u64().unwrap());
    let rate = FrameRate::FPS_24;
    let mut p = (*s.project).clone();
    let other = p.new_sequence("Other", filmcraft_project::SequenceSettings { width: 160, height: 96, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, p.item(subclip).unwrap().duration());
    let clip = p.make_track_item(subclip, TrackKind::Video, filmcraft_time::Tick::ZERO, range, rate).unwrap();
    p.sequence_mut(other).unwrap().video_tracks[0].items.push(clip);
    // both clips get an animated anchor: the centre, then a point of the user's own
    let animated = vec![Vec2::new(80.0, 48.0), Vec2::new(40.0, 32.0)];
    for q in [seq, other] {
        let a = p.sequence_mut(q).unwrap().video_tracks[0].items[0].effect_mut("motion").unwrap().param_mut("anchor").unwrap();
        a.value = ParamValue::Vec2(animated[0]);
        a.keyframes = animated.iter().zip([0, 6]).map(|(v, f)| Keyframe::new(rate.tick_of(f), ParamValue::Vec2(*v))).collect();
    }
    s.project = std::sync::Arc::new(p);
    let anchors = |s: &Session| -> Vec<(Vec2, Vec<Vec2>)> {
        [seq, other]
            .iter()
            .map(|q| {
                let clip = &s.project.sequence(*q).unwrap().video_tracks[0].items[0];
                let a = clip.effect("motion").unwrap().param("anchor").unwrap();
                (a.value.as_vec2().unwrap(), a.keyframes.iter().map(|k| k.value.as_vec2().unwrap()).collect())
            })
            .collect()
    };
    let before = anchors(&s);
    assert_eq!(before, vec![(animated[0], animated.clone()); 2]);
    s.execute("media.relink", json!({"item": items[0].0, "path": original.to_string_lossy(), "force": true})).unwrap();
    assert_eq!(s.project.source_size(items[0]), Some((320, 144)));
    let scaled = vec![Vec2::new(160.0, 72.0), Vec2::new(80.0, 48.0)];
    assert_eq!(anchors(&s), vec![(scaled[0], scaled.clone()); 2], "x scaled by 2 and y by 1.5, in the item's clip and the subclip's");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.source_size(items[0]), Some((160, 96)));
    assert_eq!(anchors(&s), before, "undo brings back every animated value");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn make_offline_shows_the_slate_until_relinked() {
    let root = tmp_dir("relink-offline");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let online = frame_rgba(&mut s, 3, 1.0);
    s.execute("project.select", json!({"items": [items[0].0]})).unwrap();
    s.execute("media.makeOffline", json!({})).unwrap();
    let (w, h, px) = frame_rgba(&mut s, 3, 1.0);
    assert!(psnr(&px, &slate_rgba8(w, h, "a.mov", OfflineReason::MadeOffline)) > 40.0);
    let st = s.execute("media.status", json!({"item": items[0].0})).unwrap();
    assert_eq!(st[0]["status"], json!("offline"));
    assert!(root.join("Media/a.mov").exists(), "media stays on disk by default");
    let a = root.join("Media/a.mov").to_string_lossy().into_owned();
    s.execute("media.relink", json!({"item": items[0].0, "path": a})).unwrap();
    assert_eq!(frame_rgba(&mut s, 3, 1.0), online);
    let _ = std::fs::remove_dir_all(&root);
}

/// An `item` / `items` that is given but is not an item id is refused: it never takes the Project
/// panel's selection offline, nor deletes the selection's files.
#[test]
fn make_offline_refuses_an_unreadable_item_instead_of_using_the_selection() {
    let root = tmp_dir("relink-offline-unreadable");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    s.execute("project.select", json!({"items": [items[0].0]})).unwrap();
    let selected = items[0].0;
    for bad in [json!({"item": [selected]}), json!({"item": selected.to_string()}), json!({"items": selected}), json!({"items": []})] {
        let mut p = bad.clone();
        p["deleteFiles"] = json!(true);
        let e = s.execute("media.makeOffline", p).unwrap_err().to_string();
        assert!(e.contains("`item"), "{bad}: the error names the key: {e}");
        let st = s.execute("media.status", json!({"item": selected})).unwrap();
        assert_ne!(st[0]["status"], json!("offline"), "{bad} took the selection offline");
        assert!(root.join("Media/a.mov").exists(), "{bad} deleted the selection's media");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn relink_search_does_not_follow_directory_symlinks() {
    use std::os::unix::fs::symlink;

    let root = tmp_dir("relink-no-symlink-walk");
    let inside = root.join("inside");
    let outside = root.join("outside");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(inside.join("kept.mov"), b"kept").unwrap();
    std::fs::write(outside.join("outside.mov"), b"outside").unwrap();
    symlink(&outside, inside.join("loop")).unwrap();
    symlink(outside.join("outside.mov"), inside.join("linked.mov")).unwrap();

    let index = crate::relink::index_folder(&inside, 20_000);
    assert!(index.contains_key("kept.mov"));
    assert!(!index.contains_key("outside.mov"));
    // a symlinked file is still media the user can relink to
    assert!(index.contains_key("linked.mov"));
    let _ = std::fs::remove_dir_all(&root);
}

// Regression test for issue #110: after `file.import` re-imports a file at a path the project
// already listed as offline, `s.offline.missing` must drop that item so the slate and the
// "Media missing" badge clear without reopening the project. Before the fix (the patch in
// `file.import` that calls `crate::relink::refresh(s)`), the slate stayed stale until reopen
// or per-item relink.
#[test]
fn reimport_clears_offline_list_after_path_resolves() {
    let root = tmp_dir("relink-reimport");
    let (path, items) = saved_project(&root);
    let a = root.join("Media/a.mov");

    // Delete a.mov so the saved project now points at a missing file, then reopen:
    // `on_open` → `refresh` → `scan` registers items[0] as missing.
    let online = frame_rgba(&mut open(&path), 3, 1.0);
    std::fs::remove_file(&a).unwrap();
    let mut s = open(&path);
    assert!(s.offline.missing.contains(&items[0]), "setup: a.mov missing on reopen");
    assert_ne!(frame_rgba(&mut s, 3, 1.0), online, "setup: the slate shows while a.mov is missing");

    // Recreate the file at the exact path the project stores, then import. `file.import`
    // must drop items[0] from `s.offline.missing`. Without the fix, the entry stays stale
    // and the user has to reopen or `media.relink` each item.
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    s.execute("file.import", json!({"paths": [a.to_string_lossy()]})).unwrap();
    assert!(!s.offline.missing.contains(&items[0]), "issue #110 — file.import did not refresh s.offline.missing (still contains {:?})", s.offline.missing);
    assert_eq!(s.execute("media.findMissing", json!({})).unwrap()["missing"].as_array().unwrap().len(), 0);
    // and the monitors show the file again, not the cached slate
    assert_eq!(frame_rgba(&mut s, 3, 1.0), online);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn explicit_folder_remaps_normalize_both_prefixes_and_respect_boundaries() {
    assert_eq!(apply_remap(r"C:\shoot\Media\a.mov", r"C:\shoot\Media\", r"D:\archive\Media\"), Some("D:/archive/Media/a.mov".into()));
    assert_eq!(apply_remap("C:/shoot/Media/a.mov", r"C:\shoot\Media", r"D:\archive\Media"), Some("D:/archive/Media/a.mov".into()));
    assert_eq!(apply_remap("C:/shoot/Media2/a.mov", r"C:\shoot\Media", r"D:\archive\Media"), None);
}

/// #1054: an export (or a rendered frame) that draws the offline slate names the offline items it
/// used, with their status, so a headless caller can tell placeholder frames from real ones. Media
/// outside the exported range is not reported.
#[test]
fn export_names_the_offline_media_it_rendered() {
    let root = tmp_dir("relink-export-offline");
    let (path, items) = saved_project(&root);
    let out = |name: &str| root.join(name).to_string_lossy().into_owned();
    let mut s = open(&path);
    let r = s
        .execute("file.exportMedia", json!({"path": out("on.png"), "format": "png", "range": "custom", "startSeconds": 0, "endSeconds": 0.05, "wait": true}))
        .unwrap();
    assert_eq!(r["offlineMedia"], json!([]), "{r}");
    std::fs::remove_file(root.join("Media/a.mov")).unwrap();
    let mut s = open(&path);
    // b.mov (frames 12..24) is still there
    let r = s
        .execute("file.exportMedia", json!({"path": out("b.png"), "format": "png", "range": "custom", "startSeconds": 0.6, "endSeconds": 0.65, "wait": true}))
        .unwrap();
    assert_eq!(r["offlineMedia"], json!([]), "{r}");
    let r = s.execute("file.exportMedia", json!({"path": out("all.wav"), "format": "wav", "wait": true})).unwrap();
    let off = r["offlineMedia"].as_array().unwrap();
    assert_eq!(off.len(), 1, "{r}");
    assert_eq!(off[0]["item"], json!(items[0].0));
    assert_eq!(off[0]["name"], json!("a.mov"));
    assert_eq!(off[0]["status"], json!("missing"));
    assert!(off[0]["path"].as_str().unwrap().ends_with("a.mov"), "{r}");
    // made offline on purpose
    s.execute("media.makeOffline", json!({"items": [items[1].0]})).unwrap();
    let r = s
        .execute("file.exportMedia", json!({"path": out("b2.png"), "format": "png", "range": "custom", "startSeconds": 0.6, "endSeconds": 0.65, "wait": true}))
        .unwrap();
    assert_eq!(
        r["offlineMedia"].as_array().map(|a| a.iter().map(|o| (o["item"].clone(), o["status"].clone())).collect::<Vec<_>>()),
        Some(vec![(json!(items[1].0), json!("offline"))]),
        "{r}"
    );
    // the queue reports it per item
    let r = s
        .execute(
            "export.queue.add",
            json!({"path": out("q.png"), "format": "png", "range": "custom", "startSeconds": 0.6, "endSeconds": 0.65, "start": true, "wait": true}),
        )
        .unwrap();
    assert_eq!(r["items"][0]["offlineMedia"][0]["status"], json!("offline"), "{r}");
    // one rendered frame
    let (_, off) = s.try_render_program_with_offline_at(0.5, s.sequence_rate().tick_of(3)).unwrap();
    assert_eq!(off.iter().map(|o| (o.item, o.status)).collect::<Vec<_>>(), [(items[0].0, "missing")]);
    let (_, off) = s.try_render_program_with_offline_at(0.5, s.sequence_rate().tick_of(30)).unwrap();
    assert!(off.is_empty(), "nothing on the timeline there: {off:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// #1054: `jobs.list` carries an export job's `offlineMedia`, for callers that poll the job (the
/// bridge and MCP long exports) instead of waiting in `file.exportMedia`.
#[test]
fn jobs_list_reports_an_exports_offline_media() {
    let root = tmp_dir("relink-jobs-offline");
    let (path, items) = saved_project(&root);
    std::fs::remove_file(root.join("Media/b.mov")).unwrap();
    let mut s = open(&path);
    let out = root.join("all.wav").to_string_lossy().into_owned();
    let job = s.execute("file.exportMedia", json!({"path": out, "format": "wav", "wait": true})).unwrap()["job"].clone();
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    let j = jobs.as_array().unwrap().iter().find(|j| j["id"] == job).unwrap();
    assert_eq!(j["offlineMedia"][0]["item"], json!(items[1].0), "{j}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deleting_bin_keeps_subclip_source_but_removes_unused_media() {
    let root = tmp_dir("delete-bin-used-media");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let p = std::sync::Arc::make_mut(&mut s.project);
    let seq = s.state.active_sequence.unwrap();
    let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, p.item(items[0]).unwrap().duration());
    let sub =
        p.add_item("Subclip", filmcraft_project::Label::Iris, filmcraft_project::ItemKind::Subclip { parent: items[0], range, restrict_trims: false }, None);
    for track in p.sequence_mut(seq).unwrap().all_tracks_mut() {
        track.items.retain(|clip| clip.item != items[1]);
        for clip in &mut track.items {
            clip.item = sub;
        }
    }
    let bin = p.add_bin("Sources", None);
    p.move_to_bin(&items, Some(bin)).unwrap();
    let before = s.active_sequence().unwrap().clone();
    s.execute("project.delete", json!({"items": [bin.0, items[0].0, bin.0]})).unwrap();
    assert_eq!(s.active_sequence().unwrap(), &before);
    assert!(s.project.root.find_bin(bin).is_none());
    assert!(s.project.item(items[0]).unwrap().as_media().unwrap().offline);
    assert!(s.project.item(items[1]).is_none());
    assert!(s.project.resolve_media(sub).unwrap().1.offline);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(items[0]), Some(bin));
    assert!(s.project.item(items[1]).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn deleting_sequence_and_its_media_does_not_keep_an_unused_source() {
    let root = tmp_dir("delete-sequence-and-media");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let seq = s.state.active_sequence.unwrap();
    s.execute("project.delete", json!({"items": [seq.0, items[0].0]})).unwrap();
    assert!(s.project.item(seq).is_none());
    assert!(s.project.item(items[0]).is_none());
    assert!(s.project.item(items[1]).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn deleting_subclip_and_source_does_not_keep_an_unused_source() {
    let root = tmp_dir("delete-subclip-and-source");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let seq = s.state.active_sequence.unwrap();
    let p = std::sync::Arc::make_mut(&mut s.project);
    let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, p.item(items[0]).unwrap().duration());
    let sub =
        p.add_item("Subclip", filmcraft_project::Label::Iris, filmcraft_project::ItemKind::Subclip { parent: items[0], range, restrict_trims: false }, None);
    for t in p.sequence_mut(seq).unwrap().all_tracks_mut() {
        for c in &mut t.items {
            if c.item == items[0] {
                c.item = sub;
            }
        }
    }
    s.execute("project.delete", json!({"items": [sub.0, items[0].0]})).unwrap();
    assert!(s.project.item(sub).is_none());
    assert!(s.project.item(items[0]).is_none(), "a removed timeline subclip must not retain its unused source");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn deleting_bin_preserves_intermediate_subclip_needed_by_surviving_clip() {
    let root = tmp_dir("delete-intermediate-subclip");
    let (path, items) = saved_project(&root);
    let mut s = open(&path);
    let seq = s.state.active_sequence.unwrap();
    let p = std::sync::Arc::make_mut(&mut s.project);
    let range = filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, p.item(items[0]).unwrap().duration());
    let parent =
        p.add_item("Parent", filmcraft_project::Label::Iris, filmcraft_project::ItemKind::Subclip { parent: items[0], range, restrict_trims: false }, None);
    let outer = p.add_item("Outer", filmcraft_project::Label::Iris, filmcraft_project::ItemKind::Subclip { parent, range, restrict_trims: false }, None);
    for t in p.sequence_mut(seq).unwrap().all_tracks_mut() {
        for c in &mut t.items {
            if c.item == items[0] {
                c.item = outer;
            }
        }
    }
    let bin = p.add_bin("Sources", None);
    p.move_to_bin(&[items[0], parent], Some(bin)).unwrap();
    let before = s.active_sequence().unwrap().clone();
    s.execute("project.delete", json!({"items": [bin.0]})).unwrap();
    assert_eq!(s.active_sequence().unwrap(), &before);
    assert!(s.project.resolve_media(outer).is_some(), "the surviving nested subclip must still resolve");
    assert!(s.project.resolve_media(outer).unwrap().1.offline);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(parent), Some(bin));
    let _ = std::fs::remove_dir_all(root);
}

/// Point item `id` at `path` the way a project file from someone else could.
fn set_media_path(s: &mut Session, id: ItemId, path: &str) {
    let p = std::sync::Arc::make_mut(&mut s.project);
    let m = p.item_mut(id).and_then(|i| i.as_media_mut()).unwrap();
    m.media = filmcraft_project::MediaRef::File { path: path.to_string() };
}

// #2782: Make Offline ▸ delete removed whatever file an item's path named.
#[test]
fn make_offline_delete_only_removes_the_media_the_item_was_linked_to() {
    let root = tmp_dir("relink-delete-guard");
    let a = root.join("a.mov");
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    let (mut s, items, _) = session_with(&[&a]);
    let notes = root.join("notes.txt");
    std::fs::write(&notes, b"keep me").unwrap();
    let other = root.join("other.mov");
    make_movie(&other, DemoScene::CityNight, W, H, 12);
    let dir = root.join("folder.mov");
    std::fs::create_dir_all(&dir).unwrap();

    // not media, a different take under the same kind of name, and a folder: all survive
    for victim in [&notes, &other, &dir] {
        set_media_path(&mut s, items[0], &victim.to_string_lossy());
        let r = s.execute("media.makeOffline", json!({"items": [items[0].0], "deleteFiles": true})).unwrap();
        assert_eq!(r["deleted"], json!([]), "{victim:?}");
        assert!(victim.exists(), "{victim:?} was deleted");
    }
    // an item with no recorded identity (a placeholder, an older project) never deletes anything
    set_media_path(&mut s, items[0], &a.to_string_lossy());
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).and_then(|i| i.as_media_mut()).unwrap().identity = None;
    let r = s.execute("media.makeOffline", json!({"items": [items[0].0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"], json!([]), "{r}");
    assert!(a.exists(), "a file with no recorded identity was deleted");
    // the file the item was imported from is deleted
    let id_a = crate::relink::identity_of(&*s.services, &a.to_string_lossy()).unwrap();
    std::sync::Arc::make_mut(&mut s.project).item_mut(items[0]).and_then(|i| i.as_media_mut()).unwrap().identity = Some(id_a);
    set_media_path(&mut s, items[0], &a.to_string_lossy());
    let r = s.execute("media.makeOffline", json!({"items": [items[0].0], "deleteFiles": true})).unwrap();
    assert_eq!(r["deleted"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!a.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// Make Offline lets go of the source the pool holds for each of its items at the moment the flag
/// moves, before any view asks for a slate: the command may go on to delete the file itself (an
/// open handle would stop that on Windows), and the file may change unseen while its media is
/// offline, so a source held across the flag change is one no later online read would trust.
#[test]
fn make_offline_lets_go_of_the_sources_of_its_items_at_once() {
    let root = tmp_dir("make-offline-let-go");
    let (a, b) = (root.join("a.mov"), root.join("b.mov"));
    make_movie(&a, DemoScene::Aurora, W, H, 12);
    make_movie(&b, DemoScene::CityNight, W, H, 12);
    let (mut s, items, _) = session_with(&[&a, &b]);
    assert!(
        s.media.cached(items[0]).is_some() && s.media.cached(items[1]).is_some(),
        "the premise: an import leaves the pool holding the file it opened for each item"
    );
    s.execute("media.makeOffline", json!({"items": [items[0].0, items[1].0]})).unwrap();
    assert!(
        s.media.cached(items[0]).is_none() && s.media.cached(items[1]).is_none(),
        "the flag change let go of both sources, before any view asks for either slate"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn new_offline_file_keeps_only_the_file_name() {
    let mut s = Session::default();
    for (given, want) in [
        ("/etc/passwd", "passwd"),
        ("..\\..\\x\\y.mov", "y.mov"),
        ("clip.mov", "clip.mov"),
        ("C:target.mov", "target.mov"),
        ("C:", "Offline.mov"),
        ("/", "Offline.mov"),
        ("..", "Offline.mov"),
    ] {
        let r = s.execute("file.newOfflineFile", json!({"fileName": given})).unwrap();
        let id = ItemId(r["item"].as_u64().unwrap());
        let m = s.project.item(id).unwrap().as_media().unwrap();
        assert_eq!(m.media, filmcraft_project::MediaRef::File { path: want.to_string() }, "{given}");
    }
}

// Offline All must be saved with the project: reopening it should not ask for the files again
// (Premiere behaves this way). It used to only close the dialog, so every open asked again.
#[test]
fn offline_all_is_saved_and_reopening_does_not_ask_again() {
    let root = tmp_dir("relink-offline-all");
    let (path, items) = saved_project(&root);
    std::fs::remove_dir_all(root.join("Media")).unwrap();
    let mut s = open(&path);
    assert!(s.offline.prompt, "setup: missing media asks");
    s.execute("media.offlineAll", json!({})).unwrap();
    assert!(!s.offline.prompt);
    assert!(items.iter().all(|i| s.project.item(*i).unwrap().as_media().unwrap().offline));
    s.execute("file.save", json!({})).unwrap();

    let s = open(&path);
    assert!(!s.offline.prompt, "reopening after Offline All must not show Link Media again");
    assert_eq!(s.offline.missing.len(), 2, "File ▸ Link Media… still lists them");

    // media that goes missing later still asks on the next open
    let mut s = open(&path);
    s.edit("relink b", |p, _| {
        let m = p.item_mut(items[1]).unwrap().as_media_mut().unwrap();
        m.offline = false;
        Ok(())
    })
    .unwrap();
    s.execute("file.save", json!({})).unwrap();
    assert!(open(&path).offline.prompt, "newly missing media asks again");
    let _ = std::fs::remove_dir_all(&root);
}

/// The first video clip of the active sequence: (its media item, its source in-point).
fn first_clip(s: &Session) -> (ItemId, filmcraft_time::Tick) {
    let seq = s.project.sequence(s.state.active_sequence.unwrap()).unwrap();
    let ti = &seq.video_tracks[0].items[0];
    (ti.item, ti.source_in)
}

// An EDL's source times are timecodes. Imported next to its media, a clip lands on the file's
// own time. Imported elsewhere and relinked with Align Timecode, it kept the timecode as media
// time, so it showed the file's last frame.
#[test]
fn edl_media_relinked_with_align_timecode_lands_where_import_puts_it() {
    // The EDL is read at 24 fps. Its file runs at 24 fps, or at 25, where each timecode counts in
    // its own file's frames.
    for (fps, rate) in [(24, FrameRate::FPS_24), (25, FrameRate::FPS_25)] {
        edl_media_relinked_at(fps, rate);
    }
}

/// `A001.mxf` in `media`, `scale` times the tests' size, 2 s at `fps` from 01:00:00:00.
fn edl_media(media: &std::path::Path, scale: u32, fps: i64, rate: FrameRate) -> std::path::PathBuf {
    std::fs::create_dir_all(media).unwrap();
    let file = media.join("A001.mxf");
    make_movie_at(&file, DemoScene::Aurora, scale * W, scale * H, rate, 2 * fps, 3600 * fps);
    file
}

/// An EDL cutting in at 01:00:01:00, one second into `A001.mxf`, written to `dir` and imported into
/// a new session reading files through `services`; with what the import answered.
fn import_edl(dir: &std::path::Path, services: std::sync::Arc<dyn crate::Services>) -> (Session, serde_json::Value) {
    let edl = "TITLE: CUT\nFCM: NON-DROP FRAME\n\n001  A001     V     C        01:00:01:00 01:00:01:12 01:00:00:00 01:00:00:12\n* FROM CLIP NAME: A001.mxf\n";
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("cut.edl"), edl).unwrap();
    let mut s = Session { services, ..Session::default() };
    let r = s.execute("file.import", json!({"paths": [dir.join("cut.edl").to_string_lossy()]})).unwrap();
    (s, r)
}

fn edl_media_relinked_at(fps: i64, rate: FrameRate) {
    let root = tmp_dir(&format!("relink-edl-timecode-{fps}"));
    let media = root.join("Media");
    let file = edl_media(&media, 1, fps, rate);
    let import = |dir: &std::path::Path| import_edl(dir, std::sync::Arc::new(crate::FsServices)).0;

    let mut next_to_media = import(&media);
    assert_eq!(first_clip(&next_to_media).1, FrameRate::FPS_24.tick_of(24), "one second into the {fps} fps file");

    let mut s = import(&root.join("Edit"));
    let (item, _) = first_clip(&s);
    let m = s.execute("media.findMissing", json!({})).unwrap();
    assert_eq!(m["missing"][0]["item"], json!(item.0), "setup: the media is not next to the EDL: {m}");
    // The EDL gives neither a duration nor a picture size, so those checks are off.
    let r = s
        .execute(
            "media.relink",
            json!({"item": item.0, "path": file.to_string_lossy(), "alignTimecode": true, "match": {"duration": false, "metadata": false}}),
        )
        .unwrap();
    assert_eq!(r["remaining"], json!([]), "{r}");
    assert_eq!(first_clip(&s).1, first_clip(&next_to_media).1, "{fps} fps");
    assert_eq!(frame_rgba(&mut s, 6, 1.0).2, frame_rgba(&mut next_to_media, 6, 1.0).2, "same picture at {fps} fps");
    let _ = std::fs::remove_dir_all(&root);
}

/// The file system, with reads of a file's first MiB, where its identity starts, still loading (the
/// browser fetching them); every other read is served.
struct IdentityLoading;

impl crate::Services for IdentityLoading {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        let opened = crate::FsServices.reader(path)?;
        Some(opened.map(|r| std::sync::Arc::new(HeadLoading(r)) as filmcraft_media::SharedReader))
    }
}

struct HeadLoading(filmcraft_media::SharedReader);

impl filmcraft_media::ByteReader for HeadLoading {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        if offset == 0 && buf.len() == crate::relink::FINGERPRINT_SPAN {
            return Err(filmcraft_media::pending::would_block());
        }
        self.0.read_at(offset, buf)
    }
    fn modified(&self) -> Option<std::time::SystemTime> {
        self.0.modified()
    }
}

/// An EDL's media file whose identity is still loading when the EDL is imported (the browser) is
/// linked as one whose identity reads: online, with its own info, and the EDL's timecode on the
/// file's own time. Its identity is unknown until the file is next read.
#[test]
fn edl_media_whose_identity_is_still_loading_is_linked() {
    let root = tempfile::tempdir().unwrap();
    let media = root.path().join("Media");
    let file = edl_media(&media, 4, 24, FrameRate::FPS_24);
    let size = std::fs::metadata(&file).unwrap().len();
    assert!(size > 2 * crate::relink::FINGERPRINT_SPAN as u64, "the identity reads a whole first MiB: {size} bytes");
    let _ = filmcraft_media::pending::take();
    let (s, r) = import_edl(&media, std::sync::Arc::new(IdentityLoading));
    assert!(filmcraft_media::pending::take(), "the identity's read was still loading");
    let document = &r["documents"][0];
    assert_eq!((&document["linkedMedia"], &document["offlineMedia"]), (&json!(1), &json!([])), "{r}");
    let (item, source_in) = first_clip(&s);
    assert_eq!(source_in, FrameRate::FPS_24.tick_of(24), "one second into the file, on its own time");
    let m = s.project.item(item).unwrap().as_media().unwrap();
    assert!(!m.offline, "online");
    assert_eq!(m.info.video.as_ref().map(|v| v.width), Some(4 * W), "the file's own info");
    assert_eq!(m.identity, None, "its identity unknown");
    assert_eq!(m.last_read.as_ref().map(|read| read.identity), Some(None), "in its record too");
}

/// An interchange import's read of a media file is the latest at its path too: the list imported
/// again once its file was written over, a history change makes the proxy of the clip imported
/// before stale.
#[test]
fn an_edl_imported_again_over_its_file_written_over_is_the_latest_read_of_it() {
    let root = tempfile::tempdir().unwrap();
    let media = root.path().join("Media");
    let file = edl_media(&media, 1, 24, FrameRate::FPS_24);
    let (mut s, _) = import_edl(&media, std::sync::Arc::new(crate::FsServices));
    let (item, _) = first_clip(&s);
    let proxy = media.join("proxy.mov");
    make_movie_at(&proxy, DemoScene::Plasma, W / 4, H / 4, FrameRate::FPS_24, 48, 3600 * 24);
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    let stale = |s: &mut Session| s.execute("media.status", json!({"item": item.0})).unwrap()[0]["proxy"]["stale"].as_bool().unwrap();
    assert!(!stale(&mut s));
    let other = root.path().join("other.mxf");
    make_movie_at(&other, DemoScene::CityNight, W, H, FrameRate::FPS_24, 48, 3600 * 24);
    std::fs::rename(&other, &file).unwrap();
    s.execute("file.import", json!({"paths": [media.join("cut.edl").to_string_lossy()]})).unwrap();
    s.undo().unwrap();
    assert!(stale(&mut s), "the list imported again read another file at the clip's path");
}
