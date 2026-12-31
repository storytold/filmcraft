//! Versioned link protocol shared by the ArtCraft suite: linked document descriptors, render
//! requests and results, deterministic cache keys and the loopback client/server transport.
//!
//! The wire format is newline-delimited JSON over loopback. A connection performs a mutually
//! authenticated challenge handshake (HMAC-SHA256 over client and server nonces; the token never
//! crosses the wire), then carries one request and one response. The cache layout is
//! `<root>/<app>/<key[..2]>/<key>.png`, with the key computed from the source document, revision,
//! target, time, size, quality, colour space and format, so a new revision never reuses old pixels.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Protocol version spoken by the handshake and stored in peer registrations.
pub const PROTOCOL_VERSION: u32 = 1;
/// Longest JSON line accepted by the loopback transport, including the newline.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// Largest rendered image a peer may hand back.
pub const MAX_RENDER_BYTES: u64 = 128 << 20;
/// Cache key layout version: bump when the key inputs or encoding change.
pub const CACHE_FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Auth(String),
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Protocol(String),
    #[error("{0}")]
    Remote(String),
}

/// A linked source document (an EffectCraft `.ecproj`, a DesignCraft document, …).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkDocument {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// SHA-256 hex of the document bytes when last read or written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

/// The item inside the source document: a composition, artboard, page, slide, chart…
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkTarget {
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Everything needed to identify a linked source and target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkSource {
    pub app: String,
    pub document: LinkDocument,
    pub target: LinkTarget,
}

impl LinkSource {
    pub fn validate(&self) -> Result<(), LinkError> {
        validate_slug(&self.app, "source app")?;
        validate_text(&self.document.path, "source document path", 4096)?;
        if let Some(id) = &self.document.id {
            validate_text(id, "source document id", 256)?;
        }
        if let Some(revision) = &self.document.revision {
            validate_text(revision, "source document revision", 128)?;
        }
        validate_text(&self.target.kind, "target kind", 64)?;
        validate_text(&self.target.id, "target id", 256)?;
        if let Some(name) = &self.target.name {
            validate_text(name, "target name", 512)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RenderQuality {
    Proxy,
    Full,
}

impl RenderQuality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderRequest {
    pub request_id: String,
    pub source: LinkSource,
    /// Source-local time in FilmCraft ticks (254 016 000 000 per second).
    pub time: i64,
    pub width: u32,
    pub height: u32,
    pub quality: RenderQuality,
    pub color_space: String,
    pub format: String,
}

impl RenderRequest {
    pub fn validate(&self) -> Result<(), LinkError> {
        validate_text(&self.request_id, "request id", 128)?;
        self.source.validate()?;
        if self.source.document.revision.is_none() {
            return Err(LinkError::Invalid("source document revision is required".into()));
        }
        if self.width == 0 || self.height == 0 || self.width > 16_384 || self.height > 16_384 {
            return Err(LinkError::Invalid("render size must be between 1 and 16384 pixels per side".into()));
        }
        if u64::from(self.width) * u64::from(self.height) > 33_554_432 {
            return Err(LinkError::Invalid("render size exceeds the 33.5 megapixel limit".into()));
        }
        validate_text(&self.color_space, "color space", 64)?;
        if !self.format.eq_ignore_ascii_case("png") {
            return Err(LinkError::Invalid("only `png` render results are supported".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderResult {
    pub request_id: String,
    pub cache_key: String,
    pub revision: String,
    /// Path to the PNG written by the source application (readable on this host).
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub format: String,
}

impl RenderResult {
    pub fn validate(&self) -> Result<(), LinkError> {
        validate_text(&self.request_id, "request id", 128)?;
        validate_cache_key(&self.cache_key)?;
        validate_text(&self.revision, "revision", 128)?;
        validate_text(&self.path, "render result path", 4096)?;
        if self.width == 0 || self.height == 0 {
            return Err(LinkError::Invalid("render result has zero dimensions".into()));
        }
        if !self.format.eq_ignore_ascii_case("png") {
            return Err(LinkError::Invalid("only `png` render results are supported".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStatus {
    pub app: String,
    pub version: String,
    pub protocol: u32,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LinkRequest {
    Render(RenderRequest),
    Cancel { request_id: String },
    Open { source: LinkSource },
    Status,
}

impl LinkRequest {
    pub fn validate(&self) -> Result<(), LinkError> {
        match self {
            Self::Render(request) => request.validate(),
            Self::Cancel { request_id } => validate_text(request_id, "request id", 128),
            Self::Open { source } => source.validate(),
            Self::Status => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LinkResponse {
    Render(RenderResult),
    Cancelled { request_id: String },
    Opened { source: LinkSource },
    Status(PeerStatus),
    Error { code: String, message: String },
}

impl LinkResponse {
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Error { code: code.into(), message: message.into() }
    }
}

/// Advisory lease layout version for a linked source document's sidecar file.
pub const LEASE_PROTOCOL: u32 = 1;
/// Default lifetime of a write lease. A lease left behind by a crashed app expires after this.
pub const LEASE_TTL_MS: u64 = 30_000;
/// Largest lease sidecar file read.
pub const MAX_LEASE_BYTES: u64 = 4096;

/// A short-lived advisory write lease next to a linked document (`<document>.lock`).
///
/// Every app that writes a linked document creates this sidecar exclusively before writing and
/// removes it after the atomic replace. A live lease is respected by all participating apps; an
/// expired lease can be reclaimed, so a crash only blocks writers for at most [`LEASE_TTL_MS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseRecord {
    pub protocol: u32,
    /// The linked document this lease covers.
    pub document: String,
    /// Application id that holds the lease (`filmcraft`, `effectcraft`, …).
    pub owner: String,
    /// Unique owner instance/token, used to release only this app's own lease.
    pub instance: String,
    pub pid: u32,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
}

impl LeaseRecord {
    pub fn validate(&self) -> Result<(), LinkError> {
        if self.protocol != LEASE_PROTOCOL {
            return Err(LinkError::Invalid(format!("lease protocol {} is not supported by this build (expected {LEASE_PROTOCOL})", self.protocol)));
        }
        validate_text(&self.document, "lease document", 4096)?;
        validate_slug(&self.owner, "lease owner")?;
        validate_text(&self.instance, "lease instance", 128)?;
        if self.expires_at_ms <= self.acquired_at_ms {
            return Err(LinkError::Invalid("lease expiry must be after its acquisition time".into()));
        }
        Ok(())
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.expires_at_ms.saturating_sub(now_ms)
    }

    pub fn matches(&self, document: &str, instance: &str) -> bool {
        self.document == document && self.instance == instance
    }
}

/// Sidecar lease path for a linked document: `<document>.lock`.
pub fn lease_path(document: &Path) -> PathBuf {
    let mut path = document.as_os_str().to_os_string();
    path.push(".lock");
    PathBuf::from(path)
}

/// A running application's link endpoint, published in a suite link registry file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerRegistration {
    pub protocol: u32,
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub version: String,
    /// Loopback `host:port` advertised by the peer.
    pub endpoint: String,
    /// 64 hex characters, owner-only registry file.
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_dir: Option<String>,
}

impl PeerRegistration {
    pub fn validate(&self) -> Result<(), LinkError> {
        if self.protocol != PROTOCOL_VERSION {
            return Err(LinkError::Invalid(format!("peer speaks link protocol {} but this build speaks {PROTOCOL_VERSION}", self.protocol)));
        }
        validate_slug(&self.app, "peer app")?;
        validate_text(&self.version, "peer version", 64)?;
        validate_text(&self.endpoint, "peer endpoint", 256)?;
        if !self.endpoint.starts_with("127.0.0.1:") && !self.endpoint.starts_with("[::1]:") {
            return Err(LinkError::Invalid("peer endpoint must be a loopback TCP address".into()));
        }
        if self.token.is_empty() || self.token.len() > 256 {
            return Err(LinkError::Invalid("peer token is empty or too long".into()));
        }
        if let Some(dir) = &self.cache_dir {
            validate_text(dir, "peer cache directory", 4096)?;
        }
        Ok(())
    }
}

fn validate_slug(value: &str, what: &str) -> Result<(), LinkError> {
    if value.is_empty() || value.len() > 64 || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(LinkError::Invalid(format!("{what} must be 1–64 ASCII letters, digits, `-` or `_`")));
    }
    Ok(())
}

fn validate_text(value: &str, what: &str, max: usize) -> Result<(), LinkError> {
    if value.is_empty() || value.len() > max || value.bytes().any(|b| b == 0) {
        return Err(LinkError::Invalid(format!("{what} must be 1–{max} bytes of non-NUL text")));
    }
    Ok(())
}

/// Lower-case hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Content revision of a linked source document.
pub fn revision_of(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// Validate a lower-case 64-character SHA-256 cache key.
pub fn validate_cache_key(key: &str) -> Result<(), LinkError> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(LinkError::Invalid("cache key must be 64 lower-case hexadecimal characters".into()));
    }
    Ok(())
}

/// Deterministic cache key for a render request. Every input that changes the pixels or the
/// source identity is part of the key.
pub fn render_cache_key(request: &RenderRequest) -> Result<String, LinkError> {
    request.validate()?;
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct KeyInput<'a> {
        format: u32,
        protocol: u32,
        app: &'a str,
        path: &'a str,
        document_id: Option<&'a str>,
        revision: Option<&'a str>,
        target_kind: &'a str,
        target_id: &'a str,
        time: i64,
        width: u32,
        height: u32,
        quality: &'a str,
        color_space: &'a str,
        result_format: &'a str,
    }
    let input = KeyInput {
        format: CACHE_FORMAT,
        protocol: PROTOCOL_VERSION,
        app: &request.source.app,
        path: &request.source.document.path,
        document_id: request.source.document.id.as_deref(),
        revision: request.source.document.revision.as_deref(),
        target_kind: &request.source.target.kind,
        target_id: &request.source.target.id,
        time: request.time,
        width: request.width,
        height: request.height,
        quality: request.quality.as_str(),
        color_space: &request.color_space,
        result_format: &request.format,
    };
    let bytes = serde_json::to_vec(&input).map_err(|error| LinkError::Invalid(format!("cache key serialization failed: {error}")))?;
    Ok(sha256_hex(&bytes))
}

/// Cache file path for `key` under `root`: `<root>/<app>/<key[..2]>/<key>.png`.
pub fn render_cache_path(root: &Path, app: &str, key: &str) -> Result<PathBuf, LinkError> {
    validate_slug(app, "cache app")?;
    validate_cache_key(key)?;
    Ok(root.join(app).join(&key[..2]).join(format!("{key}.png")))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub mod transport;
#[cfg(not(target_arch = "wasm32"))]
pub use transport::{LinkClient, LinkHandler, LinkServer};

#[cfg(test)]
mod tests;
