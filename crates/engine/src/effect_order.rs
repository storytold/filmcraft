//! Effect order: `effects.reorder`, `effects.moveUp` and `effects.moveDown` (#1731).
//!
//! A clip's standard effects run in stack order, so their order changes the picture or the sound:
//! Rounded Crop before Drop Shadow shadows the rounded shape, the other way round crops the shadow
//! away. Only those effects move. The fixed effects (Motion, Opacity, Time Remapping, Volume,
//! Channel Volume, Panner) keep their slots, because the renderer applies them after the standard
//! effects wherever they sit; graphic layers keep theirs, because they are arranged among
//! themselves with `graphics.arrangeLayer`; an effect this build doesn't know stays where the file
//! put it. A move therefore permutes only the slots that hold movable effects, and the indices of
//! everything else (`graphics.list` `effectIndex`, a fixed effect's index) stay valid.
//!
//! Some state names an effect by its index: the selected mask and mask-tracking jobs here, and the
//! frontends' keyframe selection, expanded rows and open editors. A move, and Undo or Redo of one,
//! reports how the indices changed in [`crate::Event::EffectsReordered`], and the engine's own
//! state follows the effect it was on. Each move is recorded with the undo step it made ([`Moves`]),
//! so Undo and Redo know exactly which effect went where, whatever is selected then and even
//! between identical copies of an effect.

use std::sync::{Arc, Weak};

use filmcraft_project::{ClipId, EffectInstance, ItemId, Project};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, checked_u32_p};
use crate::{EditorState, EffectSel, Event, Result, Session};

type Enabled = fn(&Session) -> std::result::Result<(), String>;
type Run = fn(&mut Session, &Value) -> Result<Value>;

/// Whether `effects.reorder` may move `e`: a standard effect this build knows, not a fixed one and
/// not a graphic layer.
pub fn movable(e: &EffectInstance) -> bool {
    e.def().is_some_and(|d| !d.intrinsic) && !filmcraft_project::graphic::is_layer(e)
}

/// Where each effect goes when the effect at `from` takes the place of the effect at `to` among the
/// movable effects: entry `i` is the new index of the effect now at index `i`. The movable effects
/// in between shift by one slot towards `from`; every other effect keeps its index. `None` when
/// either index is not a movable effect.
pub fn move_order(effects: &[EffectInstance], from: usize, to: usize) -> Option<Vec<usize>> {
    let slots: Vec<usize> = effects.iter().enumerate().filter(|(_, e)| movable(e)).map(|(i, _)| i).collect();
    let a = slots.iter().position(|s| *s == from)?;
    let b = slots.iter().position(|s| *s == to)?;
    // the movable effects in their new order, then each into the next movable slot
    let mut ranked = slots.clone();
    let moved = ranked.remove(a);
    ranked.insert(b, moved);
    let mut order: Vec<usize> = (0..effects.len()).collect();
    for (slot, effect) in slots.iter().zip(&ranked) {
        if let Some(o) = order.get_mut(*effect) {
            *o = *slot;
        }
    }
    Some(order)
}

/// Rearranges `effects` so the effect at `i` ends up at `order[i]`. `order` must be a permutation
/// of the indices (from [`move_order`]); anything else leaves `effects` alone.
pub fn apply_order(effects: &mut Vec<EffectInstance>, order: &[usize]) {
    if !is_permutation(order, effects.len()) {
        return;
    }
    let mut placed: Vec<Option<EffectInstance>> = std::iter::repeat_with(|| None).take(effects.len()).collect();
    for (effect, to) in effects.drain(..).zip(order) {
        if let Some(slot) = placed.get_mut(*to) {
            *slot = Some(effect);
        }
    }
    *effects = placed.into_iter().flatten().collect();
}

fn is_permutation(order: &[usize], len: usize) -> bool {
    let mut seen = vec![false; len];
    order.len() == len && order.iter().all(|i| seen.get_mut(*i).is_some_and(|s| !std::mem::replace(s, true)))
}

/// The order that undoes `order`: entry `j` is the index the effect now at `j` came from.
fn inverse(order: &[usize]) -> Vec<usize> {
    let mut back: Vec<usize> = (0..order.len()).collect();
    for (from, to) in order.iter().enumerate() {
        if let Some(b) = back.get_mut(*to) {
            *b = from;
        }
    }
    back
}

/// One effect move and the undo step it made. A step is known by the project snapshot its history
/// entry holds: the history never changes an entry's snapshot, while the session's own project can
/// be replaced outside the history (a changed media file read again, copy on write), so the move is
/// never matched against that. Weak, so a step the history drops doesn't keep its project alive.
#[derive(Clone)]
struct Move {
    /// The snapshot of the step's entry: in the undo list while the move is done, in the redo list
    /// once it is undone.
    step: Weak<Project>,
    undone: bool,
    seq: ItemId,
    clip: ClipId,
    order: Vec<usize>,
}

/// The effect moves Undo and Redo can still reach ([`Session`]'s `effect_moves`), oldest first.
/// Code that folds undo steps into one ([`Session::edit_group`]) or takes steps back without Undo
/// ([`Session::revert_to`]) tells it, with [`Moves::fold`] and [`Moves::forget`].
#[derive(Clone, Default)]
pub struct Moves(Vec<Move>);

impl Moves {
    /// `step` is the snapshot of the undo entry the move just pushed.
    fn record(&mut self, step: &Arc<Project>, seq: ItemId, clip: ClipId, order: Vec<usize>) {
        // steps the history let go of (trimmed, cleared, Delete Redoable Actions) can't come back
        self.0.retain(|m| m.step.strong_count() > 0);
        self.0.push(Move { step: Arc::downgrade(step), undone: false, seq, clip, order });
    }

    /// The undo steps whose snapshots are `steps` became one step holding `into`: their moves go
    /// with it, one per clip, the moves on a clip composed in the order they were made.
    pub(crate) fn fold(&mut self, steps: &[Arc<Project>], into: &Arc<Project>) {
        let on_step = |m: &Move| !m.undone && steps.iter().any(|a| std::ptr::eq(m.step.as_ptr(), Arc::as_ptr(a)));
        let (folded, mut kept): (Vec<Move>, Vec<Move>) = std::mem::take(&mut self.0).into_iter().partition(on_step);
        let mut per_clip: Vec<Move> = Vec::new();
        for m in folded {
            match per_clip.iter_mut().find(|c| (c.seq, c.clip) == (m.seq, m.clip)) {
                Some(c) => c.order = compose(&c.order, &m.order),
                None => per_clip.push(Move { step: Arc::downgrade(into), ..m }),
            }
        }
        kept.extend(per_clip);
        self.0 = kept;
    }

    /// The undo steps whose snapshots are `steps` were taken back without Undo and won't return.
    pub(crate) fn forget(&mut self, steps: &[Arc<Project>]) {
        self.0.retain(|m| m.undone || !steps.iter().any(|a| std::ptr::eq(m.step.as_ptr(), Arc::as_ptr(a))));
    }

    /// Undo (or Redo, `undone`) just took the entry whose snapshot is `taken` and put `left` (the
    /// project it replaced) in the other list: the moves of that entry go with it. Answers each
    /// move's sequence, clip and order in that direction (reversed for Undo).
    fn take(&mut self, taken: &Arc<Project>, left: &Arc<Project>, undone: bool) -> Vec<(ItemId, ClipId, Vec<usize>)> {
        let of_entry = |m: &&mut Move| m.undone != undone && std::ptr::eq(m.step.as_ptr(), Arc::as_ptr(taken));
        let mut out = Vec::new();
        for m in self.0.iter_mut().filter(|m| of_entry(m)) {
            m.step = Arc::downgrade(left);
            m.undone = undone;
            out.push((m.seq, m.clip, if undone { inverse(&m.order) } else { m.order.clone() }));
        }
        out
    }
}

/// `first`, then `then`: entry `i` is where the effect at `i` ends up after both. Empty when they
/// aren't orders of the same stack (an effect was added or removed between the moves), which no
/// stack accepts.
fn compose(first: &[usize], then: &[usize]) -> Vec<usize> {
    if first.len() != then.len() {
        return Vec::new();
    }
    first.iter().map(|i| then.get(*i).copied().unwrap_or(*i)).collect()
}

/// Points the engine's state that names one of `clip`'s effects by index (the selected effect and
/// mask, mask-tracking jobs) at the effect it was on, after the effects (`before`, now `after`)
/// moved as `order` says, and tells the frontends.
fn follow_move(s: &mut Session, clip: ClipId, before: &[EffectInstance], after: &[EffectInstance], order: Vec<usize>) {
    let moved = |i: usize| order.get(i).copied().unwrap_or(i);
    let state: &mut EditorState = &mut s.state;
    if let Some(sel) = state.selected_effect.clone().filter(|e| e.clip == clip)
        && let Some(i) = sel.index(before)
    {
        state.selected_effect = EffectSel::of(clip, after, moved(i));
    }
    if let Some(mask) = state.selected_mask.as_mut().filter(|m| m.clip == clip) {
        mask.effect = moved(mask.effect);
    }
    // a running track keeps writing Mask Path keyframes into the effect it started on
    for job in s.mask_jobs.iter_mut().filter(|j| j.target.clip == clip) {
        job.target.effect = moved(job.target.effect);
    }
    s.events.push(Event::EffectsReordered { clip, order });
}

/// `effects.reorder`: move the effect at `from` into the place of the effect at `to`.
fn reorder(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.reorder";
    let clip = p.get("clip").and_then(Value::as_u64).map(ClipId).ok_or_else(|| bad(CMD, "need an integer `clip`"))?;
    let index = |key: &str| -> Result<usize> {
        let v = checked_u32_p(p, key, CMD)?.ok_or_else(|| bad(CMD, format!("need `{key}`: an effect index")))?;
        usize::try_from(v).map_err(|_| bad(CMD, format!("`{key}` is out of range")))
    };
    let (from, to) = (index("from")?, index("to")?);
    move_effect(s, CMD, clip, from, to)
}

/// `effects.moveUp` / `effects.moveDown`: move an effect (default: the selected one) one place
/// earlier or later among the clip's movable effects.
fn step(s: &mut Session, p: &Value, cmd: &str, later: bool) -> Result<Value> {
    // a `clip` that isn't a clip id is an error, not "the selected effect"
    let clip = match p.get("clip").filter(|v| !v.is_null()) {
        Some(v) => Some(v.as_u64().map(ClipId).ok_or_else(|| bad(cmd, "`clip` must be an integer clip id"))?),
        None => None,
    };
    let (clip, from) = match (clip, p.get("index").filter(|v| !v.is_null())) {
        (Some(clip), Some(_)) => {
            let i = checked_u32_p(p, "index", cmd)?.and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(cmd, "`index` must be an effect index"))?;
            (clip, i)
        }
        (None, None) => {
            let sel = s.state.selected_effect.clone().ok_or_else(|| bad(cmd, "select an effect first"))?;
            let effects = &s.active_sequence().and_then(|q| q.find_item(sel.clip)).ok_or(filmcraft_edit::EditError::NoItem(sel.clip))?.1.effects;
            (sel.clip, sel.index(effects).ok_or_else(|| bad(cmd, "the selected effect is no longer on its clip"))?)
        }
        _ => return Err(bad(cmd, "give both `clip` and `index`, or neither for the selected effect")),
    };
    let effects = &s.active_sequence().and_then(|q| q.find_item(clip)).ok_or(filmcraft_edit::EditError::NoItem(clip))?.1.effects;
    if !effects.get(from).is_some_and(movable) {
        return Err(bad(cmd, not_movable(effects, from)));
    }
    let slots: Vec<usize> = effects.iter().enumerate().filter(|(_, e)| movable(e)).map(|(i, _)| i).collect();
    let at = slots.iter().position(|i| *i == from).unwrap_or(0);
    let neighbour = if later { slots.get(at + 1) } else { at.checked_sub(1).and_then(|b| slots.get(b)) };
    let to = *neighbour.ok_or_else(|| bad(cmd, if later { "the effect is already the last one" } else { "the effect is already the first one" }))?;
    move_effect(s, cmd, clip, from, to)
}

/// Why the effect at `index` can't be moved, for the error.
fn not_movable(effects: &[EffectInstance], index: usize) -> String {
    match effects.get(index) {
        None => format!("the clip has no effect {index}"),
        Some(e) if filmcraft_project::graphic::is_layer(e) => "graphic layers are arranged with graphics.arrangeLayer".into(),
        Some(e) if e.def().is_some_and(|d| d.intrinsic) => format!("{} is a fixed effect and keeps its place", e.def().map_or("", |d| d.name)),
        Some(e) => format!("`{}` is not an effect this version knows, so it keeps its place", e.effect),
    }
}

/// Move the effect at `from` into the place of the effect at `to` as one undo step, keep the
/// selection on the effects it was on and tell the frontends. Answers `{clip, index, order}`: the
/// moved effect's new index and where every effect went (entry `i`: the new index of the effect
/// that was at `i`), so a caller can update indices it holds.
fn move_effect(s: &mut Session, cmd: &str, clip: ClipId, from: usize, to: usize) -> Result<Value> {
    let effects = &s.active_sequence().and_then(|q| q.find_item(clip)).ok_or(filmcraft_edit::EditError::NoItem(clip))?.1.effects;
    for i in [from, to] {
        if !effects.get(i).is_some_and(movable) {
            return Err(bad(cmd, not_movable(effects, i)));
        }
    }
    let order = move_order(effects, from, to).ok_or_else(|| bad(cmd, "those effects can't be reordered"))?;
    let answer = json!({"clip": clip.0, "index": to, "order": order});
    if from == to {
        return Ok(answer);
    }
    let mut stacks = None;
    s.edit_sequence("Reorder Effect", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let before = it.effects.clone();
        apply_order(&mut it.effects, &order);
        stacks = Some((before, it.effects.clone()));
        Ok(())
    })?;
    if let (Some((_, step, _)), Some(seq)) = (s.history.undo.last(), s.state.active_sequence) {
        let step = step.clone();
        s.effect_moves.record(&step, seq, clip, order.clone());
    }
    if let Some((before, after)) = stacks {
        follow_move(s, clip, &before, &after, order);
    }
    Ok(answer)
}

/// After Undo (`undone`) or Redo replaced the project `from` with the snapshot of the step it took:
/// when that step was an effect move, the state that names effects by index follows it back (or
/// forward again).
pub(crate) fn follow_history(s: &mut Session, from: &Arc<Project>, undone: bool) {
    let to = s.project.clone();
    for (seq, clip, order) in s.effect_moves.take(&to, from, undone) {
        let stack = |p: &Project| p.sequence(seq).and_then(|q| q.find_item(clip)).map(|(_, it)| it.effects.clone());
        let (Some(before), Some(after)) = (stack(from), stack(&to)) else { continue };
        // a step that did more than the moves (folded into a group with other edits) may have
        // added or removed effects too: then the order no longer says where each effect went.
        // Parameter edits in the same step don't matter, only which effect is where.
        let ids = |v: &[EffectInstance]| v.iter().map(|e| e.effect.clone()).collect::<Vec<_>>();
        let mut moved = before.clone();
        apply_order(&mut moved, &order);
        if is_permutation(&order, before.len()) && ids(&moved) == ids(&after) {
            follow_move(s, clip, &before, &after, order);
        }
    }
}

fn spec(id: &'static str, label: &'static str, params: &'static str, enabled: Enabled, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "effects.reorder",
            "Reorder Effect",
            r#"{"clip":id,"from":index,"to":index (the effect at `from` takes the place of the effect at `to`; both must be standard effects, which are the only ones that move)}"#,
            crate::commands::has_seq,
            reorder,
        ),
        spec("effects.moveUp", "Move Effect Up", r#"{"clip":id?,"index":n? (default: the selected effect)}"#, crate::commands::has_seq, |s, p| {
            step(s, p, "effects.moveUp", false)
        }),
        spec("effects.moveDown", "Move Effect Down", r#"{"clip":id?,"index":n? (default: the selected effect)}"#, crate::commands::has_seq, |s, p| {
            step(s, p, "effects.moveDown", true)
        }),
    ]
}
