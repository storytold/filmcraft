//! A plug-in's own editor window (the "Open editor" button of its Effect Controls group, and a
//! double-click on its mixer insert). The window belongs to the plug-in host
//! ([`filmcraft_render::plugins::EditorWindow`]); this module keeps one per effect instance and
//! carries values both ways:
//!
//! - what the editor reports becomes ordinary parameter edits (`effects.setParam`,
//!   `mixer.setInsert`, or `mixer.touch` / `mixer.release` for an insert's numbers), so undo, save
//!   and keyframes work as for any other control, and one begin … end gesture is one undo step
//!   (values without a gesture are grouped until [`MERGE_S`] without one);
//! - values that changed elsewhere (undo, keyframes, the Parameters rows) go back to the editor.
//!
//! A window closes with its effect (removed, or undone), its project, or its sequence.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use filmcraft_project::plugin::{PluginParam, PluginParamKind};
use filmcraft_project::{ClipId, EffectInstance, ItemId, ParamValue, TrackId};
use filmcraft_render::plugins::{EditorEvents, EditorWindow};
use serde_json::{Value, json};

use super::audio_fx_editor::FxTarget;
use crate::FilmcraftApp;
use crate::panels::effect_controls::rows::effect_text;

/// How long values without a gesture stay one undo step, in seconds since the last one.
const MERGE_S: f64 = 0.5;

/// What the editor told, in order.
enum Told {
    Begin(usize),
    Value(usize, f64),
    End(usize),
    Closed,
    Sync(usize, f64),
}

/// The [`EditorEvents`] of one window: queues what it is told and wakes the app.
struct Queue {
    told: Mutex<Vec<Told>>,
    ctx: egui::Context,
}

impl Queue {
    fn push(&self, told: Told) {
        self.told.lock().unwrap_or_else(|e| e.into_inner()).push(told);
        self.ctx.request_repaint();
    }
}

impl EditorEvents for Queue {
    fn begin(&self, index: usize) {
        self.push(Told::Begin(index));
    }
    fn value(&self, index: usize, value: f64) {
        self.push(Told::Value(index, value));
    }
    fn end(&self, index: usize) {
        self.push(Told::End(index));
    }
    fn closed(&self) {
        self.push(Told::Closed);
    }
    fn sync(&self, index: usize, value: f64) {
        self.push(Told::Sync(index, value));
    }
}

/// One open editor window and the effect it edits.
struct Editor {
    /// Numbers the window's undo merge keys.
    id: u64,
    document: u64,
    sequence: ItemId,
    target: FxTarget,
    effect: String,
    /// The chain as last seen: how the edited instance is found again when effects are added,
    /// removed or moved around it.
    chain: Vec<EffectInstance>,
    /// Per parameter index of the scanned plug-in: how project and plug-in values convert (the
    /// project's saved copy of the parameter when it has one, as the renderer reads it).
    params: Vec<PluginParam>,
    /// Per parameter index, the plug-in value the editor shows as far as is known: a project value
    /// is sent only when it differs, so the editor's own edits are not sent back to it.
    known: Vec<Option<f64>>,
    /// Parameters with an open gesture, and those sending values without one (and when they last did).
    held: BTreeSet<usize>,
    loose: BTreeMap<usize, f64>,
    /// An insert's lanes touched in this gesture, released when it ends.
    touched: BTreeSet<String>,
    /// Whether this gesture has made its first edit (which begins its undo step).
    begun: bool,
    gesture: u64,
    window: Box<dyn EditorWindow>,
    events: Arc<Queue>,
}

/// The editor windows the app has open.
#[derive(Default)]
pub(crate) struct Editors {
    open: Vec<Editor>,
    next_id: u64,
}

/// Why `effect`'s own editor cannot be opened, `None` when it can.
pub(crate) fn unavailable(effect: &str) -> Option<String> {
    let host = filmcraft_render::plugins::host();
    let scanned = filmcraft_project::plugin::scanned_descriptor(effect);
    if host.zip(scanned).is_some_and(|(h, d)| h.has_editor(&d)) {
        return None;
    }
    let why = if cfg!(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")) {
        tl!("Plug-in editor windows are not supported on this system yet")
    } else if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        tl!("Plug-in editor windows need an X11 display (XWayland under Wayland)")
    } else {
        tl!("This plug-in has no editor FilmCraft can open")
    };
    Some(why.to_owned())
}

fn chain(app: &FilmcraftApp, target: &FxTarget) -> Option<Vec<EffectInstance>> {
    let seq = app.session.active_sequence()?;
    match target {
        FxTarget::Clip { clip, .. } => Some(seq.find_item(ClipId(*clip))?.1.effects.clone()),
        FxTarget::Insert { strip, .. } => Some(seq.strip(TrackId(*strip))?.effects.clone()),
    }
}

fn slot_of(target: &FxTarget) -> usize {
    match target {
        FxTarget::Clip { index, .. } => *index,
        FxTarget::Insert { slot, .. } => *slot,
    }
}

fn set_slot(target: &mut FxTarget, at: usize) {
    match target {
        FxTarget::Clip { index, .. } => *index = at,
        FxTarget::Insert { slot, .. } => *slot = at,
    }
}

/// Opens `target`'s plug-in editor, or raises the one it already has.
pub(crate) fn open(app: &mut FilmcraftApp, ctx: &egui::Context, target: &FxTarget) {
    if let Err(why) = try_open(app, ctx, target) {
        app.ui.status = tlf!("Could not open the plug-in editor: {why}", why);
    }
}

fn try_open(app: &mut FilmcraftApp, ctx: &egui::Context, target: &FxTarget) -> Result<(), String> {
    let sequence = app.session.state.active_sequence.ok_or_else(|| tl!("No sequence is open").to_owned())?;
    let document = app.session.document_epoch;
    if let Some(e) = app.plugin_editors.open.iter_mut().find(|e| e.document == document && e.sequence == sequence && e.target == *target) {
        e.window.raise();
        return Ok(());
    }
    let (inst, mt, place) = super::audio_fx_editor::resolve(app, target).ok_or_else(|| tl!("The effect is gone").to_owned())?;
    let host = filmcraft_render::plugins::host().ok_or_else(|| tl!("Plug-ins cannot be hosted in this build").to_owned())?;
    let descriptor =
        filmcraft_project::plugin::scanned_descriptor(&inst.effect).ok_or_else(|| tl!("The plug-in is not in your scanned plug-ins").to_owned())?;
    let saved = filmcraft_render::plugins::saved_descriptor(&inst);
    let params: Vec<PluginParam> = descriptor.params.iter().map(|p| saved.and_then(|s| s.param(&p.id)).cloned().unwrap_or_else(|| p.clone())).collect();
    let values: Vec<f64> =
        params.iter().zip(&descriptor.params).map(|(p, scanned)| inst.params.get(&p.id).map_or(scanned.default, |v| p.plain(v.scalar_at(mt)))).collect();
    let effects = chain(app, target).ok_or_else(|| tl!("The effect is gone").to_owned())?;
    let name = inst.def().map_or_else(|| inst.effect.clone(), |d| effect_text(&inst.effect, d.name));
    let events = Arc::new(Queue { told: Mutex::default(), ctx: ctx.clone() });
    let window = host.open_editor(&descriptor, &format!("{name} - {place}"), &values, events.clone())?;
    app.plugin_editors.next_id += 1;
    app.plugin_editors.open.push(Editor {
        id: app.plugin_editors.next_id,
        document,
        sequence,
        target: target.clone(),
        effect: inst.effect.clone(),
        chain: effects,
        params,
        known: values.into_iter().map(Some).collect(),
        held: BTreeSet::new(),
        loose: BTreeMap::new(),
        touched: BTreeSet::new(),
        begun: false,
        gesture: 0,
        window,
        events,
    });
    Ok(())
}

impl Editor {
    /// Finds the edited instance again in `effects`; false when it is gone.
    fn follow(&mut self, effects: &[EffectInstance]) -> bool {
        let slot = slot_of(&self.target);
        if effects != self.chain.as_slice() {
            let Some(found) = moved_to(&self.chain, effects, slot) else { return false };
            set_slot(&mut self.target, found);
            self.chain = effects.to_vec();
        }
        effects.get(slot_of(&self.target)).is_some_and(|e| e.effect == self.effect)
    }

    /// Renames this gesture's lanes to the slot the insert moved to from `from`. The engine moved
    /// their holds and recorded samples with the insert.
    fn move_lanes(&mut self, from: usize) {
        let FxTarget::Insert { slot, .. } = self.target else { return };
        if from == slot {
            return;
        }
        let old = format!("fx.{from}.");
        self.touched = std::mem::take(&mut self.touched)
            .into_iter()
            .map(|lane| match lane.strip_prefix(&old) {
                Some(id) => format!("fx.{slot}.{id}"),
                None => lane,
            })
            .collect();
    }

    /// Lets go, without writing, what this gesture still holds: the engine dropped the holds of
    /// an insert that left and renamed those of one that moved, which may be a twin of it.
    fn cancel_holds(&mut self, app: &mut FilmcraftApp) {
        let touched = std::mem::take(&mut self.touched);
        let FxTarget::Insert { strip, .. } = self.target else { return };
        let Some(effects) = chain(app, &self.target) else { return };
        for lane in &touched {
            let Some((_, param)) = lane.strip_prefix("fx.").and_then(|rest| rest.split_once('.')) else { continue };
            for (slot, _) in effects.iter().enumerate().filter(|(_, e)| e.effect == self.effect) {
                let lane = format!("fx.{slot}.{param}");
                if app.session.previews.live.get(TrackId(strip), &lane).is_some()
                    && let Err(e) = app.session.execute("mixer.release", json!({"strip": strip, "lane": lane, "cancel": true}))
                {
                    app.ui.status = e.to_string();
                }
            }
        }
    }

    fn idle(&self) -> bool {
        self.held.is_empty() && self.loose.is_empty()
    }

    /// Ends the gesture's undo step: an insert's touched lanes are let go (one step together).
    fn finish(&mut self, app: &mut FilmcraftApp) {
        let touched = std::mem::take(&mut self.touched);
        if let FxTarget::Insert { strip, .. } = self.target
            && !touched.is_empty()
        {
            let done = app.session.edit_group("Track Mixer Adjust", |s| {
                for lane in &touched {
                    s.execute("mixer.release", json!({"strip": strip, "lane": lane}))?;
                }
                Ok(())
            });
            if let Err(e) = done {
                app.ui.status = e.to_string();
            }
        }
        self.begun = false;
        self.gesture += 1;
    }

    /// The effect left: its touched lanes are dropped, not committed to whatever took its slot.
    fn abandon(&mut self, app: &mut FilmcraftApp) {
        if let FxTarget::Insert { strip, .. } = self.target {
            for lane in std::mem::take(&mut self.touched) {
                app.session.previews.live.clear(TrackId(strip), &lane);
            }
        }
    }

    /// Sends one value of the editor to the project.
    fn edit(&mut self, app: &mut FilmcraftApp, index: usize, plain: f64, record: bool) {
        if !plain.is_finite() {
            return;
        }
        let Some(param) = self.params.get(index) else { return };
        let value = param.project_value(plain);
        let number = matches!(param.kind, PluginParamKind::Number { .. });
        // what the project will hold, in the editor's units: the echo is not sent back, and a
        // refused edit leaves the project different, so the editor is told what it kept
        let held = match value {
            ParamValue::Float(v) => v,
            ParamValue::Bool(b) => f64::from(u8::from(b)),
            ParamValue::Choice(c) => f64::from(c),
            _ => return,
        };
        if let Some(k) = self.known.get_mut(index) {
            *k = Some(param.plain(held));
        }
        let json_value = match value {
            ParamValue::Float(v) => json!(v),
            ParamValue::Bool(b) => json!(b),
            ParamValue::Choice(c) => json!(c),
            _ => return,
        };
        let id = param.id.clone();
        let merge = format!("pluginEditor:{}:{}", self.id, self.gesture);
        let begin = !self.begun;
        let (command, args): (&str, Value) = match self.target {
            FxTarget::Clip { clip, index: at } => {
                ("effects.setParam", json!({"clip": clip, "effect": at, "param": id, "value": json_value, "merge": merge, "begin": begin}))
            }
            // an insert's numbers go through its mixer lane, as the Track Fx Editor's do
            FxTarget::Insert { strip, slot } if number && record => {
                let lane = format!("fx.{slot}.{id}");
                self.touched.insert(lane.clone());
                ("mixer.touch", json!({"strip": strip, "lane": lane, "value": held}))
            }
            FxTarget::Insert { strip, slot } => {
                ("mixer.setInsert", json!({"strip": strip, "slot": slot, "params": {id: json_value}, "merge": merge, "begin": begin}))
            }
        };
        if command != "mixer.touch" {
            self.begun = true;
        }
        if let Err(e) = app.session.execute(command, args) {
            app.ui.status = e.to_string();
        }
    }

    /// Whether `plain` is the value the editor was last known to show, within `f32` precision
    /// (plug-ins keep and report their values in `f32`).
    fn shows(&self, index: usize, plain: f64) -> bool {
        self.known.get(index).copied().flatten().is_some_and(|k| (k - plain).abs() <= 1e-6 * k.abs().max(plain.abs()))
    }

    /// Handles what the editor told; false when it closed.
    fn take(&mut self, app: &mut FilmcraftApp, now: f64) -> bool {
        let told = std::mem::take(&mut *self.events.told.lock().unwrap_or_else(|e| e.into_inner()));
        for told in told {
            match told {
                Told::Begin(i) => {
                    // a gesture of its own: values sent before it without one are their own step
                    if self.held.is_empty() && !self.loose.is_empty() {
                        self.loose.clear();
                        self.finish(app);
                    }
                    self.loose.remove(&i);
                    self.held.insert(i);
                }
                Told::Value(i, v) => {
                    // a UI whose widgets report what they are told: not an edit
                    if !self.held.contains(&i) && self.shows(i, v) {
                        continue;
                    }
                    self.edit(app, i, v, true);
                    if !self.held.contains(&i) {
                        self.loose.insert(i, now);
                    }
                }
                Told::Sync(i, v) => {
                    // a keyframed clip value stays with its keyframes (writing one would record)
                    let keyframed = matches!(self.target, FxTarget::Clip { .. })
                        && self
                            .params
                            .get(i)
                            .is_some_and(|p| self.chain.get(slot_of(&self.target)).and_then(|e| e.params.get(&p.id)).is_some_and(|p| p.is_animated()));
                    if keyframed {
                        if let Some(k) = self.known.get_mut(i) {
                            *k = None;
                        }
                    } else if !self.shows(i, v) {
                        self.edit(app, i, v, false);
                        self.loose.insert(i, now);
                    }
                }
                Told::End(i) => {
                    if self.held.remove(&i) && self.idle() {
                        self.finish(app);
                    }
                }
                Told::Closed => return false,
            }
        }
        true
    }

    /// Ends the gesture of values that stopped coming.
    fn expire(&mut self, app: &mut FilmcraftApp, now: f64) {
        if self.loose.is_empty() {
            return;
        }
        self.loose.retain(|_, at| now - *at < MERGE_S);
        if self.idle() {
            self.finish(app);
        }
    }

    /// Sends the editor the project values it does not show yet.
    fn push(&mut self, app: &FilmcraftApp) {
        let Some((inst, mt, _)) = super::audio_fx_editor::resolve(app, &self.target) else { return };
        for (index, param) in self.params.iter().enumerate() {
            if self.held.contains(&index) || self.loose.contains_key(&index) {
                continue;
            }
            let Some(p) = inst.params.get(&param.id) else { continue };
            let held = match self.target {
                FxTarget::Insert { strip, slot } => app.session.previews.live.get(TrackId(strip), &format!("fx.{slot}.{}", param.id)).map(|h| h.value),
                FxTarget::Clip { .. } => None,
            };
            let plain = param.plain(held.unwrap_or_else(|| p.scalar_at(mt)));
            let Some(known) = self.known.get_mut(index) else { continue };
            if known.is_none_or(|k| (k - plain).abs() > 1e-9) {
                *known = Some(plain);
                self.window.set_param(index, plain);
            }
        }
    }
}

/// Where the instance at `slot` of `old` is in `new`; `None` when it is gone (or cannot be told
/// from another like it that was removed).
fn moved_to(old: &[EffectInstance], new: &[EffectInstance], slot: usize) -> Option<usize> {
    let was = old.get(slot)?;
    let same_id = |e: &EffectInstance| e.effect == was.effect;
    if old.len() == new.len() {
        if new.get(slot) == Some(was) {
            return Some(slot);
        }
        // moved, as it was
        let mut moved = (0..new.len()).filter(|&i| new.get(i) == Some(was) && old.get(i) != Some(was));
        if let (Some(at), None) = (moved.next(), moved.next()) {
            return Some(at);
        }
        // edited where it is
        return new.get(slot).filter(|e| same_id(e)).map(|_| slot);
    }
    // one of several identical ones is gone: which one cannot be told
    let copies = |chain: &[EffectInstance]| chain.iter().filter(|e| *e == was).count();
    if copies(old) > 1 && copies(new) < copies(old) {
        return None;
    }
    // effects added or removed: those before and after the change keep their order
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count().min(old.len().min(new.len()).saturating_sub(prefix));
    if slot < prefix {
        return Some(slot);
    }
    if slot >= old.len() - suffix {
        return (slot + new.len()).checked_sub(old.len());
    }
    let mut equal = (0..new.len()).filter(|&i| new.get(i) == Some(was));
    if let (Some(at), None) = (equal.next(), equal.next()) {
        return Some(at);
    }
    let ordinal = old.iter().take(slot).filter(|e| same_id(e)).count();
    let count = old.iter().filter(|e| same_id(e)).count();
    let same: Vec<usize> = new.iter().enumerate().filter(|(_, e)| same_id(e)).map(|(i, _)| i).collect();
    (same.len() == count).then(|| same.get(ordinal).copied()).flatten()
}

/// Every logic pass, hidden ones too (an editor stays up while the main window is minimized):
/// takes what the open editors told, sends them what changed elsewhere and closes those whose
/// effect left. `now` is the logic clock.
pub(crate) fn poll(app: &mut FilmcraftApp, ctx: &egui::Context, now: f64) {
    if app.plugin_editors.open.is_empty() {
        return;
    }
    let mut editors = std::mem::take(&mut app.plugin_editors.open);
    // first every window follows its effect, under the lane names of its new slot
    editors.retain_mut(|e| {
        if e.document != app.session.document_epoch || !app.project_open() {
            return false;
        }
        let from = slot_of(&e.target);
        if app.session.state.active_sequence != Some(e.sequence) {
            e.abandon(app);
            return false;
        }
        if !chain(app, &e.target).is_some_and(|effects| e.follow(&effects)) {
            // its insert left, or cannot be told from a twin that did
            e.cancel_holds(app);
            return false;
        }
        e.move_lanes(from);
        true
    });
    editors.retain_mut(|e| {
        let open = e.take(app, now);
        if open && e.window.is_open() {
            e.expire(app, now);
            e.push(app);
            true
        } else {
            e.finish(app);
            false
        }
    });
    if editors.iter().any(|e| !e.loose.is_empty()) {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(MERGE_S));
    }
    editors.append(&mut app.plugin_editors.open);
    app.plugin_editors.open = editors;
}
