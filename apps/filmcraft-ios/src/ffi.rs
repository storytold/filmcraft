//! The C ABI the Swift app calls (`include/filmcraft_ios.h` declares it).
//!
//! The only module of this crate with `unsafe` code. Rules: every pointer argument is checked for
//! null before use; every `unsafe` block says why it is sound; no panic crosses into Swift (each entry
//! point runs under `catch_unwind` and reports the panic as an error); objects handed to Swift are
//! freed only through the matching `*_free` / `*_release` function.
//!
//! Ownership: `fc_host_new` returns a host Swift owns until `fc_host_free`. Strings returned are
//! freed with `fc_string_free`, frames with `fc_frame_release`, buffers with `fc_buffer_free`, audio
//! handles with `fc_audio_free`. Calls that return JSON answer `{"ok":true,"result":…}` or
//! `{"ok":false,"error":"…"}`.

use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::frames::Frame;
use crate::host::{Config, FrameAsk, Host};
use crate::player::Player;

/// A byte buffer handed to Swift (scope images, waveform peaks).
pub struct FcBuffer(Vec<u8>);

fn into_c_string(s: String) -> *mut c_char {
    // JSON never holds a raw NUL (serde escapes it), but a message might: drop them rather than fail
    let s = if s.contains('\0') { s.replace('\0', "") } else { s };
    CString::new(s).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

fn wrap(r: Result<Value, String>) -> Value {
    match r {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}

fn envelope(r: Result<Value, String>) -> *mut c_char {
    into_c_string(wrap(r).to_string())
}

/// [`fc_call`] without the C strings: the envelope it answers.
pub fn call(h: &Host, method: &str, params: &Value) -> Value {
    wrap(catch_unwind(AssertUnwindSafe(|| dispatch(h, method, params))).unwrap_or_else(|p| Err(format!("the engine panicked: {}", panic_message(p)))))
}

/// [`fc_execute`] without the C strings: the envelope it answers.
pub fn execute(h: &Host, command: &str, params: Value) -> Value {
    wrap(catch_unwind(AssertUnwindSafe(|| h.execute(command, params))).unwrap_or_else(|p| Err(format!("the engine panicked: {}", panic_message(p)))))
}

fn panic_message(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown panic".into())
}

/// Read a C string argument (null or invalid UTF-8 = an error).
///
/// # Safety
/// `p` is null or points to a NUL-terminated string that stays valid for the call.
unsafe fn arg<'a>(p: *const c_char, what: &str) -> Result<&'a str, String> {
    if p.is_null() {
        return Err(format!("missing {what}"));
    }
    // SAFETY: not null, and the caller guarantees a NUL-terminated string valid for this call.
    unsafe { CStr::from_ptr(p) }.to_str().map_err(|_| format!("{what} is not UTF-8"))
}

/// Parse a JSON argument; null or empty is `{}`.
///
/// # Safety
/// As [`arg`].
unsafe fn json_arg(p: *const c_char, what: &str) -> Result<Value, String> {
    if p.is_null() {
        return Ok(json!({}));
    }
    // SAFETY: forwarded from the caller's guarantee.
    let s = unsafe { arg(p, what) }?;
    if s.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(s).map_err(|e| format!("{what}: {e}"))
}

/// # Safety
/// `host` is null or a pointer `fc_host_new` returned and `fc_host_free` has not freed.
unsafe fn host_ref<'a>(host: *const Host) -> Option<&'a Host> {
    // SAFETY: the caller guarantees a live host or null; `as_ref` maps null to None.
    unsafe { host.as_ref() }
}

/// Start the engine. `config_json` is a [`Config`]. On failure returns null and, when `error` is
/// not null, a message there (free it with `fc_string_free`).
///
/// # Safety
/// `config_json` is a NUL-terminated UTF-8 string; `error` is null or a writable `char *` slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_host_new(config_json: *const c_char, error: *mut *mut c_char) -> *mut Host {
    // SAFETY: the caller guarantees the string argument.
    let made = catch_unwind(AssertUnwindSafe(|| -> Result<Host, String> {
        // SAFETY: as above.
        let cfg: Config = serde_json::from_value(unsafe { json_arg(config_json, "config") }?).map_err(|e| format!("config: {e}"))?;
        Host::new(cfg)
    }));
    let message = match made {
        Ok(Ok(host)) => return Box::into_raw(Box::new(host)),
        Ok(Err(e)) => e,
        Err(p) => format!("the engine panicked while starting: {}", panic_message(p)),
    };
    if !error.is_null() {
        // SAFETY: not null, and the caller guarantees a writable slot.
        unsafe { *error = into_c_string(message) };
    }
    std::ptr::null_mut()
}

/// Stop the engine (auto-save flushed, playback stopped) and free it.
///
/// # Safety
/// `host` is null or a live pointer from `fc_host_new`; it must not be used afterwards, and no
/// other thread may be inside a call on it (the audio callback uses its own `FcAudio` handle).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_host_free(host: *mut Host) {
    if host.is_null() {
        return;
    }
    // SAFETY: not null; the caller guarantees it came from `fc_host_new` and is freed once.
    let host = unsafe { Box::from_raw(host) };
    let _ = catch_unwind(AssertUnwindSafe(|| host.shutdown()));
    drop(host);
}

/// Run engine command `command` with `params_json` (null = `{}`).
///
/// # Safety
/// `host` is a live host; the strings are null or NUL-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_execute(host: *const Host, command: *const c_char, params_json: *const c_char) -> *mut c_char {
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees the host and the strings.
        let h = unsafe { host_ref(host) }.ok_or("no engine")?;
        // SAFETY: as above.
        let id = unsafe { arg(command, "command") }?;
        // SAFETY: as above.
        let params = unsafe { json_arg(params_json, "params") }?;
        h.execute(id, params)
    }));
    envelope(r.unwrap_or_else(|p| Err(format!("the engine panicked: {}", panic_message(p)))))
}

fn dispatch(h: &Host, method: &str, p: &Value) -> Result<Value, String> {
    let u = |k: &str| p.get(k).and_then(Value::as_u64);
    match method {
        "info" => Ok(h.info()),
        "poll" => Ok(h.poll()),
        "project" => Ok(h.project()),
        "timeline" => Ok(h.timeline(u("item"))),
        "clipEffects" => Ok(h.clip_effects(u("clip").ok_or("need `clip`")?, p.get("time").and_then(Value::as_i64))),
        "import" => h.import(p),
        "createMulticam" => h.create_multicam(p),
        "adjustmentLayer" => h.add_adjustment_layer(p),
        "stabilize" => h.stabilize(p),
        "play" => h.play(p),
        "stop" => Ok(h.stop()),
        "playerState" => Ok(h.player_state()),
        "meters" => Ok(h.meters()),
        "perf" => Ok(h.perf()),
        "resolution" => Ok(h.set_resolution(p)),
        "conditions" => {
            let thermal = u("thermalState").unwrap_or(0).min(3) as u8;
            Ok(h.set_conditions(thermal, p.get("lowPower").and_then(Value::as_bool).unwrap_or(false)))
        }
        "memoryWarning" => {
            h.memory_warning(u("level").unwrap_or(1).min(3) as u8, u("available").unwrap_or(0));
            Ok(json!({}))
        }
        "memoryNormal" => {
            h.memory_normal();
            Ok(json!({}))
        }
        "shutdown" => {
            h.shutdown();
            Ok(json!({}))
        }
        _ => Err(format!("unknown method `{method}`")),
    }
}

/// Call a host method (see `dispatch`): views of the project, playback, meters, device state.
///
/// # Safety
/// As [`fc_execute`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_call(host: *const Host, method: *const c_char, params_json: *const c_char) -> *mut c_char {
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees the host and the strings.
        let h = unsafe { host_ref(host) }.ok_or("no engine")?;
        // SAFETY: as above.
        let m = unsafe { arg(method, "method") }?;
        // SAFETY: as above.
        let p = unsafe { json_arg(params_json, "params") }?;
        dispatch(h, m, &p)
    }));
    envelope(r.unwrap_or_else(|p| Err(format!("the engine panicked: {}", panic_message(p)))))
}

/// The playing time in ticks (254 016 000 000 per second), or `i64::MIN` while stopped: what the
/// timeline's playhead follows on every display refresh, without a JSON round trip.
///
/// # Safety
/// `host` is null or a live host.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_player_time(host: *const Host) -> i64 {
    // SAFETY: the caller guarantees a live host or null.
    let Some(h) = (unsafe { host_ref(host) }) else { return i64::MIN };
    catch_unwind(AssertUnwindSafe(|| h.player().now().map_or(i64::MIN, |t| t.0))).unwrap_or(i64::MIN)
}

/// Free a string this library returned.
///
/// # Safety
/// `s` is null or a string returned by this library, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: not null; it came from `CString::into_raw` in this library and is freed once.
        drop(unsafe { CString::from_raw(s) });
    }
}

/// The frame a view shows now (see [`FrameAsk`]), or null when it has none yet. Release it with
/// `fc_frame_release` after copying its pixels.
///
/// # Safety
/// As [`fc_execute`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_get(host: *const Host, request_json: *const c_char) -> *const Frame {
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees the host and the string.
        let h = unsafe { host_ref(host) }?;
        // SAFETY: as above.
        let ask: FrameAsk = serde_json::from_value(unsafe { json_arg(request_json, "request") }.ok()?).ok()?;
        h.frame(&ask)
    }));
    match r {
        Ok(Some(frame)) => Arc::into_raw(frame),
        _ => std::ptr::null(),
    }
}

/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
unsafe fn frame_ref<'a>(f: *const Frame) -> Option<&'a Frame> {
    // SAFETY: the caller guarantees a live frame or null.
    unsafe { f.as_ref() }
}

/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_width(f: *const Frame) -> u32 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(0, |f| f.w)
}

/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_height(f: *const Frame) -> u32 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(0, |f| f.h)
}

/// The frame's RGBA8 rows (`width * 4` bytes each), valid until the frame is released.
///
/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_pixels(f: *const Frame) -> *const u8 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(std::ptr::null(), |f| f.px.as_ptr())
}

/// A number unique to this rendered picture (a view that shows it already skips the upload).
///
/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_id(f: *const Frame) -> u64 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(0, |f| f.id)
}

/// The frame's time (timeline ticks for sequences, media ticks for items).
///
/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_time(f: *const Frame) -> i64 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(0, |f| f.time.0)
}

/// 1 when the frame was composited on the GPU.
///
/// # Safety
/// `f` is null or a live frame from `fc_frame_get`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_gpu(f: *const Frame) -> u8 {
    // SAFETY: forwarded from the caller's guarantee.
    unsafe { frame_ref(f) }.map_or(0, |f| u8::from(f.gpu))
}

/// Release a frame from `fc_frame_get`.
///
/// # Safety
/// `f` is null or a frame from `fc_frame_get`, released once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_frame_release(f: *const Frame) {
    if !f.is_null() {
        // SAFETY: not null; it came from `Arc::into_raw` in `fc_frame_get` and is released once.
        drop(unsafe { Arc::from_raw(f) });
    }
}

/// A video scope of the Program monitor's frame as premultiplied RGBA8 (`width` and `height` are
/// written), or null when there is no frame yet.
///
/// # Safety
/// As [`fc_execute`]; `width` and `height` are null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_scope(host: *const Host, request_json: *const c_char, width: *mut u32, height: *mut u32) -> *mut FcBuffer {
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees the host and the string.
        let h = unsafe { host_ref(host) }?;
        // SAFETY: as above.
        let req: crate::scopes::ScopeRequest = serde_json::from_value(unsafe { json_arg(request_json, "request") }.ok()?).ok()?;
        h.scope(&req)
    }));
    let Ok(Some((w, h, px))) = r else { return std::ptr::null_mut() };
    if !width.is_null() {
        // SAFETY: not null; the caller guarantees it is writable.
        unsafe { *width = w as u32 };
    }
    if !height.is_null() {
        // SAFETY: not null; the caller guarantees it is writable.
        unsafe { *height = h as u32 };
    }
    Box::into_raw(Box::new(FcBuffer(px)))
}

/// Waveform peaks of an item's audio stream: `count` (min, max) pairs of `f32`, or null while
/// they are being made (ask again).
///
/// # Safety
/// `host` is a live host; `count` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_peaks(host: *const Host, item: u64, stream: u32, count: *mut usize) -> *mut FcBuffer {
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees the host.
        let h = unsafe { host_ref(host) }?;
        h.peaks(item, stream as usize)
    }));
    let Ok(Some(peaks)) = r else { return std::ptr::null_mut() };
    if !count.is_null() {
        // SAFETY: not null; the caller guarantees it is writable.
        unsafe { *count = peaks.len() };
    }
    let mut bytes = Vec::with_capacity(peaks.len() * 8);
    for (lo, hi) in peaks.iter() {
        bytes.extend_from_slice(&lo.to_ne_bytes());
        bytes.extend_from_slice(&hi.to_ne_bytes());
    }
    Box::into_raw(Box::new(FcBuffer(bytes)))
}

/// # Safety
/// `b` is null or a live buffer from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_buffer_data(b: *const FcBuffer) -> *const u8 {
    // SAFETY: the caller guarantees a live buffer or null.
    unsafe { b.as_ref() }.map_or(std::ptr::null(), |b| b.0.as_ptr())
}

/// # Safety
/// `b` is null or a live buffer from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_buffer_len(b: *const FcBuffer) -> usize {
    // SAFETY: the caller guarantees a live buffer or null.
    unsafe { b.as_ref() }.map_or(0, |b| b.0.len())
}

/// # Safety
/// `b` is null or a buffer from this library, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_buffer_free(b: *mut FcBuffer) {
    if !b.is_null() {
        // SAFETY: not null; it came from `Box::into_raw` here and is freed once.
        drop(unsafe { Box::from_raw(b) });
    }
}

/// The handle the audio render callback uses (it outlives nothing: free it after stopping the
/// audio engine).
///
/// # Safety
/// `host` is a live host.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_audio_new(host: *const Host) -> *const Player {
    // SAFETY: the caller guarantees the host.
    match unsafe { host_ref(host) } {
        Some(h) => Arc::into_raw(h.player().clone()),
        None => std::ptr::null(),
    }
}

/// # Safety
/// `a` is null or a handle from `fc_audio_new`, freed once, after the render callback stopped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_audio_free(a: *const Player) {
    if !a.is_null() {
        // SAFETY: not null; it came from `Arc::into_raw` in `fc_audio_new` and is freed once.
        drop(unsafe { Arc::from_raw(a) });
    }
}

/// The audio engine's output format and latency (call when it starts and on route changes).
///
/// # Safety
/// `a` is null or a live handle from `fc_audio_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_audio_configure(a: *const Player, sample_rate: u32, channels: u32, latency_seconds: f64) {
    // SAFETY: the caller guarantees a live handle or null.
    if let Some(p) = unsafe { a.as_ref() } {
        p.configure_audio(sample_rate, channels, latency_seconds);
    }
}

/// Fill `frames` interleaved frames of `channels` with the playing mix (silence when stopped).
/// Real-time safe: no lock, allocation or I/O.
///
/// # Safety
/// `a` is null or a live handle; `out` is null or points to `frames * channels` writable floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fc_audio_render(a: *const Player, out: *mut f32, frames: usize, channels: u32) {
    if out.is_null() || frames == 0 || channels == 0 {
        return;
    }
    let len = frames.saturating_mul(channels as usize);
    // SAFETY: not null; the caller guarantees `frames * channels` writable floats that nothing else
    // touches during the call.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, len) };
    // SAFETY: the caller guarantees a live handle or null.
    match unsafe { a.as_ref() } {
        // a panic here would abort in the audio thread: the render path does not panic (no
        // indexing past `out`, no allocation), and a lost handle plays silence
        Some(p) => p.render_audio(buf, channels as usize),
        None => buf.fill(0.0),
    }
}
