//! Offline media and relinking (File ▸ Link Media…, Make Offline…).
//!
//! - **Identity.** Imports record each file's size and a fast content fingerprint
//!   ([`MediaIdentity`]: a hash of the size, the first MiB and the last MiB). A relink candidate
//!   whose fingerprint differs is refused unless forced, so a different take with the same name
//!   can't silently replace the original.
//! - **Offline detection.** Opening a project checks that every file exists ([`scan`]); missing
//!   items render the offline slate (the media pool) and the frontend shows the Link Media dialog.
//! - **Matching.** [`check_candidate`] compares a candidate with the clip: file name, extension,
//!   fingerprint ("Clip ID"), duration, media start (timecode) and stream metadata.
//! - **Relink others automatically.** Linking one file derives a folder remap (the old path's
//!   prefix → the new one) and applies it to every other missing file, checking each one.
//! - **Search.** [`search`] walks a folder for files named like the missing ones.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use filmcraft_geom::Vec2;
use filmcraft_media::MediaInfo;
use filmcraft_project::{ClipId, FileRecord, ItemId, ItemKind, MediaIdentity, MediaRef, ParamValue, Project, ScriptTakeId};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, str_p, target_items_p, u64_p};
use crate::media_pool::OfflineChange;
use crate::{EngineError, MediaPool, Result, Services, Session};

/// Bytes hashed at each end of the file.
pub const FINGERPRINT_SPAN: usize = 1 << 20;

/// A command-visible reason that lets the Link Media UI offer an explicit review step.
pub const SCRIPT_MARKS_RELINK_REVIEW: &str = "Script marks require review";

/// 64-bit hash of `size`, `head` and `tail` (a simple multiply–xorshift over 8-byte words).
pub fn fingerprint(size: u64, head: &[u8], tail: &[u8]) -> u64 {
    let mut h: u64 = 0x243f_6a88_85a3_08d3 ^ size.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut mix = |w: u64| {
        h = (h ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= h >> 29;
    };
    for part in [head, tail] {
        let (chunks, r) = part.as_chunks::<8>();
        for c in chunks {
            mix(u64::from_le_bytes(*c));
        }
        let mut last = [0u8; 8];
        last[..r.len()].copy_from_slice(r);
        mix(u64::from_le_bytes(last) ^ (r.len() as u64) << 56);
        mix(part.len() as u64);
    }
    h
}

/// Identity of bytes already in memory (import).
pub fn identity_of_bytes(b: &[u8]) -> MediaIdentity {
    let size = b.len() as u64;
    let head = &b[..b.len().min(FINGERPRINT_SPAN)];
    let tail = if b.len() > 2 * FINGERPRINT_SPAN { &b[b.len() - FINGERPRINT_SPAN..] } else { &b[head.len()..] };
    MediaIdentity { size, fingerprint: fingerprint(size, head, tail) }
}

/// Identity of a file, reading at most 2 MiB of it.
pub fn identity_of(services: &dyn Services, path: &str) -> std::io::Result<MediaIdentity> {
    identity_read(services.file_size(path)?, |offset, len| services.read_range(path, offset, len))
}

/// Identity of the bytes `reader` reads, reading at most 2 MiB of them: those of the file it holds
/// open, whatever its path names by now.
pub fn identity_of_reader(reader: &dyn filmcraft_media::ByteReader) -> std::io::Result<MediaIdentity> {
    identity_read(reader.len(), |offset, len| filmcraft_media::reader::read_range(reader, offset, len))
}

/// Identity of `size` bytes, `read(offset, len)` giving up to `len` of them from `offset`.
fn identity_read(size: u64, read: impl Fn(u64, usize) -> std::io::Result<Vec<u8>>) -> std::io::Result<MediaIdentity> {
    let n = FINGERPRINT_SPAN as u64;
    let head = read(0, FINGERPRINT_SPAN)?;
    let tail = read(if size > 2 * n { size - n } else { head.len() as u64 }, FINGERPRINT_SPAN)?;
    Ok(MediaIdentity { size, fingerprint: fingerprint(size, &head, &tail) })
}

/// What the Link Media dialog lists.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OfflineState {
    /// Missing or offline items found by the last scan (by item id).
    pub missing: Vec<ItemId>,
    /// The frontend should show the Link Media dialog (set when a project opens with missing
    /// media; cleared by relinking everything, Offline All or Cancel).
    pub prompt: bool,
}

/// One missing / offline media item.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Missing {
    pub item: u64,
    pub name: String,
    pub file_name: String,
    pub path: String,
    /// `missing` (file not found), `offline` (made offline), `proxyMissing` (only the proxy) or
    /// `proxyStale` (the proxy was made from another file than the one the item reads now).
    pub status: &'static str,
    pub duration: i64,
    pub start_timecode: Option<i64>,
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// Every media item whose file is missing (or that was made offline), or whose proxy is missing or
/// stale, in project order. A stored path the media pool does not follow ([`MediaPool::follow`])
/// counts as missing.
pub fn scan(p: &Project, pool: &MediaPool, services: &dyn Services) -> Vec<Missing> {
    scan_items(p.items.values(), pool, services)
}

pub(crate) fn scan_items<'a>(items: impl IntoIterator<Item = &'a filmcraft_project::ProjectItem>, pool: &MediaPool, services: &dyn Services) -> Vec<Missing> {
    let exists = |path: &str| pool.follow(path).is_ok_and(|file| services.file_size(&file).is_ok());
    let mut out = Vec::new();
    for it in items {
        let ItemKind::Media(m) = &it.kind else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        let status = if m.offline {
            "offline"
        } else if !exists(path) {
            "missing"
        } else if let Some(MediaRef::File { path: pp }) = &m.proxy
            && !exists(pp)
        {
            "proxyMissing"
        } else if m.proxy_is_stale() {
            "proxyStale"
        } else {
            continue;
        };
        out.push(Missing {
            item: it.id.0,
            name: it.name.clone(),
            file_name: file_name(path).to_string(),
            path: path.clone(),
            status,
            duration: m.info.duration.0,
            start_timecode: m.info.start_timecode,
        });
    }
    out
}

/// Rescan and remember the result. Returns the list.
pub fn refresh(s: &mut Session) -> Vec<Missing> {
    let list = scan(&s.project, &s.media, &*s.services);
    s.offline.missing = list.iter().filter(|m| matches!(m.status, "missing" | "offline")).map(|m| ItemId(m.item)).collect();
    list
}

/// Which properties must match (Link Media ▸ Match File Properties) and how to relink.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MatchOptions {
    pub file_name: bool,
    pub extension: bool,
    /// The content fingerprint recorded at import ("Clip ID"). Items without one skip this.
    pub clip_id: bool,
    pub duration: bool,
    /// Media start timecode.
    pub media_start: bool,
    /// Frame size, frame rate and audio channel count.
    pub metadata: bool,
    /// Keep clips on the same timecode when the new file's start timecode differs.
    pub align_timecode: bool,
    /// After one file is found, apply its folder remap to the other missing files.
    pub relink_others: bool,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self { file_name: true, extension: true, clip_id: true, duration: true, media_start: false, metadata: true, align_timecode: false, relink_others: true }
    }
}

impl MatchOptions {
    pub fn from_params(p: &Value) -> Self {
        let mut o: MatchOptions = p.get("match").and_then(|m| serde_json::from_value(m.clone()).ok()).unwrap_or_default();
        if let Some(b) = bool_p(p, "relinkOthers") {
            o.relink_others = b;
        }
        if let Some(b) = bool_p(p, "alignTimecode") {
            o.align_timecode = b;
        }
        o
    }
}

#[cfg(test)]
thread_local! {
    /// A change of the file a relink's candidate was opened from, run between its open and the
    /// link ([`relink`]).
    pub(crate) static CANDIDATE_OPENED: crate::media_pool::SeamCode = crate::media_pool::SeamCode::new(None);
}

/// The result of checking one candidate file against a clip.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub path: String,
    /// Passes every enabled check.
    pub ok: bool,
    /// The fingerprint matched the one recorded at import (None = nothing recorded / not read).
    pub identity_match: Option<bool>,
    pub problems: Vec<String>,
    /// Ranking: identity match first, then name, extension, duration.
    pub score: u32,
    #[serde(skip)]
    pub info: Option<MediaInfo>,
    /// The file as the check read it: where it was, its stamp and its identity, from the one open
    /// [`Self::source`] reads (`MediaPool::open_input`). Linking records it as the item's record of
    /// its original, so the record is of the candidate that passed the checks, whatever its path
    /// names by the time the link is made.
    #[serde(skip)]
    pub record: Option<FileRecord>,
    #[serde(skip)]
    pub source: Option<filmcraft_media::SharedSource>,
}

impl Candidate {
    /// The candidate's identity, as its check read it.
    pub fn identity(&self) -> Option<MediaIdentity> {
        self.record.as_ref().and_then(|r| r.identity)
    }
}

/// What one candidate check depended on: its item's media binding, the old and candidate paths,
/// the match options and the document generation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CheckKey {
    item: ItemId,
    old: String,
    path: String,
    binding: Option<u64>,
    options: u8,
    allow_identity_loading: bool,
}

/// A Script take a same-footage confirmation covers: its Script item and its take id.
type ScriptTakeKey = (ItemId, ScriptTakeId);

/// The Script takes confirmed for one relink request, and the candidate identity reviewed.
struct ScriptConfirmation {
    takes: Vec<ScriptTakeKey>,
    identity: Option<Option<MediaIdentity>>,
}

/// Completed candidate checks, kept while a relink retries for bytes still loading.
#[derive(Default)]
pub(crate) struct RelinkChecks {
    epoch: u64,
    checks: HashMap<CheckKey, Candidate>,
    confirmations: HashMap<(ItemId, String), ScriptConfirmation>,
}

fn options_bits(o: &MatchOptions) -> u8 {
    u8::from(o.file_name)
        | (u8::from(o.extension) << 1)
        | (u8::from(o.clip_id) << 2)
        | (u8::from(o.duration) << 3)
        | (u8::from(o.media_start) << 4)
        | (u8::from(o.metadata) << 5)
}

fn check_key(s: &Session, item: ItemId, path: &str, o: &MatchOptions, allow_identity_loading: bool) -> Option<CheckKey> {
    let MediaRef::File { path: old } = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.media.clone())? else {
        return None;
    };
    Some(CheckKey { item, old, path: path.to_string(), binding: s.media.binding_key(&s.project, item), options: options_bits(o), allow_identity_loading })
}

fn cached_check(s: &Session, key: &CheckKey) -> Option<Candidate> {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.epoch != s.document_epoch {
        cache.epoch = s.document_epoch;
        cache.checks.clear();
        cache.confirmations.clear();
    }
    cache.checks.get(key).cloned()
}

fn cache_check(s: &Session, key: CheckKey, c: &Candidate) {
    if c.ok {
        let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.epoch == s.document_epoch {
            cache.checks.insert(key, c.clone());
        }
    }
}

/// The unverified marked takes a same-footage confirmation would cover for `media`.
fn unverified_marked_takes(s: &Session, media: ItemId, identity: Option<MediaIdentity>) -> Vec<ScriptTakeKey> {
    let users = script_users(s, media);
    let mut out = Vec::new();
    for (id, item) in &s.project.items {
        let Some(doc) = item.as_script() else { continue };
        for take in doc.slates.iter().flat_map(|slate| &slate.takes) {
            if take.source.is_some_and(|source| users.contains(&source))
                && !take.marks.is_empty()
                && (take.source_identity.is_none() || take.source_identity != identity)
            {
                out.push((*id, take.id));
            }
        }
    }
    out
}

/// The Script takes confirmed for `item` → `path` while this batch retries, recorded on the
/// first confirmed attempt so a later Script edit that adds another marked take still needs review.
fn confirmed_takes(s: &Session, item: ItemId, path: &str, current: Vec<ScriptTakeKey>) -> Vec<ScriptTakeKey> {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.epoch != s.document_epoch {
        cache.epoch = s.document_epoch;
        cache.checks.clear();
        cache.confirmations.clear();
    }
    cache.confirmations.entry((item, path.to_string())).or_insert_with(|| ScriptConfirmation { takes: current, identity: None }).takes.clone()
}

/// Binds the candidate identity on the first confirmed attempt and returns the identity the
/// confirmation covers on later retries, so a changed candidate needs review again. The other
/// value says whether this is that first attempt, so two unknown identities are not treated as
/// equal across retries.
fn confirmed_identity(s: &Session, item: ItemId, path: &str, identity: Option<MediaIdentity>) -> Option<(bool, Option<MediaIdentity>)> {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = cache.confirmations.get_mut(&(item, path.to_string()))?;
    if let Some(recorded) = entry.identity {
        return Some((false, recorded));
    }
    entry.identity = Some(identity);
    Some((true, identity))
}

/// Keep only the selected folder candidate in the retry cache; discarded alternatives must not
/// retain decoded still frames while waiting for a deferred read.
fn cache_selected_check(s: &Session, key: CheckKey, c: &Candidate) {
    if !c.ok {
        return;
    }
    let item = key.item;
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.epoch != s.document_epoch {
        cache.epoch = s.document_epoch;
        cache.checks.clear();
        cache.confirmations.clear();
    }
    cache.checks.retain(|k, _| k.item != item || k == &key);
    cache.checks.insert(key, c.clone());
}

fn drop_cached_check(s: &Session, key: &CheckKey) {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.epoch == s.document_epoch {
        cache.checks.remove(key);
    }
}

/// Whether the file at `path` is still the one `c` read. A cached candidate is only reusable while
/// its record (stamp and identity) still describes the current file; a changed or missing file
/// makes the cache entry stale. A read that defers leaves the check loading for the next retry.
fn cached_check_current(s: &Session, path: &str, c: &Candidate) -> Result<bool> {
    let Some(record) = &c.record else { return Ok(false) };
    // A forced relink can retain a candidate whose fingerprint was still loading. It cannot prove
    // the file is unchanged, and a required read would only block it again, so reopen it.
    if record.identity.is_none() {
        return Ok(false);
    }
    let (now, deferred) = crate::media_pool::deferring(|| crate::media_pool::read_record(path, &*s.services, crate::media_pool::Identify::Required));
    match now {
        Ok(now) => Ok(record.describes(&now)),
        Err(_) if deferred => Err(EngineError::Other(format!("{path}: {}", crate::media_pool::STILL_LOADING))),
        Err(_) => Ok(false),
    }
}

/// [`check_candidate_with`] through the session's cache of completed checks. A document change
/// clears it, and the key holds the item's media binding so a relinked or replaced target starts
/// a fresh check.
fn check_candidate_cached(s: &Session, item: ItemId, path: &str, o: &MatchOptions, allow_identity_loading: bool) -> Result<Candidate> {
    let Some(key) = check_key(s, item, path, o, allow_identity_loading) else {
        return check_candidate_with(s, item, path, o, allow_identity_loading);
    };
    if let Some(c) = cached_check(s, &key) {
        if cached_check_current(s, path, &c)? {
            return Ok(c);
        }
        drop_cached_check(s, &key);
    }
    let c = check_candidate_with(s, item, path, o, allow_identity_loading)?;
    // A failed check may change after the user replaces the file: only successful checks are
    // retained for retrying a deferred batch.
    cache_check(s, key, &c);
    Ok(c)
}

/// Drops the completed candidate checks retained while a relink retries for loading bytes.
pub fn clear_relink_checks(s: &Session) {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.checks.clear();
}

/// Drops the same-footage review record of one relink request.
pub fn clear_relink_confirmation(s: &Session, item: ItemId, path: &str) {
    let mut cache = s.relink_checks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.epoch == s.document_epoch {
        cache.confirmations.remove(&(item, path.to_string()));
    }
}

/// Check `path` as the new file of media item `item`. The file's identity is still read for search
/// diagnostics, but opening its media (needed for duration, timecode and metadata) is skipped when a
/// cheap check already failed.
pub fn check_candidate(s: &Session, item: ItemId, path: &str, o: &MatchOptions) -> Result<Candidate> {
    check_candidate_with(s, item, path, o, false)
}

/// [`check_candidate`], optionally letting a forced relink continue when only the fingerprint is
/// still loading: the media header can be readable while the read of the file's ends is deferred.
fn check_candidate_with(s: &Session, item: ItemId, path: &str, o: &MatchOptions, allow_identity_loading: bool) -> Result<Candidate> {
    let it = s.project.item(item).ok_or_else(|| bad("media.relink", format!("no item {}", item.0)))?;
    let m = it.as_media().ok_or_else(|| bad("media.relink", format!("item {} is not media", item.0)))?;
    let old = match &m.media {
        MediaRef::File { path } => path.clone(),
        MediaRef::Generator(_) => return Err(bad("media.relink", "generated media has no file to link")),
    };
    let mut c = Candidate { path: path.to_string(), ..Default::default() };
    let (on, oe) = split_ext(file_name(&old));
    let (nn, ne) = split_ext(file_name(path));
    let name_ok = on.eq_ignore_ascii_case(nn);
    let ext_ok = oe.eq_ignore_ascii_case(ne);
    if o.file_name && !name_ok {
        c.problems.push(format!("file name differs ({nn} vs {on})"));
    }
    if o.extension && !ext_ok {
        c.problems.push(format!("extension differs (.{ne} vs .{oe})"));
    }
    let cheap_failed = !c.problems.is_empty();
    if cheap_failed {
        c.score = u32::from(name_ok) * 4 + u32::from(ext_ok) * 2;
    }
    let still_loading = || EngineError::Other(format!("{path}: {}", crate::media_pool::STILL_LOADING));
    // One open of the file gives its identity for the check, its record and, past the checks, the
    // source the item reads. A deferred header read is loading, whatever words the reader's error
    // uses, with the pending flag left set, and the command runs again once the bytes are there. A
    // cheap check that already failed only wants the identity, so a deferred read does not block a
    // search. A forced relink may open the media without the fingerprint: the Script review still
    // asks for confirmation when the identity cannot be confirmed.
    let (input, open_deferred) = crate::media_pool::deferring(|| crate::media_pool::Input::open(path, &*s.services));
    let input = match input {
        Err(_) if open_deferred && cheap_failed => return Ok(c),
        Err(_) if open_deferred => return Err(still_loading()),
        Ok(input) => input,
        Err(e) => {
            if cheap_failed {
                return Ok(c);
            }
            c.problems.push(format!("can't read {path}: {e}"));
            return Ok(c);
        }
    };
    let identify = if allow_identity_loading { crate::media_pool::Identify::IfReadable } else { crate::media_pool::Identify::Required };
    let mut earlier_pending = Some(filmcraft_media::pending::save());
    let (record, record_deferred) = crate::media_pool::deferring(|| input.record(identify));
    let record = match record {
        Ok(record) => {
            if record_deferred && !allow_identity_loading {
                return Err(still_loading());
            }
            // An optional fingerprint deferral is dropped here, while the caller's own pending
            // state is kept; a header read below signals loading on its own.
            if let Some(saved) = earlier_pending.take() {
                filmcraft_media::pending::restore(saved);
            }
            record
        }
        Err(_) if record_deferred && cheap_failed => {
            if let Some(saved) = earlier_pending.take() {
                filmcraft_media::pending::restore(saved);
            }
            return Ok(c);
        }
        Err(_) if record_deferred => return Err(still_loading()),
        Err(e) => {
            if let Some(saved) = earlier_pending.take() {
                filmcraft_media::pending::restore(saved);
            }
            if cheap_failed {
                return Ok(c);
            }
            c.problems.push(format!("can't read {path}: {e}"));
            return Ok(c);
        }
    };
    if let (Some(want), Some(id)) = (m.identity, record.identity) {
        let same = want == id;
        c.identity_match = Some(same);
        if o.clip_id && !same {
            c.problems.push(if want.size != id.size {
                format!("not the same file: {} bytes, the original had {}", id.size, want.size)
            } else {
                "not the same file: the content fingerprint differs".to_string()
            });
        }
    }
    c.record = Some(record);
    if cheap_failed {
        c.score = u32::from(c.identity_match == Some(true)) * 8 + u32::from(name_ok) * 4 + u32::from(ext_ok) * 2;
        return Ok(c);
    }
    if c.problems.is_empty() {
        let (opened, deferred) = crate::media_pool::deferring(|| s.media.open_input(path, input));
        let src = match opened {
            Err(_) if deferred => return Err(still_loading()),
            Err(e) => {
                c.problems.push(format!("can't open {path}: {e}"));
                None
            }
            Ok(_) if deferred => return Err(still_loading()),
            Ok(src) => match crate::dolby_vision::showable(src) {
                Ok(src) => Some(src),
                Err(e) => {
                    c.problems.push(format!("can't open {path}: {e}"));
                    None
                }
            },
        };
        if let Some(src) = src {
            let src = crate::media_pool::with_saved_audio(src, &m.info);
            let info = src.info().clone();
            let fd = m.info.frame_rate().frame_duration();
            if o.duration && m.info.duration > Tick::ZERO && (info.duration - m.info.duration).0.abs() > fd.0 {
                c.problems.push(format!("duration differs ({:.3}s vs {:.3}s)", info.duration.seconds(), m.info.duration.seconds()));
            }
            if o.media_start && info.start_timecode != m.info.start_timecode {
                c.problems.push(format!("media start differs ({:?} vs {:?})", info.start_timecode, m.info.start_timecode));
            }
            if o.metadata {
                if let (Some(a), Some(b)) = (&info.video, &m.info.video)
                    && ((a.width, a.height) != (b.width, b.height) || a.frame_rate != b.frame_rate)
                {
                    c.problems.push(format!(
                        "video differs ({}×{} {} vs {}×{} {})",
                        a.width,
                        a.height,
                        a.frame_rate.label(),
                        b.width,
                        b.height,
                        b.frame_rate.label()
                    ));
                }
                if info.video.is_some() != m.info.video.is_some() {
                    c.problems.push("video stream presence differs".into());
                }
                // an item that describes no audio has no clip that could lose a stream
                if !m.info.audio_streams.is_empty() && (m.info.container.starts_with("MXF ") || info.container.starts_with("MXF ")) {
                    let layout = |i: &MediaInfo| i.audio_streams.iter().map(|s| s.channels).collect::<Vec<_>>();
                    let (actual, expected) = (layout(&info), layout(&m.info));
                    if actual != expected {
                        c.problems.push(format!("audio channels differ ({actual:?} vs {expected:?})"));
                    }
                } else if let (Some(a), Some(b)) = (info.audio(), m.info.audio())
                    && a.channels != b.channels
                {
                    c.problems.push(format!("audio channels differ ({} vs {})", a.channels, b.channels));
                }
            }
            c.info = Some(info);
            c.source = Some(src);
        }
    }
    c.ok = c.problems.is_empty();
    c.score = u32::from(c.identity_match == Some(true)) * 8 + u32::from(name_ok) * 4 + u32::from(ext_ok) * 2 + u32::from(c.ok);
    Ok(c)
}

/// The folder remap implied by a file moving from `old` to `new`: the longest common trailing
/// path components are dropped, the rest is (old prefix, new prefix). Separators are normalised
/// to `/` for matching, so a Windows path can be remapped to a macOS one.
pub fn derive_remap(old: &str, new: &str) -> Option<(String, String)> {
    let norm = |p: &str| p.replace('\\', "/");
    let (o, n) = (norm(old), norm(new));
    let oc: Vec<&str> = o.split('/').collect();
    let nc: Vec<&str> = n.split('/').collect();
    let mut k = 0;
    while k < oc.len().min(nc.len()) && oc[oc.len() - 1 - k] == nc[nc.len() - 1 - k] {
        k += 1;
    }
    if k == 0 {
        return None;
    }
    let op = oc[..oc.len() - k].join("/");
    let np = nc[..nc.len() - k].join("/");
    (op != np).then_some((op, np))
}

/// Apply a remap to a path (None when it doesn't start with the old prefix).
pub fn apply_remap(path: &str, from: &str, to: &str) -> Option<String> {
    let p = path.replace('\\', "/");
    let from = from.replace('\\', "/");
    let to = to.replace('\\', "/");
    let rest = p.strip_prefix(from.trim_end_matches('/'))?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    Some(format!("{}{rest}", to.trim_end_matches('/')))
}

/// One planned relink: item → (new path, checked candidate).
struct Plan {
    item: ItemId,
    cand: Candidate,
}

/// Keep Motion's Anchor Point on the same spot of the picture when media item `item` changes size
/// from `from` to `to`. The anchor is measured in source pixels, so a number left as it was would
/// pin another spot of the new picture to Position: the centre of a 960×540 proxy, (480, 270), is
/// the top-left quarter of its 1920×1080 original. Scales the static value and every keyframe, in
/// every clip that shows `item` (through subclips too). An "auto" (NaN) anchor stays auto.
/// Position (sequence pixels) and Scale (relative to the source) do not depend on the source size
/// and are left as they are.
fn rescale_anchors(proj: &mut Project, item: ItemId, from: (u32, u32), to: (u32, u32)) {
    if from == to || from.0 == 0 || from.1 == 0 || to.0 == 0 || to.1 == 0 {
        return;
    }
    let ((fw, fh), (tw, th)) = ((f64::from(from.0), f64::from(from.1)), (f64::from(to.0), f64::from(to.1)));
    let shows: Vec<ItemId> = proj.items.keys().copied().filter(|&i| proj.resolve_media(i).is_some_and(|(media, _, _)| media == item)).collect();
    let shown_in = |q: &filmcraft_project::Sequence| q.video_tracks.iter().flat_map(|t| t.items.iter()).any(|c| shows.contains(&c.item));
    let seqs: Vec<ItemId> = proj.sequences().filter(|i| i.as_sequence().is_some_and(shown_in)).map(|i| i.id).collect();
    for seq in seqs {
        let Some(q) = proj.sequence_mut(seq) else { continue };
        for clip in q.video_tracks.iter_mut().flat_map(|t| t.items.iter_mut()).filter(|c| shows.contains(&c.item)) {
            if let Some(anchor) = clip.effect_mut("motion").and_then(|m| m.param_mut("anchor")) {
                anchor.map_values(|v| match v {
                    ParamValue::Vec2(v) => ParamValue::Vec2(Vec2::new(v.x * tw / fw, v.y * th / fh)),
                    other => other,
                });
            }
        }
    }
}

fn script_users(s: &Session, media: ItemId) -> Vec<ItemId> {
    s.project.items.keys().copied().filter(|source| s.project.resolve_media(*source).is_some_and(|(root, _, _)| root == media)).collect()
}

fn needs_script_review(s: &Session, media: ItemId, identity: Option<MediaIdentity>) -> bool {
    let users = script_users(s, media);
    s.project.items.values().filter_map(|item| item.as_script()).any(|doc| doc.unverified_marked_takes(&users, identity) > 0)
}

/// The Warp Stabilizer effects of clips that read one of `changed`'s media items: the footage
/// behind them changes, so their analyses no longer describe what renders.
fn stabilizer_clips(s: &Session, changed: &BTreeSet<ItemId>) -> Vec<(ItemId, ClipId, usize)> {
    let mut out = Vec::new();
    for item in s.project.items.values() {
        let ItemKind::Sequence(seq) = &item.kind else { continue };
        for track in seq.all_tracks() {
            for it in &track.items {
                let Some((root, _, _)) = s.project.resolve_media(it.item) else { continue };
                if !changed.contains(&root) {
                    continue;
                }
                for (i, e) in it.effects.iter().enumerate() {
                    if e.effect == "warp_stabilizer" {
                        out.push((item.id, it.id, i));
                    }
                }
            }
        }
    }
    out
}

/// Apply planned relinks as one undo step.
fn apply(s: &mut Session, plans: Vec<Plan>, align_timecode: bool, confirmed_item: Option<ItemId>, label: &str) -> Result<Vec<Value>> {
    // A Script take, like a sequence clip, refers to a Project item. Resolve all subclips
    // before changing any media so both direct and nested references are checked together.
    let script_sources: Vec<_> = plans
        .iter()
        .map(|plan| {
            let sources = script_users(s, plan.item);
            (sources, plan.cand.identity())
        })
        .collect();
    if plans.iter().zip(&script_sources).any(|(plan, (sources, identity))| {
        Some(plan.item) != confirmed_item
            && s.project.items.values().filter_map(|item| item.as_script()).any(|doc| doc.unverified_marked_takes(sources, *identity) > 0)
    }) {
        return Err(bad(
            "media.relink",
            format!(
                "{SCRIPT_MARKS_RELINK_REVIEW}: the file is not identity-confirmed as the same footage; retry with `confirmScriptSameFootage:true` only after review, or rebind the Script take"
            ),
        ));
    }
    let rows: Vec<Value> = plans.iter().map(|p| json!({"item": p.item.0, "path": p.cand.path})).collect();
    let sources: Vec<(ItemId, String, filmcraft_media::SharedSource)> =
        plans.iter().filter_map(|p| p.cand.source.clone().map(|src| (p.item, p.cand.path.clone(), src))).collect();
    // Invalidate the stored analyses inside the same edit, so undo/redo cannot bring back a path
    // that belongs to the old footage.
    let changed: BTreeSet<ItemId> = plans.iter().map(|p| p.item).collect();
    let stabilizers = stabilizer_clips(s, &changed);
    s.edit(label, |proj, _| {
        for (p, (users, identity)) in plans.iter().zip(&script_sources) {
            let old_size = proj.source_size(p.item);
            let Some(it) = proj.item_mut(p.item) else { continue };
            let Some(m) = it.as_media_mut() else { continue };
            let old_tc = m.info.start_timecode;
            let rate = m.info.frame_rate();
            m.media = MediaRef::File { path: p.cand.path.clone() };
            m.offline = false;
            if let Some(record) = &p.cand.record {
                // The proxy is made from the new file if the records prove it was made from the
                // file this link read, by identity and by stamp: its record then moves to that
                // file, so a later change of the file shows by its stamp. Otherwise it keeps what
                // it was made from, and is current again only on a file that record describes.
                if let Some(origin) = m.proxy_made_from.as_mut()
                    && origin.describes(record)
                {
                    *origin = record.clone();
                }
                if record.identity.is_some() {
                    m.identity = record.identity;
                }
                m.last_read = Some(record.clone());
            }
            let mut shift = Tick::ZERO;
            if let Some(info) = &p.cand.info {
                let new_tc = info.start_timecode;
                if align_timecode && let (Some(a), Some(b)) = (old_tc, new_tc) {
                    // what was at old timecode a + t sits at new media time t + (a - b), each
                    // timecode in its own file's frames (an EDL item's are at the list's rate)
                    shift = info.frame_rate().tick_of(b) - rate.tick_of(a);
                }
                crate::clip_ops::take_file_info(it, info.clone());
            }
            proj.shift_media_time(p.item, shift);
            for item in proj.items.values_mut() {
                if let ItemKind::Script(doc) = &mut item.kind
                    && doc.slates.iter().flat_map(|slate| &slate.takes).any(|take| take.source.is_some_and(|source| users.contains(&source)))
                {
                    std::sync::Arc::make_mut(doc).relink_sources(users, *identity);
                }
            }
            if p.cand.info.is_some() {
                // The item's size is now the file's own. An anchor that is a number keeps its spot
                // in the picture (the proxy's centre is the original's centre). Clips that came
                // from an interchange import while the file was missing still have an "auto" (NaN)
                // anchor waiting for it: centre it in the real picture. Points measured in the
                // frame are not touched: one still "auto" in a saved project renders where it
                // always did, which resolving it with today's default would move.
                if let (Some(from), Some(to)) = (old_size, proj.source_size(p.item)) {
                    rescale_anchors(proj, p.item, from, to);
                }
                proj.resolve_placed_anchors(|source| source.id == p.item);
            }
        }
        for (seq, clip, effect) in &stabilizers {
            if let Some(q) = proj.sequence_mut(*seq)
                && let Some((_, it)) = q.find_item_mut(*clip)
                && let Some(e) = it.effects.get_mut(*effect)
            {
                crate::stabilizer::clear_analysis(e);
            }
        }
        Ok(())
    })?;
    // Stop analyses still running for those clips (their result can no longer be stored) and drop
    // the render caches; a failed relink returns before this, leaving them untouched.
    for (_, clip, effect) in &stabilizers {
        crate::stabilizer::cancel(s, *clip, *effect);
    }
    filmcraft_render::vfx::clear_stabilizer_cache();
    for p in &plans {
        s.media.allow(&p.cand.path);
    }
    s.note_reads(&plans.iter().map(|p| p.item).collect::<Vec<_>>());
    for (item, path, src) in sources {
        let raw = s.project.item(item).and_then(|it| it.as_media()).and_then(|clip| clip.interpret.raw);
        s.media.insert_reopened_file(item, &path, src, raw);
    }
    let gone: Vec<ItemId> = plans.iter().map(|p| p.item).collect();
    s.offline.missing.retain(|i| !gone.contains(i));
    if s.offline.missing.is_empty() {
        s.offline.prompt = false;
    }
    Ok(rows)
}

/// Other missing items that the remap (or the new file's folder) finds, checked. A loading
/// candidate is held as a retryable error so ready siblings can still be applied.
fn others(s: &Session, skip: ItemId, old: &str, new: &str, o: &MatchOptions, exclude: &[ItemId]) -> Result<(Vec<Plan>, Option<EngineError>)> {
    let remap = derive_remap(old, new);
    let new_dir = Path::new(new).parent().map(Path::to_path_buf);
    let mut out = Vec::new();
    let mut loading_error = None;
    for m in scan(&s.project, &s.media, &*s.services) {
        let id = ItemId(m.item);
        if id == skip || exclude.contains(&id) || m.status != "missing" {
            continue;
        }
        let mut tries = Vec::new();
        if let Some((f, t)) = &remap
            && let Some(p) = apply_remap(&m.path, f, t)
        {
            tries.push(p);
        }
        if let Some(d) = &new_dir {
            tries.push(d.join(&m.file_name).to_string_lossy().into_owned());
        }
        let mut loading = None;
        let mut found = false;
        for p in tries {
            if s.services.file_size(&p).is_err() {
                continue;
            }
            match check_candidate_cached(s, id, &p, o, false) {
                Ok(c) if c.ok => {
                    out.push(Plan { item: id, cand: c });
                    found = true;
                    break;
                }
                Err(e) if e.to_string().contains(crate::media_pool::STILL_LOADING) => {
                    // Clear this candidate's deferral so later candidates read independently; it is
                    // marked again once the ready plans have been applied.
                    let _ = filmcraft_media::pending::take();
                    if loading.is_none() {
                        loading = Some(e);
                    }
                }
                _ => {}
            }
        }
        if !found
            && loading_error.is_none()
            && let Some(e) = loading
        {
            loading_error = Some(e);
        }
    }
    Ok((out, loading_error))
}

/// `media.relink`: link `item` to `path` (checked unless `force`), then the others.
pub fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    let confirmation = u64_p(p, "item").zip(str_p(p, "path")).map(|(item, path)| (ItemId(item), path.to_string()));
    let result = relink_impl(s, p);
    finish_relink(s, confirmation, result)
}

fn relink_impl(s: &mut Session, p: &Value) -> Result<Value> {
    let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("media.relink", "need `item`"))?;
    let path = str_p(p, "path").ok_or_else(|| bad("media.relink", "need `path`"))?.to_string();
    let force = bool_p(p, "force").unwrap_or(false);
    let o = MatchOptions::from_params(p);
    let old = match s.project.item(item).and_then(|i| i.as_media()).map(|m| m.media.clone()) {
        Some(MediaRef::File { path }) => path,
        _ => return Err(bad("media.relink", format!("item {} is not file media", item.0))),
    };
    let confirmed_item = bool_p(p, "confirmScriptSameFootage").unwrap_or(false).then_some(item);
    // Capture the marked takes before any candidate read can defer, so a take marked while the
    // file is still loading is not silently covered by the first confirmation. The candidate
    // identity is applied when the current takes are compared below, so identity-confirmed relinks
    // still need no review.
    let confirmation = confirmed_item.map(|_| confirmed_takes(s, item, &path, unverified_marked_takes(s, item, None)));
    let mut c = match check_candidate_cached(s, item, &path, &o, force) {
        Ok(c) => c,
        Err(e) if confirmed_item.is_some() && e.to_string().contains(crate::media_pool::STILL_LOADING) => {
            return Err(bad(
                "media.relink",
                format!(
                    "{SCRIPT_MARKS_RELINK_REVIEW}: the candidate file's identity was not readable when the same-footage confirmation was given; review it before relinking"
                ),
            ));
        }
        Err(e) => return Err(e),
    };
    if !c.ok && !force {
        return Err(EngineError::Other(format!("{} doesn't match {}: {}", file_name(&path), file_name(&old), c.problems.join("; "))));
    }
    if c.source.is_none() {
        // Forced past a failed check: the file was never opened for its properties, so do it now
        // and let the item take the new file's own info instead of keeping the old file's, and
        // what that open read as its record. A file FilmCraft can't show is refused as the check
        // refuses it, saying why. A read still being fetched is loading, not a terminal failure.
        let mut earlier_pending = Some(filmcraft_media::pending::save());
        let (opened, deferred) = crate::media_pool::deferring(|| s.media.open_file_recorded(&path, &*s.services, crate::media_pool::Identify::IfReadable));
        let (src, record) = match opened {
            Err(_) if deferred => {
                // Bind the confirmation before waiting, even if the candidate has no identity yet:
                // a later readable fingerprint must not become the first binding without review.
                if confirmed_item.is_some() {
                    confirmed_identity(s, item, &path, c.identity());
                }
                return Err(EngineError::Other(format!("{path}: {}", crate::media_pool::STILL_LOADING)));
            }
            Err(e) => {
                if let Some(saved) = earlier_pending.take() {
                    filmcraft_media::pending::restore(saved);
                }
                return Err(EngineError::Other(format!("{path} can't be opened: {e}")));
            }
            Ok(pair) => {
                // The optional fingerprint deferral is not a deferred header: restore the caller's
                // pending state before the format check, which must report a readable unsupported
                // file as a format error, while a deferred header above stays loading.
                if let Some(saved) = earlier_pending.take() {
                    filmcraft_media::pending::restore(saved);
                }
                pair
            }
        };
        let src = crate::dolby_vision::showable(src).map_err(|e| EngineError::Other(format!("{path} can't be opened: {e}")))?;
        let src = match s.project.item(item).and_then(|i| i.as_media()) {
            Some(m) => crate::media_pool::with_saved_audio(src, &m.info),
            None => src,
        };
        c.info = Some(src.info().clone());
        c.source = Some(src);
        c.record = Some(record);
    }
    #[cfg(test)]
    crate::media_pool::run_seam(&CANDIDATE_OPENED);
    let candidate_identity = c.identity();
    if let (Some(_), Some(confirmed)) = (confirmed_item, &confirmation) {
        if let Some((first, recorded)) = confirmed_identity(s, item, &path, candidate_identity)
            && !first
        {
            let same = matches!((recorded, candidate_identity), (Some(a), Some(b)) if a == b);
            if !same {
                return Err(bad(
                    "media.relink",
                    format!(
                        "{SCRIPT_MARKS_RELINK_REVIEW}: the candidate file changed or its identity cannot be confirmed since the same-footage confirmation; review it before relinking"
                    ),
                ));
            }
        }
        let current = unverified_marked_takes(s, item, candidate_identity);
        if current.iter().any(|take| !confirmed.contains(take)) {
            return Err(bad(
                "media.relink",
                format!("{SCRIPT_MARKS_RELINK_REVIEW}: a Script take was marked since the same-footage confirmation; review it before relinking"),
            ));
        }
    }
    let mut plans = vec![Plan { item, cand: c }];
    let mut needs_review = Vec::new();
    let mut deferred_loading = None;
    let exclude: Vec<ItemId> = p.get("excludeItems").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).map(ItemId).collect();
    if o.relink_others {
        let (siblings, loading) = others(s, item, &old, &path, &o, &exclude)?;
        deferred_loading = loading;
        for plan in siblings {
            if needs_script_review(s, plan.item, plan.cand.identity()) {
                needs_review.push(json!({"item": plan.item.0, "path": plan.cand.path, "reason": SCRIPT_MARKS_RELINK_REVIEW}));
            } else {
                plans.push(plan);
            }
        }
    }
    // A loading companion keeps the whole relink pending: apply nothing yet so a retry with the
    // original binding guard re-runs the complete request once the companion is readable.
    if let Some(e) = deferred_loading {
        filmcraft_media::pending::mark();
        return Err(e);
    }
    let rows = apply(s, plans, o.align_timecode, confirmed_item, "Link Media")?;
    Ok(json!({"relinked": rows, "needsReview": needs_review, "remaining": s.offline.missing.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// `media.autoRelink`: `{from, to}` remaps a folder prefix; `{folder}` searches a folder tree.
pub fn auto_relink(s: &mut Session, p: &Value) -> Result<Value> {
    let result = auto_relink_impl(s, p);
    finish_relink(s, None, result)
}

/// Successful checks are only useful while a loading operation is still retrying; a terminal result
/// clears them so a later request reopens the candidate file, and clears only that request's
/// Script-marks review record so other queued relinks keep theirs.
fn finish_relink<T>(s: &Session, confirmation: Option<(ItemId, String)>, result: Result<T>) -> Result<T> {
    let terminal = match &result {
        Ok(_) => true,
        Err(e) => !e.to_string().contains(crate::media_pool::STILL_LOADING),
    };
    if terminal {
        clear_relink_checks(s);
        if let Some((item, path)) = confirmation {
            clear_relink_confirmation(s, item, &path);
        }
    }
    result
}

fn auto_relink_impl(s: &mut Session, p: &Value) -> Result<Value> {
    let o = MatchOptions::from_params(p);
    let missing: Vec<Missing> = scan(&s.project, &s.media, &*s.services).into_iter().filter(|m| m.status == "missing").collect();
    let mut plans = Vec::new();
    let mut failed = Vec::new();
    if let (Some(from), Some(to)) = (str_p(p, "from"), str_p(p, "to")) {
        for m in &missing {
            let Some(np) = apply_remap(&m.path, from, to) else { continue };
            match check_candidate_cached(s, ItemId(m.item), &np, &o, false) {
                Ok(c) if c.ok => plans.push(Plan { item: ItemId(m.item), cand: c }),
                Ok(c) => failed.push(json!({"item": m.item, "path": np, "problems": c.problems})),
                Err(e) if e.to_string().contains(crate::media_pool::STILL_LOADING) => {
                    let _ = filmcraft_media::pending::take();
                    failed.push(json!({"item": m.item, "path": np, "problems": [e.to_string()]}));
                }
                Err(e) => failed.push(json!({"item": m.item, "path": np, "problems": [e.to_string()]})),
            }
        }
    } else if let Some(folder) = str_p(p, "folder") {
        let index = index_folder(Path::new(folder), 20_000);
        for m in &missing {
            let key = m.file_name.to_ascii_lowercase();
            let id = ItemId(m.item);
            let mut best: Option<Candidate> = None;
            let mut best_key: Option<CheckKey> = None;
            let mut loading = None;
            for cand in index.get(&key).into_iter().flatten() {
                let path = cand.to_string_lossy();
                let check_key = check_key(s, id, &path, &o, false);
                let checked = match check_key.as_ref().and_then(|key| cached_check(s, key)) {
                    Some(c) => match cached_check_current(s, &path, &c) {
                        Ok(true) => Ok(c),
                        Ok(false) => {
                            if let Some(key) = &check_key {
                                drop_cached_check(s, key);
                            }
                            check_candidate_with(s, id, &path, &o, false)
                        }
                        Err(e) => Err(e),
                    },
                    None => check_candidate_with(s, id, &path, &o, false),
                };
                match checked {
                    Ok(c) if c.ok && best.as_ref().is_none_or(|b| c.score > b.score) => {
                        best = Some(c);
                        best_key = check_key;
                    }
                    Err(e) if e.to_string().contains(crate::media_pool::STILL_LOADING) => {
                        let _ = filmcraft_media::pending::take();
                        if loading.is_none() {
                            loading = Some(e);
                        }
                    }
                    _ => {}
                }
            }
            match best {
                Some(c) => {
                    if let Some(key) = best_key {
                        cache_selected_check(s, key, &c);
                    }
                    plans.push(Plan { item: id, cand: c });
                }
                None if let Some(e) = loading => failed.push(json!({"item": m.item, "path": m.path, "problems": [e.to_string()]})),
                None => failed.push(json!({"item": m.item, "path": m.path, "problems": ["no matching file found"]})),
            }
        }
    } else {
        return Err(bad("media.autoRelink", "need `from` and `to`, or `folder`"));
    }
    let mut needs_review = Vec::new();
    plans.retain(|plan| {
        if needs_script_review(s, plan.item, plan.cand.identity()) {
            needs_review.push(json!({"item": plan.item.0, "path": plan.cand.path, "reason": SCRIPT_MARKS_RELINK_REVIEW}));
            false
        } else {
            true
        }
    });
    let rows = if plans.is_empty() { Vec::new() } else { apply(s, plans, o.align_timecode, None, "Link Media")? };
    refresh(s);
    Ok(json!({"relinked": rows, "failed": failed, "needsReview": needs_review, "remaining": s.offline.missing.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// Files under `root` by lower-case file name (breadth-first, at most `limit` files).
pub fn index_folder(root: &Path, limit: usize) -> BTreeMap<String, Vec<PathBuf>> {
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    let mut n = 0;
    while let Some(d) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = e.file_type() else { continue };
            // A relink search must stay within the folder explicitly chosen by the user. In
            // particular, following a directory symlink can make a small loop defeat the file
            // budget and walk an unrelated tree. Symlinked files are still candidates.
            let is_file = if file_type.is_symlink() { std::fs::metadata(&p).is_ok_and(|m| m.is_file()) } else { file_type.is_file() };
            if file_type.is_dir() {
                queue.push_back(p);
            } else if is_file {
                out.entry(name.to_ascii_lowercase()).or_default().push(p);
                n += 1;
                if n >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// `media.search {folder, item?, exactName?}`: candidate files for one missing item (or all).
pub fn search(s: &Session, p: &Value) -> Result<Value> {
    let folder = str_p(p, "folder").ok_or_else(|| bad("media.search", "need `folder`"))?;
    let exact = bool_p(p, "exactName").unwrap_or(true);
    let o = MatchOptions::from_params(p);
    let items: Vec<ItemId> = match u64_p(p, "item") {
        Some(i) => vec![ItemId(i)],
        None => scan(&s.project, &s.media, &*s.services).into_iter().filter(|m| m.status == "missing").map(|m| ItemId(m.item)).collect(),
    };
    let index = index_folder(Path::new(folder), 20_000);
    let mut out = Vec::new();
    for id in items {
        let Some(MediaRef::File { path }) = s.project.item(id).and_then(|i| i.as_media()).map(|m| m.media.clone()) else { continue };
        let fname = file_name(&path).to_ascii_lowercase();
        let stem = split_ext(&fname).0.to_string();
        let mut cands: Vec<Candidate> = Vec::new();
        for (name, paths) in &index {
            let hit = if exact { *name == fname } else { split_ext(name).0 == stem || name.contains(&stem) };
            if !hit {
                continue;
            }
            for f in paths {
                let earlier_pending = filmcraft_media::pending::save();
                // Search lists the ready candidates; a candidate whose header is still loading
                // is skipped like any other unreadable candidate and can be found by a later
                // search once its bytes arrive.
                if let Ok(mut c) = check_candidate(s, id, &f.to_string_lossy(), &o) {
                    // results are listed, not played: holding every candidate's decoder (and a
                    // decoded still for each alias of one image) kept them all in memory;
                    // relinking reopens the chosen file
                    c.source = None;
                    cands.push(c);
                }
                filmcraft_media::pending::restore(earlier_pending);
            }
        }
        cands.sort_by(|a, b| b.score.cmp(&a.score).then(a.path.cmp(&b.path)));
        out.push(json!({"item": id.0, "candidates": cands}));
    }
    Ok(json!({"results": out}))
}

/// Whether Make Offline ▸ delete may remove `path` for item `id`: a regular file (not a link or
/// a folder) with a media extension, whose size and fingerprint equal the ones recorded when the
/// item was imported or linked. An item with no recorded identity (a New Offline File placeholder,
/// or a project from an older build) has no evidence it was ever linked to this file, so it goes
/// offline and its file is left alone; relinking it records an identity.
fn deletable_media(s: &Session, id: ItemId, path: &str) -> bool {
    let p = Path::new(path);
    if !filmcraft_media::is_importable(p) || !std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let recorded = s.project.item(id).and_then(|i| i.as_media()).and_then(|m| m.identity);
    recorded.is_some_and(|want| identity_of(&*s.services, path).is_ok_and(|have| have == want))
}

/// `media.makeOffline {items?, deleteFiles?}`.
pub fn make_offline(s: &mut Session, p: &Value) -> Result<Value> {
    let items = target_items_p(p, "media.makeOffline")?.unwrap_or_else(|| s.state.project_selection.clone());
    let files: Vec<(ItemId, String)> = items
        .iter()
        .filter_map(|i| match s.project.item(*i).and_then(|it| it.as_media()).map(|m| &m.media) {
            Some(MediaRef::File { path }) => Some((*i, path.clone())),
            _ => None,
        })
        .collect();
    if files.is_empty() {
        return Err(bad("media.makeOffline", "select file-based media items"));
    }
    let delete = bool_p(p, "deleteFiles").unwrap_or(false);
    let ids: Vec<ItemId> = files.iter().map(|(i, _)| *i).collect();
    mark_offline(s, "Make Offline", &ids)?;
    let mut deleted = Vec::new();
    if delete {
        for (id, path) in &files {
            // Stored paths in an opened document are not authority to delete arbitrary files.
            // Delete only the resolved path that the media pool permits opening, and only when
            // it is a regular media file that is still the one the item was linked to.
            if let Ok(path) = s.media.follow(path)
                && deletable_media(s, *id, &path)
                && std::fs::remove_file(&path).is_ok()
            {
                deleted.push(path.clone());
            }
        }
    }
    refresh(s);
    Ok(json!({"offline": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "deleted": deleted}))
}

/// Make the media `items` offline on purpose, as one undo step labelled `label`. Like every move
/// of the flag, this lets go of what the pool holds for each item at once
/// ([`crate::MediaPool::let_go`]), whether or not a view ever shows the slate: the file, which may
/// change unseen while its media is offline, is not held open for it meanwhile. The item's
/// offline record is written with the flag, so a job queued from an older snapshot cannot take
/// the item's word on itself away from it.
fn mark_offline(s: &mut Session, label: &str, items: &[ItemId]) -> Result<()> {
    s.edit(label, |proj, _| {
        for i in items {
            if let Some(m) = proj.item_mut(*i).and_then(|it| it.as_media_mut()) {
                m.offline = true;
            }
        }
        Ok(())
    })?;
    for i in items {
        s.media.let_go(*i, MediaPool::made_offline_status(&s.project, *i).map_or(OfflineChange::Clear, OfflineChange::Set));
    }
    Ok(())
}

fn status_json(s: &Session, id: ItemId) -> Option<Value> {
    let it = s.project.item(id)?;
    let m = it.as_media()?;
    let path = match &m.media {
        MediaRef::File { path } => Some(path.clone()),
        MediaRef::Generator(_) => None,
    };
    let status = match &path {
        None => "generated",
        Some(_) if m.offline => "offline",
        Some(p) if s.media.follow(p).ok().is_none_or(|file| s.services.file_size(&file).is_err()) => "missing",
        Some(_) => match s.media.offline_status(id) {
            Some(o) if o.reason == filmcraft_render::offline::OfflineReason::Unreadable => "unreadable",
            _ => "online",
        },
    };
    let proxy = match &m.proxy {
        Some(MediaRef::File { path }) => json!({
            "path": path,
            "online": s.media.follow(path).is_ok_and(|file| s.services.file_size(&file).is_ok()),
            "stale": m.proxy_is_stale(),
        }),
        _ => Value::Null,
    };
    Some(json!({
        "item": id.0,
        "name": it.name,
        "path": path,
        "status": status,
        "identity": m.identity,
        "proxy": proxy,
    }))
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "media.findMissing",
            label: "Find Missing Media",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: |s, _| {
                let list = refresh(s);
                Ok(json!({"missing": list}))
            },
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.status",
            label: "Media Status",
            menu: &[],
            shortcut: None,
            params: r#"{"item":id?}"#,
            enabled: always,
            run: |s, p| {
                let ids: Vec<ItemId> = match u64_p(p, "item") {
                    Some(i) => vec![ItemId(i)],
                    None => s.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).collect(),
                };
                Ok(Value::Array(ids.into_iter().filter_map(|i| status_json(s, i)).collect()))
            },
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.linkMedia",
            label: "Link Media…",
            menu: &["File"],
            shortcut: None,
            params: r#"{}  (opens the Link Media dialog; agents use media.relink / media.autoRelink)"#,
            enabled: always,
            run: |s, _| {
                let list = refresh(s);
                s.offline.prompt = !list.is_empty();
                Ok(json!({"missing": list}))
            },
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.relink",
            label: "Relink Media",
            menu: &[],
            shortcut: None,
            params: r#"{"item":id,"path":str,"force":bool=false,"confirmScriptSameFootage":bool=false,"relinkOthers":bool=true,"alignTimecode":bool=false,"match":{"fileName":bool,"extension":bool,"clipId":bool,"duration":bool,"mediaStart":bool,"metadata":bool}?}"#,
            enabled: always,
            run: relink,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.refreshChanged",
            label: "Refresh Changed Media",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: always,
            run: crate::media_watch::refresh_changed,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.replaceFootage",
            label: "Replace Footage…",
            menu: &[],
            shortcut: None,
            params: r#"{"item":id,"path":str}"#,
            enabled: always,
            run: |s, p| {
                let mut q = p.clone();
                q["force"] = json!(true);
                q["relinkOthers"] = json!(false);
                relink(s, &q)
            },
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.autoRelink",
            label: "Relink Moved Media",
            menu: &[],
            shortcut: None,
            params: r#"{"from":str,"to":str}|{"folder":str} + match options"#,
            enabled: always,
            run: auto_relink,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.search",
            label: "Search for Media",
            menu: &[],
            shortcut: None,
            params: r#"{"folder":str,"item":id?,"exactName":bool=true}"#,
            enabled: always,
            run: |s, p| search(s, p),
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.makeOffline",
            label: "Make Offline…",
            menu: &["File"],
            shortcut: None,
            params: r#"{"items":[id]?,"deleteFiles":bool=false}"#,
            enabled: |s| {
                let any = s
                    .state
                    .project_selection
                    .iter()
                    .any(|i| s.project.item(*i).and_then(|x| x.as_media()).is_some_and(|m| matches!(m.media, MediaRef::File { .. })));
                if any { Ok(()) } else { Err("select file-based media in the Project panel".into()) }
            },
            run: make_offline,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "media.offlineAll",
            label: "Offline All",
            menu: &[],
            shortcut: None,
            params: "{}  (mark every missing file offline, saved with the project, and close the Link Media dialog)",
            enabled: always,
            run: offline_all,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

/// `media.offlineAll`: mark every missing item offline on purpose, so the project remembers the
/// choice and reopening it does not ask again (as in Premiere). Relinking clears the mark.
fn offline_all(s: &mut Session, _: &Value) -> Result<Value> {
    let ids: Vec<ItemId> = s.offline.missing.iter().copied().filter(|i| s.project.item(*i).and_then(|it| it.as_media()).is_some_and(|m| !m.offline)).collect();
    if !ids.is_empty() {
        mark_offline(s, "Offline All", &ids)?;
    }
    s.offline.prompt = false;
    Ok(json!({"offline": s.offline.missing.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// After a project opens: find missing files and ask for them. Returns `file.open`'s
/// `missingMedia`: how many items `media.findMissing` lists ([`refresh`]), whatever their status
/// (`missing`, `offline` for media made offline on purpose, `proxyMissing`), except those listed
/// only for a proxy out of date (`proxyStale`): that is no file missing, and one whose original is
/// being read anew is out of date only until the read lands. The prompt and its message count only
/// the `missing` ones.
pub fn on_open(s: &mut Session) -> usize {
    let list = refresh(s);
    let refused: Vec<String> =
        list.iter().filter(|m| m.status == "missing").filter_map(|m| s.media.follow(&m.path).err().map(|why| format!("{} ({why})", m.path))).collect();
    if !refused.is_empty() {
        log::warn!("media paths stored in the project not opened: {}", refused.join(", "));
        s.toast(format!("Not opening {} media file(s) the project names on another computer or device; File > Link Media… reconnects them", refused.len()));
    }
    // Items made offline on purpose (Make Offline / Offline All) don't ask again.
    let missing = list.iter().filter(|m| m.status == "missing").count();
    s.offline.prompt = missing > 0;
    if missing > 0 {
        s.toast(format!("{missing} media file(s) are missing; File > Link Media… reconnects them"));
    }
    list.iter().filter(|m| m.status != "proxyStale").count()
}
