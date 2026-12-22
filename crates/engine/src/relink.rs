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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use filmcraft_geom::Vec2;
use filmcraft_media::MediaInfo;
use filmcraft_project::{ClipId, FileRecord, ItemId, ItemKind, MediaIdentity, MediaRef, ParamValue, Project};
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
    /// A change of a file [`renamed_others`] picked, run before it is opened again to be linked.
    pub(crate) static RENAMED_PICKED: crate::media_pool::SeamCode = crate::media_pool::SeamCode::new(None);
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

/// Check `path` as the new file of media item `item`. Opening the file (needed for duration,
/// timecode and metadata) is skipped when a cheap check already failed.
pub fn check_candidate(s: &Session, item: ItemId, path: &str, o: &MatchOptions) -> Result<Candidate> {
    check_candidate_within(s, item, path, o, u64::MAX)
}

/// [`check_candidate`] for a file nobody chose: past `max_whole` bytes it is read whole to be identified only when it is
/// known to be the item's own, by its fingerprint.
fn check_candidate_within(s: &Session, item: ItemId, path: &str, o: &MatchOptions, max_whole: u64) -> Result<Candidate> {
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
    // one open of the file gives its identity for the check, its record and, past the checks, the
    // source the item reads
    let read = crate::media_pool::Input::open(path, &*s.services).and_then(|input| Ok((input.record(crate::media_pool::Identify::Required)?, input)));
    let input = match read {
        Ok((record, input)) => {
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
            input
        }
        Err(e) => {
            c.problems.push(format!("can't read {path}: {e}"));
            return Ok(c);
        }
    };
    if c.problems.is_empty() {
        let max_whole = if c.identity_match == Some(true) { u64::MAX } else { max_whole };
        match s.media.open_input_within(path, input, max_whole).and_then(crate::dolby_vision::showable) {
            Ok(src) => {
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
                    if let (Some(a), Some(b)) = (info.audio(), m.info.audio())
                        && a.channels != b.channels
                    {
                        c.problems.push(format!("audio channels differ ({} vs {})", a.channels, b.channels));
                    }
                }
                c.info = Some(info);
                c.source = Some(src);
            }
            Err(e) => c.problems.push(format!("can't open {path}: {e}")),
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
            let Some(m) = proj.item_mut(p.item).and_then(|i| i.as_media_mut()) else { continue };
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
                m.info = info.clone();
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

/// Other missing items that the remap (or the new file's folder) finds, checked.
fn others(s: &Session, skip: ItemId, old: &str, new: &str, folder: Option<&str>, o: &MatchOptions) -> Vec<Plan> {
    let remap = derive_remap(old, new);
    let new_dir = Path::new(new).parent().map(Path::to_path_buf);
    let mut out = Vec::new();
    for m in scan(&s.project, &s.media, &*s.services) {
        let id = ItemId(m.item);
        if id == skip || m.status != "missing" {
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
        for p in tries {
            if s.services.file_size(&p).is_err() {
                continue;
            }
            if let Ok(c) = check_candidate(s, id, &p, o)
                && c.ok
            {
                out.push(Plan { item: id, cand: c });
                break;
            }
        }
    }
    // With any name allowed, the rest may have been renamed: looked for in the folder searched, or beside the file
    // chosen, and linked only where there is no doubt which file is theirs.
    // The folder given counts only when the chosen file is in it: a file located by hand somewhere else opens no
    // other folder tree than its own. The folder the file sits in is compared, not where a file link points: a link
    // found in the search folder is still in it.
    let inside = |f: &Path| {
        let root = crate::doc_path::spelled_out(&f.to_string_lossy());
        Path::new(new).parent().is_some_and(|dir| Path::new(&crate::doc_path::spelled_out(&dir.to_string_lossy())).starts_with(root))
    };
    let folder = folder.filter(|f| !f.trim().is_empty()).map(PathBuf::from).filter(|f| inside(f)).or_else(|| new_dir.clone());
    if !o.file_name
        && let Some(folder) = folder
    {
        out.extend(renamed_others(s, skip, new, &folder, &out, o));
    }
    out
}

/// The missing items other than `skip` and those `planned` whose file in `folder` is certain: one with the original's
/// fingerprint, else the only passing file of the original's size that is no item's media or proxy and no other item wants.
/// A file of the right size is certain only when the whole folder was looked through: one left out could be the same size.
fn renamed_others(s: &Session, skip: ItemId, chosen: &str, folder: &Path, planned: &[Plan], o: &MatchOptions) -> Vec<Plan> {
    let (index, complete) = index_folder_complete(folder, 20_000);
    // A file found here or picked by the user: a link and the file it points to are one file.
    let real = |p: &str| crate::doc_path::spelled_out(p);
    // A stored path is looked up only where the document lets it be followed; one it refuses is compared by its
    // spelling, never opened, and still counts as taken.
    let stored = |p: &str| match s.media.follow(p) {
        Ok(file) => real(&file),
        Err(_) => lexical(p),
    };
    // a file is taken when either spelling of it is: a stored path refused above is known only by its text
    let is_taken = |taken: &BTreeSet<String>, p: &str| taken.contains(&real(p)) || taken.contains(&lexical(p));
    let mut taken: BTreeSet<String> = s
        .project
        .items
        .values()
        .filter_map(|i| i.as_media())
        .flat_map(|m| [Some(&m.media), m.proxy.as_ref()])
        .filter_map(|media| match media {
            Some(MediaRef::File { path }) => Some(stored(path)),
            _ => None,
        })
        .collect();
    for p in std::iter::once(chosen).chain(planned.iter().map(|p| p.cand.path.as_str())) {
        taken.insert(real(p));
        taken.insert(lexical(p));
    }
    // per item: the file picked, as it was checked, and every free file of its size it could be
    let mut wants: Vec<(ItemId, Option<Candidate>, BTreeSet<String>)> = Vec::new();
    // missing items with no recorded size: never linked here, but any file could be theirs
    let mut no_size: Vec<ItemId> = Vec::new();
    for m in scan(&s.project, &s.media, &*s.services) {
        let id = ItemId(m.item);
        // one planned already is settled, unless its Script marks hold it back: it stays missing, and a file here may be its
        let plan = planned.iter().find(|p| p.item == id);
        if id == skip || m.status != "missing" || plan.is_some_and(|p| !needs_script_review(s, id, p.cand.identity())) {
            continue;
        }
        // never a guess: only a file of the original's size, which a rename or a move keeps
        let Some(size) = s.project.item(id).and_then(|i| i.as_media()).and_then(|m| m.identity).map(|i| i.size) else {
            no_size.push(id);
            continue;
        };
        let Ok(found) = any_name_candidates(s, id, &index, o, true) else { continue };
        let sized = |c: &&Candidate| c.identity().map(|i| i.size) == Some(size);
        let free: BTreeSet<String> = found.iter().filter(sized).filter(|c| !is_taken(&taken, &c.path)).map(|c| real(&c.path)).collect();
        let fingerprint = found.iter().find(|c| c.identity_match == Some(true));
        let only = (complete && free.len() == 1).then(|| found.iter().find(|c| free.contains(&real(&c.path)))).flatten();
        let pick = if plan.is_none() { fingerprint.or(only).cloned() } else { None };
        wants.push((id, pick, free));
    }
    // a file of the right size that another missing item could be is no certain answer
    let demand = |path: &str| {
        let r = real(path);
        wants.iter().filter(|w| w.2.contains(&r)).count()
    };
    #[cfg(test)]
    crate::media_pool::run_seam(&RENAMED_PICKED);
    let mut out: Vec<Plan> = Vec::new();
    for (id, pick, _) in &wants {
        let Some(pick) = pick else { continue };
        let path = &pick.path;
        if pick.identity_match != Some(true) && (demand(path) > 1 || no_size.iter().any(|u| check_candidate(s, *u, path, o).is_ok_and(|c| c.ok))) {
            continue;
        }
        // opened again, to have the source the item reads; a file replaced since it was looked at is not the one chosen,
        // even where the new one is of the same size
        if let Ok(c) = check_candidate(s, *id, path, o)
            && c.ok
            && c.identity() == pick.identity()
        {
            out.push(Plan { item: *id, cand: c });
        }
    }
    let claims = |path: &str| out.iter().filter(|p| real(&p.cand.path) == real(path)).count();
    let unsure: Vec<ItemId> = out.iter().filter(|p| p.cand.identity_match != Some(true) && claims(&p.cand.path) > 1).map(|p| p.item).collect();
    out.retain(|p| !unsure.contains(&p.item));
    out
}

/// `path` made absolute and its `.` and `..` folded, by its text alone: the file system is not asked.
pub(crate) fn lexical(path: &str) -> String {
    let path = crate::doc_path::ordinary_spelling(path.to_string());
    let p = std::path::absolute(&path).unwrap_or_else(|_| PathBuf::from(&path));
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out.to_string_lossy().into_owned()
}

/// `media.relink`: link `item` to `path` (checked unless `force`), then the others.
pub fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("media.relink", "need `item`"))?;
    let path = str_p(p, "path").ok_or_else(|| bad("media.relink", "need `path`"))?.to_string();
    let force = bool_p(p, "force").unwrap_or(false);
    let o = MatchOptions::from_params(p);
    let old = match s.project.item(item).and_then(|i| i.as_media()).map(|m| m.media.clone()) {
        Some(MediaRef::File { path }) => path,
        _ => return Err(bad("media.relink", format!("item {} is not file media", item.0))),
    };
    let mut c = check_candidate(s, item, &path, &o)?;
    if !c.ok && !force {
        return Err(EngineError::Other(format!("{} doesn't match {}: {}", file_name(&path), file_name(&old), c.problems.join("; "))));
    }
    if c.source.is_none() {
        // Forced past a failed check: the file was never opened for its properties, so do it now
        // and let the item take the new file's own info instead of keeping the old file's, and
        // what that open read as its record. A file FilmCraft can't show is refused as the check
        // refuses it, saying why.
        let (src, record) = s
            .media
            .open_file_recorded(&path, &*s.services, crate::media_pool::Identify::IfReadable)
            .and_then(|(src, record)| Ok((crate::dolby_vision::showable(src)?, record)))
            .map_err(|e| EngineError::Other(format!("{path} can't be opened: {e}")))?;
        c.info = Some(src.info().clone());
        c.source = Some(src);
        c.record = Some(record);
    }
    #[cfg(test)]
    crate::media_pool::run_seam(&CANDIDATE_OPENED);
    let mut plans = vec![Plan { item, cand: c }];
    let mut needs_review = Vec::new();
    if o.relink_others {
        for plan in others(s, item, &old, &path, str_p(p, "folder"), &o) {
            if needs_script_review(s, plan.item, plan.cand.identity()) {
                needs_review.push(json!({"item": plan.item.0, "path": plan.cand.path, "reason": SCRIPT_MARKS_RELINK_REVIEW}));
            } else {
                plans.push(plan);
            }
        }
    }
    let confirmed_item = bool_p(p, "confirmScriptSameFootage").unwrap_or(false).then_some(item);
    let rows = apply(s, plans, o.align_timecode, confirmed_item, "Link Media")?;
    Ok(json!({"relinked": rows, "needsReview": needs_review, "remaining": s.offline.missing.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// `media.autoRelink`: `{from, to}` remaps a folder prefix; `{folder}` searches a folder tree.
pub fn auto_relink(s: &mut Session, p: &Value) -> Result<Value> {
    let o = MatchOptions::from_params(p);
    let missing: Vec<Missing> = scan(&s.project, &s.media, &*s.services).into_iter().filter(|m| m.status == "missing").collect();
    let mut plans = Vec::new();
    let mut failed = Vec::new();
    if let (Some(from), Some(to)) = (str_p(p, "from"), str_p(p, "to")) {
        for m in &missing {
            let Some(np) = apply_remap(&m.path, from, to) else { continue };
            match check_candidate(s, ItemId(m.item), &np, &o) {
                Ok(c) if c.ok => plans.push(Plan { item: ItemId(m.item), cand: c }),
                Ok(c) => failed.push(json!({"item": m.item, "path": np, "problems": c.problems})),
                Err(e) => failed.push(json!({"item": m.item, "path": np, "problems": [e.to_string()]})),
            }
        }
    } else if let Some(folder) = str_p(p, "folder") {
        let index = index_folder(Path::new(folder), 20_000);
        for m in &missing {
            let key = m.file_name.to_ascii_lowercase();
            let mut best: Option<Candidate> = None;
            for cand in index.get(&key).into_iter().flatten() {
                if let Ok(c) = check_candidate(s, ItemId(m.item), &cand.to_string_lossy(), &o)
                    && c.ok
                    && best.as_ref().is_none_or(|b| c.score > b.score)
                {
                    best = Some(c);
                }
            }
            match best {
                Some(c) => plans.push(Plan { item: ItemId(m.item), cand: c }),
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
    index_folder_complete(root, limit).0
}

/// [`index_folder`], and whether every file under `root` is in it: false when the limit stopped the walk or a folder
/// or an entry could not be read.
pub fn index_folder_complete(root: &Path, limit: usize) -> (BTreeMap<String, Vec<PathBuf>>, bool) {
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    let mut n = 0;
    let mut complete = true;
    while let Some(d) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            complete = false;
            continue;
        };
        let mut entries = Vec::new();
        for e in rd {
            match e {
                Ok(e) => entries.push(e),
                Err(_) => complete = false,
            }
        }
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = e.file_type() else {
                complete = false;
                continue;
            };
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
                    return (out, false);
                }
            }
        }
    }
    (out, complete)
}

/// How many files a search that allows any name opens at most, per item.
pub(crate) const ANY_NAME_LIMIT: usize = 2000;

/// The files of `index` that pass every check as the new file of `item` when the name need not match. A renamed or moved
/// file keeps its size, so the media files of the recorded size are opened first and, where one passes, they are the
/// answer; only otherwise are the other media files opened, up to [`ANY_NAME_LIMIT`]. With `same_size_only` the other
/// files are never opened: a caller that only takes a file of the recorded size has no use for them.
fn any_name_candidates(s: &Session, item: ItemId, index: &BTreeMap<String, Vec<PathBuf>>, o: &MatchOptions, same_size_only: bool) -> Result<Vec<Candidate>> {
    let Some(m) = s.project.item(item).and_then(|i| i.as_media()) else { return Ok(Vec::new()) };
    let MediaRef::File { path } = &m.media else { return Ok(Vec::new()) };
    let extension = split_ext(file_name(path)).1;
    let size = m.identity.map(|i| i.size);
    let (same, rest): (Vec<&PathBuf>, Vec<&PathBuf>) = index
        .iter()
        .filter(|(name, _)| !o.extension || split_ext(name).1.eq_ignore_ascii_case(extension))
        .flat_map(|(_, paths)| paths)
        .partition(|f| size.is_some_and(|size| std::fs::metadata(f).is_ok_and(|m| m.len() == size)));
    // Any file of the original's size may be it, whatever it is called. A file of another size is opened only when its
    // name says it is media: an unknown kind is read whole to be identified, and the folder may hold anything.
    let same: Vec<&PathBuf> = same.into_iter().filter(|f| !o.extension || filmcraft_media::is_importable(f)).collect();
    let rest: Vec<&PathBuf> = rest.into_iter().filter(|f| filmcraft_media::is_importable(f)).collect();
    let passing = |files: &[&PathBuf]| -> Vec<Candidate> {
        // a name that is not media's says nothing about what is in the file: a disk image is not read whole to find out
        let max_whole = |f: &Path| if filmcraft_media::is_importable(f) { u64::MAX } else { crate::media_pool::PROBE_WHOLE_FILE_MAX };
        let checked = files.iter().filter_map(|f| check_candidate_within(s, item, &f.to_string_lossy(), o, max_whole(f)).ok());
        // results are listed, not played: the decoder is opened again for the file chosen
        checked.filter(|c| c.ok).map(|c| Candidate { source: None, ..c }).collect()
    };
    let found = passing(&same);
    // no file of another size can pass the fingerprint check
    if !found.is_empty() || same_size_only || (o.clip_id && size.is_some()) {
        return Ok(found);
    }
    if rest.len() > ANY_NAME_LIMIT {
        return Err(bad("media.search", format!("{} files to open without the file name; choose a smaller folder", rest.len())));
    }
    Ok(passing(&rest))
}

/// `media.search {folder, item?, exactName?}`: candidate files for one missing item (or all). In a search for all, an item
/// that could not be searched for has an `error` beside its empty `candidates`.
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
        if o.file_name {
            let named = index.iter().filter(|(name, _)| if exact { **name == fname } else { split_ext(name).0 == stem || name.contains(&stem) });
            for f in named.flat_map(|(_, paths)| paths) {
                if let Ok(mut c) = check_candidate(s, id, &f.to_string_lossy(), &o) {
                    // results are listed, not played: holding every candidate's decoder (and a
                    // decoded still for each alias of one image) kept them all in memory;
                    // relinking reopens the chosen file
                    c.source = None;
                    cands.push(c);
                }
            }
        } else {
            match any_name_candidates(s, id, &index, &o, false) {
                Ok(found) => cands = found,
                // one item with too many files to open does not keep back what was found for the others
                Err(e) if u64_p(p, "item").is_none() => {
                    out.push(json!({"item": id.0, "candidates": [], "error": e.to_string()}));
                    continue;
                }
                Err(e) => return Err(e),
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
            params: r#"{"item":id,"path":str,"force":bool=false,"confirmScriptSameFootage":bool=false,"relinkOthers":bool=true,"folder":str?,"alignTimecode":bool=false,"match":{"fileName":bool,"extension":bool,"clipId":bool,"duration":bool,"mediaStart":bool,"metadata":bool}?}"#,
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
