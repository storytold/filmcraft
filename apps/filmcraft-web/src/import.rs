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

/// Release a registered Blob only when the open project does not reference its path.
async fn release_blob_if_unused(path: String) {
    on_ui(move |w, _| {
        let referenced = w.app.session.project.items.values().any(|item| match &item.kind {
            filmcraft_engine::project::ItemKind::Media(m) => {
                matches!(&m.media, filmcraft_engine::project::MediaRef::File { path: p } if p == &path)
                    || m.proxy.as_ref().is_some_and(|proxy| matches!(proxy, filmcraft_engine::project::MediaRef::File { path: p } if p == &path))
            }
            _ => false,
        });
        if !referenced {
            fs::release_blob(&path);
        }
    })
    .await;
}

enum ImportPathOutcome {
    Done(Result<Value, String>),
    CommittedTimeout(String),
    Cancelled { dispatched: bool },
}

async fn path_committed(path: &str, epoch: u64) -> bool {
    let path = path.to_string();
    on_ui(move |w, _| {
        w.app.session.document_epoch == epoch
            && w.app
                .session
                .project
                .items
                .values()
                .any(|it| it.as_media().is_some_and(|m| matches!(&m.media, filmcraft_engine::project::MediaRef::File { path: p } if p == &path)))
    })
    .await
}

/// `file.import` one path, retried while its bytes are loading.
async fn import_path(path: String, bin: u64, epoch: u64) -> ImportPathOutcome {
    let import_id = format!("web-{}", NEXT_IMPORT_ID.fetch_add(1, Ordering::Relaxed));
    let mut dispatched = false;
    for _ in 0..2000 {
        let p = path.clone();
        let id = import_id.clone();
        let (r, pending, stale) = on_ui(move |w, _| {
            if w.app.session.document_epoch != epoch {
                return (Err(format!("{p}: another project opened meanwhile")), false, true);
            }
            let _ = filmcraft_media::pending::take();
            let r = w.app.session.execute("file.import", json!({"paths": [p], "bin": bin, "importId": id})).map_err(|e| e.to_string());
            (r, filmcraft_media::pending::take(), false)
        })
        .await;
        if stale {
            return ImportPathOutcome::Cancelled { dispatched };
        }
        // An attempt reached the engine: it may already have linked this file to an item.
        dispatched = true;
        let failed = match &r {
            Ok(v) => v.get("errors").and_then(Value::as_array).is_some_and(|e| !e.is_empty()),
            Err(_) => true,
        };
        if failed && pending {
            fs::idle().await;
            continue;
        }
        if failed {
            // A terminal failure leaves no import to resume: release what this attempt opened.
            let id = import_id.clone();
            on_ui(move |w, _| {
                if w.app.session.document_epoch == epoch {
                    w.app.session.abandon_interchange_preflight_for(&id);
                }
            })
            .await;
        }
        return ImportPathOutcome::Done(r);
    }
    // The import is abandoned: drop only the media this attempt opened.
    let id = import_id.clone();
    on_ui(move |w, _| {
        if w.app.session.document_epoch == epoch {
            w.app.session.abandon_interchange_preflight_for(&id);
        }
    })
    .await;
    let message = format!("{path}: timed out loading the file");
    if path_committed(&path, epoch).await { ImportPathOutcome::CommittedTimeout(message) } else { ImportPathOutcome::Done(Err(message)) }
}

/// The result of one import batch and whether a project switch cancelled the remaining files.
struct ImportBatch {
    value: Value,
    cancelled: bool,
}

/// Import browser files (no copies). Project imports also report their sequences and missing media.
pub async fn import_files(files: Vec<web_sys::File>) -> Value {
    // Capture once per batch: navigation while prewarming must not redirect pending imports.
    let (bin, epoch) = on_ui(move |w, _| (w.app.import_bin().0, w.app.session.document_epoch)).await;
    import_files_into(files, Some(bin), epoch).await.value
}

/// [`import_files`] into `bin`, else the shown Project bin, with the batch's captured document epoch.
/// A project switch cancels the rest of the batch and returns the completed paths and earlier
/// errors, without the old project's item IDs.
async fn import_files_into(files: Vec<web_sys::File>, bin: Option<u64>, epoch: u64) -> ImportBatch {
    let bin = match bin {
        Some(bin) => bin,
        None => on_ui(move |w, _| w.app.import_bin().0).await,
    };
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut paths = Vec::new();
    let mut sequences = Vec::new();
    let mut documents = Vec::new();
    // the reports of other documents (caption files): what their readers skipped goes to the dialog
    let mut reports = Vec::new();
    for f in files {
        if on_ui(move |w, _| w.app.session.document_epoch).await != epoch {
            return ImportBatch { value: json!({"items": [], "errors": errors, "paths": paths, "cancelled": true}), cancelled: true };
        }
        let name = f.name();
        let size = f.size() as u64;
        let path = fs::register_blob(&name, f.clone().into());
        prewarm(&path, size).await;
        match import_path(path.clone(), bin, epoch).await {
            ImportPathOutcome::Cancelled { dispatched } => {
                if !dispatched {
                    release_blob_if_unused(path.clone()).await;
                } else if !crate::host::is_project(&name) {
                    // The import reached the engine and may have linked clips, which a saved or
                    // recovered project then names: keep the media for recovery as success does.
                    crate::recovery::keep_media(&path, &f);
                }
                return ImportBatch { value: json!({"items": [], "errors": errors, "paths": paths, "cancelled": true}), cancelled: true };
            }
            ImportPathOutcome::Done(Ok(v)) => {
                items.extend(v.get("items").and_then(Value::as_array).cloned().unwrap_or_default());
                errors.extend(v.get("errors").and_then(Value::as_array).cloned().unwrap_or_default());
                if crate::host::is_project(&name) {
                    sequences.extend(v.get("sequences").and_then(Value::as_array).cloned().unwrap_or_default());
                    documents.extend(v.get("documents").and_then(Value::as_array).cloned().unwrap_or_default());
                } else {
                    crate::recovery::keep_media(&path, &f);
                    reports.extend(v.get("documents").and_then(Value::as_array).cloned().unwrap_or_default());
                }
            }
            ImportPathOutcome::Done(Err(e)) => errors.push(json!(e)),
            ImportPathOutcome::CommittedTimeout(e) => {
                if !crate::host::is_project(&name) {
                    crate::recovery::keep_media(&path, &f);
                }
                errors.push(json!(e));
            }
        }
        paths.push(json!(path));
    }
    if on_ui(move |w, _| w.app.session.document_epoch).await != epoch {
        return ImportBatch { value: json!({"items": [], "errors": errors, "paths": paths, "cancelled": true}), cancelled: true };
    }
    if !errors.is_empty() {
        let msg = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
        crate::post(move |w, _| w.app.status(msg));
    }
    if !reports.is_empty() {
        let reports = json!({"documents": reports});
        crate::post(move |w, _| filmcraft_ui_egui::panels::caption_import::show_documents(&mut w.app, &reports));
    }
    let mut result = json!({"items": items, "errors": errors, "paths": paths});
    if !documents.is_empty() {
        result["sequences"] = json!(sequences);
        result["documents"] = json!(documents);
    }
    ImportBatch { value: result, cancelled: false }
}

/// Open a `.fcproj` file picked or dropped by the user.
pub async fn open_project_file(file: web_sys::File) -> Result<Value, String> {
    let buf = JsFuture::from(file.array_buffer()).await.map_err(|e| format!("{e:?}"))?;
    let path = format!("/projects/{}", file.name());
    let bytes = js_sys::Uint8Array::new(&buf).to_vec();
    on_ui(move |w, _| open_project_bytes(&mut w.app.session, &path, bytes)).await
}

/// Open a `.fcproj` handed over as bytes (a host's `filmcraft:open`) at a virtual `/projects/`
/// path. Call on the UI thread after handing over any save at the same path.
pub fn open_project_bytes(session: &mut filmcraft_engine::Session, path: &str, bytes: Vec<u8>) -> Result<Value, String> {
    fs::put(path, bytes);
    session.execute("file.open", json!({ "path": path })).map_err(|e| e.to_string())
}

/// Import a file handed over by a host (`filmcraft:open`): registered like a dropped file (a
/// `Blob` under `/files`, never copied whole), the container index prefetched, then
/// `file.import`. Media from the host is not kept for crash recovery: host sessions don't
/// recover.
pub async fn import_blob(name: String, blob: web_sys::Blob) {
    let (bin, epoch) = on_ui(|w, _| (w.app.import_bin().0, w.app.session.document_epoch)).await;
    let size = blob.size() as u64;
    let path = fs::register_blob(&name, blob);
    prewarm(&path, size).await;
    match import_path(path.clone(), bin, epoch).await {
        ImportPathOutcome::Done(Ok(v)) => {
            if let Some(errors) = v.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) {
                let msg = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                crate::post(move |w, _| w.app.status(msg));
            }
        }
        ImportPathOutcome::Done(Err(e)) | ImportPathOutcome::CommittedTimeout(e) => crate::post(move |w, _| w.app.status(e)),
        ImportPathOutcome::Cancelled { dispatched } => {
            if !dispatched {
                release_blob_if_unused(path.clone()).await;
            }
        }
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
        let epoch = on_ui(move |w, _| w.app.session.document_epoch).await;
        for (bin, media) in bins {
            if import_files_into(media, bin, epoch).await.cancelled {
                break;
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
                    if let Some(n) = v.get("relinked").and_then(Value::as_array).map(Vec::len) {
                        app.status(format!("Linked {n} clip(s)"));
                    }
                }
                Err(e) => app.status(e),
            });
        });
    });
}
