//! Replace From Folder (`media.replaceFromFolder`): every chosen clip takes the newest re-render
//! of its file found in a folder, as one undo step.
//!
//! - **Pairing by name.** A re-render either keeps its file's name (written to another folder) or
//!   carries a higher version ending: a separator, `r` or `v`, and a number (`G08_r2.mov` →
//!   `G08_r3.mov`). The highest version wins. A bare number is no version (`IMG_0013` is another
//!   shot than `IMG_0012`), and `r` and `v` endings count separately.
//! - **Refusals.** A pair is refused, with its reasons, when the name fits two files, when the new
//!   file is another kind of file, differs in frame size, frame rate or audio channels or has no
//!   sound where the old file has, or when it is shorter than the part of the old file the
//!   sequences show. A refused pair replaces nothing.
//! - **Not a re-render.** A file under the same name that another clip of the project reads is
//!   another shot, and is not offered.
//! - **Listed pairs.** `dryRun` lists the pairs and changes nothing; `pairs` replaces exactly the
//!   listed ones, under the same checks.
//! - **Large folders.** At most [`MAX_FILES`] files of the folder are read. `truncated` says that
//!   it holds more: a newer version may be among the files that were not read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use filmcraft_media::MediaKind;
use filmcraft_project::{ItemId, ItemKind, MediaRef, Project};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::{Candidate, MatchOptions, Plan, SCRIPT_MARKS_RELINK_REVIEW, apply, check_candidate, file_name, index_folder, needs_script_review, split_ext};
use crate::commands::{bad, bool_p, str_p, target_items_p};
use crate::{Result, Session};

const ID: &str = "media.replaceFromFolder";

/// The most files of the folder that are read.
pub(crate) const MAX_FILES: usize = 20_000;

/// A file stem as its name and its version ending, when it has one: a separator (`_`, `-`, `.` or
/// a space), `r` or `v`, and a number. The rule is the one an export with Version Number writes
/// by ([`crate::export_version::split`]), so a versioned export is always read back as a version.
fn version_of(stem: &str) -> (&str, Option<(char, u32)>) {
    let (base, ending) = crate::export_version::split(stem);
    (base, ending.map(|ending| (ending.letter.to_ascii_lowercase(), ending.number)))
}

/// The files of `index` (lower-case file name → paths) that are the newest re-render of the file
/// at `current`: none when the folder has nothing newer, several when it cannot tell which.
///
/// `in_use` holds the files the project's clips read, originals and attached proxies. One of them
/// under the same name is another shot (camera cards reuse names) or the clip's own proxy, not a
/// re-render: only a version ending tells that. `own` is the real path of `current`, when it has one.
fn newest(current: &str, own: Option<&PathBuf>, index: &BTreeMap<String, Vec<PathBuf>>, in_use: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let name = file_name(current).to_ascii_lowercase();
    let (stem, extension) = split_ext(&name);
    let (base, version) = version_of(stem);
    let mut best: Option<(u64, Vec<PathBuf>)> = None;
    // every version of the name starts with its base: those names lie together in the index
    let from_base = (std::ops::Bound::Included(base), std::ops::Bound::Unbounded);
    for (candidate, paths) in index.range::<str, _>(from_base).take_while(|(candidate, _)| candidate.starts_with(base)) {
        let (candidate_stem, candidate_extension) = split_ext(candidate);
        let (candidate_base, candidate_version) = version_of(candidate_stem);
        if candidate_extension != extension || candidate_base != base {
            continue;
        }
        // the same name ranks under every higher version of it
        let rank = match (version, candidate_version) {
            _ if candidate_stem == stem => 0,
            (None, Some((_, number))) => u64::from(number) + 1,
            (Some((letter, old)), Some((candidate_letter, number))) if letter == candidate_letter && number > old => u64::from(number) + 1,
            _ => continue,
        };
        let others: Vec<PathBuf> = paths
            .iter()
            .filter(|path| {
                let real = std::fs::canonicalize(path).ok();
                let is_own = own.map_or(path.as_path() == Path::new(current), |own| real.as_ref() == Some(own));
                !is_own && !(rank == 0 && real.as_ref().is_some_and(|real| in_use.contains(real)))
            })
            .cloned()
            .collect();
        if others.is_empty() {
            continue;
        }
        match &mut best {
            Some((top, found)) if *top == rank => found.extend(others),
            Some((top, _)) if *top > rank => {}
            _ => best = Some((rank, others)),
        }
    }
    best.map(|(_, found)| found).unwrap_or_default()
}

/// The end of the part of media `item` that the project's sequences show, in media time: what
/// their clips show themselves, and what a transition shows past a clip's edge.
fn used_end(project: &Project, item: ItemId) -> Option<Tick> {
    let mut end: Option<Tick> = None;
    for sequence in project.items.values().filter_map(|i| match &i.kind {
        ItemKind::Sequence(sequence) => Some(sequence),
        _ => None,
    }) {
        for track in sequence.all_tracks() {
            for clip in &track.items {
                if project.resolve_media(clip.item).is_none_or(|(root, _, _)| root != item) {
                    continue;
                }
                // in a transition the outgoing clip is drawn on after its end and the incoming one before its start
                // (which, reversed, is later in the media)
                let past_edges = track
                    .transitions
                    .iter()
                    .flat_map(|x| [(x.from == Some(clip.id)).then(|| x.end() - Tick(1)), (x.to == Some(clip.id)).then_some(x.start)])
                    .flatten();
                for at in [clip.start, clip.end() - Tick(1)].into_iter().chain(past_edges) {
                    let last = clip.source_time_at(at) + Tick(1);
                    end = Some(end.map_or(last, |e| e.max(last)));
                }
            }
        }
    }
    end
}

/// `path` checked as the re-render of media `item`: the same kind of file and the same picture and
/// sound format, and long enough for what the sequences show of it.
fn checked(s: &Session, item: ItemId, path: &str) -> Result<Candidate> {
    let options = MatchOptions {
        file_name: false,
        extension: true,
        clip_id: false,
        duration: false,
        media_start: false,
        metadata: true,
        align_timecode: false,
        relink_others: false,
    };
    let mut candidate = check_candidate(s, item, path, &options)?;
    let old_kind = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.info.kind);
    let old_duration = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.info.duration).filter(|d| *d > Tick::ZERO);
    if let Some(info) = &candidate.info {
        if old_kind.is_some_and(|kind| kind != info.kind) {
            candidate.problems.push("another kind of file".into());
        }
        // the clips' audio clips would play nothing
        let had_sound = s.project.item(item).and_then(|i| i.as_media()).is_some_and(|m| m.info.has_audio());
        if had_sound && !info.has_audio() {
            candidate.problems.push("has no sound, the file in use has".into());
        }
        // a still has no length of its own
        if info.kind != MediaKind::Still
            && let Some(used) = used_end(&s.project, item)
            // never more than the file in use gave: a clip's length is rounded to its sequence's frames
            .map(|used| old_duration.map_or(used, |old| used.min(old)))
            // half a frame of slack for a length the file's container rounds; a whole missing frame is refused
            && info.duration + Tick(info.frame_rate().frame_duration().0 / 2) < used
        {
            candidate.problems.push(format!("shorter than the part in use ({:.2}s, the clips show {:.2}s)", info.duration.seconds(), used.seconds()));
        }
    }
    candidate.ok = candidate.problems.is_empty();
    Ok(candidate)
}

fn file_path(s: &Session, item: ItemId) -> Option<String> {
    match s.project.item(item).and_then(|i| i.as_media()).map(|m| &m.media) {
        Some(MediaRef::File { path }) => Some(path.clone()),
        _ => None,
    }
}

/// The file of the proxy attached to media `item`.
fn proxy_path(s: &Session, item: ItemId) -> Option<String> {
    match s.project.item(item).and_then(|i| i.as_media()).and_then(|m| m.proxy.as_ref()) {
        Some(MediaRef::File { path }) => Some(path.clone()),
        _ => None,
    }
}

/// `media.replaceFromFolder {items? | item?, folder, dryRun?}` or `{pairs: [{item, path}]}`. Without `items` or `item`:
/// the selected clips, or every clip of the project when none is selected. A target that cannot be read is refused.
pub fn replace_from_folder(s: &mut Session, p: &Value) -> Result<Value> {
    let dry = bool_p(p, "dryRun").unwrap_or(false);
    let mut unmatched = Vec::new();
    // the folder holds more files than were read
    let mut truncated = false;
    // each item with its current file and the files found for it
    let mut wanted: Vec<(ItemId, String, Vec<PathBuf>)> = Vec::new();
    if let Some(pairs) = p.get("pairs") {
        // never the folder instead: it would replace every clip
        let pairs = pairs.as_array().ok_or_else(|| bad(ID, "`pairs` must be an array"))?;
        let mut seen = BTreeSet::new();
        for pair in pairs {
            let (Some(item), Some(path)) = (pair.get("item").and_then(Value::as_u64).map(ItemId), pair.get("path").and_then(Value::as_str)) else {
                return Err(bad(ID, "each of `pairs` needs `item` and `path`"));
            };
            let from = file_path(s, item).ok_or_else(|| bad(ID, format!("item {} is not file media", item.0)))?;
            if !seen.insert(item) {
                return Err(bad(ID, format!("item {} is listed twice", item.0)));
            }
            wanted.push((item, from, vec![PathBuf::from(path)]));
        }
    } else {
        let folder = str_p(p, "folder").ok_or_else(|| bad(ID, "need `folder`, or `pairs`"))?;
        if !Path::new(folder).is_dir() {
            return Err(bad(ID, format!("{folder} is not a folder")));
        }
        let files_of = |items: &mut dyn Iterator<Item = ItemId>| -> Vec<(ItemId, String)> {
            let items: BTreeSet<ItemId> = items.collect();
            items.iter().filter_map(|item| file_path(s, *item).map(|path| (*item, path))).collect()
        };
        let files = match target_items_p(p, ID)? {
            Some(list) => files_of(&mut list.into_iter()),
            None => {
                // the selected clips, or every clip of the project when none is selected
                let selected = files_of(&mut s.state.project_selection.iter().copied());
                if selected.is_empty() { files_of(&mut s.project.items.keys().copied()) } else { selected }
            }
        };
        if files.is_empty() {
            return Err(bad(ID, "no file-based media items to replace"));
        }
        // one file more than is used, to know that there are more
        let index = index_folder(Path::new(folder), MAX_FILES + 1);
        truncated = index.values().map(Vec::len).sum::<usize>() > MAX_FILES;
        // the real path of each item's file, and with the proxies every file the project reads
        let real: BTreeMap<ItemId, PathBuf> =
            s.project.items.keys().filter_map(|item| Some((*item, std::fs::canonicalize(file_path(s, *item)?).ok()?))).collect();
        let proxies = s.project.items.keys().filter_map(|item| proxy_path(s, *item)).filter_map(|path| std::fs::canonicalize(path).ok());
        let in_use: BTreeSet<PathBuf> = real.values().cloned().chain(proxies).collect();
        for (item, from) in files {
            let found = newest(&from, real.get(&item), &index, &in_use);
            if found.is_empty() {
                unmatched.push(item.0);
            } else {
                wanted.push((item, from, found));
            }
        }
    }
    let mut rows = Vec::new();
    let mut plans = Vec::new();
    for (item, from, found) in wanted {
        let to = found[0].to_string_lossy().into_owned();
        let mut problems = Vec::new();
        if found.len() > 1 {
            let places: Vec<String> = found.iter().map(|path| path.to_string_lossy().into_owned()).collect();
            problems.push(format!("{} files have this name: {}", found.len(), places.join(", ")));
        } else {
            let mut candidate = checked(s, item, &to)?;
            if candidate.ok && needs_script_review(s, item, candidate.identity()) {
                candidate.problems.push(SCRIPT_MARKS_RELINK_REVIEW.to_string());
            }
            problems = std::mem::take(&mut candidate.problems);
            if problems.is_empty() && !dry {
                plans.push(Plan { item, cand: candidate });
            }
        }
        rows.push(json!({
            "item": item.0,
            "name": file_name(&from),
            "from": from,
            "to": to,
            "toName": file_name(&to),
            "ok": problems.is_empty(),
            "problems": problems,
        }));
    }
    // `apply` takes the replaced items off the list of missing media itself
    let replaced = if plans.is_empty() { Vec::new() } else { apply(s, plans, false, None, "Replace From Folder", true)? };
    Ok(json!({"pairs": rows, "unmatched": unmatched, "replaced": replaced, "truncated": truncated}))
}
