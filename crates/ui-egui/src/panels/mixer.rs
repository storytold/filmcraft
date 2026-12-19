//! Audio Track Mixer and Audio Clip Mixer.
//!
//! Track Mixer strips (audio tracks, submixes, Mix): effect and send slots (behind the ▸
//! disclosure), input mapping, output assignment, pan knob, automation mode, M / S / R, fader with
//! a dB scale, stereo meters fed by the playing mix, the fader value and the strip name. Every
//! control goes through `mixer.*` commands: fader and knob drags are `mixer.touch` while held and
//! `mixer.release` when let go, so they are heard live during playback and recorded as automation
//! in Latch / Touch / Write mode.
//!
//! Automation ids: `mixer.<A1|S1|Mix>.<fader|value|pan|panValue|mode|mute|solo|record|output|input|
//! fx.<slot>|send.<slot>|meter|name>`, popup entries below them (`mixer.A1.mode.Touch`…), the
//! effects disclosure `mixer.showEffects`, and the footer transport `mixer.transport.<command>`.
//! The Clip Mixer uses `clipMixer.A1.<fader|value|pan|mute|solo|keyframe|mode>`.
//!
//! Strips feeding a 5.1 submix or Mix show the 5.1 panner instead of the pan knob: a puck in the
//! listening square (`mixer.A1.pan51`, drag; double-click: front centre) with Center % and LFE
//! controls (`mixer.A1.pan51.center`, `mixer.A1.pan51.lfe`). Meters show one bar per channel
//! (six for 5.1 strips). The gutter's menu (`mixer.menu`, under the effects disclosure) offers
//! `mixer.showHideTracks` and `mixer.meterInputOnly`; the popover hanging from it has a `mixer.showHide.<A1|S1>`
//! control per strip.

use filmcraft_engine::mixer::strip_label;
use filmcraft_project::mixer::{
    FADER_MAX_DB, FADER_MIN_DB, LANE_MUTE, LANE_PAN, LANE_PAN51_CENTER, LANE_PAN51_LFE, LANE_PAN51_X, LANE_PAN51_Y, LANE_VOLUME, MASTER_STRIP,
};
use filmcraft_project::{AutomationMode, InputMap, Sequence, Track, TrackId};
use filmcraft_time::format_time;
use serde_json::{Value, json};

use crate::FilmcraftApp;

pub(crate) mod show_hide;

// ------------------------------------------------------------------------------------- fader law

/// Fader taper: (dB, position 0 … 1). Our own law: most of the travel around unity gain.
const TAPER: [(f64, f64); 10] =
    [(-96.0, 0.0), (-60.0, 0.05), (-40.0, 0.14), (-30.0, 0.24), (-20.0, 0.38), (-12.0, 0.52), (-6.0, 0.64), (0.0, 0.76), (6.0, 0.88), (15.0, 1.0)];
/// The fader law as the framework's slider scale.
pub(crate) const FADER_SCALE: craft::ui::value_drag::SliderScale = craft::ui::value_drag::SliderScale::Table(&TAPER);
/// The fader's range in dB.
pub(crate) const FADER_RANGE: std::ops::RangeInclusive<f64> = std::ops::RangeInclusive::new(FADER_MIN_DB, FADER_MAX_DB);
/// Labels on the fader scale.
const FADER_MARKS: [f64; 10] = [15.0, 6.0, 0.0, -6.0, -12.0, -20.0, -30.0, -40.0, -60.0, -96.0];
/// The marks drawn thin on the fader scale.
const FADER_THIN_MARKS: [f64; 5] = [15.0, 0.0, -12.0, -30.0, -96.0];
/// The meter bridge's scale: production's 0 to −54 dB beside the bars, every 6 dB where they are tall, else every 18.
const METER_SCALE_STEPS: [f32; 2] = [6.0, 18.0];

/// The meter bridge's dB scale.
fn meter_scale() -> craft::audio::ui::meter::MeterScale {
    use craft::audio::ui::meter::{MeterScale, ScaleSide};
    MeterScale { range: -60.0..=0.0, steps: &METER_SCALE_STEPS, side: ScaleSide::End }
}

/// What a level at the fader's floor reads: the one floor label of the fader, its field and the send slots.
pub(crate) const FLOOR_LABEL: &str = "−∞";

/// A level in dB as text: the floor label at the floor, else one decimal.
fn db_text(db: f64) -> String {
    if db <= FADER_MIN_DB { FLOOR_LABEL.to_owned() } else { format!("{db:.1}") }
}

/// The volume fader of a track's strip: its scale headed by its unit.
fn fader<'a>(label: &'static str, value: f64, key: String) -> craft::audio::ui::controls::Fader<'a> {
    bare_fader(label, value, key).unit("dB".into())
}

/// The volume fader of a strip, its scale with no unit over it: a clip's, as production's Clip Mixer drew it, its scale
/// running the height of the meter beside it.
fn bare_fader<'a>(label: &'static str, value: f64, key: String) -> craft::audio::ui::controls::Fader<'a> {
    use craft::ui::contract::Bind;
    craft::audio::ui::controls::Fader::new(label, Bind::given(value), FADER_RANGE)
        .scale(FADER_SCALE)
        .marks(FADER_MARKS.to_vec())
        .thin_marks(FADER_THIN_MARKS.to_vec())
        .floor_text(FLOOR_LABEL.into())
        .reset(0.0)
        .automation_key(key)
}

/// The volume value field of a strip, track or clip.
fn volume_field<'a>(label: &'static str, value: f64, key: String) -> craft::ui::text::NumberField<'a, f64> {
    use craft::ui::contract::{Bind, Props as _};
    use craft::ui::text::{FieldLook, NumberField};
    NumberField::named(label, Bind::given(value)).range(FADER_RANGE).floor_text(FLOOR_LABEL).look(FieldLook::Inline).step(0.1).automation_key(key)
}

/// One effect of a pass, run in order after the row.
enum Act {
    Command(String, Value),
    Apply(Box<dyn FnOnce(&mut FilmcraftApp)>),
}

/// The effects a mixer pass queues: the controls push them while the row is drawn, and one
/// dispatch runs them after it, whichever mixer drew them.
#[derive(Default)]
struct Actions(Vec<Act>);

impl Actions {
    fn cmd(&mut self, id: &str, p: Value) {
        self.0.push(Act::Command(id.to_string(), p));
    }

    /// Records the undo mark of a gesture event at this point of the queue (`value_edit::track`).
    fn track<V: Clone + 'static>(&mut self, event: &craft::behavior::EditEvent<V>) {
        let event = event.clone();
        self.apply(move |app| crate::value_edit::track(app, &event));
    }

    /// Runs `commands` as one undo step labelled `label`: the lanes of one control that are edited together.
    fn group(&mut self, label: &'static str, commands: Vec<(&'static str, Value)>) {
        self.apply(move |app| {
            let result = app.session.edit_group(label, |session| {
                for (id, params) in commands {
                    session.execute(id, params)?;
                }
                Ok(())
            });
            if let Err(e) = result {
                app.ui.status = e.to_string();
            }
        });
    }

    fn apply(&mut self, run: impl FnOnce(&mut FilmcraftApp) + 'static) {
        self.0.push(Act::Apply(Box::new(run)));
    }
}

struct Ctx<'a> {
    seq: &'a Sequence,
    now: filmcraft_time::Tick,
    recording: bool,
    slot_height: f32,
    slot_height_shrank: bool,
    slot_scroll: f32,
    slot_scroll_limit: Option<f32>,
    slot_reveal: Option<SlotReveal>,
    previous_focused_slot: Option<egui::Id>,
    focused_slot: Option<egui::Id>,
    slot_scroll_request: Option<f32>,
    acts: Actions,
}

struct SlotReveal {
    minimum: f32,
    maximum: f32,
    spacing: f32,
}

impl SlotReveal {
    fn bounded(self, limit: f32) -> Self {
        Self {
            minimum: self.minimum.clamp(0.0, limit),
            // Prefer the bottom edge when the viewport cannot fit the entire slot.
            maximum: self.maximum.max(self.minimum).clamp(0.0, limit),
            spacing: self.spacing,
        }
    }

    fn scroll(self, offset: f32) -> f32 {
        if offset < self.minimum {
            (self.minimum + self.spacing).min(self.maximum)
        } else if offset > self.maximum {
            (self.maximum - self.spacing).max(self.minimum)
        } else {
            offset
        }
    }
}

impl Ctx<'_> {
    fn cmd(&mut self, id: &str, p: Value) {
        self.acts.cmd(id, p);
    }
}

/// The value a control shows: a held override, else the automation (or static value) at the playhead.
fn shown(app: &FilmcraftApp, tr: &Track, lane: &str, now: filmcraft_time::Tick) -> f64 {
    app.session.previews.live.get(tr.id, lane).map(|o| o.value).unwrap_or_else(|| tr.lane_value(lane, now))
}

/// The DSP-backed audio effects that can go in an insert slot.
fn insert_effects() -> Vec<&'static filmcraft_project::EffectDef> {
    filmcraft_project::effect_defs()
        .iter()
        .filter(|d| d.kind == filmcraft_project::EffectKind::Audio && !d.intrinsic && filmcraft_render::audio_fx::supported(d.id))
        .collect()
}

/// Submixes a strip may route to (all of them for tracks; only later ones for submixes).
fn targets(seq: &Sequence, id: TrackId) -> Vec<&Track> {
    let me = seq.submix_tracks.iter().position(|t| t.id == id);
    seq.submix_tracks.iter().enumerate().filter(|(i, _)| me.is_none_or(|m| *i > m)).map(|(_, t)| t).collect()
}

// ------------------------------------------------------------------------------------- track mixer

/// Meter Input(s) Only (`mixer.meterInputOnly`, `{"on":bool?}`): sets the option, or toggles it
/// without `on`. Parameters that are neither an object nor null are an error.
pub(crate) fn set_meter_input_only(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    if !params.is_object() && !params.is_null() {
        return Err("command parameters must be an object".into());
    }
    let on = match params.get("on") {
        None | Some(Value::Null) => !app.ui.mixer_meter_input_only,
        Some(v) => v.as_bool().ok_or("`on` must be true or false")?,
    };
    app.ui.mixer_meter_input_only = on;
    Ok(json!({"meterInputOnly": on}))
}

pub(crate) fn track_mixer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::audio::ui::mixer::StripRow;
    use craft::behavior::IconId;
    use craft::ui::buttons::IconButton;
    use craft::ui::contract::{Props as _, Scroll, Show as _, ShowContainer as _, Trigger};
    use craft::ui::layout_components::{Row, Stack};
    use craft::ui::menu::{Menu, MenuItem};
    use std::cell::RefCell;

    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        super::empty_state(tl!("(no sequence)")).show(ui);
        return;
    };
    // Reserve room for routing, the fader and meter before giving the slot rack space.
    let slot_height = (ui.available_height() - 250.0).clamp(60.0, 160.0);
    let scroll_id = egui::Id::unique("mixer.sharedSlotScroll");
    let previous = ui.ctx().data(|data| data.get_temp::<(f32, f32, Option<egui::Id>)>(scroll_id).unwrap_or((0.0, slot_height, None)));
    let (slot_scroll, previous_height, previous_focused_slot) = previous;
    let mut cx = Ctx {
        seq,
        now: app.session.playhead(),
        recording: app.session.mixrec.active(),
        slot_height,
        slot_height_shrank: slot_height < previous_height,
        slot_scroll,
        slot_scroll_limit: None,
        slot_reveal: None,
        previous_focused_slot,
        focused_slot: None,
        slot_scroll_request: None,
        acts: Actions::default(),
    };
    let ids: Vec<u64> = seq.strip_ids().into_iter().filter(|id| !app.ui.mixer_hidden.contains(&id.0)).map(|id| id.0).collect();
    let state = RefCell::new((app, &mut cx));
    Stack::new()
        .fill()
        .footer(|ui, _| {
            let mut state = state.borrow_mut();
            let (app, cx) = &mut *state;
            transport(app, ui, cx);
        })
        .show(ui, |ui, _| {
            Row::new().fill().show(ui, |ui, _| {
                // The gutter: the effects disclosure over the mixer's own menu (Show/Hide Tracks, Meter Input(s) Only).
                Stack::new().show(ui, |ui, _| {
                    let mut state = state.borrow_mut();
                    let open = state.0.ui.mixer_fx_open;
                    use craft::ui::controls::disclosure::DisclosureGlyph;
                    let toggle = craft::ui::buttons::Button::new(tl!("Effects & Sends"))
                        .trailing_icon(if open { DisclosureGlyph::dropdown() } else { DisclosureGlyph::submenu() })
                        .expanded(open)
                        .automation_key("mixer.showEffects")
                        .show(ui);
                    if toggle.clicked() {
                        state.0.ui.mixer_fx_open = !open;
                    }
                    let opener = IconButton::new(IconId::new("menu")).label("Audio Track Mixer menu").automation_key("mixer.menu").show(ui);
                    Menu::new("Audio Track Mixer menu").opened_by(&opener, Trigger::Click).show(ui, |ui, _| {
                        MenuItem::command("mixer.showHideTracks").automation_key("mixer.menu.showHide").show(ui);
                        MenuItem::command("mixer.meterInputOnly").automation_key("mixer.menu.meterInputOnly").show(ui);
                    });
                    show_hide::popover(state.0, ui, &opener);
                });
                Stack::new().fill().scroll(Scroll::both()).show(ui, |ui, _| {
                    StripRow::new("Track Mixer").show(ui, &ids, |ui, index| {
                        let mut state = state.borrow_mut();
                        let (app, cx) = &mut *state;
                        strip(app, ui, cx, TrackId(ids[index]));
                    });
                });
            });
        });
    let (app, cx) = state.into_inner();
    // A taller mixer can shrink every rack's scroll range. Bound the saved position
    // after all strips have been measured, so a shorter rack cannot reset its peers.
    let requested_scroll = cx.slot_scroll_request.unwrap_or(slot_scroll);
    let next_scroll = cx.slot_scroll_limit.map_or(requested_scroll, |limit| requested_scroll.min(limit));
    // Apply focus visibility once, after every rack has had a chance to accept its input.
    let next_scroll = cx.slot_reveal.take().map_or(next_scroll, |reveal| reveal.scroll(next_scroll));
    let next = (next_scroll, slot_height, cx.focused_slot);
    if cx.slot_scroll_limit.is_some() && next != previous {
        ui.ctx().data_mut(|data| data.insert_temp(scroll_id, next));
    }
    if next_scroll != slot_scroll || cx.slot_scroll_request.is_some() {
        // Input may have moved a rack's local scrollbar even if the shared
        // offset stays put to keep a newly focused row visible.
        ui.ctx().request_repaint();
    }
    run_actions(app, ui.ctx(), std::mem::take(&mut cx.acts));
}

fn run_actions(app: &mut FilmcraftApp, ctx: &egui::Context, acts: Actions) {
    for act in acts.0 {
        let (id, p) = match act {
            Act::Command(id, p) => (id, p),
            Act::Apply(run) => {
                run(app);
                continue;
            }
        };
        let r = if filmcraft_engine::find_command(&id).is_some() {
            app.session.execute(&id, p).map(|_| ()).map_err(|e| e.to_string())
        } else {
            crate::menus::invoke(app, ctx, &id, p).map(|_| ())
        };
        if let Err(e) = r {
            app.ui.status = e;
        }
    }
}

fn mixer_slots(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx<'_>, id: TrackId) {
    use craft::ui::contract::{Gap, Show as _, ShowContainer as _};
    use craft::ui::layout_components::Stack;

    if !app.ui.mixer_fx_open {
        return;
    }
    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|track| track.into_owned()) else { return };
    let key = format!("mixer.{}", strip_label(seq, id));
    // Scroll the rack itself so expanding it never pushes the fader out of the strip.
    let height = cx.slot_height;
    let offset = cx.slot_scroll;
    let previous_reveal = cx.slot_reveal.take();
    let rack = egui::ScrollArea::vertical()
        .id_salt(("mixer.slotRack", id.0))
        .vertical_scroll_offset(offset)
        .max_height(height)
        .min_scrolled_height(height)
        .animated(false)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            Stack::new().fill_width().gap(Gap::Section).show(ui, |ui, _| {
                Stack::new().fill_width().gap(Gap::Tight).show(ui, |ui, _| {
                    craft::ui::display::Text::new(tl!("Track Effects")).elide(craft::ui::display::Elide::End).show(ui);
                    inserts(app, ui, cx, id, &tr, &key);
                });
                Stack::new().fill_width().gap(Gap::Tight).show(ui, |ui, _| {
                    craft::ui::display::Text::new(if id == MASTER_STRIP { " " } else { tl!("Sends") }).elide(craft::ui::display::Elide::End).show(ui);
                    if id != MASTER_STRIP {
                        sends(ui, cx, id, &tr, &key);
                    } else {
                        for _ in 0..filmcraft_project::mixer::MAX_SENDS {
                            slot_space(ui);
                        }
                    }
                });
            });
        });
    let viewport = rack.inner_rect.intersect(ui.clip_rect());
    if viewport.is_positive() {
        crate::automation::access_region(ui, &format!("{key}.slotRack"), viewport, tl!("Track Effects and Sends"));
    }
    let max_offset = (rack.content_size.y - rack.inner_rect.height()).max(0.0);
    cx.slot_reveal = cx.slot_reveal.take().map(|reveal| reveal.bounded(max_offset)).or(previous_reveal);
    cx.slot_scroll_limit = Some(cx.slot_scroll_limit.unwrap_or_default().max(max_offset));
    let expected = offset.clamp(0.0, max_offset);
    let actual = rack.state.clamped_offset().y;
    if (actual - expected).abs() > f32::EPSILON {
        // Every rack draws at the same offset in this pass. Apply this rack's
        // input after drawing its peers. A passive clamp supplies no input.
        cx.slot_scroll_request = Some(actual.clamp(0.0, max_offset));
    }
}

/// An unavailable slot occupies the same row without creating a focusable control.
fn slot_space(ui: &mut egui::Ui) {
    // Craft's inline Rack button uses a caption line plus the tight gap,
    // with zero vertical padding (button.rs at the pinned Craft revision).
    let tokens = &craft::ui::runtime::env::Env::of(ui).tokens;
    let height = tokens.typography.get(craft::ui::style::TypeRole::Caption).line_height + tokens.space.gap.tight;
    let _ = ui.allocate_space(egui::vec2(0.0, height));
}

/// Reveal a newly focused slot, or keep it visible when a resize shortens the rack.
fn reveal_slot(ui: &egui::Ui, response: &egui::Response, cx: &mut Ctx<'_>) {
    if !response.has_focus() {
        return;
    }
    cx.focused_slot = Some(response.id);
    // Focus assigned after the previous draw already looks settled to egui on
    // entry to this pass. Compare with the slot the rack actually drew.
    if cx.focused_slot != cx.previous_focused_slot || cx.slot_height_shrank {
        let viewport = ui.clip_rect();
        cx.slot_reveal = Some(SlotReveal {
            minimum: cx.slot_scroll + (response.rect.bottom() - viewport.bottom()),
            maximum: cx.slot_scroll + (response.rect.top() - viewport.top()),
            spacing: ui.spacing().item_spacing.y,
        });
    }
}

/// A strip's slot: a small strip-wide closed dropdown naming what the slot holds, with the menu arrow at its end. An
/// The next empty slot names the add action.
fn slot_button<'a>(name: String, empty: bool, key: String) -> craft::ui::buttons::Button<'a> {
    use craft::theme::ControlSize;
    use craft::ui::buttons::{Button, ButtonFrame};
    use craft::ui::contract::{PopupKind, Props as _, Sizing};
    use craft::ui::controls::disclosure::DisclosureGlyph;
    use craft::ui::primitives::HAlign;
    // Only the next empty slot is shown; later slots reserve space without controls.
    let name = if empty { if key.contains(".fx.") { tl!("Add Effect") } else { tl!("Add Send") }.to_owned() } else { name };
    Button::new(name)
        .frame(ButtonFrame::Dropdown)
        .size(ControlSize::Sm)
        .sizing(Sizing::FillWidth)
        .align(HAlign::Start)
        .trailing_icon(DisclosureGlyph::menu_button())
        .popup(PopupKind::Menu)
        .automation_key(key)
}

/// A strip's effect slots: each opens the menu that adds, edits, bypasses or removes its effect.
fn inserts(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx<'_>, id: TrackId, tr: &Track, key: &str) {
    use craft::ui::contract::Trigger;
    use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
    use craft::ui::menu::{Menu, MenuItem};

    for slot in 0..filmcraft_project::mixer::MAX_INSERTS {
        if slot > tr.effects.len() {
            // Keep the send heading aligned across strips without exposing unavailable controls.
            slot_space(ui);
            continue;
        }
        let effect = tr.effects.get(slot);
        let slot_key = format!("{key}.fx.{slot}");
        let name = effect
            .map(|effect| format!("{}{}", if effect.post_fader { "> " } else { "" }, effect.def().map(|def| def.name).unwrap_or(&effect.effect)))
            .unwrap_or_else(|| tlf!("Effect slot {n}", n = slot + 1));
        // A bypassed effect stays in its slot and usable: its name reads in the faint ink (production's grey slot
        // text), and its description says why, so the ink is not the only signal.
        let mut slot_face = slot_button(name, effect.is_none(), slot_key.clone());
        if effect.is_some_and(|effect| !effect.enabled) {
            slot_face = slot_face.ink(craft::ui::style::TextInk::Dimmed).description(tl!("Bypassed"));
        }
        let opener = slot_face.show(ui);
        reveal_slot(ui, &opener.response, cx);
        if opener.clicks >= 2 && effect.is_some_and(|effect| super::audio_fx_editor::can_edit_insert(&effect.effect)) {
            super::audio_fx_editor::open(app, ui.ctx(), super::audio_fx_editor::FxTarget::Insert { strip: id.0, slot });
        }
        Menu::new(tl!("Effect slot")).opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| {
            if let Some(effect) = effect {
                if super::audio_fx_editor::can_edit_insert(&effect.effect)
                    && MenuItem::new(tl!("Edit…")).automation_key(format!("{slot_key}.edit")).show(ui).ran
                {
                    super::audio_fx_editor::open(app, ui.ctx(), super::audio_fx_editor::FxTarget::Insert { strip: id.0, slot });
                }
                if MenuItem::new(tl!("Bypass")).check(!effect.enabled).automation_key(format!("{slot_key}.bypass")).show(ui).ran {
                    cx.cmd("mixer.setInsert", json!({"strip": id.0, "slot": slot, "enabled": !effect.enabled}));
                }
                if MenuItem::new(tl!("Post-Fader")).check(effect.post_fader).automation_key(format!("{slot_key}.postFader")).show(ui).ran {
                    cx.cmd("mixer.setInsert", json!({"strip": id.0, "slot": slot, "postFader": !effect.post_fader}));
                }
                if MenuItem::new(tl!("Remove Effect")).automation_key(format!("{slot_key}.remove")).show(ui).ran {
                    cx.cmd("mixer.removeInsert", json!({"strip": id.0, "slot": slot}));
                }
            } else if slot == tr.effects.len() {
                let effects = insert_effects();
                let mut folders = Vec::new();
                for effect in &effects {
                    let folder = effect.category.get(1).copied().unwrap_or("");
                    if !folders.contains(&folder) {
                        folders.push(folder);
                    }
                }
                for folder in folders {
                    let mut items = |ui: &mut egui::Ui| {
                        for effect in effects.iter().filter(|effect| effect.category.get(1).copied().unwrap_or("") == folder) {
                            if MenuItem::new(craft::keymap::mnemonic::literal(effect.name)).automation_key(format!("{slot_key}.{}", effect.id)).show(ui).ran {
                                cx.cmd("mixer.addInsert", json!({"strip": id.0, "effect": effect.id}));
                            }
                        }
                    };
                    if folder.is_empty() {
                        items(ui);
                    } else {
                        Menu::submenu_row_keyed(ui, folder, format!("{slot_key}.folder.{folder}"), true, None, |ui, _| items(ui));
                    }
                }
            } else {
                MenuItem::new(tl!("Fill the slots above first")).enabled(false).show(ui);
            }
        });
    }
}

/// A strip's send slots: each opens the menu that adds a send or sets, mutes or removes it.
fn sends(ui: &mut egui::Ui, cx: &mut Ctx<'_>, id: TrackId, tr: &Track, key: &str) {
    use craft::ui::contract::Trigger;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
    use craft::ui::display::Divider;
    use craft::ui::form::{SliderField, SliderFieldLayout};
    use craft::ui::menu::{Menu, MenuItem};

    let seq = cx.seq;
    for slot in 0..filmcraft_project::mixer::MAX_SENDS {
        if slot > tr.mixer.sends.len() {
            slot_space(ui);
            continue;
        }
        let send = tr.mixer.sends.get(slot);
        let slot_key = format!("{key}.send.{slot}");
        let name = send
            .map(|send| format!("{}{} {}", if send.pre_fader { tl!("pre ") } else { "" }, strip_label(seq, send.target), db_text(send.level_db)))
            .unwrap_or_else(|| tlf!("Send slot {n}", n = slot + 1));
        let opener = slot_button(name, send.is_none(), slot_key.clone()).show(ui);
        reveal_slot(ui, &opener.response, cx);
        Menu::new(tl!("Send slot")).opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| {
            if let Some(send) = send {
                // The level's slider and its value in dB on one line, as production's menu wrote it.
                let level = SliderField::new(tl!("Send level"), Bind::given(send.level_db), FADER_RANGE)
                    .layout(SliderFieldLayout::Inline)
                    .unit("dB".to_owned())
                    .automation_key(format!("{slot_key}.level"))
                    .show(ui);
                if let Some(value) = level.value() {
                    cx.cmd("mixer.setSend", json!({"strip": id.0, "send": slot, "levelDb": value}));
                }
                if MenuItem::new(tl!("Pre-Fader")).check(send.pre_fader).automation_key(format!("{slot_key}.preFader")).show(ui).ran {
                    cx.cmd("mixer.setSend", json!({"strip": id.0, "send": slot, "preFader": !send.pre_fader}));
                }
                if MenuItem::new(tl!("Mute Send")).check(send.muted).automation_key(format!("{slot_key}.mute")).show(ui).ran {
                    cx.cmd("mixer.setSend", json!({"strip": id.0, "send": slot, "muted": !send.muted}));
                }
                Divider::horizontal().show(ui);
                if MenuItem::new(tl!("Remove Send")).automation_key(format!("{slot_key}.remove")).show(ui).ran {
                    cx.cmd("mixer.removeSend", json!({"strip": id.0, "send": slot}));
                }
            } else if slot == tr.mixer.sends.len() {
                for target in targets(seq, id) {
                    let label = strip_label(seq, target.id);
                    if MenuItem::new(craft::keymap::mnemonic::literal(&format!("{label} ({})", target.name)))
                        .automation_key(format!("{slot_key}.{label}"))
                        .show(ui)
                        .ran
                    {
                        cx.cmd("mixer.addSend", json!({"strip": id.0, "target": target.id.0}));
                    }
                }
                if seq.submix_tracks.iter().all(|submix| submix.id != id)
                    && MenuItem::new(tl!("New Submix")).automation_key(format!("{slot_key}.newSubmix")).show(ui).ran
                {
                    cx.cmd("mixer.addSubmix", json!({}));
                    cx.cmd("mixer.addSend", json!({"strip": id.0, "target": format!("S{}", seq.submix_tracks.len() + 1)}));
                }
            } else {
                MenuItem::new(tl!("Fill the slots above first")).enabled(false).show(ui);
            }
        });
    }
}

fn strip(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx<'_>, id: TrackId) {
    use craft::audio::ui::meter::{ChannelLevel, MeterBridge};
    use craft::audio::ui::mixer::{ChannelStrip, fader_meter};
    use craft::ui::buttons::{SwitchMeaning, ToggleButton};
    use craft::ui::contract::{Bind, Entry, Live, Props as _, Show as _};
    use craft::ui::pickers::Select;
    use std::cell::RefCell;

    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|track| track.into_owned()) else { return };
    let label = strip_label(seq, id);
    let key = format!("mixer.{label}");
    let master = id == MASTER_STRIP;
    let vol = shown(app, &tr, LANE_VOLUME, cx.now);
    let muted = shown(app, &tr, LANE_MUTE, cx.now) >= 0.5;
    let armed = seq.audio_tracks.iter().any(|track| track.id == id && track.mixer.record_arm);
    let mut levels = if app.ui.mixer_meter_input_only {
        if armed { super::meters::levels(app, super::meters::INPUT_METER).to_vec() } else { Vec::new() }
    } else {
        super::meters::levels(app, id.0).to_vec()
    };
    if levels.is_empty() {
        levels = vec![ChannelLevel { level: -90.0, peak: -90.0 }; filmcraft_render::mixer::width_of(tr.channels)];
    } else if master {
        // the Mix meter follows the Mix's channel layout, whatever width the last playback fed
        levels.resize(filmcraft_render::mixer::width_of(tr.channels), ChannelLevel { level: -90.0, peak: -90.0 });
    }
    // The mode's box shows its lane writing as the mix records (production's red edge).
    let live = if cx.recording && tr.mixer.mode.writes() { Live::Recording } else { Live::Idle };
    let state = RefCell::new((app, cx));
    ChannelStrip::new(label, if master { String::new() } else { tr.name.clone() })
        .slots(|ui, _| {
            let mut state = state.borrow_mut();
            let (app, cx) = &mut *state;
            mixer_slots(app, ui, cx, id);
        })
        .routing(|ui, _| {
            if master {
                return;
            }
            let inputs: Vec<_> = InputMap::ALL.iter().enumerate().map(|(i, map)| Entry::new(i as u32, map.label()).key(map.label())).collect();
            let input = InputMap::ALL.iter().position(|map| *map == tr.mixer.input_map).unwrap_or_default() as u32;
            if let Some(value) =
                Select::new("Input channel mapping", Bind::given(input), &inputs).automation_key(format!("{key}.input")).show(ui).value().copied()
                && let Some(map) = InputMap::ALL.get(value as usize)
            {
                state.borrow_mut().1.cmd("mixer.setStrip", json!({"strip": id.0, "inputMap": map.label()}));
            }
            let mut outputs = vec![Entry::new(MASTER_STRIP.0, "Mix").key("Mix")];
            for target in targets(seq, id) {
                outputs.push(Entry::new(target.id.0, target.name.clone()).key(strip_label(seq, target.id)));
            }
            let selected = tr.mixer.output.map_or(MASTER_STRIP.0, |output| output.0);
            if let Some(value) =
                Select::new("Track output assignment", Bind::given(selected), &outputs).automation_key(format!("{key}.output")).show(ui).value().copied()
            {
                let output = if value == MASTER_STRIP.0 { json!("Mix") } else { json!(value) };
                state.borrow_mut().1.cmd("mixer.setStrip", json!({"strip": id.0, "output": output}));
            }
        })
        .pan(|ui, _| {
            if master {
                return;
            }
            let mut state = state.borrow_mut();
            let (app, cx) = &mut *state;
            if seq.pans_51(id) {
                pan51_panner(app, ui, cx, &tr, &key, &json!(id.0));
            } else {
                pan_knob(app, ui, cx, id);
            }
        })
        .mode(|ui, _| {
            let entries: Vec<_> = AutomationMode::ALL.iter().enumerate().map(|(i, mode)| Entry::new(i as u32, mode.label()).key(mode.label())).collect();
            let current = AutomationMode::ALL.iter().position(|mode| *mode == tr.mixer.mode).unwrap_or_default() as u32;
            if let Some(index) =
                Select::new("Automation mode", Bind::given(current), &entries).live(live).automation_key(format!("{key}.mode")).show(ui).value().copied()
                && let Some(mode) = AutomationMode::ALL.get(index as usize)
            {
                state.borrow_mut().1.cmd("mixer.setStrip", json!({"strip": id.0, "mode": mode.label()}));
            }
        })
        .switches(|ui, _| {
            if master {
                return;
            }
            if let Some(value) = ToggleButton::new("M", Bind::given(muted))
                .spoken("Mute Track".into())
                .meaning(SwitchMeaning::Mute)
                .automation_key(format!("{key}.mute"))
                .show(ui)
                .value()
                .copied()
            {
                let mut state = state.borrow_mut();
                let (_, cx) = &mut *state;
                if cx.recording && tr.mixer.mode.writes() {
                    cx.cmd("mixer.touch", json!({"strip": id.0, "lane": LANE_MUTE, "value": if value {1.0} else {0.0}, "time": cx.now.0}));
                    cx.cmd("mixer.release", json!({"strip": id.0, "lane": LANE_MUTE, "time": cx.now.0}));
                } else {
                    cx.cmd("mixer.setStrip", json!({"strip": id.0, "muted": !tr.muted}));
                }
            }
            if let Some(value) = ToggleButton::new("S", Bind::given(tr.solo))
                .spoken("Solo Track".into())
                .meaning(SwitchMeaning::Solo)
                .automation_key(format!("{key}.solo"))
                .show(ui)
                .value()
                .copied()
            {
                state.borrow_mut().1.cmd("mixer.setStrip", json!({"strip": id.0, "solo": value}));
            }
            let submix = seq.submix_tracks.iter().any(|track| track.id == id);
            // A submix's third switch is Solo Safe, production's diamond glyph; a track's is the record arm's "R".
            let (part, field, on) = if submix { ("soloSafe", "soloSafe", tr.mixer.solo_safe) } else { ("record", "recordArm", tr.mixer.record_arm) };
            let third = if submix {
                ToggleButton::new("Solo Safe", Bind::given(on)).icon(craft::behavior::IconId::new("diamond")).icon_only()
            } else {
                ToggleButton::new("R", Bind::given(on)).spoken("Enable Track for Recording".into()).meaning(SwitchMeaning::Record)
            };
            let third = third.automation_key(format!("{key}.{part}"));
            if let Some(value) = third.show(ui).value().copied() {
                state.borrow_mut().1.cmd("mixer.setStrip", json!({"strip": id.0, (field): value}));
            }
        })
        .fader_meter(fader_meter(
            |ui| {
                let output = fader("Volume", vol, format!("{key}.fader")).show(ui);
                for event in &output.events {
                    let mut state = state.borrow_mut();
                    let (_, cx) = &mut *state;
                    track_edit(&mut cx.acts, id, LANE_VOLUME, cx.now, vol, event);
                }
            },
            |ui| {
                MeterBridge::new("Meter", &levels).scale(meter_scale()).clip_light(-0.1).automation_key(format!("{key}.meter")).show(ui);
            },
        ))
        .value(|ui, _| {
            let output = volume_field("Volume", vol, format!("{key}.value")).show(ui);
            for event in &output.edit.events {
                let mut state = state.borrow_mut();
                let (_, cx) = &mut *state;
                track_edit(&mut cx.acts, id, LANE_VOLUME, cx.now, vol, event);
            }
        })
        .show(ui);
}

/// Queues the commands of one value-gesture event: the undo mark of a Begin goes before its
/// command, every other mark after.
fn track_edit(acts: &mut Actions, id: TrackId, lane: &str, now: filmcraft_time::Tick, current: f64, event: &craft::behavior::EditEvent<f64>) {
    use craft::behavior::EditEvent;
    if matches!(event, EditEvent::Begin { .. }) {
        acts.track(event);
    }
    match event {
        EditEvent::Begin { .. } => acts.cmd("mixer.touch", json!({"strip": id.0, "lane": lane, "value": current, "time": now.0})),
        EditEvent::Update { value, .. } => acts.cmd("mixer.touch", json!({"strip": id.0, "lane": lane, "value": value, "time": now.0})),
        EditEvent::Commit { .. } => acts.cmd("mixer.release", json!({"strip": id.0, "lane": lane, "time": now.0})),
        // Escape takes the touch back, samples recorded in a running pass included
        EditEvent::Cancel { .. } => acts.cmd("mixer.release", json!({"strip": id.0, "lane": lane, "time": now.0, "cancel": true})),
        EditEvent::Set { after, .. } => acts.cmd("mixer.setValue", json!({"strip": id.0, "lane": lane, "value": after})),
        _ => {}
    }
    if !matches!(event, EditEvent::Begin { .. }) {
        acts.track(event);
    }
}

/// The pan knob under a strip's output row: drag to pan (heard live), double-click to centre,
/// with the numeric pan value below it.
fn pan_knob(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, id: TrackId) {
    use craft::audio::ui::controls::PanKnob;
    use craft::ui::contract::Bind;

    let seq = cx.seq;
    let Some(tr) = seq.strip(id).map(|c| c.into_owned()) else { return };
    let label = strip_label(seq, id);
    let ap = format!("mixer.{label}");
    let sid = json!(id.0);
    let pan = shown(app, &tr, LANE_PAN, cx.now);
    // Production wrote the pan readout to one decimal ("0.0", "20.0"), as its faders.
    let output = PanKnob::new(tl!("Pan"), Bind::given(pan))
        .decimals(1)
        .automation_key(format!("{ap}.pan"))
        .value_key(format!("{ap}.panValue"))
        .tooltip(tl!("Pan / balance (drag; double-click: centre)"))
        .show(ui);
    for event in &output.edit.events {
        track_edit(&mut cx.acts, id, LANE_PAN, cx.now, pan, event);
    }
    if let Some(value) = output.typed {
        cx.cmd("mixer.setValue", json!({"strip": sid, "lane": LANE_PAN, "value": value}));
    }
}

/// The 5.1 panner: a puck in the listening square (x left … right, y rear … front; speakers drawn
/// at L, C, R, Ls, Rs), and the Center % and LFE values. Drags are `mixer.touch` / `mixer.release`
/// on the `pan51.x` / `pan51.y` lanes, so they are heard live and recorded like the pan knob.
fn pan51_panner(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx, tr: &Track, ap: &str, sid: &Value) {
    use craft::audio::ui::panner::SurroundPanner;
    use craft::behavior::{EditEvent, Mixed};
    use craft::ui::contract::Bind;

    let px = shown(app, tr, LANE_PAN51_X, cx.now);
    let py = shown(app, tr, LANE_PAN51_Y, cx.now);
    let center = shown(app, tr, LANE_PAN51_CENTER, cx.now);
    let lfe = shown(app, tr, LANE_PAN51_LFE, cx.now);
    let output = SurroundPanner::new("5.1 panner", Bind::given(Mixed::each([px, py])))
        .center(Bind::given(center))
        .lfe(Bind::given(lfe))
        .automation_key(format!("{ap}.pan51"))
        .show(ui);
    for event in &output.point.events {
        if matches!(event, EditEvent::Begin { .. }) {
            cx.acts.track(event);
        }
        let (command, point) = match event {
            EditEvent::Begin { .. } => ("mixer.touch", Some(Mixed::each([px, py]))),
            EditEvent::Update { value, .. } => ("mixer.touch", Some(*value)),
            EditEvent::Commit { .. } | EditEvent::Cancel { .. } => ("mixer.release", None),
            EditEvent::Set { after, .. } => ("mixer.setValue", Some(*after)),
            _ => continue,
        };
        let mut commands = Vec::new();
        for (index, lane) in [LANE_PAN51_X, LANE_PAN51_Y].into_iter().enumerate() {
            if let Some(point) = &point {
                if let Some(value) = point[index].same() {
                    commands.push((command, json!({"strip": sid, "lane": lane, "value": value, "time": cx.now.0})));
                }
            } else {
                // Escape takes both lanes' touches back, samples recorded in a running pass included
                let cancel = matches!(event, EditEvent::Cancel { .. });
                commands.push((command, json!({"strip": sid, "lane": lane, "time": cx.now.0, "cancel": cancel})));
            }
        }
        // both lanes of the puck commit together: one undo step per drag
        cx.acts.group("Track Mixer Adjust", commands);
        if !matches!(event, EditEvent::Begin { .. }) {
            cx.acts.track(event);
        }
    }
    for (lane, value) in [(LANE_PAN51_CENTER, output.center), (LANE_PAN51_LFE, output.lfe)] {
        if let Some(value) = value {
            cx.cmd("mixer.setValue", json!({"strip": sid, "lane": lane, "value": value}));
        }
    }
}

fn transport(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &mut Ctx) {
    use craft::theme::variant::Tone;
    use craft::timeline::ui::transport::{TransportBar, TransportButton};
    use craft::ui::contract::Show as _;
    use craft::ui::display::Text;
    use craft::ui::runtime::env::{WordsOverride, with_env};

    let seq = cx.seq;
    let time = format_time(cx.now, seq.settings.frame_rate, seq.settings.drop_frame, seq.settings.display, seq.settings.sample_rate as i64);
    let duration = format_time(seq.duration(), seq.settings.frame_rate, seq.settings.drop_frame, seq.settings.display, seq.settings.sample_rate as i64);
    let sample = time.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect::<String>();
    let in_to_out = TransportButton::custom("playback.inToOut", craft::behavior::IconId::new("play_in_to_out"), "Play In to Out");
    let buttons =
        [TransportButton::GoToIn, TransportButton::GoToOut, TransportButton::PlayStop, in_to_out.clone(), TransportButton::Loop, TransportButton::Record];
    let ids = [
        (TransportButton::GoToIn, "markers.goToIn"),
        (TransportButton::GoToOut, "markers.goToOut"),
        (TransportButton::PlayStop, "playback.toggle"),
        (in_to_out, "playback.inToOut"),
        (TransportButton::Loop, "playback.loop"),
        (TransportButton::Record, "voiceover.recordToggle"),
    ];
    let words =
        craft::i18n::WordRows::new().row(craft::i18n::Word::keyed("transport.record", "Record"), tl!("Record (voice-over on the record-enabled track)"));
    let pressed = with_env(
        ui,
        |overrides| overrides.words = Some(WordsOverride::Overlay(words)),
        |ui| {
            TransportBar::new("Mixer transport", &buttons)
                .playing(app.playback.playing)
                .looping(app.playback.looping)
                .recording(app.voiceover_shown_recording())
                .editable(false)
                .ids(&ids)
                .automation_key("mixer.transport")
                // The current time in the accent ink and the duration in the text's, both in the interface face, as
                // production's footer wrote them; each sample keeps its readout still while the time runs.
                .leading(|ui, _| {
                    Text::new(time.clone()).tone(Tone::Accent).sample(sample.clone()).show(ui);
                })
                .trailing(|ui, _| {
                    Text::new(duration.clone()).sample(sample.clone()).show(ui);
                })
                .show(ui)
                .pressed
        },
    );
    if let Some(button) = pressed
        && let Some((_, command)) = ids.iter().find(|(candidate, _)| *candidate == button)
    {
        cx.cmd(command, json!({}));
    }
}

// ------------------------------------------------------------------------------------- clip mixer

/// Audio Clip Mixer: one strip per audio track, controlling the clip under the playhead (clip
/// Volume and Panner). With the keyframe button on, changes add keyframes at the playhead.
pub(crate) fn clip_mixer(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::audio::ui::mixer::StripRow;
    use craft::ui::contract::{Pad, Scroll, ShowContainer as _};
    use craft::ui::layout_components::Stack;

    let project = app.session.project.clone();
    let Some(seq) = app.session.state.active_sequence.and_then(|id| project.sequence(id)) else {
        use craft::ui::contract::Show as _;
        super::empty_state(tl!("(no sequence)")).show(ui);
        return;
    };
    let ids: Vec<_> = seq.audio_tracks.iter().map(|track| track.id.0).collect();
    let acts = std::cell::RefCell::new(Actions::default());
    // The strips stand in from the panel's edges by its padding, as the Track Mixer's do past their gutter. The row
    // scrolls only sideways: a short panel fits each clip strip to its height, its fader's scale compressed, as
    // production's.
    // Production's clip strips were compact: a small mode menu, knob and switches, so the fader and meter take the height.
    Stack::new().fill().pad(Pad::Regular).scroll(Scroll::horizontal()).show(ui, |ui, _| {
        craft::ui::runtime::env::with_env(
            ui,
            |overrides| overrides.size = Some(craft::theme::ControlSize::Sm),
            |ui| {
                StripRow::new("Clip Mixer").share(true).show(ui, &ids, |ui, index| {
                    clip_strip(app, ui, &acts, &seq.audio_tracks[index], index);
                });
            },
        );
    });
    run_actions(app, ui.ctx(), acts.into_inner());
}

fn clip_strip(app: &mut FilmcraftApp, ui: &mut egui::Ui, acts: &std::cell::RefCell<Actions>, tr: &Track, index: usize) {
    use std::cell::RefCell;

    use craft::audio::ui::controls::PanKnob;
    use craft::audio::ui::meter::{ChannelLevel, MeterBridge};
    use craft::audio::ui::mixer::{ChannelStrip, StripKind, fader_meter};
    use craft::behavior::{EditEvent, IconId, Mixed};
    use craft::ui::buttons::{SwitchMeaning, ToggleButton};
    use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
    use craft::ui::pickers::Select;
    use craft::ui::runtime::env::{Overrides, with_env};

    let now = app.session.playhead();
    let clip = tr.item_at(now).filter(|clip| clip.enabled);
    let clip_id = clip.map(|clip| clip.id.0);
    let mt = clip.map(|clip| clip.source_time_at(now));
    let vol = clip.and_then(|clip| clip.effect("volume")).map(|effect| effect.f64_at("level", mt.unwrap_or_default())).unwrap_or(0.0);
    let pan = clip.and_then(|clip| clip.effect("panner")).map(|effect| effect.f64_at("balance", mt.unwrap_or_default())).unwrap_or(0.0);
    let vol = app.session.previews.live.get(tr.id, filmcraft_render::audio::CLIP_LANE_VOLUME).map(|held| held.value).unwrap_or(vol);
    let pan = app.session.previews.live.get(tr.id, filmcraft_render::audio::CLIP_LANE_PAN).map(|held| held.value).unwrap_or(pan);
    let mode = filmcraft_engine::mixer::clip_mode(&app.session, tr.id);
    let keyframes = app.ui.clip_mixer_keyframes.contains(&tr.id.0);
    let gestures = app.session.mixrec.active();
    let label = format!("A{}", index + 1);
    let key = format!("clipMixer.{label}");
    let mut levels = super::meters::levels(app, tr.id.0).to_vec();
    if levels.is_empty() {
        levels = vec![ChannelLevel { level: -90.0, peak: -90.0 }; filmcraft_render::mixer::width_of(tr.channels)];
    }
    let app = RefCell::new(app);
    // With no clip under the playhead only pan, fader and value are off; mode and the switches stay live.
    let active = clip_id.is_some();
    let live = |overrides: &mut Overrides| overrides.enabled = Some(active);
    let pan_edit = ClipEdit { track: tr.id, clip: clip_id, effect: "panner", param: "balance", current: pan, keyframes, gestures, now };
    let volume_edit = ClipEdit { track: tr.id, clip: clip_id, effect: "volume", param: "level", current: vol, keyframes, gestures, now };
    ChannelStrip::new(label, tr.name.clone())
        .kind(StripKind::Clip)
        .pan(|ui, _| {
            // Production's clip pan knob: 28 points across, its L and R in the accent, its value to one decimal ("0.0").
            let clip_knob = |overrides: &mut Overrides| {
                live(overrides);
                overrides.values.set(craft::ui::value_drag::DialSize::Small);
            };
            with_env(ui, clip_knob, |ui| {
                let output = PanKnob::new("Clip pan", Bind::given(pan))
                    .decimals(1)
                    .captions_tone(craft::theme::variant::Tone::Accent)
                    .automation_key(format!("{key}.pan"))
                    .show(ui);
                for event in &output.edit.events {
                    pan_edit.apply(&mut acts.borrow_mut(), event);
                }
                if let Some(value) = output.typed {
                    let event = EditEvent::set(Mixed::Same(pan), value, "Clip pan".into(), None);
                    pan_edit.apply(&mut acts.borrow_mut(), &event);
                }
            });
        })
        .mode(|ui, _| {
            let entries: Vec<_> = AutomationMode::ALL.iter().enumerate().map(|(i, mode)| Entry::new(i as u32, mode.label()).key(mode.label())).collect();
            let selected = AutomationMode::ALL.iter().position(|candidate| *candidate == mode).unwrap_or_default() as u32;
            if let Some(index) =
                Select::new("Clip automation mode", Bind::given(selected), &entries).automation_key(format!("{key}.mode")).show(ui).value().copied()
                && let Some(mode) = AutomationMode::ALL.get(index as usize)
            {
                acts.borrow_mut().cmd("clipMixer.setMode", json!({"track": tr.id.0, "mode": mode.label()}));
            }
        })
        .switches(|ui, _| {
            let switches =
                [("M", "mute", tr.muted, "muted", "Mute Track", SwitchMeaning::Mute), ("S", "solo", tr.solo, "solo", "Solo Track", SwitchMeaning::Solo)];
            for (face, name, on, field, spoken, meaning) in switches {
                if let Some(value) = ToggleButton::new(face, Bind::given(on))
                    .spoken(spoken.into())
                    .meaning(meaning)
                    .automation_key(format!("{key}.{name}"))
                    .show(ui)
                    .value()
                    .copied()
                {
                    acts.borrow_mut().cmd("mixer.setStrip", json!({"strip": tr.id.0, (field): value}));
                }
            }
            if let Some(on) = ToggleButton::new("Write keyframes", Bind::given(keyframes))
                .icon(IconId::new("key_linear"))
                .icon_only()
                .automation_key(format!("{key}.keyframe"))
                .show(ui)
                .value()
                .copied()
            {
                let mut app = app.borrow_mut();
                if on && !app.ui.clip_mixer_keyframes.contains(&tr.id.0) {
                    app.ui.clip_mixer_keyframes.push(tr.id.0);
                } else if !on {
                    app.ui.clip_mixer_keyframes.retain(|id| *id != tr.id.0);
                }
            }
        })
        .fader_meter(fader_meter(
            |ui| {
                with_env(ui, live, |ui| {
                    let output = bare_fader("Clip volume", vol, format!("{key}.fader")).show(ui);
                    for event in &output.events {
                        volume_edit.apply(&mut acts.borrow_mut(), event);
                    }
                });
            },
            |ui| {
                // The meter takes the strip's width past the fader, as production's Clip Mixer drew it.
                MeterBridge::new("Meter", &levels).clip_light(-0.1).sizing(craft::ui::contract::Sizing::Fill).automation_key(format!("{key}.meter")).show(ui);
            },
        ))
        .value(|ui, _| {
            with_env(ui, live, |ui| {
                let output = volume_field("Volume", vol, format!("{key}.value")).show(ui);
                for event in &output.edit.events {
                    volume_edit.apply(&mut acts.borrow_mut(), event);
                }
            });
        })
        .show(ui);
}

struct ClipEdit<'a> {
    track: TrackId,
    clip: Option<u64>,
    effect: &'a str,
    param: &'a str,
    current: f64,
    keyframes: bool,
    gestures: bool,
    now: filmcraft_time::Tick,
}

impl ClipEdit<'_> {
    /// Queues the commands of one edit event of the clip's volume or pan.
    fn apply(&self, acts: &mut Actions, event: &craft::behavior::EditEvent<f64>) {
        let Self { track, clip, effect, param, current, keyframes, gestures, now } = *self;
        use craft::behavior::EditEvent;
        let Some(clip) = clip else { return };
        let value = match event {
            EditEvent::Update { value, .. } => *value,
            EditEvent::Set { after, .. } => *after,
            _ => current,
        };
        if !gestures {
            let params = json!({"clip": clip, "effect": effect, "param": param, "value": value, "keyframe": keyframes});
            let merge_key = format!("clipMixer:{clip}:{effect}:{param}");
            let event = event.clone();
            acts.apply(move |app| {
                if let Err(error) = crate::value_edit::run(app, &event, "clipMixer.set", params, &merge_key) {
                    app.ui.status = error;
                }
            });
            return;
        }
        if matches!(event, EditEvent::Begin { .. }) {
            acts.track(event);
        }
        let lane = if effect == "panner" { "pan" } else { "volume" };
        if matches!(event, EditEvent::Begin { .. } | EditEvent::Update { .. } | EditEvent::Set { .. }) {
            acts.cmd("clipMixer.touch", json!({"track": track.0, "lane": lane, "value": value, "time": now.0}));
        }
        if matches!(event, EditEvent::Commit { .. } | EditEvent::Cancel { .. } | EditEvent::Set { .. }) {
            // Escape takes the touch back, samples recorded in a running pass included
            let cancel = matches!(event, EditEvent::Cancel { .. });
            acts.cmd("clipMixer.release", json!({"track": track.0, "lane": lane, "time": now.0, "cancel": cancel}));
        }
        if !matches!(event, EditEvent::Begin { .. }) {
            acts.track(event);
        }
    }
}
