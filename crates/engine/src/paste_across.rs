//! Paste timeline clips into another project. Copied clips name their source by project item id, which
//! means nothing in a different project, so the clipboard remembers the project it was copied from
//! ([`ClipboardSource`]). Pasting into another project first brings in the items the clips use: media the
//! target already has (the same file) is reused, and everything else (media, subclips with their parent,
//! nested, multicam and merged sequences with what they contain, adjustment layers, graphics and the
//! project LUTs the effects use) is copied in with new ids.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use filmcraft_project::{ItemId, ItemKind, MediaRef, Project, ProjectItem, ProjectLut, TrackItem, TrackKind};
use serde_json::Value;

/// The project the timeline clipboard was copied from.
#[derive(Clone, Debug)]
pub struct ClipboardSource {
    /// The source project's [`crate::Session::project_instance`]: a paste into the same project needs nothing brought in.
    pub instance: Arc<()>,
    /// The source project as it was when copied.
    pub project: Arc<Project>,
    /// The source project's file, which its relative media paths are relative to (None: never saved).
    pub document: Option<String>,
}

/// The most project items one paste brings in (nested sequences contain items, which may be sequences
/// in turn): a bound on hostile or damaged projects, far past any real edit.
const MAX_ITEMS: usize = 100_000;

/// Bring the items the `clips` use from `src` into `dst`, rewriting the clips (and `transitions`' clips need
/// nothing: they name clip ids, which a paste renumbers anyway) to the ids they have in `dst`. `resolve_src`
/// turns a media path stored in `src` into the file it opens; `resolve_dst` does the same for `dst`.
/// Returns the items added to `dst`.
pub fn bring_in(
    dst: &mut Project,
    src: &Project,
    clips: &mut [(TrackKind, usize, TrackItem)],
    resolve_src: &dyn Fn(&str) -> String,
    resolve_dst: &dyn Fn(&str) -> String,
) -> Vec<ItemId> {
    // Every item the clips need, nested sequences' contents included (a seen-set bounds cycles).
    let mut needed: Vec<ItemId> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut todo: Vec<ItemId> = clips.iter().map(|c| c.2.item).collect();
    while let Some(id) = todo.pop() {
        if needed.len() >= MAX_ITEMS || !seen.insert(id) {
            continue;
        }
        let Some(it) = src.item(id) else { continue };
        needed.push(id);
        todo.extend(dependencies(it));
    }
    // Ids copied along inside items (clips, tracks and markers of nested sequences) must not meet the ones
    // `dst` hands out next.
    dst.next_id = dst.next_id.max(src.next_id).min(Project::MAX_NEXT_ID);
    // Media `dst` already has, by the file it opens (or the same generator), is reused.
    let existing: BTreeMap<String, ItemId> = dst.items.values().filter_map(|i| Some((media_identity(&i.as_media()?.media, resolve_dst)?, i.id))).collect();
    let mut map: BTreeMap<ItemId, ItemId> = BTreeMap::new();
    let mut added = Vec::new();
    for id in &needed {
        let Some(it) = src.item(*id) else { continue };
        let reuse = it.as_media().and_then(|m| media_identity(&m.media, resolve_src)).and_then(|k| existing.get(&k).copied());
        let new = reuse.unwrap_or_else(|| {
            // the kind is replaced below, once every new id is known
            let new = dst.add_item(&it.name, it.label, it.kind.clone(), None);
            added.push((*id, new));
            new
        });
        map.insert(*id, new);
    }
    let luts = lut_map(dst, src, clips, &needed);
    for (old, new) in &added {
        let Some(it) = src.item(*old) else { continue };
        let mut copy = ProjectItem { id: *new, created: new.0, ..it.clone() };
        remap_kind(&mut copy.kind, &map, resolve_src);
        if let ItemKind::Sequence(q) = &mut copy.kind {
            rewrite_luts(Arc::make_mut(q), &luts);
        }
        dst.items.insert(*new, copy);
        if let Some(t) = src.transcripts.get(old) {
            dst.transcripts.insert(*new, t.clone());
        }
        if let Some(g) = src.source_graphics.get(old) {
            dst.source_graphics.insert(*new, g.clone());
        }
        if let Some(n) = src.narrations.get(old) {
            dst.narrations.insert(*new, n.clone());
        }
    }
    for (_, _, c) in clips.iter_mut() {
        if let Some(new) = map.get(&c.item) {
            c.item = *new;
        }
        rewrite_luts(c, &luts);
    }
    added.into_iter().map(|(_, new)| new).collect()
}

/// The items `it` uses: a subclip's parent, and what a sequence's clips, cameras and merged clips are made of.
fn dependencies(it: &ProjectItem) -> Vec<ItemId> {
    match &it.kind {
        ItemKind::Subclip { parent, .. } => vec![*parent],
        ItemKind::Sequence(q) => {
            let mut v: Vec<ItemId> = q.all_tracks().chain(&q.submix_tracks).flat_map(|t| t.items.iter().map(|i| i.item)).collect();
            if let Some(m) = &q.multicam {
                v.extend(m.cameras.iter().filter_map(|c| c.source));
            }
            if let Some(m) = &q.merged {
                v.extend(m.video.iter().chain(&m.audio).copied());
            }
            v
        }
        ItemKind::Media(_) | ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } | ItemKind::Script(_) => Vec::new(),
    }
}

/// What makes two media items the same media: the file they open, or the generator.
fn media_identity(media: &MediaRef, resolve: &dyn Fn(&str) -> String) -> Option<String> {
    match media {
        MediaRef::File { path } => Some(format!("file:{}", resolve(path))),
        MediaRef::Generator(g) => serde_json::to_string(g).ok().map(|g| format!("gen:{g}")),
    }
}

/// Point a copied item at the ids its dependencies have in the target, and store its files as the paths
/// they open (a path relative to the source project's file would mean another file next to the target's).
fn remap_kind(kind: &mut ItemKind, map: &BTreeMap<ItemId, ItemId>, resolve_src: &dyn Fn(&str) -> String) {
    let m = |id: &mut ItemId| {
        if let Some(n) = map.get(id) {
            *id = *n;
        }
    };
    match kind {
        ItemKind::Media(media) => {
            for r in std::iter::once(&mut media.media).chain(media.proxy.as_mut()) {
                if let MediaRef::File { path } = r {
                    *path = resolve_src(path);
                }
            }
        }
        ItemKind::Subclip { parent, .. } => m(parent),
        ItemKind::Sequence(q) => {
            let q = Arc::make_mut(q);
            for t in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()).chain(q.submix_tracks.iter_mut()) {
                t.items.iter_mut().for_each(|i| m(&mut i.item));
            }
            if let Some(mc) = &mut q.multicam {
                mc.cameras.iter_mut().filter_map(|c| c.source.as_mut()).for_each(m);
            }
            if let Some(mg) = &mut q.merged {
                mg.video.iter_mut().chain(mg.audio.iter_mut()).for_each(m);
            }
        }
        ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } | ItemKind::Script(_) => {}
    }
}

/// The project LUTs (`lib:<id>` references) the clips and the copied items use, by their id in `src` → their
/// id in `dst`: a LUT `dst` already has (the same text) is reused, any other is added under a new id.
fn lut_map(dst: &mut Project, src: &Project, clips: &[(TrackKind, usize, TrackItem)], needed: &[ItemId]) -> BTreeMap<String, String> {
    let mut used = BTreeSet::new();
    for (_, _, c) in clips {
        lut_refs(&serde_json::to_value(c).unwrap_or_default(), &mut used);
    }
    for it in needed.iter().filter_map(|i| src.item(*i)) {
        if let ItemKind::Sequence(q) = &it.kind {
            lut_refs(&serde_json::to_value(&**q).unwrap_or_default(), &mut used);
        }
    }
    let mut out = BTreeMap::new();
    for lut in src.luts.iter().filter(|l| used.contains(&l.id)) {
        let id = match dst.luts.iter().find(|l| l.text == lut.text) {
            Some(same) => same.id.clone(),
            None => {
                let id = format!("lut{}", dst.alloc_id());
                dst.luts.push(ProjectLut { id: id.clone(), ..lut.clone() });
                id
            }
        };
        if id != lut.id {
            out.insert(lut.id.clone(), id);
        }
    }
    out
}

/// Collect the LUT ids of every `lib:<id>` string in `v`.
fn lut_refs(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => {
            if let Some(id) = s.strip_prefix("lib:") {
                out.insert(id.to_string());
            }
        }
        Value::Array(a) => a.iter().for_each(|v| lut_refs(v, out)),
        Value::Object(o) => o.values().for_each(|v| lut_refs(v, out)),
        _ => {}
    }
}

/// Rewrite the `lib:<id>` references in `x` by `luts` (old id → new id). Left as it was if it does not
/// round-trip through JSON (it always does; a failure must not lose the clip).
fn rewrite_luts<T: serde::Serialize + serde::de::DeserializeOwned>(x: &mut T, luts: &BTreeMap<String, String>) {
    if luts.is_empty() {
        return;
    }
    fn walk(v: &mut Value, luts: &BTreeMap<String, String>) {
        match v {
            Value::String(s) => {
                if let Some(new) = s.strip_prefix("lib:").and_then(|id| luts.get(id)) {
                    *s = format!("lib:{new}");
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| walk(v, luts)),
            Value::Object(o) => o.values_mut().for_each(|v| walk(v, luts)),
            _ => {}
        }
    }
    let Ok(mut v) = serde_json::to_value(&*x) else { return };
    walk(&mut v, luts);
    if let Ok(new) = serde_json::from_value(v) {
        *x = new;
    }
}
