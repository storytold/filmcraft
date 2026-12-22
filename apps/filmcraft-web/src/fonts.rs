//! On-demand fetcher for craft-fonts interface faces served beside the wasm under `fonts/ui/`.
//!
//! `craft::ui::fonts::UiFonts` calls [`BrowserFetcher`] when the UI needs a character covered by
//! a `SERVED_FONTS` face that is not yet loaded. The browser verifies each file against its
//! SHA-256 Subresource Integrity value; failed fetches are logged and retried with backoff by
//! the font stack.

use std::cell::RefCell;

use craft::ui::fonts::{FetchDone, FetchWake, FontFetcher};
use filmcraft_text::fonts::FetchRetry;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;

/// Per-face download timeout (ms).
const FETCH_TIMEOUT_MS: i32 = 120_000;

thread_local! {
    /// Per-face retry/dedup state for served faces requested by document/title text.
    static DOC_RETRY: RefCell<FetchRetry<(&'static str, &'static str)>> = RefCell::new(FetchRetry::default());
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

/// GET `url` (resolved by [`crate::asset_url`]) with Subresource Integrity `integrity`, aborted
/// after `timeout_ms`.
async fn fetch_bytes(url: &str, integrity: &str, timeout_ms: i32) -> Result<Vec<u8>, String> {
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
            JsFuture::from(window.fetch_with_str_and_init(&crate::asset_url(url), &init)).await.map_err(js)?.dyn_into().map_err(js)?;
        if !response.ok() {
            return Err(format!("HTTP {} for {url}", response.status()));
        }
        let buffer = JsFuture::from(response.array_buffer().map_err(js)?).await.map_err(js)?;
        Ok(js_sys::Uint8Array::new(&buffer).to_vec())
    }
    .await;
    window.clear_timeout_with_handle(timer);
    // Keep the closure alive until the timer can no longer fire.
    drop(on_timeout);
    result
}

/// Register fetched font bytes in the document font database, skipping duplicates already loaded.
fn register_document_font(bytes: &[u8]) {
    let data = std::sync::Arc::new(bytes.to_vec());
    let faces: Vec<filmcraft_text::fonts::FaceInfo> = filmcraft_text::sfnt::read_faces_bytes(&data)
        .into_iter()
        .map(|n| filmcraft_text::fonts::FaceInfo {
            family: n.family,
            style: n.style,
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
        filmcraft_text::fonts::add_source(&BytesSource(faces));
    }
}

fn js(e: wasm_bindgen::JsValue) -> String {
    format!("{e:?}")
}
