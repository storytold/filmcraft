//! Getting browser-held files into the project through imports and project open.
//!
//! An import registers each `File` in [`crate::fs`] (no copy), prefetches the container index
//! (an MP4's `moov`, a small Matroska file whole, the head and tail of a large one), then runs
//! the engine's `file.import`. A read that has to wait for the browser makes the import retry
//! once the bytes are there, so imports never block the UI thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use filmcraft_engine::Services;
use filmcraft_ui_egui::FilmcraftApp;
use serde_json::{Value, json};
use wasm_bindgen_futures::JsFuture;

use crate::fs;

/// Run `f` on the UI thread (next frame) and wait for its result.
pub async fn on_ui<T: 'static>(f: impl FnOnce(&mut crate::WebApp, &egui::Context) -> T + 'static) -> T {
    let slot: Rc<RefCell<Option<T>>> = Rc::new(RefCell::new(None));
    let s = slot.clone();
    crate::post(move |w, c| *s.borrow_mut() = Some(f(w, c)));
    loop {
        if let Some(v) = slot.borrow_mut().take() {
            return v;
        }
        fs::sleep(5).await;
    }
}

fn be32(b: &[u8]) -> u64 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64
}

/// Load what opening the file will read first: the container index.
async fn prewarm(path: &str, size: u64) {
    let head_len = size.min(64 << 10);
    fs::prefetch(path, 0, head_len).await;
    let head = match fs::WebServices.read_range(path, 0, head_len as usize) {
        Ok(head) => head,
        Err(e) => {
            log::warn!("{}", crate::diag::io_failure("prewarm: reading the head", &e));
            return;
        }
    };
    if filmcraft_codecs::mp4::sniff(&head) {
        // walk the top-level boxes to the `moov`
        let mut off = 0u64;
        for _ in 0..256 {
            if off + 8 > size {
                break;
            }
            fs::prefetch(path, off, off + 16).await;
            let h = match fs::WebServices.read_range(path, off, 16) {
                Ok(h) => h,
                Err(e) => {
                    log::warn!("{}", crate::diag::io_failure(&format!("prewarm: reading the box header at {off}"), &e));
                    break;
                }
            };
            if h.len() < 8 {
                break;
            }
            let len = match be32(&h) {
                1 if h.len() >= 16 => (be32(&h[8..]) << 32) | be32(&h[12..]),
                0 => size - off,
                n => n,
            };
            if &h[4..8] == b"moov" {
                fs::prefetch(path, off, off + len).await;
                break;
            }
            if len < 8 {
                break;
            }
            off += len;
        }
    } else if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        // Matroska: opening scans every cluster header
        if size <= 192 << 20 {
            fs::prefetch(path, 0, size).await;
        } else {
            fs::prefetch(path, 0, 8 << 20).await;
            fs::prefetch(path, size.saturating_sub(8 << 20), size).await;
        }
    } else if size <= 256 << 20 {
        // stills, WAV, compressed audio, captions: decoded/parsed whole
        fs::prefetch(path, 0, size).await;
    }
}

static NEXT_IMPORT_ID: AtomicU64 = AtomicU64::new(1);

/// A destination bin id and the instance that held it when the batch was picked, or the binding
/// error that stops the group before it waits.
type DestinationBin = Result<(u64, u64), String>;

/// Capture the destination bin and its instance at batch start so a replacement bin with the same
/// numeric id cannot receive later files while they wait.
async fn destination_bin(bin: Option<u64>) -> DestinationBin {
    destination_bins(vec![bin]).await.pop().unwrap_or_else(|| Err("no destination bin".into()))
}

/// Capture the destination bin and its instance for every group in one UI-thread step, so a later
/// group cannot bind to a successor project while an earlier group's import waits.
async fn destination_bins(bins: Vec<Option<u64>>) -> Vec<DestinationBin> {
    on_ui(move |w, _| {
        bins.into_iter()
            .map(|bin| {
                let bin = match bin {
                    Some(bin) => filmcraft_engine::project::BinId(bin),
                    None => w.app.import_bin(),
                };
                match w.app.session.project.root.find_bin(bin) {
                    Some(found) => Ok((bin.0, found.instance)),
                    None => Err(format!("no bin {}", bin.0)),
                }
            })
            .collect()
    })
    .await
}

/// `file.import` one path, retried while its bytes are loading.
async fn import_path(path: String, bin: u64, bin_instance: u64) -> Result<Value, String> {
    let epoch = on_ui(|w, _| w.app.session.document_epoch).await;
    let import_id = format!("web-{}", NEXT_IMPORT_ID.fetch_add(1, Ordering::Relaxed));
    let mut stalls = 0u32;
    let mut opened = 0usize;
    while stalls < 2000 {
        let p = path.clone();
        let doc = path.clone();
        let id = import_id.clone();
        let (r, pending, stale, now_opened) = on_ui(move |w, _| {
            if w.app.session.document_epoch != epoch {
                return (Err(format!("{p}: another project opened meanwhile")), false, true, 0);
            }
            let _ = filmcraft_media::pending::take();
            let owner = id.clone();
            let params = json!({"paths": [p], "bin": bin, "binInstance": bin_instance, "importId": id});
            let r = w.app.session.execute("file.import", params).map_err(|e| e.to_string());
            let now_opened = w.app.session.interchange_preflight_opened_for(&owner, &doc);
            (r, filmcraft_media::pending::take(), false, now_opened)
        })
        .await;
        if stale {
            return r;
        }
        let failed = match &r {
            Ok(v) => v.get("errors").and_then(Value::as_array).is_some_and(|e| !e.is_empty()),
            Err(_) => true,
        };
        if failed && pending {
            if now_opened > opened {
                opened = now_opened;
                stalls = 0;
            } else {
                stalls += 1;
            }
            fs::idle().await;
            continue;
        }
        // A terminal result leaves no import to resume: release what this attempt opened.
        let id = import_id.clone();
        on_ui(move |w, _| {
            if w.app.session.document_epoch == epoch {
                w.app.session.abandon_interchange_preflight_for(&id);
            }
        })
        .await;
        return r;
    }
    // The import is abandoned: drop only the media this attempt opened.
    let id = import_id.clone();
    on_ui(move |w, _| {
        if w.app.session.document_epoch == epoch {
            w.app.session.abandon_interchange_preflight_for(&id);
        }
    })
    .await;
    Err(format!("{path}: timed out loading the file"))
}

/// Import browser files (no copies). Project imports also report their sequences and missing media.
pub async fn import_files(files: Vec<web_sys::File>) -> Value {
    let destination = destination_bin(None).await;
    import_files_into(files, destination).await
}

/// [`import_files`] into its bound destination (bin and instance captured before any wait).
async fn import_files_into(files: Vec<web_sys::File>, destination: DestinationBin) -> Value {
    let (bin, bin_instance) = match destination {
        Ok(destination) => destination,
        Err(e) => {
            let msg = e.clone();
            crate::post(move |w, _| w.app.status(msg));
            return json!({"items": [], "errors": [e], "paths": []});
        }
    };
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut paths = Vec::new();
    let mut sequences = Vec::new();
    let mut documents = Vec::new();
    for f in files {
        let name = f.name();
        let size = f.size() as u64;
        let path = fs::register_blob(&name, f.clone().into());
        prewarm(&path, size).await;
        match import_path(path.clone(), bin, bin_instance).await {
            Ok(v) => {
                items.extend(v.get("items").and_then(Value::as_array).cloned().unwrap_or_default());
                errors.extend(v.get("errors").and_then(Value::as_array).cloned().unwrap_or_default());
                if crate::host::is_project(&name) {
                    sequences.extend(v.get("sequences").and_then(Value::as_array).cloned().unwrap_or_default());
                    documents.extend(v.get("documents").and_then(Value::as_array).cloned().unwrap_or_default());
                } else {
                    crate::recovery::keep_media(&path, &f);
                }
            }
            Err(e) => errors.push(json!(e)),
        }
        paths.push(json!(path));
    }
    if !errors.is_empty() {
        let msg = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
        crate::post(move |w, _| w.app.status(msg));
    }
    let mut result = json!({"items": items, "errors": errors, "paths": paths});
    if !documents.is_empty() {
        result["sequences"] = json!(sequences);
        result["documents"] = json!(documents);
    }
    result
}

/// Open a `.fcproj` file picked or dropped by the user.
pub async fn open_project_file(file: web_sys::File) -> Result<Value, String> {
    let buf = JsFuture::from(file.array_buffer()).await.map_err(|e| format!("{e:?}"))?;
    open_project_bytes(format!("/projects/{}", file.name()), js_sys::Uint8Array::new(&buf).to_vec()).await
}

/// Open a `.fcproj` handed over as bytes (a host's `filmcraft:open`) at a virtual `/projects/`
/// path, like a picked or dropped project: into the file table, then `file.open`. Both wait for the
/// UI thread, which hands over what was saved before first: that may be at the same path.
pub async fn open_project_bytes(path: String, bytes: Vec<u8>) -> Result<Value, String> {
    on_ui(move |w, _| {
        fs::put(&path, bytes);
        w.app.session.execute("file.open", json!({ "path": path })).map_err(|e| e.to_string())
    })
    .await
}

/// Import a file handed over by a host (`filmcraft:open`): registered like a dropped file (a
/// `Blob` under `/files`, never copied whole), the container index prefetched, then
/// `file.import`. Media from the host is not kept for crash recovery: host sessions don't
/// recover.
pub async fn import_blob(name: String, blob: web_sys::Blob) {
    let (bin, bin_instance) = match destination_bin(None).await {
        Ok(destination) => destination,
        Err(e) => {
            crate::post(move |w, _| w.app.status(e));
            return;
        }
    };
    let size = blob.size() as u64;
    let path = fs::register_blob(&name, blob);
    prewarm(&path, size).await;
    match import_path(path, bin, bin_instance).await {
        Ok(v) => {
            if let Some(errors) = v.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) {
                let msg = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                crate::post(move |w, _| w.app.status(msg));
            }
        }
        Err(e) => crate::post(move |w, _| w.app.status(e)),
    }
}

/// Resolve the browser-held files in an intake batch and import or relink them. Files that File ›
/// Import picked (known by their handles) are all imported into the bin it asked for, projects too
/// (into the current project); dropped projects open, and other dropped files import.
pub fn take_dropped(app: &mut FilmcraftApp, dropped: Vec<craft::platform::open::DroppedFile>) {
    let mut files = Vec::new();
    for f in dropped {
        let Some(handle) = f.handle else { continue };
        // Only the file that answered a Locate pick relinks; a file dropped meanwhile imports.
        let relink = app.take_relink_pick(handle.key);
        let picked = app.take_pending_import(handle.key);
        match (craft::platform::browser_files::take_file(&handle), relink) {
            (Some(file), Some((command, params))) => relink_file(file, command, params),
            (Some(file), None) => files.push((file, picked)),
            (None, Some(_)) => app.status(format!("{} could not be read; Locate it again", handle.name)),
            (None, None) => {}
        }
    }
    wasm_bindgen_futures::spawn_local(async move {
        let (projects, rest): (Vec<_>, Vec<_>) = files.into_iter().partition(|(f, picked)| picked.is_none() && crate::host::is_project(&f.name()));
        for (p, _) in projects {
            if let Err(e) = open_project_file(p).await {
                crate::post(move |w, _| w.app.status(e));
            }
        }
        // one import per bin: the dropped files into the shown bin, each pick into the bin it asked for
        let mut bins: Vec<(Option<u64>, Vec<web_sys::File>)> = Vec::new();
        for (file, picked) in rest {
            let bin = picked.map(|bin| bin.0);
            match bins.iter_mut().find(|(b, _)| *b == bin) {
                Some((_, files)) => files.push(file),
                None => bins.push((bin, vec![file])),
            }
        }
        if !bins.is_empty() {
            // Bind every group after any project open and before the first import group waits.
            let destinations = destination_bins(bins.iter().map(|(bin, _)| *bin).collect()).await;
            for ((_, media), destination) in bins.into_iter().zip(destinations) {
                import_files_into(media, destination).await;
            }
        }
    });
}

fn relink_file(f: web_sys::File, command: String, mut params: Value) {
    wasm_bindgen_futures::spawn_local(async move {
        let path = fs::register_blob(&f.name(), f.clone().into());
        crate::recovery::keep_media(&path, &f);
        if !params.is_object() {
            params = json!({});
        }
        params["path"] = json!(path);
        crate::post(move |w, ctx| {
            // Link Media's Locate…: the dialog relinks it, asking the Script-marks question when the engine wants one.
            if command == "media.relink" {
                match filmcraft_ui_egui::panels::media_dialogs::locate_answered(ctx, params, path) {
                    Ok(()) => return,
                    Err(back) => params = back,
                }
            }
            // A header still being fetched is retried on a later frame, once its bytes have arrived.
            w.app.execute_in_document_when_loaded(&command, params, |app, r| match r {
                Ok(v) => {
                    filmcraft_ui_egui::clear_replaced_request_status(app);
                    if let Some(n) = v.get("relinked").and_then(Value::as_array).map(Vec::len) {
                        app.status(format!("Linked {n} clip(s)"));
                    }
                }
                Err(e) => app.status(e),
            });
        });
    });
}
