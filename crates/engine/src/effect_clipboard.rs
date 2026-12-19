//! Copy, cut and paste effects, as in Premiere's Effect Controls: with one or more effects
//! selected there (Cmd/Ctrl-click or Shift-click), Copy / Cut put those effects on the clipboard
//! and Paste puts them on the selected clips (another clip, an adjustment layer).
//!
//! The clipboard holds clips, captions or effects, only one at a time: copying effects empties the
//! clip and caption clipboards and copying clips or captions empties this one. `edit.paste` pastes
//! whichever it holds. Whether Copy / Cut acts on effects depends on keyboard focus, so the frontend
//! sends them here when Effect Controls has it.

use std::collections::BTreeMap;

use filmcraft_project::{ClipId, EffectInstance, Sequence, TrackItem, TrackKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, has_seq, target_clips_p, with_links};
use crate::{EngineError, Result, Session};

/// One copied effect together with the track kind and source In point of the clip it came from
/// (keyframes keep their offset from it on the clip they are pasted on).
#[derive(Clone, Debug)]
pub struct CopiedEffect {
    pub kind: TrackKind,
    pub source_in: Tick,
    pub effect: EffectInstance,
}

/// Effects on the clipboard.
#[derive(Clone, Debug)]
pub struct CopiedEffects {
    pub entries: Vec<CopiedEffect>,
}

impl CopiedEffects {
    pub fn effects(&self) -> impl Iterator<Item = &EffectInstance> {
        self.entries.iter().map(|e| &e.effect)
    }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "effects.copy",
            label: "Copy Effect",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id?,"effect":index?,"items":[{"clip":id,"effect":index}]? (default: the effects selected in Effect Controls)}"#,
            enabled: has_seq,
            run: |s, p| copy(s, p, false),
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "effects.cut",
            label: "Cut Effect",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id?,"effect":index?,"items":[{"clip":id,"effect":index}]? (default: the effects selected in Effect Controls)}"#,
            enabled: has_seq,
            run: |s, p| copy(s, p, true),
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "effects.paste",
            label: "Paste Effects",
            menu: &[],
            shortcut: None,
            params: r#"{"clips":[id]? (default: the selected clips)}"#,
            enabled: has_effects,
            run: paste,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

pub(crate) fn has_effects(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.effect_clipboard.is_some() { Ok(()) } else { Err("copy an effect first".into()) }
}

/// The `(clip, effect index)` pairs a call names, or the effects selected in Effect Controls. A key
/// that is present must be valid (`null` or a wrong type is an error), so a malformed call never
/// falls back to the selected effects.
fn targets(s: &Session, p: &Value, cmd: &str) -> Result<Vec<(ClipId, usize)>> {
    if let Some(items_v) = p.get("items") {
        let items = items_v.as_array().ok_or_else(|| bad(cmd, "`items` must be a list of `{clip, effect}`"))?;
        if items.is_empty() {
            return Err(bad(cmd, "select an effect in Effect Controls"));
        }
        let mut out = Vec::new();
        for item in items {
            let clip = item.get("clip").and_then(Value::as_u64).map(ClipId).ok_or_else(|| bad(cmd, "each item needs `clip` and `effect`"))?;
            let index = item
                .get("effect")
                .and_then(Value::as_u64)
                .and_then(|i| usize::try_from(i).ok())
                .ok_or_else(|| bad(cmd, "each item needs `clip` and `effect`"))?;
            if !out.contains(&(clip, index)) {
                out.push((clip, index));
            }
        }
        return Ok(out);
    }
    let clip = p.get("clip").map(|v| v.as_u64().map(ClipId).ok_or_else(|| bad(cmd, "`clip` must be an integer clip id"))).transpose()?;
    let named =
        p.get("effect").map(|v| v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(cmd, "`effect` must be an effect index"))).transpose()?;
    match (clip, named) {
        (Some(c), Some(i)) => Ok(vec![(c, i)]),
        (None, None) => {
            let sels = s.state.effect_selection();
            if sels.is_empty() {
                return Err(bad(cmd, "select an effect in Effect Controls"));
            }
            let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let mut out = Vec::new();
            for sel in sels {
                let (_, it) = q.find_item(sel.clip).ok_or_else(|| bad(cmd, "the selected effect's clip is gone"))?;
                let i = sel.index(&it.effects).ok_or_else(|| bad(cmd, "the selected effect is gone"))?;
                if !out.contains(&(sel.clip, i)) {
                    out.push((sel.clip, i));
                }
            }
            Ok(out)
        }
        _ => Err(bad(cmd, "name both `clip` and `effect`, or neither")),
    }
}

fn copy(s: &mut Session, p: &Value, cut: bool) -> Result<Value> {
    let cmd = if cut { "effects.cut" } else { "effects.copy" };
    let list = targets(s, p, cmd)?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let single = list.len() == 1;
    let mut entries = Vec::new();
    let mut to_remove: BTreeMap<ClipId, Vec<usize>> = BTreeMap::new();
    for &(clip, index) in &list {
        let (track, it) = q.find_item(clip).ok_or_else(|| bad(cmd, "no such clip"))?;
        let kind = q.track(track).map(|t| t.kind).unwrap_or_default();
        let effect = it.effects.get(index).ok_or_else(|| bad(cmd, "no such effect on the clip"))?;
        if filmcraft_project::graphic::is_layer(effect) {
            if single {
                return Err(bad(cmd, "graphic layers are copied in the Essential Graphics panel"));
            }
            continue;
        }
        if effect.essential {
            if single {
                return Err(bad(cmd, "this effect belongs to the Essential Sound panel"));
            }
            continue;
        }
        let intrinsic = effect.def().is_some_and(|d| d.intrinsic);
        entries.push(CopiedEffect { kind, source_in: it.source_in, effect: effect.clone() });
        // Motion, Opacity, Volume… belong to every clip: Cut copies them and leaves them in place
        if cut && !intrinsic {
            to_remove.entry(clip).or_default().push(index);
        }
    }
    if entries.is_empty() {
        return Err(bad(cmd, "no copyable effect selected"));
    }
    let copied_count = entries.len();
    let copied = CopiedEffects { entries };
    let removed = !to_remove.is_empty();
    if removed {
        let label = if to_remove.values().map(Vec::len).sum::<usize>() == 1 { "Cut Effect" } else { "Cut Effects" };
        remove_effects(s, label, &to_remove)?;
    }
    s.state.effect_clipboard = Some(copied);
    s.state.clipboard.clear();
    s.state.clipboard_markers.clear();
    s.state.clipboard_transitions.clear();
    s.state.caption_clipboard.clear();
    s.state.clipboard_copies += 1;
    s.state.attribute_choice = None;
    Ok(json!({"copied": copied_count, "removed": removed}))
}

/// Remove effects across one or more clips in a single atomic undo step and remap any surviving
/// Effect Controls selections. Rejects missing clips and intrinsic effects before committing.
pub(crate) fn remove_effects(s: &mut Session, label: &str, targets: &BTreeMap<ClipId, Vec<usize>>) -> Result<()> {
    let mut normalized: BTreeMap<ClipId, Vec<usize>> = BTreeMap::new();
    for (&clip, indices) in targets {
        let mut sorted = indices.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if !sorted.is_empty() {
            normalized.insert(clip, sorted);
        }
    }
    if normalized.is_empty() {
        return Ok(());
    }
    let before_effects: BTreeMap<ClipId, Vec<EffectInstance>> =
        s.active_sequence().map(|q| normalized.keys().filter_map(|&c| q.find_item(c).map(|(_, it)| (c, it.effects.clone()))).collect()).unwrap_or_default();
    let had_sel = s.state.selected_effect.as_ref().is_some_and(|e| normalized.contains_key(&e.clip))
        || s.state.selected_effects.iter().any(|e| normalized.contains_key(&e.clip));
    let remap = |sel: &crate::EffectSel| -> Option<crate::EffectSel> {
        let Some(removed_idxs) = normalized.get(&sel.clip) else { return Some(sel.clone()) };
        let old = before_effects.get(&sel.clip)?;
        let old_idx = sel.index(old)?;
        if removed_idxs.contains(&old_idx) {
            return None;
        }
        let shift = removed_idxs.iter().filter(|&&r| r < old_idx).count();
        let mut rest = old.clone();
        for &r in removed_idxs.iter().rev() {
            if r < rest.len() {
                rest.remove(r);
            }
        }
        crate::EffectSel::of(sel.clip, &rest, old_idx - shift)
    };
    let next_all: Vec<crate::EffectSel> = s.state.effect_selection().iter().filter_map(remap).collect();
    let next_primary = s.state.selected_effect.as_ref().and_then(remap).or_else(|| next_all.last().cloned());
    s.edit_sequence(label, |q, _, _| {
        for (&clip, indices) in &normalized {
            let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
            for &idx in indices {
                if it.effects.get(idx).and_then(|e| e.def()).is_some_and(|d| d.intrinsic) {
                    return Err(EngineError::Other("intrinsic effects cannot be removed".into()));
                }
            }
            for &idx in indices.iter().rev() {
                if idx < it.effects.len() {
                    it.effects.remove(idx);
                }
            }
        }
        Ok(())
    })?;
    if had_sel {
        s.state.selected_effect = next_primary;
        s.state.selected_effects = next_all;
    }
    Ok(())
}

/// Where a pasted standard effect goes: before the intrinsic ones (render order), as Apply Effect
/// puts it; after the others on audio clips.
fn insert_at(it: &TrackItem, kind: TrackKind) -> usize {
    if kind == TrackKind::Audio {
        return it.effects.len();
    }
    it.effects.iter().position(|e| e.def().is_some_and(|d| d.intrinsic)).unwrap_or(it.effects.len())
}

/// Keyframes keep their offset from the clip's In point on the clip they are pasted on.
fn retime(e: &mut EffectInstance, from_in: Tick, to: &TrackItem) {
    let shift = |k: Tick| to.source_in + (k - from_in);
    for p in e.params.values_mut() {
        for k in &mut p.keyframes {
            k.time = shift(k.time);
        }
    }
    for m in &mut e.masks {
        for p in [&mut m.path, &mut m.feather, &mut m.opacity, &mut m.expansion] {
            for k in &mut p.keyframes {
                k.time = shift(k.time);
            }
        }
    }
}

pub(crate) fn paste(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.paste";
    let copied = s.state.effect_clipboard.clone().ok_or_else(|| bad(CMD, "copy an effect first"))?;
    // explicit `clip` / `clips` are validated strictly; only when neither is given do the selected clips take it
    let named = target_clips_p(s, p, CMD)?.unwrap_or_else(|| s.state.selection.clone());
    if named.is_empty() {
        return Err(bad(CMD, "select the clips to paste on"));
    }
    // a video clip's linked audio takes the audio effects (and the other way round)
    let targets = with_links(s, &named);
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let has_video = copied.entries.iter().any(|e| e.kind == TrackKind::Video);
    let has_audio = copied.entries.iter().any(|e| e.kind == TrackKind::Audio);
    let takes = |c: &ClipId| {
        seq.find_item(*c)
            .and_then(|(t, _)| seq.track(t))
            .is_some_and(|t| (t.kind == TrackKind::Video && has_video) || (t.kind == TrackKind::Audio && has_audio))
    };
    if !targets.iter().any(takes) {
        let what = if has_audio && !has_video { "an audio clip" } else { "a video clip or an adjustment layer" };
        return Err(bad(CMD, format!("select {what} to paste this effect on")));
    }
    // a clip that already has the copied settings (Motion pasted on itself) changes nothing: no undo
    // step. An error leaves the project and the history as they were.
    let mut n = 0;
    let r = s.edit_sequence("Paste Effects", |q, _, _| {
        n = targets.iter().filter(|c| paste_on(q, **c, &copied)).count();
        if n == 0 { Err(bad(CMD, "nothing to change")) } else { Ok(()) }
    });
    if n > 0 {
        r?;
    }
    Ok(json!({"clips": n}))
}

/// Paste the copied effects matching clip `c`'s track kind; true when it changed.
fn paste_on(q: &mut Sequence, c: ClipId, copied: &CopiedEffects) -> bool {
    let Some((tid, _)) = q.find_item(c) else { return false };
    let Some(clip_kind) = q.track(tid).map(|t| t.kind) else { return false };
    let Some((_, dst)) = q.find_item_mut(c) else { return false };
    let before = dst.clone();
    for entry in &copied.entries {
        if entry.kind != clip_kind {
            continue;
        }
        let mut e = entry.effect.clone();
        retime(&mut e, entry.source_in, &before);
        if e.def().is_some_and(|d| d.intrinsic) {
            // Motion, Opacity… replace the clip's own
            match dst.effects.iter_mut().find(|x| x.effect == e.effect) {
                Some(slot) => *slot = e,
                None => dst.effects.push(e),
            }
        } else {
            let at = insert_at(dst, clip_kind);
            dst.effects.insert(at, e);
        }
    }
    *dst != before
}
