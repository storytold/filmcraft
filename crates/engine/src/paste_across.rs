//! Paste timeline clips into another project. Copied clips name their source by project item id, which
//! means nothing in a different project, so the clipboard remembers the project it was copied from
//! ([`ClipboardSource`]). Pasting into another project first brings in the items the clips use: media the
//! target already has (matching file or generator with the same proxy, interpretation, playback metadata,
//! and transcript/narration/source graphic) is reused, and everything else (media, subclips with their
//! parent, nested, multicam and merged sequences with what they contain, adjustment layers, graphics and
//! the project LUTs the effects use) is copied in with fresh ids.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use filmcraft_project::{EffectInstance, ItemId, ItemKind, MediaClip, MediaRef, ParamValue, Project, ProjectItem, ProjectLut, Sequence, TrackItem, TrackKind};

use crate::{EngineError, Result};

/// The project the timeline clipboard was copied from.
#[derive(Clone, Debug)]
pub struct ClipboardSource {
    /// The source project's [`crate::Session::project_instance`]: a paste into the same project needs nothing brought in.
    pub instance: Arc<()>,
    /// The source project as it was when copied.
    pub project: Arc<Project>,
    /// Snapshot of the source [`crate::MediaPool`]'s stored-path guards (`path -> document`) at copy time.
    /// Paths absent from this map were explicitly allowed (e.g. imported by the user) and follow as given.
    pub stored_paths: HashMap<String, Option<PathBuf>>,
}

impl ClipboardSource {
    /// Resolve `path` as the source project's [`crate::MediaPool`] did when copied.
    /// Returns `Ok(resolved)` if allowed, or `Err((document, reason))` if refused.
    pub fn follow(&self, path: &str) -> std::result::Result<String, (Option<PathBuf>, crate::doc_path::NotFollowed)> {
        if cfg!(target_arch = "wasm32") {
            return Ok(path.to_string());
        }
        match self.stored_paths.get(path) {
            Some(document) => crate::doc_path::resolve(path, document.as_deref()).map_err(|e| (document.clone(), e)),
            None => Ok(path.to_string()),
        }
    }
}

/// Items already brought into a destination project from the current clipboard, so repeated pastes
/// without an intervening history change reuse non-media items (nested sequences, subclips, adjustment
/// layers, graphics) without mutating the original clipboard.
#[derive(Clone, Debug)]
pub(crate) struct BroughtClipboard {
    pub dst_instance: Arc<()>,
    pub items: BTreeMap<ItemId, ItemId>,
}

/// Outcome of [`bring_in`]: newly added items `(src_id, dst_id)` and the full `src_id -> dst_id` map.
#[derive(Debug)]
pub struct BringInResult {
    pub added: Vec<(ItemId, ItemId)>,
    pub map: BTreeMap<ItemId, ItemId>,
}

/// The most project items one paste brings in (nested sequences contain items, which may be sequences
/// in turn): a bound on hostile or damaged projects, far past any real edit.
pub const MAX_ITEMS: usize = 100_000;

/// Bring the items the `clips` use from `src` into `dst`, rewriting `clips` to the ids they have in
/// `dst`. `resolve_src` returns `Some(path)` when the source pool allows opening `path`, or `None`
/// when refused; `resolve_dst` does the same for `dst`. `reuse` carries previously brought-in
/// `src -> dst` mappings that are still valid for this destination project.
pub fn bring_in(
    dst: &mut Project,
    src: &Project,
    clips: &mut [(TrackKind, usize, TrackItem)],
    resolve_src: &dyn Fn(&str) -> Option<String>,
    resolve_dst: &dyn Fn(&str) -> Option<String>,
    reuse: Option<&BTreeMap<ItemId, ItemId>>,
) -> Result<BringInResult> {
    // Every item the clips need, nested sequences' contents included (a seen-set bounds cycles).
    let mut needed: Vec<ItemId> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut todo: Vec<ItemId> = clips.iter().map(|c| c.2.item).collect();
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(it) = src.item(id) else { continue };
        if needed.len() >= MAX_ITEMS {
            return Err(EngineError::Other(format!("paste references more than {MAX_ITEMS} project items")));
        }
        needed.push(id);
        todo.extend(dependencies(it));
    }
    // Media `dst` already has with matching source, proxy, metadata, interpretation, and sidecars is reused.
    let mut existing: BTreeMap<String, ItemId> = BTreeMap::new();
    for i in dst.items.values() {
        if let Some(m) = i.as_media()
            && let Some(key) = media_identity(dst, i.id, m, resolve_dst)
        {
            existing.entry(key).or_insert(i.id);
        }
    }
    let mut map: BTreeMap<ItemId, ItemId> = BTreeMap::new();
    let mut added: Vec<(ItemId, ItemId)> = Vec::new();
    for id in &needed {
        let Some(it) = src.item(*id) else { continue };
        let reused = reuse
            .and_then(|r| r.get(id).copied())
            .filter(|prev| dst.item(*prev).is_some_and(|d| reuse_matches(src, *id, it, dst, *prev, d, resolve_src, resolve_dst)))
            .or_else(|| it.as_media().and_then(|m| media_identity(src, *id, m, resolve_src)).and_then(|k| existing.get(&k).copied()));
        let new = match reused {
            Some(prev) => prev,
            None => {
                if dst.next_id >= Project::MAX_NEXT_ID {
                    return Err(EngineError::Other("project ID space exhausted".into()));
                }
                // the kind is replaced below, once every new id is known
                let new = dst.add_item(&it.name, it.label, it.kind.clone(), None);
                added.push((*id, new));
                new
            }
        };
        map.insert(*id, new);
    }
    let mut used_luts = BTreeSet::new();
    for (_, _, c) in clips.iter() {
        collect_effect_luts(&c.effects, &mut used_luts);
    }
    for (old, _) in &added {
        if let Some(it) = src.item(*old)
            && let ItemKind::Sequence(q) = &it.kind
        {
            collect_sequence_luts(q, &mut used_luts);
        }
        if let Some(g) = src.source_graphics.get(old) {
            collect_effect_luts(&g.layers, &mut used_luts);
        }
    }
    let luts = lut_map(dst, src, &used_luts)?;
    for (old, new) in &added {
        let Some(it) = src.item(*old) else { continue };
        let mut copy = ProjectItem { id: *new, created: new.0, ..it.clone() };
        let mut overflow = false;
        copy.kind.reassign_ids(&mut || {
            if dst.next_id >= Project::MAX_NEXT_ID {
                overflow = true;
                Project::MAX_NEXT_ID
            } else {
                dst.alloc_id()
            }
        });
        if overflow {
            return Err(EngineError::Other("project ID space exhausted".into()));
        }
        remap_kind(&mut copy.kind, &map, resolve_src);
        if let ItemKind::Sequence(q) = &mut copy.kind {
            rewrite_sequence_luts(Arc::make_mut(q), &luts);
        }
        dst.items.insert(*new, copy);
        if let Some(t) = src.transcripts.get(old) {
            dst.transcripts.insert(*new, t.clone());
        }
        if let Some(mut g) = src.source_graphics.get(old).cloned() {
            rewrite_effect_luts(&mut g.layers, &luts);
            dst.source_graphics.insert(*new, g);
        }
        if let Some(n) = src.narrations.get(old) {
            dst.narrations.insert(*new, n.clone());
        }
    }
    for (_, _, c) in clips.iter_mut() {
        if let Some(new) = map.get(&c.item) {
            c.item = *new;
        }
        rewrite_effect_luts(&mut c.effects, &luts);
    }
    Ok(BringInResult { added, map })
}

/// Bring any project LUTs (`lib:<id>`) referenced by `effects` from `src` into `dst`, reusing
/// identical LUTs in `dst` and rewriting LUT-reference parameters in `effects`.
pub fn bring_in_luts(dst: &mut Project, src: &Project, effects: &mut [EffectInstance]) -> Result<()> {
    let mut used = BTreeSet::new();
    collect_effect_luts(effects, &mut used);
    if used.is_empty() {
        return Ok(());
    }
    let luts = lut_map(dst, src, &used)?;
    rewrite_effect_luts(effects, &luts);
    Ok(())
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

/// Resolve a [`MediaRef`] for cross-project comparison: a file reference is resolved to the file
/// it opens (or `None` when the project refuses to follow it); a generator stays as-is.
fn resolved_media_ref(r: &MediaRef, resolve: &dyn Fn(&str) -> Option<String>) -> Option<MediaRef> {
    match r {
        MediaRef::File { path } => Some(MediaRef::File { path: resolve(path)? }),
        MediaRef::Generator(g) => Some(MediaRef::Generator(g.clone())),
    }
}

/// Serialized comparison key for a media item given already-resolved (or raw) media and proxy refs.
fn media_metadata_key(project: &Project, id: ItemId, media: &MediaClip, media_ref: &MediaRef, proxy_ref: Option<&MediaRef>) -> Option<String> {
    serde_json::to_string(&(
        media_ref,
        proxy_ref,
        &media.proxy_made_from,
        media.proxy_is_stale(),
        media.info.kind,
        media.info.duration,
        &media.info.video,
        &media.info.audio_streams,
        media.info.start_timecode,
        media.info.drop_frame_timecode,
        &media.interpret,
        media.offline,
        &media.identity,
        project.transcripts.get(&id).map(Arc::as_ref),
        project.narrations.get(&id),
        project.source_graphics.get(&id),
    ))
    .ok()
}

/// What makes two media items interchangeable across projects: the resolved media and proxy
/// references (refused file paths never match), playback-defining metadata (stream info,
/// interpretation, offline flag, proxy origin/staleness, file identity), and item sidecars
/// (transcript, narration, source graphic).
fn media_identity(project: &Project, id: ItemId, media: &MediaClip, resolve: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let resolved_media = resolved_media_ref(&media.media, resolve)?;
    let resolved_proxy = match &media.proxy {
        Some(p) => Some(resolved_media_ref(p, resolve)?),
        None => None,
    };
    media_metadata_key(project, id, media, &resolved_media, resolved_proxy.as_ref())
}

/// Whether a previously brought-in destination item is still a valid reuse target for `src_item`.
#[allow(clippy::too_many_arguments)]
fn reuse_matches(
    src: &Project,
    src_id: ItemId,
    src_item: &ProjectItem,
    dst: &Project,
    dst_id: ItemId,
    dst_item: &ProjectItem,
    resolve_src: &dyn Fn(&str) -> Option<String>,
    resolve_dst: &dyn Fn(&str) -> Option<String>,
) -> bool {
    if std::mem::discriminant(&dst_item.kind) != std::mem::discriminant(&src_item.kind) {
        return false;
    }
    let (Some(src_m), Some(dst_m)) = (src_item.as_media(), dst_item.as_media()) else {
        return true;
    };
    match (media_identity(src, src_id, src_m, resolve_src), media_identity(dst, dst_id, dst_m, resolve_dst)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => {
            // Both refused to resolve at least one path (e.g. an unsaved relative path brought in with its guard):
            // reuse only if every resolvable path, raw refused path, metadata, and sidecar still match.
            let key = |p: &Project, id: ItemId, m: &MediaClip, resolve: &dyn Fn(&str) -> Option<String>| {
                let media_ref = resolved_media_ref(&m.media, resolve).unwrap_or_else(|| m.media.clone());
                let proxy_ref = m.proxy.as_ref().map(|pr| resolved_media_ref(pr, resolve).unwrap_or_else(|| pr.clone()));
                media_metadata_key(p, id, m, &media_ref, proxy_ref.as_ref())
            };
            key(src, src_id, src_m, resolve_src).is_some_and(|a| key(dst, dst_id, dst_m, resolve_dst).as_deref() == Some(a.as_str()))
        }
        _ => false,
    }
}

/// Point a copied item at the ids its dependencies have in the target, and store its files as the paths
/// they open (a path relative to the source project's file would mean another file next to the target's).
fn remap_kind(kind: &mut ItemKind, map: &BTreeMap<ItemId, ItemId>, resolve_src: &dyn Fn(&str) -> Option<String>) {
    let m = |id: &mut ItemId| {
        if let Some(n) = map.get(id) {
            *id = *n;
        }
    };
    match kind {
        ItemKind::Media(media) => {
            for r in std::iter::once(&mut media.media).chain(media.proxy.as_mut()) {
                if let MediaRef::File { path } = r
                    && let Some(resolved) = resolve_src(path)
                {
                    *path = resolved;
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

/// The project LUTs (`lib:<id>` references) in `used`, by their id in `src` → their id in `dst`:
/// a LUT `dst` already has (the same text) is reused, any other is added under a fresh id.
fn lut_map(dst: &mut Project, src: &Project, used: &BTreeSet<String>) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for lut in src.luts.iter().filter(|l| used.contains(&l.id)) {
        let id = match dst.luts.iter().find(|l| l.text == lut.text) {
            Some(same) => same.id.clone(),
            None => {
                if dst.next_id >= Project::MAX_NEXT_ID {
                    return Err(EngineError::Other("project ID space exhausted".into()));
                }
                let id = format!("lut{}", dst.alloc_id());
                dst.luts.push(ProjectLut { id: id.clone(), ..lut.clone() });
                id
            }
        };
        if id != lut.id {
            out.insert(lut.id.clone(), id);
        }
    }
    Ok(out)
}

/// Collect project LUT ids referenced by Lumetri `input_lut` / `look_lut` parameters.
fn collect_effect_luts(effects: &[EffectInstance], out: &mut BTreeSet<String>) {
    for effect in effects.iter().filter(|e| e.effect == "lumetri") {
        for name in ["input_lut", "look_lut"] {
            if let Some(param) = effect.param(name) {
                for value in std::iter::once(&param.value).chain(param.keyframes.iter().map(|k| &k.value)) {
                    if let ParamValue::Text(reference) = value
                        && let Some(id) = reference.trim().strip_prefix("lib:")
                    {
                        out.insert(id.to_string());
                    }
                }
            }
        }
    }
}

fn collect_sequence_luts(seq: &Sequence, out: &mut BTreeSet<String>) {
    for track in seq.all_tracks().chain(&seq.submix_tracks) {
        for item in &track.items {
            collect_effect_luts(&item.effects, out);
        }
    }
}

/// Rewrite only actual Lumetri LUT-reference parameters (`input_lut`, `look_lut`).
fn rewrite_effect_luts(effects: &mut [EffectInstance], luts: &BTreeMap<String, String>) {
    if luts.is_empty() {
        return;
    }
    for effect in effects.iter_mut().filter(|e| e.effect == "lumetri") {
        for name in ["input_lut", "look_lut"] {
            if let Some(param) = effect.param_mut(name) {
                for value in std::iter::once(&mut param.value).chain(param.keyframes.iter_mut().map(|k| &mut k.value)) {
                    if let ParamValue::Text(reference) = value
                        && let Some(old) = reference.trim().strip_prefix("lib:")
                        && let Some(new) = luts.get(old)
                    {
                        *reference = format!("lib:{new}");
                    }
                }
            }
        }
    }
}

fn rewrite_sequence_luts(seq: &mut Sequence, luts: &BTreeMap<String, String>) {
    if luts.is_empty() {
        return;
    }
    for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
        for item in &mut track.items {
            rewrite_effect_luts(&mut item.effects, luts);
        }
    }
}
