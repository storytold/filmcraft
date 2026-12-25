//! What is saved must open again.
//!
//! Opening refuses a project that is out of bounds, and JSON has no infinity: a number that is not
//! finite is written as `null`, which is no number either. A save checked neither. It reported
//! success and put a file nobody can open in the place of the last good one. [`encode_checked`]
//! reads what it wrote the way opening does, before it replaces anything.

use std::fmt;

use filmcraft_project::{EffectInstance, ItemKind, Project, ProjectItem, ProjectView, TrackItem};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{MAX_PROJECT_BYTES, check_item, decode, encode_with_view, next_id};

/// A project that opening would refuse.
#[derive(Debug)]
pub struct Unopenable {
    /// What in it, and where.
    pub why: String,
    /// The file it would have made, for a copy beside the good ones: what else is in it can be
    /// recovered from it by hand.
    pub bytes: Vec<u8>,
}

impl fmt::Display for Unopenable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "it could not be opened again: {}", self.why)
    }
}

impl std::error::Error for Unopenable {}

/// [`encode_with_view`], refusing what [`decode`] would refuse.
///
/// Reading a project back takes longer than writing it, and Save waits for this. A large project
/// is read back in pieces on other threads while this one encodes it. Pieces that all read back
/// make a file that does; where one doesn't, the whole file is read, and only that refuses.
pub fn encode_checked(project: &Project, view: Option<&ProjectView>, pretty: bool) -> Result<Vec<u8>, Unopenable> {
    encode_with_helpers(project, view, pretty, helpers())
}

/// How many threads can help this one.
fn helpers() -> usize {
    if cfg!(target_arch = "wasm32") { 0 } else { std::thread::available_parallelism().map_or(0, |n| n.get() - 1).min(4) }
}

/// The value of `item`, a record of a project folder, refused as [`encode_checked`] refuses a file.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn item_to_value(item: &ProjectItem) -> Result<serde_json::Value, String> {
    let mut pieces = Vec::new();
    add_pieces(item, &mut pieces);
    let (value, read) = while_reading(&pieces, helpers(), || serde_json::to_value(item));
    if !read || check_item(item).is_err() {
        item_culprit(item)?;
    }
    value.map_err(|e| e.to_string())
}

/// Fewer pieces than this are read back faster than threads are started.
const WORTH_THREADS: usize = 500;

fn encode_with_helpers(project: &Project, view: Option<&ProjectView>, pretty: bool, helpers: usize) -> Result<Vec<u8>, Unopenable> {
    let mut pieces = vec![Piece::Envelope(project)];
    project.items.values().for_each(|item| add_pieces(item, &mut pieces));
    let (bytes, read) = while_reading(&pieces, helpers, || encode_with_view(project, view, pretty));
    let bounded = || project.items.values().all(|item| check_item(item).is_ok()) && next_id(project).is_ok();
    if read && bounded() && bytes.len() as u64 <= MAX_PROJECT_BYTES {
        return Ok(bytes);
    }
    match decode(&bytes) {
        Ok(_) => Ok(bytes),
        Err(e) => Err(Unopenable { why: culprit(project).unwrap_or_else(|| e.to_string()), bytes }),
    }
}

/// What `encode` returns, and whether other threads found meanwhile that every one of `pieces`
/// reads back. Without them, or for a few pieces, nobody looks.
fn while_reading<T>(pieces: &[Piece<'_>], helpers: usize, encode: impl FnOnce() -> T) -> (T, bool) {
    if helpers < 2 || pieces.len() < WORTH_THREADS {
        return (encode(), false);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        // the system can refuse a thread: the others read its part, if there is any
        let start = |_| std::thread::Builder::new().spawn_scoped(s, || read_pieces(pieces, &next)).ok();
        let helpers: Vec<_> = (0..helpers).filter_map(start).collect();
        let encoded = encode();
        let mut read = !helpers.is_empty();
        for helper in helpers {
            read &= helper.join().unwrap_or(false);
        }
        (encoded, read)
    })
}

/// A part of a project that is read by itself in [`encode_checked`]. Together they are all of it.
enum Piece<'a> {
    /// Everything but the items.
    Envelope(&'a Project),
    Item(&'a ProjectItem),
    /// A sequence without its clips.
    Sequence(&'a ProjectItem),
    Clip(&'a TrackItem),
}

fn add_pieces<'a>(item: &'a ProjectItem, out: &mut Vec<Piece<'a>>) {
    let ItemKind::Sequence(q) = &item.kind else { return out.push(Piece::Item(item)) };
    out.push(Piece::Sequence(item));
    out.extend(q.all_tracks().flat_map(|t| &t.items).map(Piece::Clip));
}

fn read_pieces(pieces: &[Piece<'_>], next: &std::sync::atomic::AtomicUsize) -> bool {
    const TAKE: usize = 32;
    loop {
        let from = next.fetch_add(TAKE, std::sync::atomic::Ordering::Relaxed);
        let Some(taken) = pieces.get(from..pieces.len().min(from.saturating_add(TAKE))).filter(|p| !p.is_empty()) else { return true };
        if !taken.iter().all(piece_reads) {
            return false;
        }
    }
}

fn piece_reads(piece: &Piece<'_>) -> bool {
    match piece {
        Piece::Envelope(project) => {
            let mut project = (*project).clone();
            project.items.clear();
            decode(&encode_with_view(&project, None, false)).is_ok()
        }
        Piece::Item(item) => reads(*item),
        Piece::Sequence(item) => {
            let mut item = (*item).clone();
            if let Some(q) = item.as_sequence_mut() {
                q.all_tracks_mut().for_each(|t| t.items.clear());
            }
            reads(&item)
        }
        Piece::Clip(clip) => reads(*clip),
    }
}

/// Whether `part` of a project is read back from what is written for it.
fn reads<T: Serialize + DeserializeOwned>(part: &T) -> bool {
    serde_json::to_vec(part).is_ok_and(|json| serde_json::from_slice::<T>(&json).is_ok())
}

/// The first thing in `project` that keeps it from opening, for the person to find it by.
fn culprit(project: &Project) -> Option<String> {
    let settings = || (!reads(&project.settings)).then(|| format!("the project's settings hold {UNREADABLE}"));
    project.items.values().find_map(|item| item_culprit(item).err()).or_else(settings)
}

/// Refuse an item that would not be read back, saying what in it.
pub(crate) fn item_culprit(item: &ProjectItem) -> Result<(), String> {
    let name = &item.name;
    if let ItemKind::Sequence(q) = &item.kind {
        for track in q.all_tracks() {
            if let Some(clip) = track.items.iter().find(|c| !filmcraft_project::bounded_time_range(c.start, c.duration)) {
                return Err(format!("sequence `{name}`, {}, clip `{}` is outside supported time bounds", track.name, clip.name));
            }
        }
    }
    check_item(item).map_err(|e| match e {
        crate::FormatError::Corrupt(why) => why,
        e => e.to_string(),
    })?;
    if reads(item) {
        return Ok(());
    }
    let ItemKind::Sequence(q) = &item.kind else { return Err(format!("`{name}` holds {UNREADABLE}")) };
    for track in q.all_tracks().chain(&q.submix_tracks) {
        if let Some(clip) = track.items.iter().find(|clip| !reads(*clip)) {
            let inside = effect_culprit(&clip.effects).map(|e| format!(": {e}")).unwrap_or_default();
            return Err(format!("sequence `{name}`, {}, clip `{}`{inside} holds {UNREADABLE}", track.name, clip.name));
        }
        if !reads(track) {
            let inside = effect_culprit(&track.effects).map(|e| format!(": {e}")).unwrap_or_default();
            return Err(format!("sequence `{name}`, track {}{inside} holds {UNREADABLE}", track.name));
        }
    }
    let inside = effect_culprit(&q.master_effects).map(|e| format!(", Mix: {e}")).unwrap_or_default();
    Err(format!("sequence `{name}`{inside} holds {UNREADABLE}"))
}

const UNREADABLE: &str = "a value that a project file can't hold";

fn effect_culprit(effects: &[EffectInstance]) -> Option<String> {
    let effect = effects.iter().find(|e| !reads(*e))?;
    let def = effect.def();
    let name = def.map_or(effect.effect.as_str(), |d| d.name);
    if let Some(mask) = effect.masks.iter().find(|m| !reads(*m)) {
        return Some(format!("{name}, {}", mask.name));
    }
    let Some(param) = effect.params.iter().find(|(_, p)| !reads(*p)).map(|(id, _)| id) else { return Some(name.to_owned()) };
    Some(format!("{name}, {}", def.and_then(|d| d.param(param)).map_or(param.as_str(), |p| p.label)))
}

#[cfg(test)]
#[path = "reopen_tests.rs"]
mod tests;
