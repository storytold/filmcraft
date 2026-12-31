//! On-demand fetcher for craft-fonts interface faces served beside the wasm under `fonts/ui/`.
//!
//! `craft::ui::fonts::UiFonts` calls [`BrowserFetcher`] when the UI needs a character covered by
//! a `SERVED_FONTS` face that is not yet loaded. The browser verifies each file against its
//! SHA-256 Subresource Integrity value; failed fetches are logged and retried with backoff by
//! the font stack.

use std::cell::RefCell;

use craft::ui::fonts::{FetchDone, FetchWake, FontFetcher};
use filmcraft_text::fonts::{FetchRetry, hosted};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;

/// Per-face download timeout (ms).
const FETCH_TIMEOUT_MS: i32 = 120_000;

thread_local! {
    /// Per-face retry/dedup state for served faces requested by document/title text.
    static DOC_RETRY: RefCell<FetchRetry<(&'static str, &'static str)>> = RefCell::new(FetchRetry::default());
}

// The manifest can name many collections. Fetch one file at a time to bound
// in-flight bytes, and charge each retained collection just once.
#[derive(Default)]
struct Downloads {
    pending: std::collections::VecDeque<(&'static str, [u8; 32])>,
    running: bool,
    retained: usize,
}

thread_local! {
    static HOST: RefCell<Downloads> = RefCell::new(Downloads::default());
}

const MANIFEST: &str = "fonts/manifest.txt";
const MAX_FILE: usize = 32 * 1024 * 1024;
const MAX_RETAINED: usize = 96 * 1024 * 1024;

// A repaint alone can reuse the paused Program monitor's frame with the
// previous fallback font. Refresh its revision without dirtying the project.
fn refresh_titles() {
    crate::post(|web, ctx| {
        web.app.session.bump_view();
        ctx.request_repaint();
    });
}

fn load_manifest() {
    hosted::manifest_pending(true);
    wasm_bindgen_futures::spawn_local(async move {
        let fetched = fetch_bytes(MANIFEST, "", FETCH_TIMEOUT_MS).await;
        hosted::manifest_pending(false);
        let bytes = match fetched {
            Ok(bytes) => bytes,
            Err(e) => {
                log::debug!("Optional font manifest unavailable: {e}");
                return;
            }
        };
        let result = std::str::from_utf8(&bytes).map_err(|e| e.to_string()).and_then(|text| hosted::install(text, enqueue));
        match result {
            Ok(()) if !hosted::families().is_empty() => refresh_titles(),
            Ok(()) => {}
            Err(e) => log::warn!("Invalid {MANIFEST}: {e}"),
        }
    });
}

fn enqueue(path: &'static str, digest: [u8; 32]) {
    let start = HOST.with(|queue| {
        let mut q = queue.borrow_mut();
        q.pending.push_back((path, digest));
        !std::mem::replace(&mut q.running, true)
    });
    if !start {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        while let Some((path, digest)) = HOST.with(|q| q.borrow_mut().pending.pop_front()) {
            let sri = format!("sha256-{}", filmcraft_engine::project::gtemplate::base64_encode(&digest));
            // Retry a transport failure once even if a cached title never resolves
            // its font again. Keep the request pending throughout the backoff.
            let fetched = match fetch_attempt(path, &sri, FETCH_TIMEOUT_MS).await {
                Err(FetchError::Transient(_)) => {
                    let delay = FetchRetry::<&str>::RETRY_FIRST_SECS;
                    crate::fs::sleep((delay * 1000.0) as i32).await;
                    fetch_bytes(path, &sri, FETCH_TIMEOUT_MS).await
                }
                result => result.map_err(FetchError::message),
            };
            let result = fetched.and_then(|bytes| {
                let len = bytes.len();
                if HOST.with(|q| q.borrow().retained.saturating_add(len) > MAX_RETAINED) {
                    return Err("document font byte limit reached".to_owned());
                }
                if !register_faces(&bytes, Some(path)) {
                    return Err("no matching font face at the listed index".to_owned());
                }
                Ok(len)
            });
            if result.is_err() {
                hosted::finish(path, &[]);
            }
            match result {
                Ok(len) => HOST.with(|q| q.borrow_mut().retained += len),
                Err(e) => log::warn!("Could not load document font {path}: {e}"),
            }
            refresh_titles();
        }
        HOST.with(|q| q.borrow_mut().running = false);
    });
}

fn now_secs() -> f64 {
    craft::platform::clock::monotonic_ms() / 1000.0
}

/// Install a hook so document/title text (`filmcraft_text::fonts::fallback_for`) also triggers
/// on-demand downloads of matching `SERVED_FONTS` faces, even when the UI itself never draws that
/// script (for example, a Hindi or Thai title in an English UI). Failed fetches retry directly
/// after backoff while keeping in-flight requests deduplicated, so an unchanged title whose layout
/// is already cached still recovers without an edit, UI font request, or reload.
pub fn install_document_font_hook(ctx: egui::Context) {
    load_manifest();
    filmcraft_text::fonts::set_missing_char_hook(move |c| {
        let Some(face) = filmcraft_text::fonts::SERVED_FONTS.iter().find(|f| f.covers(c)) else {
            return;
        };
        let key = (face.url, face.integrity);
        if !DOC_RETRY.with(|retry| retry.borrow_mut().begin(key, now_secs())) {
            return;
        }
        let ctx = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            loop {
                match fetch_bytes(face.url, face.integrity, FETCH_TIMEOUT_MS).await {
                    Ok(bytes) => {
                        DOC_RETRY.with(|retry| retry.borrow_mut().finish_ok(key));
                        register_document_font(&bytes);
                        ctx.request_repaint();
                        return;
                    }
                    Err(e) => {
                        let delay = DOC_RETRY.with(|retry| retry.borrow_mut().finish_err(key, now_secs()));
                        log::warn!("web document font fetch failed for {} (retrying in {delay}s): {e}", face.url);
                        let ms = (delay * 1000.0).ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
                        crate::fs::sleep(ms).await;
                        // Retry directly under the same dedup/backoff rules instead of waiting for a
                        // cached title to call `fallback_for` again. Exits if another fetch loaded it.
                        if !DOC_RETRY.with(|retry| retry.borrow_mut().begin(key, now_secs())) {
                            return;
                        }
                    }
                }
            }
        });
    });
}

/// Fetches served UI font faces using the browser's `fetch` API with Subresource Integrity.
pub struct BrowserFetcher;

impl FontFetcher for BrowserFetcher {
    fn fetch(&self, url: &'static str, integrity: &'static str, done: FetchDone) {
        wasm_bindgen_futures::spawn_local(async move {
            let result = fetch_bytes(url, integrity, FETCH_TIMEOUT_MS).await;
            match &result {
                // Also register fetched bytes in the text engine's font database so titles/captions
                // can fall back to them once loaded by the UI.
                Ok(bytes) => {
                    DOC_RETRY.with(|retry| retry.borrow_mut().finish_ok((url, integrity)));
                    register_document_font(bytes);
                }
                Err(e) => log::warn!("web UI font fetch failed for {url}: {e}"),
            }
            done(result);
        });
    }

    fn now(&self) -> f64 {
        now_secs()
    }

    fn after(&self, seconds: f64, wake: FetchWake) {
        let ms = (seconds * 1000.0).ceil().clamp(0.0, f64::from(i32::MAX)) as i32;
        wasm_bindgen_futures::spawn_local(async move {
            crate::fs::sleep(ms).await;
            wake();
        });
    }
}

enum FetchError {
    Transient(String),
    Rejected(String),
}

impl FetchError {
    fn message(self) -> String {
        match self {
            Self::Transient(e) | Self::Rejected(e) => e,
        }
    }
    fn network(e: wasm_bindgen::JsValue) -> Self {
        Self::Transient(js(e))
    }
}
impl From<String> for FetchError {
    fn from(e: String) -> Self {
        Self::Rejected(e)
    }
}
impl From<&str> for FetchError {
    fn from(e: &str) -> Self {
        Self::Rejected(e.to_owned())
    }
}

/// GET `url` (resolved by [`crate::asset_url`]) with Subresource Integrity `integrity`, aborted
/// after `timeout_ms`.
async fn fetch_bytes(url: &str, integrity: &str, timeout_ms: i32) -> Result<Vec<u8>, String> {
    fetch_attempt(url, integrity, timeout_ms).await.map_err(FetchError::message)
}

async fn fetch_attempt(url: &str, integrity: &str, timeout_ms: i32) -> Result<Vec<u8>, FetchError> {
    let window = web_sys::window().ok_or("no window")?;
    let abort = web_sys::AbortController::new().map_err(js)?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    if !integrity.is_empty() {
        init.set_integrity(integrity);
    }
    init.set_signal(Some(&abort.signal()));
    let on_timeout = {
        let abort = abort.clone();
        Closure::<dyn FnMut()>::new(move || abort.abort())
    };
    let timer = window.set_timeout_with_callback_and_timeout_and_arguments_0(on_timeout.as_ref().unchecked_ref(), timeout_ms).map_err(js)?;
    let result = async {
        let response: web_sys::Response =
            JsFuture::from(window.fetch_with_str_and_init(&crate::asset_url(url), &init)).await.map_err(FetchError::network)?.dyn_into().map_err(js)?;
        if !response.ok() {
            let message = format!("HTTP {} for {url}", response.status());
            return Err(match response.status() {
                408 | 429 | 500..=599 => FetchError::Transient(message),
                _ => FetchError::Rejected(message),
            });
        }
        // Enforce the limit on decoded bytes, including chunked or compressed responses.
        let limit = if url == MANIFEST { hosted::MAX_MANIFEST_BYTES } else { MAX_FILE };
        let reader = web_sys::ReadableStreamDefaultReader::new(&response.body().ok_or("missing font body")?).map_err(js)?;
        let mut bytes = Vec::new();
        loop {
            let part = JsFuture::from(reader.read()).await.map_err(FetchError::network)?;
            if js_sys::Reflect::get(&part, &"done".into()).map_err(js)?.is_truthy() {
                break;
            }
            let chunk: js_sys::Uint8Array = js_sys::Reflect::get(&part, &"value".into()).map_err(js)?.dyn_into().map_err(js)?;
            let len = chunk.length() as usize;
            let start = bytes.len();
            if len == 0 || len > limit - start {
                return Err("invalid or oversized font response".into());
            }
            bytes.resize(start + len, 0);
            chunk.copy_to(&mut bytes[start..]);
        }
        Ok(bytes)
    }
    .await;
    window.clear_timeout_with_handle(timer);
    if result.is_err() {
        abort.abort();
    }
    // Keep the closure alive until the timer can no longer fire.
    drop(on_timeout);
    result
}

/// Register fetched font bytes in the document font database, skipping duplicates already loaded.
fn register_document_font(bytes: &[u8]) {
    register_faces(bytes, None);
}

fn register_faces(bytes: &[u8], hosted_path: Option<&str>) -> bool {
    let data = std::sync::Arc::new(bytes.to_vec());
    let names = filmcraft_text::sfnt::read_faces_bytes(&data);
    let count = names.len();
    let faces: Vec<filmcraft_text::fonts::FaceInfo> = names
        .iter()
        .filter(|n| hosted_path.is_none_or(|path| hosted::listed(path, n)))
        .map(|n| filmcraft_text::fonts::FaceInfo {
            family: n.family.clone(),
            style: n.style.clone(),
            weight: n.weight,
            italic: n.italic,
            index: n.index,
            data: filmcraft_text::fonts::FaceData::Shared(std::sync::Arc::clone(&data)),
            origin: filmcraft_text::fonts::CRAFT_ORIGIN,
        })
        .collect();
    if !faces.is_empty() {
        struct BytesSource(Vec<filmcraft_text::fonts::FaceInfo>);
        impl filmcraft_text::fonts::FontSource for BytesSource {
            fn faces(&self) -> Vec<filmcraft_text::fonts::FaceInfo> {
                self.0.clone()
            }
        }
        // Catalog::add_bytes exposes an entire collection. Keep a partial
        // collection in the served list so unlisted faces stay private.
        if hosted_path.is_some() && count == faces.len() {
            use craft::font_catalog::{Catalog, Limits, Source};
            if let Err(e) = Catalog::global().add_bytes(bytes.to_vec(), Source::App, &Limits::default()) {
                log::warn!("Could not add hosted font to the picker: {e}");
            }
        }
        filmcraft_text::fonts::add_source(&BytesSource(faces));
        if let Some(path) = hosted_path {
            hosted::finish(path, &names);
        }
        return true;
    }
    false
}

fn js(e: wasm_bindgen::JsValue) -> String {
    format!("{e:?}")
}
