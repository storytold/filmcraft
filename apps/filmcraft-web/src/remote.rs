//! Explicit host registrations. Project paths alone never start a network request.
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Headers, RequestInit, Response};

use crate::ranges;

pub struct Remote {
    url: String,
    pub size: u64,
}

fn failure(_: JsValue) -> &'static str {
    // A browser error can include the whole signed URL.
    "remote media request failed"
}

pub async fn register(url: &str, path: &str, options: JsValue) -> Result<u64, &'static str> {
    if !ranges::valid_path(path) {
        return Err("expected a media path under /files/");
    }
    let window = web_sys::window().ok_or("no window")?;
    let base = window.location().href().map_err(failure)?;
    let url = web_sys::Url::new_with_base(url, &base).map_err(|_| "invalid media URL")?;
    if !matches!(url.protocol().as_str(), "http:" | "https:") || !url.username().is_empty() || !url.password().is_empty() {
        return Err("expected an HTTP(S) media URL without user information");
    }
    let size =
        if options.is_undefined() { JsValue::UNDEFINED } else { js_sys::Reflect::get(&options, &"size".into()).map_err(|_| "expected an options object")? };
    let url = url.href();
    let size = if size.is_undefined() {
        fetch(&url, None).await?.0
    } else {
        size.as_f64().and_then(ranges::file_size).ok_or("expected a positive safe integer size")?
    };
    crate::fs::register_remote(path, Remote { url, size })?;
    Ok(size)
}

impl Remote {
    pub async fn read(&self, start: u64, end: u64) -> Result<Vec<u8>, &'static str> {
        fetch(&self.url, Some((start, end, self.size))).await.map(|(_, bytes)| bytes)
    }
}

/// HEAD returns the length alone. A GET must supply exactly one requested chunk.
/// Keep the timeout active through the last byte so a stalled body cannot hold up export.
async fn fetch(url: &str, range: Option<(u64, u64, u64)>) -> Result<(u64, Vec<u8>), &'static str> {
    let window = web_sys::window().ok_or("no window")?;
    let abort = AbortController::new().map_err(failure)?;
    let init = RequestInit::new();
    init.set_signal(Some(&abort.signal()));
    if let Some((start, end, _)) = range {
        let headers = Headers::new().map_err(failure)?;
        headers.set("Range", &format!("bytes={start}-{}", end.saturating_sub(1))).map_err(failure)?;
        init.set_headers_headers(&headers);
    } else {
        init.set_method("HEAD");
    }
    let timeout = {
        let abort = abort.clone();
        Closure::<dyn FnMut()>::new(move || abort.abort())
    };
    let timer = window.set_timeout_with_callback_and_timeout_and_arguments_0(timeout.as_ref().unchecked_ref(), 30_000).map_err(failure)?;
    let result = async {
        let response: Response = JsFuture::from(window.fetch_with_str_and_init(url, &init)).await.map_err(failure)?.dyn_into().map_err(failure)?;
        let Some((start, end, size)) = range else {
            let size =
                response.headers().get("Content-Length").map_err(failure)?.and_then(|v| v.parse::<u64>().ok()).filter(|n| (1..=ranges::MAX_SIZE).contains(n));
            return size.filter(|_| response.status() == 200).map(|n| (n, Vec::new())).ok_or("HEAD needs a valid Content-Length or supply size");
        };
        let header = response.headers().get("Content-Range").map_err(failure)?.unwrap_or_default();
        if !ranges::check_range(response.status(), &header, start, end, size) {
            return Err("expected HTTP 206 with the requested Content-Range");
        }
        let expected = (end - start) as usize;
        // A server can lie about Content-Range. Bound the stream before copying it into wasm.
        let stream = response.body().ok_or("missing range body")?;
        let reader = web_sys::ReadableStreamDefaultReader::new(&stream).map_err(failure)?;
        let mut bytes = Vec::with_capacity(expected);
        loop {
            let part = JsFuture::from(reader.read()).await.map_err(failure)?;
            if js_sys::Reflect::get(&part, &"done".into()).map_err(failure)?.is_truthy() {
                break;
            }
            let value: js_sys::Uint8Array = js_sys::Reflect::get(&part, &"value".into()).map_err(failure)?.dyn_into().map_err(failure)?;
            let n = value.length() as usize;
            if n == 0 || n > expected - bytes.len() {
                return Err("unexpected range body length");
            }
            let pos = bytes.len();
            bytes.resize(pos + n, 0);
            value.copy_to(&mut bytes[pos..]);
        }
        if bytes.len() != expected {
            return Err("short range body");
        }
        Ok((size, bytes))
    }
    .await;
    window.clear_timeout_with_handle(timer);
    if result.is_err() {
        abort.abort();
    }
    result
}
