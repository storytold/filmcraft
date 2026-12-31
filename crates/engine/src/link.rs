//! Linked-document render-on-demand and cache.
//!
//! A linked composition (EffectCraft `.ecproj`) can be rendered through the shared link protocol:
//! the current revision, target, time and size form a deterministic cache key; a matching cache
//! entry is returned without work, otherwise a registered peer (EffectCraft) is asked to render
//! the frame, and if no peer is available the local CPU compositor renders it and stores it in
//! the same cache. The compositing preview consults the cache for the proxy request.

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use filmcraft_link::{
    LEASE_PROTOCOL, LEASE_TTL_MS, LeaseRecord, LinkDocument, LinkError, LinkSource, LinkTarget, MAX_LEASE_BYTES, MAX_RENDER_BYTES, RenderQuality,
    RenderRequest, lease_path, render_cache_key, render_cache_path, revision_of,
};
#[cfg(not(target_arch = "wasm32"))]
use filmcraft_link::{LinkClient, LinkRequest, LinkResponse, PeerRegistration};
use filmcraft_project::{ItemId, LinkedEffectCraftFile, Sequence};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, tick_or_time_p};
use crate::{EngineError, Result, Session};

const CMD_RENDER: &str = "composition.renderLinkedFrame";
const CMD_LEASE: &str = "composition.leaseStatus";
const MAX_LINKED_PROJECT_BYTES: u64 = 128 << 20;
const MAX_REGISTRY_BYTES: u64 = 64 << 10;
const MAX_RENDER_PIXELS: u64 = 33_554_432;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;

fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal, named: NamedKeys::NONE }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            CMD_RENDER,
            "Render Linked Frame",
            r#"{"item":id?,"composition":id?,"time":ticks|{"seconds":f|"frame":n|"timecode":str}?,"width":n?,"height":n?,"quality":"proxy"|"full"?,"refresh":bool?,"allowLocal":bool?,"registry":path?,"cacheDir":path?,"timeoutMs":n?}"#,
            render_linked_frame_cmd,
            false,
        ),
        spec(CMD_LEASE, "Linked Project Lease Status", r#"{"item":id?,"composition":id?}"#, lease_status_cmd, false),
    ]
}

fn default_cache_root(s: &Session) -> Option<PathBuf> {
    if let Some(dir) = s.media_cache_dir() {
        return Some(dir.join("Linked Renders"));
    }
    crate::autosave::default_data_dir().map(|dir| dir.join("Linked Renders"))
}

fn cache_root(s: &Session, p: &Value, cmd: &str) -> Result<PathBuf> {
    if let Some(dir) = p.get("cacheDir").and_then(Value::as_str).map(str::trim).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = default_cache_root(s) {
        return Ok(dir);
    }
    crate::private_temp_dir().map(|dir| dir.join("Linked Renders")).map_err(|error| bad(cmd, format!("no render cache folder: {error}")))
}

#[cfg(not(target_arch = "wasm32"))]
fn registry_path(s: &Session, p: &Value) -> Option<PathBuf> {
    if let Some(path) = p.get("registry").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if let Some(dir) = std::env::var_os("FILMCRAFT_LINK_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir).join("effectcraft.json"));
    }
    s.services.documents_dir().map(|dir| PathBuf::from(dir).join("ArtCraft").join("Links").join("effectcraft.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_registration(s: &Session, path: &Path) -> std::result::Result<PeerRegistration, String> {
    let path_text = path.to_string_lossy();
    let bytes = s.services.read_file_bounded(&path_text, MAX_REGISTRY_BYTES).map_err(|error| format!("cannot read link registration {path_text}: {error}"))?;
    let text = String::from_utf8(bytes).map_err(|error| format!("link registration {path_text} is not UTF-8: {error}"))?;
    let registration: PeerRegistration = serde_json::from_str(&text).map_err(|error| format!("invalid link registration {path_text}: {error}"))?;
    registration.validate().map_err(|error| format!("invalid link registration {path_text}: {error}"))?;
    Ok(registration)
}

fn now_ms() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|duration| duration.as_millis() as u64).unwrap_or(0)
}

fn read_lease(services: &dyn crate::Services, lock_path: &str) -> std::result::Result<Option<LeaseRecord>, String> {
    let bytes = match services.read_file_bounded(lock_path, MAX_LEASE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read link lease {lock_path}: {error}")),
    };
    let text = String::from_utf8(bytes).map_err(|error| format!("invalid link lease {lock_path}: {error}"))?;
    let lease: LeaseRecord = serde_json::from_str(&text).map_err(|error| format!("invalid link lease {lock_path}: {error}"))?;
    lease.validate().map_err(|error| format!("invalid link lease {lock_path}: {error}"))?;
    Ok(Some(lease))
}

fn lease_busy_message(document: &str, lease: &LeaseRecord, now: u64) -> String {
    format!(
        "linked project `{document}` is locked by {} (pid {}, lease expires in {} ms); wait or resolve {}",
        lease.owner,
        lease.pid,
        lease.remaining_ms(now),
        lease_path(Path::new(document)).display()
    )
}

/// Advisory write lease held while FilmCraft replaces a linked document. Released on drop only
/// when the sidecar still carries this guard's instance token.
pub(crate) struct LeaseGuard<'a> {
    services: &'a dyn crate::Services,
    lock_path: String,
    document: String,
    instance: String,
}

impl Drop for LeaseGuard<'_> {
    fn drop(&mut self) {
        if self.lock_path.is_empty() {
            return;
        }
        if let Ok(Some(lease)) = read_lease(self.services, &self.lock_path)
            && lease.matches(&self.document, &self.instance)
        {
            let _ = self.services.remove_file(&self.lock_path);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn next_lease_instance() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|duration| duration.as_nanos()).unwrap_or(0);
    let seed = format!("filmcraft:{nanos}:{}:{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed));
    filmcraft_link::sha256_hex(seed.as_bytes())
}

/// Acquire the short-lived write lease for `document_path` (`<document>.lock`). An active lease
/// held by another app fails with its owner and remaining time; an expired lease is reclaimed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn acquire_lease<'a>(services: &'a dyn crate::Services, document_path: &str) -> std::result::Result<LeaseGuard<'a>, String> {
    let lock_path = lease_path(Path::new(document_path)).to_string_lossy().to_string();
    for _ in 0..3 {
        let now = now_ms();
        match read_lease(services, &lock_path)? {
            None => {}
            Some(lease) if lease.is_expired(now) => {
                // Re-check just before removing so a fresh lease acquired by another app between
                // the two reads is not deleted.
                if let Some(current) = read_lease(services, &lock_path)?
                    && current.is_expired(now)
                    && current.instance == lease.instance
                {
                    match services.remove_file(&lock_path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(format!("cannot remove expired link lease {lock_path}: {error}")),
                    }
                }
            }
            Some(lease) => return Err(lease_busy_message(document_path, &lease, now)),
        }
        let instance = next_lease_instance();
        let lease = LeaseRecord {
            protocol: LEASE_PROTOCOL,
            document: document_path.to_owned(),
            owner: "filmcraft".into(),
            instance: instance.clone(),
            pid: std::process::id(),
            acquired_at_ms: now,
            expires_at_ms: now.saturating_add(LEASE_TTL_MS),
        };
        let bytes = serde_json::to_vec(&lease).map_err(|error| format!("cannot serialize link lease: {error}"))?;
        match services.write_file_new(&lock_path, &bytes) {
            Ok(()) => return Ok(LeaseGuard { services, lock_path, document: document_path.to_owned(), instance }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("cannot create link lease {lock_path}: {error}")),
        }
    }
    Err(format!("linked project `{document_path}` is busy: another writer acquired its lease"))
}

/// Browsers have no exclusive file creation: linked writes stay local to the host.
#[cfg(target_arch = "wasm32")]
pub(crate) fn acquire_lease<'a>(services: &'a dyn crate::Services, document_path: &str) -> std::result::Result<LeaseGuard<'a>, String> {
    let _ = document_path;
    Ok(LeaseGuard { services, lock_path: String::new(), document: String::new(), instance: String::new() })
}

fn lease_status_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let item = crate::compositing::composition_item_for_link(s, p, CMD_LEASE)?;
    let link = s
        .project
        .sequence(item)
        .and_then(|seq| seq.composition.as_ref())
        .and_then(|comp| comp.linked.as_ref())
        .cloned()
        .ok_or_else(|| bad(CMD_LEASE, format!("composition {} is not linked to an EffectCraft project", item.0)))?;
    let lock_path = lease_path(Path::new(&link.path)).to_string_lossy().to_string();
    let now = now_ms();
    match read_lease(&*s.services, &lock_path).map_err(|error| bad(CMD_LEASE, error))? {
        None => Ok(json!({
            "item": item.0,
            "path": link.path,
            "lockPath": lock_path,
            "present": false,
            "active": false,
            "lease": null,
        })),
        Some(lease) => {
            let active = !lease.is_expired(now);
            Ok(json!({
                "item": item.0,
                "path": link.path,
                "lockPath": lock_path,
                "present": true,
                "active": active,
                "remainingMs": lease.remaining_ms(now),
                "lease": lease,
            }))
        }
    }
}

fn quality_param(p: &Value, cmd: &str) -> Result<RenderQuality> {
    match p.get("quality").filter(|value| !value.is_null()) {
        None => Ok(RenderQuality::Proxy),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("proxy") => Ok(RenderQuality::Proxy),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("full") => Ok(RenderQuality::Full),
        Some(_) => Err(bad(cmd, "`quality` must be `proxy` or `full`")),
    }
}

fn dimension_param(p: &Value, key: &str, default: u32, cmd: &str) -> Result<u32> {
    match p.get(key).filter(|value| !value.is_null()) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| (1..=16_384).contains(value))
            .ok_or_else(|| bad(cmd, format!("`{key}` must be an integer between 1 and 16384"))),
    }
}

fn revision_for(s: &Session, link: &LinkedEffectCraftFile, cmd: &str) -> Result<String> {
    if let Some(revision) = &link.revision {
        return Ok(revision.clone());
    }
    let bytes = s
        .services
        .read_file_bounded(&link.path, MAX_LINKED_PROJECT_BYTES)
        .map_err(|error| bad(cmd, format!("cannot read linked project {}: {error}", link.path)))?;
    Ok(revision_of(&bytes))
}

fn build_request(
    seq: &Sequence,
    link: &LinkedEffectCraftFile,
    time: Tick,
    width: u32,
    height: u32,
    quality: RenderQuality,
    revision: String,
) -> std::result::Result<RenderRequest, LinkError> {
    let color_space = if seq.settings.working_space.trim().is_empty() { "rec709".to_owned() } else { seq.settings.working_space.trim().to_owned() };
    let mut request = RenderRequest {
        request_id: "filmcraft".into(),
        source: LinkSource {
            app: "effectcraft".into(),
            document: LinkDocument { path: link.path.clone(), id: None, revision: Some(revision) },
            target: LinkTarget { kind: "composition".into(), id: "1".into(), name: None },
        },
        time: time.0,
        width,
        height,
        quality,
        color_space,
        format: "png".into(),
    };
    request.validate()?;
    let key = render_cache_key(&request)?;
    request.request_id = format!("render-{}", &key[..16]);
    Ok(request)
}

/// Render a PNG through the cached local compositor (used when no peer can render).
pub(crate) fn local_render_png(s: &Session, item: ItemId, time: Tick, width: u32, height: u32) -> Result<(u32, u32, Vec<u8>)> {
    let (actual_w, actual_h, rgba) = crate::compositing::render_composition_preview(s, item, time, width, height, None)?;
    let bytes = encode_png(actual_w, actual_h, &rgba).map_err(|error| bad(CMD_RENDER, error))?;
    Ok((actual_w, actual_h, bytes))
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> std::result::Result<Vec<u8>, String> {
    if rgba.len() != width as usize * height as usize * 4 {
        return Err("render pixels do not match the image size".into());
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(encoder, rgba, width, height, image::ExtendedColorType::Rgba8).map_err(|error| error.to_string())?;
    Ok(out)
}

/// Decode a bounded PNG into RGBA8, refusing oversized or malformed files.
pub(crate) fn decode_png(bytes: &[u8]) -> std::result::Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() as u64 > MAX_RENDER_BYTES {
        return Err(format!("PNG is over the {MAX_RENDER_BYTES} byte limit"));
    }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let (width, height) = reader.into_dimensions().map_err(|error| format!("invalid PNG: {error}"))?;
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 || u64::from(width) * u64::from(height) > MAX_RENDER_PIXELS {
        return Err("PNG dimensions exceed the render limits".into());
    }
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).map_err(|error| format!("invalid PNG: {error}"))?;
    let rgba = image.to_rgba8();
    Ok((width, height, rgba.into_raw()))
}

fn write_cache(s: &Session, path: &Path, bytes: &[u8], cmd: &str) -> Result<()> {
    let path_text = path.to_string_lossy();
    // `write_file_new` creates missing parent folders and fails if the file exists; an existing
    // cache entry is replaced atomically through `write_file`.
    match s.services.write_file_new(&path_text, bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            s.services.write_file(&path_text, bytes).map_err(|error| bad(cmd, format!("could not write render cache {path_text}: {error}")))
        }
        Err(error) => Err(bad(cmd, format!("could not create render cache {path_text}: {error}"))),
    }
}

fn cache_hit(s: &Session, path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = s.services.read_file_bounded(&path.to_string_lossy(), MAX_RENDER_BYTES).ok()?;
    decode_png(&bytes).ok()
}

fn linked_render_request(
    seq: &Sequence,
    link: &LinkedEffectCraftFile,
    revision: String,
    time: Tick,
    width: u32,
    height: u32,
    quality: RenderQuality,
) -> Option<RenderRequest> {
    let mut request = build_request(seq, link, time, width, height, quality, revision).ok()?;
    let key = render_cache_key(&request).ok()?;
    request.request_id = format!("render-{}", &key[..16]);
    Some(request)
}

/// Cached proxy frame for the compositing preview, when the linked composition has a cached
/// render at this time and size. `None` falls back to the local compositor.
pub(crate) fn cached_linked_preview(s: &Session, item: ItemId, time: Tick, max_width: u32, max_height: u32) -> Option<(u32, u32, Vec<u8>)> {
    let seq = s.project.sequence(item)?;
    let comp = seq.composition.as_ref()?;
    let link = comp.linked.as_ref()?;
    let revision = link.revision.clone()?;
    let request = linked_render_request(seq, link, revision, time, max_width, max_height, RenderQuality::Proxy)?;
    let key = render_cache_key(&request).ok()?;
    let root = default_cache_root(s)?;
    let path = render_cache_path(&root, &request.source.app, &key).ok()?;
    cache_hit(s, &path)
}

fn render_linked_frame_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let item = crate::compositing::composition_item_for_link(s, p, CMD_RENDER)?;
    let (seq, link) = {
        let seq = s.project.sequence(item).ok_or(EngineError::NoSequence)?;
        let comp = seq.composition.as_ref().ok_or_else(|| bad(CMD_RENDER, format!("item {} is not a composition", item.0)))?;
        let link = comp.linked.clone().ok_or_else(|| bad(CMD_RENDER, format!("composition {} is not linked to an EffectCraft project", item.0)))?;
        (seq.clone(), link)
    };
    let time = tick_or_time_p(p, "time", seq.settings.frame_rate, seq.settings.drop_frame, CMD_RENDER)?.unwrap_or(Tick::ZERO);
    if time < Tick::ZERO {
        return Err(bad(CMD_RENDER, "time must not be negative"));
    }
    let quality = quality_param(p, CMD_RENDER)?;
    let width = dimension_param(p, "width", seq.settings.width, CMD_RENDER)?;
    let height = dimension_param(p, "height", seq.settings.height, CMD_RENDER)?;
    let revision = revision_for(s, &link, CMD_RENDER)?;
    let request = build_request(&seq, &link, time, width, height, quality, revision.clone()).map_err(|error| bad(CMD_RENDER, error.to_string()))?;
    let key = render_cache_key(&request).map_err(|error| bad(CMD_RENDER, error.to_string()))?;
    let root = cache_root(s, p, CMD_RENDER)?;
    let cache_path = render_cache_path(&root, &request.source.app, &key).map_err(|error| bad(CMD_RENDER, error.to_string()))?;
    let cache_text = cache_path.to_string_lossy().to_string();
    let refresh = p.get("refresh").and_then(Value::as_bool).unwrap_or(false);

    if !refresh && let Some((actual_w, actual_h, _)) = cache_hit(s, &cache_path) {
        return Ok(render_result_json(RenderReport {
            item,
            time,
            requested_w: width,
            requested_h: height,
            quality,
            key: &key,
            revision: &revision,
            path: &cache_text,
            width: actual_w,
            height: actual_h,
            source: "cache",
            peer: Value::Null,
        }));
    }

    let mut peer = json!({"available": false});
    #[cfg(not(target_arch = "wasm32"))]
    let mut peer_error = "no EffectCraft link registration".to_owned();
    #[cfg(target_arch = "wasm32")]
    let peer_error = "the EffectCraft link peer transport is unavailable in the browser".to_owned();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(reg_path) = registry_path(s, p) {
        match load_registration(s, &reg_path) {
            Ok(registration) => {
                if registration.app != request.source.app {
                    peer_error = format!("link registration is for `{}`, not `{}`", registration.app, request.source.app);
                    peer["app"] = json!(registration.app);
                } else {
                    let timeout = p.get("timeoutMs").and_then(Value::as_u64).map(|ms| ms.clamp(100, 120_000)).unwrap_or(DEFAULT_TIMEOUT_MS);
                    match LinkClient::connect(&registration.endpoint, &registration.token, "filmcraft", Duration::from_millis(timeout)) {
                        Ok(client) => {
                            peer = json!({
                                "available": true,
                                "app": client.app,
                                "version": client.version,
                                "endpoint": registration.endpoint,
                            });
                            match client.request(&LinkRequest::Render(request.clone())) {
                                Ok(LinkResponse::Render(result)) => match validate_peer_result(&request, &key, &revision, &result) {
                                    Ok(()) => {
                                        let bytes = s
                                            .services
                                            .read_file_bounded(&result.path, MAX_RENDER_BYTES)
                                            .map_err(|error| bad(CMD_RENDER, format!("could not read peer render {}: {error}", result.path)))?;
                                        let (actual_w, actual_h, _) = decode_png(&bytes)
                                            .map_err(|error| bad(CMD_RENDER, format!("peer render {} is not a valid PNG: {error}", result.path)))?;
                                        write_cache(s, &cache_path, &bytes, CMD_RENDER)?;
                                        peer["render"] = json!({"path": result.path, "width": actual_w, "height": actual_h});
                                        return Ok(render_result_json(RenderReport {
                                            item,
                                            time,
                                            requested_w: width,
                                            requested_h: height,
                                            quality,
                                            key: &key,
                                            revision: &revision,
                                            path: &cache_text,
                                            width: actual_w,
                                            height: actual_h,
                                            source: "peer",
                                            peer,
                                        }));
                                    }
                                    Err(error) => peer_error = error,
                                },
                                Ok(other) => peer_error = format!("unexpected link response: {other:?}"),
                                Err(error) => peer_error = error.to_string(),
                            }
                        }
                        Err(error) => peer_error = error.to_string(),
                    }
                }
            }
            Err(error) => peer_error = error,
        }
    }
    if !p.get("allowLocal").and_then(Value::as_bool).unwrap_or(true) {
        return Err(bad(CMD_RENDER, format!("linked render from EffectCraft failed: {peer_error}")));
    }
    let (actual_w, actual_h, bytes) = local_render_png(s, item, time, width, height)?;
    write_cache(s, &cache_path, &bytes, CMD_RENDER)?;
    peer["error"] = json!(peer_error);
    Ok(render_result_json(RenderReport {
        item,
        time,
        requested_w: width,
        requested_h: height,
        quality,
        key: &key,
        revision: &revision,
        path: &cache_text,
        width: actual_w,
        height: actual_h,
        source: "local",
        peer,
    }))
}

fn validate_peer_result(request: &RenderRequest, key: &str, revision: &str, result: &filmcraft_link::RenderResult) -> std::result::Result<(), String> {
    result.validate().map_err(|error| error.to_string())?;
    if result.request_id != request.request_id {
        return Err(format!("peer answered request `{}` instead of `{}`", result.request_id, request.request_id));
    }
    if result.cache_key != key {
        return Err("peer returned a different cache key".into());
    }
    if result.revision != revision {
        return Err("peer rendered a different document revision".into());
    }
    Ok(())
}

struct RenderReport<'a> {
    item: ItemId,
    time: Tick,
    requested_w: u32,
    requested_h: u32,
    quality: RenderQuality,
    key: &'a str,
    revision: &'a str,
    path: &'a str,
    width: u32,
    height: u32,
    source: &'a str,
    peer: Value,
}

fn render_result_json(report: RenderReport<'_>) -> Value {
    json!({
        "item": report.item.0,
        "composition": report.item.0,
        "time": report.time.0,
        "requestedWidth": report.requested_w,
        "requestedHeight": report.requested_h,
        "width": report.width,
        "height": report.height,
        "quality": report.quality.as_str(),
        "cacheKey": report.key,
        "revision": report.revision,
        "path": report.path,
        "source": report.source,
        "peer": report.peer,
    })
}

#[cfg(test)]
mod tests;
