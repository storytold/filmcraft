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
use filmcraft_engine::project as filmcraft_project;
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

async fn same_epoch(epoch: u64) -> bool {
    on_ui(move |w, _| w.app.session.document_epoch == epoch).await
}

async fn prefetch_in_epoch(path: &str, start: u64, end: u64, epoch: u64) -> bool {
    fs::prefetch(path, start, end).await;
    same_epoch(epoch).await
}

/// Load what opening the file will read first: the container index. Stops early (false) when the
/// document changes while prefetching, so the batch does not continue in another project.
async fn prewarm(path: &str, size: u64, epoch: u64) -> bool {
    if !same_epoch(epoch).await {
        return false;
    }
    let head_len = size.min(64 << 10);
    if !prefetch_in_epoch(path, 0, head_len, epoch).await {
        return false;
    }
    let head = match fs::WebServices.read_range(path, 0, head_len as usize) {
        Ok(head) => head,
        Err(e) => {
            log::warn!("{}", crate::diag::io_failure("prewarm: reading the head", &e));
            return true;
        }
    };
    if filmcraft_codecs::mp4::sniff(&head) {
        // walk the top-level boxes to the `moov`
        let mut off = 0u64;
        for _ in 0..256 {
            if off + 8 > size {
                break;
            }
            // Cached headers need no UI handoff: scan them without yielding until a fetch waits.
            if !fs::range_cached(path, off, off + 16) && !prefetch_in_epoch(path, off, off + 16, epoch).await {
                return false;
            }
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
                if !fs::range_cached(path, off, off + len) && !prefetch_in_epoch(path, off, off + len, epoch).await {
                    return false;
                }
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
            if !prefetch_in_epoch(path, 0, size, epoch).await {
                return false;
            }
        } else {
            if !prefetch_in_epoch(path, 0, 8 << 20, epoch).await || !prefetch_in_epoch(path, size.saturating_sub(8 << 20), size, epoch).await {
                return false;
            }
        }
    } else if size <= 256 << 20 {
        // stills, WAV, compressed audio, captions: decoded/parsed whole
        if !prefetch_in_epoch(path, 0, size, epoch).await {
            return false;
        }
    }
    same_epoch(epoch).await
}

static NEXT_IMPORT_ID: AtomicU64 = AtomicU64::new(1);

/// `file.import` one path, retried while its bytes are loading, bound to `epoch`.
async fn import_path(path: String, bin: u64, epoch: u64) -> (Result<Value, String>, bool) {
    let import_id = format!("web-{}", NEXT_IMPORT_ID.fetch_add(1, Ordering::Relaxed));
    let mut dispatched = false;
    for _ in 0..2000 {
        let p = path.clone();
        let id = import_id.clone();
        let (r, pending, ran) = on_ui(move |w, _| {
            if w.app.session.document_epoch != epoch {
                return (Err("Nothing imported: another project opened meanwhile".to_string()), false, false);
            }
            if w.app.session.project.root.find_bin(filmcraft_engine::project::BinId(bin)).is_none() {
                w.app.session.abandon_interchange_preflight_for(&id);
                return (Err("Import canceled: the destination bin no longer exists".to_string()), false, false);
            }
            let _ = filmcraft_media::pending::take();
            let r = w.app.session.execute("file.import", json!({"paths": [p], "bin": bin, "importId": id})).map_err(|e| e.to_string());
            (r, filmcraft_media::pending::take(), true)
        })
        .await;
        dispatched |= ran;
        if ran {
            fs::adopt_blob(&path);
        }
        let failed = match &r {
            Ok(v) => v.get("errors").and_then(Value::as_array).is_some_and(|e| !e.is_empty()),
            Err(_) => true,
        };
        if failed && pending {
            fs::idle().await;
            continue;
        }
        if failed {
            let id = import_id.clone();
            on_ui(move |w, _| {
                if w.app.session.document_epoch == epoch {
                    w.app.session.abandon_interchange_preflight_for(&id);
                }
            })
            .await;
        }
        return (r, dispatched);
    }
    // The import is abandoned: drop only the media this attempt opened.
    let id = import_id.clone();
    on_ui(move |w, _| {
        if w.app.session.document_epoch == epoch {
            w.app.session.abandon_interchange_preflight_for(&id);
        }
    })
    .await;
    (Err(format!("{path}: timed out loading the file")), dispatched)
}

/// Import browser files (no copies). Project imports also report their sequences and missing media.
pub async fn import_files(files: Vec<web_sys::File>) -> Value {
    let epoch = on_ui(|w, _| w.app.session.document_epoch).await;
    import_files_into(files, None, epoch).await
}

/// [`import_files`] into `bin`, else the shown Project bin.
async fn import_files_into(files: Vec<web_sys::File>, bin: Option<u64>, epoch: u64) -> Value {
    // Capture the destination and the document together once per batch: navigation or another
    // project opened while prewarming must not redirect pending imports or reuse a bin id.
    let bin = on_ui(move |w, _| bin.unwrap_or_else(|| w.app.import_bin().0)).await;
    let mut items = Vec::new();
    let mut errors = Vec::new();
    let mut paths = Vec::new();
    let mut sequences = Vec::new();
    let mut documents = Vec::new();
    // the reports of other documents (caption files): what their readers skipped goes to the dialog
    let mut reports = Vec::new();
    let total = files.len();
    for (index, f) in files.into_iter().enumerate() {
        if !same_epoch(epoch).await {
            errors.push(json!("Nothing imported: another project opened meanwhile"));
            break;
        }
        let name = f.name();
        let size = f.size() as u64;
        let (path, blob_id) = fs::register_blob(&name, f.clone().into());
        if !prewarm(&path, size, epoch).await {
            fs::release_blob(&path, blob_id);
            errors.push(json!(format!("{name}: another project opened meanwhile")));
            break;
        }
        let (result, dispatched) = import_path(path.clone(), bin, epoch).await;
        let stale = !same_epoch(epoch).await;
        match result {
            Ok(v) => {
                items.extend(v.get("items").and_then(Value::as_array).cloned().unwrap_or_default());
                errors.extend(v.get("errors").and_then(Value::as_array).cloned().unwrap_or_default());
                if crate::host::is_project(&name) {
                    sequences.extend(v.get("sequences").and_then(Value::as_array).cloned().unwrap_or_default());
                    documents.extend(v.get("documents").and_then(Value::as_array).cloned().unwrap_or_default());
                } else {
                    crate::recovery::keep_media(&path, &f);
                    reports.extend(v.get("documents").and_then(Value::as_array).cloned().unwrap_or_default());
                }
                paths.push(json!(path));
            }
            Err(e) => {
                if !dispatched {
                    fs::release_blob(&path, blob_id);
                } else {
                    paths.push(json!(path));
                }
                errors.push(json!(e));
            }
        }
        if stale {
            if index + 1 < total {
                errors.push(json!("Nothing imported: another project opened meanwhile (remaining files skipped)"));
            }
            break;
        }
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
    result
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
    let (path, blob_id) = fs::register_blob(&name, blob);
    if !prewarm(&path, size, epoch).await {
        fs::release_blob(&path, blob_id);
        crate::post(move |w, _| w.app.status("Nothing imported: another project opened meanwhile"));
        return;
    }
    match import_path(path.clone(), bin, epoch).await {
        (Ok(v), _) => {
            if let Some(errors) = v.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) {
                let msg = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                crate::post(move |w, _| w.app.status(msg));
            }
        }
        (Err(e), dispatched) => {
            if !dispatched {
                fs::release_blob(&path, blob_id);
            }
            crate::post(move |w, _| w.app.status(e));
        }
    }
}

/// Whether the current project or any retained undo/redo snapshot uses the file at `path`.
fn session_uses_path(session: &filmcraft_engine::Session, path: &str) -> bool {
    let uses = |project: &filmcraft_project::Project| {
        project.items.values().any(|item| match &item.kind {
            filmcraft_project::ItemKind::Media(m) => {
                matches!(&m.media, filmcraft_project::MediaRef::File { path: p } if p.as_str() == path)
                    || m.proxy.as_ref().is_some_and(|proxy| matches!(proxy, filmcraft_project::MediaRef::File { path: p } if p.as_str() == path))
            }
            _ => false,
        })
    };
    uses(&session.project)
        || session.history.undo.iter().any(|(_, project, _, _)| uses(project))
        || session.history.redo.iter().any(|(_, project, _, _)| uses(project))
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
            (Some(file), Some(hint)) => relink_file(file, hint.command, hint.params, hint.dialog, hint.epoch),
            (Some(file), None) if !matches!(picked, filmcraft_ui_egui::ImportPick::Stale) => files.push((file, picked)),
            (Some(_), None) => {}
            (None, Some(_)) => app.status(format!("{} could not be read; Locate it again", handle.name)),
            (None, None) => {}
        }
    }
    wasm_bindgen_futures::spawn_local(async move {
        let (projects, rest): (Vec<_>, Vec<_>) =
            files.into_iter().partition(|(f, picked)| matches!(picked, filmcraft_ui_egui::ImportPick::Dropped) && crate::host::is_project(&f.name()));
        for (p, _) in projects {
            if let Err(e) = open_project_file(p).await {
                crate::post(move |w, _| w.app.status(e));
            }
        }
        let dropped_epoch = on_ui(|w, _| w.app.session.document_epoch).await;
        // one import per bin and document epoch: dropped files into the shown bin, each pick into
        // the bin it asked for in the document it was picked in
        let mut bins: Vec<((Option<u64>, u64), Vec<web_sys::File>)> = Vec::new();
        for (file, picked) in rest {
            let (bin, epoch) = match picked {
                filmcraft_ui_egui::ImportPick::Picked { bin, epoch } => (Some(bin.0), epoch),
                filmcraft_ui_egui::ImportPick::Dropped => (None, dropped_epoch),
                filmcraft_ui_egui::ImportPick::Stale => continue,
            };
            match bins.iter_mut().find(|((b, e), _)| *b == bin && *e == epoch) {
                Some((_, files)) => files.push(file),
                None => bins.push(((bin, epoch), vec![file])),
            }
        }
        for ((bin, epoch), media) in bins {
            if !same_epoch(epoch).await {
                continue;
            }
            import_files_into(media, bin, epoch).await;
        }
    });
}

fn relink_file(f: web_sys::File, command: String, mut params: Value, dialog: Option<craft::ui::dialog::DialogId>, epoch: u64) {
    if !params.is_object() {
        params = json!({});
    }
    crate::post(move |w, ctx| {
        if w.app.session.document_epoch != epoch {
            return;
        }
        // Link Media's Locate…: the dialog relinks it, asking the Script-marks question when the engine wants one.
        // An answer for a closed or replaced dialog is discarded, never falling back to an unguarded relink.
        let has_dialog = dialog.is_some();
        let (path, blob_id) = fs::register_blob(&f.name(), f.clone().into());
        if command == "media.relink"
            && let Some(instance) = dialog
        {
            if !filmcraft_ui_egui::panels::media_dialogs::locate_answered(ctx, params, path.clone(), instance, epoch) {
                fs::release_blob(&path, blob_id);
                return;
            }
            crate::recovery::provision(&path, blob_id, f);
            return;
        }
        crate::recovery::provision(&path, blob_id, f);
        let settle_path = path.clone();
        params["path"] = json!(path);
        // A header still being fetched is retried on a later frame, once its bytes have arrived.
        w.app.execute_in_document_when_loaded(&command, params, move |app, r| match r {
            Ok(v) => {
                let linked = v.get("relinked").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
                    || v.get("attached").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                let used = linked || session_uses_path(&app.session, &settle_path);
                crate::recovery::settle_provisional(&settle_path, used);
                if let Some(n) = v.get("relinked").and_then(Value::as_array).map(Vec::len).filter(|n| *n > 0) {
                    app.status(format!("Linked {n} clip(s)"));
                }
            }
            Err(e) => {
                // Only Link Media's dialog can resume a Script-marks review; a picker without a dialog
                // (Reconnect Full Resolution, Attach Proxies) has no one to answer it, so release the
                // provisional registration now.
                if !has_dialog || !e.contains(filmcraft_engine::relink::SCRIPT_MARKS_RELINK_REVIEW) {
                    // The file was picked for the document this action started in. If another
                    // document opened before the action failed, that document's history no longer
                    // shows the pick's path: keep the registration so the original project can
                    // resolve it again after reopen.
                    let used = app.session.document_epoch != epoch || session_uses_path(&app.session, &settle_path);
                    crate::recovery::settle_provisional(&settle_path, used);
                }
                app.status(e);
            }
        });
    });
}
