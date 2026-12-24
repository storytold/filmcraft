//! Tests of the Media Browser (`media_browser`) against a fake filesystem: listing, file-type
//! filter, navigation history, Favorites, recent directories, import and Open in Source Monitor.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::media_browser::{self, DirEntry, Volume, VolumeKind};
use crate::{Services, Session};

/// An in-memory filesystem: directories and files (with bytes).
#[derive(Default)]
struct FakeFs {
    dirs: Vec<String>,
    /// Folders that are listed in their parent but cannot be listed themselves.
    denied: Vec<String>,
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Files whose reads are still loading (deferred).
    deferred: Mutex<Vec<String>>,
}

impl FakeFs {
    fn new() -> Self {
        let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
        let mut files = BTreeMap::new();
        for f in ["/home/me/Movies/b-roll.wav", "/home/me/Movies/A-interview.wav", "/home/me/Movies/notes.txt", "/home/me/Movies/.hidden.wav"] {
            files.insert(f.to_string(), wav.clone());
        }
        for f in [
            "/home/me/Movies/shot_0001.png",
            "/home/me/Movies/shot_0002.png",
            "/home/me/Movies/edit.edl",
            "/home/me/Movies/subs.srt",
            "/home/me/Movies/clip.mov",
            "/home/me/Movies/CLIP.MOV",
        ] {
            files.insert(f.to_string(), vec![0; 16]);
        }
        files.insert("/Volumes/Card/DCIM/take1.wav".into(), wav);
        FakeFs {
            dirs: ["/", "/home", "/home/me", "/home/me/Movies", "/home/me/Movies/Selects", "/Volumes", "/Volumes/Card", "/Volumes/Card/DCIM"]
                .iter()
                .map(|d| d.to_string())
                .collect(),
            denied: Vec::new(),
            files: Mutex::new(files),
            deferred: Mutex::new(Vec::new()),
        }
    }
}

impl Services for FakeFs {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if self.deferred.lock().unwrap().iter().any(|p| p == path) {
            return Err(filmcraft_media::pending::would_block());
        }
        self.files.lock().unwrap().get(path).cloned().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, path.to_string()))
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.lock().unwrap().insert(path.into(), data.to_vec());
        Ok(())
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.read_file(path).map(|b| b.len() as u64)
    }
    fn list_entries(&self, dir: &str) -> Option<std::io::Result<Vec<DirEntry>>> {
        if !self.dirs.iter().any(|d| d == dir) {
            return Some(Err(std::io::Error::new(std::io::ErrorKind::NotFound, dir.to_string())));
        }
        if self.denied.iter().any(|d| d == dir) {
            return Some(Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied")));
        }
        let prefix = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
        let direct = |p: &str| p.strip_prefix(&prefix).filter(|r| !r.is_empty() && !r.contains('/')).map(str::to_string);
        let mut v: Vec<DirEntry> =
            self.dirs.iter().filter_map(|d| direct(d)).map(|name| DirEntry { name, is_dir: true, size: None, modified: Some(0) }).collect();
        for (p, b) in self.files.lock().unwrap().iter() {
            if let Some(name) = direct(p) {
                v.push(DirEntry { name, is_dir: false, size: Some(b.len() as u64), modified: Some(1_700_000_000) });
            }
        }
        Some(Ok(v))
    }
    fn list_dir(&self, dir: &str) -> Option<std::io::Result<Vec<String>>> {
        self.list_entries(dir).map(|r| r.map(|v| v.into_iter().map(|e| e.name).collect()))
    }
    fn volumes(&self) -> Vec<Volume> {
        vec![
            Volume { name: "Macintosh HD".into(), path: "/".into(), kind: VolumeKind::Local },
            Volume { name: "Card".into(), path: "/Volumes/Card".into(), kind: VolumeKind::Local },
            Volume { name: "Studio".into(), path: "/Network/Studio".into(), kind: VolumeKind::Network },
        ]
    }
    fn home_dir(&self) -> Option<String> {
        Some("/home/me".into())
    }
}

fn session() -> Session {
    Session::new(Arc::new(FakeFs::new()))
}

fn names(v: &Value) -> Vec<String> {
    v["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_retry_does_not_use_the_root_after_its_destination_bin_was_deleted() {
    let fs = Arc::new(FakeFs::new());
    fs.deferred.lock().unwrap().push("/loading.wav".into());
    let mut s = Session::new(fs);
    let bin = s.execute("file.newBin", json!({"name": "Picked"})).unwrap()["bin"].as_u64().unwrap();
    // The first attempt records the owner's destination while its file is still loading.
    let first = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": bin, "importId": "owner-1", "allowEmpty": true})).unwrap();
    assert_eq!(first["outcomes"][0]["status"], "deferred", "{first}");
    assert!(s.import_destinations.keys().any(|(owner, bound)| owner == "owner-1" && bound.0 == bin), "a deferred sibling keeps the binding");
    s.execute("project.delete", json!({"items": [bin]})).unwrap();
    let error = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": bin, "importId": "owner-1", "allowEmpty": true})).unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(s.project.root.find_bin(filmcraft_project::BinId(bin)).is_none());
    assert_eq!(s.project.items.len(), 0, "the retry must not fall back to the project root");
    assert!(s.import_destinations.keys().all(|(owner, _)| owner != "owner-1"), "a terminal failure releases the binding");
}

#[test]
fn a_completed_sibling_import_keeps_a_deferred_siblings_destination_binding() {
    let fs = Arc::new(FakeFs::new());
    fs.deferred.lock().unwrap().push("/loading.wav".into());
    let mut s = Session::new(fs);
    let deferred_bin = s.execute("file.newBin", json!({"name": "Deferred"})).unwrap()["bin"].as_u64().unwrap();
    let done_bin = s.execute("file.newBin", json!({"name": "Done"})).unwrap()["bin"].as_u64().unwrap();
    let first = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": deferred_bin, "importId": "shared", "allowEmpty": true})).unwrap();
    assert_eq!(first["outcomes"][0]["status"], "deferred", "{first}");
    s.execute("file.import", json!({"paths": ["/home/me/Movies/b-roll.wav"], "bin": done_bin, "importId": "shared"})).unwrap();
    assert!(
        s.import_destinations.keys().any(|(owner, bound)| owner == "shared" && bound.0 == deferred_bin),
        "the completed sibling removed the deferred destination binding"
    );
    assert!(s.import_destinations.keys().all(|(owner, bound)| !(owner == "shared" && bound.0 == done_bin)), "the completed sibling's own binding is released");
    s.execute("project.delete", json!({"items": [deferred_bin]})).unwrap();
    let error = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": deferred_bin, "importId": "shared", "allowEmpty": true})).unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(s.project.root.find_bin(filmcraft_project::BinId(deferred_bin)).is_none());
    assert!(s.project.items.len() == 1, "only the completed sibling's item remains: {}", s.project.items.len());
    assert!(s.import_destinations.keys().all(|(owner, _)| owner != "shared"), "a terminal failure releases the binding");
}

#[test]
fn a_completed_sibling_in_the_same_bin_keeps_the_deferred_binding() {
    let fs = Arc::new(FakeFs::new());
    fs.deferred.lock().unwrap().push("/loading.wav".into());
    let mut s = Session::new(fs);
    let bin = s.execute("file.newBin", json!({"name": "Shared"})).unwrap()["bin"].as_u64().unwrap();
    let first = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": bin, "importId": "same-bin", "allowEmpty": true})).unwrap();
    assert_eq!(first["outcomes"][0]["status"], "deferred", "{first}");
    s.execute("file.import", json!({"paths": ["/home/me/Movies/b-roll.wav"], "bin": bin, "importId": "same-bin"})).unwrap();
    assert!(
        s.import_destinations.keys().any(|(owner, bound)| owner == "same-bin" && bound.0 == bin),
        "the completed same-bin sibling removed the deferred destination binding"
    );
    s.execute("project.delete", json!({"items": [bin]})).unwrap();
    let error = s.execute("file.import", json!({"paths": ["/loading.wav"], "bin": bin, "importId": "same-bin", "allowEmpty": true})).unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(s.project.root.find_bin(filmcraft_project::BinId(bin)).is_none());
    assert!(s.import_destinations.keys().all(|(owner, _)| owner != "same-bin"), "terminal failure releases the binding");
}

#[test]
fn a_completed_direct_import_releases_its_destination_binding() {
    let mut s = session();
    let bin = s.execute("file.newBin", json!({"name": "Picked"})).unwrap()["bin"].as_u64().unwrap();
    s.execute("file.import", json!({"paths": ["/home/me/Movies/b-roll.wav"], "bin": bin, "importId": "direct-ok"})).unwrap();
    assert!(s.import_destinations.keys().all(|(owner, _)| owner != "direct-ok"), "a successful direct import releases the binding");
    s.execute("file.import", json!({"paths": ["/missing.wav"], "bin": bin, "importId": "direct-fail", "allowEmpty": true})).unwrap();
    assert!(s.import_destinations.keys().all(|(owner, _)| owner != "direct-fail"), "a terminal failure releases the binding");
}

#[test]
fn listing_puts_folders_first_and_hides_unsupported_files() {
    let mut s = session();
    // starts in the home directory
    let l = s.execute("mediaBrowser.list", json!({})).unwrap();
    assert_eq!(l["dir"], "/home/me");
    assert_eq!(names(&l), ["Movies"]);
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies"})).unwrap();
    assert_eq!(names(&l), ["Selects", "A-interview.wav", "b-roll.wav", "CLIP.MOV", "clip.mov", "edit.edl", "shot_0001.png", "shot_0002.png", "subs.srt"]);
    let e = &l["entries"][0];
    assert_eq!((e["isDir"].as_bool(), e["kind"].as_str()), (Some(true), Some("folder")));
    let shot = l["entries"].as_array().unwrap().iter().find(|e| e["name"] == "shot_0001.png").unwrap();
    assert_eq!(shot["numbered"], true);
    assert_eq!(shot["path"], "/home/me/Movies/shot_0001.png");
    assert!(s.execute("mediaBrowser.list", json!({"path": "/nope"})).is_err());
}

#[test]
fn file_type_filter() {
    let mut s = session();
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies", "fileTypes": "audio"})).unwrap();
    assert_eq!(names(&l), ["Selects", "A-interview.wav", "b-roll.wav"], "folders always show");
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies", "fileTypes": "image"})).unwrap();
    assert_eq!(names(&l), ["Selects", "shot_0001.png", "shot_0002.png"]);
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies", "fileTypes": "mov"})).unwrap();
    assert_eq!(names(&l), ["Selects", "CLIP.MOV", "clip.mov"]);
    // the setting persists and applies by default
    s.execute("mediaBrowser.settings", json!({"fileTypes": "project"})).unwrap();
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies"})).unwrap();
    assert_eq!(names(&l), ["Selects", "edit.edl"]);
    assert!(s.execute("mediaBrowser.settings", json!({"fileTypes": "docx"})).is_err());
    assert!(s.execute("mediaBrowser.settings", json!({"view": "cards"})).is_err());
    s.execute("mediaBrowser.settings", json!({"view": "thumbnails", "columns": ["size", "Frame Rate"]})).unwrap();
    assert_eq!(s.prefs.media_browser.view, "thumbnails");
    assert_eq!(s.prefs.media_browser.columns, ["Name", "Size", "Frame Rate"]);
}

/// A file the new filter hides leaves the selection: Import does not bring in a file the listing no longer shows.
#[test]
fn a_file_type_change_drops_hidden_files_from_the_selection() {
    let mut s = session();
    s.execute("mediaBrowser.navigate", json!({"path": "/home/me/Movies"})).unwrap();
    s.execute("mediaBrowser.select", json!({"paths": ["/home/me/Movies/b-roll.wav", "/home/me/Movies/clip.mov", "/home/me/Movies/Selects"]})).unwrap();
    s.execute("mediaBrowser.settings", json!({"fileTypes": "audio"})).unwrap();
    assert_eq!(s.browser.selection, ["/home/me/Movies/b-roll.wav", "/home/me/Movies/Selects"], "the movie is hidden; folders always show");
    s.execute("mediaBrowser.settings", json!({"view": "list"})).unwrap();
    assert_eq!(s.browser.selection.len(), 2, "other settings leave the selection alone");
}

#[test]
fn column_widths_persist_clamped() {
    let mut s = session();
    s.execute("mediaBrowser.settings", json!({"columnWidths": {"name": 300, "Size": 5}})).unwrap();
    s.execute("mediaBrowser.settings", json!({"columnWidths": {"Frame Rate": 90}})).unwrap();
    let w = &s.prefs.media_browser.column_widths;
    assert_eq!((w.get("Name"), w.get("Size"), w.get("Frame Rate")), (Some(&300.0), Some(&30.0), Some(&90.0)));
    assert!(s.execute("mediaBrowser.settings", json!({"columnWidths": {"Colour": 100}})).is_err());
    assert!(s.execute("mediaBrowser.settings", json!({"columnWidths": {"Name": "wide"}})).is_err());
    assert_eq!(s.prefs.media_browser.column_widths.len(), 3);
}

#[test]
fn navigation_back_forward_up_and_recent() {
    let mut s = session();
    s.execute("mediaBrowser.navigate", json!({"path": "/home/me/Movies"})).unwrap();
    s.execute("mediaBrowser.navigate", json!({"path": "/home/me/Movies/Selects"})).unwrap();
    let r = s.execute("mediaBrowser.navigate", json!({"up": true})).unwrap();
    assert_eq!(r["dir"], "/home/me/Movies");
    let r = s.execute("mediaBrowser.navigate", json!({"back": true})).unwrap();
    assert_eq!(r["dir"], "/home/me/Movies/Selects");
    assert_eq!(r["canForward"], true);
    let r = s.execute("mediaBrowser.navigate", json!({"back": true})).unwrap();
    assert_eq!(r["dir"], "/home/me/Movies");
    let r = s.execute("mediaBrowser.navigate", json!({"forward": true})).unwrap();
    assert_eq!(r["dir"], "/home/me/Movies/Selects");
    // a new location clears forward history
    s.execute("mediaBrowser.navigate", json!({"path": "/Volumes/Card"})).unwrap();
    assert!(s.execute("mediaBrowser.navigate", json!({"forward": true})).is_err());
    // a directory that can't be listed leaves the browser where it was
    assert!(s.execute("mediaBrowser.navigate", json!({"path": "/missing"})).is_err());
    assert_eq!(media_browser::current_dir(&s), "/Volumes/Card");
    // recent: newest first, no duplicates; the last directory is remembered
    assert_eq!(s.prefs.media_browser.recent[..3], ["/Volumes/Card", "/home/me/Movies/Selects", "/home/me/Movies"]);
    assert_eq!(s.prefs.media_browser.last_dir, "/Volumes/Card");
    let roots = s.execute("mediaBrowser.roots", json!({})).unwrap();
    assert_eq!(roots["localDrives"].as_array().unwrap().len(), 2);
    assert_eq!(roots["network"][0]["name"], "Studio");
    assert_eq!(roots["recent"][0]["name"], "Card");
    s.execute("mediaBrowser.clearRecent", json!({})).unwrap();
    assert!(s.prefs.media_browser.recent.is_empty());
    // up at the root fails
    s.execute("mediaBrowser.navigate", json!({"path": "/"})).unwrap();
    assert!(s.execute("mediaBrowser.navigate", json!({"up": true})).is_err());
}

#[test]
fn favorites_add_and_remove() {
    let mut s = session();
    s.execute("mediaBrowser.navigate", json!({"path": "/home/me/Movies"})).unwrap();
    s.execute("mediaBrowser.favorite", json!({})).unwrap();
    s.execute("mediaBrowser.favorite", json!({"path": "/Volumes/Card/DCIM"})).unwrap();
    s.execute("mediaBrowser.favorite", json!({})).unwrap();
    assert_eq!(s.prefs.media_browser.favorites, ["/home/me/Movies", "/Volumes/Card/DCIM"], "no duplicates");
    let r = s.execute("mediaBrowser.list", json!({})).unwrap();
    assert_eq!(r["favorite"], true);
    let roots = s.execute("mediaBrowser.roots", json!({})).unwrap();
    assert_eq!(roots["favorites"][1]["name"], "DCIM");
    s.execute("mediaBrowser.favorite", json!({"remove": true})).unwrap();
    assert_eq!(s.prefs.media_browser.favorites, ["/Volumes/Card/DCIM"]);
    assert!(s.execute("mediaBrowser.favorite", json!({"remove": true})).is_err());
}

#[test]
fn import_the_selection_and_open_in_source() {
    let mut s = session();
    s.execute("mediaBrowser.navigate", json!({"path": "/home/me/Movies"})).unwrap();
    assert!(s.execute("mediaBrowser.import", json!({})).is_err(), "nothing selected");
    s.execute("mediaBrowser.select", json!({"paths": ["/home/me/Movies/b-roll.wav", "/home/me/Movies/A-interview.wav"]})).unwrap();
    let r = s.execute("mediaBrowser.import", json!({})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(s.project.items.len(), 2);
    // undoable like any import
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.items.is_empty());
    // File ▸ Import from Media Browser uses the selection too
    let r = s.execute("file.importFromMediaBrowser", json!({})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 2);
    // Open In Source Monitor reuses the imported item
    let n = s.project.items.len();
    let r = s.execute("mediaBrowser.openInSource", json!({"path": "/home/me/Movies/b-roll.wav"})).unwrap();
    assert_eq!(s.project.items.len(), n);
    assert_eq!(s.state.source_item.map(|i| i.0), r["item"].as_u64());
    // ... and imports a file not in the project yet
    s.execute("mediaBrowser.openInSource", json!({"path": "/Volumes/Card/DCIM/take1.wav"})).unwrap();
    assert_eq!(s.project.items.len(), n + 1);
    // importing a folder imports its media files
    let mut s = session();
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/Volumes/Card/DCIM"]})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
}

/// Importing a folder keeps its structure (#411): the folder becomes a bin named after it, each
/// sub-folder with media a bin inside that, and every file lands in its folder's bin.
#[test]
fn importing_a_folder_mirrors_its_sub_folders_as_bins() {
    let mut fs = FakeFs::new();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
    fs.dirs.extend(["/Shoot", "/Shoot/Day 1", "/Shoot/Day 1/Cam A", "/Shoot/Empty"].map(String::from));
    for f in ["/Shoot/slate.wav", "/Shoot/Day 1/room.wav", "/Shoot/Day 1/Cam A/take1.wav", "/Shoot/Day 1/Cam A/take2.wav"] {
        fs.files.get_mut().unwrap().insert(f.into(), wav.clone());
    }
    let mut s = Session::new(Arc::new(fs));
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/Shoot"]})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 4, "{r}");
    assert_eq!(r["bins"].as_array().unwrap().len(), 3, "{r}");
    let tree = |b: &filmcraft_project::Bin| -> Vec<String> {
        b.children
            .iter()
            .map(|c| match c {
                filmcraft_project::BinEntry::Bin(b) => format!("bin {}", b.name),
                filmcraft_project::BinEntry::Item(i) => s.project.item(*i).unwrap().name.clone(),
            })
            .collect()
    };
    let sub = |b: &filmcraft_project::Bin, name: &str| -> filmcraft_project::Bin {
        b.children
            .iter()
            .find_map(|c| match c {
                filmcraft_project::BinEntry::Bin(b) if b.name == name => Some(b.clone()),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(tree(&s.project.root), ["bin Shoot"]);
    let shoot = sub(&s.project.root, "Shoot");
    // a folder without media gets no bin
    assert_eq!(tree(&shoot), ["slate.wav", "bin Day 1"]);
    let day = sub(&shoot, "Day 1");
    assert_eq!(tree(&day), ["room.wav", "bin Cam A"]);
    assert_eq!(tree(&sub(&day, "Cam A")), ["take1.wav", "take2.wav"]);
}

#[test]
fn import_with_ingest_settings() {
    let mut s = session();
    s.execute("project.ingestSettings", json!({"enabled": true, "action": "copy", "destination": "/home/me/Ingest"})).unwrap();
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/home/me/Movies/b-roll.wav"]})).unwrap();
    // the copy itself needs a real disk: the fake one makes it fail, which the result reports
    let ran = !r["ingest"].is_null() || r["errors"].as_array().is_some_and(|e| e.iter().any(|x| x.as_str().unwrap_or("").starts_with("ingest")));
    assert!(ran, "ingest ran: {r}");
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
}

#[test]
fn probe_and_columns() {
    let mut s = session();
    let r = s.execute("mediaBrowser.probe", json!({"path": "/home/me/Movies/b-roll.wav"})).unwrap();
    assert_eq!(r["media"], true);
    let l = media_browser::list(&*s.services, "/home/me/Movies", "all").unwrap();
    let e = l.iter().find(|e| e.name == "b-roll.wav").unwrap();
    let info = media_browser::probe(&mut s, &e.path);
    assert_eq!(media_browser::column_text(e, "Audio Info", info.as_ref()), "48000 Hz - 2 ch");
    assert!(media_browser::column_text(e, "Media Duration", info.as_ref()).starts_with("00:00:00"));
    assert_eq!(media_browser::column_text(e, "Media Type", None), "Audio");
    assert_eq!(media_browser::column_text(e, "Date Modified", None), "2023-11-14 22:13");
    // not media: cached as such
    assert!(media_browser::probe(&mut s, "/home/me/Movies/edit.edl").is_none());
}

/// A host whose file reader is still fetching the bytes (the web `BlobReader`) for its first
/// `deferrals` reads: each of those marks the pending flag and fails with `WouldBlock`; after
/// that the file is served from memory.
struct Deferring {
    bytes: Arc<[u8]>,
    deferrals: std::sync::atomic::AtomicUsize,
    reads: std::sync::atomic::AtomicUsize,
}

impl Deferring {
    fn new(bytes: Vec<u8>, deferrals: usize) -> Self {
        Deferring { bytes: bytes.into(), deferrals: deferrals.into(), reads: 0.into() }
    }
    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// The bytes have been fetched: later reads are served.
    fn data_arrived(&self) {
        self.deferrals.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Services for Deferring {
    fn read_file(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Ok(self.bytes.to_vec())
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        use std::sync::atomic::Ordering;
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.deferrals.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
            return Some(Err(filmcraft_media::pending::would_block()));
        }
        Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.bytes.clone()))))
    }
}

/// A probe the host defers (its bytes are still being fetched) is not cached as a miss: it is
/// tracked as pending, is not retried before its backoff, then is retried and cached once the
/// data has arrived.
#[test]
fn a_deferred_probe_recovers_instead_of_caching_a_miss() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    let host = Arc::new(Deferring::new(wav, 1));
    let mut s = Session::new(host.clone());
    let path = "/files/voice.wav";
    let t0 = Instant::now();
    assert!(media_browser::probe_at(&mut s, path, t0).is_none());
    assert!(!s.browser.probes.contains_key(path), "a deferred probe is not cached as a miss");
    assert!(s.browser.pending_probes.contains_key(path), "it is tracked as pending");
    assert_eq!(host.reads(), 1);
    // before the backoff passes, a repaint does not probe it again
    assert!(media_browser::probe_at(&mut s, path, t0 + Duration::from_millis(1)).is_none());
    assert_eq!(host.reads(), 1, "no retry on every repaint");
    // the data has arrived: the next attempt after the backoff succeeds and is cached
    let t1 = t0 + Duration::from_secs(5);
    let info = media_browser::probe_at(&mut s, path, t1).expect("the wav probes once its bytes are there");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty(), "the recovered probe is no longer pending");
    assert!(s.browser.probes.get(path).is_some_and(Option::is_some), "the result is cached");
    assert!(!filmcraft_media::pending::is_set(), "the deferred probe's flag is consumed, not left set");
    let reads = host.reads();
    assert!(media_browser::probe_at(&mut s, path, t1).is_some());
    assert_eq!(host.reads(), reads, "the cached result is not probed again");
}

/// While the host keeps deferring, retries are bounded by the backoff: two hundred repaints over
/// ten seconds read the file a handful of times, not every time; once the data arrives the probe
/// recovers at the next due attempt.
#[test]
fn repeated_deferral_backs_off_instead_of_retrying_every_repaint() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    let host = Arc::new(Deferring::new(wav, usize::MAX));
    let mut s = Session::new(host.clone());
    let path = "/files/still-loading.wav";
    let mut now = Instant::now();
    for _ in 0..200 {
        assert!(media_browser::probe_at(&mut s, path, now).is_none());
        now += Duration::from_millis(50);
    }
    let reads = host.reads();
    assert!(reads >= 3, "it keeps retrying over time: {reads}");
    assert!(reads <= 10, "but not on every repaint: {reads} reads in 200 calls");
    assert!(!s.browser.probes.contains_key(path), "still never cached as a miss");
    assert!(s.browser.pending_probes.contains_key(path));
    // the data arrives: the next attempt after the backoff recovers
    host.data_arrived();
    let info = media_browser::probe_at(&mut s, path, now + Duration::from_secs(5)).expect("the wav probes once its bytes are there");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty());
    assert!(s.browser.probes.get(path).is_some_and(Option::is_some));
}

/// A host whose reader is still fetching the file range by range (the web `BlobReader`): a read
/// past the fetched prefix fetches `step` more bytes and defers, reporting the bytes available;
/// every fetch succeeds.
struct Loading {
    bytes: Arc<[u8]>,
    available: Arc<std::sync::atomic::AtomicUsize>,
    step: usize,
}

impl Loading {
    fn new(bytes: Vec<u8>, step: usize) -> Self {
        Loading { bytes: bytes.into(), available: Default::default(), step }
    }
}

struct LoadingReader {
    bytes: Arc<[u8]>,
    available: Arc<std::sync::atomic::AtomicUsize>,
    step: usize,
}

impl filmcraft_media::ByteReader for LoadingReader {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let Some(end) = start.checked_add(buf.len()).filter(|e| *e <= self.bytes.len()) else {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "read past end"));
        };
        let available = self.available.load(Ordering::Relaxed);
        if end > available {
            // The requested range is still being fetched; `step` more bytes just arrived.
            let next = available.saturating_add(self.step).min(self.bytes.len());
            self.available.store(next, Ordering::Relaxed);
            return Err(filmcraft_media::pending::would_block_with(u64::try_from(next).unwrap_or(u64::MAX)));
        }
        buf.copy_from_slice(&self.bytes[start..end]);
        Ok(())
    }
}

impl Services for Loading {
    fn read_file(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Ok(self.bytes.to_vec())
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        Some(Ok(Arc::new(LoadingReader { bytes: self.bytes.clone(), available: self.available.clone(), step: self.step })))
    }
}

/// A probe whose file keeps reaching new bytes must not give up: only deferrals without progress
/// count towards the retry cap (#5582). Every fetch here succeeds, one 256-byte range per
/// deferred read, so loading the file needs more deferrals than the cap.
#[test]
fn a_slowly_loading_probe_recovers_instead_of_exhausting() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    let host = Arc::new(Loading::new(wav, 256));
    let mut s = Session::new(host);
    let path = "/files/slow.wav";
    let mut now = Instant::now();
    let mut deferrals = 0;
    let info = loop {
        if let Some(info) = media_browser::probe_at(&mut s, path, now) {
            break info;
        }
        assert!(s.browser.pending_probes.get(path).is_none_or(|p| !p.exhausted), "a probe that keeps reaching new bytes is not exhausted");
        deferrals += 1;
        assert!(deferrals < 500, "the file finishes loading");
        now += Duration::from_secs(3);
    };
    assert!(deferrals > 30, "the regression needs more deferrals than the retry cap: {deferrals}");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty(), "the recovered probe is no longer pending");
    assert!(s.browser.probes.get(path).is_some_and(Option::is_some), "the result is cached");
}

/// A host whose reader reports a scripted sequence of cached-byte counts, one per deferral --
/// a cache that evicts and refills -- and serves the file from memory once the script runs out.
struct Scripted {
    bytes: Arc<[u8]>,
    counts: Arc<[u64]>,
    /// Scripted `(available bytes, requested chunk)` pairs, reported via
    /// `would_block_with_request` like the web `BlobReader`, when set instead of `counts`.
    requests: Option<Arc<[(u64, u64)]>>,
    next: Arc<std::sync::atomic::AtomicUsize>,
}

impl Scripted {
    fn new(bytes: Vec<u8>, counts: Vec<u64>) -> Self {
        Scripted { bytes: bytes.into(), counts: counts.into(), requests: None, next: Default::default() }
    }

    /// One scripted deferral per `(available bytes, requested chunk)` pair, in order.
    fn with_requests(bytes: Vec<u8>, requests: Vec<(u64, u64)>) -> Self {
        Scripted { bytes: bytes.into(), counts: Vec::new().into(), requests: Some(requests.into()), next: Default::default() }
    }
}

struct ScriptedReader {
    bytes: Arc<[u8]>,
    counts: Arc<[u64]>,
    requests: Option<Arc<[(u64, u64)]>>,
    next: Arc<std::sync::atomic::AtomicUsize>,
}

impl filmcraft_media::ByteReader for ScriptedReader {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let Some(end) = start.checked_add(buf.len()).filter(|e| *e <= self.bytes.len()) else {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "read past end"));
        };
        let i = self.next.fetch_add(1, Ordering::Relaxed);
        if let Some(requests) = &self.requests {
            return match requests.get(i) {
                Some(&(available, chunk)) => Err(filmcraft_media::pending::would_block_with_request(available, chunk)),
                None => {
                    buf.copy_from_slice(&self.bytes[start..end]);
                    Ok(())
                }
            };
        }
        match self.counts.get(i) {
            Some(count) => Err(filmcraft_media::pending::would_block_with(*count)),
            None => {
                buf.copy_from_slice(&self.bytes[start..end]);
                Ok(())
            }
        }
    }
}

impl Services for Scripted {
    fn read_file(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Ok(self.bytes.to_vec())
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        Some(Ok(Arc::new(ScriptedReader { bytes: self.bytes.clone(), counts: self.counts.clone(), requests: self.requests.clone(), next: self.next.clone() })))
    }
}

/// A reader whose cache keeps evicting and refilling the same ranges reports a count that falls
/// and rises again; a rise back to where it was is not progress, so the probe is still given up
/// on instead of retrying forever (reviewer dodgydave67 on #5582).
#[test]
fn a_probe_of_a_churning_reader_still_exhausts() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    // The cache fills to 4096 bytes, is evicted to 1024, and refills the same ranges: the count
    // never exceeds its first maximum.
    let counts = (0..200).map(|i| if i % 2 == 0 { 4096 } else { 1024 }).collect();
    let host = Arc::new(Scripted::new(wav, counts));
    let mut s = Session::new(host);
    let path = "/files/churning.wav";
    let mut now = Instant::now();
    let mut exhausted = false;
    for _ in 0..200 {
        assert!(media_browser::probe_at(&mut s, path, now).is_none());
        if s.browser.pending_probes.get(path).is_some_and(|p| p.exhausted) {
            exhausted = true;
            break;
        }
        now += Duration::from_secs(3);
    }
    assert!(exhausted, "a source whose count only falls and refills the same ranges is given up on");
}

/// A reader whose cache evicts but keeps fetching new ranges reports dips followed by higher
/// highs: a new high is progress, so the probe is not given up on and recovers, even though the
/// count fell in between (#5582).
#[test]
fn a_probe_of_a_reader_that_reaches_new_ranges_recovers_after_evictions() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    // Every peak reaches past the last (512, 768, 1024, ...), with an eviction (a lower count)
    // between each pair: a fix that stopped trusting the count after a drop would give up.
    let counts = (0..60).flat_map(|k| [128 + k * 256, 512 + k * 256]).collect();
    let host = Arc::new(Scripted::new(wav, counts));
    let mut s = Session::new(host);
    let path = "/files/refilling.wav";
    let mut now = Instant::now();
    let mut deferrals = 0;
    let info = loop {
        if let Some(info) = media_browser::probe_at(&mut s, path, now) {
            break info;
        }
        assert!(s.browser.pending_probes.get(path).is_none_or(|p| !p.exhausted), "a probe whose count reaches new highs is not exhausted");
        deferrals += 1;
        assert!(deferrals < 500, "the file finishes loading");
        now += Duration::from_secs(3);
    };
    assert!(deferrals > 30, "the regression needs more deferrals than the retry cap: {deferrals}");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty(), "the recovered probe is no longer pending");
}

/// A reader that reports the chunk it is missing (`would_block_with_request`, as the web
/// `BlobReader` does) makes progress by asking for new chunks, even below the highest byte count
/// it ever reported: after an eviction, distinct missing chunks under the peak are new ranges,
/// so more deferrals than the retry cap must not exhaust the probe (reviewer dodgydave67 on
/// #5582). Keying progress on the available-byte count alone would give up here.
#[test]
fn a_probe_requesting_new_chunks_below_its_peak_byte_count_recovers() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    // The first deferral reports the peak (4096 bytes available, chunk 512 missing); every
    // later one stays below that peak (1024 available) but asks for a distinct chunk under it.
    let mut requests: Vec<(u64, u64)> = vec![(4096, 512)];
    requests.extend((0..40).map(|chunk| (1024, chunk)));
    let host = Arc::new(Scripted::with_requests(wav, requests));
    let mut s = Session::new(host);
    let path = "/files/below-the-peak.wav";
    let mut now = Instant::now();
    let mut deferrals = 0;
    let info = loop {
        if let Some(info) = media_browser::probe_at(&mut s, path, now) {
            break info;
        }
        assert!(
            s.browser.pending_probes.get(path).is_none_or(|p| !p.exhausted),
            "a probe asking for new chunks is not exhausted, however far below its peak byte count"
        );
        deferrals += 1;
        assert!(deferrals < 500, "the file finishes loading");
        now += Duration::from_secs(3);
    };
    assert!(deferrals > 30, "the regression needs more deferrals than the retry cap: {deferrals}");
    assert!(deferrals >= 41, "every scripted below-peak chunk was asked for: {deferrals}");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty(), "the recovered probe is no longer pending");
    assert!(s.browser.probes.get(path).is_some_and(Option::is_some), "the result is cached");
}

/// A reader that keeps asking for the same missing chunk is not progressing, even while its
/// available-byte count keeps rising (a cache refilling the same ranges): the repeated chunk
/// counts towards the retry cap until the probe is exhausted (reviewer dodgydave67 on #5582).
/// Counting the rising byte count as progress would retry it forever.
#[test]
fn a_probe_repeating_one_chunk_exhausts_even_as_its_byte_count_rises() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    // Chunk 512 is reported missing again and again while the available count rises past it.
    let requests: Vec<(u64, u64)> = (0..60).map(|i| (1024 + i * 1024, 512)).collect();
    let host = Arc::new(Scripted::with_requests(wav, requests));
    let mut s = Session::new(host);
    let path = "/files/same-chunk.wav";
    let mut now = Instant::now();
    let mut exhausted = false;
    for _ in 0..100 {
        assert!(media_browser::probe_at(&mut s, path, now).is_none());
        if s.browser.pending_probes.get(path).is_some_and(|p| p.exhausted) {
            exhausted = true;
            break;
        }
        now += Duration::from_secs(3);
    }
    assert!(exhausted, "a source that keeps asking for the same chunk is given up on, however much of it is cached");
}

/// The pending flag is shared by every read on the thread: a probe puts back a flag another
/// operation left set, whether it defers, succeeds, or retries an already-pending path.
#[test]
fn an_unrelated_pending_flag_survives_a_probe() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    let host = Arc::new(Deferring::new(wav, 1));
    let mut s = Session::new(host);
    let path = "/files/voice.wav";
    let t0 = Instant::now();
    filmcraft_media::pending::mark();
    assert!(media_browser::probe_at(&mut s, path, t0).is_none(), "the first read defers");
    assert!(filmcraft_media::pending::is_set(), "a deferring probe puts the other operation's flag back");
    // The deferral consumed its own flag, so the one still set belongs to another operation.
    assert!(media_browser::probe_at(&mut s, path, t0 + Duration::from_secs(5)).is_some());
    assert!(filmcraft_media::pending::is_set(), "a retry of the pending path puts it back too");
    assert!(filmcraft_media::pending::take(), "clean up");
}

/// A probe that never becomes readable is retried up to the cap, then kept as exhausted: later
/// calls neither read the file again nor restart the retry cycle, and no repaint is asked for.
/// Refresh clears the probe caches, so the path is tried again and recovers once readable.
#[test]
fn an_exhausted_probe_is_not_retried_until_refresh() {
    use std::time::{Duration, Instant};
    let wav = filmcraft_media::wav::write_wav16(&[0.1; 4800], 2, 48_000);
    let host = Arc::new(Deferring::new(wav, usize::MAX));
    let mut s = Session::new(host.clone());
    let path = "/files/still-loading.wav";
    let mut now = Instant::now();
    let mut exhausted = false;
    for _ in 0..100 {
        assert!(media_browser::probe_at(&mut s, path, now).is_none());
        if s.browser.pending_probes.get(path).is_some_and(|p| p.exhausted) {
            exhausted = true;
            break;
        }
        now += Duration::from_secs(3);
    }
    assert!(exhausted, "the retry cap is reached and recorded");
    assert!(media_browser::probe_retry_in(&s).is_none(), "an exhausted probe asks for no repaint");
    let reads = host.reads();
    for _ in 0..100 {
        assert!(media_browser::probe_at(&mut s, path, now).is_none(), "an exhausted probe has no answer");
        now += Duration::from_secs(3);
    }
    assert_eq!(host.reads(), reads, "an exhausted probe is not read again, however often it is asked");
    // Refresh drops the probe caches: the path is retried, and recovers once readable.
    s.browser.clear_probes();
    host.data_arrived();
    let info = media_browser::probe_at(&mut s, path, now).expect("after Refresh the wav probes");
    assert_eq!(info.audio().map(|a| a.channels), Some(2));
    assert!(s.browser.pending_probes.is_empty());
}

#[test]
fn path_helpers() {
    assert_eq!(media_browser::join("/a", "b"), "/a/b");
    assert_eq!(media_browser::join("/", "b"), "/b");
    assert_eq!(media_browser::join("C:\\Media", "b.mov"), "C:\\Media\\b.mov");
    assert_eq!(media_browser::parent("/a/b"), Some("/a".into()));
    assert_eq!(media_browser::parent("/a"), Some("/".into()));
    assert_eq!(media_browser::parent("/"), None);
    assert_eq!(media_browser::parent("C:\\Media"), Some("C:\\".into()));
    assert_eq!(media_browser::base_name("/home/me/Movies/"), "Movies");
}

/// #157: browsing a folder read every file no streaming reader takes (an AVI, a WAV) whole into
/// memory, just to show its properties or to find out it isn't supported. Large ones are now
/// refused after the head; small ones still show their properties; MP4 is read through its index.
#[cfg(any(unix, windows))]
#[test]
fn probing_large_unstreamable_files_does_not_read_them_whole() {
    let dir = crate::media_test_util::tmp_dir("browser-probe-large");
    // a 100 MB "AVI" (sparse: nothing is written past the header)
    let avi = dir.join("camera.avi");
    let mut head = vec![0u8; 64];
    head[..4].copy_from_slice(b"RIFF");
    head[8..12].copy_from_slice(b"AVI ");
    std::fs::write(&avi, &head).unwrap();
    std::fs::OpenOptions::new().write(true).open(&avi).unwrap().set_len(crate::media_pool::PROBE_WHOLE_FILE_MAX + 36 * 1024 * 1024).unwrap();
    let wav = dir.join("voice.wav");
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 9_600], 2, 48_000)).unwrap();
    let mov = dir.join("clip.mov");
    crate::media_test_util::make_movie(&mov, filmcraft_media::DemoScene::OceanSunset, 64, 36, 24);
    let mut s = Session::default();
    assert!(media_browser::probe(&mut s, &avi.to_string_lossy()).is_none());
    assert_eq!(media_browser::probe(&mut s, &wav.to_string_lossy()).unwrap().audio().unwrap().channels, 2);
    assert!(media_browser::probe(&mut s, &mov.to_string_lossy()).unwrap().video.is_some());
    // importing is unchanged: it still opens files through the full path
    let r = s.execute("file.import", json!({"paths": [wav.to_string_lossy()]})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1292: an Avid Log Exchange file is something FilmCraft writes (File ▸ Export), not a project
/// it can import, so the browser doesn't list it with the project files.
#[test]
fn ale_logs_are_not_offered_for_import() {
    assert_eq!(media_browser::kind_of("clips.ale"), None);
    assert!(!media_browser::extensions().contains(&"ale"));
    assert_eq!(media_browser::kind_of("cut.edl"), Some("project"));
}

/// The background probe returns `None` until its thread has the result, then the same properties
/// as the blocking probe; a path that isn't media is answered at once.
#[cfg(any(unix, windows))]
#[test]
fn probe_background_returns_the_blocking_probe_result() {
    let dir = crate::media_test_util::tmp_dir("browser-probe-background");
    let wav = dir.join("voice.wav");
    std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 9_600], 2, 48_000)).unwrap();
    let path = wav.to_string_lossy().to_string();
    let mut s = Session::default();
    let mut got = None;
    for _ in 0..500 {
        got = media_browser::probe_background(&mut s, &path);
        if got.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let background = got.expect("background probe finished").expect("wav has properties");
    let mut fresh = Session::default();
    let blocking = media_browser::probe(&mut fresh, &path).unwrap();
    assert_eq!(background.duration, blocking.duration);
    assert_eq!(background.audio().map(|a| a.sample_rate), blocking.audio().map(|a| a.sample_rate));
    let notes = dir.join("notes.txt");
    assert_eq!(media_browser::probe_background(&mut s, &notes.to_string_lossy()), Some(None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// AAF and OMF documents import through `file.import` like EDL, FCP7 XML, FCPXML and OTIO, so the
/// browser lists them as projects too, including the `.omfi` spelling the importer accepts.
#[test]
fn every_interchange_document_the_importer_reads_is_listed() {
    for ext in crate::interchange::EXTENSIONS {
        let name = format!("cut.{ext}");
        assert_eq!(media_browser::kind_of(&name), Some("project"), "{name}");
        assert_eq!(media_browser::kind_of(&name.to_ascii_uppercase()), Some("project"), "{name}");
        assert!(media_browser::extensions().contains(&ext), "{ext}");
    }
    let mut s = session();
    s.services.write_file("/home/me/Movies/cut.aaf", &[0; 16]).unwrap();
    s.services.write_file("/home/me/Movies/mix.omf", &[0; 16]).unwrap();
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies", "fileTypes": "project"})).unwrap();
    assert_eq!(names(&l), ["Selects", "cut.aaf", "edit.edl", "mix.omf"]);
    let l = s.execute("mediaBrowser.list", json!({"path": "/home/me/Movies", "fileTypes": "aaf"})).unwrap();
    assert_eq!(names(&l), ["Selects", "cut.aaf"]);
}

/// Import makes the reel a MOV's timecode track names (ffmpeg's `reel_name`) the clip's Tape
/// Name, the field the EDL and ALE exports write as the reel. A MOV without one keeps it empty.
#[test]
fn import_takes_the_tape_name_from_the_timecode_track() {
    let Some(ff) = filmcraft_testkit::oracle::ffmpeg_or_skip("reel import") else { return };
    let dir = crate::media_test_util::tmp_dir("reel-import");
    if !filmcraft_testkit::oracle::ffmpeg_has_encoder(&ff, "prores_ks") {
        filmcraft_testkit::oracle::skip("reel import", "ffmpeg has no prores_ks");
        return;
    }
    let make = |name: &str, reel: &[&str]| {
        let path = dir.join(name);
        let status = std::process::Command::new(&ff)
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=25:duration=0.2"])
            .args(["-c:v", "prores_ks", "-timecode", "14:30:42:00"])
            .args(reel)
            .arg(&path)
            .status();
        assert!(status.as_ref().is_ok_and(|s| s.success()), "ffmpeg could not make {name}: {status:?}");
        path
    };
    let (a, b) = (make("a.mov", &["-metadata:s:v:0", "reel_name=A001"]), make("b.mov", &[]));
    let mut s = Session::default();
    let r = s.execute("file.import", json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    let tape = |s: &Session, k: usize| {
        let item = filmcraft_project::ItemId(r["items"][k].as_u64().unwrap());
        s.project.item(item).unwrap().metadata.get("Tape Name").cloned()
    };
    assert_eq!(tape(&s, 0).as_deref(), Some("A001"), "{r}");
    assert_eq!(tape(&s, 1), None);
    // the import is one undo step, the Tape Name with it
    let a = filmcraft_project::ItemId(r["items"][0].as_u64().unwrap());
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.item(a).is_none(), "undone");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(tape(&s, 0).as_deref(), Some("A001"), "redone with its Tape Name");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Files dropped together with a folder that holds no media import, and the folder is reported
/// rather than silently skipped (#2632).
#[test]
fn importing_files_with_an_empty_folder_reports_the_folder() {
    let mut fs = FakeFs::new();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
    fs.dirs.extend(["/Shoot", "/Shoot/Empty"].map(String::from));
    fs.files.get_mut().unwrap().insert("/Shoot/slate.wav".into(), wav);
    let mut s = Session::new(Arc::new(fs));
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/Shoot/slate.wav", "/Shoot/Empty"], "imageSequence": false})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1, "{r}");
    let errors = r["errors"].as_array().unwrap();
    assert!(errors.iter().any(|e| e.as_str().unwrap().contains("/Shoot/Empty: no media files")), "{r}");
}

/// A dropped folder whose sub-folder cannot be listed imports what it can and reports the
/// sub-folder, rather than silently leaving its media out (#2632).
#[test]
fn importing_a_folder_reports_a_sub_folder_it_cannot_list() {
    let mut fs = FakeFs::new();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
    fs.dirs.extend(["/Shoot", "/Shoot/Locked"].map(String::from));
    fs.denied.push("/Shoot/Locked".into());
    fs.files.get_mut().unwrap().insert("/Shoot/slate.wav".into(), wav);
    let mut s = Session::new(Arc::new(fs));
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/Shoot"], "imageSequence": false})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1, "{r}");
    let errors = r["errors"].as_array().unwrap();
    assert!(errors.iter().any(|e| e.as_str().unwrap().starts_with("/Shoot/Locked: ")), "{r}");
}

/// A job's folder holds Premiere's project and its auto-saves beside the media: importing the folder
/// takes the media and says the projects were left out, instead of importing each one's sequences.
#[test]
fn importing_a_folder_leaves_its_premiere_projects_out() {
    let mut fs = FakeFs::new();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
    fs.dirs.extend(["/Job", "/Job/Auto-Save"].map(String::from));
    let files = fs.files.get_mut().unwrap();
    files.insert("/Job/slate.wav".into(), wav);
    for f in ["/Job/cut.prproj", "/Job/Auto-Save/cut-1.prproj", "/Job/Auto-Save/cut-2.PRPROJ"] {
        files.insert(f.into(), b"<PremiereData/>".to_vec());
    }
    let mut s = Session::new(Arc::new(fs));
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/Job"], "imageSequence": false})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["bins"].as_array().unwrap().len(), 1, "no bin for a folder of auto-saves: {r}");
    let errors = r["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "no project was read: {r}");
    assert!(errors[0].as_str().unwrap().starts_with("/Job: 3 Premiere projects"), "{r}");
}

/// When none of the dropped files import, the error still names the folders without media.
#[test]
fn a_failed_file_import_still_reports_the_empty_folders() {
    let mut fs = FakeFs::new();
    fs.dirs.extend(["/Shoot", "/Shoot/Empty"].map(String::from));
    let mut s = Session::new(Arc::new(fs));
    let e = s.execute("mediaBrowser.import", json!({"paths": ["/Shoot/missing.wav", "/Shoot/Empty"], "imageSequence": false})).unwrap_err();
    assert!(e.to_string().contains("/Shoot/Empty: no media files"), "{e}");
}

/// A session on a shoot folder with more clips than its history holds steps, and a folder of numbered
/// frames, after two edits that fill that history: the older one renames the project, the newer one its root bin.
fn full_history_and_a_shoot() -> Session {
    let mut fs = FakeFs::new();
    let wav = filmcraft_media::wav::write_wav16(&[0.0; 4800], 2, 48_000);
    fs.dirs.extend(["/Shoot", "/Shoot/Day 1", "/Frames"].map(String::from));
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(4, 4).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let files = fs.files.get_mut().unwrap();
    for f in ["/Frames/shot_0001.png", "/Frames/shot_0002.png"] {
        files.insert(f.into(), png.get_ref().clone());
    }
    for f in ["/Shoot/slate.wav", "/Shoot/Day 1/take1.wav", "/Shoot/Day 1/take2.wav", "/Shoot/Day 1/take3.wav"] {
        files.insert(f.into(), wav.clone());
    }
    files.insert("/Shoot/Day 1/broken.mov".into(), vec![0; 16]);
    files.insert("/Shoot/Day 1/lines.srt".into(), b"1\n00:00:01,000 --> 00:00:02,000\nHello\n".to_vec());
    let mut s = Session::new(Arc::new(fs));
    s.history.limit = 2;
    s.edit("Older", |p, _| {
        p.name = "Older".into();
        Ok(())
    })
    .unwrap();
    s.edit("Newer", |p, _| {
        p.root.name = "Newer".into();
        Ok(())
    })
    .unwrap();
    s
}

/// The import just made is the newest undo step: undo takes all of it back, redo brings it back
/// playable, and the edit made before it can still be undone.
fn check_one_undo_step(s: &mut Session, before: &filmcraft_project::Project, label: &str) {
    let imported = s.project.clone();
    let steps: Vec<&str> = s.history.undo.iter().map(|h| h.0.as_str()).collect();
    assert_eq!(steps, ["Newer", label]);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before, "undo takes the whole import back");
    s.execute("edit.redo", json!({})).unwrap();
    assert!(*s.project == *imported, "redo brings the whole import back");
    for item in s.project.items.values().filter(|i| i.as_media().is_some()) {
        assert!(s.source(item.id).is_some(), "{} plays after redo", item.name);
    }
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.name == "Older" && s.project.root.name != "Newer", "the edit before the import undoes");
}

#[test]
fn a_folder_imports_as_one_undo_step() {
    let mut s = full_history_and_a_shoot();
    let before = s.project.clone();
    // a file beside the folder: the file, the bins and what they hold are one step together
    let r = s.execute("mediaBrowser.import", json!({"paths": ["/home/me/Movies/b-roll.wav", "/Shoot"]})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 5, "{r}");
    assert_eq!(r["bins"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(r["errors"].as_array().unwrap().len(), 1, "{r}");
    check_one_undo_step(&mut s, &before, "Import");

    let mut s = full_history_and_a_shoot();
    let before = s.project.clone();
    s.execute("mediaBrowser.import", json!({"paths": ["/Shoot"]})).unwrap();
    check_one_undo_step(&mut s, &before, "Import Shoot");
}

/// As an image sequence too, the step is named after the folder chosen, not its first frame, and a
/// document chosen with the frames is part of it.
#[test]
fn a_folder_of_frames_imports_as_one_undo_step() {
    for (chosen, documents, label) in [(&["/Frames"][..], 0, "Import Frames"), (&["/Frames", "/Shoot/Day 1/lines.srt"], 1, "Import")] {
        let mut s = full_history_and_a_shoot();
        let before = s.project.clone();
        let r = s.execute("mediaBrowser.import", json!({"paths": chosen, "imageSequence": true})).unwrap();
        assert_eq!(r["imageSequences"][0]["frames"], 2, "{r}");
        assert_eq!(r["documents"].as_array().map_or(0, Vec::len), documents, "{r}");
        check_one_undo_step(&mut s, &before, label);
    }
}

/// One undo step also when a file fails (the others stay) and when one is a document, whose import
/// makes edits of its own (a new sequence, its captions).
#[test]
fn several_files_import_as_one_undo_step() {
    let mut s = full_history_and_a_shoot();
    let before = s.project.clone();
    let paths = ["slate.wav", "Day 1/take1.wav", "Day 1/broken.mov", "Day 1/lines.srt", "Day 1/take2.wav"].map(|f| format!("/Shoot/{f}"));
    let r = s.execute("file.import", json!({"paths": paths})).unwrap();
    assert_eq!(r["items"].as_array().unwrap().len(), 3, "{r}");
    assert_eq!(r["documents"].as_array().unwrap().len(), 1, "{r}");
    let errors = r["errors"].as_array().unwrap();
    assert!(errors.len() == 1 && errors[0].as_str().unwrap().contains("broken.mov"), "{r}");
    check_one_undo_step(&mut s, &before, "Import");
}

/// An import of nothing but bad files makes no undo step, and what could be redone still can be.
#[test]
fn an_import_that_fails_leaves_the_history_alone() {
    let mut s = full_history_and_a_shoot();
    s.execute("edit.undo", json!({})).unwrap();
    let project = s.project.clone();
    s.execute("file.import", json!({"paths": ["/Shoot/Day 1/broken.mov", "/Shoot/missing.wav"]})).unwrap_err();
    assert!(Arc::ptr_eq(&s.project, &project));
    assert_eq!((s.history.undo.len(), s.history.redo.len(), s.history.limit), (1, 1, 2));
}

/// `replace` starts a new project, with a history of its own, before the import's step.
#[test]
fn an_import_that_replaces_the_project_undoes_to_the_new_empty_one() {
    let mut s = full_history_and_a_shoot();
    s.execute("file.import", json!({"paths": ["/Shoot/slate.wav", "/Shoot/Day 1/take1.wav"], "replace": true, "force": true})).unwrap();
    assert_eq!(s.project.items.len(), 2);
    assert_eq!(s.history.undo.len(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.project.items.is_empty());
}

/// A drop-frame file's Media Duration counts drop-frame, as the Project panel's column and the
/// Metadata panel's Media Duration do (#6419): 70 seconds at 29.97 is 2098 frames, `00;01;10;00`
/// drop-frame and `00:01:09:28` non-drop.
#[test]
fn a_drop_frame_files_media_duration_counts_drop_frame() {
    let mut s = Session::default();
    let r = s.execute("file.newOfflineFile", json!({"fps": 29.97, "timecode": "00:00:00;00", "seconds": 70, "video": true, "audio": false})).unwrap();
    let item = filmcraft_project::ItemId(r["item"].as_u64().unwrap());
    let info = s.project.item(item).unwrap().as_media().unwrap().info.clone();
    assert!(info.drop_frame_timecode, "the premise: the file counts drop-frame");
    let e = media_browser::Entry { name: "df.mov".into(), path: "/df.mov".into(), is_dir: false, kind: "video", size: None, modified: None, numbered: false };
    assert_eq!(media_browser::column_text(&e, "Media Duration", Some(&info)), "00;01;10;00");
}
