//! Browser-backed host services: a virtual file table and the engine's [`Services`].
//!
//! - Media the user opens (`<input type=file>`, drag-and-drop, File System Access pickers, files
//!   kept in OPFS) are registered as `File`/`Blob` entries under a virtual path (`/files/<name>`).
//!   They are never copied whole: [`BlobReader`] serves the demuxers' range reads from a cache of
//!   1 MiB chunks (LRU, [`CACHE_BUDGET`]), fetched asynchronously with `Blob.slice().arrayBuffer()`.
//!   Host-registered URLs use the same cache with an HTTP Range request per chunk.
//!   A read whose chunks are not cached yet starts the fetch (plus read-ahead) and fails with
//!   `WouldBlock`, marking [`filmcraft_media::pending`]: the frame server and imports retry once
//!   the bytes have arrived (the repaint hook wakes the UI).
//! - Files the app writes (saved projects, exports, captions) are kept in memory under their
//!   path and offered as a browser download; paths under `/opfs/` are written to the Origin
//!   Private File System instead (auto-save / crash recovery).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use filmcraft_engine::Services;
use filmcraft_media::reader::{ByteReader, MemReader, SharedReader};
use wasm_bindgen_futures::JsFuture;

/// Chunk size of Blob range reads.
pub const CHUNK: u64 = 1 << 20;
/// Chunks fetched past the end of a read (sequential playback, demuxer scans).
const READ_AHEAD: u64 = 3;
/// Bytes of cached chunks kept (least recently used evicted).
pub const CACHE_BUDGET: usize = 384 << 20;
/// Largest Blob `read_file` will load whole (captions, interchange documents, projects).
const WHOLE_FILE_MAX: u64 = 256 << 20;

enum Entry {
    Blob { id: u32, size: u64 },
    Mem(Arc<[u8]>),
}

#[derive(Clone)]
enum Source {
    Local(web_sys::Blob),
    Remote(Rc<crate::remote::Remote>),
}

#[derive(Default)]
struct Fs {
    entries: HashMap<String, Entry>,
    sources: HashMap<u32, Source>,
    next_id: u32,
    chunks: HashMap<(u32, u64), (Arc<[u8]>, u64)>,
    bytes: usize,
    clock: u64,
    inflight: HashSet<(u32, u64)>,
    failed: HashMap<(u32, u64), String>,
    /// Called when fetched bytes arrive (repaint the UI so pending frames are retried).
    on_data: Option<Rc<dyn Fn()>>,
    /// Called after a file was written (path, bytes): the app offers it as a download.
    on_write: Option<Rc<dyn Fn(&str, &[u8])>>,
}

thread_local! {
    static FS: RefCell<Fs> = RefCell::new(Fs::default());
}

/// Wake-up hook for arriving data.
pub fn set_on_data(f: impl Fn() + 'static) {
    FS.with(|fs| fs.borrow_mut().on_data = Some(Rc::new(f)));
}

/// Hook for written files (downloads).
pub fn set_on_write(f: impl Fn(&str, &[u8]) + 'static) {
    FS.with(|fs| fs.borrow_mut().on_write = Some(Rc::new(f)));
}

/// The diagnostic for a failed browser call: `op` and the JS error's bounded name
/// ([`crate::diag::js_failure`]), never its message, which can repeat a file name or path.
pub fn js_failure(op: &str, e: &wasm_bindgen::JsValue) -> String {
    let name = js_sys::Reflect::get(e, &"name".into()).ok().and_then(|n| n.as_string());
    crate::diag::js_failure(op, name.as_deref())
}

/// Register a browser `File` (or named `Blob`) at an unused virtual path; collisions get numbered names.
/// Name + size do not identify content: replacing an occupied path changes every project item referencing it.
pub fn register_blob(name: &str, blob: web_sys::Blob) -> String {
    let size = blob.size() as u64;
    FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        let path = crate::names::virtual_path(name, |p| fs.entries.contains_key(p));
        let id = fs.next_id;
        fs.next_id += 1;
        fs.sources.insert(id, Source::Local(blob));
        fs.entries.insert(path.clone(), Entry::Blob { id, size });
        fs.recount();
        path
    })
}

/// A project's saved path is exact. Check it after HEAD, since another
/// registration or file picker may have claimed the path in the meantime.
pub(crate) fn register_remote(path: &str, file: crate::remote::Remote) -> Result<(), &'static str> {
    FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        if fs.entries.contains_key(path) {
            return Err("virtual path is already occupied");
        }
        let id = fs.next_id;
        fs.next_id = id.checked_add(1).ok_or("too many registered files")?;
        fs.entries.insert(path.to_owned(), Entry::Blob { id, size: file.size });
        fs.sources.insert(id, Source::Remote(Rc::new(file)));
        Ok(())
    })
}

/// Only an explicit readFile call requests the entire remote file.
pub(crate) async fn read_remote(path: &str) -> Option<io::Result<js_sys::Uint8Array>> {
    let (id, file) = FS.with(|fs| {
        let fs = fs.borrow();
        let Entry::Blob { id, .. } = fs.entries.get(path)? else { return None };
        let Source::Remote(file) = fs.sources.get(id)? else { return None };
        Some((*id, file.clone()))
    })?;
    if file.size > WHOLE_FILE_MAX {
        return Some(Err(io::Error::other("too large to read whole in the browser")));
    }
    // Copy each chunk before awaiting the next. Simultaneous readFile calls
    // can exceed the shared cache even when each file fits on its own.
    let bytes = js_sys::Uint8Array::new_with_length(file.size as u32);
    for c in 0..file.size.div_ceil(CHUNK) {
        let start = c * CHUNK;
        let end = (start + CHUNK).min(file.size);
        let part = bytes.subarray(start as u32, end as u32);
        let cached = FS.with(|fs| fs.borrow().chunks.get(&(id, c)).map(|(data, _)| data.clone()));
        if let Some(data) = cached {
            part.copy_from(&data);
        } else {
            match file.read(start, end).await {
                Ok(data) => part.copy_from(&data),
                Err(reason) => return Some(Err(io::Error::other(reason))),
            }
        }
    }
    Some(Ok(bytes))
}

/// Put bytes at a path (no download).
pub fn put(path: &str, data: Vec<u8>) {
    FS.with(|fs| fs.borrow_mut().entries.insert(path.to_string(), Entry::Mem(data.into())));
}

/// The in-memory bytes written at `path` (saved projects and exports are held here; host mode
/// hands them to the host at the next frame instead of downloading them). Blob entries — opened
/// media — are never written, only registered, so a written path is always in memory.
pub fn mem_bytes(path: &str) -> Option<Arc<[u8]>> {
    FS.with(|fs| match fs.borrow().entries.get(path) {
        Some(Entry::Mem(b)) => Some(b.clone()),
        _ => None,
    })
}

/// (path, size, kind) of every file.
pub fn list() -> Vec<(String, u64, &'static str)> {
    FS.with(|fs| {
        let fs = fs.borrow();
        let mut v: Vec<_> = fs
            .entries
            .iter()
            .map(|(p, e)| match e {
                Entry::Blob { id, size } => {
                    let kind = if matches!(fs.sources.get(id), Some(Source::Remote(_))) { "remote" } else { "blob" };
                    (p.clone(), *size, kind)
                }
                Entry::Mem(b) => (p.clone(), b.len() as u64, "memory"),
            })
            .collect();
        v.sort();
        v
    })
}

/// The browser `Blob` behind a path (in-memory files are wrapped in a new Blob).
pub fn blob(path: &str) -> Option<web_sys::Blob> {
    FS.with(|fs| {
        let fs = fs.borrow();
        match fs.entries.get(path)? {
            Entry::Blob { id, .. } => match fs.sources.get(id)? {
                Source::Local(blob) => Some(blob.clone()),
                Source::Remote(_) => None,
            },
            Entry::Mem(b) => match bytes_to_blob(b, "application/octet-stream") {
                Ok(blob) => Some(blob),
                Err(e) => {
                    log::warn!("{}", js_failure("creating a blob from memory", &e));
                    None
                }
            },
        }
    })
}

pub fn bytes_to_blob(b: &[u8], mime: &str) -> Result<web_sys::Blob, wasm_bindgen::JsValue> {
    let arr = js_sys::Array::new();
    arr.push(&js_sys::Uint8Array::from(b));
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(mime);
    web_sys::Blob::new_with_u8_array_sequence_and_options(&arr, &opts)
}

/// Fetches still running.
pub fn inflight() -> usize {
    FS.with(|fs| fs.borrow().inflight.len())
}

/// Wait until no fetch is running.
pub async fn idle() {
    while inflight() > 0 {
        sleep(4).await;
    }
}

/// Resolve after `ms` milliseconds.
pub async fn sleep(ms: i32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(p).await;
}

/// Load `[a, b)` of a registered Blob into the chunk cache (import prewarm: container index).
pub async fn prefetch(path: &str, a: u64, b: u64) {
    let Some((id, size)) = FS.with(|fs| match fs.borrow().entries.get(path) {
        Some(Entry::Blob { id, size }) => Some((*id, *size)),
        _ => None,
    }) else {
        return;
    };
    let (c0, c1) = (a / CHUNK, b.min(size).div_ceil(CHUNK));
    for c in c0..c1 {
        // Wait before queueing so an already full set of requests cannot skip this chunk.
        while inflight() >= 8 {
            sleep(2).await;
        }
        request(id, c);
    }
    idle().await;
}

impl Fs {
    fn recount(&mut self) {
        self.bytes = self.chunks.values().map(|(d, _)| d.len()).sum();
    }

    fn evict(&mut self) {
        if self.bytes <= CACHE_BUDGET {
            return;
        }
        let mut all: Vec<((u32, u64), u64, usize)> = self.chunks.iter().map(|(k, (d, t))| (*k, *t, d.len())).collect();
        all.sort_unstable_by_key(|x| x.1);
        for (k, _, n) in all {
            if self.bytes <= CACHE_BUDGET * 9 / 10 {
                break;
            }
            self.chunks.remove(&k);
            self.bytes -= n;
        }
    }
}

/// Start fetching chunk `c` of blob `id` unless it is cached or already on its way.
fn request(id: u32, c: u64) {
    let blob = FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        if fs.chunks.contains_key(&(id, c)) || fs.inflight.contains(&(id, c)) {
            return None;
        }
        let blob = fs.sources.get(&id)?.clone();
        // An uncached whole-file read can span hundreds of chunks. Limit network
        // concurrency. The deferred reader tries remaining chunks on the next pass.
        // Read-ahead must not erase an exhausted range before the first
        // actual read can report it. A later read may then retry the range.
        if matches!(blob, Source::Remote(_)) && (fs.inflight.len() >= 8 || fs.failed.contains_key(&(id, c))) {
            return None;
        }
        fs.failed.remove(&(id, c));
        fs.inflight.insert((id, c));
        Some(blob)
    });
    let Some(blob) = blob else { return };
    wasm_bindgen_futures::spawn_local(async move {
        let a = c * CHUNK;
        let r = match blob {
            Source::Remote(file) => file.read(a, (a + CHUNK).min(file.size)).await,
            Source::Local(blob) => {
                let b = (a + CHUNK).min(blob.size() as u64);
                match blob.slice_with_f64_and_f64(a as f64, b as f64) {
                    Ok(slice) => JsFuture::from(slice.array_buffer()).await.map(|buf| js_sys::Uint8Array::new(&buf).to_vec()).map_err(|_| "blob read failed"),
                    Err(_) => Err("blob slice failed"),
                }
            }
        };
        let wake = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.inflight.remove(&(id, c));
            // a blob replaced or dropped meanwhile: discard
            if fs.sources.contains_key(&id) {
                match r {
                    Ok(v) => {
                        fs.clock += 1;
                        let t = fs.clock;
                        fs.bytes += v.len();
                        fs.chunks.insert((id, c), (v.into(), t));
                        fs.evict();
                    }
                    Err(e) => {
                        fs.failed.insert((id, c), e.to_string());
                    }
                }
            }
            fs.on_data.clone()
        });
        if let Some(w) = wake {
            w();
        }
    });
}

/// Random-access reads of a registered Blob through the chunk cache.
pub struct BlobReader {
    id: u32,
    size: u64,
}

/// Bytes of blob `id` held in the chunk cache now: what a deferred read can serve.
fn cached_bytes(id: u32, size: u64) -> u64 {
    FS.with(|fs| {
        let fs = fs.borrow();
        let cached: u64 = fs.chunks.iter().filter(|((i, _), _)| *i == id).map(|(_, (d, _))| d.len() as u64).sum();
        cached.min(size)
    })
}

impl ByteReader for BlobReader {
    fn len(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|e| *e <= self.size)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "read past end of file"))?;
        let (c0, c1) = (offset / CHUNK, (end - 1) / CHUNK);
        let last = (self.size.max(1) - 1) / CHUNK;
        let missing: Vec<u64> = FS.with(|fs| {
            let fs = fs.borrow();
            (c0..=c1).filter(|c| !fs.chunks.contains_key(&(self.id, *c))).collect()
        });
        if let Some(e) = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            // Report an exhausted remote request once. Opening the file again
            // can fetch the range after the server has recovered.
            let remote = matches!(fs.sources.get(&self.id), Some(Source::Remote(_)));
            missing.iter().find_map(|c| {
                let key = (self.id, *c);
                if remote {
                    let reason = fs.failed.remove(&key)?;
                    filmcraft_media::pending::mark_failed();
                    Some(reason)
                } else {
                    fs.failed.get(&key).cloned()
                }
            })
        }) {
            return Err(io::Error::other(format!("file read failed: {e}")));
        }
        if !missing.is_empty() {
            for c in missing.iter().copied().chain(c1 + 1..=(c1 + READ_AHEAD).min(last)) {
                request(self.id, c);
            }
            return Err(filmcraft_media::pending::would_block_with_request(cached_bytes(self.id, self.size), missing[0]));
        }
        let complete = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.clock += 1;
            let t = fs.clock;
            let mut pos = 0usize;
            for c in c0..=c1 {
                // Present (checked above); evicted in between would be a bug, reported as an error.
                let Some((d, used)) = fs.chunks.get_mut(&(self.id, c)) else { return false };
                *used = t;
                let a = if c == c0 { (offset - c * CHUNK) as usize } else { 0 };
                let n = (d.len() - a).min(buf.len() - pos);
                buf[pos..pos + n].copy_from_slice(&d[a..a + n]);
                pos += n;
            }
            true
        });
        if !complete {
            let missing = FS.with(|fs| (c0..=c1).find(|c| !fs.borrow().chunks.contains_key(&(self.id, *c)))).unwrap_or(c0);
            return Err(filmcraft_media::pending::would_block_with_request(cached_bytes(self.id, self.size), missing));
        }
        // read-ahead for sequential access
        for c in c1 + 1..=(c1 + READ_AHEAD).min(last) {
            request(self.id, c);
        }
        Ok(())
    }
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{path}: not found (files from an earlier browser session must be imported again)"))
}

/// The engine's host services on the web.
pub struct WebServices;

impl WebServices {
    fn entry_reader(path: &str) -> io::Result<SharedReader> {
        FS.with(|fs| match fs.borrow().entries.get(path) {
            Some(Entry::Blob { id, size }) => Ok(Arc::new(BlobReader { id: *id, size: *size }) as SharedReader),
            Some(Entry::Mem(b)) => Ok(Arc::new(MemReader(b.clone())) as SharedReader),
            None => Err(not_found(path)),
        })
    }
}

impl Services for WebServices {
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        let r = Self::entry_reader(path)?;
        if r.len() > WHOLE_FILE_MAX {
            return Err(io::Error::other(format!("{path}: too large to read whole in the browser")));
        }
        filmcraft_media::reader::read_range(&*r, 0, r.len() as usize)
    }

    fn read_file_bounded(&self, path: &str, max: u64) -> io::Result<Vec<u8>> {
        let r = Self::entry_reader(path)?;
        let len = r.len();
        if len > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{path}: {len} bytes is over the {max} byte limit")));
        }
        if len > WHOLE_FILE_MAX {
            return Err(io::Error::other(format!("{path}: too large to read whole in the browser")));
        }
        filmcraft_media::reader::read_range(&*r, 0, len as usize)
    }

    fn write_file(&self, path: &str, data: &[u8]) -> io::Result<()> {
        if let Some(rel) = path.strip_prefix("/opfs/") {
            crate::opfs::write(rel.to_string(), data.to_vec());
        }
        let hook = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.insert(path.to_string(), Entry::Mem(Arc::from(data)));
            fs.on_write.clone()
        });
        if !path.starts_with("/opfs/")
            && let Some(h) = hook
        {
            h(path, data);
        }
        Ok(())
    }

    fn exclusive_writes(&self, dir: &str) -> bool {
        dir != "/opfs" && !dir.starts_with("/opfs/")
    }

    fn write_file_new(&self, path: &str, data: &[u8]) -> io::Result<()> {
        self.stage_export_sidecar(path, data)?;
        self.publish_export_sidecar(path);
        Ok(())
    }

    fn stage_export_sidecar(&self, path: &str, data: &[u8]) -> io::Result<()> {
        if path.starts_with("/opfs/") {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "exclusive OPFS writes are unavailable"));
        }
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            if fs.entries.contains_key(path) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            fs.entries.insert(path.to_owned(), Entry::Mem(Arc::from(data)));
            Ok(())
        })
    }

    fn publish_export_sidecar(&self, path: &str) {
        let written = FS.with(|fs| {
            let fs = fs.borrow();
            let Entry::Mem(bytes) = fs.entries.get(path)? else { return None };
            Some((fs.on_write.clone()?, bytes.clone()))
        });
        if let Some((hook, bytes)) = written {
            hook(path, &bytes);
        }
    }

    /// Drop a file the app wrote into the virtual table, so a retry can take its name again. A file
    /// handed to the browser as a download (or to a host) earlier cannot be called back; imported
    /// files and `/opfs` entries are not the app's exports and stay.
    fn remove_file(&self, path: &str) -> io::Result<()> {
        if path.starts_with("/opfs/") {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "OPFS files are not removed here"));
        }
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            match fs.entries.get(path) {
                Some(Entry::Mem(_)) => {
                    fs.entries.remove(path);
                    Ok(())
                }
                Some(Entry::Blob { .. }) => Err(io::Error::new(io::ErrorKind::PermissionDenied, "imported files are not removed")),
                None => Err(not_found(path)),
            }
        })
    }

    fn file_size(&self, path: &str) -> io::Result<u64> {
        Self::entry_reader(path).map(|r| r.len())
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        filmcraft_media::reader::read_range(&*Self::entry_reader(path)?, offset, len)
    }

    fn reader(&self, path: &str) -> Option<io::Result<SharedReader>> {
        Some(Self::entry_reader(path))
    }

    fn export_in_memory(&self) -> bool {
        true
    }

    /// The Media Browser lists the virtual file table: picked and dropped files under `/files`.
    fn list_entries(&self, dir: &str) -> Option<io::Result<Vec<filmcraft_engine::media_browser::DirEntry>>> {
        use filmcraft_engine::media_browser::DirEntry;
        let prefix = if dir.ends_with('/') { dir.to_string() } else { format!("{dir}/") };
        let out = FS.with(|fs| {
            let fs = fs.borrow();
            let mut dirs: Vec<String> = Vec::new();
            let mut files = Vec::new();
            for (path, e) in &fs.entries {
                let Some(rest) = path.strip_prefix(&prefix) else { continue };
                match rest.split_once('/') {
                    Some((d, _)) if !d.is_empty() => {
                        if !dirs.iter().any(|x| x == d) {
                            dirs.push(d.to_string());
                        }
                    }
                    Some(_) => {}
                    None => {
                        let size = match e {
                            Entry::Blob { size, .. } => *size,
                            Entry::Mem(b) => b.len() as u64,
                        };
                        files.push(DirEntry { name: rest.to_string(), is_dir: false, size: Some(size), modified: None });
                    }
                }
            }
            let mut v: Vec<DirEntry> = dirs.into_iter().map(|name| DirEntry { name, is_dir: true, ..Default::default() }).collect();
            v.extend(files);
            v
        });
        Some(Ok(out))
    }

    fn home_dir(&self) -> Option<String> {
        Some("/files".into())
    }
}

#[cfg(test)]
mod exclusive_write_tests {
    use super::*;

    #[test]
    fn virtual_file_creation_is_exclusive_and_opfs_fails_closed() {
        let host = WebServices;
        let existing = "/files/collision-test.wav";
        let fresh = "/files/new-extraction-test.wav";
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.on_write = None;
            fs.entries.insert(existing.into(), Entry::Mem(Arc::from(&b"original"[..])));
            fs.entries.remove(fresh);
        });
        assert_eq!(host.write_file_new(existing, b"replacement").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(host.read_file(existing).unwrap(), b"original");
        host.write_file_new(fresh, b"new").unwrap();
        assert_eq!(host.read_file(fresh).unwrap(), b"new");
        assert_eq!(host.write_file_new(fresh, b"again").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(host.write_file_new("/opfs/media/new.wav", b"new").unwrap_err().kind(), io::ErrorKind::Unsupported);
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.remove(existing);
            fs.entries.remove(fresh);
        });
    }

    #[test]
    fn an_exclusive_caption_sidecar_is_offered_only_when_published() {
        let host = WebServices;
        let path = "/exports/staged-caption-test.srt";
        let downloads = Rc::new(RefCell::new(Vec::new()));
        let received = downloads.clone();
        set_on_write(move |path, bytes| received.borrow_mut().push((path.to_owned(), bytes.to_vec())));
        host.stage_export_sidecar(path, b"caption").unwrap();
        assert_eq!(host.write_file_new(path, b"collision").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(downloads.borrow().is_empty());
        host.remove_file(path).unwrap();
        host.publish_export_sidecar(path);
        assert!(downloads.borrow().is_empty());

        host.stage_export_sidecar(path, b"retry").unwrap();
        host.publish_export_sidecar(path);
        assert_eq!(*downloads.borrow(), [(path.to_owned(), b"retry".to_vec())]);
        host.remove_file(path).unwrap();
        FS.with(|fs| fs.borrow_mut().on_write = None);
    }

    #[test]
    fn removing_a_written_file_frees_its_name_and_keeps_imported_and_opfs_files() {
        let host = WebServices;
        let written = "/exports/remove-test.srt";
        let imported = "/files/remove-test-imported.mp4";
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.on_write = None;
            fs.entries.remove(written);
            fs.entries.insert(imported.into(), Entry::Blob { id: 0, size: 1 });
        });
        host.write_file_new(written, b"caption").unwrap();
        host.remove_file(written).unwrap();
        assert_eq!(host.read_file(written).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(host.remove_file(written).unwrap_err().kind(), io::ErrorKind::NotFound);
        // the name is free again for a retry
        host.write_file_new(written, b"caption").unwrap();
        assert_eq!(host.remove_file(imported).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(FS.with(|fs| fs.borrow().entries.contains_key(imported)));
        assert_eq!(host.remove_file("/opfs/media/x.wav").unwrap_err().kind(), io::ErrorKind::Unsupported);
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.remove(written);
            fs.entries.remove(imported);
        });
    }
}
