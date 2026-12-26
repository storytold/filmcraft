//! Browser-backed host services: a virtual file table and the engine's [`Services`].
//!
//! - Media the user opens (`<input type=file>`, drag-and-drop, File System Access pickers, files
//!   kept in OPFS) are registered as `File`/`Blob` entries under a virtual path (`/files/<name>`).
//!   They are never copied whole: [`BlobReader`] serves the demuxers' range reads from a cache of
//!   1 MiB chunks (LRU, [`CACHE_BUDGET`]), fetched asynchronously with `Blob.slice().arrayBuffer()`.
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

#[derive(Default)]
struct Fs {
    entries: HashMap<String, Entry>,
    /// Bytes written under `/opfs/` in this session, kept out of the virtual file table but
    /// readable back for a reopen in the same page.
    opfs_mem: HashMap<String, Arc<[u8]>>,
    export_stages: HashMap<String, Arc<[u8]>>,
    /// Bytes of each exclusive export sidecar still held for publication; a later ordinary write
    /// to the same path replaces the entry but not this reservation.
    staged_sidecars: HashMap<String, Arc<[u8]>>,
    blobs: HashMap<u32, web_sys::Blob>,
    /// Blob registrations a `file.import` has taken; a cancelled prewarm must keep them.
    adopted: HashSet<u32>,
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
    /// Monotonic write order; an export token is the order it was submitted at.
    write_seq: u64,
    /// Last write to a destination: its order and the export token that made it (`None` for a
    /// command, import or other writer). OPFS keys use the durable path the resolver opens.
    last_writes: HashMap<String, (u64, Option<u64>)>,
    /// A page host delivers files one at a time and can refuse one; do not promise it an
    /// all-or-none batch hand-off.
    hosted: bool,
}

thread_local! {
    static FS: RefCell<Fs> = RefCell::new(Fs::default());
}

/// Wake-up hook for arriving data.
pub fn set_on_data(f: impl Fn() + 'static) {
    FS.with(|fs| fs.borrow_mut().on_data = Some(Rc::new(f)));
}

/// Tell the app that media data became available (Blob bytes or decoded pictures).
pub fn notify_data() {
    let wake = FS.with(|fs| fs.borrow().on_data.clone());
    if let Some(w) = wake {
        w();
    }
}

/// Hook for written files (downloads).
pub fn set_on_write(f: impl Fn(&str, &[u8]) + 'static) {
    FS.with(|fs| fs.borrow_mut().on_write = Some(Rc::new(f)));
}

/// Whether the app runs inside a page host (`?host=parent` / `data-host="page"`).
pub fn set_hosted(hosted: bool) {
    FS.with(|fs| fs.borrow_mut().hosted = hosted);
}

/// The diagnostic for a failed browser call: `op` and the JS error's bounded name
/// ([`crate::diag::js_failure`]), never its message, which can repeat a file name or path.
pub fn js_failure(op: &str, e: &wasm_bindgen::JsValue) -> String {
    let name = js_sys::Reflect::get(e, &"name".into()).ok().and_then(|n| n.as_string());
    crate::diag::js_failure(op, name.as_deref())
}

/// Register a browser `File` (or named `Blob`) at an unused virtual path; collisions get numbered names.
/// Name + size do not identify content: replacing an occupied path changes every project item referencing it.
pub fn register_blob(name: &str, blob: web_sys::Blob) -> (String, u32) {
    let size = blob.size() as u64;
    FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        let path = crate::names::virtual_path(name, |p| fs.entries.contains_key(p));
        let id = fs.next_id;
        fs.next_id += 1;
        fs.blobs.insert(id, blob);
        fs.entries.insert(path.clone(), Entry::Blob { id, size });
        fs.recount();
        (path, id)
    })
}

/// Mark the Blob currently registered at `path` as taken by a `file.import`; a cancelled prewarm
/// must then leave its registration and bytes in place for that import.
pub fn adopt_blob(path: &str) {
    FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        if let Some(id) = match fs.entries.get(path) {
            Some(Entry::Blob { id, .. }) => Some(*id),
            _ => None,
        } {
            fs.adopted.insert(id);
        }
    });
}

/// Drop a Blob registration that no import has taken yet (prewarm cancelled the import).
pub fn release_blob(path: &str, id: u32) {
    FS.with(|fs| {
        let mut fs = fs.borrow_mut();
        if fs.adopted.contains(&id) {
            return;
        }
        if matches!(fs.entries.get(path), Some(Entry::Blob { id: current, .. }) if *current == id) {
            let _ = fs.entries.remove(path);
        }
        fs.blobs.remove(&id);
        fs.chunks.retain(|(blob, _), _| *blob != id);
        fs.failed.retain(|(blob, _), _| *blob != id);
        fs.recount();
    });
}

/// Whether `[a, b)` of `path` is already in the Blob chunk cache (no read needed).
pub fn range_cached(path: &str, a: u64, b: u64) -> bool {
    FS.with(|fs| match fs.borrow().entries.get(path) {
        Some(Entry::Blob { id, size }) => {
            let (c0, c1) = (a / CHUNK, b.min(*size).div_ceil(CHUNK));
            let fs = fs.borrow();
            (c0..c1).all(|c| fs.chunks.contains_key(&(*id, c)))
        }
        _ => false,
    })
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
                Entry::Blob { size, .. } => (p.clone(), *size, "blob"),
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
            Entry::Blob { id, .. } => fs.blobs.get(id).cloned(),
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
        request(id, c);
        // keep a bounded number of reads in flight
        while inflight() >= 8 {
            sleep(2).await;
        }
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
        let blob = fs.blobs.get(&id)?.clone();
        fs.failed.remove(&(id, c));
        fs.inflight.insert((id, c));
        Some(blob)
    });
    let Some(blob) = blob else { return };
    let size = blob.size() as u64;
    let (a, b) = (c * CHUNK, ((c + 1) * CHUNK).min(size));
    let fut = blob.slice_with_f64_and_f64(a as f64, b as f64).map(|s| JsFuture::from(s.array_buffer()));
    wasm_bindgen_futures::spawn_local(async move {
        let r = match fut {
            Ok(f) => f.await.map(|buf| js_sys::Uint8Array::new(&buf).to_vec()),
            Err(e) => Err(e),
        };
        let wake = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.inflight.remove(&(id, c));
            // a blob replaced or dropped meanwhile: discard
            if fs.blobs.contains_key(&id) {
                match r {
                    Ok(v) => {
                        fs.clock += 1;
                        let t = fs.clock;
                        fs.bytes += v.len();
                        fs.chunks.insert((id, c), (v.into(), t));
                        fs.evict();
                    }
                    Err(e) => {
                        fs.failed.insert((id, c), format!("{e:?}"));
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
        if let Some(e) = FS.with(|fs| missing.iter().find_map(|c| fs.borrow().failed.get(&(self.id, *c)).cloned())) {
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

/// Key under which a write is ordered. The OPFS resolver collapses empty path parts, so its key
/// must do the same even though the virtual file table keeps the original strings.
fn write_key(path: &str) -> String {
    match path.strip_prefix("/opfs/") {
        Some(rel) => {
            let parts: Vec<_> = rel.split('/').filter(|p| !p.is_empty()).collect();
            format!("/opfs/{}", parts.join("/"))
        }
        None => path.to_owned(),
    }
}

/// Subtrees of the durable OPFS store that Browser Recovery owns. Ordinary file writes must not
/// touch them, whichever way the path is spelled (the key collapses repeated separators).
fn reserved_opfs(path: &str) -> Option<&'static str> {
    let key = write_key(path);
    if key.starts_with("/opfs/media/") {
        Some("the recovery media folder is reserved")
    } else if key.starts_with("/opfs/recovery/") {
        Some("the recovery folder is reserved")
    } else {
        None
    }
}

fn record_write(fs: &mut Fs, path: &str, export: Option<u64>) {
    fs.write_seq = fs.write_seq.saturating_add(1);
    fs.last_writes.insert(write_key(path), (fs.write_seq, export));
}

fn check_export_write(fs: &Fs, path: &str, token: u64) -> io::Result<()> {
    let Some(&(seq, writer)) = fs.last_writes.get(&write_key(path)) else {
        return Ok(());
    };
    let newer = match writer {
        Some(prev) => prev > token,
        None => seq > token,
    };
    if newer {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: the destination was replaced after this export started")));
    }
    Ok(())
}

impl WebServices {
    fn entry_reader(path: &str) -> io::Result<SharedReader> {
        FS.with(|fs| {
            let fs = fs.borrow();
            match fs.entries.get(path) {
                Some(Entry::Blob { id, size }) => Ok(Arc::new(BlobReader { id: *id, size: *size }) as SharedReader),
                Some(Entry::Mem(b)) => Ok(Arc::new(MemReader(b.clone())) as SharedReader),
                None => match fs.opfs_mem.get(&write_key(path)) {
                    Some(b) => Ok(Arc::new(MemReader(b.clone())) as SharedReader),
                    None => Err(not_found(path)),
                },
            }
        })
    }

    fn write_file_inner(&self, path: &str, data: &[u8], export: Option<u64>) -> io::Result<()> {
        if let Some(reason) = reserved_opfs(path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{path}: {reason}")));
        }
        if FS.with(|fs| matches!(fs.borrow().entries.get(path), Some(Entry::Blob { .. }))) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: an imported media file occupies this path")));
        }
        let opfs_rel = path.strip_prefix("/opfs/").map(str::to_owned);
        let hook = FS.with(|fs| -> io::Result<Option<Rc<dyn Fn(&str, &[u8])>>> {
            let mut fs = fs.borrow_mut();
            if let Some(token) = export {
                check_export_write(&fs, path, token)?;
            }
            record_write(&mut fs, path, export);
            if opfs_rel.is_some() {
                fs.opfs_mem.insert(write_key(path), Arc::from(data));
                Ok(None)
            } else {
                fs.entries.insert(path.to_string(), Entry::Mem(Arc::from(data)));
                Ok(fs.on_write.clone())
            }
        })?;
        if let Some(rel) = opfs_rel {
            crate::opfs::write(rel, data.to_vec());
            return Ok(());
        }
        if let Some(h) = hook {
            h(path, data);
        }
        Ok(())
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
        self.write_file_inner(path, data, None)
    }

    fn export_write_token(&self) -> Option<u64> {
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.write_seq = fs.write_seq.saturating_add(1);
            Some(fs.write_seq)
        })
    }

    fn write_export_file(&self, path: &str, data: &[u8], token: u64) -> io::Result<()> {
        self.write_file_inner(path, data, Some(token))
    }

    fn settle_relink_file(&self, path: &str, linked: bool) {
        crate::recovery::settle_provisional(path, linked);
    }

    fn exclusive_writes(&self, dir: &str) -> bool {
        dir != "/opfs" && !dir.starts_with("/opfs/")
    }

    fn supports_atomic_export_batches(&self, dir: &str) -> bool {
        self.exclusive_writes(dir) && !FS.with(|fs| fs.borrow().hosted)
    }

    fn write_export_stage(&self, path: &str, data: &[u8]) -> io::Result<()> {
        FS.with(|fs| {
            fs.borrow_mut().export_stages.insert(path.to_string(), Arc::from(data));
        });
        Ok(())
    }

    fn read_export_stage(&self, path: &str) -> io::Result<Vec<u8>> {
        FS.with(|fs| match fs.borrow().export_stages.get(path) {
            Some(bytes) => Ok(bytes.to_vec()),
            None => Err(not_found(path)),
        })
    }

    fn remove_export_stage(&self, path: &str) -> io::Result<()> {
        FS.with(|fs| fs.borrow_mut().export_stages.remove(path).map(|_| ()).ok_or_else(|| not_found(path)))
    }

    fn write_file_new(&self, path: &str, data: &[u8]) -> io::Result<()> {
        self.stage_export_sidecar(path, data)?;
        self.publish_export_sidecar(path)
    }

    fn write_files_new_exclusive(&self, files: &[(String, Vec<u8>)]) -> io::Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        for (path, _) in files {
            if path.starts_with("/opfs/") {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "exclusive OPFS writes are unavailable"));
            }
        }
        let published = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            let mut seen = HashSet::with_capacity(files.len());
            for (path, _) in files {
                if !seen.insert(path.as_str()) || fs.entries.contains_key(path) {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: file already exists")));
                }
            }
            let hook = fs.on_write.clone();
            let mut written = Vec::with_capacity(files.len());
            for (path, data) in files {
                let bytes: Arc<[u8]> = Arc::from(data.as_slice());
                fs.entries.insert(path.clone(), Entry::Mem(bytes.clone()));
                record_write(&mut fs, path, None);
                written.push((path.clone(), bytes));
            }
            Ok((hook, written))
        })?;
        if let Some(hook) = published.0 {
            for (path, bytes) in published.1 {
                hook(&path, &bytes);
            }
        }
        Ok(())
    }

    fn write_export_stages_new_exclusive(&self, files: &[(String, String)]) -> io::Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        for (_, path) in files {
            if path.starts_with("/opfs/") {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "exclusive OPFS writes are unavailable"));
            }
        }
        let published = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            let mut seen = HashSet::with_capacity(files.len());
            let mut seen_stages = HashSet::with_capacity(files.len());
            for (stage, path) in files {
                if !seen_stages.insert(stage.as_str()) {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{stage}: duplicate staging key")));
                }
                if !seen.insert(path.as_str()) || fs.entries.contains_key(path) {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: file already exists")));
                }
                if !fs.export_stages.contains_key(stage) {
                    return Err(not_found(stage));
                }
            }
            let hook = fs.on_write.clone();
            let mut written = Vec::with_capacity(files.len());
            for (stage, path) in files {
                let Some(bytes) = fs.export_stages.remove(stage) else { return Err(not_found(stage)) };
                fs.entries.insert(path.clone(), Entry::Mem(bytes.clone()));
                record_write(&mut fs, path, None);
                written.push((path.clone(), bytes));
            }
            Ok((hook, written))
        })?;
        if let Some(hook) = published.0 {
            for (path, bytes) in published.1 {
                hook(&path, &bytes);
            }
        }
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
            let bytes: Arc<[u8]> = Arc::from(data);
            fs.entries.insert(path.to_owned(), Entry::Mem(bytes.clone()));
            fs.staged_sidecars.insert(path.to_owned(), bytes);
            Ok(())
        })
    }

    fn publish_export_sidecar(&self, path: &str) -> io::Result<()> {
        let written = FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            let reserved = fs.staged_sidecars.get(path).cloned().ok_or_else(|| not_found(path))?;
            let Entry::Mem(bytes) = fs.entries.get(path).ok_or_else(|| not_found(path))? else { return Err(not_found(path)) };
            if !Arc::ptr_eq(bytes, &reserved) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: the sidecar path was replaced before publication")));
            }
            let bytes = bytes.clone();
            fs.staged_sidecars.remove(path);
            record_write(&mut fs, path, None);
            Ok((fs.on_write.clone(), bytes))
        })?;
        if let (Some(hook), bytes) = written {
            hook(path, &bytes);
        }
        Ok(())
    }

    fn verify_export_sidecar(&self, path: &str) -> io::Result<()> {
        FS.with(|fs| {
            let fs = fs.borrow();
            let reserved = fs.staged_sidecars.get(path).ok_or_else(|| not_found(path))?;
            let Entry::Mem(bytes) = fs.entries.get(path).ok_or_else(|| not_found(path))? else { return Err(not_found(path)) };
            if !Arc::ptr_eq(bytes, reserved) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{path}: the sidecar path was replaced before publication")));
            }
            Ok(())
        })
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
            if let Some(reserved) = fs.staged_sidecars.remove(path) {
                // A replacement written after the reservation belongs to its own writer; settling
                // the old export must neither delete it nor claim its bytes.
                if matches!(fs.entries.get(path), Some(Entry::Mem(bytes)) if Arc::ptr_eq(bytes, &reserved)) {
                    fs.entries.remove(path);
                }
                return Ok(());
            }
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

    fn file_token(&self, path: &str) -> io::Result<Option<String>> {
        FS.with(|fs| match fs.borrow().entries.get(path) {
            Some(Entry::Blob { id, .. }) => Ok(Some(id.to_string())),
            Some(Entry::Mem(_)) => Ok(None),
            None => Err(not_found(path)),
        })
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

    fn export_staging(&self) -> bool {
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
    fn a_delayed_export_does_not_replace_a_newer_output_or_durable_opfs_file() {
        let host = WebServices;
        let path = "/exports/ordered-test.png";
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.on_write = None;
            fs.entries.remove(path);
            fs.last_writes.clear();
            fs.write_seq = 0;
        });
        let old = host.export_write_token().unwrap();
        let new = host.export_write_token().unwrap();
        host.write_export_file(path, b"new", new).unwrap();
        assert_eq!(host.write_export_file(path, b"old", old).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(host.read_file(path).unwrap(), b"new");
        let started = host.export_write_token().unwrap();
        host.write_file(path, b"user").unwrap();
        assert_eq!(host.write_export_file(path, b"late", started).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(host.read_file(path).unwrap(), b"user");

        // The durable OPFS resolver collapses repeated separators, so ordering must use that key.
        let mut fs = Fs::default();
        record_write(&mut fs, "/opfs/renders/frame.png", Some(1));
        assert!(check_export_write(&fs, "/opfs/renders//frame.png", 0).is_err());
        assert!(check_export_write(&fs, "/opfs/renders/frame.png", 2).is_ok());
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.remove(path);
            fs.last_writes.clear();
            fs.write_seq = 0;
        });
    }

    #[test]
    fn a_page_host_is_not_offered_an_all_or_none_batch_handoff() {
        let host = WebServices;
        set_hosted(true);
        assert!(!host.supports_atomic_export_batches("/exports"));
        set_hosted(false);
        assert!(host.supports_atomic_export_batches("/exports"));
    }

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
        assert_eq!(host.publish_export_sidecar(path).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(downloads.borrow().is_empty());

        host.stage_export_sidecar(path, b"retry").unwrap();
        host.publish_export_sidecar(path).unwrap();
        assert_eq!(*downloads.borrow(), [(path.to_owned(), b"retry".to_vec())]);
        host.remove_file(path).unwrap();

        let replaced = "/exports/replaced-caption-test.srt";
        host.stage_export_sidecar(replaced, b"reserved").unwrap();
        host.write_file(replaced, b"standalone").unwrap();
        downloads.borrow_mut().clear();
        assert_eq!(host.publish_export_sidecar(replaced).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(downloads.borrow().is_empty());
        // The rejected replacement keeps its reservation until the export settles it.
        assert!(FS.with(|fs| fs.borrow().staged_sidecars.contains_key(replaced)));
        host.remove_file(replaced).unwrap();
        assert_eq!(host.read_file(replaced).unwrap(), b"standalone");
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.remove(path);
            fs.entries.remove(replaced);
            fs.on_write = None;
        });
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

    #[test]
    fn an_opfs_save_is_readable_in_the_same_session() {
        let host = WebServices;
        let path = "/opfs/session-reopen-test.fcproj";
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.on_write = None;
            fs.opfs_mem.remove(&write_key(path));
        });
        host.write_file(path, b"project bytes").unwrap();
        assert!(FS.with(|fs| !fs.borrow().entries.contains_key(path)), "OPFS stays out of the virtual file table");
        assert_eq!(host.read_file(path).unwrap(), b"project bytes");
        assert_eq!(host.read_file_bounded(path, 100).unwrap(), b"project bytes");
        assert_eq!(host.file_size(path).unwrap(), 13);
        FS.with(|fs| fs.borrow_mut().opfs_mem.remove(&write_key(path)));
    }

    #[test]
    fn the_recovery_folder_is_reserved_in_every_spelling() {
        let host = WebServices;
        FS.with(|fs| fs.borrow_mut().opfs_mem.clear());
        for path in ["/opfs/recovery/snapshot.fcproj", "/opfs//recovery//snapshot.fcproj", "/opfs/recovery/meta.json", "/opfs/media/x.wav"] {
            assert_eq!(host.write_file(path, b"copy").unwrap_err().kind(), io::ErrorKind::PermissionDenied, "{path}");
        }
        assert!(FS.with(|fs| fs.borrow().opfs_mem.is_empty()));
        assert!(reserved_opfs("/opfs/recoveryx/a").is_none());
        assert!(reserved_opfs("/exports/recovery/a").is_none());
    }

    #[test]
    fn an_ordinary_write_does_not_replace_registered_media() {
        let host = WebServices;
        let path = "/files/late-export-test.png";
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.on_write = None;
            fs.entries.insert(path.into(), Entry::Blob { id: 77, size: 12 });
        });
        assert_eq!(host.write_file(path, b"late export").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(FS.with(|fs| matches!(fs.borrow().entries.get(path), Some(Entry::Blob { id: 77, size: 12 }))));
        FS.with(|fs| {
            let mut fs = fs.borrow_mut();
            fs.entries.remove(path);
        });
    }
}
