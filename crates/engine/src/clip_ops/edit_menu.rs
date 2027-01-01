use filmcraft_project::{Marker, MarkerId};

use super::common::{is_removable, remove_items, retime_effect, retimed, used_items};
use super::{
    BTreeMap, BTreeSet, ClipId, EngineError, ItemId, ItemKind, Label, MediaRef, Result, Session, TrackKind, Value, bad, bool_p, clips_p, json, with_links,
};

// ---------------------------------------------------------------------------------------------
// Edit
// ---------------------------------------------------------------------------------------------

pub(super) fn apply_label(s: &mut Session, p: &Value, l: Label) -> Result<Value> {
    let items = match p.get("items").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(ItemId)).collect(),
        None if p.get("clips").is_some() => Vec::new(),
        None => s.state.project_selection.clone(),
    };
    let clips = match p.get("clips").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect(),
        None if p.get("items").is_some() => Vec::new(),
        None => s.state.selection.clone(),
    };
    if items.is_empty() && clips.is_empty() {
        return Err(EngineError::Other("select clips or project items".into()));
    }
    let seq = s.state.active_sequence;
    let n = s.edit(&format!("Label {}", l.name()), |pr, _| {
        let mut n = 0;
        for i in &items {
            if let Some(it) = pr.item_mut(*i) {
                it.label = l;
                it.custom_label_color = None;
                n += 1;
            }
        }
        if let Some(q) = seq.and_then(|q| pr.sequence_mut(q)) {
            for c in &clips {
                if let Some((_, it)) = q.find_item_mut(*c) {
                    it.label = l;
                    it.custom_label_color = None;
                    n += 1;
                }
            }
        }
        Ok(n)
    })?;
    Ok(json!({"label": l.name(), "labelled": n}))
}

pub(super) fn select_label_group(s: &mut Session, _: &Value) -> Result<Value> {
    let key = |label: Label, custom: Option<filmcraft_project::HexColor>| (if custom.is_some() { "" } else { label.name() }, custom);
    if !s.state.selection.is_empty() {
        let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let labels: BTreeSet<_> = s.state.selection.iter().filter_map(|c| q.find_item(*c).map(|(_, i)| key(i.label, i.custom_label_color))).collect();
        let sel: Vec<ClipId> =
            q.all_tracks().flat_map(|t| t.items.iter()).filter(|i| labels.contains(&key(i.label, i.custom_label_color))).map(|i| i.id).collect();
        s.state.selection = sel;
        return Ok(json!({"clips": s.state.selection.iter().map(|c| c.0).collect::<Vec<_>>()}));
    }
    let labels: BTreeSet<_> = s.state.project_selection.iter().filter_map(|i| s.project.item(*i).map(|it| key(it.label, it.custom_label_color))).collect();
    let mut all = Vec::new();
    s.project.root.all_items(&mut all);
    let sel: Vec<ItemId> = all.into_iter().filter(|i| s.project.item(*i).is_some_and(|it| labels.contains(&key(it.label, it.custom_label_color)))).collect();
    s.state.project_selection = sel;
    Ok(json!({"items": s.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

pub(super) fn select_all_matching(s: &mut Session, p: &Value) -> Result<Value> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let sources: BTreeSet<ItemId> = clips_p(s, p).iter().filter_map(|c| q.find_item(*c).map(|(_, i)| i.item)).collect();
    let sel: Vec<ClipId> = q.all_tracks().flat_map(|t| t.items.iter()).filter(|i| sources.contains(&i.item)).map(|i| i.id).collect();
    s.state.selection = sel;
    Ok(json!({"clips": s.state.selection.iter().map(|c| c.0).collect::<Vec<_>>()}))
}

pub(super) fn remove_unused(s: &mut Session, _: &Value) -> Result<Value> {
    let used = used_items(&s.project);
    let unused: Vec<ItemId> = s.project.items.keys().copied().filter(|i| is_removable(&s.project, *i) && !used.contains(i)).collect();
    if unused.is_empty() {
        return Ok(json!({"removed": []}));
    }
    let gone = unused.clone();
    s.edit("Remove Unused", |pr, st| {
        remove_items(pr, &gone);
        st.project_selection.retain(|i| !gone.contains(i));
        if st.source_item.is_some_and(|i| gone.contains(&i)) {
            st.source_item = None;
        }
        Ok(())
    })?;
    for i in &unused {
        s.media.remove(*i);
    }
    Ok(json!({"removed": unused.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// Media items with the same source, interpretation, offline state, shape and timecode
/// are duplicates. The oldest one is kept and every reference to the others moves to it.
pub(super) fn consolidate_duplicates(s: &mut Session, _: &Value) -> Result<Value> {
    let mut groups: BTreeMap<String, Vec<ItemId>> = BTreeMap::new();
    for it in s.project.items.values() {
        if let ItemKind::Media(m) = &it.kind {
            let generator_rate = if matches!(&m.media, MediaRef::Generator(filmcraft_media::Generator::CountingLeader)) {
                m.info.video.as_ref().map(|v| v.frame_rate)
            } else {
                None
            };
            let shape = (m.info.video.is_some(), m.info.has_audio(), m.info.duration, generator_rate, m.info.start_timecode, m.info.drop_frame_timecode);
            let key = serde_json::to_string(&(&m.media, &m.interpret, m.offline, shape)).unwrap_or_default();
            groups.entry(key).or_default().push(it.id);
        }
    }
    let mut remap: BTreeMap<ItemId, ItemId> = BTreeMap::new();
    for ids in groups.values().filter(|g| g.len() > 1) {
        for d in &ids[1..] {
            remap.insert(*d, ids[0]);
        }
    }
    if remap.is_empty() {
        return Ok(json!({"removed": []}));
    }
    let map = remap.clone();
    s.edit("Consolidate Duplicates", |pr, st| {
        for it in pr.items.values_mut() {
            match &mut it.kind {
                ItemKind::Sequence(q) => {
                    let q = std::sync::Arc::make_mut(q);
                    for t in q.all_tracks_mut() {
                        for i in &mut t.items {
                            if let Some(k) = map.get(&i.item) {
                                i.item = *k;
                            }
                        }
                    }
                }
                ItemKind::Subclip { parent, .. } => {
                    if let Some(k) = map.get(parent) {
                        *parent = *k;
                    }
                }
                ItemKind::Script(doc)
                    if doc.slates.iter().flat_map(|slate| &slate.takes).any(|take| take.source.is_some_and(|source| map.contains_key(&source))) =>
                {
                    for take in std::sync::Arc::make_mut(doc).slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                        if let Some(kept) = take.source.and_then(|source| map.get(&source)) {
                            take.source = Some(*kept);
                        }
                    }
                }
                _ => {}
            }
        }
        // keep the marks / markers of the kept item; carry markers of duplicates over
        let dups: Vec<ItemId> = map.keys().copied().collect();
        for d in &dups {
            let markers = pr.item(*d).and_then(|i| i.as_media()).map(|m| m.markers.clone()).unwrap_or_default();
            if let Some(m) = pr.item_mut(map[d]).and_then(|i| i.as_media_mut()) {
                for mk in markers {
                    if !m.markers.iter().any(|x| x.start == mk.start && x.name == mk.name) {
                        m.markers.push(mk);
                    }
                }
                m.markers.sort_by_key(|x| x.start);
            }
        }
        remove_items(pr, &dups);
        for i in st.project_selection.iter_mut() {
            if let Some(k) = map.get(i) {
                *i = *k;
            }
        }
        st.project_selection.dedup();
        if let Some(k) = st.source_item.and_then(|i| map.get(&i)) {
            st.source_item = Some(*k);
        }
        Ok(())
    })?;
    for d in remap.keys() {
        s.media.remove(*d);
    }
    Ok(json!({"removed": remap.keys().map(|i| i.0).collect::<Vec<_>>(), "kept": remap.values().map(|i| i.0).collect::<BTreeSet<_>>()}))
}

/// The part of a fixed effect a Paste / Remove Attributes call touches.
enum Part {
    Whole,
    /// These parameters; [`MASKS`] names the effect's masks.
    Params(Vec<String>),
}

/// The name of an effect's masks in a list of its parameters.
const MASKS: &str = "masks";

/// Which attributes a Paste / Remove Attributes call touches.
struct AttrSel {
    intrinsic: Vec<(&'static filmcraft_project::EffectDef, Part)>,
    /// None = every standard effect; Some(ids) = those effects (Some(empty) = none).
    effects: Option<Vec<String>>,
    label: bool,
    markers: bool,
}

fn attr_sel(command: &str, p: &Value) -> Result<AttrSel> {
    let mut intrinsic = Vec::new();
    for (k, id) in [
        ("motion", "motion"),
        ("opacity", "opacity"),
        ("timeRemapping", "time_remap"),
        ("volume", "volume"),
        ("channelVolume", "channel_volume"),
        ("panner", "panner"),
    ] {
        let Some(def) = filmcraft_project::find_effect(id) else { continue };
        match p.get(k) {
            Some(Value::Bool(false)) => {}
            Some(Value::Array(ids)) => {
                let mut params = Vec::new();
                for v in ids {
                    let param =
                        v.as_str().filter(|x| *x == MASKS || def.param(x).is_some()).ok_or_else(|| bad(command, format!("{k} has no parameter {v}")))?;
                    params.push(param.to_string());
                }
                intrinsic.push((def, Part::Params(params)));
            }
            _ => intrinsic.push((def, Part::Whole)),
        }
    }
    let effects = match p.get("effects") {
        Some(Value::Bool(false)) => Some(Vec::new()),
        Some(Value::Array(a)) => Some(a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()),
        _ => None,
    };
    let on = |k: &str| bool_p(p, k).unwrap_or(false);
    Ok(AttrSel { intrinsic, effects, label: on("label"), markers: on("markers") })
}

/// Put `part` of `from` into the clip's effect of the same kind. A clip without that effect gets it as `fresh` first
/// when only a part is put in.
fn put_attributes(
    it: &mut filmcraft_project::TrackItem,
    from: filmcraft_project::EffectInstance,
    part: &Part,
    fresh: impl FnOnce() -> filmcraft_project::EffectInstance,
) {
    let at = it.effects.iter().position(|x| x.effect == from.effect);
    let Part::Params(ids) = part else {
        match at {
            Some(i) => it.effects[i] = from,
            None => it.effects.push(from),
        }
        return;
    };
    if ids.is_empty() {
        return;
    }
    let at = at.unwrap_or_else(|| {
        it.effects.push(fresh());
        it.effects.len() - 1
    });
    let slot = &mut it.effects[at];
    for id in ids {
        if id == MASKS {
            slot.masks = from.masks.clone();
        } else if let Some(param) = from.params.get(id) {
            slot.params.insert(id.clone(), param.clone());
        }
    }
}

/// The frame size of the active sequence and the picture size of each of `clips`, for effects at their defaults.
fn clip_sizes(s: &Session, clips: &[ClipId]) -> Result<((u32, u32), BTreeMap<ClipId, (u32, u32)>)> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let frame = (seq.settings.width, seq.settings.height);
    let size = |c: &ClipId| seq.find_item(*c).map(|(_, i)| (*c, filmcraft_render::source_size(&s.project, i.item).unwrap_or(frame)));
    Ok((frame, clips.iter().filter_map(size).collect()))
}

/// A fixed effect at its defaults on a clip of picture size `source`.
fn fresh_effect(def: &filmcraft_project::EffectDef, frame: (u32, u32), source: (u32, u32)) -> filmcraft_project::EffectInstance {
    let mut fresh = def.instance();
    filmcraft_project::resolve_auto_points(&mut fresh, frame, source);
    fresh
}

/// Whether Paste / Remove Attributes copies or removes this effect: an effect added to the clip,
/// not an intrinsic one (Motion, Volume…), a graphic layer or one Essential Sound / Graphics manages.
pub fn is_attribute_effect(e: &filmcraft_project::EffectInstance) -> bool {
    e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e) && !e.essential
}

fn wants_effect(sel: &AttrSel, e: &filmcraft_project::EffectInstance) -> bool {
    sel.effects.as_ref().is_none_or(|ids| ids.contains(&e.effect))
}

pub(super) fn paste_attributes(s: &mut Session, p: &Value) -> Result<Value> {
    let sel = attr_sel("edit.pasteAttributes", p)?;
    let scale = bool_p(p, "scaleTimes").unwrap_or(true);
    let mut src_v = s.state.clipboard.iter().find(|c| c.0 == TrackKind::Video).map(|c| c.2.clone());
    let mut src_a = s.state.clipboard.iter().find(|c| c.0 == TrackKind::Audio).map(|c| c.2.clone());
    let targets = with_links(s, &clips_p(s, p));
    let foreign = s.state.clipboard_source.clone().filter(|src| !std::sync::Arc::ptr_eq(&src.instance, &s.project_instance));
    let (frame, sizes) = clip_sizes(s, &targets)?;
    let apply = |s: &mut Session, src_v: Option<&filmcraft_project::TrackItem>, src_a: Option<&filmcraft_project::TrackItem>| {
        s.edit_sequence("Paste Attributes", |q, ctx, _| {
            let mut n = 0;
            for c in &targets {
                let Some((tid, _)) = q.find_item(*c) else { continue };
                let kind = q.track(tid).map(|t| t.kind).unwrap_or_default();
                let Some(src) = (if kind == TrackKind::Video { src_v } else { src_a }) else { continue };
                let Some((_, dst)) = q.find_item_mut(*c) else { continue };
                let before = dst.clone();
                for (def, part) in &sel.intrinsic {
                    let Some(e) = src.effect(def.id) else { continue };
                    let mut e = e.clone();
                    retime_effect(&mut e, src, &before, scale);
                    put_attributes(dst, e, part, || fresh_effect(def, frame, sizes.get(c).copied().unwrap_or(frame)));
                }
                for e in src.effects.iter().filter(|e| is_attribute_effect(e) && wants_effect(&sel, e)) {
                    let mut e = e.clone();
                    retime_effect(&mut e, src, &before, scale);
                    dst.effects.push(e);
                }
                if sel.label {
                    dst.label = src.label;
                    dst.custom_label_color = src.custom_label_color;
                }
                if sel.markers {
                    let at = retimed(src, &before, scale);
                    // what the clip has already, so a second paste does not double them
                    let had = dst.markers.clone();
                    for m in &src.markers {
                        let start = at(m.start);
                        let pasted = Marker { start, duration: at(m.start + m.duration) - start, ..m.clone() };
                        if !had.iter().any(|x| Marker { id: pasted.id, ..x.clone() } == pasted) {
                            dst.markers.push(Marker { id: MarkerId(ctx.alloc()), ..pasted });
                        }
                    }
                    dst.markers.sort_by_key(|m| m.start);
                }
                if *dst != before {
                    n += 1;
                }
            }
            Ok(n)
        })
    };
    let n = if let Some(src) = foreign {
        let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let has_video = targets.iter().any(|c| seq.find_item(*c).and_then(|(tid, _)| seq.track(tid)).is_some_and(|t| t.kind == TrackKind::Video));
        let has_audio = targets.iter().any(|c| seq.find_item(*c).and_then(|(tid, _)| seq.track(tid)).is_some_and(|t| t.kind == TrackKind::Audio));
        let source_proj = src.project.clone();
        s.edit_group("Paste Attributes", |s| {
            s.edit("Paste Attributes", |project, _| {
                for (active, clip) in [(has_video, src_v.as_mut()), (has_audio, src_a.as_mut())] {
                    let Some(clip) = clip.filter(|_| active) else { continue };
                    for e in &mut clip.effects {
                        let wanted = sel.intrinsic.iter().any(|(def, part)| def.id == e.effect && !matches!(part, Part::Params(ids) if ids.is_empty()))
                            || (is_attribute_effect(e) && wants_effect(&sel, e));
                        if wanted {
                            crate::paste_across::bring_in_luts(project, &source_proj, std::slice::from_mut(e))?;
                        }
                    }
                }
                Ok(())
            })?;
            let n = apply(s, src_v.as_ref(), src_a.as_ref())?;
            if s.project.next_id > filmcraft_project::Project::MAX_NEXT_ID {
                return Err(EngineError::Other("project ID space exhausted".into()));
            }
            Ok(n)
        })?
    } else {
        apply(s, src_v.as_ref(), src_a.as_ref())?
    };
    Ok(json!({"clips": n}))
}

pub(super) fn remove_attributes(s: &mut Session, p: &Value) -> Result<Value> {
    let sel = attr_sel("edit.removeAttributes", p)?;
    let targets = with_links(s, &crate::commands::target_clips_p(s, p, "edit.removeAttributes")?.unwrap_or_else(|| s.state.selection.clone()));
    let (frame, sizes) = clip_sizes(s, &targets)?;
    let n = s.edit_sequence("Remove Attributes", |q, _, _| {
        let mut n = 0;
        for c in &targets {
            let Some((_, it)) = q.find_item_mut(*c) else { continue };
            let before = it.clone();
            for (def, part) in &sel.intrinsic {
                if it.effect(def.id).is_some() {
                    let fresh = fresh_effect(def, frame, sizes.get(c).copied().unwrap_or(frame));
                    put_attributes(it, fresh.clone(), part, || fresh);
                }
            }
            it.effects.retain(|e| !(is_attribute_effect(e) && wants_effect(&sel, e)));
            if sel.markers {
                it.markers.clear();
            }
            if *it != before {
                n += 1;
            }
        }
        Ok(n)
    })?;
    Ok(json!({"clips": n}))
}
